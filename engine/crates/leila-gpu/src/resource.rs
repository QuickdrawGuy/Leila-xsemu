#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::NonNull;

use leila_formats::texture;

#[cfg(windows)]
mod demote;

#[cfg(windows)]
mod texres;

#[cfg(windows)]
mod park;

#[cfg(windows)]
pub(crate) mod quality;

#[cfg(windows)]
pub(crate) use park::MOVES as PARK_MOVES;

#[cfg(windows)]
pub(crate) static PARK_CHECK: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
#[cfg(windows)]
pub(crate) const CHECK_MOVED_EARLY: usize = 0;
#[cfg(windows)]
pub(crate) const CHECK_OTHER_EARLY: usize = 1;
#[cfg(windows)]
pub(crate) const CHECK_DEFERRED: usize = 2;
#[cfg(windows)]
pub(crate) const CHECK_FLIPPED: usize = 3;

#[cfg(windows)]
pub(crate) fn park_moved(this: This) -> bool {
    !this.is_null() && resource(this).host.moved.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(windows)]
pub(crate) fn park_moved_shown(this: This) {
    if !this.is_null() {
        resource(this).host.moved.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(windows)]
pub(crate) fn park_check_at_once(this: This) {
    use std::sync::atomic::Ordering::Relaxed;
    if this.is_null() {
        return;
    }
    let Some(copy) = made_copy(this) else { return };
    if copy.holds.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return;
    }
    let i = if park_moved(this) { CHECK_MOVED_EARLY } else { CHECK_OTHER_EARLY };
    PARK_CHECK[i].fetch_add(1, Relaxed);
}

#[cfg(windows)]
pub(crate) fn tex_residency_on() -> bool {
    texres::on()
}

#[cfg(windows)]
pub(crate) fn tex_residency_watching() -> bool {
    texres::watching()
}

#[cfg(windows)]
pub(crate) fn tex_residency_poke() {
    texres::poke();
}

#[cfg(windows)]
pub(crate) fn tex_residency_evicted(this: This) -> bool {
    texres::evicted_tiny(this)
}

#[cfg(windows)]
pub(crate) fn tex_residency_two() -> bool {
    texres::two()
}

#[cfg(windows)]
pub(crate) fn tex_residency_three() -> bool {
    texres::three()
}

#[cfg(windows)]
pub(crate) fn tex_residency_grow(memory: Option<[u64; 4]>, frame: u64) {
    texres::grow_three(memory, frame);
}

#[cfg(windows)]
pub(crate) fn tex_residency_marks_cadence(frame: u64) -> Option<u64> {
    texres::marks_cadence(frame)
}

#[cfg(windows)]
pub(crate) fn tex_residency_marks_read(copied: u64, frame: u64, marked: u64, fresh: u64, nanos: u64) {
    texres::marks_read(copied, frame, marked, fresh, nanos);
}

#[cfg(windows)]
pub(crate) fn tex_residency_urgent(heap_id: u64) -> Vec<u32> {
    texres::urgent(heap_id)
}

#[cfg(windows)]
pub(crate) fn tex_residency_urgent_again(heap_id: u64, slots: Vec<u32>) {
    texres::urgent_again(heap_id, slots);
}

#[cfg(windows)]
pub(crate) fn tex_defrag_on_present(
    host: &crate::host::Host,
    list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    frame: u64,
) -> bool {
    texres::defrag_on_present(host, list, frame)
}

#[cfg(windows)]
pub(crate) fn tex_defrag_sent(fence: u64) {
    texres::defrag_sent(fence);
}

use crate::object::{
    self, E_INVALIDARG, E_OUTOFMEMORY, HEAP, HRESULT, Iid, Object, RESOURCE, S_OK, Table, This,
    guid,
};

pub(crate) const PAGEABLE_IIDS: [Iid; 3] = [
    guid(
        0x63ee58fb,
        0x1268,
        0x4835,
        [0x86, 0xda, 0xf0, 0x08, 0xce, 0x62, 0xf0, 0xd6],
    ),
    guid(
        0x905db94b,
        0xa00c,
        0x4140,
        [0x9d, 0xf5, 0x2b, 0x64, 0xca, 0x9e, 0xa3, 0x57],
    ),
    guid(
        0xc4fec28f,
        0x7966,
        0x4e95,
        [0x9f, 0x94, 0xf4, 0x31, 0xcb, 0x56, 0xc3, 0xb8],
    ),
];
const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x6b3b2502,
        0x6e51,
        0x45b3,
        [0x90, 0xee, 0x98, 0x84, 0x26, 0x5e, 0x8d, 0xf3],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];
const RESOURCE_IIDS: [Iid; 4] = [
    guid(
        0x696442be,
        0xa72e,
        0x4059,
        [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const KIB_64: u64 = 64 << 10;
const MIB_4: u64 = 4 << 20;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapProperties {
    kind: u32,
    cpu_pages: u32,
    pool: u32,
    creation_nodes: u32,
    visible_nodes: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    size: u64,
    properties: HeapProperties,
    alignment: u64,
    flags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResourceDesc {
    dimension: u32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array_size: u16,
    mip_levels: u16,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    layout: u32,
    flags: u32,
}

#[cfg(windows)]
impl ResourceDesc {
    fn levels_from(&self, base: u32) -> ResourceDesc {
        let mut d = *self;
        if base > 0 {
            d.width = (d.width >> base).max(1);
            d.height = (d.height >> base).max(1);
            d.mip_levels -= base as u16;
        }
        d
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AllocationInfo {
    size: u64,
    alignment: u64,
}

#[cfg(test)]
pub(crate) fn readback_test_descriptions() -> (HeapProperties, ResourceDesc) {
    (
        HeapProperties { kind: 1, cpu_pages: 0, pool: 0, creation_nodes: 0, visible_nodes: 0 },
        ResourceDesc {
            dimension: 3, alignment: 0, width: 256, height: 256, depth_or_array_size: 1,
            mip_levels: 1, format: 41, sample_count: 1, sample_quality: 0, layout: 0, flags: 4,
        },
    )
}

#[cfg(test)]
pub(crate) fn target_readback_test_descriptions() -> (HeapProperties, ResourceDesc) {
    let (heap, desc) = readback_test_descriptions();
    (heap, ResourceDesc { format: 61, flags: 1, ..desc })
}

const _: () = assert!(size_of::<HeapProperties>() == 20);
const _: () = assert!(size_of::<HeapDesc>() == 48);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, alignment) == 8);
const _: () = assert!(std::mem::offset_of!(ResourceDesc, flags) == 48);
const _: () = assert!(size_of::<ResourceDesc>() == 56);

const BUFFER: u32 = 1;
const TEXTURE_3D: u32 = 4;

pub(crate) fn element(format: u32) -> Option<(u64, u64)> {
    Some(match format {
        1..=4 => (16, 1),
        5..=8 => (12, 1),
        9..=22 => (8, 1),
        23..=47 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1),
        118..=120 => (3, 1),
        48..=59 | 68 | 69 | 85 | 86 | 115 => (2, 1),
        60..=65 | 190 => (1, 1),
        70..=72 | 79..=81 => (8, 4),
        73..=78 | 82..=84 | 94..=99 => (16, 4),
        _ => return None,
    })
}

fn texel_block(format: u32) -> Option<(u64, u64, u64)> {
    if matches!(format, 68 | 69) {
        return Some((4, 2, 1));
    }
    let (bytes, block) = element(format)?;
    Some((bytes, block, block))
}

pub(crate) fn texture_layout(desc: &ResourceDesc) -> Option<texture::Texture> {
    use texture::{Dimension, TextureDesc};
    const TEXTURE_1D: u32 = 2;
    const TEXTURE_2D: u32 = 3;
    let dimension = match desc.dimension {
        TEXTURE_1D => Dimension::Tex1d,
        TEXTURE_2D => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = texture::layout_swizzle(dimension, desc.layout, desc.flags)?;
    texture::Texture::new(&TextureDesc {
        dimension,
        width: u32::try_from(desc.width).ok()?,
        height: desc.height,
        depth_or_array: u32::from(desc.depth_or_array_size),
        mips: u32::from(desc.mip_levels),
        format: desc.format,
        samples: desc.sample_count.max(1),
        swizzle,
    })
    .ok()
}

fn footprint(desc: &ResourceDesc) -> Option<AllocationInfo> {
    if desc.dimension != BUFFER
        && let Some(t) = texture_layout(desc)
    {
        return layout_footprint(desc, &t);
    }
    let bytes = if desc.dimension == BUFFER {
        desc.width
    } else {
        let (element, block_width, block_height) = texel_block(desc.format)?;
        let (depth, slices) = if desc.dimension == TEXTURE_3D {
            (u64::from(desc.depth_or_array_size), 1)
        } else {
            (1, u64::from(desc.depth_or_array_size))
        };
        let height = u64::from(desc.height);
        let mips = mip_count(desc);
        let mut chain = 0u64;
        for mip in 0..mips.min(64) {
            let w = (desc.width >> mip).max(1).div_ceil(block_width);
            let h = (height >> mip).max(1).div_ceil(block_height);
            let d = (depth >> mip).max(1);
            chain = chain.checked_add(w.checked_mul(h)?.checked_mul(d)?.checked_mul(element)?)?;
        }
        chain
            .checked_mul(slices)?
            .checked_mul(u64::from(desc.sample_count.max(1)))?
    };
    if bytes == 0 {
        return None;
    }
    let minimum = if desc.sample_count > 1 { MIB_4 } else { KIB_64 };
    let alignment = desc.alignment.max(minimum);
    if !alignment.is_power_of_two() {
        return None;
    }
    Some(AllocationInfo {
        size: bytes.checked_next_multiple_of(KIB_64)?,
        alignment,
    })
}

fn layout_footprint(desc: &ResourceDesc, layout: &texture::Texture) -> Option<AllocationInfo> {
    let alignment = desc.alignment.max(layout.alignment);
    if !alignment.is_power_of_two() {
        return None;
    }
    Some(AllocationInfo { size: layout.size.checked_next_multiple_of(alignment)?, alignment })
}

pub(crate) fn pc_format(format: u32) -> u32 {
    match format {
        118 => 45,
        119 => 46,
        120 => 47,
        other => other,
    }
}

pub(crate) fn target_format(format: u32) -> u32 {
    const STAND_INS: [(u32, u32); 3] = [(86, 28), (115, 28), (67, 10)];
    let Some(i) = STAND_INS.iter().position(|&(f, _)| f == format) else {
        return format;
    };
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::*;
        static REFUSED: std::sync::OnceLock<[bool; 3]> = std::sync::OnceLock::new();
        let refused = REFUSED.get_or_init(|| {
            STAND_INS.map(|(f, to)| {
                let Some(host) = crate::host::host() else {
                    return false;
                };
                let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32),
                    ..Default::default()
                };
                let asked = unsafe {
                    host.device.CheckFeatureSupport(
                        D3D12_FEATURE_FORMAT_SUPPORT,
                        (&raw mut support).cast(),
                        size_of_val(&support) as u32,
                    )
                };
                let both = D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0
                    | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0;
                let refused = asked.is_err() || support.Support1.0 & both != both;
                if refused {
                    tracing::info!(format = f, stand_in = to, "the host does not render to this format: a stand-in is used");
                }
                refused
            })
        });
        if refused[i] {
            return STAND_INS[i].1;
        }
    }
    format
}

#[cfg(windows)]
pub(crate) fn stands_in(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let own = pc_format(resource(this).desc.format);
    target_format(own) != own
        && host_resource(this)
            .is_some_and(|host| unsafe { host.GetDesc() }.Format.0 as u32 == target_format(own))
}

pub(crate) static DEPTH_UNORDERED: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(windows)]
pub(crate) fn depth_and_unordered(this: This) -> bool {
    !this.is_null() && resource(this).desc.flags & 6 == 6
}

#[cfg(windows)]
pub(crate) struct Twin {
    pub(crate) colour: std::sync::Arc<HostTexture>,
    pub(crate) behind: std::sync::atomic::AtomicU32,
    pub(crate) through: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
    pub(crate) plane: Option<std::sync::Arc<HostTexture>>,
    pub(crate) plane_views: std::sync::Mutex<Option<windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap>>,
}

#[cfg(windows)]
impl Drop for Twin {
    fn drop(&mut self) {
        TWINS[0].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(windows)]
pub(crate) static TWINS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(windows)]
pub(crate) static PLANES: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(windows)]
pub(crate) fn has_twin(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    if !lazy_twins() {
        return ensure_twin(this).is_some();
    }
    let r = resource(this);
    let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    made.as_ref().is_some_and(|(_, twin)| twin.is_some())
}

#[cfg(windows)]
fn lazy_twins() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LAZY_TWINS").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
fn ensure_twin(this: This) -> Option<std::sync::Arc<Twin>> {
    use std::sync::atomic::Ordering::Relaxed;
    if this.is_null() {
        return None;
    }
    let _ = hosted(this, true)?;
    let r = resource(this);
    let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    let (host, twin) = made.as_mut()?;
    if let Some(existing) = twin.as_ref() {
        return Some(existing.clone());
    }
    if r.host.twin_tried.swap(true, Relaxed) {
        return None;
    }
    let created = twin_texture(&r.desc, &host.texture);
    if r.desc.flags & 6 == 6 {
        tracing::info!(
            resource = ?this,
            desc = ?r.desc,
            twin = created.is_some(),
            "depth texture with unordered access (lazy twin)"
        );
    }
    *twin = created.clone();
    created
}

#[cfg(windows)]
pub(crate) fn twin(this: This) -> Option<std::sync::Arc<Twin>> {
    ensure_twin(this)
}

#[cfg(windows)]
pub(crate) fn twin_resource<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    let twin = ensure_twin(this)?;
    Some(unsafe { &*std::ptr::from_ref(&twin.colour.texture) })
}

#[cfg(windows)]
pub(crate) fn twin_plane_resource<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    let twin = ensure_twin(this)?;
    twin.plane
        .as_ref()
        .map(|p| unsafe { &*std::ptr::from_ref(&p.texture) })
}

#[cfg(windows)]
fn twin_texture(
    desc: &ResourceDesc,
    depth: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
) -> Option<std::sync::Arc<Twin>> {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::Graphics::Direct3D12::*;
    const DEPTH_AND_UNORDERED: u32 = 6;
    const UNORDERED: u32 = 4;
    const UNORDERED_ACCESS: u32 = 0x8;
    const ONE_PLANE: [u32; 2] = [39, 53];
    if desc.dimension == BUFFER || desc.flags & DEPTH_AND_UNORDERED != DEPTH_AND_UNORDERED {
        return None;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_DEPTH_TWINS").is_none_or(|v| v != "0")) {
        return None;
    }
    const WITH_STENCIL: [u32; 2] = [19, 44];
    const R8_TYPELESS: u32 = 60;
    let typeless = family(pc_format(desc.format));
    let stencil = WITH_STENCIL.contains(&typeless);
    static STENCIL_ONLY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let stencil_only = *STENCIL_ONLY
        .get_or_init(|| std::env::var_os("LEILA_DEPTH_TWINS").is_some_and(|v| v == "stencil"));
    if !stencil && stencil_only {
        return None;
    }
    if !(stencil || ONE_PLANE.contains(&typeless)) || desc.sample_count > 1 {
        TWINS[1].fetch_add(1, Relaxed);
        return None;
    }
    let host = crate::host::host()?;
    let mut d = *desc;
    d.layout = 0;
    d.alignment = 0;
    d.flags = UNORDERED;
    d.format = if stencil { R8_TYPELESS } else { typeless };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut texture: Option<ID3D12Resource> = None;
    let made = unsafe {
        host.device.CreateCommittedResource(
            &heap,
            crate::host::not_resident(),
            (&raw const d).cast(),
            D3D12_RESOURCE_STATES(UNORDERED_ACCESS as i32),
            None,
            &mut texture,
        )
    };
    if let Err(e) = made {
        tracing::warn!(error = %e, desc = ?d, "no colour twin for a depth texture");
    }
    let Some(texture) = texture else {
        TWINS[1].fetch_add(1, Relaxed);
        return None;
    };
    let _ = crate::host::resident_soon(&host.device, &texture, false);
    crate::cardledger::made(&host.device, &texture, crate::cardledger::Kind::TwinTexture);
    crate::host::hot(&host.device, &texture);
    crate::host::name(&texture, || {
        format!("depth twin {}x{} f{}", d.width, d.height, d.format)
    });
    let through = if stencil {
        let of = unsafe { depth.GetDesc() };
        let planes = u32::from(of.MipLevels) * u32::from(of.DepthOrArraySize);
        let mut bytes = 0;
        unsafe {
            host.device.GetCopyableFootprints(
                &of,
                planes,
                planes,
                0,
                None,
                None,
                None,
                Some(&mut bytes),
            );
        }
        let Some(buffer) = host.uav_buffer(bytes) else {
            TWINS[1].fetch_add(1, Relaxed);
            return None;
        };
        crate::cardledger::retag(&buffer, crate::cardledger::Kind::TwinTexture);
        Some(buffer)
    } else {
        None
    };
    static NO_PLANE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let no_plane = *NO_PLANE
        .get_or_init(|| std::env::var_os("LEILA_DEPTH_TWINS").is_some_and(|v| v == "nodepth"));
    let plane = if stencil && !no_plane {
        d.format = if (118..=120).contains(&desc.format) {
            53
        } else {
            39
        };
        let mut texture: Option<ID3D12Resource> = None;
        let made = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                crate::host::not_resident(),
                (&raw const d).cast(),
                D3D12_RESOURCE_STATES(UNORDERED_ACCESS as i32),
                None,
                &mut texture,
            )
        };
        if let Err(e) = made {
            tracing::warn!(error = %e, desc = ?d, "no twin for a depth plane");
        }
        texture.map(|texture| {
            let _ = crate::host::resident_soon(&host.device, &texture, false);
            crate::cardledger::made(&host.device, &texture, crate::cardledger::Kind::TwinTexture);
            crate::host::hot(&host.device, &texture);
            crate::host::name(&texture, || {
                format!("depth plane twin {}x{} f{}", d.width, d.height, d.format)
            });
            std::sync::Arc::new(HostTexture::new(texture, UNORDERED_ACCESS))
        })
    } else {
        None
    };
    TWINS[0].fetch_add(1, Relaxed);
    Some(std::sync::Arc::new(Twin {
        colour: std::sync::Arc::new(HostTexture::new(texture, UNORDERED_ACCESS)),
        behind: std::sync::atomic::AtomicU32::new(0),
        through,
        plane,
        plane_views: Default::default(),
    }))
}

pub(crate) fn family(format: u32) -> u32 {
    const FAMILIES: [(u32, u32); 22] = [
        (1, 4),
        (5, 8),
        (9, 14),
        (15, 18),
        (19, 22),
        (23, 25),
        (27, 32),
        (33, 38),
        (39, 43),
        (44, 47),
        (48, 52),
        (53, 59),
        (60, 64),
        (70, 72),
        (73, 75),
        (76, 78),
        (79, 81),
        (82, 84),
        (90, 91),
        (92, 93),
        (94, 96),
        (97, 99),
    ];
    match format {
        87 => 90,
        88 => 92,
        f => FAMILIES
            .iter()
            .find(|&&(first, last)| (first..=last).contains(&f))
            .map_or(f, |&(first, _)| first),
    }
}

pub(crate) const SRGB: [(u32, u32); 3] = [(29, 28), (91, 87), (93, 88)];

pub(crate) static CAST_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub(crate) fn note_cast(kind: &'static str, own: u32, view: u32) {
    if view == 0 || view == own || target_format(view) == own {
        return;
    }
    let typeless = family(own) == own && family(own + 1) == own;
    if typeless {
        return;
    }
    CAST_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    static SEEN: std::sync::Mutex<std::collections::BTreeSet<(&'static str, u32, u32)>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 128 && seen.insert((kind, own, view)) {
        let (fully_typed, relaxed) = casting_support();
        tracing::info!(
            kind,
            texture_format = own,
            view_format = view,
            same_family = family(own) == family(view),
            srgb_pair = SRGB.iter().any(|&(s, l)| (s == view && l == own) || (s == own && l == view)),
            host_casts_fully_typed = fully_typed,
            host_relaxed_casts = relaxed,
            "a view in another format than its typed host texture"
        );
    }
}

#[cfg(windows)]
pub(crate) fn casting_support() -> (bool, bool) {
    use windows::Win32::Graphics::Direct3D12::*;
    static SUPPORT: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    *SUPPORT.get_or_init(|| {
        let Some(host) = crate::host::host() else {
            return (false, false);
        };
        let mut o3 = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        let mut o12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let (a, b) = unsafe {
            (
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS3,
                    (&raw mut o3).cast(),
                    size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS3>() as u32,
                ),
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS12,
                    (&raw mut o12).cast(),
                    size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
                ),
            )
        };
        let support = (
            a.is_ok() && o3.CastingFullyTypedFormatSupported.as_bool(),
            b.is_ok() && o12.RelaxedFormatCastingSupported.as_bool(),
        );
        tracing::info!(fully_typed = support.0, relaxed = support.1, "host format casting");
        support
    })
}

#[cfg(windows)]
pub(crate) fn alias_share() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LEILA_ALIAS_SHARE").unwrap_or_default();
        let on = match asked.as_str() {
            "force" => true,
            "1" => {
                let build = windows_build();
                let held = !on_wine() && build.is_some_and(|b| b < SHARE_FROM_BUILD);
                if held {
                    tracing::info!(
                        build = build.unwrap_or(0),
                        "LEILA_ALIAS_SHARE stays off on this Windows build (#226: its Direct3D 12 removes the device at the first shared texture); LEILA_ALIAS_SHARE=force turns it on"
                    );
                }
                !held
            }
            _ => false,
        };
        on && casting_support().1
    })
}

#[cfg(windows)]
pub(crate) const SHARE_FROM_BUILD: u32 = 26100;

#[cfg(windows)]
pub(crate) fn windows_build() -> Option<u32> {
    if let Some(build) = std::env::var("LEILA_WINDOWS_BUILD").ok().and_then(|v| v.trim().parse().ok()) {
        return Some(build);
    }
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }
    let mut info = OsVersionInfo { size: size_of::<OsVersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, service_pack: [0; 128] };
    (unsafe { RtlGetVersion(&mut info) } == 0).then_some(info.build)
}

#[cfg(windows)]
pub(crate) fn on_wine() -> bool {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    unsafe {
        GetModuleHandleW(windows::core::w!("ntdll.dll"))
            .ok()
            .is_some_and(|ntdll| GetProcAddress(ntdll, windows::core::s!("wine_get_version")).is_some())
    }
}

const CASTABLE_32: [u32; 4] = [42, 43, 41, 67];

const R32_TYPELESS: u32 = 39;

const R9G9B9E5: u32 = 67;

fn castable_kind(format: u32, flags: u32, samples: u32) -> bool {
    const UNORDERED: u32 = 4;
    flags & UNORDERED != 0 && samples <= 1 && (CASTABLE_32.contains(&format) || format == R32_TYPELESS)
}

fn castable_others(format: u32) -> Vec<u32> {
    CASTABLE_32.iter().copied().filter(|&f| f != format).collect()
}

pub(crate) fn castable_to(own: u32, view: u32, unordered: bool) -> bool {
    (CASTABLE_32.contains(&own) || own == R32_TYPELESS)
        && CASTABLE_32.contains(&view)
        && !(unordered && view == R9G9B9E5)
}

fn may_share(view: &ResourceDesc, source: &ResourceDesc) -> bool {
    const UNORDERED: u32 = 4;
    let shape = |d: &ResourceDesc| (d.dimension, d.width, d.height, d.depth_or_array_size, d.mip_levels);
    view.flags & UNORDERED == 0
        && CASTABLE_32.contains(&pc_format(view.format))
        && source.flags & UNORDERED != 0
        && view.sample_count <= 1
        && source.sample_count <= 1
        && view.dimension != BUFFER
        && shape(view) == shape(source)
}

#[cfg(windows)]
fn castable_formats(d: &ResourceDesc) -> Option<Vec<windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT>> {
    (castable_kind(d.format, d.flags, d.sample_count) && alias_share()).then(|| {
        castable_others(d.format)
            .into_iter()
            .map(|f| windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32))
            .collect()
    })
}

#[cfg(windows)]
const CASTABLE_MARK: windows::core::GUID = windows::core::GUID::from_u128(0x5f3c_2a71_9d4e_4b08_a6c1_0e7b_93d2_4f15);

#[cfg(windows)]
unsafe fn committed_castable(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    heap: &windows::Win32::Graphics::Direct3D12::D3D12_HEAP_PROPERTIES,
    flags: windows::Win32::Graphics::Direct3D12::D3D12_HEAP_FLAGS,
    d: &ResourceDesc,
    clear: Option<&[u32; 5]>,
    castable: &[windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT],
    out: &mut Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
) -> windows::core::Result<()> {
    use windows::Win32::Graphics::Direct3D12::*;
    let device10: ID3D12Device10 = windows::core::Interface::cast(device)?;
    let plain = unsafe { &*std::ptr::from_ref(d).cast::<D3D12_RESOURCE_DESC>() };
    let d1 = D3D12_RESOURCE_DESC1 {
        Dimension: plain.Dimension,
        Alignment: plain.Alignment,
        Width: plain.Width,
        Height: plain.Height,
        DepthOrArraySize: plain.DepthOrArraySize,
        MipLevels: plain.MipLevels,
        Format: plain.Format,
        SampleDesc: plain.SampleDesc,
        Layout: plain.Layout,
        Flags: plain.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    unsafe {
        device10.CreateCommittedResource3::<Option<&ID3D12ProtectedResourceSession>, ID3D12Resource>(
            heap,
            flags,
            &d1,
            D3D12_BARRIER_LAYOUT_COMMON,
            clear.map(|v| std::ptr::from_ref(v).cast()),
            None,
            Some(castable),
            out,
        )?;
        if let Some(t) = out.as_ref() {
            let one = 1u8;
            t.SetPrivateData(&CASTABLE_MARK, 1, Some((&raw const one).cast()))?;
        }
    }
    ALIAS_SHARE_COUNTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

#[cfg(windows)]
pub(crate) fn is_castable(t: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> bool {
    if !alias_share() {
        return false;
    }
    let mut one = 0u8;
    let mut size = 1u32;
    unsafe { t.GetPrivateData(&CASTABLE_MARK, &mut size, Some((&raw mut one).cast())) }.is_ok() && one == 1
}

#[cfg(windows)]
pub(crate) fn shares_copy(host: &HostTexture) -> bool {
    is_castable(&host.texture)
}

#[cfg(windows)]
pub(crate) fn shared_whole_view(
    this: This,
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC> {
    use windows::Win32::Graphics::Direct3D12::*;
    if !alias_share() || this.is_null() {
        return None;
    }
    let format = pc_format(resource(this).desc.format);
    let d = unsafe { texture.GetDesc() };
    if format == d.Format.0 as u32 || !castable_to(d.Format.0 as u32, format, false) || !is_castable(texture) {
        return None;
    }
    let levels = u32::from(d.MipLevels);
    let layers = u32::from(d.DepthOrArraySize);
    let (dimension, view) = match d.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => (
            D3D12_SRV_DIMENSION_TEXTURE3D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_SRV { MipLevels: levels, ..Default::default() } },
        ),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D if layers > 1 => (
            D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MipLevels: levels, ArraySize: layers, ..Default::default() },
            },
        ),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => (
            D3D12_SRV_DIMENSION_TEXTURE2D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: levels, ..Default::default() } },
        ),
        _ => return None,
    };
    Some(D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32),
        ViewDimension: dimension,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: view,
    })
}

#[cfg(windows)]
pub(crate) static ALIAS_SHARE_COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(windows)]
fn shared_source(this: This) -> Option<Made> {
    if !alias_share() {
        return None;
    }
    let r = resource(this);
    if r.desc.flags & 4 != 0 || !CASTABLE_32.contains(&pc_format(r.desc.format)) {
        return None;
    }
    let source = alias_of(this)?;
    if !may_share(&r.desc, &resource(source.get()).desc) {
        return None;
    }
    let made = hosted(source.get(), true)?;
    (made.0.base == 0
        && made.1.is_none()
        && made.0.tiled.is_none()
        && made.0.aliased_rt.is_none()
        && is_castable(&made.0.texture))
    .then_some(made)
}

#[cfg(windows)]
pub(crate) fn desc_text(this: This) -> String {
    if this.is_null() {
        return String::new();
    }
    format!("{:?}", resource(this).desc)
}

pub(crate) fn view_format(this: This) -> Option<u32> {
    let host = host_resource(this)?;
    let own = pc_format(resource(this).desc.format);
    let format = unsafe { host.GetDesc() }.Format.0 as u32;
    (format != own && format != target_format(own)).then_some(own)
}

pub(crate) const DEPTH_FORMATS: [(u32, u32); 4] = [(20, 19), (40, 39), (45, 44), (55, 53)];

fn mip_count(desc: &ResourceDesc) -> u32 {
    let depth = if desc.dimension == TEXTURE_3D {
        u64::from(desc.depth_or_array_size)
    } else {
        1
    };
    match desc.mip_levels {
        0 => {
            64 - desc
                .width
                .max(u64::from(desc.height))
                .max(depth)
                .max(1)
                .leading_zeros()
        }
        n => u32::from(n),
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlacedFootprint {
    pub(crate) offset: u64,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    row_pitch: u32,
}

impl PlacedFootprint {
    pub(crate) fn bytes(&self) -> Option<u64> {
        let (element, block_width, block_height) = texel_block(self.format)?;
        let lines = u64::from(self.height).div_ceil(block_height) * u64::from(self.depth);
        let last = u64::from(self.width).div_ceil(block_width) * element;
        Some(u64::from(self.row_pitch) * lines.saturating_sub(1) + last)
    }

    pub(crate) fn host_rows(&self) -> Option<(PlacedFootprint, [u64; 4])> {
        let (element, block_width, block_height) = texel_block(self.format)?;
        let lines = (u64::from(self.height).div_ceil(block_height) * u64::from(self.depth)).max(1);
        let row = u64::from(self.width).div_ceil(block_width) * element;
        let pitch = row.max(1).next_multiple_of(256);
        let host = PlacedFootprint {
            offset: 0,
            row_pitch: u32::try_from(pitch).ok()?,
            ..*self
        };
        Some((host, [pitch * lines, row, lines, u64::from(self.row_pitch)]))
    }
}
const _: () = assert!(size_of::<PlacedFootprint>() == 32);

const NO_FOOTPRINT: PlacedFootprint = PlacedFootprint {
    offset: u64::MAX,
    format: 0,
    width: 0,
    height: 0,
    depth: 0,
    row_pitch: 0,
};

#[cfg(windows)]
#[derive(Clone, Copy)]
pub(crate) struct ReadbackRows {
    pub(crate) row: usize,
    pub(crate) rows: usize,
    pub(crate) depth: usize,
    pub(crate) pitch: usize,
    pub(crate) slice_pitch: usize,
}

#[cfg(windows)]
impl ReadbackRows {
    pub(crate) fn guest_bytes(&self) -> usize {
        (self.depth - 1) * self.slice_pitch + (self.rows - 1) * self.pitch + self.row
    }
}

#[cfg(windows)]
impl PlacedFootprint {
    pub(crate) fn readback_region(
        &self,
        origin: [u32; 3],
        extent: [u32; 3],
    ) -> Option<(Self, u64, u64, ReadbackRows)> {
        let bounds = [self.width, self.height, self.depth];
        for i in 0..3 {
            if extent[i] == 0 || origin[i].checked_add(extent[i])? > bounds[i] {
                return None;
            }
        }
        let (element, block) = element(self.format)?;
        let (bytes, wide, high) = if matches!(self.format, 68 | 69) {
            (4, 2, 1)
        } else {
            (element, block, block)
        };
        let [x, y, z] = origin.map(u64::from);
        if x % wide != 0 || y % high != 0 {
            return None;
        }
        let pitch = u64::from(self.row_pitch);
        if u64::from(self.width).div_ceil(wide) * bytes > pitch {
            return None;
        }
        let slice_pitch = pitch.checked_mul(u64::from(self.height).div_ceil(high))?;
        let offset = self
            .offset
            .checked_add(z.checked_mul(slice_pitch)?)?
            .checked_add((y / high).checked_mul(pitch)?)?
            .checked_add(x / wide * bytes)?;
        let [width, height, depth] = extent;
        let compact = Self {
            width: width.checked_next_multiple_of(wide as u32)?,
            height: height.checked_next_multiple_of(high as u32)?,
            depth: 1,
            ..*self
        };
        let (mut host, [slice_bytes, row, rows, _]) = compact.host_rows()?;
        host.depth = depth;
        let size = slice_bytes.checked_mul(u64::from(depth))?;
        let span = (u64::from(depth) - 1)
            .checked_mul(slice_pitch)?
            .checked_add((rows - 1).checked_mul(pitch)?)?
            .checked_add(row)?;
        offset.checked_add(span)?;
        usize::try_from(size).ok()?;
        usize::try_from(span).ok()?;
        let shape = ReadbackRows {
            row: row.try_into().ok()?,
            rows: rows.try_into().ok()?,
            depth: depth as usize,
            pitch: pitch.try_into().ok()?,
            slice_pitch: slice_pitch.try_into().ok()?,
        };
        Some((host, size, offset, shape))
    }
}

fn subresource(desc: &ResourceDesc, index: u32) -> Option<(PlacedFootprint, u32, u64)> {
    const PITCH: u64 = 256;
    if desc.dimension == BUFFER {
        let footprint = PlacedFootprint {
            offset: 0,
            format: 0,
            width: u32::try_from(desc.width).ok()?,
            height: 1,
            depth: 1,
            row_pitch: u32::try_from(desc.width.next_multiple_of(PITCH)).ok()?,
        };
        return (index == 0).then_some((footprint, 1, desc.width));
    }
    let mips = mip_count(desc);
    let slices = if desc.dimension == TEXTURE_3D {
        1
    } else {
        u32::from(desc.depth_or_array_size).max(1)
    };
    let mip = index % mips;
    let plane = index / mips / slices;
    let depth_stencil = matches!(desc.format, 19..=22 | 44..=47);
    let (format, pitch_alignment) = match (depth_stencil, plane) {
        (true, 0) => (39, 512),
        (true, 1) => (60, 512),
        (false, 0) => (desc.format, PITCH),
        _ => return None,
    };
    let (element, block_width, block_height) = texel_block(format)?;
    let width = (desc.width >> mip).max(1).next_multiple_of(block_width);
    let height = (u64::from(desc.height) >> mip)
        .max(1)
        .next_multiple_of(block_height);
    let depth = if desc.dimension == TEXTURE_3D {
        (u32::from(desc.depth_or_array_size) >> mip).max(1)
    } else {
        1
    };
    let row_size = width / block_width * element;
    let footprint = PlacedFootprint {
        offset: 0,
        format,
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
        depth,
        row_pitch: u32::try_from(row_size.next_multiple_of(pitch_alignment)).ok()?,
    };
    Some((footprint, u32::try_from(height / block_height).ok()?, row_size))
}

pub(crate) extern "system" fn copyable_footprints(
    _: This,
    desc: *const ResourceDesc,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut PlacedFootprint,
    rows: *mut u32,
    row_sizes: *mut u64,
    total: *mut u64,
) {
    const PLACEMENT: u64 = 512;
    let desc = unsafe { desc.as_ref() };
    let mut end = 0u64;
    let mut known = desc.is_some();
    for i in 0..count {
        let one = desc.and_then(|d| subresource(d, first + i));
        let (layout, row_count, row_size) = match one {
            Some((mut footprint, row_count, row_size)) => {
                let offset = end.next_multiple_of(PLACEMENT);
                footprint.offset = base.wrapping_add(offset);
                let pitch = u64::from(footprint.row_pitch);
                let lines = u64::from(row_count) * u64::from(footprint.depth);
                end = offset + pitch * lines.saturating_sub(1) + row_size;
                (footprint, row_count, row_size)
            }
            None => {
                known = false;
                (NO_FOOTPRINT, u32::MAX, u64::MAX)
            }
        };
        let i = i as usize;
        unsafe {
            if !layouts.is_null() {
                layouts.add(i).write(layout);
            }
            if !rows.is_null() {
                rows.add(i).write(row_count);
            }
            if !row_sizes.is_null() {
                row_sizes.add(i).write(row_size);
            }
        }
    }
    if !known {
        tracing::warn!(?desc, "no footprint for this resource");
    }
    if !total.is_null() {
        unsafe { total.write(if known { end } else { u64::MAX }) };
    }
}

pub(crate) extern "system" fn allocation_info(
    out: *mut AllocationInfo,
    _: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc,
) -> *mut AllocationInfo {
    let descs = if descs.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    unsafe { out.write(place(descs.iter(), |_, _| ())) };
    out
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResourceDesc1 {
    dimension: u32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array_size: u16,
    mip_levels: u16,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    layout: u32,
    flags: u32,
    mip_region: [u32; 3],
}
const _: () = assert!(size_of::<ResourceDesc1>() == 64);
const _: () = assert!(std::mem::offset_of!(ResourceDesc1, flags) == 48);
const _: () = assert!(std::mem::offset_of!(ResourceDesc1, mip_region) == 52);

impl ResourceDesc1 {
    fn plain(&self) -> ResourceDesc {
        ResourceDesc {
            dimension: self.dimension,
            alignment: self.alignment,
            width: self.width,
            height: self.height,
            depth_or_array_size: self.depth_or_array_size,
            mip_levels: self.mip_levels,
            format: self.format,
            sample_count: self.sample_count,
            sample_quality: self.sample_quality,
            layout: self.layout,
            flags: self.flags,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AllocationInfo1 {
    offset: u64,
    alignment: u64,
    size: u64,
}

pub(crate) extern "system" fn allocation_info2(
    out: *mut AllocationInfo,
    _: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc1,
    each: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    let descs = if descs.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    let plain: Vec<ResourceDesc> = descs.iter().map(ResourceDesc1::plain).collect();
    let total = place(plain.iter(), |i, info| {
        if !each.is_null() {
            unsafe { each.add(i).write(info) };
        }
    });
    unsafe { out.write(total) };
    out
}

fn place<'a>(
    descs: impl Iterator<Item = &'a ResourceDesc>,
    mut each: impl FnMut(usize, AllocationInfo1),
) -> AllocationInfo {
    let mut total = AllocationInfo {
        size: 0,
        alignment: 1,
    };
    for (i, desc) in descs.enumerate() {
        let Some(one) = footprint(desc) else {
            tracing::warn!(?desc, "no size for this resource");
            each(
                i,
                AllocationInfo1 {
                    offset: u64::MAX,
                    alignment: 0,
                    size: u64::MAX,
                },
            );
            return AllocationInfo {
                size: u64::MAX,
                alignment: 0,
            };
        };
        tracing::debug!(?desc, ?one, "allocation info");
        let offset = total.size.next_multiple_of(one.alignment);
        each(
            i,
            AllocationInfo1 {
                offset,
                alignment: one.alignment,
                size: one.size,
            },
        );
        total.size = offset + one.size;
        total.alignment = total.alignment.max(one.alignment);
    }
    total
}

pub(crate) struct Memory {
    ptr: NonNull<u8>,
    layout: Layout,
    attributes: Option<u64>,
}

pub type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
pub type FreeRoutine = extern "system" fn(*mut c_void, u64);
static ALLOCATOR: std::sync::OnceLock<(AllocRoutine, FreeRoutine)> = std::sync::OnceLock::new();

pub fn use_allocator(alloc: AllocRoutine, free: FreeRoutine) {
    let _ = ALLOCATOR.set((alloc, free));
}

pub type PageMapper = fn(u64, u64, u64) -> bool;
static PAGE_MAPPER: std::sync::OnceLock<PageMapper> = std::sync::OnceLock::new();

pub fn use_page_mapper(mapper: PageMapper) {
    let _ = PAGE_MAPPER.set(mapper);
}

pub type ManyPageMapper = fn(&[(u64, u64, u64)]) -> bool;

static MANY_PAGE_MAPPER: std::sync::OnceLock<ManyPageMapper> = std::sync::OnceLock::new();

pub fn use_many_page_mapper(mapper: ManyPageMapper) {
    let _ = MANY_PAGE_MAPPER.set(mapper);
}

pub(crate) fn many_page_mapper() -> Option<ManyPageMapper> {
    MANY_PAGE_MAPPER.get().copied()
}

pub(crate) fn page_mapper() -> Option<PageMapper> {
    PAGE_MAPPER.get().copied()
}

fn resource_attributes(info: AllocationInfo, heap_kind: u32) -> u64 {
    const GRAPHICS_ALLOCATOR: u64 = 128 << 16;
    const DEFAULT_HEAP: u32 = 1;
    let pages: u64 = if info.size >= 2 << 20 { 2 } else { 1 };
    let memory: u64 = if heap_kind == DEFAULT_HEAP { 1 } else { 3 };
    let alignment = u64::from(info.alignment.max(1).trailing_zeros());
    GRAPHICS_ALLOCATOR | pages << 14 | alignment << 24 | memory << 29
}

impl Memory {
    fn for_resource(info: AllocationInfo, heap_kind: u32) -> Result<Memory, HRESULT> {
        let Some(&(alloc, _)) = ALLOCATOR.get() else {
            return Memory::new(info);
        };
        let layout = Layout::from_size_align(info.size as usize, info.alignment as usize)
            .map_err(|_| E_INVALIDARG)?;
        let attributes = resource_attributes(info, heap_kind);
        let ptr =
            NonNull::new(alloc(layout.size(), attributes).cast::<u8>()).ok_or(E_OUTOFMEMORY)?;
        unsafe { ptr.as_ptr().write_bytes(0, layout.size()) };
        Ok(Memory {
            ptr,
            layout,
            attributes: Some(attributes),
        })
    }

    pub(crate) fn zeroed(size: u64, alignment: u64) -> Result<Memory, HRESULT> {
        Memory::new(AllocationInfo { size, alignment })
    }

    pub(crate) fn address(&self) -> u64 {
        self.ptr.as_ptr() as u64
    }

    fn new(info: AllocationInfo) -> Result<Memory, HRESULT> {
        let layout = usize::try_from(info.size)
            .ok()
            .zip(usize::try_from(info.alignment).ok())
            .filter(|&(size, _)| size > 0)
            .and_then(|(size, align)| Layout::from_size_align(size, align).ok())
            .ok_or(E_INVALIDARG)?;
        let ptr = NonNull::new(unsafe { alloc_zeroed(layout) }).ok_or(E_OUTOFMEMORY)?;
        if info.size >= 32 << 20 {
            tracing::info!(mb = info.size >> 20, at = ?ptr, "memory for the title from our allocator (a heap or a descriptor heap)");
        }
        Ok(Memory {
            ptr,
            layout,
            attributes: None,
        })
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        match (self.attributes, ALLOCATOR.get()) {
            (Some(attributes), Some(&(_, free))) => free(self.ptr.as_ptr().cast(), attributes),
            _ => unsafe { dealloc(self.ptr.as_ptr(), self.layout) },
        }
    }
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: HeapDesc,
    memory: Memory,
}

pub(crate) extern "system" fn create_heap(
    _: This,
    desc: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(
        size = desc.size,
        kind = desc.properties.kind,
        flags = format_args!("{:#x}", desc.flags),
        "heap"
    );
    if desc.alignment != 0 && !desc.alignment.is_power_of_two() {
        return E_INVALIDARG;
    }
    let info = AllocationInfo {
        size: desc.size,
        alignment: desc.alignment.max(KIB_64),
    };
    let memory = match Memory::new(info) {
        Ok(memory) => memory,
        Err(hr) => return hr,
    };
    let heap = Box::new(Heap {
        object: Object::new(&HEAP_FUNCTIONS),
        desc,
        memory,
    });
    object::hand_out(HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn heap_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(HEAP, iid, object::is(iid, &HEAP_IIDS).then_some(this), out)
}
extern "system" fn heap_release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}
extern "system" fn heap_desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        unsafe { out.write((*this.cast::<Heap>()).desc) };
    }
}

enum Backing {
    Committed(Memory),
    Placed {
        heap: This,
        offset: u64,
    },
    Address(*mut u8),
}

impl Drop for Backing {
    fn drop(&mut self) {
        if let Backing::Placed { heap, .. } = *self {
            heap_release(heap);
        }
    }
}

#[repr(C)]
struct Resource {
    object: Object,
    desc: ResourceDesc,
    heap: HeapProperties,
    heap_flags: u32,
    backing: Backing,
    #[cfg(windows)]
    host: Hosted,
}

#[cfg(windows)]
pub(crate) struct HostTexture {
    pub(crate) texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    pub(crate) state: std::sync::atomic::AtomicU32,
    bytes: u64,
    filled: bool,
    pub(crate) tiled: Option<crate::tiles::Tiled>,
    pub(crate) base: u32,
    pub(crate) serial: u64,
    pub(crate) grown: std::sync::atomic::AtomicBool,
    pub(crate) holds: std::sync::Arc<Holds>,
    pub(crate) ahead: std::sync::atomic::AtomicU8,
    flags: u32,
    pub(crate) aliased_rt: Option<crate::alias_rt::AliasFootprint>,
    _overflow_tiles: Option<crate::alias_rt::OverflowLease>,
    pub(crate) cut_saved: u64,
}

#[cfg(windows)]
pub(crate) type Holds = std::sync::Mutex<Option<(u32, crate::texture::Digest)>>;

#[cfg(windows)]
static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
type Made = (std::sync::Arc<HostTexture>, Option<std::sync::Arc<Twin>>);

#[cfg(windows)]
struct Hosted {
    made: std::sync::Mutex<Option<Made>>,
    state: u32,
    clear: Option<[u32; 5]>,
    used: std::sync::atomic::AtomicU64,
    creation: std::sync::atomic::AtomicU8,
    gone: std::sync::atomic::AtomicBool,
    placed: std::sync::atomic::AtomicBool,
    wanted: std::sync::atomic::AtomicU32,
    grown: std::sync::atomic::AtomicBool,
    slot_evicted: std::sync::atomic::AtomicU64,
    slot_returned: std::sync::atomic::AtomicU64,
    twin_tried: std::sync::atomic::AtomicBool,
    small: std::sync::atomic::AtomicU32,
    asked: std::sync::atomic::AtomicU64,
    park: std::sync::atomic::AtomicBool,
    cut: std::sync::atomic::AtomicU32,
    moved: std::sync::atomic::AtomicBool,
}

#[cfg(windows)]
pub(crate) fn held_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LEILA_HELD_LEVELS").is_none_or(|v| v != "0") && !crate::tiles::wanted()
    })
}

pub(crate) fn first_mip(view: &[u32]) -> u32 {
    const TEXTURE_2D_VIEW: u32 = 4;
    match *view {
        [_, TEXTURE_2D_VIEW, _, _, first, ..] => first.min(15),
        _ => 0,
    }
}

pub(crate) fn read_from(layout: &leila_formats::texture::Layout, first: u32) -> u32 {
    if layout.slices != 1 || layout.mips.is_empty() {
        return 0;
    }
    let first = first.min(layout.first_tail_mip).min(layout.mips.len() as u32 - 1);
    if layout.bytes_from(first) < layout.size { first } else { 0 }
}

#[cfg(windows)]
fn base_level(desc: &ResourceDesc, first: u32) -> u32 {
    const TEXTURE_2D: u32 = 3;
    if first == 0
        || !fills(desc)
        || desc.dimension != TEXTURE_2D
        || desc.depth_or_array_size != 1
        || desc.mip_levels <= 1
        || desc.sample_count > 1
    {
        return 0;
    }
    let Some(t) = texture_layout(desc).filter(|t| t.planes.len() == 1) else {
        return 0;
    };
    let layout = &t.planes[0].layout;
    if layout.desc.swizzle.xor() {
        return 0;
    }
    let block = u64::from(layout.desc.block.max(1));
    let mut base = read_from(layout, first).min(u32::from(desc.mip_levels) - 1);
    let whole = |side: u64| side != 0 && side.is_multiple_of(block);
    while base > 0 && !(whole(desc.width >> base) && whole(u64::from(desc.height) >> base)) {
        base -= 1;
    }
    base
}

#[cfg(windows)]
pub(crate) fn placed_bytes_from(desc: &[u32; 14], first: u32) -> Option<u64> {
    if first == 0 || !held_only() {
        return placed_bytes(desc);
    }
    type Known = std::collections::HashMap<([u32; 14], u32), Option<u64>>;
    thread_local! {
        static KNOWN: std::cell::RefCell<Known> = std::cell::RefCell::default();
    }
    KNOWN.with(|known| {
        *known.borrow_mut().entry((*desc, first)).or_insert_with(|| {
            let whole = placed_bytes(desc)?;
            let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
            let Some(t) = texture_layout(&d).filter(|t| t.planes.len() == 1) else {
                return Some(whole);
            };
            let layout = &t.planes[0].layout;
            Some(layout.bytes_from(read_from(layout, first)).min(whole))
        })
    })
}

#[cfg(windows)]
static REPLACED: std::sync::Mutex<Vec<(u64, Made)>> = std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
pub(crate) static HELD: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(windows)]
pub(crate) fn want_level(this: This, first: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    if this.is_null() || !held_only() {
        return;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER || !r.host.placed.load(Relaxed) {
        return;
    }
    let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    let Some((host, _)) = made.as_ref() else {
        r.host.wanted.fetch_min(first, Relaxed);
        return;
    };
    if r.host.small.load(Relaxed) != 0 {
        r.host.wanted.fetch_min(first, Relaxed);
        return;
    }
    if host.base == 0 || host.base <= quality::target(r, base_level(&r.desc, first)) {
        return;
    }
    if placed_copied() && crate::texture::host_wrote(this as usize) {
        return;
    }
    r.host.wanted.store(first, Relaxed);
    crate::texture::unstage(this);
    r.host.grown.store(true, Relaxed);
    HELD[2].fetch_add(1, Relaxed);
    if let Some(old) = made.take() {
        if crate::pagemap::on() {
            pagemap_host(r, false);
        }
        REPLACED.lock().unwrap_or_else(|e| e.into_inner()).push((crate::host::moment(), old));
    }
}

#[cfg(windows)]
pub(crate) fn small_when_full() -> bool {
    crate::toggled!("LEILA_SMALL_WHEN_FULL") && held_only()
}

#[cfg(windows)]
fn small_copy_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("LEILA_SMALL_COPY_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256).max(16) << 10
    })
}

#[cfg(windows)]
fn small_base(desc: &ResourceDesc, most: u64) -> u32 {
    let levels = u32::from(desc.mip_levels);
    if levels <= 1 {
        return 0;
    }
    let Some(t) = texture_layout(desc).filter(|t| t.planes.len() == 1) else {
        return 0;
    };
    let layout = &t.planes[0].layout;
    let first = (1..levels).find(|&level| layout.bytes_from(read_from(layout, level)) <= most).unwrap_or(levels - 1);
    base_level(desc, first)
}

#[cfg(windows)]
static SMALL: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
fn views_base(r: &Resource) -> u32 {
    use std::sync::atomic::Ordering::Relaxed;
    let wanted = r.host.wanted.load(Relaxed);
    let viewed = crate::descriptor::host::first_viewed(r.data() as u64).unwrap_or(u32::MAX);
    match wanted.min(viewed) {
        u32::MAX => 0,
        first => base_level(&r.desc, first),
    }
}

#[cfg(windows)]
pub(crate) static SMALL_COUNTS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(windows)]
pub(crate) static SMALL_COUNTS_WHOLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub(crate) static SMALL_WHY: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

#[cfg(windows)]
pub(crate) static SMALL_NO_VIEW: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(windows)]
pub(crate) fn small_waiting() -> usize {
    SMALL.lock().unwrap_or_else(|e| e.into_inner()).len()
}

#[cfg(windows)]
pub(crate) static PARK_ADMITS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(windows)]
pub(crate) fn park_admit(this: This) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let ok = !this.is_null() && !(alias_share() && is_aliased(this)) && {
        let r = resource(this);
        r.host.small.load(Relaxed) == 0 && parkable(&r.desc, r.host.clear.is_some(), crate::tiles::wanted())
    };
    PARK_ADMITS[usize::from(!ok)].fetch_add(1, Relaxed);
    ok
}

#[cfg(windows)]
fn parkable(desc: &ResourceDesc, clear: bool, tiles: bool) -> bool {
    fills(desc)
        && desc.sample_count <= 1
        && !clear
        && !tiles
        && texture_layout(desc).is_some_and(|t| !t.planes[0].layout.desc.swizzle.xor())
}

#[cfg(windows)]
pub(crate) fn make_small(this: This) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let why = |reason: usize| {
        SMALL_WHY[reason].fetch_add(1, Relaxed);
        false
    };
    if this.is_null() || !small_when_full() {
        return why(0);
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER || !fills(&r.desc) {
        return why(1);
    }
    if !r.host.placed.load(Relaxed) {
        return why(2);
    }
    if alias_of(this).is_some() {
        return why(3);
    }
    let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((host, _)) = made.as_ref() {
        SMALL_WHY[4].fetch_add(1, Relaxed);
        if host.base > quality::target(r, views_base(r)) && r.host.small.load(Relaxed) == 0 {
            r.host.small.store(host.base, Relaxed);
            drop(made);
            SMALL.lock().unwrap_or_else(|e| e.into_inner()).push(this as usize);
            SMALL_COUNTS[0].fetch_add(1, Relaxed);
        }
        return true;
    }
    if r.host.creation.load(Relaxed) == CREATION_REFUSED {
        return why(5);
    }
    if r.host.small.load(Relaxed) != 0 {
        return true;
    }
    let base = small_base(&r.desc, small_copy_most());
    if base != 0 && quality::mode() != quality::Quality::Full && {
        let views = views_base(r);
        let cut = quality::target(r, views);
        cut > views && base <= cut
    } {
        SMALL_COUNTS_WHOLE.fetch_add(1, Relaxed);
        return true;
    }
    if base == 0 {
        if footprint(&r.desc).is_some_and(|f| f.size <= small_copy_most()) {
            SMALL_COUNTS_WHOLE.fetch_add(1, Relaxed);
            return true;
        }
        return why(6);
    }
    r.host.small.store(base, Relaxed);
    drop(made);
    SMALL.lock().unwrap_or_else(|e| e.into_inner()).push(this as usize);
    SMALL_COUNTS[0].fetch_add(1, Relaxed);
    true
}

#[cfg(windows)]
pub(crate) fn grow_small(most: u64) -> usize {
    grow_small_ranked(None, most).0
}

#[cfg(windows)]
fn small_adopt(at: usize) -> bool {
    let mut list = SMALL.lock().unwrap_or_else(|e| e.into_inner());
    match list.iter().position(|&a| a == at) {
        Some(pos) => {
            list.remove(pos);
            true
        }
        None => false,
    }
}

#[cfg(windows)]
fn small_set() -> std::collections::HashSet<usize> {
    SMALL.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect()
}

#[cfg(windows)]
fn grow_small_ranked(rank: Option<&std::collections::HashMap<usize, u64>>, most: u64) -> (usize, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut list = std::mem::take(&mut *SMALL.lock().unwrap_or_else(|e| e.into_inner()));
    if list.is_empty() {
        return (0, 0);
    }
    let mut keep = Vec::new();
    let mut grew = 0;
    let mut bytes = 0u64;
    {
        let Some(all) = textures_now() else {
            SMALL.lock().unwrap_or_else(|e| e.into_inner()).extend(list);
            return (0, 0);
        };
        if let Some(rank) = rank.filter(|r| !r.is_empty()) {
            list.sort_by_key(|at| std::cmp::Reverse(rank.get(at).copied().unwrap_or(0)));
        }
        for at in list {
            if !all.contains(&at) {
                SMALL_COUNTS[2].fetch_add(1, Relaxed);
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            if r.host.small.load(Relaxed) == 0 {
                continue;
            }
            if bytes >= most {
                keep.push(at);
                continue;
            }
            let mut made = match r.host.made.try_lock() {
                Ok(made) => made,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    keep.push(at);
                    continue;
                }
            };
            r.host.small.store(0, Relaxed);
            SMALL_COUNTS[1].fetch_add(1, Relaxed);
            let asked = r.host.wanted.load(Relaxed);
            if made
                .as_ref()
                .is_some_and(|(host, _)| {
                    host.base > quality::target(r, if asked == u32::MAX { 0 } else { base_level(&r.desc, asked) })
                })
            {
                crate::texture::unstage(at as This);
                r.host.grown.store(true, Relaxed);
                if let Some(old) = made.take() {
                    if crate::pagemap::on() {
                        pagemap_host(r, false);
                    }
                    REPLACED.lock().unwrap_or_else(|e| e.into_inner()).push((crate::host::moment(), old));
                }
                drop(made);
                remade_due(r);
            }
            bytes += quality::whole_bytes(r).unwrap_or(0);
            grew += 1;
        }
    }
    SMALL.lock().unwrap_or_else(|e| e.into_inner()).extend(keep);
    (grew, bytes)
}

#[cfg(windows)]
fn remade_due(r: &Resource) {
    crate::descriptor::host::remapped(r.data() as usize, 1);
}

#[cfg(windows)]
pub(crate) fn small_room(memory: Option<[u64; 4]>) -> bool {
    match memory {
        Some([budget, used, ..]) => used.saturating_sub(crate::pool::texture_room()) < budget / 100 * 97,
        None => true,
    }
}

#[cfg(windows)]
pub(crate) static KINDS: [std::sync::atomic::AtomicU64; 7] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 7];

#[cfg(windows)]
pub(crate) static TARGET_TEXTURES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(windows)]
static TEXTURES: std::sync::Mutex<std::collections::BTreeSet<usize>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[cfg(windows)]
fn textures() -> std::sync::MutexGuard<'static, std::collections::BTreeSet<usize>> {
    TEXTURES.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(windows)]
fn textures_now() -> Option<std::sync::MutexGuard<'static, std::collections::BTreeSet<usize>>> {
    match TEXTURES.try_lock() {
        Ok(all) => Some(all),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

#[cfg(windows)]
pub(crate) struct Held(This);

#[cfg(windows)]
impl Held {
    pub(crate) fn get(&self) -> This {
        self.0
    }
}

#[cfg(windows)]
impl Drop for Held {
    fn drop(&mut self) {
        crate::object::release_boxed::<Resource>(self.0);
    }
}

#[cfg(windows)]
static TARGETS_AT: std::sync::Mutex<std::collections::BTreeMap<u64, usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(windows)]
pub(crate) fn alias_of(this: This) -> Option<Held> {
    alias_with(this, |other| crate::object::add_ref_alive(other).then(|| Held(other))).flatten()
}

#[cfg(windows)]
pub(crate) fn is_aliased(this: This) -> bool {
    alias_with(this, crate::object::is_alive).unwrap_or(false)
}

#[cfg(windows)]
fn alias_with<R>(this: This, found: impl FnOnce(This) -> R) -> Option<R> {
    use std::sync::atomic::Ordering::Relaxed;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if this.is_null()
        || !*ON.get_or_init(|| std::env::var_os("LEILA_ALIAS_COPY").is_none_or(|v| v != "0"))
    {
        return None;
    }
    static WHOLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let whole =
        *WHOLE.get_or_init(|| std::env::var_os("LEILA_ALIAS_COPY").is_none_or(|v| v != "1"));
    let r = resource(this);
    let one = |d: &ResourceDesc| {
        d.dimension != BUFFER
            && d.mip_levels >= 1
            && d.depth_or_array_size >= 1
            && (whole || (d.mip_levels == 1 && d.depth_or_array_size == 1))
            && d.sample_count <= 1
    };
    if !r.host.placed.load(Relaxed) || !fills(&r.desc) || !one(&r.desc) {
        return None;
    }
    let targets = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner());
    let other = *targets.get(&(r.data() as u64))? as This;
    let o = resource(other);
    const DEPTH: u32 = 0x2;
    let same = one(&o.desc)
        && o.desc.dimension == r.desc.dimension
        && o.desc.width == r.desc.width
        && o.desc.height == r.desc.height
        && o.desc.mip_levels == r.desc.mip_levels
        && o.desc.depth_or_array_size == r.desc.depth_or_array_size
        && o.desc.flags & DEPTH == 0
        && target_format(o.desc.format) == o.desc.format
        && element(o.desc.format).is_some_and(|e| e.1 == 1 && Some(e) == element(r.desc.format));
    if !same && r.desc.sample_count <= 1 {
        static SAID: std::sync::Mutex<std::collections::BTreeSet<[u32; 6]>> =
            std::sync::Mutex::new(std::collections::BTreeSet::new());
        let pair = [
            r.desc.width as u32,
            r.desc.height,
            r.desc.format,
            o.desc.width as u32,
            o.desc.height,
            o.desc.format,
        ];
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() < 64 && said.insert(pair) {
            tracing::warn!(
                view = ?this,
                texture = ?other,
                "a placed texture lies where a texture the host writes does, and is not like it (width, height, format of each): {pair:?}, levels {} and {}, layers {} and {}",
                r.desc.mip_levels, o.desc.mip_levels, r.desc.depth_or_array_size, o.desc.depth_or_array_size
            );
        }
    }
    same.then(|| found(other))
}

#[cfg(windows)]
fn placed_inside_target(address: u64, this: This) {
    let hit = {
        let targets = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner());
        targets.range(..address).next_back().map(|(&start, &other)| (start, other))
    };
    let Some((start, other)) = hit else {
        return;
    };
    let (r, o) = (resource(this), resource(other as This));
    let Some(size) = footprint(&o.desc).map(|f| f.size) else {
        return;
    };
    if address >= start.saturating_add(size) {
        return;
    }
    static SAID: std::sync::Mutex<std::collections::BTreeSet<[u32; 8]>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let pair = [
        r.desc.width as u32,
        r.desc.height,
        r.desc.format,
        u32::from(r.desc.mip_levels),
        o.desc.width as u32,
        o.desc.height,
        o.desc.format,
        u32::from(o.desc.mip_levels),
    ];
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() < 64 && said.insert(pair) {
        tracing::warn!(
            view = ?this,
            texture = ?other,
            offset = format_args!("{:#x}", address - start),
            target_bytes = size,
            target_flags = format_args!("{:#x}", o.desc.flags),
            "a placed texture lies inside the memory of a texture the host writes, not at its start: it is filled from title memory, which the host's writes never reach (width, height, format, levels of each): {pair:?}"
        );
    }
}

#[cfg(windows)]
fn lazy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LAZY_TEXTURES").is_none_or(|v| v != "0"))
}

#[cfg(windows)]
fn fills(desc: &ResourceDesc) -> bool {
    const TARGET_DEPTH_UNORDERED: u32 = 0x7;
    desc.dimension != BUFFER && desc.flags & TARGET_DEPTH_UNORDERED == 0
}

#[cfg(windows)]
pub(crate) fn title_fills(this: This) -> bool {
    !this.is_null() && fills(&resource(this).desc)
}

#[cfg(windows)]
pub(crate) fn placed_fills(desc: &[u32; 14]) -> bool {
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    fills(&d)
}

#[cfg(windows)]
pub(crate) fn own_view_words(this: This) -> Option<[u32; 10]> {
    if this.is_null() {
        return None;
    }
    let d = &resource(this).desc;
    let slices = u32::from(d.depth_or_array_size.max(1));
    let samples = d.sample_count > 1;
    let dimension = match d.dimension {
        2 if slices > 1 => 3,
        2 => 2,
        3 if samples && slices > 1 => 7,
        3 if samples => 6,
        3 if slices > 1 => 5,
        3 => 4,
        TEXTURE_3D => 8,
        _ => return None,
    };
    let array = if matches!(dimension, 3 | 5 | 7) { slices } else { 0 };
    Some([d.format, dimension, 0, 0, 0, u32::MAX, 0, array, 0, 0])
}

#[cfg(windows)]
fn made_with_view(desc: &ResourceDesc, most: u64) -> bool {
    const TARGET_DEPTH_UNORDERED: u32 = 0x7;
    const UNORDERED: u32 = 0x4;
    if desc.dimension == BUFFER || desc.flags & TARGET_DEPTH_UNORDERED != UNORDERED {
        return false;
    }
    let Some((bytes, block_width, block_height)) = texel_block(desc.format) else {
        return false;
    };
    let mips = mip_count(desc);
    if mips > u64::BITS {
        return false;
    }
    let (width, height) = (desc.width, u64::from(desc.height));
    let layers = u64::from(desc.depth_or_array_size.max(1));
    let samples = u64::from(desc.sample_count.max(1));
    let mut remaining = most;
    for mip in 0..mips {
        let depth = if desc.dimension == TEXTURE_3D { (layers >> mip).max(1) } else { layers };
        let size = (width >> mip).max(1).div_ceil(block_width)
            .saturating_mul((height >> mip).max(1).div_ceil(block_height))
            .saturating_mul(bytes)
            .saturating_mul(depth)
            .saturating_mul(samples);
        let Some(after) = remaining.checked_sub(size) else { return false };
        remaining = after;
    }
    true
}

#[cfg(windows)]
pub(crate) fn made_with_its_view(this: This) -> bool {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| {
        std::env::var("LEILA_UNORDERED_NOW_KB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .and_then(|kb| kb.checked_mul(1024))
            .unwrap_or(1 << 20)
    });
    !this.is_null() && most > 0 && made_with_view(&resource(this).desc, most)
}

#[cfg(windows)]
const CREATION_PRESSURED: u8 = 1;
#[cfg(windows)]
const CREATION_REFUSED: u8 = 2;

#[cfg(windows)]
pub(crate) fn host_waits(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let r = resource(this);
    let state = r.host.creation.load(std::sync::atomic::Ordering::Relaxed);
    r.desc.dimension != BUFFER
        && state != CREATION_REFUSED
        && (lazy() || state == CREATION_PRESSURED)
        && r.host.made.lock().unwrap_or_else(|e| e.into_inner()).is_none()
}

#[cfg(windows)]
fn hosted(this: This, make: bool) -> Option<Made> {
    hosted_with(this, make, try_host_texture).ok().flatten()
}

#[cfg(windows)]
#[derive(Debug)]
pub(crate) struct TextureDeferred;

#[cfg(windows)]
fn hosted_with(
    this: This,
    make: bool,
    create: impl FnOnce(&ResourceDesc, u32, *const c_void, bool, Option<(usize, u64)>) -> TextureAllocation,
) -> Result<Option<Made>, TextureDeferred> {
    use std::sync::atomic::Ordering::Relaxed;
    let r = resource(this);
    if r.desc.dimension == BUFFER {
        return Ok(None);
    }
    let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    if made.is_none() {
        let state = r.host.creation.load(Relaxed);
        if !make || state == CREATION_REFUSED {
            return Ok(None);
        }
        if state == CREATION_PRESSURED && crate::residency::upload_refused() {
            return Err(TextureDeferred);
        }
        if let Some(shared) = shared_source(this) {
            let n = ALIAS_SHARE_COUNTS[1].fetch_add(1, Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::info!(
                    times = n,
                    view = ?this,
                    format = pc_format(r.desc.format),
                    width = r.desc.width,
                    height = r.desc.height,
                    levels = r.desc.mip_levels,
                    layers = r.desc.depth_or_array_size,
                    castable_made = ALIAS_SHARE_COUNTS[0].load(Relaxed),
                    "a placed texture shares the host copy of the texture it lies over (LEILA_ALIAS_SHARE)"
                );
            }
            *made = Some(shared);
            crate::descriptor::texture_made(this as usize);
            r.host.used.store(crate::host::moment(), Relaxed);
            return Ok(made.clone());
        }
        let clear = r
            .host
            .clear
            .as_ref()
            .map_or(std::ptr::null(), |c| std::ptr::from_ref(c).cast::<c_void>());
        const TEXTURE_2D: u32 = 3;
        let mut tiled = None;
        let mut texture = None;
        let shape_fits = fills(&r.desc)
            && r.desc.dimension == TEXTURE_2D
            && r.desc.depth_or_array_size == 1
            && r.desc.mip_levels > 1
            && r.desc.sample_count <= 1;
        if shape_fits && r.host.placed.load(Relaxed) && crate::tiles::wanted() {
            let bytes = footprint(&r.desc).map_or(0, |f| f.size);
            let start = r.data() as u64;
            let readable = texture_layout(&r.desc).is_some_and(|t| !t.planes[0].layout.desc.swizzle.xor());
            let partly = readable
                && bytes >= crate::tiles::floor()
                && (!crate::texture::committed(r.data().cast_const(), bytes as usize)
                    || crate::descriptor::host::next_start(start, start.saturating_add(bytes)).is_some()
                    || crate::descriptor::host::first_viewed(start).is_some_and(|first| first > 0));
            let reserved = if partly { host_texture_as(&r.desc, r.host.state, clear, true, None).map(|(t, _)| t) } else { None };
            let cut = reserved
                .as_ref()
                .zip(crate::host::host())
                .and_then(|(t, host)| crate::tiles::Tiled::make(&host.device, t, u32::from(r.desc.mip_levels)));
            if cut.is_some() {
                tiled = cut;
                texture = reserved;
            }
        }
        let mut base = 0;
        let mut held_base = u32::MAX;
        let mut cut_saved = 0;
        let quality_on = quality::mode() != quality::Quality::Full && fills(&r.desc);
        let mut why = None;
        let aliased = shape_fits && r.host.placed.load(Relaxed) && held_only() && is_aliased(this);
        if shape_fits && r.host.placed.load(Relaxed) && held_only() && !aliased {
            base = views_base(r);
            base = base.max(r.host.small.load(Relaxed));
            if quality_on {
                match quality::cut(this, r, base, false) {
                    Ok(cut) => {
                        cut_saved = quality::saved(&r.desc, base, cut);
                        held_base = base;
                        base = cut;
                        why = Some(quality::Why::Reduced);
                    }
                    Err(w) => why = Some(w),
                }
            }
        } else if quality_on {
            why = Some(if tiled.is_some() || crate::tiles::wanted() {
                quality::Why::LevelsOnDemand
            } else if !shape_fits {
                quality::why_not_desc(&r.desc, quality::mode(), 0).err().unwrap_or(quality::Why::Other)
            } else if !r.host.placed.load(Relaxed) {
                quality::Why::NotPoolPlaceable
            } else if aliased {
                quality::Why::AliasOrWritten
            } else {
                quality::Why::Other
            });
        }
        let alias = (!fills(&r.desc)).then(|| (r.data() as usize, footprint(&r.desc).map_or(0, |f| f.size)));
        let created = match texture {
            Some(texture) => Ok(Some((texture, None))),
            None if r.host.park.load(Relaxed) && crate::pool::park_on() => {
                crate::pool::parked_next(|| create(&r.desc.levels_from(base), r.host.state, clear, false, alias))
            }
            None => create(&r.desc.levels_from(base), r.host.state, clear, false, alias),
        };
        let (texture, aliased_rt) = match created {
            Ok(Some(texture)) => texture,
            Err(TextureAllocError::ParkDeferred) => {
                r.host.creation.store(CREATION_PRESSURED, Relaxed);
                return Err(TextureDeferred);
            }
            Err(TextureAllocError::D3d(error)) if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY => {
                crate::residency::allocation_error(&error);
                r.host.creation.store(CREATION_PRESSURED, Relaxed);
                return Err(TextureDeferred);
            }
            _ => {
                r.host.creation.store(CREATION_REFUSED, Relaxed);
                return Ok(None);
            }
        };
        if state == CREATION_PRESSURED {
            r.host.creation.store(0, Relaxed);
        }
        r.host.twin_tried.store(false, Relaxed);
        let state = if is_castable(&texture) {
            0
        } else {
            crate::host::legal_state(&texture, crate::host::texture_state(r.host.state))
        };
        let mut host = match (tiled, aliased_rt) {
            (Some(tiled), _) => HostTexture::new_tiled(texture, state, tiled),
            (None, Some((fp, overflow))) => HostTexture::new_aliased_rt(texture, state, fp, overflow),
            (None, None) => HostTexture::new(texture, state),
        };
        host.base = base;
        host.grown.store(r.host.grown.swap(false, Relaxed), Relaxed);
        if cut_saved > 0 {
            host.cut_saved = cut_saved;
            quality::made(cut_saved, held_base > 0);
        }
        if let Some(why) = why {
            quality::census(why, host.bytes);
        }
        if held_base.min(base) > 0 {
            HELD[0].fetch_add(1, Relaxed);
            HELD[1].fetch_add(host.bytes, Relaxed);
            HELD[3].fetch_add(footprint(&r.desc).map_or(0, |f| f.size), Relaxed);
        }
        host.filled = fills(&r.desc);
        if host.filled {
            KINDS[0].fetch_add(1, Relaxed);
            KINDS[1].fetch_add(host.bytes, Relaxed);
        }
        if r.host.gone.load(Relaxed) {
            KINDS[4].fetch_add(1, Relaxed);
            KINDS[5].fetch_add(host.bytes, Relaxed);
        }
        KINDS[6].fetch_add(1, Relaxed);
        *made = Some((std::sync::Arc::new(host), None));
        if crate::pagemap::on() {
            pagemap_host(r, true);
        }
        crate::descriptor::texture_made(this as usize);
        let evicted = r.host.slot_evicted.swap(0, Relaxed);
        if evicted != 0 {
            let now = crate::host::moment();
            SLOT_EVICT[3].fetch_add(1, Relaxed);
            SLOT_EVICT[4].fetch_add(u64::from(!crate::host::long_ago(evicted, FAST_BACK_MS, 0)), Relaxed);
            SLOT_EVICT[5].fetch_add(now.wrapping_sub(evicted) & 0xffff_ffff, Relaxed);
            r.host.slot_returned.store(now.max(1), Relaxed);
        }
    }
    if texres::two() && !crate::descriptor::describing() {
        let frame = crate::frame::current();
        if r.host.asked.load(Relaxed) != frame {
            r.host.asked.store(frame, Relaxed);
        }
    }
    let now = crate::host::moment();
    if r.host.used.load(Relaxed) != now {
        r.host.used.store(now, Relaxed);
        if crate::cardledger::on()
            && let Some((host, twin)) = made.as_ref()
        {
            crate::cardledger::touch(&host.texture);
            if let Some(twin) = twin {
                crate::cardledger::touch(&twin.colour.texture);
                if let Some(plane) = &twin.plane {
                    crate::cardledger::touch(&plane.texture);
                }
            }
        }
    }
    Ok(made.clone())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn host_made<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    if this.is_null() {
        return None;
    }
    let (host, _) = hosted(this, false)?;
    Some(unsafe { &*std::ptr::from_ref(&host.texture) })
}

#[cfg(any(windows, test))]
fn texture_floor_bytes(vram_budget: Option<u64>) -> u64 {
    const MAX_FLOOR: u64 = 2 << 30;
    match vram_budget {
        Some(budget) => MAX_FLOOR.min(budget / 4),
        None => MAX_FLOOR,
    }
}

#[cfg(windows)]
fn texture_budget_limit() -> Option<u64> {
    static LIMIT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let mb = std::env::var("LEILA_TEXTURE_BUDGET_MB").ok()?;
        mb.trim().parse::<u64>().ok().map(|mb| mb << 20)
    })
}

#[cfg(windows)]
pub(crate) fn object_texture_bytes(this: This) -> Option<u64> {
    if this.is_null() {
        return None;
    }
    quality::whole_bytes(resource(this))
}

#[cfg(windows)]
pub(crate) fn room(memory: Option<[u64; 4]>) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let mut weighed = None;
    let answer = room_weighing(memory, &mut weighed);
    if crate::bench::on() {
        ROOM_WEIGHED.store(weighed.map_or(0, |w: u64| w.saturating_add(1)), Relaxed);
        ROOM_ASKED.store(((crate::host::now_ms() + 1) << 1) | u64::from(answer), Relaxed);
    }
    answer
}

#[cfg(windows)]
fn room_weighing(memory: Option<[u64; 4]>, weighed_out: &mut Option<u64>) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    const WITHOUT_BUDGET: u64 = 4 << 30;
    let limit = texture_budget_limit();
    let filled = KINDS[1].load(Relaxed) + crate::tiles::given_total();
    if let Some(limit) = limit {
        return filled < limit;
    }
    let floor = texture_floor_bytes(memory.map(|[budget, ..]| budget));
    if filled < floor {
        return true;
    }
    match memory {
        Some([budget, used, ..]) => {
            let line = line_less_headroom(budget);
            let weighed = queue_use(memory, used);
            *weighed_out = Some(weighed);
            let credited = weighed < line;
            if real_budget_blocks(credited, budget, used) {
                let n = ROOM_REAL[0].fetch_add(1, Relaxed) + 1;
                let on = crate::toggled!("LEILA_ROOM_REAL");
                if n == 1 || n.is_multiple_of(20_000) {
                    tracing::info!(
                        times = n,
                        in_use_mb = used >> 20,
                        budget_mb = budget >> 20,
                        free_in_blocks_mb = crate::pool::texture_room() >> 20,
                        refused = on,
                        "room for textures by what lies free in texture blocks alone: the card's memory in use is at its budget (LEILA_ROOM_REAL, on unless =0, says no room then)"
                    );
                }
                return room_allowed(credited, budget, used, on);
            }
            credited
        }
        None => filled < WITHOUT_BUDGET,
    }
}

#[cfg(windows)]
fn queue_use(memory: Option<[u64; 4]>, used: u64) -> u64 {
    counted_use(used, crate::pool::texture_room(), crate::shadow::card_room_kept() + targets_room_kept(memory))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn counted_use(used: u64, free_in_blocks: u64, kept: u64) -> u64 {
    used.saturating_sub(free_in_blocks) + kept
}

#[cfg(any(windows, test))]
const REAL_MARGIN: u64 = 256 << 20;

#[cfg(windows)]
static ROOM_REAL: [std::sync::atomic::AtomicU64; 1] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 1];

#[cfg(any(windows, test))]
fn real_budget_blocks(credited: bool, budget: u64, used: u64) -> bool {
    credited && used >= budget.saturating_sub(REAL_MARGIN)
}

#[cfg(any(windows, test))]
fn room_allowed(credited: bool, budget: u64, used: u64, guard_on: bool) -> bool {
    credited && !(guard_on && real_budget_blocks(credited, budget, used))
}

#[cfg(windows)]
#[cfg(windows)]
fn keep_free_bytes() -> u64 {
    static KEEP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| {
        std::env::var("LEILA_TEXTURE_KEEP_FREE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(512 << 20, |mb| mb.min(8192) << 20)
    })
}

#[cfg(windows)]
fn dynamic_texture_cap(memory: Option<[u64; 4]>) -> Option<u64> {
    let keep = keep_free_bytes();
    if keep == 0 {
        return None;
    }
    let [budget, used, ..] = memory?;
    let total = HOST_TEXTURES[1].load(std::sync::atomic::Ordering::Relaxed);
    let others = used.saturating_sub(total);
    Some(budget.saturating_sub(keep).saturating_sub(others))
}

fn small_upload_bytes() -> u64 {
    static BYTES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("LEILA_SMALL_UPLOAD_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(512).min(4096) << 10
    })
}

fn small_room_bytes() -> u64 {
    static BYTES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("LEILA_SMALL_UPLOAD_ROOM_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(192).min(384) << 20
    })
}

fn small_past_cap(total: u64, reserve: u64, cap: u64, small: u64, room: u64) -> bool {
    let after = total.saturating_add(reserve);
    after <= cap || reserve <= small && after <= cap.saturating_add(room)
}

fn first_upload_allowance_mb() -> u64 {
    static ALLOWANCE_MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ALLOWANCE_MB.get_or_init(|| {
        std::env::var("LEILA_TEXTURE_FIRST_UPLOAD_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(128)
            .clamp(0, 512)
    })
}

#[cfg(windows)]
pub(crate) fn room_for_first_upload(memory: Option<[u64; 4]>, reserve: u64) -> bool {
    let mb = first_upload_allowance_mb();
    let filled = KINDS[1].load(std::sync::atomic::Ordering::Relaxed) + crate::tiles::given_total();
    if let Some(limit) = texture_budget_limit() {
        let total = HOST_TEXTURES[1].load(std::sync::atomic::Ordering::Relaxed);
        if total.saturating_add(reserve) > limit {
            FIRST_UPLOAD_REASONS[FirstUpload::ExplicitBudget as usize]
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
    }
    if let Some(cap) = dynamic_texture_cap(memory) {
        let total = HOST_TEXTURES[1].load(std::sync::atomic::Ordering::Relaxed);
        if !small_past_cap(total, reserve, cap, small_upload_bytes(), small_room_bytes())
            && crate::pool::texture_widest_free(reserve) < reserve
        {
            FIRST_UPLOAD_REASONS[FirstUpload::ExplicitBudget as usize]
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
    }
    let free_blocks = crate::pool::texture_room();
    let counted = memory.map_or(0, |[_, used, ..]| {
        used.saturating_sub(free_blocks) + crate::shadow::card_room_kept() + targets_room_kept(memory)
    });
    let why = first_upload_decision(
        memory,
        reserve,
        room(memory),
        texture_budget_limit().is_some(),
        mb,
        filled,
        counted,
        free_blocks,
        if memory.is_some_and(|[budget, used, ..]| used >= budget) { crate::pool::texture_widest_free(reserve) } else { 0 },
    );
    FIRST_UPLOAD_REASONS[why as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    why == FirstUpload::Allow
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum FirstUpload {
    Allow,
    ExplicitBudget,
    NoMemory,
    AllowanceOff,
    FilledCeiling,
    WholeCard,
}

#[cfg(windows)]
pub(crate) static FIRST_UPLOAD_REASONS: [std::sync::atomic::AtomicU64; 6] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 6];

#[cfg(any(windows, test))]
#[allow(clippy::too_many_arguments)]
fn first_upload_decision(
    memory: Option<[u64; 4]>,
    reserve: u64,
    room_ok: bool,
    explicit_limit: bool,
    allowance_mb: u64,
    filled: u64,
    _counted: u64,
    free_blocks: u64,
    widest_free: u64,
) -> FirstUpload {
    if room_ok {
        return FirstUpload::Allow;
    }
    if explicit_limit {
        return FirstUpload::ExplicitBudget;
    }
    let Some([budget, used, ..]) = memory else { return FirstUpload::NoMemory; };
    if allowance_mb == 0 {
        return FirstUpload::AllowanceOff;
    }
    let ceiling = room_line(budget).saturating_add(allowance_mb << 20).min(budget / 100 * 80);
    if filled.saturating_add(reserve) >= ceiling {
        return FirstUpload::FilledCeiling;
    }
    let new_card_bytes = reserve.saturating_sub(free_blocks);
    let needs_new_block = new_card_bytes > 0 || reserve > widest_free;
    if needs_new_block && used.saturating_add(new_card_bytes) >= budget {
        return FirstUpload::WholeCard;
    }
    FirstUpload::Allow
}

#[cfg(windows)]
pub(crate) fn first_upload_headroom(memory: Option<[u64; 4]>) -> u64 {
    let filled = KINDS[1].load(std::sync::atomic::Ordering::Relaxed) + crate::tiles::given_total();
    let free_blocks = crate::pool::texture_room();
    first_upload_headroom_from(memory, first_upload_allowance_mb(), filled, free_blocks)
}

#[cfg(any(windows, test))]
fn first_upload_headroom_from(
    memory: Option<[u64; 4]>,
    allowance_mb: u64,
    filled: u64,
    free_blocks: u64,
) -> u64 {
    let Some([budget, used, ..]) = memory else { return 0 };
    let ceiling = room_line(budget)
        .saturating_add(allowance_mb << 20)
        .min(budget / 100 * 80);
    let texture_room = ceiling.saturating_sub(filled).saturating_sub(1);
    let new_card_room = budget.saturating_sub(used).saturating_sub(1);
    texture_room.min(free_blocks.saturating_add(new_card_room))
}

#[cfg(windows)]
pub(crate) fn first_upload_reasons() -> [u64; 6] {
    use std::sync::atomic::Ordering::Relaxed;
    FIRST_UPLOAD_REASONS
        .iter()
        .map(|c| c.swap(0, Relaxed))
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
}

#[cfg(windows)]
pub(crate) fn targets_room_kept(memory: Option<[u64; 4]>) -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static REQUESTED: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let requested = *REQUESTED.get_or_init(|| {
        std::env::var("LEILA_CARD_ROOM_FOR_TARGETS_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|mb| mb.min(8192) << 20)
    });
    let most = requested.unwrap_or(match memory {
        Some([budget, ..]) if budget <= (8u64 << 30) => 2560 << 20,
        _ => 3072 << 20,
    });
    static SETTLE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let settle = *SETTLE.get_or_init(|| {
        std::env::var("LEILA_CARD_ROOM_FOR_TARGETS_SETTLE_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(20_000)
    });
    let targets = HOST_TEXTURES[1]
        .load(Relaxed)
        .saturating_sub(KINDS[1].load(Relaxed))
        .saturating_add(crate::alias_rt::allocated_bytes());
    static PEAK: AtomicU64 = AtomicU64::new(0);
    let peak = PEAK.fetch_max(targets, Relaxed).max(targets);
    static GREW: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let now = crate::host::now_ms();
    let (last, since) = (GREW[0].load(Relaxed), GREW[1].load(Relaxed));
    let (last, since) = targets_seen(last, since, targets, now);
    GREW[0].store(last, Relaxed);
    GREW[1].store(since, Relaxed);
    static FLAT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *FLAT.get_or_init(|| std::env::var_os("LEILA_CARD_ROOM_FOR_TARGETS_MB").is_some()) {
        return targets_kept(most, targets, now.saturating_sub(since), settle);
    }
    targets_kept_from_peak(most, targets, peak)
}

#[cfg(any(windows, test))]
fn targets_seen(last: u64, since: u64, targets: u64, now: u64) -> (u64, u64) {
    const STEP: u64 = 64 << 20;
    if targets >= last.saturating_add(STEP) {
        (targets, now)
    } else if targets.saturating_add(STEP) <= last {
        (targets, since)
    } else {
        (last, since)
    }
}

#[cfg(any(windows, test))]
fn targets_kept(most: u64, targets: u64, still_ms: u64, settle: u64) -> u64 {
    if settle > 0 && targets >= most / 4 && still_ms >= settle {
        0
    } else {
        most.saturating_sub(targets)
    }
}

#[cfg(any(windows, test))]
fn targets_kept_from_peak(most: u64, targets: u64, peak: u64) -> u64 {
    const LEAST: u64 = 256 << 20;
    peak.saturating_add(peak / 2).max(LEAST).min(most).saturating_sub(targets)
}

#[cfg(windows)]
pub(crate) fn room_terms(memory: Option<[u64; 4]>) -> Option<[u64; 8]> {
    if std::env::var_os("LEILA_TEXTURE_BUDGET_MB").is_some() {
        return None;
    }
    let [budget, used, ..] = memory?;
    Some(
        [
            budget,
            used,
            crate::pool::texture_room(),
            crate::shadow::card_room_kept(),
            targets_room_kept(memory),
            texture_line(budget),
            texture_line(budget).saturating_sub(face_headroom_bytes()),
            KINDS[1].load(std::sync::atomic::Ordering::Relaxed) + crate::tiles::given_total(),
        ]
        .map(|bytes| bytes >> 20),
    )
}

#[cfg(windows)]
pub(crate) static ROOM_WEIGHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub(crate) static ROOM_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub(crate) static ROOM_LATELY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub(crate) fn room_lately() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let tenth = crate::host::now_ms() / 100 + 1;
    let last = ROOM_LATELY.load(Relaxed);
    if last >> 1 == tenth {
        return last & 1 != 0;
    }
    let room = room(crate::host::host().and_then(|h| h.video_memory()));
    ROOM_LATELY.store((tenth << 1) | u64::from(room), Relaxed);
    room
}

#[cfg(windows)]
pub(crate) fn room_percent() -> u64 {
    static PERCENT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PERCENT.get_or_init(|| {
        std::env::var("LEILA_TEXTURE_ROOM_PERCENT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(90, |percent| percent.clamp(50, 97))
    })
}

#[cfg(windows)]
fn face_headroom_bytes() -> u64 {
    static MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MB.get_or_init(|| {
        std::env::var("LEILA_FACE_HEADROOM_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(256)
            .clamp(0, 512)
            << 20
    })
}

#[cfg(windows)]
pub(crate) fn room_line(budget: u64) -> u64 {
    if texres::on() {
        return texres::target(budget) + face_headroom_bytes();
    }
    static SET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let percent = if *SET.get_or_init(|| std::env::var_os("LEILA_TEXTURE_ROOM_PERCENT").is_some()) {
        Some(room_percent())
    } else {
        None
    };
    static FRAMEGEN_RESERVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let framegen_reserve = *FRAMEGEN_RESERVE
        .get_or_init(|| std::env::var_os("LEILA_FRAMEGEN_ROOM_RESERVE").is_some());
    room_line_for(budget, percent, framegen_reserve, crate::streamline::framegen_available())
}

#[cfg(windows)]
pub(crate) fn bench_texture_line(budget: u64) -> Option<u64> {
    if texture_budget_limit().is_some() {
        return None;
    }
    Some(line_less_headroom(budget))
}

#[cfg(windows)]
fn line_less_headroom(budget: u64) -> u64 {
    texture_line(budget).saturating_sub(face_headroom_bytes())
}

#[cfg(any(windows, test))]
fn room_line_for(budget: u64, percent: Option<u64>, framegen_reserve: bool, framegen_available: bool) -> u64 {
    if framegen_reserve && !framegen_available {
        return budget / 100 * percent.unwrap_or(80).min(80);
    }
    percent.map_or_else(|| line_for(budget), |p| budget / 100 * p.clamp(50, 97))
}

#[cfg(any(windows, test))]
fn line_for(budget: u64) -> u64 {
    budget.saturating_sub((768u64 << 20).max(budget / 20)).max(budget / 100 * 90)
}

#[cfg(windows)]
fn commit_floor() -> u64 {
    static FLOOR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FLOOR.get_or_init(|| {
        std::env::var("LEILA_TEXTURE_COMMIT_FLOOR_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(COMMIT_FLOOR_MB)
            << 20
    })
}

#[cfg(any(windows, test))]
const COMMIT_FLOOR_MB: u64 = 4096;
#[cfg(any(windows, test))]
const CUT_DOWN_STEP: u64 = 256 << 20;
#[cfg(any(windows, test))]
const CUT_UP_STEP: u64 = 128 << 20;
#[cfg(any(windows, test))]
const CUT_HYSTERESIS: u64 = 1 << 30;
#[cfg(any(windows, test))]
const CUT_HOLES: u64 = 2 * CUT_DOWN_STEP;

#[cfg(windows)]
static COMMIT_CUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
static COMMIT_CUT_SEEN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[derive(Clone, Copy, Debug)]
#[cfg(any(windows, test))]
struct CutInputs {
    floor: u64,
    counted_in_commit: bool,
    headroom: u64,
    counted: u64,
    line: u64,
    slack: u64,
    most: u64,
    holes: u64,
}

#[cfg(any(windows, test))]
fn next_cut(cut: u64, t: CutInputs) -> u64 {
    if t.floor == 0 || !t.counted_in_commit {
        return 0;
    }
    let cut = cut.min(t.most);
    if t.headroom >= t.floor + CUT_HYSTERESIS {
        return cut.saturating_sub(CUT_UP_STEP);
    }
    if t.headroom >= t.floor
        || t.counted > t.line.saturating_sub(cut) + t.slack
        || t.holes >= CUT_HOLES
    {
        return cut;
    }
    (cut + (t.floor - t.headroom).min(CUT_DOWN_STEP)).min(t.most)
}

#[cfg(windows)]
pub(crate) fn commit_cut() -> u64 {
    COMMIT_CUT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(windows)]
pub(crate) fn texture_line(budget: u64) -> u64 {
    room_line(budget).saturating_sub(commit_cut())
}

#[cfg(windows)]
pub(crate) fn commit_cut_tick(memory: Option<[u64; 4]>) {
    use std::sync::atomic::Ordering::Relaxed;
    let floor = commit_floor();
    let Some([budget, used, ..]) = memory else { return };
    let Some(status) = crate::residency::memory_status() else { return };
    let mapped = crate::procmem::card_mapped();
    let line = room_line(budget).saturating_sub(face_headroom_bytes());
    let inputs = CutInputs {
        floor,
        counted_in_commit: mapped.is_some_and(|wc| wc >= used / 2),
        headroom: status.ullAvailPageFile,
        counted: queue_use(memory, used),
        line,
        slack: budget / 50,
        most: (budget / 4).min(line.saturating_sub(texture_floor_bytes(Some(budget)))),
        holes: crate::pool::texture_room(),
    };
    let was = COMMIT_CUT.load(Relaxed);
    let cut = next_cut(was, inputs);
    COMMIT_CUT.store(cut, Relaxed);
    if cut > 0 {
        COMMIT_CUT_SEEN[0].fetch_add(1, Relaxed);
        COMMIT_CUT_SEEN[1].fetch_max(cut, Relaxed);
    }
    static SAID_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = crate::host::now_ms();
    let started_or_ended = (was == 0) != (cut == 0);
    if started_or_ended || (cut > 0 && now >= SAID_AT.load(Relaxed) + 30_000) {
        SAID_AT.store(now, Relaxed);
        tracing::info!(
            "texture line under the PC's commit (LEILA_TEXTURE_COMMIT_FLOOR_MB={}): {} MB down ({} MB at most), the line {} MB; \
             the PC's commit left {} MB (of a limit of {} MB, without the page file's growth); the card {} MB in use of a budget of \
             {} MB ({} MB free in texture blocks), {} MB of the process's private bytes write-combined (the card's memory \
             mapped into it); cut {} s since the start, at most {} MB",
            floor >> 20,
            cut >> 20,
            inputs.most >> 20,
            line.saturating_sub(cut) >> 20,
            status.ullAvailPageFile >> 20,
            status.ullTotalPageFile >> 20,
            used >> 20,
            budget >> 20,
            inputs.holes >> 20,
            mapped.unwrap_or(0) >> 20,
            COMMIT_CUT_SEEN[0].load(Relaxed),
            COMMIT_CUT_SEEN[1].load(Relaxed) >> 20,
        );
    }
}

#[cfg(windows)]
pub(crate) fn card_copy_fits(budget: u64, used: u64, len: u64) -> bool {
    under_line(room_line(budget), used, len)
}

#[cfg(any(windows, test))]
fn under_line(line: u64, used: u64, len: u64) -> bool {
    used.saturating_add(len) <= line
}

#[cfg(windows)]
pub(crate) fn placed_known(address: u64, desc: &[u32; 14]) -> Option<This> {
    let mut key = *desc;
    key[1] = 0;
    key[13] = 0;
    let map = PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    map.get(&(address, key)).or_else(|| map.get(&(address, *desc))).map(|&r| r as This)
}

#[cfg(windows)]
pub(crate) fn copy_state(this: This) -> Option<(u8, u64, u64)> {
    use std::sync::atomic::Ordering::Relaxed;
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER {
        return None;
    }
    let memory = r.data() as u64;
    let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    Some(match made.as_ref() {
        Some((host, _)) => (2, host.bytes, memory),
        None => (u8::from(r.host.gone.load(Relaxed)), quality::whole_bytes(r).unwrap_or(0), memory),
    })
}

#[cfg(windows)]
pub(crate) fn card_accounting(room: bool, due: [u64; 5], never: Vec<(u64, u64)>, gone: Vec<(u64, u64)>) {
    use std::sync::atomic::Ordering::Relaxed;
    static WALKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static BEFORE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
    if WALKING.swap(true, Relaxed) {
        return;
    }
    let began = std::time::Instant::now();
    let mut copies: Vec<(usize, ResourceDesc, u64, bool)> = Vec::new();
    let mut without = [0u64; 2];
    {
        let all = textures();
        for &at in all.iter() {
            let r = unsafe { &*(at as *const Resource) };
            if !fills(&r.desc) {
                continue;
            }
            let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
            match made.as_ref() {
                Some((host, _)) => copies.push(match &host.tiled {
                    Some(tiled) => (r.data() as usize, r.desc, tiled.given_bytes(), true),
                    None => (r.data() as usize, r.desc, host.bytes, false),
                }),
                None => without[usize::from(r.host.gone.load(Relaxed))] += 1,
            }
        }
    }
    let kinds = KINDS.each_ref().map(|k| k.load(Relaxed));
    let mut since = [0u64; 5];
    for ((slot, now), before) in since.iter_mut().zip([kinds[2], kinds[3], kinds[4], kinds[5], kinds[6]]).zip(&BEFORE) {
        *slot = now.saturating_sub(before.swap(now, Relaxed));
    }
    let video = crate::host::host().and_then(|h| h.video_memory());
    let noted_us = began.elapsed().as_micros() as u64;
    let walk = move || {
        fn texels(m: &texture::Mip) -> u64 {
            u64::from(m.width) * u64::from(m.height) * u64::from(m.depth)
        }
        let began = std::time::Instant::now();
        let mut c = [0u64; 7];
        let mut on_demand = [0u64; 2];
        for &(memory, desc, bytes, by_level) in &copies {
            c[0] += 1;
            c[1] += bytes;
            if by_level {
                on_demand[0] += 1;
                on_demand[1] += bytes;
                continue;
            }
            let Some(layout) = texture_layout(&desc).map(|t| t.planes[0].layout.clone()) else {
                c[6] += 1;
                continue;
            };
            if layout.size == 0 || crate::texture::committed(memory as *const u8, layout.size as usize) {
                continue;
            }
            c[3] += 1;
            let mips = &layout.mips;
            let tail = (layout.first_tail_mip as usize).min(mips.len());
            let there = |from: u64, to: u64| {
                (0..u64::from(layout.slices)).all(|slice| {
                    let at = memory as u64 + slice * layout.slice_size + from;
                    crate::texture::committed(at as *const u8, (to - from) as usize)
                })
            };
            let all: u64 = mips.iter().map(texels).sum::<u64>().max(1);
            let (mut missing, mut any) = (0u64, false);
            for (level, m) in mips.iter().enumerate().take(tail) {
                let end = if level == 0 { layout.slice_size } else { mips[level - 1].offset };
                if end <= m.offset {
                    continue;
                }
                if there(m.offset, end) {
                    any = true;
                } else {
                    missing += texels(m);
                    c[4] += u64::from(level == 0);
                }
            }
            if tail < mips.len() {
                if there(0, layout.alignment.min(layout.slice_size).max(1)) {
                    any = true;
                } else {
                    missing += mips[tail..].iter().map(texels).sum::<u64>();
                }
            }
            c[2] += (u128::from(bytes) * u128::from(missing) / u128::from(all)) as u64;
            c[5] += u64::from(!any);
        }
        let mapped = |list: &[(u64, u64)]| {
            let mut n = [0u64; 7];
            for &(at, len) in list {
                n[0] += 1;
                n[1] += len;
                let there = crate::texture::mapped_bytes(at as *const u8, len as usize);
                if len > 0 && there >= len {
                    n[2] += 1;
                    n[3] += len;
                } else if there > 0 {
                    n[4] += 1;
                    n[5] += there;
                } else {
                    n[6] += 1;
                }
            }
            n
        };
        let (never, gone) = (mapped(&never), mapped(&gone));
        let [budget_mb, used_mb] = video.map_or([0, 0], |v| [v[0] >> 20, v[1] >> 20]);
        let [copies_n, copies_mb, unmapped_mb, partly, largest, nothing, unknown] =
            [c[0], c[1] >> 20, c[2] >> 20, c[3], c[4], c[5], c[6]];
        let [without_never, without_gone] = without;
        let [due_slots, due_uploaded, due_other, alive_n, alive_mb] = [due[0], due[1], due[2], due[3], due[4] >> 20];
        let [never_n, never_mb, never_whole, never_whole_mb, never_part, never_part_mb, never_none] =
            [never[0], never[1] >> 20, never[2], never[3] >> 20, never[4], never[5] >> 20, never[6]];
        let [gone_n, gone_mb, gone_whole, gone_whole_mb, gone_part, gone_part_mb, gone_none] =
            [gone[0], gone[1] >> 20, gone[2], gone[3] >> 20, gone[4], gone[5] >> 20, gone[6]];
        let [let_go, let_go_mb, again, again_mb, made] = [since[0], since[1] >> 20, since[2], since[3] >> 20, since[4]];
        let walk_ms = began.elapsed().as_millis() as u64;
        let [by_level_n, by_level_mb] = [on_demand[0], on_demand[1] >> 20];
        tracing::info!(
            "card accounting: room {room}, the card {used_mb} MB in use of a budget of {budget_mb} MB; host copies of textures the title \
             fills: {copies_n} alive {copies_mb} MB, of which {unmapped_mb} MB are levels whose title memory is not mapped ({partly} copies \
             with such a level, {largest} of them the largest level, {nothing} with no level mapped; {unknown} without a console layout, not \
             asked); title textures without a host copy: {without_never} never had one, {without_gone} had one let go; due slots: \
             {due_slots} ({due_uploaded} uploaded before, {due_other} of nothing the title fills), their textures: {alive_n} with a host \
             copy alive ({alive_mb} MB, no card memory needed); {never_n} that never had one ({never_mb} MB of title memory: {never_whole} \
             all mapped {never_whole_mb} MB, {never_part} in part {never_part_mb} MB mapped, {never_none} not mapped); {gone_n} whose host \
             copy was let go ({gone_mb} MB: {gone_whole} all mapped {gone_whole_mb} MB, {gone_part} in part {gone_part_mb} MB mapped, \
             {gone_none} not mapped); since the line before: {let_go} host copies let go {let_go_mb} MB, {again} made again {again_mb} MB, \
             {made} made in all; noting took {noted_us} us on the frame's thread, the walk {walk_ms} ms on its own; of the host \
             copies {by_level_n} are made level by level and hold {by_level_mb} MB of tiles (in the MB alive, not in the levels not mapped)"
        );
        WALKING.store(false, Relaxed);
    };
    if std::thread::Builder::new().name("card accounting".into()).spawn(walk).is_err() {
        WALKING.store(false, Relaxed);
    }
}

#[cfg(windows)]
static FLUSH_ASKED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
#[cfg(windows)]
pub(crate) const FLUSH_SOFT: u8 = 1;
#[cfg(windows)]
pub(crate) const FLUSH_HARD: u8 = 2;

#[cfg(windows)]
pub(crate) fn ask_flush(kind: u8) {
    FLUSH_ASKED.fetch_max(kind, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(windows)]
fn flush_idle_ms(kind: u8) -> (u64, u64) {
    if kind == FLUSH_HARD {
        (1_000, 3_000)
    } else {
        (3_000, 10_000)
    }
}

#[cfg(windows)]
fn empty_working_set() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32EmptyWorkingSet(process: windows_sys::Win32::Foundation::HANDLE) -> i32;
    }
    crate::memcalls::metered(crate::memcalls::Api::EmptyWorkingSet, 0, || unsafe {
        K32EmptyWorkingSet(windows_sys::Win32::System::Threading::GetCurrentProcess()) != 0
    })
}

pub(crate) fn soft_budget() -> Option<u64> {
    static SOFT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *SOFT.get_or_init(|| {
        let mb = std::env::var("LEILA_TEXTURE_SOFT_MB").ok()?.trim().parse::<u64>().ok()?;
        (mb > 0).then_some(mb << 20)
    })
}

const SOFT_IDLE_MS: u64 = 5_000;

pub(crate) static SOFT_SWEEPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn soft_keep(filled: u64, soft: u64, kept: (u64, u64)) -> (u64, u64) {
    let (idle_ms, most) = kept;
    if filled <= soft {
        return kept;
    }
    let over = filled - soft;
    if idle_ms > SOFT_IDLE_MS { (SOFT_IDLE_MS, over) } else { (idle_ms, most.max(over)) }
}

#[cfg(windows)]
pub(crate) fn let_go_idle() {
    use std::sync::atomic::Ordering::Relaxed;
    const IDLE_FRAMES: u64 = 4;
    let flush = FLUSH_ASKED.swap(0, Relaxed);
    demote::start();
    texres::start();
    park::start();
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_TEXTURE_SWEEP").is_none_or(|v| v != "0")) {
        return;
    }
    {
        let mut replaced = REPLACED.lock().unwrap_or_else(|e| e.into_inner());
        let (gone, keep): (Vec<_>, Vec<_>) =
            replaced.drain(..).partition(|(at, (host, _))| {
                crate::host::long_ago(*at, 1000, IDLE_FRAMES) && crate::host::references(&host.texture) == 1
            });
        *replaced = keep;
        drop(replaced);
        for (_, made) in gone {
            crate::host::retire(made);
        }
    }
    let memory = crate::host::host().and_then(|h| h.video_memory());
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let keep = *KEEP
        .get_or_init(|| !matches!(std::env::var("LEILA_TEXTURE_KEEP").as_deref(), Ok("0") | Ok("1")));
    let host_idle = if flush != 0 { None } else { crate::residency::host_texture_idle_ms() };
    let card_rule = match memory {
        _ if flush != 0 => (flush_idle_ms(flush).0, u64::MAX),
        Some([budget, used, ..]) if keep => {
            let used = used.saturating_sub(crate::pool::texture_room())
                + crate::shadow::card_room_kept()
                + targets_room_kept(memory);
            let line = texture_line(budget).saturating_sub(face_headroom_bytes());
            crate::host::vram_keep_below(budget, used, line)
        }
        _ => (crate::host::vram_idle_ms(memory), u64::MAX),
    };
    let (idle_ms, most, unmapped_only) = idle_sweep_policy(host_idle, card_rule);
    let (idle_ms, most) = match soft_budget().or_else(|| dynamic_texture_cap(memory)) {
        Some(soft) => {
            let filled = HOST_TEXTURES[1].load(Relaxed);
            let kept = soft_keep(filled, soft, (idle_ms, most));
            if kept != (idle_ms, most) {
                SOFT_SWEEPS.fetch_add(1, Relaxed);
            }
            kept
        }
        None => (idle_ms, most),
    };
    let stream_retire_candidates: Vec<(usize, u64, u64)> = if crate::stream_retire::enabled() {
        let ranges = crate::stream_retire::drain_unmapped(256);
        if ranges.is_empty() {
            Vec::new()
        } else {
            let map = PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::with_capacity(ranges.len().min(512));
            for (from, to) in ranges {
                for (&(addr, ref key), &at) in map.range((from, [0; 14])..(to, [0; 14])) {
                    let span = placed_bytes(key).unwrap_or(crate::stream_retire::STREAM_PAGE as u64);
                    out.push((at, addr, span));
                    if out.len() >= 1024 {
                        break;
                    }
                }
                if out.len() >= 1024 {
                    break;
                }
            }
            out
        }
    } else {
        Vec::new()
    };

    let (mut went, mut bytes, mut first) = (0u64, 0u64, None);
    let sparse = if flush == 0 { compact_plan(memory) } else { None };
    let all = textures();
    let held = std::time::Instant::now();

    if crate::stream_retire::enabled() {
        let drain_start = std::time::Instant::now();
        for (at, addr, span) in stream_retire_candidates {
            if drain_start.elapsed().as_micros() >= 2000 {
                crate::stream_retire::requeue_deferred(addr, span);
                continue;
            }
            if !all.contains(&at) {
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            let used = r.host.used.load(Relaxed);
            if !r.host.placed.load(Relaxed)
                || !fills(&r.desc)
                || crate::texture::host_wrote(at)
            {
                continue;
            }
            if !crate::stream_retire::is_wholly_unmapped(addr, span) {
                crate::stream_retire::STATS[3].fetch_add(1, Relaxed);
                continue;
            }
            if crate::texture::committed(r.data().cast_const(), 1) {
                continue;
            }
            const STREAM_RETIRE_GRACE_MS: u64 = 500;
            if used == 0 || !crate::host::long_ago(used, STREAM_RETIRE_GRACE_MS, IDLE_FRAMES) {
                crate::stream_retire::STATS[2].fetch_add(1, Relaxed);
                crate::stream_retire::requeue_deferred(addr, span);
                continue;
            }
            let (gone, busy) = {
                let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
                match made.as_ref() {
                    Some((host, _))
                        if crate::host::long_ago(r.host.used.load(Relaxed), STREAM_RETIRE_GRACE_MS, IDLE_FRAMES)
                            && std::sync::Arc::strong_count(host) == 1
                            && crate::host::references(&host.texture) == 1 =>
                    {
                        crate::texture::unstage(at as This);
                        r.host.wanted.store(u32::MAX, Relaxed);
                        (made.take(), false)
                    }
                    Some(_) => (None, true),
                    None => (None, false),
                }
            };
            if busy {
                crate::stream_retire::STATS[2].fetch_add(1, Relaxed);
                crate::stream_retire::requeue_deferred(addr, span);
            } else if let Some((host, _)) = gone {
                r.host.gone.store(true, Relaxed);
                KINDS[2].fetch_add(1, Relaxed);
                KINDS[3].fetch_add(host.bytes, Relaxed);
                STREAMED_OUT[0].fetch_add(1, Relaxed);
                STREAMED_OUT[1].fetch_add(host.bytes, Relaxed);
                crate::stream_retire::STATS[0].fetch_add(1, Relaxed);
                crate::stream_retire::STATS[1].fetch_add(host.bytes, Relaxed);
                went += 1;
                bytes += host.bytes;
                if first.is_none() {
                    first = Some(at);
                }
                crate::host::retire(host);
            }
        }
        crate::stream_retire::STATS[4].fetch_add(drain_start.elapsed().as_micros() as u64, Relaxed);
        crate::stream_retire::STATS[5].fetch_add(1, Relaxed);
        crate::stream_retire::log_summary_if_due();
    }

    if !crate::stream_retire::enabled() && sweep_unmapped_on() {
        const PART: usize = 8192;
        static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let (mut looked, mut next) = (0, 0);
        for &at in all.range(FROM.load(Relaxed)..).take(PART) {
            looked += 1;
            next = at + 1;
            let r = unsafe { &*(at as *const Resource) };
            let used = r.host.used.load(Relaxed);
            if !streamed_out_candidate(
                r.host.placed.load(Relaxed),
                fills(&r.desc),
                used,
                used != 0 && crate::host::long_ago(used, STREAMED_OUT_IDLE_MS, IDLE_FRAMES),
                crate::texture::host_wrote(at),
            ) || crate::texture::committed(r.data().cast_const(), 1)
            {
                continue;
            }
            let gone = {
                let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
                let free = made.as_ref().is_some_and(|(host, _)| {
                    crate::host::long_ago(r.host.used.load(Relaxed), STREAMED_OUT_IDLE_MS, IDLE_FRAMES)
                        && std::sync::Arc::strong_count(host) == 1
                        && crate::host::references(&host.texture) == 1
                });
                if free {
                    let Some(copy) = r.take_unmapped_host(&mut made) else { continue };
                    if crate::pagemap::on() {
                        pagemap_host(r, false);
                    }
                    crate::texture::unstage(at as This);
                    r.host.wanted.store(u32::MAX, Relaxed);
                    r.host.used.store(0, Relaxed);
                    Some(copy)
                } else {
                    None
                }
            };
            if let Some((host, _)) = gone {
                r.host.gone.store(true, Relaxed);
                KINDS[2].fetch_add(1, Relaxed);
                KINDS[3].fetch_add(host.bytes, Relaxed);
                STREAMED_OUT[0].fetch_add(1, Relaxed);
                STREAMED_OUT[1].fetch_add(host.bytes, Relaxed);
                went += 1;
                bytes += host.bytes;
                if first.is_none() {
                    first = Some(at);
                }
                crate::host::retire(host);
            }
        }
        FROM.store(if looked == PART { next } else { 0 }, Relaxed);
    }
    let began = std::time::Instant::now();
    const PART: usize = 8192;
    const MAX_SWEEP_US: u128 = 4_000;
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static WHOLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let whole = *WHOLE.get_or_init(|| std::env::var_os("LEILA_TEXTURE_SWEEP").is_some_and(|v| v == "whole"));
    let full_scan = flush != 0 || whole;
    let from = if full_scan { 0 } else { FROM.load(Relaxed) };
    let mut by_age: Vec<(u64, usize)> = Vec::new();
    if most != u64::MAX {
        if full_scan {
            for &at in all.iter() {
                let r = unsafe { &*(at as *const Resource) };
                let used = r.host.used.load(Relaxed);
                if used != 0 && fills(&r.desc) && crate::host::long_ago(used, idle_ms, IDLE_FRAMES) {
                    by_age.push((used & 0xffff_ffff, at));
                }
            }
        } else {
            let (mut scanned, mut last_at) = (0usize, 0usize);
            for &at in all.range(from..).take(PART) {
                scanned += 1;
                last_at = at;
                let r = unsafe { &*(at as *const Resource) };
                let used = r.host.used.load(Relaxed);
                if used != 0 && fills(&r.desc) && crate::host::long_ago(used, idle_ms, IDLE_FRAMES) {
                    by_age.push((used & 0xffff_ffff, at));
                }
            }
            FROM.store(if scanned == PART { last_at + 1 } else { 0 }, Relaxed);
        }
        by_age.sort_unstable();
    }
    let part = if most != u64::MAX {
        0
    } else if full_scan {
        usize::MAX
    } else {
        PART
    };
    let mut looked = 0usize;
    for at in all.range(from..).take(part).copied().chain(by_age.iter().map(|&(_, at)| at)) {
        if bytes >= most {
            break;
        }
        looked += 1;
        if !full_scan && most == u64::MAX {
            FROM.store(if looked == PART { at + 1 } else { 0 }, Relaxed);
        }
        if !full_scan && (looked & 255) == 0 && began.elapsed().as_micros() >= MAX_SWEEP_US {
            if most == u64::MAX {
                FROM.store(at + 1, Relaxed);
            }
            break;
        }
        let r = unsafe { &*(at as *const Resource) };
        let used = r.host.used.load(Relaxed);
        if used == 0 || !fills(&r.desc) || !crate::host::long_ago(used, idle_ms, IDLE_FRAMES) || crate::texture::host_wrote(at) {
            continue;
        }
        if unmapped_only {
            let unmapped = r.host.placed.load(Relaxed)
                && footprint(&r.desc).is_some_and(|f| {
                    f.size > 0 && crate::texture::mapped_bytes(r.data().cast_const(), f.size as usize) == 0
                });
            if !unmapped {
                continue;
            }
        }
        let gone = {
            let mut made = if unmapped_only {
                let Ok(made) = r.host.made.try_lock() else { continue };
                made
            } else {
                r.host.made.lock().unwrap_or_else(|e| e.into_inner())
            };
            let idle = made.as_ref().is_some_and(|(host, _)| {
                crate::host::long_ago(r.host.used.load(Relaxed), idle_ms, IDLE_FRAMES)
                    && std::sync::Arc::strong_count(host) == 1
                    && crate::host::references(&host.texture) == 1
            });
            if idle {
                let pressure_gone = if unmapped_only {
                    let Backing::Address(address) = r.backing else { continue };
                    if !r.host.placed.load(Relaxed) || crate::texture::host_wrote(at) {
                        continue;
                    }
                    let Some(size) = texture_layout(&r.desc)
                        .and_then(|layout| layout_footprint(&r.desc, &layout))
                        .and_then(|footprint| usize::try_from(footprint.size).ok())
                    else {
                        continue;
                    };
                    let Some(reading) = crate::watch::title_memory_reading_now() else { continue };
                    if !crate::texture::wholly_unmapped(address as usize, size, &reading) {
                        continue;
                    }
                    made.take()
                } else {
                    None
                };
                crate::texture::unstage(at as This);
                r.host.wanted.store(u32::MAX, Relaxed);
                r.host.used.store(0, Relaxed);
                pressure_gone.or_else(|| made.take())
            } else {
                None
            }
        };
        if let Some((host, _)) = gone {
            if crate::pagemap::on() {
                pagemap_host(r, false);
            }
            r.host.gone.store(true, Relaxed);
            KINDS[2].fetch_add(1, Relaxed);
            KINDS[3].fetch_add(host.bytes, Relaxed);
            went += 1;
            bytes += host.bytes;
            if first.is_none() {
                first = Some(at);
            }
            if unmapped_only {
                HOST_PRESSURE[0].fetch_add(1, Relaxed);
                HOST_PRESSURE[1].fetch_add(host.bytes, Relaxed);
            }
            crate::host::retire(host);
        }
    }
    if let Some(sparse) = sparse {
        compact_sparse(&all, &sparse);
    }
    drop(all);
    crate::host::sweeper::held(crate::host::sweeper::Held::TexturesLook, held);
    reclaim_dead_render_targets();
    if most != u64::MAX {
        SWEEP_LIMITED[0].fetch_add(1, Relaxed);
        SWEEP_LIMITED[1].fetch_add(most, Relaxed);
        SWEEP_LIMITED[2].fetch_add(bytes, Relaxed);
        SWEEP_LIMITED[3].fetch_add(by_age.len() as u64, Relaxed);
    }
    SWEPT_US[0].fetch_add(1, Relaxed);
    SWEPT_US[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    SWEPT_US[2].fetch_max(began.elapsed().as_micros() as u64, Relaxed);
    let slot_idle_ms = if flush != 0 { flush_idle_ms(flush).1 } else { card_rule.0 };
    crate::host::sweeper::slice("the slot eviction");
    let (slot_went, slot_bytes) = slot_evict(memory, slot_idle_ms, IDLE_FRAMES, flush);
    if flush == FLUSH_HARD {
        let (staged, staged_bytes) = crate::texture::let_go_staging(flush_idle_ms(flush).0);
        crate::host::drop_spare_chunks();
        let emptied = empty_working_set();
        tracing::info!(
            "hard flush (F7): also {staged} texture staging buffers ({} MB) let go and spare scratch chunks trimmed; \
             working set given back: {emptied}",
            staged_bytes >> 20
        );
    }
    if flush != 0 {
        let [budget, used] = memory.map_or([0, 0], |[budget, used, ..]| [budget, used]);
        tracing::info!(
            "texture flush ({}): {} host copies let go, {} MB: {went} held by their texture alone ({} MB), {slot_went} shown by \
             slots ({} MB); the card used {} MB of a budget of {} MB before it",
            if flush == FLUSH_HARD { "F7" } else { "F8" },
            went + slot_went,
            (bytes + slot_bytes) >> 20,
            bytes >> 20,
            slot_bytes >> 20,
            used >> 20,
            budget >> 20
        );
    }
    if went > 0 {
        crate::host::trail(|| {
            format!(
                "sweep: {went} host copies of textures the title fills let go ({} KiB), each held by its title texture alone (no list, no slot); the first: title texture {:#x}",
                bytes >> 10,
                first.unwrap_or(0)
            )
        });
    }
}

fn idle_sweep_policy(host_idle: Option<u64>, card_rule: (u64, u64)) -> (u64, u64, bool) {
    let (card_idle, card_most) = card_rule;
    let card_pressured = card_most != u64::MAX || card_idle < 60_000;
    if card_pressured {
        (card_idle, card_most, false)
    } else if let Some(ms) = host_idle {
        (ms, u64::MAX, true)
    } else {
        (card_idle, card_most, false)
    }
}

#[cfg(windows)]
pub(crate) static SLOT_EVICT: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

#[cfg(windows)]
pub(crate) static SLOT_STATE: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(windows)]
const FAST_BACK_MS: u64 = 2_000;
#[cfg(windows)]
const PROTECT_MS: u64 = 60_000;

#[cfg(windows)]
pub(crate) fn slot_evict_line() {
    use std::sync::atomic::Ordering::Relaxed;
    if slot_evict_settings().is_none() {
        return;
    }
    static LAST: std::sync::Mutex<[u64; 8]> = std::sync::Mutex::new([0; 8]);
    let counts = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        eviction_delta(&mut last, SLOT_EVICT.each_ref().map(|c| c.load(Relaxed)))
    };
    let state = SLOT_STATE.each_ref().map(|c| c.load(Relaxed));
    if let Some(text) = slot_evict_text(counts, state) {
        tracing::info!("{text}");
    }
}

#[cfg(windows)]
fn eviction_delta(last: &mut [u64; 8], totals: [u64; 8]) -> [u64; 8] {
    let before = std::mem::replace(last, totals);
    std::array::from_fn(|i| totals[i].wrapping_sub(before[i]))
}

#[cfg(windows)]
fn slot_evict_text(counts: [u64; 8], state: [u64; 4]) -> Option<String> {
    let [gone, bytes, waiting, back, soon, away, given_up, _] = counts;
    if gone + waiting + back + given_up == 0 {
        return None;
    }
    let [on, kept, blocked, idle] = state;
    let away = if back == 0 { 0.0 } else { away as f64 / 10.0 / back as f64 };
    Some(format!(
        "slot eviction since the last line (LEILA_SLOT_EVICT=1): {gone} host copies of textures let go though slots showed them ({:.1} MB), {waiting} slots put back to waiting; {back} let go before and made again, {soon} of them within {} s (let go too soon), away {away:.1} s on average; {given_up} given up as a draw used the texture meanwhile. Evicting: {}; of the last {idle} idle-looking textures, {kept} kept as a draw's table showed them, {blocked} not to be taken (a slot shaders pick by index shows them)",
        bytes as f64 / 1e6,
        FAST_BACK_MS / 1000,
        if on != 0 { "yes" } else { "no" },
    ))
}

#[cfg(windows)]
fn slot_evict_settings() -> Option<(u64, u64, u64)> {
    static S: std::sync::OnceLock<Option<(u64, u64, u64)>> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<u64>().ok());
        (std::env::var("LEILA_SLOT_EVICT").is_ok_and(|v| v == "1")).then(|| {
            let high = num("LEILA_SLOT_EVICT_PERCENT").unwrap_or(85).clamp(50, 97);
            let low = num("LEILA_SLOT_EVICT_LOW_PERCENT").unwrap_or(high.saturating_sub(10)).clamp(40, high - 1);
            (high, low, num("LEILA_SLOT_EVICT_MB").unwrap_or(256).clamp(16, 2048) << 20)
        })
    })
}

#[cfg(windows)]
pub(crate) fn slot_evict_on() -> bool {
    slot_evict_settings().is_some()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn slot_plan(evicting: bool, used: u64, high: u64, low: u64, cap: u64) -> (bool, u64) {
    if !evicting && used <= high {
        return (false, 0);
    }
    match used.saturating_sub(low) {
        0 => (false, 0),
        need => (true, need.min(cap)),
    }
}

#[cfg(any(windows, test))]
fn slot_plan_for_queue(
    evicting: bool,
    budget: u64,
    counted: u64,
    (high, low, cap): (u64, u64, u64),
    line: u64,
    align: bool,
) -> (bool, u64) {
    let percent = budget / 100;
    let (high, low) = if align && line > 0 {
        let high = (percent * high).min(line - 1);
        let low = (percent * low).min(high.saturating_sub(percent * 6));
        (high, low)
    } else {
        let line_pct = (line * 100 / budget.max(1)).clamp(50, 97);
        let high = high.min(line_pct);
        let low = low.min(high.saturating_sub(6).max(40));
        (percent * high, percent * low)
    };
    slot_plan(evicting, counted, high, low, cap)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn frame_at(ring: &std::collections::VecDeque<(u64, u64)>, at_ms: u64) -> Option<u64> {
    ring.iter().rev().find(|&&(_, ms)| ms <= at_ms).map(|&(frame, _)| frame)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn oldest_covering(mut copies: Vec<(usize, u64, u64)>, need: u64) -> Vec<usize> {
    copies.sort_by_key(|&(_, used, _)| used);
    let mut sum = 0u64;
    let mut out: Vec<usize> = copies
        .into_iter()
        .take_while(|&(_, _, bytes)| {
            let more = sum < need;
            sum += bytes;
            more
        })
        .map(|(at, ..)| at)
        .collect();
    out.sort_unstable();
    out
}

fn slot_evict_backoff_ms(evicted: u64, over_budget: bool) -> u64 {
    if evicted == 0 {
        15_000
    } else if over_budget {
        2_000
    } else {
        5_000
    }
}

#[cfg(windows)]
const SUPERSEDED_IDLE_MS: u64 = 10_000;
#[cfg(windows)]
const UNMAPPED_IDLE_MS: u64 = 30_000;
#[cfg(windows)]
const RT_IDLE_FRAMES: u64 = 60;

#[cfg(windows)]
fn dead_rt_reclaimable(
    is_unmapped: bool,
    is_superseded: bool,
    idle_unmapped: bool,
    idle_superseded: bool,
) -> bool {
    (is_superseded && idle_superseded) || (is_unmapped && idle_unmapped)
}

#[cfg(windows)]
fn record_frame_ring(frame: u64, now_ms: u64, idle_ms: u64) -> Option<u64> {
    static RING: std::sync::Mutex<std::collections::VecDeque<(u64, u64)>> =
        std::sync::Mutex::new(std::collections::VecDeque::new());
    let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    if ring.back().is_none_or(|&(_, ms)| now_ms >= ms + 1000) {
        ring.push_back((frame, now_ms));
    }
    while ring.len() > 120 {
        ring.pop_front();
    }
    frame_at(&ring, now_ms.saturating_sub(idle_ms))
}

#[cfg(windows)]
const COMPACT_SPARSE_PER_MILLE: u64 = 350;
#[cfg(windows)]
const COMPACT_IDLE_MS: u64 = 3000;
#[cfg(windows)]
const COMPACT_MOST: u64 = 384 << 20;
#[cfg(windows)]
const COMPACT_MOST_US: u128 = 3000;
#[cfg(windows)]
const COMPACT_HOLES: u64 = 512 << 20;

#[cfg(windows)]
fn compact_commit_floor() -> u64 {
    static FLOOR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FLOOR.get_or_init(|| {
        std::env::var("LEILA_COMPACT_COMMIT_FLOOR_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(4096)
            << 20
    })
}

#[cfg(windows)]
static COMPACTED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(windows)]
fn compact_on() -> bool {
    crate::toggled!("LEILA_COMPACT_SPARSE")
}

#[cfg(windows)]
const COMPACT_SPARSE_PER_MILLE_CARD: u64 = 500;
#[cfg(windows)]
const COMPACT_EVERY_MS: u64 = 5000;

#[cfg(windows)]
fn compact_plan(memory: Option<[u64; 4]>) -> Option<std::collections::HashSet<(usize, usize)>> {
    use std::sync::atomic::Ordering::Relaxed;
    if !compact_on() || !crate::pool::on() {
        return None;
    }
    let card_holes = crate::pool::texture_room() >= COMPACT_HOLES;
    let park_holes = crate::pool::park_on() && crate::pool::parked_room() >= COMPACT_HOLES;
    if !card_holes && !park_holes {
        return None;
    }
    let floor = compact_commit_floor();
    let short_of_commit =
        floor != 0 && crate::residency::memory_status().is_some_and(|status| status.ullAvailPageFile < floor);
    let card_over = memory.is_some_and(|[budget, used, ..]| used > budget);
    let park_tight = crate::pool::park_on()
        && (!crate::pool::park_shared_room() || crate::residency::pressured() || crate::residency::host_room_low());
    let park_waste = park_holes && crate::switch::on("LEILA_PARK_COMPACT_WASTE") && {
        let [blocks, free, ..] = crate::pool::park_blocks();
        park_wasteful(blocks * crate::pool::PARK_BLOCK, free)
    };
    let do_card = card_holes && (short_of_commit || card_over);
    let do_park = park_holes && (short_of_commit || park_tight || park_waste);
    if !do_card && !do_park {
        return None;
    }
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + COMPACT_EVERY_MS {
        return None;
    }
    LAST.store(now, Relaxed);
    let mut sparse = std::collections::HashSet::new();
    if do_card {
        let per_mille = if card_over { COMPACT_SPARSE_PER_MILLE_CARD } else { COMPACT_SPARSE_PER_MILLE };
        sparse.extend(crate::pool::sparse_texture_blocks(per_mille));
    }
    if do_park {
        let per_mille = if !crate::pool::park_shared_room() {
            COMPACT_SPARSE_PER_MILLE_CARD
        } else {
            COMPACT_SPARSE_PER_MILLE
        };
        sparse.extend(crate::pool::sparse_parked_blocks(per_mille));
    }
    (!sparse.is_empty()).then_some(sparse)
}

#[cfg(windows)]
fn park_wasteful(held: u64, free: u64) -> bool {
    free >= PARK_WASTE && free.saturating_mul(3) >= held
}

#[cfg(windows)]
const PARK_WASTE: u64 = 1 << 30;

#[cfg(windows)]
fn compact_sparse(all: &std::collections::BTreeSet<usize>, sparse: &std::collections::HashSet<(usize, usize)>) {
    use std::sync::atomic::Ordering::Relaxed;
    const IDLE_FRAMES: u64 = 4;
    let began = std::time::Instant::now();
    let (mut went, mut bytes, mut looked) = (0u64, 0u64, 0usize);
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let from = FROM.load(Relaxed);
    let mut stopped_at = None;
    for &at in all.range(from..).chain(all.range(..from)) {
        if bytes >= COMPACT_MOST || (looked & 255) == 255 && began.elapsed().as_micros() >= COMPACT_MOST_US {
            stopped_at = Some(at);
            break;
        }
        looked += 1;
        let r = unsafe { &*(at as *const Resource) };
        let used = r.host.used.load(Relaxed);
        if used == 0 || !fills(&r.desc) || !crate::host::long_ago(used, COMPACT_IDLE_MS, IDLE_FRAMES) || crate::texture::host_wrote(at) {
            continue;
        }
        let Ok(mut made) = r.host.made.try_lock() else { continue };
        let take = made.as_ref().is_some_and(|(host, _)| {
            crate::host::long_ago(r.host.used.load(Relaxed), COMPACT_IDLE_MS, IDLE_FRAMES)
                && std::sync::Arc::strong_count(host) == 1
                && crate::host::references(&host.texture) == 1
                && crate::pool::block_of(&host.texture).is_some_and(|b| sparse.contains(&b))
        });
        if !take {
            continue;
        }
        crate::texture::unstage(at as This);
        r.host.wanted.store(u32::MAX, Relaxed);
        r.host.used.store(0, Relaxed);
        let gone = made.take();
        drop(made);
        if let Some((host, _)) = gone {
            if crate::pagemap::on() {
                pagemap_host(r, false);
            }
            r.host.gone.store(true, Relaxed);
            KINDS[2].fetch_add(1, Relaxed);
            KINDS[3].fetch_add(host.bytes, Relaxed);
            went += 1;
            bytes += host.bytes;
            crate::host::retire(host);
        }
    }
    FROM.store(stopped_at.unwrap_or(0), Relaxed);
    if went == 0 {
        return;
    }
    let looks = COMPACTED[0].fetch_add(1, Relaxed) + 1;
    COMPACTED[1].fetch_add(went, Relaxed);
    COMPACTED[2].fetch_add(bytes, Relaxed);
    if looks.is_power_of_two() || looks.is_multiple_of(30) {
        tracing::info!(
            "texture compaction (LEILA_COMPACT_SPARSE; the PC short of commit or the card over its budget): {went} idle \
             textures ({} MB) let go from {} sparse blocks; since the start {} looks, {} textures, {} MB",
            bytes >> 20,
            sparse.len(),
            looks,
            COMPACTED[1].load(Relaxed),
            COMPACTED[2].load(Relaxed) >> 20,
        );
    }
}

#[cfg(windows)]
fn reclaim_dead_render_targets() {
    use std::sync::atomic::Ordering::Relaxed;
    static NEXT_DEAD_RT_SWEEP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now_ms = crate::host::now_ms();
    let next_rt = NEXT_DEAD_RT_SWEEP.load(Relaxed);
    let (every_ms, unmapped_ms, frames) = dead_rt_timing(dead_rt_fast());
    if now_ms < next_rt
        || NEXT_DEAD_RT_SWEEP
            .compare_exchange(next_rt, now_ms.saturating_add(every_ms), Relaxed, Relaxed)
            .is_err()
    {
        return;
    }
    reclaim_dead_render_targets_with(now_ms, SUPERSEDED_IDLE_MS, unmapped_ms, frames);
}

#[cfg(windows)]
fn dead_rt_fast() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_DEAD_RT_FAST").is_some_and(|v| v == "1");
        if on {
            tracing::info!("targets in unmapped title memory go after 2 s and 60 frames unused (LEILA_DEAD_RT_FAST=1)");
        }
        on
    })
}

#[cfg(windows)]
fn dead_rt_timing(fast: bool) -> (u64, u64, u64) {
    if fast { (1_000, 2_000, RT_IDLE_FRAMES) } else { (5_000, UNMAPPED_IDLE_MS, RT_IDLE_FRAMES) }
}

#[cfg(windows)]
fn reclaim_dead_render_targets_with(
    now_ms: u64,
    superseded_idle_ms: u64,
    unmapped_idle_ms: u64,
    idle_frames: u64,
) -> (u64, u64, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let newest = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut unmapped_rts = 0u64;
    let mut superseded_rts = 0u64;
    let mut slot_rts = 0u64;
    let mut dead_bytes = 0u64;
    let mut slot_candidates: Vec<(usize, usize, u64, bool)> = Vec::new();
    {
        let all = textures();
        for &at in all.iter() {
            let r = unsafe { &*(at as *const Resource) };
            let used = r.host.used.load(Relaxed);
            if used == 0 || fills(&r.desc) {
                continue;
            }
            let data = r.data() as u64;
            if data == 0 {
                continue;
            }
            if !crate::host::long_ago(used, superseded_idle_ms.min(unmapped_idle_ms), idle_frames) {
                continue;
            }
            let idle_superseded = crate::host::long_ago(used, superseded_idle_ms, idle_frames);
            let is_superseded = superseded(&newest, at, data);
            let idle_unmapped = crate::host::long_ago(used, unmapped_idle_ms, idle_frames);
            let is_unmapped = idle_unmapped && !crate::texture::committed(r.data().cast_const(), 1);
            if !dead_rt_reclaimable(is_unmapped, is_superseded, idle_unmapped, idle_superseded) {
                continue;
            }
            let min_idle_ms = if is_superseded { superseded_idle_ms } else { unmapped_idle_ms };
            let (gone, slot_raw) = {
                let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
                let mut pinned_raw = None;
                let idle = made.as_ref().is_some_and(|(host, twin)| {
                    let basic = crate::host::long_ago(r.host.used.load(Relaxed), min_idle_ms, idle_frames)
                        && std::sync::Arc::strong_count(host) == 1
                        && twin.as_ref().is_none_or(|t| {
                            std::sync::Arc::strong_count(&t.colour) == 1
                                && crate::host::references(&t.colour.texture) == 1
                        });
                    if !basic {
                        return false;
                    }
                    if crate::host::references(&host.texture) == 1 {
                        true
                    } else {
                        pinned_raw = Some(windows::core::Interface::as_raw(&host.texture) as usize);
                        false
                    }
                });
                if idle {
                    let copy = if is_superseded { made.take() } else { r.take_unmapped_host(&mut made) };
                    if copy.is_some() {
                        if crate::pagemap::on() {
                            pagemap_host(r, false);
                        }
                        r.host.used.store(0, Relaxed);
                        r.host.twin_tried.store(false, Relaxed);
                    }
                    (copy, None)
                } else {
                    (None, pinned_raw)
                }
            };
            if let Some((host, twin)) = gone {
                if is_superseded {
                    superseded_rts += 1;
                } else {
                    unmapped_rts += 1;
                }
                dead_bytes += host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes);
                crate::host::retire(host);
                if let Some(twin) = twin {
                    crate::host::retire(twin);
                }
            } else if let Some(raw) = slot_raw {
                slot_candidates.push((at, raw, min_idle_ms, is_superseded));
            }
        }
    }
    if !slot_candidates.is_empty() {
        let frame = crate::frame::current();
        if let Some(cutoff) = record_frame_ring(frame, now_ms, superseded_idle_ms) {
            let mut raws = std::collections::HashMap::with_capacity(slot_candidates.len());
            for &(at, raw, ..) in &slot_candidates {
                raws.insert(raw, at);
            }
            let slots = crate::descriptor::evictable_dead_rt_slots(&raws, frame, cutoff);
            for (at, raw, min_idle_ms, is_superseded) in slot_candidates {
                let Some(evict) = slots.get(&at) else {
                    continue;
                };
                let (reset, busy) = crate::descriptor::evict_dead_rt_slots(at, raw, evict);
                if busy {
                    if reset > 0 {
                        crate::descriptor::texture_made(at);
                    }
                    continue;
                }
                let (gone, alive) = {
                    let all = textures();
                    if !all.contains(&at) {
                        (None, false)
                    } else {
                        let r = unsafe { &*(at as *const Resource) };
                        let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
                        let idle = made.as_ref().is_some_and(|(host, twin)| {
                            windows::core::Interface::as_raw(&host.texture) as usize == raw
                                && crate::host::long_ago(r.host.used.load(Relaxed), min_idle_ms, idle_frames)
                                && std::sync::Arc::strong_count(host) == 1
                                && crate::host::references(&host.texture) == 1
                                && twin.as_ref().is_none_or(|t| {
                                    std::sync::Arc::strong_count(&t.colour) == 1
                                        && crate::host::references(&t.colour.texture) == 1
                                })
                        });
                        if idle {
                            r.host.used.store(0, Relaxed);
                            r.host.twin_tried.store(false, Relaxed);
                            if crate::pagemap::on() {
                                pagemap_host(r, false);
                            }
                            (made.take(), true)
                        } else {
                            (None, true)
                        }
                    }
                };
                match gone {
                    Some((host, twin)) => {
                        if is_superseded {
                            superseded_rts += 1;
                        } else {
                            unmapped_rts += 1;
                        }
                        slot_rts += 1;
                        dead_bytes += host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes);
                        crate::host::retire(host);
                        if let Some(twin) = twin {
                            crate::host::retire(twin);
                        }
                    }
                    None if alive && reset > 0 => {
                        crate::descriptor::texture_made(at);
                    }
                    None => {}
                }
            }
        }
    }
    if unmapped_rts + superseded_rts > 0 {
        tracing::info!(
            unmapped_rts,
            superseded_rts,
            slot_rts,
            freed_mb = dead_bytes >> 20,
            "reclaimed dead idle render targets"
        );
    }
    (unmapped_rts, superseded_rts, slot_rts, dead_bytes)
}

#[cfg(windows)]
fn slot_evict(video: Option<[u64; 4]>, idle_ms: u64, frames: u64, flush: u8) -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let forced = flush != 0;
    static NEXT_SLOT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now_ms = crate::host::now_ms();
    let frame = crate::frame::current();
    let over_budget = video.is_some_and(|[budget, used, ..]| used >= budget);
    let evict_idle_ms = if over_budget {
        3_000
    } else {
        idle_ms.clamp(4_000, 15_000)
    };
    let cutoff = record_frame_ring(frame, now_ms, evict_idle_ms);
    crate::descriptor::return_due(now_ms);
    let settings = slot_evict_settings().zip(video);
    if settings.is_none() && !forced {
        return (0, 0);
    }
    static EVICTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let need = match settings {
        _ if forced => u64::MAX,
        Some(((high, low, cap), [budget, used, ..])) => {
            let room_eff = texture_line(budget).saturating_sub(face_headroom_bytes());
            let count_kept = crate::toggled!("LEILA_SLOT_EVICT_KEPT");
            let counted = if count_kept {
                queue_use(video, used)
            } else {
                used.saturating_sub(crate::pool::texture_room())
            };
            let cap = if over_budget { cap.max(768 << 20) } else { cap };
            let align = count_kept
                && texture_budget_limit().is_none()
                && KINDS[1].load(Relaxed) + crate::tiles::given_total() >= texture_floor_bytes(Some(budget));
            let (on, need) =
                slot_plan_for_queue(EVICTING.load(Relaxed), budget, counted, (high, low, cap), room_eff, align);
            EVICTING.store(on, Relaxed);
            SLOT_STATE[0].store(u64::from(on), Relaxed);
            need
        }
        None => 0,
    };
    if need == 0 {
        return (0, 0);
    }
    let Some(cutoff) = cutoff else {
        return (0, 0);
    };
    if !forced && now_ms < NEXT_SLOT_MS.load(Relaxed) {
        return (0, 0);
    }
    let protect_ms = if over_budget { 10_000 } else { PROTECT_MS };
    let job = SlotJob { need, evict_idle_ms, frames, frame, cutoff, protect_ms, flush };
    let here = crate::host::sweeper::here();
    if !forced && slot_evict_aside() && !here {
        slot_look_aside(job);
        return (0, 0);
    }
    let most = if here { SLOT_LOOK_PART } else { usize::MAX };
    let mut look = SlotLook::default();
    let mut from = 0usize;
    loop {
        let all = textures();
        let held = std::time::Instant::now();
        let (part, next) = table_part(&all, from, most);
        for &at in &part {
            slot_look(at, &job, &mut look);
        }
        drop(all);
        crate::host::sweeper::held(crate::host::sweeper::Held::SlotLook, held);
        crate::host::sweeper::slice("the slot eviction's look at the textures");
        match next {
            Some(next) => from = next,
            None => break,
        }
    }
    let victims = slot_choose(look, &job);
    let (n, bytes) = slot_apply(victims, &job, false);
    if !forced {
        NEXT_SLOT_MS.store(now_ms.saturating_add(slot_evict_backoff_ms(n, over_budget)), Relaxed);
    }
    (n, bytes)
}

#[cfg(windows)]
const INDEXED_IDLE_MS: u64 = 20_000;

#[cfg(windows)]
fn indexed_idle(stamp: u64, job: &SlotJob) -> bool {
    stamp != 0 && crate::host::long_ago(stamp, INDEXED_IDLE_MS.max(job.evict_idle_ms), job.frames)
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct SlotJob {
    need: u64,
    evict_idle_ms: u64,
    frames: u64,
    frame: u64,
    cutoff: u64,
    protect_ms: u64,
    flush: u8,
}

#[cfg(windows)]
#[derive(Default)]
struct SlotLook {
    copies: Vec<(usize, u64, u64)>,
    raws: std::collections::HashMap<usize, usize>,
    stamps: std::collections::HashMap<usize, u64>,
}

#[cfg(windows)]
struct SlotVictim {
    at: usize,
    raw: usize,
    slots: Vec<crate::descriptor::EvictionSlot>,
}

#[cfg(windows)]
fn slot_look(at: usize, job: &SlotJob, look: &mut SlotLook) {
    use std::sync::atomic::Ordering::Relaxed;
    let r = unsafe { &*(at as *const Resource) };
    if !fills(&r.desc) || crate::texture::host_wrote(at) {
        return;
    }
    let back = r.host.slot_returned.load(Relaxed);
    if job.flush != FLUSH_HARD && back != 0 && !crate::host::long_ago(back, job.protect_ms, 0) {
        return;
    }
    let stamp = r.host.used.load(Relaxed);
    if stamp == 0 || !crate::host::long_ago(stamp, job.evict_idle_ms, job.frames) {
        return;
    }
    let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((host, _)) = made.as_ref()
        && std::sync::Arc::strong_count(host) == 1
    {
        look.copies.push((at, stamp & 0xffff_ffff, host.bytes));
        look.stamps.insert(at, stamp);
        look.raws.insert(windows::core::Interface::as_raw(&host.texture) as usize, at);
    }
}

#[cfg(windows)]
fn slot_choose(look: SlotLook, job: &SlotJob) -> Vec<SlotVictim> {
    use std::sync::atomic::Ordering::Relaxed;
    let SlotLook { mut copies, raws, stamps } = look;
    if copies.is_empty() {
        return Vec::new();
    }
    let held = std::time::Instant::now();
    let (mut slots, kept, blocked, cold) = crate::descriptor::evictable_slots(&raws, job.frame, job.cutoff, crate::descriptor::evict_indexed_on());
    crate::host::sweeper::held(crate::host::sweeper::Held::Heaps, held);
    crate::host::sweeper::slice("the slot eviction's evicting");
    SLOT_STATE[3].store(raws.len() as u64, Relaxed);
    SLOT_STATE[2].store(blocked, Relaxed);
    SLOT_STATE[1].store(kept, Relaxed);
    {
        let cold: std::collections::HashSet<usize> = cold.into_iter().collect();
        let bytes: u64 = copies.iter().filter(|c| cold.contains(&c.0)).map(|c| c.2).sum();
        crate::sampled::COLD[0].store(blocked, Relaxed);
        crate::sampled::COLD[1].store(cold.len() as u64, Relaxed);
        crate::sampled::COLD[2].store(bytes, Relaxed);
    }
    copies.retain(|&(at, ..)| {
        slots.get(&at).is_some_and(|found| {
            !found.iter().any(|slot| slot.indexed)
                || stamps.get(&at).is_some_and(|&stamp| indexed_idle(stamp, job))
        })
    });
    let raw_of: std::collections::HashMap<usize, usize> = raws.iter().map(|(&raw, &at)| (at, raw)).collect();
    oldest_covering(copies, job.need)
        .into_iter()
        .filter_map(|at| Some(SlotVictim { at, raw: *raw_of.get(&at)?, slots: slots.remove(&at)? }))
        .collect()
}

#[cfg(windows)]
fn slot_evict_aside() -> bool {
    crate::toggled!("LEILA_SLOT_EVICT_ASIDE")
}

#[cfg(windows)]
static SLOT_ASIDE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

#[cfg(windows)]
const SLOT_LOOK_PART: usize = 4096;

#[cfg(windows)]
static SLOT_LOOKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
static SLOT_READY: std::sync::Mutex<Option<(SlotJob, Vec<SlotVictim>)>> = std::sync::Mutex::new(None);

#[cfg(windows)]
static SLOT_HAS_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg_attr(not(windows), allow(dead_code))]
fn table_part(all: &std::collections::BTreeSet<usize>, from: usize, most: usize) -> (Vec<usize>, Option<usize>) {
    let part: Vec<usize> = all.range(from..).take(most).copied().collect();
    let next = match part.last() {
        Some(&last) if part.len() == most => last.checked_add(1),
        _ => None,
    };
    (part, next)
}

#[cfg(windows)]
fn slot_look_aside(job: SlotJob) {
    use std::sync::atomic::Ordering::{AcqRel, Relaxed, Release};
    if SLOT_LOOKING.swap(true, AcqRel) {
        return;
    }
    let look = move || {
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                SLOT_LOOKING.store(false, std::sync::atomic::Ordering::Release);
            }
        }
        let _done = Done;
        let began = std::time::Instant::now();
        let mut look = SlotLook::default();
        let mut from = 0usize;
        loop {
            let all = textures();
            let (part, next) = table_part(&all, from, SLOT_LOOK_PART);
            for &at in &part {
                slot_look(at, &job, &mut look);
            }
            drop(all);
            match next {
                Some(next) => from = next,
                None => break,
            }
        }
        let victims = slot_choose(look, &job);
        let us = began.elapsed().as_micros() as u64;
        SLOT_ASIDE[0].fetch_add(1, Relaxed);
        SLOT_ASIDE[1].fetch_add(us, Relaxed);
        SLOT_ASIDE[2].fetch_max(us, Relaxed);
        if !victims.is_empty() {
            *SLOT_READY.lock().unwrap_or_else(|e| e.into_inner()) = Some((job, victims));
            SLOT_HAS_READY.store(true, Release);
        }
        let n = SLOT_ASIDE[0].load(Relaxed);
        if n.is_power_of_two() || n.is_multiple_of(64) {
            let s = SLOT_ASIDE.each_ref().map(|c| c.load(Relaxed));
            tracing::info!(
                "slot eviction aside (LEILA_SLOT_EVICT_ASIDE), since the start: {} looks off the submitting thread, {:.1} ms each, \
                 the longest {:.1}; {} textures let go at the next sweep, {} kept at their second look, the longest carrying out {:.2} ms",
                s[0],
                s[1] as f64 / 1e3 / s[0].max(1) as f64,
                s[2] as f64 / 1e3,
                s[3],
                s[4],
                s[5] as f64 / 1e3
            );
        }
    };
    if std::thread::Builder::new().name("leila-slot-look".into()).spawn(look).is_err() {
        SLOT_LOOKING.store(false, Release);
    }
}

#[cfg(windows)]
pub(crate) fn slot_evict_ready() {
    use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
    if !SLOT_HAS_READY.load(Acquire) || !SLOT_HAS_READY.swap(false, AcqRel) {
        return;
    }
    let Some((job, victims)) = SLOT_READY.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let began = std::time::Instant::now();
    slot_apply(victims, &job, true);
    SLOT_ASIDE[5].fetch_max(began.elapsed().as_micros() as u64, Relaxed);
}

#[cfg(windows)]
fn slot_still_victim(victim: &SlotVictim, job: &SlotJob) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let same = {
        let all = textures();
        all.contains(&victim.at) && {
            let r = unsafe { &*(victim.at as *const Resource) };
            let stamp = r.host.used.load(Relaxed);
            stamp != 0
                && crate::host::long_ago(stamp, job.evict_idle_ms, job.frames)
                && (!victim.slots.iter().any(|slot| slot.indexed) || indexed_idle(stamp, job))
                && r.host.made.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(host, _)| {
                    std::sync::Arc::strong_count(host) == 1
                        && windows::core::Interface::as_raw(&host.texture) as usize == victim.raw
                })
        }
    };
    same && crate::descriptor::slots_still_evictable(victim.raw, &victim.slots, crate::frame::current(), job.cutoff)
}

#[cfg(windows)]
fn slot_apply(victims: Vec<SlotVictim>, job: &SlotJob, again: bool) -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let &SlotJob { evict_idle_ms, frames, .. } = job;
    let (mut n, mut bytes) = (0u64, 0u64);
    for victim in victims {
        if again && !slot_still_victim(&victim, job) {
            SLOT_ASIDE[4].fetch_add(1, Relaxed);
            continue;
        }
        let SlotVictim { at, raw, slots } = victim;
        let (reset, changed) = crate::descriptor::evict_slots(at, raw, &slots);
        SLOT_EVICT[2].fetch_add(reset, Relaxed);
        if changed {
            SLOT_EVICT[6].fetch_add(1, Relaxed);
            continue;
        }
        let outcome = {
            let all = textures();
            if !all.contains(&at) {
                None
            } else {
                let r = unsafe { &*(at as *const Resource) };
                let gone = {
                    let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
                    let idle = !changed && made.as_ref().is_some_and(|(host, _)| {
                        crate::host::long_ago(r.host.used.load(Relaxed), evict_idle_ms, frames)
                            && std::sync::Arc::strong_count(host) == 1
                            && windows::core::Interface::as_raw(&host.texture) as usize == raw
                    });
                    if idle {
                        crate::texture::unstage(at as This);
                        r.host.wanted.store(u32::MAX, Relaxed);
                        r.host.used.store(0, Relaxed);
                        r.host.slot_evicted.store(crate::host::moment().max(1), Relaxed);
                        made.take()
                    } else {
                        None
                    }
                };
                if gone.is_some() {
                    r.host.gone.store(true, Relaxed);
                    if crate::pagemap::on() {
                        pagemap_host(r, false);
                    }
                }
                Some(gone)
            }
        };
        match outcome {
            Some(Some((host, _))) => {
                KINDS[2].fetch_add(1, Relaxed);
                KINDS[3].fetch_add(host.bytes, Relaxed);
                SLOT_EVICT[0].fetch_add(1, Relaxed);
                SLOT_EVICT[1].fetch_add(host.bytes, Relaxed);
                n += 1;
                bytes += host.bytes;
                SLOT_ASIDE[3].fetch_add(u64::from(again), Relaxed);
                crate::host::retire(host);
            }
            Some(None) => {
                SLOT_EVICT[6].fetch_add(1, Relaxed);
                crate::descriptor::texture_made(at);
            }
            None => {}
        }
    }
    if n > 0 {
        crate::host::trail(|| format!("sweep: {n} host copies let go with their slots under pressure ({} KiB)", bytes >> 10));
    }
    (n, bytes)
}

#[cfg(windows)]
pub(crate) static SWEPT_US: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
#[cfg(windows)]
static HOST_PRESSURE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn host_pressure_reclaimed() -> [u64; 2] {
    [
        HOST_PRESSURE[0].load(std::sync::atomic::Ordering::Relaxed),
        HOST_PRESSURE[1].load(std::sync::atomic::Ordering::Relaxed),
    ]
}

#[cfg(windows)]
pub(crate) static STREAMED_OUT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(windows)]
const STREAMED_OUT_IDLE_MS: u64 = 6_000;

#[cfg(windows)]
fn sweep_unmapped_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SWEEP_UNMAPPED").is_none_or(|v| v != "0"))
}

#[cfg(any(windows, test))]
fn streamed_out_candidate(placed: bool, fills: bool, used: u64, idle: bool, host_wrote: bool) -> bool {
    placed && fills && used != 0 && idle && !host_wrote
}

#[cfg(windows)]
pub(crate) static SWEEP_LIMITED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn unmapped_holders() -> [u64; 16] {
    use std::sync::atomic::Ordering::Relaxed;
    const EVERY: u64 = 4;
    let mut c = [0u64; 16];
    let mut seen = 0u64;
    let all = textures();
    for &at in all.iter() {
        let r = unsafe { &*(at as *const Resource) };
        if !r.host.placed.load(Relaxed) {
            continue;
        }
        let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        let Some((host, _)) = made.as_ref() else {
            continue;
        };
        if !host.filled {
            continue;
        }
        seen += 1;
        if !seen.is_multiple_of(EVERY) || crate::texture::committed(r.data().cast_const(), 1) {
            continue;
        }
        let bytes = host.bytes * EVERY;
        let mut add = |i: usize| {
            c[2 * i] += EVERY;
            c[2 * i + 1] += bytes;
        };
        add(0);
        let used = r.host.used.load(Relaxed);
        let which = if std::sync::Arc::strong_count(host) > 1 {
            1
        } else if crate::host::references(&host.texture) > 1 {
            2
        } else if used == 0 {
            3
        } else if !crate::host::long_ago(used, 5_000, 4) {
            4
        } else if !crate::host::long_ago(used, 30_000, 4) {
            5
        } else if crate::texture::host_wrote(at) {
            6
        } else {
            7
        };
        add(which);
    }
    c
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn targets_census(chunk: Option<usize>) -> [u64; 16] {
    use std::sync::atomic::Ordering::Relaxed;
    let mut c = [0u64; 16];
    let newest = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    walk_textures(chunk, |at, r| {
        let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        let Some((host, twin)) = made.as_ref() else {
            return;
        };
        let copied_into = host.filled && crate::texture::host_wrote(at);
        if host.filled && !copied_into {
            return;
        }
        let bytes = host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes);
        let mut add = |i: usize| {
            c[i] += 1;
            c[i + 1] += bytes;
        };
        if copied_into {
            add(8);
            return;
        }
        add(0);
        let placed = r.host.placed.load(Relaxed);
        let unmapped = placed && !crate::texture::committed(r.data().cast_const(), 1);
        let idle = crate::host::long_ago(r.host.used.load(Relaxed), 30_000, 60)
            && std::sync::Arc::strong_count(host) == 1
            && crate::host::references(&host.texture) == 1;
        if unmapped {
            add(2);
        }
        if idle {
            add(4);
        }
        if unmapped && idle {
            add(6);
        }
        if placed {
            add(10);
        }
        if superseded(&newest, at, r.data() as u64) {
            add(12);
        }
        if !crate::texture::committed(r.data().cast_const(), 1) {
            add(14);
        }
    });
    c
}

#[cfg(windows)]
fn superseded(newest: &std::collections::BTreeMap<u64, usize>, at: usize, address: u64) -> bool {
    newest.get(&address).is_some_and(|&n| n != at)
}

fn union_bytes(mut ranges: Vec<(u64, u64)>) -> u64 {
    ranges.sort_unstable();
    let (mut sum, mut end) = (0u64, 0u64);
    for (start, len) in ranges {
        let stop = start.saturating_add(len);
        if stop <= end {
            continue;
        }
        sum += stop - start.max(end);
        end = stop;
    }
    sum
}

#[cfg(any(windows, test))]
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
struct TargetTally {
    all: [u64; 2],
    superseded: [u64; 2],
    unmapped: [u64; 2],
    unused: [u64; 2],
    named: [u64; 2],
    placed: [u64; 2],
}

#[cfg(any(windows, test))]
fn tally_line(frame: u64, tallies: &[(&str, TargetTally)], placed_title: u64, placed_union: u64, shared_addresses: [u64; 2]) -> Vec<String> {
    let mb = |b: u64| (b + (1 << 19)) >> 20;
    let mut first = format!(
        "card ledger targets, frame {frame}, title textures the host renders to or writes with a host copy, MB (count): \
         all / superseded / first page unmapped / unused 600+ frames / held by a list or slot:"
    );
    for (name, t) in tallies {
        first.push_str(&format!(
            " {name} {} ({}) / {} ({}) / {} ({}) / {} ({}) / {} ({});",
            mb(t.all[1]),
            t.all[0],
            mb(t.superseded[1]),
            t.superseded[0],
            mb(t.unmapped[1]),
            t.unmapped[0],
            mb(t.unused[1]),
            t.unused[0],
            mb(t.named[1]),
            t.named[0]
        ));
    }
    first.pop();
    first.truncate(399);
    let placed: [u64; 2] = tallies.iter().fold([0, 0], |a, (_, t)| [a[0] + t.placed[0], a[1] + t.placed[1]]);
    let second = format!(
        "card ledger targets in title memory: {} host copies, {} MB on the card; their title footprints {} MB lie in {} MB \
         of title memory (what the console holds for them); {} addresses with more than one live target, {} MB of copies \
         past the largest there",
        placed[0],
        mb(placed[1]),
        mb(placed_title),
        mb(placed_union),
        shared_addresses[0],
        mb(shared_addresses[1])
    );
    vec![first, second]
}

#[cfg(all(test, windows))]
mod park_waste_tests {
    use super::park_wasteful;
    const MB: u64 = 1 << 20;

    #[test]
    fn parked_blocks_mostly_holes_are_compacted() {
        assert!(park_wasteful(8768 * MB, 6672 * MB));
        assert!(park_wasteful(3776 * MB, 1327 * MB));
        assert!(park_wasteful(1472 * MB, 1086 * MB));
        assert!(!park_wasteful(1472 * MB, 938 * MB));
        assert!(!park_wasteful(9000 * MB, 2900 * MB));
    }
}

#[cfg(test)]
mod card_ledger_target_tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn the_union_counts_overlapping_title_memory_once() {
        assert_eq!(union_bytes(Vec::new()), 0);
        let ranges = vec![(100 * MIB, 16 * MIB), (100 * MIB, 8 * MIB), (104 * MIB, 4 * MIB), (200 * MIB, 2 * MIB)];
        assert_eq!(union_bytes(ranges), 18 * MIB);
        assert_eq!(union_bytes(vec![(10 * MIB, 10 * MIB), (0, 15 * MIB)]), 20 * MIB);
        assert_eq!(union_bytes(vec![(0, MIB), (MIB, MIB)]), 2 * MIB);
    }

    #[test]
    fn the_target_lines_stay_under_400_characters_at_their_widest() {
        let wide = TargetTally {
            all: [99_999, 99_999 * 1024 * MIB],
            superseded: [99_999, 99_999 * 1024 * MIB],
            unmapped: [99_999, 99_999 * 1024 * MIB],
            unused: [99_999, 99_999 * 1024 * MIB],
            named: [99_999, 99_999 * 1024 * MIB],
            placed: [99_999, 99_999 * 1024 * MIB],
        };
        let tallies = [("render-target", wide), ("depth", wide), ("uav", wide)];
        let out = tally_line(u64::from(u32::MAX), &tallies, u64::MAX / 4, u64::MAX / 4, [99_999, u64::MAX / 4]);
        assert_eq!(out.len(), 2);
        for line in &out {
            assert!(line.len() < 400, "{} characters: {line}", line.len());
        }
        let small = TargetTally { all: [3, 30 * MIB], superseded: [1, 10 * MIB], placed: [2, 20 * MIB], ..Default::default() };
        let out = tally_line(600, &[("render-target", small)], 24 * MIB, 16 * MIB, [1, 8 * MIB]);
        assert!(out[0].ends_with("render-target 30 (3) / 10 (1) / 0 (0) / 0 (0) / 0 (0)"), "{}", out[0]);
        assert!(out[1].contains("2 host copies, 20 MB on the card; their title footprints 24 MB lie in 16 MB"), "{}", out[1]);
        assert!(out[1].contains("1 addresses with more than one live target, 8 MB"), "{}", out[1]);
    }

    #[cfg(windows)]
    #[test]
    fn the_fast_look_at_dead_targets_shortens_only_the_unmapped_wait() {
        assert_eq!(dead_rt_timing(false), (5_000, UNMAPPED_IDLE_MS, RT_IDLE_FRAMES));
        let (every, unmapped, frames) = dead_rt_timing(true);
        assert!(every < 5_000 && unmapped < UNMAPPED_IDLE_MS);
        assert_eq!(frames, RT_IDLE_FRAMES);
    }
}

#[cfg(windows)]
pub(crate) fn card_ledger_targets(frame: u64) -> Vec<String> {
    use std::sync::atomic::Ordering::Relaxed;
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    let newest = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut tallies = [("render-target", TargetTally::default()), ("depth", TargetTally::default()), ("uav", TargetTally::default())];
    let mut ranges = Vec::new();
    let mut at_address: std::collections::HashMap<u64, Vec<u64>> = std::collections::HashMap::new();
    {
        let all = textures();
        for &at in all.iter() {
            let r = unsafe { &*(at as *const Resource) };
            if fills(&r.desc) {
                continue;
            }
            let Ok(made) = r.host.made.try_lock() else { continue };
            let Some((host, twin)) = made.as_ref() else { continue };
            let bytes = host.bytes
                + twin.as_ref().map_or(0, |t| t.colour.bytes + t.plane.as_ref().map_or(0, |p| p.bytes));
            let class = if r.desc.flags & DEPTH != 0 {
                1
            } else if r.desc.flags & TARGET != 0 {
                0
            } else {
                2
            };
            let t = &mut tallies[class].1;
            let add = |field: &mut [u64; 2]| {
                field[0] += 1;
                field[1] += bytes;
            };
            add(&mut t.all);
            let data = r.data() as u64;
            if superseded(&newest, at, data) {
                add(&mut t.superseded);
            }
            let placed = matches!(r.backing, Backing::Address(_));
            if placed && !crate::texture::committed(r.data().cast_const(), 1) {
                add(&mut t.unmapped);
            }
            let used = r.host.used.load(Relaxed);
            if frame.saturating_sub(used >> 32) >= 600 {
                add(&mut t.unused);
            }
            if std::sync::Arc::strong_count(host) > 1 || crate::host::references(&host.texture) > 1 {
                add(&mut t.named);
            }
            if placed {
                add(&mut t.placed);
                let len = footprint(&r.desc).map_or(0, |f| f.size);
                ranges.push((data, len));
                at_address.entry(data).or_default().push(bytes);
            }
        }
    }
    let shared = at_address.values().filter(|v| v.len() > 1).fold([0u64, 0u64], |a, v| {
        let mut v = v.clone();
        v.sort_unstable_by(|a, b| b.cmp(a));
        [a[0] + 1, a[1] + v[1..].iter().sum::<u64>()]
    });
    let title: u64 = ranges.iter().map(|r| r.1).sum();
    tally_line(frame, &tallies, title, union_bytes(ranges), shared)
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn census(chunk: Option<usize>) -> [u64; 10] {
    const EVERY: u64 = 16;
    let mut count = [0u64; 10];
    let mut placed_filled = 0u64;
    walk_textures(chunk, |_, r| {
        let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        match made.as_ref() {
            Some((host, twin)) => {
                let kind = if host.filled { 4 } else { 0 };
                count[kind] += 1;
                count[kind + 1] += host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes);
                count[7] += twin.as_ref().map_or(0, |t| t.colour.bytes);
                let placed = r.host.placed.load(std::sync::atomic::Ordering::Relaxed);
                if placed {
                    count[6] += 1;
                }
                if placed && host.filled {
                    placed_filled += 1;
                    if placed_filled.is_multiple_of(EVERY) && !crate::texture::committed(r.data().cast_const(), 1) {
                        count[8] += host.bytes * EVERY;
                        if crate::host::references(&host.texture) > 1 {
                            count[9] += host.bytes * EVERY;
                        }
                    }
                }
            }
            None => {
                count[2] += 1;
                count[3] += footprint(&r.desc).map_or(0, |f| f.size);
            }
        }
    });
    count
}

#[cfg(all(windows, feature = "diagnostics"))]
fn walk_textures(chunk: Option<usize>, mut each: impl FnMut(usize, &Resource)) {
    use std::ops::Bound::{Excluded, Unbounded};
    let Some(chunk) = chunk.map(|c| c.max(1)) else {
        let all = textures();
        for &at in all.iter() {
            each(at, unsafe { &*(at as *const Resource) });
        }
        return;
    };
    let mut after: Option<usize> = None;
    loop {
        let all = textures();
        let range = match after {
            None => all.range::<usize, _>(..),
            Some(a) => all.range((Excluded(a), Unbounded)),
        };
        let mut n = 0;
        for &at in range.take(chunk) {
            each(at, unsafe { &*(at as *const Resource) });
            after = Some(at);
            n += 1;
        }
        drop(all);
        if n < chunk {
            break;
        }
        std::thread::yield_now();
    }
}

#[cfg(windows)]
pub(crate) static HOST_TEXTURES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(windows)]
pub(crate) fn breakdown() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    format!(
        "host textures {} ({} MB), aliased targets {} MB, free texture blocks {} MB",
        HOST_TEXTURES[0].load(Relaxed),
        HOST_TEXTURES[1].load(Relaxed) >> 20,
        crate::alias_rt::allocated_bytes() >> 20,
        crate::pool::texture_room() >> 20
    )
}

#[cfg(windows)]
fn host_bytes(texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> u64 {
    let Some(host) = crate::host::host() else {
        return 0;
    };
    unsafe {
        let desc = texture.GetDesc();
        host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes
    }
}

#[cfg(windows)]
impl HostTexture {
    pub(crate) fn flags(&self) -> u32 {
        self.flags
    }

    fn new(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, state: u32) -> HostTexture {
        use std::sync::atomic::Ordering::Relaxed;
        let bytes = host_bytes(&texture);
        let flags = unsafe { texture.GetDesc() }.Flags.0 as u32;
        HOST_TEXTURES[0].fetch_add(1, Relaxed);
        HOST_TEXTURES[1].fetch_add(bytes, Relaxed);
        HostTexture {
            texture,
            state: std::sync::atomic::AtomicU32::new(state),
            bytes,
            filled: false,
            tiled: None,
            base: 0,
            serial: SERIAL.fetch_add(1, Relaxed) + 1,
            grown: Default::default(),
            holds: Default::default(),
            ahead: crate::texture::ahead::fresh(),
            flags,
            aliased_rt: None,
            _overflow_tiles: None,
            cut_saved: 0,
        }
    }

    fn new_aliased_rt(
        texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
        state: u32,
        footprint: crate::alias_rt::AliasFootprint,
        overflow: crate::alias_rt::OverflowLease,
    ) -> HostTexture {
        HOST_TEXTURES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let desc = unsafe { texture.GetDesc() };
        let flags = desc.Flags.0 as u32;
        let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        crate::alias_rt::made(serial, &footprint, || {
            format!(
                "aliased texture {}x{}x{} levels {} format {} flags {:#x}",
                desc.Width, desc.Height, desc.DepthOrArraySize, desc.MipLevels, desc.Format.0, flags
            )
        });
        HostTexture {
            texture,
            state: std::sync::atomic::AtomicU32::new(state),
            bytes: 0,
            filled: false,
            tiled: None,
            base: 0,
            serial,
            grown: Default::default(),
            holds: Default::default(),
            ahead: crate::texture::ahead::fresh(),
            flags,
            aliased_rt: Some(footprint),
            _overflow_tiles: Some(overflow),
            cut_saved: 0,
        }
    }

    fn new_tiled(
        texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
        state: u32,
        tiled: crate::tiles::Tiled,
    ) -> HostTexture {
        HOST_TEXTURES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let flags = unsafe { texture.GetDesc() }.Flags.0 as u32;
        HostTexture {
            texture,
            state: std::sync::atomic::AtomicU32::new(state),
            bytes: 0,
            filled: false,
            tiled: Some(tiled),
            base: 0,
            serial: SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            grown: Default::default(),
            holds: Default::default(),
            ahead: crate::texture::ahead::fresh(),
            flags,
            aliased_rt: None,
            _overflow_tiles: None,
            cut_saved: 0,
        }
    }
}

#[cfg(windows)]
impl Drop for HostTexture {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        HOST_TEXTURES[0].fetch_sub(1, Relaxed);
        HOST_TEXTURES[1].fetch_sub(self.bytes, Relaxed);
        if let Some(fp) = &self.aliased_rt {
            crate::alias_rt::dropped(self.serial, fp);
        }
        if self.filled {
            KINDS[0].fetch_sub(1, Relaxed);
            KINDS[1].fetch_sub(self.bytes, Relaxed);
        }
        if self.cut_saved > 0 {
            quality::gone(self.cut_saved);
        }
    }
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn placed_textures() -> u64 {
    PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner()).len() as u64
}

#[cfg(windows)]
pub(crate) fn host_transition(this: This, wanted: u32) -> Option<(*mut c_void, u32)> {
    use windows::core::Interface;
    let (host, _) = hosted(this, true)?;
    let before = host
        .state
        .swap(wanted, std::sync::atomic::Ordering::Relaxed);
    (before != wanted).then(|| (host.texture.as_raw(), before))
}

#[cfg(windows)]
pub(crate) fn host_resource<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    host_resource_for_upload(this).ok().flatten()
}

#[cfg(windows)]
pub(crate) fn host_resource_for_upload<'a>(
    this: This,
) -> Result<Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource>, TextureDeferred> {
    if this.is_null() {
        return Ok(None);
    }
    let Some((host, _)) = hosted_with(this, true, try_host_texture)? else {
        return Ok(None);
    };
    Ok(Some(unsafe { &*std::ptr::from_ref(&host.texture) }))
}

#[cfg(windows)]
pub(crate) fn is_resource(this: This) -> bool {
    let mut table = [0; size_of::<usize>()];
    crate::host::read_into(this.cast(), &mut table)
        && usize::from_ne_bytes(table) == RESOURCE_FUNCTIONS.0.as_ptr() as usize
}

#[cfg(windows)]
pub(crate) fn host_copy(this: This) -> Option<std::sync::Arc<HostTexture>> {
    if this.is_null() {
        return None;
    }
    hosted(this, true).map(|made| made.0)
}

#[cfg(windows)]
pub(crate) fn made_copy(this: This) -> Option<std::sync::Arc<HostTexture>> {
    if this.is_null() {
        return None;
    }
    hosted(this, false).map(|made| made.0)
}

#[cfg(windows)]
#[allow(dead_code)]
fn host_texture(
    desc: &ResourceDesc,
    state: u32,
    clear: *const c_void,
) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    host_texture_as(desc, state, clear, false, None).map(|(t, _)| t)
}

#[cfg(windows)]
fn host_texture_as(
    desc: &ResourceDesc,
    state: u32,
    clear: *const c_void,
    reserved: bool,
    alias: Option<(usize, u64)>,
) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, Option<(crate::alias_rt::AliasFootprint, crate::alias_rt::OverflowLease)>)> {
    try_host_texture(desc, state, clear, reserved, alias)
        .inspect_err(|err| {
            if let TextureAllocError::D3d(e) = err {
                crate::residency::allocation_error(e);
            }
        })
        .ok()
        .flatten()
}

#[cfg(windows)]
thread_local! {
    static BAKE_ALLOW_COMMITTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(windows)]
pub(crate) fn with_bake_fallback<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            BAKE_ALLOW_COMMITTED.with(|flag| flag.set(self.0));
        }
    }
    let prev = BAKE_ALLOW_COMMITTED.with(|flag| flag.replace(true));
    let _guard = Restore(prev);
    f()
}

#[cfg(windows)]
fn bake_committed_fallback(critical_commit: bool) -> bool {
    !critical_commit && BAKE_ALLOW_COMMITTED.with(std::cell::Cell::get)
}

#[cfg(windows)]
enum TextureAllocError {
    ParkDeferred,
    D3d(windows::core::Error),
}

#[cfg(windows)]
type TextureAllocation = Result<Option<(
    windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    Option<(crate::alias_rt::AliasFootprint, crate::alias_rt::OverflowLease)>,
)>, TextureAllocError>;

#[cfg(windows)]
fn try_host_texture(
    desc: &ResourceDesc,
    state: u32,
    clear: *const c_void,
    reserved: bool,
    alias: Option<(usize, u64)>,
) -> TextureAllocation {
    use windows::Win32::Graphics::Direct3D12::*;
    const PC_FLAGS: u32 = 0xf;
    if desc.dimension == BUFFER {
        return Ok(None);
    }
    let Some(host) = crate::host::host() else { return Ok(None) };
    let mut d = *desc;
    d.layout = 0;
    d.alignment = 0;
    d.flags &= PC_FLAGS;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    if d.flags & DEPTH != 0 {
        if d.flags & UNORDERED != 0 {
            DEPTH_UNORDERED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        d.flags &= !UNORDERED;
    }
    d.format = pc_format(d.format);
    const TARGET: u32 = 1;
    if d.flags & (TARGET | UNORDERED) != 0 {
        d.format = target_format(d.format);
    }
    const DENY_SHADER_RESOURCE: u32 = 8;
    if d.flags & DENY_SHADER_RESOURCE == 0
        && let Some(&(_, typeless)) = DEPTH_FORMATS.iter().find(|&&(f, _)| f == d.format)
    {
        d.format = typeless;
    }
    if d.flags & UNORDERED != 0 && SRGB.iter().any(|&(srgb, _)| srgb == d.format) {
        d.format = family(d.format);
    }
    let clear_value = (!clear.is_null()).then(|| {
        let mut value = unsafe { clear.cast::<[u32; 5]>().read_unaligned() };
        value[0] = pc_format(value[0]);
        if d.flags & (TARGET | UNORDERED) != 0 {
            value[0] = target_format(value[0]);
        }
        value
    });
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    if !reserved
        && fills(desc)
        && d.sample_count <= 1
        && clear_value.is_none()
        && texture_layout(desc).is_some_and(|t| !t.planes[0].layout.desc.swizzle.xor())
    {
        match unsafe {
            crate::pool::texture(
                &host.device,
                (&raw const d).cast(),
                D3D12_RESOURCE_STATES(crate::host::legal_for(d.flags, crate::host::texture_state(state)) as i32),
            )
        } {
            crate::pool::Pooled::Made(t) => {
                crate::host::name(&t, || {
                    format!("texture {}x{} f{} flags {:#x} (in a block)", d.width, d.height, d.format, d.flags)
                });
                return Ok(Some((t, None)));
            }
            crate::pool::Pooled::Deferred => {
                if !bake_committed_fallback(crate::residency::critical_commit()) {
                    return Err(TextureAllocError::ParkDeferred);
                }
            }
            crate::pool::Pooled::Unpooled => {}
        }
    }
    let depth_twin = desc.flags & DEPTH != 0 && desc.flags & UNORDERED != 0;
    let twin_refused = depth_twin && crate::alias_rt::strict() && !crate::alias_rt::depth_twins();
    if twin_refused && alias.is_some() && !fills(desc) && !reserved {
        crate::alias_rt::refuse(crate::alias_rt::Refusal::DepthTwin, alias.map_or(0, |a| a.1));
    }
    if !reserved
        && !fills(desc)
        && !twin_refused
        && let Some((addr, xbox_bytes)) = alias
    {
        let initial_state = D3D12_RESOURCE_STATES(
            crate::host::legal_for(d.flags, crate::host::texture_state(state)) as i32,
        );
        let d3d_desc = unsafe { &*(&raw const d).cast::<D3D12_RESOURCE_DESC>() };
        let d3d_clear = clear_value
            .as_ref()
            .map(|v| unsafe { &*std::ptr::from_ref(v).cast::<D3D12_CLEAR_VALUE>() });
        if let Some((t, fp, overflow)) =
            crate::alias_rt::try_create(host, d3d_desc, initial_state, d3d_clear, addr, xbox_bytes)
        {
            crate::host::name(&t, || {
                format!("aliased RT {}x{} f{} flags {:#x}", d.width, d.height, d.format, d.flags)
            });
            return Ok(Some((t, Some((fp, overflow)))));
        }
    }
    let mut texture: Option<ID3D12Resource> = None;
    let made = if reserved {
        d.layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE.0 as u32;
        unsafe {
            host.device.CreateReservedResource(
                (&raw const d).cast(),
                D3D12_RESOURCE_STATES(
                    crate::host::legal_for(d.flags, crate::host::texture_state(state)) as i32,
                ),
                None,
                &mut texture,
            )
        }
    } else {
        let level = if fills(desc) {
            1
        } else if desc.flags & UNORDERED == 0 {
            2
        } else {
            0
        };
        let castable = castable_formats(&d).map(|castable| {
            unsafe {
                committed_castable(
                    &host.device,
                    &heap,
                    crate::host::fresh(level),
                    &d,
                    clear_value.as_ref(),
                    &castable,
                    &mut texture,
                )
            }
        });
        match castable {
            Some(Ok(())) => Ok(()),
            Some(Err(e)) if e.code() == windows::Win32::Foundation::E_OUTOFMEMORY => Err(e),
            refused => {
                if let Some(Err(e)) = refused {
                    tracing::warn!(error = %e, desc = ?d, "no castable host texture: made as before (LEILA_ALIAS_SHARE)");
                    texture = None;
                }
                unsafe {
                    host.device.CreateCommittedResource(
                        &heap,
                        crate::host::fresh(level),
                        (&raw const d).cast(),
                        D3D12_RESOURCE_STATES(
                            crate::host::legal_for(d.flags, crate::host::texture_state(state)) as i32,
                        ),
                        clear_value.as_ref().map(|v| std::ptr::from_ref(v).cast()),
                        &mut texture,
                    )
                }
            }
        }
    };
    if let Err(e) = made {
        tracing::warn!(error = %e, desc = ?d, reserved, "no host texture");
        return Err(TextureAllocError::D3d(e));
    }
    if !reserved
        && let Some(t) = &texture
        && let Err(e) = crate::host::resident_soon(&host.device, t, true)
    {
        tracing::warn!(error = %e, desc = ?d, "a host texture is not resident");
        return Err(TextureAllocError::D3d(e));
    }
    if let Some(t) = &texture {
        if !reserved && crate::cardledger::counting() {
            let kind = if d.flags & DEPTH != 0 {
                crate::cardledger::Kind::DepthTarget
            } else if d.flags & TARGET != 0 {
                crate::cardledger::Kind::RenderTarget
            } else if d.flags & UNORDERED != 0 {
                crate::cardledger::Kind::UavTexture
            } else {
                crate::cardledger::Kind::TextureCommitted
            };
            crate::cardledger::made(&host.device, t, kind);
        }
        crate::host::name(t, || {
            format!("texture {}x{} f{} flags {:#x}", d.width, d.height, d.format, d.flags)
        });
        if !reserved && d.flags & (TARGET | DEPTH | UNORDERED) != 0 {
            crate::host::hot(&host.device, t);
        }
    }
    Ok(texture.map(|t| (t, None)))
}

#[cfg(windows)]
pub(crate) fn host_tiled(this: This) -> Option<OnDemand> {
    if this.is_null() || !crate::tiles::wanted() {
        return None;
    }
    hosted(this, false).map(|(host, _)| host).filter(|host| host.tiled.is_some()).map(OnDemand)
}

#[cfg(windows)]
pub(crate) fn first_shown(this: This) -> Option<u32> {
    host_tiled(this)?.tiled()?.first_shown()
}

#[cfg(windows)]
#[derive(Clone)]
pub(crate) struct OnDemand(std::sync::Arc<HostTexture>);

#[cfg(windows)]
unsafe impl Send for OnDemand {}
#[cfg(windows)]
unsafe impl Sync for OnDemand {}

#[cfg(windows)]
impl OnDemand {
    pub(crate) fn tiled(&self) -> Option<&crate::tiles::Tiled> {
        self.0.tiled.as_ref()
    }

    pub(crate) fn uploaded(&self, held: u32, memory: u64) -> bool {
        let Some(tiled) = &self.0.tiled else {
            return false;
        };
        let (changed, waiting) = tiled.uploaded(&self.0.texture, held, room(crate::host::host().and_then(|h| h.video_memory())));
        if changed {
            crate::descriptor::host::levels_changed(memory);
        }
        if waiting {
            crate::tiles::STATS[9].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        waiting
    }

    pub(crate) fn card_wrote(&self, levels: u32, memory: u64) {
        if let Some(tiled) = &self.0.tiled
            && tiled.card_wrote(&self.0.texture, levels)
        {
            crate::descriptor::host::levels_changed(memory);
        }
    }
}

pub(crate) fn texture_memory(this: This) -> Option<(*const u8, ResourceDesc)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    (r.desc.dimension != BUFFER).then(|| (r.data().cast_const(), r.desc))
}

pub(crate) fn at_title_address(this: This) -> bool {
    !this.is_null() && matches!(resource(this).backing, Backing::Address(_))
}

pub(crate) fn buffer_bytes(this: This) -> Option<(*mut u8, u64)> {
    if this.is_null() {
        return None;
    }
    if !plausible_object(this as usize) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(resource = ?this, "copy names no resource; left out"));
        return None;
    }
    let r = resource(this);
    (r.desc.dimension == BUFFER).then(|| (r.data(), r.desc.width))
}

fn plausible_object(at: usize) -> bool {
    at >> 47 == 0 && at.is_multiple_of(align_of::<usize>())
}

#[cfg(windows)]
fn take_if_unmapped<T>(at: usize, len: usize, slot: &mut Option<T>) -> Option<T> {
    if at == 0 || len == 0 || at.checked_add(len).is_none() {
        return None;
    }
    let reading = crate::watch::title_memory_reading_of_now(at, len)?;
    if !crate::texture::wholly_unmapped(at, len, &reading) {
        return None;
    }
    slot.take()
}

impl Resource {
    #[cfg(windows)]
    fn take_unmapped_host(&self, made: &mut Option<Made>) -> Option<Made> {
        let Backing::Address(address) = self.backing else { return None };
        let size = usize::try_from(layout_footprint(&self.desc, &texture_layout(&self.desc)?)?.size).ok()?;
        take_if_unmapped(address as usize, size, made)
    }

    fn data(&self) -> *mut u8 {
        match self.backing {
            Backing::Committed(ref memory) => memory.ptr.as_ptr(),
            Backing::Placed { heap, offset } => unsafe {
                (*heap.cast::<Heap>())
                    .memory
                    .ptr
                    .as_ptr()
                    .add(offset as usize)
            },
            Backing::Address(at) => at,
        }
    }
}

fn resource<'a>(this: This) -> &'a Resource {
    unsafe { &*this.cast::<Resource>() }
}

fn pagemap_range(r: &Resource) -> Option<(u64, u64)> {
    let at = r.data() as u64;
    let len = if r.desc.dimension == BUFFER { r.desc.width } else { footprint(&r.desc).map_or(0, |f| f.size) };
    (at != 0 && len != 0).then_some((at, len))
}

#[cfg(windows)]
fn pagemap_host(r: &Resource, alive: bool) {
    if let Some((at, len)) = pagemap_range(r) {
        crate::pagemap::host_texture(at, len, alive);
    }
}

#[allow(clippy::too_many_arguments)]
fn hand_out_resource(
    desc: ResourceDesc,
    heap: HeapProperties,
    heap_flags: u32,
    backing: Backing,
    state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    #[cfg(not(windows))]
    let _ = (state, clear);
    let resource = Box::new(Resource {
        object: Object::new(&RESOURCE_FUNCTIONS),
        desc,
        heap,
        heap_flags,
        backing,
        #[cfg(windows)]
        host: Hosted {
            made: std::sync::Mutex::new(None),
            state,
            clear: (!clear.is_null()).then(|| unsafe { clear.cast::<[u32; 5]>().read_unaligned() }),
            used: std::sync::atomic::AtomicU64::new(0),
            creation: std::sync::atomic::AtomicU8::new(0),
            gone: std::sync::atomic::AtomicBool::new(false),
            placed: std::sync::atomic::AtomicBool::new(false),
            wanted: std::sync::atomic::AtomicU32::new(u32::MAX),
            grown: std::sync::atomic::AtomicBool::new(false),
            slot_evicted: std::sync::atomic::AtomicU64::new(0),
            slot_returned: std::sync::atomic::AtomicU64::new(0),
            twin_tried: std::sync::atomic::AtomicBool::new(false),
            small: std::sync::atomic::AtomicU32::new(0),
            asked: std::sync::atomic::AtomicU64::new(0),
            park: std::sync::atomic::AtomicBool::new(false),
            cut: std::sync::atomic::AtomicU32::new(0),
            moved: std::sync::atomic::AtomicBool::new(false),
        },
    });
    #[cfg(windows)]
    if desc.dimension != BUFFER {
        let at = std::ptr::from_ref::<Resource>(&resource) as usize;
        textures().insert(at);
        crate::texback::replaced(resource.data() as usize);
        if !fills(&desc) {
            TARGET_TEXTURES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            TARGETS_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(resource.data() as u64, at);
        }
        if !lazy() {
            let _ = hosted(at as This, true);
        }
    }
    #[cfg(windows)]
    if desc.dimension == BUFFER {
        let at = std::ptr::from_ref::<Resource>(&resource) as usize;
        let allow_uav = (desc.flags & 0x4) != 0;
        crate::shadow::register_with_flags(at, resource.data() as u64, desc.width, allow_uav);
    }
    if crate::pagemap::on()
        && let Some((at, len)) = pagemap_range(&resource)
    {
        let mut kinds = if desc.dimension == BUFFER { crate::pagemap::BUFFER } else { crate::pagemap::TEXTURE };
        if desc.flags & 0x1 != 0 {
            kinds |= crate::pagemap::RENDER_TARGET;
        }
        if desc.flags & 0x2 != 0 {
            kinds |= crate::pagemap::DEPTH;
        }
        if desc.flags & 0x4 != 0 {
            kinds |= crate::pagemap::UAV;
        }
        crate::pagemap::declare(at, len, kinds);
    }
    object::hand_out(RESOURCE, resource, iid, &RESOURCE_IIDS, out)
}

#[cfg(windows)]
impl Drop for Resource {
    fn drop(&mut self) {
        if self.desc.dimension != BUFFER {
            let address = std::ptr::from_ref::<Resource>(self) as usize;
            crate::texback::released(address);
            crate::readwatch::released(address);
            textures().remove(&address);
            if !fills(&self.desc) {
                TARGET_TEXTURES[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut targets = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner());
                let at = self.data() as u64;
                if targets.get(&at) == Some(&(std::ptr::from_ref::<Resource>(self) as usize)) {
                    targets.remove(&at);
                }
            }
        }
        let made = self
            .host
            .made
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        #[cfg(feature = "diagnostics")]
        if made
            .as_ref()
            .is_some_and(|(h, _)| std::sync::Arc::strong_count(h) > 1)
        {
            static OUTLIVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = OUTLIVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::info!(
                    n,
                    desc = ?self.desc,
                    "a title texture was released while a list not yet reset names its host copy"
                );
            }
        }
        if crate::pagemap::on() {
            if made.is_some() {
                pagemap_host(self, false);
            }
            if let Some((at, len)) = pagemap_range(self) {
                crate::pagemap::undeclare(at, len);
            }
        }
        if let Some((host, twin)) = made {
            crate::host::retire(host);
            if let Some(twin) = twin {
                crate::host::retire(twin);
            }
        }
        crate::texture::forget(std::ptr::from_ref::<Resource>(self) as usize);
        crate::descriptor::forget(std::ptr::from_ref::<Resource>(self) as usize);
        if self.desc.dimension == BUFFER {
            crate::shadow::unregister(
                std::ptr::from_ref::<Resource>(self) as usize,
                self.data() as u64,
            );
        }
    }
}

pub(crate) extern "system" fn create_committed(
    _: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let (Some(&heap), Some(&desc)) = (unsafe { (heap.as_ref(), desc.as_ref()) }) else {
        return E_INVALIDARG;
    };
    let Some(info) = footprint(&desc) else {
        tracing::warn!(?desc, "no size for this resource");
        return E_INVALIDARG;
    };
    tracing::debug!(
        dimension = desc.dimension,
        size = info.size,
        heap = heap.kind,
        "committed resource"
    );
    let memory = match Memory::for_resource(info, heap.kind) {
        Ok(memory) => memory,
        Err(hr) => return hr,
    };
    hand_out_resource(
        desc,
        heap,
        heap_flags,
        Backing::Committed(memory),
        state,
        clear,
        iid,
        out,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) extern "system" fn create_committed3(
    this: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    _layout: u32,
    clear: *const c_void,
    _protected: This,
    _castable_count: u32,
    _castable: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    const COMMON: u32 = 0;
    create_committed(this, heap, heap_flags, desc, COMMON, clear, iid, out)
}

struct PagePools {
    last_handle: usize,
    live: BTreeMap<usize, (u64, u32)>,
}

static PAGE_POOLS: std::sync::Mutex<PagePools> = std::sync::Mutex::new(PagePools {
    last_handle: 0,
    live: BTreeMap::new(),
});

fn page_pools() -> std::sync::MutexGuard<'static, PagePools> {
    PAGE_POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) extern "system" fn register_page_pool(
    _: This,
    address: u64,
    pages: u32,
    out: *mut usize,
) -> HRESULT {
    if out.is_null() || pages == 0 || !address.is_multiple_of(KIB_64) {
        return E_INVALIDARG;
    }
    tracing::debug!(address = format_args!("{address:#x}"), pages, "page pool");
    let mut pools = page_pools();
    let Some(handle) = pools.last_handle.checked_add(1) else {
        return E_OUTOFMEMORY;
    };
    pools.live.insert(handle, (address, pages));
    pools.last_handle = handle;
    unsafe { out.write(handle) };
    S_OK
}

pub(crate) extern "system" fn unregister_page_pool(_: This, handle: usize) -> HRESULT {
    if page_pools().live.remove(&handle).is_some() {
        S_OK
    } else {
        E_INVALIDARG
    }
}

pub(crate) extern "system" fn create_at_address(
    _: This,
    address: u64,
    desc: *const ResourceDesc,
    layout: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if address == 0 {
        return E_INVALIDARG;
    }
    tracing::debug!(
        address = format_args!("{address:#x}"),
        dimension = desc.dimension,
        width = desc.width,
        layout,
        "resource at an address"
    );
    const COMMON: u32 = 0;
    const DEFAULT: HeapProperties = HeapProperties {
        kind: 1,
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 1,
        visible_nodes: 1,
    };
    hand_out_resource(
        desc,
        DEFAULT,
        0,
        Backing::Address(address as *mut u8),
        COMMON,
        clear,
        iid,
        out,
    )
}

#[cfg(windows)]
static PLACED_TEXTURES: std::sync::Mutex<std::collections::BTreeMap<(u64, [u32; 14]), usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(all(windows, feature = "diagnostics"))]
static PLACED_RAW: std::sync::Mutex<std::collections::BTreeSet<(u64, [u32; 14])>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[cfg(all(windows, feature = "diagnostics"))]
static PLACED_TWINS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn placed_filler_twins() -> u64 {
    PLACED_TWINS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(windows)]
pub(crate) fn texture_kind(this: This) -> Option<(u64, u32, u32)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    const TEXTURE_2D: u32 = 3;
    (r.desc.dimension == TEXTURE_2D && r.desc.sample_count <= 1)
        .then_some((r.desc.width, r.desc.height, r.desc.format))
}

#[cfg(windows)]
pub(crate) fn title_texture(this: This) -> Option<(leila_formats::texture::Layout, usize, usize)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER {
        return None;
    }
    let t = texture_layout(&r.desc)?;
    let [mut plane]: [_; 1] = t.planes.try_into().ok()?;
    let at = r.data() as usize;
    if at.is_multiple_of(plane.layout.alignment as usize) {
        plane.layout.configure_xor(crate::console::current().pipes());
    }
    Some((plane.layout, at, t.size as usize))
}

#[cfg(windows)]
pub(crate) fn placed_bytes(desc: &[u32; 14]) -> Option<u64> {
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER {
        return None;
    }
    footprint(&d).map(|f| f.size)
}

#[cfg(windows)]
pub(crate) fn read_watch_label(this: This) -> Option<(usize, usize, String)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER {
        return None;
    }
    let size = footprint(&r.desc)?.size as usize;
    let d = &r.desc;
    let label = format!(
        "{}x{}f{} ({}D, {} deep, {} levels, {} samples, flags {:#x})",
        d.width,
        d.height,
        d.format,
        d.dimension.saturating_sub(1),
        d.depth_or_array_size,
        d.mip_levels,
        d.sample_count,
        d.flags
    );
    Some((r.data() as usize, size, label))
}

#[cfg(windows)]
pub(crate) fn texture_bytes(this: This) -> Option<u64> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER {
        return None;
    }
    footprint(&r.desc).map(|f| f.size)
}

#[cfg(windows)]
pub(crate) fn placed_texture_over(from: u64, to: u64) -> bool {
    const LOOKBACK: u64 = 256 << 20;
    const MOST: usize = 4096;
    if from >= to {
        return false;
    }
    let before: Vec<(u64, usize)> = {
        let map = PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
        let mut before = Vec::new();
        for (&(at, _), &r) in map.range((from.saturating_sub(LOOKBACK), [0; 14])..(to, [0; 14])) {
            if at >= from || before.len() >= MOST {
                return true;
            }
            before.push((at, r));
        }
        before
    };
    before.into_iter().any(|(at, r)| texture_bytes(r as This).is_none_or(|bytes| at.saturating_add(bytes) > from))
}

#[cfg(windows)]
pub(crate) fn texture_at_made(address: u64, desc: &[u32; 14]) -> Option<This> {
    let mut key = *desc;
    key[1] = 0;
    key[13] = 0;
    let map = PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    let found = map.get(&(address, key)).or_else(|| map.get(&(address, *desc)))?;
    Some(*found as This)
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn texture_held(resource: This) -> Option<(u32, crate::texture::Digest)> {
    *made_copy(resource)?.holds.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(windows)]
pub(crate) fn placed_copied() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PLACED_COPIED").is_none_or(|v| v != "0"))
}

pub(crate) fn host_subresource(sub: u32, levels: u32, base: u32, host_levels: u32) -> Option<u32> {
    let (levels, host_levels) = (levels.max(1), host_levels.max(1));
    let (level, slice_and_plane) = (sub % levels, sub / levels);
    let held = level.checked_sub(base)?;
    (held < host_levels).then_some(held + slice_and_plane * host_levels)
}

pub(crate) fn same_extent(title: (u64, u32), level: u32, host: (u64, u32), host_level: u32) -> bool {
    let side = |v: u64, l: u32| (v >> l.min(63)).max(1);
    side(title.0, level) == side(host.0, host_level)
        && side(u64::from(title.1), level) == side(u64::from(host.1), host_level)
}

#[cfg(windows)]
pub(crate) fn host_target<'a>(this: This, sub: u32) -> Option<(&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource, u32)> {
    use windows::core::Interface;
    let texture = host_resource(this)?;
    let copy = made_copy(this)?;
    if copy.texture.as_raw() != texture.as_raw() {
        return None;
    }
    let r = resource(this);
    let levels = u32::from(r.desc.mip_levels).max(1);
    let d = unsafe { texture.GetDesc() };
    let host_levels = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(d.DepthOrArraySize).max(1)
    };
    let planes = crate::device::planes(d.Format.0 as u32)?;
    let host_sub = host_subresource(sub, levels, copy.base, host_levels)?;
    (host_sub / host_levels < slices * planes
        && same_extent((r.desc.width, r.desc.height), sub % levels, (d.Width, d.Height), host_sub % host_levels))
    .then_some((texture, host_sub))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn held_pairs(count: u32, twin: impl Fn(u32) -> Option<u32>, source: impl Fn(u32) -> Option<u32>) -> Vec<(u32, u32)> {
    (0..count).filter_map(|sub| Some((twin(sub)?, source(sub)?))).collect()
}

#[cfg(windows)]
pub(crate) fn whole_copy_pairs(
    twin: This,
    to: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    src: This,
    from: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
) -> Vec<(u32, u32)> {
    use windows::core::Interface;
    let levels = u32::from(resource(src).desc.mip_levels).max(1);
    let d = unsafe { from.GetDesc() };
    let slices = if d.Dimension == windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(d.DepthOrArraySize).max(1)
    };
    let Some(planes) = crate::device::planes(d.Format.0 as u32) else {
        return Vec::new();
    };
    let end = |this: This, texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, sub: u32| {
        host_target(this, sub).filter(|(t, _)| t.as_raw() == texture.as_raw()).map(|(_, s)| s)
    };
    held_pairs(levels * slices * planes, |sub| end(twin, to, sub), |sub| end(src, from, sub))
}

pub(crate) static TWIN_COPIES_LEFT_OUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub(crate) fn twin_copy_left_out(twin: This, sub: u32, why: &str) {
    let n = TWIN_COPIES_LEFT_OUT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n <= 16 || n.is_multiple_of(1024) {
        let base = made_copy(twin).map(|c| c.base);
        tracing::info!(
            twin = ?twin,
            subresource = sub,
            base = ?base,
            left_out = n,
            why,
            "a copy into a view placed over a texture the host copied into is left out: its host copy does not hold that level as the title's"
        );
    }
}

#[cfg(windows)]
pub(crate) fn placed_twins(this: This) -> Vec<(This, u32)> {
    if this.is_null() || !placed_copied() {
        return Vec::new();
    }
    let Some((at, d)) = texture_memory(this) else {
        return Vec::new();
    };
    let words = unsafe { std::ptr::from_ref(&d).cast::<[u32; 14]>().read_unaligned() };
    let address = at as u64;
    let block = |f: u32| element(pc_format(f));
    let map = PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    map.range((address, [0; 14])..=(address, [u32::MAX; 14]))
        .filter(|&((_, k), &r)| {
            r != this as usize
                && (k[4], k[5], k[6]) == (words[4], words[5], words[6])
                && k[7] & 0xFFFF == words[7] & 0xFFFF
                && (1..=words[7] >> 16).contains(&(k[7] >> 16))
                && block(k[8]).is_some()
                && block(k[8]) == block(words[8])
        })
        .map(|((_, k), &r)| (r as This, k[7] >> 16))
        .collect()
}

#[cfg(windows)]
pub(crate) fn texture_at(address: u64, desc: &[u32; 14]) -> Option<This> {
    static KEPT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[cfg(feature = "diagnostics")]
    let raw = *desc;
    let mut key = *desc;
    if !*KEPT.get_or_init(|| std::env::var_os("LEILA_PLACED_FILLER").is_some_and(|v| v == "1")) {
        key[1] = 0;
        key[13] = 0;
    }
    let desc = &key;
    if placed_copied()
        && let Some(written) = crate::texture::host_written_like(address, desc)
    {
        return Some(written);
    }
    let mut map = PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "diagnostics")]
    if raw != key {
        let mut seen = PLACED_RAW.lock().unwrap_or_else(|e| e.into_inner());
        if seen.insert((address, raw)) {
            let others = seen.range((address, [0; 14])..=(address, [u32::MAX; 14])).filter(|(_, r)| {
                let mut blank = *r;
                blank[1] = 0;
                blank[13] = 0;
                blank == key
            });
            if others.count() > 1 {
                PLACED_TWINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
    if let Some(&r) = map.get(&(address, *desc)) {
        return Some(r as This);
    }
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER {
        return None;
    }
    let mut out = std::ptr::null();
    let made = create_at_address(
        std::ptr::null(),
        address,
        &d,
        0,
        std::ptr::null(),
        &RESOURCE_IIDS[0],
        &mut out,
    );
    if made != S_OK {
        return None;
    }
    map.insert((address, *desc), out as usize);
    tracing::debug!(
        address = format_args!("{address:#x}"),
        width = d.width,
        height = d.height,
        depth_or_array = d.depth_or_array_size,
        mips = d.mip_levels,
        format = d.format,
        flags = format_args!("{:#x}", d.flags),
        layout = format_args!("{:#x}", d.layout),
        "placed texture from a view"
    );
    drop(map);
    if placed_copied()
        && let Some(source) = crate::texture::host_written_block_like(address, desc)
    {
        crate::texture::seed_later(out as This, source);
    } else {
        crate::texture::placed_in_host_written(address, desc);
    }
    placed_inside_target(address, out);
    resource(out)
        .host
        .placed
        .store(true, std::sync::atomic::Ordering::Relaxed);
    Some(out)
}

pub(crate) extern "system" fn create_placed(
    _: This,
    heap: This,
    offset: u64,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if heap.is_null() {
        return E_INVALIDARG;
    }
    let h = unsafe { &*heap.cast::<Heap>() };
    let fits = footprint(&desc).is_some_and(|info| {
        offset.is_multiple_of(info.alignment)
            && offset
                .checked_add(info.size)
                .is_some_and(|end| end <= h.desc.size)
    });
    if !fits {
        tracing::warn!(
            ?desc,
            offset,
            heap = h.desc.size,
            "placed resource does not fit"
        );
        return E_INVALIDARG;
    }
    object::add_ref(heap);
    let backing = Backing::Placed { heap, offset };
    hand_out_resource(
        desc,
        h.desc.properties,
        h.desc.flags,
        backing,
        state,
        clear,
        iid,
        out,
    )
}

extern "system" fn resource_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        RESOURCE,
        iid,
        object::is(iid, &RESOURCE_IIDS).then_some(this),
        out,
    )
}
pub(crate) extern "system" fn resource_release(this: This) -> u32 {
    object::release_boxed::<Resource>(this)
}
extern "system" fn map(this: This, _sub: u32, _read: *const c_void, out: *mut *mut u8) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(resource(this).data()) };
    }
    S_OK
}
extern "system" fn unmap(_: This, _sub: u32, _written: *const c_void) {}
extern "system" fn resource_desc(this: This, out: *mut ResourceDesc) {
    if !out.is_null() {
        unsafe { out.write(resource(this).desc) };
    }
}
pub(crate) extern "system" fn custom_heap_properties(
    out: *mut HeapProperties,
    _: This,
    nodes: u32,
    kind: u32,
) -> *mut HeapProperties {
    const CUSTOM: u32 = 4;
    const NOT_AVAILABLE: u32 = 1;
    const WRITE_BACK: u32 = 3;
    const L0: u32 = 1;
    let nodes = nodes.max(1);
    let cpu_pages = match kind {
        1 => NOT_AVAILABLE,
        2 | 3 => WRITE_BACK,
        _ => 0,
    };
    let properties = HeapProperties {
        kind: CUSTOM,
        cpu_pages,
        pool: if cpu_pages == 0 { 0 } else { L0 },
        creation_nodes: nodes,
        visible_nodes: nodes,
    };
    if let Some(out) = unsafe { out.as_mut() } {
        *out = properties;
    }
    out
}

extern "system" fn gpu_address(this: This) -> u64 {
    let r = resource(this);
    let at = r.data() as u64;
    #[cfg(feature = "diagnostics")]
    if at >> 40 != 0 {
        static ONCE: [std::sync::Once; 2] = [std::sync::Once::new(), std::sync::Once::new()];
        let backing = match r.backing {
            Backing::Committed(ref m) => format!("committed, attributes {:?}", m.attributes),
            Backing::Placed { offset, .. } => format!("placed in a heap at {offset:#x}"),
            Backing::Address(_) => "at a title address".into(),
        };
        ONCE[usize::from(r.desc.dimension == BUFFER)].call_once(|| {
            tracing::warn!(address = format_args!("{at:#x}"), backing, desc = ?r.desc, "a GPU address above 40 bits")
        });
    }
    at
}
extern "system" fn heap_properties(
    this: This,
    properties: *mut HeapProperties,
    flags: *mut u32,
) -> HRESULT {
    let r = resource(this);
    unsafe {
        if let Some(p) = properties.as_mut() {
            *p = r.heap;
        }
        if let Some(f) = flags.as_mut() {
            *f = r.heap_flags;
        }
    }
    S_OK
}

static HEAP_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<HEAP, 24>());
    f[0] = heap_query as *const ();
    f[2] = heap_release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = heap_desc as *const ();
    Table(f)
};
const _: () = assert!(object::slots(&HEAP_FUNCTIONS) >= object::console_slots::HEAP);

static RESOURCE_FUNCTIONS: Table<32> = {
    let mut f = object::d3d12_object(object::missing_table::<RESOURCE, 32>());
    f[0] = resource_query as *const ();
    f[2] = resource_release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = map as *const ();
    f[9] = unmap as *const ();
    f[10] = resource_desc as *const ();
    f[11] = gpu_address as *const ();
    f[14] = heap_properties as *const ();
    Table(f)
};
const _: () = assert!(object::slots(&RESOURCE_FUNCTIONS) >= object::console_slots::RESOURCE);

#[cfg(test)]
pub(crate) fn test_buffer(width: u64) -> This {
    let heap = HeapProperties {
        kind: 1,
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 0,
        visible_nodes: 0,
    };
    let desc = ResourceDesc {
        dimension: BUFFER,
        alignment: 0,
        width,
        height: 1,
        depth_or_array_size: 1,
        mip_levels: 1,
        format: 0,
        sample_count: 1,
        sample_quality: 0,
        layout: 1,
        flags: 0,
    };
    let mut out = std::ptr::null();
    let hr = create_committed(
        std::ptr::null(),
        &heap,
        0,
        &desc,
        0,
        std::ptr::null(),
        &RESOURCE_IIDS[0],
        &mut out,
    );
    assert_eq!(hr, S_OK);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    #[test]
    fn unregistering_page_pools_reclaims_their_records() {
        let device = crate::device::device();
        let register = slot::<extern "system" fn(This, u64, u32, *mut usize) -> HRESULT>(device, 0x250);
        let unregister = slot::<extern "system" fn(This, usize) -> HRESULT>(device, 0x258);
        let before = page_pools().live.len();
        let backing = Memory::zeroed(2 * KIB_64, KIB_64).unwrap();
        let base = backing.address();
        let mut keep = 0;
        assert_eq!(register(device, base, 1, &mut keep), S_OK);
        let mut previous = 0;
        for _ in 0..4096 {
            let mut handle = 0;
            assert_eq!(register(device, base + KIB_64, 1, &mut handle), S_OK);
            assert_ne!(handle, keep);
            assert_eq!(unregister(device, previous), E_INVALIDARG);
            assert_eq!(unregister(device, handle), S_OK);
            previous = handle;
        }
        assert_eq!(unregister(device, keep), S_OK);
        assert_eq!(page_pools().live.len(), before);
    }

    #[test]
    #[cfg(windows)]
    fn the_slot_eviction_line_tells_what_eviction_did() {
        let mut last = [0; 8];
        let cumulative = [3, 12_000_000, 7, 2, 1, 50, 1, 0];
        assert_eq!(eviction_delta(&mut last, cumulative), cumulative);
        assert_eq!(eviction_delta(&mut last, cumulative), [0; 8]);
        assert_eq!(last, cumulative);
        assert_eq!(slot_evict_text([0; 8], [1, 5, 2, 40]), None);
        let text = slot_evict_text([3, 12_000_000, 7, 2, 1, 50, 1, 0], [1, 5, 2, 40]).unwrap();
        for part in [
            "3 host copies",
            "(12.0 MB)",
            "7 slots put back",
            "2 let go before and made again",
            "1 of them within 2 s",
            "away 2.5 s",
            "1 given up",
            "Evicting: yes",
            "40 idle-looking",
            "5 kept",
            "2 not to be taken",
        ] {
            assert!(text.contains(part), "{part:?} in {text:?}");
        }
        assert!(slot_evict_text([0, 0, 0, 1, 0, 30, 0, 0], [0, 0, 0, 0]).is_some_and(|t| t.contains("Evicting: no")));
    }

    #[cfg(windows)]
    #[test]
    fn idle_detach_keeps_a_mapped_middle_page() {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE,
            PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const PAGE: usize = 4096;
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 3 * PAGE, MEM_RESERVE, PAGE_NOACCESS);
            assert!(!base.is_null());
            let middle = base.byte_add(PAGE);
            assert_eq!(VirtualAlloc(middle, PAGE, MEM_COMMIT, PAGE_READWRITE), middle);
            let mut owner = Some(7);
            assert_eq!(take_if_unmapped(base as usize, 3 * PAGE, &mut owner), None);
            assert_eq!(owner, Some(7));
            assert_ne!(VirtualFree(middle, PAGE, MEM_DECOMMIT), 0);
            assert_eq!(take_if_unmapped(base as usize, 3 * PAGE, &mut owner), Some(7));
            assert_eq!(owner, None);
            assert_ne!(VirtualFree(base, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn the_table_is_walked_in_parts_every_entry_once() {
        let all: std::collections::BTreeSet<usize> = (0..10_000).map(|i| 0x1000 + i * 0x40).collect();
        for most in [1, 7, 4096, 10_000, 20_000] {
            let (mut seen, mut from, mut parts) = (Vec::new(), 0usize, 0);
            loop {
                let (part, next) = super::table_part(&all, from, most);
                assert!(part.len() <= most);
                seen.extend(part);
                parts += 1;
                match next {
                    Some(next) => from = next,
                    None => break,
                }
            }
            assert_eq!(seen, all.iter().copied().collect::<Vec<_>>(), "parts of {most}");
            assert!(parts <= all.len() / most + 1);
        }
        let (part, next) = super::table_part(&std::collections::BTreeSet::new(), 0, 16);
        assert!(part.is_empty() && next.is_none());
        let top: std::collections::BTreeSet<usize> = [usize::MAX].into();
        assert_eq!(super::table_part(&top, 0, 1), (vec![usize::MAX], None));
    }

    #[cfg(windows)]
    #[test]
    fn a_texture_freed_since_the_look_aside_is_left_alone() {
        use std::sync::atomic::Ordering::Relaxed;
        let job = super::SlotJob {
            need: 1 << 20,
            evict_idle_ms: 5000,
            frames: 4,
            frame: 100,
            cutoff: 50,
            protect_ms: super::PROTECT_MS,
            flush: 0,
        };
        let kept = super::SLOT_ASIDE[4].load(Relaxed);
        let gone = super::SLOT_ASIDE[3].load(Relaxed);
        let slot = crate::descriptor::EvictionSlot { heap: 0x30, heap_id: 1, index: 1, indexed: false, key: 1 };
        let victim = super::SlotVictim { at: 0x10, raw: 0x20, slots: vec![slot] };
        assert_eq!(super::slot_apply(vec![victim], &job, true), (0, 0));
        assert!(super::SLOT_ASIDE[4].load(Relaxed) > kept);
        assert_eq!(super::SLOT_ASIDE[3].load(Relaxed), gone);
    }

    #[cfg(windows)]
    #[test]
    fn slot_eviction_keeps_a_texture_when_a_descriptor_is_busy() {
        use std::sync::atomic::Ordering::Relaxed;
        use windows::core::Interface;
        if crate::host::host().is_none() {
            return;
        }
        let null = std::ptr::null();
        let mut image = null;
        let desc = texture(4, 4, 28, 1);
        assert_eq!(create_committed(null, &PROPERTIES, 0, &desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut image), S_OK);
        let raw = {
            let (host, _) = super::hosted(image, true).expect("test host texture");
            host.texture.as_raw() as usize
        };
        let r = super::resource(image);
        r.host.used.store(crate::host::moment().max(1), Relaxed);
        let job = super::SlotJob {
            need: 1,
            evict_idle_ms: 0,
            frames: 0,
            frame: 0,
            cutoff: 0,
            protect_ms: 0,
            flush: 0,
        };
        let result = crate::descriptor::with_texture_eviction_heap(|heap, host| {
            let _busy = host.lock_made_for_test(0);
            let slot = crate::descriptor::EvictionSlot { heap, heap_id: host.id(), index: 0, indexed: false, key: 0 };
            let victim = super::SlotVictim { at: image as usize, raw, slots: vec![slot] };
            super::slot_apply(vec![victim], &job, false)
        });
        let still_made = r.host.made.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .is_some_and(|(host, _)| host.texture.as_raw() as usize == raw);
        assert_eq!(resource_release(image), 0);
        assert_eq!(result, (0, 0), "a busy descriptor must retain the host texture");
        assert!(still_made);
    }

    #[cfg(windows)]
    #[test]
    fn a_rewritten_texture_descriptor_survives_a_stale_eviction() {
        use std::sync::atomic::Ordering::Relaxed;
        use windows::core::Interface;
        if crate::host::host().is_none() {
            return;
        }
        let null = std::ptr::null();
        let make = || {
            let desc = texture(8, 8, 28, 2);
            let mut title = null;
            assert_eq!(create_committed(null, &PROPERTIES, 0, &desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut title), S_OK);
            title
        };
        let mip1 = [28, 4, 0x1688, 0, 1, 1, 0, 0, 0, 0];
        for same_texture in [false, true] {
            let original = make();
            let replacement = if same_texture { original } else { make() };
            let (result, preserved) = crate::descriptor::with_texture_eviction_heap(|heap, host| {
                let handle = crate::descriptor::heap(heap as This).start;
                crate::descriptor::create_srv(null, original, null.cast(), handle);
                assert!(host.mirror(0, handle, true).is_some());
                let raw = {
                    let (texture, _) = super::hosted(original, false).expect("first host texture");
                    assert_eq!(host.shows(0, &texture.texture), Some(true));
                    texture.texture.as_raw() as usize
                };
                let before = crate::descriptor::record_at(handle).unwrap();
                let found = host.slots_showing(&std::collections::HashSet::from([raw]), 0, 0);
                assert_eq!(found.len(), 1);
                let (index, _, key, _, _, _) = found[0];
                let slot = crate::descriptor::EvictionSlot { heap, heap_id: host.id(), index, indexed: false, key };
                let victim = super::SlotVictim { at: original as usize, raw, slots: vec![slot] };

                let next_view: *const [u32; 10] = if same_texture { &mip1 } else { null.cast() };
                crate::descriptor::create_srv(null, replacement, next_view, handle);
                assert!(host.mirror(0, handle, true).is_some());
                assert_ne!(crate::descriptor::record_at(handle).unwrap(), before);
                super::resource(original).host.used.store(crate::host::moment().max(1), Relaxed);
                let job = super::SlotJob { need: 1, evict_idle_ms: 0, frames: 0, frame: 0, cutoff: 0, protect_ms: 0, flush: 0 };
                let result = super::slot_apply(vec![victim], &job, false);
                let (texture, _) = super::hosted(replacement, false).expect("replacement host texture");
                let preserved = host.texture_slot_made_from(0, handle)
                    && host.shows(0, &texture.texture) == Some(true);

                let [_, view, generation] = crate::descriptor::record_at(handle).unwrap();
                let current = crate::descriptor::EvictionSlot {
                    heap,
                    heap_id: host.id(),
                    index: 0,
                    indexed: false,
                    key: u64::from(generation) << 32 | u64::from(view),
                };
                let replacement_raw = texture.texture.as_raw() as usize;
                host.make_again(0);
                assert!(!host.made(0));
                assert_eq!(host.shows(0, &texture.texture), Some(true));
                assert_eq!(crate::descriptor::evict_slots(replacement as usize, replacement_raw, std::slice::from_ref(&current)), (0, true));
                assert!(host.mirror(0, handle, true).is_some());
                assert_eq!(crate::descriptor::evict_slots(replacement as usize, replacement_raw, &[current]), (1, false));
                assert!(!host.made(0));
                (result, preserved)
            });
            if !same_texture {
                assert_eq!(resource_release(replacement), 0);
            }
            assert_eq!(resource_release(original), 0);
            assert_eq!((result, preserved), ((0, 0), true), "same texture: {same_texture}");
        }
    }

    #[test]
    fn slot_eviction_starts_high_and_stops_low() {
        let (high, low, cap) = (850, 750, 50);
        assert_eq!(slot_plan(false, 800, high, low, cap), (false, 0));
        assert_eq!(slot_plan(false, 850, high, low, cap), (false, 0));
        assert_eq!(slot_plan(false, 900, high, low, cap), (true, 50));
        assert_eq!(slot_plan(false, 860, high, low, cap), (true, 50));
        assert_eq!(slot_plan(true, 800, high, low, cap), (true, 50));
        assert_eq!(slot_plan(true, 770, high, low, cap), (true, 20));
        assert_eq!(slot_plan(true, 750, high, low, cap), (false, 0));
        assert_eq!(slot_plan(false, 840, high, low, cap), (false, 0));
    }

    #[test]
    fn slot_eviction_starts_where_the_queue_says_no_room() {
        let mb = |v: u64| v << 20;
        let (budget, used, free, kept) = (mb(6910), mb(5494), mb(873), mb(115 + 629));
        let line = mb(5272);
        let settings = (85, 75, mb(256));
        let queue = counted_use(used, free, kept);
        assert_eq!(queue, mb(5365));
        assert!(queue >= line, "the queue says no room");
        let (on, _) = slot_plan_for_queue(false, budget, counted_use(used, free, 0), settings, line, false);
        assert!(!on, "without what is kept, eviction stays off");
        let (on, need) = slot_plan_for_queue(false, budget, queue, settings, line, true);
        assert!(on, "counted as the queue counts it, eviction starts");
        assert_eq!(need, mb(256), "capped at a pass's bytes");
    }

    #[test]
    fn slot_eviction_can_open_room_at_the_exact_byte_line() {
        let mb = |n: u64| n << 20;
        let budget = mb(6910);
        let line = room_line_for(budget, Some(50), false, false) - mb(256);
        let settings = (85, 75, mb(256));
        assert_eq!(
            slot_plan_for_queue(false, budget, line, settings, line, false),
            (false, 0),
        );
        assert_eq!(
            slot_plan_for_queue(false, budget, line - 1, settings, line, true),
            (false, 0),
        );
        assert_eq!(
            slot_plan_for_queue(false, budget, line, settings, line, true),
            (true, mb(256)),
        );
        let stop = line - 1 - budget / 100 * 6;
        assert_eq!(
            slot_plan_for_queue(true, budget, stop + mb(32), settings, line, true),
            (true, mb(32)),
        );
        assert_eq!(
            slot_plan_for_queue(true, budget, stop, settings, line, true),
            (false, 0),
        );
    }

    #[test]
    fn the_frame_ring_says_the_frame_at_a_time_back() {
        let ring: std::collections::VecDeque<(u64, u64)> = [(100, 1_000), (114, 2_000), (130, 3_000)].into();
        assert_eq!(frame_at(&ring, 2_500), Some(114));
        assert_eq!(frame_at(&ring, 3_000), Some(130));
        assert_eq!(frame_at(&ring, 999), None, "the ring does not reach back that far");
    }

    #[test]
    fn the_oldest_copies_covering_the_need_go() {
        let copies = vec![(0x300, 30, 10), (0x100, 10, 10), (0x200, 20, 10), (0x400, 40, 10)];
        assert_eq!(oldest_covering(copies.clone(), 15), vec![0x100, 0x200]);
        assert_eq!(oldest_covering(copies.clone(), 10), vec![0x100]);
        assert_eq!(oldest_covering(copies.clone(), 0), Vec::<usize>::new());
        assert_eq!(oldest_covering(copies, 1000), vec![0x100, 0x200, 0x300, 0x400]);
    }

    #[test]
    fn a_slot_seen_by_a_table_after_the_cutoff_is_seen_since() {
        use crate::descriptor::host::seen_since;
        let stamp = |frame: u64| (frame as u32).wrapping_add(1) & 0x7fff_ffff;
        assert!(seen_since(stamp(1_000), 900, 1_010));
        assert!(!seen_since(stamp(900), 900, 1_010), "at the cutoff is not after it");
        assert!(!seen_since(stamp(800), 900, 1_010));
        assert!(!seen_since(0, 900, 1_010), "never seen");
        assert!(seen_since(stamp(1_000) | 1 << 31, 900, 1_010));
        let top = (1u64 << 31) - 3;
        assert!(seen_since(stamp(top + 5), top, top + 10));
        assert!(!seen_since(stamp(top - 1), top, top + 10));
    }

    #[test]
    fn a8_unorm_is_not_in_the_r8_typeless_family() {
        assert_eq!(family(60), 60);
        for f in 61..=64 {
            assert_eq!(family(f), 60);
        }
        assert_eq!(family(65), 65);
        assert_eq!(family(59), 53);
        assert_eq!(family(66), 66);
    }

    type Release = extern "system" fn(This) -> u32;
    type Map = extern "system" fn(This, u32, *const c_void, *mut *mut u8) -> HRESULT;
    type Address = extern "system" fn(This) -> u64;

    const PROPERTIES: HeapProperties = HeapProperties {
        kind: 1,
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 0,
        visible_nodes: 0,
    };

    fn buffer(width: u64) -> ResourceDesc {
        ResourceDesc {
            dimension: BUFFER,
            alignment: 0,
            width,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            format: 0,
            sample_count: 1,
            sample_quality: 0,
            layout: 1,
            flags: 0,
        }
    }

    #[test]
    fn small_unordered_textures_are_made_with_their_views() {
        const MIB: u64 = 1 << 20;
        let with = |d: ResourceDesc, flags: u32| ResourceDesc { flags, ..d };
        let page_table = with(texture(256, 256, 57, 6), 0x4);
        assert!(made_with_view(&page_table, MIB));
        assert!(!made_with_view(&page_table, 0));
        assert!(!made_with_view(&page_table, 170 << 10));
        assert!(made_with_view(&page_table, 175 << 10));
        for flags in [0x1, 0x2, 0x5] {
            assert!(!made_with_view(&with(texture(256, 256, 57, 6), flags), MIB), "flags {flags:#x}");
        }
        assert!(!made_with_view(&texture(256, 256, 57, 6), MIB));
        assert!(!made_with_view(&with(buffer(4096), 0x4), MIB));
        assert!(!made_with_view(&with(texture(2560, 1440, 10, 1), 0x4), MIB));
        assert!(made_with_view(&with(texture(1024, 1024, 71, 1), 0x4), 512 << 10));
        assert!(!made_with_view(&with(texture(1024, 1024, 71, 1), 0x4), (512 << 10) - 1));
        let thin = with(texture(8192, 1, 57, 14), 0x4);
        assert!(!made_with_view(&thin, 24 << 10));
        assert!(made_with_view(&thin, 32 << 10));
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    #[ignore = "requires LEILA_D3D12_WARP=1 and a readback for 256x256f41"]
    fn only_addressable_textures_record_readbacks() {
        use leila_formats::texture::Swizzle;

        assert!(crate::switch::on("LEILA_D3D12_WARP"));
        let adapter = crate::host::warp_adapter().expect("verified D3D12 software adapter");
        let host = crate::host::host().expect("D3D12 software device");
        let (software, active) = unsafe { (adapter.GetDesc().unwrap().AdapterLuid, host.device.GetAdapterLuid()) };
        assert_eq!((active.HighPart, active.LowPart), (software.HighPart, software.LowPart));

        let null = std::ptr::null();
        let storage = vec![0u8; 256 * 256 * 4 + (64 << 10) + 256];
        let base = (storage.as_ptr() as usize).next_multiple_of(64 << 10);
        for (swizzle, bias, remap, records) in [
            (Swizzle::SW_4KB_S, 0, false, true),
            (Swizzle::SW_64KB_R_X, 0, false, true),
            (Swizzle::SW_64KB_R_X, 256, false, false),
            (Swizzle::SW_4KB_S, 0, true, false),
        ] {
            let desc = ResourceDesc { layout: 0x100 | swizzle.0, flags: 4, ..texture(256, 256, 41, 1) };
            let mut title = null;
            assert_eq!(
                create_at_address(null, (base + bias) as u64, &desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut title),
                S_OK
            );
            assert!(crate::texback::wanted(title));
            assert!(host_copy(title).is_some());
            let list = host.new_list().unwrap();
            list.texture_written(title);
            list.texture_written(title);
            if remap {
                let (_, at, size) = title_texture(title).unwrap();
                crate::texback::remapped(at, size);
            }
            list.close();
            assert_eq!(list.has_recorded_work(), records, "swizzle {}, bias {bias}, remap {remap}", swizzle.0);
            drop(list);
            assert_eq!(resource_release(title), 0);
        }
    }

    pub(super) fn texture(width: u64, height: u32, format: u32, mips: u16) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            width,
            height,
            format,
            mip_levels: mips,
            layout: 0,
            ..buffer(0)
        }
    }

    #[test]
    #[cfg(windows)]
    fn xor_layouts_are_addressed_at_a_block_boundary() {
        for (swizzle, bias, addressable) in [(0x105, 0, true), (0x11b, 0, true),
            (0x11b, 256, false), (0x119, 0, true), (0x119, 4096, false)] {
            let desc = ResourceDesc { layout: swizzle, flags: 4, ..texture(256, 256, 41, 1) };
            let bytes = footprint(&desc).unwrap().size as usize;
            let memory = vec![0u8; bytes + 65536 + bias];
            let at = (memory.as_ptr() as usize).next_multiple_of(65536) + bias;
            let mut r = std::ptr::null();
            assert_eq!(create_at_address(std::ptr::null(), at as u64, &desc, 0,
                std::ptr::null(), &PAGEABLE_IIDS[0], &mut r), object::S_OK);
            let destination = title_texture(r).map(|(layout, base, extent)| (layout.addressable(), base, extent));
            assert_eq!(destination, Some((addressable, at, bytes)), "layout {swizzle:#x}, {bias} bytes off");
            assert_eq!(resource_release(r), 0);
        }
    }

    #[test]
    fn a_small_copy_keeps_only_the_small_levels() {
        const BC7: u32 = 98;
        let desc = texture(2048, 2048, BC7, 12);
        let base = small_base(&desc, 256 << 10);
        assert!((3..12).contains(&base), "base {base}");
        assert_eq!(base, base_level(&desc, base), "a level the host can begin at");
        let layout = &texture_layout(&desc).expect("a console layout").planes[0].layout;
        assert!(layout.bytes_from(read_from(layout, base)) <= 256 << 10);
        assert!(small_base(&desc, 64 << 10) >= base, "less room, smaller copy");
        assert_eq!(small_base(&texture(2048, 2048, BC7, 1), 256 << 10), 0);
    }

    fn heap(size: u64) -> This {
        let desc = HeapDesc {
            size,
            properties: PROPERTIES,
            alignment: 0,
            flags: 0,
        };
        let mut heap = std::ptr::null();
        assert_eq!(
            create_heap(std::ptr::null(), &desc, &HEAP_IIDS[0], &mut heap),
            S_OK
        );
        heap
    }

    #[test]
    fn only_resources_at_a_title_address_may_lose_their_memory() {
        let null = std::ptr::null();
        let committed = test_buffer(256);
        assert!(!at_title_address(committed));
        let heap = heap(KIB_64);
        let mut placed = null;
        assert_eq!(create_placed(null, heap, 0, &texture(64, 64, 28, 1), 0, null.cast(), &RESOURCE_IIDS[0], &mut placed), S_OK);
        assert!(!at_title_address(placed));
        let title = vec![0u8; KIB_64 as usize];
        let mut at = null;
        assert_eq!(
            create_at_address(null, title.as_ptr() as u64, &texture(64, 64, 28, 1), 0, null.cast(), &RESOURCE_IIDS[0], &mut at),
            S_OK
        );
        assert!(at_title_address(at));
        assert!(!at_title_address(null));
        for r in [committed, placed, at, heap] {
            slot::<Release>(r, 0x10)(r);
        }
    }

    #[test]
    fn heaps_are_zeroed_aligned_memory() {
        let heap = heap(1 << 20);
        let memory = unsafe { &(*heap.cast::<Heap>()).memory };
        assert_eq!(memory.ptr.as_ptr() as u64 % KIB_64, 0);
        let mut back = std::mem::MaybeUninit::<HeapDesc>::uninit();
        slot::<extern "system" fn(This, *mut HeapDesc)>(heap, 0x40)(heap, back.as_mut_ptr());
        assert_eq!(unsafe { back.assume_init() }.size, 1 << 20);
        assert_eq!(slot::<Release>(heap, 0x10)(heap), 0);

        let bad = HeapDesc {
            size: 1 << 20,
            properties: PROPERTIES,
            alignment: 3,
            flags: 0,
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_heap(std::ptr::null(), &bad, &HEAP_IIDS[0], &mut out),
            E_INVALIDARG
        );
    }

    #[test]
    fn device_setup_heap_properties_and_resources_at_addresses() {
        let device = crate::device::device();
        type Custom =
            extern "system" fn(*mut HeapProperties, This, u32, u32) -> *mut HeapProperties;
        let mut p = PROPERTIES;
        let back = slot::<Custom>(device, 0xd0)(&mut p, device, 1, 2);
        assert_eq!(back, &raw mut p);
        assert_eq!(
            (
                p.kind,
                p.cpu_pages,
                p.pool,
                p.creation_nodes,
                p.visible_nodes
            ),
            (4, 3, 1, 1, 1),
            "upload: custom, write-back, L0"
        );
        slot::<Custom>(device, 0xd0)(&mut p, device, 1, 1);
        assert_eq!(p.cpu_pages, 1, "default: not CPU-visible");

        type At = extern "system" fn(
            This,
            u64,
            *const ResourceDesc,
            u32,
            *const c_void,
            *const Iid,
            *mut This,
        ) -> HRESULT;
        let memory = vec![0u8; 0x1_0000];
        let address = memory.as_ptr() as u64;
        let mut r = std::ptr::null();
        let create = slot::<At>(device, 0x428);
        let desc = buffer(0x1_0000);
        let null = std::ptr::null();
        assert_eq!(
            create(
                device,
                address,
                &desc,
                u32::MAX,
                null,
                &RESOURCE_IIDS[0],
                &mut r
            ),
            0
        );
        assert_eq!(slot::<Address>(r, 0x58)(r), address);
        assert_eq!(slot::<Release>(r, 0x10)(r), 0);
        assert_eq!(memory[0xffff], 0);
        assert_ne!(
            create(device, 0, &desc, u32::MAX, null, &RESOURCE_IIDS[0], &mut r),
            0
        );
    }

    #[test]
    fn sizes_cover_every_mip() {
        let size = |d: &ResourceDesc| footprint(d).map(|i| i.size);
        assert_eq!(size(&buffer(256)), Some(KIB_64));
        let layout = |d: &ResourceDesc| texture_layout(d).unwrap().size;
        let rgba = texture(256, 256, 28, 0);
        assert_eq!(size(&rgba), Some(layout(&rgba).next_multiple_of(4096)));
        let bc7 = footprint(&texture(512, 512, 98, 10));
        let console = AllocationInfo {
            size: 0x56000,
            alignment: 0x1000,
        };
        assert_eq!(bc7, Some(console));
        assert!(layout(&rgba) >= 4 * (256 * 256 * 4) / 3, "every mip");
        assert_eq!(size(&texture(1024, 1024, 71, 1)), Some(512 << 10));
        assert_eq!(size(&texture(16, 16, 66, 1)), None, "1-bit format");
        let linear = ResourceDesc {
            layout: 1,
            ..texture(100, 60, 28, 1)
        };
        assert_eq!(
            texture_layout(&linear).unwrap().planes[0]
                .layout
                .desc
                .swizzle
                .0,
            0
        );
        let display = ResourceDesc {
            layout: 0x10a,
            ..texture(100, 60, 28, 1)
        };
        assert_eq!(
            texture_layout(&display).unwrap().planes[0]
                .layout
                .desc
                .swizzle
                .0,
            10
        );

        let mut info = AllocationInfo {
            size: 0,
            alignment: 0,
        };
        let descs = [buffer(100), texture(256, 256, 28, 0)];
        allocation_info(&mut info, std::ptr::null(), 0, 2, descs.as_ptr());
        assert_eq!(
            info,
            AllocationInfo {
                size: KIB_64 + size(&descs[1]).unwrap(),
                alignment: KIB_64
            }
        );
        allocation_info(&mut info, std::ptr::null(), 0, 1, &texture(1, 1, 999, 1));
        assert_eq!(info.size, u64::MAX);
    }

    #[cfg(windows)]
    #[test]
    fn newer_descriptions_have_the_host_layout() {
        use std::mem::offset_of;
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC1;
        assert_eq!(size_of::<ResourceDesc1>(), size_of::<D3D12_RESOURCE_DESC1>());
        assert_eq!(
            offset_of!(ResourceDesc1, flags),
            offset_of!(D3D12_RESOURCE_DESC1, Flags)
        );
        assert_eq!(
            offset_of!(ResourceDesc1, mip_region),
            offset_of!(D3D12_RESOURCE_DESC1, SamplerFeedbackMipRegion)
        );
    }

    #[test]
    fn newer_descriptions_place_as_the_plain_ones() {
        let newer = |d: ResourceDesc| ResourceDesc1 {
            dimension: d.dimension,
            alignment: d.alignment,
            width: d.width,
            height: d.height,
            depth_or_array_size: d.depth_or_array_size,
            mip_levels: d.mip_levels,
            format: d.format,
            sample_count: d.sample_count,
            sample_quality: d.sample_quality,
            layout: d.layout,
            flags: d.flags,
            mip_region: [0; 3],
        };
        let plain = [buffer(100), texture(256, 256, 28, 0)];
        let descs = plain.map(newer);
        let no_info = AllocationInfo {
            size: 0,
            alignment: 0,
        };
        let (mut want, mut got) = (no_info, no_info);
        allocation_info(&mut want, std::ptr::null(), 0, 2, plain.as_ptr());
        let mut each = [AllocationInfo1 {
            offset: 0,
            alignment: 0,
            size: 0,
        }; 2];
        allocation_info2(&mut got, std::ptr::null(), 0, 2, descs.as_ptr(), each.as_mut_ptr());
        assert_eq!(got, want);
        assert_eq!(each[0].offset, 0);
        assert_eq!(each[1].offset, KIB_64);
        assert_eq!(each[1].size, footprint(&plain[1]).unwrap().size);
    }

    #[test]
    fn upload_footprints_follow_the_pc_rules() {
        let null = std::ptr::null();
        let mut layouts = [NO_FOOTPRINT; 2];
        let (mut rows, mut sizes, mut total) = ([0; 2], [0; 2], 0);
        let mut footprints = |desc: &ResourceDesc, first, count| {
            let (l, r, s) = (layouts.as_mut_ptr(), rows.as_mut_ptr(), sizes.as_mut_ptr());
            copyable_footprints(null, desc, first, count, 0, l, r, s, &mut total);
            (layouts, rows, sizes, total)
        };
        let (l, r, s, t) = footprints(&texture(100, 60, 28, 2), 0, 2);
        assert_eq!((l[0].row_pitch, r[0], s[0]), (512, 60, 400));
        assert_eq!(l[1].offset, (512 * 59 + 400u64).next_multiple_of(512));
        assert_eq!((l[1].width, l[1].height, r[1]), (50, 30, 30));
        assert_eq!(t, l[1].offset + 256 * 29 + 200);
        let (_, r, s, _) = footprints(&texture(64, 64, 71, 1), 0, 1);
        assert_eq!((r[0], s[0]), (16, 128));
        let (_, _, _, t) = footprints(&texture(64, 64, 71, 1), 1, 1);
        assert_eq!(t, u64::MAX, "no second subresource");
    }

    #[test]
    fn upload_footprints_add_the_base_after_placing_bc7_mips() {
        let desc = texture(32, 20, 98, 3);
        for base in [0, 256, 512, 513] {
            let mut layouts = [NO_FOOTPRINT; 3];
            let mut total = 0;
            copyable_footprints(
                std::ptr::null(),
                &desc,
                0,
                3,
                base,
                layouts.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut total,
            );
            assert_eq!(layouts.map(|l| l.offset), [base, base + 1536, base + 2560]);
            assert_eq!(total, 2848);
        }
    }

    #[test]
    fn footprint_size_only_is_independent_of_the_upload_buffer_base() {
        let desc = texture(32, 20, 98, 3);
        let mut total = 0;
        copyable_footprints(
            std::ptr::null(),
            &desc,
            1,
            2,
            256,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut total,
        );
        assert_eq!(total, 1312);
    }

    #[test]
    fn packed_rgb_copy_footprints_keep_whole_horizontal_pairs() {
        for format in [68, 69] {
            let desc = texture(6, 3, format, 3);
            let mut layouts = [NO_FOOTPRINT; 3];
            let (mut rows, mut sizes, mut total) = ([0; 3], [0; 3], 0);
            copyable_footprints(
                std::ptr::null(),
                &desc,
                0,
                3,
                256,
                layouts.as_mut_ptr(),
                rows.as_mut_ptr(),
                sizes.as_mut_ptr(),
                &mut total,
            );
            assert_eq!(layouts.map(|l| (l.width, l.height)), [(6, 3), (4, 1), (2, 1)]);
            assert_eq!(layouts.map(|l| l.offset), [256, 1280, 1792]);
            assert_eq!(rows, [3, 1, 1]);
            assert_eq!(sizes, [12, 8, 4]);
            assert_eq!(total, 1540);
            let odd = PlacedFootprint { width: 3, height: 3, ..layouts[0] };
            assert_eq!(odd.bytes(), Some(520));
            assert_eq!(odd.host_rows().unwrap().1, [768, 8, 3, 256]);

            let chain = texture(2, 13_000, format, 2);
            assert_eq!(footprint(&chain).unwrap().size, 2 * KIB_64);
        }
    }

    #[test]
    fn depth_stencil_footprints_follow_the_pc_plane_order() {
        let expected = [
            (512, 39, 16, 8),
            (4_608, 39, 8, 4),
            (6_656, 39, 16, 8),
            (10_752, 39, 8, 4),
            (12_800, 60, 16, 8),
            (16_896, 60, 8, 4),
            (18_944, 60, 16, 8),
            (23_040, 60, 8, 4),
        ];
        for format in (19..=22).chain(44..=47) {
            let desc = ResourceDesc {
                depth_or_array_size: 2,
                ..texture(16, 8, format, 2)
            };
            let mut layouts = [NO_FOOTPRINT; 8];
            let (mut rows, mut sizes, mut total) = ([0; 8], [0; 8], 0);
            copyable_footprints(
                std::ptr::null(),
                &desc,
                0,
                8,
                512,
                layouts.as_mut_ptr(),
                rows.as_mut_ptr(),
                sizes.as_mut_ptr(),
                &mut total,
            );

            assert_eq!(
                layouts.map(|l| (l.offset, l.format, l.width, l.height)),
                expected,
                "format {format}"
            );
            assert!(
                layouts.iter().all(|l| l.depth == 1 && l.row_pitch == 512),
                "format {format}"
            );
            assert_eq!(rows, [8, 4, 8, 4, 8, 4, 8, 4], "format {format}");
            assert_eq!(sizes, [64, 32, 64, 32, 16, 8, 16, 8], "format {format}");
            assert_eq!(total, 24_072, "format {format}");
            assert!(subresource(&desc, 8).is_none(), "format {format}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn host_texture_oom_cools_down_then_recovers() {
        use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
        use windows::core::Error;

        const CHILD: &str = "LEILA_TEST_HOST_TEXTURE_OOM";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "resource::tests::host_texture_oom_cools_down_then_recovers",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("LEILA_LAZY_TEXTURES", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let new_image = || {
            let null = std::ptr::null();
            let mut image = null;
            assert_eq!(
                create_committed(
                    null,
                    &PROPERTIES,
                    0,
                    &texture(4, 4, 28, 1),
                    0,
                    null.cast(),
                    &RESOURCE_IIDS[0],
                    &mut image
                ),
                S_OK
            );
            Held(image)
        };
        let park_deferred = new_image();
        let deferred = hosted_with(park_deferred.get(), true, |_, _, _, _, _| {
            Err(TextureAllocError::ParkDeferred)
        });
        assert!(deferred.is_err());
        assert!(
            host_waits(park_deferred.get()),
            "a park-deferred texture must stay retryable"
        );
        assert!(
            !crate::residency::upload_refused(),
            "park deferral must not trigger the global OOM upload cooldown"
        );
        let image = new_image();
        let first = hosted_with(image.get(), true, |_, _, _, _, _| {
            Err(TextureAllocError::D3d(Error::from_hresult(E_OUTOFMEMORY)))
        });
        assert!(
            host_waits(image.get()),
            "the temporarily refused texture lost its waiting slots"
        );
        assert!(first.is_err());
        assert!(
            hosted_with(image.get(), true, |_, _, _, _, _| panic!(
                "retried during cooldown"
            ))
            .is_err()
        );
        let stop = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while crate::residency::upload_refused() {
            assert!(std::time::Instant::now() < stop);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if crate::host::host().is_some() {
            let copy = host_copy(image.get()).expect("a later allocation should reach the adapter");
            assert!(std::sync::Arc::ptr_eq(
                &copy,
                &made_copy(image.get()).unwrap()
            ));
            assert!(!host_waits(image.get()));
        }
        let invalid = new_image();
        let rejected = hosted_with(invalid.get(), true, |_, _, _, _, _| {
            Err(TextureAllocError::D3d(Error::from_hresult(E_INVALIDARG)))
        });
        assert!(matches!(rejected, Ok(None)));
        assert!(!host_waits(invalid.get()));
        assert!(matches!(
            hosted_with(invalid.get(), true, |_, _, _, _, _| panic!(
                "retried bad desc"
            )),
            Ok(None)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn readback_regions_preserve_row_and_slice_offsets() {
        let footprint = PlacedFootprint { offset: 512, format: 28, width: 8, height: 5, depth: 4, row_pitch: 256 };
        let (host, bytes, offset, rows) = footprint.readback_region([3, 1, 1], [2, 2, 2]).unwrap();
        assert_eq!((host.width, host.height, host.depth, host.row_pitch), (2, 2, 2, 256));
        assert_eq!((bytes, offset, rows.row, rows.rows, rows.depth), (1024, 2060, 8, 2, 2));
        assert_eq!((rows.pitch, rows.slice_pitch, rows.guest_bytes()), (256, 1280, 1544));
        assert!(footprint.readback_region([7, 0, 0], [2, 1, 1]).is_none());
        assert!(footprint.readback_region([0, 1, 1], [1, 0, 1]).is_none());
        assert!(PlacedFootprint { offset: u64::MAX - 1, ..footprint }.readback_region([0; 3], [1; 3]).is_none());

        let bc1 = PlacedFootprint { offset: 0, format: 71, width: 12, height: 8, depth: 1, row_pitch: 24 };
        let (_, _, offset, rows) = bc1.readback_region([4, 4, 0], [4, 4, 1]).unwrap();
        assert_eq!((offset, rows.row, rows.rows), (32, 8, 1));
        assert!(bc1.readback_region([2, 0, 0], [4, 4, 1]).is_none());
        for logical in 1..=3 {
            let (host, _, _, rows) = bc1.readback_region([0; 3], [logical, logical, 1]).unwrap();
            assert_eq!((host.width, host.height, rows.row, rows.rows), (4, 4, 8, 1));
        }

        let packed = PlacedFootprint { format: 68, width: 5, height: 3, row_pitch: 12, ..bc1 };
        let (_, _, offset, rows) = packed.readback_region([2, 1, 0], [3, 2, 1]).unwrap();
        assert_eq!((offset, rows.row, rows.rows), (16, 8, 2));
    }

    #[cfg(windows)]
    #[test]
    fn buffer_data_reaches_the_host_texture() {
        use windows::Win32::Graphics::Direct3D12::*;
        let Some(host) = crate::host::host() else {
            return;
        };
        let null = std::ptr::null();
        let iid = &RESOURCE_IIDS[0];
        const COPY_DEST: u32 = 0x400;
        let (mut image, mut source) = (null, null);
        let rgba = texture(4, 4, 28, 1);
        assert_eq!(
            create_committed(
                null,
                &PROPERTIES,
                0,
                &rgba,
                COPY_DEST,
                null.cast(),
                iid,
                &mut image
            ),
            S_OK
        );
        assert_eq!(
            create_committed(
                null,
                &PROPERTIES,
                0,
                &buffer(1024),
                0,
                null.cast(),
                iid,
                &mut source
            ),
            S_OK
        );
        let (data, _) = buffer_bytes(source).unwrap();
        let bytes = unsafe { std::slice::from_raw_parts_mut(data, 1024) };
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }

        let queue_iid = guid(
            0x0ec870a6,
            0x5d7e,
            0x4c22,
            [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
        );
        let allocator_iid = guid(
            0x6102dee4,
            0xaf59,
            0x4b09,
            [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
        );
        let list_iid = guid(
            0x5b160d0f,
            0xac1b,
            0x4185,
            [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
        );
        let (mut queue, mut allocator, mut list) = (null, null, null);
        let queue_desc = [0u32; 4];
        assert_eq!(
            crate::queue::create(null, queue_desc.as_ptr().cast(), &queue_iid, &mut queue),
            S_OK
        );
        assert_eq!(
            crate::list::create_allocator(null, 0, &allocator_iid, &mut allocator),
            S_OK
        );
        assert_eq!(
            crate::list::create_list(null, 0, 0, allocator, null, &list_iid, &mut list),
            S_OK
        );

        #[repr(C)]
        struct Location {
            resource: This,
            kind: u32,
            footprint: PlacedFootprint,
        }
        let rows = PlacedFootprint {
            offset: 0,
            format: 28,
            width: 4,
            height: 4,
            depth: 1,
            row_pitch: 256,
        };
        let to = Location {
            resource: image,
            kind: 0,
            footprint: PlacedFootprint { offset: 0, ..rows },
        };
        let from = Location {
            resource: source,
            kind: 1,
            footprint: rows,
        };
        type Copy =
            extern "system" fn(This, *const Location, u32, u32, u32, *const Location, *const u8);
        slot::<Copy>(list, 0x80)(list, &to, 0, 0, 0, &from, null.cast());
        let mut destination = null;
        assert_eq!(create_committed(null, &PROPERTIES, 0, &buffer(2048), 0, null.cast(), iid, &mut destination), S_OK);
        let (output, _) = buffer_bytes(destination).unwrap();
        unsafe { std::ptr::write_bytes(output, 0xa5, 2048) };
        let destination_location = Location { resource: destination, kind: 1, footprint: PlacedFootprint { width: 8, height: 8, ..rows } };
        let source_box = [1u32, 1, 0, 3, 3, 1];
        slot::<Copy>(list, 0x80)(list, &destination_location, 0, 0, 0, &to, source_box.as_ptr().cast());
        slot::<Copy>(list, 0x80)(list, &destination_location, 3, 3, 0, &to, null.cast());
        slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list);
        slot::<extern "system" fn(This, u32, *const This)>(queue, 0x50)(queue, 1, &list);

        let readback_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let readback_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 1024,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut readback: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(
                    &readback_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &readback_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .unwrap();
        }
        let readback = readback.unwrap();
        let host_image = host_resource(image).unwrap();
        let back = host.new_list().unwrap();
        let before = host_transition(image, 0x800);
        assert!(std::sync::Arc::strong_count(&host_copy(image).unwrap()) > 2);
        use windows::core::Interface;
        let out_to = Location {
            resource: readback.as_raw().cast_const().cast(),
            kind: 1,
            footprint: rows,
        };
        let out_from = Location {
            resource: host_image.as_raw().cast_const().cast(),
            kind: 0,
            footprint: to.footprint,
        };
        unsafe {
            if let Some((_, before)) = before {
                crate::barstat::rb(&back.list, &[crate::host::transition(
                    host_image, D3D12_RESOURCE_STATES(before as i32), D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
            back.list.CopyTextureRegion(
                (&raw const out_to).cast(),
                0,
                0,
                0,
                (&raw const out_from).cast(),
                None,
            );
        }
        back.close();
        host.execute(&[&back]);
        let mut mapped = std::ptr::null_mut();
        let read = unsafe {
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: 1024,
                    }),
                    Some(&mut mapped),
                )
                .unwrap();
            std::slice::from_raw_parts(mapped.cast::<u8>(), 1024)
        };
        for row in 0..4 {
            let at = row * 256;
            assert_eq!(read[at..at + 16], bytes[at..at + 16], "row {row}");
        }
        let mut expected = [0xa5; 2048];
        for line in 0..2 {
            let from = (1 + line) * 256 + 4;
            expected[line * 256..line * 256 + 8].copy_from_slice(&bytes[from..from + 8]);
        }
        for line in 0..4 {
            let from = line * 256;
            let to = (3 + line) * 256 + 12;
            expected[to..to + 16].copy_from_slice(&bytes[from..from + 16]);
        }
        let actual = unsafe { std::slice::from_raw_parts(output, 2048) };
        assert_eq!(actual.iter().zip(expected).position(|(a, b)| *a != b), None, "guest readback changed an unrelated byte or lost a copied texel");
        object::release(destination);
    }

    #[cfg(windows)]
    #[test]
    fn a_depth_texture_and_its_twin_copy_into_each_other() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
        let Some(host) = crate::host::host() else {
            return;
        };
        let null = std::ptr::null();
        const DEPTH_WRITE: u32 = 0x10;
        let desc = ResourceDesc {
            flags: 6,
            ..texture(4, 4, 55, 1)
        };
        let mut depth = null;
        assert_eq!(
            create_committed(
                null,
                &PROPERTIES,
                0,
                &desc,
                DEPTH_WRITE,
                null.cast(),
                &RESOURCE_IIDS[0],
                &mut depth
            ),
            S_OK
        );
        let host_depth = host_resource(depth).unwrap();
        let Some(twin) = twin_resource(depth) else {
            return;
        };
        let (d, t) = unsafe { (host_depth.GetDesc(), twin.GetDesc()) };
        assert_eq!((d.Format.0, d.Flags.0), (53, 2));
        assert_eq!((t.Format.0, t.Flags.0), (53, 4));

        let mut pattern = vec![0u8; 1024];
        for row in 0..4 {
            for b in 0..8 {
                pattern[row * 256 + b] = (1 + row * 8 + b) as u8;
            }
        }
        let (upload, data) = host.upload_buffer(2048).unwrap();
        unsafe {
            std::ptr::copy_nonoverlapping(pattern.as_ptr(), data, 1024);
            std::ptr::write_bytes(data.add(1024), 0, 1024);
        }
        let readback_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let readback_desc = D3D12_RESOURCE_DESC {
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
        let mut readback: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(
                    &readback_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &readback_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .unwrap();
        }
        let readback = readback.unwrap();

        let whole = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let rows = |buffer: &ID3D12Resource, offset: u64| D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: offset,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT(53),
                        Width: 4,
                        Height: 4,
                        Depth: 1,
                        RowPitch: 256,
                    },
                },
            },
        };
        let (written, tested, source, dest) = (
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let moved = crate::host::transition;
        let list = host.new_list().unwrap();
        unsafe {
            let l = &list.list;
            crate::barstat::rb(l, &[moved(twin, written, dest), moved(host_depth, tested, dest)]);
            l.CopyTextureRegion(&whole(twin), 0, 0, 0, &rows(&upload, 0), None);
            crate::barstat::rb(l, &[moved(twin, dest, source)]);
            l.CopyResource(host_depth, twin);
            crate::barstat::rb(l, &[moved(twin, source, dest)]);
            l.CopyTextureRegion(&whole(twin), 0, 0, 0, &rows(&upload, 1024), None);
            crate::barstat::rb(l, &[moved(host_depth, dest, source)]);
            l.CopyResource(twin, host_depth);
            crate::barstat::rb(l, &[moved(twin, dest, source)]);
            l.CopyTextureRegion(&rows(&readback, 0), 0, 0, 0, &whole(twin), None);
            crate::barstat::rb(l, &[
                moved(twin, source, written),
                moved(host_depth, source, tested),
            ]);
        }
        list.close();
        host.execute(&[&list]);
        let mut mapped = std::ptr::null_mut();
        let read = unsafe {
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: 1024,
                    }),
                    Some(&mut mapped),
                )
                .unwrap();
            std::slice::from_raw_parts(mapped.cast::<u8>(), 1024)
        };
        for row in 0..4 {
            let at = row * 256;
            assert_eq!(read[at..at + 8], pattern[at..at + 8], "row {row}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_stencil_planes_twin_reaches_the_plane() {
        use std::sync::atomic::Ordering::Relaxed;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
        let Some(host) = crate::host::host() else {
            return;
        };
        let null = std::ptr::null();
        const DEPTH_WRITE: u32 = 0x10;
        let desc = ResourceDesc {
            flags: 6,
            ..texture(4, 4, 45, 1)
        };
        let mut depth = null;
        assert_eq!(
            create_committed(
                null,
                &PROPERTIES,
                0,
                &desc,
                DEPTH_WRITE,
                null.cast(),
                &RESOURCE_IIDS[0],
                &mut depth
            ),
            S_OK
        );
        let host_depth = host_resource(depth).unwrap();
        let Some(twin) = twin_resource(depth) else {
            return;
        };
        let (d, t) = unsafe { (host_depth.GetDesc(), twin.GetDesc()) };
        assert_eq!((d.Format.0, d.Flags.0), (44, 2));
        assert_eq!((t.Format.0, t.Flags.0), (60, 4));

        let mut pattern = vec![0u8; 1024];
        for row in 0..4 {
            for b in 0..4 {
                pattern[row * 256 + b] = (1 + row * 4 + b) as u8;
            }
        }
        let (upload, data) = host.upload_buffer(1024).unwrap();
        unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), data, 1024) };
        let readback_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let readback_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 4096,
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
        let mut readback: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(
                    &readback_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &readback_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .unwrap();
        }
        let readback = readback.unwrap();
        let mut plane = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        unsafe {
            host.device
                .GetCopyableFootprints(&d, 1, 1, 0, Some(&mut plane), None, None, None);
        }
        let pattern_rows = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT(60),
                Width: 4,
                Height: 4,
                Depth: 1,
                RowPitch: 256,
            },
        };

        let whole = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: index,
            },
        };
        let rows = |buffer: &ID3D12Resource, placed: D3D12_PLACED_SUBRESOURCE_FOOTPRINT| {
            D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: placed,
                },
            }
        };
        let (written, source, dest) = (
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let moved = crate::host::transition;

        let fill = host.new_list().unwrap();
        unsafe {
            let l = &fill.list;
            crate::barstat::rb(l, &[moved(twin, written, dest)]);
            l.CopyTextureRegion(&whole(twin, 0), 0, 0, 0, &rows(&upload, pattern_rows), None);
            crate::barstat::rb(l, &[moved(twin, dest, written)]);
        }
        fill.close();
        host.execute(&[&fill]);

        let list = host.new_list().unwrap();
        assert!(list.twin_use(depth, true, true));
        list.twins_written();
        list.close();
        host.execute(&[&list]);

        let state = host_copy(depth).unwrap().state.load(Relaxed);
        let state = D3D12_RESOURCE_STATES(state as i32);
        let back = host.new_list().unwrap();
        unsafe {
            let l = &back.list;
            crate::barstat::rb(l, &[moved(host_depth, state, source)]);
            let (to, from) = (rows(&readback, plane), whole(host_depth, 1));
            l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            crate::barstat::rb(l, &[moved(host_depth, source, state)]);
        }
        back.close();
        host.execute(&[&back]);
        let mut mapped = std::ptr::null_mut();
        let read = unsafe {
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: 4096,
                    }),
                    Some(&mut mapped),
                )
                .unwrap();
            std::slice::from_raw_parts(mapped.cast::<u8>(), 4096)
        };
        let pitch = plane.Footprint.RowPitch as usize;
        for row in 0..4 {
            let (at, from) = (row * pitch, row * 256);
            assert_eq!(read[at..at + 4], pattern[from..from + 4], "row {row}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_depth_planes_twin_is_drawn_into_the_plane() {
        let _ = draw_depth_classes(1);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a D3D12 device and depth-plane twins"]
    fn depth_array_draw_keeps_the_first_slices_view() {
        draw_depth_classes(257).expect("requires a D3D12 device and depth-plane twins");
    }

    #[cfg(windows)]
    fn draw_depth_classes(slices: u16) -> Option<()> {
        use std::sync::atomic::Ordering::Relaxed;
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
        use windows::core::s;
        let host = crate::host::host()?;
        let null = std::ptr::null();
        const DEPTH_WRITE: u32 = 0x10;
        let desc = ResourceDesc {
            flags: 6,
            depth_or_array_size: slices,
            ..texture(4, 4, 118, 1)
        };
        let mut depth = null;
        assert_eq!(
            create_committed(
                null,
                &PROPERTIES,
                0,
                &desc,
                DEPTH_WRITE,
                null.cast(),
                &RESOURCE_IIDS[0],
                &mut depth
            ),
            S_OK
        );
        let _owner = Held(depth);
        let host_depth = host_resource(depth).unwrap();
        let plane = twin_plane_resource(depth)?;
        let (d, t) = unsafe { (host_depth.GetDesc(), plane.GetDesc()) };
        assert_eq!((d.Format.0, d.Flags.0), (44, 2));
        assert_eq!((t.Format.0, t.Flags.0), (53, 4));

        const CLASSES: [u16; 16] = [
            8, 65, 128, 129, 65, 8, 129, 128, 0, 255, 65, 64, 129, 130, 8, 65,
        ];
        let mut pattern = vec![0u8; 2048];
        for (i, class) in CLASSES.into_iter().enumerate() {
            let at = i / 4 * 256 + i % 4 * 2;
            pattern[at..at + 2].copy_from_slice(&class.to_le_bytes());
            pattern[1024 + at..1026 + at].copy_from_slice(&65u16.to_le_bytes());
        }
        let (upload, data) = host.upload_buffer(pattern.len() as u64).unwrap();
        unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), data, pattern.len()) };
        let buffer = |kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: kind,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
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
            let mut made: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut made,
                    )
                    .unwrap();
            }
            made.unwrap()
        };
        let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let target = {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 4,
                Height: 4,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT(61),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut made,
                    )
                    .unwrap();
            }
            made.unwrap()
        };
        let rows_of = |format: i32| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT(format),
                Width: 4,
                Height: 4,
                Depth: 1,
                RowPitch: 256,
            },
        };
        let whole = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let rows = |buffer: &ID3D12Resource, placed: D3D12_PLACED_SUBRESOURCE_FOOTPRINT| {
            D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: placed,
                },
            }
        };
        let (written, source, dest, tested, drawn) = (
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        );
        let moved = crate::host::transition;

        let fill = host.new_list().unwrap();
        unsafe {
            let l = &fill.list;
            crate::barstat::rb(l, &[moved(plane, written, dest)]);
            for slice in 0..u32::from(slices) {
                let mut layer = whole(plane);
                layer.Anonymous.SubresourceIndex = slice;
                let mut footprint = rows_of(53);
                footprint.Offset = if slice == 0 { 0 } else { 1024 };
                l.CopyTextureRegion(&layer, 0, 0, 0, &rows(&upload, footprint), None);
            }
            crate::barstat::rb(l, &[moved(plane, dest, written)]);
        }
        fill.close();
        host.execute(&[&fill]);

        let list = host.new_list().unwrap();
        assert!(list.twin_use(depth, true, true));
        list.twins_written();
        list.close();
        host.execute(&[&list]);

        const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants = 1, b0)"
cbuffer Drawn : register(b0) { uint number; };
[RootSignature(RS)]
float4 corner(uint i : SV_VertexID) : SV_Position {
    float z = float(number) * asfloat(0x37800080);
    return float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, z, 1.0);
}
float4 lit() : SV_Target { return 1.0; }
"#;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).unwrap();
        let ps = crate::host::compile(SOURCE, s!("lit"), s!("ps_5_1")).unwrap();
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].RenderTargetWriteMask = 0xf;
        let mut formats = [DXGI_FORMAT(0); 8];
        formats[0] = DXGI_FORMAT(61);
        let (signature, pipeline) = unsafe {
            let signature: ID3D12RootSignature =
                host.device.CreateRootSignature(0, &vs[..]).unwrap();
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&signature),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blend,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
                    DepthFunc: D3D12_COMPARISON_FUNC_EQUAL,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: formats,
                DSVFormat: DXGI_FORMAT(45),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState =
                host.device.CreateGraphicsPipelineState(&desc).unwrap();
            (signature, pipeline)
        };
        let state = host_copy(depth).unwrap().state.load(Relaxed);
        let state = D3D12_RESOURCE_STATES(state as i32);
        let colour = host.rtv(Some(&target), None);
        let depth_view = host.dsv(
            host_depth,
            Some(&D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: DXGI_FORMAT(45),
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_DSV { ArraySize: 1, ..Default::default() },
                },
                ..Default::default()
            }),
        );
        let back = host.new_list().unwrap();
        unsafe {
            let l = &back.list;
            if state != tested {
                crate::barstat::rb(l, &[moved(host_depth, state, tested)]);
            }
            l.ClearRenderTargetView(colour, &[0.0; 4], None);
            l.SetGraphicsRootSignature(&signature);
            l.SetPipelineState(&pipeline);
            l.OMSetRenderTargets(1, Some(&colour), false, Some(&depth_view));
            l.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: 4.0,
                Height: 4.0,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            l.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: 4,
                bottom: 4,
            }]);
            l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4));
            for class in [65u32, 129] {
                l.SetGraphicsRoot32BitConstant(0, class, 0);
                l.DrawInstanced(3, 1, 0, 0);
            }
            crate::barstat::rb(l, &[moved(&target, drawn, source)]);
            let (to, from) = (rows(&readback, rows_of(61)), whole(&target));
            l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        }
        back.close();
        host.execute(&[&back]);
        let mut mapped = std::ptr::null_mut();
        let read = unsafe {
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: 1024,
                    }),
                    Some(&mut mapped),
                )
                .unwrap();
            std::slice::from_raw_parts(mapped.cast::<u8>(), 1024)
        };
        let coverage: [u8; 16] = std::array::from_fn(|i| read[i / 4 * 256 + i % 4]);
        unsafe { readback.Unmap(0, Some(&D3D12_RANGE::default())) };
        let expected = CLASSES.map(|class| if matches!(class, 65 | 129) { 255 } else { 0 });
        assert_eq!(coverage, expected, "slice zero of {slices}");
        Some(())
    }

    #[test]
    fn committed_and_placed_resources_map_at_their_gpu_address() {
        let null = std::ptr::null();
        let mut committed = null;
        let hr = create_committed(
            null,
            &PROPERTIES,
            0,
            &buffer(256),
            0,
            null.cast(),
            &RESOURCE_IIDS[0],
            &mut committed,
        );
        assert_eq!(hr, S_OK);
        let mut data = std::ptr::null_mut();
        assert_eq!(
            slot::<Map>(committed, 0x40)(committed, 0, null.cast(), &mut data),
            S_OK
        );
        assert_eq!(slot::<Address>(committed, 0x58)(committed), data as u64);
        assert_eq!(unsafe { *data.add(255) }, 0);
        assert_eq!(slot::<Release>(committed, 0x10)(committed), 0);

        let heap = heap(4 * KIB_64);
        let place = |offset, desc: &ResourceDesc, out: &mut This| {
            create_placed(
                null,
                heap,
                offset,
                desc,
                0,
                null.cast(),
                &RESOURCE_IIDS[0],
                out,
            )
        };
        let mut placed = null;
        assert_eq!(place(KIB_64, &buffer(KIB_64), &mut placed), S_OK);
        let base = unsafe { (*heap.cast::<Heap>()).memory.ptr.as_ptr() } as u64;
        assert_eq!(slot::<Address>(placed, 0x58)(placed), base + KIB_64);
        let mut other = null;
        assert_eq!(
            place(4 * KIB_64, &buffer(1), &mut other),
            E_INVALIDARG,
            "past the end"
        );
        assert_eq!(
            place(100, &buffer(1), &mut other),
            E_INVALIDARG,
            "misaligned"
        );
        assert_eq!(slot::<Release>(heap, 0x10)(heap), 1);
        assert_eq!(slot::<Release>(placed, 0x10)(placed), 0);
    }

    #[test]
    fn past_the_soft_budget_idle_copies_go_down_to_it() {
        let gb = 1u64 << 30;
        assert_eq!(soft_keep(6 * gb, 7 * gb, (600_000, u64::MAX)), (600_000, u64::MAX));
        assert_eq!(soft_keep(9 * gb, 7 * gb, (600_000, u64::MAX)), (SOFT_IDLE_MS, 2 * gb));
        assert_eq!(soft_keep(9 * gb, 7 * gb, (1_500, 3 * gb)), (1_500, 3 * gb));
        assert_eq!(soft_keep(9 * gb, 7 * gb, (5_000, gb)), (5_000, 2 * gb));
    }

    #[test]
    fn streamed_out_candidates_are_idle_placed_filled_copies() {
        assert!(streamed_out_candidate(true, true, 7, true, false));
        assert!(!streamed_out_candidate(false, true, 7, true, false));
        assert!(!streamed_out_candidate(true, false, 7, true, false));
        assert!(!streamed_out_candidate(true, true, 7, true, true));
        assert!(!streamed_out_candidate(true, true, 0, true, false));
        assert!(!streamed_out_candidate(true, true, 7, false, false));
    }

    #[test]
    fn texture_floor_scales_with_vram_budget() {
        const GIB: u64 = 1 << 30;
        assert_eq!(texture_floor_bytes(None), 2 * GIB);
        assert_eq!(texture_floor_bytes(Some(4 * GIB)), GIB);
        assert_eq!(texture_floor_bytes(Some(6 * GIB)), 6 * GIB / 4);
        assert_eq!(texture_floor_bytes(Some(8 * GIB)), 2 * GIB);
        assert_eq!(texture_floor_bytes(Some(12 * GIB)), 2 * GIB);
        assert_eq!(texture_floor_bytes(Some(24 * GIB)), 2 * GIB);
        assert_eq!(texture_floor_bytes(Some(32 * GIB)), 2 * GIB);
    }

    #[test]
    fn room_line_follows_the_budget() {
        const MIB: u64 = 1 << 20;
        assert_eq!(line_for(10_600 * MIB), 9_832 * MIB);
        assert_eq!(line_for(24_000 * MIB), 22_800 * MIB);
        assert_eq!(line_for(6_000 * MIB), 6_000 * MIB / 100 * 90);
        assert_eq!(line_for(0), 0);
    }

    fn cut_inputs(headroom_mb: u64, counted_mb: u64) -> CutInputs {
        const MIB: u64 = 1 << 20;
        let budget = 15_209 * MIB;
        let line = line_for(budget) - 256 * MIB;
        CutInputs {
            floor: COMMIT_FLOOR_MB * MIB,
            counted_in_commit: true,
            headroom: headroom_mb * MIB,
            counted: counted_mb * MIB,
            line,
            slack: budget / 50,
            most: (budget / 4).min(line - texture_floor_bytes(Some(budget))),
            holes: 64 * MIB,
        }
    }

    #[test]
    fn the_line_is_not_cut_when_off_or_when_the_card_is_not_in_the_commit() {
        let mut off = cut_inputs(500, 14_000);
        off.floor = 0;
        assert_eq!(next_cut(768 << 20, off), 0);
        let mut not_counted = cut_inputs(500, 14_000);
        not_counted.counted_in_commit = false;
        assert_eq!(next_cut(768 << 20, not_counted), 0);
        assert_eq!(next_cut(0, cut_inputs(6_000, 14_000)), 0);
        assert_eq!(next_cut(0, cut_inputs(4_500, 14_000)), 0);
    }

    #[test]
    fn short_of_commit_the_line_comes_down_a_step() {
        const MIB: u64 = 1 << 20;
        assert_eq!(next_cut(0, cut_inputs(1_500, 13_900)), CUT_DOWN_STEP);
        assert_eq!(next_cut(0, cut_inputs(3_996, 13_900)), 100 * MIB);
        let t = cut_inputs(1_700, 0);
        assert_eq!(next_cut(CUT_DOWN_STEP, t), 2 * CUT_DOWN_STEP);
    }

    #[test]
    fn the_line_waits_for_the_card_and_for_blocks_to_go() {
        let cut = CUT_DOWN_STEP;
        let t = cut_inputs(1_500, 14_300);
        assert!(t.counted > t.line - cut + t.slack);
        assert_eq!(next_cut(cut, t), cut);
        let mut t = cut_inputs(1_500, 0);
        t.counted = t.line - cut;
        assert_eq!(next_cut(cut, t), 2 * cut);
        t.holes = CUT_HOLES;
        assert_eq!(next_cut(cut, t), cut);
    }

    #[test]
    fn the_cut_stops_at_its_most() {
        let t = cut_inputs(100, 0);
        assert_eq!(next_cut(t.most - (64 << 20), t), t.most);
        assert_eq!(next_cut(t.most, t), t.most);
        assert_eq!(next_cut(t.most + (1 << 30), cut_inputs(4_200, 0)), t.most);
        assert!(t.line - t.most >= texture_floor_bytes(Some(15_209 << 20)));
        assert_eq!(t.most, (15_209u64 << 20) / 4);
    }

    #[test]
    fn with_room_again_the_line_goes_back_up_slowly() {
        let cut = 3 * CUT_DOWN_STEP;
        assert_eq!(next_cut(cut, cut_inputs(4_600, 13_000)), cut);
        assert_eq!(next_cut(cut, cut_inputs(5_200, 13_000)), cut - CUT_UP_STEP);
        assert_eq!(next_cut(CUT_UP_STEP / 2, cut_inputs(9_000, 13_000)), 0);
    }

    #[test]
    fn a_walk_settles_at_the_floor_or_stops_at_holes() {
        const MIB: u64 = 1 << 20;
        for blocks_go in [true, false] {
            let start = cut_inputs(1_200, 0);
            let mut counted = start.line;
            let mut cut = 0u64;
            for _ in 0..120 {
                let mut t = start;
                let went = start.line - counted;
                t.counted = counted;
                t.headroom = if blocks_go { start.headroom + went } else { start.headroom };
                t.holes = if blocks_go { 0 } else { went };
                cut = next_cut(cut, t);
                counted = counted.min(start.line - cut);
            }
            let went = start.line - counted;
            if blocks_go {
                assert_eq!(cut, 2_896 * MIB, "what was short");
                assert_eq!(start.headroom + went, start.floor);
            } else {
                assert_eq!(cut, CUT_HOLES, "holes: two steps");
            }
        }
    }

    #[test]
    fn copies_stop_at_the_texture_line() {
        const MIB: u64 = 1 << 20;
        let budget = 6_934 * MIB;
        let line = line_for(budget);
        assert_eq!(line, budget / 100 * 90);
        assert!(under_line(line, 5_000 * MIB, 256 * MIB));
        assert!(under_line(line, line - 64 * MIB, 64 * MIB));
        assert!(!under_line(line, line - 64 * MIB, 64 * MIB + 1));
        assert!(!under_line(line, 6_500 * MIB, 64 * MIB));
        let line = line_for(14_000 * MIB);
        assert_eq!(line, 13_232 * MIB);
        assert!(under_line(line, 8_000 * MIB, 768 * MIB));
        assert!(under_line(line, 12_000 * MIB, 256 * MIB));
        assert!(!under_line(line, 13_300 * MIB, 64 * MIB));
        assert!(!under_line(0, 0, 1));
    }

    #[test]
    fn unsupported_frame_generation_uses_the_conservative_texture_limit() {
        const MIB: u64 = 1 << 20;
        let budget = 5_221 * MIB;
        assert_eq!(room_line_for(budget, Some(86), true, false), budget / 100 * 80);
        assert_eq!(room_line_for(budget, Some(86), true, true), budget / 100 * 86);
        assert_eq!(room_line_for(budget, Some(86), false, false), budget / 100 * 86);
    }

    #[test]
    fn room_for_targets_is_given_up_once_they_settle() {
        const MIB: u64 = 1 << 20;
        let most = 3072 * MIB;
        assert_eq!(targets_kept(most, 652 * MIB, 300_000, 20_000), 2420 * MIB);
        assert_eq!(targets_kept(most, 1185 * MIB, 25_000, 20_000), 0);
        assert_eq!(targets_kept(most, 2083 * MIB, 5_000, 20_000), 989 * MIB);
        assert_eq!(targets_kept(most, 2432 * MIB, 20_000, 20_000), 0);
        assert_eq!(targets_kept(most, 1402 * MIB, 60_000, 20_000), 0);
        assert_eq!(targets_kept(most, 1402 * MIB, 5_000, 20_000), 1670 * MIB);
        assert_eq!(targets_kept(most, 2432 * MIB, 600_000, 0), 640 * MIB);

        assert_eq!(targets_seen(2000 * MIB, 1_000, 2050 * MIB, 9_000), (2000 * MIB, 1_000));
        assert_eq!(targets_seen(2000 * MIB, 1_000, 2064 * MIB, 9_000), (2064 * MIB, 9_000));
        let (last, since) = targets_seen(2400 * MIB, 1_000, 1000 * MIB, 9_000);
        assert_eq!((last, since), (1000 * MIB, 1_000));
        assert_eq!(targets_seen(last, since, 2400 * MIB, 30_000), (2400 * MIB, 30_000));
    }

    #[test]
    fn room_for_targets_follows_their_peak() {
        const MIB: u64 = 1 << 20;
        let most = 3072 * MIB;
        assert_eq!(targets_kept_from_peak(most, 390 * MIB, 390 * MIB), 195 * MIB);
        assert_eq!(targets_kept_from_peak(most, 650 * MIB, 650 * MIB), 325 * MIB);
        assert_eq!(targets_kept_from_peak(most, 2900 * MIB, 2900 * MIB), 172 * MIB);
        assert_eq!(targets_kept_from_peak(most, 0, 2900 * MIB), most);
        assert_eq!(targets_kept_from_peak(most, 0, 0), 256 * MIB);
    }

    #[cfg(windows)]
    #[test]
    fn a_placed_texture_is_kept_from_the_level_viewed() {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        if crate::host::host().is_none() || !held_only() {
            return;
        }
        let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = placed_bytes(&desc).unwrap();
        let part = placed_bytes_from(&desc, 2).unwrap();
        assert!(part * 8 < whole, "{part} of {whole}");
        assert_eq!(placed_bytes_from(&desc, 0), Some(whole));
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        let texture = texture_at(at as u64, &desc).unwrap();
        want_level(texture, 2);
        let copy = host_copy(texture).unwrap();
        let d = unsafe { copy.texture.GetDesc() };
        assert_eq!((copy.base, d.Width, d.Height, d.MipLevels), (2, 64, 64, 7));
        want_level(texture, 5);
        assert_eq!(host_copy(texture).unwrap().serial, copy.serial);
        want_level(texture, 0);
        let more = host_copy(texture).unwrap();
        let d = unsafe { more.texture.GetDesc() };
        assert_eq!((more.base, d.Width, d.MipLevels), (0, 256, 9));
        assert!(more.serial != copy.serial && more.grown.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn first_upload_decision_lets_settled_targets_stop_vetoing_faces() {
        const MIB: u64 = 1 << 20;
        let budget = 6794 * MIB;
        let used = 5842 * MIB;
        let blocks = 539 * MIB;
        let buffers = 149 * MIB;
        let targets = 0;
        let counted = used.saturating_sub(blocks) + buffers + targets;
        let filled = 5023 * MIB;
        let reserve = 12 * MIB;
        let ceiling = super::room_line(budget).saturating_add(128 * MIB).min(budget / 100 * 80);
        assert!(filled + reserve < ceiling, "{filled} + {reserve} >= {ceiling}");
        assert!(counted + reserve < budget, "{counted} + {reserve} >= {budget}");
        assert_eq!(
            super::first_upload_decision(
                Some([budget, used, blocks, buffers]),
                reserve,
                false,
                false,
                128,
                filled,
                counted,
                blocks,
                blocks
            ),
            super::FirstUpload::Allow
        );
    }

    #[test]
    fn settled_targets_were_the_whole_card_veto_in_the_fresh_retest() {
        const MIB: u64 = 1 << 20;
        let budget = 6729 * MIB;
        let used = 5717 * MIB;
        let blocks = 468 * MIB;
        let buffers = 158 * MIB;
        let filled = 1707 * MIB;
        let reserve = MIB;
        let old_targets = 1532 * MIB;
        let counted_old = used - blocks + buffers + old_targets;
        let counted_new = used - blocks + buffers + super::targets_kept(
            3072 * MIB,
            1402 * MIB,
            60_000,
            20_000,
        );
        assert!(counted_old >= budget, "{counted_old} < {budget}");
        assert!(counted_new < budget, "{counted_new} >= {budget}");
        assert_eq!(
            super::first_upload_decision(
                Some([budget, used, blocks, buffers]),
                reserve,
                false,
                false,
                128,
                filled,
                counted_old,
                blocks,
                blocks
            ),
            super::FirstUpload::Allow
        );
        assert_eq!(
            super::first_upload_decision(
                Some([budget, used, blocks, buffers]),
                reserve,
                false,
                false,
                128,
                filled,
                counted_new,
                blocks,
                blocks
            ),
            super::FirstUpload::Allow
        );
        let big = blocks + (budget - used) + 1;
        assert!(big > blocks && used + (big - blocks) >= budget);
        assert_eq!(
            super::first_upload_decision(
                Some([budget, used, blocks, buffers]),
                big,
                false,
                false,
                128,
                filled,
                counted_new,
                blocks,
                blocks
            ),
            super::FirstUpload::WholeCard
        );
    }

    #[test]
    fn a_full_card_with_free_texture_blocks_still_admits_faces() {
        const MIB: u64 = 1 << 20;
        let budget = 7070 * MIB;
        let used = 7743 * MIB;
        let free_blocks = 893 * MIB;
        let buffers = 59 * MIB;
        let targets = 407 * MIB;
        let filled = 1922 * MIB;
        let reserve = MIB;
        let counted = used - free_blocks + buffers + targets;
        assert!(used >= budget && free_blocks >= reserve);
        assert_eq!(
            super::first_upload_decision(
                Some([budget, used, 0, 0]),
                reserve,
                false,
                false,
                128,
                filled,
                counted,
                free_blocks,
                free_blocks
            ),
            super::FirstUpload::Allow
        );
        let cap = super::first_upload_headroom_from(
            Some([budget, used, 0, 0]),
            128,
            filled,
            free_blocks,
        );
        assert_eq!(cap, free_blocks);
    }

    #[test]
    fn an_over_budget_card_refuses_faces_with_no_free_range_for_them() {
        const MIB: u64 = 1 << 20;
        let budget = 14767 * MIB;
        let used = 17043 * MIB;
        let free_blocks = 16 * MIB;
        let filled = 9708 * MIB;
        let reserve = 256 << 10;
        let decide = |widest| {
            super::first_upload_decision(
                Some([budget, used, 0, 0]),
                reserve,
                false,
                false,
                128,
                filled,
                0,
                free_blocks,
                widest,
            )
        };
        assert_eq!(decide(64 << 10), super::FirstUpload::WholeCard);
        assert_eq!(decide(reserve), super::FirstUpload::Allow);
    }

    #[test]
    fn first_upload_window_uses_the_hard_ceiling_headroom_from_the_retest() {
        const MIB: u64 = 1 << 20;
        let budget = 7029 * MIB;
        let used = 6072 * MIB;
        let filled = 1831 * MIB;
        assert_eq!(
            super::first_upload_headroom_from(Some([budget, used, 0, 0]), 128, filled, 0),
            957 * MIB - 1
        );
        const { assert!(128 * MIB * 7 < 957 * MIB) };
    }

    #[test]
    fn first_upload_cost_is_counted_once_at_the_card_budget_boundary() {
        const MIB: u64 = 1 << 20;
        let budget = 4096 * MIB;
        let memory = Some([budget, budget - 1, 0, 0]);
        let free = 10 * MIB;
        let filled = 100 * MIB;
        let decide = |bytes, widest| {
            super::first_upload_decision(memory, bytes, false, false, 128, filled, 0, free, widest)
        };
        assert_eq!(decide(free, free), super::FirstUpload::Allow);
        assert_eq!(decide(free + 1, free), super::FirstUpload::WholeCard);
        let cap = super::first_upload_headroom_from(memory, 128, filled, free);
        assert_eq!(cap, free, "the pass still has to charge the accepted upload");
    }

    #[test]
    fn first_upload_decision_names_the_bound_that_refused_it() {
        const MIB: u64 = 1 << 20;
        let budget = 7051 * MIB;
        let memory = Some([budget, 6172 * MIB, 539 * MIB, 149 * MIB]);
        let ceiling = super::room_line(budget).saturating_add(128 * MIB).min(budget / 100 * 80);
        assert_eq!(
            super::first_upload_decision(memory, 0, false, true, 128, 0, 0, 0, 0),
            super::FirstUpload::ExplicitBudget
        );
        assert_eq!(
            super::first_upload_decision(None, 0, false, false, 128, 0, 0, 0, 0),
            super::FirstUpload::NoMemory
        );
        assert_eq!(
            super::first_upload_decision(memory, 0, false, false, 0, 0, 0, 0, 0),
            super::FirstUpload::AllowanceOff
        );
        assert_eq!(
            super::first_upload_decision(memory, 0, false, false, 128, ceiling, 0, 0, 0),
            super::FirstUpload::FilledCeiling
        );
        assert_eq!(
            super::first_upload_decision(memory, 880 * MIB, false, false, 128, 0, 0, 0, 0),
            super::FirstUpload::WholeCard
        );
        assert_eq!(
            super::first_upload_decision(memory, 0, true, false, 128, ceiling, budget, 0, 0),
            super::FirstUpload::Allow
        );
    }

    #[cfg(windows)]
    #[test]
    fn an_alias_source_is_held_after_the_title_releases_it() {
        use std::sync::atomic::Ordering::Relaxed;

        struct ResourceGuard(This);
        impl ResourceGuard {
            fn release_now(&mut self) -> u32 {
                let ptr = std::mem::replace(&mut self.0, std::ptr::null());
                if ptr.is_null() { 0 } else { resource_release(ptr) }
            }
        }
        impl Drop for ResourceGuard {
            fn drop(&mut self) {
                let _ = self.release_now();
            }
        }

        let Some(_host) = crate::host::host() else {
            return;
        };
        let null = std::ptr::null();
        let mut raw_source = null;
        let mut raw_view = null;
        let source_desc = ResourceDesc {
            flags: 4,
            ..texture(4, 4, 42, 1)
        };
        assert_eq!(
            create_committed(null, &PROPERTIES, 0, &source_desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut raw_source),
            S_OK
        );
        let mut source = ResourceGuard(raw_source);
        assert_eq!(
            create_at_address(null, resource(source.0).data() as u64, &texture(4, 4, 67, 1), 0, null.cast(), &RESOURCE_IIDS[0], &mut raw_view),
            S_OK
        );
        let mut view = ResourceGuard(raw_view);
        resource(view.0).host.placed.store(true, Relaxed);
        assert!(is_aliased(view.0), "the lookup alone finds it too");
        let held = alias_of(view.0).expect("an alias source");
        assert_eq!(held.get(), source.0);
        let source_addr = source.0 as usize;
        assert_eq!(source.release_now(), 1);
        assert!(is_aliased(view.0), "the pinned source is still live");
        assert!(host_resource(held.get()).is_some(), "a held source is still copyable");
        assert!(textures().contains(&source_addr), "the held source is not freed");
        drop(held);
        assert!(!textures().contains(&source_addr), "the last reference frees it");
        assert!(!is_aliased(view.0));
        assert!(alias_of(view.0).is_none());
        assert_eq!(view.release_now(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn is_aliased_ignores_dying_target_with_zero_refcount() {
        use std::sync::atomic::Ordering::Relaxed;

        struct ResourceGuard(This);
        impl ResourceGuard {
            fn release_now(&mut self) -> u32 {
                let ptr = std::mem::replace(&mut self.0, std::ptr::null());
                if ptr.is_null() { 0 } else { resource_release(ptr) }
            }
        }
        impl Drop for ResourceGuard {
            fn drop(&mut self) {
                let _ = self.release_now();
            }
        }

        struct RefRestore(This);
        impl Drop for RefRestore {
            fn drop(&mut self) {
                crate::object::add_ref(self.0);
            }
        }

        let null = std::ptr::null();
        let mut raw_source = null;
        let mut raw_view = null;
        let source_desc = ResourceDesc {
            flags: 4,
            ..texture(4, 4, 42, 1)
        };
        assert_eq!(
            create_committed(null, &PROPERTIES, 0, &source_desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut raw_source),
            S_OK
        );
        let mut source = ResourceGuard(raw_source);
        assert_eq!(
            create_at_address(null, resource(source.0).data() as u64, &texture(4, 4, 67, 1), 0, null.cast(), &RESOURCE_IIDS[0], &mut raw_view),
            S_OK
        );
        let mut view = ResourceGuard(raw_view);
        resource(view.0).host.placed.store(true, Relaxed);
        assert!(is_aliased(view.0));
        {
            assert_eq!(crate::object::release(source.0), 0);
            let _restore = RefRestore(source.0);
            assert!(!is_aliased(view.0), "dying target must not appear aliased");
            assert!(alias_of(view.0).is_none(), "dying target must not be pinned");
        }
        assert!(is_aliased(view.0));
        assert_eq!(source.release_now(), 0);
        assert_eq!(view.release_now(), 0);
    }

    #[test]
    fn a_target_with_a_newer_one_at_its_memory_is_superseded() {
        use std::sync::atomic::Ordering::Relaxed;

        let Some(_host) = crate::host::host() else {
            return;
        };
        let null = std::ptr::null();
        let target = ResourceDesc { flags: 4, ..texture(4, 4, 28, 1) };
        assert!(!fills(&target));
        let [made, released] = TARGET_TEXTURES.each_ref().map(|n| n.load(Relaxed));
        let (mut older, mut newer) = (null, null);
        assert_eq!(
            create_committed(null, &PROPERTIES, 0, &target, 0, null.cast(), &RESOURCE_IIDS[0], &mut older),
            S_OK
        );
        let at = resource(older).data() as u64;
        assert_eq!(
            create_at_address(null, at, &target, 0, null.cast(), &RESOURCE_IIDS[0], &mut newer),
            S_OK
        );
        let newest = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(superseded(&newest, older as usize, at), "the older one");
        assert!(!superseded(&newest, newer as usize, at), "the newest one");
        assert!(!superseded(&newest, older as usize, at + 4096), "no target there");
        assert!(TARGET_TEXTURES[0].load(Relaxed) >= made + 2);
        resource_release(newer);
        resource_release(older);
        assert!(TARGET_TEXTURES[1].load(Relaxed) >= released + 2);
    }

    #[test]
    fn texture_bytes_sizes_textures_and_skips_buffers_and_null() {
        let null = std::ptr::null();
        assert_eq!(texture_bytes(null), None, "null resource has no texture footprint");

        let tex_desc = texture(64, 64, 28, 1);
        let expected = footprint(&tex_desc).map(|f| f.size);
        assert!(expected.is_some_and(|n| n >= 64 * 64 * 4));
        let mut tex = null;
        assert_eq!(
            create_committed(null, &PROPERTIES, 0, &tex_desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut tex),
            S_OK
        );
        assert_eq!(texture_bytes(tex), expected);
        resource_release(tex);

        let buf_desc = ResourceDesc { dimension: BUFFER, width: 4096, height: 1, depth_or_array_size: 1, mip_levels: 1, ..tex_desc };
        let mut buf = null;
        assert_eq!(
            create_committed(null, &PROPERTIES, 0, &buf_desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut buf),
            S_OK
        );
        assert_eq!(texture_bytes(buf), None, "buffers must not report a texture footprint");
        resource_release(buf);
    }

    #[test]
    fn idle_sweep_policy_keeps_vram_eviction_active_under_host_pressure() {
        assert_eq!(idle_sweep_policy(None, (600_000, u64::MAX)), (600_000, u64::MAX, false));

        assert_eq!(idle_sweep_policy(Some(1_000), (600_000, u64::MAX)), (1_000, u64::MAX, true));
        assert_eq!(idle_sweep_policy(Some(5_000), (600_000, u64::MAX)), (5_000, u64::MAX, true));

        assert_eq!(idle_sweep_policy(Some(1_000), (0, 256 << 20)), (0, 256 << 20, false));
        assert_eq!(idle_sweep_policy(Some(5_000), (5_000, 128 << 20)), (5_000, 128 << 20, false));

        assert_eq!(idle_sweep_policy(Some(1_000), (5_000, u64::MAX)), (5_000, u64::MAX, false));
        assert_eq!(idle_sweep_policy(Some(5_000), (1_000, u64::MAX)), (1_000, u64::MAX, false));
    }

    #[cfg(windows)]
    #[test]
    fn parkable_textures_are_those_the_texture_pool_places() {
        let (_, mut d) = readback_test_descriptions();
        d.flags = 0;
        d.mip_levels = 9;
        let laid_out = texture_layout(&d).is_some_and(|t| !t.planes[0].layout.desc.swizzle.xor());
        assert_eq!(parkable(&d, false, false), laid_out);
        assert!(!parkable(&d, true, false));
        assert!(!parkable(&d, false, true));
        let mut multi = d;
        multi.sample_count = 4;
        assert!(!parkable(&multi, false, false));
        for flags in [1, 2, 4] {
            let mut written = d;
            written.flags = flags;
            assert!(!parkable(&written, false, false), "flags {flags}");
        }
        let mut buffer = d;
        buffer.dimension = BUFFER;
        assert!(!parkable(&buffer, false, false));
    }

    #[test]
    fn real_budget_blocks_near_or_over_vram_budget() {
        const MIB: u64 = 1 << 20;
        let budget = 11_013 * MIB;
        let just_under = budget - super::REAL_MARGIN - 1;
        let at_margin = budget - super::REAL_MARGIN;
        assert!(!super::real_budget_blocks(true, budget, just_under));
        assert!(!super::real_budget_blocks(true, budget, 9_500 * MIB));
        assert!(super::room_allowed(true, budget, just_under, true));
        assert!(super::room_allowed(true, budget, just_under, false));
        assert!(super::real_budget_blocks(true, budget, at_margin));
        assert!(!super::room_allowed(true, budget, at_margin, true));
        assert!(super::room_allowed(true, budget, at_margin, false));
        assert!(super::real_budget_blocks(true, budget, 11_350 * MIB));
        assert!(!super::room_allowed(true, budget, 11_350 * MIB, true));
        assert!(super::room_allowed(true, budget, 11_350 * MIB, false));
        assert!(!super::real_budget_blocks(false, budget, 11_350 * MIB));
        assert!(!super::room_allowed(false, budget, 11_350 * MIB, false));
        assert!(super::real_budget_blocks(true, u64::MAX, u64::MAX - 1));
        assert!(super::real_budget_blocks(true, 0, 0));
    }

    #[cfg(windows)]
    #[test]
    fn a_texture_asked_for_without_memory_is_not_cut_from_a_block() {
        use windows::Win32::Graphics::Direct3D12::*;
        let Some(host) = crate::host::host() else {
            return;
        };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        let asked = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
        };
        if asked.is_err() || options.TiledResourcesTier.0 < 2 {
            return;
        }
        const LEVELS: u16 = 11;
        let desc = texture(1024, 1024, 98, LEVELS);
        assert!(fills(&desc));
        let reserved = host_texture_as(&desc, 0, std::ptr::null(), true, None).expect("a reserved texture").0;
        assert!(
            crate::tiles::Tiled::make(&host.device, &reserved, u32::from(LEVELS)).is_some(),
            "the card cuts a reserved texture into tiles; one placed in a block has none"
        );
    }

    #[cfg(windows)]
    #[test]
    fn dead_rt_reclaimable_policy_matrix() {
        assert!(!dead_rt_reclaimable(false, false, false, false));
        assert!(!dead_rt_reclaimable(false, false, true, true));
        assert!(!dead_rt_reclaimable(false, true, false, false));
        assert!(dead_rt_reclaimable(false, true, false, true));
        assert!(!dead_rt_reclaimable(true, false, false, true));
        assert!(dead_rt_reclaimable(true, false, true, true));
        assert!(dead_rt_reclaimable(true, true, false, true));
    }

    #[cfg(windows)]
    #[test]
    fn reclaim_dead_render_targets_frees_idle_superseded_and_keeps_newest_and_recent() {
        use std::sync::atomic::Ordering::Relaxed;

        let Some(_host) = crate::host::host() else {
            return;
        };
        let null = std::ptr::null();
        let target = ResourceDesc { flags: 4, ..texture(64, 64, 28, 1) };
        let (mut older_idle, mut older_recent, mut newer) = (null, null, null);
        assert_eq!(
            create_committed(null, &PROPERTIES, 0, &target, 0, null.cast(), &RESOURCE_IIDS[0], &mut older_idle),
            S_OK
        );
        let at = resource(older_idle).data() as u64;
        assert_eq!(
            create_at_address(null, at, &target, 0, null.cast(), &RESOURCE_IIDS[0], &mut older_recent),
            S_OK
        );
        assert_eq!(
            create_at_address(null, at, &target, 0, null.cast(), &RESOURCE_IIDS[0], &mut newer),
            S_OK
        );

        assert!(hosted(older_idle, true).is_some());
        assert!(hosted(older_recent, true).is_some());
        assert!(hosted(newer, true).is_some());

        while (crate::host::moment() & 0xffff_ffff) < 2 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let now = crate::host::moment();
        let old_stamp = 1u64;
        let fresh_stamp = now.saturating_add(100);
        assert!(crate::host::long_ago(old_stamp, 100, 0));
        assert!(!crate::host::long_ago(fresh_stamp, 100, 0));

        resource(older_idle).host.used.store(old_stamp, Relaxed);
        resource(newer).host.used.store(old_stamp, Relaxed);
        resource(older_recent).host.used.store(fresh_stamp, Relaxed);

        let (_, superseded_count, _, freed_bytes) =
            reclaim_dead_render_targets_with(crate::host::now_ms(), 100, UNMAPPED_IDLE_MS, 0);
        assert!(superseded_count >= 1, "idle superseded RT should be reclaimed");
        assert!(freed_bytes > 0);
        assert!(
            resource(older_idle).host.made.lock().unwrap_or_else(|e| e.into_inner()).is_none(),
            "idle superseded RT host copy must be freed"
        );
        assert!(
            resource(older_recent).host.made.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
            "recently used superseded RT must stay until idle window elapses"
        );
        assert!(
            resource(newer).host.made.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
            "newest RT at the address must not be reclaimed while mapped"
        );

        resource_release(newer);
        resource_release(older_recent);
        resource_release(older_idle);
    }

    #[cfg(windows)]
    #[test]
    fn evict_dead_rt_slots_guards_expected_raw_and_unpins_matching_slot() {
        let Some(_host) = crate::host::host() else {
            return;
        };
        let null = std::ptr::null();
        let target = ResourceDesc { flags: 4, ..texture(64, 64, 28, 1) };
        let mut rt = null;
        assert_eq!(
            create_committed(null, &PROPERTIES, 0, &target, 0, null.cast(), &RESOURCE_IIDS[0], &mut rt),
            S_OK
        );
        let copy = host_copy(rt).expect("host copy for RT");
        let raw = windows::core::Interface::as_raw(&copy.texture) as usize;
        drop(copy);

        let (h, start) = crate::descriptor::test_view_heap(16);
        let heap_at = h as usize;
        crate::descriptor::create_srv(null, rt, std::ptr::null(), start);
        let host_heap = crate::descriptor::heap(h).host().expect("host view heap");
        assert!(host_heap.mirror(0, start, true).is_some(), "slot 0 mirrored");
        assert!(host_heap.made(0), "slot 0 must be made before eviction");

        let mut raws = std::collections::HashMap::new();
        raws.insert(raw, rt as usize);
        let found = crate::descriptor::evictable_dead_rt_slots(&raws, 100, 10);
        assert_eq!(found.get(&(rt as usize)).map(Vec::as_slice), Some([(heap_at, 0u32)].as_slice()));

        assert_eq!(
            crate::descriptor::evict_dead_rt_slots(rt as usize, raw.wrapping_add(0x100), &[(heap_at, 0)]),
            (0, false)
        );
        assert!(host_heap.made(0), "mismatched expected_raw must not evict live slot");

        assert_eq!(
            crate::descriptor::evict_dead_rt_slots(rt as usize, raw, &[(heap_at, 0)]),
            (1, false)
        );
        assert!(!host_heap.made(0), "matching expected_raw must clear slot 0");

        crate::descriptor::test_release_heap(h);
        resource_release(rt);
    }

    #[test]
    fn slot_evict_backoff_slows_empty_passes() {
        assert_eq!(slot_evict_backoff_ms(0, false), 15_000);
        assert_eq!(slot_evict_backoff_ms(0, true), 15_000);
        assert_eq!(slot_evict_backoff_ms(10, true), 2_000);
        assert_eq!(slot_evict_backoff_ms(10, false), 5_000);
    }

    #[test]
    fn allocation_info_preserves_sub_64k_alignments() {
        type GetInfo = extern "system" fn(
            *mut AllocationInfo,
            This,
            u32,
            u32,
            *const ResourceDesc,
        ) -> *mut AllocationInfo;
        type GetInfo2 = extern "system" fn(
            *mut AllocationInfo,
            This,
            u32,
            u32,
            *const ResourceDesc1,
            *mut AllocationInfo1,
        ) -> *mut AllocationInfo;

        let device = crate::device::device();
        let get_info = slot::<GetInfo>(device, 0xc8);
        let get_info2 = slot::<GetInfo2>(device, 0x360);
        let invalid = AllocationInfo {
            size: u64::MAX,
            alignment: 0,
        };
        let invalid_each = AllocationInfo1 {
            offset: u64::MAX,
            alignment: 0,
            size: u64::MAX,
        };
        let wrap1 = |d: ResourceDesc| ResourceDesc1 {
            dimension: d.dimension,
            alignment: d.alignment,
            width: d.width,
            height: d.height,
            depth_or_array_size: d.depth_or_array_size,
            mip_levels: d.mip_levels,
            format: d.format,
            sample_count: d.sample_count,
            sample_quality: d.sample_quality,
            layout: d.layout,
            flags: d.flags,
            mip_region: [0; 3],
        };

        let bc7_4k = texture(512, 512, 98, 10);
        let bc7_fp = footprint(&bc7_4k).unwrap();
        assert_eq!(bc7_fp.alignment, 0x1000);
        let mut out = invalid;
        let ret = get_info(&mut out, device, 0, 1, &bc7_4k);
        assert_eq!(ret, &raw mut out);
        assert_eq!(out, bc7_fp);
        let mut each1 = [invalid_each; 1];
        let mut out2 = invalid;
        let bc7_desc1 = [wrap1(bc7_4k)];
        let ret2 = get_info2(
            &mut out2,
            device,
            0,
            1,
            bc7_desc1.as_ptr(),
            each1.as_mut_ptr(),
        );
        assert_eq!(ret2, &raw mut out2);
        assert_eq!(out2, out);
        assert_eq!(
            each1[0],
            AllocationInfo1 {
                offset: 0,
                alignment: bc7_fp.alignment,
                size: bc7_fp.size,
            }
        );

        let linear_256b = ResourceDesc {
            layout: 1,
            ..texture(64, 64, 28, 1)
        };
        let linear_fp = footprint(&linear_256b).unwrap();
        assert_eq!(linear_fp.alignment, 256);
        get_info(&mut out, device, 0, 1, &linear_256b);
        assert_eq!(out, linear_fp);
        let linear_desc1 = [wrap1(linear_256b)];
        get_info2(
            &mut out2,
            device,
            0,
            1,
            linear_desc1.as_ptr(),
            each1.as_mut_ptr(),
        );
        assert_eq!(out2, linear_fp);
        assert_eq!(
            each1[0],
            AllocationInfo1 {
                offset: 0,
                alignment: 256,
                size: linear_fp.size,
            }
        );

        let sub_pair = [wrap1(linear_256b), wrap1(bc7_4k)];
        let mut each2 = [invalid_each; 2];
        get_info2(
            &mut out2,
            device,
            0,
            2,
            sub_pair.as_ptr(),
            each2.as_mut_ptr(),
        );
        let bc7_off = linear_fp.size.next_multiple_of(bc7_fp.alignment);
        assert_eq!(out2.alignment, bc7_fp.alignment);
        assert_eq!(out2.size, bc7_off + bc7_fp.size);
        assert_eq!(each2[0].offset, 0);
        assert_eq!(each2[1].offset, bc7_off);

        let mixed3 = [wrap1(bc7_4k), wrap1(buffer(100)), wrap1(linear_256b)];
        let mut each3 = [invalid_each; 3];
        get_info2(&mut out2, device, 0, 3, mixed3.as_ptr(), each3.as_mut_ptr());
        let buf_off = bc7_fp.size.next_multiple_of(KIB_64);
        let lin_off = buf_off + KIB_64;
        assert_eq!(
            out2,
            AllocationInfo {
                size: lin_off + linear_fp.size,
                alignment: KIB_64,
            }
        );
        assert_eq!(each3[0].offset, 0);
        assert_eq!(each3[1].offset, buf_off);
        assert_eq!(each3[2].offset, lin_off);
    }

    #[test]
    fn a_copy_into_a_held_copy_takes_its_own_level() {
        assert_eq!(host_subresource(0, 11, 0, 11), Some(0));
        assert_eq!(host_subresource(5, 11, 0, 11), Some(5));
        assert_eq!(host_subresource(0, 11, 3, 8), None);
        assert_eq!(host_subresource(2, 11, 3, 8), None);
        assert_eq!(host_subresource(3, 11, 3, 8), Some(0));
        assert_eq!(host_subresource(10, 11, 3, 8), Some(7));
        assert_eq!(host_subresource(26, 11, 3, 8), Some(17));
        assert_eq!(host_subresource(10, 11, 3, 5), None);
        assert!(same_extent((1024, 1024), 3, (128, 128), 0));
        assert!(!same_extent((1024, 1024), 0, (128, 128), 0), "the refused copy");
        assert!(same_extent((1024, 512), 10, (128, 64), 7), "both 1x1");
        assert!(!same_extent((1024, 1024), 3, (256, 256), 0));
    }

    #[test]
    fn a_whole_copy_into_a_held_twin_takes_the_levels_both_hold() {
        let twin = |sub| host_subresource(sub, 11, 3, 8);
        let source = |sub| host_subresource(sub, 11, 0, 11);
        let pairs = held_pairs(2 * 11, twin, source);
        assert_eq!(pairs.len(), 2 * 8);
        assert_eq!(pairs[0], (0, 3));
        assert_eq!(pairs[7], (7, 10));
        assert_eq!(pairs[8], (8, 14), "slice 1, level 3");
        assert_eq!(pairs[15], (15, 21));
        let pairs = held_pairs(11, source, twin);
        assert_eq!(pairs, (3..11).map(|l| (l, l - 3)).collect::<Vec<_>>());
        assert!(held_pairs(11, twin, |_| None).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn a_placed_copy_target_keeps_the_stencil_plane() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_FEATURE_DATA_FORMAT_INFO, D3D12_FEATURE_FORMAT_INFO, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        };
        let host = crate::host::host().expect("D3D12 test device");
        struct Texture(This);
        impl Drop for Texture {
            fn drop(&mut self) {
                resource_release(self.0);
            }
        }

        let null = std::ptr::null();
        let desc = ResourceDesc { flags: 2, depth_or_array_size: 2, ..texture(16, 16, 45, 1) };
        let mut out = null;
        assert_eq!(create_committed(null, &PROPERTIES, 0, &desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut out), S_OK);
        let texture = Texture(out);
        let (gpu, _) = host_target(texture.0, 0).expect("first depth slice");
        let description = unsafe { gpu.GetDesc() };
        assert_eq!((description.MipLevels, description.DepthOrArraySize), (1, 2));
        let mut format = D3D12_FEATURE_DATA_FORMAT_INFO { Format: description.Format, PlaneCount: 0 };
        unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_INFO, (&raw mut format).cast(), size_of_val(&format) as u32)
        }
        .unwrap();
        assert_eq!(format.PlaneCount, 2);
        for index in [2, 3] {
            let (_, sub) = host_target(texture.0, index).expect("valid stencil plane of a depth-stencil array");
            assert_eq!(sub, index);
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            unsafe {
                host.device.GetCopyableFootprints(&description, sub, 1, 0, Some(&mut footprint), None, None, None);
            }
            assert_eq!((footprint.Footprint.Width, footprint.Footprint.Height), (16, 16));
        }
        assert!(host_target(texture.0, 4).is_none(), "beyond both planes");
    }
    #[cfg(windows)]
    #[test]
    fn bake_fallback_allows_committed_only_inside_scope_and_not_when_critical() {
        assert!(!super::bake_committed_fallback(false));
        assert!(!super::bake_committed_fallback(true));
        super::with_bake_fallback(|| {
            assert!(super::bake_committed_fallback(false));
            assert!(!super::bake_committed_fallback(true));
            super::with_bake_fallback(|| {
                assert!(super::bake_committed_fallback(false));
            });
            assert!(super::bake_committed_fallback(false));
        });
        assert!(!super::bake_committed_fallback(false));
    }
}

#[cfg(all(test, windows))]
mod alias_share_tests {
    use super::*;

    fn desc(format: u32, flags: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 64,
            height: 64,
            depth_or_array_size: 1,
            mip_levels: 4,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags,
        }
    }

    const UNORDERED: u32 = 4;
    const TARGET: u32 = 1;

    #[test]
    fn only_32_bit_textures_shaders_write_are_made_castable() {
        for format in [42, 43, 41, R32_TYPELESS] {
            assert!(castable_kind(format, UNORDERED, 1), "format {format}");
            assert!(castable_kind(format, UNORDERED | TARGET, 1), "format {format} as a target too");
        }
        assert!(!castable_kind(42, 0, 1), "not written by shaders");
        assert!(!castable_kind(42, TARGET, 1), "a target alone");
        assert!(!castable_kind(42, UNORDERED, 4), "multisampled");
        assert!(!castable_kind(10, UNORDERED, 1), "16-bit float RGBA");
        assert!(!castable_kind(28, UNORDERED, 1), "8-bit RGBA");
    }

    #[test]
    fn castable_formats_are_the_other_32_bit_ones() {
        assert_eq!(castable_others(42), vec![43, 41, 67]);
        assert_eq!(castable_others(41), vec![42, 43, 67]);
        assert_eq!(castable_others(R32_TYPELESS), CASTABLE_32.to_vec());
        assert!(!castable_others(42).contains(&42));
    }

    #[test]
    fn views_of_a_castable_texture() {
        assert!(castable_to(42, R9G9B9E5, false), "R9G9B9E5 read from R32_UINT");
        assert!(castable_to(R32_TYPELESS, R9G9B9E5, false));
        assert!(castable_to(42, 43, true), "R32_SINT written through R32_UINT's memory");
        assert!(!castable_to(42, R9G9B9E5, true), "no card writes R9G9B9E5");
        assert!(!castable_to(42, 28, false), "8-bit RGBA is not castable");
        assert!(!castable_to(10, R9G9B9E5, false), "16-bit float RGBA is never made castable");
    }

    #[test]
    fn a_read_view_over_a_written_texture_of_its_shape_may_share() {
        let source = desc(42, UNORDERED);
        assert!(may_share(&desc(R9G9B9E5, 0), &source));
        assert!(may_share(&desc(41, 0), &source));
    }

    #[test]
    fn pairs_that_may_not_share() {
        let source = desc(42, UNORDERED);
        assert!(!may_share(&desc(R9G9B9E5, UNORDERED), &source), "the view is written by shaders too");
        assert!(!may_share(&desc(R9G9B9E5, 0), &desc(42, 0)), "the source is not written by shaders");
        assert!(!may_share(&desc(28, 0), &source), "a view not of 32 bits a texel");
        assert!(!may_share(&ResourceDesc { width: 32, ..desc(R9G9B9E5, 0) }, &source), "another width");
        assert!(!may_share(&ResourceDesc { height: 32, ..desc(R9G9B9E5, 0) }, &source), "another height");
        assert!(!may_share(&ResourceDesc { mip_levels: 1, ..desc(R9G9B9E5, 0) }, &source), "other levels");
        assert!(
            !may_share(&ResourceDesc { depth_or_array_size: 6, ..desc(R9G9B9E5, 0) }, &source),
            "other layers"
        );
        assert!(!may_share(&ResourceDesc { dimension: TEXTURE_3D, ..desc(R9G9B9E5, 0) }, &source), "3D over 2D");
        assert!(
            !may_share(&desc(R9G9B9E5, 0), &ResourceDesc { sample_count: 4, ..source }),
            "a multisampled source"
        );
        assert!(!may_share(&ResourceDesc { dimension: BUFFER, ..desc(R9G9B9E5, 0) }, &source), "a buffer");
    }

    #[test]
    fn the_switch_is_off_unless_set_to_one() {
        if std::env::var_os("LEILA_ALIAS_SHARE").is_none() {
            assert!(!alias_share());
        }
    }

    #[test]
    fn tagged_values_are_no_objects() {
        assert!(!super::plausible_object(0xc000_0002_58a9_8ace));
        assert!(!super::plausible_object(0x0000_0258_aae7_2b04));
        assert!(super::plausible_object(0x0000_0258_aae7_2b00));
    }
}

#[cfg(test)]
mod small_upload_tests {
    use super::small_past_cap;

    #[test]
    fn small_textures_pass_the_cap_only_within_their_room() {
        let (cap, small, room) = (1000 << 20, 512 << 10, 192 << 20);
        assert!(small_past_cap(900 << 20, 1 << 20, cap, small, room));
        assert!(small_past_cap(cap, 256 << 10, cap, small, room));
        assert!(!small_past_cap(cap, 2 << 20, cap, small, room));
        assert!(!small_past_cap(cap + room, 256 << 10, cap, small, room));
        assert!(!small_past_cap(cap, 256 << 10, cap, small, 0));
    }
}
