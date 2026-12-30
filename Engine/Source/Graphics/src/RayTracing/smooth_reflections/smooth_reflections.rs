use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::{HostList, transition};
use crate::object::This;
use crate::ray_regen::{self, Camera, RADIANCE_DWORD, Shape};
use crate::reflection::{self, HIT_DWORD, Pass};

const SOURCE: &str = include_str!("smooth_reflections.hlsl");

const MASK_DWORD: u32 = 32;
const NORMALS_DWORD: u32 = 48;

static ASKED: AtomicBool = AtomicBool::new(false);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static CLEANED: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
static LAST_RUN: AtomicU64 = AtomicU64::new(0);
static LAST_WHY: Mutex<String> = Mutex::new(String::new());
static TEXTURES: Mutex<Option<Arc<Textures>>> = Mutex::new(None);
static RAYS: Mutex<Option<Rays>> = Mutex::new(None);

struct Rays {
    frame: u64,
    title: usize,
    copy: Arc<crate::resource::HostTexture>,
}

const RAY_STEPS: [&str; 2] = ["7168dd781ca7efb9", "fd8393c7f4e0e3da"];
const RAY_NORMALS_DWORD: u32 = 64;

pub(crate) fn rays_step(hash: &str) -> bool {
    RAY_STEPS.contains(&hash)
}

pub(crate) fn rays(table: u64) {
    let shown = ray_regen::shown_texture(crate::descriptor::view(table + u64::from(RAY_NORMALS_DWORD) * 4), "normals");
    *RAYS.lock().unwrap_or_else(|e| e.into_inner()) = shown
        .ok()
        .map(|(title, copy, _)| Rays { frame: crate::queue::presented() + 1, title: title.get() as usize, copy });
}

pub fn ask(on: bool) {
    let was = ASKED.swap(on, Relaxed);
    if was != on {
        tracing::info!(
            cleaned = CLEANED.load(Relaxed),
            left = LEFT.load(Relaxed),
            "smoother reflections: {}",
            if on { "on" } else { "off" }
        );
    }
    if !on {
        *TEXTURES.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *RAYS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        ray_regen::let_go();
    }
}

pub(crate) fn active() -> bool {
    crate::queues::private_use(
        ASKED.load(Relaxed) && !GIVEN_UP.load(Relaxed) && !crate::rr::ready() && !crate::rrraw::armed(),
    )
}

pub fn status() -> Option<&'static str> {
    if !ASKED.load(Relaxed) {
        None
    } else if GIVEN_UP.load(Relaxed) {
        Some("status.smooth_reflections_refused")
    } else if crate::rr::ready() || crate::rrraw::armed() {
        Some("status.smooth_reflections_rr")
    } else if crate::ray_regen::active() {
        Some("status.smooth_reflections_regen")
    } else {
        None
    }
}

fn left(why: &str) {
    LEFT.fetch_add(1, Relaxed);
    let mut last = LAST_WHY.lock().unwrap_or_else(|e| e.into_inner());
    if *last != why {
        tracing::warn!(
            cleaned = CLEANED.load(Relaxed),
            left = LEFT.load(Relaxed),
            "smoother reflections: {why}; the title's reflections are left as they are"
        );
        why.clone_into(&mut last);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    size: [u32; 2],
    full: [u32; 2],
    proj: [f32; 4],
    projw: [f32; 2],
    flags: u32,
    frame: u32,
    to_world: [[f32; 4]; 3],
    moved: [f32; 4],
    before: [[f32; 4]; 3],
    before_proj: [f32; 4],
    vectors_scale: [f32; 2],
    pad: [u32; 2],
}
const CONSTANTS: u32 = 48;
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);
const PREVIOUS: u32 = 1;
const VECTORS: u32 = 2;
const OWN_NORMALS: u32 = 4;

impl Constants {
    fn new(size: [u32; 2], full: [u32; 2], now: &Camera, before: Option<&Camera>, frame: u32) -> Constants {
        let p = &now.projection;
        let was = before.unwrap_or(now);
        let (a, b) = (now.position(), was.position());
        let q = &was.projection;
        Constants {
            size,
            full,
            proj: [p[0][0], p[1][1], p[2][2], p[3][2]],
            projw: [p[2][3], p[3][3]],
            flags: if before.is_some() { PREVIOUS } else { 0 },
            frame,
            to_world: [now.to_world[0], now.to_world[1], now.to_world[2]],
            moved: [a[0] - b[0], a[1] - b[1], a[2] - b[2], 0.0],
            before: [was.to_view[0], was.to_view[1], was.to_view[2]],
            before_proj: [q[0][0], q[1][1], q[2][3], q[3][3]],
            ..Constants::default()
        }
    }
}

const SRVS: u32 = 10;
const SLOTS: u32 = 13;
const TABLES: u32 = 128;

struct Shared {
    root: ID3D12RootSignature,
    pipelines: [ID3D12PipelineState; 2],
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device, SOURCE)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device, source: &str) -> Result<Shared, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, SLOTS - SRVS, SRVS),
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
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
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
                    NumDescriptors: SLOTS * TABLES,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its heap ({e})"))?;
            (root, views)
        };
        let pipeline = |pass: usize| -> Result<ID3D12PipelineState, String> {
            let source = format!("#define PASS {pass}\n{source}");
            let code = crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .map_err(|e| format!("its pass {pass} did not compile ({e})"))?;
            unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .map_err(|e| format!("its pass {pass}'s pipeline ({e})"))
        };
        let pipelines = [pipeline(0)?, pipeline(1)?];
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

    fn table(
        &self,
        device: &ID3D12Device,
        srvs: [(Option<&ID3D12Resource>, DXGI_FORMAT); SRVS as usize],
        uavs: [(Option<&ID3D12Resource>, DXGI_FORMAT); (SLOTS - SRVS) as usize],
    ) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let slot = self.next.fetch_add(1, Relaxed) % TABLES * SLOTS;
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + ((slot + at) * self.step) as usize };
        for (k, (resource, format)) in srvs.into_iter().enumerate() {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            unsafe { device.CreateShaderResourceView(resource, Some(&desc), cpu(k as u32)) };
        }
        for (k, (resource, format)) in uavs.into_iter().enumerate() {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                },
            };
            unsafe {
                device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), cpu(SRVS + k as u32))
            };
        }
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + u64::from(slot * self.step) }
    }

    fn pass(
        &self,
        l: &ID3D12GraphicsCommandList,
        pass: usize,
        constants: &Constants,
        table: D3D12_GPU_DESCRIPTOR_HANDLE,
    ) {
        unsafe {
            l.SetDescriptorHeaps(&[Some(self.views.clone())]);
            l.SetComputeRootSignature(&self.root);
            l.SetPipelineState(&self.pipelines[pass]);
            l.SetComputeRoot32BitConstants(0, CONSTANTS, std::ptr::from_ref(constants).cast(), 0);
            l.SetComputeRootDescriptorTable(1, table);
            l.Dispatch(constants.size[0].div_ceil(8), constants.size[1].div_ceil(8), 1);
        }
    }
}

const COLOUR: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const GUIDE: DXGI_FORMAT = DXGI_FORMAT_R32G32_UINT;
const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

struct History {
    index: u32,
    frame: u64,
    camera: Option<Camera>,
}

struct Textures {
    size: [u32; 2],
    colour: [ID3D12Resource; 2],
    guide: [ID3D12Resource; 2],
    history: Mutex<History>,
}

unsafe impl Send for Textures {}
unsafe impl Sync for Textures {}

fn texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, REST, None, &mut made) }
        .map_err(|e| format!("a texture of ours could not be made ({e})"))?;
    let made = made.ok_or("a texture of ours could not be made")?;
    crate::hostmem::committed(crate::hostmem::Pool::RayTracing, &heap, &made);
    Ok(made)
}

impl Textures {
    fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Textures, String> {
        Ok(Textures {
            size,
            colour: [texture(device, size, COLOUR)?, texture(device, size, COLOUR)?],
            guide: [texture(device, size, GUIDE)?, texture(device, size, GUIDE)?],
            history: Mutex::new(History { index: 0, frame: 0, camera: None }),
        })
    }

    fn all(&self) -> impl Iterator<Item = &ID3D12Resource> {
        self.colour.iter().chain(&self.guide)
    }
}

fn textures_for(device: &ID3D12Device, size: [u32; 2]) -> Result<Arc<Textures>, String> {
    let mut held = TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = held.as_ref().filter(|t| t.size == size) {
        return Ok(t.clone());
    }
    *held = None;
    let made = Arc::new(Textures::new(device, size).inspect_err(|_| GIVEN_UP.store(true, Relaxed))?);
    tracing::info!(
        size = format_args!("{}x{}", size[0], size[1]),
        kib = u64::from(size[0]) * u64::from(size[1]) * 32 / 1024,
        "smoother reflections: history made"
    );
    *held = Some(made.clone());
    Ok(made)
}

struct Inputs<'a> {
    hit: (&'a ID3D12Resource, DXGI_FORMAT),
    radiance: &'a ID3D12Resource,
    normals: &'a ID3D12Resource,
    depth: (&'a ID3D12Resource, DXGI_FORMAT),
    mask: &'a ID3D12Resource,
    vectors: Option<(&'a ID3D12Resource, DXGI_FORMAT)>,
}

fn record(
    device: &ID3D12Device,
    l: &ID3D12GraphicsCommandList,
    shared: &Shared,
    textures: &Textures,
    turn: usize,
    inputs: &Inputs<'_>,
    constants: &Constants,
    around: impl Fn(bool),
) {
    let was = turn ^ 1;
    let (now_colour, now_guide) = (&textures.colour[turn], &textures.guide[turn]);
    const RADIANCE: DXGI_FORMAT = DXGI_FORMAT_R11G11B10_FLOAT;
    let vectors = inputs.vectors.map_or((None, DXGI_FORMAT_R16G16_FLOAT), |(t, f)| (Some(t), f));
    let first = shared.table(
        device,
        [
            (Some(inputs.hit.0), inputs.hit.1),
            (Some(inputs.radiance), RADIANCE),
            (Some(inputs.normals), DXGI_FORMAT_R8G8B8A8_UNORM),
            (Some(inputs.depth.0), inputs.depth.1),
            (Some(inputs.mask), DXGI_FORMAT_R32_UINT),
            vectors,
            (Some(&textures.colour[was]), COLOUR),
            (Some(&textures.guide[was]), GUIDE),
            (None, COLOUR),
            (None, GUIDE),
        ],
        [(Some(now_colour), COLOUR), (Some(now_guide), GUIDE), (None, RADIANCE)],
    );
    let second = shared.table(
        device,
        [
            (None, inputs.hit.1),
            (None, RADIANCE),
            (None, DXGI_FORMAT_R8G8B8A8_UNORM),
            (None, inputs.depth.1),
            (Some(inputs.mask), DXGI_FORMAT_R32_UINT),
            (None, vectors.1),
            (None, COLOUR),
            (None, GUIDE),
            (Some(now_colour), COLOUR),
            (Some(now_guide), GUIDE),
        ],
        [(None, COLOUR), (None, GUIDE), (Some(inputs.radiance), RADIANCE)],
    );
    let ours = |from, to| [transition(now_colour, from, to), transition(now_guide, from, to)];
    unsafe { l.ResourceBarrier(&ours(REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)) };
    shared.pass(l, 0, constants, first);
    unsafe { l.ResourceBarrier(&ours(D3D12_RESOURCE_STATE_UNORDERED_ACCESS, REST)) };
    around(true);
    shared.pass(l, 1, constants, second);
    around(false);
}

pub(crate) fn before(list: &HostList, table: u64) -> bool {
    let now = crate::queue::presented() + 1;
    if LAST_RUN.load(Relaxed) >= now {
        return false;
    }
    match run(list, table, now) {
        Ok(ran) => {
            CLEANED.fetch_add(u64::from(ran), Relaxed);
            ran
        }
        Err(why) => {
            left(&why);
            false
        }
    }
}

fn check_normals(shape: Shape, full: [u32; 2]) -> bool {
    shape.plain("normals").ok() == Some(full)
        && matches!(DXGI_FORMAT(shape.format), DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS)
}

fn check_mask(shape: Shape, size: [u32; 2]) -> Result<(), String> {
    if shape.plain("ray mask")? != size
        || !matches!(DXGI_FORMAT(shape.format), DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R32_TYPELESS)
    {
        return Err(format!("the ray mask is {}x{} of format {}", shape.width, shape.height, shape.format));
    }
    Ok(())
}

fn run(list: &HostList, table: u64, now: u64) -> Result<bool, String> {
    let view_at = |dword: u32| crate::descriptor::view(table + u64::from(dword) * 4);
    let (hit_title, hit, hit_srv) = ray_regen::shown_texture(view_at(HIT_DWORD), "hit distance")?;
    let (radiance_title, radiance, radiance_srv) = ray_regen::shown_texture(view_at(RADIANCE_DWORD), "radiance")?;
    let (mask_title, mask, _) = ray_regen::shown_texture(view_at(MASK_DWORD), "ray mask")?;
    let camera = ray_regen::camera_of(&ray_regen::constants(view_at(Pass::Spatial.camera()))?)?;
    if camera.projection[2][3] > 0.0 {
        return Err("the camera looks along its positive axis".to_owned());
    }
    let hit_format = Pass::Spatial
        .hit_format(unsafe { hit.texture.GetDesc() }, hit_srv)
        .ok_or("the hit distance/PDF is not a mip-zero RG16F input")?;
    if !reflection::shader_view(unsafe { radiance.texture.GetDesc() }, radiance_srv, DXGI_FORMAT_R11G11B10_FLOAT, None)
    {
        return Err("the radiance is not a mip-zero R11G11B10F input".to_owned());
    }
    let size = ray_regen::check_signal(Shape::of(&hit.texture), Shape::of(&radiance.texture))?;
    if radiance.shape() != [1, 1, 1] {
        return Err("the radiance has more than one subresource".to_owned());
    }
    check_mask(Shape::of(&mask.texture), size)?;
    let layout = list
        .layout_stated_here(&radiance, 0)
        .ok_or("the title's barriers in this list do not say the radiance's layout")?;
    if !crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE) {
        return Err(format!("the radiance is in layout {layout}, not one shaders read"));
    }
    ray_regen::readable_here(list, &radiance, "radiance")?;
    ray_regen::readable_here(list, &hit, "hit distance")?;
    ray_regen::readable_here(list, &mask, "ray mask")?;
    let g = ray_regen::gbuffer_for(size, now)?;
    let full = ray_regen::check_gbuffer(
        size,
        Shape::of(&g.normals().1.texture),
        Shape::of(&g.specular().1.texture),
        Shape::of(&g.depth.1.texture),
    )?;
    ray_regen::readable_here(list, &g.depth.1, "depth")?;
    let fits = |copy: &Arc<crate::resource::HostTexture>| {
        check_normals(Shape::of(&copy.texture), full) && ray_regen::readable_here(list, copy, "normals").is_ok()
    };
    let shown = ray_regen::shown_texture(view_at(NORMALS_DWORD), "normals").ok().filter(|(_, copy, _)| fits(copy));
    let own = shown.as_ref().map(|(title, copy, _)| (title.get() as usize, copy.clone())).or_else(|| {
        let noted = RAYS.lock().unwrap_or_else(|e| e.into_inner());
        noted.as_ref().filter(|r| r.frame == now && fits(&r.copy)).map(|r| (r.title, r.copy.clone()))
    });
    if own.is_none() {
        ray_regen::readable_here(list, &g.normals().1, "G-buffer's normals")?;
    }
    let shapes: Vec<(usize, Shape)> = g.targets.iter().map(|(this, copy)| (*this, Shape::of(&copy.texture))).collect();
    let vectors = ray_regen::title_vectors(ray_regen::vectors_named(), &shapes, full)
        .ok()
        .filter(|(slot, _)| ray_regen::readable_here(list, &g.targets[*slot].1, "title's motion vectors").is_ok());
    let depth_format =
        ray_regen::depth_view(unsafe { g.depth.1.texture.GetDesc() }.Format).ok_or("the depth has no depth format")?;
    let host = crate::host::host().ok_or("no host device")?;
    let shared = shared(&host.device).map_err(|why| {
        GIVEN_UP.store(true, Relaxed);
        format!("our passes could not be made: {why}")
    })?;
    let textures = textures_for(&host.device, size)?;
    let mut history = textures.history.lock().unwrap_or_else(|e| e.into_inner());
    if LAST_RUN.fetch_update(Relaxed, Relaxed, |last| (last < now).then_some(now)).is_err() {
        return Ok(false);
    }
    for resource in textures.all() {
        list.private_use(resource, true);
    }
    let before = history.camera.filter(|_| history.frame + 1 == now);
    let mut constants = Constants::new(size, full, &camera, before.as_ref(), history.index);
    if let Some((_, scale)) = &vectors {
        constants.flags |= VECTORS;
        constants.vectors_scale = *scale;
    }
    if own.is_some() {
        constants.flags |= OWN_NORMALS;
    }

    const READ: u32 = 0x40;
    list.uses(hit_title.get(), &hit, READ);
    list.uses(radiance_title.get(), &radiance, 0x8);
    list.uses(mask_title.get(), &mask, READ);
    list.uses(g.depth.0 as This, &g.depth.1, READ);
    match &own {
        Some((title, copy)) => list.uses(*title as This, copy, READ),
        None => list.uses(g.normals().0 as This, &g.normals().1, READ),
    };
    if let Some((slot, _)) = &vectors {
        let (this, copy) = &g.targets[*slot];
        list.uses(*this as This, copy, READ);
    }
    let normals = own.as_ref().map_or(&g.normals().1, |(_, copy)| copy).clone();
    list.hold(Box::new((textures.clone(), g.clone(), hit.clone(), radiance.clone(), mask.clone(), normals.clone())));

    crate::cardzones::own(list, "layer: smoother reflections");
    let ways = crate::barriers::unordered_around(&radiance.texture, layout);
    let inputs = Inputs {
        hit: (&hit.texture, hit_format),
        radiance: &radiance.texture,
        normals: &normals.texture,
        depth: (&g.depth.1.texture, depth_format),
        mask: &mask.texture,
        vectors: vectors.as_ref().map(|(slot, _)| (&g.targets[*slot].1.texture, DXGI_FORMAT(shapes[*slot].1.format))),
    };
    let turn = (history.index & 1) as usize;
    record(&host.device, &list.list, shared, &textures, turn, &inputs, &constants, |there| {
        crate::barriers::record_textures(&list.list, &[ways[usize::from(!there)]]);
    });
    history.index = history.index.wrapping_add(1);
    history.frame = now;
    history.camera = Some(camera);
    let source = match (&shown, &own) {
        (Some(_), _) => "the reflections' own",
        (None, Some(_)) => "the rays' own",
        (None, None) => "the G-buffer's",
    };
    static SAID: Mutex<(&str, u32)> = Mutex::new(("", 0));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.0 != source && said.1 < 8 {
        *said = (source, said.1 + 1);
        tracing::info!(
            signal = format_args!("{}x{}", size[0], size[1]),
            render = format_args!("{}x{}", full[0], full[1]),
            motion = if vectors.is_some() { "the title's" } else { "the camera's" },
            normals = source,
            "smoother reflections: running"
        );
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
