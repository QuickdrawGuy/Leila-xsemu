use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SOURCE: &str = r#"
Texture2D<float4> plane : register(t0);
SamplerState stretch : register(s0);
cbuffer Params : register(b0) {
    float exposure_mul;
    float paper_white_nits;
    uint flags;
    float bar_u_scale;
};
struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
float4 present_colour(float4 col) {
    if ((flags & 2u) != 0u) {
        float3 straight = col.rgb;
        float alpha = 1.0;
        if ((flags & 8u) != 0u) {
            alpha = saturate(col.a);
            straight = col.rgb / max(alpha, 1e-4);
        }
        float3 lin709 = pow(saturate(straight), 2.2);
        float3 lin2020 = float3(
            0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
            0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
            0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
        );
        col.rgb = linear_to_pq(lin2020 * paper_white_nits);
        if ((flags & 8u) != 0u) {
            col.rgb *= alpha;
            col.a = alpha;
        }
        return col;
    }
    if (exposure_mul != 1.0) {
        if ((flags & 1u) != 0u) {
            col.rgb = linear_to_pq(pq_to_linear(col.rgb) * exposure_mul);
        } else {
            float3 lin = pow(max(col.rgb, 0.0), 2.2) * exposure_mul;
            col.rgb = pow(saturate(lin), 1.0 / 2.2);
        }
    }
    return col;
}
float4 texel(Corner c) : SV_Target {
    float2 uv = c.uv;
    if (bar_u_scale != 0.0) {
        uv.x = (uv.x - 0.5) * bar_u_scale + 0.5;
    }
    float4 col = plane.Sample(stretch, saturate(uv));
    if (uv.x < 0.0 || uv.x > 1.0) {
        float4 l = plane.SampleLevel(stretch, float2(0.0, uv.y), 0);
        float4 r = plane.SampleLevel(stretch, float2(1.0, uv.y), 0);
        float a = min(l.a, r.a);
        float m = max(max(l.r, max(l.g, l.b)), max(r.r, max(r.g, r.b)));
        if (a < 0.90 || m > 0.03) {
            discard;
        }
        col = float4(0.0, 0.0, 0.0, a);
    }
    return present_colour(col);
}
"#;

const AREA_FILTER: &str = r#"
float4 fetch(Texture2D<float4> t, float2 uv) {
    uint w, h;
    t.GetDimensions(w, h);
    float2 size = float2(w, h);
    float2 foot = float2(abs(ddx(uv.x)), abs(ddy(uv.y))) * size;
    [branch] if (foot.x <= 1.01 && foot.y <= 1.01) {
        return t.SampleLevel(stretch, uv, 0.0);
    }
    float2 lo = uv * size - 0.5 * foot;
    float2 hi = lo + foot;
    int2 first = int2(floor(lo));
    int2 last = min(int2(ceil(hi)) - 1, first + 7);
    int2 most = int2(w, h) - 1;
    float4 sum = 0.0;
    float total = 0.0;
    [loop] for (int y = first.y; y <= last.y; ++y) {
        float wy = max(min(hi.y, y + 1.0) - max(lo.y, float(y)), 0.0);
        [loop] for (int x = first.x; x <= last.x; ++x) {
            float wx = max(min(hi.x, x + 1.0) - max(lo.x, float(x)), 0.0);
            float k = wx * wy;
            sum += k * t.Load(int3(clamp(int2(x, y), int2(0, 0), most), 0));
            total += k;
        }
    }
    return sum / max(total, 1e-6);
}
float4 texel_area(Corner c) : SV_Target {
    return present_colour(fetch(plane, c.uv));
}
"#;

fn area_filter() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_PLANE_AREA"))
}

const SMALL: &str = r#"
Texture2D<float4> plane : register(t0);
SamplerState stretch : register(s0);
cbuffer Params : register(b0) {
    float2 ratio;
    uint halved;
    uint unused;
};
float4 corner(uint i : SV_VertexID) : SV_Position {
    float2 uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}
float4 smaller(float4 pixel : SV_Position) : SV_Target {
    uint w, h;
    plane.GetDimensions(w, h);
    [branch] if (halved != 0u) {
        return plane.SampleLevel(stretch, pixel.xy * ratio / float2(w, h), 0.0);
    }
    float2 lo = floor(pixel.xy) * ratio;
    float2 hi = lo + ratio;
    int2 first = int2(floor(lo));
    int2 last = min(int2(ceil(hi)) - 1, min(first + 7, int2(w, h) - 1));
    float4 sum = 0.0;
    float total = 0.0;
    [loop] for (int y = first.y; y <= last.y; ++y) {
        float wy = max(min(hi.y, y + 1.0) - max(lo.y, float(y)), 0.0);
        [loop] for (int x = first.x; x <= last.x; ++x) {
            float wx = max(min(hi.x, x + 1.0) - max(lo.x, float(x)), 0.0);
            sum += wx * wy * plane.Load(int3(x, y, 0));
            total += wx * wy;
        }
    }
    return sum / max(total, 1e-6);
}
"#;

const SMALL_MOST: u32 = 7;

pub(crate) fn small_planes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_FG_SMALL_PLANE"))
}

pub(crate) fn small_plane(
    device: &ID3D12Device,
    plane: &D3D12_RESOURCE_DESC,
    viewed: DXGI_FORMAT,
    out: [u32; 2],
) -> Result<[u32; 2], &'static str> {
    if !small_planes() {
        return Err("LEILA_FG_SMALL_PLANE is off");
    }
    small_plane_for(plane, out, crate::hdr::hdr_active(), aspect_viewport(out).is_some())?;
    match small_pass(device).and_then(|small| small.pass.pipeline(device, viewed, false)) {
        Some(_) => Ok(out),
        None => Err("there is no pipeline to make it smaller with"),
    }
}

fn small_plane_for(plane: &D3D12_RESOURCE_DESC, out: [u32; 2], hdr: bool, bars: bool) -> Result<(), &'static str> {
    let (width, height) = (plane.Width, u64::from(plane.Height));
    let [w, h] = out.map(u64::from);
    if w == 0 || h == 0 || width <= w || height <= h {
        return Err("it is not larger than the output");
    }
    if width * h != height * w {
        return Err("its shape is not the output's");
    }
    if width > w * u64::from(SMALL_MOST) {
        return Err("it is too large for the filter");
    }
    if hdr {
        return Err("the output is HDR");
    }
    if bars {
        return Err("the window shows the output with bars");
    }
    if matches!(
        plane.Format,
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_UINT
    ) {
        return Err("its format has too little alpha");
    }
    if plane.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || plane.DepthOrArraySize != 1
        || plane.SampleDesc.Count != 1
        || plane.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 != 0
    {
        return Err("a shader cannot read it");
    }
    Ok(())
}

const WARP: &str = r#"
Texture2D<float4> clean_scene : register(t1);
Texture2D<float4> own_picture : register(t2);
cbuffer Rotation : register(b1) {
    float4 ray_x;
    float4 ray_y;
    float4 ray_z;
};
bool interface_at(float2 uv) {
    float3 diff = abs(own_picture.Sample(stretch, uv).rgb - clean_scene.Sample(stretch, uv).rgb);
    return max(diff.r, max(diff.g, diff.b)) > 1.0 / 255.0;
}
float4 warped(Corner c) : SV_Target {
    float3 p = float3(c.uv * float2(2, -2) + float2(-1, 1), 1);
    float2 xy = float2(dot(ray_x.xyz, p), dot(ray_y.xyz, p));
    float2 delta = 0.5 + float2(0.5, -0.5) * xy / max(dot(ray_z.xyz, p), 1e-4) - c.uv;
    uint2 size;
    plane.GetDimensions(size.x, size.y);
    float2 half_texel = 0.5 / float2(size);
    float2 edge = min(c.uv, 1.0 - c.uv);
    float2 margin = max(2.0 * abs(delta), 0.06);
    float2 fade = smoothstep(0.01, 0.01 + margin, edge);
    float2 warped_uv = clamp(c.uv + delta * min(fade.x, fade.y), half_texel, 1.0 - half_texel);
    if ((flags & 4u) != 0u) {
        float4 original = plane.Sample(stretch, c.uv);
        float3 diff = abs(original.rgb - clean_scene.Sample(stretch, c.uv).rgb);
        if (max(diff.r, max(diff.g, diff.b)) > 1.0 / 255.0) {
            return present_colour(original);
        }
        return present_colour(clean_scene.Sample(stretch, warped_uv));
    }
    if ((flags & 16u) != 0u) {
        if (interface_at(c.uv)) {
            return present_colour(plane.Sample(stretch, c.uv));
        }
        if (interface_at(warped_uv)) {
            return present_colour(clean_scene.Sample(stretch, warped_uv));
        }
    }
    return present_colour(plane.Sample(stretch, warped_uv));
}
"#;

static EXPOSURE_EV: AtomicU32 = AtomicU32::new(0);

pub fn ask_exposure(ev: f64) {
    let clamped = if ev.is_finite() { (ev as f32).clamp(-2.0, 2.0) } else { 0.0 };
    EXPOSURE_EV.store(clamped.to_bits(), Ordering::Relaxed);
}

pub fn exposure_ev() -> f32 {
    f32::from_bits(EXPOSURE_EV.load(Ordering::Relaxed))
}

pub(crate) fn exposure_active() -> bool {
    exposure_ev().abs() > 1e-4
}

pub fn exposure_status() -> String {
    let ev = exposure_ev();
    if ev.abs() <= 1e-4 {
        String::new()
    } else {
        let sign_ev = format!("{ev:+.2}");
        let mul = format!("{:.2}", ev.exp2());
        leila_core::i18n::format("status.exposure_active", &[&sign_ev, &mul])
    }
}

const VIEWS: u32 = 64;
const WARP_INPUTS: u32 = 3;

struct Pass {
    warp: bool,
    small: bool,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, bool, Option<ID3D12PipelineState>)>>,
}

unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device, false) {
        Ok(pass) => Some(pass),
        Err(e) => {
            tracing::warn!(error = %e, "present planes: nothing to draw them with, only the first is shown, if it has the window's size");
            None
        }
    })
    .as_ref()
}

struct SmallPass {
    pass: Pass,
    target: Mutex<ID3D12DescriptorHeap>,
}

unsafe impl Send for SmallPass {}
unsafe impl Sync for SmallPass {}

fn small_pass(device: &ID3D12Device) -> Option<&'static SmallPass> {
    static PASS: OnceLock<Option<SmallPass>> = OnceLock::new();
    PASS.get_or_init(|| {
        SmallPass::new(device)
            .inspect_err(|e| tracing::warn!(error = %e, "present planes: nothing to make a plane smaller with, it is copied whole"))
            .ok()
    })
    .as_ref()
}

impl SmallPass {
    fn new(device: &ID3D12Device) -> windows::core::Result<SmallPass> {
        let mut pass = Pass::new(device, false)?;
        pass.small = true;
        let target: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })
        }?;
        Ok(SmallPass { pass, target: Mutex::new(target) })
    }
}

impl Pass {
    fn new(device: &ID3D12Device, warp: bool) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let inputs = if warp { WARP_INPUTS } else { 1 };
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: inputs,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 1, RegisterSpace: 0, Num32BitValues: 12 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: if warp { 3 } else { 2 },
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS * inputs,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                warp,
                small: false,
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                made: Mutex::default(),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (format.0, blend)) {
            return pipeline.clone();
        }
        let pipeline = match self.make(device, format, blend) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, blend, "present planes: no pipeline to draw one, it is not shown");
                None
            }
        };
        made.push((format.0, blend, pipeline.clone()));
        pipeline
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(if self.small { SMALL } else { SOURCE }, s!("corner"), s!("vs_5_1"))?;
        let ps = if self.small {
            crate::host::compile(SMALL, s!("smaller"), s!("ps_5_1"))?
        } else if self.warp {
            crate::host::compile(&[SOURCE, WARP].concat(), s!("warped"), s!("ps_5_1"))?
        } else if area_filter() {
            crate::host::compile(&[SOURCE, AREA_FILTER].concat(), s!("texel_area"), s!("ps_5_1"))?
        } else {
            crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1"))?
        };
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: blend.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blending,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

fn aspect_viewport_for(buf: [u32; 2], win: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if buf[0] == 0 || buf[1] == 0 || win[0] == 0 || win[1] == 0 {
        return None;
    }
    let buf_ar = buf[0] as f32 / buf[1] as f32;
    let win_ar = win[0] as f32 / win[1] as f32;
    if (win_ar - buf_ar).abs() / buf_ar < 0.01 {
        return None;
    }
    let (bw, bh) = (buf[0] as f32, buf[1] as f32);
    let (x, y, w, h) = if win_ar < buf_ar {
        let h = bh * (win_ar / buf_ar);
        (0.0, (bh - h) * 0.5, bw, h)
    } else {
        let w = bw * (buf_ar / win_ar);
        ((bw - w) * 0.5, 0.0, w, bh)
    };
    Some(D3D12_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: w,
        Height: h,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    })
}

fn stretch() -> bool {
    static STRETCH: OnceLock<bool> = OnceLock::new();
    *STRETCH.get_or_init(|| std::env::var("LEILA_STRETCH").is_ok_and(|v| v.trim() == "1"))
}

pub fn picture_area(client: [u32; 2], buf: (u32, u32)) -> [f32; 4] {
    picture_area_for(client, buf, stretch())
}

fn picture_area_for(client: [u32; 2], buf: (u32, u32), stretch: bool) -> [f32; 4] {
    let (bw, bh) = (buf.0 as f32, buf.1 as f32);
    match (!stretch).then(|| aspect_viewport_for([buf.0, buf.1], client)).flatten() {
        Some(v) => [v.TopLeftX / bw, v.TopLeftY / bh, v.Width / bw, v.Height / bh],
        None => [0.0, 0.0, 1.0, 1.0],
    }
}

pub fn interface_area(client: [u32; 2], output: (u32, u32), stage: (u32, u32)) -> [f32; 4] {
    interface_area_for(client, output, stage, stretch())
}

fn interface_area_for(client: [u32; 2], output: (u32, u32), stage: (u32, u32), stretch: bool) -> [f32; 4] {
    let mut area = picture_area_for(client, output, stretch);
    if output.1 == 0 || u64::from(stage.0) * 9 != u64::from(stage.1) * 16 {
        return area;
    }
    let share = output.1 as f32 * 16.0 / 9.0 / output.0 as f32;
    if share < 1.0 {
        area[0] += area[2] * (1.0 - share) * 0.5;
        area[2] *= share;
    } else if share > 1.0 {
        area[1] += area[3] * (1.0 - 1.0 / share) * 0.5;
        area[3] /= share;
    }
    area
}

fn ultrawide_bars() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_ULTRAWIDE_BARS");
        if on {
            tracing::info!("present planes: the interface's cinematic bars extend across native ultrawide output (LEILA_ULTRAWIDE_BARS)");
        }
        on
    })
}

fn interface_u_scale(size: [u32; 2], plane: [u64; 2]) -> f32 {
    if size[0] == 0 || size[1] == 0 || plane[1] == 0 || plane[0] * 9 != plane[1] * 16 {
        return 0.0;
    }
    if u64::from(size[0]) * 9 == u64::from(size[1]) * 16 {
        return 0.0;
    }
    size[0] as f32 / (size[1] as f32 * 16.0 / 9.0)
}

fn maps_interface(blend: bool, hud_layout: bool, native: Option<(u32, u32)>, size: [u32; 2]) -> bool {
    blend && !hud_layout && native == Some((size[0], size[1]))
}

pub(crate) fn aspect_viewport(buf: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if stretch() {
        return None;
    }
    let win = crate::host::shown_client_size()?;
    aspect_viewport_for(buf, win)
}

static BUSY: AtomicU64 = AtomicU64::new(0);
const _: () = assert!(VIEWS == u64::BITS);

pub(crate) struct Warp {
    pass: &'static Pass,
    pipeline: ID3D12PipelineState,
    slot: u32,
    matrix: crate::frame_warp::Matrix,
    hudless: Option<ID3D12Resource>,
    own: Option<ID3D12Resource>,
}

impl Warp {
    pub(crate) fn keep_hud(&mut self, scene: Option<&ID3D12Resource>, own: Option<&ID3D12Resource>) {
        self.hudless = scene.cloned();
        self.own = own.cloned();
    }
}

impl Drop for Warp {
    fn drop(&mut self) {
        BUSY.fetch_and(!(1u64 << self.slot), Ordering::Release);
    }
}

fn reserve(busy: &AtomicU64) -> Option<u32> {
    busy.fetch_update(Ordering::Acquire, Ordering::Relaxed, |mask| {
        (mask != u64::MAX).then(|| mask | (mask + 1))
    }).ok().map(u64::trailing_ones)
}

pub(crate) fn warp_readable(desc: &D3D12_RESOURCE_DESC, format: DXGI_FORMAT) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && desc.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0
        && (desc.Format == format || matches!((desc.Format, format),
            (DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM)
            | (DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM)
            | (DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10A2_UNORM)
            | (DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_FORMAT_R16G16B16A16_FLOAT)))
}

pub(crate) fn warp(device: &ID3D12Device, format: DXGI_FORMAT, matrix: crate::frame_warp::Matrix) -> Option<Warp> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    let pass = PASS.get_or_init(|| Pass::new(device, true)
        .inspect_err(|e| tracing::warn!(error = %e, "frame warp: no presentation pass")).ok()).as_ref()?;
    let pipeline = pass.pipeline(device, format, false)?;
    Some(Warp { pass, pipeline, slot: reserve(&BUSY)?, matrix, hudless: None, own: None })
}

pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    warp: Option<&Warp>,
) -> bool {
    let (pass, pipeline, slot) = if let Some(w) = warp {
        debug_assert!(!blend);
        (w.pass, w.pipeline.clone(), w.slot)
    } else {
        let Some(pass) = pass(&host.device) else { return false };
        let Some(pipeline) = pass.pipeline(&host.device, format, blend) else { return false };
        (pass, pipeline, pass.next.fetch_add(1, Ordering::Relaxed) % VIEWS)
    };
    let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: viewed,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let offset = slot * pass.step * if warp.is_some() { WARP_INPUTS } else { 1 };
    let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + offset as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(offset) };
    let hudless = warp.and_then(|w| w.hudless.as_ref()).filter(|scene| {
        let (a, b) = unsafe { (plane.GetDesc(), scene.GetDesc()) };
        (a.Width, a.Height) == (b.Width, b.Height) && warp_readable(&b, viewed)
    });
    let own = warp.and_then(|w| w.own.as_ref());
    let target = host.rtv(0, Some(back), None);
    unsafe {
        host.device.CreateShaderResourceView(plane, Some(&view), cpu);
        crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
        let copy = D3D12_RESOURCE_STATE_COPY_DEST;
        let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        if warp.is_some() {
            if let Some(scene) = hudless {
                list.ResourceBarrier(&[crate::host::transition(scene, copy, read)]);
            }
            host.device.CreateShaderResourceView(
                hudless.unwrap_or(plane),
                Some(&view),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + pass.step as usize },
            );
            host.device.CreateShaderResourceView(
                own.unwrap_or(plane),
                Some(&view),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + 2 * pass.step as usize },
            );
        }
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        let hdr = crate::hdr::hdr_active();
        let exposure_mul = if blend { 1.0f32 } else { exposure_ev().exp2() };
        let paper_white = crate::hdr::paper_white();
        let flags = plane_flags(hdr, blend, hudless.is_some() && own.is_none(), crate::hdr::fixes())
            | u32::from(hudless.is_some() && own.is_some()) << 4;
        let window_viewport = aspect_viewport(size);
        let mut vp = window_viewport.unwrap_or(D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        });
        let mut bar_u_scale = 0.0f32;
        let hud_layout = crate::hud_layout::active();
        let native = leila_core::NATIVE_OUTPUT.get().copied();
        if ultrawide_bars() && maps_interface(blend, hud_layout, native, size) {
            let source = plane.GetDesc();
            bar_u_scale = interface_u_scale(size, [source.Width, u64::from(source.Height)]);
        } else if blend && !hud_layout && native == Some((size[0], size[1])) {
            let source = plane.GetDesc();
            if source.Height > 0 && source.Width * 9 == u64::from(source.Height) * 16 {
                let width = vp.Width * (size[1] as f32 * 16.0 / 9.0) / size[0] as f32;
                vp.TopLeftX += (vp.Width - width) * 0.5;
                vp.Width = width;
            }
        }
        let constants = [
            exposure_mul.to_bits(),
            paper_white.to_bits(),
            flags,
            bar_u_scale.to_bits(),
        ];
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        if let Some(w) = warp {
            list.SetGraphicsRoot32BitConstants(2, 12, w.matrix.as_ptr().cast(), 0);
        }
        if !blend && window_viewport.is_some() {
            list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0], None);
        }
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[vp]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
        if let Some(scene) = hudless {
            list.ResourceBarrier(&[crate::host::transition(scene, read, copy)]);
        }
    }
    true
}

pub(crate) fn record_small(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    ours: &ID3D12Resource,
    out: [u32; 2],
) {
    let Some(small) = small_pass(device) else { return };
    let pass = &small.pass;
    let Some(pipeline) = pass.pipeline(device, viewed, false) else { return };
    let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: viewed,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let offset = pass.next.fetch_add(1, Ordering::Relaxed) % VIEWS * pass.step;
    let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + offset as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(offset) };
    let targets = small.target.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let from = plane.GetDesc();
        let constants = small_constants([from.Width, u64::from(from.Height)], out);
        let target = targets.GetCPUDescriptorHandleForHeapStart();
        device.CreateShaderResourceView(plane, Some(&view), cpu);
        crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
        device.CreateRenderTargetView(ours, None, target);
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: out[0] as f32,
            Height: out[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: out[0] as i32, bottom: out[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
}

fn small_constants(plane: [u64; 2], out: [u32; 2]) -> [u32; 4] {
    let ratio = |i: usize| (plane[i] as f32 / out[i] as f32).to_bits();
    let halved = plane == out.map(|side| u64::from(side) * 2);
    [ratio(0), ratio(1), u32::from(halved), 0]
}

fn plane_flags(hdr: bool, blend: bool, has_hudless: bool, fixes: bool) -> u32 {
    let base = if hdr && blend {
        2
    } else if hdr {
        1
    } else {
        0
    };
    base | (u32::from(has_hudless) << 2) | (u32::from(hdr && blend && fixes) << 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_hud_alpha_flag_is_only_set_for_blended_hdr_planes_with_fixes_on() {
        assert_eq!(plane_flags(true, true, false, false), 2);
        assert_eq!(plane_flags(true, true, false, true), 2 | 8);
        assert_eq!(plane_flags(true, false, false, true), 1);
        assert_eq!(plane_flags(false, true, false, true), 0);
        assert_eq!(plane_flags(true, true, true, true), 2 | 4 | 8);
    }

    #[test]
    fn area_filter_shader_compiles_and_has_the_downscale_branch() {
        let source = [SOURCE, AREA_FILTER].concat();
        assert!(AREA_FILTER.contains("texel_area"));
        assert!(AREA_FILTER.contains("[branch] if (foot.x <= 1.01 && foot.y <= 1.01)"));
        crate::host::compile(&source, windows::core::s!("texel_area"), windows::core::s!("ps_5_1"))
            .expect("area filter pixel shader compiles");
    }

    fn interface_plane(width: u64, height: u32) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    #[test]
    fn only_a_larger_plane_of_the_outputs_shape_is_made_smaller() {
        let plane = interface_plane(3840, 2160);
        for out in [[1920, 1080], [2560, 1440], [1600, 900], [1280, 720]] {
            assert_eq!(small_plane_for(&plane, out, false, false), Ok(()), "{out:?}");
        }
        for out in [[3840, 2160], [5120, 2880], [3440, 1440], [1920, 1200], [1366, 768], [0, 0], [480, 270]] {
            assert!(small_plane_for(&plane, out, false, false).is_err(), "{out:?}");
        }
        assert_eq!(small_plane_for(&interface_plane(5160, 2160), [3440, 1440], false, false), Ok(()));
        assert!(small_plane_for(&plane, [1920, 1080], true, false).is_err());
        assert!(small_plane_for(&plane, [1920, 1080], false, true).is_err());
    }

    #[test]
    fn a_plane_no_shader_can_read_is_copied_whole() {
        let mut plane = interface_plane(3840, 2160);
        plane.Flags = D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
        assert!(small_plane_for(&plane, [1920, 1080], false, false).is_err());
        plane = interface_plane(3840, 2160);
        plane.SampleDesc.Count = 4;
        assert!(small_plane_for(&plane, [1920, 1080], false, false).is_err());
    }

    #[test]
    fn a_plane_with_two_bits_of_alpha_is_copied_whole() {
        let mut plane = interface_plane(3840, 2160);
        for format in [DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10A2_UNORM] {
            plane.Format = format;
            assert!(small_plane_for(&plane, [1920, 1080], false, false).is_err());
        }
        plane.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        assert_eq!(small_plane_for(&plane, [1920, 1080], false, false), Ok(()));
    }

    #[test]
    fn a_small_plane_is_drawn_over_the_whole_output() {
        assert_eq!(interface_u_scale([1920, 1080], [1920, 1080]), 0.0);
        assert_eq!(interface_u_scale([2560, 1440], [2560, 1440]), 0.0);
        assert_eq!(interface_u_scale([3440, 1440], [3440, 1440]), 0.0);
    }

    #[test]
    fn the_single_sample_is_only_for_exact_halves() {
        assert_eq!(small_constants([3840, 2160], [1920, 1080]), [2.0f32.to_bits(), 2.0f32.to_bits(), 1, 0]);
        assert_eq!(small_constants([3840, 2160], [2560, 1440]), [1.5f32.to_bits(), 1.5f32.to_bits(), 0, 0]);
        assert_eq!(small_constants([3840, 2160], [1280, 720])[2], 0);
    }

    #[test]
    fn the_small_plane_shaders_and_pipelines_work_on_the_software_adapter() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        use windows::core::s;

        crate::host::compile(SMALL, s!("corner"), s!("vs_5_1")).expect("small plane vertex shader");
        crate::host::compile(SMALL, s!("smaller"), s!("ps_5_1")).expect("small plane pixel shader");
        let device = unsafe {
            (|| -> windows::core::Result<ID3D12Device> {
                let adapter: IDXGIAdapter = CreateDXGIFactory1::<IDXGIFactory4>()?.EnumWarpAdapter()?;
                let mut device = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
                Ok(device.unwrap())
            })()
        };
        let Ok(device) = device else {
            eprintln!("software adapter unavailable, shader compilation only");
            return;
        };
        let small = SmallPass::new(&device).expect("small plane pass");
        for format in [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        ] {
            small.pass.make(&device, format, false).expect("small plane pipeline");
        }
    }

    #[test]
    fn warp_falls_back_if_a_copyable_plane_cannot_be_sampled() {
        let mut desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            DepthOrArraySize: 1,
            Format: DXGI_FORMAT_R10G10B10A2_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let format = DXGI_FORMAT_R10G10B10A2_UNORM;
        assert!(warp_readable(&desc, format));
        desc.Format = DXGI_FORMAT_R10G10B10A2_UINT;
        assert!(!warp_readable(&desc, format));
        desc.Format = format;
        assert!(warp_readable(&desc, format));
        desc.Flags = D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
        assert!(!warp_readable(&desc, format));
    }

    #[test]
    fn warp_slots_cannot_wrap_onto_in_flight_lists() {
        let busy = AtomicU64::new(0);
        for i in 0..VIEWS {
            assert_eq!(reserve(&busy), Some(i));
        }
        assert_eq!(reserve(&busy), None);
        busy.fetch_and(!(1 << 13), Ordering::Release);
        assert_eq!(reserve(&busy), Some(13));
        assert_eq!(reserve(&busy), None);
    }

    #[test]
    fn warp_shader_and_root_signature_work_on_the_software_adapter() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        use windows::core::s;

        crate::host::compile(&[SOURCE, WARP].concat(), s!("warped"), s!("ps_5_1")).expect("warp pixel shader");
        let device = unsafe {
            (|| -> windows::core::Result<ID3D12Device> {
                let adapter: IDXGIAdapter = CreateDXGIFactory1::<IDXGIFactory4>()?.EnumWarpAdapter()?;
                let mut device = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
                Ok(device.unwrap())
            })()
        };
        let Ok(device) = device else {
            eprintln!("software adapter unavailable, shader compilation only");
            return;
        };
        let pass = Pass::new(&device, true).expect("warp root signature");
        for format in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT] {
            pass.make(&device, format, false).expect("warp pipeline");
        }
        let ordinary = Pass::new(&device, false).expect("ordinary root signature");
        ordinary.make(&device, DXGI_FORMAT_R8G8B8A8_UNORM, true).expect("ordinary overlay");
    }

    #[test]
    fn the_interface_stands_still_on_a_moved_generated_picture() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};

        const W: usize = 256;
        const H: usize = 64;
        const BOX: std::ops::Range<usize> = 100..120;
        let picture = |interface: bool| -> Vec<u8> {
            (0..H)
                .flat_map(|_| {
                    (0..W).flat_map(move |x| [x as u8, 0, if interface && BOX.contains(&x) { 255 } else { 0 }, 255])
                })
                .collect()
        };
        let drawn = |flags: u32| -> windows::core::Result<Vec<u8>> {
            let format = DXGI_FORMAT_R8G8B8A8_UNORM;
            let made = [picture(true), picture(false), picture(true)];
            unsafe {
                let adapter: IDXGIAdapter = CreateDXGIFactory1::<IDXGIFactory4>()?.EnumWarpAdapter()?;
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
                let device = device.unwrap();
                let pass = Pass::new(&device, true)?;
                let pipeline = pass.make(&device, format, false)?;
                let heap = |kind| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
                let buffer = |kind, state| {
                    let desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: (W * H * 4) as u64,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    };
                    let mut out: Option<ID3D12Resource> = None;
                    device
                        .CreateCommittedResource(&heap(kind), D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)
                        .map(|()| out.unwrap())
                };
                let texture = |state, flags| {
                    let desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: W as u64,
                        Height: H as u32,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: flags,
                        ..Default::default()
                    };
                    let mut out: Option<ID3D12Resource> = None;
                    device
                        .CreateCommittedResource(
                            &heap(D3D12_HEAP_TYPE_DEFAULT),
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            state,
                            None,
                            &mut out,
                        )
                        .map(|()| out.unwrap())
                };
                let subresource = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let rows = |buffer: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(buffer),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: W as u32,
                                Height: H as u32,
                                Depth: 1,
                                RowPitch: (W * 4) as u32,
                            },
                        },
                    },
                };
                let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?;
                let memory: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &memory, None)?;
                let mut kept = Vec::new();
                for (i, bytes) in made.iter().enumerate() {
                    let up = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
                    let mut at = std::ptr::null_mut();
                    up.Map(0, None, Some(&mut at))?;
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast::<u8>(), bytes.len());
                    up.Unmap(0, None);
                    let plane = texture(D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE)?;
                    list.CopyTextureRegion(&subresource(&plane), 0, 0, 0, &rows(&up), None);
                    let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                    list.ResourceBarrier(&[crate::host::transition(&plane, D3D12_RESOURCE_STATE_COPY_DEST, read)]);
                    let view = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + i * pass.step as usize };
                    device.CreateShaderResourceView(&plane, None, view);
                    kept.push((up, plane));
                }
                let target = texture(D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)?;
                let targets: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })?;
                let rtv = targets.GetCPUDescriptorHandleForHeapStart();
                device.CreateRenderTargetView(&target, None, rtv);
                list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
                list.SetGraphicsRootSignature(&pass.root);
                list.SetPipelineState(&pipeline);
                list.SetGraphicsRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu });
                let constants = [1.0f32.to_bits(), 200.0f32.to_bits(), flags, 0];
                list.SetGraphicsRoot32BitConstants(1, 4, constants.as_ptr().cast(), 0);
                let matrix: crate::frame_warp::Matrix =
                    [[1.0, 0.0, 0.0625, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
                list.SetGraphicsRoot32BitConstants(2, 12, matrix.as_ptr().cast(), 0);
                list.OMSetRenderTargets(1, Some(&rtv), false, None);
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: W as f32,
                    Height: H as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: W as i32, bottom: H as i32 }]);
                list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
                list.DrawInstanced(3, 1, 0, 0);
                let (was, is) = (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
                list.ResourceBarrier(&[crate::host::transition(&target, was, is)]);
                let back = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
                list.CopyTextureRegion(&rows(&back), 0, 0, 0, &subresource(&target), None);
                list.Close()?;
                queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list)?)]);
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                queue.Signal(&fence, 1)?;
                fence.SetEventOnCompletion(1, Default::default())?;
                let mut at = std::ptr::null_mut();
                back.Map(0, None, Some(&mut at))?;
                let row = std::slice::from_raw_parts(at.cast::<u8>().add(H / 2 * W * 4), W * 4).to_vec();
                back.Unmap(0, None);
                Ok(row)
            }
        };
        let row = match drawn(16) {
            Ok(row) => row,
            Err(e) => {
                eprintln!("software adapter unavailable: {e}");
                return;
            }
        };
        let at = |row: &[u8], x: usize| (row[x * 4], row[x * 4 + 2]);
        for x in 40..200 {
            let (place, interface) = at(&row, x);
            let here = BOX.contains(&x);
            assert_eq!(interface, if here { 255 } else { 0 }, "pixel {x}");
            let from = if here { x } else { x + 8 };
            assert!(usize::from(place).abs_diff(from) <= 1, "pixel {x} shows {place}, not {from}");
        }
        let moved = drawn(0).expect("the same draw again");
        assert_eq!((at(&moved, 95).1, at(&moved, 118).1), (255, 0));
    }

    fn near(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5)
    }

    #[test]
    fn the_interface_area_of_a_native_output() {
        let centred = (3840, 2160);
        assert!(near(interface_area_for([5120, 1440], (5120, 1440), centred, false), [0.25, 0.0, 0.5, 1.0]));
        assert!(near(
            interface_area_for([3440, 1440], (3440, 1440), centred, false),
            [440.0 / 3440.0, 0.0, 2560.0 / 3440.0, 1.0]
        ));
        assert!(near(interface_area_for([5120, 1440], (5120, 1440), (7680, 2160), false), [0.0, 0.0, 1.0, 1.0]));
        assert!(near(interface_area_for([3440, 1440], (3440, 1440), (5160, 2160), false), [0.0, 0.0, 1.0, 1.0]));
        assert!(near(interface_area_for([1920, 1200], (1920, 1200), centred, false), [0.0, 0.05, 1.0, 0.9]));
        assert!(near(interface_area_for([2560, 1440], (2560, 1440), centred, false), [0.0, 0.0, 1.0, 1.0]));
        assert!(near(interface_area_for([5120, 1440], (3440, 1440), centred, false), [0.25, 0.0, 0.5, 1.0]));
    }

    #[test]
    fn the_picture_area_leaves_out_the_bars() {
        let buf = (3840, 2160);
        assert!(near(picture_area_for([5120, 1440], buf, false), [0.25, 0.0, 0.5, 1.0]));
        assert!(near(picture_area_for([1920, 1200], buf, false), [0.0, 0.05, 1.0, 0.9]));
        assert!(near(picture_area_for([5120, 1440], buf, true), [0.0, 0.0, 1.0, 1.0]));
    }

    #[test]
    fn interface_u_scale_widens_only_past_16_9() {
        assert_eq!(interface_u_scale([5120, 1440], [3840, 2160]), 2.0);
        assert!((interface_u_scale([3440, 1440], [3840, 2160]) - 3440.0 / 2560.0).abs() < 1e-6);
        assert_eq!(interface_u_scale([3840, 2160], [3840, 2160]), 0.0);
        assert_eq!(interface_u_scale([2560, 1440], [3840, 2160]), 0.0);
        assert!((interface_u_scale([1920, 1200], [3840, 2160]) - 0.9).abs() < 1e-6);
        assert!((interface_u_scale([2560, 1600], [3840, 2160]) - 0.9).abs() < 1e-6);
        assert_eq!(interface_u_scale([5120, 1440], [5120, 1440]), 0.0);
        assert_eq!(interface_u_scale([5120, 1440], [0, 0]), 0.0);
        assert_eq!(interface_u_scale([0, 0], [3840, 2160]), 0.0);
    }

    #[test]
    fn maps_interface_only_for_the_blended_plane_at_the_native_output() {
        let native = Some((5120, 1440));
        assert!(maps_interface(true, false, native, [5120, 1440]));
        assert!(!maps_interface(false, false, native, [5120, 1440]));
        assert!(!maps_interface(true, true, native, [5120, 1440]));
        assert!(!maps_interface(true, false, None, [5120, 1440]));
        assert!(!maps_interface(true, false, native, [3440, 1440]));
    }

    #[test]
    fn aspect_viewport_matches_16_9_and_letterboxes_16_10_and_21_9() {
        assert!(aspect_viewport_for([3840, 2160], [1920, 1080]).is_none());
        assert!(aspect_viewport_for([3840, 2160], [2560, 1440]).is_none());
        let vp = aspect_viewport_for([3840, 2160], [1920, 1200]).unwrap();
        assert_eq!(vp.TopLeftX, 0.0);
        assert!((vp.Height - 1944.0).abs() < 0.5);
        assert!((vp.TopLeftY - 108.0).abs() < 0.5);
        let uw = aspect_viewport_for([3840, 2160], [3440, 1440]).unwrap();
        assert_eq!(uw.TopLeftY, 0.0);
        assert!((uw.Width - 2857.67).abs() < 1.0);
    }

    #[test]
    fn aspect_viewport_fills_a_native_32_10_window() {
        assert!(aspect_viewport_for([3840, 1200], [3840, 1200]).is_none());
    }
}
