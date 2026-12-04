use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub(crate) const SWITCH: &str = "LEILA_SHARPEN";

pub(crate) const SHARPENER: &str = "LEILA_SHARPENER";

const MAIN: &str = include_str!("sharpen/NIS_Main.hlsl");
const SCALER: &str = include_str!("sharpen/NIS_Scaler.hlsli");
const CAS: &str = include_str!("sharpen/cas.hlsl");

const CAS_GROUP: u32 = 8;

const BLOCK: u32 = 32;
const THREADS: u32 = 128;

const RS: &str = "RootConstants(num32BitConstants=28, b0), DescriptorTable(SRV(t0), UAV(u0)), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP)";

const WORDS: usize = 28;

pub(crate) const MAX: f32 = 2.0;

pub(crate) fn parse(value: &str) -> f32 {
    value
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map_or(0.0, |v| v.clamp(0.0, MAX))
}

fn cell() -> &'static AtomicU32 {
    static CELL: OnceLock<AtomicU32> = OnceLock::new();
    CELL.get_or_init(|| AtomicU32::new(std::env::var(SWITCH).map_or(0.0, |v| parse(&v)).to_bits()))
}

pub(crate) fn strength() -> f32 {
    if let Some(v) = crate::hot::over(SWITCH) {
        return parse(&v);
    }
    f32::from_bits(cell().load(Relaxed))
}

pub(crate) fn set(value: &str) {
    cell().store(parse(value).to_bits(), Relaxed);
}

fn is_cas(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("cas")
}

fn sharpener_cell() -> &'static AtomicBool {
    static CELL: OnceLock<AtomicBool> = OnceLock::new();
    CELL.get_or_init(|| AtomicBool::new(std::env::var(SHARPENER).is_ok_and(|v| is_cas(&v))))
}

pub(crate) fn sharpener() -> bool {
    crate::hot::over(SHARPENER).map_or_else(|| sharpener_cell().load(Relaxed), |v| is_cas(&v))
}

pub(crate) fn set_sharpener(value: &str) {
    sharpener_cell().store(is_cas(value), Relaxed);
}

fn hdr_switch() -> Option<bool> {
    static SWITCH_HDR: OnceLock<Option<bool>> = OnceLock::new();
    *SWITCH_HDR.get_or_init(|| {
        match std::env::var("LEILA_SHARPEN_HDR")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("0") => Some(false),
            Some("1") => Some(true),
            _ => None,
        }
    })
}

fn at_present_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_SHARPEN_AT").map_or(true, |v| !v.trim().eq_ignore_ascii_case("dlss")))
}

static AT_PRESENT: AtomicBool = AtomicBool::new(false);

fn is_float(format: DXGI_FORMAT) -> bool {
    matches!(format.0, 1 | 2 | 9 | 10 | 26)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Config {
    pub detect_ratio: f32,
    pub detect_thres: f32,
    pub min_contrast_ratio: f32,
    pub ratio_norm: f32,
    pub contrast_boost: f32,
    pub eps: f32,
    pub sharp_start_y: f32,
    pub sharp_scale_y: f32,
    pub sharp_strength_min: f32,
    pub sharp_strength_scale: f32,
    pub sharp_limit_min: f32,
    pub sharp_limit_scale: f32,
    pub scale: [f32; 2],
    pub dst_norm: [f32; 2],
    pub src_norm: [f32; 2],
    pub size: [u32; 2],
}

impl Config {
    pub(crate) fn words(&self) -> [u32; WORDS] {
        let f = |v: f32| v.to_bits();
        [
            f(self.detect_ratio),
            f(self.detect_thres),
            f(self.min_contrast_ratio),
            f(self.ratio_norm),
            f(self.contrast_boost),
            f(self.eps),
            f(self.sharp_start_y),
            f(self.sharp_scale_y),
            f(self.sharp_strength_min),
            f(self.sharp_strength_scale),
            f(self.sharp_limit_min),
            f(self.sharp_limit_scale),
            f(self.scale[0]),
            f(self.scale[1]),
            f(self.dst_norm[0]),
            f(self.dst_norm[1]),
            f(self.src_norm[0]),
            f(self.src_norm[1]),
            0,
            0,
            self.size[0],
            self.size[1],
            0,
            0,
            self.size[0],
            self.size[1],
            0,
            0,
        ]
    }
}

pub(crate) fn config(
    sharpness: f32,
    size: [u32; 2],
    texture: [u32; 2],
    hdr: bool,
) -> Option<Config> {
    if size.contains(&0) || texture.contains(&0) {
        return None;
    }
    let sharpness = sharpness.clamp(0.0, MAX);
    let slider = sharpness - 0.5;
    let max_scale = if slider >= 0.0 { 1.25 } else { 1.75 };
    let min_scale = if slider >= 0.0 { 1.25 } else { 1.0 };
    let limit_scale = if slider >= 0.0 { 1.25 } else { 1.0 };
    let detect_ratio = 2.0 * 1127.0 / 1024.0;
    let (
        detect_thres,
        min_contrast,
        max_contrast,
        strength_min,
        strength_max,
        limit_min,
        limit_max,
        start_y,
        end_y,
    ) = if hdr {
        (
            32.0 / 1024.0,
            1.5f32,
            5.0f32,
            (0.4 + slider * min_scale * 1.1f32).max(0.0),
            2.2 + slider * max_scale * 1.8,
            (0.10 + slider * limit_scale * 0.28f32).max(0.06),
            0.6 + slider * limit_scale * 0.6,
            0.3f32,
            0.5f32,
        )
    } else {
        (
            64.0 / 1024.0,
            2.0,
            10.0,
            (0.4 + slider * min_scale * 1.2f32).max(0.0),
            1.6 + slider * max_scale * 1.8,
            (0.14 + slider * limit_scale * 0.32f32).max(0.1),
            0.5 + slider * limit_scale * 0.6,
            0.45,
            0.9,
        )
    };
    let norm = [1.0 / texture[0] as f32, 1.0 / texture[1] as f32];
    Some(Config {
        detect_ratio,
        detect_thres,
        min_contrast_ratio: min_contrast,
        ratio_norm: 1.0 / (max_contrast - min_contrast),
        contrast_boost: 1.0,
        eps: 1.0 / 255.0,
        sharp_start_y: start_y,
        sharp_scale_y: 1.0 / (end_y - start_y),
        sharp_strength_min: strength_min,
        sharp_strength_scale: strength_max - strength_min,
        sharp_limit_min: limit_min,
        sharp_limit_scale: limit_max - limit_min,
        scale: [1.0, 1.0],
        dst_norm: norm,
        src_norm: norm,
        size,
    })
}

fn source(hdr: bool) -> String {
    let main = MAIN
        .replacen("#include \"NIS_Scaler.h\"", SCALER, 1)
        .replacen(
            "[numthreads(NIS_THREAD_GROUP_SIZE, 1, 1)]",
            "[RootSignature(LEILA_NIS_RS)]\n[numthreads(NIS_THREAD_GROUP_SIZE, 1, 1)]",
            1,
        );
    format!(
        "#define NIS_SCALER 0\n#define NIS_HDR_MODE {}\n#define NIS_BLOCK_WIDTH {BLOCK}\n#define NIS_BLOCK_HEIGHT {BLOCK}\n\
         #define NIS_THREAD_GROUP_SIZE {THREADS}\n#define NIS_USE_HALF_PRECISION 0\n#define LEILA_NIS_RS \"{RS}\"\n{main}",
        u32::from(hdr)
    )
}

fn cas_source() -> String {
    format!("#define LEILA_CAS_RS \"{RS}\"\n{CAS}")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Plan {
    pub strength: f32,
    pub hdr: bool,
    pub cas: bool,
    pub read: DXGI_FORMAT,
    pub store: DXGI_FORMAT,
    pub size: [u32; 2],
    pub groups: [u32; 2],
    pub config: Config,
}

impl Plan {
    fn with_cas(&self) -> Option<Plan> {
        (!self.hdr && self.store == DXGI_FORMAT_R8G8B8A8_UNORM).then(|| Plan {
            cas: true,
            groups: self.size.map(|s| s.div_ceil(CAS_GROUP)),
            ..*self
        })
    }

    fn kind(&self) -> usize {
        if self.cas { KIND_CAS } else { usize::from(self.hdr) }
    }

    fn words(&self) -> [u32; WORDS] {
        if !self.cas {
            return self.config.words();
        }
        let mut words = [0; WORDS];
        words[0] = cas_peak(self.strength).to_bits();
        words[1..3].copy_from_slice(&self.size);
        words
    }
}

fn cas_peak(strength: f32) -> f32 {
    let s = strength.clamp(0.0, MAX);
    if s <= 1.0 {
        return -0.2 * s;
    }
    let gain = 4.0 * s;
    -gain / (4.0 + 4.0 * gain)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    Off,
    Unsupported(&'static str),
}

pub(crate) fn plan(
    strength: f32,
    output: &D3D12_RESOURCE_DESC,
    state: u32,
    size: [u32; 2],
    hdr: Option<bool>,
) -> Result<Plan, Skip> {
    if strength.is_nan() || strength <= 0.0 {
        return Err(Skip::Off);
    }
    if output.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || output.MipLevels != 1
        || output.DepthOrArraySize != 1
        || output.SampleDesc.Count != 1
    {
        return Err(Skip::Unsupported(
            "the output is not a plain 2D texture (mips, array or samples)",
        ));
    }
    if output.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0
        || state != D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32
    {
        return Err(Skip::Unsupported(
            "the output is not in the unordered access state",
        ));
    }
    let (Some(read), Some(store)) = (
        crate::upscale_fallback::read_format(output.Format),
        crate::upscale_fallback::store_format(output.Format),
    ) else {
        return Err(Skip::Unsupported(
            "the output's format cannot be written by a shader",
        ));
    };
    let texture = [
        u32::try_from(output.Width).unwrap_or(u32::MAX),
        output.Height,
    ];
    let size = [size[0].min(texture[0]), size[1].min(texture[1])];
    let hdr = hdr.unwrap_or_else(|| is_float(output.Format));
    let config =
        config(strength, size, texture, hdr).ok_or(Skip::Unsupported("an empty output"))?;
    Ok(Plan {
        strength,
        hdr,
        cas: false,
        read,
        store,
        size,
        groups: [size[0].div_ceil(BLOCK), size[1].div_ceil(BLOCK)],
        config,
    })
}

#[derive(Clone)]
struct Pipe {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

enum Built {
    Compiling,
    Ready(Pipe),
    Failed,
}

unsafe impl Send for Built {}

static PIPES: Mutex<[Option<Built>; 3]> = Mutex::new([None, None, None]);

const KIND_CAS: usize = 2;

fn pipe(kind: usize) -> Option<Pipe> {
    let mut pipes = PIPES.lock().unwrap_or_else(|e| e.into_inner());
    match &pipes[kind] {
        Some(Built::Ready(p)) => return Some(p.clone()),
        Some(_) => return None,
        None => {}
    }
    pipes[kind] = Some(Built::Compiling);
    drop(pipes);
    let spawned = std::thread::Builder::new()
        .name("leila-sharpen-compile".into())
        .spawn(move || {
            let made = make(kind);
            let mut pipes = PIPES.lock().unwrap_or_else(|e| e.into_inner());
            pipes[kind] = Some(made.map_or(Built::Failed, Built::Ready));
        });
    if spawned.is_err() {
        PIPES.lock().unwrap_or_else(|e| e.into_inner())[kind] = Some(Built::Failed);
    }
    None
}

fn mode_name(kind: usize) -> &'static str {
    ["NIS SDR", "NIS HDR linear", "CAS"][kind]
}

fn make(kind: usize) -> Option<Pipe> {
    let host = crate::host::host()?;
    let began = std::time::Instant::now();
    let compiled = if kind == KIND_CAS {
        crate::hlsl::compile_compute_by("CAS sharpen", &cas_source())
    } else {
        crate::hlsl::compile_compute_by("NIS sharpen", &source(kind == 1))
    };
    let ms = began.elapsed().as_secs_f64() * 1000.0;
    let (code, compiler) = match compiled {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, ms, mode = mode_name(kind), "{SWITCH}: the sharpen shader did not compile; no sharpening");
            return None;
        }
    };
    let made = unsafe {
        host.device
            .CreateRootSignature::<ID3D12RootSignature>(0, &code)
            .and_then(|root| {
                let pso = host
                    .device
                    .CreateComputePipelineState::<ID3D12PipelineState>(
                        &D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::transmute_copy(&root),
                            CS: D3D12_SHADER_BYTECODE {
                                pShaderBytecode: code.as_ptr().cast(),
                                BytecodeLength: code.len(),
                            },
                            ..Default::default()
                        },
                    )?;
                Ok(Pipe { root, pso })
            })
    };
    match made {
        Ok(p) => {
            tracing::info!(
                compiler = match compiler {
                    crate::hlsl::Compiler::System => "D3DCompile cs_5_1",
                    crate::hlsl::Compiler::Dxc => "DXC cs_6_0",
                },
                ms = format_args!("{ms:.0}"),
                bytes = code.len(),
                mode = mode_name(kind),
                "{SWITCH}: sharpen shader compiled; upscalings are sharpened from now on"
            );
            Some(p)
        }
        Err(e) => {
            tracing::warn!(error = %e, mode = mode_name(kind), "{SWITCH}: the sharpen pipeline was not made; no sharpening");
            None
        }
    }
}

const RING: u32 = 32;

struct Pass {
    views: ID3D12DescriptorHeap,
    step: u32,
    next: u32,
    copy: Option<(ID3D12Resource, (u64, u32, i32))>,
    shown: Vec<ID3D12Resource>,
    shown_key: (u64, u32, i32),
    shown_next: usize,
}

const SHOWN: usize = 3;

unsafe impl Send for Pass {}

static PASS: Mutex<Option<Pass>> = Mutex::new(None);
static SHARPENED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn after_dlss(
    list: &crate::host::HostList,
    output: &ID3D12Resource,
    state: u32,
    size: [u32; 2],
) -> bool {
    let strength = strength();
    if strength <= 0.0 || AT_PRESENT.load(Relaxed) {
        return false;
    }
    let desc = unsafe { output.GetDesc() };
    let plan = match plan(strength, &desc, state, size, hdr_switch()) {
        Ok(p) => p,
        Err(Skip::Off) => return false,
        Err(Skip::Unsupported(why)) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    format = desc.Format.0,
                    "{SWITCH}: the DLSS output is not sharpened: {why}"
                )
            });
            return false;
        }
    };
    static ANNOUNCED: std::sync::Once = std::sync::Once::new();
    ANNOUNCED.call_once(|| {
        tracing::info!(
            strength = plan.strength,
            format = desc.Format.0,
            mode = mode_name(plan.kind()),
            size = ?plan.size,
            "{SWITCH}: NIS NVSharpen on the DLSS output, in the title's list right after the DLSS evaluation (before tone mapping, the interface and frame generation's tags); compiling the shader"
        );
    });
    let Some(pipe) = pipe(plan.kind()) else {
        return false;
    };
    let Some(host) = crate::host::host() else {
        return false;
    };
    let recorded = record(host, list, output, &desc, &plan, &pipe);
    if recorded {
        let n = SHARPENED.fetch_add(1, Relaxed) + 1;
        if n == 1 {
            tracing::info!(
                strength = plan.strength,
                mode = mode_name(plan.kind()),
                "{SWITCH}: first upscaling sharpened"
            );
        }
    }
    recorded
}

fn record(
    host: &crate::host::Host,
    list: &crate::host::HostList,
    output: &ID3D12Resource,
    desc: &D3D12_RESOURCE_DESC,
    plan: &Plan,
    pipe: &Pipe,
) -> bool {
    let mut pass = PASS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = ready(host, &mut pass) else { return false };
    let key = (desc.Width, desc.Height, desc.Format.0);
    if p.copy.as_ref().is_none_or(|(_, k)| *k != key) {
        p.copy = None;
        let copy_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: desc.Width,
            Height: desc.Height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut made: Option<ID3D12Resource> = None;
        let result = unsafe {
            host.device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &copy_desc,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut made,
            )
        };
        match (result, made) {
            (Ok(()), Some(texture)) => {
                tracing::info!(
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "{SWITCH}: sharpen copy texture made"
                );
                p.copy = Some((texture, key));
            }
            (result, _) => {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| tracing::warn!(error = ?result.err(), "{SWITCH}: the sharpen copy texture was not made; no sharpening"));
                return false;
            }
        }
    }
    let Some((copy, _)) = p.copy.clone() else {
        return false;
    };
    let copy = &copy;
    let l = &list.list;
    list.keep(copy);
    use crate::host::transition;
    let (uav, source, dest, read) = (
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    );
    unsafe {
        l.ResourceBarrier(&[
            transition(output, uav, source),
            transition(copy, read, dest),
        ]);
        l.CopyTextureRegion(
            &D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(copy),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            },
            0,
            0,
            0,
            &D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(output),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            },
            None,
        );
        l.ResourceBarrier(&[
            transition(output, source, uav),
            transition(copy, dest, read),
        ]);
        dispatch(host, l, p, copy, output, plan, pipe);
        l.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::transmute_copy(output),
                }),
            },
        }]);
    }
    true
}

fn ready<'a>(host: &crate::host::Host, pass: &'a mut Option<Pass>) -> Option<&'a mut Pass> {
    if pass.is_none() {
        let made = unsafe {
            host.device
                .CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2 * RING,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
        };
        match made {
            Ok(views) => {
                let step = unsafe {
                    host.device
                        .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                };
                *pass = Some(Pass {
                    views,
                    step,
                    next: 0,
                    copy: None,
                    shown: Vec::new(),
                    shown_key: (0, 0, 0),
                    shown_next: 0,
                });
            }
            Err(e) => {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| tracing::warn!(error = %e, "{SWITCH}: no descriptor heap for the sharpen pass"));
                return None;
            }
        }
    }
    pass.as_mut()
}

unsafe fn dispatch(
    host: &crate::host::Host,
    l: &ID3D12GraphicsCommandList,
    p: &mut Pass,
    source: &ID3D12Resource,
    output: &ID3D12Resource,
    plan: &Plan,
    pipe: &Pipe,
) {
    let slot = p.next % RING;
    p.next = p.next.wrapping_add(1);
    let words = plan.words();
    unsafe {
        let cpu = p.views.GetCPUDescriptorHandleForHeapStart();
        let gpu = p.views.GetGPUDescriptorHandleForHeapStart();
        let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu.ptr + ((2 * slot + i) * p.step) as usize,
        };
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: plan.read,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        host.device
            .CreateShaderResourceView(source, Some(&srv), at(0));
        let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: plan.store,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV::default(),
            },
        };
        host.device
            .CreateUnorderedAccessView(output, None, Some(&uav_desc), at(1));
        l.SetDescriptorHeaps(&[Some(p.views.clone())]);
        l.SetComputeRootSignature(&pipe.root);
        l.SetPipelineState(&pipe.pso);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(
            1,
            D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: gpu.ptr + u64::from(2 * slot * p.step),
            },
        );
        l.Dispatch(plan.groups[0], plan.groups[1], 1);
    }
}

pub(crate) fn at_present(
    host: &crate::host::Host,
    list: &crate::host::HostList,
    base: &ID3D12Resource,
    state: D3D12_RESOURCE_STATES,
    video: bool,
) -> Option<(ID3D12Resource, D3D12_RESOURCE_STATES)> {
    let strength = strength();
    let shown = (strength > 0.0 && at_present_on() && !video && crate::streamline::upscaled_lately().is_some())
        .then(|| sharpen_plane(host, list, base, state, strength))
        .flatten();
    if shown.is_some() {
        AT_PRESENT.store(true, Relaxed);
    } else if strength <= 0.0 || !at_present_on() {
        AT_PRESENT.store(false, Relaxed);
    }
    shown
}

fn sharpen_plane(
    host: &crate::host::Host,
    list: &crate::host::HostList,
    base: &ID3D12Resource,
    state: D3D12_RESOURCE_STATES,
    strength: f32,
) -> Option<(ID3D12Resource, D3D12_RESOURCE_STATES)> {
    use crate::host::transition;
    let (uav, read, shown_state) = (
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    );
    let desc = unsafe { base.GetDesc() };
    let size = [u32::try_from(desc.Width).ok()?, desc.Height];
    let ours = D3D12_RESOURCE_DESC {
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        Alignment: 0,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        ..desc
    };
    let plan = match plan(strength, &ours, uav.0 as u32, size, None) {
        Ok(p) => p,
        Err(Skip::Off) => return None,
        Err(Skip::Unsupported(why)) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(format = desc.Format.0, "{SWITCH}: the presented scene is not sharpened, DLSS's output is: {why}"));
            return None;
        }
    };
    let cas = sharpener().then(|| plan.with_cas()).flatten();
    let cas = cas.and_then(|cas| pipe(cas.kind()).map(|made| (cas, made)));
    let (plan, pipe) = match cas {
        Some(cas) => cas,
        None => {
            let pipe = pipe(plan.kind())?;
            (plan, pipe)
        }
    };
    let mut pass = PASS.lock().unwrap_or_else(|e| e.into_inner());
    let p = ready(host, &mut pass)?;
    p.copy = None;
    let key = (desc.Width, desc.Height, desc.Format.0);
    if p.shown.len() != SHOWN || p.shown_key != key {
        p.shown.clear();
        p.shown_key = key;
        for _ in 0..SHOWN {
            let mut made: Option<ID3D12Resource> = None;
            let result = unsafe {
                host.device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &ours,
                    shown_state,
                    None,
                    &mut made,
                )
            };
            match (result, made) {
                (Ok(()), Some(texture)) => p.shown.push(texture),
                (result, _) => {
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| tracing::warn!(error = ?result.err(), "{SWITCH}: the sharpened plane's texture was not made"));
                    p.shown.clear();
                    return None;
                }
            }
        }
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            textures = SHOWN,
            strength,
            mode = mode_name(plan.kind()),
            "{SWITCH}: sharpening the presented scene plane (after the title's tone mapping, before the interface)"
        );
    }
    let shown = p.shown.get(p.shown_next % SHOWN)?.clone();
    p.shown_next = p.shown_next.wrapping_add(1);
    list.keep(&shown);
    list.keep(base);
    let l = &list.list;
    let change = !state.contains(read);
    unsafe {
        let mut before = vec![transition(&shown, shown_state, uav)];
        let mut after = vec![transition(&shown, uav, shown_state)];
        if change {
            before.push(transition(base, state, read));
            after.push(transition(base, read, state));
        }
        l.ResourceBarrier(&before);
        dispatch(host, l, p, base, &shown, &plan, &pipe);
        l.ResourceBarrier(&after);
    }
    Some((shown, shown_state))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    fn texture(format: DXGI_FORMAT) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        }
    }

    const UAV: u32 = D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32;

    #[test]
    fn the_switch_is_a_clamped_float_and_junk_is_off() {
        assert_eq!(parse("0.35"), 0.35);
        assert_eq!(parse(" 1 "), 1.0);
        assert_eq!(parse("2"), 2.0);
        assert_eq!(parse("3"), MAX);
        assert_eq!(parse("-1"), 0.0);
        assert_eq!(parse(""), 0.0);
        assert_eq!(parse("on"), 0.0);
        assert_eq!(parse("NaN"), 0.0);
        assert_eq!(parse("inf"), 0.0);
    }

    #[test]
    fn the_middle_matches_nis_config() {
        let c = config(0.5, [1920, 1080], [1920, 1080], false).unwrap();
        assert!(close(c.detect_ratio, 2.201_171_9));
        assert!(close(c.detect_thres, 0.0625));
        assert!(close(c.min_contrast_ratio, 2.0));
        assert!(close(c.ratio_norm, 0.125));
        assert!(close(c.contrast_boost, 1.0));
        assert!(close(c.eps, 1.0 / 255.0));
        assert!(close(c.sharp_start_y, 0.45));
        assert!(close(c.sharp_scale_y, 1.0 / 0.45));
        assert!(close(c.sharp_strength_min, 0.4));
        assert!(close(c.sharp_strength_scale, 1.2));
        assert!(close(c.sharp_limit_min, 0.14));
        assert!(close(c.sharp_limit_scale, 0.36));
        assert_eq!(c.scale, [1.0, 1.0]);
        assert!(close(c.src_norm[0], 1.0 / 1920.0) && close(c.dst_norm[1], 1.0 / 1080.0));
        let h = config(0.5, [1920, 1080], [1920, 1080], true).unwrap();
        assert!(close(h.detect_thres, 32.0 / 1024.0));
        assert!(close(h.min_contrast_ratio, 1.5));
        assert!(close(h.ratio_norm, 1.0 / 3.5));
        assert!(close(h.sharp_start_y, 0.3));
        assert!(close(h.sharp_scale_y, 5.0));
        assert!(close(h.sharp_strength_min, 0.4));
        assert!(close(h.sharp_strength_scale, 1.8));
        assert!(close(h.sharp_limit_min, 0.10));
        assert!(close(h.sharp_limit_scale, 0.5));
    }

    #[test]
    fn the_ends_of_the_slider() {
        let lo = config(0.0, [8, 8], [8, 8], false).unwrap();
        assert!(close(lo.sharp_strength_min, 0.0));
        assert!(close(lo.sharp_strength_scale, 0.025));
        assert!(close(lo.sharp_limit_min, 0.1));
        assert!(close(lo.sharp_limit_scale, 0.1));
        let hi = config(1.0, [8, 8], [8, 8], false).unwrap();
        assert!(close(hi.sharp_strength_min, 1.15));
        assert!(close(hi.sharp_strength_scale, 2.725 - 1.15));
        assert!(close(hi.sharp_limit_min, 0.34));
        assert!(close(hi.sharp_limit_scale, 0.875 - 0.34));
        let top = config(MAX, [8, 8], [8, 8], false).unwrap();
        assert!(close(top.sharp_strength_min, 0.4 + 1.5 * 1.25 * 1.2));
        assert!(close(top.sharp_strength_scale, (1.6 + 1.5 * 1.25 * 1.8) - (0.4 + 1.5 * 1.25 * 1.2)));
        assert_eq!(config(7.0, [8, 8], [8, 8], false), Some(top));
        let mut strengths = [0.0, 0.2, 0.35, 0.5, 0.7, 1.0, 1.5, MAX]
            .map(|s| config(s, [8, 8], [8, 8], true).unwrap().sharp_strength_min);
        let sorted = strengths;
        strengths.sort_by(f32::total_cmp);
        assert_eq!(strengths, sorted, "stronger values sharpen more");
        assert_eq!(config(0.5, [0, 8], [8, 8], false), None);
    }

    #[test]
    fn cas_is_asked_by_name_and_takes_8_bit_planes() {
        assert!(is_cas("cas") && is_cas(" CAS "));
        assert!(!is_cas("nis") && !is_cas(""));
        assert_eq!(cas_peak(0.0), 0.0);
        assert!(close(cas_peak(0.625), -1.0 / 8.0));
        assert!(close(cas_peak(1.0), -1.0 / 5.0));
        assert!(close(cas_peak(1.5), -6.0 / 28.0));
        assert!(close(cas_peak(MAX), -2.0 / 9.0));
        assert!(cas_peak(9.0) > -0.25 && cas_peak(1.1) < cas_peak(1.0));
        let nis = plan(0.5, &texture(DXGI_FORMAT_R8G8B8A8_UNORM), UAV, [1920, 1080], None).unwrap();
        assert_eq!(nis.kind(), 0);
        let cas = nis.with_cas().unwrap();
        assert_eq!((cas.kind(), cas.groups), (KIND_CAS, [240, 135]));
        assert_eq!(cas.words()[..4], [(-0.1f32).to_bits(), 1920, 1080, 0]);
        for other in [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R10G10B10A2_UNORM] {
            assert!(plan(0.5, &texture(other), UAV, [1920, 1080], None).unwrap().with_cas().is_none());
        }
    }

    #[test]
    fn cas_compiles() {
        if let Err((e, messages)) = crate::hlsl::system_compile("CAS sharpen", &cas_source()) {
            panic!("{e}: {messages}");
        }
    }

    #[test]
    fn the_words_follow_the_constant_buffer() {
        let c = config(0.5, [1600, 900], [1920, 1080], false).unwrap();
        let w = c.words();
        assert_eq!(w.len(), 28);
        assert_eq!(f32::from_bits(w[0]), c.detect_ratio);
        assert_eq!(f32::from_bits(w[7]), c.sharp_scale_y);
        assert_eq!(f32::from_bits(w[11]), c.sharp_limit_scale);
        assert_eq!(f32::from_bits(w[16]), 1.0 / 1920.0);
        assert_eq!(&w[18..26], &[0, 0, 1600, 900, 0, 0, 1600, 900]);
        let cb = &MAIN[MAIN.find("cbuffer cb").unwrap()..];
        let cb = &cb[..cb.find("};").unwrap()];
        assert_eq!(cb.matches(';').count(), WORDS);
        assert!(cb.trim_end().ends_with("float reserved1;"));
    }

    #[test]
    fn off_is_not_recorded_and_the_mode_follows_the_format() {
        let float = texture(DXGI_FORMAT_R16G16B16A16_FLOAT);
        assert_eq!(plan(0.0, &float, UAV, [1920, 1080], None), Err(Skip::Off));
        assert_eq!(
            plan(f32::NAN, &float, UAV, [1920, 1080], None),
            Err(Skip::Off)
        );
        let p = plan(0.35, &float, UAV, [1920, 1080], None).unwrap();
        assert!(p.hdr);
        assert_eq!(p.groups, [60, 34]);
        assert_eq!(
            (p.read, p.store),
            (
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                DXGI_FORMAT_R16G16B16A16_FLOAT
            )
        );
        assert!(
            !plan(0.35, &float, UAV, [1920, 1080], Some(false))
                .unwrap()
                .hdr
        );
        let unorm = texture(DXGI_FORMAT_R8G8B8A8_UNORM);
        assert!(!plan(0.35, &unorm, UAV, [1920, 1080], None).unwrap().hdr);
        assert!(
            plan(
                0.35,
                &texture(DXGI_FORMAT_R11G11B10_FLOAT),
                UAV,
                [1920, 1080],
                None
            )
            .unwrap()
            .hdr
        );
        assert_eq!(
            plan(1.0, &float, UAV, [4000, 4000], None).unwrap().size,
            [1920, 1080]
        );
    }

    #[test]
    fn unsupported_outputs_are_skipped() {
        let float = texture(DXGI_FORMAT_R16G16B16A16_FLOAT);
        let unsupported = |r: Result<Plan, Skip>| matches!(r, Err(Skip::Unsupported(_)));
        assert!(unsupported(plan(0.5, &float, 0x40, [1920, 1080], None)));
        assert!(unsupported(plan(
            0.5,
            &D3D12_RESOURCE_DESC {
                MipLevels: 2,
                ..float
            },
            UAV,
            [1920, 1080],
            None
        )));
        assert!(unsupported(plan(
            0.5,
            &D3D12_RESOURCE_DESC {
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..float
            },
            UAV,
            [1920, 1080],
            None
        )));
        assert!(unsupported(plan(
            0.5,
            &texture(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
            UAV,
            [1920, 1080],
            None
        )));
        assert!(unsupported(plan(0.5, &float, UAV, [0, 1080], None)));
    }

    #[test]
    fn the_source_is_assembled_from_the_sdk() {
        for hdr in [false, true] {
            let s = source(hdr);
            assert!(!s.contains("#include"));
            assert!(s.contains("void NVSharpen(NVU2 blockIdx, NVU threadIdx)"));
            assert!(s.contains(
                "[RootSignature(LEILA_NIS_RS)]\n[numthreads(NIS_THREAD_GROUP_SIZE, 1, 1)]"
            ));
            assert!(s.starts_with("#define NIS_SCALER 0\n"));
            assert!(s.contains(&format!("#define NIS_HDR_MODE {}\n", u32::from(hdr))));
        }
        assert!(
            SCALER.contains("NVIDIA Image Scaling SDK  - v1.0.3")
                && SCALER.contains("The MIT License")
        );
    }

    #[test]
    fn both_modes_compile() {
        for hdr in [false, true] {
            match crate::hlsl::system_compile("NIS sharpen", &source(hdr)) {
                Ok(code) => assert_eq!(&code[..4], b"DXBC"),
                Err((e, messages)) => panic!("hdr={hdr}: {e}: {messages}"),
            }
        }
    }
}
