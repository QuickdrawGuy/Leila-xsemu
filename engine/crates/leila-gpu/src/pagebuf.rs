use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

pub(crate) const TILE: u64 = 64 << 10;

const HEAP_TILES: u32 = 1024;
const HEAP_BYTES: u64 = HEAP_TILES as u64 * TILE;

pub(crate) static STATS: [AtomicU64; 26] = [const { AtomicU64::new(0) }; 26];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    Refused = 0,
    Windows = 1,
    OnCard = 2,
    #[allow(dead_code)]
    Big = 3,
    #[allow(dead_code)]
    Small = 4,
}

const CLASSES: usize = 5;
const CLASS_NAMES: [&str; CLASSES] = ["refused", "windows", "on-card", "big", "small"];

static BY_CLASS: [[AtomicU64; 4]; CLASSES] = [const { [const { AtomicU64::new(0) }; 4] }; CLASSES];

pub(crate) fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LEILA_PAGE_BUFFERS").ok().as_deref().map(str::trim) {
        Some("2") => 2,
        Some("3") => 3,
        Some("4") => 4,
        _ if crate::asked_for!("LEILA_PAGE_BUFFERS") => 1,
        _ => 0,
    })
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let mode = mode();
        if mode == 0 {
            return false;
        }
        let Some(host) = crate::host::host() else {
            return false;
        };
        let tier = tier(&host.device);
        let on = tier >= 2;
        tracing::info!(
            tier,
            on,
            mode,
            floor_kb = floor() >> 10,
            card_mb = card_most() >> 20,
            whole_when_written = whole_when_written(),
            "page buffers: copies of title buffers take memory page by page (LEILA_PAGE_BUFFERS={mode}{})",
            match mode {
                2 => ": every copy from the floor to 1 GiB and every window, tiles given back and moved to the card",
                3 => ": copies the card has no room for, and windows outside the card with one side written straight into their tiles in the PC's memory",
                4 => ": as 3, and the pages of those windows shaders read most on tiles on the card (hot pages, sent when written)",
                _ => ": copies the card has no room for",
            }
        );
        on
    })
}

pub(crate) fn two() -> bool {
    on() && mode() == 2
}

pub(crate) fn three() -> bool {
    on() && mode() >= 3
}

pub(crate) fn four() -> bool {
    on() && mode() == 4
}

pub(crate) fn tier(device: &ID3D12Device) -> i32 {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    let asked = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32) };
    if asked.is_ok() { options.TiledResourcesTier.0 } else { 0 }
}

pub(crate) fn floor() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("LEILA_PAGE_BUFFERS_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).map_or(1 << 20, |kb| kb.max(64).saturating_mul(1024))
    })
}

fn card_most() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    *MOST.get_or_init(|| match std::env::var("LEILA_PAGE_BUFFERS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(mb) => mb << 20,
        None if mode() == 2 => crate::shadow::paged_card_most(),
        None => 2048 << 20,
    })
}

pub(crate) fn whole_when_written() -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    *ALL.get_or_init(|| std::env::var_os("LEILA_PAGE_BUFFERS_WRITTEN").is_some_and(|v| v == "all"))
}

fn unmapping() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::toggled!("LEILA_PAGE_BUFFERS_UNMAP"))
}

fn pc_tiles() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::toggled!("LEILA_PAGE_BUFFERS_PC"))
}

pub(crate) fn measured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| mode() != 0 || crate::asked_for!("LEILA_PAGE_BUFFERS_MEASURE") || crate::pagemap::on())
}

pub(crate) struct Seen {
    size: u64,
    tiles: u32,
    holds: Box<[AtomicU64]>,
    declared: Box<[AtomicU64]>,
}

impl Seen {
    pub(crate) fn new(size: u64) -> Option<Seen> {
        if !measured() || size == 0 {
            return None;
        }
        let tiles = size.div_ceil(TILE) as u32;
        let words = (tiles as usize).div_ceil(64);
        Some(Seen { size, tiles, holds: (0..words).map(|_| AtomicU64::new(0)).collect(), declared: (0..words).map(|_| AtomicU64::new(0)).collect() })
    }

    pub(crate) unsafe fn sent(&self, ranges: &[(usize, usize)], data: *const u8) {
        let mut last = u32::MAX;
        for &(from, to) in ranges {
            let to = to.min(self.size as usize);
            if from >= to {
                continue;
            }
            for tile in (from as u64 / TILE) as u32..=((to as u64 - 1) / TILE) as u32 {
                let (word, mask) = (&self.holds[(tile / 64) as usize], 1u64 << (tile % 64));
                if tile == last || word.load(Ordering::Relaxed) & mask != 0 {
                    continue;
                }
                last = tile;
                let (a, b) = ((u64::from(tile) * TILE) as usize, ((u64::from(tile) + 1) * TILE).min(self.size) as usize);
                if !zeros(unsafe { std::slice::from_raw_parts(data.add(a), b - a) }) {
                    word.fetch_or(mask, Ordering::Relaxed);
                }
            }
        }
    }

    pub(crate) fn declared(&self, from: usize, to: usize) {
        let to = to.min(self.size as usize);
        if from >= to {
            return;
        }
        for tile in (from as u64 / TILE) as u32..=((to as u64 - 1) / TILE) as u32 {
            let (word, mask) = (&self.declared[(tile / 64) as usize], 1u64 << (tile % 64));
            if word.load(Ordering::Relaxed) & mask == 0 {
                word.fetch_or(mask, Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn bytes(&self) -> [u64; 3] {
        let mut tiles = [0u64; 3];
        for (h, d) in self.holds.iter().zip(self.declared.iter()) {
            let (h, d) = (h.load(Ordering::Relaxed), d.load(Ordering::Relaxed));
            tiles[0] += u64::from(h.count_ones());
            tiles[1] += u64::from(d.count_ones());
            tiles[2] += u64::from((h | d).count_ones());
        }
        let _ = self.tiles;
        tiles.map(|t| (t * TILE).min(self.size))
    }
}

struct Heap {
    heap: ID3D12Heap,
    free: Vec<(u32, u32)>,
    card: bool,
    cpu: usize,
    _placed: Option<ID3D12Resource>,
}

unsafe impl Send for Heap {}

impl Heap {
    fn free_tiles(&self) -> u32 {
        self.free.iter().map(|run| run.1).sum()
    }
}

static POOL: Mutex<Vec<Option<Heap>>> = Mutex::new(Vec::new());

struct Run {
    place: usize,
    heap: ID3D12Heap,
    first: u32,
    tiles: u32,
    card: bool,
    cpu: usize,
}

pub(crate) fn placed_over(device: &ID3D12Device, heap: &ID3D12Heap) -> Option<(ID3D12Resource, *mut u8)> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: HEAP_BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut placed: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    let made = unsafe {
        device.CreatePlacedResource(heap, 0, &raw const desc, D3D12_RESOURCE_STATE_COMMON, None, &mut placed).and_then(|()| {
            let b = placed.as_ref().ok_or_else(windows::core::Error::empty)?;
            b.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut data))
        })
    };
    match made {
        Ok(()) if !data.is_null() => Some((placed?, data.cast())),
        Ok(()) => None,
        Err(e) => {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(error = %e, "page buffers: no mapped buffer over a heap in the PC's memory; windows stay whole");
            }
            None
        }
    }
}

fn make_heap(device: &ID3D12Device, card: bool) -> Option<ID3D12Heap> {
    let properties = if card {
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
    } else {
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    };
    let desc = D3D12_HEAP_DESC { SizeInBytes: HEAP_BYTES, Properties: properties, Alignment: 0, Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS };
    let mut made: Option<ID3D12Heap> = None;
    if let Err(e) = unsafe { device.CreateHeap::<ID3D12Heap>(&raw const desc, &raw mut made) } {
        tracing::warn!(error = %e, card, "page buffers: no heap for tiles");
        return None;
    }
    let heap = made?;
    crate::cardledger::heap(&heap, crate::cardledger::Kind::PagedSpare);
    STATS[if card { 4 } else { 5 }].fetch_add(HEAP_BYTES, Ordering::Relaxed);
    Some(heap)
}

#[cfg(test)]
pub(crate) static NO_CARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn card_room() -> bool {
    #[cfg(test)]
    if NO_CARD.load(Ordering::Relaxed) {
        return false;
    }
    if STATS[4].load(Ordering::Relaxed) + HEAP_BYTES > card_most() {
        return false;
    }
    match crate::host::host().and_then(|h| h.video_memory()) {
        Some([budget, used, ..]) => used + HEAP_BYTES <= crate::shadow::copy_line(budget),
        None => true,
    }
}

pub(crate) fn card_tiles_free() -> u32 {
    let free = POOL.lock().unwrap_or_else(|e| e.into_inner()).iter().flatten().filter(|h| h.card).map(Heap::free_tiles).sum::<u32>();
    free + if card_room() { HEAP_TILES } else { 0 }
}

pub(crate) fn card_tiles_spare() -> u32 {
    POOL.lock().unwrap_or_else(|e| e.into_inner()).iter().flatten().filter(|h| h.card).map(Heap::free_tiles).sum::<u32>()
}

pub(crate) fn card_heaps() -> u64 {
    STATS[4].load(Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Where {
    Any,
    #[cfg_attr(not(test), allow(dead_code))]
    PcOnly,
    CardOnly,
    Direct,
}

fn take(device: &ID3D12Device, count: u32, room: &dyn Fn() -> bool, must: bool) -> Option<Vec<Run>> {
    take_from(device, count, room, must, Where::Any)
}

fn take_from(device: &ID3D12Device, count: u32, room: &dyn Fn() -> bool, must: bool, place: Where) -> Option<Vec<Run>> {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let mut runs: Vec<Run> = Vec::new();
    let mut left = count;
    let cut = |h: &mut Heap, place: usize, left: &mut u32, runs: &mut Vec<Run>| {
        while *left > 0 {
            let Some(&(start, tiles)) = h.free.first() else {
                break;
            };
            let part = tiles.min(*left);
            runs.push(Run { place, heap: h.heap.clone(), first: start, tiles: part, card: h.card, cpu: h.cpu });
            if part == tiles {
                h.free.remove(0);
            } else {
                h.free[0] = (start + part, tiles - part);
            }
            *left -= part;
        }
    };
    let fresh = |pool: &mut Vec<Option<Heap>>, card: bool| -> Option<usize> {
        let heap = make_heap(device, card)?;
        let (placed, cpu) = match (!card && (three() || place == Where::Direct)).then(|| placed_over(device, &heap)).flatten() {
            Some((placed, cpu)) => (Some(placed), cpu as usize),
            None => (None, 0),
        };
        let heap = Heap { heap, free: vec![(0, HEAP_TILES)], card, cpu, _placed: placed };
        Some(match pool.iter().position(Option::is_none) {
            Some(place) => {
                pool[place] = Some(heap);
                place
            }
            None => {
                pool.push(Some(heap));
                pool.len() - 1
            }
        })
    };
    for stage in 0..5 {
        if left == 0 {
            break;
        }
        #[cfg(test)]
        if NO_CARD.load(Ordering::Relaxed) && matches!(stage, 0 | 1 | 4) {
            continue;
        }
        let allowed_stage = match place {
            Where::Any => true,
            Where::PcOnly => matches!(stage, 2 | 3),
            Where::CardOnly => matches!(stage, 0 | 1),
            Where::Direct => matches!(stage, 2 | 3),
        };
        if !allowed_stage {
            continue;
        }
        match stage {
            0 | 2 => {
                let card = stage == 0;
                for at in 0..pool.len() {
                    if let Some(h) = pool[at].as_mut().filter(|h| h.card == card && (place != Where::Direct || h.cpu != 0)) {
                        cut(h, at, &mut left, &mut runs);
                    }
                }
            }
            1 | 3 | 4 => {
                let card = stage != 3;
                while left > 0 {
                    let allowed = match stage {
                        1 => room(),
                        3 => pc_tiles(),
                        _ => must,
                    };
                    if !allowed {
                        break;
                    }
                    let Some(at) = fresh(&mut pool, card) else {
                        break;
                    };
                    if place == Where::Direct && pool[at].as_ref().is_some_and(|h| h.cpu == 0) {
                        break;
                    }
                    if stage == 4 {
                        STATS[13].fetch_add(u64::from(left.min(HEAP_TILES)), Ordering::Relaxed);
                    }
                    if let Some(h) = pool[at].as_mut() {
                        cut(h, at, &mut left, &mut runs);
                    }
                }
            }
            _ => {}
        }
    }
    if place == Where::CardOnly {
        return (!runs.is_empty()).then_some(runs);
    }
    if left > 0 {
        let back: Vec<(usize, u32, u32)> = runs.iter().map(|r| (r.place, r.first, r.tiles)).collect();
        drop(runs);
        give_back_locked(&mut pool, &back);
        return None;
    }
    Some(runs)
}

fn give_back(runs: &[(usize, u32, u32)]) {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    give_back_locked(&mut pool, runs);
}

fn give_back_locked(pool: &mut [Option<Heap>], runs: &[(usize, u32, u32)]) {
    let mut places: Vec<usize> = Vec::new();
    for &(place, first, tiles) in runs {
        if let Some(Some(h)) = pool.get_mut(place) {
            h.free.push((first, tiles));
            if !places.contains(&place) {
                places.push(place);
            }
        }
    }
    for place in places {
        let Some(h) = pool[place].as_mut() else {
            continue;
        };
        h.free.sort_unstable();
        let mut joined: Vec<(u32, u32)> = Vec::with_capacity(h.free.len());
        for &(from, tiles) in &h.free {
            match joined.last_mut() {
                Some(last) if last.0 + last.1 == from => last.1 += tiles,
                _ => joined.push((from, tiles)),
            }
        }
        h.free = joined;
        let card = h.card;
        if h.free_tiles() == HEAP_TILES && pool.iter().flatten().filter(|o| o.card == card).count() > 1 {
            pool[place] = None;
            STATS[if card { 4 } else { 5 }].fetch_sub(HEAP_BYTES, Ordering::Relaxed);
        }
    }
}

const NOWHERE: u32 = u32::MAX;

fn pack(place: usize, tile: u32) -> u32 {
    debug_assert!(tile < HEAP_TILES && place < (1 << 22));
    ((place as u32) << 10) | tile
}

fn unpack(at: u32) -> (usize, u32) {
    ((at >> 10) as usize, at & (HEAP_TILES - 1))
}

fn count_tile(class: usize, card: bool, add: bool) {
    let (stat, by) = (&STATS[if card { 2 } else { 3 }], &BY_CLASS[class][if card { 2 } else { 3 }]);
    if add {
        stat.fetch_add(TILE, Ordering::Relaxed);
        by.fetch_add(TILE, Ordering::Relaxed);
        if card {
            crate::cardledger::place(crate::cardledger::Kind::PagedSpare, crate::cardledger::Kind::PagedTiles, TILE);
        }
    } else {
        stat.fetch_sub(TILE, Ordering::Relaxed);
        by.fetch_sub(TILE, Ordering::Relaxed);
        if card {
            crate::cardledger::unplace(crate::cardledger::Kind::PagedSpare, crate::cardledger::Kind::PagedTiles, TILE);
        }
    }
}

struct Leaving {
    tiles: Vec<(usize, u32, bool)>,
    class: usize,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        let back: Vec<(usize, u32, u32)> = self.tiles.iter().map(|&(place, tile, _)| (place, tile, 1)).collect();
        for &(_, _, card) in &self.tiles {
            count_tile(self.class, card, false);
        }
        STATS[18].fetch_sub(self.tiles.len() as u64, Ordering::Relaxed);
        give_back(&back);
    }
}

fn retire(leaving: Leaving) {
    if leaving.tiles.is_empty() {
        return;
    }
    STATS[18].fetch_add(leaving.tiles.len() as u64, Ordering::Relaxed);
    crate::host::retire(leaving);
}

struct State {
    mapped: Vec<u64>,
    forced: Vec<u64>,
    written: Vec<u64>,
    migrate: Vec<u64>,
    freed: Vec<u64>,
    card: Vec<u64>,
    at: Vec<u32>,
    cpu: Vec<usize>,
    pending: Vec<u32>,
    hot: Vec<u32>,
    want_in: Vec<u32>,
    want_out: Vec<u32>,
    hot_dirty: Vec<(usize, usize)>,
}

pub(crate) static HOT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HotCopy {
    pub(crate) dst: u64,
    pub(crate) src: ID3D12Resource,
    pub(crate) src_offset: u64,
    pub(crate) len: u64,
}

fn bit(set: &[u64], i: u32) -> bool {
    set[(i / 64) as usize] & (1 << (i % 64)) != 0
}

fn set_bit(set: &mut [u64], i: u32) {
    set[(i / 64) as usize] |= 1 << (i % 64);
}

fn clear_bit(set: &mut [u64], i: u32) {
    set[(i / 64) as usize] &= !(1 << (i % 64));
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) fresh: Vec<u32>,
    pub(crate) unmap: Vec<(u32, u32, bool)>,
    pub(crate) moves: Vec<u32>,
    pub(crate) direct: Vec<u32>,
    pub(crate) hot_in: Vec<(u32, u32)>,
    pub(crate) hot_out: Vec<(u32, u32, u32)>,
    pub(crate) hot_copies: Vec<HotCopy>,
}

impl Plan {
    pub(crate) fn is_empty(&self) -> bool {
        self.fresh.is_empty()
            && self.unmap.is_empty()
            && self.moves.is_empty()
            && self.direct.is_empty()
            && self.hot_in.is_empty()
            && self.hot_out.is_empty()
            && self.hot_copies.is_empty()
    }
}

pub(crate) struct Paged {
    size: u64,
    tiles: u32,
    state: Mutex<State>,
    given: AtomicU32,
    written: std::sync::atomic::AtomicBool,
    class: usize,
    direct: std::sync::atomic::AtomicBool,
    gate: std::sync::RwLock<()>,
    hot_count: AtomicU32,
    hot_work: std::sync::atomic::AtomicBool,
    wrote: Box<[AtomicU32]>,
    heat: Box<[[AtomicU32; 2]]>,
}

pub(crate) fn zeros(bytes: &[u8]) -> bool {
    let (head, words, tail) = unsafe { bytes.align_to::<u64>() };
    head.iter().all(|&b| b == 0) && words.iter().all(|&w| w == 0) && tail.iter().all(|&b| b == 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Part,
    Whole,
    Skip,
}

impl Paged {
    fn new(size: u64, class: Class) -> Paged {
        let tiles = size.div_ceil(TILE) as u32;
        let words = (tiles as usize).div_ceil(64);
        let bits = || vec![0u64; words];
        let hot = mode() == 4 && class == Class::Windows;
        let n = if hot { tiles as usize } else { 0 };
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(size, Ordering::Relaxed);
        BY_CLASS[class as usize][0].fetch_add(1, Ordering::Relaxed);
        BY_CLASS[class as usize][1].fetch_add(size, Ordering::Relaxed);
        Paged {
            size,
            tiles,
            state: Mutex::new(State {
                mapped: bits(),
                forced: bits(),
                written: bits(),
                migrate: bits(),
                freed: bits(),
                card: bits(),
                at: vec![NOWHERE; tiles as usize],
                cpu: Vec::new(),
                pending: Vec::new(),
                hot: Vec::new(),
                want_in: Vec::new(),
                want_out: Vec::new(),
                hot_dirty: Vec::new(),
            }),
            given: AtomicU32::new(0),
            written: std::sync::atomic::AtomicBool::new(false),
            class: class as usize,
            direct: std::sync::atomic::AtomicBool::new(false),
            gate: std::sync::RwLock::new(()),
            hot_count: AtomicU32::new(0),
            hot_work: std::sync::atomic::AtomicBool::new(false),
            wrote: (0..n).map(|_| AtomicU32::new(0)).collect(),
            heat: (0..n).map(|_| [AtomicU32::new(0), AtomicU32::new(0)]).collect(),
        }
    }

    fn span(&self, tile: u32) -> (usize, usize) {
        ((u64::from(tile) * TILE) as usize, ((u64::from(tile) + 1) * TILE).min(self.size) as usize)
    }

    pub(crate) fn bytes(&self) -> (u64, u64) {
        (u64::from(self.given.load(Ordering::Relaxed)) * TILE, self.size)
    }

    #[cfg(test)]
    pub(crate) fn placed(&self) -> (u32, u32) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let card: u32 = state.card.iter().map(|w| w.count_ones()).sum();
        let all = state.at.iter().filter(|&&a| a != NOWHERE).count() as u32;
        (card, all - card)
    }

    #[cfg(test)]
    pub(crate) fn written(&self) -> bool {
        self.written.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn tile_written(&self, tile: u32) -> bool {
        tile < self.tiles && bit(&self.state.lock().unwrap_or_else(|e| e.into_inner()).written, tile)
    }

    pub(crate) fn declare(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        self.declare_by(from, to, whole_when_written())
    }

    fn declare_by(&self, from: usize, to: usize, whole: bool) -> Vec<(usize, usize)> {
        self.written.store(true, Ordering::Relaxed);
        let to = to.min(self.size as usize);
        if from >= to {
            return Vec::new();
        }
        let (first, last) = if whole { (0, self.tiles - 1) } else { ((from as u64 / TILE) as u32, ((to as u64 - 1) / TILE) as u32) };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<(usize, usize)> = Vec::new();
        for tile in first..=last {
            set_bit(&mut state.written, tile);
            clear_bit(&mut state.migrate, tile);
            if bit(&state.mapped, tile) || bit(&state.forced, tile) {
                continue;
            }
            set_bit(&mut state.forced, tile);
            let (a, b) = self.span(tile);
            match out.last_mut() {
                Some(last) if last.1 == a => last.1 = b,
                _ => out.push((a, b)),
            }
        }
        out
    }

    pub(crate) unsafe fn admit(&self, ranges: &[(usize, usize)], data: *const u8) -> (Vec<(usize, usize)>, Plan) {
        unsafe { self.admit_by(ranges, data, two()) }
    }

    unsafe fn admit_by(&self, ranges: &[(usize, usize)], data: *const u8, two: bool) -> (Vec<(usize, usize)>, Plan) {
        let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
        let mut plan = Plan::default();
        let mut push = |a: usize, b: usize| match out.last_mut() {
            Some(last) if last.1 >= a => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        };
        let bytes = |a: usize, b: usize| unsafe { std::slice::from_raw_parts(data.add(a), b - a) };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut decided: Option<(u32, Verdict)> = None;
        let mut unmapped = 0u32;
        for &(from, to) in ranges {
            let to = to.min(self.size as usize);
            if from >= to {
                continue;
            }
            for tile in (from as u64 / TILE) as u32..=((to as u64 - 1) / TILE) as u32 {
                let (a, b) = self.span(tile);
                let (pa, pb) = (from.max(a), to.min(b));
                let verdict = match decided {
                    Some((t, verdict)) if t == tile => {
                        if verdict == Verdict::Part {
                            push(pa, pb);
                        }
                        continue;
                    }
                    _ if !bit(&state.mapped, tile) => {
                        let forced = bit(&state.forced, tile);
                        if forced || !zeros(bytes(a, b)) {
                            clear_bit(&mut state.forced, tile);
                            set_bit(&mut state.mapped, tile);
                            plan.fresh.push(tile);
                            STATS[if forced { 11 } else { 10 }].fetch_add(1, Ordering::Relaxed);
                            Verdict::Whole
                        } else {
                            STATS[12].fetch_add(1, Ordering::Relaxed);
                            Verdict::Skip
                        }
                    }
                    _ if !two || bit(&state.written, tile) || state.at[tile as usize] == NOWHERE => Verdict::Part,
                    _ if bit(&state.migrate, tile) => {
                        clear_bit(&mut state.migrate, tile);
                        if bit(&state.card, tile) {
                            Verdict::Part
                        } else {
                            plan.moves.push(tile);
                            Verdict::Whole
                        }
                    }
                    _ if unmapping() && zeros(bytes(pa, pb)) && zeros(bytes(a, b)) => {
                        clear_bit(&mut state.mapped, tile);
                        let was = std::mem::replace(&mut state.at[tile as usize], NOWHERE);
                        let card = bit(&state.card, tile);
                        clear_bit(&mut state.card, tile);
                        let freed = bit(&state.freed, tile);
                        clear_bit(&mut state.freed, tile);
                        plan.unmap.push((tile, was, card));
                        STATS[if freed { 15 } else { 14 }].fetch_add(1, Ordering::Relaxed);
                        unmapped += 1;
                        Verdict::Skip
                    }
                    _ => Verdict::Part,
                };
                match verdict {
                    Verdict::Part => push(pa, pb),
                    Verdict::Whole => push(a, b),
                    Verdict::Skip => {}
                }
                decided = Some((tile, verdict));
            }
        }
        self.given.fetch_add(plan.fresh.len() as u32, Ordering::Relaxed);
        self.given.fetch_sub(unmapped, Ordering::Relaxed);
        (out, plan)
    }

    pub(crate) fn freed(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let to = to.min(self.size as usize);
        let first = (from as u64).div_ceil(TILE) as u32;
        let end = if to == self.size as usize { self.tiles } else { (to as u64 / TILE) as u32 };
        let mut out: Vec<(usize, usize)> = Vec::new();
        if first >= end {
            return out;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for tile in first..end {
            if !bit(&state.mapped, tile) || bit(&state.written, tile) || state.at[tile as usize] == NOWHERE {
                continue;
            }
            set_bit(&mut state.freed, tile);
            let (a, b) = self.span(tile);
            match out.last_mut() {
                Some(last) if last.1 == a => last.1 = b,
                _ => out.push((a, b)),
            }
        }
        out
    }

    pub(crate) fn want_card(&self, most: u32) -> (Vec<(usize, usize)>, u32) {
        let mut out: Vec<(usize, usize)> = Vec::new();
        let mut asked = 0u32;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for tile in 0..self.tiles {
            if asked >= most {
                break;
            }
            if state.at[tile as usize] == NOWHERE || bit(&state.card, tile) || bit(&state.written, tile) || bit(&state.migrate, tile) {
                continue;
            }
            set_bit(&mut state.migrate, tile);
            asked += 1;
            let (a, b) = self.span(tile);
            match out.last_mut() {
                Some(last) if last.1 == a => last.1 = b,
                _ => out.push((a, b)),
            }
        }
        (out, asked)
    }

    pub(crate) fn map(&self, queue: &ID3D12CommandQueue, device: &ID3D12Device, buffer: &ID3D12Resource, plan: &Plan) -> bool {
        if !plan.direct.is_empty() {
            self.map_direct(queue, buffer, &plan.direct);
        }
        if !plan.hot_out.is_empty() {
            let back: Vec<(u32, u32)> = plan.hot_out.iter().map(|&(tile, _, pc)| (tile, pc)).collect();
            Self::map_pairs(queue, buffer, &back);
            retire(Leaving { tiles: plan.hot_out.iter().map(|&(_, card, _)| (unpack(card).0, unpack(card).1, true)).collect(), class: self.class });
        }
        if !plan.hot_in.is_empty() {
            Self::map_pairs(queue, buffer, &plan.hot_in);
        }
        if !plan.unmap.is_empty() {
            self.unmap(queue, buffer, &plan.unmap);
        }
        let fresh = self.map_fresh(queue, device, buffer, &plan.fresh);
        if !plan.moves.is_empty() {
            self.move_to_card(queue, device, buffer, &plan.moves);
        }
        fresh
    }

    fn null_mappings(queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, tiles: &[u32]) {
        let (coordinates, sizes) = regions(tiles);
        let flags = vec![D3D12_TILE_RANGE_FLAG_NULL; coordinates.len()];
        let counts: Vec<u32> = sizes.iter().map(|s| s.NumTiles).collect();
        let began = std::time::Instant::now();
        unsafe {
            queue.UpdateTileMappings(
                buffer,
                coordinates.len() as u32,
                Some(coordinates.as_ptr()),
                Some(sizes.as_ptr()),
                None::<&ID3D12Heap>,
                flags.len() as u32,
                Some(flags.as_ptr()),
                None,
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
        STATS[6].fetch_add(1, Ordering::Relaxed);
        STATS[7].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        crate::host::tiles_mapped_on(queue);
    }

    fn unmap(&self, queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, unmap: &[(u32, u32, bool)]) {
        let mut tiles: Vec<u32> = unmap.iter().map(|u| u.0).collect();
        tiles.sort_unstable();
        Self::null_mappings(queue, buffer, &tiles);
        retire(Leaving { tiles: unmap.iter().map(|&(_, at, card)| (unpack(at).0, unpack(at).1, card)).collect(), class: self.class });
    }

    fn map_onto(&self, queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, tiles: &[u32], runs: &[Run]) {
        let mut at = 0usize;
        let mut i = 0;
        while i < runs.len() {
            let heap = &runs[i].heap;
            let mut starts: Vec<u32> = Vec::new();
            let mut counts: Vec<u32> = Vec::new();
            let mut total = 0usize;
            while i < runs.len() && runs[i].heap.as_raw() == heap.as_raw() {
                starts.push(runs[i].first);
                counts.push(runs[i].tiles);
                total += runs[i].tiles as usize;
                i += 1;
            }
            let (coordinates, sizes) = regions(&tiles[at..at + total]);
            at += total;
            let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; starts.len()];
            let began = std::time::Instant::now();
            unsafe {
                queue.UpdateTileMappings(
                    buffer,
                    coordinates.len() as u32,
                    Some(coordinates.as_ptr()),
                    Some(sizes.as_ptr()),
                    heap,
                    starts.len() as u32,
                    Some(flags.as_ptr()),
                    Some(starts.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
            STATS[6].fetch_add(1, Ordering::Relaxed);
            STATS[7].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            crate::host::tiles_mapped_on(queue);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = tiles.iter();
        for run in runs {
            for k in 0..run.tiles {
                let Some(&tile) = next.next() else {
                    break;
                };
                state.at[tile as usize] = pack(run.place, run.first + k);
                if run.card {
                    set_bit(&mut state.card, tile);
                } else {
                    clear_bit(&mut state.card, tile);
                }
                count_tile(self.class, run.card, true);
            }
        }
    }

    fn map_fresh(&self, queue: &ID3D12CommandQueue, device: &ID3D12Device, buffer: &ID3D12Resource, tiles: &[u32]) -> bool {
        if tiles.is_empty() {
            return true;
        }
        let Some(runs) = take(device, tiles.len() as u32, &card_room, true) else {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::error!(tiles = tiles.len(), "page buffers: no memory for tiles of a title buffer's copy; shaders read zeros there");
            }
            return false;
        };
        let mut tiles: Vec<u32> = tiles.to_vec();
        tiles.sort_unstable();
        self.map_onto(queue, buffer, &tiles, &runs);
        true
    }

    fn move_to_card(&self, queue: &ID3D12CommandQueue, device: &ID3D12Device, buffer: &ID3D12Resource, tiles: &[u32]) {
        let mut tiles: Vec<u32> = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            tiles
                .iter()
                .copied()
                .filter(|&t| bit(&state.mapped, t) && state.at[t as usize] != NOWHERE && !bit(&state.card, t) && !bit(&state.written, t))
                .collect()
        };
        tiles.sort_unstable();
        tiles.dedup();
        if tiles.is_empty() {
            return;
        }
        let Some(runs) = take_from(device, tiles.len() as u32, &card_room, false, Where::CardOnly) else {
            STATS[17].fetch_add(tiles.len() as u64, Ordering::Relaxed);
            return;
        };
        let got: u32 = runs.iter().map(|r| r.tiles).sum();
        STATS[17].fetch_add((tiles.len() as u32 - got) as u64, Ordering::Relaxed);
        tiles.truncate(got as usize);
        let old: Vec<(usize, u32, bool)> = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            tiles.iter().map(|&t| (unpack(state.at[t as usize]).0, unpack(state.at[t as usize]).1, false)).collect()
        };
        self.map_onto(queue, buffer, &tiles, &runs);
        STATS[16].fetch_add(tiles.len() as u64, Ordering::Relaxed);
        retire(Leaving { tiles: old, class: self.class });
    }

    pub(crate) fn is_direct(&self) -> bool {
        self.direct.load(Ordering::Acquire)
    }

    pub(crate) fn write_direct(&self, device: &ID3D12Device, from: usize, to: usize, title: usize) -> Option<u32> {
        thread_local! {
            static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let _gate = self.gate.read().unwrap_or_else(|e| e.into_inner());
        if !self.direct.load(Ordering::Acquire) {
            return None;
        }
        let to = to.min(self.size as usize);
        if from >= to {
            return Some(0);
        }
        let (first, last) = ((from as u64 / TILE) as u32, ((to as u64 - 1) / TILE) as u32);
        let mut copies: Vec<(usize, usize, usize)> = Vec::new();
        let mut holes: Vec<u32> = Vec::new();
        {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for tile in first..=last {
                let (a, b) = self.span(tile);
                let (pa, pb) = (from.max(a), to.min(b));
                match state.cpu.get(tile as usize).copied().unwrap_or(0) {
                    0 => holes.push(tile),
                    cpu => copies.push((cpu + (pa - a), title + pa, pb - pa)),
                }
            }
        }
        let mut given = 0u32;
        if !holes.is_empty() {
            let want: Vec<u32> = SCRATCH.with_borrow_mut(|scratch| {
                holes
                    .iter()
                    .copied()
                    .filter(|&tile| {
                        let (a, b) = self.span(tile);
                        let (pa, pb) = (from.max(a), to.min(b));
                        scratch.resize(pb - pa, 0);
                        crate::host::copy_mapped(scratch.as_mut_ptr(), (title + pa) as *const u8, pb - pa, false);
                        !zeros(scratch)
                    })
                    .collect()
            });
            if !want.is_empty() {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let mut need: Vec<u32> = Vec::with_capacity(want.len());
                for tile in want {
                    match state.cpu[tile as usize] {
                        0 => need.push(tile),
                        cpu => {
                            let (a, b) = self.span(tile);
                            let (pa, pb) = (from.max(a), to.min(b));
                            copies.push((cpu + (pa - a), title + pa, pb - pa));
                        }
                    }
                }
                if !need.is_empty() {
                    match take_from(device, need.len() as u32, &|| false, false, Where::Direct) {
                        Some(runs) => {
                            let mut next = need.iter();
                            for run in &runs {
                                for k in 0..run.tiles {
                                    let Some(&tile) = next.next() else {
                                        break;
                                    };
                                    let (a, b) = self.span(tile);
                                    let cpu = run.cpu + (run.first + k) as usize * TILE as usize;
                                    state.at[tile as usize] = pack(run.place, run.first + k);
                                    state.cpu[tile as usize] = cpu;
                                    set_bit(&mut state.mapped, tile);
                                    clear_bit(&mut state.card, tile);
                                    state.pending.push(tile);
                                    count_tile(self.class, false, true);
                                    copies.push((cpu, title + a, b - a));
                                    given += 1;
                                }
                            }
                        }
                        None => {
                            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                            if !SAID.swap(true, Ordering::Relaxed) {
                                tracing::error!(tiles = need.len(), "page buffers: no memory for tiles of a window written straight in; shaders read zeros there");
                            }
                        }
                    }
                }
            }
        }
        let mut bytes = 0u64;
        for (dst, src, n) in copies {
            crate::host::copy_mapped(dst as *mut u8, src as *const u8, n, false);
            bytes += n as u64;
        }
        if !self.wrote.is_empty() {
            for tile in first..=last {
                let (a, b) = self.span(tile);
                let n = (to.min(b) - from.max(a)) as u32;
                let _ = self.wrote[tile as usize].fetch_update(Ordering::Relaxed, Ordering::Relaxed, |w| Some(w.saturating_add(n)));
            }
            if self.hot_count.load(Ordering::Acquire) > 0 {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let mut any = false;
                for tile in first..=last {
                    if state.hot.get(tile as usize).is_some_and(|&h| h != NOWHERE) {
                        let (a, b) = self.span(tile);
                        let (pa, pb) = (from.max(a), to.min(b));
                        match state.hot_dirty.last_mut() {
                            Some(last) if last.1 == pa => last.1 = pb,
                            _ => state.hot_dirty.push((pa, pb)),
                        }
                        any = true;
                    }
                }
                if any {
                    self.hot_work.store(true, Ordering::Release);
                }
            }
        }
        if given != 0 {
            self.given.fetch_add(given, Ordering::Relaxed);
            STATS[20].fetch_add(u64::from(given), Ordering::Relaxed);
        }
        STATS[21].fetch_add(bytes, Ordering::Relaxed);
        Some(given)
    }

    pub(crate) fn take_pending(&self) -> Vec<u32> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut tiles = std::mem::take(&mut state.pending);
        drop(state);
        tiles.sort_unstable();
        tiles.dedup();
        tiles
    }

    pub(crate) fn end_direct(&self) -> bool {
        let _gate = self.gate.write().unwrap_or_else(|e| e.into_inner());
        let was = self.direct.swap(false, Ordering::AcqRel);
        if was {
            STATS[23].fetch_add(1, Ordering::Relaxed);
        }
        was
    }

    pub(crate) fn freed_kept(&self, from: usize, to: usize) -> u64 {
        let to = to.min(self.size as usize);
        if from >= to {
            return 0;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept = 0u64;
        for tile in (from as u64 / TILE) as u32..=((to as u64 - 1) / TILE) as u32 {
            if state.at[tile as usize] != NOWHERE {
                let (a, b) = self.span(tile);
                kept += (to.min(b) - from.max(a)) as u64;
            }
        }
        kept
    }

    pub(crate) fn sent(&self, ranges: &[(usize, usize)]) {
        if self.class == Class::Windows as usize {
            STATS[25].fetch_add(ranges.iter().map(|&(a, b)| (b - a) as u64).sum::<u64>(), Ordering::Relaxed);
        }
    }

    fn map_direct(&self, queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, tiles: &[u32]) {
        let pairs: Vec<(u32, u32)> = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            tiles.iter().map(|&tile| (tile, state.at[tile as usize])).collect()
        };
        let mapped = Self::map_pairs(queue, buffer, &pairs);
        STATS[22].fetch_add(mapped, Ordering::Relaxed);
    }

    fn map_pairs(queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, pairs: &[(u32, u32)]) -> u64 {
        let mut runs: Vec<(usize, u32, u32, u32)> = Vec::new();
        for &(tile, at) in pairs {
            if at == NOWHERE {
                continue;
            }
            let (place, in_heap) = unpack(at);
            match runs.last_mut() {
                Some(last) if last.0 == place && last.1 + last.3 == tile && last.2 + last.3 == in_heap => last.3 += 1,
                _ => runs.push((place, tile, in_heap, 1)),
            }
        }
        if runs.is_empty() {
            return 0;
        }
        let mut mapped = 0u64;
        runs.sort_by_key(|r| r.0);
        let heaps: Vec<(usize, ID3D12Heap)> = {
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            let mut places: Vec<usize> = runs.iter().map(|r| r.0).collect();
            places.dedup();
            places.into_iter().filter_map(|p| pool.get(p).and_then(Option::as_ref).map(|h| (p, h.heap.clone()))).collect()
        };
        for (place, heap) in &heaps {
            let mine: Vec<&(usize, u32, u32, u32)> = runs.iter().filter(|r| r.0 == *place).collect();
            let coordinates: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
                mine.iter().map(|r| D3D12_TILED_RESOURCE_COORDINATE { X: r.1, Y: 0, Z: 0, Subresource: 0 }).collect();
            let sizes: Vec<D3D12_TILE_REGION_SIZE> = mine.iter().map(|r| D3D12_TILE_REGION_SIZE { NumTiles: r.3, ..Default::default() }).collect();
            let starts: Vec<u32> = mine.iter().map(|r| r.2).collect();
            let counts: Vec<u32> = mine.iter().map(|r| r.3).collect();
            let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; mine.len()];
            let began = std::time::Instant::now();
            unsafe {
                queue.UpdateTileMappings(
                    buffer,
                    coordinates.len() as u32,
                    Some(coordinates.as_ptr()),
                    Some(sizes.as_ptr()),
                    heap,
                    starts.len() as u32,
                    Some(flags.as_ptr()),
                    Some(starts.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
            STATS[6].fetch_add(1, Ordering::Relaxed);
            STATS[7].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            mapped += counts.iter().map(|&c| u64::from(c)).sum::<u64>();
            crate::host::tiles_mapped_on(queue);
        }
        mapped
    }

    pub(crate) fn want_hot(&self, tiles: &[u32]) {
        if tiles.is_empty() {
            return;
        }
        self.state.lock().unwrap_or_else(|e| e.into_inner()).want_in.extend_from_slice(tiles);
        self.hot_work.store(true, Ordering::Release);
    }

    pub(crate) fn want_cold(&self, tiles: &[u32]) {
        if tiles.is_empty() {
            return;
        }
        self.state.lock().unwrap_or_else(|e| e.into_inner()).want_out.extend_from_slice(tiles);
        self.hot_work.store(true, Ordering::Release);
    }

    pub(crate) fn hot_work(&self) -> bool {
        self.hot_work.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn hot_tiles(&self) -> u32 {
        self.hot_count.load(Ordering::Acquire)
    }

    pub(crate) fn places(&self) -> Vec<u8> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (0..self.tiles)
            .map(|t| {
                let i = t as usize;
                if state.hot.get(i).is_some_and(|&h| h != NOWHERE) || (state.at[i] != NOWHERE && bit(&state.card, t)) {
                    2
                } else if state.at[i] != NOWHERE {
                    1
                } else {
                    0
                }
            })
            .collect()
    }

    pub(crate) fn hot_view(&self) -> Option<Vec<(bool, bool)>> {
        if self.wrote.is_empty() || !self.is_direct() {
            return None;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.hot.is_empty() {
            return None;
        }
        Some((0..self.tiles as usize).map(|t| (state.cpu[t] != 0, state.hot[t] != NOWHERE)).collect())
    }

    pub(crate) fn take_wrote(&self, tile: u32) -> u32 {
        self.wrote.get(tile as usize).map_or(0, |w| w.swap(0, Ordering::Relaxed))
    }

    pub(crate) fn heat(&self, tile: u32) -> Option<&[AtomicU32; 2]> {
        self.heat.get(tile as usize)
    }

    #[cfg(test)]
    pub(crate) fn cpu_of(&self, tile: u32) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).cpu.get(tile as usize).copied().unwrap_or(0)
    }

    pub(crate) fn take_hot(&self, device: &ID3D12Device, plan: &mut Plan) {
        if !self.hot_work.swap(false, Ordering::AcqRel) {
            return;
        }
        let _gate = self.gate.read().unwrap_or_else(|e| e.into_inner());
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut want_out = std::mem::take(&mut state.want_out);
        let want_in = std::mem::take(&mut state.want_in);
        let dirty = std::mem::take(&mut state.hot_dirty);
        if !self.is_direct() || state.hot.is_empty() {
            return;
        }
        let placed = |at: u32| -> Option<ID3D12Resource> {
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.get(unpack(at).0).and_then(Option::as_ref).and_then(|h| h._placed.clone())
        };
        want_out.sort_unstable();
        want_out.dedup();
        for tile in want_out {
            let t = tile as usize;
            if t < state.hot.len() && state.hot[t] != NOWHERE {
                plan.hot_out.push((tile, state.hot[t], state.at[t]));
                state.hot[t] = NOWHERE;
                self.hot_count.fetch_sub(1, Ordering::AcqRel);
                HOT[0].fetch_sub(1, Ordering::Relaxed);
                HOT[2].fetch_add(1, Ordering::Relaxed);
            }
        }
        let mut want: Vec<u32> = want_in
            .into_iter()
            .filter(|&t| {
                let t = t as usize;
                t < state.hot.len() && state.hot[t] == NOWHERE && state.cpu[t] != 0 && state.at[t] != NOWHERE
            })
            .collect();
        want.sort_unstable();
        want.dedup();
        want.retain(|t| !plan.hot_out.iter().any(|o| o.0 == *t));
        let mut fresh: Vec<u32> = Vec::new();
        if !want.is_empty() {
            let runs = take_from(device, want.len() as u32, &crate::hotpages::heap_room, false, Where::CardOnly).unwrap_or_default();
            let mut next = want.iter();
            for run in &runs {
                for k in 0..run.tiles {
                    let Some(&tile) = next.next() else {
                        break;
                    };
                    let t = tile as usize;
                    let card = pack(run.place, run.first + k);
                    let Some(src) = placed(state.at[t]) else {
                        give_back(&[(run.place, run.first + k, 1)]);
                        continue;
                    };
                    state.hot[t] = card;
                    count_tile(self.class, true, true);
                    self.hot_count.fetch_add(1, Ordering::AcqRel);
                    HOT[0].fetch_add(1, Ordering::Relaxed);
                    HOT[1].fetch_add(1, Ordering::Relaxed);
                    plan.hot_in.push((tile, card));
                    let (a, b) = self.span(tile);
                    plan.hot_copies.push(HotCopy { dst: a as u64, src, src_offset: u64::from(unpack(state.at[t]).1) * TILE, len: (b - a) as u64 });
                    HOT[4].fetch_add((b - a) as u64, Ordering::Relaxed);
                    fresh.push(tile);
                }
            }
            HOT[5].fetch_add((want.len() - fresh.len()) as u64, Ordering::Relaxed);
        }
        let mut spans: Vec<(u32, usize, usize)> = Vec::new();
        for (from, to) in dirty {
            let to = to.min(self.size as usize);
            if from >= to {
                continue;
            }
            for tile in (from as u64 / TILE) as u32..=((to as u64 - 1) / TILE) as u32 {
                if state.hot.get(tile as usize).is_none_or(|&h| h == NOWHERE) || fresh.contains(&tile) {
                    continue;
                }
                let (a, b) = self.span(tile);
                let (pa, pb) = (from.max(a), to.min(b));
                match spans.iter_mut().rev().find(|s| s.0 == tile) {
                    Some(s) => {
                        s.1 = s.1.min(pa);
                        s.2 = s.2.max(pb);
                    }
                    None => spans.push((tile, pa, pb)),
                }
            }
        }
        for (tile, pa, pb) in spans {
            let t = tile as usize;
            let Some(src) = placed(state.at[t]) else {
                continue;
            };
            let a = (u64::from(tile) * TILE) as usize;
            plan.hot_copies.push(HotCopy {
                dst: pa as u64,
                src,
                src_offset: u64::from(unpack(state.at[t]).1) * TILE + (pa - a) as u64,
                len: (pb - pa) as u64,
            });
            HOT[3].fetch_add((pb - pa) as u64, Ordering::Relaxed);
        }
        HOT[6].fetch_add(plan.hot_copies.len() as u64, Ordering::Relaxed);
    }
}

fn regions(tiles: &[u32]) -> (Vec<D3D12_TILED_RESOURCE_COORDINATE>, Vec<D3D12_TILE_REGION_SIZE>) {
    let mut coordinates: Vec<D3D12_TILED_RESOURCE_COORDINATE> = Vec::new();
    let mut sizes: Vec<D3D12_TILE_REGION_SIZE> = Vec::new();
    for &tile in tiles {
        match (coordinates.last(), sizes.last_mut()) {
            (Some(c), Some(s)) if c.X + s.NumTiles == tile => s.NumTiles += 1,
            _ => {
                coordinates.push(D3D12_TILED_RESOURCE_COORDINATE { X: tile, Y: 0, Z: 0, Subresource: 0 });
                sizes.push(D3D12_TILE_REGION_SIZE { NumTiles: 1, ..Default::default() });
            }
        }
    }
    (coordinates, sizes)
}

impl Drop for Paged {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        let mut back = Vec::new();
        for &hot in &state.hot {
            if hot != NOWHERE {
                count_tile(self.class, true, false);
                back.push((unpack(hot).0, unpack(hot).1, 1));
                HOT[0].fetch_sub(1, Ordering::Relaxed);
                HOT[7].fetch_add(1, Ordering::Relaxed);
            }
        }
        for (tile, &at) in state.at.iter().enumerate() {
            if at == NOWHERE {
                continue;
            }
            count_tile(self.class, bit(&state.card, tile as u32), false);
            let (place, first) = unpack(at);
            back.push((place, first, 1));
        }
        give_back(&back);
        STATS[0].fetch_sub(1, Ordering::Relaxed);
        STATS[1].fetch_sub(self.size, Ordering::Relaxed);
        BY_CLASS[self.class][0].fetch_sub(1, Ordering::Relaxed);
        BY_CLASS[self.class][1].fetch_sub(self.size, Ordering::Relaxed);
    }
}

mod held {
    use super::Paged;
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
    use windows::core::{GUID, HRESULT, IUnknown, Interface};

    const KEY: GUID = GUID::from_u128(0x5d1c9b3e_70a4_4c62_9f1e_b8a2d4c6e013);

    #[repr(C)]
    struct Notice {
        methods: &'static [*const (); 3],
        references: AtomicU32,
        _paged: Arc<Paged>,
    }

    struct Methods([*const (); 3]);
    unsafe impl Sync for Methods {}
    static NOTICE: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            if out.is_null() {
                return HRESULT(0x8000_4003_u32 as i32);
            }
            if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
                add_ref(this);
                *out = this;
                return HRESULT(0);
            }
            *out = std::ptr::null_mut();
        }
        HRESULT(0x8000_4002_u32 as i32)
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe { (*this.cast::<Notice>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        unsafe {
            let left = (*this.cast::<Notice>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
            if left == 0 {
                drop(Box::from_raw(this.cast::<Notice>()));
            }
            left
        }
    }

    pub(super) fn hang(buffer: &ID3D12Resource, paged: Arc<Paged>) {
        let notice = Box::into_raw(Box::new(Notice { methods: &NOTICE.0, references: AtomicU32::new(1), _paged: paged }));
        unsafe {
            let notice = IUnknown::from_raw(notice.cast());
            let _ = buffer.SetPrivateDataInterface(&KEY, &notice);
        }
    }
}

#[cfg(test)]
pub(crate) fn make_on(device: &ID3D12Device, size: u64) -> Option<(ID3D12Resource, Arc<Paged>)> {
    make_as(device, size, Class::Refused)
}

pub(crate) fn make_as(device: &ID3D12Device, size: u64, class: Class) -> Option<(ID3D12Resource, Arc<Paged>)> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    if let Err(e) = unsafe { device.CreateReservedResource(&raw const desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) } {
        tracing::warn!(error = %e, size, "page buffers: no reserved buffer");
        return None;
    }
    let buffer = buffer?;
    let paged = Arc::new(Paged::new(size, class));
    STATS[8].fetch_add(1, Ordering::Relaxed);
    held::hang(&buffer, paged.clone());
    Some((buffer, paged))
}

static MADE: Mutex<Vec<(usize, Arc<Paged>)>> = Mutex::new(Vec::new());

pub(crate) fn make(size: u64, class: Class) -> Option<ID3D12Resource> {
    if !on() || size < floor() || (class != Class::Refused && !two()) {
        return None;
    }
    let host = crate::host::host()?;
    let Some(probe) = take(&host.device, 1, &card_room, false) else {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    give_back(&probe.iter().map(|r| (r.place, r.first, r.tiles)).collect::<Vec<_>>());
    let Some((buffer, paged)) = make_as(&host.device, size, class) else {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    MADE.lock().unwrap_or_else(|e| e.into_inner()).push((buffer.as_raw() as usize, paged));
    Some(buffer)
}

pub(crate) fn make_direct(size: u64) -> Option<ID3D12Resource> {
    if !three() || size < floor() {
        return None;
    }
    let host = crate::host::host()?;
    let (buffer, paged) = make_direct_on(&host.device, size)?;
    MADE.lock().unwrap_or_else(|e| e.into_inner()).push((buffer.as_raw() as usize, paged));
    Some(buffer)
}

pub(crate) fn make_direct_on(device: &ID3D12Device, size: u64) -> Option<(ID3D12Resource, Arc<Paged>)> {
    let Some(probe) = take_from(device, 1, &|| false, false, Where::Direct) else {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    give_back(&probe.iter().map(|r| (r.place, r.first, r.tiles)).collect::<Vec<_>>());
    let Some((buffer, paged)) = make_as(device, size, Class::Windows) else {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    {
        let mut state = paged.state.lock().unwrap_or_else(|e| e.into_inner());
        state.cpu = vec![0; paged.tiles as usize];
        if !paged.wrote.is_empty() {
            state.hot = vec![NOWHERE; paged.tiles as usize];
        }
    }
    paged.direct.store(true, Ordering::Release);
    Some((buffer, paged))
}

pub(crate) fn claim(buffer: &ID3D12Resource) -> Option<Arc<Paged>> {
    if !on() {
        return None;
    }
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let at = made.iter().position(|(raw, _)| *raw == buffer.as_raw() as usize)?;
    Some(made.swap_remove(at).1)
}

pub(crate) fn unmade(buffer: &ID3D12Resource) {
    let _ = claim(buffer);
}

pub(crate) fn mirror_spared(bytes: u64) {
    STATS[19].fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn line() -> String {
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    let mut out = format!(
        "page buffers: {} alive ({} made, {} left to the path of before), whole {} MB; tiles with memory {} MB on the card + {} MB in the PC's memory; \
         pool heaps {} MB on the card (at most {} MB) + {} MB in the PC's memory; tiles given for sent bytes {}, for declared card writes {}, \
         zero tiles left empty at a send {}, past the limits {}; UpdateTileMappings {} calls, {} us",
        s[0],
        s[8],
        s[9],
        s[1] >> 20,
        s[2] >> 20,
        s[3] >> 20,
        s[4] >> 20,
        card_most() >> 20,
        s[5] >> 20,
        s[10],
        s[11],
        s[12],
        s[13],
        s[6],
        s[7]
    );
    if mode() == 2 {
        out.push_str(&format!(
            "; mode 2: tiles unmapped again {} (zeros again) + {} (title memory freed), moved to the card {} ({} found no room), \
             waiting for the submissions in the air {}; mirror bytes left untouched as zeros {} MB",
            s[14],
            s[15],
            s[16],
            s[17],
            s[18],
            s[19] >> 20
        ));
    }
    if mode() >= 3 {
        out.push_str(&format!(
            "; mode 3: tiles given memory by refreshes written straight in {}, {} MB written straight in, {} tiles mapped for them, \
             windows that left the direct way (a shader write) {}, title memory freed under tiles that keep their memory {} MB",
            s[20],
            s[21] >> 20,
            s[22],
            s[23],
            s[24] >> 20
        ));
    }
    out
}

static LAST_LINE: Mutex<(u64, [u64; 26])> = Mutex::new((0, [0; 26]));

pub(crate) fn frame_line(frame: u64) -> String {
    let s: [u64; 26] = std::array::from_fn(|i| STATS[i].load(Ordering::Relaxed));
    let (frames, d) = {
        let mut last = LAST_LINE.lock().unwrap_or_else(|e| e.into_inner());
        let frames = frame.saturating_sub(last.0).max(1) as f64;
        let d: [u64; 26] = std::array::from_fn(|i| s[i].saturating_sub(last.1[i]));
        *last = (frame, s);
        (frames, d)
    };
    let mb = |b: u64| b as f64 / f64::from(1u32 << 20);
    let [windows, windows_whole, windows_card, windows_pc] = BY_CLASS[Class::Windows as usize].each_ref().map(|s| s.load(Ordering::Relaxed));
    let [_, refused_whole, refused_card, refused_pc] = BY_CLASS[Class::Refused as usize].each_ref().map(|s| s.load(Ordering::Relaxed));
    let whole_pc = windows_whole + refused_whole;
    let saved = whole_pc as i64 - s[5] as i64;
    format!(
        "page buffers per frame (LEILA_PAGE_BUFFERS={}, {frames:.0} frames): windows sent up {:.2} MB, written straight into tiles {:.2} MB; \
         tiles given memory {:.1}; UpdateTileMappings {:.1} calls, {:.2} ms. Now: windows {windows} buffers, whole {} MB, tiles in the PC's memory {} MB \
         ({:.0}% of whole) + {} MB on the card; copies the card had no room for whole {} MB, tiles in the PC's memory {} MB + {} MB on the card; \
         the pool's heaps in the PC's memory {} MB: commit saved against those buffers whole {} MB",
        mode(),
        mb(d[25]) / frames,
        mb(d[21]) / frames,
        (d[10] + d[11] + d[20]) as f64 / frames,
        d[6] as f64 / frames,
        d[7] as f64 / frames / 1000.0,
        windows_whole >> 20,
        windows_pc >> 20,
        if windows_whole == 0 { 0.0 } else { 100.0 * windows_pc as f64 / windows_whole as f64 },
        windows_card >> 20,
        refused_whole >> 20,
        refused_pc >> 20,
        refused_card >> 20,
        s[5] >> 20,
        saved / (1 << 20),
    )
}

pub(crate) fn class_line() -> String {
    let mut parts: Vec<String> = Vec::new();
    for (class, name) in CLASS_NAMES.iter().enumerate() {
        let [n, whole, card, pc] = BY_CLASS[class].each_ref().map(|s| s.load(Ordering::Relaxed));
        parts.push(format!("{name} {n} buffers, whole {} MB, mapped {} MB on the card + {} MB in the PC's memory", whole >> 20, card >> 20, pc >> 20));
    }
    format!("page buffers by class: {}", parts.join("; "))
}

#[cfg(test)]
pub(crate) fn test_card() -> Option<&'static crate::host::Host> {
    let Some((_, adapter, _)) = leila_shader::emit::host::hardware_adapter() else {
        eprintln!("not run: no hardware adapter");
        return None;
    };
    if adapter.contains("5070") || std::env::var_os("LEILA_ADAPTER").is_none() {
        eprintln!("not run: LEILA_ADAPTER must name a card other than the RTX 5070 (it is {adapter})");
        return None;
    }
    let host = crate::host::host()?;
    let (name, software) = host.adapter_name().unwrap_or_else(|| ("unknown".into(), true));
    eprintln!("adapter of the host: {name}");
    assert!(!software && !name.contains("5070"), "the host is on {name}, not the card LEILA_ADAPTER names");
    Some(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{compile, host, transition};
    use windows::core::s;

    #[test]
    fn zeros_sees_every_byte() {
        let mut bytes = vec![0u8; 70_000];
        assert!(zeros(&bytes));
        assert!(zeros(&bytes[3..65_539]));
        for at in [0, 1, 7, 8, 65_535, 69_999] {
            bytes[at] = 1;
            assert!(!zeros(&bytes), "byte {at}");
            bytes[at] = 0;
        }
        assert!(zeros(&[]));
    }

    #[test]
    fn seen_counts_tiles_that_held_something_and_tiles_declared() {
        let t = TILE as usize;
        let size = 3 * t + 100;
        let seen = Seen { size: size as u64, tiles: 4, holds: (0..1).map(|_| AtomicU64::new(0)).collect(), declared: (0..1).map(|_| AtomicU64::new(0)).collect() };
        let mut data = vec![0u8; size];
        unsafe { seen.sent(&[(0, size)], data.as_ptr()) };
        assert_eq!(seen.bytes(), [0, 0, 0]);
        data[t + 1] = 1;
        data[3 * t + 99] = 1;
        unsafe { seen.sent(&[(5, 10), (t, t + 4), (3 * t + 98, size)], data.as_ptr()) };
        assert_eq!(seen.bytes(), [2 * TILE, 0, 2 * TILE]);
        seen.declared(t + 10, 2 * t + 1);
        assert_eq!(seen.bytes(), [2 * TILE, 2 * TILE, 3 * TILE]);
        seen.declared(0, size + 500);
        assert_eq!(seen.bytes(), [2 * TILE, size as u64, size as u64]);
    }

    #[test]
    fn admit_gives_memory_only_to_tiles_that_hold_something() {
        let t = TILE as usize;
        let size = 4 * t + 1000;
        let paged = Paged::new(size as u64, Class::Refused);
        assert_eq!(paged.tiles, 5);
        let mut data = vec![0u8; size];
        let admit = |paged: &Paged, data: &[u8], ranges: &[(usize, usize)]| {
            let (out, plan) = unsafe { paged.admit_by(ranges, data.as_ptr(), false) };
            assert!(plan.unmap.is_empty() && plan.moves.is_empty(), "mode 1 never unmaps or moves");
            (out, plan.fresh)
        };
        assert_eq!(admit(&paged, &data, &[(0, size)]), (vec![], vec![]));
        data[t + 5] = 9;
        assert_eq!(admit(&paged, &data, &[(t + 4, t + 8)]), (vec![(t, 2 * t)], vec![1]));
        assert_eq!(admit(&paged, &data, &[(t + 4, t + 8)]), (vec![(t + 4, t + 8)], vec![]));
        data[t + 5] = 0;
        assert_eq!(admit(&paged, &data, &[(t + 4, t + 8)]), (vec![(t + 4, t + 8)], vec![]));
        data[2 * t + 100] = 1;
        assert_eq!(
            admit(&paged, &data, &[(10, 20), (30, 2 * t + 50)]),
            (vec![(t, 3 * t)], vec![2])
        );
        assert!(!paged.written());
        assert_eq!(paged.declare(4 * t + 10, 4 * t + 20), vec![(4 * t, size)]);
        assert!(paged.written());
        assert_eq!(paged.declare(4 * t + 10, 4 * t + 20), vec![]);
        assert_eq!(admit(&paged, &data, &[(4 * t, size)]), (vec![(4 * t, size)], vec![4]));
        assert_eq!(paged.declare(4 * t, size), vec![]);
        assert_eq!(paged.declare(2 * t + 5, 3 * t + 5), vec![(3 * t, 4 * t)]);
        assert_eq!(paged.bytes(), (3 * TILE, size as u64));
        let other = Paged::new(size as u64, Class::Refused);
        data.fill(0);
        data[5] = 1;
        assert_eq!(admit(&other, &data, &[(0, 8)]), (vec![(0, t)], vec![0]));
        assert_eq!(other.declare_by(2 * t, 2 * t + 4, true), vec![(t, size)]);
        assert_eq!(admit(&other, &data, &[(t, size)]), (vec![(t, size)], vec![1, 2, 3, 4]));
    }

    fn pretend_map(paged: &Paged, plan: &Plan, card: bool) {
        const NO_HEAP: usize = (1 << 22) - 1;
        let mut state = paged.state.lock().unwrap();
        for &(tile, at, was_card) in &plan.unmap {
            assert_eq!(state.at[tile as usize], NOWHERE, "admit took the tile's place");
            assert_ne!(at, NOWHERE);
            count_tile(paged.class, was_card, false);
        }
        for &tile in &plan.fresh {
            state.at[tile as usize] = pack(NO_HEAP, tile % HEAP_TILES);
            if card {
                set_bit(&mut state.card, tile);
            }
            count_tile(paged.class, card, true);
        }
        for &tile in &plan.moves {
            assert!(!bit(&state.card, tile));
            set_bit(&mut state.card, tile);
            count_tile(paged.class, false, false);
            count_tile(paged.class, true, true);
        }
    }

    #[test]
    fn mode_two_unmaps_zero_tiles_and_moves_unwritten_ones() {
        let t = TILE as usize;
        let size = 6 * t;
        let paged = Paged::new(size as u64, Class::Windows);
        let mut data = vec![0u8; size];
        let admit = |data: &[u8], ranges: &[(usize, usize)]| {
            unsafe { paged.admit_by(ranges, data.as_ptr(), true) }
        };
        for tile in [0, 1, 2, 4] {
            data[tile * t + 7] = 1;
        }
        let (out, plan) = admit(&data, &[(0, size)]);
        assert_eq!(out, vec![(0, 3 * t), (4 * t, 5 * t)]);
        assert_eq!(plan.fresh, vec![0, 1, 2, 4]);
        pretend_map(&paged, &plan, false);
        assert_eq!(paged.placed(), (0, 4));
        assert_eq!(paged.bytes().0, 4 * TILE);
        assert_eq!(paged.declare_by(2 * t + 8, 2 * t + 16, false), vec![]);
        data[t + 7] = 0;
        data[2 * t + 7] = 0;
        let (out, plan) = admit(&data, &[(t + 7, t + 8), (2 * t + 7, 2 * t + 8)]);
        assert_eq!(out, vec![(2 * t + 7, 2 * t + 8)]);
        assert_eq!(plan.fresh, vec![]);
        assert_eq!(plan.unmap.iter().map(|u| u.0).collect::<Vec<_>>(), vec![1]);
        pretend_map(&paged, &plan, false);
        assert_eq!(paged.bytes().0, 3 * TILE);
        let (out, plan) = admit(&data, &[(4 * t + 100, 4 * t + 200)]);
        assert_eq!((out, plan.is_empty()), (vec![(4 * t + 100, 4 * t + 200)], true));
        data[t + 9] = 3;
        let (out, plan) = admit(&data, &[(t + 9, t + 10)]);
        assert_eq!((out, plan.fresh.clone()), (vec![(t, 2 * t)], vec![1]));
        pretend_map(&paged, &plan, false);
        assert_eq!(paged.freed(0, 2 * t + t / 2), vec![(0, 2 * t)]);
        data[..2 * t].fill(0);
        let (out, plan) = admit(&data, &[(0, 2 * t)]);
        assert_eq!(out, vec![]);
        assert_eq!(plan.unmap.iter().map(|u| u.0).collect::<Vec<_>>(), vec![0, 1]);
        pretend_map(&paged, &plan, false);
        assert_eq!(paged.placed(), (0, 2));
        let (ranges, asked) = paged.want_card(16);
        assert_eq!((ranges, asked), (vec![(4 * t, 5 * t)], 1));
        assert_eq!(paged.want_card(16).1, 0);
        let (out, plan) = admit(&data, &[(4 * t, 5 * t)]);
        assert_eq!(out, vec![(4 * t, 5 * t)]);
        assert_eq!(plan.moves, vec![4]);
        pretend_map(&paged, &plan, false);
        assert_eq!(paged.placed(), (1, 1));
        assert_eq!(paged.want_card(16).1, 0);
        let (out, plan) = admit(&data, &[(4 * t + 7, 4 * t + 8)]);
        assert_eq!((out, plan.is_empty()), (vec![(4 * t + 7, 4 * t + 8)], true));
        data[4 * t + 7] = 0;
        let (out, plan) = admit(&data, &[(4 * t + 7, 4 * t + 8)]);
        assert_eq!(out, vec![]);
        assert_eq!(plan.unmap, vec![(4, pack((1 << 22) - 1, 4), true)]);
        pretend_map(&paged, &plan, false);
        assert_eq!(paged.placed(), (0, 1));
        assert_eq!(paged.bytes().0, TILE);
        let other = Paged::new(size as u64, Class::Windows);
        data.fill(0);
        data[7] = 1;
        let (_, plan) = unsafe { other.admit_by(&[(0, t)], data.as_ptr(), true) };
        pretend_map(&other, &plan, false);
        assert_eq!(other.want_card(4).1, 1);
        other.declare_by(0, 8, false);
        let (out, plan) = unsafe { other.admit_by(&[(0, 8)], data.as_ptr(), true) };
        assert_eq!((out, plan.is_empty()), (vec![(0, 8)], true));
        assert!(other.tile_written(0));
    }

    const READ: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), SRV(t1), UAV(u0), CBV(b1)"
cbuffer Part : register(b0) { uint count; uint step; };
struct Item { uint a; uint b; uint c; uint d; };
ByteAddressBuffer raw : register(t0);
StructuredBuffer<Item> items : register(t1);
RWByteAddressBuffer found : register(u0);
cbuffer Constants : register(b1) { uint4 constants[16]; };
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    for (uint i = 0; i < count; i++) {
        found.Store(i * 8u, raw.Load(i * step));
        found.Store(i * 8u + 4u, items[i * (step / 16u)].c);
    }
    found.Store(count * 8u, constants[0].x);
    found.Store(count * 8u + 4u, constants[15].w);
}
"#;

    const WRITE: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), UAV(u0)"
cbuffer Part : register(b0) { uint count; uint step; uint value; };
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    for (uint i = 0; i < count; i++) card.Store(i * step + 16u, value + i);
}
"#;

    const DRAW_VS: &str = r#"
#define RS "RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT)"
struct Out { float4 position : SV_Position; nointerpolation uint4 word : WORD; };
[RootSignature(RS)]
Out main(uint4 word : WORD, uint id : SV_VertexID) {
    Out o;
    o.position = float4((float(id) + 0.5) / 2.0 - 1.0, 0.0, 0.0, 1.0);
    o.word = word;
    return o;
}
"#;

    const DRAW_PS: &str = r#"
uint4 main(float4 position : SV_Position, nointerpolation uint4 word : WORD) : SV_Target { return word; }
"#;

    fn pass(device: &ID3D12Device, source: &str) -> (ID3D12RootSignature, ID3D12PipelineState) {
        let code = compile(source, s!("main"), s!("cs_5_1")).expect("the test's shader compiles");
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).expect("root signature");
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .expect("pipeline");
            (root, pso)
        }
    }

    fn word(at: usize) -> u32 {
        0x5000_0000 | (at as u32 / 4)
    }

    fn run(host: &crate::host::Host, list: &crate::host::HostList, step: &str) {
        unsafe { list.list.Close().expect("close") };
        host.execute_sync_internal(list);
        unsafe { host.device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("{step}: the device is gone ({e})")) };
        assert_eq!(host.log_messages(), None, "{step}");
        list.reset();
    }

    fn read_back(buffer: &ID3D12Resource, words: usize) -> Vec<u32> {
        unsafe {
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: words * 4 }), Some(&mut mapped)).expect("map");
            let out = std::slice::from_raw_parts(mapped.cast::<u32>(), words).to_vec();
            buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            out
        }
    }

    fn reserved_buffer(pc: bool) {
        let Some(host) = host() else {
            eprintln!("no host device; skipped");
            return;
        };
        let device = &host.device;
        let tier = tier(device);
        let (adapter, software) = host.adapter_name().unwrap_or_else(|| ("unknown".into(), false));
        assert!(!software, "the host is on a software adapter; this test is for the card");
        eprintln!("adapter {adapter}: tiled resources tier {tier}; tiles in {}", if pc { "the PC's memory" } else { "the card's memory" });
        assert!(tier >= 2, "the adapter has tiled resources tier {tier}; tier 2 is needed (zeros from tiles without memory)");
        let t = TILE as usize;
        const TILES: usize = 8;
        let size = TILES * t;
        let (buffer, paged) = make_on(device, size as u64).expect("a reserved buffer");
        let room: &dyn Fn() -> bool = &|| true;
        let give = |tiles: &[u32]| {
            for &tile in tiles {
                let runs = take_from(device, 1, room, false, if pc { Where::PcOnly } else { Where::Any }).expect("a tile of the pool");
                assert_eq!(runs.len(), 1);
                assert_eq!(runs[0].card, !pc, "where the tile lies");
                let at = D3D12_TILED_RESOURCE_COORDINATE { X: tile, Y: 0, Z: 0, Subresource: 0 };
                let region = D3D12_TILE_REGION_SIZE { NumTiles: 1, ..Default::default() };
                unsafe {
                    host.queue().UpdateTileMappings(
                        &buffer,
                        1,
                        Some(&raw const at),
                        Some(&raw const region),
                        &runs[0].heap,
                        1,
                        Some(&D3D12_TILE_RANGE_FLAG_NONE),
                        Some(&runs[0].first),
                        Some(&runs[0].tiles),
                        D3D12_TILE_MAPPING_FLAG_NONE,
                    );
                }
                let mut state = paged.state.lock().unwrap();
                set_bit(&mut state.mapped, tile);
                state.at[tile as usize] = pack(runs[0].place, runs[0].first);
                if runs[0].card {
                    set_bit(&mut state.card, tile);
                }
                count_tile(paged.class, runs[0].card, true);
            }
        };
        let (upload, data) = host.upload_buffer(size as u64).expect("upload memory");
        unsafe {
            for at in (0..size).step_by(4) {
                data.add(at).cast::<u32>().write(word(at));
            }
        }
        let found = host.uav_buffer(1 << 16).expect("a buffer for what the shader read");
        let back = host.read_back_buffer((size as u64).max(1 << 16)).expect("read-back memory");
        let (read_root, read_pso) = pass(device, READ);
        let (write_root, write_pso) = pass(device, WRITE);
        let list = host.new_list().expect("a list");
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        assert_ne!(gpu, 0, "a reserved buffer has an address on the card");
        let send = |tiles: &[usize]| unsafe {
            list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
            for &tile in tiles {
                list.list.CopyBufferRegion(&buffer, (tile * t) as u64, &upload, (tile * t) as u64, TILE);
            }
            list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
        };
        let look = |constants: usize, step: &str| -> (Vec<u32>, Vec<u32>, [u32; 2]) {
            unsafe {
                list.list.ResourceBarrier(&[
                    transition(&buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER),
                    transition(&found, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ]);
                list.list.SetComputeRootSignature(&read_root);
                list.list.SetPipelineState(&read_pso);
                let constants_of = [TILES as u32, TILE as u32];
                list.list.SetComputeRoot32BitConstants(0, 2, constants_of.as_ptr().cast(), 0);
                list.list.SetComputeRootShaderResourceView(1, gpu + 256);
                list.list.SetComputeRootShaderResourceView(2, gpu + 256);
                list.list.SetComputeRootUnorderedAccessView(3, found.GetGPUVirtualAddress());
                list.list.SetComputeRootConstantBufferView(4, gpu + (constants * t) as u64 + 512);
                list.list.Dispatch(1, 1, 1);
                list.list.ResourceBarrier(&[
                    transition(&buffer, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_STATE_COMMON),
                    transition(&found, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ]);
                list.list.CopyBufferRegion(&back, 0, &found, 0, 4096);
                list.list.ResourceBarrier(&[transition(&found, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
            }
            run(host, &list, step);
            let words = read_back(&back, 2 * TILES + 2);
            ((0..TILES).map(|i| words[2 * i]).collect(), (0..TILES).map(|i| words[2 * i + 1]).collect(), [words[2 * TILES], words[2 * TILES + 1]])
        };
        let raw = |i: usize| word(i * t + 256);
        let item = |i: usize| word(i * t + 256 + 8);
        let constant = |i: usize| [word(i * t + 512), word(i * t + 512 + 252)];
        let expect = |mapped: &[usize], constants: usize, step: &str| {
            let (got_raw, got_items, got_constants) = look(constants, step);
            let has = |i: usize| mapped.contains(&i);
            let want_raw: Vec<u32> = (0..TILES).map(|i| if has(i) { raw(i) } else { 0 }).collect();
            let want_items: Vec<u32> = (0..TILES).map(|i| if has(i) { item(i) } else { 0 }).collect();
            assert_eq!(got_raw, want_raw, "{step}: raw view");
            assert_eq!(got_items, want_items, "{step}: structured view");
            assert_eq!(got_constants, if has(constants) { constant(constants) } else { [0, 0] }, "{step}: constant buffer view at tile {constants}");
        };
        let whole = |step: &str| -> Vec<u32> {
            unsafe {
                list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.list.CopyBufferRegion(&back, 0, &buffer, 0, size as u64);
                list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
            }
            run(host, &list, step);
            read_back(&back, size / 4)
        };
        let expect_whole = |mapped: &[usize], step: &str, other: &dyn Fn(usize) -> Option<u32>| {
            let got = whole(step);
            for at in (0..size).step_by(4) {
                let want = other(at).unwrap_or(if mapped.contains(&(at / t)) { word(at) } else { 0 });
                assert_eq!(got[at / 4], want, "{step}: the copy out, offset {at:#x} (tile {})", at / t);
            }
        };

        expect(&[], 0, "no tile has memory");
        expect_whole(&[], "no tile has memory", &|_| None);

        give(&[1, 5]);
        send(&[1, 3, 5]);
        expect(&[1, 5], 1, "tiles 1 and 5 have memory");
        expect(&[1, 5], 3, "tiles 1 and 5 have memory, constants at a tile without");
        expect_whole(&[1, 5], "tiles 1 and 5 have memory", &|_| None);

        give(&[3, 6]);
        send(&[3, 6]);
        expect(&[1, 3, 5, 6], 6, "tiles 3 and 6 given later");
        expect_whole(&[1, 3, 5, 6], "tiles 3 and 6 given later", &|_| None);

        give(&[0]);
        let (got_raw, ..) = look(1, "tile 0 given, not written");
        assert_eq!(&got_raw[1..], &(1..TILES).map(|i| if [1, 3, 5, 6].contains(&i) { raw(i) } else { 0 }).collect::<Vec<_>>()[..], "the others after tile 0 was given");
        send(&[0]);
        expect(&[0, 1, 3, 5, 6], 0, "tile 0 written");

        unsafe {
            list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.list.SetComputeRootSignature(&write_root);
            list.list.SetPipelineState(&write_pso);
            let constants = [TILES as u32, TILE as u32, 0xabc0_0000u32];
            list.list.SetComputeRoot32BitConstants(0, 3, constants.as_ptr().cast(), 0);
            list.list.SetComputeRootUnorderedAccessView(1, gpu);
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
        }
        run(host, &list, "a shader's stores");
        let mapped = [0, 1, 3, 5, 6];
        expect_whole(&mapped, "after a shader's stores", &|at| (at % t == 16 && mapped.contains(&(at / t))).then(|| 0xabc0_0000 + (at / t) as u32));

        vertices_and_indices(host, &buffer, &upload, &back, &list);

        drop(list);
        let (given, all) = paged.bytes();
        let _ = (given, all);
        eprintln!("{}", line());
    }

    fn vertices_and_indices(host: &crate::host::Host, buffer: &ID3D12Resource, upload: &ID3D12Resource, back: &ID3D12Resource, list: &crate::host::HostList) {
        use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_POINTLIST;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let device = &host.device;
        let t = TILE as usize;
        let vs = compile(DRAW_VS, s!("main"), s!("vs_5_1")).expect("vertex shader");
        let ps = compile(DRAW_PS, s!("main"), s!("ps_5_1")).expect("pixel shader");
        let layout = [D3D12_INPUT_ELEMENT_DESC {
            SemanticName: s!("WORD"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32B32A32_UINT,
            InputSlot: 0,
            AlignedByteOffset: 0,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        }];
        let (root, pso, target, heap) = unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &vs).expect("root signature");
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
                SampleMask: u32::MAX,
                InputLayout: D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: layout.as_ptr(), NumElements: 1 },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            desc.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
            desc.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
            desc.RasterizerState.DepthClipEnable = true.into();
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 15;
            desc.RTVFormats[0] = DXGI_FORMAT_R32G32B32A32_UINT;
            let pso: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc).expect("pipeline");
            let target_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 4,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G32B32A32_UINT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut target: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &target_desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    None,
                    &mut target,
                )
                .expect("a target");
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() })
                .expect("a view heap");
            (root, pso, target.unwrap(), heap)
        };
        let (indices, indices_data) = host.upload_buffer(16).expect("upload memory");
        unsafe { indices_data.cast::<[u32; 4]>().write([0, 1, 2, 3]) };
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32B32A32_UINT, Width: 4, Height: 1, Depth: 1, RowPitch: 256 },
        };
        let with = |tile: usize| -> Vec<u32> { (0..16).map(|i| word(tile * t + 8192 + i * 4)).collect() };
        let cases: [(usize, usize, Vec<u32>, &str); 3] = [
            (1, 1, with(1), "vertices and indices from a tile with memory"),
            (2, 1, vec![0; 16], "vertices from a tile without memory"),
            (1, 2, { let mut w = vec![0; 16]; w[..4].copy_from_slice(&with(1)[..4]); w }, "indices from a tile without memory"),
        ];
        for (vertex_tile, index_tile, want, step) in cases {
            unsafe {
                let view = heap.GetCPUDescriptorHandleForHeapStart();
                device.CreateRenderTargetView(&target, None, view);
                list.list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.list.CopyBufferRegion(buffer, (t + 4096) as u64, &indices, 0, 16);
                list.list.CopyBufferRegion(buffer, (2 * t + 4096) as u64, &indices, 0, 16);
                list.list.CopyBufferRegion(buffer, (2 * t + 8192) as u64, upload, (t + 8192) as u64, 64);
                list.list.ResourceBarrier(&[transition(
                    buffer,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_INDEX_BUFFER,
                )]);
                list.list.SetGraphicsRootSignature(&root);
                list.list.SetPipelineState(&pso);
                list.list.OMSetRenderTargets(1, Some(&view), false, None);
                list.list.ClearRenderTargetView(view, &[0.0; 4], None);
                list.list.RSSetViewports(&[D3D12_VIEWPORT { Width: 4.0, Height: 1.0, MaxDepth: 1.0, ..Default::default() }]);
                list.list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: 4, bottom: 1 }]);
                list.list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_POINTLIST);
                list.list.IASetVertexBuffers(
                    0,
                    Some(&[D3D12_VERTEX_BUFFER_VIEW { BufferLocation: gpu + (vertex_tile * t + 8192) as u64, SizeInBytes: 64, StrideInBytes: 16 }]),
                );
                list.list.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: gpu + (index_tile * t + 4096) as u64,
                    SizeInBytes: 16,
                    Format: DXGI_FORMAT_R32_UINT,
                }));
                list.list.DrawIndexedInstanced(4, 1, 0, 0, 0);
                list.list.ResourceBarrier(&[
                    transition(buffer, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON),
                    transition(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ]);
                list.list.CopyTextureRegion(
                    &D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(back),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                    },
                    0,
                    0,
                    0,
                    &D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&target),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    },
                    None,
                );
                list.list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            }
            run(host, list, step);
            assert_eq!(read_back(back, 16), want, "{step}");
        }
    }

    #[test]
    #[ignore = "on the adapter: run it by name with --ignored --nocapture"]
    fn a_reserved_buffer_reads_zeros_where_it_has_no_memory() {
        reserved_buffer(false);
    }

    #[test]
    #[ignore = "on the adapter: run it by name with --ignored --nocapture"]
    fn a_reserved_buffer_with_tiles_in_pc_memory() {
        reserved_buffer(true);
    }

    #[test]
    #[ignore = "on the adapter: run it by name with --ignored --nocapture"]
    fn map_gives_many_tiles_in_one_go() {
        let Some(host) = host() else {
            return;
        };
        if tier(&host.device) < 2 {
            return;
        }
        let t = TILE as usize;
        const TILES: usize = 40;
        let size = TILES * t - 300;
        let (buffer, paged) = make_on(&host.device, size as u64).expect("a reserved buffer");
        let neighbours: Vec<_> = (0..3)
            .map(|_| {
                let (other, other_paged) = make_on(&host.device, 16 * TILE).expect("a neighbour");
                assert!(other_paged.map(host.queue(), &host.device, &other, &Plan { fresh: vec![0, 2, 4], ..Default::default() }));
                (other, other_paged)
            })
            .collect();
        let (upload, data) = host.upload_buffer((TILES * t) as u64).expect("upload memory");
        let cpu = unsafe { std::slice::from_raw_parts_mut(data, size) };
        cpu.fill(0);
        let holding = [0usize, 1, 2, 7, 8, 20, 21, 22, 23, 39];
        for &tile in &holding {
            for at in (tile * t..((tile + 1) * t).min(size)).step_by(4096) {
                cpu[at..at + 4].copy_from_slice(&word(at).to_le_bytes());
            }
        }
        let (ranges, plan) = unsafe { paged.admit_by(&[(0, size)], cpu.as_ptr(), false) };
        let fresh = plan.fresh.clone();
        assert_eq!(fresh, holding.iter().map(|&t| t as u32).collect::<Vec<_>>());
        assert_eq!(ranges, vec![(0, 3 * t), (7 * t, 9 * t), (20 * t, 24 * t), (39 * t, size)]);
        let mut neighbours = neighbours;
        let kept = neighbours.remove(1);
        drop(neighbours);
        assert!(paged.map(host.queue(), &host.device, &buffer, &plan));
        let (on_card, in_pc) = paged.placed();
        eprintln!("the buffer's {} tiles: {on_card} on the card, {in_pc} in the PC's memory", fresh.len());
        let back = host.read_back_buffer((TILES * t) as u64).expect("read-back memory");
        let list = host.new_list().expect("a list");
        unsafe {
            list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
            for &(a, b) in &ranges {
                list.list.CopyBufferRegion(&buffer, a as u64, &upload, a as u64, (b - a) as u64);
            }
            list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.list.CopyBufferRegion(&back, 0, &buffer, 0, size as u64);
            list.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        }
        run(host, &list, "many tiles in one go");
        unsafe {
            let mut mapped = std::ptr::null_mut();
            back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: size }), Some(&mut mapped)).expect("map");
            let got = std::slice::from_raw_parts(mapped.cast::<u8>(), size);
            assert!(got == &cpu[..], "the card's side is the CPU's side, byte for byte");
            back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        assert_eq!(paged.bytes(), (holding.len() as u64 * TILE, size as u64));
        drop(kept);
        eprintln!("{}", line());
    }
    #[test]
    fn mode_three_counts_freed_bytes_and_hands_out_pending_tiles_once() {
        let t = TILE as usize;
        let paged = Paged::new((4 * t - 100) as u64, Class::Windows);
        paged.state.lock().unwrap().cpu = vec![0; 4];
        paged.direct.store(true, Ordering::Release);
        assert!(paged.is_direct());
        {
            let mut state = paged.state.lock().unwrap();
            for tile in [1u32, 3] {
                state.at[tile as usize] = pack(0, tile);
                state.cpu[tile as usize] = 0x1000 * (tile as usize + 1);
                set_bit(&mut state.mapped, tile);
            }
            state.pending.extend([3, 1, 3]);
        }
        assert_eq!(paged.freed_kept(0, 2 * t), t as u64);
        assert_eq!(paged.freed_kept(t + 100, 2 * t + 5), (t - 100) as u64);
        assert_eq!(paged.freed_kept(2 * t, 4 * t), (t - 100) as u64);
        assert_eq!(paged.freed_kept(5, 5), 0);
        assert_eq!(paged.take_pending(), vec![1, 3]);
        assert_eq!(paged.take_pending(), Vec::<u32>::new());
        let left = STATS[23].load(Ordering::Relaxed);
        assert!(paged.end_direct());
        assert!(!paged.end_direct());
        assert!(!paged.is_direct());
        assert_eq!(STATS[23].load(Ordering::Relaxed), left + 1);
        let mut state = paged.state.lock().unwrap();
        state.at.fill(NOWHERE);
        state.mapped.fill(0);
    }

    const COPY_CS: &str = r#"
#define RS "RootConstants(num32BitConstants=1, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint quads; };
ByteAddressBuffer from : register(t0);
RWByteAddressBuffer to : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x < quads) to.Store4(id.x * 16u, from.Load4(id.x * 16u));
}
"#;

    const SUM_CS: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint quads; uint threads; };
ByteAddressBuffer from : register(t0);
RWByteAddressBuffer to : register(u0);
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint4 sum = 0;
    for (uint i = id.x; i < quads; i += threads) sum += from.Load4(i * 16u);
    to.Store(id.x * 4u, sum.x ^ sum.y ^ sum.z ^ sum.w);
}
"#;

    #[test]
    #[ignore = "on the card LEILA_ADAPTER names (not the RTX 5070): run it by name with --ignored --nocapture"]
    fn a_placed_buffer_and_a_reserved_one_share_pc_tiles() {
        let Some(host) = test_card() else {
            return;
        };
        let device = &host.device;
        assert!(tier(device) >= 2, "tiled resources tier 2 is needed");
        let t = TILE as usize;
        const TILES: usize = 8;
        let size = TILES * t - 1024;
        let (other, other_paged) = make_direct_on(device, (3 * t) as u64).expect("a neighbour");
        let other_title = vec![0xeeu8; 3 * t];
        assert_eq!(other_paged.write_direct(device, 0, 3 * t, other_title.as_ptr() as usize), Some(3));
        assert!(other_paged.map(host.queue(), device, &other, &Plan { direct: other_paged.take_pending(), ..Default::default() }));
        let (buffer, paged) = make_direct_on(device, size as u64).expect("a reserved buffer written straight in");
        let mut title = vec![0u8; size];
        let base = title.as_ptr() as usize;
        let out = host.uav_buffer(size as u64).expect("what the shader read");
        let back = host.read_back_buffer(size as u64).expect("read-back memory");
        let (root, pso) = pass(device, COPY_CS);
        let list = host.new_list().expect("a list");
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mapped_tiles = || STATS[22].load(Ordering::Relaxed);
        let look = |step: &str| -> Vec<u8> {
            unsafe {
                list.list.ResourceBarrier(&[transition(&out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                list.list.SetComputeRootSignature(&root);
                list.list.SetPipelineState(&pso);
                let quads = (size / 16) as u32;
                list.list.SetComputeRoot32BitConstants(0, 1, (&raw const quads).cast(), 0);
                list.list.SetComputeRootShaderResourceView(1, gpu);
                list.list.SetComputeRootUnorderedAccessView(2, out.GetGPUVirtualAddress());
                list.list.Dispatch(quads.div_ceil(64), 1, 1);
                list.list.ResourceBarrier(&[transition(&out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.list.CopyBufferRegion(&back, 0, &out, 0, size as u64);
                list.list.ResourceBarrier(&[transition(&out, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
            }
            run(host, &list, step);
            unsafe {
                let mut mapped = std::ptr::null_mut();
                back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: size }), Some(&mut mapped)).expect("map");
                let got = std::slice::from_raw_parts(mapped.cast::<u8>(), size).to_vec();
                back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                got
            }
        };
        let write = |title: &[u8], from: usize, to: usize| -> u32 {
            assert_eq!(title.as_ptr() as usize, base);
            let given = paged.write_direct(device, from, to, base).expect("written straight in");
            let pending = paged.take_pending();
            assert_eq!(pending.len() as u32, given);
            if !pending.is_empty() {
                assert!(paged.map(host.queue(), device, &buffer, &Plan { direct: pending, ..Default::default() }));
            }
            given
        };
        let same = |got: &[u8], title: &[u8], step: &str| {
            if let Some(at) = got.iter().zip(title).position(|(a, b)| a != b) {
                panic!("{step}: offset {at:#x} (tile {}): the shader read {:#04x}, title memory holds {:#04x}", at / t, got[at], title[at]);
            }
        };

        let calls = mapped_tiles();
        assert_eq!(write(&title, 0, size), 0, "a range of zeros takes no tile");
        same(&look("nothing written"), &title, "nothing written");
        assert_eq!(mapped_tiles(), calls);

        for (tile, at) in [(1usize, 100usize), (4, 0), (7, t - 1024 - 8)] {
            for k in 0..8 {
                title[tile * t + at + k] = (tile * 16 + k + 1) as u8;
            }
        }
        assert_eq!(write(&title, 0, size), 3);
        same(&look("tiles 1, 4 and 7"), &title, "tiles 1, 4 and 7");
        let state_at: Vec<u32> = paged.state.lock().unwrap().at.clone();
        for tile in [1usize, 4, 7] {
            let (_, in_heap) = unpack(state_at[tile]);
            eprintln!("buffer tile {tile} lies at heap tile {in_heap}");
        }
        assert!([1usize, 4, 7].iter().any(|&tile| unpack(state_at[tile]).1 as usize != tile), "the mapping is not the identity");
        assert_eq!(paged.bytes().0, 3 * TILE);

        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut given_total = 3;
        for round in 0..40 {
            let mut tiles = vec![1usize, 4, 7];
            if round % 5 == 4 {
                let free: Vec<usize> = (0..TILES).filter(|i| state_at[*i] == NOWHERE && !tiles.contains(i) && paged.state.lock().unwrap().cpu[*i] == 0).collect();
                if let Some(&tile) = free.first() {
                    tiles.push(tile);
                }
            }
            let mut ranges = Vec::new();
            for &tile in &tiles {
                let (a, b) = paged.span(tile as u32);
                let at = a + (next() as usize % (b - a - 64));
                let len = 1 + next() as usize % 64;
                for k in 0..len {
                    title[at + k] = (next() as u8) | 1;
                }
                ranges.push((at, at + len));
            }
            let calls = mapped_tiles();
            let mut given = 0;
            for (a, b) in ranges {
                given += write(&title, a, b);
            }
            given_total += given;
            same(&look(&format!("round {round}")), &title, &format!("round {round}"));
            if given == 0 {
                assert_eq!(mapped_tiles(), calls, "round {round}: nothing mapped when no tile was given");
            }
        }
        assert_eq!(paged.bytes().0, u64::from(given_total) * TILE);
        drop(list);
        eprintln!("{}", line());
        eprintln!("{}", frame_line(0));
        drop((buffer, paged, other, other_paged, other_title));
    }

    fn read_speed(host: &crate::host::Host, buffer: &ID3D12Resource, bytes: u64, root: &ID3D12RootSignature, pso: &ID3D12PipelineState, out: &ID3D12Resource, step: &str) -> f64 {
        let list = host.new_list().expect("a list");
        const GROUPS: u32 = 2048;
        let record = |passes: u32| {
            unsafe {
                list.list.ResourceBarrier(&[transition(out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                list.list.SetComputeRootSignature(root);
                list.list.SetPipelineState(pso);
                let constants = [(bytes / 16) as u32, GROUPS * 256];
                list.list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                list.list.SetComputeRootShaderResourceView(1, buffer.GetGPUVirtualAddress());
                list.list.SetComputeRootUnorderedAccessView(2, out.GetGPUVirtualAddress());
                for _ in 0..passes {
                    list.list.Dispatch(GROUPS, 1, 1);
                    list.list.ResourceBarrier(&[crate::host::uav_barrier(out)]);
                }
                list.list.ResourceBarrier(&[transition(out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
            }
        };
        record(1);
        run(host, &list, step);
        const PASSES: u32 = 8;
        record(PASSES);
        let began = std::time::Instant::now();
        run(host, &list, step);
        let seconds = began.elapsed().as_secs_f64();
        let speed = (bytes * u64::from(PASSES)) as f64 / seconds / 1e9;
        eprintln!("{step}: {speed:.1} GB/s ({:.1} ms for {PASSES} passes over {} MiB)", seconds * 1e3, bytes >> 20);
        speed
    }

    fn map_in_order(host: &crate::host::Host, buffer: &ID3D12Resource, runs: &[Run], order: &[usize]) {
        let tiles: Vec<(&ID3D12Heap, u32)> = runs.iter().flat_map(|r| (0..r.tiles).map(move |k| (&r.heap, r.first + k))).collect();
        for (i, &from) in order.iter().enumerate() {
            let (heap, in_heap) = tiles[from];
            let at = D3D12_TILED_RESOURCE_COORDINATE { X: i as u32, Y: 0, Z: 0, Subresource: 0 };
            let region = D3D12_TILE_REGION_SIZE { NumTiles: 1, ..Default::default() };
            unsafe {
                host.queue().UpdateTileMappings(buffer, 1, Some(&raw const at), Some(&raw const region), heap, 1, Some(&D3D12_TILE_RANGE_FLAG_NONE), Some(&raw const in_heap), Some(&1), D3D12_TILE_MAPPING_FLAG_NONE);
            }
        }
    }

    #[test]
    #[ignore = "on the card LEILA_ADAPTER names (not the RTX 5070): run it by name with --ignored --nocapture"]
    fn reads_of_pc_tiles_through_a_reserved_buffer_against_a_committed_buffer() {
        let Some(host) = test_card() else {
            return;
        };
        let device = &host.device;
        assert!(tier(device) >= 2, "tiled resources tier 2 is needed");
        const BYTES: u64 = 256 << 20;
        let tiles = (BYTES / TILE) as u32;
        let (root, pso) = pass(device, SUM_CS);
        let out = host.uav_buffer(2048 * 256 * 4).expect("a buffer for the sums");
        let committed = {
            let (buffer, data) = host.shared_buffer_own(BYTES).expect("a committed buffer in the PC's memory");
            unsafe { std::ptr::write_bytes(data, 1, BYTES as usize) };
            let speed = read_speed(host, &buffer, BYTES, &root, &pso, &out, "committed in the PC's memory (CUSTOM, write-back, L0)");
            drop(buffer);
            speed
        };
        let reserved = |place: Where, shuffle: bool, step: &str| -> f64 {
            let (buffer, paged) = make_on(device, BYTES).expect("a reserved buffer");
            let runs = take_from(device, tiles, &|| true, false, place).expect("tiles of the pool");
            let got: u32 = runs.iter().map(|r| r.tiles).sum();
            assert_eq!(got, tiles, "{step}: tiles");
            assert!(runs.iter().all(|r| r.card == (place == Where::CardOnly)), "{step}: where the tiles lie");
            let mut order: Vec<usize> = (0..tiles as usize).collect();
            if shuffle {
                let mut rng = 0x9e37_79b9_7f4a_7c15u64;
                for i in (1..order.len()).rev() {
                    rng ^= rng << 13;
                    rng ^= rng >> 7;
                    rng ^= rng << 17;
                    order.swap(i, rng as usize % (i + 1));
                }
            }
            map_in_order(host, &buffer, &runs, &order);
            let speed = read_speed(host, &buffer, BYTES, &root, &pso, &out, step);
            drop((buffer, paged));
            give_back(&runs.iter().map(|r| (r.place, r.first, r.tiles)).collect::<Vec<_>>());
            speed
        };
        let pc = reserved(Where::Direct, false, "reserved over tiles in the PC's memory, in order");
        let shuffled = reserved(Where::Direct, true, "reserved over tiles in the PC's memory, shuffled");
        let card = reserved(Where::CardOnly, false, "reserved over tiles on the card");
        eprintln!("PC tiles / committed: {:.2} in order, {:.2} shuffled; card tiles / committed: {:.1}", pc / committed, shuffled / committed, card / committed);
        assert!(pc >= 0.7 * committed, "PC tiles through a reserved buffer read at {pc:.1} GB/s, a committed buffer at {committed:.1}");
    }
}
