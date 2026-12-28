#![allow(dead_code)]
pub(crate) mod distance;
pub(crate) mod energy;
pub(crate) mod guides;
pub(crate) mod hit;
pub(crate) mod indirect;
pub(crate) mod layers;
pub mod state;

pub use state::{ArmReport, TitleMode, arm, armed, boot_failing, frame_token, issue_token, requested, wanted};

use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;
use guides::surfaces;
use state::{BootFrame, Fault, HostPass, PerToken, Producer, Role, Sight, Taint, Token};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

pub(crate) type Lookup<'a> = &'a dyn Fn(usize, u64) -> Option<View>;

type Slot = (usize, u64);

const FRAME: Slot = (0, 1032);
const FRAME_BYTES: usize = 0x194;
const FRAME_VALUE: usize = 0x180;
const SCALES: Slot = (0, 176);
const EXPOSURE: Slot = (0, 688);
const DEPTH: Slot = (0, 752);
const RAYS: Slot = (1, 136);
const SAMPLES: Slot = (1, 48);
const MATERIAL: Slot = (1, 96);
const OUTPUTS: [Slot; 2] = [(1, 120), (1, 136)];
const LAYER_SAMPLES: Slot = (1, 72);
const LAYER_OWNERS: Slot = (1, 40);
const LAYER_OUTPUTS: [Slot; 2] = [(1, 80), (1, 88)];
const OUTPUT_REFUSALS: [&str; 4] = [
    "the first opaque output is not bound", "the second opaque output is not bound",
    "the first layer output is not bound", "the second layer output is not bound",
];
const COMPUTE_TRACE: [Slot; 3] = [(1, 16), (1, 32), (1, 88)];
const DRAWN_TRACE: [Slot; 3] = [(1, 8), (1, 32), (1, 96)];
const TRACE_VERTEX: u64 = 0x66d4_8483_2187_660b;
const TRACE_PIXEL: [u64; 2] = [0xb0b1_3939_3368_8a5a, 0x791a_92af_b55b_daf6];
const TRACES_KEPT: usize = 8;
const READBACKS_KEPT: usize = 8;

pub(crate) const SIBLING_ABSENT: &str = "sibling_absent";
const FRAME_UNREADABLE: &str = "the frame constants are unreadable";

struct Traced {
    frame: u64,
    distance: Arc<HostTexture>,
    owners: Arc<HostTexture>,
}

struct BootView {
    generation: u64,
    depth: ID3D12Resource,
    render: [u32; 2],
    grid: [u32; 2],
    distance: ID3D12Resource,
    owners: ID3D12Resource,
    stamp: ID3D12Resource,
    clock: ID3D12Resource,
    captures: Vec<BootCapture>,
}

struct BootCapture {
    frame: BootFrame,
    pair: [Arc<HostTexture>; 2],
    camera: Option<hit::Camera>,
}

impl BootView {
    fn reserve(&mut self, frame: BootFrame, pair: [Arc<HostTexture>; 2]) -> bool {
        if let Some(capture) = self.captures.iter().find(|capture| capture.frame == frame) {
            return Arc::ptr_eq(&capture.pair[0], &pair[0]) && Arc::ptr_eq(&capture.pair[1], &pair[1]);
        }
        self.captures.retain(|capture| capture.frame.sequence.saturating_add(8) >= frame.sequence);
        self.captures.push(BootCapture { frame, pair, camera: None });
        true
    }
}

struct Seen {
    rays: PerToken<Result<Arc<HostTexture>, &'static str>>,
    boot_prepass_rays: Option<(BootFrame, Arc<HostTexture>, [u32; 2])>,
    boot_rays: Option<(u64, [u32; 2], ID3D12Resource)>,
    boot_views: Vec<BootView>,
    traces: Vec<Traced>,
    readbacks: Vec<energy::WordReadback>,
}

impl Seen {
    fn take_boot_prepass_rays(&mut self, frame: BootFrame) -> Option<(BootFrame, Arc<HostTexture>, [u32; 2])> {
        if self.boot_prepass_rays.as_ref().is_some_and(|(pending, _, _)| *pending == frame) {
            self.boot_prepass_rays.take()
        } else {
            None
        }
    }
}

static SEEN: Mutex<Seen> = Mutex::new(Seen {
    rays: PerToken::new(),
    boot_prepass_rays: None,
    boot_rays: None,
    boot_views: Vec::new(),
    traces: Vec::new(),
    readbacks: Vec::new(),
});
static PREPARED: AtomicBool = AtomicBool::new(false);
static EVAL_RAW: AtomicBool = AtomicBool::new(false);
static OTHER_VIEWS: AtomicU64 = AtomicU64::new(0);
static BLOCKS: AtomicU64 = AtomicU64::new(0);

fn seen() -> MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn said(n: u64) -> bool {
    n <= 8 || n.is_power_of_two()
}

fn blocked(why: &'static str) {
    let n = BLOCKS.fetch_add(1, Relaxed) + 1;
    if said(n) {
        tracing::warn!("LEILA_RR_RAW_BLOCKED n={n} why=\"{why}\"");
    }
}

fn blocked_output(why: &'static str, (table, dword): Slot, detail: &'static str) {
    static OUTPUT_BLOCKS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    let index = [OUTPUTS, LAYER_OUTPUTS].into_iter().flatten()
        .position(|slot| slot == (table, dword)).unwrap();
    let count = OUTPUT_BLOCKS[index].fetch_add(1, Relaxed) + 1;
    let n = BLOCKS.fetch_add(1, Relaxed) + 1;
    if said(count) {
        tracing::warn!("LEILA_RR_RAW_BLOCKED n={n} why=\"{why}\" table={table} dword={dword} detail=\"{detail}\"");
    }
}

#[derive(Clone)]
struct Bound {
    copy: Arc<HostTexture>,
    words: Option<[u32; 10]>,
    title: This,
}

impl Bound {
    fn resource(&self) -> &ID3D12Resource {
        &self.copy.texture
    }

    fn format(&self) -> DXGI_FORMAT {
        self.words.as_ref()
            .map(|words| DXGI_FORMAT(crate::resource::pc_format(words[0]) as i32))
            .filter(|&format| format != DXGI_FORMAT_UNKNOWN)
            .unwrap_or_else(|| unsafe { self.copy.texture.GetDesc() }.Format)
    }

    fn srv(&self) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
        self.words.as_ref().map(|words| {
            let mut words = *words;
            words[0] = crate::resource::pc_format(words[0]);
            unsafe { std::ptr::from_ref(&words).cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>().read_unaligned() }
        })
    }

    fn target(&self) -> energy::PackedTarget<'_> {
        energy::PackedTarget { resource: self.resource(), format: self.format() }
    }

    fn into_input(
        mut self,
        host_copy: impl FnOnce(This) -> Option<Arc<HostTexture>>,
    ) -> Result<Self, &'static str> {
        if let Some(producer) = crate::resource::alias_of(self.title) {
            let copy = host_copy(producer).ok_or("raw reflection alias has no live source")?;
            use crate::resource::family;
            let view = self.format().0 as u32;
            let format = unsafe { copy.texture.GetDesc() }.Format.0 as u32;
            let typeless = family(format) == format && family(format + 1) == format;
            if view != format && !copy.casts().contains(&view) && !(typeless && family(view) == format) {
                return Err("raw reflection alias view format is incompatible with its producer");
            }
            self.copy = copy;
            self.title = producer;
        }
        Ok(self)
    }
}

fn bound(lookup: Lookup<'_>, slot: Slot) -> Option<Bound> {
    texture(lookup(slot.0, slot.1)?)
}

fn texture(view: View) -> Option<Bound> {
    let (resource, words) = match view {
        View::Shader(resource, words) => (resource, words),
        View::Unordered(resource, _, words) => (resource, words),
        _ => return None,
    };
    let title = resource as This;
    let copy = crate::resource::host_copy(title)?;
    note_shared(&copy);
    Some(Bound { copy, words, title })
}

fn note_shared(copy: &HostTexture) {
    use windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
    static SAID: std::sync::Mutex<Vec<(i32, u64, u32)>> = std::sync::Mutex::new(Vec::new());
    let desc = unsafe { copy.texture.GetDesc() };
    if desc.Layout != D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE {
        return;
    }
    let key = (desc.Format.0, desc.Width, desc.Height);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&key) {
        said.push(key);
        tracing::info!(format = key.0, width = key.1, height = key.2, "LEILA_RR_RAW_POOLED");
    }
}

fn input(lookup: Lookup<'_>, slot: Slot, missing: &'static str) -> Result<Bound, &'static str> {
    bound(lookup, slot).ok_or(missing)?.into_input(crate::resource::host_copy)
}

fn output(list: &HostList, lookup: Lookup<'_>, slot: Slot, transition: bool) -> Result<(Bound, u32), &'static str> {
    lookup(slot.0, slot.1)
        .ok_or("descriptor missing")
        .and_then(|view| output_view(list, view, texture, transition))
}

fn opaque_output(list: &HostList, lookup: Lookup<'_>, index: usize) -> Result<Bound, &'static str> {
    let slot = OUTPUTS[index];
    let why = OUTPUT_REFUSALS[index];
    output(list, lookup, slot, false).map(|(target, _)| target).map_err(|detail| {
        blocked_output(why, slot, detail);
        why
    })
}

fn output_view(
    list: &HostList,
    view: View,
    resolve: impl FnOnce(View) -> Option<Bound>,
    transition: bool,
) -> Result<(Bound, u32), &'static str> {
    match &view {
        View::Unordered(0, _, _) => return Err("null UAV"),
        View::Unordered(_, counter, _) if *counter != 0 => return Err("UAV has a counter"),
        View::Unordered(_, _, _) => {}
        View::Placed(true, _, _) => return Err("placed UAV has no native texture binding"),
        View::Shader(..) | View::Placed(false, ..) => return Err("descriptor is an SRV"),
        _ => return Err("descriptor is not a texture UAV"),
    }
    let target = resolve(view).ok_or("UAV has no host texture")?;
    if crate::resource::alias_of(target.title).is_some() {
        return Err("UAV resolves to a separate alias copy");
    }
    let desc = unsafe { target.resource().GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
    {
        return Err("UAV is not a single-sampled non-array 2D texture");
    }
    if !desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        return Err("host texture lacks ALLOW_UNORDERED_ACCESS");
    }
    if let Some(words) = target.words.as_ref() {
        let view = unsafe { std::ptr::from_ref(words).cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>().read_unaligned() };
        if view.ViewDimension != D3D12_UAV_DIMENSION_TEXTURE2D {
            return Err("UAV dimension is not Texture2D");
        }
        let part = unsafe { view.Anonymous.Texture2D };
        if part.MipSlice != 0 || part.PlaneSlice != 0 {
            return Err("UAV does not select mip and plane zero");
        }
    }
    let layout = list.guide_layout_of_now(&target.copy, 0).ok_or("UAV layout is untracked")?;
    if layout == crate::barriers::LAYOUT_UNDEFINED {
        return Err("UAV layout is UNDEFINED");
    }
    if !transition && !crate::barriers::holds(layout, crate::barriers::ACCESS_UNORDERED_ACCESS) {
        return Err("UAV layout does not allow unordered access");
    }
    Ok((target, layout))
}

fn constant_range(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Constant(address, size) => Some((*address, u64::from(*size))),
        view => crate::descriptor::host::buffer_range(view),
    }
}

fn read_constants<const N: usize>(address: u64, size: u64) -> Option<[u8; N]> {
    let address = usize::try_from(address).ok()?;
    address.checked_add(N)?;
    if address == 0 || size < N as u64 || crate::regions::touches_taken(address, N) {
        return None;
    }
    let mut bytes = [0; N];
    crate::host::read_into(address as *const u8, &mut bytes).then_some(bytes)
}

fn constants<const N: usize>(view: Option<View>) -> Option<[u8; N]> {
    let (address, size) = constant_range(&view?)?;
    read_constants(address, size)
}

pub(crate) enum ConstantSlice<const N: usize> {
    Cpu([u8; N]),
    Gpu { buffer: ID3D12Resource, offset: u64 },
}

impl<const N: usize> ConstantSlice<N> {
    pub(crate) fn gpu(&self) -> Option<energy::BufferSlice<'_>> {
        match self {
            Self::Gpu { buffer, offset } => Some(energy::BufferSlice { resource: buffer, offset: *offset, size: N as u32 }),
            Self::Cpu(_) => None,
        }
    }

    fn energy<const M: usize>(&self, offsets: [usize; M]) -> energy::Constants<'_, [f32; M]> {
        match self {
            Self::Cpu(bytes) => energy::Constants::Cpu(offsets.map(|at| float(bytes, at))),
            Self::Gpu { buffer, offset } => energy::Constants::Gpu(energy::BufferSlice {
                resource: buffer, offset: *offset, size: N as u32,
            }),
        }
    }
}

pub(crate) fn resolve_gpu_constant_slice<const N: usize>(
    list: &HostList,
    view: Option<View>,
) -> Option<ConstantSlice<N>> {
    let view = view?;
    let (address, size) = constant_range(&view)?;
    let len = u64::from(u32::try_from(N).ok()?);
    if address == 0 || len == 0 || size < len || !len.is_multiple_of(4) {
        return None;
    }
    let end = address.checked_add(len)?;
    let taken = crate::regions::touches_taken(usize::try_from(address).ok()?, N);
    let shadow = match view {
        View::Constant(..) => crate::shadow::find(address, len),
        _ => crate::descriptor::host::buffer_copy(&view)
            .filter(|(_, base, bytes)| *base == address && *bytes >= len)
            .map(|(copy, _, _)| copy.shared()),
    };
    let card_written = crate::host::late() && crate::host::flights_write(address as usize, end as usize);
    if let Some(shadow) = shadow
        && (!taken || shadow.only_held())
        && (taken || shadow.only_held() || card_written || !matches!(view, View::Constant(..)))
    {
        use crate::askwhy::{Ask, Who};
        let offset = shadow.offset_in(address)?;
        if !offset.is_multiple_of(4) || shadow.left(address) < len {
            return None;
        }
        shadow.refresh(list, address, len, Ask::sized(Who::TableCbv, len));
        let desc = unsafe { shadow.buffer.GetDesc() };
        let (buffer, offset) = if (card_written && !shadow.writes_stay())
            || desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        {
            list.card_constants_at(&shadow, address, len)?
        } else {
            (shadow.buffer.clone(), offset)
        };
        list.keep(&buffer);
        return Some(ConstantSlice::Gpu { buffer, offset });
    }
    if taken || card_written {
        return None;
    }
    read_constants(address, size).map(ConstantSlice::Cpu)
}

fn snapshot_water_bias(list: &HostList, source: energy::BufferSlice<'_>) -> Option<ID3D12Resource> {
    let size = surfaces::BIAS_BYTES as u64;
    energy::validate_slice(&source, size as u32).ok()?;
    let host = crate::host::host()?;
    let buffer = hit::make_buffer(
        &host.device, size, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON,
    ).ok()?;
    crate::barriers::flush(list);
    use crate::barriers::{ACCESS_COMMON, ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, Buffer, SYNC_ALL, SYNC_COPY};
    let read = Buffer::whole([SYNC_ALL, SYNC_COPY], [ACCESS_COMMON, ACCESS_COPY_SOURCE], source.resource);
    crate::barriers::record_buffers(list, &[read]);
    unsafe { list.list.CopyBufferRegion(&buffer, 0, source.resource, source.offset, size) };
    let back = Buffer::whole([SYNC_COPY, SYNC_ALL], [ACCESS_COPY_SOURCE, ACCESS_COMMON], source.resource);
    let made = Buffer::whole([SYNC_COPY, SYNC_ALL], [ACCESS_COPY_DEST, ACCESS_COMMON], &buffer);
    crate::barriers::record_buffers(list, &[back, made]);
    list.mark_work();
    list.keep(source.resource);
    list.keep(&buffer);
    Some(buffer)
}

fn stable_texture(extent: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, &'static str> {
    energy::check_extent(extent)?;
    let host = crate::host::host().ok_or("no host device for raw reflections")?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(extent[0]),
        Height: extent[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let mut resource = None;
    unsafe {
        host.device.CreateCommittedResource(
            &heap, D3D12_HEAP_FLAG_NONE, &desc, energy::GUIDES_READ, None, &mut resource,
        )
    }
    .map_err(|_| "creating a raw reflection texture failed")?;
    resource.ok_or("creating a raw reflection texture returned no resource")
}

fn copy_to_stable(
    list: &HostList,
    copy: &Arc<HostTexture>,
    target: &ID3D12Resource,
    extent: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<(), &'static str> {
    hit::list2(&list.list)?;
    if unsafe { list.list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return Err("raw reflection rays were made on a compute list");
    }
    let resource = &copy.texture;
    energy::check_texture(resource, extent, format)?;
    crate::barriers::flush(list);
    let layout = list.guide_layout_of_now(copy, 0)
        .filter(|layout| *layout != crate::barriers::LAYOUT_UNDEFINED)
        .ok_or("raw reflection copy source layout is unknown")?;
    let bracket = (!crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE))
        .then(|| crate::barriers::around(resource, [0; 6], layout, crate::barriers::ACCESS_COPY_SOURCE));
    if let Some([enter, _]) = bracket.as_ref() {
        crate::barriers::record_textures7(&list.list7, std::slice::from_ref(enter));
    }
    let location = |resource: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(unsafe { std::mem::transmute_copy(resource) })),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let region = D3D12_BOX { left: 0, top: 0, front: 0, right: extent[0], bottom: extent[1], back: 1 };
    let read = energy::GUIDES_READ;
    let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(target, read, copy_dest)]);
        list.list.CopyTextureRegion(&location(target), 0, 0, 0, &location(resource), Some(&region));
        list.list.ResourceBarrier(&[crate::host::transition(target, copy_dest, read)]);
    }
    if let Some([_, back]) = bracket.as_ref() {
        crate::barriers::record_textures7(&list.list7, std::slice::from_ref(back));
    }
    list.mark_work();
    list.hold(Box::new(copy.clone()));
    list.keep(target);
    Ok(())
}

fn boot_rays(frame: BootFrame, extent: [u32; 2]) -> Result<ID3D12Resource, &'static str> {
    let mut seen = seen();
    if frame.generation != state::boot_generation() {
        return Err("the ray words belong to a retired render generation");
    }
    if let Some((generation, size, rays)) = &seen.boot_rays
        && *generation == frame.generation && *size == extent
    {
        return Ok(rays.clone());
    }
    let rays = stable_texture(extent, DXGI_FORMAT_R32_UINT)?;
    seen.boot_rays = Some((frame.generation, extent, rays.clone()));
    Ok(rays)
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn float(bytes: &[u8], at: usize) -> f32 {
    f32::from_bits(word(bytes, at))
}

fn frame_constants(lookup: Lookup<'_>) -> Option<[u8; FRAME_BYTES]> {
    constants(lookup(FRAME.0, FRAME.1))
}

fn frame_value(lookup: Lookup<'_>) -> Option<u32> {
    frame_constants(lookup).map(|bytes| word(&bytes, FRAME_VALUE))
}

fn live_render() -> Result<[u32; 2], &'static str> {
    crate::dlss::raw_render().ok_or("no live render size")
}

fn trace_grid(render: [u32; 2]) -> [u32; 2] {
    if armed() { render } else { render.map(|n| n.div_ceil(2)) }
}

fn asked() -> bool {
    state::decision().0
}

fn sighted(observed: Option<u32>, sight: Sight) -> Token {
    if observed.is_some() {
        return state::note_sight(observed, sight);
    }
    blocked(FRAME_UNREADABLE);
    state::note_sight(None, Sight::Blocked);
    Token::STOCK
}

fn token_at(observed: Option<u32>) -> Token {
    let token = state::token_of(observed);
    if token.issued && observed == Some(token.title_frame) { token } else { Token::STOCK }
}

fn refuse(token: Token, why: &'static str) {
    if token.raw {
        state::taint(Taint::Refused(why));
    } else {
        if !OUTPUT_REFUSALS.contains(&why) {
            blocked(why);
        }
        state::note_sight(Some(token.title_frame), Sight::Blocked);
    }
}

pub(crate) fn bind_token(program: u64, lookup: Lookup<'_>) -> Token {
    if let Some(frame) = state::boot_frame() {
        return frame.token;
    }
    if program == state::MATERIAL {
        return state::bind_dither(frame_value(lookup));
    }
    let value = frame_value(lookup);
    if value.is_none() {
        blocked(FRAME_UNREADABLE);
    }
    state::bind(program, value)
}

fn surface_capture_frame(boot: Option<BootFrame>, lookup: Lookup<'_>) -> Option<surfaces::FrameKey> {
    let token = boot.map_or_else(|| token_at(frame_value(lookup)), |frame| frame.token);
    if !token.raw || !token.knobs.guides {
        return None;
    }
    match boot {
        Some(_) => surfaces::capture_key(),
        None => Some(surfaces::FrameKey::Legacy(state::frame_of(token))),
    }
}

pub(crate) fn dispatched(list: &HostList, program: u64, lookup: Lookup<'_>, boot: Option<BootFrame>) -> bool {
    let Some(role) = state::role_of(program) else {
        return false;
    };
    if surfaces::captures(program)
        && let Some(key) = surface_capture_frame(boot, lookup)
    {
        if indirect::condition().is_some() {
            surfaces::note_predicated_capture();
        }
        if indirect::condition().is_none() || boot.is_some() {
            surfaces::note(list, key, program, lookup, || {
                let (slot, dwords) = surfaces::FRAME;
                match resolve_gpu_constant_slice::<{ surfaces::BIAS_BYTES }>(list, lookup(slot, dwords))? {
                    ConstantSlice::Cpu(bytes) => surfaces::Bias::of_bytes(&bytes),
                    gpu => {
                        let backing = gpu.gpu()?;
                        let buffer = snapshot_water_bias(list, backing)?;
                        surfaces::Bias::of_slice(energy::BufferSlice {
                            resource: &buffer, offset: 0, size: surfaces::BIAS_BYTES as u32,
                        })
                    }
                }
            });
        }
    }
    if let Some(frame) = boot {
        return boot_dispatched(list, frame, role, lookup);
    }
    match role {
        Role::Sibling | Role::Cull => false,
        Role::Prepass => {
            rays_seen(lookup);
            false
        }
        Role::Resolve => resolved(list, lookup),
        Role::Water => layered(list, layers::Layer::Water, lookup),
        Role::Alpha => layered(list, layers::Layer::Alpha, lookup),
        Role::StockOnly => {
            sighted(frame_value(lookup), Sight::StockOnly);
            false
        }
        Role::SsrVariant => {
            sighted(frame_value(lookup), Sight::SsrVariant);
            false
        }
        Role::ComputeForm => {
            sighted(frame_value(lookup), Sight::ComputeForm);
            false
        }
        Role::ComputeTrace => {
            let token = sighted(frame_value(lookup), Sight::ComputeForm);
            if token.raw || (token.issued && asked()) {
                capture(list, lookup, COMPUTE_TRACE, None, token);
            }
            false
        }
    }
}

fn boot_dispatched(list: &HostList, frame: BootFrame, role: Role, lookup: Lookup<'_>) -> bool {
    let token = frame.token;
    let recorded = match role {
        Role::Prepass => {
            if let Err(why) = live_render().and_then(|render| remember_boot_prepass(frame, render, lookup)) {
                blocked(why);
                state::boot_refused(frame, why);
            }
            return false;
        }
        Role::Cull => {
            let pending = seen().take_boot_prepass_rays(frame);
            if let Some((_, rays, grid)) = pending {
                let save = || {
                    let target = boot_rays(frame, grid)?;
                    copy_to_stable(list, &rays, &target, grid, DXGI_FORMAT_R32_UINT)
                };
                match save() {
                    Ok(()) => state::boot_producer(list, frame, Producer::Rays),
                    Err(why) => {
                        blocked(why);
                        state::boot_refused(frame, why);
                    }
                }
            }
            return false;
        }
        Role::Resolve => boot_opaque(list, frame, || opaque(list, lookup, token, Some(frame))),
        Role::Water | Role::Alpha => {
            let layer = if role == Role::Water { layers::Layer::Water } else { layers::Layer::Alpha };
            boot_layer(list, frame, layer, layer_bindings(list, lookup))
        }
        Role::ComputeTrace => {
            boot_trace(list, frame, lookup, COMPUTE_TRACE, None);
            return false;
        }
        Role::Sibling | Role::ComputeForm => return false,
        Role::StockOnly | Role::SsrVariant => {
            return false;
        }
    };
    if let Err(why) = recorded {
        if !OUTPUT_REFUSALS.contains(&why) {
            blocked(why);
        }
        return false;
    }
    true
}

fn remember_boot_prepass(frame: BootFrame, render: [u32; 2], lookup: Lookup<'_>) -> Result<(), &'static str> {
    let grid = trace_grid(render);
    let rays = input(lookup, RAYS, "the opaque ray words are unavailable")?;
    seen().boot_prepass_rays = Some((frame, rays.copy, grid));
    Ok(())
}

fn rays_seen(lookup: Lookup<'_>) {
    let token = token_at(frame_value(lookup));
    if !token.issued || !(token.raw || asked()) {
        return;
    }
    if let Some(rays) = bound(lookup, RAYS) {
        let rays = rays.into_input(crate::resource::host_copy).map(|binding| binding.copy);
        seen().rays.put(token, rays);
    }
}

struct Opaque {
    samples: Bound,
    rays: ID3D12Resource,
    title_rays: Option<Arc<HostTexture>>,
    material: Bound,
    exposure: Bound,
    outputs: [Bound; 2],
    scales: ConstantSlice<8>,
    frame: ConstantSlice<FRAME_BYTES>,
    extent: [u32; 2],
}

fn opaque(list: &HostList, lookup: Lookup<'_>, token: Token, boot: Option<BootFrame>) -> Result<Opaque, &'static str> {
    let samples = input(lookup, SAMPLES, "the opaque samples are not bound")?;
    let material = input(lookup, MATERIAL, "the material guide is not bound")?;
    let exposure = input(lookup, EXPOSURE, "the exposure is not bound")?;
    let outputs = [opaque_output(list, lookup, 0)?, opaque_output(list, lookup, 1)?];
    let extent = live_render()?;
    let (rays, title_rays) = if let Some(boot) = boot {
        boot_opaque_rays(list, boot, extent)?
    } else {
        let rays = seen().rays.get(token).cloned().ok_or("the ray words of this frame were not seen")??;
        (rays.texture.clone(), Some(rays))
    };
    let scales = resolve_gpu_constant_slice(list, lookup(SCALES.0, SCALES.1))
        .ok_or("the energy scale constants have no usable backing")?;
    let frame = resolve_gpu_constant_slice(list, lookup(FRAME.0, FRAME.1))
        .ok_or("the frame constants have no usable backing")?;
    Ok(Opaque { samples, rays, title_rays, material, exposure, outputs, scales, frame, extent })
}

fn boot_opaque_rays(
    list: &HostList,
    frame: BootFrame,
    extent: [u32; 2],
) -> Result<(ID3D12Resource, Option<Arc<HostTexture>>), &'static str> {
    hit::list2(&list.list)?;
    let pending = seen().take_boot_prepass_rays(frame);
    if let Some((_, rays, _)) = pending {
        state::boot_producer(list, frame, Producer::Rays);
        Ok((rays.texture.clone(), Some(rays)))
    } else {
        Ok((boot_rays(frame, trace_grid(extent))?, None))
    }
}

struct Readable<'a> {
    list: &'a HostList,
    back: Vec<crate::barriers::Texture>,
}

impl Drop for Readable<'_> {
    fn drop(&mut self) {
        crate::barriers::record_textures7(&self.list.list7, &self.back);
    }
}

fn readable<'a, 'tex>(
    list: &'a HostList,
    reads: impl IntoIterator<Item = &'tex Arc<HostTexture>>,
) -> Result<Readable<'a>, &'static str> {
    crate::barriers::flush(list);
    let mut done: Vec<*const HostTexture> = Vec::new();
    let (mut to, mut back) = (Vec::new(), Vec::new());
    for copy in reads {
        if done.contains(&Arc::as_ptr(copy)) {
            continue;
        }
        done.push(Arc::as_ptr(copy));
        match list.guide_layout_of_now(copy, 0) {
            None => {}
            Some(crate::barriers::LAYOUT_UNDEFINED) => return Err("a raw reflection input has no defined layout"),
            Some(layout) if crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE) => {}
            Some(layout) => {
                let [enter, leave] =
                    crate::barriers::around(&copy.texture, [0; 6], layout, crate::barriers::ACCESS_SHADER_RESOURCE);
                to.push(enter);
                back.push(leave);
            }
        }
    }
    if !to.is_empty() {
        list.mark_work();
        crate::barriers::record_textures7(&list.list7, &to);
    }
    Ok(Readable { list, back })
}

fn record_energy(list: &HostList, token: Token, opaque: &Opaque, boot: Option<BootFrame>) -> Result<(), &'static str> {
    let reads = [&opaque.samples.copy, &opaque.material.copy, &opaque.exposure.copy];
    let _readable = readable(list, reads.into_iter().chain(&opaque.title_rays))?;
    let fault = state::fault();
    let ray_grid = trace_grid(opaque.extent);
    let readback = energy::record(
        list,
        energy::Inputs {
            samples: opaque.samples.resource(),
            rays: &opaque.rays,
            ray_grid,
            material: opaque.material.resource(),
            material_srv: opaque.material.srv(),
            exposure: opaque.exposure.resource(),
            exposure_srv: opaque.exposure.srv(),
        },
        [opaque.outputs[0].target(), opaque.outputs[1].target()],
        opaque.extent,
        energy::Params {
            scales: opaque.scales.energy([0, 4]),
            frame: opaque.frame.energy([0x190, 0x90, 0x74]),
            keep_mask: token.knobs.keep,
            force_unit_factor: unit_factor(fault),
            tint: tint(fault),
        },
        state::words_asked().then(|| u64::from(token.serial)),
    )?;
    if let Some(frame) = boot {
        state::boot_producer(list, frame, Producer::Energy);
    } else {
        state::note_energy();
    }
    if let Some(readback) = readback {
        let mut seen = seen();
        if seen.readbacks.len() >= READBACKS_KEPT {
            seen.readbacks.remove(0);
        }
        seen.readbacks.push(readback);
    }
    Ok(())
}

fn boot_opaque(
    list: &HostList,
    frame: BootFrame,
    bindings: impl FnOnce() -> Result<Opaque, &'static str>,
) -> Result<(), &'static str> {
    let result = bindings().and_then(|opaque| record_energy(list, frame.token, &opaque, Some(frame)));
    if let Err(why) = result {
        state::boot_refused(frame, why);
    }
    result
}

fn resolved(list: &HostList, lookup: Lookup<'_>) -> bool {
    let Some(value) = frame_value(lookup) else {
        state::forget_resolve();
        sighted(None, Sight::Resolve);
        return false;
    };
    let token = token_at(Some(value));
    if !token.issued || !(token.raw || asked()) {
        state::resolved(value, true);
        return false;
    }
    let result = opaque(list, lookup, token, None).and_then(|bindings| {
        if token.raw {
            record_energy(list, token, &bindings, None)?;
        }
        Ok(())
    });
    match result {
        Ok(()) => {
            state::resolved(value, true);
            token.raw
        }
        Err(why) => {
            if !OUTPUT_REFUSALS.contains(&why) {
                blocked(why);
            }
            state::resolved(value, false);
            false
        }
    }
}

struct Layered {
    samples: Bound,
    owners: Bound,
    outputs: [(Bound, u32); 2],
    extent: [u32; 2],
}

fn layer_outputs(
    results: [Result<(Bound, u32), &'static str>; 2],
) -> Result<[(Bound, u32); 2], &'static str> {
    match results {
        [Ok(first), Ok(second)] => Ok([first, second]),
        [Ok(only), Err(_)] | [Err(_), Ok(only)] => Ok([only.clone(), only]),
        [Err(first), Err(second)] => {
            blocked_output(OUTPUT_REFUSALS[2], LAYER_OUTPUTS[0], first);
            blocked_output(OUTPUT_REFUSALS[3], LAYER_OUTPUTS[1], second);
            Err(OUTPUT_REFUSALS[2])
        }
    }
}

fn layer_bindings(list: &HostList, lookup: Lookup<'_>) -> Result<Layered, &'static str> {
    let outputs = LAYER_OUTPUTS.map(|slot| {
        let (target, layout) = output(list, lookup, slot, true)?;
        if target.format() != DXGI_FORMAT_R32_UINT {
            return Err("UAV does not hold packed R32_UINT reflection color");
        }
        Ok((target, layout))
    });
    let outputs = layer_outputs(outputs)?;
    let samples = input(lookup, LAYER_SAMPLES, "the layer samples are not bound")?;
    let owners = input(lookup, LAYER_OWNERS, "the layer owners are not bound")?;
    Ok(Layered {
        samples,
        owners,
        outputs,
        extent: live_render()?,
    })
}

fn record_layer(list: &HostList, layer: layers::Layer, token: Token, layered: &Layered) -> Result<(), &'static str> {
    let [(first, _), (second, _)] = &layered.outputs;
    if [first, second].iter().any(|output| {
        output.resource() == layered.samples.resource() || output.resource() == layered.owners.resource()
    }) {
        return Err("a layer output aliases a layer input");
    }
    let pass = layers::plan(
        layer,
        layers::Inputs {
            samples: layered.samples.resource(),
            sample_format: layered.samples.format(),
            sample_srv: layered.samples.srv(),
            owners: layered.owners.resource(),
            owner_srv: layered.owners.srv(),
        },
        [first.target(), second.target()],
        layered.extent,
        token.knobs.keep,
        tint(state::fault()),
    )?;
    let _readable = readable(list, [&layered.samples.copy, &layered.owners.copy])?;
    let (to, back): (Vec<_>, Vec<_>) = layered.outputs.iter().enumerate().filter_map(|(i, (target, layout))| {
        let same = i == 1 && first.resource() == second.resource();
        (!same && !crate::barriers::holds(*layout, crate::barriers::ACCESS_UNORDERED_ACCESS))
            .then(|| surfaces::bracket(target.resource(), surfaces::Use::Write, *layout))
    }).map(|[enter, leave]| (enter, leave)).unzip();
    crate::barriers::record_textures7(&list.list7, &to);
    pass.record(list);
    crate::barriers::record_textures7(&list.list7, &back);
    Ok(())
}

fn boot_layer(
    list: &HostList,
    frame: BootFrame,
    layer: layers::Layer,
    bindings: Result<Layered, &'static str>,
) -> Result<(), &'static str> {
    let result = bindings.and_then(|bindings| record_layer(list, layer, frame.token, &bindings));
    state::boot_producer(list, frame, Producer::Layer { recorded: result.is_ok() });
    result
}

fn layered(list: &HostList, layer: layers::Layer, lookup: Lookup<'_>) -> bool {
    let token = sighted(frame_value(lookup), Sight::Sibling);
    if !token.issued || !(token.raw || asked()) {
        return false;
    }
    let bindings = match layer_bindings(list, lookup) {
        Ok(bindings) => bindings,
        Err(why) => {
            refuse(token, why);
            return false;
        }
    };
    if !token.raw {
        return false;
    }
    match record_layer(list, layer, token, &bindings) {
        Ok(()) => state::note_layer(),
        Err(why) => state::taint(Taint::Refused(why)),
    }
    true
}

fn with_boot_view<T>(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    f: impl FnOnce(&mut BootView) -> T,
) -> Result<T, &'static str> {
    let mut seen = seen();
    let grid = trace_grid(render);
    if frame.generation != state::boot_generation() {
        return Err("the trace belongs to a retired render generation");
    }
    seen.boot_views.retain(|view| view.generation == frame.generation);
    let index = match seen.boot_views.iter().position(|view| {
        view.depth == *depth && view.render == render && view.grid == grid
    }) {
        Some(index) => index,
        None => {
            if seen.boot_views.len() >= 4 {
                return Err("too many raw reflection depth routes");
            }
            let host = crate::host::host().ok_or("no host device for raw reflection trace")?;
            seen.boot_views.push(BootView {
                generation: frame.generation, depth: depth.clone(), render, grid,
                distance: stable_texture(grid, DXGI_FORMAT_R16G16_FLOAT)?,
                owners: stable_texture(grid, DXGI_FORMAT_R32_UINT)?,
                stamp: hit::boot_stamp(&host.device)?,
                clock: hit::clock()?,
                captures: Vec::new(),
            });
            seen.boot_views.len() - 1
        }
    };
    Ok(f(&mut seen.boot_views[index]))
}

fn matches_viewport(render: [u32; 2], viewport: [f32; 4]) -> bool {
    let [x, y, w, h] = viewport;
    x == 0.0 && y == 0.0 && w.is_finite() && h.is_finite()
        && [w, h].map(|v| v.round() as u32) == render
}

fn boot_trace(
    list: &HostList,
    frame: BootFrame,
    lookup: Lookup<'_>,
    slots: [Slot; 3],
    viewport: Option<[f32; 4]>,
) {
    let capture = || {
        let render = live_render()?;
        if viewport.is_some_and(|viewport| !matches_viewport(render, viewport)) {
            return Ok(());
        }
        let grid = trace_grid(render);
        let depth = bound(lookup, DEPTH).ok_or("the trace depth is not bound")?;
        distance::depth_view(depth.resource(), render)?;
        let distance = input(lookup, slots[0], "the trace distance is not bound")?;
        let owners = input(lookup, slots[1], "the trace owners are not bound")?;
        energy::check_texture(distance.resource(), grid, DXGI_FORMAT_R16G16_FLOAT)?;
        energy::check_texture(owners.resource(), grid, DXGI_FORMAT_R32_UINT)?;
        let camera = constants::<480>(lookup(slots[2].0, slots[2].1))
            .and_then(|bytes| hit::Camera::of_bytes(&bytes))
            .ok_or("the raw trace camera is unavailable")?;
        let pair = [distance.copy.clone(), owners.copy.clone()];
        let reserved = with_boot_view(frame, depth.resource(), render, |view| {
            view.reserve(frame, pair).then(|| {
                (view.distance.clone(), view.owners.clone(), view.stamp.clone(), view.clock.clone())
            })
        })?;
        let Some((hit, words, stamp, clock)) = reserved else {
            return Ok(());
        };
        let view = hit::View { frame: frame.sequence, depth_serial: depth.resource().as_raw() as u64, render };
        let written = (|| {
            copy_to_stable(list, &distance.copy, &hit, grid, DXGI_FORMAT_R16G16_FLOAT)?;
            copy_to_stable(list, &owners.copy, &words, grid, DXGI_FORMAT_R32_UINT)?;
            hit::mark_boot(list, &stamp, &clock, camera, view, state::fault() == Some(Fault::Stamp))?;
            list.hold(Box::new(depth.copy.clone()));
            Ok::<(), &'static str>(())
        })();
        with_boot_view(frame, depth.resource(), render, |view| {
            if written.is_ok() {
                if let Some(capture) = view.captures.iter_mut().find(|capture| capture.frame == frame) {
                    capture.camera = Some(camera);
                }
            } else {
                view.captures.retain(|capture| capture.frame != frame || capture.camera.is_some());
            }
        })?;
        written?;
        Ok::<(), &'static str>(())
    };
    if let Err(why) = capture() {
        blocked(why);
    }
}

pub(crate) fn boot_trace_camera(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    jitter: [f32; 2],
) -> Option<hit::Camera> {
    let seen = seen();
    let view = seen.boot_views.iter()
        .find(|view| view.generation == frame.generation && view.depth == *depth && view.render == render)?;
    [frame.sequence, frame.sequence.saturating_sub(1)].into_iter().find_map(|sequence| {
        let camera = view.captures.iter().find(|capture| capture.frame.sequence == sequence)?.camera?;
        hit::jitter_matches(camera.jitter_pixels(render), jitter).then_some(camera)
    })
}

pub(crate) fn boot_hit_trace(
    frame: BootFrame,
    depth: &ID3D12Resource,
    render: [u32; 2],
    camera: hit::Camera,
) -> Result<hit::Matched, &'static str> {
    distance::depth_view(depth, render)?;
    with_boot_view(frame, depth, render, |view| hit::Matched {
        distance: view.distance.clone(), owners: view.owners.clone(),
        grid: view.grid, camera,
        view: hit::View { frame: frame.sequence, depth_serial: depth.as_raw() as u64, render },
        stamp: view.stamp.clone(), clock: view.clock.clone(),
    })
}

fn traced(
    list: &HostList,
    lookup: Lookup<'_>,
    slots: [Slot; 3],
    viewport: Option<[f32; 2]>,
    token: Token,
) -> Result<(), &'static str> {
    let render = live_render()?;
    if let Some(drawn) = viewport.map(|size| size.map(|n| n.round() as u32))
        && drawn != render
    {
        let n = OTHER_VIEWS.fetch_add(1, Relaxed) + 1;
        if said(n) {
            tracing::info!(
                "LEILA_RR_RAW_TRACE_OTHER_VIEW n={n} viewport={}x{} render={}x{}",
                drawn[0],
                drawn[1],
                render[0],
                render[1]
            );
        }
        return Ok(());
    }
    let distance = bound(lookup, slots[0]).ok_or("the trace distance is not bound")?;
    let owners = bound(lookup, slots[1]).ok_or("the trace owners are not bound")?;
    let camera = constants::<480>(lookup(slots[2].0, slots[2].1)).ok_or("the trace view constants are unreadable")?;
    let depth = bound(lookup, DEPTH).ok_or("the trace depth is not bound")?;
    let frame = state::frame_of(token);
    let depth_serial = depth.resource().as_raw() as u64;
    let view = match viewport {
        Some(viewport) => hit::View::from_drawn_viewport(frame, depth_serial, viewport)?,
        None => hit::View { frame, depth_serial, render },
    };
    if !token.raw {
        return Ok(());
    }
    hit::note(
        list,
        view,
        trace_grid(render),
        distance.resource(),
        owners.resource(),
        &camera,
        state::fault() == Some(Fault::Stamp),
    )?;
    let mut seen = seen();
    if seen.traces.len() >= TRACES_KEPT {
        seen.traces.remove(0);
    }
    seen.traces.push(Traced { frame, distance: distance.copy, owners: owners.copy });
    Ok(())
}

fn capture(list: &HostList, lookup: Lookup<'_>, slots: [Slot; 3], viewport: Option<[f32; 2]>, token: Token) {
    if let Err(why) = traced(list, lookup, slots, viewport, token) {
        blocked(why);
    }
}

pub(crate) fn trace_stages(mut programs: impl Iterator<Item = u64> + Clone) -> bool {
    programs.clone().any(|program| program == TRACE_VERTEX) && programs.any(|program| TRACE_PIXEL.contains(&program))
}

pub(crate) fn trace_drawn(list: &HostList, viewport: Option<[f32; 4]>, lookup: Lookup<'_>) {
    let Some(viewport) = viewport else { return };
    if let Some(frame) = state::boot_frame() {
        boot_trace(list, frame, lookup, DRAWN_TRACE, Some(viewport));
        return;
    }
    let [x, y, w, h] = viewport;
    if x != 0.0 || y != 0.0 {
        return;
    }
    let viewport = Some([w, h]);
    let token = match frame_value(lookup) {
        Some(value) => token_at(Some(value)),
        None => sighted(None, Sight::Sibling),
    };
    if viewport.is_none() || !token.issued || !(token.raw || asked()) {
        return;
    }
    capture(list, lookup, DRAWN_TRACE, viewport, token);
}

fn prepare() {
    if PREPARED.load(Relaxed) || !state::preparing() {
        return;
    }
    PREPARED.store(true, Relaxed);
    let made = |pass: HostPass, result: Result<(), &'static str>| {
        if let Err(why) = result {
            tracing::warn!("LEILA_RR_RAW_HOST_PASS pass={} refused=\"{why}\"", pass.name());
        }
        state::note_host_pso(pass, result.is_ok());
    };
    made(HostPass::Energy, energy::prepare());
    made(HostPass::Water, layers::prepare());
    made(HostPass::Alpha, layers::prepare());
    made(HostPass::Distance, distance::prepare().and_then(|()| hit::prepare()));
    if state::words_asked()
        && let Err(why) = energy::prepare_counts()
    {
        tracing::warn!("LEILA_RR_RAW_WORDS refused=\"{why}\"");
    }
}

fn poll_words() {
    seen().readbacks.retain(|readback| match readback.poll() {
        Ok(Some(counts)) => {
            state::note_words(state::Words {
                serial: counts.serial as u16,
                sentinel: counts.sentinel,
                canon_nan: counts.canon_nan,
            });
            false
        }
        Ok(None) => true,
        Err(_) => false,
    });
}

fn unit_factor(fault: Option<Fault>) -> f32 {
    if fault == Some(Fault::Energy) { 1.0 } else { 0.0 }
}

fn tint(fault: Option<Fault>) -> f32 {
    if fault == Some(Fault::Tint) { 1.3 } else { 1.0 }
}

const STAMP_POLLS: usize = 16;

fn drain_stamps(
    mut poll: impl FnMut() -> Result<Option<(u64, hit::Stamp)>, (u64, &'static str)>,
    mut report: impl FnMut(u64, bool, Option<&'static str>),
) {
    for _ in 0..STAMP_POLLS {
        match poll() {
            Ok(None) => return,
            Ok(Some((serial, stamp))) => report(serial, stamp == hit::Stamp::Matched, None),
            Err((serial, why)) => report(serial, false, Some(why)),
        }
    }
}

pub(crate) fn poll_stamps() {
    state::poll_boot_reports();
    drain_stamps(hit::poll_stamp, |serial, matched, lost| {
        if let Some(why) = lost {
            blocked(why);
        }
        state::stamped(serial, matched);
    });
}

fn present_armed(list: &HostList) {
    prepare();
    poll_stamps();
    poll_words();
    let present = crate::queue::presented();
    if present.is_multiple_of(120) {
        let counts = surfaces::counts();
        tracing::info!(
            present, water_captured = counts.water_captured, glass_captured = counts.glass_captured,
            water_recorded = counts.water_recorded, glass_recorded = counts.glass_recorded, water_dropped = counts.water_dropped,
            glass_dropped = counts.glass_dropped, owners_dropped = counts.owners_dropped,
            water_no_owners = counts.water_no_owners, glass_no_owners = counts.glass_no_owners,
            water_unused = counts.water_unused, glass_unused = counts.glass_unused,
            water_superseded = counts.water_superseded, glass_superseded = counts.glass_superseded,
            ring_miss = counts.ring_miss, predicated_captures = counts.predicated_captures,
            "LEILA_RR_RAW_SURFACES"
        );
    }
    let clock = if state::boot_mode() {
        Some(present + 1)
    } else {
        state::clock()
    };
    if let Some(clock) = clock
        && let Err(why) = hit::present(list, clock)
    {
        blocked(why);
    }
    if state::boot_mode() {
        watch();
    }
}

const TELL_AFTER: u32 = 180;
const TELL_AFTER_TIME: Duration = Duration::from_secs(10);
const TELL_FOR: u32 = 900;
const AWAY_AFTER: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    NoWorld,
    Cleaned,
    Raw,
}

struct Notice {
    raw: Option<(Instant, u32)>,
    away: u32,
    left: Option<u32>,
    told: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tell {
    Show,
    Hide,
}

impl Notice {
    const fn new() -> Self {
        Self { raw: None, away: 0, left: None, told: false }
    }

    fn step(&mut self, shown: Shown, now: Instant) -> Option<Tell> {
        self.away = if shown == Shown::NoWorld { self.away.saturating_add(1) } else { 0 };
        let away = self.away >= AWAY_AFTER;
        match shown {
            Shown::Raw => {
                let (since, frames) = self.raw.unwrap_or((now, 0));
                self.raw = Some((since, frames.saturating_add(1)));
            }
            Shown::NoWorld if !away => {}
            Shown::NoWorld | Shown::Cleaned => self.raw = None,
        }
        if let Some(left) = self.left {
            self.left = (shown != Shown::Cleaned && !away && left > 1).then(|| left - 1);
            self.told = !away;
            return self.left.is_none().then_some(Tell::Hide);
        }
        let stays = self.raw.is_some_and(|(since, frames)| frames >= TELL_AFTER && now.duration_since(since) >= TELL_AFTER_TIME);
        if self.told || !stays || shown != Shown::Raw {
            return None;
        }
        self.told = true;
        self.left = Some(TELL_FOR);
        Some(Tell::Show)
    }
}

fn sentences(text: &str) -> Vec<&str> {
    text.split_inclusive(['.', '\u{3002}']).map(str::trim).filter(|line| !line.is_empty()).collect()
}

fn watch() {
    static NOTICE: Mutex<Notice> = Mutex::new(Notice::new());
    let shown = if crate::dlss::raw_render().is_none() || !state::boot_drawn() {
        Shown::NoWorld
    } else if !crate::rr::running() || boot_failing() {
        Shown::Raw
    } else {
        Shown::Cleaned
    };
    let tell = NOTICE.lock().unwrap_or_else(|e| e.into_inner()).step(shown, Instant::now());
    match tell {
        Some(Tell::Show) => {
            use crate::overlay::{Band, Panel, Row, Span, Tone};
            tracing::warn!("raw reflections: no cleaned picture for {TELL_AFTER} frames of the world and {} s, the player is told", TELL_AFTER_TIME.as_secs());
            let rows = sentences(leila_core::i18n::text("status.raw_reflections_stopped"))
                .into_iter()
                .enumerate()
                .map(|(at, line)| Row {
                    band: if at == 0 { Band::Title } else { Band::Plain },
                    spans: vec![Span {
                        column: 0,
                        text: line.to_owned(),
                        tone: if at == 0 { Tone::Heading } else { Tone::Text },
                    }],
                })
                .collect();
            crate::overlay::show_painted_at_top(crate::overlay::card::panel(Panel { columns: 0, rows }.fit(0)));
        }
        Some(Tell::Hide) => crate::overlay::hide_top(),
        None => {}
    }
}

fn present_with(armed: bool, run: impl FnOnce()) {
    if armed {
        run();
    }
}

pub(crate) fn present(list: &HostList) {
    present_with(armed(), || present_armed(list));
}

pub(crate) fn begin_eval(reconstruction_capable: bool) -> state::Eval {
    if !armed() || state::boot_mode() {
        return state::Eval::STOCK;
    }
    let eval = state::begin_eval(reconstruction_capable);
    EVAL_RAW.store(eval.raw, Relaxed);
    eval
}

pub(crate) fn evaluated(reconstructed: Option<bool>) -> bool {
    state::boot_mode() || state::evaluated(reconstructed)
}

pub(crate) fn replaces_snapshot() -> bool {
    replaces_hit() && frame_token().raw
}

pub(crate) fn replaces_hit() -> bool {
    armed() && (state::boot_mode() || EVAL_RAW.load(Relaxed))
}

fn hit_chain(
    list: &HostList,
    token: Token,
    depth: &ID3D12Resource,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    render: [u32; 2],
    jitter: [f32; 2],
) -> Result<(), &'static str> {
    let frame = state::frame_of(token);
    let trace = hit::take(hit::View { frame, depth_serial: depth.as_raw() as u64, render }, jitter)?;
    let copies = seen()
        .traces
        .iter()
        .rev()
        .find(|traced| {
            traced.frame == frame && traced.distance.texture == trace.distance && traced.owners.texture == trace.owners
        })
        .map(|traced| (traced.distance.clone(), traced.owners.clone()))
        .ok_or("the trace of this frame is no longer held")?;
    let _readable = readable(list, [&copies.0, &copies.1])?;
    record_surface_chain(list, &trace, depth, diffuse_albedo, targets, jitter, token, Some(surfaces::FrameKey::Legacy(frame)))
}

pub(crate) fn record_surface_chain(
    list: &HostList,
    trace: &hit::Matched,
    depth: &ID3D12Resource,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    jitter: [f32; 2],
    token: Token,
    key: Option<surfaces::FrameKey>,
) -> Result<(), &'static str> {
    let render = trace.view.render;
    let surface_guides = token.raw && token.knobs.guides;
    let held = key.filter(|_| surface_guides).map(surfaces::take_for_eval).unwrap_or_default();
    let policy = if surface_guides { surfaces::GuidePolicy::Surfaces } else { surfaces::GuidePolicy::Off };
    let mut layers = held.layers(list, surfaces::Scene { depth, render, grid: trace.grid, diffuse_albedo, policy });
    let inputs = ChainInputs { water: layers.water.take(), glass: layers.glass.take(), motion: None };
    let (water, glass) = (inputs.water.is_some(), inputs.glass.is_some());
    let result = record_chain(list, trace, depth, targets, render, jitter, token.serial, inputs);
    drop(layers);
    result.map(|_| surfaces::note_recorded(water, glass))
}

struct ChainInputs<'a> {
    pub water: Option<guides::water::Inputs<'a>>,
    pub glass: Option<guides::glass::Inputs<'a>>,
    pub motion: Option<guides::ChainMotion<'a>>,
}

fn record_chain<'a>(
    list: &HostList,
    trace: &'a hit::Matched,
    depth: &'a ID3D12Resource,
    targets: guides::Targets<'a>,
    render: [u32; 2],
    jitter: [f32; 2],
    serial: u16,
    inputs: ChainInputs<'a>,
) -> Result<guides::ChainOutput<'a>, &'static str> {
    guides::record_chain(list, guides::Chain {
        trace, depth, targets, render, jitter, serial,
        water: inputs.water, glass: inputs.glass, motion: inputs.motion,
    })
}

pub(crate) fn guide_hit(
    list: &HostList,
    depth: Option<&ID3D12Resource>,
    diffuse_albedo: &ID3D12Resource,
    targets: guides::Targets<'_>,
    render: [u32; 2],
    jitter: [f32; 2],
) -> bool {
    let token = state::evaluating();
    let written = match depth {
        Some(depth) if token.raw => hit_chain(list, token, depth, diffuse_albedo, targets, render, jitter),
        Some(_) => Err("the evaluated frame is not raw"),
        None => Err("the evaluate has no depth"),
    };
    if let Err(why) = written {
        state::taint(Taint::Refused(why));
    }
    state::note_hit_bound(written.is_ok());
    written.is_ok()
}

pub(crate) fn clear() {
    surfaces::clear();
    if !armed() {
        return;
    }
    poll_stamps();
    state::reset_boot_generation();
    hit::clear();
    guides::clear();
    let mut seen = seen();
    seen.rays.clear();
    seen.boot_prepass_rays = None;
    seen.boot_rays = None;
    seen.boot_views.clear();
    seen.traces.clear();
    seen.readbacks.clear();
    EVAL_RAW.store(false, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_comes_once_after_a_long_stretch_of_the_world_without_a_cleaned_picture() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut notice = Notice::new();
        for n in 0..199 {
            assert_eq!(notice.step(Shown::Raw, at(n * 50)), None);
        }
        assert_eq!(notice.step(Shown::Cleaned, at(9_950)), None, "one good frame starts the count again");
        assert!((0..200).all(|n| notice.step(Shown::Raw, at(10_000 + n * 50)).is_none()));
        assert_eq!(notice.step(Shown::Raw, at(20_000)), Some(Tell::Show));
        assert!((1..TELL_FOR).all(|_| notice.step(Shown::Raw, at(20_050)).is_none()));
        assert_eq!(notice.step(Shown::Raw, at(60_000)), Some(Tell::Hide));
        assert!((0..TELL_AFTER * 3).all(|n| notice.step(Shown::Raw, at(60_000 + u64::from(n) * 50)).is_none()));
    }

    #[test]
    fn the_message_needs_frames_and_time_and_never_comes_while_the_title_loads() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut notice = Notice::new();
        assert!((0..TELL_AFTER * 3).all(|n| notice.step(Shown::Raw, at(u64::from(n) * 5)).is_none()), "too short a time");
        let mut notice = Notice::new();
        assert!((0..120).all(|n| notice.step(Shown::Raw, at(n * 70)).is_none()));
        assert!((0..5_000).all(|n| notice.step(Shown::NoWorld, at(8_400 + n * 3)).is_none()), "a loading screen");
        assert!((0..TELL_AFTER - 1).all(|n| notice.step(Shown::Raw, at(23_400 + u64::from(n) * 100)).is_none()), "counted anew behind it");
        assert_eq!(notice.step(Shown::Raw, at(42_000)), Some(Tell::Show));
        let hidden = (0..AWAY_AFTER).filter_map(|_| notice.step(Shown::NoWorld, at(42_010))).collect::<Vec<_>>();
        assert_eq!(hidden, [Tell::Hide], "gone once the title loads");
        assert_eq!((0..TELL_AFTER * 2).filter_map(|n| notice.step(Shown::Raw, at(50_000 + u64::from(n) * 100))).collect::<Vec<_>>(), [Tell::Show]);
        assert_eq!(notice.step(Shown::Cleaned, at(90_000)), Some(Tell::Hide), "gone as soon as it runs again");
        assert_eq!(notice.step(Shown::Cleaned, at(90_050)), None);
    }

    #[test]
    fn the_message_has_a_row_for_every_sentence() {
        assert_eq!(sentences("It has stopped. Restart the game."), ["It has stopped.", "Restart the game."]);
        assert_eq!(sentences("\u{5df2}\u{505c}\u{6b62}\u{3002}\u{8bf7}\u{91cd}\u{542f}\u{3002}").len(), 2);
    }

    #[test]
    fn rrraw_resolve_output_accepts_uav_layouts_and_refuses_srv_layouts_and_counters() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut fixture = energy::tests::Fixture::on_device(host.device.clone());
        let texture = fixture.texture([4, 4], DXGI_FORMAT_R32_UINT, 4, &[0; 64], energy::GUIDES_READ, true);
        let read_only = stable_texture([4, 4], DXGI_FORMAT_R32_UINT).unwrap();
        for (layout, opaque) in [
            (D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, true),
            (D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS, true),
            (D3D12_BARRIER_LAYOUT_SHADER_RESOURCE, false),
            (D3D12_BARRIER_LAYOUT_COMMON, false),
            (D3D12_BARRIER_LAYOUT_UNDEFINED, false),
        ] {
            let resolve = |_| Some(Bound {
                copy: Arc::new(HostTexture::new_for_test(texture.clone(), layout.0 as u32)),
                words: None, title: std::ptr::null(),
            });
            assert_eq!(output_view(&list, View::Unordered(1, 0, None), resolve, false).is_ok(), opaque);
            assert_eq!(output_view(&list, View::Unordered(1, 0, None), resolve, true).map(|(_, layout)| layout),
                if layout == D3D12_BARRIER_LAYOUT_UNDEFINED { Err("UAV layout is UNDEFINED") } else { Ok(layout.0 as u32) });
            assert_eq!(output_view(&list, View::Shader(1, None), resolve, true).err(), Some("descriptor is an SRV"));
            assert_eq!(output_view(&list, View::Unordered(1, 2, None), resolve, true).err(), Some("UAV has a counter"));
        }
        let forged = |_| Some(Bound {
            copy: Arc::new(HostTexture::new_for_test(read_only, crate::barriers::LAYOUT_COMMON)),
            words: None, title: std::ptr::null(),
        });
        assert_eq!(
            output_view(&list, View::Unordered(1, 0, None), forged, true).err(),
            Some("host texture lacks ALLOW_UNORDERED_ACCESS")
        );
        list.close();
    }

    #[test]
    fn rrraw_gpu_water_bias_uses_a_dedicated_snapshot() {
        let host = crate::host::host().unwrap();
        let list = host.new_list().unwrap();
        let size = surfaces::BIAS_BYTES as u64;
        let source = hit::make_buffer(
            &host.device, size, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        ).unwrap();
        let (upload, mapped) = host.upload_buffer(crate::hostmem::Pool::Bind, size).unwrap();
        let bias_at = size - 4;
        unsafe {
            mapped.add(bias_at as usize).cast::<u32>().write_unaligned(0.375f32.to_bits());
            list.list.CopyBufferRegion(&source, 0, &upload, 0, size);
        }
        let snapshot = snapshot_water_bias(&list, energy::BufferSlice {
            resource: &source, offset: 0, size: size as u32,
        }).unwrap();
        assert_ne!(snapshot, source);
        let readback = hit::make_buffer(
            &host.device, 4, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        ).unwrap();
        let barrier = crate::barriers::Buffer::whole(
            [crate::barriers::SYNC_ALL, crate::barriers::SYNC_COPY],
            [crate::barriers::ACCESS_SHADER_RESOURCE, crate::barriers::ACCESS_COPY_SOURCE],
            &snapshot,
        );
        crate::barriers::record_buffers(&list, &[barrier]);
        unsafe { list.list.CopyBufferRegion(&readback, 0, &snapshot, bias_at, 4) };
        list.close();
        host.wait_for_test(&[&list]);
        let mut mapped = std::ptr::null_mut();
        unsafe {
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 4 }), Some(&mut mapped)).unwrap();
            assert_eq!(mapped.cast::<u32>().read_unaligned(), 0.375f32.to_bits());
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }

    fn forbidden(_: usize, _: u64) -> Option<View> {
        panic!("an unarmed boot looked a binding up");
    }

    #[test]
    fn rr_raw_unset_flag_makes_every_wired_entry_a_false_branch() {
        assert!(!armed());
        assert_eq!(state::role_of(state::RESOLVE), None);
        present_with(armed(), || panic!("an unarmed boot ran the present work"));
        assert_eq!(begin_eval(true), state::Eval::STOCK);
        assert!(evaluated(Some(false)));
        assert!(!replaces_hit());
        assert!(!replaces_snapshot());
        clear();
        assert_eq!(PREPARED.load(Relaxed), false);
        assert_eq!(BLOCKS.load(Relaxed), 0);
        assert_eq!(state::evaluating(), Token::STOCK);
        let looked = std::panic::catch_unwind(|| frame_value(&forbidden));
        assert!(looked.is_err(), "the control: the lookup an armed entry makes does panic here");

        let mut ran = false;
        present_with(true, || ran = true);
        assert!(ran, "the control: the same call runs the present work when armed");
    }

    #[test]
    fn rr_raw_drawn_trace_is_recognized_by_its_vertex_and_either_pixel_program() {
        for pixel in TRACE_PIXEL {
            assert!(trace_stages([TRACE_VERTEX, pixel].into_iter()));
            assert!(trace_stages([pixel, TRACE_VERTEX].into_iter()));
            assert!(!trace_stages([pixel].into_iter()), "the control: the pixel program alone is another draw");
        }
        assert!(!trace_stages([TRACE_VERTEX, state::RESOLVE].into_iter()));
        assert!(!trace_stages([TRACE_VERTEX].into_iter()));
    }

    #[test]
    fn rr_raw_fence_delayed_stamp_reports_the_original_serial() {
        use hit::Stamp::{Matched, Mismatched};
        let mut reports = [
            Ok(Some((65_539, Mismatched))), Ok(Some((65_540, Matched))),
            Err((65_541, "lost")), Ok(None), Ok(Some((65_542, Mismatched))),
        ].into_iter();
        let mut verdicts = Vec::new();
        drain_stamps(|| reports.next().unwrap(), |serial, matched, lost| verdicts.push((serial, matched, lost)));
        assert_eq!(verdicts, [(65_539, false, None), (65_540, true, None), (65_541, false, Some("lost"))]);
        let mut count = 0;
        drain_stamps(|| Err((1, "lost")), |_, _, _| count += 1);
        assert_eq!(count, STAMP_POLLS);
    }

    #[test]
    fn rr_raw_secondary_no_record_does_not_read_descriptors_or_revoke_primary() {
        let render = [2560, 1440];
        let primary = [0.0, 0.0, 2560.0, 1440.0];
        assert!(matches_viewport(render, primary));
        let mut active = Some("primary");
        for viewport in [[0.0, 0.0, 1280.0, 720.0], [0.0, 4.0, 2560.0, 1440.0], [0.0, 0.0, f32::NAN, 1440.0]] {
            if matches_viewport(render, viewport) {
                active = None;
            }
        }
        assert_eq!(active, Some("primary"));
    }

    #[test]
    fn rr_raw_fault_magnitudes_are_the_exact_off_values_without_a_fault() {
        assert_eq!((unit_factor(None).to_bits(), tint(None).to_bits()), (0.0f32.to_bits(), 1.0f32.to_bits()));
        assert_eq!((unit_factor(Some(Fault::Tint)), tint(Some(Fault::Energy))), (0.0, 1.0));
        assert_eq!((unit_factor(Some(Fault::Energy)), tint(Some(Fault::Tint))), (1.0, 1.3), "the control: each fault moves its own value");
    }

    #[test]
    fn rr_raw_constants_are_read_as_words_and_floats_at_their_offsets() {
        let mut bytes = [0u8; FRAME_BYTES];
        bytes[FRAME_VALUE..FRAME_VALUE + 4].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        bytes[0x190..0x194].copy_from_slice(&1.5f32.to_le_bytes());
        bytes[0x90..0x94].copy_from_slice(&0.25f32.to_le_bytes());
        bytes[0x74..0x78].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(word(&bytes, FRAME_VALUE), 0xdead_beef);
        assert_eq!([float(&bytes, 0x190), float(&bytes, 0x90)], [1.5, 0.25]);
        assert_eq!(float(&bytes, 0x74).to_bits(), 9, "an integer word survives the float carrier bit for bit");
        assert_ne!(word(&bytes, FRAME_VALUE - 4), 0xdead_beef, "the control: the neighbouring word is not the frame value");
    }
}
