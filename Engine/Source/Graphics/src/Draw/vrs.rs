use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::host::HostList;
use crate::pipeline::host::HostPipeline;

static ON: AtomicBool = AtomicBool::new(false);
static WIDTH: AtomicU32 = AtomicU32::new(AUTO);
static TRANSITION: AtomicU32 = AtomicU32::new(AUTO);
static EDGE: AtomicU32 = AtomicU32::new(EDGE_2X2);
static SIZES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn sizes() -> ([u64; 2], [u64; 2]) {
    let all = SIZES.load(Relaxed);
    ([all >> 48, all >> 32 & 0xFFFF], [all >> 16 & 0xFFFF, all & 0xFFFF])
}

static GIVEN_UP: OnceLock<String> = OnceLock::new();

const AUTO: u32 = u32::MAX;
pub const EDGE_2X1: u32 = 0;
pub const EDGE_2X2: u32 = 1;
pub const EDGE_4X2: u32 = 2;

const R1X1: u8 = 0x0;
const R2X1: u8 = 0x4;
const R2X2: u8 = 0x5;
const R4X2: u8 = 0x9;

const COMBINERS: [D3D12_SHADING_RATE_COMBINER; 2] =
    [D3D12_SHADING_RATE_COMBINER_PASSTHROUGH, D3D12_SHADING_RATE_COMBINER_MAX];

const DITHER_TILES: f64 = 4.0;

pub fn ask_on(on: bool) {
    ON.store(on, Relaxed);
}

pub fn ask_width(width: Option<f64>) {
    let bits = width.filter(|w| w.is_finite()).map_or(AUTO, |w| (w.clamp(0.3, 0.9) as f32).to_bits());
    WIDTH.store(bits, Relaxed);
}

pub fn ask_transition(band: Option<f64>) {
    let bits = band.filter(|b| b.is_finite()).map_or(AUTO, |b| (b.clamp(0.0, 0.25) as f32).to_bits());
    TRANSITION.store(bits, Relaxed);
}

pub fn ask_edge(edge: Option<u32>) {
    EDGE.store(edge.filter(|&e| e <= EDGE_4X2).unwrap_or(EDGE_2X2), Relaxed);
}

pub fn render_size_is(render: (i32, i32), output: (i32, i32)) {
    let side = |v: i32| u64::from(v.clamp(0, 0xFFFF) as u16);
    SIZES.store(side(render.0) << 48 | side(render.1) << 32 | side(output.0) << 16 | side(output.1), Relaxed);
}

fn clearly_wider(width: u32, height: u32) -> bool {
    u64::from(width) * 9 * 100 > u64::from(height) * 16 * 102
}

fn aspect_ok(width: u32, height: u32, any_aspect: bool) -> bool {
    width > 0 && height > 0 && (clearly_wider(width, height) || any_aspect)
}

pub fn ultrawide() -> bool {
    let (width, height) = crate::host::output_size();
    clearly_wider(width, height)
}

fn any_aspect() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_any_aspect(std::env::var("LEILA_FOVEATION_ANY_ASPECT").ok().as_deref()))
}

fn parse_any_aspect(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
    })
}

pub fn offered() -> bool {
    offered_for(ultrawide(), any_aspect())
}

fn offered_for(ultrawide: bool, any_aspect: bool) -> bool {
    ultrawide || any_aspect
}

fn auto_width_to(width: u32, height: u32, most: f64) -> f64 {
    (0.85 * (16.0 / 9.0) / (f64::from(width) / f64::from(height.max(1)))).clamp(0.40, most)
}

fn auto_width(width: u32, height: u32) -> f64 {
    auto_width_to(width, height, 0.80)
}

fn auto_width_any(width: u32, height: u32) -> f64 {
    auto_width_to(width, height, 0.70)
}

fn auto_sharp(width: u32, height: u32, any_aspect: bool) -> f64 {
    if any_aspect && !clearly_wider(width, height) { auto_width_any(width, height) } else { auto_width(width, height) }
}

fn edge_rate(edge: u32, more: bool) -> u8 {
    match edge {
        EDGE_2X1 => R2X1,
        EDGE_4X2 if more => R4X2,
        _ => R2X2,
    }
}

fn steps(edge: u8) -> &'static [u8] {
    const ALL: [u8; 4] = [R1X1, R2X1, R2X2, R4X2];
    let last = ALL.iter().position(|&r| r == edge).unwrap_or(2).max(1);
    &ALL[..=last]
}

fn starts(width: u32, sharp: f64, band: f64, steps: usize) -> Vec<f64> {
    let w = f64::from(width);
    let (sharp_end, band) = (sharp * w / 2.0, band * w);
    let n = steps - 1;
    (0..n)
        .map(|k| if n == 1 { sharp_end + band } else { sharp_end + band * k as f64 / (n - 1) as f64 })
        .collect()
}

fn threshold(col: u32, row: u32) -> f64 {
    (f64::from((5 * row + 3 * col) % 8) + 0.5) / 8.0
}

fn rates(width: u32, height: u32, tile: u32, sharp: f64, band: f64, edge: u8) -> Vec<u8> {
    let steps = steps(edge);
    let starts = starts(width, sharp, band, steps.len());
    let centre = f64::from(width) / 2.0;
    let (cols, rows) = (width.div_ceil(tile), height.div_ceil(tile));
    let mut out = Vec::with_capacity((cols * rows) as usize);
    for r in 0..rows {
        for c in 0..cols {
            let x0 = f64::from(c * tile);
            let x1 = f64::from(((c + 1) * tile).min(width));
            let near = (x0 - centre).max(centre - x1).max(0.0);
            let level = starts.iter().filter(|&&s| near >= s).count();
            let mut rate = steps[level];
            if level > 0 && band > 0.0 {
                let start = starts[level - 1];
                let zone = (DITHER_TILES * f64::from(tile)).min(starts.get(level).unwrap_or(&centre) - start);
                if zone > 0.0 && (near - start) / zone < threshold(c.min(cols - 1 - c), r) {
                    rate = steps[level - 1];
                }
            }
            out.push(rate);
        }
    }
    out
}

fn saved(rates: &[u8]) -> f64 {
    let invocations: f64 = rates
        .iter()
        .map(|&r| match r {
            R2X1 => 0.5,
            R2X2 => 0.25,
            R4X2 => 0.125,
            _ => 1.0,
        })
        .sum();
    1.0 - invocations / rates.len().max(1) as f64
}

#[derive(Clone, Copy)]
struct Caps {
    tile: u32,
    more: bool,
}

fn caps() -> Option<Caps> {
    static CAPS: OnceLock<Option<Caps>> = OnceLock::new();
    if let Some(c) = CAPS.get() {
        return *c;
    }
    let host = crate::host::host()?;
    *CAPS.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        let asked = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, (&raw mut o).cast(), size_of_val(&o) as u32)
        };
        let tile = o.ShadingRateImageTileSize;
        let ok = asked.is_ok() && o.VariableShadingRateTier.0 >= D3D12_VARIABLE_SHADING_RATE_TIER_2.0 && (1..=64).contains(&tile);
        if ok {
            tracing::info!(
                tile,
                additional_rates = o.AdditionalShadingRatesSupported.as_bool(),
                "foveation: variable rate shading Tier 2 on this card"
            );
            Some(Caps { tile, more: o.AdditionalShadingRatesSupported.as_bool() })
        } else {
            tracing::warn!(
                tier = o.VariableShadingRateTier.0,
                tile,
                "foveation: no Tier 2 variable rate shading on this card ({asked:?}); foveated rendering stays off"
            );
            None
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    render: (u32, u32),
    tile: u32,
    sharp: u64,
    band: u64,
    edge: u8,
}

enum Why {
    Off,
    GivenUp(&'static str),
    NoVrs,
    NotUltrawide,
    NoUpscaler,
}

fn plan() -> Result<Key, Why> {
    if !ON.load(Relaxed) {
        return Err(Why::Off);
    }
    if let Some(why) = GIVEN_UP.get() {
        return Err(Why::GivenUp(why.as_str()));
    }
    let caps = caps().ok_or(Why::NoVrs)?;
    let (width, height) = crate::host::output_size();
    let any = any_aspect();
    if !aspect_ok(width, height, any) {
        return Err(Why::NotUltrawide);
    }
    let sizes = SIZES.load(Relaxed);
    let side = |shift: u32| (sizes >> shift) as u32 & 0xFFFF;
    let (render, output) = ((side(48), side(32)), (side(16), side(0)));
    if !crate::dlss::on() || render.0 == 0 || render.1 == 0 || render == output {
        return Err(Why::NoUpscaler);
    }
    let asked = |bits: u32| (bits != AUTO).then(|| f64::from(f32::from_bits(bits)));
    let sharp = asked(WIDTH.load(Relaxed))
        .unwrap_or_else(|| auto_sharp(render.0, render.1, any));
    let band = asked(TRANSITION.load(Relaxed)).unwrap_or(0.10);
    let edge = edge_rate(EDGE.load(Relaxed), caps.more);
    Ok(Key { render, tile: caps.tile, sharp: sharp.to_bits(), band: band.to_bits(), edge })
}

fn image(key: &Key) -> Option<ID3D12Resource> {
    static IMAGES: Mutex<Option<HashMap<Key, ID3D12Resource>>> = Mutex::new(None);
    let mut images = IMAGES.lock().unwrap_or_else(|e| e.into_inner());
    let images = images.get_or_insert_with(HashMap::new);
    if let Some(i) = images.get(key) {
        return Some(i.clone());
    }
    let host = crate::host::host()?;
    let (cols, rows) = (key.render.0.div_ceil(key.tile), key.render.1.div_ceil(key.tile));
    let rates = rates(key.render.0, key.render.1, key.tile, f64::from_bits(key.sharp), f64::from_bits(key.band), key.edge);
    let saves = saved(&rates);
    match make(&host.device, cols, rows, &rates) {
        Ok(made) => {
            tracing::info!(
                render = format_args!("{}x{}", key.render.0, key.render.1),
                tiles = format_args!("{cols}x{rows} of {} px", key.tile),
                sharp = f64::from_bits(key.sharp),
                band = f64::from_bits(key.band),
                edge = rate_name(key.edge),
                saved = format_args!("{:.0}%", saves * 100.0),
                "foveation: shading rate image made"
            );
            images.insert(*key, made.clone());
            Some(made)
        }
        Err(e) => {
            if GIVEN_UP.set(format!("the shading rate image ({e})")).is_ok() {
                tracing::warn!("foveation: given up for the run, the picture stays as it is: the shading rate image ({e})");
            }
            None
        }
    }
}

fn make(device: &ID3D12Device, cols: u32, rows: u32, rates: &[u8]) -> windows::core::Result<ID3D12Resource> {
    let empty = || windows::core::Error::from(windows::Win32::Foundation::E_FAIL);
    let pitch = cols.next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    let one = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(cols),
        Height: rows,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8_UINT,
        SampleDesc: one,
        ..Default::default()
    };
    let bytes = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(pitch) * u64::from(rows),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: one,
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let heap = |kind| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    unsafe {
        let mut image: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &heap(D3D12_HEAP_TYPE_DEFAULT),
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut image,
        )?;
        let image = image.ok_or_else(empty)?;
        crate::hostmem::feature_texture(device, &image, crate::hostmem::Pool::Bind);
        let mut upload: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &heap(D3D12_HEAP_TYPE_UPLOAD),
            D3D12_HEAP_FLAG_NONE,
            &bytes,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
            &mut upload,
        )?;
        let upload = upload.ok_or_else(empty)?;
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        upload.Map(0, None, Some(&raw mut at))?;
        for (r, row) in rates.chunks_exact(cols as usize).take(rows as usize).enumerate() {
            std::ptr::copy_nonoverlapping(row.as_ptr(), at.cast::<u8>().add(r * pitch as usize), row.len());
        }
        upload.Unmap(0, None);
        let queue: ID3D12CommandQueue =
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&image),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&upload),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8_UINT,
                        Width: cols,
                        Height: rows,
                        Depth: 1,
                        RowPitch: pitch,
                    },
                },
            },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        list.ResourceBarrier(&[crate::host::transition(
            &image,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
        )]);
        list.Close()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        queue.ExecuteCommandLists(&[Some(list.cast()?)]);
        queue.Signal(&fence, 1)?;
        fence.SetEventOnCompletion(1, HANDLE::default())?;
        Ok(image)
    }
}

#[derive(Default)]
pub(crate) struct Fovea {
    image: Option<ID3D12Resource>,
    size: (u32, u32),
    pub(crate) bound: bool,
    rt: Option<Skip>,
}

pub(crate) fn targets(
    list: &HostList,
    fovea: &mut Fovea,
    first: Option<&ID3D12Resource>,
    targets: &[crate::descriptor::RtvRecord],
) {
    let key = plan().ok();
    fovea.rt = key.as_ref().and_then(|_| rt_safe().then(|| target_skip_views(targets)).flatten());
    fovea.image = match (&key, first) {
        (Some(key), Some(first)) if fovea.rt.is_none() => {
            let desc = unsafe { first.GetDesc() };
            let fits = (desc.Width, desc.Height) == (u64::from(key.render.0), key.render.1) && desc.SampleDesc.Count == 1;
            fovea.size = key.render;
            fits.then(|| image(key)).flatten()
        }
        _ => None,
    };
    if fovea.bound {
        set(list, None);
        fovea.bound = false;
    }
}

const GBUFFER_TARGETS: [u32; 6] = [29, 28, 28, 28, 34, 28];

fn data_format(format: u32) -> bool {
    let f = DXGI_FORMAT(format as i32);
    matches!(
        f,
        DXGI_FORMAT_R16G16_FLOAT
            | DXGI_FORMAT_R32G32_FLOAT
            | DXGI_FORMAT_R16_FLOAT
            | DXGI_FORMAT_R32_FLOAT
    ) || crate::pipeline::host::integer_format(f)
}

fn target_skip(formats: &[u32]) -> Option<Skip> {
    if formats == GBUFFER_TARGETS.as_slice() {
        return Some(Skip::Gbuffer);
    }
    if formats.len() > 1 {
        return Some(Skip::MultiTarget);
    }
    formats.iter().any(|&f| data_format(f)).then_some(Skip::DataTarget)
}

fn target_skip_views(views: &[crate::descriptor::RtvRecord]) -> Option<Skip> {
    let mut formats = [0u32; 8];
    let mut count = 0;
    for view in views.iter().take(formats.len()) {
        formats[count] = view.desc().map_or(0, |d| d.Format.0 as u32);
        count += 1;
    }
    target_skip(&formats[..count])
}

pub(crate) fn draw(list: &HostList, fovea: &mut Fovea, p: &HostPipeline, depth: bool, viewports: &[D3D12_VIEWPORT]) {
    let whole = |v: &D3D12_VIEWPORT| fills(v, fovea.size);
    let verdict = match (fovea.image.as_ref(), fovea.rt) {
        (None, Some(skip)) => Err(skip),
        (None, None) => Err(Skip::Targets),
        (Some(_), _) if !depth => Err(Skip::NoDepth),
        (Some(_), _) if viewports.is_empty() || !viewports.iter().all(whole) => Err(Skip::Viewport),
        (Some(_), _) => *p.coarse.get_or_init(|| verdict(p)),
    };
    if fovea.image.is_some() && debug() {
        mapping(fovea.size, viewports.first());
    }
    note(verdict);
    let want = verdict.is_ok();
    if want != fovea.bound {
        set(list, fovea.image.as_ref().filter(|_| want));
        fovea.bound = want;
    }
}

fn fills(v: &D3D12_VIEWPORT, size: (u32, u32)) -> bool {
    (v.TopLeftX, v.TopLeftY, v.Width, v.Height) == (0.0, 0.0, size.0 as f32, size.1 as f32)
}

fn mapping(size: (u32, u32), viewport: Option<&D3D12_VIEWPORT>) {
    use std::hash::{Hash, Hasher};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let v = viewport.map(|v| [v.TopLeftX, v.TopLeftY, v.Width, v.Height]);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (size, v.map(|v| v.map(f32::to_bits))).hash(&mut h);
    let key = h.finish();
    if LAST.swap(key, Relaxed) != key {
        tracing::info!(
            target_size = format_args!("{}x{}", size.0, size.1),
            viewport = ?v,
            image = format_args!("{}x{} at 0,0 of the target", size.0, size.1),
            whole = viewport.is_some_and(|v| fills(v, size)),
            "foveation: draws at targets that take the image"
        );
    }
}

pub(crate) fn upscaler_input(render: [u32; 2], color: impl FnOnce() -> [u64; 2]) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    if !debug() {
        return;
    }
    let color = color();
    let key = u64::from(render[0]) << 48 ^ u64::from(render[1]) << 32 ^ color[0] << 16 ^ color[1];
    if LAST.swap(key, Relaxed) != key {
        let sizes = SIZES.load(Relaxed);
        tracing::info!(
            dispatch_render = format_args!("{}x{} at 0,0", render[0], render[1]),
            color = format_args!("{}x{}", color[0], color[1]),
            answered = format_args!("{}x{}", sizes >> 48 & 0xFFFF, sizes >> 32 & 0xFFFF),
            "foveation: the upscaler's input"
        );
    }
}

fn set(list: &HostList, image: Option<&ID3D12Resource>) {
    let Ok(list5) = list.list.cast::<ID3D12GraphicsCommandList5>() else { return };
    unsafe {
        match image {
            Some(i) => {
                list5.RSSetShadingRate(D3D12_SHADING_RATE_1X1, Some(COMBINERS.as_ptr()));
                list5.RSSetShadingRateImage(i);
            }
            None => {
                list5.RSSetShadingRateImage(None::<&ID3D12Resource>);
                list5.RSSetShadingRate(D3D12_SHADING_RATE_1X1, None);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    Targets,
    NoDepth,
    Viewport,
    NotWorld,
    NoPixel,
    QuadMask,
    Gbuffer,
    MultiTarget,
    DataTarget,
    HairCoverage,
    Reflection,
    Replaced,
    Stores,
    Lanes,
    Exports,
    Samples,
    Unknown,
}

impl Skip {
    const ALL: [Skip; 17] = [
        Skip::Targets,
        Skip::NoDepth,
        Skip::Viewport,
        Skip::NotWorld,
        Skip::NoPixel,
        Skip::QuadMask,
        Skip::Gbuffer,
        Skip::MultiTarget,
        Skip::DataTarget,
        Skip::HairCoverage,
        Skip::Reflection,
        Skip::Replaced,
        Skip::Stores,
        Skip::Lanes,
        Skip::Exports,
        Skip::Samples,
        Skip::Unknown,
    ];

    fn name(self) -> &'static str {
        match self {
            Skip::Targets => "targets",
            Skip::NoDepth => "no depth target",
            Skip::Viewport => "viewport not the whole target",
            Skip::NotWorld => "no depth test or colour",
            Skip::NoPixel => "no pixel program",
            Skip::QuadMask => "quad mask",
            Skip::Gbuffer => "G-buffer targets",
            Skip::MultiTarget => "multiple render targets",
            Skip::DataTarget => "data targets",
            Skip::HairCoverage => "hair visibility coverage",
            Skip::Reflection => "reflection material",
            Skip::Replaced => "replaced",
            Skip::Stores => "stores",
            Skip::Lanes => "lane reads",
            Skip::Exports => "depth or coverage export",
            Skip::Samples => "sample inputs",
            Skip::Unknown => "unknown code",
        }
    }
}

fn verdict(p: &HostPipeline) -> Result<(), Skip> {
    if !p.world {
        return Err(Skip::NotWorld);
    }
    if p.quad_stage {
        return Err(Skip::NoPixel);
    }
    let ps = p.stages.iter().find(|s| s.shader.stage == "pixel").ok_or(Skip::NoPixel)?;
    if ps.quad {
        return Err(Skip::QuadMask);
    }
    if rt_safe()
        && let Some(skip) = ps.shader.title_name().and_then(name_skip)
    {
        return Err(skip);
    }
    let t = ps.translated();
    if t.replaced {
        return Err(Skip::Replaced);
    }
    if t.stores || t.stores_images {
        return Err(Skip::Stores);
    }
    let programs = ps.shader.native_programs();
    let program = programs.iter().find(|p| p.stage == leila_shader::HwStage::Ps).ok_or(Skip::Unknown)?;
    pixel(&ps.shader.hash, program)
}

const REFLECTION_PROGRAMS: [&str; 14] = [
    "028198219db43888",
    "386771306a526f9e",
    "433fb2aeec8a63f2",
    "4909ccd69ef29ded",
    "6c3a24ab3406c760",
    "95d14fac2a5b5840",
    "cbfeba8fce1dd1ae",
    "36fcfa1f850bdcf1",
    "4336a35992d1fa4b",
    "58899977d59e95c9",
    "676c77fe81c73ce6",
    "8f0871129b4f3061",
    "cbf2f85a3c0e5043",
    "e2f95452ecaeb5e6",
];

fn rt_safe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| rt_safe_value(std::env::var("LEILA_FOVEATION_RT_SAFE").ok().as_deref()))
}

fn rt_safe_value(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
}

fn name_skip(name: &str) -> Option<Skip> {
    if name.starts_with("PS_Hair") {
        Some(Skip::HairCoverage)
    } else if name.contains("Reflection") || name.contains("Mirror") {
        Some(Skip::Reflection)
    } else {
        None
    }
}

fn pixel(hash: &str, program: &leila_shader::NativeProgram) -> Result<(), Skip> {
    pixel_with(hash, program, rt_safe())
}

fn pixel_with(hash: &str, program: &leila_shader::NativeProgram, rt_safe: bool) -> Result<(), Skip> {
    if hash == "2d0cace65bc05bb2" {
        return Err(Skip::HairCoverage);
    }
    if rt_safe && REFLECTION_PROGRAMS.contains(&hash) {
        return Err(Skip::Reflection);
    }
    let leila_shader::native::StageIo::Ps { input_addr, db_shader_control, .. } = program.io else {
        return Err(Skip::Unknown);
    };
    if db_shader_control & (0b111 | 1 << 8) != 0 {
        return Err(Skip::Exports);
    }
    if input_addr & (1 | 1 << 4 | 1 << 13 | 1 << 14) != 0 {
        return Err(Skip::Samples);
    }
    let code = leila_shader::gfx10::decode(&program.code).map_err(|_| Skip::Unknown)?;
    let mut readfirstlane_only = false;
    for i in &code {
        let lane = lane_op(i, program.wave64);
        let other = lds_write(i) || exec_data(i, program.wave64);
        if lane || other {
            if i.name() != Some("v_readfirstlane_b32") || other {
                return Err(Skip::Lanes);
            }
            readfirstlane_only = true;
        }
    }
    if readfirstlane_only && !(readfirstlane() && readfirstlane_safe(program)) {
        return Err(Skip::Lanes);
    }
    Ok(())
}

fn readfirstlane() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_FOVEATION_READFIRSTLANE").is_ok_and(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
        })
    })
}

fn readfirstlane_safe(program: &leila_shader::NativeProgram) -> bool {
    let Ok(p) = leila_shader::spill::build(program) else { return false };
    let Ok(st) = leila_shader::structure::structure(&p) else { return false };
    if readfirstlane_uniform(&p, &st) {
        return true;
    }
    let Ok(res) = leila_shader::resource::track(&p, &program.layout, program.stage, Some(&st)) else {
        return false;
    };
    waterfall_confined(&p, &res.waterfall.reads, &res.waterfall.compares)
}

fn implies(
    st: &leila_shader::structure::Structured,
    a: Option<leila_shader::structure::Bool>,
    b: Option<leila_shader::structure::Bool>,
) -> bool {
    if b.is_none() {
        return true;
    }
    match (a, b) {
        (None, Some(_)) => false,
        (Some(x), Some(y)) => x == y || !st.bools.meet(&[(x, true), (y, false)]),
        _ => true,
    }
}

#[allow(clippy::too_many_arguments)]
fn source_uniform(
    op: &leila_shader::gfx10::Operand,
    inst: &leila_shader::ir::Inst,
    guard: Option<leila_shader::structure::Bool>,
    st: &leila_shader::structure::Structured,
    uniform: &std::collections::HashMap<leila_shader::ir::Value, Option<leila_shader::structure::Bool>>,
) -> bool {
    use leila_shader::gfx10::Operand;
    use leila_shader::ir::{Reg, Value};
    let value_uniform = |v: Value| uniform.get(&v).is_some_and(|&cond| implies(st, guard, cond));
    match *op {
        Operand::Const(c) => !(251..=254).contains(&c),
        Operand::Literal(_) => true,
        Operand::Scalar { code, dwords } => {
            if code == 125 {
                return true;
            }
            if code == 126 || code == 127 || code >= 128 {
                return false;
            }
            (0..u8::from(dwords)).all(|k| {
                let c = code.wrapping_add(k);
                c < 128 && c != 126 && c != 127 && inst.read(Reg::S(c)).is_some_and(value_uniform)
            })
        }
        Operand::Vector { reg, dwords } => (0..u8::from(dwords))
            .all(|k| inst.read(Reg::V(reg.wrapping_add(k))).is_some_and(value_uniform)),
        Operand::Attr { .. } => false,
    }
}

fn scalar_data_write(r: leila_shader::ir::Reg) -> bool {
    matches!(r, leila_shader::ir::Reg::S(c) if c != 106 && c != 107 && c != 126 && c != 127)
}

fn readfirstlane_uniform(p: &leila_shader::ir::Program, st: &leila_shader::structure::Structured) -> bool {
    readfirstlane_uniform_check(p, st).is_ok()
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
struct UniformFail {
    source: leila_shader::ir::Value,
    reg: u8,
    block: usize,
    inst: usize,
    def: &'static str,
    uniform: usize,
    guard_skips: usize,
}

fn readfirstlane_uniform_check(
    p: &leila_shader::ir::Program,
    st: &leila_shader::structure::Structured,
) -> Result<(), UniformFail> {
    use leila_shader::gfx10::Fields;
    use leila_shader::ir::{Reg, Value};
    use leila_shader::structure::Bool;
    type Uniform = std::collections::HashMap<Value, Option<Bool>>;
    let mut uniform: Uniform = Default::default();
    for &(reg, v) in &p.inputs {
        if let Reg::S(c) = reg
            && (c < 106 || (108..=124).contains(&c))
        {
            uniform.insert(v, None);
        }
    }
    let mut any_rfl = false;
    let mut guard_skips = 0usize;
    let mut readers: std::collections::HashMap<Value, Vec<(usize, usize)>> = Default::default();
    let mut phi_readers: std::collections::HashMap<Value, Vec<(usize, usize)>> = Default::default();
    for (b, blk) in p.blocks.iter().enumerate() {
        for (k, phi) in blk.phis.iter().enumerate() {
            for &a in &phi.args {
                phi_readers.entry(a).or_default().push((b, k));
            }
        }
        for (i, inst) in blk.insts.iter().enumerate() {
            if inst.name() == "v_readfirstlane_b32" {
                any_rfl = true;
            }
            for &(_, v) in &inst.reads {
                readers.entry(v).or_default().push((b, i));
            }
        }
    }
    let mut queue: Vec<Value> = Vec::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        for p_idx in 0..blk.phis.len() {
            uniform_phi(&blk.phis[p_idx], &mut uniform, &mut queue);
        }
        for (i, inst) in blk.insts.iter().enumerate() {
            uniform_step(inst, b, i, st, &mut uniform, &mut queue, &mut guard_skips);
        }
    }
    while let Some(v) = queue.pop() {
        if let Some(sites) = readers.get(&v) {
            for &(b, i) in sites {
                let inst = &p.blocks[b].insts[i];
                uniform_step(inst, b, i, st, &mut uniform, &mut queue, &mut guard_skips);
            }
        }
        if let Some(phis) = phi_readers.get(&v) {
            for &(b, k) in phis {
                uniform_phi(&p.blocks[b].phis[k], &mut uniform, &mut queue);
            }
        }
    }
    if !any_rfl {
        return Err(UniformFail {
            source: Value(u32::MAX),
            reg: 0,
            block: 0,
            inst: 0,
            def: "no readfirstlane",
            uniform: uniform.len(),
            guard_skips,
        });
    }
    for (b, blk) in p.blocks.iter().enumerate() {
        for (i, inst) in blk.insts.iter().enumerate() {
            if inst.name() != "v_readfirstlane_b32" {
                continue;
            }
            let guard = st.guards[b][i].filter(|&g| g != Bool::TRUE);
            let Fields::Valu(v) = &inst.fields else {
                return Err(UniformFail { source: Value(u32::MAX), reg: 0, block: b, inst: i, def: "fields", uniform: uniform.len(), guard_skips });
            };
            let Some(&leila_shader::gfx10::Operand::Vector { reg, .. }) = v.src.first() else {
                return Err(UniformFail { source: Value(u32::MAX), reg: 0, block: b, inst: i, def: "source", uniform: uniform.len(), guard_skips });
            };
            let Some(source) = inst.read(Reg::V(reg)) else {
                return Err(UniformFail { source: Value(u32::MAX), reg, block: b, inst: i, def: "no value", uniform: uniform.len(), guard_skips });
            };
            if !uniform.get(&source).is_some_and(|&cond| implies(st, guard, cond)) {
                let def = p
                    .blocks
                    .iter()
                    .flat_map(|blk| &blk.insts)
                    .find(|i| i.writes.iter().any(|&(_, w)| w == source))
                    .map_or("input", |i| i.name());
                return Err(UniformFail {
                    source,
                    reg,
                    block: b,
                    inst: i,
                    def,
                    uniform: uniform.len(),
                    guard_skips,
                });
            }
        }
    }
    Ok(())
}

fn uniform_phi(
    phi: &leila_shader::ir::Phi,
    uniform: &mut std::collections::HashMap<leila_shader::ir::Value, Option<leila_shader::structure::Bool>>,
    queue: &mut Vec<leila_shader::ir::Value>,
) {
    if uniform.contains_key(&phi.value) || phi.args.is_empty() {
        return;
    }
    let first = phi.args[0];
    if phi.args.iter().all(|&a| a == first)
        && let Some(&cond) = uniform.get(&first)
    {
        uniform.insert(phi.value, cond);
        queue.push(phi.value);
    }
}

fn uniform_step(
    inst: &leila_shader::ir::Inst,
    b: usize,
    i: usize,
    st: &leila_shader::structure::Structured,
    uniform: &mut std::collections::HashMap<leila_shader::ir::Value, Option<leila_shader::structure::Bool>>,
    queue: &mut Vec<leila_shader::ir::Value>,
    guard_skips: &mut usize,
) {
    use leila_shader::gfx10::Fields;
    use leila_shader::ir::Reg;
    use leila_shader::structure::Bool;
    let name = inst.name();
    let guard = st.guards[b][i].filter(|&g| g != Bool::TRUE);
    if guard.is_some() {
        *guard_skips += 1;
    }
    let ok = match &inst.fields {
        Fields::Sopp { .. } => None,
        Fields::Sop { src, .. } => Some(src.iter().all(|o| source_uniform(o, inst, guard, st, uniform))),
        Fields::Smem { base, soffset, .. } => {
            Some(source_uniform(base, inst, guard, st, uniform) && source_uniform(soffset, inst, guard, st, uniform))
        }
        Fields::Valu(v) => {
            if v.dpp.is_some() {
                None
            } else if name == "v_readfirstlane_b32" {
                let source = match v.src.first() {
                    Some(&leila_shader::gfx10::Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)),
                    _ => None,
                };
                Some(source.is_some_and(|s| uniform.get(&s).is_some_and(|&cond| implies(st, guard, cond))))
            } else if name.starts_with("v_cmpx") {
                None
            } else {
                Some(v.src.iter().all(|o| source_uniform(o, inst, guard, st, uniform)))
            }
        }
        Fields::Ds { .. } | Fields::Buffer { .. } | Fields::Image { .. } | Fields::Flat { .. } | Fields::Vintrp { .. } | Fields::Exp { .. } => None,
    };
    let Some(true) = ok else { return };
    let mask_out = match &inst.fields {
        Fields::Valu(v) => (name.starts_with("v_cmp") && !name.starts_with("v_cmpx")) || v.carry.is_some(),
        _ => false,
    };
    let cond = if name == "v_readfirstlane_b32" { None } else { guard };
    for &(r, w) in &inst.writes {
        let mark = if mask_out && matches!(r, Reg::S(106) | Reg::S(107)) {
            true
        } else {
            scalar_data_write(r) || matches!(r, Reg::V(_))
        };
        if mark && !uniform.contains_key(&w) {
            uniform.insert(w, cond);
            queue.push(w);
        }
    }
}

fn waterfall_confined(p: &leila_shader::ir::Program, reads: &[leila_shader::ir::Value], compares: &[(usize, usize)]) -> bool {
    use leila_shader::ir::{Reg, Value};
    let proven: std::collections::HashSet<Value> = reads.iter().copied().collect();
    if proven.is_empty() || compares.is_empty() {
        return false;
    }
    let mut defs: std::collections::HashMap<Value, usize> = std::collections::HashMap::new();
    let mut count = 0usize;
    for (b, blk) in p.blocks.iter().enumerate() {
        for inst in &blk.insts {
            if inst.name() != "v_readfirstlane_b32" {
                continue;
            }
            count += 1;
            let mut ok = false;
            for &(r, v) in &inst.writes {
                if matches!(r, Reg::S(_)) {
                    if !proven.contains(&v) || defs.insert(v, b).is_some() {
                        return false;
                    }
                    ok = true;
                }
            }
            if !ok {
                return false;
            }
        }
    }
    if count == 0 || proven.iter().any(|v| !defs.contains_key(v)) {
        return false;
    }
    let mut last_compare: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for &(b, i) in compares {
        if b >= p.blocks.len() || i >= p.blocks[b].insts.len() {
            return false;
        }
        let at = last_compare.entry(b).or_insert(0);
        *at = (*at).max(i);
    }
    let scalar_data = |r: Reg| matches!(r, Reg::S(c) if c != 106 && c != 107 && c != 126 && c != 127);
    let scalar_inst = |inst: &leila_shader::ir::Inst| {
        matches!(
            &inst.fields,
            leila_shader::gfx10::Fields::Sop { .. }
                | leila_shader::gfx10::Fields::Smem { .. }
                | leila_shader::gfx10::Fields::Sopp { .. }
        )
    };
    let mut taint: std::collections::HashMap<Value, usize> = defs;
    loop {
        let mut changed = false;
        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                let listed = compares.contains(&(b, i));
                let scalar = scalar_inst(inst);
                let mut derives = false;
                for &(_, v) in &inst.reads {
                    let Some(&origin) = taint.get(&v) else { continue };
                    if origin != b {
                        return false;
                    }
                    let after = last_compare.get(&b).is_some_and(|&c| i > c);
                    if !listed && !scalar && !after {
                        return false;
                    }
                    derives = true;
                }
                if derives {
                    for &(r, w) in &inst.writes {
                        if scalar_data(r) && !taint.contains_key(&w) {
                            taint.insert(w, b);
                            changed = true;
                        }
                    }
                }
            }
            for phi in &blk.phis {
                if phi.args.iter().any(|v| taint.contains_key(v)) {
                    return false;
                }
            }
        }
        if !changed {
            return true;
        }
    }
}

fn lane_op(i: &leila_shader::gfx10::Instruction, wave64: bool) -> bool {
    use leila_shader::gfx10::{Dpp, Encoding, Fields};
    let Some(name) = i.name() else { return true };
    if matches!(
        name,
        "v_readfirstlane_b32"
            | "v_readlane_b32"
            | "v_writelane_b32"
            | "ds_permute_b32"
            | "ds_bpermute_b32"
            | "v_permlane16_b32"
            | "v_permlanex16_b32"
            | "v_mbcnt_lo_u32_b32"
            | "v_mbcnt_hi_u32_b32"
    ) || ["s_bcnt", "s_ff0", "s_ff1", "s_flbit"].iter().any(|p| name.starts_with(p))
    {
        return true;
    }
    match i.encoding {
        Encoding::Ds if name == "ds_swizzle_b32" => match i.fields(wave64) {
            Fields::Ds { offset0, offset1, .. } => !quad_swizzle(u32::from(offset0) | u32::from(offset1) << 8),
            _ => true,
        },
        Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc => match i.fields(wave64) {
            Fields::Valu(v) => match v.dpp {
                Some(Dpp::Row { ctrl, .. }) => ctrl > 0xFF,
                Some(Dpp::Lanes { .. }) => true,
                None => false,
            },
            _ => false,
        },
        _ => false,
    }
}

fn lds_write(i: &leila_shader::gfx10::Instruction) -> bool {
    use leila_shader::gfx10::Encoding;
    matches!(i.encoding, Encoding::Ds)
        && i.name().is_some_and(|n| {
            !(n.starts_with("ds_read") || n.starts_with("ds_swizzle") || n.contains("permute") || n == "ds_nop")
        })
}

fn exec_data(i: &leila_shader::gfx10::Instruction, wave64: bool) -> bool {
    use leila_shader::gfx10::{Fields, Operand};
    match i.fields(wave64) {
        Fields::Valu(v) => v
            .src
            .iter()
            .any(|o| matches!(*o, Operand::Scalar { code, .. } if code == 126 || code == 127)),
        _ => false,
    }
}

fn quad_swizzle(offset: u32) -> bool {
    offset & 0x8000 != 0 || offset & 0x1C == 0x1C && offset & 0x380 == 0 && offset >> 10 & 0x1F < 4
}

static COUNTS: [AtomicU64; 1 + Skip::ALL.len()] = [const { AtomicU64::new(0) }; 1 + Skip::ALL.len()];

fn debug() -> bool {
    static DEBUG: OnceLock<bool> = OnceLock::new();
    *DEBUG.get_or_init(|| std::env::var("LEILA_FOVEATION_DEBUG").is_ok_and(|v| v.trim() == "1"))
}

fn note(outcome: Result<(), Skip>) {
    if !debug() {
        return;
    }
    let k = match outcome {
        Ok(()) => 0,
        Err(skip) => 1 + Skip::ALL.iter().position(|&s| s == skip).unwrap_or(0),
    };
    COUNTS[k].fetch_add(1, Relaxed);
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static LAST_FRAME: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let last = LAST_MS.load(Relaxed);
    if now < last + 1000 || LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let presented = crate::queue::presented();
    let frames = presented.saturating_sub(LAST_FRAME.swap(presented, Relaxed)).max(1);
    let counts: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Relaxed)).collect();
    let skipped: Vec<String> = Skip::ALL
        .iter()
        .zip(&counts[1..])
        .filter(|&(_, &n)| n > 0)
        .map(|(s, &n)| format!("{} {}", n / frames, s.name()))
        .collect();
    tracing::info!(
        frames,
        "foveation: draws per frame: {} with the shading rate image, {} without ({})",
        counts[0] / frames,
        counts[1..].iter().sum::<u64>() / frames,
        skipped.join(", ")
    );
}

pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

fn rate_name(rate: u8) -> &'static str {
    match rate {
        R2X1 => "2x1",
        R2X2 => "2x2",
        R4X2 => "4x2",
        _ => "1x1",
    }
}

pub fn status() -> String {
    use leila_core::i18n::{format, text};
    match plan() {
        Err(Why::Off) => text("status.foveation_off").to_owned(),
        Err(Why::GivenUp(why)) => format("status.foveation_failed", &[&why]),
        Err(Why::NoVrs) => text("status.foveation_no_vrs").to_owned(),
        Err(Why::NotUltrawide) => text("status.foveation_not_ultrawide").to_owned(),
        Err(Why::NoUpscaler) => text("status.foveation_no_upscaler").to_owned(),
        Ok(key) => {
            let percent = |bits: u64| format!("{:.0}", f64::from_bits(bits) * 100.0);
            let render = format!("{}x{}", key.render.0, key.render.1);
            let mut said = format(
                "status.foveation_on",
                &[&percent(key.sharp), &percent(key.band), &rate_name(key.edge), &key.tile, &render],
            );
            if EDGE.load(Relaxed) == EDGE_4X2 && key.edge != R4X2 {
                said.push(' ');
                said.push_str(text("status.foveation_edge_fallback"));
            }
            said
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn density(rate: u8) -> f64 {
        match rate {
            R1X1 => 1.0,
            R2X1 => 0.5,
            R2X2 => 0.25,
            R4X2 => 0.125,
            _ => panic!("unknown rate {rate}"),
        }
    }

    fn columns(width: u32, height: u32, sharp: f64, band: f64, edge: u8) -> (Vec<f64>, Vec<u8>) {
        let rates = rates(width, height, 16, sharp, band, edge);
        let cols = width.div_ceil(16) as usize;
        let rows = rates.len() / cols;
        let mean = (0..cols).map(|c| (0..rows).map(|r| density(rates[r * cols + c])).sum::<f64>() / rows as f64).collect();
        (mean, rates)
    }

    fn falls_outward(mean: &[f64]) {
        let mid = mean.len() / 2;
        assert_eq!(mean[mid], 1.0, "{mean:?}");
        for c in 0..mid {
            assert!(mean[c] <= mean[c + 1] + 1e-12, "left side at {c}: {mean:?}");
        }
        for c in mid..mean.len() - 1 {
            assert!(mean[c] >= mean[c + 1] - 1e-12, "right side at {c}: {mean:?}");
        }
    }

    fn symmetric(rates: &[u8], cols: usize) {
        for row in rates.chunks_exact(cols) {
            assert!(row.iter().eq(row.iter().rev()), "{row:?}");
        }
    }

    fn mixed(rates: &[u8], cols: usize) -> Vec<usize> {
        let rows = rates.len() / cols;
        (0..cols).filter(|&c| (1..rows).any(|r| rates[r * cols + c] != rates[c])).collect()
    }

    #[test]
    fn auto_width_follows_the_aspect() {
        for (w, h) in [(3440, 1440), (2560, 1080), (3840, 1600), (2288, 960)] {
            let a = auto_width(w, h);
            assert!((0.62..0.64).contains(&a), "{w}x{h}: {a}");
        }
        for (w, h) in [(5120, 1440), (3840, 1080), (3408, 960)] {
            let a = auto_width(w, h);
            assert!((0.41..0.43).contains(&a), "{w}x{h}: {a}");
        }
        assert_eq!(auto_width(1920, 1080), 0.80);
        assert_eq!(auto_width(10240, 1440), 0.40);
        assert_eq!(auto_width_any(1920, 1080), 0.70);
        assert_eq!(auto_width_any(2560, 1600), 0.70);
        assert_eq!(auto_width_any(2288, 960), auto_width(2288, 960));
    }

    #[test]
    fn any_aspect_is_offered_wide_or_on_request() {
        assert!(offered_for(true, false));
        assert!(offered_for(true, true));
        assert!(offered_for(false, true));
        assert!(!offered_for(false, false));
        let (mean, rates) = columns(1280, 720, auto_width_any(1280, 720), 0.10, R2X2);
        falls_outward(&mean);
        assert_eq!(rates[0], R2X2);
        assert!(rates.contains(&R2X1) && rates.contains(&R2X2));
        assert!(mean.iter().any(|&d| d == 0.5));
        assert!(mean.iter().any(|&d| d < 0.5 && d >= 0.25));
        let (_, rates) = columns(1280, 720, 0.60, 0.10, R2X2);
        let s = saved(&rates);
        assert!((0.15..0.27).contains(&s), "{s}");
    }

    #[test]
    fn the_steps_go_down_to_the_edge_setting() {
        assert_eq!(steps(R2X1), [R1X1, R2X1]);
        assert_eq!(steps(R2X2), [R1X1, R2X1, R2X2]);
        assert_eq!(steps(R4X2), [R1X1, R2X1, R2X2, R4X2]);
        let s = starts(2000, 0.5, 0.1, 4);
        assert_eq!(s, [500.0, 600.0, 700.0]);
        assert_eq!(starts(2000, 0.5, 0.1, 3), [500.0, 700.0]);
        assert_eq!(starts(2000, 0.5, 0.1, 2), [700.0]);
    }

    #[test]
    fn a_21_9_image_steps_down_from_its_sharp_middle() {
        let (w, h) = (2288, 960);
        let sharp = auto_width(w, h);
        let (mean, rates) = columns(w, h, sharp, 0.10, R2X2);
        let cols = 143;
        assert_eq!(rates.len(), cols * 60);
        falls_outward(&mean);
        symmetric(&rates, cols);
        assert!(rates.chunks_exact(cols).all(|row| row[0] == R2X2 && row[71] == R1X1));
        let sharp_tiles = mean.iter().filter(|&&d| d == 1.0).count();
        assert!((sharp_tiles as f64 - sharp * f64::from(w) / 16.0).abs() <= 4.0, "{sharp_tiles}");
        assert!(mean.iter().any(|&d| d == 0.5) && mean.iter().any(|&d| d == 0.25));
        assert!(!rates.contains(&R4X2));
        let s = saved(&rates);
        assert!((0.15..0.25).contains(&s), "{s}");
        let starts = starts(w, sharp, 0.10, 3);
        let centre = f64::from(w) / 2.0;
        let mixed = mixed(&rates, cols);
        assert!(!mixed.is_empty() && mixed.len() <= 2 * 2 * 4, "{mixed:?}");
        for c in mixed {
            let near = (c as f64 * 16.0 - centre).max(centre - (c as f64 + 1.0) * 16.0).max(0.0);
            assert!(starts.iter().any(|&s| near >= s && near < s + 4.0 * 16.0), "tile {c} at {near} px");
        }
    }

    #[test]
    fn a_32_9_image_has_a_narrower_middle_and_every_step() {
        let (w, h) = (3408, 960);
        let sharp = auto_width(w, h);
        let (mean, rates) = columns(w, h, sharp, 0.10, R4X2);
        falls_outward(&mean);
        symmetric(&rates, 213);
        let sharp_tiles = mean.iter().filter(|&&d| d == 1.0).count();
        assert!(sharp_tiles * 2 < mean.len(), "under half the width sharp at 32:9");
        for d in [0.5, 0.25, 0.125] {
            assert!(mean.iter().any(|&m| m == d), "a pure {d} column: {mean:?}");
        }
        let pure = |d: f64| mean.iter().filter(|&&m| m == d).count();
        assert!(pure(0.125) > pure(0.25) && pure(0.125) > pure(0.5), "{mean:?}");
    }

    #[test]
    fn edges_of_2x1_keep_the_transition_sharp_and_no_band_no_dither() {
        let (mean, rates) = columns(2288, 960, 0.63, 0.10, R2X1);
        assert!(!rates.contains(&R2X2));
        falls_outward(&mean);
        let sharp_tiles = mean.iter().filter(|&&d| d == 1.0).count();
        assert!((sharp_tiles as f64 - 0.83 * 143.0).abs() <= 4.0, "the transition is full rate: {sharp_tiles}");
        let (mean, rates) = columns(2288, 960, 0.63, 0.0, R2X2);
        assert!(!rates.contains(&R2X1), "no transition, no 2x1");
        assert!(mixed(&rates, 143).is_empty());
        falls_outward(&mean);
    }

    #[test]
    fn widths_that_are_no_multiple_of_the_tile_cover_every_pixel() {
        for (w, tile) in [(2290, 8), (2290, 16), (2295, 32), (1001, 7), (999, 13)] {
            let rates = rates(w, 100, tile, 0.5, 0.1, R2X2);
            let cols = w.div_ceil(tile) as usize;
            assert_eq!(rates.len(), cols * 100usize.div_ceil(tile as usize), "{w} / {tile}");
            let row = &rates[..cols];
            assert_eq!(row[(w / 2 / tile) as usize], R1X1);
            let one = row.iter().filter(|&&r| r == R1X1).count();
            assert!(one as f64 * f64::from(tile) >= 0.5 * f64::from(w), "{w} / {tile}: {one} sharp tiles");
            assert_eq!(*row.first().unwrap(), R2X2);
            assert_eq!(*row.last().unwrap(), R2X2);
        }
    }

    #[test]
    fn four_by_two_needs_the_additional_rates() {
        assert_eq!(edge_rate(EDGE_4X2, true), R4X2);
        assert_eq!(edge_rate(EDGE_4X2, false), R2X2);
        assert_eq!(edge_rate(EDGE_2X1, false), R2X1);
        assert_eq!(edge_rate(EDGE_2X2, true), R2X2);
        assert_eq!(edge_rate(7, true), R2X2);
    }

    #[test]
    fn only_outputs_wider_than_16_9_are_ultrawide() {
        for (w, h) in [(2560, 1080), (3440, 1440), (3840, 1600), (5120, 1440), (5120, 2160)] {
            assert!(aspect_ok(w, h, false), "{w}x{h} shown");
        }
        for (w, h) in [
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (1366, 768),
            (1920, 1200),
            (2560, 1600),
            (0, 0),
            (1280, 1024),
        ] {
            assert!(!aspect_ok(w, h, false), "{w}x{h} hidden");
        }
    }

    #[test]
    fn any_aspect_switch_admits_narrow_outputs() {
        assert!(!parse_any_aspect(None));
        for off in ["0", "off", "false", "no", ""] {
            assert!(!parse_any_aspect(Some(off)), "{off:?}");
        }
        for on in ["1", "on", "true", "yes", " TRUE "] {
            assert!(parse_any_aspect(Some(on)), "{on:?}");
        }
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160), (1280, 720)] {
            assert!(!aspect_ok(w, h, false), "{w}x{h} without the switch");
            assert!(aspect_ok(w, h, true), "{w}x{h} with the switch");
        }
        assert!(aspect_ok(3440, 1440, false), "ultrawide needs no switch");
        assert!((0.3..=0.9).contains(&auto_width(1920, 1080)));
    }

    #[test]
    fn any_aspect_admits_any_positive_output() {
        for (w, h) in [(2560, 1080), (3440, 1440), (5120, 1440)] {
            assert!(aspect_ok(w, h, false), "{w}x{h}");
            assert!(aspect_ok(w, h, true), "{w}x{h}");
        }
        for (w, h) in [
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (1366, 768),
            (1280, 720),
            (1920, 1200),
            (2560, 1600),
            (1024, 768),
        ] {
            assert!(!aspect_ok(w, h, false), "{w}x{h} without the switch");
            assert!(aspect_ok(w, h, true), "{w}x{h} with the switch");
        }
        assert!(!aspect_ok(0, 0, false) && !aspect_ok(0, 0, true));
    }

    #[test]
    fn auto_sharp_on_16_9_reaches_the_2x2_edge_rate() {
        assert_eq!(auto_sharp(1920, 1080, false), 0.80);
        assert_eq!(auto_sharp(1920, 1080, true), 0.70);
        assert_eq!(auto_sharp(2288, 960, true), auto_width(2288, 960));
        let (mean, rates) = columns(1920, 1080, auto_sharp(1920, 1080, true), 0.10, R2X2);
        falls_outward(&mean);
        symmetric(&rates, 120);
        assert!(rates.chunks_exact(120).all(|row| row[0] == R2X2 && row[60] == R1X1));
        assert!(mean.iter().any(|&d| d == 0.5) && mean.iter().any(|&d| d == 0.25));
    }

    #[test]
    fn asked_values_are_clamped_and_auto_is_kept_apart() {
        ask_width(Some(2.0));
        assert_eq!(f32::from_bits(WIDTH.load(Relaxed)), 0.9);
        ask_width(None);
        assert_eq!(WIDTH.load(Relaxed), AUTO);
        ask_transition(Some(0.0));
        assert_eq!(f32::from_bits(TRANSITION.load(Relaxed)), 0.0);
        ask_transition(Some(f64::NAN));
        assert_eq!(TRANSITION.load(Relaxed), AUTO);
        ask_edge(Some(9));
        assert_eq!(EDGE.load(Relaxed), EDGE_2X2);
        ask_edge(Some(EDGE_4X2));
        assert_eq!(EDGE.load(Relaxed), EDGE_4X2);
        ask_edge(None);
    }

    fn ps(words: &[u32], input_addr: u32, db_shader_control: u32) -> leila_shader::NativeProgram {
        let code = words.iter().chain(&[0xBF81_0000]).flat_map(|w| w.to_le_bytes()).collect();
        leila_shader::NativeProgram {
            stage: leila_shader::HwStage::Ps,
            wave64: true,
            vgprs: 4,
            layout: Vec::new(),
            used: Vec::new(),
            io: leila_shader::native::StageIo::Ps {
                inputs: Vec::new(),
                input_addr,
                db_shader_control,
                cb_shader_mask: 0xF,
                patches: Vec::new(),
            },
            code,
        }
    }

    fn dpp(ctrl: u32) -> [u32; 2] {
        [0x7E02_02FA, 0xFF00_0000 | ctrl << 8]
    }

    fn swizzle(offset: u32) -> [u32; 2] {
        [0xD8D4_0000 | offset, 0x0100_0000]
    }

    #[test]
    fn pixel_programs_safe_to_shade_coarsely() {
        assert_eq!(pixel("", &ps(&[], 1 << 1, 1 << 6 | 1 << 12)), Ok(()), "a kill and early depth are fine");
        assert_eq!(pixel("", &ps(&dpp(0xB1), 1 << 1, 0)), Ok(()));
        assert_eq!(pixel("", &ps(&swizzle(0x80B1), 1 << 1, 0)), Ok(()));
        assert_eq!(pixel("", &ps(&swizzle(0x041F), 1 << 1 | 1 << 8, 0)), Ok(()), "xor 1 keeps the quad");
    }

    #[test]
    fn pixel_programs_that_must_run_per_pixel() {
        assert_eq!(pixel("", &ps(&[0x7E00_0500], 1 << 1, 0)), Err(Skip::Lanes));
        assert_eq!(pixel("", &ps(&dpp(0x111), 1 << 1, 0)), Err(Skip::Lanes));
        assert_eq!(pixel("", &ps(&[0x7E02_02E9, 0x0000_0000], 1 << 1, 0)), Err(Skip::Lanes));
        assert_eq!(pixel("", &ps(&swizzle(0x401F), 1 << 1, 0)), Err(Skip::Lanes));
        assert_eq!(pixel("", &ps(&[0x7E00_027E], 1 << 1, 0)), Err(Skip::Lanes));
        assert_eq!(pixel("", &ps(&[0xD834_0000, 0x0000_0100], 1 << 1, 0)), Err(Skip::Lanes));
        assert_eq!(pixel("", &ps(&[0xBE80_037E], 1 << 1, 0)), Ok(()));
        assert_eq!(pixel("", &ps(&[0xBE80_246A], 1 << 1, 0)), Ok(()));
        assert_eq!(pixel("", &ps(&[0x88FE_007E], 1 << 1, 0)), Ok(()));
        for db in [1, 1 << 1, 1 << 2, 1 << 8] {
            assert_eq!(pixel("", &ps(&[], 1 << 1, db)), Err(Skip::Exports), "{db:#x}");
        }
        for addr in [1, 1 << 4, 1 << 13, 1 << 14] {
            assert_eq!(pixel("", &ps(&[], addr | 1 << 1, 0)), Err(Skip::Samples), "{addr:#x}");
        }
        let mut broken = ps(&[], 1 << 1, 0);
        broken.code.pop();
        assert_eq!(pixel("", &broken), Err(Skip::Unknown));
    }

    #[test]
    fn waterfall_indexes_stay_in_their_loop_block() {
        const END: u32 = 0xBF81_0000;
        let code = [0x7E00_0500u32, 0x7D84_0000, 0x8001_8100, END];
        let build = |words: &[u32]| {
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            leila_shader::ir::build(&bytes, false, 2).unwrap()
        };
        let rfl_of = |p: &leila_shader::ir::Program| {
            p.blocks
                .iter()
                .enumerate()
                .find_map(|(b, blk)| {
                    let i = blk.insts.iter().position(|i| i.name() == "v_readfirstlane_b32")?;
                    let v = blk.insts[i].writes.iter().find_map(|&(r, v)| {
                        matches!(r, leila_shader::ir::Reg::S(_)).then_some(v)
                    })?;
                    let c = blk.insts.iter().position(|i| i.name().starts_with("v_cmp_eq"))?;
                    Some((b, v, c))
                })
                .unwrap()
        };
        let p = build(&code);
        let (b, v, c) = rfl_of(&p);
        assert!(waterfall_confined(&p, &[v], &[(b, c)]));
        let p = build(&[0x7E00_0500, 0x7E02_0200, 0x7D84_0000, END]);
        let (b, v, c) = rfl_of(&p);
        assert!(!waterfall_confined(&p, &[v], &[(b, c)]));
        let p = build(&[0x7E00_0500, 0x8001_8100, 0x7D84_0000, END]);
        let (b, v, c) = rfl_of(&p);
        assert!(waterfall_confined(&p, &[v], &[(b, c)]));
        assert!(!waterfall_confined(&p, &[v], &[]));
        let p = build(&[0x7E00_0500, 0x7D84_0000, 0xBF88_0001, 0x8001_8100, END]);
        let (b, v, c) = rfl_of(&p);
        assert!(!waterfall_confined(&p, &[v], &[(b, c)]));
    }

    #[test]
    fn a_varying_readfirstlane_is_not_relaxed() {
        let program = ps(&[0x7E00_0500], 1 << 1, 0);
        assert!(!readfirstlane_safe(&program));
    }

    #[test]
    fn a_uniform_readfirstlane_is_relaxed() {
        const END: u32 = 0xBF81_0000;
        let words = [0x7E00_0200u32, 0x7E02_0500, END];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = leila_shader::ir::build(&code, false, 2).unwrap();
        let st = leila_shader::structure::structure(&p).unwrap();
        assert!(readfirstlane_uniform(&p, &st));
        let words = [0x7E02_0500u32, END];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = leila_shader::ir::build(&code, false, 2).unwrap();
        let st = leila_shader::structure::structure(&p).unwrap();
        assert!(!readfirstlane_uniform(&p, &st));
    }

    #[test]
    fn hair_visibility_keeps_pixel_coverage() {
        let program = ps(&[], 0x702, 0x50);
        assert_eq!(pixel("2d0cace65bc05bb2", &program), Err(Skip::HairCoverage));
        assert_eq!(pixel("60aa3af524b8e3d4", &program), Ok(()));
    }

    #[test]
    fn targets_that_feed_ray_tracing_stay_at_full_rate() {
        assert_eq!(target_skip(&GBUFFER_TARGETS), Some(Skip::Gbuffer));
        assert_eq!(crate::rr::map().unwrap().pass.as_slice(), &GBUFFER_TARGETS[..]);
        for f in [
            DXGI_FORMAT_R16G16_FLOAT.0 as u32,
            DXGI_FORMAT_R32G32_FLOAT.0 as u32,
            DXGI_FORMAT_R32_FLOAT.0 as u32,
            DXGI_FORMAT_R16_FLOAT.0 as u32,
            DXGI_FORMAT_R32_UINT.0 as u32,
            DXGI_FORMAT_R8_UINT.0 as u32,
        ] {
            assert_eq!(target_skip(&[f]), Some(Skip::DataTarget), "{f}");
        }
        assert_eq!(target_skip(&[28, 10]), Some(Skip::MultiTarget));
        for f in [
            DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
            DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32,
            DXGI_FORMAT_R11G11B10_FLOAT.0 as u32,
        ] {
            assert_eq!(target_skip(&[f]), None, "{f}");
        }
    }

    #[test]
    fn reflection_materials_stay_at_full_rate() {
        let program = ps(&[], 1 << 1, 0);
        for hash in REFLECTION_PROGRAMS {
            assert_eq!(pixel_with(hash, &program, true), Err(Skip::Reflection), "{hash}");
            assert_eq!(pixel_with(hash, &program, false), Ok(()), "{hash} with the switch off");
        }
        assert_eq!(pixel_with("60aa3af524b8e3d4", &program, true), Ok(()));
    }

    #[test]
    fn hair_and_reflection_names_stay_at_full_rate() {
        assert_eq!(name_skip("PS_HairStrandVBuffer_2d0cace65bc05bb2_Wrapped"), Some(Skip::HairCoverage));
        assert_eq!(
            name_skip("PS_MirrorReflectionTexturedDeferred_028198219db43888_Wrapped"),
            Some(Skip::Reflection)
        );
        assert_eq!(name_skip("PS_TexturedLit_ReflectionMap_36fcfa1f850bdcf1_Wrapped"), Some(Skip::Reflection));
        assert_eq!(name_skip("PS_TexturedDeferred_006267451f43e7de_Wrapped"), None);
        assert_eq!(name_skip("PS_MirrorSurface_0123456789abcdef_Wrapped"), Some(Skip::Reflection));
    }

    #[test]
    fn rt_safe_switch_reads_on_values() {
        for on in [Some("1"), Some("on"), Some(" TRUE "), Some("On")] {
            assert!(rt_safe_value(on), "{on:?}");
        }
        for off in [None, Some(""), Some("0"), Some("off"), Some("no")] {
            assert!(!rt_safe_value(off), "{off:?}");
        }
    }

    #[test]
    fn only_a_viewport_over_the_whole_target_takes_the_image() {
        let v = |x, y, w, h| D3D12_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 };
        assert!(fills(&v(0.0, 0.0, 2288.0, 960.0), (2288, 960)));
        assert!(!fills(&v(0.0, 0.0, 2048.0, 860.0), (2288, 960)));
        assert!(!fills(&v(120.0, 0.0, 2048.0, 960.0), (2288, 960)));
        assert!(!fills(&v(0.0, 0.0, 2288.0, 960.0), (3440, 1440)));
    }

    #[test]
    fn every_skip_has_its_counter() {
        assert_eq!(COUNTS.len(), 1 + Skip::ALL.len());
        let names: std::collections::HashSet<_> = Skip::ALL.iter().map(|s| s.name()).collect();
        assert_eq!(names.len(), Skip::ALL.len());
    }
}
