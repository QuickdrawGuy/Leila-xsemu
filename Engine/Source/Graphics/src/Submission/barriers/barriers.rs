use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_TYPE_GLOBAL, D3D12_BARRIER_TYPE_TEXTURE,
    D3D12_COMMAND_LIST_TYPE_COMPUTE,
    D3D12_GLOBAL_BARRIER, D3D12_TEXTURE_BARRIER, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::waits::{By, Fewer};

mod fewer;
pub(crate) use fewer::Reads;

pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
const SYNC_DEPTH_STENCIL: u32 = 0x20;
pub(crate) const SYNC_COMPUTE_SHADING: u32 = 0x80;
pub(crate) const SYNC_COPY: u32 = 0x200;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
const SYNC_BUILD_RTAS: u32 = 0x80_0000;
const SYNC_COPY_RTAS: u32 = 0x100_0000;
pub(crate) const ACCESS_COMMON: u32 = 0;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_RTAS_READ: u32 = 0x4000;
const ACCESS_RTAS_WRITE: u32 = 0x8000;
const ACCESS_NO_ACCESS: u32 = 0x8000_0000;
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
const LAYOUT_GENERIC_READ: u32 = 1;
const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
pub(crate) const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
const LAYOUT_DISPLAYED: u32 = 31;

const SYNC_IMAGE: u32 = 0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x2000 | 0x10000;

const LAYOUTS: [u32; 5] = [0x80 | 0x400 | 0x800 | 0x10, 0x80 | 0x800 | 0x40 | 0x2000 | 0x10000, 0x8, 0x20 | 0x40, 0x1000];

const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}

#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

#[repr(C)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}

impl TextureRecord {
    fn needs_twin(&self) -> bool {
        self.layout.contains(&LAYOUT_UNORDERED_ACCESS)
            || (self.access[0] | self.access[1]) & ACCESS_UNORDERED_ACCESS != 0
    }
}
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    flags: u32,
}

pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23 | 26 | 29)
}

fn twin_copy_kind(from: u32, to: u32, flags: u32) -> Option<bool> {
    const DISCARD: u32 = 1;
    if flags & DISCARD != 0 {
        return None;
    }
    if to == LAYOUT_UNORDERED_ACCESS && !matches!(from, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
        Some(true)
    } else if from == LAYOUT_UNORDERED_ACCESS && !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
        Some(false)
    } else {
        None
    }
}

pub(crate) fn keep_srv_layout() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_KEEP_SRV_LAYOUT"))
}

pub(crate) fn is_read_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_COMMON
            | LAYOUT_GENERIC_READ
            | LAYOUT_DEPTH_STENCIL_READ
            | LAYOUT_SHADER_RESOURCE
            | LAYOUT_COPY_SOURCE
            | LAYOUT_RESOLVE_SOURCE
            | LAYOUT_SHADING_RATE_SOURCE
            | 18
            | LAYOUT_DIRECT_GENERIC_READ
            | 21
            | 22
    )
}

fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    side_with(layout, access, sync, depth_unordered, keep_srv_layout())
}

fn side_with(layout: u32, access: u32, sync: u32, depth_unordered: bool, keep_srv: bool) -> (u32, u32, u32) {
    let layout = shared_layout(layout);
    let with_copy = |sync: u32| if sync & SYNC_ALL != 0 || sync == SYNC_NONE { sync } else { sync | SYNC_COPY };
    let (layout, access, sync) = match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ if !keep_srv => {
            let layout = if layout == LAYOUT_SHADER_RESOURCE { LAYOUT_GENERIC_READ } else { layout };
            if access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        _ => (layout, access, sync),
    };
    let sync = if sync & SYNC_ALL != 0 || (sync == SYNC_NONE && access != ACCESS_NO_ACCESS) {
        SYNC_ALL
    } else {
        sync
    };
    let sync = if crate::queues::async_compute() && !valid_scope(sync, access, false) {
        SYNC_ALL
    } else {
        sync
    };
    (layout, access, sync)
}

fn after_side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> ((u32, u32, u32), bool) {
    let (layout, access, sync) = side(layout, access, sync, depth_unordered);
    let terminal = sync == SYNC_NONE;
    let native = if layout != LAYOUT_UNDEFINED && terminal {
        (layout, ACCESS_COMMON, SYNC_ALL)
    } else {
        (layout, access, sync)
    };
    (native, terminal)
}

pub(crate) fn scope_cut(
    scope: &mut std::collections::HashMap<usize, bool, impl std::hash::BuildHasher>,
    named: impl IntoIterator<Item = (usize, bool, bool), IntoIter: Clone>,
) -> bool {
    let named = named.into_iter();
    let cut = named.clone().any(|(t, before_none, _)| scope.get(&t).is_some_and(|after_none| *after_none || before_none));
    if cut {
        scope.clear();
    }
    for (t, _, after_none) in named {
        *scope.entry(t).or_insert(false) |= after_none;
    }
    cut
}

pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    match side(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
}

pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

pub(crate) fn holds(layout: u32, access: u32) -> bool {
    match access {
        ACCESS_SHADER_RESOURCE => matches!(layout, 0 | 1 | 6 | 18 | 19 | 21),
        ACCESS_COPY_SOURCE => matches!(layout, 0 | 1 | 7 | 18 | 19 | 22),
        ACCESS_COPY_DEST => matches!(layout, 0 | 8 | 18 | 23),
        ACCESS_UNORDERED_ACCESS => matches!(layout, LAYOUT_UNORDERED_ACCESS | 18 | 20),
        _ => false,
    }
}

pub(crate) fn subresource_in_range(shape: [u32; 3], sub: [u32; 6], subresource: u32) -> bool {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return false;
    };
    if subresource >= total {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == u32::MAX || sub[0] == subresource;
    }
    let mip = subresource % mips;
    let slice = (subresource / mips) % slices;
    let plane = subresource / (mips * slices);
    mip >= sub[0]
        && mip < sub[0].saturating_add(sub[1])
        && slice >= sub[2]
        && slice < sub[2].saturating_add(sub[3])
        && plane >= sub[4]
        && plane < sub[4].saturating_add(sub[5])
}

pub(crate) fn resolve_subresource_layout(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    let [mips, slices, planes] = shape;
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if subresource >= total {
        return None;
    }
    let mut layout = initial;
    for (sub, stated) in entries {
        if subresource_in_range(shape, sub, subresource) {
            layout = stated;
        }
    }
    Some(layout)
}

pub(crate) fn bracket(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>) {
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in texture.layouts() {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around(&texture.texture, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    around_with(texture, sub, layout, access, keep_srv_layout())
}

fn around_with(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32, keep_srv: bool) -> [Texture; 2] {
    use windows::core::Interface;
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    let resource = texture.as_raw();
    let (sync, held) = if layout == LAYOUT_UNDEFINED {
        (SYNC_NONE, ACCESS_NO_ACCESS)
    } else if matches!(layout, LAYOUT_SHADER_RESOURCE | 21) && keep_srv {
        (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE)
    } else if !crate::queues::async_compute()
        && crate::perf_flags::opt_barrier_bracket_scope()
        && let Some(held) = layout_access(layout)
        && let Some(sync) = access_sync(held)
    {
        (sync, held)
    } else {
        (SYNC_ALL, ACCESS_COMMON)
    };
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, sync], access: [access, held], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

pub(crate) fn bracket_in_list(
    list: &HostList,
    texture: &std::sync::Arc<crate::resource::HostTexture>,
    fallback_layout: u32,
    access: u32,
) -> (Vec<Texture>, Vec<Texture>) {
    if !keep_srv_layout() || texture.rest().is_some() {
        return (Vec::new(), Vec::new());
    }
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in list.layouts_for_read_copy(texture, fallback_layout) {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around(&texture.texture, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

fn layout_access(layout: u32) -> Option<u32> {
    const DEPTH_READ: u32 = 0x40;
    const DEPTH_WRITE: u32 = 0x20;
    const RESOLVE_SOURCE: u32 = 0x2000;
    const SHADING_RATE_SOURCE: u32 = 0x10000;
    Some(match layout {
        0 | 18 | 24 | 31 => {
            ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST | ACCESS_COPY_SOURCE | ACCESS_UNORDERED_ACCESS
        }
        1 | 19 => {
            ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE | DEPTH_READ | RESOLVE_SOURCE | SHADING_RATE_SOURCE
        }
        25 => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
        2 => 0x8,
        3 | 20 | 26 => ACCESS_UNORDERED_ACCESS,
        4 => DEPTH_WRITE | DEPTH_READ,
        5 => DEPTH_READ,
        6 | 21 | 27 => ACCESS_SHADER_RESOURCE,
        7 | 22 | 28 => ACCESS_COPY_SOURCE,
        8 | 23 | 29 => ACCESS_COPY_DEST,
        9 => RESOLVE_SOURCE,
        10 => 0x1000,
        11 => SHADING_RATE_SOURCE,
        _ => return None,
    })
}

fn access_sync(access: u32) -> Option<u32> {
    const SHADERS: u32 = 0x2 | 0x8 | 0x10 | 0x80 | 0x1000;
    const AS: u32 = 0x80 | 0x100 | 0x1000 | 0x80_0000 | 0x100_0000;
    let known = 0x1
        | 0x2
        | 0x4
        | 0x8
        | 0x10
        | 0x20
        | 0x40
        | 0x80
        | 0x200
        | 0x400
        | 0x800
        | 0x1000
        | 0x2000
        | 0x4000
        | 0x8000
        | 0x10000;
    if access == 0 || access & !known != 0 {
        return None;
    }
    let mut sync = 0u32;
    for (bits, stages) in [
        (0x1, 0x2 | 0x8 | 0x1000),
        (0x2, SHADERS),
        (0x4, 0x2 | 0x4),
        (0x8, 0x2 | 0x40),
        (0x10, SHADERS | 0x100 | 0x4000 | 0x8000),
        (0x60, 0x2 | 0x20),
        (0x80, SHADERS | 0x100 | 0x80_0000),
        (0x200, 0x800),
        (0xC00, 0x200),
        (0x3000, 0x400),
        (0xC000, AS),
        (0x10000, 0x10 | 0x1000),
    ] {
        if access & bits != 0 {
            sync |= stages;
        }
    }
    Some(sync)
}

pub(crate) fn unordered_around(texture: &ID3D12Resource, layout: u32) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.as_raw();
    let sub = [0, 0, 0, 0, 0, 0];
    let (to, sync, access) = (LAYOUT_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS);
    [
        Texture { sync: [SYNC_ALL, sync], access: [ACCESS_COMMON, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [sync, SYNC_ALL], access: [access, ACCESS_COMMON], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

#[cfg(feature = "diagnostics")]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn read_first_in_list(
    list: &HostList,
    texture: &std::sync::Arc<crate::resource::HostTexture>,
    last: u32,
    depth: bool,
) -> Option<Option<[Texture; 2]>> {
    if let Some(pair) = read_first(&texture.texture, last, depth) {
        return Some(Some(pair));
    }
    if !keep_srv_layout() || texture.rest().is_some() {
        return Some(None);
    }
    let layout = list.layout_of_now(texture, 0)?;
    if holds(layout, ACCESS_COPY_SOURCE) {
        return Some(None);
    }
    Some(Some(around(&texture.texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE)))
}

pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => {
            crate::waits::noted(None, By::Passes);
            record(&list7, &[], barriers);
        }
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

pub(crate) fn depth_written(texture: &crate::resource::HostTexture) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

pub(crate) const FULL: Global = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };

fn expand_sync(s: u32) -> u32 {
    const SYNC_DRAW: u32 = 0x2;
    const SYNC_INDEX_INPUT: u32 = 0x4;
    const SYNC_VERTEX_SHADING: u32 = 0x8;
    const SYNC_PIXEL_SHADING: u32 = 0x10;
    const SYNC_RENDER_TARGET: u32 = 0x40;
    const SYNC_NON_PIXEL_SHADING: u32 = 0x2000;
    let mut bits = s;
    if s & SYNC_DRAW != 0 {
        bits |= SYNC_INDEX_INPUT | SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING | SYNC_DEPTH_STENCIL | SYNC_RENDER_TARGET;
    }
    if s & SYNC_ALL_SHADING != 0 {
        bits |= SYNC_VERTEX_SHADING | SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING;
    }
    if s & SYNC_NON_PIXEL_SHADING != 0 {
        bits |= SYNC_VERTEX_SHADING | SYNC_COMPUTE_SHADING;
    }
    bits
}

fn aggregate_sync_scopes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_BARRIER_SYNC_AGGREGATE");
        if on {
            tracing::info!("perf: global barrier coalescing expands aggregate sync scopes (LEILA_BARRIER_SYNC_AGGREGATE)");
        }
        on
    })
}

fn promoted_orders_indirect_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_BARRIER_INDIRECT_PROMOTED"))
}

impl Global {
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    fn global_takes(&self) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        if before == ACCESS_COMMON {
            return after == ACCESS_COMMON;
        }
        let all_textures = LAYOUTS.iter().fold(0, |all, l| all | l);
        if after == ACCESS_COMMON {
            return (before & all_textures) & !LAYOUTS[0] == 0;
        }
        let textures = (before | after) & all_textures;
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    #[allow(dead_code)]
    fn subsumes(self, other: Global) -> bool {
        self.subsumes_with(other, false)
    }

    fn subsumes_with(self, other: Global, aggregate: bool) -> bool {
        let sync_covers = |a: u32, b: u32| {
            if a & SYNC_ALL != 0 {
                return true;
            }
            if aggregate {
                let (a, b) = (expand_sync(a), expand_sync(b));
                a & b == b
            } else {
                (b & !a) == 0
            }
        };
        let access_covers = |a: u32, b: u32| a == ACCESS_COMMON || (b != ACCESS_COMMON && (b & !a) == 0);
        sync_covers(self.sync[0], other.sync[0])
            && sync_covers(self.sync[1], other.sync[1])
            && access_covers(self.access[0], other.access[0])
            && access_covers(self.access[1], other.access[1])
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (0x2000, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX { "UNDEFINED".to_owned() } else { layout.to_string() }
}

#[derive(Default)]
pub(crate) struct Read {
    pub(crate) kept: Vec<Global>,
    pub(crate) dropped: [u32; 2],
    pub(crate) orders_indirect: bool,
    widened: u32,
    any_access: u32,
    textures: Vec<Texture>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    says: Vec<(usize, bool, bool)>,
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    twin_scoped: Vec<std::sync::Arc<crate::resource::Twin>>,
    twins_named: Vec<std::sync::Arc<crate::resource::Twin>>,
    refused: u32,
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

fn twin_takes_scoped_barrier(scope: bool, g: Global) -> bool {
    scope && g.known() && g.sync[0] != SYNC_NONE && g.sync[1] != SYNC_NONE
}

pub(crate) fn read(count: u32, groups: *const u8, read: &mut Read) {
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.widened = 0;
    read.any_access = 0;
    read.textures.clear();
    read.copies.clear();
    read.says.clear();
    read.twins.clear();
    read.twin_scoped.clear();
    read.twins_named.clear();
    read.refused = 0;
    #[cfg(feature = "diagnostics")]
    {
        read.told.clear();
        read.ranged_named.clear();
    }
    if count == 0 {
        return;
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        #[cfg(feature = "diagnostics")]
        let mut pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let pairs = pairs.get_or_insert_with(Default::default);
        #[cfg(feature = "diagnostics")]
        let mut objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let objects = objects.get_or_insert_with(Default::default);
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        read.take(g);
                    }
                }
                GROUP_TEXTURE => {
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, read.kept.len() as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.kept.is_empty() && read.textures.is_empty() {
            stats::add(stats::EMPTY_CALLS, 1);
        }
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

fn coalesce_global_slice(kept: &mut Vec<Global>, aggregate: bool) {
    if kept.len() <= 1 {
        return;
    }
    if kept.contains(&FULL) {
        kept.clear();
        kept.push(FULL);
        return;
    }
    let mut write = 0usize;
    for read in 0..kept.len() {
        let g = kept[read];
        if kept[..write].iter().any(|prev| prev.subsumes_with(g, aggregate)) {
            continue;
        }
        let mut keep = 0usize;
        for i in 0..write {
            if !g.subsumes_with(kept[i], aggregate) {
                kept[keep] = kept[i];
                keep += 1;
            }
        }
        kept[keep] = g;
        write = keep + 1;
    }
    kept.truncate(write);
}

impl Read {
    fn widen(&mut self) {
        for g in &mut self.kept {
            let before = *g;
            if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 {
                g.sync[1] |= SYNC_COMPUTE_SHADING;
            }
            if g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
                g.access[1] |= ACCESS_SHADER_RESOURCE;
            }
            self.widened += u32::from(*g != before);
        }
    }

    fn host_access(&mut self) {
        self.host_access_with(promoted_orders_indirect_enabled());
    }

    fn host_access_with(&mut self, promoted_orders_indirect: bool) {
        for g in &mut self.kept {
            if !g.global_takes() {
                g.access = [ACCESS_COMMON, ACCESS_COMMON];
                if promoted_orders_indirect {
                    self.orders_indirect |= g.orders_indirect();
                }
                self.any_access += 1;
            }
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    fn coalesce_globals(&mut self) {
        self.coalesce_globals_with(aggregate_sync_scopes());
    }

    fn coalesce_globals_with(&mut self, aggregate: bool) {
        coalesce_global_slice(&mut self.kept, aggregate);
    }

    fn texture(&mut self, r: &TextureRecord) {
        use windows::core::Interface;
        let resource = r.resource as crate::object::This;
        let Some(backing) = (!resource.is_null()).then(|| crate::resource::host_side(resource, r.needs_twin())).flatten()
        else {
            self.refused += 1;
            return;
        };
        let twin = backing.twin();
        let copy = backing.copy;
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        let Some(sync) = complete_sync(r.sync, crate::queues::async_compute()) else { return };
        let before = side(r.layout[0], r.access[0], sync[0], depth_unordered);
        let (after, terminal) = after_side(r.layout[1], r.access[1], sync[1], depth_unordered);
        let at = match self.copies.iter().position(|c| std::sync::Arc::ptr_eq(c, &copy)) {
            Some(at) => at,
            None => {
                self.copies.push(copy.clone());
                self.copies.len() - 1
            }
        };
        if let Some(twin) = twin {
            let [from, to] = r.layout.map(shared_layout);
            if from == LAYOUT_UNORDERED_ACCESS || to == LAYOUT_UNORDERED_ACCESS {
                if crate::evict::may() {
                    self.twins_named.push(twin.clone());
                }
                let g = Global { sync, access: r.access };
                if twin_takes_scoped_barrier(crate::perf_flags::opt_barrier_twin_scope(), g) {
                    self.twin_scoped.push(twin.clone());
                } else {
                    self.take(g);
                }
            }
            let flags = if crate::perf_flags::twin_versioning() { r.flags } else { 0 };
            if let Some(into_twin) = twin_copy_kind(from, to, flags) {
                self.twins.push((into_twin, at, twin, r.sub));
            }
        }
        self.textures.push(Texture {
            sync: [before.2, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags: r.flags,
        });
        let written = written_layout(after.0) || written_layout(shared_layout(r.layout[1]))
            || after.1 & (ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST) != 0;
        self.says.push((at, written, terminal));
    }

    fn keep(&mut self, g: Global) {
        self.orders_indirect |= g.orders_indirect();
        self.kept.push(g);
    }

    fn fits_compute(&self) -> bool {
        self.twins.is_empty() && self.twin_scoped.is_empty() && self.textures.iter().all(fits_compute)
    }

    fn take(&mut self, g: Global) {
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else {
            self.keep(g);
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1],
        read.dropped[0],
        read.dropped[1],
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    ClampAfter,
    CopyBefore,
    #[allow(dead_code)]
    CopyBetween,
    CopyAfter,
    StructureCopyBefore,
    StructureCopyAfter,
    DistantWindows,
    #[cfg(feature = "diagnostics")]
    Dump,
}

impl Wait {
    fn global(self) -> Global {
        match self {
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Wait::CopyBefore => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON] },
            Wait::StructureCopyBefore => Global {
                sync: [SYNC_BUILD_RTAS | SYNC_COPY_RTAS, SYNC_COPY_RTAS],
                access: [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ],
            },
            Wait::StructureCopyAfter => Global {
                sync: [SYNC_COPY_RTAS | SYNC_BUILD_RTAS, SYNC_ALL],
                access: [ACCESS_RTAS_WRITE, ACCESS_COMMON],
            },
            Wait::DistantWindows => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
            },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
        }
    }

    fn by(self) -> By {
        match self {
            Wait::ClampAfter => By::Clamp,
            Wait::CopyBefore | Wait::CopyBetween | Wait::CopyAfter => By::Copy,
            _ => By::Other,
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::ClampAfter => "after a clamp",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::StructureCopyBefore => "before a copy of a ray-tracing structure",
            Wait::StructureCopyAfter => "after a copy of a ray-tracing structure",
            Wait::DistantWindows => "before a draw of the distant windows",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::StructureCopyBefore => stats::SITE_STRUCTURE_COPY_BEFORE,
            Wait::StructureCopyAfter => stats::SITE_STRUCTURE_COPY_AFTER,
            Wait::DistantWindows => stats::SITE_DISTANT_WINDOWS,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

pub(crate) fn clamp_buffer_barrier() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_CLAMP_BUFFER_BARRIER");
        if on {
            tracing::info!("perf: indirect clamp wait on its scratch buffer (LEILA_CLAMP_BUFFER_BARRIER)");
        }
        on
    })
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Buffer {
    sync: [u32; 2],
    access: [u32; 2],
    resource: *mut std::ffi::c_void,
    offset: u64,
    size: u64,
}
const _: () = assert!(
    size_of::<Buffer>() == size_of::<windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_BARRIER>()
);

impl Buffer {
    pub(crate) fn whole(sync: [u32; 2], access: [u32; 2], resource: &ID3D12Resource) -> Buffer {
        Buffer { sync, access, resource: resource.as_raw(), offset: 0, size: u64::MAX }
    }
}

pub(crate) fn flush(list: &HostList) {
    list.flush_pending_barriers();
}

pub(crate) fn record_buffers(list: &HostList, barriers: &[Buffer]) {
    if barriers.is_empty() {
        return;
    }
    list.flush_pending_barriers();
    list.noted_barrier();
    let group = D3D12_BARRIER_GROUP {
        Type: windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_TYPE_BUFFER,
        NumBarriers: barriers.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: barriers.as_ptr().cast() },
    };
    unsafe { list.list7.Barrier(&[group]) };
}

pub(crate) fn record_textures7(list7: &ID3D12GraphicsCommandList7, barriers: &[Texture]) {
    if !barriers.is_empty() {
        record(list7, &[], barriers);
    }
}

#[cfg(test)]
impl Texture {
    pub(crate) fn resource(&self) -> *mut core::ffi::c_void {
        self.resource
    }
}

pub(crate) fn wait_buffers(
    list: &HostList,
    wait: Wait,
    buffers: &[&windows::Win32::Graphics::Direct3D12::ID3D12Resource],
) {
    if buffers.is_empty() {
        return;
    }
    let g = wait.global();
    let g = if list.compute { for_compute_global(&g) } else { g };
    if g.sync == [SYNC_NONE; 2] {
        return;
    }
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): {} buffer barriers {}", wait.name(), buffers.len(), g.text());
        list.note_op(line);
        recorded(list, wait.site());
        crate::passes::by(wait.site());
    }
    let mut entries = [const {
        Buffer {
            sync: [0; 2],
            access: [0; 2],
            resource: std::ptr::null_mut(),
            offset: 0,
            size: u64::MAX,
        }
    }; 4];
    let mut count = 0usize;
    for res in buffers {
        let raw = res.as_raw();
        if entries[..count].iter().any(|e| e.resource == raw) {
            continue;
        }
        if count == entries.len() {
            return self::wait(list, wait);
        }
        entries[count] = Buffer {
            sync: g.sync,
            access: g.access,
            resource: raw,
            offset: 0,
            size: u64::MAX,
        };
        count += 1;
    }
    if count == 0 {
        return;
    }
    list.flush_pending_barriers();
    list.noted_barrier();
    if crate::feed::clock_log_all() {
        let list7 = list.list7.as_raw() as usize;
        crate::gapcount::barrier(list7, &[g], 0);
        crate::gapcount::own(list7);
    }
    crate::waits::noted(Some(list), wait.by());
    let group = D3D12_BARRIER_GROUP {
        Type: windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_TYPE_BUFFER,
        NumBarriers: count as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 {
            pBufferBarriers: entries.as_ptr().cast(),
        },
    };
    unsafe { list.list7.Barrier(&[group]) };
}

pub(crate) fn wait(list: &HostList, wait: Wait) {
    list.flush_pending_barriers();
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        if wait == Wait::Dump {
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(wait.site());
    crate::waits::noted(Some(list), wait.by());
    record(&list.list7, &[wait.global()], &[]);
    if crate::feed::clock_log_all() {
        crate::gapcount::own(list.list7.as_raw() as usize);
    }
}

pub(crate) const EXPOSURE_SUMS: &str = "214cae4f6e1ef745";

#[allow(dead_code)]
pub(crate) const EXPOSURE_CLEARS: &str = "d511f57ab09c0a90";

pub(crate) const EXPOSURE_METERS: &str = "e622b718b6d9b057";

pub(crate) const EXPOSURE_WAIT: Global = Global {
    sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
    access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
};

pub(crate) const EXPOSURE_FLUSH: Global =
    Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] };

fn exposure_wait_asked() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| leila_core::switch::on("LEILA_INTEL_EXPOSURE_WAIT"))
}

fn exposure_waits(asked: bool, intel: bool, hash: &str) -> bool {
    asked && intel && hash.eq_ignore_ascii_case(EXPOSURE_SUMS)
}

fn exposure_flushes(asked: bool, intel_windows: bool, hash: &str) -> bool {
    asked
        && intel_windows
        && (hash.eq_ignore_ascii_case(EXPOSURE_SUMS) || hash.eq_ignore_ascii_case(EXPOSURE_METERS))
}

pub(crate) fn exposure_wait(list: &HostList, hash: &str) {
    let asked = exposure_wait_asked();
    if exposure_flushes(asked, crate::host::is_intel(), hash) {
        list.noted_barrier();
        #[cfg(feature = "diagnostics")]
        {
            list.note_op(|| format!("wait (ours, before an exposure dispatch): global {}", EXPOSURE_FLUSH.text()));
            other_barrier(list);
        }
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| "layer: wait before an exposure dispatch (LEILA_INTEL_EXPOSURE_WAIT)".to_owned());
        crate::waits::noted(Some(list), By::Other);
        record(&list.list7, &[EXPOSURE_FLUSH], &[]);
    }
    if exposure_waits(asked, crate::host::is_intel_vendor(), hash) {
        list.noted_barrier();
        #[cfg(feature = "diagnostics")]
        {
            list.note_op(|| format!("wait (ours, before the exposure histograms' sums): global {}", EXPOSURE_WAIT.text()));
            other_barrier(list);
        }
        crate::waits::noted(Some(list), By::Other);
        record(&list.list7, &[EXPOSURE_WAIT], &[]);
    }
}

fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    if !crate::queues::async_compute() {
        return record_final(list7, globals, textures.into());
    }
    let compute = unsafe { list7.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE;
    let globals: Vec<_> = globals.iter().map(|g| {
        let g = if compute { for_compute_global(g) } else { *g };
        if g.global_takes() && (0..2).all(|i| valid_scope(g.sync[i], g.access[i], compute)) {
            g
        } else {
            FULL
        }
    }).collect();
    let textures: Vec<_> = textures.iter().map(|b| {
        let native = if compute { for_compute_texture(b) } else { *b };
        if !valid_texture(&native, compute) {
            crate::host::fail(format_args!("invalid texture barrier on compute={compute}: {:?}/{:?}/{:?}",
                native.sync, native.access, native.layout));
        }
        native
    }).collect();
    record_final(list7, &globals, textures.into());
}

fn complete_sync(sync: [u32; 2], asynchronous: bool) -> Option<[u32; 2]> {
    if !asynchronous {
        return Some(sync);
    }
    if sync[1] & SYNC_SPLIT != 0 {
        return None;
    }
    Some(if sync[0] & SYNC_SPLIT != 0 { [SYNC_ALL, sync[1]] } else { sync })
}

const COMPUTE_SYNC: u32 =
    0x1 | 0x80 | 0x100 | 0x200 | 0x800 | 0x1000 | 0x2000 | 0x4000 | 0x8000 | 0x80_0000 | 0x100_0000 | 0x8000_0000;
const COMPUTE_ACCESS: u32 = 0x2 | 0x10 | 0x80 | 0x200 | 0x400 | 0x800 | 0x4000 | 0x8000;
const SYNC_SPLIT: u32 = 0x8000_0000;

fn compute_sync(sync: u32) -> u32 {
    match sync {
        _ if sync & !COMPUTE_SYNC == 0 => sync,
        _ => SYNC_ALL,
    }
}

fn compute_access(access: u32) -> u32 {
    match access {
        ACCESS_COMMON | ACCESS_NO_ACCESS => access,
        _ => access & COMPUTE_ACCESS,
    }
}

fn for_compute_global(b: &Global) -> Global {
    let sync = b.sync.map(compute_sync);
    let mut access = b.access.map(compute_access);
    if access[0] == ACCESS_COMMON && sync[1] != SYNC_NONE {
        access[1] = ACCESS_COMMON;
    }
    Global { sync, access }
}

pub(crate) fn compute_holds(layout: u32) -> Option<u32> {
    const COMPUTE_COMMON: u32 = 24;
    Some(match layout {
        LAYOUT_COMMON => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE | ACCESS_COPY_DEST,
        COMPUTE_COMMON => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE | ACCESS_COPY_DEST | ACCESS_UNORDERED_ACCESS,
        LAYOUT_GENERIC_READ | 25 => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
        LAYOUT_UNORDERED_ACCESS | 26 => ACCESS_UNORDERED_ACCESS,
        LAYOUT_SHADER_RESOURCE | 27 => ACCESS_SHADER_RESOURCE,
        LAYOUT_COPY_SOURCE | 28 => ACCESS_COPY_SOURCE,
        LAYOUT_COPY_DEST | 29 => ACCESS_COPY_DEST,
        _ => return None,
    })
}

fn valid_scope(sync: u32, access: u32, compute: bool) -> bool {
    let allowed_sync = if compute { COMPUTE_SYNC } else { COMPUTE_SYNC | 0x47e };
    let allowed_access = if compute { COMPUTE_ACCESS } else { 0x1ffff };
    if sync & (!allowed_sync | SYNC_SPLIT) != 0 || (sync & SYNC_ALL != 0 && sync != SYNC_ALL) {
        return false;
    }
    if access == ACCESS_NO_ACCESS {
        return true;
    }
    if sync == SYNC_NONE || access & !allowed_access != 0 {
        return false;
    }
    if sync == SYNC_ALL || access == ACCESS_COMMON {
        return true;
    }
    const SHADERS: u32 = 0x2 | 0x8 | 0x10 | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING;
    const AS: u32 = SYNC_COMPUTE_SHADING | 0x100 | SYNC_ALL_SHADING | 0x80_0000 | 0x100_0000;
    [
        (0x101, 0x2 | 0x8 | SYNC_ALL_SHADING),
        (0x2, SHADERS), (0x4, 0x2 | 0x4), (0x8, 0x2 | 0x40),
        (ACCESS_UNORDERED_ACCESS, SHADERS | 0x100 | 0x4000 | 0x8000),
        (0x60, 0x2 | SYNC_DEPTH_STENCIL),
        (ACCESS_SHADER_RESOURCE, SHADERS | 0x100 | 0x80_0000),
        (ACCESS_INDIRECT_ARGUMENT, SYNC_EXECUTE_INDIRECT),
        (ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, SYNC_COPY),
        (0x3000, 0x400), (0x4000, AS | 0x4000), (0x8000, AS),
        (0x10000, 0x10 | SYNC_ALL_SHADING),
    ].iter().all(|&(bits, stages)| access & bits == 0 || sync & stages != 0)
}

fn direct_access(layout: u32) -> Option<u32> {
    Some(match layout {
        18 => LAYOUTS[0],
        19 => LAYOUTS[1],
        2 => 0x8,
        4 => 0x60,
        5 => 0x40,
        9 => 0x2000,
        10 => 0x1000,
        11 => 0x10000,
        0 | 1 | 3 | 6..=8 => compute_holds(layout)?,
        20..=23 => compute_holds(layout + 6)?,
        _ => return None,
    })
}

fn valid_texture(b: &Texture, compute: bool) -> bool {
    (0..2).all(|i| {
        let (layout, access) = (b.layout[i], b.access[i]);
        if !valid_scope(b.sync[i], access, compute) {
            return false;
        }
        if layout == LAYOUT_UNDEFINED {
            return access == ACCESS_NO_ACCESS || b.layout == [LAYOUT_UNDEFINED; 2];
        }
        let holds = if compute { compute_holds(layout) } else { direct_access(layout) };
        holds.is_some_and(|mask| access == ACCESS_NO_ACCESS || access & !mask == 0)
    })
}

pub(crate) fn fits_compute(b: &Texture) -> bool {
    let native = for_compute_texture(b);
    (0..2).all(|i| b.access[i] == ACCESS_COMMON || native.access[i] != ACCESS_COMMON)
        && valid_texture(&native, true)
}

fn for_compute_texture(b: &Texture) -> Texture {
    Texture { sync: b.sync.map(compute_sync), access: b.access.map(compute_access), ..*b }
}

fn shared_layout(layout: u32) -> u32 {
    shared_layout_if(crate::queues::async_compute(), layout)
}

fn shared_layout_if(on: bool, layout: u32) -> u32 {
    match layout {
        _ if !on => layout,
        24 => 18,
        20 | 26 => LAYOUT_UNORDERED_ACCESS,
        21 | 27 => LAYOUT_SHADER_RESOURCE,
        22 | 28 => LAYOUT_COPY_SOURCE,
        23 | 29 => LAYOUT_COPY_DEST,
        25 => LAYOUT_GENERIC_READ,
        _ => layout,
    }
}

fn extend_range(a: &mut Texture, b: &Texture) -> bool {
    if a.resource != b.resource || a.layout != b.layout || a.access != b.access || a.sync != b.sync
        || a.flags != 0 || b.flags != 0 || a.sync.iter().any(|s| s & SYNC_SPLIT != 0)
    {
        return false;
    }
    let mut axis = None;
    for i in [0, 2, 4] {
        let (n, m) = (a.sub[i + 1], b.sub[i + 1]);
        if n == 0 || m == 0 {
            return false;
        }
        if a.sub[i] == b.sub[i] && n == m {
            continue;
        }
        if axis.is_some() || a.sub[i].checked_add(n) != Some(b.sub[i]) || b.sub[i].checked_add(m).is_none() {
            return false;
        }
        axis = Some(i);
    }
    let Some(i) = axis else { return false };
    a.sub[i + 1] += b.sub[i + 1];
    true
}

fn compact_ranges(textures: &mut Vec<Texture>) {
    textures.dedup_by(|next, previous| extend_range(previous, next));
}

static RANGES: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub(crate) fn report_ranges(frames: f64) {
    let [before, after, reads, resolves] = RANGES.each_ref().map(|n| {
        n.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames
    });
    tracing::info!(lean = Fewer::Ranges.on(), "texture barriers recorded per frame (LEILA_CARD_TIMES): \
        {before:.1} ranges before compaction, {after:.1} sent, including {reads:.1} target to read and {resolves:.1} entering resolve");
}

fn record_final(list7: &ID3D12GraphicsCommandList7, globals: &[Global], mut textures: std::borrow::Cow<'_, [Texture]>) {
    let before = textures.len();
    if before > 1 && Fewer::Ranges.on() {
        fewer::merge_ranges(textures.to_mut());
        Fewer::Ranges.saved(before - textures.len());
    }
    if !globals.is_empty() && !textures.is_empty() && Fewer::Covered.on() {
        let there = textures.len();
        fewer::uncovered(globals, textures.to_mut());
        Fewer::Covered.saved(there - textures.len());
    }
    crate::waits::sent(globals, &textures);
    if before != 0 && crate::cardzones::times() {
        let mut counts = [before, textures.len(), 0, 0];
        for b in textures.iter() {
            if matches!(b.layout[0], LAYOUT_RENDER_TARGET | LAYOUT_DEPTH_STENCIL_WRITE)
                && holds(b.layout[1], ACCESS_SHADER_RESOURCE)
            {
                counts[2] += 1;
            }
            if matches!(b.layout[1], LAYOUT_RESOLVE_SOURCE | LAYOUT_RESOLVE_DEST) && b.layout[0] != b.layout[1] {
                counts[3] += 1;
            }
        }
        for (counter, n) in RANGES.iter().zip(counts) {
            counter.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
    record_as_is(list7, globals, &textures);
}

fn record_as_is(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    if crate::feed::clock_log_all() {
        crate::gapcount::barrier(list7.as_raw() as usize, globals, textures.len());
    }
    let mut groups = [D3D12_BARRIER_GROUP::default(), D3D12_BARRIER_GROUP::default()];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    unsafe { list7.Barrier(&groups[..count]) };
}

fn subresources_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    if a == WHOLE || b == WHOLE {
        return true;
    }
    if a[1] == 0 && b[1] == 0 {
        return a[0] == b[0];
    }
    if a[1] == 0 || b[1] == 0 {
        return true;
    }
    let span = |s0: u32, n0: u32, s1: u32, n1: u32| s0 < s1.saturating_add(n1) && s1 < s0.saturating_add(n0);
    span(a[0], a[1], b[0], b[1]) && span(a[2], a[3], b[2], b[3]) && span(a[4], a[5], b[4], b[5])
}

#[derive(Default)]
pub(crate) struct Batch {
    globals: Vec<Global>,
    textures: Vec<Texture>,
    owed: bool,
}

unsafe impl Send for Batch {}

impl Batch {
    pub(crate) fn is_empty(&self) -> bool {
        self.globals.is_empty() && self.textures.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.owed = false;
        self.globals.clear();
        self.textures.clear();
    }

    fn chain_lost(&self, globals: &[Global], textures: &[Texture]) -> bool {
        let side = |sync: [u32; 2], access: [u32; 2]| [(sync[0], access[0]), (sync[1], access[1])];
        let stages = |sync: u32| if sync & SYNC_ALL != 0 { u32::MAX } else { expand_sync(sync) };
        let covers = |outer: (u32, u32), inner: (u32, u32)| {
            let (syncs, needs) = (stages(outer.0), stages(inner.0));
            syncs & needs == needs && (outer.1 == ACCESS_COMMON || (inner.1 != ACCESS_COMMON && outer.1 & inner.1 == inner.1))
        };
        let meet = |a: (u32, u32), b: (u32, u32)| stages(a.0) & stages(b.0) != 0;
        let global = |g: &Global| side(g.sync, g.access);
        let texture = |t: &Texture| side(t.sync, t.access);
        let after_global = self.globals.iter().map(global).any(|[b1, a1]| {
            globals.iter().map(global).any(|[b2, a2]| meet(a1, b2) && !covers(b2, b1) && !covers(a1, a2))
                || textures.iter().map(texture).any(|[b2, _]| meet(a1, b2) && !covers(b2, b1))
        });
        after_global
            || self.textures.iter().map(texture).any(|[_, a1]| {
                globals.iter().map(global).any(|[b2, a2]| meet(a1, b2) && !covers(a1, a2))
            })
    }

    pub(crate) fn try_merge(&mut self, globals: &[Global], textures: &[Texture]) -> bool {
        let split = |t: &Texture| t.sync.iter().any(|s| s & SYNC_SPLIT != 0);
        if self.textures.iter().any(split) || textures.iter().any(split) {
            return false;
        }
        if self.textures.iter().any(|held| {
            textures
                .iter()
                .any(|new| held.resource == new.resource && subresources_overlap(held.sub, new.sub))
        }) {
            return false;
        }
        if self.chain_lost(globals, textures) {
            return false;
        }
        self.globals.extend_from_slice(globals);
        coalesce_global_slice(&mut self.globals, aggregate_sync_scopes());
        self.textures.extend_from_slice(textures);
        true
    }

    pub(crate) fn owe(&mut self, list7: &ID3D12GraphicsCommandList7) -> Option<u64> {
        let dropped = self.drop_waits()?;
        if !self.textures.is_empty() {
            record(list7, &[], &self.textures);
            self.textures.clear();
        }
        Some(dropped)
    }

    fn drop_waits(&mut self) -> Option<u64> {
        let argument = |access: [u32; 2]| access[1] & ACCESS_INDIRECT_ARGUMENT != 0;
        if self.globals.iter().any(|g| argument(g.access)) || self.textures.iter().any(|t| argument(t.access)) {
            return None;
        }
        let held = self.globals.len() + self.textures.len();
        self.globals.clear();
        self.textures.retain(|t| t.layout[0] != t.layout[1] || t.flags != 0);
        let dropped = held - self.textures.len();
        self.owed |= dropped != 0;
        Some(dropped as u64)
    }

    pub(crate) fn pay(&mut self, list7: &ID3D12GraphicsCommandList7) {
        self.owed = true;
        self.record(list7);
        self.clear();
    }

    pub(crate) fn record(&self, list7: &ID3D12GraphicsCommandList7) {
        if self.owed {
            record(list7, &[FULL], &[]);
        }
        if !self.is_empty() {
            record(list7, &self.globals, &self.textures);
        }
    }
}

pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> Result<bool, ToDirect> {
    READ.with_borrow_mut(|read| {
        self::read(count, groups, read);
        read.widen();
        read.host_access();
        read.coalesce_globals();
        if list.compute && !read.fits_compute() {
            read.textures.clear();
            read.copies.clear();
            read.twins.clear();
            read.twin_scoped.clear();
            read.twins_named.clear();
            return Err(ToDirect);
        }
        if !list.compute && crate::queues::async_compute()
            && let Some(b) = read.textures.iter().find(|b| !valid_texture(b, false))
        {
            crate::host::fail(format_args!("invalid DIRECT texture barrier: {:?}/{:?}/{:?}", b.sync, b.access, b.layout));
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if read.kept.is_empty() && read.textures.is_empty() {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        for (texture, &(at, written, terminal)) in read.textures.iter().zip(&read.says) {
            list.stated(&read.copies[at], texture, written, terminal);
        }
        if read.textures.iter().any(|t| t.flags & 1 != 0 || t.layout.contains(&LAYOUT_UNDEFINED)) {
            list.note_gpu_work();
        }
        fewer::title(list, read);
        for twin in read.twins_named.drain(..) {
            list.holds_twin(&twin);
        }
        let has_twins = !read.twins.is_empty();
        if has_twins {
            list.flush_pending_barriers();
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| !t.0) {
            list.twin_out(&read.copies[*at], twin, *sub);
        }
        if !read.twin_scoped.is_empty() {
            let barriers: Vec<_> = read
                .twin_scoped
                .iter()
                .flat_map(|twin| {
                    std::iter::once(&twin.colour)
                        .chain(twin.plane.iter())
                        .map(|t| crate::host::uav_barrier_for(&t.texture))
                })
                .collect();
            list.noted_barrier();
            #[cfg(feature = "diagnostics")]
            crate::passes::by(stats::SITE_TITLE);
            crate::waits::noted(Some(list), By::Own);
            unsafe { list.list.ResourceBarrier(&barriers) };
        }
        if !(read.kept.is_empty() && read.textures.is_empty()) {
            if !read.kept.is_empty() {
                list.noted_barrier();
            }
            #[cfg(feature = "diagnostics")]
            crate::passes::by(stats::SITE_TITLE);
            let hold = crate::perf_flags::coalesce_list_barriers()
                || crate::flip::on(crate::flip::DROP_UAV_WAITS)
                    && list.in_plain_run()
                    && !read.textures.iter().any(|t| t.sync.iter().any(|s| s & SYNC_SPLIT != 0));
            if hold && !has_twins {
                list.queue_barriers(&read.kept, &read.textures);
            } else {
                crate::waits::noted(Some(list), By::Title);
                list.flush_pending_barriers();
                record(&list.list7, &read.kept, &read.textures);
            }
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| t.0) {
            list.twin_in(&read.copies[*at], twin, *sub);
        }
        read.textures.clear();
        read.copies.clear();
        read.twins.clear();
        read.twin_scoped.clear();
        Ok(read.orders_indirect)
    })
}

thread_local! {
    static READ: std::cell::RefCell<Read> = Default::default();
}

#[derive(Debug)]
pub(crate) struct ToDirect;

pub(crate) fn title_fits(list: &HostList, count: u32, groups: *const u8) -> bool {
    !list.compute
        || READ.with_borrow_mut(|read| {
            self::read(count, groups, read);
            let fits = read.fits_compute();
            read.textures.clear();
            read.copies.clear();
            read.twins.clear();
            read.twin_scoped.clear();
            read.twins_named.clear();
            fits
        })
}

pub(crate) fn title_transition(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) {
    let record = transition_record(resource, subresource, before, after);
    let group = Group { kind: GROUP_TEXTURE, count: 1, records: std::ptr::from_ref(&record).cast() };
    if title_groups(list, 1, std::ptr::from_ref(&group).cast()).is_err() {
        crate::host::fail(format_args!("legacy transition missed DIRECT preflight: {before:#x} to {after:#x}"));
    }
}

pub(crate) fn transition_fits(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) -> bool {
    let record = transition_record(resource, subresource, before, after);
    let group = Group { kind: GROUP_TEXTURE, count: 1, records: std::ptr::from_ref(&record).cast() };
    title_fits(list, 1, std::ptr::from_ref(&group).cast())
}

fn transition_record(resource: usize, subresource: u32, before: u32, after: u32) -> TextureRecord {
    TextureRecord {
        sync: [SYNC_ALL, SYNC_ALL],
        access: [ACCESS_COMMON, ACCESS_COMMON],
        layout: [state_layout(before), state_layout(after)],
        resource,
        sub: [subresource, 0, 0, 0, 0, 0],
        flags: 0,
        _pad: 0,
    }
}

pub(crate) fn sync_wait(list: &HostList) {
    list.flush_pending_barriers();
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_SYNC);
    crate::waits::noted(Some(list), By::TitleSync);
    record(&list.list7, &[FULL], &[]);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[FULL], &[]);
    Ok(())
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    targets: u64,
    since_draw: u32,
    calls: u64,
    ordering: u64,
    stated: std::collections::HashMap<usize, Option<u32>>,
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> std::sync::MutexGuard<'_, Marks> {
    let mut marks = list.barrier_marks();
    let id = list.id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    marks
}

#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let mut marks = marks(list);
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        6 => SHADER,
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        31 => SHADER | 0x400 | 0x800,
        18 => SHADER | 0x400 | 0x800 | 0x8,
        19 => SHADER | 0x800 | 0x20 | 0x2000,
        20 => 0x8,
        21 => SHADER,
        22 => 0x800,
        23 => 0x400,
        _ => 0,
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn used(list: &HostList, resource: usize, wanted: u32, at: &'static std::panic::Location<'static>) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let mut marks = marks(list);
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let mut marks = marks(list);
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(said, wanted, site, [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged]),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

#[cfg(feature = "diagnostics")]
fn count_move(said: Option<u32>, wanted: u32, site: (&'static str, u32), classes: [stats::Moved; 3]) {
    let holds = |layout: u32| {
        if wanted == 0 { matches!(layout, 0 | 18) } else { layout_holds(layout) & wanted == wanted }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other.get_or_insert_with(Default::default).entry((layout, wanted)).or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved.get_or_insert_with(Default::default).entry(site).or_insert([0; 7])[class as usize] += 1;
}

#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let mut marks = marks(list);
    marks.since_draw += 1;
    marks.calls += 1;
}

#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    marks(list).calls += 1;
}

#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    marks(list).ordering += 1;
}

#[cfg(feature = "diagnostics")]
pub(crate) fn epochs(list: &HostList) -> (u64, u64) {
    let marks = marks(list);
    (marks.calls, marks.ordering)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let mut marks = marks(list);
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

#[cfg(feature = "diagnostics")]
pub(crate) enum Execution {
    Bound(bool),
    Elsewhere,
    Clamped,
}

#[cfg(feature = "diagnostics")]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn unordered(indirect: bool) {
    stats::add(if indirect { stats::UNORDERED_INDIRECT } else { stats::UNORDERED_OTHER }, 1);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(test)]
mod coalesce_tests {
    use super::{
        ACCESS_COMMON, ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT,
        ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, FULL, Global, Read, SYNC_ALL,
        SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_EXECUTE_INDIRECT,
    };

    #[test]
    fn duplicate_global_barriers_collapse_to_one() {
        let g = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let mut read = Read { kept: vec![g; 32], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![g]);
    }

    #[test]
    fn full_barrier_subsumes_all_others() {
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        let mut read = Read { kept: vec![narrow, FULL, narrow], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![FULL]);
    }

    #[test]
    fn broader_barrier_subsumes_narrower_in_either_order() {
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let broad = Global {
            sync: [SYNC_COMPUTE_SHADING | SYNC_COPY, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };

        let mut forward = Read { kept: vec![broad, narrow], ..Default::default() };
        forward.coalesce_globals();
        assert_eq!(forward.kept, vec![broad]);

        let mut reverse = Read { kept: vec![narrow, broad], ..Default::default() };
        reverse.coalesce_globals();
        assert_eq!(reverse.kept, vec![broad]);
    }

    #[test]
    fn incomparable_barriers_are_both_preserved() {
        let a = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };
        let b = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        let mut read = Read { kept: vec![a, b, a, b], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![a, b]);
    }

    #[test]
    fn specific_access_never_subsumes_access_common_and_widen_coalesces() {
        let specific = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        let common = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert!(!specific.subsumes(common));
        assert!(common.subsumes(specific));

        let raw_indirect = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        let pre_widened = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
        };
        let mut read = Read { kept: vec![raw_indirect, pre_widened], ..Default::default() };
        read.widen();
        read.host_access();
        read.coalesce_globals();
        assert_eq!(read.kept, vec![pre_widened]);
    }

    #[test]
    fn aggregate_sync_scopes_cover_their_constituents_when_enabled() {
        const SYNC_DRAW: u32 = 0x2;
        const SYNC_PIXEL_SHADING: u32 = 0x10;
        const SYNC_RENDER_TARGET: u32 = 0x40;
        let all_shading = Global {
            sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        let pixel = Global {
            sync: [SYNC_PIXEL_SHADING, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        assert!(!all_shading.subsumes(pixel));
        assert!(all_shading.subsumes_with(pixel, true));
        assert!(!pixel.subsumes_with(all_shading, true));
        let mut direct = Read { kept: vec![pixel, all_shading], ..Default::default() };
        direct.coalesce_globals_with(false);
        assert_eq!(direct.kept, vec![pixel, all_shading]);
        let mut aggregate = Read { kept: vec![pixel, all_shading], ..Default::default() };
        aggregate.coalesce_globals_with(true);
        assert_eq!(aggregate.kept, vec![all_shading]);

        let draw = Global { sync: [SYNC_DRAW, SYNC_DRAW], access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS] };
        let target = Global {
            sync: [SYNC_RENDER_TARGET, SYNC_RENDER_TARGET],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        assert!(!draw.subsumes(target));
        assert!(draw.subsumes_with(target, true));
        assert!(!target.subsumes_with(draw, true));
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    pub(crate) const SITE_STRUCTURE_COPY_BEFORE: usize = 34;
    pub(crate) const SITE_STRUCTURE_COPY_AFTER: usize = 35;
    pub(crate) const SITE_DISTANT_WINDOWS: usize = 36;
    const COUNTERS: usize = 37;

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    pub(crate) fn report(frames: f64) {
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE and {:.1} with SyncAfter NONE; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n)))
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame (once a list and texture and kind of use), by \
                 what the title's barriers said of the texture (its last one in the same list left the whole texture \
                 in a layout that holds the use / in one that does not / named a range of it / none in the list yet, \
                 and the last one of the lists submitted before it left it in a layout that holds the use / in one \
                 that does not / named a range of it / no title barrier submitted before named it: a texture the \
                 title does not track, in the common layout): {} in all; by the use's place in the code: {}; those \
                 in a layout that does not hold the use (must be none): {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> =
            pairs.iter().take(10).map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames)).collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  indirect executions of the title's own record per frame, by what orders the record: {:.1} unclamped \
             with the record in a UAV range bound earlier in its host list, {:.1} of them with a title barrier \
             ordering execute-indirect after the last such bind and {:.1} with none; {:.1} unclamped with the record \
             bound as a UAV nowhere earlier in its host list (written in another list or not by a shader: the dump's \
             scan places them); {:.1} clamped; {:.1} the first of their host list",
            c[INDIRECT_BOUND_ORDERED] + c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_BOUND_ORDERED],
            c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_ELSEWHERE],
            c[INDIRECT_CLAMPED],
            c[INDIRECT_FIRST],
        );
        tracing::debug!(
            "  commands per frame binding an unordered access view that a command which may store bound earlier in \
             the same host list, with no barrier call between: {:.1} indirect executions, {:.1} draws and dispatches \
             (views: textures by resource, buffers by title range, root views by address and set size, a table \
             entry's first view; views a program picks from the heap by index are not seen)",
            c[UNORDERED_INDIRECT],
            c[UNORDERED_OTHER],
        );
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before and {:.1} after copies of ray-tracing structures, {:.1} \
             before the dump's copies, {:.1} for pipeline syncs, {:.1} after a clamp; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); pipeline \
             syncs seen: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_STRUCTURE_COPY_BEFORE],
            c[SITE_STRUCTURE_COPY_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_AFTER],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
    }
}

#[cfg(test)]
mod scope_hardware_test;

#[cfg(test)]
mod compute_queue_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_distant_windows_wait_is_one_the_host_takes() {
        let g = Wait::DistantWindows.global();
        assert!(g.global_takes() && g.orders_indirect());
        assert!((0..2).all(|i| valid_scope(g.sync[i], g.access[i], false)));
    }

    #[test]
    fn structure_copy_waits_name_the_copy_stage() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
            D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
            D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
        };
        assert_eq!(SYNC_BUILD_RTAS, D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32);
        assert_eq!(SYNC_COPY_RTAS, D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32);
        assert_eq!(ACCESS_RTAS_READ, D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0 as u32);
        assert_eq!(ACCESS_RTAS_WRITE, D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0 as u32);

        let before = Wait::StructureCopyBefore.global();
        assert_eq!(before.sync[0] & (SYNC_BUILD_RTAS | SYNC_COPY_RTAS), SYNC_BUILD_RTAS | SYNC_COPY_RTAS);
        assert_eq!(before.sync[1], SYNC_COPY_RTAS);
        assert_eq!(before.access, [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ]);

        let after = Wait::StructureCopyAfter.global();
        assert_eq!(after.sync[0] & SYNC_COPY_RTAS, SYNC_COPY_RTAS);
        assert_eq!(after.sync[1], SYNC_ALL);
        assert_eq!(after.access, [ACCESS_RTAS_WRITE, ACCESS_COMMON]);
    }

    #[test]
    fn bracket_scope_scopes_cover_every_named_layout() {
        let layouts = [
            0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 31,
        ];
        for layout in layouts {
            let access = layout_access(layout).unwrap_or_else(|| panic!("layout {layout} missing"));
            let sync = access_sync(access).unwrap_or_else(|| panic!("access {access:#x} has no sync"));
            assert!(valid_scope(sync, access, false), "layout {layout}: sync {sync:#x} for access {access:#x}");
            for bit in [0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x40, 0x80, 0x200, 0x400, 0x800, 0x1000, 0x2000, 0x4000, 0x8000, 0x10000] {
                if access & bit != 0 {
                    let one = access_sync(bit).unwrap();
                    assert!(valid_scope(one, bit, false), "access {bit:#x}");
                }
            }
        }
        assert_eq!(layout_access(999), None);
        assert_eq!(access_sync(0), None);
    }

    #[test]
    fn twin_scope_only_scopes_a_valid_kept_entry_and_only_when_asked() {
        let ok = Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS] };
        assert!(!twin_takes_scoped_barrier(false, ok));
        assert!(twin_takes_scoped_barrier(true, ok));
        let none_before = Global { sync: [SYNC_NONE, SYNC_COMPUTE_SHADING], access: [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS] };
        assert!(!twin_takes_scoped_barrier(true, none_before));
        let none_after = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_NONE], access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS] };
        assert!(!twin_takes_scoped_barrier(true, none_after));
        let unknown = Global { sync: [0x4000_0000, SYNC_COMPUTE_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS] };
        assert!(!twin_takes_scoped_barrier(true, unknown));
    }

    #[test]
    fn bracket_scope_target_accesses_are_covered() {
        for access in [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE] {
            let sync = access_sync(access).unwrap();
            assert!(valid_scope(sync, access, false));
        }
    }

    #[test]
    fn recomputes_orders_indirect_after_common_rewrite() {
        let plain = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };

        let promoted_indirect = Global {
            sync: [SYNC_COPY, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
        };
        assert!(!promoted_indirect.orders_indirect());

        let mut exec = Read::default();
        exec.take(plain);
        exec.take(promoted_indirect);
        assert!(!exec.orders_indirect);
        exec.widen();
        assert!(!exec.orders_indirect);
        exec.host_access_with(true);
        assert!(exec.orders_indirect);
        assert_eq!(exec.any_access, 1);
        assert_eq!(exec.kept.len(), 2);
        assert_eq!(exec.kept[1].access, [ACCESS_COMMON, ACCESS_COMMON]);

        let mut legacy = Read::default();
        legacy.take(promoted_indirect);
        legacy.widen();
        legacy.host_access_with(false);
        assert!(!legacy.orders_indirect);
        assert_eq!(legacy.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);

        let promoted_all = Global {
            sync: [SYNC_COPY, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
        };
        assert!(!promoted_all.orders_indirect());

        let mut all = Read::default();
        all.take(promoted_all);
        assert!(!all.orders_indirect);
        all.widen();
        assert!(!all.orders_indirect);
        all.host_access_with(true);
        assert!(all.orders_indirect);
        assert_eq!(all.any_access, 1);
        assert_eq!(all.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);

        let promoted_non_indirect = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
        };
        let mut non_indirect = Read::default();
        non_indirect.take(plain);
        non_indirect.take(promoted_non_indirect);
        non_indirect.widen();
        non_indirect.host_access_with(true);
        assert!(!non_indirect.orders_indirect);
        assert_eq!(non_indirect.any_access, 1);
        assert_eq!(non_indirect.kept[1].access, [ACCESS_COMMON, ACCESS_COMMON]);

        let already_indirect = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        assert!(already_indirect.orders_indirect());

        let mut preserved = Read::default();
        preserved.take(already_indirect);
        preserved.take(promoted_non_indirect);
        assert!(preserved.orders_indirect);
        preserved.widen();
        preserved.host_access_with(true);
        assert!(preserved.orders_indirect);
        assert_eq!(preserved.any_access, 1);
        assert_eq!(preserved.kept.len(), 2);
    }

    #[test]
    fn sync_none_is_kept_only_with_no_access() {
        let cases = [
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, false),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, true),
            (LAYOUT_COPY_DEST, ACCESS_COPY_DEST, false),
            (LAYOUT_RENDER_TARGET, ACCESS_COMMON, false),
        ];
        for (layout, access, depth_unordered) in cases {
            let (_, actual_access, sync) = side(layout, access, SYNC_NONE, depth_unordered);
            assert_ne!(actual_access, ACCESS_NO_ACCESS);
            assert_eq!(sync, SYNC_ALL);
        }

        assert_eq!(
            side(LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_GENERIC_READ, ACCESS_NO_ACCESS, SYNC_NONE),
        );
        assert_eq!(
            side(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE),
        );
    }

    #[test]
    fn global_takes_rejects_non_common_layout_transitions_to_common() {
        const ACCESS_RENDER_TARGET: u32 = 0x8;
        const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
        const ACCESS_RESOLVE_DEST: u32 = 0x1000;
        let g = |access| Global { sync: [SYNC_ALL, SYNC_ALL], access };

        assert!(!g([ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_DEPTH_STENCIL_READ, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_RENDER_TARGET, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_RESOLVE_DEST, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_COMMON, ACCESS_COPY_SOURCE]).global_takes());

        assert!(g([ACCESS_COMMON, ACCESS_COMMON]).global_takes());
        assert!(g([ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]).global_takes());
        assert!(g([ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON]).global_takes());
        assert!(g([0x2, ACCESS_COMMON]).global_takes());
    }

    #[test]
    fn host_access_rewrites_depth_stencil_write_to_common_global_barrier() {
        let mut r = Read::default();
        r.take(Global {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
        });
        r.host_access();
        assert_eq!(r.kept.len(), 1);
        assert_eq!(r.kept[0].sync, [SYNC_DEPTH_STENCIL, SYNC_ALL]);
        assert_eq!(r.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert_eq!(r.any_access, 1);
    }

    #[test]
    fn sync_all_is_never_combined_with_other_scopes() {
        let (_, _, sync) = side(
            LAYOUT_SHADER_RESOURCE,
            ACCESS_SHADER_RESOURCE,
            SYNC_ALL | SYNC_COPY,
            false,
        );
        assert_eq!(sync, SYNC_ALL);
    }

    #[test]
    fn copy_source_holds_only_compatible_layouts() {
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ] {
            assert!(holds(layout, ACCESS_COPY_SOURCE), "layout {layout} should allow COPY_SOURCE");
        }
        for layout in [
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_COPY_DEST,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_UNDEFINED,
        ] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE), "layout {layout} must be bracketed before COPY_SOURCE");
        }
    }

    #[test]
    fn multi_subresource_nonzero_mip_and_slice_layouts_require_copy_source_bracket() {
        let shape = [4, 3, 1];
        let mip2_slice0 = 2;
        let mip1_slice2 = 1 + 2 * 4;

        let entries = [
            (WHOLE, LAYOUT_SHADER_RESOURCE),
            ([mip2_slice0, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            ([1, 2, 1, 2, 0, 1], LAYOUT_UNORDERED_ACCESS),
            ([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE),
        ];

        let rt_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip2_slice0).unwrap();
        assert_eq!(rt_layout, LAYOUT_RENDER_TARGET);
        assert!(!holds(rt_layout, ACCESS_COPY_SOURCE));

        let uav_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip1_slice2).unwrap();
        assert_eq!(uav_layout, LAYOUT_UNORDERED_ACCESS);
        assert!(!holds(uav_layout, ACCESS_COPY_SOURCE));

        let copy_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 0).unwrap();
        assert_eq!(copy_layout, LAYOUT_COPY_SOURCE);
        assert!(holds(copy_layout, ACCESS_COPY_SOURCE));

        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 12), None);
    }

    #[test]
    fn defined_terminal_after_side_still_cuts_the_next_list() {
        let cases = [
            (LAYOUT_DEPTH_STENCIL_WRITE, false, LAYOUT_DEPTH_STENCIL_WRITE),
            (LAYOUT_DEPTH_STENCIL_READ, false, LAYOUT_DEPTH_STENCIL_READ),
            (LAYOUT_COMMON, false, LAYOUT_COMMON),
            (LAYOUT_SHADER_RESOURCE, false, LAYOUT_GENERIC_READ),
            (LAYOUT_UNORDERED_ACCESS, true, LAYOUT_COMMON),
            (LAYOUT_RENDER_TARGET, false, LAYOUT_RENDER_TARGET),
        ];
        for (layout, depth_unordered, expected_layout) in cases {
            let (native, terminal) = after_side(layout, ACCESS_NO_ACCESS, SYNC_NONE, depth_unordered);
            assert_eq!(native, (expected_layout, ACCESS_COMMON, SYNC_ALL));
            let mut scope = std::collections::HashMap::new();
            assert!(!scope_cut(&mut scope, [(1, false, terminal)]));
            assert!(!scope_cut(&mut scope, [(2, false, false)]));
            assert!(scope_cut(&mut scope, [(1, false, false)]), "in-list work must not erase the title's scope end");
        }
    }

    #[test]
    fn undefined_discard_and_nonterminal_after_sides_stay_intact() {
        assert_eq!(
            after_side(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false),
            ((LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE), true),
        );
        assert_eq!(
            after_side(LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL, false),
            ((LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL), false),
        );
        assert_eq!(
            after_side(LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_NONE, false),
            ((LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_ALL), false),
        );
    }

    #[test]
    fn scope_ends_between_a_discard_and_the_next_use_of_the_texture() {
        use std::collections::HashMap;
        let mut scope = HashMap::new();
        assert!(!scope_cut(&mut scope, [(1, true, true)]));
        assert!(!scope_cut(&mut scope, [(2, false, false)]));
        assert!(scope_cut(&mut scope, [(1, true, true)]));
        assert_eq!(scope.len(), 1);
        assert!(!scope_cut(&mut scope, [(3, true, false)]));
    }

    #[test]
    fn scope_ends_before_sync_before_none_on_a_named_texture() {
        use std::collections::HashMap;
        let mut scope = HashMap::new();
        assert!(!scope_cut(&mut scope, [(1, false, false)]));
        assert!(scope_cut(&mut scope, [(1, true, false)]));
        assert!(!scope_cut(&mut scope, [(1, false, false)]));
        assert!(!scope_cut(&mut scope, [(1, false, false), (2, false, false)]));
        assert!(!scope_cut(&mut scope, [(2, false, true)]));
        assert!(scope_cut(&mut scope, [(2, false, false)]));
    }

    #[test]
    fn twin_copy_skips_discard_and_undefined_sides() {
        assert_eq!(twin_copy_kind(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS, 0), Some(true));
        assert_eq!(twin_copy_kind(LAYOUT_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE, 0), Some(false));
        assert_eq!(twin_copy_kind(LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNORDERED_ACCESS, 1), None);
        assert_eq!(twin_copy_kind(LAYOUT_UNORDERED_ACCESS, LAYOUT_DEPTH_STENCIL_WRITE, 1), None);
        assert_eq!(twin_copy_kind(LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS, 0), None);
        assert_eq!(twin_copy_kind(LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 0), None);
        assert_eq!(twin_copy_kind(LAYOUT_UNORDERED_ACCESS, LAYOUT_UNDEFINED, 0), None);
        assert_eq!(twin_copy_kind(LAYOUT_SHADER_RESOURCE, LAYOUT_DEPTH_STENCIL_WRITE, 0), None);
    }

    #[test]
    fn compact_only_equal_transitions_on_adjacent_rectangles() {
        let a = Texture {
            sync: [SYNC_ALL, SYNC_ALL_SHADING],
            access: [ACCESS_COMMON, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            resource: std::ptr::dangling_mut(),
            sub: [0, 1, 0, 2, 0, 1],
            flags: 0,
        };
        let b = Texture { sub: [1, 1, 0, 2, 0, 1], ..a };
        let mut entries = vec![a, b, Texture { sub: [0, 2, 2, 1, 0, 1], ..a }];
        compact_ranges(&mut entries);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].sub, [0, 2, 0, 3, 0, 1]);
        for other in [
            a, Texture { sub: WHOLE, ..b }, Texture { sub: [1, 0, 0, 0, 0, 0], ..b },
            Texture { sub: [1, 1, 1, 2, 0, 1], ..b }, Texture { flags: 1, ..b },
            Texture { access: [ACCESS_COMMON; 2], ..b }, Texture { resource: std::ptr::null_mut(), ..b },
            Texture { sync: [SYNC_ALL; 2], ..b }, Texture { layout: [LAYOUT_SHADER_RESOURCE; 2], ..b },
        ] {
            let mut entries = vec![a, other];
            compact_ranges(&mut entries);
            assert_eq!(entries.len(), 2);
        }
        let mut split = vec![a, b];
        for t in &mut split { t.sync[1] = SYNC_SPLIT; }
        compact_ranges(&mut split);
        assert_eq!(split.len(), 2);
    }

    #[test]
    fn batch_merges_disjoint_entries_and_splits_overlapping_texture_ranges() {
        let t = |resource: usize, sub: [u32; 6]| Texture {
            sync: [SYNC_ALL, SYNC_COPY],
            access: [ACCESS_COMMON, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE],
            resource: resource as *mut core::ffi::c_void,
            sub,
            flags: 0,
        };
        let g = Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] };
        let mut batch = Batch::default();
        assert!(batch.try_merge(&[g], &[t(1, [0, 1, 0, 2, 0, 1])]));
        assert!(batch.try_merge(&[], &[t(1, [1, 1, 0, 2, 0, 1])]));
        assert_eq!(batch.textures.len(), 2);
        assert!(!batch.try_merge(&[], &[t(1, [0, 2, 0, 2, 0, 1])]));
        assert!(!batch.try_merge(&[], &[t(1, WHOLE)]));
        assert!(!batch.try_merge(&[], &[t(1, [0, 0, 0, 0, 0, 0])]));
        assert_eq!(batch.textures.len(), 2, "a refused merge changes nothing");
        assert!(batch.try_merge(&[], &[t(2, WHOLE)]));
    }

    #[test]
    fn batch_keeps_the_order_of_chained_barriers() {
        const DRAW: u32 = 0x2;
        let g = |b: (u32, u32), a: (u32, u32)| Global { sync: [b.0, a.0], access: [b.1, a.1] };
        let t = |b: (u32, u32), a: (u32, u32)| Texture {
            sync: [b.0, a.0],
            access: [b.1, a.1],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE],
            resource: 1 as *mut core::ffi::c_void,
            sub: WHOLE,
            flags: 0,
        };
        let (copy, write) = ((SYNC_COPY, ACCESS_COPY_DEST), (SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS));
        let (read, draw) = ((SYNC_COMPUTE_SHADING, ACCESS_SHADER_RESOURCE), (DRAW, ACCESS_SHADER_RESOURCE));
        let merges = |held: (&[Global], &[Texture]), new: (&[Global], &[Texture])| {
            let mut batch = Batch::default();
            assert!(batch.try_merge(held.0, held.1));
            batch.try_merge(new.0, new.1)
        };
        assert!(!merges((&[g(copy, write)], &[]), (&[g(write, draw)], &[])));
        assert!(merges((&[g(write, read)], &[]), (&[g(write, read)], &[])));
        assert!(merges((&[g(copy, draw)], &[]), (&[g(write, read)], &[])));
        assert!(!merges((&[g(copy, write)], &[]), (&[], &[t(write, draw)])));
        assert!(merges((&[g(write, read)], &[]), (&[], &[t((SYNC_ALL, ACCESS_COMMON), draw)])));
        assert!(!merges((&[], &[t(copy, write)]), (&[g(write, draw)], &[])));
        assert!(merges((&[], &[t(write, read)]), (&[g(write, read)], &[])));
    }

    #[test]
    fn batch_coalesces_globals_across_merged_calls() {
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        let mut forward = Batch::default();
        assert!(forward.try_merge(&[narrow], &[]));
        assert!(forward.try_merge(&[FULL], &[]));
        assert_eq!(forward.globals, vec![FULL]);
        let mut reverse = Batch::default();
        assert!(reverse.try_merge(&[FULL], &[]));
        assert!(reverse.try_merge(&[narrow], &[]));
        assert_eq!(reverse.globals, vec![FULL]);
    }

    #[test]
    fn dropped_waits_leave_changes_of_layout_and_are_owed() {
        let wait = Global { sync: [SYNC_COMPUTE_SHADING; 2], access: [ACCESS_UNORDERED_ACCESS; 2] };
        let texture = |layout: [u32; 2]| Texture {
            sync: [SYNC_COMPUTE_SHADING; 2],
            access: [ACCESS_UNORDERED_ACCESS; 2],
            layout,
            resource: std::ptr::null_mut(),
            sub: WHOLE,
            flags: 0,
        };
        let mut batch = Batch { globals: vec![wait], textures: vec![texture([3, 3]), texture([3, 5])], owed: false };
        assert_eq!(batch.drop_waits(), Some(2));
        assert!(batch.owed && batch.globals.is_empty());
        assert_eq!(batch.textures.len(), 1);
        assert_eq!(batch.textures[0].layout, [3, 5]);
        assert_eq!(batch.drop_waits(), Some(0));
        assert!(batch.owed);
        batch.clear();
        assert!(!batch.owed);
        let argument = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT], access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT] };
        let mut batch = Batch { globals: vec![wait, argument], ..Batch::default() };
        assert_eq!(batch.drop_waits(), None);
        assert!(!batch.owed && batch.globals.len() == 2);
    }

    #[test]
    fn shader_resource_layout_preserves_dcc_and_holds_gates_copy_brackets() {
        const SYNC_PIXEL_SHADING: u32 = 0x10;
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false, false),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_PIXEL_SHADING | SYNC_COPY),
        );
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false, true),
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false, true),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false, true),
            (LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, true, true),
            (LAYOUT_COMMON, ACCESS_COMMON, SYNC_COMPUTE_SHADING | SYNC_COPY),
        );
        assert!(!holds(LAYOUT_SHADER_RESOURCE, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE));
        assert!(holds(LAYOUT_GENERIC_READ, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_DIRECT_GENERIC_READ, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_COMMON, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_COPY_SOURCE, ACCESS_COPY_SOURCE));
        for l in [
            LAYOUT_COMMON,
            LAYOUT_GENERIC_READ,
            LAYOUT_DEPTH_STENCIL_READ,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_DIRECT_GENERIC_READ,
            21,
            22,
        ] {
            assert!(is_read_layout(l), "expected layout {l} to be a read layout");
        }
        for l in [
            LAYOUT_UNDEFINED,
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DEPTH_STENCIL_WRITE,
            LAYOUT_COPY_DEST,
            LAYOUT_RESOLVE_DEST,
            20,
            23,
        ] {
            assert!(!is_read_layout(l), "expected layout {l} not to be a read layout");
        }
    }

    #[test]
    fn clamp_after_wait_scopes_to_its_scratch_buffer() {
        let g = Wait::ClampAfter.global();
        assert_eq!(g.sync, [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT]);
        assert_eq!(g.access, [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT]);
        assert!(g.global_takes());
        for compute in [false, true] {
            assert!(valid_scope(g.sync[0], g.access[0], compute));
            assert!(valid_scope(g.sync[1], g.access[1], compute));
        }
    }

    #[test]
    fn an_empty_group_list_orders_nothing() {
        let mut read = Read::default();
        super::read(0, std::ptr::null(), &mut read);
        assert!(read.kept.is_empty());
        assert!(!read.orders_indirect);
    }

    #[test]
    fn intel_exposure_waits_cover_the_right_programs_and_hosts() {
        assert!(exposure_waits(true, true, EXPOSURE_SUMS));
        assert!(exposure_waits(true, true, "214CAE4F6E1EF745"));
        assert!(!exposure_waits(false, true, EXPOSURE_SUMS), "switch off");
        assert!(!exposure_waits(true, false, EXPOSURE_SUMS), "not Intel");
        for hash in [EXPOSURE_CLEARS, EXPOSURE_METERS, "6318f669e4f17d65", "", "214cae4f6e1ef74"] {
            assert!(!exposure_waits(true, true, hash), "{hash:?}");
        }
        for hash in [EXPOSURE_SUMS, EXPOSURE_METERS, "E622B718B6D9B057"] {
            assert!(exposure_flushes(true, true, hash), "{hash}");
            assert!(!exposure_flushes(false, true, hash), "{hash}: switch off");
            assert!(!exposure_flushes(true, false, hash), "{hash}: not native-Windows Intel");
        }
        for hash in [EXPOSURE_CLEARS, "", "214cae4f6e1ef74"] {
            assert!(!exposure_flushes(true, true, hash), "{hash:?}");
        }
    }

    #[test]
    fn intel_exposure_waits_are_valid_global_barriers() {
        assert_eq!(EXPOSURE_WAIT.sync, [SYNC_COMPUTE_SHADING; 2]);
        assert_eq!(EXPOSURE_WAIT.access, [ACCESS_UNORDERED_ACCESS; 2]);
        assert!(EXPOSURE_WAIT.global_takes());
        assert!(EXPOSURE_WAIT.known());
        assert!(!EXPOSURE_WAIT.orders_indirect());
        assert_eq!(EXPOSURE_FLUSH.sync, [SYNC_ALL, SYNC_COMPUTE_SHADING]);
        assert_eq!(EXPOSURE_FLUSH.access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert!(EXPOSURE_FLUSH.global_takes());
        assert!(EXPOSURE_FLUSH.known());
        assert!(!EXPOSURE_FLUSH.orders_indirect());
    }
}
