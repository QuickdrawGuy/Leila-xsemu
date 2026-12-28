use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

const SOURCE: &str = include_str!("mvfg.hlsl");

pub(crate) fn retire_history_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_MVFG_RETIRE_HISTORY");
        tracing::info!(on, "mvfg: retire replaced history textures past completion (LEILA_MVFG_RETIRE_HISTORY)");
        on
    })
}

pub(crate) fn scoped_barriers_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_MVFG_SCOPED_BARRIERS");
        tracing::info!(on, "mvfg: resource-scoped UAV barriers (LEILA_MVFG_SCOPED_BARRIERS)");
        on
    })
}

pub(crate) const MOST: u32 = 5;

const LEVELS: usize = 6;

const TABLE: u32 = 16;
const SRVS: u32 = 6;

const TABLES: u32 = 96;

const CONSTANTS: u32 = 16;

const CLEAR: usize = 0;
const PREP: usize = 1;
const KEYS: usize = 2;
const SCATTER: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;
const RESOLVE: usize = 6;
const INTERFACE: usize = 7;
const GUIDES: usize = 8;
const PASSES: usize = 9;

const F_DEPTH_INVERTED: u32 = 1;
const F_HDR: u32 = 2;
const F_SHOW_B: u32 = 4;

fn switches() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let Ok(list) = std::env::var("LEILA_MVFG_OFF") else { return 0 };
        let mut flags = 0;
        for name in list.split(',').map(str::trim) {
            flags |= match name {
                "nogap" => 8,
                "noedge" => 16,
                "noshade" => 32,
                "nocore" => 64,
                "noboth" => 128,
                "mvflip" => 256,
                "nofringe" => 0x8000_0000,
                _ => 0,
            };
        }
        if flags != 0 {
            tracing::info!(flags = format_args!("{flags:#x}"), "MVFG frame generation: rules off by LEILA_MVFG_OFF={list}");
        }
        flags
    })
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    rsz: [u32; 2],
    rsz_a: [u32; 2],
    osz: [u32; 2],
    vscale: [f32; 2],
    vscale_a: [f32; 2],
    t: f32,
    level: u32,
    flags: u32,
    near: f32,
    far: f32,
    pad: u32,
}
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);

pub(crate) struct Frame<'a> {
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub picture: &'a ID3D12Resource,
    pub outputs: &'a [ID3D12Resource],
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
}

struct Shared {
    root: ID3D12RootSignature,
    pipelines: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

fn par_collect<T: Send>(count: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    if count == 0 {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, count);
    if workers == 1 {
        return (0..count).map(&f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<T>>> = (0..count).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Relaxed);
                if i >= count {
                    break;
                }
                let value = f(i);
                *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| slot.into_inner().unwrap_or_else(|e| e.into_inner()).expect("every index ran"))
        .collect()
}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let nvidia = crate::host::host().is_some_and(|h| h.is_discrete_nvidia());
            Shared::new(device, prep_tiled(nvidia, crate::host::on_wine()))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn prep_tiled(nvidia: bool, wine: bool) -> bool {
    cfg!(target_os = "windows") && nvidia && !wine
}

impl Shared {
    fn new(device: &ID3D12Device, tiled: bool) -> Result<Shared, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, TABLE - SRVS, SRVS),
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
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
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let (root, views) = unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("its root signature ({e})"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: TABLE * TABLES,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its heap ({e})"))?;
            (root, views)
        };
        let started = std::time::Instant::now();
        let compiled = par_collect(PASSES, |pass| {
            let prep = if pass == PREP && tiled { "#define PREP_TILED\n" } else { "" };
            let source = format!("#define PASS {pass}\n{prep}{SOURCE}");
            crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .map_err(|e| format!("its pass {pass} did not compile ({e})"))
        });
        let mut pipelines = Vec::with_capacity(PASSES);
        for (pass, code) in compiled.into_iter().enumerate() {
            let code = code?;
            let pso = unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .map_err(|e| format!("its pass {pass}'s pipeline ({e})"))?;
            pipelines.push(pso);
        }
        tracing::info!(
            ms = started.elapsed().as_millis() as u64,
            tiled,
            "MVFG frame generation: {PASSES} passes compiled"
        );
        unsafe {
            Ok(Shared {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                pipelines,
                next: AtomicU32::new(0),
            })
        }
    }
}

struct History {
    picture: ID3D12Resource,
    depth: Option<ID3D12Resource>,
    vectors: Option<ID3D12Resource>,
    render: [u32; 2],
    vectors_scale: [f32; 2],
    valid: bool,
}

pub(crate) struct Context {
    size: [u32; 2],
    format: DXGI_FORMAT,
    render: [u32; 2],
    dilated: ID3D12Resource,
    keys: ID3D12Resource,
    levels: Vec<ID3D12Resource>,
    level_size: Vec<[u32; 2]>,
    history: Mutex<History>,
    pub(crate) memory: u64,
}

unsafe impl Send for Context {}
unsafe impl Sync for Context {}

fn heap_default() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
}

fn make_resource(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES, what: &str) -> Result<ID3D12Resource, String> {
    let host = crate::host::host().ok_or("no host device")?;
    let heap = heap_default();
    let mut made: Option<ID3D12Resource> = None;
    unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }
        .map_err(|e| format!("{what} could not be made ({e})"))?;
    let made = made.ok_or_else(|| format!("{what} could not be made"))?;
    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &made);
    crate::residency::set_resource(&host.device, &made, crate::residency::Priority::Critical);
    Ok(made)
}

fn texture_desc(size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    }
}

const HISTORY_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

fn read_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        other => other,
    }
}

fn write_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match read_format(format) {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

fn keys_desc(elements: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: elements * 4,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn make_levels(render: [u32; 2]) -> Result<(Vec<ID3D12Resource>, Vec<[u32; 2]>), String> {
    let mut levels = Vec::with_capacity(LEVELS + 1);
    let mut sizes = Vec::with_capacity(LEVELS + 1);
    let mut s = render;
    for l in 0..=LEVELS {
        if l > 0 {
            s = [s[0].div_ceil(2).max(1), s[1].div_ceil(2).max(1)];
        }
        let desc = texture_desc(s, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        levels.push(make_resource(&desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "a motion level")?);
        sizes.push(s);
    }
    Ok((levels, sizes))
}

impl Context {
    pub(crate) fn make(size: [u32; 2], format: DXGI_FORMAT, render: [u32; 2]) -> Result<Context, String> {
        let host = crate::host::host().ok_or("no host device")?;
        shared(&host.device)?;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dilated = make_resource(&texture_desc(render, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "the dilated motion")?;
        let elements = u64::from(render[0].max(1)) * u64::from(render[1].max(1));
        let keys = make_resource(&keys_desc(elements), state, "the scatter keys")?;
        let (levels, level_size) = make_levels(render)?;
        let picture = make_resource(&texture_desc(size, format, D3D12_RESOURCE_FLAG_NONE), HISTORY_REST, "the picture before")?;
        let memory = 8 * u64::from(render[0]) * u64::from(render[1]) * 2 + elements * 4 + 4 * u64::from(size[0]) * u64::from(size[1]);
        Ok(Context {
            size,
            format,
            render,
            dilated,
            keys,
            levels,
            level_size,
            history: Mutex::new(History {
                picture,
                depth: None,
                vectors: None,
                render: [0, 0],
                vectors_scale: [0.0, 0.0],
                valid: false,
            }),
            memory,
        })
    }

    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<Vec<ID3D12Resource>, String> {
        let host = crate::host::host().ok_or("no host device")?;
        let device = &host.device;
        let shared = shared(device)?;
        if f.size != self.size || f.format != self.format || f.render[0] > self.render[0] || f.render[1] > self.render[1] {
            return Err(format!(
                "the frame ({}x{} format {}, render {}x{}) does not fit the context",
                f.size[0], f.size[1], f.format.0, f.render[0], f.render[1]
            ));
        }
        let count = f.outputs.len().min(MOST as usize);
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        let like = |r: &ID3D12Resource| {
            let mut d = unsafe { r.GetDesc() };
            d.Alignment = 0;
            d.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            d
        };
        let fits = |ours: &Option<ID3D12Resource>, theirs: &ID3D12Resource| {
            ours.as_ref().is_some_and(|o| {
                let (a, b) = unsafe { (o.GetDesc(), theirs.GetDesc()) };
                (a.Width, a.Height, a.Format) == (b.Width, b.Height, b.Format)
            })
        };
        let mut retired = Vec::new();
        if !fits(&history.depth, f.depth) || !fits(&history.vectors, f.vectors) {
            let next_depth = make_resource(&like(f.depth), HISTORY_REST, "the depth before")?;
            let next_vectors = make_resource(&like(f.vectors), HISTORY_REST, "the motion vectors before")?;
            let h = &mut *history;
            retired = replace_history_pair(&mut h.depth, &mut h.vectors, next_depth, next_vectors);
            h.valid = false;
            if !retire_history_enabled() {
                retired.clear();
            }
        }
        let (Some(depth_a), Some(vectors_a)) = (history.depth.clone(), history.vectors.clone()) else {
            return Err("no copies of the frame before".to_owned());
        };
        let show_b = !history.valid || f.reset;
        let mut flags = switches();
        if f.depth_inverted {
            flags |= F_DEPTH_INVERTED;
        }
        if read_format(f.format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
            flags |= F_HDR;
        }
        if show_b {
            flags |= F_SHOW_B;
        }
        let a_render = if history.valid { history.render } else { f.render };
        let a_scale = if history.valid { history.vectors_scale } else { f.vectors_scale };
        let base = Constants {
            rsz: [f.render[0].max(1), f.render[1].max(1)],
            rsz_a: [a_render[0].max(1), a_render[1].max(1)],
            osz: f.size,
            vscale: f.vectors_scale,
            vscale_a: a_scale,
            t: 0.5,
            level: 0,
            flags,
            near: f.planes[0],
            far: f.planes[1],
            pad: 0,
        };

        let first = shared.next.fetch_add(count as u32, Relaxed);
        let srv = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: read_format(format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            unsafe { device.CreateShaderResourceView(resource, Some(&desc), at) };
        };
        let uav_tex = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), at) };
        };
        let format_of = |r: &ID3D12Resource| {
            unsafe { r.GetDesc() }.Format
        };
        let mut tables = Vec::with_capacity(count);
        for k in 0..count {
            let slot = (first + k as u32) % TABLES * TABLE;
            let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
            srv(&history.picture, f.format, cpu(0));
            srv(f.picture, f.format, cpu(1));
            srv(f.depth, format_of(f.depth), cpu(2));
            srv(f.vectors, format_of(f.vectors), cpu(3));
            srv(&depth_a, format_of(&depth_a), cpu(4));
            srv(&vectors_a, format_of(&vectors_a), cpu(5));
            uav_tex(&self.dilated, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(6));
            let keys = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: self.render[0].max(1) * self.render[1].max(1),
                        ..Default::default()
                    },
                },
            };
            unsafe { device.CreateUnorderedAccessView(&self.keys, None::<&ID3D12Resource>, Some(&keys), cpu(7)) };
            for (l, level) in self.levels.iter().enumerate() {
                uav_tex(level, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(8 + l as u32));
            }
            uav_tex(&f.outputs[k], write_format(f.format), cpu(15));
            tables.push(D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) });
        }

        let groups = |s: [u32; 2]| (s[0].div_ceil(8), s[1].div_ceil(8));
        let all_uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        };
        let scoped = scoped_barriers_enabled();
        let keys = &self.keys;
        let dilated = &self.dilated;
        let levels = &self.levels;
        unsafe {
            let mut barriers = [uav_barrier_for(keys), uav_barrier_for(&levels[0])];
            let mut dispatch = |pass: usize, table: D3D12_GPU_DESCRIPTOR_HANDLE, c: &Constants, size: [u32; 2]| {
                list.SetPipelineState(&shared.pipelines[pass]);
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (c as *const Constants).cast(), 0);
                list.SetComputeRootDescriptorTable(1, table);
                let (x, y) = groups(size);
                list.Dispatch(x, y, 1);
                if scoped {
                    let targets = post_pass_uavs(pass, c.level as usize);
                    if !targets.is_empty() {
                        for (i, target) in targets.iter().enumerate() {
                            barriers[i] = uav_barrier_for(match *target {
                                UavTarget::Dilated => dilated,
                                UavTarget::Keys => keys,
                                UavTarget::Level(l) => &levels[l],
                            });
                        }
                        list.ResourceBarrier(&barriers[..targets.len()]);
                    }
                } else {
                    list.ResourceBarrier(std::slice::from_ref(&all_uav));
                }
            };
            list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            list.SetComputeRootSignature(&shared.root);
            if !show_b {
                dispatch(PREP, tables[0], &base, f.render);
            }
            for (k, &table) in tables.iter().enumerate() {
                let mut c = base;
                c.t = (k + 1) as f32 / (count + 1) as f32;
                if !show_b {
                    dispatch(CLEAR, table, &c, f.render);
                    dispatch(KEYS, table, &c, f.render);
                    dispatch(SCATTER, table, &c, f.render);
                    for l in 0..LEVELS {
                        c.level = l as u32;
                        dispatch(DOWN, table, &c, self.level_size[l + 1]);
                    }
                    for l in (0..LEVELS).rev() {
                        c.level = l as u32;
                        dispatch(UP, table, &c, self.level_size[l]);
                    }
                    c.level = 0;
                }
                dispatch(RESOLVE, table, &c, f.size);
            }
            let copy = |from: &ID3D12Resource, to: &ID3D12Resource| {
                list.ResourceBarrier(&[
                    transition(from, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(to, HISTORY_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(to, from);
                list.ResourceBarrier(&[
                    transition(from, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(to, D3D12_RESOURCE_STATE_COPY_DEST, HISTORY_REST),
                ]);
            };
            copy(f.picture, &history.picture);
            copy(f.depth, &depth_a);
            copy(f.vectors, &vectors_a);
        }
        history.render = f.render;
        history.vectors_scale = f.vectors_scale;
        history.valid = true;
        Ok(retired)
    }
}

pub(crate) struct Guides {
    render: [u32; 2],
    dilated: ID3D12Resource,
    keys: ID3D12Resource,
    levels: Vec<ID3D12Resource>,
    level_size: Vec<[u32; 2]>,
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) memory: u64,
}

unsafe impl Send for Guides {}
unsafe impl Sync for Guides {}

pub(crate) struct Carried<'a> {
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub render: [u32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub depth_inverted: bool,
    pub t: f32,
}

impl Guides {
    pub(crate) fn make(render: [u32; 2]) -> Result<Guides, String> {
        let host = crate::host::host().ok_or("no host device")?;
        shared(&host.device)?;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let elements = u64::from(render[0].max(1)) * u64::from(render[1].max(1));
        let dilated = make_resource(&texture_desc(render, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "the dilated motion")?;
        let keys = make_resource(&keys_desc(elements), state, "the scatter keys")?;
        let (levels, level_size) = make_levels(render)?;
        let depth = make_resource(&texture_desc(render, DXGI_FORMAT_R32_FLOAT, uav), HISTORY_REST, "the carried depth")?;
        let vectors = make_resource(&texture_desc(render, DXGI_FORMAT_R16G16_FLOAT, uav), HISTORY_REST, "the carried motion")?;
        Ok(Guides { render, dilated, keys, levels, level_size, depth, vectors, memory: elements * (8 + 4 + 11 + 4 + 4) })
    }

    pub(crate) fn carry(&self, list: &ID3D12GraphicsCommandList, f: &Carried) -> Result<(), String> {
        let host = crate::host::host().ok_or("no host device")?;
        let device = &host.device;
        let shared = shared(device)?;
        if f.render[0] > self.render[0] || f.render[1] > self.render[1] {
            return Err(format!("the frame's {}x{} does not fit its guides", f.render[0], f.render[1]));
        }
        let mut constants = Constants {
            rsz: [f.render[0].max(1), f.render[1].max(1)],
            rsz_a: [f.render[0].max(1), f.render[1].max(1)],
            osz: f.render,
            vscale: f.vectors_scale,
            vscale_a: f.vectors_scale,
            t: f.t,
            flags: if f.depth_inverted { F_DEPTH_INVERTED } else { 0 },
            near: f.planes[0],
            far: f.planes[1],
            ..Default::default()
        };
        let first = shared.next.fetch_add(2, Relaxed);
        let tables = [0u32, 1].map(|k| {
            let slot = first.wrapping_add(k) % TABLES * TABLE;
            let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
            unsafe {
                for at in 0..SRVS {
                    let from = if at % 2 == 0 { f.depth } else { f.vectors };
                    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: read_format(from.GetDesc().Format),
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                        },
                    };
                    device.CreateShaderResourceView(from, Some(&desc), cpu(at));
                }
                let texture = |resource: &ID3D12Resource, at: u32| {
                    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: resource.GetDesc().Format,
                        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
                    };
                    device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), cpu(at));
                };
                texture(if k == 0 { &self.dilated } else { &self.vectors }, SRVS);
                let keys = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: self.render[0].max(1) * self.render[1].max(1),
                            ..Default::default()
                        },
                    },
                };
                device.CreateUnorderedAccessView(&self.keys, None::<&ID3D12Resource>, Some(&keys), cpu(SRVS + 1));
                for (l, level) in self.levels.iter().enumerate() {
                    texture(level, SRVS + 2 + l as u32);
                }
                texture(&self.depth, TABLE - 1);
            }
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) }
        });
        unsafe {
            let mut pass = |pass: usize, table: usize, level: usize, size: [u32; 2]| {
                constants.level = level as u32;
                list.SetPipelineState(&shared.pipelines[pass]);
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
                list.SetComputeRootDescriptorTable(1, tables[table]);
                list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
                let after: Vec<_> = post_pass_uavs(pass, level)
                    .into_iter()
                    .map(|target| {
                        uav_barrier_for(match target {
                            UavTarget::Dilated => &self.dilated,
                            UavTarget::Keys => &self.keys,
                            UavTarget::Level(l) => &self.levels[l],
                        })
                    })
                    .collect();
                if !after.is_empty() {
                    list.ResourceBarrier(&after);
                }
            };
            list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            list.SetComputeRootSignature(&shared.root);
            pass(PREP, 0, 0, f.render);
            pass(CLEAR, 0, 0, f.render);
            pass(KEYS, 0, 0, f.render);
            pass(SCATTER, 0, 0, f.render);
            for l in 0..LEVELS {
                pass(DOWN, 0, l, self.level_size[l + 1]);
            }
            for l in (0..LEVELS).rev() {
                pass(UP, 0, l, self.level_size[l]);
            }
            let ours = [&self.depth, &self.vectors];
            list.ResourceBarrier(&ours.map(|r| transition(r, HISTORY_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)));
            pass(GUIDES, 1, 0, f.render);
            list.ResourceBarrier(&ours.map(|r| transition(r, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, HISTORY_REST)));
        }
        Ok(())
    }
}

pub(crate) fn interface_ready() -> bool {
    crate::host::host().is_some_and(|host| shared(&host.device).is_ok())
}

pub(crate) fn interface(
    list: &ID3D12GraphicsCommandList,
    picture: &ID3D12Resource,
    hudless: &ID3D12Resource,
    outputs: &[ID3D12Resource],
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<(), String> {
    let host = crate::host::host().ok_or("no host device")?;
    let device = &host.device;
    let shared = shared(device)?;
    let (a, b) = unsafe { (picture.GetDesc(), hudless.GetDesc()) };
    if (a.Width, a.Height) != (b.Width, b.Height) || read_format(a.Format) != read_format(b.Format) {
        return Err(format!(
            "the picture ({}x{} format {}) and the one without the interface ({}x{} format {}) differ",
            a.Width, a.Height, a.Format.0, b.Width, b.Height, b.Format.0
        ));
    }
    if outputs.is_empty() {
        return Ok(());
    }
    let mut flags = 0;
    if read_format(format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
        flags |= F_HDR;
    }
    let constants = Constants { osz: size, flags, ..Default::default() };
    let first = shared.next.fetch_add(outputs.len() as u32, Relaxed);
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: read_format(format),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: write_format(format),
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let mut tables = Vec::with_capacity(outputs.len());
    for (k, output) in outputs.iter().enumerate() {
        let slot = (first + k as u32) % TABLES * TABLE;
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
        unsafe {
            device.CreateShaderResourceView(picture, Some(&srv), cpu(0));
            device.CreateShaderResourceView(hudless, Some(&srv), cpu(1));
            device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&uav), cpu(15));
        }
        tables.push(D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) });
    }
    let all_uav = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    };
    let scoped = scoped_barriers_enabled();
    let output_uavs: Vec<D3D12_RESOURCE_BARRIER> = if scoped { outputs.iter().map(uav_barrier_for).collect() } else { Vec::new() };
    unsafe {
        let barriers: &[D3D12_RESOURCE_BARRIER] =
            if scoped { &output_uavs } else { std::slice::from_ref(&all_uav) };
        list.ResourceBarrier(barriers);
        list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
        list.SetComputeRootSignature(&shared.root);
        list.SetPipelineState(&shared.pipelines[INTERFACE]);
        list.SetComputeRoot32BitConstants(0, CONSTANTS, (&constants as *const Constants).cast(), 0);
        for table in tables {
            list.SetComputeRootDescriptorTable(1, table);
            list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        }
        list.ResourceBarrier(barriers);
    }
    Ok(())
}

fn replace_history_pair<T>(depth: &mut Option<T>, vectors: &mut Option<T>, next_depth: T, next_vectors: T) -> Vec<T> {
    let mut retired = Vec::with_capacity(2);
    if let Some(old) = depth.replace(next_depth) {
        retired.push(old);
    }
    if let Some(old) = vectors.replace(next_vectors) {
        retired.push(old);
    }
    retired
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UavTarget {
    Dilated,
    Keys,
    Level(usize),
}

fn post_pass_uavs(pass: usize, level: usize) -> Vec<UavTarget> {
    match pass {
        PREP => vec![UavTarget::Dilated],
        CLEAR => vec![UavTarget::Keys, UavTarget::Level(0)],
        KEYS => vec![UavTarget::Keys, UavTarget::Dilated],
        SCATTER => vec![UavTarget::Level(0)],
        DOWN if level < LEVELS => vec![UavTarget::Level(level + 1), UavTarget::Level(level)],
        UP if level < LEVELS => vec![UavTarget::Level(level), UavTarget::Level(level + 1)],
        RESOLVE | GUIDES => vec![UavTarget::Keys, UavTarget::Level(0)],
        _ => vec![],
    }
}

fn uav_barrier_for(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prep_tiling_is_native_windows_nvidia_only() {
        assert_eq!(prep_tiled(true, false), cfg!(target_os = "windows"));
        assert!(!prep_tiled(false, false), "other vendors keep direct loads");
        assert!(!prep_tiled(true, true), "Wine keeps direct loads");
    }

    #[test]
    fn parallel_collect_keeps_index_order() {
        assert!(par_collect(0usize, |i| i).is_empty());
        assert_eq!(par_collect(1, |i| i * 3), vec![0]);
        let got = par_collect(8, |i| i * 3 + 1);
        assert_eq!(got, vec![1, 4, 7, 10, 13, 16, 19, 22]);
        let many = par_collect(64, |i| i * i);
        assert_eq!(many, (0..64).map(|i| i * i).collect::<Vec<_>>());
    }

    #[test]
    fn replace_history_pair_returns_prior_entries_for_deferred_retirement() {
        let mut depth = Some("old_depth");
        let mut vectors = Some("old_vectors");
        let retired = replace_history_pair(&mut depth, &mut vectors, "new_depth", "new_vectors");
        assert_eq!(depth, Some("new_depth"));
        assert_eq!(vectors, Some("new_vectors"));
        assert_eq!(retired, vec!["old_depth", "old_vectors"]);

        let mut empty_d = None;
        let mut partial_v = Some("only_vectors");
        let retired = replace_history_pair(&mut empty_d, &mut partial_v, "d2", "v2");
        assert_eq!(retired, vec!["only_vectors"]);
    }

    #[test]
    fn post_pass_uavs_covers_reads_and_writes_without_global_barriers() {
        assert_eq!(post_pass_uavs(PREP, 0), [UavTarget::Dilated]);
        assert_eq!(post_pass_uavs(CLEAR, 0), [UavTarget::Keys, UavTarget::Level(0)]);
        assert_eq!(post_pass_uavs(KEYS, 0), [UavTarget::Keys, UavTarget::Dilated]);
        assert_eq!(post_pass_uavs(SCATTER, 0), [UavTarget::Level(0)]);
        for l in 0..LEVELS {
            assert_eq!(post_pass_uavs(DOWN, l), [UavTarget::Level(l + 1), UavTarget::Level(l)]);
            assert_eq!(post_pass_uavs(UP, l), [UavTarget::Level(l), UavTarget::Level(l + 1)]);
        }
        assert_eq!(post_pass_uavs(RESOLVE, 0), [UavTarget::Keys, UavTarget::Level(0)]);
    }
}
