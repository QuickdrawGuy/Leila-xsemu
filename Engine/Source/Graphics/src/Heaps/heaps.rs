use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

fn heap_retry() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_HEAP_RETRY"))
}

const HEAP: u64 = 128 << 20;
const SMALL_CARD_HEAP: u64 = 32 << 20;
const LOW_VRAM_CARD_HEAP: u64 = 64 << 20;
const MOST: u64 = 32 << 20;

#[inline]
const fn heap_size_for(kind: Kind, physical: u64, low_vram_alloc: bool) -> u64 {
    if matches!(kind, Kind::Card) && low_vram_alloc && physical > 0 {
        if physical < (7 << 30) {
            SMALL_CARD_HEAP
        } else if physical < (10 << 30) {
            LOW_VRAM_CARD_HEAP
        } else {
            HEAP
        }
    } else {
        HEAP
    }
}

fn card_physical_vram() -> u64 {
    static PHYSICAL: AtomicU64 = AtomicU64::new(0);
    let known = PHYSICAL.load(Ordering::Relaxed);
    if known != 0 {
        return known;
    }
    let bytes = crate::host::host_if_initialized().map_or(0, |h| h.adapter_memory());
    if bytes != 0 {
        PHYSICAL.store(bytes, Ordering::Relaxed);
    }
    bytes
}

fn heap_mb_from(value: Option<&str>) -> Option<u64> {
    value.and_then(|v| v.trim().parse::<u64>().ok()).map(|mb| mb.clamp(MOST >> 20, 256) << 20)
}

fn heap_bytes_from(value: Option<&str>) -> u64 {
    heap_mb_from(value).unwrap_or(128 << 20)
}

fn heap_mb_override() -> Option<u64> {
    static OVERRIDE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let value = std::env::var("LEILA_HEAP_MB").ok();
        let bytes = heap_bytes_from(value.as_deref());
        if heap_mb_from(value.as_deref()).is_some() {
            tracing::info!(mb = bytes >> 20, "placed buffers: heaps of this many MB (LEILA_HEAP_MB)");
            Some(bytes)
        } else {
            None
        }
    })
}

fn pc_heaps_small() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_PC_HEAPS_SMALL"))
}

fn pc_heap_size(kind: Kind, size: u64, small: bool) -> u64 {
    if small && matches!(kind, Kind::Upload | Kind::ReadBack | Kind::Shared) { size.min(MOST) } else { size }
}

fn heap_bytes_for(kind: Kind) -> u64 {
    if let Some(bytes) = heap_mb_override() {
        return bytes;
    }
    let physical = if kind == Kind::Card { card_physical_vram() } else { 0 };
    pc_heap_size(kind, heap_size_for(kind, physical, crate::perf_flags::low_vram_alloc()), pc_heaps_small())
}

fn most_bytes_for(kind: Kind, card_heap: u64) -> u64 {
    if kind == Kind::Card { (card_heap / 2).min(MOST) } else { MOST }
}

fn most_bytes(kind: Kind) -> u64 {
    most_bytes_for(kind, heap_bytes_for(Kind::Card))
}

const ZEROED_HEAP: u64 = 16 << 20;

const ZEROED_MOST: u64 = 512 << 10;

fn heap_size(kind: Kind) -> u64 {
    if kind == Kind::Zeroed { ZEROED_HEAP } else { heap_bytes_for(kind) }
}

fn card_split_asked(value: Option<&str>) -> bool {
    let said = value.unwrap_or("").trim().to_ascii_lowercase();
    matches!(said.as_str(), "1" | "on" | "true" | "yes")
}

fn zeroed_asked(value: Option<&str>) -> bool {
    let said = value.unwrap_or("").trim().to_ascii_lowercase();
    matches!(said.as_str(), "1" | "on" | "true" | "yes")
}

fn new_heap_size(kind: Kind, len: u64) -> u64 {
    if kind.on_card_only() && crate::cardpack::buffers() {
        return crate::cardpack::class(kind, len, matches!(kind, Kind::Chunk | Kind::SmallChunk)).1;
    }
    let size = heap_size(kind);
    if kind.on_card_only() { crate::cardroom::buffer_heap(size, card_physical_vram()) } else { size }
}

fn piece_len_for(size: u64, most: u64) -> Option<u64> {
    let len = size.max(1).next_multiple_of(STEP);
    (len <= most).then_some(len)
}

#[cfg(test)]
fn piece_len(size: u64) -> Option<u64> {
    piece_len_for(size, MOST)
}
const STEP: u64 = 64 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    Card = 0,
    Upload = 1,
    ReadBack = 2,
    Shared = 3,
    Zeroed = 4,
    Brief = 5,
    Chunk = 6,
    SmallChunk = 7,
    Tiny = 8,
    Small = 9,
    Middle = 10,
}

const KINDS: usize = 11;
const KIND_OF: [Kind; KINDS] = [
    Kind::Card,
    Kind::Upload,
    Kind::ReadBack,
    Kind::Shared,
    Kind::Zeroed,
    Kind::Brief,
    Kind::Chunk,
    Kind::SmallChunk,
    Kind::Tiny,
    Kind::Small,
    Kind::Middle,
];

impl Kind {
    fn place(self) -> crate::hostmem::Place {
        match self {
            Kind::Upload | Kind::ReadBack | Kind::Shared => crate::hostmem::Place::Pc,
            _ => crate::hostmem::Place::Card,
        }
    }

    fn on_card_only(self) -> bool {
        !matches!(self, Kind::Upload | Kind::ReadBack | Kind::Shared | Kind::Zeroed)
    }

    fn heaps(self) -> Kind {
        if self == Kind::Brief {
            static SPLIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let split = *SPLIT.get_or_init(|| {
                let on = card_split_asked(std::env::var("LEILA_CARD_SPLIT").ok().as_deref());
                tracing::info!(on, "placed buffers: ray tracing's short-lived buffers in heaps of their own (LEILA_CARD_SPLIT)");
                on
            });
            if !split {
                return Kind::Card;
            }
        }
        self
    }

    fn heaps_for(self, len: u64, tiles: bool) -> Kind {
        if self.on_card_only() && crate::cardpack::buffers() {
            crate::cardpack::class(self, len, tiles).0
        } else {
            self.heaps()
        }
    }
}

struct Heap<T = ID3D12Heap> {
    span: Option<(ID3D12Resource, *mut u8)>,
    heap: T,
    free: Free,
    size: u64,
    empty_since: Option<Instant>,
}

impl<T> Heap<T> {
    fn empty(&self) -> bool {
        self.free.empty(self.size)
    }
}

const PC_EMPTY_HOLD: Duration = Duration::from_secs(60);

const CARD_EMPTY_HOLD: Duration = Duration::from_secs(5);

#[cfg(test)]
static MOVED_ON_MS: AtomicU64 = AtomicU64::new(0);

fn card_clock() -> Instant {
    #[cfg(test)]
    return Instant::now() + Duration::from_millis(MOVED_ON_MS.load(Ordering::Relaxed));
    #[cfg(not(test))]
    Instant::now()
}

fn past_the_spare(empty: bool, spare: &mut bool) -> bool {
    empty && std::mem::replace(spare, true)
}

fn card_expired(empty: bool, since: &mut Option<Instant>, now: Instant) -> bool {
    if !empty {
        *since = None;
        return false;
    }
    now.saturating_duration_since(*since.get_or_insert(now)) >= CARD_EMPTY_HOLD
}

static MAKE_LOCK: [Mutex<()>; KINDS] = [const { Mutex::new(()) }; KINDS];

fn expired_extra_empty(
    empty_since: impl IntoIterator<Item = (usize, Option<Instant>)>,
    now: Instant,
    hold: Duration,
) -> Vec<usize> {
    let mut empty: Vec<(usize, Instant)> =
        empty_since.into_iter().filter_map(|(i, t)| t.map(|since| (i, since))).collect();
    if empty.len() <= 1 {
        return Vec::new();
    }
    empty.sort_by_key(|&(_, since)| since);
    let max_release = empty.len() - 1;
    empty
        .into_iter()
        .take(max_release)
        .filter(|&(_, since)| now.saturating_duration_since(since) >= hold)
        .map(|(i, _)| i)
        .collect()
}

fn take_expired_extra_empty(pool: &mut Pool, now: Instant, hold: Duration) -> Vec<Heap> {
    let empty_count = pool.heaps.iter().filter(|h| h.as_ref().is_some_and(Heap::empty)).count();
    if empty_count <= 1 {
        return Vec::new();
    }
    let to_drop = expired_extra_empty(
        pool.heaps.iter().enumerate().map(|(i, slot)| {
            (i, slot.as_ref().filter(|h| h.empty()).and_then(|h| h.empty_since))
        }),
        now,
        hold,
    );
    let mut out = Vec::with_capacity(to_drop.len());
    for idx in to_drop {
        if let Some(h) = pool.heaps[idx].take() {
            out.push(h);
        }
    }
    out
}

struct Free {
    pieces: BTreeMap<u64, u64>,
    bytes: u64,
}

impl Free {
    fn first_taken(size: u64, len: u64) -> Free {
        let mut pieces = BTreeMap::new();
        if size > len {
            pieces.insert(len, size - len);
        }
        Free {
            pieces,
            bytes: size - len,
        }
    }

    fn fit(&self, len: u64) -> Option<(u64, u64)> {
        self.pieces
            .iter()
            .find(|&(_, &n)| n >= len)
            .map(|(&at, &n)| (at, n))
    }

    fn take(&mut self, at: u64, n: u64, len: u64) {
        self.pieces.remove(&at);
        if n > len {
            self.pieces.insert(at + len, n - len);
        }
        self.bytes -= len;
    }

    fn give_back(&mut self, mut at: u64, mut len: u64) {
        self.bytes += len;
        if let Some((&before, &n)) = self.pieces.range(..at).next_back()
            && before + n == at
        {
            self.pieces.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.pieces.get(&(at + len)) {
            self.pieces.remove(&(at + len));
            len += n;
        }
        self.pieces.insert(at, len);
    }

    fn empty(&self, size: u64) -> bool {
        self.bytes == size
    }
}

const HEAP_RETRY_DELAY: Duration = Duration::from_secs(1);

enum HeapCreation {
    Ready(u64),
    Cooling(u64, Instant),
    Retrying(u64),
    Refused,
}

#[derive(Debug, PartialEq, Eq)]
enum CreationNotice {
    OutOfMemory,
    Refused,
}

impl HeapCreation {
    fn begin(&mut self, retry: bool, now: impl FnOnce() -> Instant) -> Option<u64> {
        if !retry {
            return (!matches!(self, Self::Refused)).then_some(0);
        }
        match *self {
            Self::Ready(epoch) => Some(epoch),
            Self::Cooling(epoch, until) if now() >= until => {
                *self = Self::Retrying(epoch);
                Some(epoch)
            }
            _ => None,
        }
    }

    fn may_begin(&self, retry: bool, now: impl FnOnce() -> Instant) -> bool {
        if !retry {
            return !matches!(self, Self::Refused);
        }
        match *self {
            Self::Ready(_) => true,
            Self::Cooling(_, until) => now() >= until,
            _ => false,
        }
    }

    fn failed(&mut self, attempt: u64, error: Option<HRESULT>, retry: bool, now: impl FnOnce() -> Instant) -> Option<CreationNotice> {
        if matches!(self, Self::Refused) {
            return None;
        }
        if !retry {
            *self = Self::Refused;
            return Some(CreationNotice::Refused);
        }
        if error != Some(HRESULT(crate::object::E_OUTOFMEMORY)) {
            *self = Self::Refused;
            return Some(CreationNotice::Refused);
        }
        let notice = match *self {
            Self::Ready(epoch) if epoch == attempt => Some(CreationNotice::OutOfMemory),
            Self::Retrying(epoch) if epoch == attempt => None,
            _ => return None,
        };
        *self = Self::Cooling(attempt.wrapping_add(1), now() + HEAP_RETRY_DELAY);
        notice
    }

    fn succeeded(&mut self, attempt: u64) -> bool {
        if matches!(*self, Self::Retrying(epoch) if epoch == attempt) {
            *self = Self::Ready(attempt);
            true
        } else {
            false
        }
    }
}

struct Pool<T = ID3D12Heap> {
    heaps: Vec<Option<Heap<T>>>,
    creation: HeapCreation,
    refused_at: Option<std::time::Instant>,
    warned: bool,
}

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self { heaps: Vec::new(), creation: HeapCreation::Ready(0), refused_at: None, warned: false }
    }
}

const REFUSE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(5);

impl<T> Pool<T> {
    fn refused_at(&self, now: Instant) -> bool {
        self.refused_at.is_some_and(|at| now.saturating_duration_since(at) < REFUSE_COOLDOWN)
    }

    fn refused(&self) -> bool {
        self.refused_at(Instant::now())
    }
}
unsafe impl Send for Pool {}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum HeapRequest<T> {
    Existing(T, usize, u64),
    Grow(u64),
}

impl<T: Clone> Pool<T> {
    fn request(&mut self, len: u64, retry: bool, now: impl FnOnce() -> Instant) -> Option<HeapRequest<T>> {
        let fullest = self
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (at, n) = h.free.fit(len)?;
                Some((h.free.bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = self.heaps[i].as_mut()
        {
            h.free.take(at, n, len);
            h.empty_since = None;
            return Some(HeapRequest::Existing(h.heap.clone(), i, at));
        }
        if retry {
            self.creation.begin(retry, now).map(HeapRequest::Grow)
        } else if self.refused_at(now()) {
            None
        } else {
            Some(HeapRequest::Grow(0))
        }
    }
}

static POOLS: Mutex<[Pool; KINDS]> = Mutex::new([
    const { Pool { heaps: Vec::new(), creation: HeapCreation::Ready(0), refused_at: None, warned: false } }; KINDS
]);

static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pools() -> std::sync::MutexGuard<'static, [Pool; KINDS]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

fn span_of(device: &ID3D12Device, heap: &ID3D12Heap, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    unsafe {
        device.CreatePlacedResource(heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made).ok()?;
        let span = made?;
        span.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut data)).ok()?;
        (!data.is_null()).then_some((span, data.cast()))
    }
}

fn create(
    device: &ID3D12Device,
    kind: Kind,
    size: u64,
) -> Result<(ID3D12Heap, Option<(ID3D12Resource, *mut u8)>), HRESULT> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: match kind {
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            Kind::Zeroed => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
            _ => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    if let Err(e) = made {
        return Err(e.code());
    }
    let Some(heap) = heap else {
        return Err(HRESULT(crate::object::E_INVALIDARG));
    };
    let span = if kind == Kind::Zeroed {
        match span_of(device, &heap, size) {
            Some(span) => Some(span),
            None => {
                tracing::warn!("zeroed placed buffers: a heap could not be mapped: committed from now on");
                return Err(HRESULT(crate::object::E_INVALIDARG));
            }
        }
    } else {
        None
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    crate::residency::set_heap(
        device,
        &heap,
        match kind {
            Kind::Zeroed => crate::residency::Priority::Elevated,
            Kind::Upload | Kind::ReadBack | Kind::Shared => crate::residency::Priority::Low,
            _ => crate::residency::Priority::Critical,
        },
    );
    crate::host::name(&heap, || "a heap of placed buffers".into());
    Ok((heap, span))
}

fn note_refused(kind: Kind, _error: HRESULT) {
    let mut pools = pools();
    let pool = &mut pools[kind as usize];
    pool.refused_at = Some(Instant::now());
    if !std::mem::replace(&mut pool.warned, true) {
        tracing::warn!(
            kind = kind as usize,
            cooldown_s = REFUSE_COOLDOWN.as_secs(),
            "no heap for placed buffers: buffers of this kind are committed until the cooldown ends or a heap is released"
        );
    }
}

fn creation_failed(kind: Kind, notice: Option<CreationNotice>) {
    match notice {
        Some(CreationNotice::OutOfMemory) => tracing::warn!(
            kind = kind as usize,
            cooldown = ?HEAP_RETRY_DELAY,
            "out of memory creating a heap for placed buffers; pausing heap creation of this kind"
        ),
        Some(CreationNotice::Refused) => tracing::warn!(
            kind = kind as usize,
            "no heap for placed buffers: buffers of this kind are committed from now on"
        ),
        None => (),
    }
}

fn take_existing_locked(pool: &mut Pool, len: u64) -> Option<(ID3D12Heap, usize, u64, Option<*mut u8>)> {
    let fullest = pool
        .heaps
        .iter()
        .enumerate()
        .filter_map(|(i, h)| {
            let h = h.as_ref()?;
            let (at, n) = h.free.fit(len)?;
            Some((h.free.bytes, i, at, n))
        })
        .min_by_key(|&(free, ..)| free);
    let (_, i, at, n) = fullest?;
    let h = pool.heaps[i].as_mut()?;
    h.free.take(at, n, len);
    h.empty_since = None;
    let data = h.span.as_ref().map(|(_, d)| unsafe { (*d).add(at as usize) });
    Some((h.heap.clone(), i, at, data))
}

#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let (heap, number, at, _) = take_mapped(device, kind, len)?;
    Some((heap, number, at))
}

#[track_caller]
fn take_mapped(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64, Option<*mut u8>)> {
    let retry = heap_retry();
    let hold = crate::perf_flags::heap_hold();
    {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        if let Some(found) = take_existing_locked(pool, len) {
            reserve_ahead(device, kind, pool);
            return Some(found);
        }
        let may_grow = if retry {
            pool.creation.may_begin(retry, Instant::now)
        } else {
            !pool.refused()
        };
        if !may_grow {
            return None;
        }
    }
    let _making = hold.then(|| MAKE_LOCK[kind as usize].lock().unwrap_or_else(|e| e.into_inner()));
    if hold {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        if let Some(found) = take_existing_locked(pool, len) {
            reserve_ahead(device, kind, pool);
            return Some(found);
        }
    }
    let attempt = {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        match pool.request(len, retry, Instant::now) {
            Some(HeapRequest::Grow(attempt)) => attempt,
            Some(HeapRequest::Existing(heap, number, at)) => {
                let data = pool
                    .heaps
                    .get(number)
                    .and_then(|h| h.as_ref())
                    .and_then(|h| h.span.as_ref())
                    .map(|(_, d)| unsafe { (*d).add(at as usize) });
                reserve_ahead(device, kind, pool);
                return Some((heap, number, at, data));
            }
            None => return None,
        }
    };
    let size = new_heap_size(kind, len);
    let (heap, span) = match create(device, kind, size) {
        Ok(made) => made,
        Err(error) => {
            if retry {
                let notice = pools()[kind as usize].creation.failed(attempt, Some(error), retry, Instant::now);
                creation_failed(kind, notice);
            } else {
                note_refused(kind, error);
            }
            return None;
        }
    };
    let data = span.as_ref().map(|(_, d)| *d);
    let made = Heap {
        span,
        heap: heap.clone(),
        free: Free::first_taken(size, len),
        size,
        empty_since: None,
    };
    let (number, recovered) = {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let number = match pool.heaps.iter().position(Option::is_none) {
            Some(i) => {
                pool.heaps[i] = Some(made);
                i
            }
            None => {
                pool.heaps.push(Some(made));
                pool.heaps.len() - 1
            }
        };
        let recovered = retry && pool.creation.succeeded(attempt);
        reserve_ahead(device, kind, pool);
        (number, recovered)
    };
    if recovered {
        tracing::info!(kind = kind as usize, "heap creation for placed buffers resumed");
    }
    Some((heap, number, 0, data))
}

fn put_in(pool: &mut Pool, made: Heap) {
    match pool.heaps.iter().position(Option::is_none) {
        Some(i) => pool.heaps[i] = Some(made),
        None => pool.heaps.push(Some(made)),
    }
}

const AHEAD_MOST: usize = 16;

static AHEAD_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn make_ahead(make: impl FnOnce() -> Result<ID3D12Heap, HRESULT>, retry: bool) {
    let _busy = ResetOnDrop(&AHEAD_BUSY);
    let attempt = if retry {
        match pools()[Kind::Upload as usize].creation.begin(retry, Instant::now) {
            Some(attempt) => attempt,
            None => return,
        }
    } else {
        if pools()[Kind::Upload as usize].refused() {
            return;
        }
        0
    };
    match make() {
        Ok(heap) => {
            let size = heap_size(Kind::Upload);
            let recovered = {
                let mut pools = pools();
                let pool = &mut pools[Kind::Upload as usize];
                let recovered = retry && pool.creation.succeeded(attempt);
                if pool.heaps.iter().flatten().count() >= AHEAD_MOST {
                    crate::hostmem::heap_of_pieces_gone(crate::hostmem::Place::Pc, size);
                    COUNT[3].fetch_add(1, Ordering::Relaxed);
                } else {
                    let mut made = Heap {
                        span: None,
                        heap,
                        free: Free::first_taken(size, 0),
                        size,
                        empty_since: None,
                    };
                    if crate::perf_flags::heap_hold() {
                        made.empty_since = Some(Instant::now());
                    }
                    put_in(pool, made);
                }
                recovered
            };
            if recovered {
                tracing::info!(kind = Kind::Upload as usize, "heap creation for placed buffers resumed");
            }
        }
        Err(error) => {
            if retry {
                let notice =
                    pools()[Kind::Upload as usize].creation.failed(attempt, Some(error), retry, Instant::now);
                creation_failed(Kind::Upload, notice);
            } else {
                note_refused(Kind::Upload, error);
            }
        }
    }
}

pub(crate) struct ResetOnDrop(pub(crate) &'static std::sync::atomic::AtomicBool);

impl Drop for ResetOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn reserve_ahead(device: &ID3D12Device, kind: Kind, pool: &Pool) {
    let retry = heap_retry();
    let can_grow = if retry {
        pool.creation.may_begin(retry, Instant::now)
    } else {
        !pool.refused()
    };
    if kind != Kind::Upload || !crate::perf_flags::upload_ahead() || !can_grow {
        return;
    }
    if pool.heaps.iter().flatten().any(|h| h.free.pieces.values().any(|&n| n >= MOST)) {
        return;
    }
    if pool.heaps.iter().flatten().count() >= AHEAD_MOST || AHEAD_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let device = device.clone();
    let spawned = std::thread::Builder::new()
        .name("leila-upload-heap".into())
        .spawn(move || make_ahead(|| create(&device, Kind::Upload, heap_size(Kind::Upload)).map(|(heap, _)| heap), retry));
    if spawned.is_err() {
        AHEAD_BUSY.store(false, Ordering::Release);
    }
}

fn give(kind: usize, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

fn put_back(kind: usize, heap: usize, at: u64, len: u64) {
    let hold = crate::perf_flags::heap_hold();
    let released: Vec<Heap> = {
        let mut pools = pools();
        let pool = &mut pools[kind];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free.give_back(at, len);
        if hold {
            if h.empty() {
                h.empty_since.get_or_insert_with(card_clock);
            } else {
                h.empty_since = None;
            }
        }
        let released: Vec<Heap> = if KIND_OF[kind].on_card_only() && (crate::cardroom::short() || crate::cardpack::buffers()) {
            Vec::new()
        } else if kind == Kind::Card as usize || !hold {
            let other_empty = || pool.heaps.iter().enumerate().any(|(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty));
            if pool.heaps[heap].as_ref().is_some_and(Heap::empty) && other_empty() {
                pool.heaps[heap].take().into_iter().collect()
            } else {
                Vec::new()
            }
        } else {
            let empty_count = pool.heaps.iter().filter(|h| h.as_ref().is_some_and(Heap::empty)).count();
            if empty_count > 1 {
                take_expired_extra_empty(pool, Instant::now(), PC_EMPTY_HOLD)
            } else {
                Vec::new()
            }
        };
        if !released.is_empty() {
            pool.refused_at = None;
        }
        released
    };
    for h in released {
        let place = KIND_OF[kind].place();
        crate::hostmem::heap_of_pieces_gone(place, h.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(h);
    }
}

pub(crate) fn trim_idle() {
    trim_card();
    if !crate::perf_flags::heap_hold() {
        return;
    }
    let released = {
        let Ok(mut pools) = POOLS.try_lock() else { return };
        let now = Instant::now();
        let mut out = Vec::new();
        for pool in &mut pools[1..4] {
            out.extend(take_expired_extra_empty(pool, now, PC_EMPTY_HOLD));
        }
        out
    };
    for h in released {
        crate::hostmem::heap_of_pieces_gone(crate::hostmem::Place::Pc, h.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(h);
    }
}

fn trim_card() {
    static HELD_BACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let short = crate::cardroom::short() || crate::cardpack::buffers();
    if !short && !HELD_BACK.load(Ordering::Relaxed) {
        return;
    }
    let mut released: Vec<Heap> = Vec::new();
    {
        let Ok(mut pools) = POOLS.try_lock() else { return };
        HELD_BACK.store(short, Ordering::Relaxed);
        let now = card_clock();
        for kind in KIND_OF.into_iter().filter(|k| k.on_card_only()) {
            let pool = &mut pools[kind as usize];
            let before = released.len();
            let mut spare = false;
            for slot in &mut pool.heaps {
                let gone = slot.as_mut().is_some_and(|h| {
                    let empty = h.empty();
                    let expired = card_expired(empty, &mut h.empty_since, now);
                    if short { expired } else { past_the_spare(empty, &mut spare) }
                });
                if gone {
                    released.extend(slot.take());
                }
            }
            if released.len() != before {
                pool.refused_at = None;
            }
        }
    }
    for h in released {
        crate::hostmem::heap_of_pieces_gone(crate::hostmem::Place::Card, h.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        crate::cardroom::given(h.size);
        drop(h);
    }
}

#[cfg(test)]
pub(crate) fn card_heap_for_test(device: &ID3D12Device) -> ID3D12Resource {
    let (state, flags) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAGS(0));
    buffer(device, Kind::Card, crate::hostmem::POOLS[0], 4 << 20, state, flags).expect("a placed buffer")
}

#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind as usize, piece.heap, piece.at, piece.len);
        }
        left
    }
}

#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = piece_len_for(size, most_bytes(kind.heaps()))?;
    let kind = kind.heaps_for(len, false);
    let (heap, number, at) = take(device, kind, len)?;
    place_in(device, kind, pool, size, len, heap, number, at, state, flags)
}

#[allow(clippy::too_many_arguments)]
fn place_in(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    len: u64,
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind as usize, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    let attached = unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_ok();
    if !attached {
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    finish_placement(buffer, unknown, attached)
}

fn finish_placement<B, P>(buffer: B, piece: P, attached: bool) -> Option<B> {
    if !attached {
        drop(buffer);
        drop(piece);
        return None;
    }
    Some(buffer)
}

#[track_caller]
pub(crate) fn zeroed_buffer(device: &ID3D12Device, pool: crate::hostmem::Pool, size: u64) -> Option<ID3D12Resource> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > ZEROED_MOST || !zeroed_on(device) {
        return None;
    }
    let kind = Kind::Zeroed;
    let (heap, number, at, data) = take_mapped(device, kind, len)?;
    let Some(data) = data else {
        give(kind as usize, number, at, len);
        return None;
    };
    unsafe { std::ptr::write_bytes(data, 0, len as usize) };
    std::sync::atomic::fence(Ordering::SeqCst);
    place_in(
        device,
        kind,
        pool,
        size,
        len,
        heap,
        number,
        at,
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )
}

fn zeroed_on(device: &ID3D12Device) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = zeroed_asked(std::env::var("LEILA_ZEROED_HEAPS").ok().as_deref());
        if !asked {
            return false;
        }
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        let queried = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS16,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        let on = queried.is_ok() && options.GPUUploadHeapSupported.as_bool();
        tracing::info!(
            on,
            "zeroed placed buffers (LEILA_ZEROED_HEAPS): buffers of 64 to 512 KiB that start zeroed are placed in GPU upload heaps"
        );
        on
    })
}

pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

unsafe impl Send for Tiles {}
unsafe impl Sync for Tiles {}

impl Tiles {
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > most_bytes(kind) {
        return None;
    }
    let kind = kind.heaps_for(len, true);
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod low_vram_heap_tests {
    use super::{HEAP, Kind, LOW_VRAM_CARD_HEAP, MOST, SMALL_CARD_HEAP, heap_size_for};

    #[test]
    fn only_heaps_in_the_pcs_memory_shrink_and_still_hold_the_largest_piece() {
        for kind in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
            assert_eq!([false, true].map(|small| super::pc_heap_size(kind, HEAP, small)), [HEAP, MOST]);
        }
        for kind in [Kind::Card, Kind::Zeroed, Kind::Brief] {
            assert_eq!(super::pc_heap_size(kind, HEAP, true), HEAP);
        }
    }

    #[test]
    fn card_heaps_shrink_on_low_vram_cards_only_when_switched_on() {
        for gb in [0u64, 6, 8, 10, 12] {
            for kind in [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared] {
                assert_eq!(heap_size_for(kind, gb << 30, false), HEAP);
            }
        }
        assert_eq!(heap_size_for(Kind::Card, 0, true), HEAP);
        assert_eq!(heap_size_for(Kind::Card, 12 << 30, true), HEAP);
        assert_eq!(heap_size_for(Kind::Card, 10 << 30, true), HEAP);
        assert_eq!(heap_size_for(Kind::Card, 8 << 30, true), LOW_VRAM_CARD_HEAP);
        assert_eq!(heap_size_for(Kind::Card, 7 << 30, true), LOW_VRAM_CARD_HEAP);
        assert_eq!(heap_size_for(Kind::Card, 6 << 30, true), SMALL_CARD_HEAP);
        assert!(SMALL_CARD_HEAP >= MOST / 2);
        assert!(LOW_VRAM_CARD_HEAP >= MOST * 2);
        assert_eq!(heap_size_for(Kind::Upload, 6 << 30, true), HEAP);
        assert_eq!(heap_size_for(Kind::ReadBack, 6 << 30, true), HEAP);
        assert_eq!(heap_size_for(Kind::Shared, 6 << 30, true), HEAP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn refused_piece_tag_destroys_buffer_before_reuse() {
        struct Record<'a>(&'a std::cell::RefCell<Vec<u8>>, u8);
        impl Drop for Record<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push(self.1);
            }
        }
        let order = std::cell::RefCell::new(Vec::new());
        assert!(finish_placement(Record(&order, 1), Record(&order, 2), false).is_none());
        assert_eq!(*order.borrow(), [1, 2]);
    }

    #[test]
    fn card_heap_size_shrinks_only_for_six_gib_and_smaller_cards() {
        const GIB: u64 = 1 << 30;
        assert_eq!(heap_size_for(Kind::Card, 0, true), HEAP);
        assert_eq!(heap_size_for(Kind::Card, 4 * GIB, true), SMALL_CARD_HEAP);
        assert_eq!(heap_size_for(Kind::Card, 5_966 << 20, true), SMALL_CARD_HEAP);
        assert_eq!(heap_size_for(Kind::Card, 6 * GIB, true), SMALL_CARD_HEAP);
        assert_eq!(heap_size_for(Kind::Card, 6 * GIB + 1, true), SMALL_CARD_HEAP);
        assert_eq!(heap_size_for(Kind::Card, 7 * GIB, true), LOW_VRAM_CARD_HEAP);
        assert_eq!(heap_size_for(Kind::Card, 8 * GIB, true), LOW_VRAM_CARD_HEAP);
        assert_eq!(heap_size_for(Kind::Card, 4 * GIB, false), HEAP);
        assert_eq!(most_bytes_for(Kind::Card, SMALL_CARD_HEAP), 16 << 20);
        assert_eq!(most_bytes_for(Kind::Card, LOW_VRAM_CARD_HEAP), MOST);
        assert_eq!(most_bytes_for(Kind::Card, HEAP), MOST);
        assert_eq!(most_bytes_for(Kind::Upload, SMALL_CARD_HEAP), MOST);
    }

    #[test]
    fn a_refused_kind_is_tried_again_after_the_cooldown() {
        let mut pool: Pool = Pool::default();
        assert!(!pool.refused());
        pool.refused_at = Some(std::time::Instant::now());
        assert!(pool.refused());
        pool.refused_at = Some(std::time::Instant::now() - REFUSE_COOLDOWN - std::time::Duration::from_secs(1));
        assert!(!pool.refused());
    }

    const OOM: Option<HRESULT> = Some(HRESULT(crate::object::E_OUTOFMEMORY));
    const INVALID: Option<HRESULT> = Some(HRESULT(crate::object::E_INVALIDARG));

    fn unexpected_clock() -> Instant {
        panic!("this creation state should not need the clock");
    }

    #[test]
    fn out_of_memory_allows_one_retry_per_cooldown_until_recovered() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(true, unexpected_clock).unwrap();
        assert_eq!(creation.begin(true, unexpected_clock), Some(attempt));
        assert_eq!(creation.failed(attempt, OOM, true, || start), Some(CreationNotice::OutOfMemory));

        let due = start + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(true, || due - Duration::from_millis(1)), None);
        let retry = creation.begin(true, || due).unwrap();
        assert_eq!(creation.begin(true, unexpected_clock), None);

        let failed_at = due + HEAP_RETRY_DELAY;
        assert_eq!(creation.failed(retry, OOM, true, || failed_at), None);
        let next_due = failed_at + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(true, || next_due - Duration::from_millis(1)), None);
        let retry = creation.begin(true, || next_due).unwrap();
        assert_eq!(creation.begin(true, unexpected_clock), None);
        assert!(creation.succeeded(retry));

        let successful = creation.begin(true, unexpected_clock).unwrap();
        let attempt = creation.begin(true, unexpected_clock).unwrap();
        assert_eq!(successful, attempt);
        assert!(!creation.succeeded(successful));
        assert_eq!(creation.failed(attempt, OOM, true, || next_due), Some(CreationNotice::OutOfMemory));
    }

    #[test]
    fn outstanding_creations_cannot_change_a_newer_retry_epoch() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(true, unexpected_clock).unwrap();
        let early_oom = creation.begin(true, unexpected_clock).unwrap();
        let early_ok = creation.begin(true, unexpected_clock).unwrap();
        let late_ok = creation.begin(true, unexpected_clock).unwrap();
        let late_oom = creation.begin(true, unexpected_clock).unwrap();
        let after_recovery_oom = creation.begin(true, unexpected_clock).unwrap();
        assert_eq!(creation.failed(attempt, OOM, true, || start), Some(CreationNotice::OutOfMemory));
        assert_eq!(creation.failed(early_oom, OOM, true, unexpected_clock), None);
        assert!(!creation.succeeded(early_ok));

        let retry = creation.begin(true, || start + HEAP_RETRY_DELAY).unwrap();
        assert!(!creation.succeeded(late_ok));
        assert_eq!(creation.failed(late_oom, OOM, true, unexpected_clock), None);
        assert_eq!(creation.begin(true, unexpected_clock), None);
        assert!(creation.succeeded(retry));
        assert_eq!(creation.failed(after_recovery_oom, OOM, true, unexpected_clock), None);
        assert_eq!(creation.begin(true, unexpected_clock), Some(retry));
    }

    #[test]
    fn a_freed_range_bypasses_growth_during_cooldown_and_retry() {
        let start = Instant::now();
        let mut pool = Pool {
            heaps: vec![Some(Heap {
                span: None,
                heap: 17u8,
                free: Free::first_taken(HEAP, HEAP),
                size: HEAP,
                empty_since: None,
            })],
            creation: HeapCreation::Ready(0),
            refused_at: None,
            warned: false,
        };
        let growth = |pool: &mut Pool<u8>, now| match pool.request(STEP, true, || now) {
            Some(HeapRequest::Grow(epoch)) => epoch,
            _ => panic!("expected to begin a heap creation"),
        };
        let initial_oom = growth(&mut pool, start);
        let old_oom = growth(&mut pool, start);
        let old_success = growth(&mut pool, start);
        assert_eq!(pool.creation.failed(initial_oom, OOM, true, || start), Some(CreationNotice::OutOfMemory));

        let first_due = start + HEAP_RETRY_DELAY;
        let failed_retry = growth(&mut pool, first_due);
        assert_eq!(pool.creation.failed(failed_retry, OOM, true, || first_due), None);
        assert_eq!(pool.creation.failed(old_oom, OOM, true, unexpected_clock), None);

        let reuse = |pool: &mut Pool<u8>| {
            pool.heaps[0].as_mut().unwrap().free.give_back(STEP, STEP);
            assert_eq!(pool.request(STEP, true, unexpected_clock), Some(HeapRequest::Existing(17, 0, STEP)));
        };
        reuse(&mut pool);
        let next_due = first_due + HEAP_RETRY_DELAY;
        assert_eq!(pool.request(STEP, true, || next_due - Duration::from_millis(1)), None);
        let active = growth(&mut pool, next_due);
        assert!(!pool.creation.succeeded(old_success));
        reuse(&mut pool);
        assert_eq!(pool.request(STEP, true, unexpected_clock), None);
        assert!(pool.creation.succeeded(active));
        assert_eq!(pool.request(STEP, true, unexpected_clock), Some(HeapRequest::Grow(active)));
    }

    #[test]
    fn a_permanent_failure_wins_over_an_outstanding_retry_for_its_kind() {
        let start = Instant::now();
        for failure in [INVALID, None] {
            let [mut creation, mut other_kind] = [HeapCreation::Ready(0), HeapCreation::Ready(0)];
            let attempt = creation.begin(true, unexpected_clock).unwrap();
            let will_refuse = creation.begin(true, unexpected_clock).unwrap();
            let second_refusal = creation.begin(true, unexpected_clock).unwrap();
            assert_eq!(creation.failed(attempt, OOM, true, || start), Some(CreationNotice::OutOfMemory));
            let retry = creation.begin(true, || start + HEAP_RETRY_DELAY).unwrap();
            assert_eq!(creation.failed(will_refuse, failure, true, unexpected_clock), Some(CreationNotice::Refused));
            assert!(!creation.succeeded(retry));
            assert_eq!(creation.failed(second_refusal, failure, true, unexpected_clock), None);
            assert_eq!(creation.begin(true, unexpected_clock), None);
            assert_eq!(other_kind.begin(true, unexpected_clock), Some(0));
        }
    }

    #[test]
    fn without_the_retry_switch_any_failure_disables_the_kind() {
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(false, unexpected_clock).unwrap();
        assert_eq!(creation.failed(attempt, OOM, false, unexpected_clock), Some(CreationNotice::Refused));
        assert_eq!(creation.failed(attempt, OOM, false, unexpected_clock), None);
        assert_eq!(creation.begin(false, unexpected_clock), None);
        assert!(!creation.may_begin(false, unexpected_clock));
    }

    #[test]
    fn heap_size_takes_32_64_or_128_mib() {
        assert_eq!(heap_bytes_from(Some("32")), 32 << 20);
        assert_eq!(heap_bytes_from(Some("64")), 64 << 20);
        assert_eq!(heap_bytes_from(Some("128")), 128 << 20);
        assert_eq!(heap_bytes_from(Some(" 64 ")), 64 << 20);
    }

    #[test]
    fn heap_size_is_128_mib_unset_or_invalid() {
        let invalid = [Some(""), Some("abc"), Some("64MB"), Some("-64")];
        for asked in [None].into_iter().chain(invalid) {
            assert_eq!(heap_bytes_from(asked), 128 << 20, "LEILA_HEAP_MB={asked:?}");
        }
        assert_eq!(heap_bytes_from(Some("0")), MOST);
        assert_eq!(heap_bytes_from(Some("16")), MOST);
        assert_eq!(heap_bytes_from(Some("256")), 256 << 20);
    }

    #[test]
    fn the_largest_piece_fits_every_heap_size() {
        assert_eq!(heap_bytes_from(Some("32")), MOST);
        for asked in [None, Some("32"), Some("64"), Some("128")] {
            assert!(heap_bytes_from(asked) >= MOST, "LEILA_HEAP_MB={asked:?}");
        }
    }

    #[test]
    fn a_piece_is_whole_steps_up_to_the_largest() {
        assert_eq!(piece_len(0), Some(STEP));
        assert_eq!(piece_len(STEP + 1), Some(2 * STEP));
        assert_eq!(piece_len(MOST - 1), Some(MOST));
        assert_eq!(piece_len(MOST), Some(MOST));
        assert_eq!(piece_len(MOST + 1), None);
    }

    #[test]
    fn a_heap_filled_by_one_piece_is_empty_once_it_is_back() {
        let mut free = Free::first_taken(MOST, MOST);
        assert!(free.pieces.is_empty());
        assert!(!free.empty(MOST));
        assert_eq!(free.fit(STEP), None);
        free.give_back(0, MOST);
        assert!(free.empty(MOST));
        assert_eq!(free.pieces.iter().collect::<Vec<_>>(), [(&0, &MOST)]);
    }

    #[test]
    fn uploaded_copies_are_card_heap_pieces_up_to_the_largest() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12CreateDevice,
        };
        let mut device: Option<ID3D12Device> = None;
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            eprintln!("no D3D12 device: skipped");
            return;
        }
        let device = device.expect("a device");
        let copy = |size| {
            buffer(
                &device,
                Kind::Card,
                crate::hostmem::Pool::Copies,
                size,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            )
        };
        for size in [STEP, 3 * STEP, MOST] {
            let placed = copy(size).expect("placed in a card heap");
            let desc = unsafe { placed.GetDesc() };
            assert_eq!(desc.Width, size);
            assert!(desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
            let at = unsafe { placed.GetGPUVirtualAddress() };
            drop(placed);
            let again = copy(size).expect("placed again");
            assert_eq!(unsafe { again.GetGPUVirtualAddress() }, at, "the piece given back is taken again");
        }
        assert!(copy(MOST + STEP).is_none(), "past the largest piece: committed by the caller");
    }

    #[test]
    fn a_card_heap_goes_back_only_after_it_stood_empty() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut since = None;
        assert!(!card_expired(false, &mut since, at(0)));
        assert!(!card_expired(true, &mut since, at(1)), "first seen empty");
        assert!(!card_expired(true, &mut since, at(5)));
        assert!(!card_expired(false, &mut since, at(6)), "used in between");
        assert_eq!(since, None);
        assert!(!card_expired(true, &mut since, at(7)));
        assert!(!card_expired(true, &mut since, at(11)));
        assert!(card_expired(true, &mut since, at(12)));
    }

    #[test]
    fn after_a_shortage_one_empty_heap_stays() {
        let mut spare = false;
        let goes = [false, true, false, true, true].map(|empty| past_the_spare(empty, &mut spare));
        assert_eq!(goes, [false, false, false, true, true]);
    }

    #[test]
    fn a_small_card_heap_holds_every_piece() {
        assert!(most_bytes(Kind::Card) <= crate::cardroom::BUFFER_HEAP);
        assert!(most_bytes(Kind::Brief) <= crate::cardroom::BUFFER_HEAP);
        for kind in [Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::Zeroed] {
            assert_eq!(new_heap_size(kind, STEP), heap_size(kind), "only the card's");
        }
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter; sets the budget, run alone, with and without LEILA_CARD_ROOM=1"]
    fn a_short_card_gets_its_empty_heaps_back() {
        let host = crate::host::host().expect("D3D12 host");
        let make = || {
            let (state, flags) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAGS(0));
            buffer(&host.device, Kind::Card, crate::hostmem::POOLS[0], 4 << 20, state, flags).expect("a buffer")
        };
        let used = || host.video_memory().expect("figures")[1] >> 20;
        let heaps = || crate::hostmem::card_buffer_heaps().map(|b| b >> 20);
        let look = || {
            std::thread::sleep(Duration::from_millis(60));
            let _ = crate::cardmem::figures();
            crate::cardroom::tick();
            trim_idle();
        };
        let start = (heaps(), used());
        crate::cardmem::ask(Some(1 << 20));
        let mut all: Vec<_> = (0..160).map(|_| Some(make())).collect();
        let full = (heaps(), used());
        for (i, b) in all.iter_mut().enumerate() {
            if i % 16 != 5 {
                *b = None;
            }
        }
        look();
        let at_once = (heaps(), used());
        std::thread::sleep(CARD_EMPTY_HOLD + Duration::from_millis(100));
        look();
        let later = (heaps(), used());
        println!("[heaps, taken] MB and the card's use: {start:?}, {full:?} full, {at_once:?} let go, {later:?} later");
        assert_eq!(later.0[1] - start.0[1], 40);
        if crate::cardroom::on() {
            assert!(crate::cardroom::short());
            assert_eq!(later.0[0], start.0[0] + 10 * (crate::cardroom::BUFFER_HEAP >> 20));
            assert!(at_once.1 - later.1 >= 32, "the spare one too");
            drop(all);
            look();
            std::thread::sleep(CARD_EMPTY_HOLD + Duration::from_millis(100));
            look();
            println!("all let go: {:?}", (heaps(), used()));
            assert!(heaps()[0] <= start.0[0]);
        }
        unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter and 4 GB of its memory; run alone, with and without LEILA_CARD_PACK=1"]
    fn a_drive_leaves_little_empty_space_in_buffer_heaps() {
        const MB: u64 = 1 << 20;
        enum Held {
            Tiles(Tiles),
            Buffer(ID3D12Resource),
        }
        let host = crate::host::host().expect("D3D12 host");
        let mut x = 77u64;
        let mut word = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let used = || host.video_memory().expect("figures")[1] >> 20;
        let start = used();
        let mut live: BTreeMap<u64, Vec<(usize, u64, Held)>> = BTreeMap::new();
        let mut taken: std::collections::HashMap<usize, BTreeMap<u64, u64>> = Default::default();
        let (mut in_use, mut made, mut slow, mut slowest, mut free_sum, mut looks) = ([0u64; 5], 0u64, 0u64, 0u128, 0, 0u64);
        for frame in 0..40 * 1200u64 {
            for (class, len, held) in live.remove(&frame).unwrap_or_default() {
                in_use[class] -= len;
                if let Held::Tiles(t) = &held {
                    taken.get_mut(&(t.heap.as_raw() as usize)).unwrap().remove(&t.at);
                }
                match held {
                    Held::Tiles(t) => drop(t),
                    Held::Buffer(b) => drop(b),
                }
            }
            let sway = (frame as f64 / 1300.0).sin();
            let loading = if frame < 1500 { 1.0 } else { 0.0 };
            let want = [
                1080.0 + 50.0 * sway,
                60.0 + 10.0 * sway,
                220.0 + 45.0 * sway + 90.0 * loading,
                60.0 + 40.0 * (frame / 40 % 3) as f64 + 60.0 * loading,
                300.0 + 25.0 * sway,
            ];
            for (class, &want) in want.iter().enumerate() {
                for _ in 0..200 {
                    if in_use[class] as f64 >= want * MB as f64 {
                        break;
                    }
                    let mut part = || (word() >> 11) as f64 / (1u64 << 53) as f64;
                    let (size, life) = (part(), part());
                    let mut long = |mean: f64| (-mean * (1.0 - part()).ln()) as u64;
                    let life = match class {
                        0 | 1 => if life < 0.2 { long(20_000.0) } else { long(2_500.0) },
                        3 => 3 + (life * 6.0) as u64,
                        _ => if life < 0.15 { long(30_000.0) } else { long(1_500.0) },
                    } + 2;
                    let len = match class {
                        0 => 4 * MB,
                        1 => MB,
                        2 => STEP,
                        3 => STEP * (1 + (size * 60.0) as u64),
                        _ if size < 0.6 => STEP,
                        _ if size < 0.95 => STEP * (1 + word() % 16),
                        _ => MB * (1 + word() % 8),
                    };
                    let pool = crate::hostmem::POOLS[0];
                    let began = Instant::now();
                    let held = if class < 3 {
                        Held::Tiles(tiles(&host.device, Kind::Card, pool, len).expect("a piece"))
                    } else {
                        let kind = if class == 3 { Kind::Brief } else { Kind::Card };
                        let (state, flags) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAGS(0));
                        Held::Buffer(buffer(&host.device, kind, pool, len, state, flags).expect("a buffer"))
                    };
                    let us = began.elapsed().as_micros();
                    slowest = slowest.max(us);
                    slow += u64::from(us > 1000);
                    made += 1;
                    if let Held::Tiles(t) = &held {
                        let of = taken.entry(t.heap.as_raw() as usize).or_default();
                        assert!(of.range(..t.at + len).next_back().is_none_or(|(&at, &n)| at + n <= t.at), "two in one place");
                        of.insert(t.at, len);
                    }
                    in_use[class] += len;
                    live.entry(frame + life).or_default().push((class, len, held));
                }
            }
            if frame % 20 == 0 {
                MOVED_ON_MS.fetch_add(1000, Ordering::Relaxed);
                trim_idle();
            }
            if frame % 1200 == 1199 {
                let [heaps, pieces] = crate::hostmem::card_buffer_heaps().map(|b| b >> 20);
                (free_sum, looks) = (free_sum + heaps - pieces, looks + 1);
                if frame % 6000 == 5999 {
                    println!("{} min: heaps {heaps} MB, free in them {}, the card's use {} MB", frame / 1200 + 1, heaps - pieces, used() - start);
                }
            }
        }
        println!(
            "free on average {} MB; {made} pieces taken, {slow} over 1 ms, the longest {slowest} us; {:?} [placed, back, retried, heaps, released]",
            free_sum / looks,
            counts()
        );
        for mb in [2u64, 4, 8, 32, 128] {
            let mut all = Vec::new();
            let mut most = 0;
            let began = Instant::now();
            for _ in 0..8 {
                let one = Instant::now();
                all.push(create(&host.device, Kind::Card, mb << 20).expect("a heap"));
                most = most.max(one.elapsed().as_micros());
            }
            println!("a heap of {mb} MB: {} us, the longest {most}", began.elapsed().as_micros() / 8);
            crate::hostmem::heap_of_pieces_gone(crate::hostmem::Place::Card, 8 * (mb << 20));
            let began = Instant::now();
            drop(all);
            println!("  let go: {} us", began.elapsed().as_micros() / 8);
        }
        unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    }

    #[test]
    fn expired_extra_empty_keeps_spare_and_honors_hold() {
        let hold = Duration::from_secs(60);
        let base = Instant::now();
        let now = base + Duration::from_secs(90);

        assert!(expired_extra_empty([(0, None), (1, Some(base))], now, hold).is_empty());

        let fresh_a = now - Duration::from_secs(15);
        let fresh_b = now - Duration::from_secs(1);
        assert!(expired_extra_empty([(0, Some(fresh_a)), (1, Some(fresh_b))], now, hold).is_empty());

        let expired_a = now - Duration::from_secs(61);
        assert_eq!(expired_extra_empty([(0, Some(fresh_b)), (2, Some(expired_a))], now, hold), vec![2]);

        let t0 = now - Duration::from_secs(90);
        let t1 = now - Duration::from_secs(75);
        let t2 = now - Duration::from_secs(60);
        assert_eq!(expired_extra_empty([(0, Some(t1)), (1, Some(t2)), (2, Some(t0))], now, hold), vec![2, 0]);
    }

    #[test]
    fn a_heap_size_is_read_from_the_environment_and_never_below_the_largest_piece() {
        assert_eq!(heap_bytes_from(None), 128 << 20);
        assert_eq!(heap_bytes_from(Some("junk")), 128 << 20);
        assert_eq!(heap_bytes_from(Some(" 64 ")), 64 << 20);
        assert_eq!(heap_bytes_from(Some("32")), MOST);
        assert_eq!(heap_bytes_from(Some("0")), MOST);
        assert_eq!(heap_bytes_from(Some("16")), MOST);
        assert_eq!(heap_bytes_from(Some("1024")), 256 << 20);
        for value in [None, Some("32"), Some("64"), Some("96"), Some("128"), Some("256"), Some("999")] {
            let bytes = heap_bytes_from(value);
            assert!(bytes >= MOST && bytes.is_multiple_of(STEP), "{value:?}: {bytes}");
        }
    }

    #[test]
    fn a_heap_is_empty_only_after_its_last_piece_is_back() {
        let heap = HEAP;
        let mut free = Free::first_taken(heap, STEP);
        let mut taken = vec![(0, STEP)];
        for len in [3 * STEP, 8 * STEP, 100 * STEP] {
            let (at, n) = free.fit(len).expect("room");
            free.take(at, n, len);
            taken.push((at, len));
        }
        let (at, n) = free.fit(STEP).expect("room");
        free.take(at, n, n);
        taken.push((at, n));
        assert_eq!(free.bytes, 0);
        for &i in &[0, 2, 4, 1] {
            let (at, len) = taken[i];
            free.give_back(at, len);
            assert!(!free.empty(heap));
        }
        let (at, len) = taken[3];
        free.give_back(at, len);
        assert!(free.empty(heap));
        assert_eq!(free.pieces.iter().collect::<Vec<_>>(), [(&0, &heap)]);
    }

    #[test]
    fn zeroed_and_brief_heaps_keep_their_own_sizes_and_place() {
        assert_eq!(heap_size(Kind::Zeroed), ZEROED_HEAP);
        assert_eq!(heap_size(Kind::Card), HEAP);
        assert_eq!(heap_size(Kind::Brief), HEAP);
        assert_eq!(Kind::Zeroed.place(), crate::hostmem::Place::Card);
        assert_eq!(Kind::Brief.place(), crate::hostmem::Place::Card);
        assert_eq!(Kind::Upload.place(), crate::hostmem::Place::Pc);
        assert!(ZEROED_MOST <= ZEROED_HEAP);
        assert_eq!(ZEROED_MOST % STEP, 0);
        assert_eq!(ZEROED_HEAP % STEP, 0);
    }

    #[test]
    fn card_split_and_zeroed_switches_parse_explicit_on_words() {
        for value in [None, Some(""), Some("0"), Some(" off "), Some("false"), Some("no")] {
            assert!(!card_split_asked(value), "{value:?}");
            assert!(!zeroed_asked(value), "{value:?}");
        }
        for value in [Some("1"), Some("on"), Some("TRUE"), Some(" yes ")] {
            assert!(card_split_asked(value), "{value:?}");
            assert!(zeroed_asked(value), "{value:?}");
        }
    }
}

#[cfg(test)]
mod reset_on_drop_tests {
    use std::sync::atomic::Ordering;

    #[test]
    fn cleared_on_unwind() {
        super::AHEAD_BUSY.store(true, Ordering::Release);
        let r = std::panic::catch_unwind(|| super::make_ahead(|| panic!("make failed"), false));
        assert!(r.is_err());
        assert!(!super::AHEAD_BUSY.load(Ordering::Acquire));
        super::AHEAD_BUSY.store(true, Ordering::Release);
        super::make_ahead(|| Err(windows::core::HRESULT(crate::object::E_INVALIDARG)), false);
        assert!(!super::AHEAD_BUSY.load(Ordering::Acquire));
        let mut pools = super::pools();
        let upload = &mut pools[super::Kind::Upload as usize];
        upload.creation = super::HeapCreation::Ready(0);
        upload.refused_at = None;
        upload.warned = false;
    }
}
