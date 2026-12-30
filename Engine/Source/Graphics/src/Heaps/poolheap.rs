use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_HEAP_TIER_2, ID3D12Heap,
    ID3D12Resource,
};

const PAGE: usize = 64 << 10;

struct Member {
    object: usize,
    end: usize,
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

struct Place {
    exclusive: bool,
    heap: usize,
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
}

struct Layout {
    range: (usize, usize),
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
}

#[derive(Default)]
struct State {
    members: BTreeMap<usize, Member>,
    layouts: Vec<Layout>,
    refused: Vec<(usize, usize, u64)>,
}
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
const LATE: usize = 3;
const UNLIKE: usize = 4;
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
const COUNTS: usize = 8;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    state().get_or_insert_with(State::default).members.insert(address, Member { object, end, desc, casts });
}

pub(crate) fn gone(object: usize, address: usize) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    if s.members.get(&address).is_some_and(|m| m.object == object) {
        s.members.remove(&address);
    }
}

pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, u64, bool)> {
    if own_memory(desc) {
        return None;
    }
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

pub(crate) fn buffer(address: usize, size: u64) -> Option<(ID3D12Heap, u64)> {
    let found = place(address, &buffer_desc(size)).map(|(heap, offset, _)| (heap, offset));
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

const HOLDS: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);

pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    match unsafe { resource.SetPrivateDataInterface(&HOLDS, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

const PLACEMENT: windows::core::GUID = windows::core::GUID::from_u128(0x5e8c27d1_b06a_4c93_a7f4_13d95e0b8a26);

pub(crate) fn belongs(heap: &ID3D12Heap, placement: u64, bytes: u64) {
    if crate::afterreset::on() {
        crate::afterreset::mark(heap, &PLACEMENT, placement);
        crate::afterreset::note_heap(heap, placement, bytes);
    }
}

pub(crate) fn placement_of(resource: &ID3D12Resource) -> Option<u64> {
    let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut size = size_of::<*mut std::ffi::c_void>() as u32;
    let heap: ID3D12Heap = unsafe {
        resource.GetPrivateData(&HOLDS, &mut size, Some((&raw mut raw).cast())).ok()?;
        if raw.is_null() {
            return None;
        }
        windows::core::Interface::from_raw(raw)
    };
    crate::afterreset::word(&heap, &PLACEMENT)
}

pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

fn own_memory(desc: &D3D12_RESOURCE_DESC) -> bool {
    matches!(desc.Format.0, 26 | 33 | 34 | 39 | 42) && crate::rrraw::state::preparing()
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, u64, bool)> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool() {
        return None;
    }
    let placement = crate::regions::pool_placements();
    let mut g = state();
    let s = g.as_mut()?;
    if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
        let live = crate::regions::pool_ranges();
        s.layouts.retain(|l| l.placement == placement && live.contains(&l.range));
        s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        if s.refused.contains(&(range.0, range.1, placement)) {
            return None;
        }
        match lay_out(&s.members, range, placement) {
            Ok(layout) => s.layouts.push(layout),
            Err(Why::Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                return None;
            }
            Err(Why::NoHeap) => {
                COUNT[NO_HEAP].fetch_add(1, Relaxed);
                s.refused.push((range.0, range.1, placement));
                return None;
            }
        }
    }
    let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement)?;
    let Some(place) = layout.places.get(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if !same(&place.desc, desc) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    Some((layout.heaps[place.heap].clone(), place.offset, place.exclusive))
}

enum Why {
    Busy,
    NoHeap,
}

pub(crate) fn note(resource: &ID3D12Resource) {
    if crate::afterreset::on()
        && let Some(placement) = placement_of(resource)
    {
        crate::afterreset::note_resource(resource, placement);
    }
}

pub(crate) fn heap() -> Option<(ID3D12Heap, u64)> {
    let state = state();
    state.as_ref()?.layouts.last()?.heaps.iter().find_map(|heap| {
        let desc = unsafe { heap.GetDesc() };
        let denied = D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES.0 & D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES.0;
        (desc.Flags.0 & denied == 0 && desc.SizeInBytes >= 2 << 20).then(|| (heap.clone(), desc.SizeInBytes))
    })
}

fn host_heap_priority(enabled: bool, one_heap: bool, heap: usize) -> Option<crate::residency::Priority> {
    enabled.then(|| crate::residency::pool_heap_priority(one_heap, heap))
}

fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

fn lay_out(members: &BTreeMap<usize, Member>, range: (usize, usize), placement: u64) -> Result<Layout, Why> {
    let host = crate::host::host().ok_or(Why::NoHeap)?;
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    struct One {
        address: usize,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
        pages: u32,
        bytes: u64,
        spans: Vec<([usize; 2], usize, usize)>,
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    let one_heap = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    let mut ones: Vec<One> = Vec::new();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    for (&address, m) in members.range(range.0..range.1) {
        if own_memory(&m.desc) {
            continue;
        }
        let mut page_count = 0u32;
        for page in under(address, m.end) {
            by_page.entry(page).or_default().push(ones.len());
            page_count += 1;
        }
        if page_count == 0 {
            continue;
        }
        let first = pages.partition_point(|p| p.0 < address & !(PAGE - 1));
        let spans: Vec<([usize; 2], usize, usize)> = pages[first..]
            .iter()
            .take_while(|p| p.0 < m.end)
            .map(|p| (p.1, address.max(p.0) - p.0, m.end.min(p.0 + PAGE) - p.0))
            .collect();
        let (size, alignment) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64)
        } else {
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
                by_page.values_mut().for_each(|v| v.retain(|&i| i != ones.len()));
                continue;
            }
            let castable = castable_info(host, &m.desc, &m.casts);
            (
                info.SizeInBytes.max(castable.map_or(0, |c| c.0)),
                info.Alignment.max(castable.map_or(0, |c| c.1)).max(PAGE as u64),
            )
        };
        ones.push(One {
            address,
            desc: m.desc,
            size,
            alignment,
            heap: if one_heap { 0 } else { kind(&m.desc) },
            pages: page_count,
            bytes: (m.end - address) as u64,
            spans,
        });
    }
    let mut common: Vec<Vec<u32>> = vec![vec![0; ones.len()]; ones.len()];
    for there in by_page.values() {
        for &i in there {
            for &j in there {
                if i != j {
                    common[i][j] += 1;
                }
            }
        }
    }
    let mode = fix_shoreline();
    let limit_overlap = alias_overlap_limit();
    let common_bytes: Vec<Vec<u64>> = if limit_overlap {
        let mut on_page: HashMap<[usize; 2], Vec<(usize, usize, usize)>> = HashMap::new();
        for (i, one) in ones.iter().enumerate() {
            for &(page, lo, hi) in &one.spans {
                on_page.entry(page).or_default().push((i, lo, hi));
            }
        }
        let mut c = vec![vec![0u64; ones.len()]; ones.len()];
        for there in on_page.values() {
            for &(i, a0, a1) in there {
                for &(j, b0, b1) in there {
                    if i != j && a1.min(b1) > a0.max(b0) {
                        c[i][j] += (a1.min(b1) - a0.max(b0)) as u64;
                    }
                }
            }
        }
        c
    } else {
        Vec::new()
    };
    let heaps_n = if one_heap { 1 } else { 3 };
    let items: Vec<(u64, u64, usize)> = ones.iter().map(|o| (o.size, o.alignment, o.heap)).collect();
    let whole_bytes = |placed: &[Vec<(u64, u64, usize)>]| -> u64 {
        placed
            .iter()
            .map(|there| {
                let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
                let alignment = there.iter().map(|p| ones[p.2].alignment).max().unwrap_or(PAGE as u64);
                top.next_multiple_of(alignment)
            })
            .sum()
    };
    let (placed, offsets) = if limit_overlap {
        let limited = pack(&items, heaps_n, |i, j| {
            allowed_overlap(common_bytes[i][j], ones[i].bytes, ones[i].size, ones[j].bytes, ones[j].size)
        });
        let without = pack(&items, heaps_n, |i, j| {
            if may_overlap(common[i][j], ones[i].pages, ones[j].pages, false) { u64::MAX } else { 0 }
        });
        let (cost_limited, cost_any) = (whole_bytes(&limited.0), whole_bytes(&without.0));
        tracing::info!(
            with_limit_mb = cost_limited >> 20,
            without_limit_mb = cost_any >> 20,
            extra_mb = cost_limited.saturating_sub(cost_any) >> 20,
            budget_mb = crate::cardmem::figures().map_or(0, |f| f.budget >> 20),
            "alias pool: the overlap limit's heaps for this reservation (LEILA_ALIAS_OVERLAP_LIMIT)"
        );
        limited
    } else {
        let share_allow = |whole_only: bool| {
            pack(&items, heaps_n, |i, j| {
                if may_overlap(common[i][j], ones[i].pages, ones[j].pages, whole_only) {
                    u64::MAX
                } else {
                    0
                }
            })
        };
        let shared = share_allow(false);
        let whole = share_allow(true);
        let cost_any = whole_bytes(&shared.0);
        let cost_whole = whole_bytes(&whole.0);
        let extra = cost_whole.saturating_sub(cost_any);
        let budget = crate::cardmem::figures().map(|f| f.budget);
        let take = choose_whole_only(mode, extra, budget);
        tracing::info!(
            mode = ?mode,
            whole_only = take,
            with_fix_mb = cost_whole >> 20,
            without_fix_mb = cost_any >> 20,
            extra_mb = extra >> 20,
            budget_mb = budget.map_or(0, |b| b >> 20),
            "alias pool: the shoreline fix's heaps for this reservation (LEILA_FIX_SHORELINE: 0, 1 or auto)"
        );
        if mode == Shoreline::Auto {
            let cap = auto_shoreline_cap(budget);
            tracing::info!(
                whole_only = take,
                extra_bytes = extra,
                cap_bytes = cap,
                "alias pool: partial-overlap layout (LEILA_FIX_SHORELINE=auto) {} ({} KiB extra of {} KiB allowed)",
                if take { "taken" } else { "left out: over the cap" },
                extra >> 10,
                cap >> 10
            );
        }
        if take { whole } else { shared }
    };
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut held = 0u64;
    let whole: Vec<(usize, u64, Vec<(u64, u64, usize)>)> = placed.iter().cloned().enumerate().map(|(n, there)| (n, 0, there)).collect();
    let parts = if heap_cut() { cut_heaps(&placed, |i| ones[i].alignment) } else { whole };
    let mut homes = vec![(0usize, 0u64); ones.len()];
    for (at, (_, from, there)) in parts.iter().enumerate() {
        there.iter().for_each(|p| homes[p.2] = (at, *from));
    }
    if parts.len() != placed.len() {
        tracing::info!("alias pool: its host copies lie in {} heaps cut where nothing lies across, not {} (LEILA_TARGET_HEAP_CUT)", parts.len(), placed.len());
    }
    for (n, from, there) in &parts {
        let (n, from) = (*n, *from);
        let top = there.iter().map(|p| p.1 - from).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
        let alignment = there.iter().map(|p| ones[p.2].alignment).max().unwrap_or(PAGE as u64);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: top.next_multiple_of(alignment),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: flags[n],
        };
        let mut heap: Option<ID3D12Heap> = None;
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for its host copies: each gets memory of its own"
            );
            return Err(Why::NoHeap);
        };
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        belongs(&heap, placement, desc.SizeInBytes);
        if let Some(priority) = host_heap_priority(crate::residency::enabled(), one_heap, n) {
            crate::residency::set_heap(&host.device, &heap, priority);
        }
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Critical);
        crate::cardroom::stays(&host.device, &heap);
        held += desc.SizeInBytes;
        heaps.push(heap);
    }
    let own: u64 = ones.iter().map(|o| o.size).sum();
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    tracing::debug!(
        "alias pool: {:#x}+{:#x} laid out on the host: {} members of {} with pages under them, {} MB with memory of its \
         own each, {} MB in {} heap(s), members overlapping only where the title has them share a page",
        range.0,
        range.1 - range.0,
        ones.len(),
        members.range(range.0..range.1).count(),
        own >> 20,
        held >> 20,
        heaps.len(),
    );
    let places = ones
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let offset = offsets[i];
            let exclusive = crate::placedrt::texture_layout()
                && exclusive_region(&placed[o.heap], i, offset, offset + o.size);
            let (heap, from) = homes[i];
            (o.address, Place { heap, offset: offset - from, desc: o.desc, exclusive })
        })
        .collect();
    Ok(Layout { range, placement, heaps, places })
}

fn heap_cut() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| leila_core::switch::on("LEILA_TARGET_HEAP_CUT"));
    *ON
}

const PART_LEAST: u64 = 64 << 20;

type HeapPart = (usize, u64, Vec<(u64, u64, usize)>);

fn cut_heaps(placed: &[Vec<(u64, u64, usize)>], alignment: impl Fn(usize) -> u64) -> Vec<HeapPart> {
    let mut parts: Vec<HeapPart> = Vec::new();
    for (n, there) in placed.iter().enumerate() {
        let step = there.iter().map(|p| alignment(p.2)).max().unwrap_or(1).max(1);
        let mut there = there.clone();
        there.sort_unstable();
        parts.push((n, 0, Vec::new()));
        let mut end = 0;
        for member in there {
            let from = parts.last().map_or(0, |p| p.1);
            let start = member.0 / step * step;
            if member.0 >= end && start >= end && start >= from + PART_LEAST {
                parts.push((n, start, Vec::new()));
            }
            end = end.max(member.1);
            if let Some(part) = parts.last_mut() {
                part.2.push(member);
            }
        }
    }
    parts
}

#[test]
fn a_heap_is_cut_only_where_nothing_lies_across() {
    const MB: u64 = 1 << 20;
    let one = vec![(0, 60 * MB, 0), (50 * MB, 100 * MB, 1), (100 * MB, 170 * MB, 2), (170 * MB, 180 * MB, 3)];
    let parts = cut_heaps(&[one.clone(), Vec::new()], |_| 1 << 16);
    assert_eq!(parts.iter().map(|p| (p.0, p.1, p.2.len())).collect::<Vec<_>>(), [(0, 0, 2), (0, 100 * MB, 1), (0, 170 * MB, 1), (1, 0, 0)]);
    for step in [1 << 16, 4 * MB] {
        let parts = cut_heaps(&[one.clone()], |i| if i == 3 { step } else { 1 << 16 });
        let mut seen: Vec<usize> = parts.iter().flat_map(|p| p.2.iter().map(|m| m.2)).collect();
        seen.sort_unstable();
        assert_eq!(seen, [0, 1, 2, 3]);
        for (at, part) in parts.iter().enumerate() {
            let next = parts.get(at + 1).map_or(u64::MAX, |p| p.1);
            assert!(part.1 % step == 0 && part.2.iter().all(|m| m.0 >= part.1 && m.1 <= next));
        }
    }
    assert_eq!(cut_heaps(&[vec![(0, 500 * MB, 0), (100 * MB, 200 * MB, 1), (300 * MB, 400 * MB, 2)]], |_| 1 << 16).len(), 1);
}

fn exclusive_region(placed: &[(u64, u64, usize)], index: usize, start: u64, end: u64) -> bool {
    placed.iter().all(|&(lo, hi, i)| i == index || hi <= start || end <= lo)
}

#[test]
fn tiled_placement_requires_exclusive_pages() {
    let layout = [(0, 16, 0), (16, 32, 1), (32, 48, 2)];
    assert!(exclusive_region(&layout, 1, 16, 32));
    assert!(!exclusive_region(&layout, 1, 15, 32));
    assert!(!exclusive_region(&layout, 1, 16, 33));
    assert!(!exclusive_region(&layout, 3, 16, 32));
}

fn pack(
    items: &[(u64, u64, usize)],
    heaps_n: usize,
    allow: impl Fn(usize, usize) -> u64,
) -> (Vec<Vec<(u64, u64, usize)>>, Vec<u64>) {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(items[i].0), i));
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut ends: Vec<Vec<u64>> = vec![vec![0]; heaps_n];
    let mut offsets = vec![0u64; items.len()];
    for &i in &order {
        let (size, alignment, heap) = items[i];
        let there = &mut placed[heap];
        let at = ends[heap]
            .iter()
            .map(|&end| end.next_multiple_of(alignment))
            .find(|&at| {
                there.iter().all(|&(from, to, j)| {
                    to <= at
                        || from >= at + size
                        || to.min(at + size) - from.max(at) <= allow(i, j)
                })
            })
            .unwrap_or(0);
        offsets[i] = at;
        there.push((at, at + size, i));
        let end = at + size;
        let ends = &mut ends[heap];
        if let Err(spot) = ends.binary_search(&end) {
            ends.insert(spot, end);
        }
    }
    (placed, offsets)
}

fn may_overlap(common: u32, a: u32, b: u32, whole_only: bool) -> bool {
    common > 0 && (!whole_only || (common >= a && common >= b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shoreline {
    Off,
    On,
    Auto,
}

fn shoreline_mode(value: Option<&str>) -> Shoreline {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Shoreline::On,
        Some("auto") => Shoreline::Auto,
        _ => Shoreline::Off,
    }
}

fn fix_shoreline() -> Shoreline {
    static ON: std::sync::LazyLock<Shoreline> =
        std::sync::LazyLock::new(|| shoreline_mode(std::env::var("LEILA_FIX_SHORELINE").ok().as_deref()));
    *ON
}

fn auto_shoreline_cap(budget: Option<u64>) -> u64 {
    match budget {
        Some(bytes) => (bytes / 128).clamp(4 << 20, 32 << 20),
        None => 8 << 20,
    }
}

fn choose_whole_only(mode: Shoreline, extra: u64, budget: Option<u64>) -> bool {
    match mode {
        Shoreline::Off => false,
        Shoreline::On => true,
        Shoreline::Auto => extra <= auto_shoreline_cap(budget),
    }
}

fn alias_overlap_limit() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LEILA_ALIAS_OVERLAP_LIMIT").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
        });
        if on {
            tracing::info!("alias pool: common-byte overlap limit (LEILA_ALIAS_OVERLAP_LIMIT)");
        }
        on
    });
    *ON
}

fn allowed_overlap(common: u64, bytes_a: u64, size_a: u64, bytes_b: u64, size_b: u64) -> u64 {
    let scaled = |bytes: u64, size: u64| {
        (common.min(bytes) as u128 * size as u128 / bytes.max(1) as u128) as u64
    };
    scaled(bytes_a, size_a).min(scaled(bytes_b, size_b))
}

pub(crate) fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused (each expected 0); layouts put off because the \
         pages' table was busy {}, heaps refused {}",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[BUSY],
        c[NO_HEAP],
    );
}

#[cfg(test)]
mod tests {
    use super::{
        Shoreline, allowed_overlap, auto_shoreline_cap, choose_whole_only, host_heap_priority, may_overlap, pack,
        shoreline_mode,
    };

    #[test]
    fn alias_pool_heaps_take_the_render_targets_priority_when_residency_is_on() {
        assert_eq!(
            host_heap_priority(true, false, 0),
            Some(crate::residency::Priority::Critical)
        );
        assert_eq!(
            host_heap_priority(true, false, 1),
            Some(crate::residency::Priority::Elevated)
        );
        assert_eq!(
            host_heap_priority(true, false, 2),
            Some(crate::residency::Priority::Critical)
        );
        assert_eq!(host_heap_priority(false, false, 0), None);
    }

    #[test]
    fn shoreline_switch_reads_off_on_and_auto() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            assert_eq!(shoreline_mode(off), Shoreline::Off, "{off:?}");
        }
        for on in ["1", "on", "true", "yes", " ON "] {
            assert_eq!(shoreline_mode(Some(on)), Shoreline::On, "{on:?}");
        }
        for auto in ["auto", " AUTO ", "Auto"] {
            assert_eq!(shoreline_mode(Some(auto)), Shoreline::Auto, "{auto:?}");
        }
    }

    #[test]
    fn the_auto_cap_is_bounded_by_the_card_budget() {
        let mb = 1u64 << 20;
        assert_eq!(auto_shoreline_cap(None), 8 * mb);
        assert_eq!(auto_shoreline_cap(Some(256 * mb)), 4 * mb);
        assert_eq!(auto_shoreline_cap(Some(1024 * mb)), 8 * mb);
        assert_eq!(auto_shoreline_cap(Some(7 * 1024 * mb)), 32 * mb);
        assert_eq!(auto_shoreline_cap(Some(64 * 1024 * mb)), 32 * mb);
    }

    #[test]
    fn auto_takes_the_fix_only_within_the_measured_cap() {
        let mb = 1u64 << 20;
        let budget = Some(7 * 1024 * mb);
        assert!(!choose_whole_only(Shoreline::Off, 0, budget));
        assert!(choose_whole_only(Shoreline::On, u64::MAX, budget));
        assert!(choose_whole_only(Shoreline::Auto, 0, budget));
        assert!(choose_whole_only(Shoreline::Auto, 32 * mb, budget));
        assert!(!choose_whole_only(Shoreline::Auto, 32 * mb + 1, budget));
        assert!(choose_whole_only(Shoreline::Auto, 8 * mb, None));
        assert!(!choose_whole_only(Shoreline::Auto, 8 * mb + 1, None));
    }

    fn second_at(common: u32, small_pages: u32, whole_only: bool) -> u64 {
        let items = [(4u64 << 20, 64u64 << 10, 0usize), (1 << 20, 64u64 << 10, 0)];
        let pages = [64, small_pages];
        let common = [[0, common], [common, 0]];
        let (placed, offsets) = pack(&items, 1, |i, j| {
            if may_overlap(common[i][j], pages[i], pages[j], whole_only) {
                u64::MAX
            } else {
                0
            }
        });
        assert_eq!(placed[0].len(), 2);
        offsets[1]
    }

    #[test]
    fn allowed_overlap_scales_common_console_bytes_to_host_size() {
        assert_eq!(allowed_overlap(1 << 20, 4 << 20, 4 << 20, 2 << 20, 3 << 20), 1 << 20);
        assert_eq!(allowed_overlap(0, 4 << 20, 4 << 20, 2 << 20, 2 << 20), 0);
        assert_eq!(allowed_overlap(2 << 20, 4 << 20, 4 << 20, 2 << 20, 2 << 20), 2 << 20);
    }

    #[test]
    fn allowed_overlap_limits_a_host_overlap() {
        let items = [(1u64 << 20, 64u64 << 10, 0usize); 2];
        let (_, offsets) = pack(&items, 1, |_, _| u64::MAX);
        assert_eq!(offsets[1], 0);
        let (_, offsets) = pack(&items, 1, |_, _| 16);
        assert_eq!(offsets[1], 1 << 20);
    }

    #[test]
    fn a_pair_overlapping_in_part_gets_ranges_of_its_own() {
        assert_eq!(second_at(16, 16, true), 4 << 20);
        assert_eq!(second_at(4, 16, true), 4 << 20);
        assert_eq!(second_at(16, 16, false), 0);
        assert_eq!(second_at(4, 16, false), 0);
    }

    #[test]
    fn whole_and_no_overlap_are_laid_out_as_before() {
        for whole_only in [true, false] {
            assert_eq!(second_at(0, 16, whole_only), 4 << 20);
            let items = [(1u64 << 20, 64u64 << 10, 0usize); 2];
            let (_, offsets) = pack(&items, 1, |_, _| {
                if may_overlap(16, 16, 16, whole_only) {
                    u64::MAX
                } else {
                    0
                }
            });
            assert_eq!(offsets, [0, 0]);
        }
        assert!(may_overlap(16, 16, 16, true));
        assert!(!may_overlap(0, 16, 16, false));
        assert!(!may_overlap(16, 64, 16, true) && may_overlap(16, 64, 16, false));
    }

    #[test]
    fn the_shoreline_mode_reads_off_on_and_auto() {
        use super::{Shoreline, shoreline_mode};
        for off in [None, Some(""), Some("0"), Some("off"), Some("junk")] {
            assert_eq!(shoreline_mode(off), Shoreline::Off, "{off:?}");
        }
        for on in ["1", " on ", "TRUE", "yes"] {
            assert_eq!(shoreline_mode(Some(on)), Shoreline::On, "{on:?}");
        }
        assert_eq!(shoreline_mode(Some(" auto ")), Shoreline::Auto);
    }

    #[test]
    fn auto_keeps_the_fix_only_within_the_measured_cap_for_each_budget() {
        use super::{Shoreline, auto_shoreline_cap, choose_whole_only};
        let mb = 1u64 << 20;
        assert!(!choose_whole_only(Shoreline::Off, 0, Some(7 * 1024 * mb)));
        assert!(choose_whole_only(Shoreline::On, u64::MAX, Some(7 * 1024 * mb)));
        for (budget, cap) in [
            (Some(1024 * mb), 8 * mb),
            (Some(7 * 1024 * mb), 32 * mb),
            (Some(64 * 1024 * mb), 32 * mb),
            (None, 8 * mb),
        ] {
            assert_eq!(auto_shoreline_cap(budget), cap);
            assert!(choose_whole_only(Shoreline::Auto, cap, budget));
            assert!(!choose_whole_only(Shoreline::Auto, cap + 1, budget));
        }
        assert_eq!(auto_shoreline_cap(Some(256 * mb)), 4 * mb);
        assert!(choose_whole_only(Shoreline::Auto, 4 * mb, Some(256 * mb)));
    }
}
