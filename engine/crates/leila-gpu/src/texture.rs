pub(crate) mod ahead;
pub(crate) mod claim;
pub(crate) mod hoist;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{HostList, host};
use crate::object::This;
use crate::memcalls::ps::PSAPI_WORKING_SET_EX_INFORMATION;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

pub(crate) struct Staging {
    buffer: ID3D12Resource,
    base: u64,
    _piece: Option<crate::pool::StagingPiece>,
    #[cfg(feature = "diagnostics")]
    size: u64,
    data: *mut u8,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    layout: leila_formats::texture::Layout,
    mips: u32,
    first: u32,
    level0: u32,
    read: usize,
    serial: u64,
    holds: Arc<crate::resource::Holds>,
    once: std::sync::atomic::AtomicBool,
    bytes: u64,
    memory: *const u8,
    last: Mutex<Last>,
    dirty: std::sync::atomic::AtomicBool,
    uploaded: std::sync::atomic::AtomicBool,
    used: std::sync::atomic::AtomicU64,
    expected: std::sync::atomic::AtomicU64,
    on_demand: bool,
    detiled: std::sync::atomic::AtomicU32,
    judged: [std::sync::atomic::AtomicU64; 2],
    waiting: std::sync::atomic::AtomicU64,
    exact: std::sync::atomic::AtomicBool,
    gpu: Option<Gpu>,
}

struct Gpu {
    linear: ID3D12Resource,
    pooled: u64,
    raw: crate::gpudetile::Raw,
    jobs: Vec<crate::gpudetile::Job>,
    recorded: std::sync::atomic::AtomicU64,
}

static SPARE_LINEAR: Mutex<(std::collections::BTreeMap<u64, Vec<SpareLinear>>, u64)> =
    Mutex::new((std::collections::BTreeMap::new(), 0));

const LINEAR_ITEM_MOST: u64 = 64 << 20;
const LINEAR_POOL_MOST: u64 = 256 << 20;

struct SpareLinear(ID3D12Resource);
unsafe impl Send for SpareLinear {}

pub(crate) fn trim_spare_linear() {
    let mut all = SPARE_LINEAR.lock().unwrap_or_else(|e| e.into_inner());
    if all.1 == 0 {
        return;
    }
    let spare = std::mem::take(&mut all.0);
    all.1 = 0;
    drop(all);
    drop(spare);
}

fn linear_buffer(host: &crate::host::Host, total: u64) -> Option<(ID3D12Resource, u64)> {
    let taken = linear_buffer_from(host, total);
    if let Some((buffer, _)) = &taken {
        crate::cardledger::retag(buffer, crate::cardledger::Kind::Scratch);
    }
    taken
}

fn linear_buffer_from(host: &crate::host::Host, total: u64) -> Option<(ID3D12Resource, u64)> {
    let size = total.max(64 << 10).next_power_of_two();
    if size > LINEAR_ITEM_MOST {
        return host.uav_buffer(total).map(|b| (b, 0));
    }
    let spare = {
        let mut all = SPARE_LINEAR.lock().unwrap_or_else(|e| e.into_inner());
        let taken = all.0.get_mut(&size).and_then(Vec::pop);
        if taken.is_some() {
            all.1 -= size;
        }
        taken
    };
    match spare {
        Some(SpareLinear(buffer)) => Some((buffer, size)),
        None => host.uav_buffer(size).map(|b| (b, size)),
    }
}

pub(crate) static DETILED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
pub(crate) static BY_MODE: [std::sync::atomic::AtomicU64; 28] = [const { std::sync::atomic::AtomicU64::new(0) }; 28];

#[derive(Default)]
struct Last {
    hash: Option<Digest>,
    asked: u64,
    partial: Option<u64>,
    hot_until: u64,
    plane: Option<Digest>,
    plane_frame: u64,
    plane_same: bool,
    plane_changes: u32,
    plane_trust_until: u64,
}

impl Last {
    fn plane_step(&mut self, frame: u64, sample: impl FnOnce() -> Digest) -> bool {
        const VIDEO: u32 = 4;
        const TRUST: u64 = 30;
        if frame < self.plane_trust_until {
            return false;
        }
        if self.plane.is_some() && self.plane_frame == frame && !self.plane_same {
            return false;
        }
        let now = sample();
        let same = self.plane == Some(now);
        self.plane = Some(now);
        self.plane_frame = frame;
        self.plane_same = same;
        if same {
            self.plane_changes = 0;
        } else {
            self.plane_changes += 1;
            if self.plane_changes >= VIDEO {
                self.plane_changes = 0;
                self.plane_trust_until = frame + TRUST;
            }
        }
        same
    }
}

fn plane_same() -> bool {
    crate::toggled!("LEILA_PLANE_SAME")
}

static PLANES: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

const HOT_FRAMES: u64 = 64;

const PARTIAL_EVERY: u64 = 30;

fn partial_due(at: Option<u64>, frame: u64, written: bool) -> bool {
    at.is_none_or(|at| if written { frame != at } else { frame >= at + PARTIAL_EVERY })
}

fn partial_written() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PARTIAL_WRITTEN").is_some_and(|v| v == "1"))
}

fn hot_textures() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_TEXTURE_HOT").is_none_or(|v| v != "0"))
}

fn turn_phase(start: usize) -> u64 {
    static SPREAD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *SPREAD.get_or_init(|| std::env::var_os("LEILA_TEXTURE_TURN_SPREAD").is_some_and(|v| v == "1")) {
        (start as u64 >> 12).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40
    } else {
        (start >> 16) as u64
    }
}

unsafe impl Send for Staging {}
unsafe impl Sync for Staging {}

static STAGING: Mutex<Option<HashMap<usize, Arc<Staging>>>> = Mutex::new(None);

struct Through {
    buffer: Option<ID3D12Resource>,
    parts: Vec<(
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    )>,
}

impl Through {
    fn fits(&self, written: &D3D12_RESOURCE_DESC, read: &D3D12_RESOURCE_DESC) -> bool {
        through_fits(&self.parts, self.buffer.is_some(), written, read)
    }
}

fn alias_parts(d: &D3D12_RESOURCE_DESC) -> u32 {
    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(d.DepthOrArraySize)
    };
    u32::from(d.MipLevels) * layers
}

type AliasPart = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_PLACED_SUBRESOURCE_FOOTPRINT);

fn through_fits(
    parts: &[AliasPart],
    buffered: bool,
    written: &D3D12_RESOURCE_DESC,
    read: &D3D12_RESOURCE_DESC,
) -> bool {
    let Some((w, r)) = parts.first() else { return false };
    parts.len() == alias_parts(written) as usize
        && parts.len() == alias_parts(read) as usize
        && w.Footprint.Format == written.Format
        && r.Footprint.Format == read.Format
        && buffered != direct(written.Format, read.Format)
}

#[cfg(test)]
mod alias_layout_tests {
    use super::{AliasPart, through_fits};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    fn texture(format: DXGI_FORMAT, levels: u16) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: levels,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    fn layouts(written: &D3D12_RESOURCE_DESC, read: &D3D12_RESOURCE_DESC) -> Vec<AliasPart> {
        let part = |d: &D3D12_RESOURCE_DESC, level: u32| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: d.Format,
                Width: (d.Width >> level) as u32,
                Height: d.Height >> level,
                Depth: 1,
                RowPitch: 1024,
            },
        };
        (0..u32::from(written.MipLevels))
            .map(|level| (part(written, level), part(read, level)))
            .collect()
    }

    #[test]
    fn alias_layouts_are_made_again_for_other_textures() {
        let written = texture(DXGI_FORMAT_R32_UINT, 3);
        let read = texture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, 3);
        let parts = layouts(&written, &read);
        assert!(through_fits(&parts, true, &written, &read));
        let other = texture(DXGI_FORMAT_R16G16_FLOAT, 3);
        assert!(!through_fits(&parts, true, &other, &read));
        let fewer = texture(DXGI_FORMAT_R32_UINT, 2);
        assert!(!through_fits(&parts, true, &fewer, &read));
        let held = texture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, 1);
        assert!(!through_fits(&parts, true, &written, &held));
        assert!(!through_fits(&parts, false, &written, &read));
        assert!(!through_fits(&[], true, &written, &read));
    }
}

static THROUGH_STALE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

const ALIAS_PARTS: u32 = 54;

unsafe impl Send for Through {}
unsafe impl Sync for Through {}

fn direct(
    written: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    read: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
) -> bool {
    use windows::Win32::Graphics::Dxgi::Common::*;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("LEILA_ALIAS_DIRECT").is_some_and(|v| v == "1"));
    let word = |f| f == DXGI_FORMAT_R32_UINT || f == DXGI_FORMAT_R32_SINT;
    let shared = |f| f == DXGI_FORMAT_R9G9B9E5_SHAREDEXP;
    on && (word(written) && shared(read) || shared(written) && word(read))
}

static THROUGH: Mutex<Option<HashMap<usize, Arc<Through>>>> = Mutex::new(None);

pub(crate) fn alias(list: &HostList, placed: This, source: This) -> bool {
    const TARGET_OR_UNORDERED: u32 = 0x4 | 0x8;
    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;
    if crate::resource::alias_share()
        && let (Some(a), Some(b)) = (crate::resource::host_copy(placed), crate::resource::host_copy(source))
    {
        if Arc::ptr_eq(&a, &b) {
            return true;
        }
        static APART: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = APART.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n <= 4 || n.is_power_of_two() {
            tracing::info!(
                times = n,
                view = ?placed,
                texture = ?source,
                view_desc = %crate::resource::desc_text(placed),
                texture_desc = %crate::resource::desc_text(source),
                view_castable = crate::resource::is_castable(&a.texture),
                texture_castable = crate::resource::is_castable(&b.texture),
                "an alias copy where the view does not share the texture's host copy (LEILA_ALIAS_SHARE)"
            );
        }
    }
    crate::resource::want_level(placed, 0);
    let (Some(to), Some(from)) = (
        crate::resource::host_resource(placed),
        crate::resource::host_resource(source),
    ) else {
        return false;
    };
    let Some(host) = host() else { return false };
    let (of_from, of_to) = unsafe { (from.GetDesc(), to.GetDesc()) };
    let through = {
        let mut map = THROUGH.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(HashMap::new);
        let stale = match map.get(&(placed as usize)) {
            Some(through) if through.fits(&of_from, &of_to) => None,
            Some(_) => map.remove(&(placed as usize)),
            None => None,
        };
        if let Some(stale) = stale {
            let n = THROUGH_STALE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                let formats = |(w, r): &AliasPart| (w.Footprint.Format.0, r.Footprint.Format.0);
                tracing::info!(
                    times = n,
                    view = ?placed,
                    texture = ?source,
                    parts = stale.parts.len(),
                    made_for = ?stale.parts.first().map(formats),
                    formats_now = ?(of_from.Format.0, of_to.Format.0),
                    parts_now = ?(alias_parts(&of_from), alias_parts(&of_to)),
                    "an alias copy's layouts were made for other textures: made again"
                );
            }
        }
        match map.get(&(placed as usize)) {
            Some(through) => through.clone(),
            None => {
                let parts = alias_parts(&of_from);
                if parts == 0 || parts > ALIAS_PARTS || parts != alias_parts(&of_to) {
                    return false;
                }
                let mut rows = [(); 2]
                    .map(|()| vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); parts as usize]);
                let mut bytes = [0u64; 2];
                unsafe {
                    host.device.GetCopyableFootprints(
                        &of_from,
                        0,
                        parts,
                        0,
                        Some(rows[0].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[0]),
                    );
                    host.device.GetCopyableFootprints(
                        &of_to,
                        0,
                        parts,
                        0,
                        Some(rows[1].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[1]),
                    );
                }
                let alike = rows[0].iter().zip(&rows[1]).all(|(a, b)| {
                    let (fa, fb) = (a.Footprint, b.Footprint);
                    a.Offset == b.Offset
                        && (fa.Width, fa.Height, fa.Depth, fa.RowPitch)
                            == (fb.Width, fb.Height, fb.Depth, fb.RowPitch)
                });
                if bytes[0] == 0 || bytes[0] != bytes[1] || !alike {
                    return false;
                }
                let buffer = if direct(of_from.Format, of_to.Format) {
                    None
                } else {
                    let Some(buffer) = host.uav_buffer(bytes[0]) else {
                        return false;
                    };
                    crate::cardledger::retag(&buffer, crate::cardledger::Kind::Scratch);
                    crate::host::name(&buffer, || {
                        format!(
                            "alias copy {}x{} f{} to f{}",
                            of_from.Width, of_from.Height, of_from.Format.0, of_to.Format.0
                        )
                    });
                    Some(buffer)
                };
                tracing::info!(
                    view = ?placed,
                    texture = ?source,
                    width = of_from.Width,
                    height = of_from.Height,
                    parts,
                    written_as = of_from.Format.0,
                    read_as = of_to.Format.0,
                    direct = buffer.is_none(),
                    "a view placed in the memory of a texture the host writes, in another format: read from that texture by a copy on the host"
                );
                let [of_written, of_read] = rows;
                let through = Arc::new(Through {
                    buffer,
                    parts: of_written.into_iter().zip(of_read).collect(),
                });
                map.insert(placed as usize, through.clone());
                through
            }
        }
    };
    let first = list.first_use(placed as usize);
    let before = list.transition(source, COPY_SOURCE).map(|(texture, before)| {
        let state = crate::host::legal_state(texture, COPY_SOURCE);
        let barrier = crate::host::transition(
            texture,
            D3D12_RESOURCE_STATES(before as i32),
            D3D12_RESOURCE_STATES(state as i32),
        );
        unsafe { crate::barstat::rb(&list.list, &[barrier]) };
        before
    });
    if !first && before.is_none() {
        return true;
    }
    card_writes(list, placed, to, None);
    crate::list::ensure_state(list, placed, COPY_DEST);
    let part = |texture: &ID3D12Resource, index: usize| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index as u32,
        },
    };
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("alias copy of {source:?} into {placed:?}"));
    let Some(buffer) = &through.buffer else {
        for index in 0..through.parts.len() {
            unsafe {
                list.list
                    .CopyTextureRegion(&part(to, index), 0, 0, 0, &part(from, index), None);
            }
        }
        if let Some(before) = before
            && before & TARGET_OR_UNORDERED != 0
        {
            crate::alias_rt::restoring(|| crate::list::ensure_state(list, source, before));
        }
        return true;
    };
    let rows = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, read, written) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    unsafe {
        crate::barstat::rb(&list.list, &[crate::host::transition(buffer, common, written)]);
        for (index, (of_written, _)) in through.parts.iter().enumerate() {
            list.list
                .CopyTextureRegion(&rows(of_written), 0, 0, 0, &part(from, index), None);
        }
        crate::barstat::rb(&list.list, &[crate::host::transition(buffer, written, read)]);
        for (index, (_, of_read)) in through.parts.iter().enumerate() {
            list.list
                .CopyTextureRegion(&part(to, index), 0, 0, 0, &rows(of_read), None);
        }
        crate::barstat::rb(&list.list, &[crate::host::transition(buffer, read, common)]);
    }
    list.keep(buffer);
    if let Some(before) = before
        && before & TARGET_OR_UNORDERED != 0
    {
        crate::alias_rt::restoring(|| crate::list::ensure_state(list, source, before));
    }
    true
}

fn no_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_TEXTURE_NO_WAIT").is_some_and(|v| v == "1"))
}

fn fill_unlocked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_TEXTURE_FILL").is_none_or(|v| v != "0"))
}

pub(crate) static UNLOCKED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub(crate) static EXACT_UNLOCKED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn exact_unlocked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_EXACT_NO_WAIT").is_none_or(|v| v != "0"))
}

pub(crate) static REFRESH_WAITS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn waited<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    REFRESH_WAITS[slot].fetch_add(started.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    out
}

thread_local! {
    static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn with_read<R>(size: usize, f: impl FnOnce(&mut [u8]) -> R) -> R {
    READ.with(|read| {
        let mut read = read.borrow_mut();
        if read.len() < size {
            read.resize(size, 0);
        }
        f(&mut read[..size])
    })
}

fn through_copy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_TEXTURE_COPY").is_some_and(|v| v == "1"))
}

fn with_title<R>(memory: *const u8, size: usize, f: impl FnOnce(&[u8]) -> R) -> R {
    with_read(size, |read| {
        crate::host::copy_mapped(read.as_mut_ptr(), memory, size, false);
        f(read)
    })
}

static STAGED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub(crate) fn live_staging_bytes() -> u64 {
    STAGED[1].load(std::sync::atomic::Ordering::Relaxed)
}

impl Drop for Staging {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        STAGED[0].fetch_sub(1, Relaxed);
        STAGED[1].fetch_sub(self.bytes, Relaxed);
        if let Some(gpu) = &self.gpu
            && gpu.pooled != 0
        {
            let mut all = SPARE_LINEAR.lock().unwrap_or_else(|e| e.into_inner());
            if all.1 + gpu.pooled <= LINEAR_POOL_MOST {
                all.1 += gpu.pooled;
                crate::cardledger::retag(&gpu.linear, crate::cardledger::Kind::UavPool);
                all.0.entry(gpu.pooled).or_default().push(SpareLinear(gpu.linear.clone()));
            }
        }
    }
}

#[cfg(any(test, feature = "diagnostics"))]
pub(crate) fn memory() -> [u64; 3] {
    use std::sync::atomic::Ordering::Relaxed;
    let kept = STAGING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(0, |map| map.len() as u64);
    [STAGED[0].load(Relaxed), STAGED[1].load(Relaxed), kept]
}

static LET_GO: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(any(test, feature = "diagnostics"))]
pub(crate) fn let_go() -> [u64; 2] {
    use std::sync::atomic::Ordering::Relaxed;
    [LET_GO[0].load(Relaxed), LET_GO[1].load(Relaxed)]
}

pub(crate) fn let_go_idle() {
    let_go_staging(crate::host::ram_idle_ms(crate::residency::headroom()));
}

pub(crate) fn let_go_staging(idle_ms: u64) -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    const IDLE_FRAMES: u64 = 4;
    let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = map.as_mut() else {
        return (0, 0);
    };
    if map.is_empty() {
        return (0, 0);
    }
    let (mut went, mut bytes) = (0u64, 0u64);
    map.retain(|_, s| {
        let keep = Arc::strong_count(s) > 1
            || !crate::host::long_ago(s.used.load(Relaxed), idle_ms, IDLE_FRAMES);
        if !keep {
            LET_GO[0].fetch_add(1, Relaxed);
            LET_GO[1].fetch_add(s.bytes, Relaxed);
            went += 1;
            bytes += s.bytes;
        }
        keep
    });
    if went > 0 {
        crate::host::trail(|| format!("sweep: {went} staging buffers of textures let go ({} KiB), held by no list", bytes >> 10));
    }
    (went, bytes)
}

static HOST_WRITTEN: std::sync::RwLock<Option<std::collections::HashSet<usize>>> = std::sync::RwLock::new(None);

static HOST_WRITTEN_RANGES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[derive(Default)]
struct WrittenAt {
    map: std::collections::BTreeMap<u64, (u64, u32, u32, u32, u32, usize)>,
    max_bytes: u64,
}

impl WrittenAt {
    fn insert(&mut self, address: u64, entry: (u64, u32, u32, u32, u32, usize)) {
        self.max_bytes = self.max_bytes.max(entry.0);
        if self.map.insert(address, entry).is_none() {
            HOST_WRITTEN_RANGES.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    fn remove_resource(&mut self, resource: usize) {
        let before = self.map.len();
        self.map.retain(|_, d| d.5 != resource);
        let removed = before - self.map.len();
        if removed != 0 {
            HOST_WRITTEN_RANGES.fetch_sub(removed, std::sync::atomic::Ordering::Release);
            if self.map.is_empty() {
                self.max_bytes = 0;
            }
        }
    }

    fn has_overlap(&self, start: u64, end: u64) -> bool {
        if self.map.is_empty() || start >= end {
            return false;
        }
        let low = start.saturating_sub(self.max_bytes);
        self.map.range(low..end).any(|(&at, d)| at.saturating_add(d.0) > start)
    }

    fn take_overlapping(&mut self, start: u64, end: u64) -> Vec<usize> {
        if self.map.is_empty() || start >= end {
            return Vec::new();
        }
        let low = start.saturating_sub(self.max_bytes);
        let keys: Vec<u64> = self
            .map
            .range(low..end)
            .filter_map(|(&at, d)| (at.saturating_add(d.0) > start).then_some(at))
            .collect();
        if keys.is_empty() {
            return Vec::new();
        }
        let mut resources = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(d) = self.map.remove(&key) {
                resources.push(d.5);
            }
        }
        if !resources.is_empty() {
            HOST_WRITTEN_RANGES.fetch_sub(resources.len(), std::sync::atomic::Ordering::Release);
            if self.map.is_empty() {
                self.max_bytes = 0;
            }
        }
        resources
    }
}

#[derive(Default)]
struct WrittenPlaced {
    map: std::collections::BTreeMap<(u64, usize), u64>,
    max_bytes: u64,
}

impl WrittenPlaced {
    fn insert(&mut self, address: u64, resource: usize, bytes: u64) {
        self.max_bytes = self.max_bytes.max(bytes);
        if self.map.insert((address, resource), bytes).is_none() {
            HOST_WRITTEN_RANGES.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    fn remove_resource(&mut self, resource: usize) {
        let before = self.map.len();
        self.map.retain(|&(_, r), _| r != resource);
        let removed = before - self.map.len();
        if removed != 0 {
            HOST_WRITTEN_RANGES.fetch_sub(removed, std::sync::atomic::Ordering::Release);
            if self.map.is_empty() {
                self.max_bytes = 0;
            }
        }
    }

    fn has_overlap(&self, start: u64, end: u64) -> bool {
        if self.map.is_empty() || start >= end {
            return false;
        }
        let low = start.saturating_sub(self.max_bytes);
        self.map.range((low, 0)..(end, 0)).any(|(&(at, _), &bytes)| at.saturating_add(bytes) > start)
    }

    fn take_overlapping(&mut self, start: u64, end: u64) -> Vec<usize> {
        if self.map.is_empty() || start >= end {
            return Vec::new();
        }
        let low = start.saturating_sub(self.max_bytes);
        let keys: Vec<(u64, usize)> = self
            .map
            .range((low, 0)..(end, 0))
            .filter_map(|(&k, &bytes)| (k.0.saturating_add(bytes) > start).then_some(k))
            .collect();
        if keys.is_empty() {
            return Vec::new();
        }
        let mut resources = Vec::with_capacity(keys.len());
        for key in keys {
            if self.map.remove(&key).is_some() {
                resources.push(key.1);
            }
        }
        if !resources.is_empty() {
            HOST_WRITTEN_RANGES.fetch_sub(resources.len(), std::sync::atomic::Ordering::Release);
            if self.map.is_empty() {
                self.max_bytes = 0;
            }
        }
        resources
    }
}

fn mark_host_written(resource: usize) -> bool {
    let already = HOST_WRITTEN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&resource));
    if already {
        return false;
    }
    HOST_WRITTEN
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert(resource)
}

fn record_host_written(resource: usize, address: u64, bytes: u64, words: &[u32; 14]) {
    if address != 0 && bytes > 0 {
        HOST_WRITTEN_AT
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(address, (bytes, words[4], words[6], words[7], words[8], resource));
    }
}

fn record_host_written_view(resource: usize, address: u64, bytes: u64) {
    if address != 0 && bytes > 0 {
        HOST_WRITTEN_PLACED
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(address, resource, bytes);
    }
}

pub(crate) fn host_written(resource: This) {
    let new = mark_host_written(resource as usize);
    if new && let Some((at, desc)) = crate::resource::texture_memory(resource) {
        let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
        let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
        record_host_written(resource as usize, at as u64, bytes, &words);
    }
}

pub(crate) fn host_written_view(resource: This) {
    let new = mark_host_written(resource as usize);
    if new && let Some((at, desc)) = crate::resource::texture_memory(resource) {
        let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
        let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
        record_host_written_view(resource as usize, at as u64, bytes);
    }
}

static HOST_WRITTEN_AT: std::sync::RwLock<WrittenAt> = std::sync::RwLock::new(WrittenAt {
    map: std::collections::BTreeMap::new(),
    max_bytes: 0,
});

static HOST_WRITTEN_PLACED: std::sync::RwLock<WrittenPlaced> = std::sync::RwLock::new(WrittenPlaced {
    map: std::collections::BTreeMap::new(),
    max_bytes: 0,
});

pub(crate) fn has_host_written_ranges() -> bool {
    HOST_WRITTEN_RANGES.load(std::sync::atomic::Ordering::Acquire) != 0
}

pub(crate) fn remapped(at: usize, len: usize) {
    if len == 0 || !has_host_written_ranges() {
        return;
    }
    let start = at as u64;
    let end = start.saturating_add(len as u64);
    if start >= end {
        return;
    }
    let stale_sources = {
        let hit = HOST_WRITTEN_AT
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .has_overlap(start, end);
        if hit {
            HOST_WRITTEN_AT
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .take_overlapping(start, end)
        } else {
            Vec::new()
        }
    };
    let stale_views = {
        let hit = HOST_WRITTEN_PLACED
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .has_overlap(start, end);
        if hit {
            HOST_WRITTEN_PLACED
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .take_overlapping(start, end)
        } else {
            Vec::new()
        }
    };
    if !stale_views.is_empty() {
        if let Some(set) = HOST_WRITTEN.write().unwrap_or_else(|e| e.into_inner()).as_mut() {
            for &view in &stale_views {
                set.remove(&view);
            }
        }
        if let Some(set) = WRITE_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            for &view in &stale_views {
                set.remove(&view);
            }
        }
        if let Some(map) = STAGING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            for &view in &stale_views {
                map.remove(&view);
            }
        }
    }
    if (!stale_views.is_empty() || !stale_sources.is_empty())
        && SEEDS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|seeds| !seeds.is_empty())
        && let Some(seeds) = SEEDS.write().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        seeds.retain(|view, source| {
            !stale_views.contains(view) && !stale_views.contains(source) && !stale_sources.contains(source)
        });
    }
}

pub(crate) fn host_written_like(address: u64, desc: &[u32; 14]) -> Option<This> {
    let table = HOST_WRITTEN_AT.read().unwrap_or_else(|e| e.into_inner());
    let &(_, width, height, layers_levels, format, resource) = table.map.get(&address)?;
    let family = |f: u32| crate::resource::family(crate::resource::pc_format(f));
    (desc[5] == 0 && (desc[4], desc[6], desc[7]) == (width, height, layers_levels) && family(desc[8]) == family(format))
        .then_some(resource as This)
}

static SEEDS: std::sync::RwLock<Option<HashMap<usize, usize>>> = std::sync::RwLock::new(None);

pub(crate) fn host_written_block_like(address: u64, desc: &[u32; 14]) -> Option<This> {
    let table = HOST_WRITTEN_AT.read().unwrap_or_else(|e| e.into_inner());
    let &(_, width, height, layers_levels, format, resource) = table.map.get(&address)?;
    let block = |f: u32| crate::resource::element(crate::resource::pc_format(f));
    (desc[5] == 0
        && (desc[4], desc[6]) == (width, height)
        && desc[7] & 0xFFFF == layers_levels & 0xFFFF
        && (1..=layers_levels >> 16).contains(&(desc[7] >> 16))
        && block(desc[8]).is_some()
        && block(desc[8]) == block(format))
    .then_some(resource as This)
}

pub(crate) fn seed_later(view: This, source: This) {
    SEEDS.write().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(view as usize, source as usize);
    host_written_view(view);
    tracing::info!(view = ?view, source = ?source, "a view over a texture the host copied into takes its levels from it");
}

pub(crate) fn seed_pending(list: &HostList, view: This) -> bool {
    let source = {
        let seeds = SEEDS.read().unwrap_or_else(|e| e.into_inner());
        let Some(waiting) = seeds.as_ref().filter(|s| !s.is_empty()) else { return false };
        match waiting.get(&(view as usize)) {
            Some(s) => *s as This,
            None => return false,
        }
    };
    SEEDS.write().unwrap_or_else(|e| e.into_inner()).as_mut().map(|seeds| seeds.remove(&(view as usize)));
    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;
    crate::resource::want_level(view, 0);
    let (Some(to), Some(from), Some(host)) =
        (crate::resource::host_resource(view), crate::resource::host_resource(source), host())
    else {
        return false;
    };
    let (of_to, of_from) = unsafe { (to.GetDesc(), from.GetDesc()) };
    let layers = u32::from(of_to.DepthOrArraySize.max(1));
    let (levels_to, levels_from) = (u32::from(of_to.MipLevels.max(1)), u32::from(of_from.MipLevels.max(1)));
    let base = |r: This| crate::resource::made_copy(r).map_or(0, |c| c.base);
    let (base_to, base_from) = (base(view), base(source));
    let Some(shift) = base_to.checked_sub(base_from) else { return false };
    if levels_to + shift > levels_from || layers != u32::from(of_from.DepthOrArraySize.max(1)) {
        return false;
    }
    let mut parts = Vec::new();
    let mut at = 0u64;
    for layer in 0..layers {
        for level in 0..levels_to {
            let (mut a, mut b) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default());
            let (mut rows, mut total) = (0u32, 0u64);
            let (sf, st) = (level + shift + layer * levels_from, level + layer * levels_to);
            unsafe {
                host.device.GetCopyableFootprints(&of_from, sf, 1, 0, Some(&mut a), Some(&mut rows), None, Some(&mut total));
                host.device.GetCopyableFootprints(&of_to, st, 1, 0, Some(&mut b), None, None, None);
            }
            let (fa, fb) = (a.Footprint, b.Footprint);
            if (fa.Width, fa.Height, fa.Depth, fa.RowPitch) != (fb.Width, fb.Height, fb.Depth, fb.RowPitch) {
                return false;
            }
            at = at.next_multiple_of(512);
            a.Offset = at;
            b.Offset = at;
            parts.push((sf, st, a, b));
            at += u64::from(fa.RowPitch) * u64::from(rows) * u64::from(fa.Depth.max(1));
        }
    }
    let Some(buffer) = host.uav_buffer(at.max(512)) else { return false };
    crate::cardledger::retag(&buffer, crate::cardledger::Kind::Scratch);
    list.keep(&buffer);
    crate::list::ensure_state(list, source, COPY_SOURCE);
    crate::list::ensure_state(list, view, COPY_DEST);
    let location = |r: &ID3D12Resource, kind: D3D12_TEXTURE_COPY_TYPE, any: D3D12_TEXTURE_COPY_LOCATION_0| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(r) },
        Type: kind,
        Anonymous: any,
    };
    unsafe {
        for &(sf, _, a, _) in &parts {
            let into = location(&buffer, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: a });
            let out = location(from, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sf });
            { let _m = crate::marks::copy(&*list.list, "ours: texture seed, out"); list.list.CopyTextureRegion(&into, 0, 0, 0, &out, None); }
        }
        let barrier = crate::host::transition(&buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
        list.list.ResourceBarrier(&[barrier]);
        for &(_, st, _, b) in &parts {
            let into = location(to, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: st });
            let out = location(&buffer, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: b });
            { let _m = crate::marks::copy(&*list.list, "ours: texture seed, out"); list.list.CopyTextureRegion(&into, 0, 0, 0, &out, None); }
        }
    }
    true
}

pub(crate) fn placed_in_host_written(address: u64, desc: &[u32; 14]) {
    let hit = {
        let table = HOST_WRITTEN_AT.read().unwrap_or_else(|e| e.into_inner());
        let low = address.saturating_sub(table.max_bytes);
        table
            .map
            .range(low..=address)
            .rev()
            .find(|&(&at, d)| address < at.saturating_add(d.0))
            .map(|(&at, &d)| (at, d))
    };
    if let Some((at, (bytes, width, height, layers_levels, format, _))) = hit {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
            tracing::warn!(
                view_address = format_args!("{address:#x}"),
                view_offset = address - at,
                view_width = desc[4],
                view_height = desc[6],
                view_layers_levels = format_args!("{:#x}", desc[7]),
                view_format = desc[8],
                copied_address = format_args!("{at:#x}"),
                copied_bytes = bytes,
                copied_width = width,
                copied_height = height,
                copied_layers_levels = format_args!("{layers_levels:#x}"),
                copied_format = format,
                "HERO LEAD: a placed texture view lies in the memory of a texture the host copied into: it is filled from title memory, which the copy never reached"
            );
        }
    }
}

pub(crate) fn host_wrote(resource: usize) -> bool {
    HOST_WRITTEN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&resource))
}

pub(crate) fn forget(resource: usize) {
    let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = map.as_mut() {
        map.remove(&resource);
    }
    let mut set = HOST_WRITTEN.write().unwrap_or_else(|e| e.into_inner());
    if let Some(set) = set.as_mut() {
        set.remove(&resource);
    }
    if has_host_written_ranges() {
        HOST_WRITTEN_AT
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove_resource(resource);
        HOST_WRITTEN_PLACED
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove_resource(resource);
    }
    if let Some(set) = WRITE_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        set.remove(&resource);
    }
    if let Some(seeds) = SEEDS.write().unwrap_or_else(|e| e.into_inner()).as_mut() {
        seeds.retain(|&view, source| view != resource && *source != resource);
    }
    let mut through = THROUGH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(through) = through.as_mut() {
        through.remove(&resource);
    }
}

pub(crate) fn title_written(texture: &ID3D12Resource) -> bool {
    const TARGET_DEPTH_UNORDERED: i32 = 0x7;
    unsafe { texture.GetDesc() }.Flags.0 & TARGET_DEPTH_UNORDERED == 0
}

pub(crate) fn upload(list: &HostList, resource: This, _texture: &ID3D12Resource) {
    upload_from(list, resource, 0);
}

thread_local! {
    pub(crate) static BAKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static PICKING: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_TEXTURE_ONCE").is_none_or(|v| v != "0"))
}

fn fill_ahead_on() -> bool {
    crate::asked_for!("LEILA_FILL_AHEAD")
}

static FILLS: (Mutex<std::collections::VecDeque<Arc<Staging>>>, std::sync::Condvar) =
    (Mutex::new(std::collections::VecDeque::new()), std::sync::Condvar::new());

const FILLS_MOST: usize = 512;

const FILL_THREADS: usize = 2;

static FILLED_AHEAD: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn fill_ahead(staging: &Arc<Staging>) {
    use std::sync::atomic::Ordering::Relaxed;
    if !fill_ahead_on()
        || !fill_ahead_takes(
            staging.once.load(Relaxed),
            staging.uploaded.load(Relaxed),
            staging.exact.load(Relaxed),
            staging.on_demand,
            staging.is_gpu(),
        )
    {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        for n in 0..FILL_THREADS {
            if let Err(e) = std::thread::Builder::new().name(format!("leila-texture-fills-{n}")).spawn(fill_worker) {
                tracing::warn!(error = %e, "no thread for texture fills ahead");
            }
        }
    });
    let mut waiting = FILLS.0.lock().unwrap_or_else(|e| e.into_inner());
    if waiting.len() >= FILLS_MOST {
        drop(waiting);
        FILLED_AHEAD[3].fetch_add(1, Relaxed);
        return;
    }
    waiting.push_back(staging.clone());
    drop(waiting);
    FILLED_AHEAD[0].fetch_add(1, Relaxed);
    FILLS.1.notify_one();
}

fn fill_ahead_takes(once: bool, uploaded: bool, exact: bool, on_demand: bool, gpu: bool) -> bool {
    once && !uploaded && !exact && !on_demand && !gpu
}

#[cfg(test)]
mod fill_ahead_tests {
    use super::fill_ahead_takes;

    #[test]
    fn only_a_fresh_one_upload_staging_buffer_is_filled_ahead() {
        assert!(fill_ahead_takes(true, false, false, false, false));
        for bits in 0..32u32 {
            let [once, uploaded, exact, on_demand, gpu] = [0, 1, 2, 3, 4].map(|i| bits >> i & 1 != 0);
            let fresh = once && !uploaded && !exact && !on_demand && !gpu;
            assert_eq!(fill_ahead_takes(once, uploaded, exact, on_demand, gpu), fresh, "{bits:05b}");
        }
    }
}

fn fill_worker() {
    use std::sync::atomic::Ordering::Relaxed;
    crate::cores::keep_off_the_frames_cores("texture fills ahead");
    loop {
        let staging = {
            let mut waiting = FILLS.0.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(staging) = waiting.pop_front() {
                    break staging;
                }
                waiting = FILLS.1.wait(waiting).unwrap_or_else(|e| e.into_inner());
            }
        };
        let read = staging.refresh_now();
        FILLED_AHEAD[if read > 0 { 1 } else { 2 }].fetch_add(1, Relaxed);
    }
}

pub(crate) fn fill_ahead_line(frames: f64) {
    let [sent, filled, found, full] = [0, 1, 2, 3].map(|i| FILLED_AHEAD[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    if sent + full <= 0.0 {
        return;
    }
    tracing::info!(
        "texture fills ahead per frame (LEILA_FILL_AHEAD=1): {sent:.1} staging buffers sent to the threads, {filled:.1} filled by \
         them, {found:.1} with nothing to read (filled by their submission already, or not there), {full:.1} left to their \
         submission (the threads had {FILLS_MOST} waiting)"
    );
}

pub(crate) fn digest(bytes: &[u8]) -> Digest {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("aes") {
        return unsafe { digest_aes(bytes) };
    }
    digest_folded(bytes)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "aes,sse2")]
unsafe fn digest_aes(bytes: &[u8]) -> Digest {
    use std::arch::x86_64::{__m128i, _mm_aesenc_si128, _mm_loadu_si128, _mm_set_epi64x, _mm_storeu_si128, _mm_xor_si128};
    let key = |i: u64| {
        let a = (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let b = (a ^ a >> 31).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let c = (b ^ b >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        _mm_set_epi64x((c ^ c >> 31) as i64, (b ^ b >> 29) as i64)
    };
    let mut lanes: [__m128i; 8] = std::array::from_fn(|i| key(i as u64));
    let mut take = |block: &[u8; 128]| {
        for (i, lane) in lanes.iter_mut().enumerate() {
            *lane = _mm_aesenc_si128(*lane, unsafe { _mm_loadu_si128(block.as_ptr().add(16 * i).cast()) });
        }
    };
    let mut blocks = bytes.chunks_exact(128);
    for block in &mut blocks {
        take(block.try_into().unwrap_or(&[0; 128]));
    }
    let rest = blocks.remainder();
    let mut last = [0u8; 128];
    last[..rest.len()].copy_from_slice(rest);
    take(&last);
    let mut all = _mm_set_epi64x(bytes.len() as i64, !(bytes.len() as i64));
    for (i, lane) in lanes.iter().enumerate() {
        let own = _mm_aesenc_si128(_mm_aesenc_si128(*lane, key(8 + i as u64)), key(16 + i as u64));
        all = _mm_xor_si128(all, own);
    }
    let all = _mm_aesenc_si128(_mm_aesenc_si128(all, key(24)), key(25));
    let mut out = [0u8; 16];
    unsafe { _mm_storeu_si128(out.as_mut_ptr().cast(), all) };
    Digest(u128::from_le_bytes(out))
}

fn digest_folded(bytes: &[u8]) -> Digest {
    const K: [u64; 8] = [
        0xa076_1d64_78bd_642f,
        0xe703_7ed1_a0b4_28db,
        0x8ebc_6af0_9c88_c6e3,
        0x5899_65cc_7537_4cc3,
        0x1d8e_4e27_c47d_124f,
        0xeb44_acca_b455_d165,
        0x9e37_79b9_7f4a_7c15,
        0xc2b2_ae3d_27d4_eb4f,
    ];
    let fold = |a: u64, b: u64| {
        let p = u128::from(a) * u128::from(b);
        p as u64 ^ (p >> 64) as u64
    };
    let word = |b: &[u8]| {
        let mut w = [0; 8];
        w[..b.len()].copy_from_slice(b);
        u64::from_le_bytes(w)
    };
    let mut lanes = [K[0], K[1], K[2], K[3]];
    let mut step = |block: &[u8; 64]| {
        for (i, lane) in lanes.iter_mut().enumerate() {
            let a = word(&block[16 * i..16 * i + 8]);
            let b = word(&block[16 * i + 8..16 * i + 16]);
            *lane = fold(a ^ K[4 + i], b ^ *lane).wrapping_add(a.rotate_left(23) ^ lane.rotate_left(41)) ^ b;
        }
    };
    let mut blocks = bytes.chunks_exact(64);
    for block in &mut blocks {
        step(block.try_into().unwrap_or(&[0; 64]));
    }
    let rest = blocks.remainder();
    let mut last = [0u8; 64];
    last[..rest.len()].copy_from_slice(rest);
    step(&last);
    let len = bytes.len() as u64;
    let low = fold(lanes[0] ^ K[1], lanes[1] ^ len) ^ fold(lanes[2] ^ K[3], lanes[3] ^ K[5]);
    let high = fold(lanes[0].rotate_left(32) ^ K[6], lanes[2] ^ len) ^ fold(lanes[1].rotate_left(32) ^ K[7], lanes[3] ^ K[2]);
    Digest(u128::from(low) << 64 | u128::from(high))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Digest(u128);

pub(crate) fn upload_listed(list: &HostList, resource: This, first: u32) -> bool {
    let first = if crate::resource::held_only() { first } else { 0 };
    list.used(upload_key(resource, first))
}

fn upload_key(resource: This, first: u32) -> usize {
    1 << 63 | (resource as usize) << 4 | first as usize & 15
}

thread_local! {
    pub(crate) static UPLOAD_STAGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn upload_from(list: &HostList, resource: This, first: u32) {
    let first = if crate::resource::held_only() { first } else { 0 };
    let host_written = HOST_WRITTEN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&(resource as usize)));
    if host_written {
        return;
    }
    if !list.first_use(upload_key(resource, first)) {
        return;
    }
    if !list.first_use(resource as usize) && staged_from(resource) <= first {
        return;
    }
    let Some(copy) = crate::resource::host_copy(resource) else {
        return;
    };
    let texture = &copy.texture;
    ahead::listed(&copy);
    let Some(staging) = staging(resource, &copy, first) else {
        return;
    };
    UPLOAD_STAGED.set(true);
    use std::sync::atomic::Ordering::Relaxed;
    let baking = BAKING.get();
    if baking {
        staging.exact.store(true, Relaxed);
    }
    let picking = PICKING.get();
    if picking.is_none() {
        staging.once.store(false, Relaxed);
    }
    staging.used.store(crate::host::moment(), Relaxed);
    if staging.on_demand && staging.judgement() != staging.judged() {
        staging.forget();
        staging.dirty.store(true, Relaxed);
    }
    if staging.on_demand {
        let since = staging.waiting.load(Relaxed);
        if since != 0 && crate::host::long_ago(since, 1000, 2) {
            if crate::resource::room_lately() {
                staging.waiting.store(0, Relaxed);
                staging.dirty.store(true, Relaxed);
                crate::tiles::STATS[10].fetch_add(1, Relaxed);
            } else {
                staging.waiting.store(crate::host::moment().max(1), Relaxed);
            }
        }
    }
    if staging.movie_plane() {
        let (at, len) = staging.memory();
        let footprint = staging.footprints[0].Footprint;
        let pitch = footprint.RowPitch as usize;
        let bytes = pitch * staging.rows[0] as usize;
        if plane_same() && staging.uploaded.load(Relaxed) && staging.plane_unchanged() {
            let n = PLANES[1].fetch_add(1, Relaxed) + 1;
            PLANES[2].fetch_add(bytes as u64, Relaxed);
            if n == 1 || n.is_multiple_of(20_000) {
                tracing::info!(
                    left_out = n,
                    mb = PLANES[2].load(Relaxed) >> 20,
                    uploaded = PLANES[0].load(Relaxed),
                    "linear planes the CPU writes: uploads left out as their memory had not changed (LEILA_PLANE_SAME=0: all made)"
                );
            }
            return;
        }
        PLANES[0].fetch_add(1, Relaxed);
        let plane = staging.clone();
        let Some(source) = list.plane_upload(bytes as u64, (at, len), move |dst| {
            fill_plane(&plane.layout, at, len, dst, bytes, pitch);
        }) else {
            once!("no upload buffer for a CPU-written movie plane");
            return;
        };
        record_upload(list, resource, texture, &staging, &source, 0);
        staging.uploaded.store(true, Relaxed);
        return;
    }
    if (prelude_uploads() || hoist::on()) && !baking {
        if no_wait() && fill_unlocked() {
            let there = match picking {
                Some(there) if there != u64::MAX => there,
                _ => mapped_bytes(staging.memory, staging.read),
            };
            staging.expected.store(there, Relaxed);
        }
        if picking.is_some() {
            fill_ahead(&staging);
        }
        let on_demand = if staging.on_demand { crate::resource::host_tiled(resource) } else { None };
        let hoisted = (hoist::on() && crate::descriptor::IN_TEXTURE_PASS.get())
            .then(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let upload = PreludeUpload { staging, copy, on_demand, resource: resource as usize, hoisted };
        if upload.hoisted.is_some() {
            hoist::push(upload.clone());
        }
        list.defer_prelude_upload(upload);
        return;
    }
    if !baking && staging.uploaded.load(Relaxed) && !staging.dirty.load(Relaxed) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexSkipped, 1);
        list.defer_texture(staging);
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::TexUploads, 1);
    if no_wait() && fill_unlocked() {
        let there = match picking {
            Some(there) if there != u64::MAX => there,
            _ => mapped_bytes(staging.memory, staging.read),
        };
        staging.expected.store(there, Relaxed);
    }
    if picking.is_some() && !baking {
        fill_ahead(&staging);
    }
    record_upload(list, resource, texture, &staging, staging.copy_source(), staging.copy_base());
    if staging.gpu.is_some() {
        list.detile_first(staging.clone());
    }
    {
        let staging = staging.clone();
        list.defer_host(move || {
            staging.uploaded.store(true, Relaxed);
            staging.dirty.store(false, Relaxed);
        });
    }
    if staging.first == staging.level0 && copy.grown.swap(false, Relaxed) {
        let start = staging.memory as u64;
        list.defer_host(move || crate::descriptor::host::levels_changed_after(start));
    }
    let noted = staging.clone();
    let on_demand = if staging.on_demand { crate::resource::host_tiled(resource) } else { None };
    let Some(on_demand) = on_demand else {
        list.defer_texture(staging);
        list.defer_host(move || noted.note_held());
        return;
    };
    list.defer_texture(staging.clone());
    list.defer_host(move || {
        let waiting = on_demand.uploaded(staging.detiled.load(Relaxed), staging.memory as u64);
        staging.waiting.store(if waiting { crate::host::moment().max(1) } else { 0 }, Relaxed);
        if waiting {
            crate::descriptor::host::levels_waiting(staging.memory as u64);
        }
    });
}

pub(crate) fn prelude_uploads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PRELUDE_UPLOADS").is_some_and(|v| v == "1"))
}

fn claim_upload(uploaded: &std::sync::atomic::AtomicBool, dirty: &std::sync::atomic::AtomicBool) -> Option<bool> {
    use std::sync::atomic::Ordering::AcqRel;
    let was_uploaded = uploaded.swap(true, AcqRel);
    let was_dirty = dirty.swap(false, AcqRel);
    (!was_uploaded || was_dirty).then_some(!was_uploaded)
}

#[derive(Clone)]
pub(crate) struct PreludeUpload {
    staging: Arc<Staging>,
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    on_demand: Option<crate::resource::OnDemand>,
    resource: usize,
    hoisted: Option<Arc<std::sync::atomic::AtomicBool>>,
}

fn is_host_written(resource: usize) -> bool {
    HOST_WRITTEN.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|set| set.contains(&resource))
}

fn prelude_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PRELUDE_RECHECK").is_none_or(|v| v != "0"))
}

impl PreludeUpload {
    pub(crate) fn staging(&self) -> Arc<Staging> {
        self.staging.clone()
    }

    pub(crate) fn note_hoisted(&self) {
        if let Some(hoisted) = &self.hoisted {
            hoisted.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(crate) fn was_hoisted(&self) -> bool {
        self.hoisted.as_ref().is_some_and(|h| h.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub(crate) fn finish_refresh(&self) -> Option<bool> {
        use std::sync::atomic::Ordering::Relaxed;
        if prelude_recheck() && is_host_written(self.resource) {
            static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SKIPPED.fetch_add(1, Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                let desc = unsafe { self.copy.texture.GetDesc() };
                tracing::warn!(
                    n,
                    resource = format_args!("{:#x}", self.resource),
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "prelude upload left out: the host wrote the texture after the list that samples it was recorded"
                );
            }
            return None;
        }
        let Some(first_upload) = claim_upload(&self.staging.uploaded, &self.staging.dirty) else {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexSkipped, 1);
            return None;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexUploads, 1);
        if self.staging.first == self.staging.level0 && self.copy.grown.swap(false, Relaxed) {
            crate::descriptor::host::levels_changed_after(self.staging.memory as u64);
        }
        match &self.on_demand {
            Some(on_demand) => {
                let waiting = on_demand.uploaded(self.staging.detiled.load(Relaxed), self.staging.memory as u64);
                self.staging.waiting.store(if waiting { crate::host::moment().max(1) } else { 0 }, Relaxed);
                if waiting {
                    crate::descriptor::host::levels_waiting(self.staging.memory as u64);
                }
            }
            None => self.staging.note_held(),
        }
        Some(first_upload)
    }

    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList) {
        let texture = &self.copy.texture;
        for (i, footprint) in self.staging.footprints.iter().enumerate() {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: self.staging.first - self.staging.level0 + i as u32,
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(self.staging.copy_source()) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: self.staging.copy_base() + footprint.Offset,
                        ..*footprint
                    },
                },
            };
            { let _m = crate::marks::copy(list, "ours: texture staging upload"); unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) }; }
        }
    }
}

fn record_upload(
    list: &HostList,
    resource: This,
    texture: &ID3D12Resource,
    staging: &Staging,
    source: &ID3D12Resource,
    base: u64,
) {
    use std::sync::atomic::Ordering::Relaxed;
    const COPY_DEST: u32 = 0x400;
    if !staging.uploaded.load(Relaxed) && crate::pool::is_pooled(texture) {
        let aliasing = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    pResourceAfter: unsafe { std::mem::transmute_copy(texture) },
                }),
            },
        };
        unsafe { crate::barstat::rb(&list.list, &[aliasing]) };
    }
    crate::list::ensure_state(list, resource, COPY_DEST);
    let guarded = guard_upload(list, resource);
    for (i, footprint) in staging.footprints.iter().enumerate() {
        #[cfg(feature = "diagnostics")]
        {
            let f = footprint.Footprint;
            let (gpu, d) = unsafe { (source.GetGPUVirtualAddress(), texture.GetDesc()) };
            let len = u64::from(f.RowPitch) * u64::from(staging.rows[i]) * u64::from(f.Depth);
            list.note_read(
                || {
                    format!(
                        "texture upload {resource:?} ({}x{}x{} f{} mips {}) sub {i} of {} from staging {gpu:#x}+{:#x}: offset {:#x} {}x{}x{} pitch {}",
                        d.Width,
                        d.Height,
                        d.DepthOrArraySize,
                        d.Format.0,
                        d.MipLevels,
                        staging.footprints.len(),
                        staging.size,
                        base + footprint.Offset,
                        f.Width,
                        f.Height,
                        f.Depth,
                        f.RowPitch
                    )
                },
                (gpu + base + footprint.Offset, len),
            );
        }
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: staging.first - staging.level0 + i as u32,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(source) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: base + footprint.Offset,
                    ..*footprint
                },
            },
        };
        { let _m = crate::marks::copy(&*list.list, "ours: texture upload"); unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) }; }
    }
    if guarded {
        unsafe { list.list.SetPredication(None, 0, D3D12_PREDICATION_OP_EQUAL_ZERO) };
    }
}

static WRITE_SUBMITTED: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);

pub(crate) static UPLOADS_OVER_WRITES: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

pub(crate) fn host_write_listed(list: &HostList, resource: This) {
    let r = resource as usize;
    list.defer_host(move || {
        WRITE_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(r);
    });
}

fn write_submitted(resource: usize) -> bool {
    upload_guard()
        && WRITE_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|set| set.contains(&resource))
}

fn over_write(resource: usize, skipped: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let n = UPLOADS_OVER_WRITES[0].fetch_add(1, Relaxed) + 1;
    if skipped {
        UPLOADS_OVER_WRITES[1].fetch_add(1, Relaxed);
    }
    if n <= 50 || n.is_multiple_of(500) {
        tracing::warn!(
            resource = format_args!("{resource:#x}"),
            found = n,
            skipped,
            frame = crate::frame::current(),
            "UPLOAD OVER HOST WRITE: a list holds an upload of a texture from title memory and is submitted after another list wrote it on the host GPU"
        );
    }
}

fn upload_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_UPLOAD_GUARD").is_none_or(|v| v != "0"))
}

struct Predicates {
    buffer: ID3D12Resource,
    at: usize,
}
unsafe impl Send for Predicates {}
unsafe impl Sync for Predicates {}
const PREDICATE_SLOTS: u64 = 1 << 18;

fn predicates() -> Option<&'static Predicates> {
    static P: std::sync::OnceLock<Option<Predicates>> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let (buffer, at) = host()?.upload_buffer(PREDICATE_SLOTS * 8)?;
        Some(Predicates { buffer, at: at as usize })
    })
    .as_ref()
}

fn guard_upload(list: &HostList, resource: This) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !upload_guard() {
        return false;
    }
    let Some(p) = predicates() else { return false };
    let r = resource as usize;
    let slot = NEXT.fetch_add(1, Relaxed) % PREDICATE_SLOTS;
    let value = p.at + slot as usize * 8;
    unsafe { (value as *mut u64).write_volatile(0) };
    unsafe { list.list.SetPredication(&p.buffer, slot * 8, D3D12_PREDICATION_OP_NOT_EQUAL_ZERO) };
    list.defer_host(move || {
        if write_submitted(r) {
            unsafe { (value as *mut u64).write_volatile(1) };
            over_write(r, true);
        }
    });
    true
}

fn fill_plane(
    layout: &leila_formats::texture::Layout,
    at: usize,
    len: usize,
    dst: usize,
    bytes: usize,
    pitch: usize,
) {
    let out = unsafe { std::slice::from_raw_parts_mut(dst as *mut u8, bytes) };
    let mip = &layout.mips[0];
    let straight = mip.offset == 0
        && mip.pitch as usize * layout.desc.element_bytes as usize == pitch
        && bytes <= len;
    if !crate::asked_for!("LEILA_PLANE_PIN") {
        let read = if straight {
            crate::host::read_into(at as *const _, out)
        } else {
            with_read(len, |read| {
                crate::host::read_into(at as *const _, read)
                    && layout.detile(read, 0, 0, out, pitch, bytes).is_ok()
            })
        };
        if read {
            return;
        }
    }
    let _pin = crate::watch::title_memory_reading();
    if straight && crate::host::read_into(at as *const _, out) {
        return;
    }
    with_read(len, |read| {
        crate::host::copy_mapped(read.as_mut_ptr(), at as *const u8, len, false);
        if let Err(error) = layout.detile(read, 0, 0, out, pitch, bytes) {
            out.fill(0);
            once!("could not copy the linear plane into the list's upload buffer: {error:?}");
        }
    });
}

struct Claimed {
    on_demand: crate::resource::OnDemand,
    fresh: u32,
    ran: std::sync::atomic::AtomicBool,
}

impl Drop for Claimed {
    fn drop(&mut self) {
        if self.fresh != 0
            && !*self.ran.get_mut()
            && let Some(tiled) = self.on_demand.tiled()
        {
            tiled.unclaim(self.fresh);
        }
    }
}

pub(crate) fn zeros(list: &HostList, host: &crate::host::Host, texture: &ID3D12Resource) {
    let d = unsafe { texture.GetDesc() };
    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize) };
    let count = u32::from(d.MipLevels) * layers;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
    let mut rows = vec![0u32; count as usize];
    let mut bytes = 0u64;
    unsafe {
        host.device.GetCopyableFootprints(
            &d,
            0,
            count,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut bytes),
        );
    }
    if bytes == 0 || bytes == u64::MAX {
        return;
    }
    let most = footprints
        .iter()
        .zip(&rows)
        .map(|(f, &rows)| u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth))
        .max()
        .unwrap_or(0);
    let buffer = match shared_zeros(host, most) {
        Some(buffer) => {
            for footprint in &mut footprints {
                footprint.Offset = 0;
            }
            buffer
        }
        None => {
            let Some((buffer, data)) = list.upload(host, bytes) else {
                return;
            };
            unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
            buffer
        }
    };
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        { let _m = crate::marks::copy(&*list.list, "ours: texture upload"); unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) }; }
    }
}

fn shared_zeros(host: &crate::host::Host, size: u64) -> Option<ID3D12Resource> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_SHARED_ZEROS").is_none_or(|v| v != "0")) || size > 256 << 20 {
        return None;
    }
    static ZEROS: Mutex<(Option<(ID3D12Resource, u64)>, Vec<ID3D12Resource>)> = Mutex::new((None, Vec::new()));
    let mut zeros = ZEROS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((buffer, len)) = &zeros.0
        && *len >= size
    {
        return Some(buffer.clone());
    }
    let len = size.next_power_of_two().max(4 << 20);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: len,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    let made = unsafe {
        host.device
            .CreateCommittedResource(
                &heap,
                crate::host::not_resident(),
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
            .and_then(|()| crate::host::resident(&host.device, buffer.as_ref().ok_or_else(windows::core::Error::empty)?))
    };
    let buffer = match made {
        Ok(()) => buffer?,
        Err(e) => {
            tracing::warn!(error = %e, len, "no buffer of zeros");
            return None;
        }
    };
    crate::host::name(&buffer, || format!("zeros {len:#x}"));
    if let Some((outgrown, _)) = zeros.0.take() {
        zeros.1.push(outgrown);
    }
    zeros.0 = Some((buffer.clone(), len));
    Some(buffer)
}

pub(crate) fn card_writes(list: &HostList, resource: This, texture: &ID3D12Resource, level: Option<u32>) {
    let Some(on_demand) = crate::resource::host_tiled(resource) else {
        return;
    };
    let Some(tiled) = on_demand.tiled() else {
        return;
    };
    let levels = match level {
        Some(level) => tiled.with_level(level),
        None => tiled.every_level(),
    };
    if levels == 0 {
        return;
    }
    let fresh = tiled.claim(levels);
    let mut unzeroed = if host().is_none() { fresh } else { 0 };
    if fresh != 0
        && let Some(host) = host()
    {
        const COPY_DEST: u32 = 0x400;
        crate::list::ensure_state(list, resource, COPY_DEST);
        let d = unsafe { texture.GetDesc() };
        for level in (0..u32::from(d.MipLevels).min(32)).filter(|&level| fresh & (1u32 << level) != 0) {
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut bytes = 0u64;
            unsafe {
                host.device
                    .GetCopyableFootprints(&d, level, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes));
            }
            let made = shared_zeros(host, bytes).or_else(|| {
                let (buffer, data) = list.upload(host, bytes)?;
                unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
                Some(buffer)
            });
            let Some(buffer) = made else {
                unzeroed |= tiled.with_level(level);
                continue;
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: level },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(&buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            { let _m = crate::marks::copy(&*list.list, "ours: texture upload"); unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) }; }
        }
    }
    unzeroed &= fresh;
    if unzeroed != 0 {
        tiled.unclaim(unzeroed);
    }
    let levels = levels & !unzeroed;
    if levels == 0 {
        return;
    }
    let memory = crate::resource::texture_memory(resource).map_or(0, |(memory, _)| memory as u64);
    let step = Claimed {
        on_demand,
        fresh: fresh & !unzeroed,
        ran: std::sync::atomic::AtomicBool::new(false),
    };
    list.defer_host(move || {
        step.ran.store(true, std::sync::atomic::Ordering::Relaxed);
        step.on_demand.card_wrote(levels, memory);
    });
}

fn movie_alpha_plane_format(format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> bool {
    format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_A8_UNORM
}

#[cfg(test)]
mod movie_plane_tests {
    use super::movie_alpha_plane_format;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_A8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8_UINT};

    #[test]
    fn only_binks_alpha_plane_extends_the_gate() {
        assert!(movie_alpha_plane_format(DXGI_FORMAT_A8_UNORM));
        assert!(!movie_alpha_plane_format(DXGI_FORMAT_R8_UNORM));
        assert!(!movie_alpha_plane_format(DXGI_FORMAT_R8_UINT));
    }
}

impl Staging {
    fn judgement(&self) -> [u64; 2] {
        let start = self.memory as u64;
        let first = crate::descriptor::host::first_viewed(start).map_or(0, u64::from);
        let limit = crate::descriptor::host::next_start(start, start.saturating_add(self.layout.size))
            .map_or(u64::MAX, |at| at - start);
        [first, limit]
    }

    fn judged(&self) -> [u64; 2] {
        use std::sync::atomic::Ordering::Relaxed;
        [self.judged[0].load(Relaxed), self.judged[1].load(Relaxed)]
    }

    fn held_levels(&self, [first, limit]: [u64; 2]) -> u32 {
        let mips = &self.layout.mips;
        if self.layout.slices != 1 || mips.is_empty() || mips.len() > 32 {
            return u32::MAX;
        }
        let tail = (self.layout.first_tail_mip as usize).min(mips.len());
        let there = |from: u64, to: u64| {
            to > from && to <= limit && committed(self.memory.wrapping_add(from as usize), (to - from) as usize)
        };
        let mut held = 0u32;
        for (level, m) in mips.iter().enumerate().take(tail) {
            let end = if level == 0 { self.layout.slice_size } else { mips[level - 1].offset };
            if level as u64 >= first && there(m.offset, end) {
                held |= 1 << level;
            }
        }
        if tail < mips.len() && there(0, self.layout.alignment.min(self.layout.slice_size)) {
            for level in tail..mips.len() {
                if level as u64 >= first {
                    held |= 1 << level;
                }
            }
        }
        held
    }

    fn forget(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Last::default();
    }

    pub(crate) fn memory(&self) -> (usize, usize) {
        (self.memory as usize, self.read)
    }

    fn part(&self, i: usize) -> (u32, u32) {
        let mips = self.mips - self.first;
        (self.first + i as u32 % mips, i as u32 / mips)
    }

    fn note_held(&self) {
        let hash = self.last.lock().unwrap_or_else(|e| e.into_inner()).hash;
        *self.holds.lock().unwrap_or_else(|e| e.into_inner()) = hash.map(|hash| (self.first, hash));
    }

    pub(crate) fn refresh(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let started = std::time::Instant::now();
        let _texture = crate::timeline::span("a texture's refresh");
        let read = self.refresh_now();
        let preparing = &crate::host::PREPARING;
        preparing[2].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
        preparing[3].fetch_add(read as u64, Relaxed);
    }

    fn movie_plane(&self) -> bool {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM;
        let desc = &self.layout.desc;
        let first = self.footprints.first();
        let plane = !self.on_demand
            && desc.dimension == leila_formats::texture::Dimension::Tex2d
            && desc.swizzle.0 == 0
            && desc.depth == 1
            && desc.mips == 1
            && desc.samples == 1
            && first.is_some_and(|f| f.Offset == 0 && f.Footprint.Format == DXGI_FORMAT_R8_UNORM);
        if plane {
            return true;
        }
        let near = desc.dimension == leila_formats::texture::Dimension::Tex2d
            && desc.swizzle.0 == 0
            && desc.element_bytes == 1
            && desc.block == 1
            && first.is_some();
        if near {
            let f = first.expect("a first footprint");
            if movie_alpha_plane_format(f.Footprint.Format) {
                crate::streamline::note_alpha_plane();
                once!(
                    format = f.Footprint.Format.0,
                    size = ?[desc.width, desc.height],
                    "a CPU-written alpha movie plane was recognised by the movie gate"
                );
            } else {
                once!(
                    on_demand = self.on_demand,
                    depth = desc.depth,
                    mips = desc.mips,
                    samples = desc.samples,
                    footprints = self.footprints.len(),
                    offset = f.Offset,
                    format = f.Footprint.Format.0,
                    size = ?[desc.width, desc.height],
                    "a CPU-written plane nearly matched the movie plane upload; frame generation is held off only by the Bink signal"
                );
            }
        }
        false
    }

    fn plane_unchanged(&self) -> bool {
        let frame = crate::frame::current();
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        last.plane_step(frame, || {
            let (at, len) = self.memory();
            with_title(at as *const u8, len, digest)
        })
    }

    fn refresh_now(&self) -> usize {
        let whole = std::time::Instant::now();
        let read = self.refresh_timed();
        REFRESH_WAITS[3].fetch_add(whole.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        read
    }

    fn refresh_timed(&self) -> usize {
        let size = self.read;
        let start = self.memory as usize;
        let mut last = waited(0, || self.last.lock().unwrap_or_else(|e| e.into_inner()));
        let last = &mut *last;
        let exact = self.exact.swap(false, std::sync::atomic::Ordering::Relaxed);
        let alone = self.once.load(std::sync::atomic::Ordering::Relaxed);
        if alone && !exact && last.hash.is_some() {
            return 0;
        }
        if !alone && let Some((now, changed)) = waited(1, || crate::watch::writes_since(start, start + size, false, last.asked)) {
            if !exact && last.asked != 0 && !changed {
                return 0;
            }
            last.asked = now;
            with_read(size, |read| {
                crate::host::copy_mapped(read.as_mut_ptr(), self.memory, size, false);
                self.detile(read);
            });
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexWatched, size as u64);
            return size;
        }
        static GUARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let mut blind = false;
        let mut seen = false;
        if !alone
            && *GUARD.get_or_init(|| std::env::var_os("LEILA_TEXTURE_GUARD").is_none_or(|v| v != "0"))
            && let Some((now, changed)) = waited(1, || crate::watch::writes_since(start, start + size, true, last.asked))
        {
            const HASH_EVERY: u64 = 64;
            let unwritten = last.asked != 0 && !changed;
            last.asked = now;
            let frame = crate::frame::current();
            let turn = frame
                .wrapping_add(turn_phase(start))
                .is_multiple_of(HASH_EVERY);
            let hot = hot_textures() && frame < last.hot_until;
            if !exact && unwritten && !turn && !hot {
                return 0;
            }
            blind = unwritten;
            seen = !unwritten && partial_written();
        }
        let found_blind = |last: &mut Last| {
            if blind && hot_textures() {
                last.hot_until = crate::frame::current() + HOT_FRAMES;
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::TexHot, 1);
            }
        };
        static LOCKLESS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
            std::env::var_os("LEILA_REFRESH_LOCKLESS").is_some_and(|v| v == "1")
        });
        if *LOCKLESS {
            let epoch = crate::watch::changes();
            if epoch.is_multiple_of(2) && with_read(size, |bytes| {
                if !crate::host::read_into(self.memory, bytes) || epoch != crate::watch::changes() {
                    return false;
                }
                let hash = digest(bytes);
                if last.hash != Some(hash) {
                    if self.on_demand {
                        return false;
                    }
                    last.hash = Some(hash);
                    found_blind(last);
                    self.detile(bytes);
                }
                true
            }) {
                return size;
            }
        }
        let _mapped = if no_wait() && !exact {
            let Some(mapped) = crate::watch::title_memory_reading_of_now(self.memory as usize, size) else {
                return self.refresh_unlocked(last, size);
            };
            mapped
        } else if exact && exact_unlocked() {
            match crate::watch::title_memory_reading_of_now(self.memory as usize, size) {
                Some(mapped) => mapped,
                None => match self.refresh_exact_unlocked(last, size) {
                    Some(read) => {
                        if read {
                            found_blind(last);
                        }
                        return size;
                    }
                    None => waited(2, || crate::watch::title_memory_reading_of(self.memory as usize, size)),
                },
            }
        } else {
            waited(2, || crate::watch::title_memory_reading_of(self.memory as usize, size))
        };
        if !committed(self.memory, size) {
            let frame = crate::frame::current();
            if !exact && !partial_due(last.partial, frame, seen) {
                if seen {
                    last.asked = 0;
                }
                return 0;
            }
            last.partial = Some(frame);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexHashed, size as u64);
            let changed = with_read(size, |read| {
                crate::host::copy_mapped(read.as_mut_ptr(), self.memory, size, false);
                let hash = digest(read);
                if last.hash == Some(hash) {
                    return false;
                }
                last.hash = Some(hash);
                if read.iter().all(|&b| b == 0) {
                    return false;
                }
                self.detile(read);
                true
            });
            #[cfg(feature = "diagnostics")]
            if changed {
                crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
            }
            if changed {
                found_blind(last);
            }
            return size;
        }
        if through_copy() || !crate::watch::soft_runs(start, size).is_empty() {
            return with_title(self.memory, size, |tiled| {
                let hash = digest(tiled);
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::TexHashed, size as u64);
                if last.hash == Some(hash) {
                    return size;
                }
                last.hash = Some(hash);
                found_blind(last);
                self.detile(tiled);
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
                size
            });
        }
        let tiled = unsafe { std::slice::from_raw_parts(self.memory, size) };
        let hash = digest(tiled);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexHashed, size as u64);
        if last.hash == Some(hash) {
            return size;
        }
        last.hash = Some(hash);
        found_blind(last);
        self.detile(tiled);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
        size
    }

    fn refresh_unlocked(&self, last: &mut Last, size: usize) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let read = with_read(size, |read| {
            if !crate::host::read_into(self.memory, read) {
                return false;
            }
            let hash = digest(read);
            if last.hash != Some(hash) {
                last.hash = Some(hash);
                self.detile(read);
            }
            true
        });
        if read {
            UNLOCKED[0].fetch_add(1, Relaxed);
            size
        } else if last.hash.is_none() && fill_unlocked() {
            self.fill(last, size)
        } else {
            UNLOCKED[1].fetch_add(1, Relaxed);
            last.asked = 0;
            0
        }
    }

    fn refresh_exact_unlocked(&self, last: &mut Last, size: usize) -> Option<bool> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut changed = false;
        let read = with_read(size, |read| {
            if !crate::host::read_into(self.memory, read) {
                return false;
            }
            let hash = digest(read);
            if last.hash != Some(hash) {
                last.hash = Some(hash);
                self.detile(read);
                changed = true;
            }
            true
        });
        EXACT_UNLOCKED[usize::from(!read)].fetch_add(1, Relaxed);
        read.then_some(changed)
    }

    fn fill(&self, last: &mut Last, size: usize) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let start = self.memory as u64;
        let mut there = 0;
        let got = with_read(size, |read| {
            let mut got = 0;
            for _ in 0..4 {
                got = crate::host::read_there(self.memory, read) as u64;
                there = mapped_bytes(self.memory, size);
                if got >= there.max(self.expected.load(Relaxed)) {
                    break;
                }
                crate::watch::change_over();
            }
            if got != 0 {
                last.hash = Some(digest(read));
                self.detile(read);
            }
            got
        });
        last.partial = Some(crate::frame::current());
        UNLOCKED[2].fetch_add(1, Relaxed);
        if got < there.max(self.expected.load(Relaxed)) {
            UNLOCKED[3].fetch_add(1, Relaxed);
            last.asked = 0;
            crate::descriptor::host::read_short(start);
        } else {
            crate::descriptor::host::read_all(start);
        }
        size
    }

    pub(super) fn is_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    fn copy_source(&self) -> &ID3D12Resource {
        self.gpu.as_ref().map_or(&self.buffer, |g| &g.linear)
    }

    fn copy_base(&self) -> u64 {
        if self.gpu.is_some() { 0 } else { self.base }
    }

    pub(crate) fn unrecord_detile(&self, submission: u64) {
        if let Some(gpu) = &self.gpu {
            use std::sync::atomic::Ordering::Relaxed;
            let _ = gpu.recorded.compare_exchange(submission, 0, Relaxed, Relaxed);
        }
    }

    pub(crate) fn record_detile(&self, list: &ID3D12GraphicsCommandList, submission: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let (Some(gpu), Some(detiler)) = (&self.gpu, crate::gpudetile::detiler()) else {
            return false;
        };
        if gpu.recorded.swap(submission, Relaxed) == submission {
            return false;
        }
        crate::gpudetile::record(list, detiler, &self.buffer, &gpu.linear, &gpu.jobs);
        crate::gpudetile::STATS[0].fetch_add(1, Relaxed);
        crate::gpudetile::STATS[1].fetch_add(gpu.jobs.len() as u64, Relaxed);
        true
    }

    fn detile(&self, tiled: &[u8]) {
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        let held = if self.on_demand {
            use std::sync::atomic::Ordering::Relaxed;
            let judged = self.judgement();
            self.judged[0].store(judged[0], Relaxed);
            self.judged[1].store(judged[1], Relaxed);
            let held = self.held_levels(judged);
            self.detiled.store(held, Relaxed);
            held
        } else {
            u32::MAX
        };
        #[cfg(feature = "diagnostics")]
        if tiled.iter().all(|&b| b == 0) {
            tracing::debug!(
                memory = ?self.memory,
                desc = ?self.layout.desc,
                "a sampled texture's memory is all zero (not streamed yet, or a failed BCPack read)"
            );
        }
        use std::sync::atomic::Ordering::Relaxed;
        let started = std::time::Instant::now();
        let size = (self.layout.size as usize).min(tiled.len());
        if let Some(mode) = BY_MODE.get(self.layout.desc.swizzle.0 as usize) {
            mode.fetch_add(size as u64, Relaxed);
        }
        if let Some(gpu) = &self.gpu {
            unsafe {
                std::ptr::copy_nonoverlapping(tiled.as_ptr(), self.data, size);
                crate::gpudetile::write_mask(&gpu.raw, self.data, held);
            }
            crate::gpudetile::STATS[2].fetch_add(size as u64, Relaxed);
            crate::gpudetile::STATS[3].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
            return;
        }
        DETILED[1].fetch_add(size as u64, Relaxed);
        DETILED[2].fetch_add(1, Relaxed);
        let _timed = DetileTimed(started);
        for (i, (footprint, &rows)) in self.footprints.iter().zip(&self.rows).enumerate() {
            let (mip, slice) = self.part(i);
            let f = footprint.Footprint;
            let pitch = f.RowPitch as usize;
            let len = (pitch * rows as usize * f.Depth as usize)
                .min(self.bytes.saturating_sub(footprint.Offset) as usize);
            let linear = unsafe {
                std::slice::from_raw_parts_mut(self.data.add(footprint.Offset as usize), len)
            };
            if mip < 32 && held & (1 << mip) == 0 {
                linear.fill(0);
                continue;
            }
            if let Err(e) =
                self.layout
                    .detile(tiled, mip, slice, linear, pitch, pitch * rows as usize)
            {
                tracing::warn!(?e, mip, slice, "texture not detiled");
                return;
            }
        }
    }
}

struct DetileTimed(std::time::Instant);

impl Drop for DetileTimed {
    fn drop(&mut self) {
        DETILED[0].fetch_add(self.0.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(crate) fn unstage(resource: This) {
    let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = map.as_mut() {
        map.remove(&(resource as usize));
    }
}

pub(crate) fn staged_memory(resource: This) -> Option<(u64, u64)> {
    let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let (at, len) = map.as_ref()?.get(&(resource as usize))?.memory();
    Some((at as u64, len as u64))
}

fn full_fingerprint() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_FULL_FINGERPRINT").is_some_and(|v| v == "1"))
}

pub(crate) fn fingerprint(at: u64, len: u64) -> u64 {
    const WINDOW: usize = 16 << 10;
    const PIECE: usize = 1 << 20;
    thread_local! {
        static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let len = len as usize;
    let full = full_fingerprint();
    let mut print = 0u128;
    READ.with(|read| {
        let mut read = read.borrow_mut();
        read.resize(if full { PIECE } else { 3 * WINDOW }, 0);
        let mut take = |from: usize, bytes: usize| {
            read[..bytes].fill(0);
            crate::host::copy_mapped(read.as_mut_ptr(), (at as usize + from) as *const u8, bytes, false);
            print = print.rotate_left(37) ^ digest(&read[..bytes]).0;
        };
        if full {
            for from in (0..len).step_by(PIECE) {
                take(from, PIECE.min(len - from));
            }
        } else if len <= 3 * WINDOW {
            take(0, len);
        } else {
            take(0, WINDOW);
            take((len / 2) & !0xfff, WINDOW);
            take(len - WINDOW, WINDOW);
        }
    });
    let first = (print as u64 ^ (print >> 64) as u64).to_le_bytes();
    u64::from_le_bytes(first) | 1
}

#[cfg(feature = "diagnostics")]
pub(crate) fn staged_state(resource: This) -> Option<(bool, bool)> {
    use std::sync::atomic::Ordering::Relaxed;
    let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let staging = map.as_ref()?.get(&(resource as usize))?;
    Some((staging.uploaded.load(Relaxed), staging.dirty.load(Relaxed)))
}

fn staged_from(resource: This) -> u32 {
    let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref()
        .and_then(|map| map.get(&(resource as usize)))
        .map_or(u32::MAX, |s| s.first)
}

pub(crate) fn unchanged(resource: This, first: u32) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_TEXTURE_SAME").is_none_or(|v| v != "0")) {
        return false;
    }
    let Some(copy) = crate::resource::made_copy(resource) else {
        return false;
    };
    let Some((from, held)) = *copy.holds.lock().unwrap_or_else(|e| e.into_inner()) else {
        return false;
    };
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else {
        return false;
    };
    let Some(layout) = crate::resource::texture_layout(&desc) else {
        return false;
    };
    let layout = &layout.planes[0].layout;
    if from > crate::resource::read_from(layout, first).max(copy.base) {
        return false;
    }
    let size = layout.bytes_from(from) as usize;
    with_read(size, |read| {
        if crate::host::read_there(memory, read) == 0 {
            return false;
        }
        digest(read) == held
    })
}

pub(crate) fn title_span(resource: This, first: u32) -> Option<(u64, u64)> {
    let (memory, desc) = crate::resource::texture_memory(resource)?;
    let layout = crate::resource::texture_layout(&desc)?;
    let layout = &layout.planes[0].layout;
    Some((memory as u64, layout.bytes_from(crate::resource::read_from(layout, first))))
}

pub(crate) fn is_staged(resource: This) -> bool {
    let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref().is_some_and(|map| map.contains_key(&(resource as usize)))
}

pub(crate) fn staged(resource: This, ask: bool) -> Option<(u64, bool)> {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let s = {
        let map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
        map.as_ref()?.get(&(resource as usize))?.clone()
    };
    let whole = !ask
        || if *ALL.get_or_init(|| std::env::var_os("LEILA_STAGED_ASK_ALL").is_some_and(|v| v == "1")) {
            committed(s.memory, s.read)
        } else {
            !crate::resource::at_title_address(resource) || all_there(s.memory, s.read)
        };
    Some((s.read as u64, whole))
}

fn all_there(at: *const u8, len: usize) -> bool {
    (by_views() && crate::inplace::shown_bytes(at as usize, len).is_some_and(|there| there >= len as u64))
        || committed(at, len)
}

fn by_views() -> bool {
    static BY_VIEWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BY_VIEWS.get_or_init(|| std::env::var_os("LEILA_MAPPED_BY_VIEWS").is_none_or(|v| v != "0"))
}

pub(crate) fn committed(at: *const u8, len: usize) -> bool {
    if crate::watch::soft().is_some() {
        let runs = crate::watch::soft_runs(at as usize, len);
        if runs.is_empty() {
            return committed_there(at, len);
        }
        let (mut from, end) = (at as usize, at as usize + len);
        for (run, bytes) in runs {
            if run > from && !committed_there(from as *const u8, run - from) {
                return false;
            }
            from = run + bytes;
        }
        return from >= end || committed_there(from as *const u8, end - from);
    }
    crate::watch::materialize(at as usize, len);
    committed_there(at, len)
}

fn committed_there(at: *const u8, len: usize) -> bool {
    if by_query() {
        return committed_by_query(at, len);
    }
    if len == 0 {
        return true;
    }
    let (there, of) = readable(at as usize, len, true);
    there == of
}

fn by_query() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_COMMITTED_QUERY").is_some_and(|v| v == "1"))
}

const KERNEL_PAGE: usize = 4096;

fn query_working_set(info: &mut [PSAPI_WORKING_SET_EX_INFORMATION]) -> bool {
    use crate::memcalls::ps::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), info.as_mut_ptr().cast(), size_of_val(info) as u32) != 0 }
}

fn working_set_page_readable(entry: &PSAPI_WORKING_SET_EX_INFORMATION, asked: bool) -> bool {
    let resident = asked && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
    resident || crate::host::read_into(entry.VirtualAddress.cast(), &mut [0])
}

fn readable(at: usize, len: usize, all: bool) -> (usize, usize) {
    let (first, last) = (at / KERNEL_PAGE, at.saturating_add(len - 1) / KERNEL_PAGE);
    let of = last - first + 1;
    let mut there = 0;
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    let mut page = first;
    while page <= last {
        let n = (last - page + 1).min(info.len());
        for (i, entry) in info[..n].iter_mut().enumerate() {
            entry.VirtualAddress = ((page + i) * KERNEL_PAGE) as *mut _;
        }
        let asked = query_working_set(&mut info[..n]);
        for entry in &info[..n] {
            if working_set_page_readable(entry, asked) {
                there += 1;
            } else if all {
                return (there, of);
            }
        }
        page += n;
    }
    (there, of)
}

fn mapped_blocks(start: usize, end: usize) -> u64 {
    const BLOCK: usize = 64 << 10;
    let (mut block, mut there) = (start & !(BLOCK - 1), 0);
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    while block < end {
        let count = (1 + (end - 1 - block) / BLOCK).min(info.len());
        let entries = &mut info[..count];
        for (i, entry) in entries.iter_mut().enumerate() {
            let lo = (block + i * BLOCK).max(start);
            entry.VirtualAddress = (lo & !(KERNEL_PAGE - 1)) as *mut _;
        }
        let asked = query_working_set(entries);
        for entry in entries {
            let lo = block.max(start);
            let hi = block.saturating_add(BLOCK).min(end);
            let mapped = if asked || count == 1 {
                working_set_page_readable(entry, asked)
            } else {
                readable(lo, 1, true).0 == 1
            };
            if mapped {
                there += (hi - lo) as u64;
            }
            block = block.saturating_add(BLOCK);
        }
    }
    there
}

fn committed_by_query(at: *const u8, len: usize) -> bool {
    use crate::memcalls::sys::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut p = at as usize;
    let end = p + len;
    while p < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe { VirtualQuery(p as *const _, &mut info, size_of_val(&info)) };
        if n == 0 || info.State != MEM_COMMIT {
            return false;
        }
        p = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

pub(crate) fn wholly_unmapped(at: usize, len: usize, _reading: &crate::watch::Reading) -> bool {
    use crate::memcalls::sys::{MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let Some(end) = at.checked_add(len) else { return false };
    if at == 0 || len == 0 || crate::inplace::shown_bytes(at, len).is_some() {
        return false;
    }
    let mut cursor = at;
    for _ in 0..64 {
        if cursor >= end {
            return true;
        }
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe { VirtualQuery(cursor as *const _, &mut info, size_of_val(&info)) };
        let base = info.BaseAddress as usize;
        let Some(next) = base.checked_add(info.RegionSize) else { return false };
        if n != size_of_val(&info) || base > cursor || next <= cursor || !matches!(info.State, MEM_FREE | MEM_RESERVE) {
            return false;
        }
        cursor = next;
    }
    cursor >= end
}

#[cfg(test)]
#[test]
fn a_committed_middle_page_is_not_wholly_unmapped() {
    use crate::memcalls::sys::{
        MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    const PAGE: usize = 4096;
    let base = unsafe { VirtualAlloc(std::ptr::null(), 3 * PAGE, MEM_RESERVE, PAGE_NOACCESS) };
    assert!(!base.is_null());
    let middle = (base as usize + PAGE) as *mut std::ffi::c_void;
    assert_eq!(unsafe { VirtualAlloc(middle, PAGE, MEM_COMMIT, PAGE_READWRITE) }, middle);
    {
        let reading = crate::watch::title_memory_reading();
        assert!(!wholly_unmapped(base as usize, 3 * PAGE, &reading));
    }
    assert_ne!(unsafe { VirtualFree(middle, PAGE, MEM_DECOMMIT) }, 0);
    {
        let reading = crate::watch::title_memory_reading();
        assert!(wholly_unmapped(base as usize, 3 * PAGE, &reading));
    }
    assert_ne!(unsafe { VirtualFree(base, 0, MEM_RELEASE) }, 0);
}

pub(crate) fn mapped_bytes(at: *const u8, len: usize) -> u64 {
    use crate::memcalls::sys::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    if len == 0 {
        return 0;
    }
    let start = at as usize;
    let end = start.saturating_add(len);
    if by_views()
        && let Some(there) = crate::inplace::shown_bytes(start, len)
    {
        return there;
    }
    if !committed(at, 1) && !committed((end - 1) as *const u8, 1) {
        return 0;
    }
    if !by_query() {
        static BY_PAGE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *BY_PAGE.get_or_init(|| std::env::var_os("LEILA_MAPPED_BY_PAGE").is_some_and(|v| v == "1")) {
            let (there, _) = readable(start, len, false);
            return (there as u64 * 4096).min(len as u64);
        }
        return mapped_blocks(start, end);
    }
    let (mut p, mut there) = (start, 0u64);
    while p < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe { VirtualQuery(p as *const _, &mut info, size_of_val(&info)) };
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
        if n == 0 || next <= p {
            break;
        }
        if info.State == MEM_COMMIT {
            there += (next - p) as u64;
        }
        p = next;
    }
    there
}

fn staging(resource: This, copy: &crate::resource::HostTexture, first: u32) -> Option<Arc<Staging>> {
    let texture = &copy.texture;
    let on_demand = crate::resource::host_tiled(resource).is_some();
    let mut map = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(HashMap::new);
    if let Some(s) = map.get(&(resource as usize))
        && s.first <= first.max(copy.base)
        && s.serial == copy.serial
    {
        return Some(s.clone());
    }
    let (memory, desc) = crate::resource::texture_memory(resource)?;
    let Some(layout) = crate::resource::texture_layout(&desc).map(|t| t.planes[0].layout.clone())
    else {
        once!(
            ?desc,
            "texture contents without a console layout not uploaded"
        );
        return None;
    };
    if layout.desc.swizzle.xor() {
        once!(?desc, "texture contents in an XOR mode not uploaded");
        return None;
    }
    let host = host()?;
    let d = unsafe { texture.GetDesc() };
    let level0 = copy.base;
    let mips = level0 + u32::from(d.MipLevels);
    let first = crate::resource::read_from(&layout, first).max(level0).min(mips - 1);
    let read = layout.bytes_from(first) as usize;
    let count = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        mips - first
    } else {
        (mips - first) * u32::from(d.DepthOrArraySize)
    };
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
    let mut rows = vec![0u32; count as usize];
    let mut total = 0;
    unsafe {
        host.device.GetCopyableFootprints(
            &d,
            first - level0,
            count,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut total),
        );
    }
    let gpu = if first == 0 && level0 == 0 && crate::gpudetile::on() && crate::gpudetile::detiler().is_some() {
        let raw = crate::gpudetile::raw_layout(&layout);
        let jobs = crate::gpudetile::jobs(&layout, &footprints, &rows, mips, &raw);
        let linear = jobs.as_ref().and_then(|_| linear_buffer(host, total));
        match (jobs, linear) {
            (Some(jobs), Some((linear, pooled))) => {
                crate::gpudetile::STATS[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Some(Gpu { linear, pooled, raw, jobs, recorded: std::sync::atomic::AtomicU64::new(0) })
            }
            _ => {
                crate::gpudetile::STATS[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                None
            }
        }
    } else {
        None
    };
    let upload_bytes = gpu.as_ref().map_or(total, |g| g.raw.bytes);
    let pooled_piece = if gpu.is_some() { None } else { crate::pool::staging(host, upload_bytes) };
    let (piece, buffer, base, data) = match pooled_piece {
        Some((piece, buffer, base, data)) => (Some(piece), buffer, base, data),
        None => {
            let speculative = PICKING.get().is_some() && !BAKING.get();
            if crate::residency::upload_refused()
                || (speculative && !crate::residency::allow_staging_growth(false))
            {
                crate::residency::note_staging_deferred();
                return None;
            }
            let (buffer, data) = host.upload_buffer(upload_bytes)?;
            crate::cardledger::shared_use(&buffer, crate::cardledger::Use::TexStaging);
            crate::host::name(&buffer, || {
                format!(
                    "staging of {resource:?} {}x{}x{} f{}",
                    d.Width, d.Height, d.DepthOrArraySize, d.Format.0
                )
            });
            (None, buffer, 0, data)
        }
    };
    if let Some(gpu) = &gpu {
        unsafe { crate::gpudetile::write_tables(&layout, &gpu.raw, data) };
    }
    tracing::debug!(?desc, total, "texture contents uploaded from title memory");
    STAGED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    STAGED[1].fetch_add(upload_bytes, std::sync::atomic::Ordering::Relaxed);
    let s = Arc::new(Staging {
        buffer,
        base,
        _piece: piece,
        #[cfg(feature = "diagnostics")]
        size: upload_bytes,
        data,
        footprints,
        rows,
        layout,
        mips,
        first,
        level0,
        read,
        serial: copy.serial,
        holds: copy.holds.clone(),
        once: std::sync::atomic::AtomicBool::new(once() && !on_demand && PICKING.get().is_some()),
        bytes: upload_bytes,
        memory,
        last: Mutex::default(),
        dirty: std::sync::atomic::AtomicBool::new(true),
        uploaded: std::sync::atomic::AtomicBool::new(false),
        used: std::sync::atomic::AtomicU64::new(crate::host::moment()),
        expected: std::sync::atomic::AtomicU64::new(0),
        on_demand,
        detiled: std::sync::atomic::AtomicU32::new(0),
        judged: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
        waiting: std::sync::atomic::AtomicU64::new(0),
        exact: std::sync::atomic::AtomicBool::new(BAKING.get()),
        gpu,
    });
    map.insert(resource as usize, s.clone());
    Some(s)
}

#[cfg(test)]
mod title_memory_tests {
    use super::with_title;

    #[test]
    fn mapped_blocks_matches_individual_reads_across_batches() {
        use super::{KERNEL_PAGE, mapped_blocks, readable};
        use crate::memcalls::sys::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE,
            VirtualAlloc, VirtualFree,
        };
        const BLOCK: usize = 64 << 10;
        const SIZE: usize = 258 * BLOCK;
        let base = unsafe { VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        assert!(base.is_multiple_of(BLOCK));
        let start = base + KERNEL_PAGE + 17;
        let end = base + SIZE - BLOCK + 23;
        let pages = [base + KERNEL_PAGE, base + 4 * BLOCK, base + 256 * BLOCK, base + 257 * BLOCK];
        for page in pages {
            assert_eq!(unsafe { VirtualAlloc(page as *const _, KERNEL_PAGE, MEM_COMMIT, PAGE_READWRITE) } as usize, page);
        }
        let reference = || {
            (base..end).step_by(BLOCK).map(|block| {
                let lo = block.max(start);
                if readable(lo, 1, true).0 == 1 {
                    (block + BLOCK).min(end) - lo
                } else {
                    0
                }
            }).sum::<usize>() as u64
        };
        let expected = (3 * BLOCK - KERNEL_PAGE - 17 + 23) as u64;
        assert_eq!(mapped_blocks(start, end), expected);
        assert_eq!(mapped_blocks(start, end), reference());
        unsafe {
            assert_ne!(VirtualFree(pages[2] as *mut _, KERNEL_PAGE, MEM_DECOMMIT), 0);
            assert_eq!(mapped_blocks(start, end), expected - BLOCK as u64);
            assert_eq!(mapped_blocks(start, end), reference());
            assert_ne!(VirtualFree(base as *mut _, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn all_there_asks_the_views_where_they_lie() {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const BLOCK: usize = 64 << 10;
        let at = unsafe {
            let at = VirtualAlloc(std::ptr::null(), 4 * BLOCK, MEM_RESERVE, PAGE_READWRITE);
            VirtualAlloc(at, 2 * BLOCK, MEM_COMMIT, PAGE_READWRITE);
            at as usize
        };
        let there = |len| super::all_there(at as *const u8, len);
        assert!(there(2 * BLOCK));
        assert!(!there(3 * BLOCK));
        for block in 0..2 {
            crate::title_memory_view(at + block * BLOCK, BLOCK, 9, 0);
        }
        assert!(there(2 * BLOCK));
        assert!(!there(3 * BLOCK));
        crate::inplace::views_gone(at, 4 * BLOCK);
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn sparse_read_keeps_committed_bytes_outside_registered_views() {
        use crate::memcalls::sys::*;
        const BLOCK: usize = 64 << 10;
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), 5 * BLOCK, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!at.is_null());
            for (block, value) in [(0, 0x11), (2, 0x22), (3, 0x33), (4, 0x44)] {
                let page = at.add(block * BLOCK);
                assert_eq!(VirtualAlloc(page.cast(), BLOCK, MEM_COMMIT, PAGE_READWRITE), page.cast());
                page.write_bytes(value, BLOCK);
            }
            crate::title_memory_view(at as usize + 2 * BLOCK, BLOCK, at as usize, 0);
            crate::title_memory_view(at as usize + 4 * BLOCK, BLOCK, at as usize, BLOCK as u64);
            let mut out = vec![0xee; 5 * BLOCK];
            let got = crate::host::read_there(at, &mut out);
            let all_there = super::all_there(at.add(2 * BLOCK), 3 * BLOCK);
            let with_hole = super::all_there(at, 5 * BLOCK);
            crate::inplace::views_gone(at as usize, 5 * BLOCK);
            assert_ne!(VirtualFree(at.cast(), 0, MEM_RELEASE), 0);

            assert_eq!(got, 4 * BLOCK);
            for (part, value) in out.chunks_exact(BLOCK).zip([0x11, 0, 0x22, 0x33, 0x44]) {
                assert!(part.iter().all(|&byte| byte == value));
            }
            assert!(all_there);
            assert!(!with_hole);
        }
    }

    #[test]
    fn an_uncommitted_tail_reads_as_zeros() {
        use crate::memcalls::sys::*;
        const HEAD: usize = 0xb_0000;
        const SIZE: usize = 0x20_0000;
        unsafe {
            let other = vec![0x77u8; SIZE];
            with_title(other.as_ptr(), SIZE, |bytes| assert!(bytes.iter().all(|&b| b == 0x77)));
            let base = VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!base.is_null());
            assert_eq!(VirtualAlloc(base.cast(), HEAD, MEM_COMMIT, PAGE_READWRITE), base.cast());
            base.write_bytes(0x5a, HEAD);
            with_title(base, SIZE, |bytes| {
                assert!(bytes[..HEAD].iter().all(|&b| b == 0x5a), "what is mapped");
                assert!(bytes[HEAD..].iter().all(|&b| b == 0), "what is not: zeros");
            });
            assert_ne!(VirtualFree(base.add(0x4_0000).cast(), 0x1_0000, MEM_DECOMMIT), 0);
            with_title(base, SIZE, |bytes| {
                assert!(bytes[..0x4_0000].iter().all(|&b| b == 0x5a));
                assert!(bytes[0x4_0000..0x5_0000].iter().all(|&b| b == 0));
                assert!(bytes[0x5_0000..HEAD].iter().all(|&b| b == 0x5a));
                assert!(bytes[HEAD..].iter().all(|&b| b == 0));
            });
            assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn mapped_bytes_counts_sparse_blocks_across_batches() {
        use crate::memcalls::sys::*;
        const BLOCK: usize = 64 << 10;
        const BLOCKS: usize = 270;
        unsafe {
            let base =
                VirtualAlloc(std::ptr::null(), BLOCKS * BLOCK, MEM_RESERVE, PAGE_NOACCESS)
                    .cast::<u8>();
            assert!(!base.is_null());
            assert_eq!(super::mapped_bytes(base, BLOCKS * BLOCK), 0);

            for idx in [0, 130, 265] {
                let ptr = base.add(idx * BLOCK);
                assert_eq!(
                    VirtualAlloc(ptr.cast(), BLOCK, MEM_COMMIT, PAGE_READWRITE),
                    ptr.cast()
                );
                if idx == 130 {
                    ptr.write(1);
                }
            }
            let skip = 123usize;
            let cut = 500usize;
            assert_eq!(
                super::mapped_bytes(base.add(skip), BLOCKS * BLOCK - skip - cut),
                (3 * BLOCK - skip) as u64
            );
            assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn the_small_texture_of_runs_72_and_73_detiles_the_same_both_ways() {
        use crate::memcalls::sys::*;
        for (height, within) in [(4u32, 0x300usize), (8, 0x700), (4, 0xf00), (8, 0xf00)] {
            let words: [u32; 14] = [3, 0, 0, 0, 16, 0, height, 65537, 10, 1, 0, 256, 3_145_728, 0];
            let desc: crate::resource::ResourceDesc = unsafe { std::mem::transmute(words) };
            let layout = crate::resource::texture_layout(&desc)
                .expect("a console layout")
                .planes[0]
                .layout
                .clone();
            let size = layout.size as usize;
            let (row, pitch) = (16 * 8, 256usize);
            assert!(size >= row * height as usize, "the layout holds every texel");
            unsafe {
                let pages = size.div_ceil(4096) + 1;
                let base = VirtualAlloc(std::ptr::null(), (pages + 1) * 4096, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
                assert!(!base.is_null());
                assert_eq!(VirtualAlloc(base.cast(), pages * 4096, MEM_COMMIT, PAGE_READWRITE), base.cast());
                for i in 0..pages * 4096 {
                    base.add(i).write((i * 7 + i / 251) as u8);
                }
                let memory = base.add(within);
                let in_place = std::slice::from_raw_parts(memory, size);
                with_title(memory, size, |copied| assert_eq!(copied, in_place));
                let staged = (height as usize - 1) * pitch + row;
                assert_eq!(staged, if height == 4 { 896 } else { 1920 });
                let detile = |tiled: &[u8]| {
                    let mut linear = vec![0xeeu8; pitch * height as usize];
                    layout
                        .detile(tiled, 0, 0, &mut linear, pitch, pitch * height as usize)
                        .expect("detiled");
                    linear
                };
                let direct = detile(in_place);
                let through = with_title(memory, size, |copied| detile(copied));
                assert_eq!(direct, through);
                for y in 0..height as usize {
                    assert!(direct[y * pitch..][..row].iter().any(|&b| b != 0xee), "row {y} written");
                    assert!(direct[y * pitch + row..(y + 1) * pitch].iter().all(|&b| b == 0xee), "nothing past row {y}");
                }
                let mut exact = vec![0u8; staged];
                layout
                    .detile(in_place, 0, 0, &mut exact, pitch, pitch * height as usize)
                    .expect("the staging buffer's bytes are enough");
                assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
            }
        }
    }
}

#[cfg(test)]
mod prelude_upload_tests {
    use super::claim_upload;
    use std::sync::atomic::{AtomicBool, Ordering::Release};

    #[test]
    fn first_upload_clean_skip_and_immediate_same_frame_reupload() {
        let uploaded = AtomicBool::new(false);
        let dirty = AtomicBool::new(true);
        assert_eq!(claim_upload(&uploaded, &dirty), Some(true));
        assert_eq!(claim_upload(&uploaded, &dirty), None);
        assert_eq!(claim_upload(&uploaded, &dirty), None);
        dirty.store(true, Release);
        assert_eq!(claim_upload(&uploaded, &dirty), Some(false));
        dirty.store(true, Release);
        assert_eq!(claim_upload(&uploaded, &dirty), Some(false));
    }

    #[test]
    fn three_buffer_ring_never_displays_stale_frame() {
        let ring: [(AtomicBool, AtomicBool); 3] = std::array::from_fn(|_| (AtomicBool::new(false), AtomicBool::new(true)));
        let mut shown = [0u32; 3];
        let schedule = [
            (0, 1, true),
            (1, 2, true),
            (2, 3, true),
            (0, 4, true),
            (1, 5, true),
            (1, 5, false),
            (2, 6, true),
            (0, 7, true),
            (1, 8, true),
            (2, 9, true),
            (0, 10, true),
            (1, 11, true),
        ];
        for (slot, picture, changed) in schedule {
            let (uploaded, dirty) = &ring[slot];
            if changed {
                dirty.store(true, Release);
            }
            if claim_upload(uploaded, dirty).is_some() {
                shown[slot] = picture;
            }
            assert_eq!(shown[slot], picture, "slot {slot} shows picture {} instead of {picture}", shown[slot]);
        }
    }
}

#[cfg(test)]
mod allocation_costs {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    fn texture(size: u32) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size),
            Height: size,
            DepthOrArraySize: 1,
            MipLevels: 0,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    fn buffer(size: u64) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        }
    }

    fn committed(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, flags: D3D12_HEAP_FLAGS, desc: &D3D12_RESOURCE_DESC) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let state = if kind == D3D12_HEAP_TYPE_UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COMMON };
        let mut out = None;
        unsafe { device.CreateCommittedResource(&heap, flags, desc, state, None, &mut out) }.expect("committed");
        out.unwrap()
    }

    fn timed(what: &str, n: usize, threads: usize, make: &(dyn Fn(usize) -> ID3D12Resource + Sync)) {
        let began = std::time::Instant::now();
        let all: Vec<_> = std::thread::scope(|s| {
            (0..threads)
                .map(|t| s.spawn(move || (t..n).step_by(threads).map(make).collect::<Vec<_>>()))
                .collect::<Vec<_>>()
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        });
        let took = began.elapsed().as_secs_f64() * 1e3;
        println!("{what}, {threads} thread(s): {n} in {took:.1} ms, {:.0} us each", took * 1e3 / n as f64);
        drop(all);
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn look_costs() {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const BLOCK: usize = 64 << 10;
        for (name, blocks, there) in [("350 KB, all there", 6, 6), ("22 MB, all there", 350, 350), ("22 MB, 1 MB there", 350, 16)] {
            let make = || {
                unsafe {
                    let at = VirtualAlloc(std::ptr::null(), blocks * BLOCK, MEM_RESERVE, PAGE_READWRITE);
                    VirtualAlloc(at, there * BLOCK, MEM_COMMIT, PAGE_READWRITE);
                    std::ptr::write_bytes(at.cast::<u8>(), 1, there * BLOCK);
                    at as usize
                }
            };
            let (asked, noted) = (make(), make());
            for block in 0..there {
                crate::title_memory_view(noted + block * BLOCK, BLOCK, 9, 0);
            }
            for (how, at) in [("asking the host", asked), ("by the views", noted)] {
                const N: u32 = 200;
                let began = std::time::Instant::now();
                for _ in 0..N {
                    assert_eq!(super::mapped_bytes(at as *const u8, blocks * BLOCK), (there * BLOCK) as u64);
                }
                println!("{name}, {how}: {:.1} us a look", began.elapsed().as_secs_f64() * 1e6 / f64::from(N));
            }
            crate::inplace::views_gone(noted, blocks * BLOCK);
        }
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn pass_costs() {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        use crate::memcalls::ps::K32EmptyWorkingSet;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        for mb in [1usize, 4, 16] {
            let len = mb << 20;
            let at = unsafe {
                let at = VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
                std::ptr::write_bytes(at.cast::<u8>(), 1, len);
                at as usize
            };
            const N: u32 = 200;
            let began = std::time::Instant::now();
            for _ in 0..N {
                assert!(super::committed(at as *const u8, len));
            }
            println!("{mb} MB, all in the working set: whether it is all there, {:.1} us", began.elapsed().as_secs_f64() * 1e6 / f64::from(N));
            let mut worst = 0f64;
            for _ in 0..5 {
                unsafe { K32EmptyWorkingSet(GetCurrentProcess()) };
                let began = std::time::Instant::now();
                assert!(super::committed(at as *const u8, len));
                worst = worst.max(began.elapsed().as_secs_f64() * 1e6);
            }
            println!("{mb} MB, just trimmed from the working set: {worst:.1} us");
            let began = std::time::Instant::now();
            for _ in 0..N {
                std::hint::black_box(super::fingerprint(at as u64, len as u64));
            }
            println!("{mb} MB: a fingerprint, {:.1} us", began.elapsed().as_secs_f64() * 1e6 / f64::from(N));
        }
    }

    #[test]
    fn a_digest_tells_bytes_apart() {
        tells_apart(super::digest);
        tells_apart(super::digest_folded);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn no_two_flipped_bits_meet_in_the_aes_digest() {
        if !std::arch::is_x86_feature_detected!("aes") {
            return;
        }
        let aes = |b: &[u8]| unsafe { super::digest_aes(b) };
        let mut state = 0x1234_5678_9abc_def1u64;
        let noise: Vec<u8> = (0..4096)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        for base in [vec![0u8; 520], noise[..520].to_vec(), vec![0u8; 4096], noise.clone()] {
            let bits: Vec<usize> = (0..base.len() * 8).step_by(if base.len() > 520 { 61 } else { 7 }).collect();
            let mut seen = vec![aes(&base).0];
            for (k, &a) in bits.iter().enumerate() {
                let mut once = base.clone();
                once[a / 8] ^= 1 << (a % 8);
                seen.push(aes(&once).0);
                for &c in &bits[k + 1..] {
                    let mut twice = once.clone();
                    twice[c / 8] ^= 1 << (c % 8);
                    seen.push(aes(&twice).0);
                }
            }
            let n = seen.len();
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(seen.len(), n, "{} bytes", base.len());
        }
    }

    fn tells_apart(digest: impl Fn(&[u8]) -> super::Digest) {
        let zeros = [0u8; 400];
        let mut seen: Vec<super::Digest> = (0..400).map(|n| digest(&zeros[..n])).collect();
        for at in 0..400 {
            for value in [1u8, 0x80, 0xff] {
                let mut bytes = zeros;
                bytes[at] = value;
                seen.push(digest(&bytes));
            }
        }
        let text: Vec<u8> = (0..400u32).map(|i| ((i * 37) >> 2) as u8).collect();
        for at in 0..399 {
            let mut bytes = text.clone();
            bytes.swap(at, at + 1);
            if bytes != text {
                seen.push(digest(&bytes));
            }
        }
        seen.push(digest(&text));
        let n = seen.len();
        seen.sort_unstable_by_key(|d| d.0);
        seen.dedup();
        assert_eq!(seen.len(), n);
        assert_eq!(digest(&text), digest(&text.clone()));
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn cold_texture_costs() {
        let Some(host) = crate::host::host() else { return };
        let desc = [3u32, 0, 0, 0, 1024, 0, 1024, 0xb_0001, 98, 1, 0, 0x105, 0, 0];
        let desc = unsafe { desc.as_ptr().cast::<crate::resource::ResourceDesc>().read_unaligned() };
        let layout = crate::resource::texture_layout(&desc).unwrap().planes[0].layout.clone();
        let size = layout.size as usize;
        let title: Vec<u8> = (0..size).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let (_buffer, up) = host.upload_buffer(2 * layout.size).unwrap();
        let up = unsafe { std::slice::from_raw_parts_mut(up, 2 * size) };
        let mut read = vec![0u8; size];
        const N: u32 = 200;
        let per_mb = |t: std::time::Duration| t.as_secs_f64() * 1e3 / (f64::from(N) * size as f64 / 1e6);
        let timed = |what: &str, f: &mut dyn FnMut()| {
            f();
            let started = std::time::Instant::now();
            (0..N).for_each(|_| f());
            println!("{what}: {:.3} ms/MB", per_mb(started.elapsed()));
        };
        timed("read through the kernel or a safe copy", &mut || {
            std::hint::black_box(crate::host::read_into(title.as_ptr(), &mut read));
        });
        timed("blake3", &mut || {
            std::hint::black_box(blake3::hash(&title));
        });
        timed("digest", &mut || {
            std::hint::black_box(super::digest(&title));
        });
        timed("detiled into upload memory", &mut || {
            let mut at = 0;
            for (mip, m) in layout.mips.iter().enumerate() {
                let pitch = (m.width as usize * 16).next_multiple_of(256);
                let len = pitch * m.height as usize;
                layout.detile(&title, mip as u32, 0, &mut up[at..at + len], pitch, len).unwrap();
                at += len.next_multiple_of(512);
            }
        });
        timed("copied into upload memory", &mut || up[..size].copy_from_slice(&title));
        if let Some(file) = std::env::var_os("LEILA_BENCH_FILE") {
            use std::os::windows::fs::{FileExt, OpenOptionsExt};
            const NO_BUFFERING: u32 = 0x2000_0000;
            let file = std::fs::OpenOptions::new().read(true).custom_flags(NO_BUFFERING).open(file).unwrap();
            let len = file.metadata().unwrap().len();
            let mut block = vec![0u8; size + 4096];
            let skew = block.as_ptr().align_offset(4096);
            let n = size / 4096 * 4096;
            let mut at = 0u64;
            timed("read from the disk, one request at a time", &mut || {
                at = (at + 7919 * 4096 * 64) % (len - n as u64) / 4096 * 4096;
                file.seek_read(&mut block[skew..skew + n], at).unwrap();
            });
        }
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn allocation_costs() {
        let Some(host) = crate::host::host() else { return };
        let device = &host.device;
        let not_zeroed = D3D12_HEAP_FLAG_CREATE_NOT_ZEROED;
        const N: usize = 1000;
        for size in [128u32, 512, 1024] {
            let (t, b) = (texture(size), buffer(u64::from(size * size) * 4 / 3 + 65536));
            println!("-- BC7 {size}x{size}");
            for threads in [1, 4, 8] {
                timed("texture committed", N, threads, &|_| committed(device, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_FLAG_NONE, &t));
                timed("texture committed not zeroed", N, threads, &|_| committed(device, D3D12_HEAP_TYPE_DEFAULT, not_zeroed, &t));
                let mapped = |flags| {
                    let b = &b;
                    move |_| {
                        let r = committed(device, D3D12_HEAP_TYPE_UPLOAD, flags, b);
                        let mut data = std::ptr::null_mut();
                        unsafe { r.Map(0, None, Some(&mut data)) }.unwrap();
                        unsafe { data.cast::<u8>().write_volatile(1) };
                        r
                    }
                };
                timed("staging committed and mapped", N, threads, &mapped(D3D12_HEAP_FLAG_NONE));
                timed("staging committed and mapped, not zeroed", N, threads, &mapped(not_zeroed));
            }
            let info = unsafe { device.GetResourceAllocationInfo(0, &[t]) };
            let per_heap = ((64u64 << 20) / info.SizeInBytes).max(1) as usize;
            let heaps: Vec<ID3D12Heap> = (0..N.div_ceil(per_heap))
                .map(|_| {
                    let desc = D3D12_HEAP_DESC {
                        SizeInBytes: per_heap as u64 * info.SizeInBytes,
                        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | not_zeroed,
                        ..Default::default()
                    };
                    let mut heap = None;
                    unsafe { device.CreateHeap(&desc, &mut heap) }.expect("heap");
                    heap.unwrap()
                })
                .collect();
            let place = |i: usize| {
                let mut out: Option<ID3D12Resource> = None;
                let at = (i % per_heap) as u64 * info.SizeInBytes;
                unsafe { device.CreatePlacedResource(&heaps[i / per_heap], at, &t, D3D12_RESOURCE_STATE_COMMON, None, &mut out) }.expect("placed");
                out.unwrap()
            };
            timed("texture placed in 64 MB heaps", N, 1, &place);
            timed("texture placed in 64 MB heaps", N, 8, &place);
        }
    }

    #[test]
    fn plane_step_skips_static_and_trusts_active_video() {
        let mut last = super::Last::default();
        let d = |seed: u8| super::digest(&[seed; 16]);
        let samples = std::cell::Cell::new(0usize);
        let mut step = |frame: u64, val: u8| {
            last.plane_step(frame, || {
                samples.set(samples.get() + 1);
                d(val)
            })
        };

        assert!(!step(1, 10));
        assert_eq!(samples.get(), 1);
        assert!(!step(1, 10));
        assert_eq!(samples.get(), 1);
        assert!(step(2, 10));
        assert!(step(2, 10));
        assert_eq!(samples.get(), 3);
        assert!(!step(2, 99));
        assert_eq!(samples.get(), 4);
        assert!(!step(2, 99));
        assert_eq!(samples.get(), 4);

        assert!(!step(3, 11));
        assert!(!step(4, 12));
        assert!(!step(5, 13));
        assert_eq!(samples.get(), 7);

        assert!(!step(6, 13));
        assert!(!step(34, 13));
        assert_eq!(samples.get(), 7);

        assert!(step(35, 13));
        assert_eq!(samples.get(), 8);
    }
}

#[cfg(test)]
mod partial_tests {
    use super::partial_due;

    #[test]
    fn a_partly_mapped_texture_is_read_again_after_a_write() {
        assert!(partial_due(None, 100, false));
        assert!(partial_due(None, 100, true));
        assert!(!partial_due(Some(100), 100, true));
        assert!(partial_due(Some(100), 101, true));
        assert!(!partial_due(Some(100), 101, false));
        assert!(!partial_due(Some(100), 129, false));
        assert!(partial_due(Some(100), 130, false));
    }
}

#[cfg(test)]
mod alias_copy_tests {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    const WIDTH: u64 = 37;
    const HEIGHT: u32 = 19;
    const LEVELS: u16 = 3;
    const LAYERS: u16 = 2;
    const PARTS: usize = (LEVELS * LAYERS) as usize;

    fn texture(
        device: &ID3D12Device,
        format: DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
    ) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: WIDTH,
            Height: HEIGHT,
            DepthOrArraySize: LAYERS,
            MipLevels: LEVELS,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: flags,
            ..Default::default()
        };
        let mut texture = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut texture,
                )
                .unwrap();
        }
        texture.unwrap()
    }

    fn buffer(
        device: &ID3D12Device,
        heap: D3D12_HEAP_TYPE,
        bytes: u64,
        state: D3D12_RESOURCE_STATES,
        flags: D3D12_RESOURCE_FLAGS,
    ) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let mut buffer = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: heap,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut buffer,
                )
                .unwrap();
        }
        buffer.unwrap()
    }

    fn subresource(texture: &ID3D12Resource, index: usize) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: index as u32,
            },
        }
    }

    fn placed(
        buffer: &ID3D12Resource,
        row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    ) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: *row,
            },
        }
    }

    fn word(part: usize, texel: usize) -> u32 {
        const EDGES: [u32; 8] = [
            0,
            u32::MAX,
            0xf800_0000,
            0x07ff_ffff,
            0x8000_0000,
            0x0000_01ff,
            0x0003_fe00,
            0x07fc_0000,
        ];
        if part == 0 && texel < EDGES.len() {
            return EDGES[texel];
        }
        let mut x = (part as u64) << 32 | texel as u64;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (x ^ (x >> 31)) as u32
    }

    fn copied(
        written: (DXGI_FORMAT, D3D12_RESOURCE_FLAGS),
        read: (DXGI_FORMAT, D3D12_RESOURCE_FLAGS),
        direct: bool,
    ) -> Vec<Vec<u32>> {
        let host = crate::host::host().unwrap();
        let device = &host.device;
        let from = texture(device, written.0, written.1);
        let to = texture(device, read.0, read.1);
        let mut rows = [[D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); PARTS]; 2];
        let mut bytes = [0u64; 2];
        unsafe {
            for (i, texture) in [&from, &to].into_iter().enumerate() {
                device.GetCopyableFootprints(
                    &texture.GetDesc(),
                    0,
                    PARTS as u32,
                    0,
                    Some(rows[i].as_mut_ptr()),
                    None,
                    None,
                    Some(&mut bytes[i]),
                );
            }
        }
        assert_eq!(bytes[0], bytes[1]);
        for (a, b) in rows[0].iter().zip(&rows[1]) {
            assert_eq!(a.Offset, b.Offset);
            let (a, b) = (a.Footprint, b.Footprint);
            assert_eq!((a.Width, a.Height, a.RowPitch), (b.Width, b.Height, b.RowPitch));
        }
        let rows = rows[0];
        let bytes = bytes[0];
        let upload = buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, bytes, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
        let between = buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        unsafe {
            let mut data = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut data)).unwrap();
            for (part, row) in rows.iter().enumerate() {
                let f = row.Footprint;
                for y in 0..f.Height as usize {
                    let line = data.cast::<u8>().add(row.Offset as usize + y * f.RowPitch as usize).cast::<u32>();
                    for x in 0..f.Width as usize {
                        line.add(x).write_unaligned(word(part, y * f.Width as usize + x));
                    }
                }
            }
            upload.Unmap(0, None);
        }
        let list = host.new_list().unwrap();
        let cmds = &list.list;
        let (copy_dest, copy_source, common) = (
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        );
        unsafe {
            for (part, row) in rows.iter().enumerate() {
                cmds.CopyTextureRegion(&subresource(&from, part), 0, 0, 0, &placed(&upload, row), None);
            }
            cmds.ResourceBarrier(&[crate::host::transition(&from, copy_dest, copy_source)]);
            if direct {
                for part in 0..PARTS {
                    cmds.CopyTextureRegion(&subresource(&to, part), 0, 0, 0, &subresource(&from, part), None);
                }
            } else {
                cmds.ResourceBarrier(&[crate::host::transition(&between, common, copy_dest)]);
                for (part, row) in rows.iter().enumerate() {
                    cmds.CopyTextureRegion(&placed(&between, row), 0, 0, 0, &subresource(&from, part), None);
                }
                cmds.ResourceBarrier(&[crate::host::transition(&between, copy_dest, copy_source)]);
                for (part, row) in rows.iter().enumerate() {
                    cmds.CopyTextureRegion(&subresource(&to, part), 0, 0, 0, &placed(&between, row), None);
                }
            }
            cmds.ResourceBarrier(&[crate::host::transition(&to, copy_dest, copy_source)]);
            for (part, row) in rows.iter().enumerate() {
                cmds.CopyTextureRegion(&placed(&back, row), 0, 0, 0, &subresource(&to, part), None);
            }
        }
        list.close();
        host.execute(&[&list]);
        unsafe { device.GetDeviceRemovedReason().unwrap() };
        let mut parts = Vec::new();
        unsafe {
            let mut data = std::ptr::null_mut();
            back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: bytes as usize }), Some(&mut data)).unwrap();
            for row in &rows {
                let f = row.Footprint;
                let mut words = Vec::new();
                for y in 0..f.Height as usize {
                    let line = data.cast::<u8>().add(row.Offset as usize + y * f.RowPitch as usize).cast::<u32>();
                    words.extend((0..f.Width as usize).map(|x| line.add(x).read_unaligned()));
                }
                parts.push(words);
            }
            back.Unmap(0, None);
        }
        parts
    }

    #[test]
    fn a_direct_alias_copy_keeps_every_bit() {
        if crate::host::host().is_none() {
            eprintln!("skipping alias copy readback: no D3D12 device");
            return;
        }
        let none = D3D12_RESOURCE_FLAG_NONE;
        let shared = DXGI_FORMAT_R9G9B9E5_SHAREDEXP;
        let cases = [
            ((DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), (shared, none)),
            ((DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET), (shared, none)),
            ((DXGI_FORMAT_R32_SINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), (shared, none)),
            ((shared, none), (DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)),
            ((shared, none), (DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)),
            ((shared, none), (DXGI_FORMAT_R32_SINT, none)),
        ];
        for (written, read) in cases {
            let direct = copied(written, read, true);
            let through = copied(written, read, false);
            let mut texels = 0;
            for (part, (direct, through)) in direct.iter().zip(&through).enumerate() {
                for (texel, (&d, &t)) in direct.iter().zip(through).enumerate() {
                    let want = word(part, texel);
                    assert_eq!(t, want, "through a buffer, {written:?} to {read:?}, part {part} texel {texel}");
                    assert_eq!(d, want, "straight across, {written:?} to {read:?}, part {part} texel {texel}");
                }
                texels += direct.len();
            }
            assert_eq!(texels, (37 * 19 + 18 * 9 + 9 * 4) * LAYERS as usize);
        }
    }
}

#[cfg(test)]
mod spare_linear_tests {
    use super::*;

    #[test]
    fn the_spare_detile_pool_trims_whole() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some((buffer, pooled)) = linear_buffer(host, 1 << 20) else {
            return;
        };
        assert!(pooled != 0, "a 1 MiB detile target is pooled");
        {
            let mut all = SPARE_LINEAR.lock().unwrap_or_else(|e| e.into_inner());
            all.1 += pooled;
            all.0.entry(pooled).or_default().push(SpareLinear(buffer));
        }
        trim_spare_linear();
        let all = SPARE_LINEAR.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(all.1, 0, "bytes stayed after the trim");
        assert!(all.0.values().all(Vec::is_empty), "buffers stayed after the trim");
    }
}

#[cfg(test)]
mod host_written_lifecycle_tests {
    use super::*;

    fn desc_words(width: u32, height: u32, mips: u32, format: u32) -> [u32; 14] {
        let mut w = [0u32; 14];
        w[4] = width;
        w[6] = height;
        w[7] = (mips << 16) | 1;
        w[8] = format;
        w
    }

    #[test]
    fn placed_view_does_not_overwrite_host_written_at_and_clears_on_remap() {
        const ADDR: u64 = 0x7100_0000_0000;
        const OTHER_ADDR: u64 = 0x7100_1000_0000;
        const BYTES: u64 = 1_441_792;
        const SOURCE: usize = 0x7100_0000_0010;
        const VIEW_A: usize = 0x7100_0000_0020;
        const VIEW_B: usize = 0x7100_0000_0030;
        const OTHER_VIEW: usize = 0x7100_0000_0040;

        let src_desc = desc_words(1024, 1024, 11, 77);
        let view_a_desc = desc_words(1024, 1024, 9, 98);

        assert!(mark_host_written(SOURCE));
        record_host_written(SOURCE, ADDR, BYTES, &src_desc);

        SEEDS
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(VIEW_A, SOURCE);
        assert!(mark_host_written(VIEW_A));
        record_host_written_view(VIEW_A, ADDR, BYTES);
        WRITE_SUBMITTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(VIEW_A);

        assert!(mark_host_written(VIEW_B));
        record_host_written_view(VIEW_B, ADDR, BYTES);

        assert!(mark_host_written(OTHER_VIEW));
        record_host_written_view(OTHER_VIEW, OTHER_ADDR, 65_536);

        assert_eq!(host_written_like(ADDR, &src_desc), Some(SOURCE as This));
        assert_eq!(host_written_block_like(ADDR, &view_a_desc), Some(SOURCE as This));

        forget(SOURCE);
        assert_eq!(host_written_like(ADDR, &src_desc), None);
        assert_eq!(host_written_block_like(ADDR, &view_a_desc), None);
        assert!(!host_wrote(SOURCE));
        assert!(host_wrote(VIEW_A));
        assert!(host_wrote(VIEW_B));
        assert!(
            !SEEDS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|s| s.contains_key(&VIEW_A))
        );

        remapped(ADDR as usize, 0);
        remapped((ADDR - 4096) as usize, 4096);
        remapped((ADDR + BYTES) as usize, 4096);
        assert!(host_wrote(VIEW_A));
        assert!(host_wrote(VIEW_B));
        assert!(host_wrote(OTHER_VIEW));

        remapped((ADDR + 0x1_0000) as usize, 0x1_0000);
        assert!(!host_wrote(VIEW_A));
        assert!(!host_wrote(VIEW_B));
        assert!(
            !WRITE_SUBMITTED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|s| s.contains(&VIEW_A))
        );
        assert!(host_wrote(OTHER_VIEW));

        remapped(OTHER_ADDR as usize, 65_536);
        assert!(!host_wrote(OTHER_VIEW));
    }

    #[test]
    fn remapped_handles_nested_intervals_boundary_overlap_and_overflow() {
        const BASE: u64 = 0x7200_0000_0000;
        const OUTER: usize = 0x7200_0000_0010;
        const INNER: usize = 0x7200_0000_0020;
        const KEEPER: usize = 0x7200_0000_0030;
        const SEEDED_VIEW: usize = 0x7200_0000_0040;

        let outer_desc = desc_words(1024, 1024, 9, 98);
        let inner_desc = desc_words(64, 64, 1, 98);
        let keeper_desc = desc_words(128, 128, 1, 98);

        assert!(mark_host_written(OUTER));
        record_host_written(OUTER, BASE, 0x20_0000, &outer_desc);
        assert!(mark_host_written(INNER));
        record_host_written(INNER, BASE + 0x1_0000, 0x1000, &inner_desc);
        assert!(mark_host_written(KEEPER));
        record_host_written(KEEPER, BASE + 0x40_0000, 0x1_0000, &keeper_desc);

        SEEDS
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(SEEDED_VIEW, OUTER);

        remapped((BASE + 0x5_0000) as usize, 0x1_0000);
        assert_eq!(host_written_like(BASE, &outer_desc), None);
        assert_eq!(host_written_like(BASE + 0x1_0000, &inner_desc), Some(INNER as This));
        assert_eq!(host_written_like(BASE + 0x40_0000, &keeper_desc), Some(KEEPER as This));
        assert!(
            !SEEDS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|s| s.contains_key(&SEEDED_VIEW))
        );

        remapped((BASE + 0x1_0fff) as usize, 1);
        assert_eq!(host_written_like(BASE + 0x1_0000, &inner_desc), None);
        assert_eq!(host_written_like(BASE + 0x40_0000, &keeper_desc), Some(KEEPER as This));

        remapped(usize::MAX - 0x1000, usize::MAX);
        assert_eq!(host_written_like(BASE + 0x40_0000, &keeper_desc), Some(KEEPER as This));

        forget(OUTER);
        forget(INNER);
        forget(KEEPER);
        assert_eq!(host_written_like(BASE + 0x40_0000, &keeper_desc), None);
    }

    #[test]
    fn title_memory_freed_with_zero_len_clears_host_written_entries() {
        use crate::memcalls::sys::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const SIZE: usize = 128 << 10;
        let base = unsafe { VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!base.is_null());
        let addr = base as u64;
        const SOURCE: usize = 0x7300_0000_0010;
        const VIEW: usize = 0x7300_0000_0020;
        let desc = desc_words(256, 256, 1, 98);

        assert!(mark_host_written(SOURCE));
        record_host_written(SOURCE, addr, 64 << 10, &desc);
        assert!(mark_host_written(VIEW));
        record_host_written_view(VIEW, addr, 64 << 10);

        crate::watch::title_memory_freed(base as usize, 0);

        assert_eq!(host_written_like(addr, &desc), None);
        assert!(!host_wrote(VIEW));

        forget(SOURCE);
        unsafe { VirtualFree(base, 0, MEM_RELEASE) };
    }
}
