#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ffi::c_void;
use std::ptr::NonNull;

use leila_formats::texture;

use crate::object::{
    self, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, HEAP, HRESULT, Iid, Object, RESOURCE, S_OK,
    Table, This, guid,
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

impl ResourceDesc {
    #[cfg(feature = "diagnostics")]
    pub(crate) fn brief(&self) -> (u64, u32, u32, u32, u32) {
        (self.width, self.height, u32::from(self.depth_or_array_size), u32::from(self.mip_levels), self.format)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn brief_of(desc: &[u32; 14]) -> (u64, u32, u32, u32, u32) {
        unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() }.brief()
    }

    pub(crate) fn flags(&self) -> u32 {
        self.flags
    }

    pub(crate) fn samples(&self) -> u32 {
        self.sample_count
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AllocationInfo {
    size: u64,
    alignment: u64,
}

const _: () = assert!(size_of::<HeapProperties>() == 20);
const _: () = assert!(size_of::<HeapDesc>() == 48);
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

pub(crate) fn texture_layout(desc: &ResourceDesc) -> Option<texture::Texture> {
    use texture::{Dimension, Swizzle, TextureDesc};
    const TEXTURE_1D: u32 = 2;
    const TEXTURE_2D: u32 = 3;
    const RENDER_TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    let dimension = match desc.dimension {
        TEXTURE_1D => Dimension::Tex1d,
        TEXTURE_2D => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = match desc.layout {
        0 if dimension == Dimension::Tex1d => Swizzle::LINEAR,
        0 if desc.flags & DEPTH != 0 => Swizzle::SW_64KB_Z_X,
        0 if desc.flags & RENDER_TARGET != 0 => Swizzle::SW_64KB_R_X,
        0 => Swizzle::SW_4KB_S,
        1 => Swizzle::LINEAR,
        l if l & !0xff == 0x100 => Swizzle(l & 0xff),
        _ => return None,
    };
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
        let alignment = desc.alignment.max(t.alignment);
        if !alignment.is_power_of_two() {
            return None;
        }
        return Some(AllocationInfo {
            size: t.size.checked_next_multiple_of(alignment)?,
            alignment,
        });
    }
    let bytes = if desc.dimension == BUFFER {
        desc.width
    } else {
        let (element, block) = element(desc.format)?;
        let (depth, slices) = if desc.dimension == TEXTURE_3D {
            (u64::from(desc.depth_or_array_size), 1)
        } else {
            (1, u64::from(desc.depth_or_array_size))
        };
        let height = u64::from(desc.height);
        let mips = mip_count(desc);
        let mut chain = 0u64;
        for mip in 0..mips.min(64) {
            let w = (desc.width >> mip).max(1).div_ceil(block);
            let h = (height >> mip).max(1).div_ceil(block);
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
    use windows::Win32::Graphics::Direct3D12::*;
    static REFUSED: std::sync::OnceLock<[bool; 3]> = std::sync::OnceLock::new();
    let refused = REFUSED.get_or_init(|| {
        STAND_INS.map(|(f, stand_in)| {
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
                tracing::debug!(
                    format = f,
                    stand_in,
                    "formats: the host does not render to this one: another stands in (28: 8-bit RGBA, 10: 16-bit float RGBA)"
                );
            }
            refused
        })
    });
    if refused[i] {
        return STAND_INS[i].1;
    }
    format
}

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

pub(crate) fn depth_and_unordered(this: This) -> bool {
    !this.is_null() && resource(this).desc.flags & 6 == 6
}

pub(crate) struct Twin {
    pub(crate) colour: std::sync::Arc<HostTexture>,
    pub(crate) through: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
    pub(crate) through_rows: Box<[windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT]>,
    pub(crate) plane: Option<std::sync::Arc<HostTexture>>,
    #[cfg(feature = "diagnostics")]
    asked: [std::sync::atomic::AtomicBool; 2],
}

impl Twin {
    fn track(&self, depth: &std::sync::Arc<HostTexture>) {
        for texture in std::iter::once(&self.colour).chain(&self.plane) {
            crate::evict::track(texture, Some(depth));
        }
    }

    pub(crate) fn awake(&self) {
        for texture in std::iter::once(&self.colour).chain(&self.plane) {
            texture.awake();
        }
    }
}

impl Drop for Twin {
    fn drop(&mut self) {
        TWINS[0].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(crate) static TWINS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub(crate) static PLANES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub(crate) fn twin_resource<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    if this.is_null() {
        return None;
    }
    let twin = host_side(this, true)?.twin();
    #[cfg(feature = "diagnostics")]
    if let Some(t) = &twin {
        t.asked[0].store(true, std::sync::atomic::Ordering::Relaxed);
    }
    twin.map(|t| unsafe { &*std::ptr::from_ref(&t.colour.texture) })
}

pub(crate) fn twin_plane_resource<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    if this.is_null() {
        return None;
    }
    let twin = host_side(this, true)?.twin();
    let twin = twin?;
    #[cfg(feature = "diagnostics")]
    if twin.plane.is_some() {
        twin.asked[1].store(true, std::sync::atomic::Ordering::Relaxed);
    }
    twin.plane
        .as_ref()
        .map(|p| unsafe { &*std::ptr::from_ref(&p.texture) })
}

#[derive(Clone, Copy)]
struct TwinFormat {
    colour: u32,
    stencil: bool,
}

fn twin_format(desc: &ResourceDesc) -> Option<TwinFormat> {
    const DEPTH_AND_UNORDERED: u32 = 6;
    if desc.dimension == BUFFER || desc.flags & DEPTH_AND_UNORDERED != DEPTH_AND_UNORDERED || desc.sample_count > 1 {
        return None;
    }
    match family(pc_format(desc.format)) {
        colour @ (39 | 53) => Some(TwinFormat { colour, stencil: false }),
        19 | 44 => Some(TwinFormat { colour: 60, stencil: true }),
        _ => None,
    }
}

fn twin_texture(
    desc: &ResourceDesc,
    depth: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    format: TwinFormat,
) -> Option<std::sync::Arc<Twin>> {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::Graphics::Direct3D12::*;
    const UNORDERED: u32 = 4;
    const UNORDERED_ACCESS: u32 = 0x8;
    let stencil = format.stencil;
    let host = crate::host::host()?;
    let mut d = *desc;
    d.layout = 0;
    d.alignment = 0;
    d.flags = UNORDERED;
    d.format = format.colour;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut texture: Option<ID3D12Resource> = None;
    let made = unsafe {
        host.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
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
    crate::hostmem::committed(crate::hostmem::Pool::Textures, &heap, &texture);
    crate::residency::set_resource(&host.device, &texture, crate::residency::Priority::Critical);
    crate::host::name(&texture, || {
        format!("depth twin {}x{} f{}", d.width, d.height, d.format)
    });
    crate::host::note_texture("depth twin", &texture);
    let (through, through_rows) = if stencil {
        let of = unsafe { depth.GetDesc() };
        let planes = u32::from(of.MipLevels) * u32::from(of.DepthOrArraySize);
        let mut rows = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); planes as usize];
        let mut bytes = 0;
        unsafe {
            host.device.GetCopyableFootprints(
                &of,
                planes,
                planes,
                0,
                Some(rows.as_mut_ptr()),
                None,
                None,
                Some(&mut bytes),
            );
        }
        let Some(buffer) = host.uav_buffer(crate::hostmem::Pool::Textures, bytes) else {
            TWINS[1].fetch_add(1, Relaxed);
            return None;
        };
        (Some(buffer), rows.into_boxed_slice())
    } else {
        (None, Vec::new().into_boxed_slice())
    };
    let plane = if stencil {
        d.format = if (118..=120).contains(&desc.format) {
            53
        } else {
            39
        };
        let mut texture: Option<ID3D12Resource> = None;
        let made = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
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
            crate::hostmem::committed(crate::hostmem::Pool::Textures, &heap, &texture);
            crate::residency::set_resource(&host.device, &texture, crate::residency::Priority::Critical);
            crate::host::name(&texture, || {
                format!("depth plane twin {}x{} f{}", d.width, d.height, d.format)
            });
            HostTexture::twin(texture)
        })
    } else {
        None
    };
    TWINS[0].fetch_add(1, Relaxed);
    Some(std::sync::Arc::new(Twin {
        colour: HostTexture::twin(texture),
        through,
        through_rows,
        plane,
        #[cfg(feature = "diagnostics")]
        asked: Default::default(),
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
        (60, 65),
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

fn texel_block(format: u32) -> Option<(u64, u64, u64)> {
    if matches!(format, 68 | 69) {
        return Some((4, 2, 1));
    }
    let (bytes, block) = element(format)?;
    Some((bytes, block, block))
}

impl PlacedFootprint {
    pub(crate) fn bytes(&self) -> Option<u64> {
        let (element, block_w, block_h) = texel_block(self.format)?;
        let lines = u64::from(self.height).div_ceil(block_h) * u64::from(self.depth);
        let last = u64::from(self.width).div_ceil(block_w).checked_mul(element)?;
        u64::from(self.row_pitch)
            .checked_mul(lines.saturating_sub(1))?
            .checked_add(last)
    }

    pub(crate) fn host_rows(&self) -> Option<(PlacedFootprint, [u64; 4])> {
        let (element, block_w, block_h) = texel_block(self.format)?;
        let lines = (u64::from(self.height).div_ceil(block_h) * u64::from(self.depth)).max(1);
        let row = u64::from(self.width).div_ceil(block_w).checked_mul(element)?;
        let pitch = row.max(1).checked_next_multiple_of(256)?;
        let host = PlacedFootprint {
            offset: 0,
            row_pitch: u32::try_from(pitch).ok()?,
            ..*self
        };
        Some((
            host,
            [pitch.checked_mul(lines)?, row, lines, u64::from(self.row_pitch)],
        ))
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

fn subresource(desc: &ResourceDesc, index: u32) -> Option<(PlacedFootprint, u32, u64)> {
    const PITCH: u64 = 256;
    if desc.dimension == BUFFER {
        let footprint = PlacedFootprint {
            offset: 0,
            format: 0,
            width: u32::try_from(desc.width).ok()?,
            height: 1,
            depth: 1,
            row_pitch: u32::try_from(desc.width.checked_next_multiple_of(PITCH)?).ok()?,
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
    let width = desc
        .width
        .checked_shr(mip)
        .unwrap_or(0)
        .max(1)
        .checked_next_multiple_of(block_width)?;
    let height = u64::from(desc.height)
        .checked_shr(mip)
        .unwrap_or(0)
        .max(1)
        .checked_next_multiple_of(block_height)?;
    let depth = if desc.dimension == TEXTURE_3D {
        u32::from(desc.depth_or_array_size)
            .checked_shr(mip)
            .unwrap_or(0)
            .max(1)
    } else {
        1
    };
    let row_size = (width / block_width).checked_mul(element)?;
    let footprint = PlacedFootprint {
        offset: 0,
        format,
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
        depth,
        row_pitch: u32::try_from(row_size.checked_next_multiple_of(pitch_alignment)?).ok()?,
    };
    Some((
        footprint,
        u32::try_from(height / block_height).ok()?,
        row_size,
    ))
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
        let one = desc.filter(|_| known).and_then(|d| {
            let index = first.checked_add(i)?;
            let (mut footprint, row_count, row_size) = subresource(d, index)?;
            let offset = end.checked_next_multiple_of(PLACEMENT)?;
            footprint.offset = base.checked_add(offset)?;
            let pitch = u64::from(footprint.row_pitch);
            let lines = u64::from(row_count).checked_mul(u64::from(footprint.depth))?;
            let span = pitch
                .checked_mul(lines.saturating_sub(1))?
                .checked_add(row_size)?;
            let next_end = offset.checked_add(span)?;
            base.checked_add(next_end)?;
            end = next_end;
            Some((footprint, row_count, row_size))
        });
        let (layout, row_count, row_size) = match one {
            Some(placed) => placed,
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
    unsafe { out.write(place(descs.iter().copied().map(Some), |_, _| ())) };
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
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1};

    assert!(size_of::<ResourceDesc1>() == 64);
    assert!(size_of::<ResourceDesc1>() == size_of::<D3D12_RESOURCE_DESC1>());
    assert!(align_of::<ResourceDesc1>() == align_of::<D3D12_RESOURCE_DESC1>());
    assert!(offset_of!(ResourceDesc1, dimension) == offset_of!(D3D12_RESOURCE_DESC1, Dimension));
    assert!(offset_of!(ResourceDesc1, alignment) == offset_of!(D3D12_RESOURCE_DESC1, Alignment));
    assert!(offset_of!(ResourceDesc1, width) == offset_of!(D3D12_RESOURCE_DESC1, Width));
    assert!(offset_of!(ResourceDesc1, height) == offset_of!(D3D12_RESOURCE_DESC1, Height));
    assert!(
        offset_of!(ResourceDesc1, depth_or_array_size)
            == offset_of!(D3D12_RESOURCE_DESC1, DepthOrArraySize)
    );
    assert!(offset_of!(ResourceDesc1, mip_levels) == offset_of!(D3D12_RESOURCE_DESC1, MipLevels));
    assert!(offset_of!(ResourceDesc1, format) == offset_of!(D3D12_RESOURCE_DESC1, Format));
    assert!(
        offset_of!(ResourceDesc1, sample_count)
            == offset_of!(D3D12_RESOURCE_DESC1, SampleDesc.Count)
    );
    assert!(
        offset_of!(ResourceDesc1, sample_quality)
            == offset_of!(D3D12_RESOURCE_DESC1, SampleDesc.Quality)
    );
    assert!(offset_of!(ResourceDesc1, layout) == offset_of!(D3D12_RESOURCE_DESC1, Layout));
    assert!(offset_of!(ResourceDesc1, flags) == offset_of!(D3D12_RESOURCE_DESC1, Flags));
    assert!(
        offset_of!(ResourceDesc1, mip_region)
            == offset_of!(D3D12_RESOURCE_DESC1, SamplerFeedbackMipRegion)
    );
    assert!(size_of::<[u32; 3]>() == size_of::<D3D12_MIP_REGION>());
};

impl ResourceDesc1 {
    fn is_sampler_feedback(&self) -> bool {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_SAMPLER_FEEDBACK_MIN_MIP_OPAQUE,
            DXGI_FORMAT_SAMPLER_FEEDBACK_MIP_REGION_USED_OPAQUE,
        };
        self.format == DXGI_FORMAT_SAMPLER_FEEDBACK_MIN_MIP_OPAQUE.0 as u32
            || self.format == DXGI_FORMAT_SAMPLER_FEEDBACK_MIP_REGION_USED_OPAQUE.0 as u32
    }

    fn as_desc(self) -> ResourceDesc {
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

    fn from_desc(desc: ResourceDesc) -> Self {
        Self {
            dimension: desc.dimension,
            alignment: desc.alignment,
            width: desc.width,
            height: desc.height,
            depth_or_array_size: desc.depth_or_array_size,
            mip_levels: desc.mip_levels,
            format: desc.format,
            sample_count: desc.sample_count,
            sample_quality: desc.sample_quality,
            layout: desc.layout,
            flags: desc.flags,
            mip_region: [0; 3],
        }
    }
}

unsafe fn desc1_words(desc: *const ResourceDesc1) -> [u32; 14] {
    let raw = unsafe {
        desc.cast::<[std::mem::MaybeUninit<u32>; 16]>()
            .read_unaligned()
    };
    let mut words = [0u32; 14];
    unsafe {
        words[0] = raw[0].assume_init();
        for i in 2..13 {
            words[i] = raw[i].assume_init();
        }
    }
    words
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
    let count = if descs.is_null() { 0 } else { count as usize };
    let total = place(
        (0..count).map(|i| {
            let desc1 = unsafe { descs.add(i).read_unaligned() };
            if desc1.is_sampler_feedback() {
                tracing::warn!(?desc1, "sampler feedback resources are not supported");
                None
            } else {
                Some(desc1.as_desc())
            }
        }),
        |i, info| {
            if !each.is_null() {
                unsafe { each.add(i).write(info) };
            }
        },
    );
    unsafe { out.write(total) };
    out
}

fn place(
    descs: impl Iterator<Item = Option<ResourceDesc>>,
    mut each: impl FnMut(usize, AllocationInfo1),
) -> AllocationInfo {
    let mut total = AllocationInfo {
        size: 0,
        alignment: KIB_64,
    };
    for (i, desc) in descs.enumerate() {
        let Some((desc, one)) = desc.and_then(|desc| {
            let Some(one) = footprint(&desc) else {
                tracing::warn!(?desc, "no size for this resource");
                return None;
            };
            Some((desc, one))
        }) else {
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
        tracing::trace!(?desc, ?one, "allocation info");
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
            tracing::debug!(mb = info.size >> 20, at = ?ptr, "memory for the title from our allocator (a heap or a descriptor heap)");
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
        "heaps: the title makes one"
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
    Handle(u64),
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
    host: Hosted,
}

pub(crate) struct HostTexture {
    pub(crate) texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    layouts: std::sync::Mutex<Layouts>,
    recorded0: std::sync::atomic::AtomicU32,
    shape: [u32; 3],
    bytes: u64,
    flags: u32,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    filled: bool,
    fed: std::sync::atomic::AtomicBool,
    #[cfg(feature = "diagnostics")]
    list_wrote: std::sync::atomic::AtomicBool,
    casts: Box<[u32]>,
    cast_viewed: std::sync::atomic::AtomicBool,
    rest: Option<u32>,
    home: Option<crate::evict::Home>,
    idle: Option<std::sync::Arc<crate::residency::Idle>>,
}

const NO_LAYOUT: u32 = u32::MAX - 1;

struct Layouts {
    all: u32,
    each: Vec<u32>,
}

#[derive(Clone)]
pub(crate) struct Made {
    pub(crate) copy: std::sync::Arc<HostTexture>,
    twin: std::sync::Arc<TwinCell>,
}

struct TwinCell {
    lazy: Option<TwinFormat>,
    slot: std::sync::OnceLock<Option<std::sync::Arc<Twin>>>,
}

impl Made {
    pub(crate) fn ready(copy: std::sync::Arc<HostTexture>, twin: Option<std::sync::Arc<Twin>>) -> Made {
        let slot = std::sync::OnceLock::new();
        let _ = slot.set(twin);
        Made { copy, twin: std::sync::Arc::new(TwinCell { lazy: None, slot }) }
    }

    fn new(copy: std::sync::Arc<HostTexture>, twin: Option<std::sync::Arc<Twin>>, pending: Option<TwinFormat>) -> Made {
        match pending {
            None => Made::ready(copy, twin),
            Some(format) => Made {
                copy,
                twin: std::sync::Arc::new(TwinCell { lazy: Some(format), slot: std::sync::OnceLock::new() }),
            },
        }
    }

    pub(crate) fn twin(&self) -> Option<std::sync::Arc<Twin>> {
        self.twin.slot.get().and_then(|twin| twin.clone())
    }

    fn ensure_twin(&self, desc: &ResourceDesc) -> Option<std::sync::Arc<Twin>> {
        if let Some(twin) = self.twin.slot.get() {
            return twin.clone();
        }
        let format = self.twin.lazy?;
        self.twin
            .slot
            .get_or_init(|| twin_texture(desc, &self.copy.texture, format).inspect(|twin| twin.track(&self.copy)))
            .clone()
    }

    #[cfg(test)]
    pub(crate) fn has_twin(&self) -> bool {
        self.twin().is_some() || (self.twin.slot.get().is_none() && self.twin.lazy.is_some())
    }
}

pub(crate) fn lazy_depth_twin() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_LAZY_DEPTH_TWIN");
        tracing::info!(on, "depth twins: allocate on first use (LEILA_LAZY_DEPTH_TWIN)");
        on
    })
}

struct OnceMade<T> {
    value: std::sync::OnceLock<T>,
    making: std::sync::Mutex<()>,
}

impl<T: Clone> OnceMade<T> {
    const fn new() -> OnceMade<T> {
        OnceMade {
            value: std::sync::OnceLock::new(),
            making: std::sync::Mutex::new(()),
        }
    }

    fn get(&self) -> Option<&T> {
        self.value.get()
    }

    fn get_or_make_ref(&self, make: bool, f: impl FnOnce() -> Option<T>) -> Option<&T> {
        if let Some(value) = self.value.get() {
            return Some(value);
        }
        let _guard = self.making.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = self.value.get() {
            return Some(value);
        }
        if !make {
            return None;
        }
        let value = f()?;
        let _ = self.value.set(value);
        self.value.get()
    }

    #[cfg(test)]
    fn get_or_make(&self, make: bool, f: impl FnOnce() -> Option<T>) -> Option<T> {
        self.get_or_make_ref(make, f).cloned()
    }

    fn set(&self, value: T) {
        let _ = self.value.set(value);
    }

    fn take(&mut self) -> Option<T> {
        std::mem::replace(&mut self.value, std::sync::OnceLock::new()).into_inner()
    }
}

struct Hosted {
    made: OnceMade<Made>,
    layout: u32,
    clear: Option<[u32; 5]>,
    refused: std::sync::atomic::AtomicBool,
    placed: std::sync::atomic::AtomicBool,
    evented: std::sync::atomic::AtomicBool,
    host_written: std::sync::atomic::AtomicBool,
    locked: std::sync::atomic::AtomicBool,
    casts: Box<[u32]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Creation {
    Address,
    Committed,
    Heap,
    PlacedView,
}

impl Creation {
    pub(crate) fn index(self) -> usize {
        self as usize
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Creation::Address => "the title's object at an address",
            Creation::Committed => "committed",
            Creation::Heap => "placed in a heap",
            Creation::PlacedView => "made for placed views at an object's memory",
        }
    }
}

pub(crate) fn creation(this: This) -> Creation {
    let r = resource(this);
    match r.backing {
        Backing::Committed(_) => Creation::Committed,
        Backing::Placed { .. } => Creation::Heap,
        Backing::Address(_) if r.host.placed.load(std::sync::atomic::Ordering::Relaxed) => Creation::PlacedView,
        Backing::Address(_) | Backing::Handle(_) => Creation::Address,
    }
}

pub(crate) fn evented(this: This) -> bool {
    !this.is_null() && resource(this).host.evented.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn addressed(this: This) -> bool {
    !this.is_null() && matches!(resource(this).backing, Backing::Address(_)) && creation(this) == Creation::Address
}

fn evented_from_creation(this: This, kind: Creation) {
    use std::sync::atomic::Ordering::Relaxed;
    if this.is_null() {
        return;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER {
        return;
    }
    crate::texevents::object_created(this, kind);
    if !fills(&r.desc) {
        return;
    }
    r.host.evented.store(true, Relaxed);
    if kind != Creation::Address {
        return;
    }
    let address = r.data() as u64;
    let size = footprint(&r.desc).map_or(0, |f| f.size);
    let placed: Vec<usize> = PLACED_TEXTURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .range((address, [0; 14])..=(address, [u32::MAX; 14]))
        .map(|(_, &p)| p)
        .collect();
    for p in placed {
        let p = p as This;
        if !within(p, size) {
            continue;
        }
        resource(p).host.evented.store(true, Relaxed);
        if let Some(host) = host_copy_made(p) {
            crate::texevents::object_made(p, &host);
        }
    }
}

fn within(placed: This, size: u64) -> bool {
    footprint(&resource(placed).desc).is_some_and(|f| f.size <= size)
}

pub(crate) static COPIES_MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static TEXTURES: std::sync::Mutex<std::collections::BTreeSet<usize>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

fn textures() -> std::sync::MutexGuard<'static, std::collections::BTreeSet<usize>> {
    TEXTURES.lock().unwrap_or_else(|e| e.into_inner())
}

static TARGETS_AT: std::sync::Mutex<std::collections::BTreeMap<u64, usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

pub(crate) fn alias_of(this: This) -> Option<This> {
    use std::sync::atomic::Ordering::Relaxed;
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    if !r.host.placed.load(Relaxed) || !fills(&r.desc) || !one_texture(&r.desc) {
        return None;
    }
    let targets = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner());
    let other = *targets.get(&(r.data() as u64))? as This;
    same_shape(&resource(other).desc, &r.desc).then_some(other)
}

fn one_texture(d: &ResourceDesc) -> bool {
    d.dimension != BUFFER && d.mip_levels >= 1 && d.depth_or_array_size >= 1 && d.sample_count <= 1
}

fn same_shape(written: &ResourceDesc, read: &ResourceDesc) -> bool {
    const DEPTH: u32 = 0x2;
    one_texture(written)
        && written.dimension == read.dimension
        && written.width == read.width
        && written.height == read.height
        && written.mip_levels == read.mip_levels
        && written.depth_or_array_size == read.depth_or_array_size
        && written.flags & DEPTH == 0
        && target_format(written.format) == written.format
        && element(written.format).is_some_and(|e| e.1 == 1 && Some(e) == element(read.format))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Left {
    Shape,
    NotCastable,
}

pub(crate) fn cast_at(
    address: u64,
    desc: &[u32; 14],
    format: u32,
) -> Option<Result<(This, std::sync::Arc<HostTexture>), Left>> {
    let read = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    let written = {
        let targets = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner());
        let written = *targets.get(&address)? as This;
        let w = &resource(written).desc;
        if !crate::formatviews::pair(w.format, format) {
            return None;
        }
        if !fills(&read) || !one_texture(&read) || !same_shape(w, &read) {
            return Some(Err(Left::Shape));
        }
        if !crate::formatviews::pairs_cast(w.dimension, !crate::formatviews::volume_alias()) {
            return Some(Err(Left::NotCastable));
        }
        written
    };
    match hosted(written, true) {
        Some(made) if made.copy.casts().contains(&format) => Some(Ok((written, made.copy))),
        _ => Some(Err(Left::NotCastable)),
    }
}

pub(crate) fn made_for_views(this: This) -> bool {
    !this.is_null() && resource(this).host.placed.load(std::sync::atomic::Ordering::Relaxed)
}

fn fills(desc: &ResourceDesc) -> bool {
    const TARGET_DEPTH_UNORDERED: u32 = 0x7;
    desc.dimension != BUFFER && desc.flags & TARGET_DEPTH_UNORDERED == 0
}

pub(crate) fn title_fills(this: This) -> bool {
    !this.is_null() && fills(&resource(this).desc)
}

pub(crate) fn follow_locks(this: This) -> bool {
    !this.is_null() && !resource(this).host.locked.swap(true, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn lock_excluded(this: This) -> Option<&'static str> {
    const DEPTH: u32 = 0x2;
    let d = &resource(this).desc;
    if d.flags & DEPTH != 0 {
        Some("depth")
    } else if d.sample_count > 1 {
        Some("multisampled")
    } else {
        None
    }
}

pub(crate) fn shape(this: This) -> String {
    let d = &resource(this).desc;
    let dimension = match d.dimension {
        2 => "1D",
        3 => "2D",
        TEXTURE_3D => "3D",
        _ => "?",
    };
    format!(
        "{dimension} {}x{}x{} levels {} format {} flags {:#x} samples {}",
        d.width, d.height, d.depth_or_array_size, d.mip_levels, d.format, d.flags, d.sample_count
    )
}

pub(crate) fn host_waits(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER || r.host.refused.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    if r.host.made.get().is_some() {
        return false;
    }
    hosted(this, false).is_none()
}

fn hosted(this: This, make: bool) -> Option<Made> {
    hosted_with_twin(this, make, false)
}

fn hosted_with_twin(this: This, make: bool, need_twin: bool) -> Option<Made> {
    hosted_ref_with_twin(this, make, need_twin).cloned()
}

fn hosted_ref<'a>(this: This, make: bool) -> Option<&'a Made> {
    hosted_ref_with_twin(this, make, false)
}

fn hosted_ref_with_twin<'a>(this: This, make: bool, need_twin: bool) -> Option<&'a Made> {
    use std::sync::atomic::Ordering::Relaxed;
    let r = resource(this);
    if r.desc.dimension == BUFFER {
        return None;
    }
    let made = r.host.made.get_or_make_ref(make, || {
        if r.host.refused.load(Relaxed) {
            return None;
        }
        let clear = r
            .host
            .clear
            .as_ref()
            .map_or(std::ptr::null(), |c| std::ptr::from_ref(c).cast::<c_void>());
        let layout = crate::barriers::made_in(r.host.layout, r.desc.flags & 6 == 6);
        let at = match r.backing {
            Backing::Address(at) if !r.host.placed.load(Relaxed) => at as usize,
            _ => 0,
        };
        let Some((texture, casts, pageable)) = host_texture(&r.desc, layout, clear, Some(&r.host.casts), at) else {
            r.host.refused.store(true, Relaxed);
            return None;
        };
        crate::host::name(&texture, || {
            format!(
                "title texture {this:p} {}x{} f{} flags {:#x}{}",
                r.desc.width,
                r.desc.height,
                r.desc.format,
                r.desc.flags,
                crate::object::title_name(this).map(|n| format!(" \"{n}\"")).unwrap_or_default()
            )
        });
        let eligible = twin_format(&r.desc);
        let lazy = lazy_depth_twin();
        let pending_twin = if lazy { eligible } else { None };
        let twin = if lazy {
            None
        } else {
            eligible.and_then(|format| twin_texture(&r.desc, &texture, format))
        };
        if r.desc.flags & 6 == 6 && r.desc.dimension != BUFFER {
            if eligible.is_none() {
                TWINS[1].fetch_add(1, Relaxed);
            }
            tracing::debug!(
                resource = ?this,
                desc = ?r.desc,
                twin = twin.is_some(),
                eligible_for_twin = eligible.is_some(),
                "depth textures: one with unordered access made"
            );
        }
        let mut host = HostTexture::new(texture, layout);
        host.filled = fills(&r.desc);
        if r.desc.flags & 3 != 0
            && !host.filled
            && let Some(pageable) = &pageable
            && let Some(of) = crate::host::host_if_initialized()
        {
            crate::residency::rank_target(&of.device, pageable);
            host.idle = crate::residency::Idle::of(&of.device, pageable, host.bytes);
        }
        host.home = pageable.filter(|_| !host.filled).map(|p| crate::evict::Home::new(p, host.bytes));
        if !casts.is_empty() {
            use crate::formatviews::{N, add};
            add(N::Made, 1);
            add(N::Alive, 1);
            add(N::AliveBytes, host.bytes);
            host.casts = casts;
        }
        COPIES_MADE.fetch_add(1, Relaxed);
        let host = std::sync::Arc::new(host);
        crate::evict::track(&host, None);
        if let Some(twin) = &twin {
            twin.track(&host);
        }
        if r.host.evented.load(Relaxed) || r.host.locked.load(Relaxed) {
            crate::texevents::object_made(this, &host);
        }
        crate::descriptor::texture_made(this as usize);
        Some(Made::new(host, twin, pending_twin))
    })?;
    if need_twin {
        made.ensure_twin(&r.desc);
    }
    Some(made)
}

pub(crate) fn host_copy_stated(resource: This) -> bool {
    let all = textures();
    all.contains(&(resource as usize))
        && crate::descriptor::waits(resource as usize)
        && host_waits(resource)
        && hosted_ref(resource, true).is_some()
}

#[cfg(feature = "diagnostics")]
pub(crate) fn host_made<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    if this.is_null() {
        return None;
    }
    let made = hosted_ref(this, false)?;
    let host = &made.copy;
    Some(unsafe { &*std::ptr::from_ref(&host.texture) })
}

#[cfg(feature = "diagnostics")]
pub(crate) const KINDS: [&str; 4] = ["depth", "render target", "unordered access only", "none of these"];

#[cfg(feature = "diagnostics")]
pub(crate) const SIZES: [&str; 5] = ["under 1 MiB", "1 to 4 MiB", "4 to 16 MiB", "16 to 64 MiB", "64 MiB and over"];

#[cfg(feature = "diagnostics")]
pub(crate) struct Census {
    pub(crate) counts: [u64; 10],
    pub(crate) by: [[[[u64; 2]; SIZES.len()]; KINDS.len()]; 2],
    pub(crate) unmade: [[u64; 2]; 2],
    pub(crate) largest: Vec<(u64, String)>,
    pub(crate) twins: [u64; 12],
    pub(crate) in_pool: Vec<(usize, usize, u64)>,
    pub(crate) pool_all: Vec<(usize, usize, u64, usize)>,
}

#[cfg(feature = "diagnostics")]
pub(crate) fn census() -> Census {
    use std::sync::atomic::Ordering::Relaxed;
    const EVERY: u64 = 16;
    const LARGEST: usize = 10;
    const MIB: u64 = 1 << 20;
    let mut c = Census {
        counts: [0; 10],
        by: [[[[0; 2]; SIZES.len()]; KINDS.len()]; 2],
        unmade: [[0; 2]; 2],
        largest: Vec::new(),
        twins: [0; 12],
        in_pool: Vec::new(),
        pool_all: Vec::new(),
    };
    let count = &mut c.counts;
    let mut placed_filled = 0u64;
    let pool = crate::regions::pool_ranges();
    let mut sizes: Vec<(u64, usize)> = Vec::new();
    let all = textures();
    for &at in all.iter() {
        let r = unsafe { &*(at as *const Resource) };
        let start = r.data() as usize;
        let place = usize::from(!(matches!(r.backing, Backing::Address(_)) && pool.iter().any(|&(s, e)| s <= start && start < e)));
        let made = r.host.made.get();
        if place == 0 {
            let kind = match r.desc.flags {
                f if f & 2 != 0 => 0,
                f if f & 1 != 0 => 1,
                f if f & 4 != 0 => 2,
                _ => 3,
            };
            let title = footprint(&r.desc).map_or(0, |f| f.size) as usize;
            c.pool_all.push((start, start + title, made.as_ref().map_or(0, |made| made.copy.bytes), kind));
        }
        match made.as_ref() {
            Some(made) => {
                let host = &made.copy;
                let twin = made.twin();
                let kind = if host.filled { 4 } else { 0 };
                count[kind] += 1;
                count[kind + 1] += host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes);
                count[7] += twin.as_ref().map_or(0, |t| t.colour.bytes);
                let placed = r.host.placed.load(Relaxed);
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
                let kind = match r.desc.flags {
                    f if f & 2 != 0 => 0,
                    f if f & 1 != 0 => 1,
                    f if f & 4 != 0 => 2,
                    _ => 3,
                };
                let size = match host.bytes {
                    b if b < MIB => 0,
                    b if b < 4 * MIB => 1,
                    b if b < 16 * MIB => 2,
                    b if b < 64 * MIB => 3,
                    _ => 4,
                };
                let cell = &mut c.by[place][kind][size];
                cell[0] += 1;
                cell[1] += host.bytes;
                sizes.push((host.bytes, at));
                if place == 0 {
                    let title = footprint(&r.desc).map_or(0, |f| f.size) as usize;
                    c.in_pool.push((start, start + title, host.bytes));
                }
                if let Some(t) = twin {
                    let mut all_bytes = t.colour.bytes;
                    c.twins[0] += 1;
                    c.twins[1] += t.colour.bytes;
                    let colour_asked = t.asked[0].load(Relaxed);
                    if colour_asked {
                        c.twins[6] += 1;
                        c.twins[7] += t.colour.bytes;
                    }
                    let mut plane_asked = false;
                    if let Some(p) = &t.plane {
                        all_bytes += p.bytes;
                        c.twins[2] += 1;
                        c.twins[3] += p.bytes;
                        plane_asked = t.asked[1].load(Relaxed);
                        if plane_asked {
                            c.twins[8] += 1;
                            c.twins[9] += p.bytes;
                        }
                    }
                    if let Some(through) = &t.through {
                        let bytes = unsafe { through.GetDesc() }.Width.next_multiple_of(KIB_64);
                        all_bytes += bytes;
                        c.twins[4] += 1;
                        c.twins[5] += bytes;
                    }
                    if !colour_asked && !plane_asked {
                        c.twins[10] += 1;
                        c.twins[11] += all_bytes;
                    }
                }
            }
            None => {
                let bytes = footprint(&r.desc).map_or(0, |f| f.size);
                count[2] += 1;
                count[3] += bytes;
                c.unmade[place][0] += 1;
                c.unmade[place][1] += bytes;
            }
        }
    }
    sizes.sort_unstable_by_key(|&(bytes, _)| std::cmp::Reverse(bytes));
    for &(bytes, at) in sizes.iter().take(LARGEST) {
        let r = unsafe { &*(at as *const Resource) };
        let (width, height, slices, mips, format) = r.desc.brief();
        let start = r.data() as usize;
        let in_pool = matches!(r.backing, Backing::Address(_)) && pool.iter().any(|&(s, e)| s <= start && start < e);
        let twin = hosted(at as This, false)
            .and_then(|made| made.twin())
            .map(|t| t.colour.bytes + t.plane.as_ref().map_or(0, |p| p.bytes));
        c.largest.push((
            bytes,
            format!(
                "{width}x{height}x{slices} {mips} mips f{format}{} flags {:#x}, {:.1} MiB{} ({:.1} MiB of title memory), {}, \
                 {} at {start:#x}",
                if r.desc.sample_count > 1 { format!(" {} samples", r.desc.sample_count) } else { String::new() },
                r.desc.flags,
                bytes as f64 / MIB as f64,
                twin.map_or(String::new(), |t| format!(" and twins {:.1} MiB", t as f64 / MIB as f64)),
                footprint(&r.desc).map_or(0, |f| f.size) as f64 / MIB as f64,
                creation(at as This).name(),
                if in_pool { "in the alias pool" } else { "outside the alias pool" },
            ),
        ));
    }
    c
}

pub(crate) static HOST_TEXTURES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct HostDescKey {
    dimension: i32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array_size: u16,
    mip_levels: u16,
    format: i32,
    sample_count: u32,
    sample_quality: u32,
    layout: i32,
    flags: i32,
}

impl HostDescKey {
    fn of(desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC) -> HostDescKey {
        HostDescKey {
            dimension: desc.Dimension.0,
            alignment: desc.Alignment,
            width: desc.Width,
            height: desc.Height,
            depth_or_array_size: desc.DepthOrArraySize,
            mip_levels: desc.MipLevels,
            format: desc.Format.0,
            sample_count: desc.SampleDesc.Count,
            sample_quality: desc.SampleDesc.Quality,
            layout: desc.Layout.0,
            flags: desc.Flags.0,
        }
    }
}

fn cached_query<K, V>(
    cache: &std::sync::Mutex<Option<std::collections::HashMap<K, V>>>,
    limit: usize,
    key: K,
    query: impl FnOnce() -> V,
) -> V
where
    K: std::hash::Hash + Eq + Clone,
    V: Clone,
{
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = guard.as_ref().and_then(|map| map.get(&key)) {
            return value.clone();
        }
    }
    let value = query();
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(std::collections::HashMap::new);
    if map.len() >= limit {
        map.clear();
    }
    map.insert(key, value.clone());
    value
}

const HOST_BYTES_CACHE: usize = 256;

fn host_bytes(desc: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC) -> u64 {
    let Some(host) = crate::host::host() else {
        return 0;
    };
    static CACHE: std::sync::Mutex<Option<std::collections::HashMap<HostDescKey, u64>>> =
        std::sync::Mutex::new(None);
    cached_query(&CACHE, HOST_BYTES_CACHE, HostDescKey::of(&desc), || {
        unsafe { host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes }
    })
}

impl HostTexture {
    fn new(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, layout: u32) -> HostTexture {
        use std::sync::atomic::Ordering::Relaxed;
        let desc = unsafe { texture.GetDesc() };
        let bytes = host_bytes(desc);
        HOST_TEXTURES[0].fetch_add(1, Relaxed);
        HOST_TEXTURES[1].fetch_add(bytes, Relaxed);
        HostTexture {
            layouts: std::sync::Mutex::new(Layouts { all: layout, each: Vec::new() }),
            recorded0: std::sync::atomic::AtomicU32::new(NO_LAYOUT),
            shape: shape_of(&texture, &desc),
            texture,
            bytes,
            flags: desc.Flags.0 as u32,
            filled: false,
            fed: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            list_wrote: std::sync::atomic::AtomicBool::new(false),
            casts: Box::default(),
            cast_viewed: std::sync::atomic::AtomicBool::new(false),
            rest: None,
            home: None,
            idle: None,
        }
    }

    fn own(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, rest: u32) -> HostTexture {
        let mut own = HostTexture::new(texture, crate::barriers::LAYOUT_COMMON);
        own.rest = Some(rest);
        own
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, layout: u32) -> HostTexture {
        HostTexture::new(texture, layout)
    }

    fn twin(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> std::sync::Arc<HostTexture> {
        use windows::core::Interface;
        const UNORDERED_ACCESS: u32 = 0x8;
        let mut own = HostTexture::own(texture, UNORDERED_ACCESS);
        own.home = own.texture.cast().ok().map(|p| crate::evict::Home::new(p, own.bytes));
        std::sync::Arc::new(own)
    }

    fn at_handle(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, rest: u32) -> HostTexture {
        use std::sync::atomic::Ordering::Relaxed;
        let mut own = HostTexture::own(texture, rest);
        HOST_TEXTURES[1].fetch_sub(own.bytes, Relaxed);
        own.bytes = 0;
        own
    }

    pub(crate) fn rest(&self) -> Option<u32> {
        self.rest
    }

    pub(crate) fn layouts(&self) -> Vec<([u32; 6], u32)> {
        self.awake();
        let layouts = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        if layouts.each.is_empty() {
            vec![(crate::barriers::WHOLE, layouts.all)]
        } else {
            layouts.each.iter().enumerate().map(|(i, &layout)| ([i as u32, 0, 0, 0, 0, 0], layout)).collect()
        }
    }

    pub(crate) fn home(&self) -> Option<&crate::evict::Home> {
        self.home.as_ref()
    }

    pub(crate) fn awake(&self) {
        if let Some(home) = &self.home {
            home.awake();
        }
        if let Some(idle) = &self.idle {
            idle.touched();
        }
    }

    pub(crate) fn in_no_layout(&self) -> bool {
        let layouts = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        layouts.each.is_empty() && layouts.all == crate::barriers::LAYOUT_UNDEFINED
    }

    pub(crate) fn out_of_unordered_access(&self) -> bool {
        use crate::barriers::{ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON, holds};
        let out = |layout: u32| layout != LAYOUT_COMMON && !holds(layout, ACCESS_UNORDERED_ACCESS);
        let layouts = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        if layouts.each.is_empty() { out(layouts.all) } else { layouts.each.iter().all(|&l| out(l)) }
    }

    pub(crate) fn stated(&self, sub: [u32; 6], layout: u32) {
        let [mips, slices, planes] = self.shape;
        let mut layouts = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        if sub[1] == 0 && sub[0] == u32::MAX {
            layouts.all = layout;
            layouts.each.clear();
            return;
        }
        if layouts.each.is_empty() {
            if layouts.all == layout {
                return;
            }
            layouts.each = vec![layouts.all; (mips * slices * planes) as usize];
        }
        if sub[1] == 0 {
            if let Some(l) = layouts.each.get_mut(sub[0] as usize) {
                *l = layout;
            }
        } else {
            for plane in sub[4]..(sub[4] + sub[5]).min(planes) {
                for slice in sub[2]..(sub[2] + sub[3]).min(slices) {
                    for mip in sub[0]..(sub[0] + sub[1]).min(mips) {
                        layouts.each[(mip + slice * mips + plane * mips * slices) as usize] = layout;
                    }
                }
            }
        }
        if layouts.each.iter().all(|&l| l == layout) {
            layouts.all = layout;
            layouts.each.clear();
        }
    }

    pub(crate) fn layout_of(&self, subresource: u32) -> Option<u32> {
        let [mips, slices, planes] = self.shape;
        let total = mips.checked_mul(slices)?.checked_mul(planes)?;
        if subresource >= total {
            return None;
        }
        let layouts = self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        if layouts.each.is_empty() {
            Some(layouts.all)
        } else {
            layouts.each.get(subresource as usize).copied()
        }
    }

    pub(crate) fn shape(&self) -> [u32; 3] {
        self.shape
    }

    #[inline]
    pub(crate) fn note_recorded(&self, sub: [u32; 6], layout: u32) {
        if (cfg!(test) || crate::rrraw::armed()) && crate::barriers::subresource_in_range(self.shape, sub, 0) {
            self.recorded0.store(layout, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(crate) fn recorded_layout0(&self) -> Option<u32> {
        let layout = self.recorded0.load(std::sync::atomic::Ordering::Relaxed);
        (layout != NO_LAYOUT).then_some(layout)
    }

    pub(crate) fn resting(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, layout: u32) -> HostTexture {
        HostTexture::new(texture, layout)
    }

    pub(crate) fn casts(&self) -> &[u32] {
        &self.casts
    }

    pub(crate) fn note_cast_view(&self) {
        if !self.cast_viewed.swap(true, std::sync::atomic::Ordering::Relaxed) {
            crate::formatviews::add(crate::formatviews::N::AliveViewed, 1);
        }
    }

    pub(crate) fn flags(&self) -> u32 {
        self.flags
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn title_written(&self) -> bool {
        const TARGET_DEPTH_UNORDERED: u32 = 0x7;
        self.flags & TARGET_DEPTH_UNORDERED == 0
    }

    pub(crate) fn fed(&self) -> bool {
        self.fed.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn feed(&self) -> bool {
        self.fed.swap(true, std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_list_write(&self) {
        self.list_wrote.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn take_list_write(&self) -> bool {
        self.list_wrote.swap(false, std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for HostTexture {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        crate::host::invalidate_target_views();
        HOST_TEXTURES[0].fetch_sub(1, Relaxed);
        HOST_TEXTURES[1].fetch_sub(self.bytes, Relaxed);
        if !self.casts.is_empty() {
            use crate::formatviews::{N, sub};
            sub(N::Alive, 1);
            sub(N::AliveBytes, self.bytes);
            if self.cast_viewed.load(Relaxed) {
                sub(N::AliveViewed, 1);
            }
        }
    }
}

static FORMAT_PLANES: [std::sync::atomic::AtomicU8; 192] =
    [const { std::sync::atomic::AtomicU8::new(0) }; 192];

fn planes_of(
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
) -> u32 {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_DATA_FORMAT_INFO, D3D12_FEATURE_FORMAT_INFO, ID3D12Device,
    };
    let at = usize::try_from(format.0).ok().filter(|&i| i < FORMAT_PLANES.len());
    if let Some(cached) = at.map(|i| FORMAT_PLANES[i].load(Relaxed)).filter(|&p| p != 0) {
        return u32::from(cached);
    }
    let mut info = D3D12_FEATURE_DATA_FORMAT_INFO { Format: format, PlaneCount: 1 };
    let mut device: Option<ID3D12Device> = None;
    let mut asked_device = false;
    unsafe {
        if texture.GetDevice(&mut device).is_ok()
            && let Some(device) = &device
        {
            asked_device = true;
            let asked = device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_INFO,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
            );
            if asked.is_err() {
                info.PlaneCount = 1;
            }
        }
    }
    let planes = u32::from(info.PlaneCount).max(1);
    if asked_device
        && let Some(i) = at
        && let Ok(stored) = u8::try_from(planes)
    {
        FORMAT_PLANES[i].store(stored, Relaxed);
    }
    planes
}

pub(crate) fn shape_of(
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
) -> [u32; 3] {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let planes = planes_of(texture, desc.Format);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize) };
    [u32::from(desc.MipLevels).max(1), slices.max(1), planes]
}

pub(crate) fn placed_textures() -> u64 {
    PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner()).len() as u64
}

pub(crate) fn host_resource<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    if this.is_null() {
        return None;
    }
    let made = hosted_ref(this, true)?;
    let host = &made.copy;
    Some(unsafe { &*std::ptr::from_ref(&host.texture) })
}

pub(crate) fn host_copy(this: This) -> Option<std::sync::Arc<HostTexture>> {
    if this.is_null() {
        return None;
    }
    hosted(this, true).map(|made| made.copy)
}

pub(crate) fn host_side(this: This, need_twin: bool) -> Option<Made> {
    if this.is_null() {
        return None;
    }
    hosted_with_twin(this, true, need_twin)
}

pub(crate) fn host_wrote(this: This) -> bool {
    !this.is_null() && resource(this).host.host_written.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn note_host_written(this: This) -> bool {
    !this.is_null() && !resource(this).host.host_written.swap(true, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn host_copy_fed(this: This) -> Option<bool> {
    if this.is_null() {
        return None;
    }
    resource(this).host.made.get().map(|made| made.copy.fed())
}

pub(crate) fn host_copy_made(this: This) -> Option<std::sync::Arc<HostTexture>> {
    if this.is_null() {
        return None;
    }
    hosted(this, false).map(|made| made.copy)
}

pub(crate) struct Held(This);

unsafe impl Send for Held {}

impl Held {
    pub(crate) fn get(&self) -> This {
        self.0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        resource_release(self.0);
    }
}

pub(crate) fn held_texture(address: usize) -> Option<Held> {
    if address == 0 {
        return None;
    }
    let all = textures();
    let this = address as This;
    (all.contains(&address) && unsafe { crate::object::add_ref_alive(this) }).then(|| Held(this))
}

pub(crate) fn is_resource(this: This) -> bool {
    !this.is_null() && unsafe { (*this).table() } == RESOURCE_FUNCTIONS.0.as_ptr()
}

fn host_desc(desc: &ResourceDesc) -> ResourceDesc {
    const PC_FLAGS: u32 = 0xf;
    let mut d = *desc;
    d.layout = 0;
    d.alignment = 0;
    d.flags &= PC_FLAGS;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    if d.flags & DEPTH != 0 {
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
    d
}

fn host_texture(
    desc: &ResourceDesc,
    state: u32,
    clear: *const c_void,
    title: Option<&[u32]>,
    at: usize,
) -> Option<HostMade> {
    use windows::Win32::Graphics::Direct3D12::*;
    if desc.dimension == BUFFER {
        return None;
    }
    let host = crate::host::host()?;
    let d = host_desc(desc);
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    if desc.flags & DEPTH != 0 && desc.flags & UNORDERED != 0 {
        DEPTH_UNORDERED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    let what = if title.is_some() { "texture" } else { "placed texture" };
    let name = |t: &ID3D12Resource, castable: bool| {
        crate::host::name(t, || {
            format!(
                "texture {}x{} f{} flags {:#x}{}",
                d.width,
                d.height,
                d.format,
                d.flags,
                if castable { " castable" } else { "" }
            )
        });
    };
    let Some(title) = title else {
        let _zone = leila_tracy::zone!("host texture: placed in a heap");
        let state = D3D12_RESOURCE_STATES(crate::host::legal_for(d.flags, crate::host::texture_state(state)) as i32);
        let texture = crate::texheap::texture(host, (&raw const d).cast(), state)?;
        name(&texture, false);
        crate::host::note_texture(what, &texture);
        return Some((texture, Box::default(), None));
    };
    let device = host.device10()?;
    let mut casts = crate::formatviews::casts_for(d.format, d.flags, d.sample_count, d.dimension, title);
    if !casts.is_empty() && crate::formatviews::casting().is_none() {
        crate::formatviews::add(crate::formatviews::N::NoCap, 1);
        casts.clear();
    }
    let plain = unsafe { std::ptr::from_ref(&d).cast::<D3D12_RESOURCE_DESC>().read() };
    let desc1 = D3D12_RESOURCE_DESC1 {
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
    let pooled = std::cell::Cell::new(false);
    let own_heap: std::cell::Cell<Option<ID3D12Heap>> = std::cell::Cell::new(None);
    let in_pool = if at != 0 { crate::poolheap::texture(at, &plain) } else { None };
    let make = |casts: &[u32]| {
        let formats: Vec<windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT> =
            casts.iter().map(|&f| windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32)).collect();
        let mut texture: Option<ID3D12Resource> = None;
        if let Some((pool_heap, offset, exclusive)) = &in_pool {
            let _zone = leila_tracy::zone!("host texture: CreatePlacedResource2");
            let mut create = |desc: &D3D12_RESOURCE_DESC1| unsafe {
                device.CreatePlacedResource2(
                    pool_heap,
                    *offset,
                    desc,
                    D3D12_BARRIER_LAYOUT(state as i32),
                    clear_value.as_ref().map(|v| std::ptr::from_ref(v).cast()),
                    (!formats.is_empty()).then_some(formats.as_slice()),
                    &mut texture,
                )
            };
            let made = if *exclusive
                && let Some(tiled) = crate::placedrt::tiled_desc(host, &plain, &desc1, casts)
                && create(&tiled).is_ok()
            {
                crate::placedrt::note_tiled();
                Ok(())
            } else {
                create(&desc1)
            };
            match (made, texture.take()) {
                (Ok(()), Some(t)) if crate::poolheap::hold(&t, pool_heap) => {
                    pooled.set(true);
                    crate::poolheap::note(&t);
                    return Ok(Some(t));
                }
                (made, _) => {
                    crate::poolheap::refused();
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            error = ?made.err(),
                            desc = ?d,
                            offset,
                            "a texture of the alias pool could not be placed in the pool's heap: committed instead (said \
                             once; counted)"
                        );
                    });
                }
            }
        }
        if crate::placedrt::enabled() && crate::placedrt::eligible(&plain) {
            let _zone = leila_tracy::zone!("host texture: placed in a heap of its own");
            let clear = clear_value.as_ref().map(|v| std::ptr::from_ref(v).cast());
            if let Some(p) = crate::placedrt::make(host, device, &plain, &desc1, state, clear, casts) {
                own_heap.set(Some(p.heap));
                return Ok(Some(p.texture));
            }
        }
        if let Some(placed) = crate::texheap::small::texture(host, device, &plain, &desc1, state, casts) {
            pooled.set(true);
            return Ok(Some(placed));
        }
        let _zone = leila_tracy::zone!("host texture: CreateCommittedResource3");
        let began = std::time::Instant::now();
        let made = unsafe {
            device.CreateCommittedResource3(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc1,
                D3D12_BARRIER_LAYOUT(state as i32),
                clear_value.as_ref().map(|v| std::ptr::from_ref(v).cast()),
                None::<&ID3D12ProtectedResourceSession>,
                (!formats.is_empty()).then_some(formats.as_slice()),
                &mut texture,
            )
        };
        note_slow_make(began.elapsed(), &d, texture.as_ref());
        made.map(|()| texture)
    };
    let mut made = make(&casts);
    if !casts.is_empty() && !matches!(made, Ok(Some(_))) {
        crate::formatviews::add(crate::formatviews::N::Failed, 1);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?made.as_ref().err(),
                desc = ?d,
                ?casts,
                "format views: the host refused a castable texture; made without the list, its views in another \
                 format copied into (said once; counted)"
            );
        });
        casts.clear();
        made = make(&casts);
    }
    match made {
        Ok(Some(t)) => {
            let mut pageable: Option<ID3D12Pageable> = None;
            if !pooled.get() {
                let own_heap = own_heap.take();
                match &own_heap {
                    Some(h) => crate::hostmem::placed_target(h),
                    None => crate::hostmem::committed(crate::hostmem::Pool::Textures, &heap, &t),
                }
                pageable = own_heap.as_ref().map_or_else(|| windows::core::Interface::cast(&t), windows::core::Interface::cast).ok();
                if let Some(priority) = crate::residency::for_texture_flags(d.flags) {
                    match &own_heap {
                        Some(h) => crate::residency::set_heap(&host.device, h, priority),
                        None => crate::residency::set_resource(&host.device, &t, priority),
                    }
                }
            }
            name(&t, !casts.is_empty());
            crate::host::note_texture(what, &t);
            Some((t, casts.into_boxed_slice(), pageable))
        }
        made => {
            tracing::warn!(error = ?made.err(), desc = ?d, layout = state, "no host texture");
            None
        }
    }
}

const SLOW_MAKE: std::time::Duration = std::time::Duration::from_millis(3);

fn note_slow_make(took: std::time::Duration, d: &ResourceDesc, texture: Option<&windows::Win32::Graphics::Direct3D12::ID3D12Resource>) {
    static SLOW: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
    if took < SLOW_MAKE {
        return;
    }
    let us = took.as_micros() as u64;
    let all = SLOW[1].fetch_add(us, std::sync::atomic::Ordering::Relaxed) + us;
    let count = SLOW[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if count > 200 && !count.is_multiple_of(64) {
        return;
    }
    let bytes = texture.zip(crate::host::host_if_initialized()).map_or(0, |(t, host)| {
        unsafe { host.device.GetResourceAllocationInfo(0, &[t.GetDesc()]).SizeInBytes }
    });
    let thread = std::thread::current();
    tracing::info!(
        "host texture: a creation call of its own took {:.1} ms on thread \"{}\": {}x{} f{} flags {:#x}, {} KiB; {count} over {} ms \
         since the start, {} ms in all",
        us as f64 / 1e3,
        thread.name().unwrap_or("of the title"),
        d.width,
        d.height,
        d.format,
        d.flags,
        bytes >> 10,
        SLOW_MAKE.as_millis(),
        all / 1000,
    );
}

type HostMade = (
    windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    Box<[u32]>,
    Option<windows::Win32::Graphics::Direct3D12::ID3D12Pageable>,
);

pub(crate) fn texture_memory(this: This) -> Option<(*const u8, ResourceDesc)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    (r.desc.dimension != BUFFER && !matches!(r.backing, Backing::Handle(_))).then(|| (r.data().cast_const(), r.desc))
}

pub(crate) fn buffer_bytes(this: This) -> Option<(*mut u8, u64)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    (r.desc.dimension == BUFFER).then(|| (r.data(), r.desc.width))
}

impl Resource {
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
            Backing::Handle(handle) => handle as *mut u8,
        }
    }
}

fn resource<'a>(this: This) -> &'a Resource {
    unsafe { &*this.cast::<Resource>() }
}

#[allow(clippy::too_many_arguments)]
fn hand_out_resource(
    desc: ResourceDesc,
    heap: HeapProperties,
    heap_flags: u32,
    backing: Backing,
    state: u32,
    clear: *const c_void,
    casts: &[u32],
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let resource = new_resource(desc, heap, heap_flags, backing, state, clear, casts);
    if desc.dimension != BUFFER {
        let at = std::ptr::from_ref::<Resource>(&resource) as usize;
        textures().insert(at);
        if !fills(&desc) {
            TARGETS_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(resource.data() as u64, at);
            object_changed(resource.data() as u64);
        }
    }
    if desc.dimension == BUFFER && !crate::pieces::holds(resource.data() as u64, desc.width) {
        let at = std::ptr::from_ref::<Resource>(&resource) as usize;
        crate::shadow::register(at, resource.data() as u64, desc.width);
    }
    object::hand_out(RESOURCE, resource, iid, &RESOURCE_IIDS, out)
}

fn new_resource(
    desc: ResourceDesc,
    heap: HeapProperties,
    heap_flags: u32,
    backing: Backing,
    layout: u32,
    clear: *const c_void,
    casts: &[u32],
) -> Box<Resource> {
    Box::new(Resource {
        object: Object::new(&RESOURCE_FUNCTIONS),
        desc,
        heap,
        heap_flags,
        backing,
        host: Hosted {
            made: OnceMade::new(),
            layout,
            clear: (!clear.is_null()).then(|| unsafe { clear.cast::<[u32; 5]>().read_unaligned() }),
            refused: std::sync::atomic::AtomicBool::new(false),
            placed: std::sync::atomic::AtomicBool::new(false),
            evented: std::sync::atomic::AtomicBool::new(false),
            host_written: std::sync::atomic::AtomicBool::new(false),
            locked: std::sync::atomic::AtomicBool::new(false),
            casts: casts.into(),
        },
    })
}

impl Drop for Resource {
    fn drop(&mut self) {
        if self.desc.dimension != BUFFER {
            textures().remove(&(std::ptr::from_ref::<Resource>(self) as usize));
            crate::texevents::object_released(std::ptr::from_ref::<Resource>(self).cast());
            if !fills(&self.desc) {
                let mut targets = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner());
                let at = self.data() as u64;
                if targets.get(&at) == Some(&(std::ptr::from_ref::<Resource>(self) as usize)) {
                    targets.remove(&at);
                    object_changed(at);
                }
            }
            if let Backing::Address(at) = self.backing
                && self.desc.dimension != BUFFER
                && !self.host.placed.load(std::sync::atomic::Ordering::Relaxed)
            {
                let mut addressed = ADDRESSED.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(objects) = addressed.get_mut(&(at as u64)) {
                    let this = std::ptr::from_ref::<Resource>(self) as usize;
                    objects.retain(|&o| o != this);
                    if objects.is_empty() {
                        addressed.remove(&(at as u64));
                        object_changed(at as u64);
                    }
                }
            }
        }
        crate::descriptor::forget(std::ptr::from_ref::<Resource>(self) as usize);
        let made = self.host.made.take();
        #[cfg(feature = "diagnostics")]
        if made
            .as_ref()
            .is_some_and(|made| std::sync::Arc::strong_count(&made.copy) > 1)
        {
            static OUTLIVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = OUTLIVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::debug!(
                    n,
                    desc = ?self.desc,
                    "a title texture was released while a list not yet reset, or a staged view not yet let go, \
                     holds its host copy"
                );
            }
        }
        if let Some(made) = made {
            let twin = made.twin();
            if !fills(&self.desc) {
                crate::afterreset::released(&made.copy.texture);
                if let Some(twin) = &twin {
                    crate::afterreset::released(&twin.colour.texture);
                }
            }
            crate::host::retire(made.copy);
            if let Some(twin) = twin {
                crate::host::retire(twin);
            }
        }
        if let Backing::Address(at) = self.backing {
            crate::poolheap::gone(std::ptr::from_ref::<Resource>(self) as usize, at as usize);
        }
        crate::texture::forget(std::ptr::from_ref::<Resource>(self) as usize);
        crate::hairtables::forget(std::ptr::from_ref::<Resource>(self) as usize);
        crate::copyback::buffers::forget(std::ptr::from_ref::<Resource>(self) as usize);
        if self.desc.dimension == BUFFER {
            crate::shadow::unregister(
                std::ptr::from_ref::<Resource>(self) as usize,
                self.data() as u64,
            );
        }
        if let Backing::Handle(handle) = self.backing {
            crate::mips::object_gone(handle);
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
    committed(heap, heap_flags, desc, crate::barriers::state_layout(state), clear, &[], iid, out)
}

#[allow(clippy::too_many_arguments)]
fn committed(
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    layout: u32,
    clear: *const c_void,
    casts: &[u32],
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
    tracing::trace!(
        dimension = desc.dimension,
        size = info.size,
        heap = heap.kind,
        "committed resource"
    );
    let memory = match Memory::for_resource(info, heap.kind) {
        Ok(memory) => memory,
        Err(hr) => return hr,
    };
    let made = hand_out_resource(
        desc,
        heap,
        heap_flags,
        Backing::Committed(memory),
        layout,
        clear,
        casts,
        iid,
        out,
    );
    if made == S_OK {
        evented_from_creation(unsafe { out.read() }, Creation::Committed);
    }
    made
}

#[allow(clippy::too_many_arguments)]
pub(crate) extern "system" fn create_committed3(
    _: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc1,
    layout: u32,
    clear: *const c_void,
    _protected: This,
    castable_count: u32,
    castable: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let desc = if desc.is_null() {
        None
    } else {
        let desc1 = unsafe { desc.read_unaligned() };
        if desc1.is_sampler_feedback() {
            tracing::warn!(?desc1, "sampler feedback resources are not supported");
            if !out.is_null() {
                unsafe { out.write(std::ptr::null()) };
            }
            return E_NOTIMPL;
        }
        Some(desc1.as_desc())
    };
    let casts: &[u32] = if castable_count == 0 || castable.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(castable, castable_count as usize) }
    };
    if !casts.is_empty() {
        crate::formatviews::add(crate::formatviews::N::TitleLists, 1);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::debug!(
                ?desc,
                ?casts,
                "format views: the title made a committed resource with a castable list (said once; counted)"
            );
        });
    }
    let desc_ptr = desc.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
    committed(heap, heap_flags, desc_ptr, layout, clear, casts, iid, out)
}

pub(crate) extern "system" fn create_at_address(
    this: This,
    address: u64,
    desc: *const ResourceDesc1,
    layout: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let desc1 = unsafe { desc.read_unaligned() };
    if desc1.is_sampler_feedback() {
        tracing::warn!(?desc1, "sampler feedback resources are not supported");
        if !out.is_null() {
            unsafe { out.write(std::ptr::null()) };
        }
        return E_NOTIMPL;
    }
    let (words, desc) = (unsafe { desc1_words(desc) }, desc1.as_desc());
    if address == 0 {
        return E_INVALIDARG;
    }
    if crate::mips::is_handle(address) {
        return at_handle(address, desc, &words, layout, clear, iid, out);
    }
    if !this.is_null() && desc.dimension != BUFFER && crate::pager::in_arena(address as usize, 1) {
        crate::mips::arena_texture(address, false, &words);
    }
    tracing::trace!(
        address = format_args!("{address:#x}"),
        dimension = desc.dimension,
        width = desc.width,
        layout,
        "resource at an address"
    );
    const DEFAULT: HeapProperties = HeapProperties {
        kind: 1,
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 1,
        visible_nodes: 1,
    };
    let made = hand_out_resource(
        desc,
        DEFAULT,
        0,
        Backing::Address(address as *mut u8),
        layout,
        clear,
        &[],
        iid,
        out,
    );
    if made == S_OK && !this.is_null() && !out.is_null() {
        let object = unsafe { out.read() } as usize;
        if desc.dimension == BUFFER {
            let size = desc.width.next_multiple_of(1 << 16);
            crate::poolheap::member(
                object,
                address as usize,
                (address + desc.width) as usize,
                crate::poolheap::buffer_desc(size),
                Box::default(),
            );
        } else if let Some(title) = footprint(&desc) {
            let d = host_desc(&desc);
            let plain = unsafe { std::ptr::from_ref(&d).cast::<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC>().read() };
            let casts = if crate::formatviews::casting().is_some() {
                crate::formatviews::casts_for(d.format, d.flags, d.sample_count, d.dimension, &[])
            } else {
                Vec::new()
            };
            crate::poolheap::member(object, address as usize, (address + title.size) as usize, plain, casts.into_boxed_slice());
        }
    }
    if made == S_OK && !this.is_null() && desc.dimension != BUFFER {
        let object = unsafe { out.read() } as usize;
        ADDRESSED.lock().unwrap_or_else(|e| e.into_inner()).entry(address).or_default().push(object);
        object_changed(address);
        evented_from_creation(object as This, Creation::Address);
    }
    made
}

fn at_handle(
    handle: u64,
    desc: ResourceDesc,
    words: &[u32; 14],
    layout: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let (texture, rest) = match crate::mips::object_asked(handle, words, layout) {
        crate::mips::AtHandle::Mip => {
            if !out.is_null() {
                unsafe { out.write(std::ptr::null()) };
            }
            return S_OK;
        }
        crate::mips::AtHandle::Refused => return E_OUTOFMEMORY,
        crate::mips::AtHandle::Loaded(texture, rest) => (texture, rest),
    };
    const COMMON: u32 = 0;
    const DEFAULT: HeapProperties = HeapProperties {
        kind: 1,
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 1,
        visible_nodes: 1,
    };
    let resource = new_resource(desc, DEFAULT, 0, Backing::Handle(handle), COMMON, clear, &[]);
    let host = std::sync::Arc::new(HostTexture::at_handle(texture, rest));
    resource.host.made.set(Made::ready(host, None));
    resource.host.host_written.store(true, std::sync::atomic::Ordering::Relaxed);
    object::hand_out(RESOURCE, resource, iid, &RESOURCE_IIDS, out)
}

static ADDRESSED: std::sync::Mutex<std::collections::BTreeMap<u64, Vec<usize>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

pub(crate) struct AtAddress {
    pub(crate) resource: This,
    pub(crate) placed: bool,
    pub(crate) desc: ResourceDesc,
    pub(crate) host: Option<std::sync::Arc<HostTexture>>,
}

pub(crate) fn textures_at(address: u64) -> Vec<AtAddress> {
    let at = |this: This, placed: bool| {
        let r = resource(this);
        let host = hosted(this, false).map(|made| made.copy);
        AtAddress { resource: this, placed, desc: r.desc, host }
    };
    let placed: Vec<usize> = PLACED_TEXTURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .range((address, [0; 14])..=(address, [u32::MAX; 14]))
        .map(|(_, &r)| r)
        .collect();
    let mut found: Vec<AtAddress> = placed.into_iter().map(|r| at(r as This, true)).collect();
    let addressed = ADDRESSED.lock().unwrap_or_else(|e| e.into_inner());
    found.extend(addressed.get(&address).into_iter().flatten().map(|&r| at(r as This, false)));
    drop(addressed);
    found.retain(|t| fills(&t.desc));
    found
}

pub(crate) fn object_at(address: u64) -> Option<ObjectAt> {
    if TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&address) {
        return Some(ObjectAt::HostWritten);
    }
    ADDRESSED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&address)
        .then_some(ObjectAt::Created)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn describe_at(address: u64, viewed: Option<This>) -> String {
    use std::fmt::Write;
    let one = |this: This| {
        let r = resource(this);
        let d = &r.desc;
        let fed = hosted(this, false).map(|made| made.copy.fed());
        let host = match fed {
            None => "none",
            Some(true) => "fed",
            Some(false) => "not fed",
        };
        format!(
            "{this:?} {}x{}x{} format {} levels {} flags {:#x} ({}; {}), contents {}, host copy {host}, the host wrote \
             it {}, {}",
            d.width,
            d.height,
            d.depth_or_array_size,
            d.format,
            d.mip_levels,
            d.flags,
            creation(this).name(),
            if fills(d) { "the title fills it" } else { "the host writes it" },
            if evented(this) { "from the title's events" } else { "not from the title's events" },
            crate::texture::host_wrote(this as usize),
            crate::texevents::seen(this),
        )
    };
    let mut out = String::new();
    let _ = write!(
        out,
        "{}",
        match object_at(address) {
            Some(ObjectAt::Created) => "the title's object lies there",
            Some(ObjectAt::HostWritten) => "a texture the host writes lies there",
            None => "no texture object lies there",
        }
    );
    if let Some(v) = viewed {
        let all = textures();
        if all.contains(&(v as usize)) {
            let _ = write!(out, "; the slot's view names {}", one(v));
        }
    }
    {
        let addressed = ADDRESSED.lock().unwrap_or_else(|e| e.into_inner());
        for &o in addressed.get(&address).into_iter().flatten().filter(|&&o| Some(o as This) != viewed) {
            let _ = write!(out, "; object {}", one(o as This));
        }
    }
    let placed: Vec<usize> = PLACED_TEXTURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .range((address, [0; 14])..=(address, [u32::MAX; 14]))
        .map(|(_, &p)| p)
        .collect();
    for p in placed.into_iter().filter(|&p| Some(p as This) != viewed) {
        let _ = write!(out, "; for placed views {}", one(p as This));
    }
    out
}

fn object_changed(address: u64) {
    crate::descriptor::stage::changed(address, address + 1);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectAt {
    HostWritten,
    Created,
}

pub(crate) fn placed_desc_from(desc: &[u32; 14], first: u32, mips: u32) -> [u32; 14] {
    let mut d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    d.width = (d.width >> first.min(63)).max(1);
    d.height = (d.height >> first.min(31)).max(1);
    d.mip_levels = mips.saturating_sub(first).clamp(1, u32::from(u16::MAX)) as u16;
    let mut out = [0u32; 14];
    unsafe { out.as_mut_ptr().cast::<ResourceDesc>().write_unaligned(d) };
    out
}

pub(crate) fn placed_layout(desc: &[u32; 14]) -> Option<texture::Layout> {
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER {
        return None;
    }
    let t = texture_layout(&d)?;
    Some(t.planes.first()?.layout.clone())
}

pub(crate) fn placed_host_desc(desc: &[u32; 14]) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC> {
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER {
        return None;
    }
    let d = host_desc(&d);
    Some(unsafe { std::ptr::from_ref(&d).cast::<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC>().read() })
}

pub(crate) fn placed_host_texture(desc: &[u32; 14]) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    const COPY_DEST: u32 = 0x400;
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    host_texture(&d, COPY_DEST, std::ptr::null(), None, 0).map(|(t, ..)| t)
}

static PLACED_TEXTURES: std::sync::Mutex<std::collections::BTreeMap<(u64, [u32; 14]), usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(feature = "diagnostics")]
static PLACED_RAW: std::sync::Mutex<std::collections::BTreeSet<(u64, [u32; 14])>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[cfg(feature = "diagnostics")]
static PLACED_TWINS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
pub(crate) fn placed_filler_twins() -> u64 {
    PLACED_TWINS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn placed_bytes(desc: &[u32; 14]) -> Option<u64> {
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER {
        return None;
    }
    footprint(&d).map(|f| f.size)
}

pub(crate) fn placed_desc_key(desc: &[u32; 14]) -> [u32; 14] {
    let mut key = *desc;
    key[1] = 0;
    key[13] = 0;
    key
}

pub(crate) fn placed_bytes_from(desc: &[u32; 14], first: u32) -> Option<u64> {
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if first == 0 || d.dimension == BUFFER {
        return placed_bytes(desc);
    }
    let whole = placed_bytes(desc)?;
    let Some(t) = texture_layout(&d).filter(|t| t.planes.len() == 1) else {
        return Some(whole);
    };
    let bytes = t.planes[0].layout.bytes_from(first);
    Some(bytes.next_multiple_of(t.alignment.max(1)).min(whole))
}

pub(crate) fn first_mip(view: &[u32]) -> u32 {
    const TEXTURE_2D: u32 = 4;
    const TEXTURE_2D_ARRAY: u32 = 5;
    const TEXTURE_3D: u32 = 8;
    const TEXTURE_CUBE: u32 = 9;
    const TEXTURE_CUBE_ARRAY: u32 = 10;
    match *view {
        [_, TEXTURE_2D | TEXTURE_2D_ARRAY | TEXTURE_3D | TEXTURE_CUBE | TEXTURE_CUBE_ARRAY, _, _, first, ..] => {
            first.min(15)
        }
        _ => 0,
    }
}

fn parse_texture_at_cache(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v.eq_ignore_ascii_case("1")
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

fn texture_at_cache_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_texture_at_cache(std::env::var("LEILA_TEXTURE_AT_CACHE").ok().as_deref());
        if on {
            tracing::info!("resource: LEILA_TEXTURE_AT_CACHE=1, per-thread texture_at cache enabled");
        }
        on
    })
}

const TEXTURE_AT_TLS_MAX: usize = 16_384;

struct TextureAtCache {
    entries: crate::host::FastMap<(u64, [u32; 14]), usize>,
    max: usize,
}

impl TextureAtCache {
    fn new(max: usize) -> Self {
        Self { entries: crate::host::FastMap::default(), max }
    }

    fn get_or_insert_with(
        &mut self,
        address: u64,
        key: [u32; 14],
        lookup: impl FnOnce(u64, &[u32; 14]) -> Option<usize>,
    ) -> Option<usize> {
        if let Some(&r) = self.entries.get(&(address, key)) {
            return Some(r);
        }
        let r = lookup(address, &key)?;
        if self.entries.len() >= self.max {
            self.entries.clear();
        }
        self.entries.insert((address, key), r);
        Some(r)
    }
}

pub(crate) fn texture_at(address: u64, desc: &[u32; 14]) -> Option<This> {
    #[cfg(feature = "diagnostics")]
    let raw = *desc;
    let key = placed_desc_key(desc);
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
    if !texture_at_cache_on() {
        return texture_at_table(address, &key);
    }
    thread_local! {
        static SEEN: std::cell::RefCell<TextureAtCache> =
            std::cell::RefCell::new(TextureAtCache::new(TEXTURE_AT_TLS_MAX));
    }
    SEEN.with(|s| {
        s.borrow_mut()
            .get_or_insert_with(address, key, |a, k| texture_at_table(a, k).map(|p| p as usize))
            .map(|r| r as This)
    })
}

fn texture_at_table(address: u64, desc: &[u32; 14]) -> Option<This> {
    let mut map = PLACED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&r) = map.get(&(address, *desc)) {
        return Some(r as This);
    }
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER {
        return None;
    }
    let d1 = ResourceDesc1::from_desc(d);
    let mut out = std::ptr::null();
    let made = create_at_address(
        std::ptr::null(),
        address,
        &d1,
        0,
        std::ptr::null(),
        &RESOURCE_IIDS[0],
        &mut out,
    );
    if made != S_OK {
        return None;
    }
    map.insert((address, *desc), out as usize);
    crate::texture::placed_in_host_written(address, desc);
    resource(out)
        .host
        .placed
        .store(true, std::sync::atomic::Ordering::Relaxed);
    if fills(&d) {
        let covered = ADDRESSED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&address)
            .into_iter()
            .flatten()
            .any(|&o| evented(o as This) && footprint(&resource(o as This).desc).is_some_and(|f| within(out, f.size)));
        if covered {
            resource(out).host.evented.store(true, std::sync::atomic::Ordering::Relaxed);
            crate::texevents::object_created(out, Creation::PlacedView);
        }
    }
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
    let made = hand_out_resource(
        desc,
        h.desc.properties,
        h.desc.flags,
        backing,
        crate::barriers::state_layout(state),
        clear,
        &[],
        iid,
        out,
    );
    if made == S_OK {
        evented_from_creation(unsafe { out.read() }, Creation::Heap);
    }
    made
}

extern "system" fn resource_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        RESOURCE,
        iid,
        object::is(iid, &RESOURCE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn resource_release(this: This) -> u32 {
    object::release_boxed::<Resource>(this)
}
extern "system" fn map(this: This, _sub: u32, read: *const c_void, out: *mut *mut u8) -> HRESULT {
    if let Backing::Handle(handle) = resource(this).backing {
        crate::mips::object_mapped(handle);
        if !out.is_null() {
            unsafe { out.write(handle as *mut u8) };
        }
        return S_OK;
    }
    if !out.is_null() {
        let data = resource(this).data();
        let data = if resource(this).desc.dimension == BUFFER && crate::pieces::holds(data as u64, 1) {
            crate::pieces::readable(data as u64, resource(this).desc.width, crate::pieces::Reader::Map) as *mut u8
        } else {
            data
        };
        unsafe { out.write(data) };
        if resource(this).desc.dimension != BUFFER {
            crate::texevents::object_mapped(this);
        }
        if resource(this).desc.dimension != BUFFER
            && let Some(buffer) = crate::copyback::mapped(this, read, out)
        {
            unsafe { out.write(buffer) };
        }
    }
    S_OK
}
extern "system" fn unmap(this: This, _sub: u32, _written: *const c_void) {
    if resource(this).desc.dimension != BUFFER && !matches!(resource(this).backing, Backing::Handle(_)) {
        crate::texevents::object_unmapped(this);
    }
}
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
    if at >> 40 != 0 && !matches!(r.backing, Backing::Handle(_)) {
        static ONCE: [std::sync::Once; 2] = [std::sync::Once::new(), std::sync::Once::new()];
        let backing = match r.backing {
            Backing::Committed(ref m) => format!("committed, attributes {:?}", m.attributes),
            Backing::Placed { offset, .. } => format!("placed in a heap at {offset:#x}"),
            Backing::Address(_) => "at a title address".into(),
            Backing::Handle(_) => "at a loaded handle".into(),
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

#[cfg(test)]
mod texture_at_cache_tests {
    use super::*;

    #[test]
    fn texture_at_cache_defaults_off_and_honors_enable_values() {
        assert!(!parse_texture_at_cache(None));
        assert!(!parse_texture_at_cache(Some("")));
        assert!(!parse_texture_at_cache(Some("0")));
        assert!(!parse_texture_at_cache(Some("off")));
        assert!(!parse_texture_at_cache(Some("FALSE")));
        assert!(!parse_texture_at_cache(Some(" no ")));
        assert!(!parse_texture_at_cache(Some("invalid")));

        assert!(parse_texture_at_cache(Some("1")));
        assert!(parse_texture_at_cache(Some("on")));
        assert!(parse_texture_at_cache(Some("TRUE")));
        assert!(parse_texture_at_cache(Some(" yes ")));
    }

    #[test]
    fn texture_at_tls_cache_hits_canonical_key_skips_none_and_bounds_size() {
        let mut cache = TextureAtCache::new(2);
        let mut raw_a = [0u32; 14];
        raw_a[0] = 3;
        raw_a[1] = 0xDEAD_BEEF;
        raw_a[13] = 0xCAFE_BABE;
        let mut raw_a_other_filler = raw_a;
        raw_a_other_filler[1] = 0x1111_2222;
        raw_a_other_filler[13] = 0x3333_4444;
        let key_a = placed_desc_key(&raw_a);
        assert_eq!(key_a, placed_desc_key(&raw_a_other_filler));

        let mut key_b = key_a;
        key_b[2] = 1024;
        let mut key_c = key_a;
        key_c[2] = 2048;

        let mut misses = 0u32;
        assert_eq!(
            cache.get_or_insert_with(0x1000, key_a, |_, _| {
                misses += 1;
                Some(0xA001)
            }),
            Some(0xA001)
        );
        assert_eq!(misses, 1);

        assert_eq!(
            cache.get_or_insert_with(0x1000, placed_desc_key(&raw_a_other_filler), |_, _| {
                misses += 1;
                Some(0xBAD0)
            }),
            Some(0xA001)
        );
        assert_eq!(misses, 1);

        assert_eq!(
            cache.get_or_insert_with(0x2000, key_a, |_, _| {
                misses += 1;
                None
            }),
            None
        );
        assert_eq!(
            cache.get_or_insert_with(0x2000, key_a, |_, _| {
                misses += 1;
                None
            }),
            None
        );
        assert_eq!(misses, 3);

        assert_eq!(
            cache.get_or_insert_with(0x1000, key_b, |_, _| {
                misses += 1;
                Some(0xB002)
            }),
            Some(0xB002)
        );
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(
            cache.get_or_insert_with(0x1000, key_c, |_, _| {
                misses += 1;
                Some(0xC003)
            }),
            Some(0xC003)
        );
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(misses, 5);
    }
}

#[cfg(test)]
mod resource_desc1_tests {
    use core::mem::{align_of, offset_of, size_of};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_MIP_REGION, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DESC1,
        D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        D3D12_TEXTURE_LAYOUT_UNKNOWN,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_SAMPLER_FEEDBACK_MIN_MIP_OPAQUE,
        DXGI_FORMAT_SAMPLER_FEEDBACK_MIP_REGION_USED_OPAQUE, DXGI_SAMPLE_DESC,
    };

    use super::*;

    fn plain(d: &D3D12_RESOURCE_DESC1) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: d.Dimension,
            Alignment: d.Alignment,
            Width: d.Width,
            Height: d.Height,
            DepthOrArraySize: d.DepthOrArraySize,
            MipLevels: d.MipLevels,
            Format: d.Format,
            SampleDesc: d.SampleDesc,
            Layout: d.Layout,
            Flags: d.Flags,
        }
    }

    #[test]
    fn resource_desc1_matches_d3d12_abi_layout_and_allocation_info2_stride() {
        assert_eq!(size_of::<ResourceDesc>(), size_of::<D3D12_RESOURCE_DESC>());
        assert_eq!(size_of::<D3D12_RESOURCE_DESC>(), 56);
        assert_eq!(size_of::<D3D12_RESOURCE_DESC1>(), 64);
        assert_eq!(size_of::<ResourceDesc1>(), size_of::<D3D12_RESOURCE_DESC1>());
        assert_eq!(align_of::<ResourceDesc1>(), align_of::<D3D12_RESOURCE_DESC1>());
        assert_eq!(
            offset_of!(D3D12_RESOURCE_DESC1, Flags) + size_of::<u32>(),
            offset_of!(D3D12_RESOURCE_DESC1, SamplerFeedbackMipRegion),
            "SamplerFeedbackMipRegion follows Flags in D3D12_RESOURCE_DESC's 4-byte tail padding"
        );

        let descs = [
            D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: Default::default(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: Default::default(),
                SamplerFeedbackMipRegion: D3D12_MIP_REGION {
                    Width: 1,
                    Height: 2,
                    Depth: 3,
                },
            },
            D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: 512,
                Height: 256,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: Default::default(),
                SamplerFeedbackMipRegion: D3D12_MIP_REGION {
                    Width: 4,
                    Height: 4,
                    Depth: 1,
                },
            },
            D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: 192 * 1024,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: Default::default(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: Default::default(),
                SamplerFeedbackMipRegion: D3D12_MIP_REGION {
                    Width: 8,
                    Height: 8,
                    Depth: 1,
                },
            },
        ];
        assert_eq!(size_of_val(&descs), 3 * 64);

        let plain_descs = descs.each_ref().map(plain);
        let mut expected_total = AllocationInfo {
            size: 0,
            alignment: 0,
        };
        allocation_info(
            &mut expected_total,
            std::ptr::null(),
            0,
            plain_descs.len() as u32,
            plain_descs.as_ptr().cast::<ResourceDesc>(),
        );

        let mut total = AllocationInfo {
            size: 0,
            alignment: 0,
        };
        let mut each = [
            AllocationInfo1 {
                offset: 0,
                alignment: 0,
                size: 0,
            },
            AllocationInfo1 {
                offset: 0,
                alignment: 0,
                size: 0,
            },
            AllocationInfo1 {
                offset: 0,
                alignment: 0,
                size: 0,
            },
        ];
        allocation_info2(
            &mut total,
            std::ptr::null(),
            0,
            descs.len() as u32,
            descs.as_ptr().cast::<ResourceDesc1>(),
            each.as_mut_ptr(),
        );
        assert_eq!(each[0].offset, 0);
        assert_eq!(each[0].size, KIB_64);
        assert_eq!(each[0].alignment, KIB_64);
        assert!(each[1].size >= 512 * 256 * 4);
        assert_eq!(each[1].offset, KIB_64.next_multiple_of(each[1].alignment));
        assert_eq!(
            each[2].offset,
            (each[1].offset + each[1].size).next_multiple_of(KIB_64)
        );
        assert_eq!(each[2].size, 192 * 1024);
        assert_eq!(each[2].alignment, KIB_64);
        assert_eq!(total.size, expected_total.size);
        assert_eq!(total.alignment, expected_total.alignment);
        assert_eq!(total.size, each[2].offset + each[2].size);

        #[repr(align(8))]
        struct MisalignedBuf([u8; 4 + 3 * 64]);
        let mut unaligned = MisalignedBuf([0u8; 4 + 3 * 64]);
        unsafe {
            std::ptr::copy_nonoverlapping(
                descs.as_ptr().cast::<u8>(),
                unaligned.0.as_mut_ptr().add(4),
                size_of_val(&descs),
            );
        }
        let unaligned_ptr = unsafe { unaligned.0.as_ptr().add(4) }.cast::<ResourceDesc1>();
        assert_eq!(unaligned_ptr as usize % 8, 4);

        let mut unaligned_total = AllocationInfo {
            size: 0,
            alignment: 0,
        };
        let mut unaligned_each = [
            AllocationInfo1 {
                offset: 0,
                alignment: 0,
                size: 0,
            },
            AllocationInfo1 {
                offset: 0,
                alignment: 0,
                size: 0,
            },
            AllocationInfo1 {
                offset: 0,
                alignment: 0,
                size: 0,
            },
        ];
        allocation_info2(
            &mut unaligned_total,
            std::ptr::null(),
            0,
            descs.len() as u32,
            unaligned_ptr,
            unaligned_each.as_mut_ptr(),
        );
        assert_eq!(unaligned_total.size, total.size);
        assert_eq!(unaligned_total.alignment, total.alignment);
        for i in 0..3 {
            assert_eq!(unaligned_each[i].offset, each[i].offset);
            assert_eq!(unaligned_each[i].alignment, each[i].alignment);
            assert_eq!(unaligned_each[i].size, each[i].size);
        }
    }

    #[test]
    fn create_committed3_and_create_at_address_accept_desc1_without_reading_padding_or_requiring_align8() {
        use std::mem::MaybeUninit;

        let mut raw = [MaybeUninit::<u32>::uninit(); 16];
        raw[0].write(3);
        raw[2].write(0x1_0000);
        raw[3].write(0);
        raw[4].write(512);
        raw[5].write(0);
        raw[6].write(256);
        raw[7].write(1 | (4 << 16));
        raw[8].write(28);
        raw[9].write(1);
        raw[10].write(0);
        raw[11].write(0);
        raw[12].write(0x4);
        raw[13].write(0xCAFE_BABE);
        raw[14].write(0xBAAD_F00D);
        raw[15].write(0x1234_5678);

        let words = unsafe { desc1_words(raw.as_ptr().cast::<ResourceDesc1>()) };
        assert_eq!(words[0], 3);
        assert_eq!(
            words[1], 0,
            "struct alignment padding word 1 must be zeroed"
        );
        assert_eq!(words[2], 0x1_0000);
        assert_eq!(words[4], 512);
        assert_eq!(words[6], 256);
        assert_eq!(words[7], 1 | (4 << 16));
        assert_eq!(words[8], 28);
        assert_eq!(words[9], 1);
        assert_eq!(words[12], 0x4);
        assert_eq!(
            words[13], 0,
            "SamplerFeedbackMipRegion.Width at word 13 must not leak into 14-word desc"
        );
        assert_eq!(placed_desc_key(&words), words);

        let desc1 = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: 4096,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: Default::default(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: Default::default(),
            SamplerFeedbackMipRegion: D3D12_MIP_REGION {
                Width: 4,
                Height: 8,
                Depth: 1,
            },
        };
        #[repr(align(8))]
        struct MisalignedDesc1([u8; 4 + 64]);
        let mut unaligned_desc1 = MisalignedDesc1([0u8; 4 + 64]);
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const desc1).cast::<u8>(),
                unaligned_desc1.0.as_mut_ptr().add(4),
                size_of::<D3D12_RESOURCE_DESC1>(),
            );
        }
        let desc1_ptr = unsafe { unaligned_desc1.0.as_ptr().add(4) }.cast::<ResourceDesc1>();
        assert_eq!(desc1_ptr as usize % 8, 4);

        let heap = HeapProperties {
            kind: 1,
            cpu_pages: 0,
            pool: 0,
            creation_nodes: 1,
            visible_nodes: 1,
        };
        let casts = [28u32, 29u32];

        let mut out = std::ptr::null();
        assert_eq!(
            create_committed3(
                std::ptr::null(),
                &heap,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_committed3(
                std::ptr::null(),
                &heap,
                0,
                desc1_ptr,
                0,
                std::ptr::null(),
                std::ptr::null(),
                casts.len() as u32,
                casts.as_ptr(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert!(!out.is_null());
        assert_eq!(resource(out).desc.dimension, BUFFER);
        assert_eq!(resource(out).desc.width, 4096);
        assert_eq!(&*resource(out).host.casts, &casts);
        assert_eq!(resource_release(out), 0);

        let backing = [0u8; 4096];
        let addr = backing.as_ptr() as u64;
        let mut placed_out = std::ptr::null();
        assert_eq!(
            create_at_address(
                std::ptr::null(),
                addr,
                std::ptr::null(),
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut placed_out,
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_at_address(
                std::ptr::null(),
                0,
                desc1_ptr,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut placed_out,
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_at_address(
                std::ptr::null(),
                addr,
                desc1_ptr,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut placed_out,
            ),
            S_OK
        );
        assert!(!placed_out.is_null());
        assert_eq!(resource(placed_out).desc.dimension, BUFFER);
        assert_eq!(resource(placed_out).desc.width, 4096);
        assert_eq!(gpu_address(placed_out), addr);
        assert_eq!(resource_release(placed_out), 0);
    }

    #[test]
    fn desc1_entry_points_reject_sampler_feedback_formats() {
        let valid_buf = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: Default::default(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: Default::default(),
            SamplerFeedbackMipRegion: Default::default(),
        };
        let valid_tex = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 512,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: Default::default(),
            SamplerFeedbackMipRegion: Default::default(),
        };
        let heap = HeapProperties {
            kind: 1,
            cpu_pages: 0,
            pool: 0,
            creation_nodes: 1,
            visible_nodes: 1,
        };
        let backing = [0u8; 4096];
        let addr = backing.as_ptr() as u64;
        let sentinel: This = (&raw const heap).cast::<Object>();

        for format in [
            DXGI_FORMAT_SAMPLER_FEEDBACK_MIN_MIP_OPAQUE,
            DXGI_FORMAT_SAMPLER_FEEDBACK_MIP_REGION_USED_OPAQUE,
        ] {
            let feedback_tex = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: 512,
                Height: 256,
                DepthOrArraySize: 1,
                MipLevels: 4,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                SamplerFeedbackMipRegion: D3D12_MIP_REGION {
                    Width: 4,
                    Height: 4,
                    Depth: 1,
                },
            };
            let descs = [valid_buf, feedback_tex, valid_tex];

            #[repr(align(8))]
            struct MisalignedBuf([u8; 4 + 3 * 64]);
            let mut unaligned = MisalignedBuf([0u8; 4 + 3 * 64]);
            unsafe {
                std::ptr::copy_nonoverlapping(
                    descs.as_ptr().cast::<u8>(),
                    unaligned.0.as_mut_ptr().add(4),
                    size_of_val(&descs),
                );
            }
            let unaligned_array_ptr =
                unsafe { unaligned.0.as_ptr().add(4) }.cast::<ResourceDesc1>();
            let unaligned_feedback_ptr = unsafe { unaligned_array_ptr.add(1) };
            assert_eq!(unaligned_array_ptr as usize % 8, 4);
            assert_eq!(unaligned_feedback_ptr as usize % 8, 4);
            assert!(!unsafe { unaligned_array_ptr.read_unaligned() }.is_sampler_feedback());
            assert!(unsafe { unaligned_feedback_ptr.read_unaligned() }.is_sampler_feedback());

            let mut single_total = AllocationInfo {
                size: 123,
                alignment: 456,
            };
            let mut single_each = AllocationInfo1 {
                offset: 1,
                alignment: 2,
                size: 3,
            };
            allocation_info2(
                &mut single_total,
                std::ptr::null(),
                0,
                1,
                unaligned_feedback_ptr,
                &mut single_each,
            );
            assert_eq!(
                single_total,
                AllocationInfo {
                    size: u64::MAX,
                    alignment: 0,
                }
            );
            assert_eq!(
                single_each,
                AllocationInfo1 {
                    offset: u64::MAX,
                    alignment: 0,
                    size: u64::MAX,
                }
            );

            let mut multi_total = AllocationInfo {
                size: 123,
                alignment: 456,
            };
            let mut multi_each = [AllocationInfo1 {
                offset: 11,
                alignment: 22,
                size: 33,
            }; 3];
            allocation_info2(
                &mut multi_total,
                std::ptr::null(),
                0,
                descs.len() as u32,
                unaligned_array_ptr,
                multi_each.as_mut_ptr(),
            );
            assert_eq!(
                multi_total,
                AllocationInfo {
                    size: u64::MAX,
                    alignment: 0,
                }
            );
            assert_eq!(
                multi_each[0],
                AllocationInfo1 {
                    offset: 0,
                    alignment: KIB_64,
                    size: KIB_64,
                }
            );
            assert_eq!(
                multi_each[1],
                AllocationInfo1 {
                    offset: u64::MAX,
                    alignment: 0,
                    size: u64::MAX,
                }
            );

            let casts = [28u32];
            let mut committed_out: This = sentinel;
            assert_eq!(
                create_committed3(
                    std::ptr::null(),
                    &heap,
                    0,
                    unaligned_feedback_ptr,
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                    casts.len() as u32,
                    casts.as_ptr(),
                    &RESOURCE_IIDS[0],
                    &mut committed_out,
                ),
                E_NOTIMPL
            );
            assert!(committed_out.is_null());

            let mut placed_out: This = sentinel;
            assert_eq!(
                create_at_address(
                    std::ptr::null(),
                    addr,
                    unaligned_feedback_ptr,
                    0,
                    std::ptr::null(),
                    &RESOURCE_IIDS[0],
                    &mut placed_out,
                ),
                E_NOTIMPL
            );
            assert!(placed_out.is_null());
        }
    }
}

#[cfg(test)]
mod once_made_tests {
    use super::OnceMade;
    use std::sync::{Arc, Barrier};

    #[test]
    fn a_made_value_is_read_without_making_it_again() {
        let slot: OnceMade<u32> = OnceMade::new();
        let mut calls = 0;
        assert_eq!(slot.get_or_make(false, || { calls += 1; Some(7) }), None);
        assert_eq!(calls, 0, "a reader with make=false never makes it");
        assert_eq!(slot.get_or_make(true, || { calls += 1; Some(7) }), Some(7));
        assert_eq!(slot.get_or_make(true, || { calls += 1; Some(9) }), Some(7));
        assert_eq!(slot.get_or_make(false, || { calls += 1; Some(9) }), Some(7));
        assert_eq!(slot.get(), Some(&7));
        assert_eq!(calls, 1);
    }

    #[test]
    fn a_making_in_progress_holds_readers_until_the_value_is_there() {
        let slot: Arc<OnceMade<u32>> = Arc::new(OnceMade::new());
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let maker = {
            let slot = slot.clone();
            let entered = entered.clone();
            let release = release.clone();
            std::thread::spawn(move || {
                slot.get_or_make(true, || {
                    entered.wait();
                    release.wait();
                    Some(42)
                })
            })
        };
        entered.wait();
        let reader = {
            let slot = slot.clone();
            std::thread::spawn(move || slot.get_or_make(false, || None))
        };
        release.wait();
        assert_eq!(maker.join().unwrap(), Some(42));
        assert_eq!(reader.join().unwrap(), Some(42));
        assert_eq!(slot.get(), Some(&42));
    }

    #[test]
    fn take_removes_the_value_once() {
        let mut slot: OnceMade<u32> = OnceMade::new();
        assert_eq!(slot.get_or_make(true, || Some(5)), Some(5));
        assert_eq!(slot.take(), Some(5));
        assert_eq!(slot.take(), None);
        assert!(slot.get().is_none());
    }
}

#[cfg(test)]
mod host_query_cache_tests {
    use super::*;

    #[test]
    fn repeated_queries_use_the_cached_answer_and_the_cache_is_bounded() {
        let cache: std::sync::Mutex<Option<std::collections::HashMap<u32, u64>>> =
            std::sync::Mutex::new(None);
        let asked = std::cell::Cell::new(0u32);
        let query = |key: u32, answer: u64| {
            cached_query(&cache, 2, key, || {
                asked.set(asked.get() + 1);
                answer
            })
        };
        assert_eq!(query(1, 10), 10);
        assert_eq!(query(1, 11), 10, "a hit keeps the first answer");
        assert_eq!(asked.get(), 1);
        assert_eq!(query(2, 20), 20);
        assert_eq!(query(2, 21), 20);
        assert_eq!(asked.get(), 2);
        assert_eq!(query(3, 30), 30);
        assert_eq!(asked.get(), 3);
        assert_eq!(query(3, 31), 30);
        assert_eq!(asked.get(), 3);
        assert_eq!(query(1, 12), 12, "the first key was cleared at the cap");
        assert_eq!(asked.get(), 4);
    }

    #[test]
    fn host_desc_key_covers_every_field_of_the_description() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let base = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 512,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let key = HostDescKey::of(&base);
        assert_eq!(key, HostDescKey::of(&base));
        let changes: [fn(&mut D3D12_RESOURCE_DESC); 10] = [
            |d| d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            |d| d.Alignment = 1 << 16,
            |d| d.Width += 1,
            |d| d.Height += 1,
            |d| d.DepthOrArraySize += 1,
            |d| d.MipLevels += 1,
            |d| d.Format = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            |d| d.SampleDesc.Count = 2,
            |d| d.SampleDesc.Quality = 1,
            |d| {
                d.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
                d.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
            },
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut changed = base;
            change(&mut changed);
            assert_ne!(key, HostDescKey::of(&changed), "change {i}");
        }
    }
}

#[cfg(test)]
mod copyable_footprints_tests {
    use super::*;

    fn tex2d_desc(format: u32, width: u64, height: u32, mips: u16, array_size: u16) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width,
            height,
            depth_or_array_size: array_size,
            mip_levels: mips,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0,
        }
    }

    #[test]
    fn copyable_footprints_handles_depth_stencil_planes_and_relative_base() {
        let desc = tex2d_desc(20, 16, 8, 1, 2);
        let mut layouts = [NO_FOOTPRINT; 4];
        let mut rows = [0u32; 4];
        let mut row_sizes = [0u64; 4];
        let mut total = 0u64;
        copyable_footprints(
            std::ptr::null(),
            &desc,
            0,
            4,
            128,
            layouts.as_mut_ptr(),
            rows.as_mut_ptr(),
            row_sizes.as_mut_ptr(),
            &mut total,
        );
        assert_eq!(layouts[0].format, 39);
        assert_eq!(layouts[0].row_pitch, 512);
        assert_eq!(layouts[0].offset, 128);
        assert_eq!(row_sizes[0], 64);
        assert_eq!(rows[0], 8);
        assert_eq!(layouts[1].offset, 4224);
        assert_eq!(layouts[2].format, 60);
        assert_eq!(layouts[2].row_pitch, 512);
        assert_eq!(layouts[2].offset, 8320);
        assert_eq!(row_sizes[2], 16);
        assert_eq!(rows[2], 8);
        assert_eq!(layouts[3].offset, 12416);
        assert_eq!(total, 15888);
        assert!(subresource(&desc, 4).is_none());

        let small = tex2d_desc(28, 1, 1, 1, 2);
        let mut small_layouts = [NO_FOOTPRINT; 2];
        let mut small_rows = [0u32; 2];
        let mut small_row_sizes = [0u64; 2];
        let mut small_total = 0u64;
        copyable_footprints(
            std::ptr::null(),
            &small,
            0,
            2,
            64,
            small_layouts.as_mut_ptr(),
            small_rows.as_mut_ptr(),
            small_row_sizes.as_mut_ptr(),
            &mut small_total,
        );
        assert_eq!(small_layouts[0].offset, 64);
        assert_eq!(small_layouts[1].offset, 576);
        assert_eq!(small_total, 516);
    }

    #[test]
    fn texel_block_handles_packed_2x1_formats() {
        for fmt in [68u32, 69] {
            let desc = tex2d_desc(fmt, 6, 3, 1, 1);
            let (fp, rows, row_size) = subresource(&desc, 0).expect("packed 2x1 even width");
            assert_eq!((fp.width, fp.height, rows, row_size), (6, 3, 3, 12));
            assert_eq!(fp.row_pitch, 256);

            let odd = tex2d_desc(fmt, 5, 3, 1, 1);
            let (fp, rows, row_size) = subresource(&odd, 0).expect("packed 2x1 odd width");
            assert_eq!((fp.width, fp.height, rows, row_size), (6, 3, 3, 12));
            assert_eq!(fp.row_pitch, 256);

            let odd_fp = PlacedFootprint {
                offset: 0,
                format: fmt,
                width: 5,
                height: 3,
                depth: 1,
                row_pitch: 256,
            };
            assert_eq!(odd_fp.bytes(), Some(256 * 2 + 12));
            let (host, info) = odd_fp.host_rows().expect("host_rows");
            assert_eq!(host.row_pitch, 256);
            assert_eq!(info, [256 * 3, 12, 3, 256]);
        }
    }

    #[test]
    fn copyable_footprints_rejects_overflow_near_u64_max() {
        let small = tex2d_desc(28, 1, 1, 1, 3);
        let mut layouts = [NO_FOOTPRINT; 3];
        let mut rows = [0u32; 3];
        let mut row_sizes = [0u64; 3];
        let mut total = 0u64;
        copyable_footprints(
            std::ptr::null(),
            &small,
            0,
            3,
            u64::MAX - 255,
            layouts.as_mut_ptr(),
            rows.as_mut_ptr(),
            row_sizes.as_mut_ptr(),
            &mut total,
        );
        assert_eq!(total, u64::MAX);
        assert_eq!(layouts[0].offset, u64::MAX - 255);
        assert_eq!(rows[0], 1);
        assert_eq!(row_sizes[0], 4);
        for i in 1..3 {
            assert_eq!(layouts[i], NO_FOOTPRINT);
            assert_eq!(rows[i], u32::MAX);
            assert_eq!(row_sizes[i], u64::MAX);
        }

        let ds = tex2d_desc(20, 16, 8, 1, 2);
        let mut ds_layouts = [NO_FOOTPRINT; 4];
        let mut ds_rows = [0u32; 4];
        let mut ds_row_sizes = [0u64; 4];
        let mut ds_total = 0u64;
        copyable_footprints(
            std::ptr::null(),
            &ds,
            0,
            4,
            u64::MAX - 255,
            ds_layouts.as_mut_ptr(),
            ds_rows.as_mut_ptr(),
            ds_row_sizes.as_mut_ptr(),
            &mut ds_total,
        );
        assert_eq!(ds_total, u64::MAX);
        assert_eq!(ds_layouts, [NO_FOOTPRINT; 4]);
        assert_eq!(ds_rows, [u32::MAX; 4]);
        assert_eq!(ds_row_sizes, [u64::MAX; 4]);

        let one = tex2d_desc(28, 1, 1, 1, 1);
        let mut one_layout = [NO_FOOTPRINT; 1];
        let mut one_rows = [0u32; 1];
        let mut one_row_sizes = [0u64; 1];
        let mut one_total = 0u64;
        copyable_footprints(
            std::ptr::null(),
            &one,
            0,
            1,
            u64::MAX,
            one_layout.as_mut_ptr(),
            one_rows.as_mut_ptr(),
            one_row_sizes.as_mut_ptr(),
            &mut one_total,
        );
        assert_eq!(one_total, u64::MAX);
        assert_eq!(one_layout[0], NO_FOOTPRINT);
        assert_eq!(one_rows[0], u32::MAX);
        assert_eq!(one_row_sizes[0], u64::MAX);

        let mut wrap_layouts = [NO_FOOTPRINT; 2];
        let mut wrap_rows = [0u32; 2];
        let mut wrap_row_sizes = [0u64; 2];
        let mut wrap_total = 0u64;
        copyable_footprints(
            std::ptr::null(),
            &one,
            u32::MAX,
            2,
            0,
            wrap_layouts.as_mut_ptr(),
            wrap_rows.as_mut_ptr(),
            wrap_row_sizes.as_mut_ptr(),
            &mut wrap_total,
        );
        assert_eq!(wrap_total, u64::MAX);
        assert_eq!(wrap_layouts, [NO_FOOTPRINT; 2]);
        assert_eq!(wrap_rows, [u32::MAX; 2]);
        assert_eq!(wrap_row_sizes, [u64::MAX; 2]);
    }
}

#[cfg(test)]
mod depth_twin_tests {
    use super::*;

    fn depth_desc(format: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 64,
            height: 64,
            depth_or_array_size: 1,
            mip_levels: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 6,
        }
    }

    #[test]
    fn depth_twin_formats_match_the_original_allocation_rules() {
        for (depth, colour, stencil) in [(40, 39, false), (55, 53, false), (20, 60, true), (45, 60, true), (118, 60, true)] {
            let format = twin_format(&depth_desc(depth)).expect("depth format allowed as UAV");
            assert_eq!((format.colour, format.stencil), (colour, stencil));
        }
        let depth = depth_desc(40);
        assert!(twin_format(&ResourceDesc { sample_count: 4, ..depth }).is_none());
        assert!(twin_format(&ResourceDesc { flags: 2, ..depth }).is_none());
        assert!(twin_format(&ResourceDesc { dimension: BUFFER, ..depth }).is_none());
        assert!(twin_format(&depth_desc(28)).is_none());
    }
}
