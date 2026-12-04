use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{HostList, host};
use crate::watch::PAGE;

const MERGE_STRIPES: usize = 64;

#[inline]
fn merge_mask(first_page: usize, last_page: usize) -> u64 {
    if first_page >= last_page {
        return 0;
    }
    if last_page - first_page >= MERGE_STRIPES {
        return u64::MAX;
    }
    let mut mask = 0u64;
    for page in first_page..last_page {
        mask |= 1u64 << (page & (MERGE_STRIPES - 1));
    }
    mask
}

const ONEPASS_PIECE: usize = 256 << 10;

struct OnePassForget<'a>(&'a Shadow, usize, usize);

impl Drop for OnePassForget<'_> {
    fn drop(&mut self) {
        if let Some(card) = &self.0.card {
            card.onepass.forget(self.1, self.2);
        }
    }
}

struct ShadowPlacement {
    _heap: windows::Win32::Graphics::Direct3D12::ID3D12Heap,
    bias: u64,
    backing: crate::inplace::PlacementBacking,
}

pub(crate) struct Shadow {
    landings: Mutex<Vec<u64>>,
    landing: std::sync::atomic::AtomicBool,
    width: std::sync::OnceLock<u64>,
    pub(crate) buffer: ID3D12Resource,
    data: *mut u8,
    gpu: u64,
    start: u64,
    len: u64,
    copy_lock: Mutex<()>,
    copied: Box<[AtomicU64]>,
    ranged_seq: AtomicU64,
    ranged: [(AtomicUsize, AtomicUsize, AtomicU64); 2],
    memo: Box<[(AtomicUsize, AtomicUsize, AtomicU64)]>,
    watched: AtomicU8,
    pending: Mutex<Vec<(usize, usize)>>,
    has_pending: std::sync::atomic::AtomicBool,
    flights: Mutex<Flights>,
    before: Mutex<Option<Vec<u8>>>,
    merging: Box<[RwLock<()>; MERGE_STRIPES]>,
    kept: Mutex<(Vec<bool>, bool)>,
    used: AtomicU64,
    frames: std::sync::atomic::AtomicU32,
    asked: [AtomicU64; 2],
    unsized_asks: AtomicU64,
    asks: AtomicU64,
    written: std::sync::atomic::AtomicBool,
    left: std::sync::atomic::AtomicBool,
    cover: Mutex<BTreeMap<usize, Cover>>,
    left_ranges: Mutex<Vec<(usize, usize, u64)>>,
    id: u64,
    card: Option<Card>,
    window: bool,
    changes_only: std::sync::atomic::AtomicBool,
    wc: AtomicU8,
    mapped: bool,
    place: Option<ShadowPlacement>,
    place_keep: Option<std::sync::Arc<crate::inplace::SectionView>>,
    fallback: (u64, crate::residency::Fallback),
    before_me: Mutex<Vec<std::sync::Weak<Shadow>>>,
    taken_over: std::sync::atomic::AtomicBool,
    reads: std::sync::OnceLock<Box<crate::winreads::Reads>>,
}

enum CardCpu {
    Shared(ID3D12Resource),
    Private { address: usize, size: u64 },
    File { _storage: crate::fileback::MappedStorage, size: u64 },
    Lazy { address: usize, size: u64, committed: std::sync::atomic::AtomicBool },
}

pub(crate) static PRIVATE_CPU_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static FILE_CPU_BYTES: AtomicU64 = AtomicU64::new(0);
static CPU_MIRROR_FILES: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub(crate) fn cpu_mirror_files(folder: std::path::PathBuf) -> std::io::Result<()> {
    if !folder.is_absolute() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "CPU mirror folder must be absolute"));
    }
    std::fs::create_dir_all(&folder)?;
    CPU_MIRROR_FILES.set(folder).map_err(|_| std::io::Error::new(std::io::ErrorKind::AlreadyExists, "CPU mirror folder already configured"))
}

impl CardCpu {
    fn private_enabled() -> bool {
        (CPU_MIRROR_FILES.get().is_some() || crate::asked_for!("LEILA_CARD_CPU_HEAP"))
            && crate::host::own_sends() && !crate::host::upcheck::on()
    }

    fn allocate(size: u64) -> Option<(Self, *mut u8)> {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        if Self::private_enabled() {
            if let Some(folder) = CPU_MIRROR_FILES.get() {
                match crate::fileback::MappedStorage::new(folder, usize::try_from(size).ok()?) {
                    Ok(mut storage) => {
                        let data = storage.as_mut_ptr();
                        FILE_CPU_BYTES.fetch_add(size, Ordering::Relaxed);
                        return Some((Self::File { _storage: storage, size }, data));
                    }
                    Err(error) => {
                        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                        if !SAID.swap(true, Ordering::Relaxed) {
                            tracing::warn!(%error, "file-backed CPU mirror unavailable; falling back to private memory");
                        }
                    }
                }
            }
            let data = unsafe { VirtualAlloc(std::ptr::null(), usize::try_from(size).ok()?, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            if !data.is_null() {
                PRIVATE_CPU_BYTES.fetch_add(size, Ordering::Relaxed);
                return Some((Self::Private { address: data as usize, size }, data.cast()));
            }
        }
        let (buffer, data) = host()?.shared_buffer(size)?;
        crate::cardledger::shared_use(&buffer, crate::cardledger::Use::TitleCopy);
        Some((Self::Shared(buffer), data))
    }

    fn shared(&self) -> Option<&ID3D12Resource> {
        match self { Self::Shared(buffer) => Some(buffer), Self::Private { .. } | Self::File { .. } | Self::Lazy { .. } => None }
    }

    fn lazy(size: u64) -> Option<(Self, *mut u8)> {
        use crate::memcalls::sys::{MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        if Self::private_enabled()
            && let Some(folder) = CPU_MIRROR_FILES.get()
            && let Ok(mut storage) = crate::fileback::MappedStorage::new(folder, usize::try_from(size).ok()?)
        {
            let data = storage.as_mut_ptr();
            FILE_CPU_BYTES.fetch_add(size, Ordering::Relaxed);
            NO_MIRROR_NOW.fetch_add(size, Ordering::Relaxed);
            return Some((Self::File { _storage: storage, size }, data));
        }
        let data = unsafe { VirtualAlloc(std::ptr::null(), usize::try_from(size).ok()?, MEM_RESERVE, PAGE_READWRITE) };
        if data.is_null() {
            return None;
        }
        Some((Self::Lazy { address: data as usize, size, committed: std::sync::atomic::AtomicBool::new(false) }, data.cast()))
    }

    fn commit(&self) -> bool {
        use crate::memcalls::sys::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let Self::Lazy { address, size, committed } = self else {
            return true;
        };
        if committed.load(Ordering::Acquire) {
            return true;
        }
        let Ok(bytes) = usize::try_from(*size) else {
            return false;
        };
        if unsafe { VirtualAlloc(*address as *const _, bytes, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
            return false;
        }
        committed.store(true, Ordering::Release);
        PRIVATE_CPU_BYTES.fetch_add(*size, Ordering::Relaxed);
        true
    }

    fn droppable(&self) -> Option<u64> {
        match self {
            Self::Shared(_) => None,
            Self::Private { size, .. } | Self::File { size, .. } => Some(*size),
            Self::Lazy { .. } => Some(0),
        }
    }

    fn discard(&self, data: *mut u8) {
        let Some(size) = self.droppable() else {
            return;
        };
        let Ok(size) = usize::try_from(size) else {
            return;
        };
        match self {
            Self::Private { .. } => {
                use crate::memcalls::sys::{DiscardVirtualMemory, MEM_RESET, PAGE_READWRITE, VirtualAlloc};
                let failed = unsafe { DiscardVirtualMemory(data.cast(), size) } != 0;
                if failed {
                    unsafe { VirtualAlloc(data.cast_const().cast(), size, MEM_RESET, PAGE_READWRITE) };
                }
            }
            Self::File { .. } => {
                use crate::memcalls::sys::VirtualUnlock;
                unsafe { VirtualUnlock(data.cast_const().cast(), size) };
            }
            Self::Shared(_) | Self::Lazy { .. } => {}
        }
    }
}

pub(crate) fn no_mirror() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_NO_MIRROR").is_some_and(|v| v == "1");
        if on {
            tracing::info!(frames = no_mirror_frames(), "LEILA_NO_MIRROR=1: copies in the card's memory keep no CPU mirror while no shader writes them");
        }
        on
    })
}

fn no_mirror_frames() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("LEILA_NO_MIRROR_FRAMES").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n > 0).unwrap_or(1800)
    })
}

const NO_MIRROR_REVIVALS: u32 = 2;

#[derive(Default)]
struct NoMirror {
    off: std::sync::atomic::AtomicBool,
    wrote: AtomicU64,
    revived: std::sync::atomic::AtomicU32,
}

static NO_MIRROR_NOW: AtomicU64 = AtomicU64::new(0);
static NO_MIRROR_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

static NO_MIRROR_SENT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn sent_from_title(bytes: u64) {
    NO_MIRROR_SENT.fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn mirror_bytes() -> [u64; 3] {
    [
        PRIVATE_CPU_BYTES.load(Ordering::Relaxed),
        FILE_CPU_BYTES.load(Ordering::Relaxed),
        NO_MIRROR_NOW.load(Ordering::Relaxed),
    ]
}

pub(crate) fn mirror_line() {
    if !no_mirror() {
        return;
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Ordering::Relaxed);
    if frame < last + 600 || LAST.compare_exchange(last, frame, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let mb = |b: u64| b >> 20;
    let [private, file, off] = mirror_bytes();
    let [releases, released, revivals, revived] = NO_MIRROR_STATS.each_ref().map(|s| s.load(Ordering::Relaxed));
    let sent = NO_MIRROR_SENT.swap(0, Ordering::Relaxed);
    let frames = frame.saturating_sub(last).max(1) as f64;
    tracing::info!(
        "CPU mirrors of copies in the card's memory (LEILA_NO_MIRROR=1): {} MB held ({} MB private, {} MB in files' views, \
         less {} MB not kept now); since the start {releases} let go ({} MB), {revivals} made again for shader writes ({} MB); \
         {:.2} MB a frame sent up out of title memory",
        mb((private + file).saturating_sub(off)),
        mb(private),
        mb(file),
        mb(off),
        mb(released),
        mb(revived),
        sent as f64 / frames / f64::from(1u32 << 20),
    );
}

fn release_idle_mirrors() {
    if !no_mirror() {
        return;
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Ordering::Relaxed);
    if frame < last + 60 || LAST.compare_exchange(last, frame, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let carded: Vec<Arc<Shadow>> =
        CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(std::sync::Weak::upgrade).collect();
    for shadow in carded {
        shadow.release_mirror(frame);
    }
}

impl Drop for CardCpu {
    fn drop(&mut self) {
        if let Self::Private { address, size } = self {
            use crate::memcalls::sys::{MEM_RELEASE, VirtualFree};
            unsafe { VirtualFree(*address as *mut _, 0, MEM_RELEASE) };
            PRIVATE_CPU_BYTES.fetch_sub(*size, Ordering::Relaxed);
        } else if let Self::File { size, .. } = self {
            FILE_CPU_BYTES.fetch_sub(*size, Ordering::Relaxed);
        } else if let Self::Lazy { address, size, committed } = self {
            use crate::memcalls::sys::{MEM_RELEASE, VirtualFree};
            unsafe { VirtualFree(*address as *mut _, 0, MEM_RELEASE) };
            if *committed.get_mut() {
                PRIVATE_CPU_BYTES.fetch_sub(*size, Ordering::Relaxed);
            }
        }
    }
}

type CardSide = (ID3D12Resource, bool);

fn buffer_sides(size: u64, make_card: fn(u64) -> Option<CardSide>, counted: &AtomicU64, direct: bool)
    -> Option<(ID3D12Resource, *mut u8, Option<(CardCpu, bool)>)>
{
    let host = host()?;
    if direct && crate::pagebuf::three() {
        if let Some((gpu, on_card)) = make_card(size) {
            let mirror = if CardCpu::private_enabled() {
                CardCpu::allocate(size)
            } else {
                host.shared_buffer(size).map(|(buffer, data)| {
                    crate::cardledger::shared_use(&buffer, crate::cardledger::Use::CardRefused);
                    (CardCpu::Shared(buffer), data)
                })
            };
            if let Some((cpu, data)) = mirror {
                return Some((gpu, data, Some((cpu, on_card))));
            }
            (if on_card { counted } else { &CARD_SYSTEM_BYTES }).fetch_sub(size, Ordering::Relaxed);
            crate::pagebuf::unmade(&gpu);
            return None;
        }
        if let Some(gpu) = crate::pagebuf::make_direct(size) {
            if let Some((cpu, data)) = CardCpu::lazy(size) {
                return Some((gpu, data, Some((cpu, false))));
            }
            crate::pagebuf::unmade(&gpu);
        }
        let (buffer, data) = host.shared_buffer(size)?;
        crate::cardledger::shared_use(&buffer, crate::cardledger::Use::CardRefused);
        return Some((buffer, data, None));
    }
    if CardCpu::private_enabled() {
        if let Some((gpu, on_card)) = make_card(size) {
            if let Some((cpu, data)) = CardCpu::allocate(size) {
                return Some((gpu, data, Some((cpu, on_card))));
            }
            (if on_card { counted } else { &CARD_SYSTEM_BYTES }).fetch_sub(size, Ordering::Relaxed);
            crate::pagebuf::unmade(&gpu);
            return None;
        }
        let (buffer, data) = host.shared_buffer(size)?;
        crate::cardledger::shared_use(&buffer, crate::cardledger::Use::CardRefused);
        return Some((buffer, data, None));
    }
    let (buffer, data) = host.shared_buffer(size)?;
    crate::cardledger::shared_use(&buffer, crate::cardledger::Use::CardRefused);
    Some(match make_card(size) {
        Some((gpu, on_card)) => (gpu, data, Some((CardCpu::Shared(buffer), on_card))),
        None => (buffer, data, None),
    })
}

struct Card {
    staging: CardCpu,
    before: std::sync::OnceLock<Before>,
    before_lock: Mutex<()>,
    dirty: Mutex<Vec<(usize, usize)>>,
    sent: Mutex<SentRuns>,
    touched: std::sync::atomic::AtomicBool,
    me: std::sync::OnceLock<std::sync::Weak<Shadow>>,
    nomirror: NoMirror,
    size: u64,
    arena: Arena,
    system: bool,
    paged: Option<Arc<crate::pagebuf::Paged>>,
    seen: Option<crate::pagebuf::Seen>,
    onepass: onepass::Slot,
}

pub(crate) enum BeforeSide {
    Own(ID3D12Resource),
    Packed(crate::pack::Slot),
}

struct Before {
    side: BeforeSide,
    gpu: u64,
    held: u64,
}

impl Before {
    fn resource(&self) -> &ID3D12Resource {
        match &self.side {
            BeforeSide::Own(buffer) => buffer,
            BeforeSide::Packed(slot) => slot.resource(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arena {
    No,
    OnCard,
    Spilled,
}

fn card_count(arena: Arena, system: bool, window: bool) -> &'static AtomicU64 {
    match arena {
        Arena::OnCard => &ARENA_CARD_BYTES,
        Arena::Spilled => &ARENA_SPILLED_BYTES,
        Arena::No if system => &CARD_SYSTEM_BYTES,
        Arena::No if window => &WINDOW_CARD_BYTES,
        Arena::No => &CARD_BYTES[0],
    }
}

pub(crate) fn cards() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_CARD_BUFFERS").is_none_or(|v| v != "0"))
}

fn default_card_limits_mb(local_vram_budget: Option<u64>) -> (u64, u64) {
    let Some(budget_bytes) = local_vram_budget else {
        return (16, 512);
    };
    let budget_mb = budget_bytes >> 20;
    const TWELVE_GIB_MB: u64 = 12 * 1024;
    const TWENTY_GIB_MB: u64 = 20 * 1024;
    if budget_mb <= TWELVE_GIB_MB {
        (0, (budget_mb * 18 / 100).clamp(512, 2048))
    } else if budget_mb < TWENTY_GIB_MB {
        (1, 2048)
    } else {
        (1, (budget_mb / 4).min(8192))
    }
}

fn resolve_card_limits(
    local_vram_budget: Option<u64>,
    min_mb_override: Option<u64>,
    max_mb_override: Option<u64>,
) -> (u64, u64) {
    const MIB: u64 = 1 << 20;
    let (default_min_mb, default_max_mb) = default_card_limits_mb(local_vram_budget);
    let min_bytes = min_mb_override
        .unwrap_or(default_min_mb)
        .saturating_mul(MIB)
        .max(512 << 10);
    let max_bytes = max_mb_override.unwrap_or(default_max_mb).saturating_mul(MIB);
    (min_bytes, max_bytes)
}

fn card_limits() -> (u64, u64) {
    static LIMITS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *LIMITS.get_or_init(|| {
        let env_mb = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        let vram_budget = crate::host::host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        let (mut min_bytes, max_bytes) = resolve_card_limits(
            vram_budget,
            env_mb("LEILA_CARD_BUFFERS_MIN_MB"),
            env_mb("LEILA_CARD_BUFFERS_MB"),
        );
        if let Some(kib) = std::env::var("LEILA_CARD_BUFFERS_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok())
            && kib > 0
        {
            min_bytes = kib << 10;
        }
        if card_all() {
            min_bytes = 0;
        }
        tracing::info!(
            vram_budget_mb = vram_budget.map(|b| b >> 20),
            card_buffers_min_kb = min_bytes >> 10,
            card_buffers_max_mb = max_bytes >> 20,
            "card buffer limits"
        );
        (min_bytes, max_bytes)
    })
}

static CARD_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static CARD_SYSTEM_BYTES: AtomicU64 = AtomicU64::new(0);

fn card_held() -> u64 {
    CARD_BYTES[0].load(Ordering::Relaxed).saturating_add(CARD_BYTES[1].load(Ordering::Relaxed))
}

fn card_before_bytes(size: u64) -> u64 {
    card_hash_bytes(size).next_multiple_of(1 << 16)
}

fn card_room_kept_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_CARD_ROOM_FOR_BUFFERS").is_none_or(|v| v != "0"))
}

static CARD_REFUSED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn card_room_kept() -> u64 {
    if !card_room_kept_on() || !cards() {
        return 0;
    }
    let paged = if crate::pagebuf::two() { crate::pagebuf::card_heaps() } else { 0 };
    card_room_kept_of(card_limits().1, card_held().saturating_add(paged), CARD_REFUSED[1].load(Ordering::Relaxed))
}

pub(crate) fn paged_card_most() -> u64 {
    card_limits().1.saturating_add(window_card_most())
}

static PAGED: Mutex<Vec<(u64, u64, std::sync::Weak<Shadow>)>> = Mutex::new(Vec::new());

pub(crate) fn direct_windows() -> Vec<(Arc<Shadow>, Arc<crate::pagebuf::Paged>)> {
    let all: Vec<Arc<Shadow>> =
        PAGED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|(_, _, weak)| weak.upgrade()).collect();
    all.into_iter()
        .filter_map(|s| {
            let paged = s.direct_paged()?.clone();
            Some((s, paged))
        })
        .collect()
}

fn paged_noted(shadow: &Arc<Shadow>) {
    static KEPT: AtomicUsize = AtomicUsize::new(0);
    let mut paged = PAGED.lock().unwrap_or_else(|e| e.into_inner());
    paged.push((shadow.start, shadow.start + shadow.len, Arc::downgrade(shadow)));
    if paged.len() >= 2 * KEPT.load(Ordering::Relaxed).max(256) {
        paged.retain(|(_, _, weak)| weak.strong_count() > 0);
        KEPT.store(paged.len(), Ordering::Relaxed);
    }
}

pub(crate) fn paged_freed(at: u64, len: u64) {
    if len != 0 && crate::pagebuf::three() {
        let end = at.saturating_add(len);
        let hit: Vec<Arc<Shadow>> = PAGED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(start, stop, _)| *start < end && at < *stop)
            .filter_map(|(_, _, weak)| weak.upgrade())
            .collect();
        for shadow in hit {
            if let Some(paged) = shadow.card.as_ref().and_then(|c| c.paged.as_ref()) {
                let from = at.max(shadow.start) - shadow.start;
                let to = end.min(shadow.start + shadow.len) - shadow.start;
                let kept = paged.freed_kept(from as usize, to as usize);
                crate::pagebuf::STATS[24].fetch_add(kept, Ordering::Relaxed);
            }
        }
        return;
    }
    if len == 0 || !crate::pagebuf::two() {
        return;
    }
    let end = at.saturating_add(len);
    let hit: Vec<Arc<Shadow>> = PAGED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(start, stop, _)| *start < end && at < *stop)
        .filter_map(|(_, _, weak)| weak.upgrade())
        .collect();
    for shadow in hit {
        let from = at.max(shadow.start) - shadow.start;
        let to = end.min(shadow.start + shadow.len) - shadow.start;
        shadow.pages_freed(from as usize, to as usize);
    }
}

pub(crate) fn paged_sweep(frame: u64) {
    let every = paged_move_frames();
    if frame == 0 || every == 0 || !crate::pagebuf::two() || !frame.is_multiple_of(every) {
        return;
    }
    let mut left = crate::pagebuf::card_tiles_free().min(paged_move_tiles());
    if left == 0 {
        return;
    }
    let now = crate::host::moment() >> 32;
    let copies: Vec<Arc<Shadow>> =
        PAGED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|(_, _, weak)| weak.upgrade()).collect();
    for shadow in copies {
        if left == 0 {
            break;
        }
        if now.saturating_sub(shadow.used.load(Ordering::Relaxed) >> 32) > 2 {
            continue;
        }
        let Some(paged) = shadow.card.as_ref().and_then(|c| c.paged.as_ref()) else {
            continue;
        };
        let (ranges, asked) = paged.want_card(left);
        left -= asked.min(left);
        shadow.card_changed_runs(ranges.into_iter());
    }
}

fn paged_move_frames() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("LEILA_PAGE_BUFFERS_MOVE_FRAMES").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60))
}

fn paged_move_tiles() -> u32 {
    static N: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("LEILA_PAGE_BUFFERS_MOVE_TILES").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(512))
}

fn sparse_copy(dst: *mut u8, src: *const u8, n: usize) -> u64 {
    const SMALL: usize = 4096;
    thread_local! {
        static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        if scratch.len() < ONEPASS_PIECE {
            scratch.resize(ONEPASS_PIECE, 0);
        }
        let mut spared = 0u64;
        let mut done = 0;
        while done < n {
            let m = (n - done).min(ONEPASS_PIECE);
            crate::host::copy_mapped(scratch.as_mut_ptr(), src.wrapping_add(done), m, false);
            let mut k = 0;
            while k < m {
                let at = dst as usize + done + k;
                let step = (SMALL - at % SMALL).min(m - k);
                let title = &scratch[k..k + step];
                let held = unsafe { std::slice::from_raw_parts_mut(dst.add(done + k), step) };
                if crate::pagebuf::zeros(title) && crate::pagebuf::zeros(held) {
                    spared += step as u64;
                } else {
                    held.copy_from_slice(title);
                }
                k += step;
            }
            done += m;
        }
        spared
    })
}

fn sparse_mirrors() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::pagebuf::two() && crate::toggled!("LEILA_PAGE_BUFFERS_SPARSE"))
}

fn card_room_kept_of(most: u64, held: u64, refused: u64) -> u64 {
    const SEEN: u64 = 1 << 30;
    most.min(SEEN).saturating_sub(held.saturating_add(refused))
}

fn card_copy_line(budget: u64, share: u64, queue_line: u64) -> u64 {
    (budget / 100 * share).min(queue_line)
}

pub(crate) fn copy_line(budget: u64) -> u64 {
    if card_room_kept_on() { budget / 100 * 97 } else { card_copy_line(budget, 80, crate::resource::room_line(budget)) }
}

static CARDED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

static TOUCHED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

fn carded(shadow: &Arc<Shadow>) {
    static KEPT: AtomicUsize = AtomicUsize::new(0);
    let Some(card) = &shadow.card else {
        return;
    };
    if crate::pagemap::on() && !card.system && card.arena != Arena::Spilled && card.me.get().is_none() {
        crate::pagemap::card_copy(shadow.start, shadow.len, true);
    }
    let _ = card.me.set(Arc::downgrade(shadow));
    if card.paged.is_some() && (crate::pagebuf::two() || crate::pagebuf::three()) {
        paged_noted(shadow);
    }
    shadow.start_mirrorless();
    let mut carded = CARDED.lock().unwrap_or_else(|e| e.into_inner());
    carded.push(Arc::downgrade(shadow));
    if carded.len() >= 2 * KEPT.load(Ordering::Relaxed).max(1024) {
        carded.retain(|weak| weak.strong_count() > 0);
        KEPT.store(carded.len(), Ordering::Relaxed);
    }
}

pub(crate) static CARD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub(crate) fn live_span_bytes() -> u64 {
    CARD_BYTES[0].load(Ordering::Relaxed)
        + WINDOW_CARD_BYTES.load(Ordering::Relaxed)
        + ARENA_CARD_BYTES.load(Ordering::Relaxed)
        + WINDOW_MAPPED_BYTES.load(Ordering::Relaxed)
}

pub(crate) fn card_stats() -> [u64; 11] {
    let mut out = [0u64; 11];
    for (i, stat) in CARD_STATS.iter().enumerate() {
        out[i] = stat.swap(0, Ordering::Relaxed);
    }
    out[7] = CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|w| w.strong_count() > 0).count() as u64;
    out[8] = CARD_BYTES[0].load(Ordering::Relaxed)
        + WINDOW_CARD_BYTES.load(Ordering::Relaxed)
        + ARENA_CARD_BYTES.load(Ordering::Relaxed)
        + WINDOW_MAPPED_BYTES.load(Ordering::Relaxed);
    out[9] = CARD_BYTES[1].load(Ordering::Relaxed);
    out[10] = CARD_SYSTEM_BYTES.load(Ordering::Relaxed);
    out
}

pub(crate) fn card_hash_bytes(size: u64) -> u64 {
    (size / PIECE as u64 + 2) * 16
}

fn card_for(size: u64) -> Option<CardSide> {
    if size < 1 << 30
        && crate::pagebuf::two()
        && cards()
        && host().is_some_and(|h| h.card_ready())
    {
        let class = if card_admission(size).is_ok() { crate::pagebuf::Class::OnCard } else { crate::pagebuf::Class::Refused };
        if let Some(buffer) = crate::pagebuf::make(size, class) {
            CARD_SYSTEM_BYTES.fetch_add(size, Ordering::Relaxed);
            return Some((buffer, false));
        }
    }
    if let Some(there) = card_room_for(size) {
        return Some((there, true));
    }
    if !card_all() || size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if !cards() || !host.card_ready() {
        return None;
    }
    if let Some(buffer) = crate::pagebuf::make(size, crate::pagebuf::Class::Refused) {
        CARD_SYSTEM_BYTES.fetch_add(size, Ordering::Relaxed);
        return Some((buffer, false));
    }
    let (buffer, _) = host.shared_buffer(size)?;
    crate::cardledger::shared_use(&buffer, crate::cardledger::Use::SecondSide);
    CARD_SYSTEM_BYTES.fetch_add(size, Ordering::Relaxed);
    Some((buffer, false))
}

fn card_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_CARD_ALL").is_some_and(|v| v == "1"))
}

fn card_copy_size_allowed(size: u64, least: u64) -> bool {
    size >= least && size < 1 << 30
}

fn reserve_card_copy_bytes(bytes: &AtomicU64, size: u64, most: u64) -> bool {
    if bytes.fetch_add(size, Ordering::Relaxed) + size > most {
        bytes.fetch_sub(size, Ordering::Relaxed);
        return false;
    }
    true
}

fn card_admission(size: u64) -> Result<(), crate::residency::Fallback> {
    use crate::residency::Fallback;
    if !cards() {
        return Err(Fallback::SwitchOff);
    }
    let (least, most) = card_limits();
    if !card_copy_size_allowed(size, least) {
        return Err(Fallback::NotEligible);
    }
    let Some(host) = host() else {
        return Err(Fallback::HostUnavailable);
    };
    if !host.card_ready() {
        return Err(Fallback::HostUnavailable);
    }
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > copy_line(budget)
    {
        return Err(Fallback::Budget);
    }
    if card_held().saturating_add(size) > most {
        return Err(Fallback::Cap);
    }
    Ok(())
}

fn card_room_for(size: u64) -> Option<ID3D12Resource> {
    if !cards() {
        return None;
    }
    let (least, most) = card_limits();
    if !card_copy_size_allowed(size, least) {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    crate::ahead::want_card();
    let line = host.video_memory().map(|[budget, used, ..]| (budget, used, copy_line(budget)));
    if let Some((budget, used, line)) = line
        && used + size > line
    {
        let n = CARD_REFUSED[0].fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = CARD_REFUSED[1].fetch_add(size, Ordering::Relaxed) + size;
        if n <= 64 || n.is_multiple_of(32) {
            tracing::info!(
                "no card copy for a title buffer of {} KiB: the card has {} MB in use of a budget of {} MB and a copy is made up to \
                 {} MB; the copies made hold {} MB of at most {} MB; {} buffers turned down so far ({} MB), frame {}",
                size >> 10,
                used >> 20,
                budget >> 20,
                line >> 20,
                card_held() >> 20,
                most >> 20,
                n,
                bytes >> 20,
                crate::frame::current()
            );
        }
        return None;
    }
    if !reserve_card_copy_bytes(&CARD_BYTES[0], size, most.saturating_sub(CARD_BYTES[1].load(Ordering::Relaxed))) {
        return None;
    }
    let ahead = if size == crate::ahead::SIZE { crate::ahead::card() } else { None };
    let buffer = ahead.or_else(|| host.uav_buffer(size));
    match &buffer {
        Some(buffer) => crate::cardledger::retag(buffer, crate::cardledger::Kind::BufferCopy),
        None => {
            CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        }
    }
    buffer
}

fn window_card_most() -> u64 {
    if let Some(mb) = crate::hot::over("LEILA_CARD_WINDOWS_MB").and_then(|v| v.trim().parse::<u64>().ok()) {
        return mb << 20;
    }
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("LEILA_CARD_WINDOWS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        let budget = || crate::host::host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        let mb = asked.unwrap_or_else(|| default_window_card_mb(budget()));
        tracing::info!(window_card_mb = mb, asked = asked.is_some(), "card room for windows");
        mb << 20
    })
}

fn default_window_card_mb(local_vram_budget: Option<u64>) -> u64 {
    match local_vram_budget.map(|b| b >> 20) {
        Some(mb) if mb >= 20 * 1024 => 5120,
        Some(mb) if mb > 12 * 1024 => 2560,
        Some(mb) if mb >= 8 * 1024 => (mb * 9 / 100).min(1024),
        _ => 0,
    }
}

fn window_card_percent(budget: u64) -> u64 {
    static SET: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    SET.get_or_init(|| {
        std::env::var("LEILA_CARD_WINDOWS_PERCENT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|percent| percent.clamp(50, 97))
    })
    .unwrap_or_else(|| default_window_card_percent(budget))
}

fn default_window_card_percent(budget: u64) -> u64 {
    match budget >> 20 {
        mb if mb >= 20 * 1024 => 91,
        mb if mb > 12 * 1024 => 89,
        _ => 80,
    }
}

fn window_line(budget: u64, percent: u64, kept: u64, cap: u64) -> u64 {
    let share = |percent: u64| budget / 100 * percent;
    share(percent).saturating_sub(kept).min(cap).max(share(percent.min(80)))
}

fn window_admission(size: u64) -> Result<(), crate::residency::Fallback> {
    use crate::residency::Fallback;
    let most = window_card_most();
    if most == 0 || !cards() {
        return Err(Fallback::SwitchOff);
    }
    let Some(host) = host() else {
        return Err(Fallback::HostUnavailable);
    };
    if !host.card_ready() {
        return Err(Fallback::HostUnavailable);
    }
    let memory = host.video_memory();
    if let Some([budget, used, ..]) = memory
        && (used + size
            > window_line(
                budget,
                window_card_percent(budget),
                card_room_kept() + crate::resource::targets_room_kept(memory),
                crate::resource::room_line(budget),
            )
            || !crate::resource::card_copy_fits(budget, used, size))
    {
        return Err(Fallback::Budget);
    }
    if WINDOW_CARD_BYTES.load(Ordering::Relaxed) + size > most {
        return Err(Fallback::Cap);
    }
    Ok(())
}

static WINDOW_CARD_BYTES: AtomicU64 = AtomicU64::new(0);

static ARENA_CARD_BYTES: AtomicU64 = AtomicU64::new(0);

static ARENA_SPILLED_BYTES: AtomicU64 = AtomicU64::new(0);

fn arena_card_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let mb = std::env::var("LEILA_MEMORY_CARD_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        mb.unwrap_or(4096) << 20
    })
}

pub(crate) fn arena_bytes() -> (u64, u64, u64) {
    (ARENA_CARD_BYTES.load(Ordering::Relaxed), ARENA_SPILLED_BYTES.load(Ordering::Relaxed), arena_card_most())
}

fn take_under(counter: &AtomicU64, len: u64, most: u64) -> bool {
    if counter.fetch_add(len, Ordering::Relaxed) + len > most {
        counter.fetch_sub(len, Ordering::Relaxed);
        return false;
    }
    true
}

fn window_card_for(size: u64) -> Option<CardSide> {
    if crate::pagebuf::two() && cards() && host().is_some_and(|h| h.card_ready())
        && let Some(buffer) = crate::pagebuf::make(size, crate::pagebuf::Class::Windows)
    {
        CARD_SYSTEM_BYTES.fetch_add(size, Ordering::Relaxed);
        return Some((buffer, false));
    }
    if let Some(there) = window_room_for(size) {
        return Some((there, true));
    }
    if !windows_own() || !cards() {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    let (buffer, _) = host.shared_buffer(size)?;
    crate::cardledger::shared_use(&buffer, crate::cardledger::Use::SecondSide);
    CARD_SYSTEM_BYTES.fetch_add(size, Ordering::Relaxed);
    Some((buffer, false))
}

fn window_mapped_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let big_card = host()
            .and_then(|host| host.video_memory())
            .is_some_and(|[budget, ..]| budget >= WINDOW_MAPPED_BIG_CARD);
        let unset = window_mapped_default(
            crate::residency::shared_is_small(),
            crate::residency::small_host_ram(),
            big_card,
        );
        std::env::var("LEILA_WINDOWS_BAR_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(unset) << 20
    })
}

const WINDOW_MAPPED_BIG_CARD: u64 = 14 << 30;

fn window_mapped_default(shared_small: bool, small_ram: bool, big_card: bool) -> u64 {
    if shared_small {
        4096
    } else if small_ram {
        3072
    } else if big_card {
        4096
    } else {
        0
    }
}

#[cfg(test)]
mod window_mapped_default_tests {
    use super::window_mapped_default;

    #[test]
    fn big_cards_get_windows_in_card_memory_small_hosts_as_before() {
        for big_card in [false, true] {
            assert_eq!(window_mapped_default(true, true, big_card), 4096);
            assert_eq!(window_mapped_default(true, false, big_card), 4096);
            assert_eq!(window_mapped_default(false, true, big_card), 3072);
        }
        assert_eq!(window_mapped_default(false, false, true), 4096);
        assert_eq!(window_mapped_default(false, false, false), 0);
    }

    #[test]
    fn bar_percent_and_shared_pressure_behave_as_expected() {
        assert!(super::window_mapped_fits_budget([1000, 880, 1000, 300], 10, 780, Some(90)));
        assert!(!super::window_mapped_fits_budget([1000, 900, 1000, 300], 10, 780, Some(90)));
        assert!(!super::window_mapped_fits_budget([1000, 850, 1000, 500], 0, 900, None));
        assert!(super::window_mapped_fits_budget([1000, 850, 1000, 750], 0, 900, None));
        assert_eq!(super::shared_pressure_idle_ms(Some([1000, 500, 1000, 650])), None);
        assert_eq!(super::shared_pressure_idle_ms(Some([1000, 500, 1000, 720])), Some(5_000));
        assert_eq!(super::shared_pressure_idle_ms(Some([1000, 500, 1000, 820])), Some(2_000));
        assert_eq!(super::shared_pressure_idle_ms(Some([1000, 500, 1000, 900])), Some(500));
    }
}

static WINDOW_MAPPED_BYTES: AtomicU64 = AtomicU64::new(0);

fn window_mapped_percent_explicit() -> Option<u64> {
    static P: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *P.get_or_init(|| {
        std::env::var("LEILA_WINDOWS_BAR_PERCENT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|p| p.clamp(50, 97))
    })
}

fn window_mapped_fits_budget(video: [u64; 4], size: u64, queue_line: u64, explicit_pct: Option<u64>) -> bool {
    let [budget, used, shared_budget, shared_used] = video;
    if budget == 0 {
        return true;
    }
    let limit = if let Some(pct) = explicit_pct {
        budget / 100 * pct
    } else if shared_budget > 0 && shared_used >= shared_budget / 10 * 7 {
        budget / 100 * 90
    } else {
        card_copy_line(budget, 80, queue_line)
    };
    used.saturating_add(size) <= limit
}

fn shared_pressure() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SHARED_PRESSURE").is_some_and(|v| v == "1"))
}

fn shared_pressure_idle_ms(video: Option<[u64; 4]>) -> Option<u64> {
    let [_, _, shared_budget, shared_used] = video?;
    if shared_budget == 0 {
        return None;
    }
    if shared_used >= shared_budget / 100 * 88 {
        Some(500)
    } else if shared_used >= shared_budget / 100 * 80 {
        Some(2_000)
    } else if shared_used >= shared_budget / 100 * 70 {
        Some(5_000)
    } else {
        None
    }
}

fn window_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let most = window_mapped_most();
    if most == 0 {
        return None;
    }
    let host = host()?;
    if !host.mapped_card_memory() {
        return None;
    }
    if let Some(video) = host.video_memory().map(|[b, u, sb, su]| if shared_pressure() { [b, u, sb, su] } else { [b, u, 0, 0] })
        && !window_mapped_fits_budget(video, size, crate::resource::room_line(video[0]), window_mapped_percent_explicit())
    {
        return None;
    }
    if WINDOW_MAPPED_BYTES.fetch_add(size, Ordering::Relaxed) + size > most {
        WINDOW_MAPPED_BYTES.fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let made = host.mapped_card_buffer(size, true);
    match &made {
        Some((buffer, _)) => crate::cardledger::retag(buffer, crate::cardledger::Kind::WindowMapped),
        None => {
            WINDOW_MAPPED_BYTES.fetch_sub(size, Ordering::Relaxed);
        }
    }
    made
}

fn windows_own() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WINDOWS_OWN").is_some_and(|v| v == "1"))
}

fn window_room_for(size: u64) -> Option<ID3D12Resource> {
    let most = window_card_most();
    if most == 0 || !cards() {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    let memory = host.video_memory();
    if let Some([budget, used, ..]) = memory
        && (used + size
            > window_line(
                budget,
                window_card_percent(budget),
                card_room_kept() + crate::resource::targets_room_kept(memory),
                crate::resource::room_line(budget),
            )
            || !crate::resource::card_copy_fits(budget, used, size))
    {
        WINDOW_ROOM_REFUSED[0].fetch_add(1, Ordering::Relaxed);
        WINDOW_ROOM_REFUSED[1].fetch_add(size, Ordering::Relaxed);
        return None;
    }
    if WINDOW_CARD_BYTES.fetch_add(size, Ordering::Relaxed) + size > most {
        WINDOW_CARD_BYTES.fetch_sub(size, Ordering::Relaxed);
        WINDOW_ROOM_REFUSED[0].fetch_add(1, Ordering::Relaxed);
        WINDOW_ROOM_REFUSED[1].fetch_add(size, Ordering::Relaxed);
        return None;
    }
    let buffer = host.uav_buffer(size);
    match &buffer {
        Some(buffer) => crate::cardledger::retag(buffer, crate::cardledger::Kind::Window),
        None => {
            WINDOW_CARD_BYTES.fetch_sub(size, Ordering::Relaxed);
        }
    }
    buffer
}

pub(crate) type DirtyRanges = Arc<Vec<(usize, usize)>>;

fn card_late() -> u32 {
    static FRAMES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *FRAMES.get_or_init(|| {
        late_frames(
            std::env::var("LEILA_CARD_WINDOWS_LATE").ok().and_then(|v| v.trim().parse::<u32>().ok()),
            hot_windows(),
        )
    })
}

fn late_frames(set: Option<u32>, hot: bool) -> u32 {
    match set {
        Some(1) => 2,
        Some(frames) => frames,
        None if hot => 2,
        None => 0,
    }
}

pub(crate) fn hot_windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_CARD_WINDOWS_HOT").is_some_and(|v| v == "1"))
}

fn count_asks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| hot_windows() || crate::cardmeter::times())
}

fn late_order(hot: bool, asks: u64, frames: u32) -> (u64, u64) {
    if hot { (asks, u64::from(frames)) } else { (u64::from(frames), 0) }
}

const LATE_AT_ONCE: usize = 8;

fn card_late_windows() {
    let late = card_late();
    if late == 0 || !cards() || WINDOW_CARD_BYTES.load(Ordering::Relaxed) >= window_card_most() {
        return;
    }
    let frame = crate::host::moment() >> 32;
    let mut due: Vec<((u64, u64), Arc<Shadow>)> = {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .filter(|(_, s)| {
                s.window
                    && s.card.is_none()
                    && s.place.is_none()
                    && !s.mapped
                    && !s.written.load(Ordering::Relaxed)
                    && s.frames.load(Ordering::Relaxed) >= late
                    && frame.saturating_sub(s.used.load(Ordering::Relaxed) >> 32) <= 1
                    && Arc::strong_count(s) == 1
            })
            .map(|(key, s)| (*key, s.clone()))
            .collect()
    };
    if due.is_empty() {
        return;
    }
    let hot = hot_windows();
    due.sort_unstable_by_key(|(_, s)| {
        std::cmp::Reverse(late_order(hot, s.asks.load(Ordering::Relaxed), s.frames.load(Ordering::Relaxed)))
    });
    due.truncate(LATE_AT_ONCE);
    let mut made = Vec::new();
    for (key, old) in due {
        let Some(on_card) = window_room_for(old.len) else {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::CardLateRefused, 1);
            break;
        };
        let (start, len) = (old.start, old.len);
        crate::host::name(&on_card, || format!("title memory {start:#x}+{len:#x} on the card"));
        let gpu = unsafe { on_card.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(on_card, old.data, gpu, start, len);
        shadow.window = true;
        shadow.card = Some(Card {
            staging: CardCpu::Shared(old.buffer.clone()),
            before: std::sync::OnceLock::new(),
            before_lock: Mutex::new(()),
            dirty: Mutex::default(),
            sent: Mutex::default(),
            touched: Default::default(),
            me: std::sync::OnceLock::new(),
            nomirror: NoMirror::default(),
            size: len,
            arena: Arena::No,
            system: false,
            paged: None,
            seen: None,
            onepass: Default::default(),
        });
        for (to, from) in [
            (&shadow.used, &old.used),
            (&shadow.asked[0], &old.asked[0]),
            (&shadow.asked[1], &old.asked[1]),
            (&shadow.unsized_asks, &old.unsized_asks),
            (&shadow.asks, &old.asks),
        ] {
            to.store(from.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        shadow.frames.store(old.frames.load(Ordering::Relaxed), Ordering::Relaxed);
        made.push((key, old, Arc::new(shadow)));
    }
    let mut moved = Vec::new();
    let mut unused = Vec::new();
    {
        let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        for (key, old, shadow) in made {
            if map.get(&key).is_some_and(|s| Arc::ptr_eq(s, &old)) && Arc::strong_count(&old) == 2 {
                carded(&shadow);
                map.insert(key, shadow);
                moved.push(old);
            } else {
                unused.push(shadow);
            }
        }
    }
    drop(unused);
    for old in moved {
        #[cfg(feature = "diagnostics")]
        {
            crate::copystat::add(crate::copystat::C::CardLateMoved, 1);
            crate::copystat::add(crate::copystat::C::CardLateMovedBytes, old.len);
        }
        crate::host::retire(old);
    }
}

static WINDOW_ROOM_REFUSED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn card_windows_idle_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LEILA_CARD_WINDOWS_IDLE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0)
    })
}

#[derive(Default)]
struct SentRuns(Vec<(u64, DirtyRanges)>);

impl SentRuns {
    #[cfg(test)]
    fn note(&mut self, number: u64, ranges: Vec<(usize, usize)>) {
        self.note_joined(number, Arc::new(joined(ranges)));
    }

    fn note_joined(&mut self, number: u64, ranges: DirtyRanges) {
        if ranges.is_empty() {
            return;
        }
        match self.0.iter_mut().find(|s| s.0 == number) {
            Some((_, all)) => {
                let mut merged = Vec::with_capacity(all.len() + ranges.len());
                merged.extend_from_slice(all);
                merged.extend_from_slice(&ranges);
                *all = Arc::new(joined(merged));
            }
            None => self.0.push((number, ranges)),
        }
    }

    fn forget(&mut self, number: u64) {
        self.0.retain(|s| s.0 > number);
    }

    fn near(&self, number: u64, from: usize, to: usize, out: &mut Vec<(usize, usize)>) {
        for (_, ranges) in self.0.iter().filter(|s| s.0 > number) {
            let first = ranges.partition_point(|r| r.1 <= from);
            out.extend(ranges[first..].iter().take_while(|r| r.0 < to).copied());
        }
    }

    #[cfg(test)]
    fn of(all: &[(usize, usize, u64)]) -> SentRuns {
        let mut sent = SentRuns::default();
        for &(a, b, number) in all {
            sent.note(number, vec![(a, b)]);
        }
        sent
    }
}

pub(crate) fn card_dirty(sent_as: u64) -> (Vec<(Arc<Shadow>, DirtyRanges)>, Vec<(Arc<Shadow>, crate::pagebuf::Plan)>) {
    let mut out: Vec<(Arc<Shadow>, DirtyRanges)> = Vec::new();
    let mut pages: Vec<(Arc<Shadow>, crate::pagebuf::Plan)> = Vec::new();
    let mut touched = std::mem::take(&mut *TOUCHED.lock().unwrap_or_else(|e| e.into_inner()));
    touched.sort_unstable_by_key(|weak| weak.as_ptr() as usize);
    touched.dedup_by(|a, b| a.ptr_eq(b));
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    for weak in touched {
        let Some(shadow) = weak.upgrade() else {
            continue;
        };
        let mut planned = false;
        let ranges = shadow
            .card
            .as_ref()
            .filter(|c| c.touched.swap(false, Ordering::AcqRel))
            .map(|c| {
                let mut dirty = c.dirty.lock().unwrap_or_else(|e| e.into_inner());
                let mut ranges = joined(std::mem::take(&mut *dirty));
                if let Some(seen) = &c.seen {
                    unsafe { seen.sent(&ranges, shadow.data) };
                }
                if let Some(paged) = &c.paged {
                    let (kept, mut plan) = unsafe { paged.admit(&ranges, shadow.data) };
                    ranges = kept;
                    paged.sent(&ranges);
                    plan.direct = paged.take_pending();
                    if crate::pagebuf::four()
                        && let Some(host) = host()
                    {
                        paged.take_hot(&host.device, &mut plan);
                    }
                    if !plan.is_empty() {
                        planned = true;
                        pages.push((shadow.clone(), plan));
                    }
                }
                let ranges = Arc::new(ranges);
                if relay() {
                    let mut sent = c.sent.lock().unwrap_or_else(|e| e.into_inner());
                    sent.forget(fetched);
                    sent.note_joined(sent_as, Arc::clone(&ranges));
                }
                ranges
            });
        if let Some(ranges) = ranges
            && (!ranges.is_empty() || planned)
        {
            #[cfg(feature = "diagnostics")]
            for &(a, b) in ranges.iter() {
                crate::backing::sent(shadow.start as usize + a, b - a);
            }
            out.push((shadow, ranges));
        }
    }
    (out, pages)
}

pub(crate) fn stale_pages(most: usize, say: &mut dyn FnMut(&Shadow, usize, usize, (usize, u32, u32))) -> usize {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut all: Vec<Arc<Shadow>> = buffers_read().map.values().filter_map(|e| e.shadow.clone()).collect();
    all.extend(LOOSE.write().unwrap_or_else(|e| e.into_inner()).values().cloned());
    all.retain(|s| s.place.is_none() && s.watched.load(Ordering::Relaxed) == 1 && !s.mirrorless());
    all.sort_by_key(|s| s.id);
    let next = NEXT.load(Ordering::Relaxed);
    let turn = all.partition_point(|s| s.id < next);
    let mut done = 0;
    let mut title = vec![0u8; PAGE];
    for shadow in all[turn..].iter().chain(&all[..turn]) {
        if done >= most {
            NEXT.store(shadow.id, Ordering::Relaxed);
            break;
        }
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        let Some((_, written)) = crate::watch::writes(start, end, true) else {
            continue;
        };
        let written: std::collections::HashMap<usize, u64> = written.into_iter().collect();
        let copied: Vec<u64> = shadow.copied.iter().map(|a| a.load(Ordering::Acquire)).collect();
        for (i, &at) in copied.iter().enumerate() {
            let page = start / PAGE + i;
            if at == 0 || written.get(&page).is_some_and(|&w| w > at) {
                continue;
            }
            let (lo, hi) = ((page * PAGE).max(start), ((page + 1) * PAGE).min(end));
            let title = &mut title[..hi - lo];
            if !crate::host::read_into(lo as *const u8, title) {
                continue;
            }
            done += hi - lo;
            let held = unsafe { std::slice::from_raw_parts(shadow.data.add(lo - start).cast_const(), hi - lo) };
            if held == title {
                continue;
            }
            let word = |b: &[u8], k: usize| u32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]);
            let differ: Vec<usize> = (0..(hi - lo) & !3).step_by(4).filter(|&k| word(held, k) != word(title, k)).collect();
            let again = crate::watch::writes(lo, hi, true).is_none_or(|(_, w)| w.iter().any(|&(p, w)| p == page && w > at));
            if let Some(&k) = differ.first()
                && !again
            {
                say(shadow, lo, differ.len(), (lo + k, word(held, k), word(title, k)));
            }
        }
    }
    done
}

pub(crate) fn send_copied(dst: usize, len: usize) {
    for shadow in carded_copies() {
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        let (from, to) = (dst.max(start), (dst + len).min(end));
        if from >= to {
            continue;
        }
        let busy: Vec<(usize, usize)> =
            shadow.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().filter(|&(a, b)| a < to && b > from).collect();
        for (a, b) in outside(from, to, busy) {
            shadow.copy(a, b);
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn windows_by_use() -> [u64; 10] {
    let mut out = [0u64; 10];
    {
        let loose = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        let mut seen = std::collections::HashSet::new();
        for s in loose.values().filter(|s| seen.insert(Arc::as_ptr(s) as usize)) {
            let idle = crate::host::long_ago(s.used.load(Ordering::Relaxed), 10_000, 4)
                && Arc::strong_count(s) == 1
                && crate::host::references(&s.buffer) == 1;
            let at = (if s.card.is_some() || s.mapped { 0 } else { 4 }) + if idle { 2 } else { 0 };
            out[at] += 1;
            out[at + 1] += s.len;
        }
    }
    out[8] = WINDOW_ROOM_REFUSED[0].load(Ordering::Relaxed);
    out[9] = WINDOW_ROOM_REFUSED[1].load(Ordering::Relaxed);
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum WindowSide {
    Card,
    Paged,
    Bus,
}

impl Shadow {
    fn side(&self) -> WindowSide {
        if self.mapped {
            return WindowSide::Card;
        }
        match &self.card {
            Some(c) if c.paged.is_some() => WindowSide::Paged,
            Some(c) if !c.system => WindowSide::Card,
            _ if self.place.is_none()
                && crate::residency::class_of(&self.buffer) == crate::residency::HeapClass::DeviceLocal =>
            {
                WindowSide::Card
            }
            _ => WindowSide::Bus,
        }
    }
}

type HotRow = (u64, u64, u64, u32, u64, WindowSide);

fn hot_table(rows: &[HotRow], most: usize) -> ([[u64; 3]; 3], Vec<HotRow>) {
    let mut sums = [[0u64; 3]; 3];
    for &(asks, _, len, _, _, side) in rows {
        let at = side as usize;
        sums[at][0] += 1;
        sums[at][1] += len;
        sums[at][2] += asks;
    }
    let mut bus: Vec<HotRow> = rows.iter().copied().filter(|r| r.5 == WindowSide::Bus && r.0 > 0).collect();
    bus.sort_unstable_by_key(|r| std::cmp::Reverse((r.0, r.2)));
    bus.truncate(most);
    (sums, bus)
}

pub(crate) fn hot_windows_report(frames: f64) {
    if !count_asks() || frames <= 0.0 {
        return;
    }
    let rows: Vec<HotRow> = {
        let loose = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        let mut seen = std::collections::HashSet::new();
        loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| {
                let asked = s.asked[1].load(Ordering::Relaxed).saturating_sub(s.asked[0].load(Ordering::Relaxed));
                (
                    s.asks.swap(0, Ordering::Relaxed),
                    s.start,
                    s.len,
                    s.frames.load(Ordering::Relaxed),
                    asked,
                    s.side(),
                )
            })
            .collect()
    };
    let (sums, top) = hot_table(&rows, 16);
    let mb = |b: u64| b as f64 / (1u64 << 20) as f64;
    tracing::info!(
        "windows outside buffers by where shaders read them, asks per frame over {frames:.0} frames (LEILA_CARD_TIMES):          on the card {} windows {:.0} MB {:.0} asks; held page by page {} {:.0} MB {:.0} asks; over the bus {} {:.0} MB {:.0} asks",
        sums[0][0],
        mb(sums[0][1]),
        sums[0][2] as f64 / frames,
        sums[1][0],
        mb(sums[1][1]),
        sums[1][2] as f64 / frames,
        sums[2][0],
        mb(sums[2][1]),
        sums[2][2] as f64 / frames,
    );
    let mut running = 0u64;
    for (asks, start, len, frames_asked, asked, _) in top {
        running += len;
        tracing::info!(
            "  over the bus: {:7.1} asks a frame, {start:#x} {:6.2} MB (asked over {:.2} MB), asked in {frames_asked} frames;              {:.0} MB down the table",
            asks as f64 / frames,
            mb(len),
            mb(asked),
            mb(running),
        );
    }
}

pub(crate) fn page_report(frame: u64) {
    if !crate::pagebuf::measured() || frame == 0 || !frame.is_multiple_of(600) {
        return;
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    if LAST.swap(frame, Ordering::Relaxed) == frame {
        return;
    }
    #[derive(Default, Clone, Copy)]
    struct Sum {
        copies: u64,
        whole: u64,
        held: u64,
        declared: u64,
        either: u64,
        written: [u64; 2],
        all: u64,
        map: [u64; 2],
        given: u64,
    }
    const NAMES: [&str; 6] = [
        "card-refused (second side in the PC's memory)",
        "held page by page",
        "on the card",
        "with one side (the PC's memory)",
        "windows outside buffers, held page by page",
        "windows outside buffers with two sides, held whole",
    ];
    let mut sums = [Sum::default(); 6];
    let mut unmeasured = [0u64; 2];
    let all: Vec<Arc<Shadow>> = buffers_read().map.values().filter_map(|e| e.shadow.clone()).collect();
    let windows: Vec<Arc<Shadow>> = {
        let loose = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        let mut seen = std::collections::HashSet::new();
        loose.values().filter(|s| s.card.is_some() && seen.insert(Arc::as_ptr(s) as usize)).cloned().collect()
    };
    for shadow in all.iter().chain(&windows) {
        if shadow.place.is_some() {
            continue;
        }
        let Some(card) = &shadow.card else {
            sums[3].copies += 1;
            sums[3].whole += shadow.len;
            continue;
        };
        if card.arena != Arena::No {
            continue;
        }
        let sum = &mut sums[match (shadow.window, card.paged.is_some()) {
            (true, true) => 4,
            (true, false) => 5,
            (false, true) => 1,
            (false, false) if card.system => 0,
            (false, false) => 2,
        }];
        sum.copies += 1;
        sum.whole += card.size;
        let written = shadow.written.load(Ordering::Relaxed);
        if written {
            sum.written[0] += 1;
            sum.written[1] += card.size;
        }
        match &card.seen {
            Some(seen) => {
                let [held, declared, either] = seen.bytes();
                sum.held += held;
                sum.declared += declared;
                sum.either += either;
                sum.all += if written { card.size } else { held };
            }
            None => {
                unmeasured[0] += 1;
                unmeasured[1] += card.size;
            }
        }
        if let Some((any, gpu)) = crate::pagemap::written_bytes(shadow.start, shadow.len) {
            sum.map[0] += any;
            sum.map[1] += gpu;
        }
        if let Some(paged) = &card.paged {
            sum.given += paged.bytes().0;
        }
    }
    let mb = |bytes: u64| (bytes + (1 << 19)) >> 20;
    let map = crate::pagemap::on();
    for (name, sum) in NAMES.iter().zip(&sums) {
        if sum.copies == 0 {
            continue;
        }
        let by_map = if map {
            format!("; page map: in pages ever written {} MB, in pages the card wrote {} MB", mb(sum.map[0]), mb(sum.map[1]))
        } else {
            String::new()
        };
        let given = if sum.given != 0 { format!("; tiles with memory now {} MB", mb(sum.given)) } else { String::new() };
        tracing::info!(
            "page buffers measure, frame {frame}: copies of title buffers {name}: {} copies, whole {} MB; in 64 KiB tiles that ever held \
             something as sent {} MB, in tiles the card was declared to write {} MB, in either {} MB (rule range); {} copies with a declared \
             card write are {} MB whole, with the others' held tiles {} MB (rule all){by_map}{given}",
            sum.copies,
            mb(sum.whole),
            mb(sum.held),
            mb(sum.declared),
            mb(sum.either),
            sum.written[0],
            mb(sum.written[1]),
            mb(sum.all),
        );
    }
    if unmeasured[0] != 0 {
        tracing::info!("page buffers measure: {} copies ({} MB) are not measured (made before the measure was on)", unmeasured[0], mb(unmeasured[1]));
    }
    if crate::pagebuf::on() {
        tracing::info!("{}", crate::pagebuf::line());
        tracing::info!("{}", crate::pagebuf::frame_line(frame));
    }
    if crate::pagebuf::two() || crate::pagebuf::three() {
        tracing::info!("{}", crate::pagebuf::class_line());
    }
}

pub(crate) fn idle_cpu_mirrors(idle_ms: u64, idle_frames: u64, out: &mut Vec<(usize, usize)>) {
    let copies: Vec<std::sync::Weak<Shadow>> = CARDED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for weak in copies {
        let Some(shadow) = weak.upgrade() else { continue };
        let Some(card) = &shadow.card else { continue };
        let range = match &card.staging {
            CardCpu::Private { address, size } => (*address, *size as usize),
            CardCpu::File { _storage, size } => (_storage.address(), *size as usize),
            CardCpu::Lazy { address, size, committed } if committed.load(Ordering::Acquire) => (*address, *size as usize),
            CardCpu::Shared(_) | CardCpu::Lazy { .. } => continue,
        };
        if range.1 == 0
            || card.touched.load(Ordering::Relaxed)
            || !crate::host::long_ago(shadow.used.load(Ordering::Relaxed), idle_ms, idle_frames)
        {
            continue;
        }
        let clean = card.dirty.try_lock().is_ok_and(|d| d.is_empty()) && card.sent.try_lock().is_ok_and(|s| s.0.is_empty());
        if clean {
            out.push(range);
        }
    }
}

pub(crate) fn carded_copies() -> Vec<Arc<Shadow>> {
    CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(std::sync::Weak::upgrade).collect()
}

fn joined(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if ranges.len() < 2 {
        return ranges;
    }
    if !ranges.is_sorted() {
        ranges.sort();
    }
    let mut out = 0;
    for i in 1..ranges.len() {
        let (from, to) = ranges[i];
        if from <= ranges[out].1 {
            ranges[out].1 = ranges[out].1.max(to);
        } else {
            out += 1;
            ranges[out] = (from, to);
        }
    }
    ranges.truncate(out + 1);
    ranges
}

#[cfg(test)]
pub(crate) fn joined_piece_runs(mut runs: Vec<CardSpan>) -> Vec<CardSpan> {
    runs.sort_unstable_by_key(|r| r.first);
    let mut out: Vec<CardSpan> = Vec::new();
    for run in runs {
        match out.last_mut() {
            Some(last) if run.first <= last.first + last.pieces => {
                last.pieces = last.pieces.max(run.first + run.pieces - last.first);
                last.to = last.to.max(run.to);
            }
            _ => out.push(run),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardSpan {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) first: u32,
    pub(crate) pieces: u32,
    pub(crate) skew: u32,
}

fn card_span_of(start: usize, from: usize, to: usize) -> CardSpan {
    let pieces = pieces_of(start, from, to);
    CardSpan {
        from: from as u32,
        to: to as u32,
        first: pieces.start as u32,
        pieces: pieces.len() as u32,
        skew: (start % PIECE) as u32,
    }
}

fn card_piece_of(start: usize, len: usize, span: &CardSpan, i: u32) -> (usize, usize) {
    let (lo, hi) = piece_at(start, len, (span.first + i) as usize);
    (lo.max(span.from as usize), hi.min(span.to as usize))
}

fn card_hashed_of(start: usize, size: usize, piece: usize) -> (usize, usize) {
    let (lo, hi) = piece_at(start, size, piece);
    (lo & !15, hi.next_multiple_of(16))
}

fn card_piece_runs_of(start: usize, len: usize, ranges: &[(usize, usize)]) -> Vec<CardSpan> {
    if ranges.is_empty() || len == 0 {
        return Vec::new();
    }
    let first_base = start / PIECE;
    let total_pieces = (start + len - 1) / PIECE - first_base + 1;
    let words = total_pieces.div_ceil(64);
    let mut bits = vec![0u64; words];
    for &(a, b) in ranges {
        let to = b.min(len);
        if to == 0 {
            continue;
        }
        let from = a.min(to - 1);
        let p0 = (start + from) / PIECE - first_base;
        let p1 = (start + to - 1) / PIECE - first_base;
        if p0 == p1 {
            bits[p0 / 64] |= 1u64 << (p0 & 63);
        } else {
            let w0 = p0 / 64;
            let w1 = p1 / 64;
            if w0 == w1 {
                let count = p1 - p0 + 1;
                let mask = if count == 64 { u64::MAX } else { ((1u64 << count) - 1) << (p0 & 63) };
                bits[w0] |= mask;
            } else {
                bits[w0] |= u64::MAX << (p0 & 63);
                for w in &mut bits[w0 + 1..w1] {
                    *w = u64::MAX;
                }
                let tail = (p1 & 63) + 1;
                bits[w1] |= if tail == 64 { u64::MAX } else { (1u64 << tail) - 1 };
            }
        }
    }
    let skew = (start % PIECE) as u32;
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    let emit = |out: &mut Vec<CardSpan>, s: usize, end: usize| {
        let (lo, _) = piece_at(start, len, s);
        let (_, hi) = piece_at(start, len, end - 1);
        out.push(CardSpan {
            from: lo as u32,
            to: hi as u32,
            first: s as u32,
            pieces: (end - s) as u32,
            skew,
        });
    };
    for (wi, &word) in bits.iter().enumerate() {
        let base = wi * 64;
        if word == 0 {
            if let Some(s) = run_start.take() {
                emit(&mut out, s, base);
            }
            continue;
        }
        if word == u64::MAX {
            if run_start.is_none() {
                run_start = Some(base);
            }
            continue;
        }
        let mut rem = word;
        while rem != 0 {
            let tz = rem.trailing_zeros() as usize;
            let ones = (rem >> tz).trailing_ones() as usize;
            let seg_lo = base + tz;
            let seg_hi = seg_lo + ones;
            match run_start {
                Some(s) if seg_lo == base => {
                    if seg_hi < base + 64 {
                        emit(&mut out, s, seg_hi);
                        run_start = None;
                    }
                }
                Some(s) => {
                    emit(&mut out, s, base);
                    if seg_hi == base + 64 {
                        run_start = Some(seg_lo);
                    } else {
                        emit(&mut out, seg_lo, seg_hi);
                        run_start = None;
                    }
                }
                None => {
                    if seg_hi == base + 64 {
                        run_start = Some(seg_lo);
                    } else {
                        emit(&mut out, seg_lo, seg_hi);
                    }
                }
            }
            if tz + ones >= 64 {
                break;
            }
            rem &= u64::MAX << (tz + ones);
        }
    }
    if let Some(s) = run_start {
        emit(&mut out, s, total_pieces);
    }
    out
}

#[cfg(test)]
mod card_tests {
    use super::{CardSpan, PIECE, card_hashed_of, card_piece_of, card_piece_runs_of, card_span_of, joined, joined_piece_runs};

    #[test]
    fn card_piece_runs_bitset_matches_joined_piece_runs() {
        let check = |start: usize, len: usize, ranges: &[(usize, usize)]| {
            let want: Vec<(u32, u32)> = joined_piece_runs(
                ranges
                    .iter()
                    .filter_map(|&(a, b)| {
                        let to = b.min(len);
                        (to > 0).then(|| card_span_of(start, a.min(to - 1), to))
                    })
                    .collect(),
            )
            .into_iter()
            .map(|s| (s.first, s.pieces))
            .collect();
            let got: Vec<(u32, u32)> = card_piece_runs_of(start, len, ranges)
                .into_iter()
                .map(|s| (s.first, s.pieces))
                .collect();
            assert_eq!(got, want, "start={start:#x} len={len:#x} ranges={ranges:?}");
        };

        let start = 0x1000_1234usize;
        let len = PIECE * 200 + 777;
        check(
            start,
            len,
            &[
                (0, 16),
                (PIECE * 63 - 10, PIECE * 65 + 20),
                (PIECE * 66, PIECE * 135),
                (PIECE * 199, len + 1024),
                (PIECE * 3, PIECE * 3 + 4),
                (PIECE * 4, PIECE * 4 + 4),
                (PIECE * 3 + 12, PIECE * 3 + 16),
            ],
        );
        assert!(card_piece_runs_of(start, len, &[]).is_empty());
        assert!(card_piece_runs_of(start, 0, &[(0, 16)]).is_empty());
        assert!(card_piece_runs_of(start, len, &[(0, 0), (16, 0)]).is_empty());

        check(0x2000_0000, PIECE * 128, &[(0, PIECE * 64), (PIECE * 127, PIECE * 128)]);
        check(0x2000_0000, PIECE * 64, &[(0, PIECE * 64)]);
        check(0x2000_0000, PIECE * 64, &[(PIECE * 10, PIECE * 5), (PIECE * 90, PIECE * 99), (0, 0)]);

        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng as usize
        };
        for &(s, l) in &[
            (0x1000_0000usize, PIECE * 64),
            (0x1000_0000, PIECE * 128),
            (0x1000_1234, PIECE * 127 + 1),
            (0x1000_fff0, PIECE * 193 + 33),
            (0x0, PIECE * 3),
        ] {
            for _ in 0..32 {
                let n = next() % 24;
                let mut ranges = Vec::with_capacity(n);
                for _ in 0..n {
                    let a = next() % (l + PIECE * 2);
                    let b = match next() % 6 {
                        0 => a.saturating_add(next() % (PIECE * 80) + 1),
                        1 => next() % (l + PIECE * 2) + 1,
                        _ => a.saturating_add(next() % (PIECE * 3) + 1),
                    };
                    ranges.push((a, b));
                }
                check(s, l, &ranges);
            }
        }
    }

    #[test]
    fn piece_runs_join_without_losing_or_adding_pieces() {
        let run = |first: u32, pieces: u32| CardSpan {
            from: first * 65536,
            to: (first + pieces) * 65536,
            first,
            pieces,
            skew: 7,
        };
        let runs = vec![run(40, 1), run(3, 2), run(4, 1), run(5, 3), run(40, 1), run(9, 1), run(41, 2), run(100, 1)];
        let mut wanted: Vec<u32> = runs.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let joined = joined_piece_runs(runs);
        let got: Vec<u32> = joined.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
        assert_eq!(got, wanted);
        assert_eq!(joined.iter().map(|r| (r.first, r.pieces)).collect::<Vec<_>>(), [(3, 5), (9, 1), (40, 3), (100, 1)]);
        assert!(joined.iter().all(|r| r.skew == 7));
        assert!(joined_piece_runs(Vec::new()).is_empty());
    }

    #[test]
    fn joined_in_place_handles_sorted_and_unsorted_ranges() {
        assert_eq!(joined(Vec::new()), Vec::new());
        assert_eq!(joined(vec![(4, 8)]), vec![(4, 8)]);
        assert_eq!(joined(vec![(0, 4), (4, 8), (12, 16), (14, 20)]), vec![(0, 8), (12, 20)]);
        assert_eq!(joined(vec![(20, 24), (4, 8), (6, 12), (24, 28), (0, 2)]), vec![(0, 2), (4, 12), (20, 28)]);
    }

    fn shader_piece(span: &CardSpan, i: u32) -> (u32, u32) {
        let piece = span.first + i;
        let lo = piece * 65536;
        let lo = if lo > span.skew { lo - span.skew } else { 0 };
        let hi = (piece + 1) * 65536 - span.skew;
        (lo.max(span.from), hi.min(span.to))
    }

    #[test]
    fn the_shader_and_the_merge_cut_the_same_pieces() {
        for start in [0usize, 4096, PIECE - 16, PIECE, 3 * PIECE + 0x1f00, 0xd_b790_df00] {
            let len = 5 * PIECE + 4096;
            for (from, to) in [(0, len), (0, 1), (16, PIECE), (PIECE - 4, PIECE + 4), (2 * PIECE, len), (12345, 4 * PIECE + 7)] {
                let span = card_span_of(start, from, to);
                let mut at = from;
                for i in 0..span.pieces {
                    let (lo, hi) = card_piece_of(start, len, &span, i);
                    assert_eq!(lo, at, "{start:#x} {from} {to} piece {i}");
                    assert!(hi > lo && hi - lo <= PIECE);
                    assert_eq!(shader_piece(&span, i), (lo as u32, hi as u32), "{start:#x} {from} {to} piece {i}");
                    at = hi;
                }
                assert_eq!(at, to, "{start:#x} {from} {to}");
            }
        }
    }

    #[test]
    fn a_piece_is_hashed_here_as_on_the_card() {
        for start in [0usize, 0x10_0000, 0xd_5edb_c780, 0x12_3456_7008] {
            for size in [1usize << 16, 5 << 16, 0x20_0000] {
                let span = card_span_of(start, 0, size);
                for i in 0..span.pieces {
                    let (piece, skew, size) = (span.first + i, span.skew, size as u32);
                    let lo = (piece * 65536).saturating_sub(skew);
                    let hi = ((piece + 1) * 65536 - skew).min(size);
                    let shader = (lo & !15, (hi + 15) & !15);
                    let here = card_hashed_of(start, size as usize, piece as usize);
                    assert_eq!((here.0 as u32, here.1 as u32), shader, "start {start:#x} size {size:#x} piece {piece}");
                }
            }
        }
    }

    #[test]
    fn ranges_join_where_they_touch() {
        assert_eq!(joined(vec![(8, 12), (0, 4), (4, 6), (10, 20), (30, 31)]), [(0, 6), (8, 20), (30, 31)]);
        assert!(joined(Vec::new()).is_empty());
    }
}

pub(crate) fn relay() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_RELAY").map_or(!cfg!(test), |v| v == "1" || v == "2") && !keeps())
}

static PREPARED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn preparing(number: u64) {
    PREPARED.store(number, Ordering::Relaxed);
}

static RELAY_FETCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn relay_fetched(number: u64) {
    RELAY_FETCHED.fetch_max(number, Ordering::AcqRel);
}

#[derive(Default)]
struct Flights(std::collections::HashMap<(usize, usize), (u32, u64)>);

impl Flights {
    fn declare(&mut self, range: (usize, usize), number: u64) {
        let f = self.0.entry(range).or_insert((0, number));
        if f.0 == 0 || f.1 != number {
            *f = (f.0 + 1, number);
        }
    }

    fn done(&mut self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut free = Vec::new();
        for range in ranges {
            match self.0.get_mut(range) {
                Some(f) if f.0 > 1 => f.0 -= 1,
                Some(_) => {
                    self.0.remove(range);
                    free.push(*range);
                }
                None => free.push(*range),
            }
        }
        free.sort_unstable();
        free
    }
}

fn merge_piece(now: &[u8], held: &mut [u8], title: &mut [u8]) -> bool {
    let mut differs = 0u8;
    for ((n, h), t) in now.iter().zip(held.iter_mut()).zip(title.iter_mut()) {
        let wrote = if *n != *h { 0xffu8 } else { 0 };
        let merged = (*t & !wrote) | (*n & wrote);
        differs |= merged ^ *t;
        *t = merged;
        *h = (*h & !wrote) | (*n & wrote);
    }
    differs != 0
}

fn outside(from: usize, to: usize, mut skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut out = Vec::new();
    let mut at = from;
    for (a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

fn outside_sorted_into(from: usize, to: usize, skip: &[(usize, usize)], out: &mut Vec<(usize, usize)>) {
    out.clear();
    let mut at = from;
    let first = skip.partition_point(|&(_, b)| b <= from);
    for &(a, b) in &skip[first..] {
        if a >= to {
            break;
        }
        if a > at {
            out.push((at - from, a - from));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at - from, to - from));
    }
}

fn push_dirty_runs(dirty: &mut Vec<(usize, usize)>, runs: impl IntoIterator<Item = (usize, usize)>) {
    for (from, to) in runs {
        if from >= to {
            continue;
        }
        match dirty.last_mut() {
            Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
            _ => dirty.push((from, to)),
        }
    }
}

#[cfg(test)]
mod relay_tests {
    use super::{Flights, changed_runs, joined, merge_piece, outside, outside_sorted_into, push_dirty_runs};

    #[test]
    fn outside_sorted_into_matches_outside() {
        let raw = vec![(150, 200), (50, 120), (110, 140), (260, 300), (20, 40)];
        let sorted = joined(raw.clone());
        let mut out = Vec::new();
        for (from, to) in [(0, 320), (40, 260), (100, 210), (140, 150), (300, 400)] {
            outside_sorted_into(from, to, &sorted, &mut out);
            let expected: Vec<(usize, usize)> = outside(from, to, raw.clone())
                .into_iter()
                .map(|(a, b)| (a - from, b - from))
                .collect();
            assert_eq!(out, expected, "range {from}..{to}");
        }
        outside_sorted_into(64, 128, &[], &mut out);
        assert_eq!(out, vec![(0, 64)]);
    }

    #[test]
    fn push_dirty_runs_coalesces_adjacent_and_overlapping_ranges() {
        let mut dirty = Vec::new();
        push_dirty_runs(&mut dirty, [(10, 20), (20, 30), (25, 40), (50, 50), (60, 70), (55, 65)]);
        assert_eq!(dirty, vec![(10, 40), (55, 70)]);
    }

    #[test]
    fn a_range_stays_closed_until_every_flight_that_declared_it_is_done() {
        let (a, b) = ((0x1000, 0x2000), (0x1800, 0x3000));
        let mut flights = Flights::default();
        for _ in 0..3 {
            flights.declare(a, 7);
        }
        flights.declare(b, 7);
        flights.declare(a, 8);
        assert_eq!(flights.done(&[a, b]), vec![b]);
        flights.declare(a, 9);
        assert_eq!(flights.done(&[a]), vec![]);
        assert_eq!(flights.done(&[a]), vec![a]);
        assert!(flights.0.is_empty());
        flights.declare(a, 1);
        flights.declare(a, 2);
        assert_eq!(flights.done(&[a]), vec![]);
        assert_eq!(flights.done(&[a]), vec![a]);
        assert_eq!(flights.done(&[b]), vec![b]);
    }

    #[test]
    fn the_merge_stores_only_what_the_card_changed() {
        let held0: Vec<u8> = (0..200u32).map(|i| (i * 5 + 1) as u8).collect();
        let mut now = held0.clone();
        for at in [0usize, 3, 4, 5, 64, 199] {
            now[at] ^= 0x33;
        }
        let mut title = held0.clone();
        for at in [1usize, 5, 100] {
            title[at] = 0xee;
        }
        let title0 = title.clone();
        let mut held = held0.clone();
        assert!(merge_piece(&now, &mut held, &mut title));
        for at in 0..200 {
            if now[at] != held0[at] {
                assert_eq!((title[at], held[at]), (now[at], now[at]), "the card's byte at {at}");
            } else {
                assert_eq!((title[at], held[at]), (title0[at], held0[at]), "untouched at {at}");
            }
        }
        let (title1, held1) = (title.clone(), held.clone());
        assert!(!merge_piece(&now, &mut held, &mut title));
        assert_eq!((title, held), (title1, held1));
    }

    #[test]
    fn ranges_are_cut_out() {
        assert_eq!(outside(10, 50, vec![]), vec![(10, 50)]);
        assert_eq!(outside(10, 50, vec![(0, 10), (50, 60)]), vec![(10, 50)]);
        assert_eq!(outside(10, 50, vec![(30, 35), (0, 12), (34, 40), (48, 99)]), vec![(12, 30), (40, 48)]);
        assert_eq!(outside(10, 50, vec![(0, 99)]), vec![]);
    }

    #[test]
    fn two_flights_overlapping_ranges_and_a_cpu_write_in_between() {
        const N: usize = 64;
        let base: Vec<u8> = (0..N as u32).map(|i| i as u8).collect();
        let (mut copy, mut title) = (base.clone(), base.clone());
        let (a, b) = ((0usize, 40usize), (24usize, 64usize));
        let mut snap = base.clone();
        for at in (4..12).chain(30..34) {
            copy[at] = 0xa0;
        }
        for at in [8usize, 9, 20, 50] {
            title[at] = 0x77;
        }
        for (at, n) in changed_runs(&title, &snap) {
            copy[at..at + n].copy_from_slice(&title[at..at + n]);
            snap[at..at + n].copy_from_slice(&title[at..at + n]);
        }
        for at in 32..36 {
            copy[at] = 0xb0;
        }
        let seen = copy.clone();
        {
            let mut t = title[a.0..a.1].to_vec();
            assert!(merge_piece(&seen[a.0..a.1], &mut snap[a.0..a.1], &mut t));
            title[a.0..a.1].copy_from_slice(&t);
        }
        assert_eq!(copy, seen, "the merge stores nothing into the copy");
        for at in (4..8).chain(10..12).chain(30..32) {
            assert_eq!(title[at], 0xa0, "A's byte at {at}");
        }
        assert_eq!((title[8], title[9], title[20], title[50]), (0x77, 0x77, 0x77, 0x77));
        for at in 32..36 {
            assert_eq!(title[at], 0xb0, "B's byte so far at {at}");
        }
        for at in 36..44 {
            copy[at] = 0xb1;
        }
        title[40] = 0x55;
        for (at, n) in changed_runs(&title[b.0..b.1], &snap[b.0..b.1]) {
            let at = at + b.0;
            copy[at..at + n].copy_from_slice(&title[at..at + n]);
            snap[at..at + n].copy_from_slice(&title[at..at + n]);
        }
        let seen = copy.clone();
        {
            let mut t = title[b.0..b.1].to_vec();
            assert!(merge_piece(&seen[b.0..b.1], &mut snap[b.0..b.1], &mut t));
            title[b.0..b.1].copy_from_slice(&t);
        }
        for at in 32..36 {
            assert_eq!(title[at], 0xb0);
        }
        for at in (36..40).chain(41..44) {
            assert_eq!(title[at], 0xb1, "B's byte at {at}");
        }
        assert_eq!(title[40], 0x55, "the title wrote it last");
        assert_eq!(copy[a.0..b.1], title[a.0..b.1]);
        assert_eq!(snap[a.0..b.1], title[a.0..b.1]);
        let mut t = title.clone();
        assert!(!merge_piece(&copy, &mut snap, &mut t));
    }

    #[test]
    fn title_bytes_not_yet_on_the_card_are_not_taken_for_shader_writes() {
        const N: usize = 48;
        let base: Vec<u8> = (0..N as u32).map(|i| (i + 100) as u8).collect();
        let (mut card, mut cpu, mut title) = (base.clone(), base.clone(), base.clone());
        for at in 10..14 {
            card[at] = 0xa0;
        }
        title[12] = 0x77;
        title[30] = 0x78;
        let mut noted = Vec::new();
        for (at, n) in changed_runs(&title, &cpu) {
            cpu[at..at + n].copy_from_slice(&title[at..at + n]);
            noted.push((at, at + n, 5u64));
        }
        let fetched = card.clone();
        let fetched_after = 4u64;
        for &(a, b, _) in &noted {
            card[a..b].copy_from_slice(&cpu[a..b]);
        }
        let skip: Vec<(usize, usize)> = noted.iter().filter(|s| s.2 > fetched_after).map(|s| (s.0, s.1)).collect();
        let mut changed = false;
        for (a, b) in outside(0, N, skip) {
            let mut t = title[a..b].to_vec();
            changed |= merge_piece(&fetched[a..b], &mut cpu[a..b], &mut t);
            title[a..b].copy_from_slice(&t);
        }
        assert!(changed);
        for at in [10usize, 11, 13] {
            assert_eq!((title[at], cpu[at]), (0xa0, 0xa0));
        }
        assert_eq!((title[12], cpu[12], card[12]), (0x77, 0x77, 0x77));
        assert_eq!((title[30], cpu[30], card[30]), (0x78, 0x78, 0x78));
        assert_eq!(card, cpu);
        assert_eq!(card, title);
        let mut wrong_title = title.clone();
        let mut wrong_cpu = cpu.clone();
        merge_piece(&fetched, &mut wrong_cpu, &mut wrong_title);
        assert_eq!(wrong_title[30], base[30]);
    }
}

static POOL: Mutex<SnapshotPool> = Mutex::new(SnapshotPool {
    idle: Vec::new(),
    critical: false,
});

struct IdleSnapshot {
    bytes: Vec<u8>,
    returned_ms: u64,
}

struct SnapshotPool {
    idle: Vec<IdleSnapshot>,
    critical: bool,
}

const SNAPSHOT_WARM_BYTES: usize = 64 << 20;
const SNAPSHOT_IDLE_MS: u64 = 3_000;

impl SnapshotPool {
    fn take_fit(&mut self, n: usize) -> Option<Vec<u8>> {
        let most = n.saturating_mul(4).max(1 << 20);
        let (index, _) = self.idle
            .iter()
            .enumerate()
            .filter(|(_, v)| v.bytes.capacity() >= n && v.bytes.capacity() <= most)
            .min_by_key(|(_, v)| v.bytes.capacity())?;
        Some(self.idle.swap_remove(index).bytes)
    }

    fn sweep(&mut self, now: u64, pressured: bool, critical: bool) -> Vec<IdleSnapshot> {
        self.critical = critical;
        if critical {
            return std::mem::take(&mut self.idle);
        }
        if !pressured || self.idle.iter().map(|v| v.bytes.capacity()).sum::<usize>() <= SNAPSHOT_WARM_BYTES {
            return Vec::new();
        }

        self.idle.sort_unstable_by_key(|v| (v.bytes.capacity(), std::cmp::Reverse(v.returned_ms)));
        let mut warm_bytes = 0usize;
        self.idle.extract_if(.., |v| {
            let next = warm_bytes.saturating_add(v.bytes.capacity());
            if next <= SNAPSHOT_WARM_BYTES {
                warm_bytes = next;
                false
            } else {
                now.saturating_sub(v.returned_ms) >= SNAPSHOT_IDLE_MS
            }
        }).collect()
    }
}

fn pooled(n: usize) -> Vec<u8> {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let mut v = pool.take_fit(n).unwrap_or_else(|| Vec::with_capacity(n));
    v.clear();
    v
}

fn snapshots_kept() -> usize {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| std::env::var("LEILA_SNAPSHOT_POOL").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1024))
}

fn give_back(v: Vec<u8>) {
    const KEPT: usize = 512 << 20;
    static CAP: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let cap = *CAP.get_or_init(|| {
        std::env::var("LEILA_LOWSPEC_SNAPSHOT_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|mb| mb.min(512) << 20)
    });
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if pool.critical {
        drop(pool);
        return;
    }
    pool.idle.push(IdleSnapshot { bytes: v, returned_ms: crate::host::coarse_ms() });
    pool.idle.sort_by_key(|v| std::cmp::Reverse(v.bytes.capacity()));
    let (mut kept, mut total) = (0, 0usize);
    for v in pool.idle.iter().take(snapshots_kept()) {
        total = total.saturating_add(v.bytes.capacity());
        if cap.map_or(kept > 0 && total > KEPT, |cap| total > cap) {
            break;
        }
        kept += 1;
    }
    let gone = pool.idle.split_off(kept);
    drop(pool);
    drop(gone);
}

pub(crate) fn trim_snapshot_pool(pressured: bool) {
    let critical = pressured && crate::residency::critical_commit();
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let gone = pool.sweep(crate::host::coarse_ms(), pressured, critical);
    drop(pool);
    drop(gone);
}

#[cfg(test)]
mod snapshot_pool_tests {
    use super::*;

    const MIB: usize = 1 << 20;

    fn pool_with_sizes(sizes: &[usize]) -> SnapshotPool {
        SnapshotPool {
            idle: sizes.iter().map(|&size| IdleSnapshot {
                bytes: Vec::with_capacity(size * MIB),
                returned_ms: 0,
            }).collect(),
            critical: false,
        }
    }

    #[test]
    fn sweep_keeps_small_buffers_after_swap_remove() {
        let mut pool = pool_with_sizes(&[174, 96, 80, 4]);
        let active = pool.take_fit(174 * MIB).unwrap();
        assert_eq!(pool.sweep(SNAPSHOT_IDLE_MS, true, false).len(), 2);
        assert!(pool.take_fit(174 * MIB).is_none());
        assert_eq!(pool.take_fit(MIB).unwrap().capacity(), 4 * MIB);
        assert_eq!(active.capacity(), 174 * MIB);
    }

    #[test]
    fn sweep_keeps_repeated_large_requests_until_they_go_idle() {
        let mut pool = pool_with_sizes(&[174, 4]);
        for now in (1..=7).map(|second| second * 1_000) {
            assert!(pool.sweep(now, true, false).is_empty());
            assert!(pool.take_fit(8 * MIB).is_none());
            let bytes = pool.take_fit(174 * MIB).unwrap();
            pool.idle.push(IdleSnapshot { bytes, returned_ms: now });
        }

        assert_eq!(pool.sweep(7_000 + SNAPSHOT_IDLE_MS, true, false).len(), 1);
        assert!(pool.take_fit(174 * MIB).is_none());
        assert_eq!(pool.take_fit(MIB).unwrap().capacity(), 4 * MIB);
    }

    #[test]
    fn critical_sweep_drains_even_recent_buffers_and_clears_on_recovery() {
        let mut pool = pool_with_sizes(&[174, 4]);
        assert_eq!(pool.sweep(1_000, true, true).len(), 2);
        assert!(pool.idle.is_empty());
        assert!(pool.critical);
        assert!(pool.sweep(2_000, false, false).is_empty());
        assert!(!pool.critical);
    }
}

const NOT_WATCHED: u8 = 2;
const GUARDED: u8 = 3;

const DIFF_CHUNK: usize = 32;

fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    let (offset, a, b) = match a_chunks.iter().zip(b_chunks).position(|(x, y)| x != y) {
        Some(i) => (i * DIFF_CHUNK, &a_chunks[i][..], &b_chunks[i][..]),
        None => (len - a_tail.len(), a_tail, b_tail),
    };
    a.iter().zip(b).position(|(x, y)| x != y).map(|i| offset + i)
}

fn last_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    if let Some(i) = a_tail.iter().zip(b_tail).rposition(|(x, y)| x != y) {
        return Some(len - a_tail.len() + i);
    }
    let chunk = a_chunks.iter().zip(b_chunks).rposition(|(x, y)| x != y)?;
    a_chunks[chunk]
        .iter()
        .zip(&b_chunks[chunk])
        .rposition(|(x, y)| x != y)
        .map(|i| chunk * DIFF_CHUNK + i)
}

fn scan_boundary(start: usize, from: usize, at: usize) -> usize {
    at.saturating_sub((start + at) % PIECE).max(from)
}

#[cfg(test)]
mod difference_tests {
    use super::{PIECE, first_difference, last_difference, scan_boundary};

    #[test]
    fn unaligned_parallel_scan_covers_the_first_piece() {
        let span = 48 << 20;
        for start in [0, 1, 31, PIECE - 1] {
            for from in [0, 1, 31, PIECE - 1, PIECE + 3] {
                let end = from + span;
                let cuts = [
                    scan_boundary(start, from, from),
                    scan_boundary(start, from, from + span / 3),
                    scan_boundary(start, from, from + 2 * span / 3),
                    end,
                ];
                assert_eq!(cuts[0], from);
                assert!(cuts.windows(2).all(|pair| pair[0] < pair[1]));
                assert_eq!((start + cuts[1]) % PIECE, 0);
                assert_eq!((start + cuts[2]) % PIECE, 0);
            }
        }
    }

    #[test]
    fn differences_are_found_as_byte_by_byte() {
        let base: Vec<u8> = (0..98u32).map(|i| (i * 7 + 3) as u8).collect();
        for len in [0, 1, 31, 32, 33, 63, 64, 65, 97] {
            let a = &base[1..1 + len];
            let same = a.to_vec();
            assert_eq!(first_difference(&same, a), None);
            assert_eq!(last_difference(&same, a), None);
            for at in 0..len {
                for other in at..len {
                    let mut b = a.to_vec();
                    b[at] ^= 0x80;
                    b[other] ^= 0x01;
                    let first = a.iter().zip(&b).position(|(x, y)| x != y);
                    let last = a.iter().zip(&b).rposition(|(x, y)| x != y);
                    assert_eq!(first_difference(a, &b), first, "{len} {at} {other}");
                    assert_eq!(last_difference(a, &b), last, "{len} {at} {other}");
                }
            }
        }
    }

    #[test]
    fn differences_ignore_bytes_past_the_shorter_slice() {
        let a = [0; 65];
        let mut b = [0; 67];
        b[65] = 1;
        assert_eq!(first_difference(&a, &b), None);
        assert_eq!(last_difference(&b, &a), None);
        b[32] = 1;
        b[64] = 1;
        assert_eq!(first_difference(&b, &a), Some(32));
        assert_eq!(last_difference(&a, &b), Some(64));
    }
}

const PIECE: usize = 64 << 10;

fn for_pieces_of(from: usize, to: usize, mut f: impl FnMut(usize, usize)) {
    let mut at = from;
    while at < to {
        let next = ((at / PIECE + 1) * PIECE).min(to);
        f(at, next);
        at = next;
    }
}

unsafe fn copy_wide(src: *const u8, dst: *mut u8, len: usize) {
    const PER_THREAD: usize = 16 << 20;
    let threads = (len / PER_THREAD).clamp(1, 6);
    if threads == 1 {
        unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
        return;
    }
    let (src, dst, each) = (src as usize, dst as usize, len.div_ceil(threads));
    std::thread::scope(|s| {
        for i in 0..threads {
            let at = (i * each).min(len);
            let n = each.min(len - at);
            s.spawn(move || {
                unsafe { std::ptr::copy_nonoverlapping((src + at) as *const u8, (dst + at) as *mut u8, n) };
            });
        }
    });
}

pub(crate) fn wide_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WIDE_BACK").is_none_or(|v| v != "0"))
}

type Job = Box<dyn FnOnce() + Send>;

const MAX_SCOPED: usize = 16;
const _: () = assert!(MAX_SCOPED <= 32);

#[derive(Clone, Copy)]
struct ScopedWork(*const (dyn Fn(usize, usize) + Sync));

unsafe impl Send for ScopedWork {}

#[derive(Clone, Copy)]
struct ScopedPick {
    slot: usize,
    work: ScopedWork,
    len: usize,
    grain: usize,
    chunks: usize,
    ancestors: u32,
}

struct ScopedTask {
    work: ScopedWork,
    len: usize,
    grain: usize,
    chunks: usize,
    ancestors: u32,
    waiting: bool,
}

#[repr(align(64))]
struct ScopedAtomics {
    rem: std::sync::atomic::AtomicIsize,
    running: AtomicUsize,
    children: std::sync::atomic::AtomicU32,
    panicked: std::sync::atomic::AtomicBool,
}

impl ScopedAtomics {
    const fn new() -> Self {
        Self {
            rem: std::sync::atomic::AtomicIsize::new(0),
            running: AtomicUsize::new(0),
            children: std::sync::atomic::AtomicU32::new(0),
            panicked: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

#[repr(align(64))]
struct AlignedU64(AtomicU64);

thread_local! {
    static SCOPED_ANCESTORS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct AncestorsGuard(u32);

impl AncestorsGuard {
    fn enter(next: u32) -> Self {
        let prev = SCOPED_ANCESTORS.get();
        SCOPED_ANCESTORS.set(next);
        Self(prev)
    }
}

impl Drop for AncestorsGuard {
    fn drop(&mut self) {
        SCOPED_ANCESTORS.set(self.0);
    }
}

struct WorkQueue {
    jobs: std::collections::VecDeque<Job>,
    scoped: [Option<ScopedTask>; MAX_SCOPED],
}

struct Workers {
    queue: Mutex<WorkQueue>,
    more: std::sync::Condvar,
    idle: std::sync::Condvar,
    there: std::sync::atomic::AtomicUsize,
    scoped_ready: std::sync::atomic::AtomicU32,
    hot: AtomicUsize,
    busy_at: AlignedU64,
    scoped: [ScopedAtomics; MAX_SCOPED],
}

fn now_us() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

static HOT_US: AtomicU64 = AtomicU64::new(u64::MAX);

pub(crate) fn passes_hot_us() -> u64 {
    let v = HOT_US.load(Ordering::Relaxed);
    if v != u64::MAX {
        return v;
    }
    let v = std::env::var("LEILA_PASSES_HOT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    HOT_US.store(v, Ordering::Relaxed);
    v
}

#[cfg(test)]
pub(crate) fn set_passes_hot(hot: Option<u64>) {
    HOT_US.store(hot.unwrap_or(u64::MAX), Ordering::Relaxed);
}

pub(crate) struct Hot(bool);

pub(crate) fn hot() -> Hot {
    if passes_hot_us() == 0 {
        return Hot(false);
    }
    let workers = workers();
    workers.busy_at.0.store(now_us(), Ordering::Relaxed);
    if workers.hot.fetch_add(1, Ordering::AcqRel) == 0 {
        let _queue = workers.queue.lock().unwrap_or_else(|e| e.into_inner());
        workers.more.notify_all();
    }
    Hot(true)
}

impl Drop for Hot {
    fn drop(&mut self) {
        if self.0 {
            workers().hot.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn stay_awake(workers: &Workers) -> bool {
    let most = passes_hot_us();
    most != 0
        && workers.hot.load(Ordering::Acquire) > 0
        && now_us().saturating_sub(workers.busy_at.0.load(Ordering::Relaxed)) < most
}

fn spin(there: impl Fn() -> bool) {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| std::env::var("LEILA_WIDE_SPIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    spin_for(most, there);
}

pub(crate) fn spin_for(most: u64, there: impl Fn() -> bool) {
    if most == 0 {
        return;
    }
    let began = std::time::Instant::now();
    while !there() && (began.elapsed().as_micros() as u64) < most {
        for _ in 0..16 {
            std::hint::spin_loop();
        }
    }
}

pub(crate) fn wait_spin() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let most = std::env::var("LEILA_WAIT_SPIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0u64).min(2000);
        if most > 0 {
            tracing::info!(
                micros = most,
                "the thread that spreads work over helpers waits awake for the last of it (LEILA_WAIT_SPIN)"
            );
        }
        most
    })
}

fn wide_threads() -> usize {
    static ASKED: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        let n = std::env::var("LEILA_WIDE_THREADS").ok()?.trim().parse::<usize>().ok()?.clamp(1, 32);
        tracing::info!(n, "threads kept for refreshes on several threads (LEILA_WIDE_THREADS)");
        Some(n)
    });
    asked.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get() * 3 / 8).clamp(2, 8))
}

fn pick_scoped(q: &WorkQueue, workers: &Workers, ancestor: Option<usize>) -> Option<ScopedPick> {
    let required = ancestor.map_or(0u32, |s| 1u32 << s);
    let mut best: Option<(usize, u32)> = None;
    for (idx, slot) in q.scoped.iter().enumerate() {
        let Some(task) = slot.as_ref() else {
            continue;
        };
        if (task.ancestors & required) != required || workers.scoped[idx].rem.load(Ordering::Relaxed) <= 0 {
            continue;
        }
        let depth = task.ancestors.count_ones();
        if best.is_none_or(|(_, d)| depth > d) {
            best = Some((idx, depth));
        }
    }
    let (idx, _) = best?;
    let task = q.scoped[idx].as_ref()?;
    workers.scoped[idx].running.fetch_add(1, Ordering::AcqRel);
    Some(ScopedPick {
        slot: idx,
        work: task.work,
        len: task.len,
        grain: task.grain,
        chunks: task.chunks,
        ancestors: task.ancestors,
    })
}

struct HelperGuard<'a> {
    workers: &'a Workers,
    slot: usize,
    completed: bool,
}

impl Drop for HelperGuard<'_> {
    fn drop(&mut self) {
        let atomics = &self.workers.scoped[self.slot];
        if !self.completed {
            atomics.rem.store(0, Ordering::Release);
            self.workers.scoped_ready.fetch_and(!(1u32 << self.slot), Ordering::Release);
            atomics.panicked.store(true, Ordering::Release);
        }
        self.workers.busy_at.0.store(now_us(), Ordering::Relaxed);
        if atomics.running.fetch_sub(1, Ordering::AcqRel) == 1 {
            let q = self.workers.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.scoped[self.slot].as_ref().is_some_and(|s| s.waiting) {
                self.workers.idle.notify_all();
            }
        }
    }
}

fn run_scoped_helper(workers: &Workers, pick: ScopedPick) {
    let mut guard = HelperGuard {
        workers,
        slot: pick.slot,
        completed: false,
    };
    let _ancestors = AncestorsGuard::enter(pick.ancestors | (1u32 << pick.slot));
    let atomics = &workers.scoped[pick.slot];
    workers.busy_at.0.store(now_us(), Ordering::Relaxed);
    let _working = crate::timeline::span("a scoped job for another thread");
    let mut panicked = false;
    loop {
        let prev = atomics.rem.fetch_sub(1, Ordering::Relaxed);
        if prev <= 1 {
            workers.scoped_ready.fetch_and(!(1u32 << pick.slot), Ordering::Release);
            if prev <= 0 {
                break;
            }
        }
        let chunk_idx = pick.chunks - prev as usize;
        let lo = chunk_idx * pick.grain;
        let hi = (lo + pick.grain).min(pick.len);
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { (*pick.work.0)(lo, hi) }));
        if let Err(payload) = ran {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)));
            panicked = true;
            break;
        }
    }
    guard.completed = !panicked;
}

fn workers() -> &'static Workers {
    static WORKERS: std::sync::OnceLock<Workers> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let workers = WORKERS.get_or_init(|| Workers {
        queue: Mutex::new(WorkQueue {
            jobs: std::collections::VecDeque::new(),
            scoped: [const { None }; MAX_SCOPED],
        }),
        more: std::sync::Condvar::new(),
        idle: std::sync::Condvar::new(),
        there: std::sync::atomic::AtomicUsize::new(0),
        scoped_ready: std::sync::atomic::AtomicU32::new(0),
        hot: AtomicUsize::new(0),
        busy_at: AlignedU64(AtomicU64::new(0)),
        scoped: [const { ScopedAtomics::new() }; MAX_SCOPED],
    });
    STARTED.call_once(|| {
        for i in 0..wide_threads() {
            let _ = std::thread::Builder::new().name(format!("leila-wide-{i}")).spawn(move || {
                crate::cores::keep_helper_on_fast_cores("leila-wide");
                let mut priority = crate::cores::Priority::new();
                let workers = WORKERS.get().expect("made above");
                enum Pick {
                    Job(Job),
                    Scoped(ScopedPick),
                }
                loop {
                    priority.keep();
                    let pick = 'found: loop {
                        spin(|| {
                            workers.there.load(Ordering::Acquire) > 0
                                || workers.scoped_ready.load(Ordering::Acquire) != 0
                        });
                        let mut turns = 0u32;
                        while workers.there.load(Ordering::Acquire) == 0
                            && workers.scoped_ready.load(Ordering::Acquire) == 0
                            && stay_awake(workers)
                        {
                            for _ in 0..32 {
                                std::hint::spin_loop();
                            }
                            turns = turns.wrapping_add(1);
                            if turns.is_multiple_of(16) {
                                std::thread::yield_now();
                            }
                        }
                        let mut q = workers.queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(pick) = pick_scoped(&q, workers, None) {
                                break 'found Pick::Scoped(pick);
                            }
                            if let Some(job) = q.jobs.pop_front() {
                                workers.there.fetch_sub(1, Ordering::AcqRel);
                                break 'found Pick::Job(job);
                            }
                            if stay_awake(workers) {
                                break;
                            }
                            q = workers.more.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    match pick {
                        Pick::Scoped(pick) => {
                            run_scoped_helper(workers, pick);
                        }
                        Pick::Job(job) => {
                            workers.busy_at.0.store(now_us(), Ordering::Relaxed);
                            let _working = crate::timeline::span("a job for another thread");
                            job();
                            workers.busy_at.0.store(now_us(), Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
    workers
}

fn wide(jobs: Vec<Job>) {
    if jobs.len() < 2 {
        for job in jobs {
            job();
        }
        return;
    }
    let _wide = crate::timeline::span("work spread over threads");
    drop(Beside(Some(queued(jobs, 1))));
}

type Left = (Arc<(Mutex<usize>, std::sync::Condvar)>, Arc<std::sync::atomic::AtomicUsize>);

fn queued(jobs: Vec<Job>, here: usize) -> Left {
    let workers = workers();
    let wake = jobs.len().saturating_sub(here).min(wide_threads());
    let left = Arc::new((Mutex::new(jobs.len()), std::sync::Condvar::new()));
    let undone = Arc::new(std::sync::atomic::AtomicUsize::new(jobs.len()));
    {
        let mut q = workers.queue.lock().unwrap_or_else(|e| e.into_inner());
        for job in jobs {
            let left = left.clone();
            let undone = undone.clone();
            workers.there.fetch_add(1, Ordering::AcqRel);
            q.jobs.push_back(Box::new(move || {
                job();
                undone.fetch_sub(1, Ordering::Release);
                let mut n = left.0.lock().unwrap_or_else(|e| e.into_inner());
                *n -= 1;
                if *n == 0 {
                    left.1.notify_all();
                }
            }));
        }
    }
    if wake >= wide_threads() {
        workers.more.notify_all();
    } else {
        (0..wake).for_each(|_| workers.more.notify_one());
    }
    (left, undone)
}

pub(crate) struct Beside(Option<Left>);

impl Beside {
    pub(crate) fn join(self) {}
}

impl Drop for Beside {
    fn drop(&mut self) {
        let Some((left, undone)) = self.0.take() else {
            return;
        };
        let workers = workers();
        loop {
            let job = workers.queue.lock().unwrap_or_else(|e| e.into_inner()).jobs.pop_front();
            match job {
                Some(job) => {
                    workers.there.fetch_sub(1, Ordering::AcqRel);
                    let _reset = AncestorsGuard::enter(0);
                    job()
                }
                None => break,
            }
        }
        spin_for(wait_spin(), || undone.load(Ordering::Acquire) == 0);
        spin(|| left.0.try_lock().is_ok_and(|n| *n == 0));
        let mut n = left.0.lock().unwrap_or_else(|e| e.into_inner());
        while *n > 0 {
            n = left.1.wait(n).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub(crate) fn copy_beside(copies: Vec<(usize, usize, usize)>) -> Beside {
    if copies.is_empty() {
        return Beside(None);
    }
    Beside(Some(queued(copy_jobs(copies, false), 0)))
}

pub(crate) fn wide_run(jobs: Vec<Box<dyn FnOnce() + Send>>) {
    wide(jobs);
}

pub(crate) fn new_batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_NEW_BATCH").is_some_and(|v| v == "1"))
}

pub(crate) fn nothing_new_all<'a>(spans: impl Iterator<Item = (&'a Shadow, usize, usize)>) -> Vec<bool> {
    let mut same = Vec::new();
    let mut looks = Vec::new();
    let mut at = Vec::new();
    for (shadow, from, to) in spans {
        match shadow.new_look(from, to) {
            Ok(look) => {
                at.push(same.len());
                looks.push(look);
                same.push(false);
            }
            Err(known) => same.push(known),
        }
    }
    for (&i, (new, look)) in at.iter().zip(crate::watch::nothing_new_all(&looks).into_iter().zip(&looks)) {
        same[i] = new;
        #[cfg(feature = "diagnostics")]
        if new {
            use crate::copystat::{C, add};
            add(C::Checked, (look.1 - look.0) as u64);
            add(C::Unchanged, (look.1 - look.0) as u64);
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = look;
    }
    same
}

struct SlotGuard<'a> {
    workers: &'a Workers,
    slot: usize,
    ancestors: u32,
    cleaned: bool,
}

impl SlotGuard<'_> {
    fn finish_inner(&mut self) -> bool {
        if self.cleaned {
            return false;
        }
        let atomics = &self.workers.scoped[self.slot];
        atomics.rem.store(0, Ordering::Release);
        self.workers.scoped_ready.fetch_and(!(1u32 << self.slot), Ordering::Release);
        self.workers.busy_at.0.store(now_us(), Ordering::Relaxed);
        let mut q = loop {
            if atomics.running.load(Ordering::Acquire) != 0
                && (self.workers.scoped_ready.load(Ordering::Acquire) & atomics.children.load(Ordering::Acquire)) != 0
            {
                let help = {
                    let q = self.workers.queue.lock().unwrap_or_else(|e| e.into_inner());
                    pick_scoped(&q, self.workers, Some(self.slot))
                };
                if let Some(pick) = help {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_scoped_helper(self.workers, pick);
                    }));
                    continue;
                }
            }
            let done_or_child = || {
                atomics.running.load(Ordering::Acquire) == 0
                    || (self.workers.scoped_ready.load(Ordering::Acquire) & atomics.children.load(Ordering::Acquire))
                        != 0
            };
            spin_for(wait_spin(), done_or_child);
            spin(done_or_child);
            let mut q = self.workers.queue.lock().unwrap_or_else(|e| e.into_inner());
            let help = loop {
                if atomics.running.load(Ordering::Acquire) == 0 {
                    break None;
                }
                if let Some(pick) = pick_scoped(&q, self.workers, Some(self.slot)) {
                    break Some(pick);
                }
                if let Some(s) = q.scoped[self.slot].as_mut() {
                    s.waiting = true;
                }
                q = self.workers.idle.wait(q).unwrap_or_else(|e| e.into_inner());
                if let Some(s) = q.scoped[self.slot].as_mut() {
                    s.waiting = false;
                }
            };
            match help {
                Some(pick) => {
                    drop(q);
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_scoped_helper(self.workers, pick);
                    }));
                }
                None => break q,
            }
        };
        let panicked = atomics.panicked.load(Ordering::Acquire);
        let mut mask = self.ancestors;
        while mask != 0 {
            let a = mask.trailing_zeros() as usize;
            self.workers.scoped[a].children.fetch_and(!(1u32 << self.slot), Ordering::Release);
            mask &= mask - 1;
        }
        debug_assert_eq!(atomics.children.load(Ordering::Acquire), 0);
        q.scoped[self.slot] = None;
        self.cleaned = true;
        panicked
    }

    fn finish(mut self) -> bool {
        self.finish_inner()
    }
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = self.finish_inner();
        }
    }
}

pub(crate) fn wide_each_scoped(len: usize, grain: usize, f: &(dyn Fn(usize, usize) + Sync)) {
    let grain = grain.max(1);
    if len == 0 {
        return;
    }
    if len <= grain || wide_threads() == 0 {
        f(0, len);
        return;
    }
    let workers = workers();
    let _wide = crate::timeline::span("work spread over threads");
    let work = ScopedWork(unsafe {
        std::mem::transmute::<*const (dyn Fn(usize, usize) + Sync + '_), *const (dyn Fn(usize, usize) + Sync + 'static)>(f)
    });
    let chunks = len.div_ceil(grain);
    let my_ancestors = SCOPED_ANCESTORS.get();
    let claimed = {
        let mut q = workers.queue.lock().unwrap_or_else(|e| e.into_inner());
        let free = q.scoped.iter().position(Option::is_none);
        if let Some(slot) = free {
            let atomics = &workers.scoped[slot];
            debug_assert_eq!(atomics.running.load(Ordering::Relaxed), 0);
            debug_assert_eq!(atomics.children.load(Ordering::Relaxed), 0);
            atomics.rem.store(chunks as isize, Ordering::Release);
            atomics.panicked.store(false, Ordering::Relaxed);
            q.scoped[slot] = Some(ScopedTask {
                work,
                len,
                grain,
                chunks,
                ancestors: my_ancestors,
                waiting: false,
            });
            let mut wake_outer = false;
            let mut mask = my_ancestors;
            while mask != 0 {
                let a = mask.trailing_zeros() as usize;
                workers.scoped[a].children.fetch_or(1u32 << slot, Ordering::Release);
                if q.scoped[a].as_ref().is_some_and(|t| t.waiting) {
                    wake_outer = true;
                }
                mask &= mask - 1;
            }
            workers.scoped_ready.fetch_or(1u32 << slot, Ordering::Release);
            Some((slot, wake_outer))
        } else {
            None
        }
    };
    let Some((slot, wake_outer)) = claimed else {
        let mut lo = 0;
        while lo < len {
            let hi = (lo + grain).min(len);
            f(lo, hi);
            lo = hi;
        }
        return;
    };
    let slot_guard = SlotGuard {
        workers,
        slot,
        ancestors: my_ancestors,
        cleaned: false,
    };
    let wake = (chunks - 1).min(wide_threads());
    if wake >= wide_threads() {
        workers.more.notify_all();
    } else {
        (0..wake).for_each(|_| workers.more.notify_one());
    }
    if wake_outer {
        workers.idle.notify_all();
    }
    let atomics = &workers.scoped[slot];
    {
        let _ancestors = AncestorsGuard::enter(my_ancestors | (1u32 << slot));
        loop {
            let prev = atomics.rem.fetch_sub(1, Ordering::Relaxed);
            if prev <= 1 {
                workers.scoped_ready.fetch_and(!(1u32 << slot), Ordering::Release);
                if prev <= 0 {
                    break;
                }
            }
            let chunk_idx = chunks - prev as usize;
            let lo = chunk_idx * grain;
            f(lo, (lo + grain).min(len));
        }
    }
    let panicked = slot_guard.finish();
    assert!(!panicked, "a scoped wide job panicked");
}

#[allow(dead_code)]
pub(crate) fn wide_each(n: usize, work: impl Fn(usize) + Send + Sync + 'static) {
    if n == 0 {
        return;
    }
    if n == 1 {
        work(0);
        return;
    }
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let work = Arc::new(work);
    let threads = (wide_threads() + 1).min(n);
    let chunk = (n / (threads * 8)).clamp(1, 16);
    let jobs = (0..threads)
        .map(|_| {
            let (next, work) = (next.clone(), work.clone());
            Box::new(move || {
                loop {
                    let start = next.fetch_add(chunk, Ordering::Relaxed);
                    if start >= n {
                        break;
                    }
                    let end = (start + chunk).min(n);
                    for i in start..end {
                        work(i);
                    }
                }
            }) as Job
        })
        .collect();
    wide(jobs);
}

#[allow(dead_code)]
pub(crate) fn wide_chunk() -> usize {
    static CHUNK: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CHUNK.get_or_init(|| {
        let chunk =
            std::env::var("LEILA_WIDE_CHUNK").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1usize).clamp(1, 256);
        if chunk > 1 {
            tracing::info!(chunk, "refreshes of copies go to the kept threads several at a time (LEILA_WIDE_CHUNK)");
        }
        chunk
    })
}

#[cfg(test)]
pub(crate) fn wide_each_from(n: usize, single: usize, chunk: usize, work: impl Fn(usize) + Send + Sync + 'static) {
    let (single, chunk) = (single.min(n), chunk.max(1));
    if chunk == 1 {
        return wide_each(n, work);
    }
    let threads = (wide_threads() + 1).min(shares(n, single, chunk));
    if threads < 2 {
        (0..n).for_each(work);
        return;
    }
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let work = Arc::new(work);
    let jobs = (0..threads)
        .map(|_| {
            let (next, work) = (next.clone(), work.clone());
            Box::new(move || {
                while let Some((from, to)) = claim(&next, n, single, chunk) {
                    (from..to).for_each(|i| work(i));
                }
            }) as Job
        })
        .collect();
    wide(jobs);
}

#[cfg(test)]
fn shares(n: usize, single: usize, chunk: usize) -> usize {
    let single = single.min(n);
    single + (n - single).div_ceil(chunk.max(1))
}

#[cfg(test)]
fn claim(next: &std::sync::atomic::AtomicUsize, n: usize, single: usize, chunk: usize) -> Option<(usize, usize)> {
    let mut from = next.load(Ordering::Relaxed);
    loop {
        if from >= n {
            return None;
        }
        let to = if from < single { from + 1 } else { (from + chunk).min(n) };
        match next.compare_exchange_weak(from, to, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Some((from, to)),
            Err(now) => from = now,
        }
    }
}

const WIDE_JOB: usize = 1 << 20;

static SNAPS: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

pub(crate) fn take_snapshots() {
    let snaps = std::mem::take(&mut *SNAPS.lock().unwrap_or_else(|e| e.into_inner()));
    if snaps.is_empty() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let stream = crate::asked_for!("LEILA_RYZEN_PREP") && std::is_x86_feature_detected!("avx");
    #[cfg(not(target_arch = "x86_64"))]
    let stream = false;
    wide(copy_jobs(snaps, stream));
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
unsafe fn stream_snapshot(src: *const u8, dst: *mut u8, len: usize) {
    use std::arch::x86_64::{_mm_sfence, _mm256_loadu_si256, _mm256_stream_si256};
    let head = dst.align_offset(64).min(len);
    unsafe {
        std::ptr::copy_nonoverlapping(src, dst, head);
        let mut at = head;
        while len - at >= 128 {
            for offset in [0, 32, 64, 96] {
                let bytes = _mm256_loadu_si256(src.add(at + offset).cast());
                _mm256_stream_si256(dst.add(at + offset).cast(), bytes);
            }
            at += 128;
        }
        std::ptr::copy_nonoverlapping(src.add(at), dst.add(at), len - at);
        _mm_sfence();
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_snapshot_avx2(src: *const u8, dst: *mut u8, len: usize) {
    use std::arch::x86_64::{__m256i, _mm_sfence, _mm256_loadu_si256, _mm256_stream_si256};
    let mut s = src;
    let mut d = dst;
    let mut rem = len;
    let misalign = (d as usize) & 31;
    if misalign != 0 {
        let head = 32 - misalign;
        unsafe { std::ptr::copy_nonoverlapping(s, d, head) };
        unsafe {
            s = s.add(head);
            d = d.add(head);
        }
        rem -= head;
    }
    while rem >= 128 {
        unsafe {
            let v0 = _mm256_loadu_si256(s as *const __m256i);
            let v1 = _mm256_loadu_si256(s.add(32) as *const __m256i);
            let v2 = _mm256_loadu_si256(s.add(64) as *const __m256i);
            let v3 = _mm256_loadu_si256(s.add(96) as *const __m256i);
            _mm256_stream_si256(d as *mut __m256i, v0);
            _mm256_stream_si256(d.add(32) as *mut __m256i, v1);
            _mm256_stream_si256(d.add(64) as *mut __m256i, v2);
            _mm256_stream_si256(d.add(96) as *mut __m256i, v3);
            s = s.add(128);
            d = d.add(128);
        }
        rem -= 128;
    }
    if rem > 0 {
        unsafe { std::ptr::copy_nonoverlapping(s, d, rem) };
    }
    _mm_sfence();
}

#[inline]
unsafe fn copy_snapshot(src: *const u8, dst: *mut u8, len: usize) {
    #[cfg(target_arch = "x86_64")]
    if len >= 64 * 1024 && std::arch::is_x86_feature_detected!("avx2") {
        unsafe { copy_snapshot_avx2(src, dst, len) };
        return;
    }
    unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
}

pub(crate) fn snapshots_beside() -> Beside {
    copy_beside(std::mem::take(&mut *SNAPS.lock().unwrap_or_else(|e| e.into_inner())))
}

fn copy_jobs(copies: Vec<(usize, usize, usize)>, stream: bool) -> Vec<Job> {
    let stream = stream && copies.iter().map(|c| c.2).sum::<usize>() >= 10 << 20;
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<(usize, usize, usize)> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<(usize, usize, usize)>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if !group.is_empty() {
            jobs.push(Box::new(move || {
                for (src, dst, len) in group {
                    #[cfg(target_arch = "x86_64")]
                    if stream && len >= 64 << 10 {
                        unsafe { stream_snapshot(src as *const u8, dst as *mut u8, len) };
                        continue;
                    }
                    unsafe { copy_snapshot(src as *const u8, dst as *mut u8, len) };
                }
            }));
        }
    };
    for (src, dst, len) in copies {
        let mut at = 0;
        while at < len {
            let n = (WIDE_JOB - bytes).min(len - at);
            group.push((src + at, dst + at, n));
            at += n;
            bytes += n;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    jobs
}

pub(crate) fn find_all(work: &[(Arc<Shadow>, usize, usize)]) -> Vec<Vec<(usize, usize)>> {
    let scans = work
        .iter()
        .map(|(shadow, address, end)| {
            let (from, to) = shadow.inside(*address, end.saturating_sub(*address));
            match shadow.before.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(before) => (shadow.data as usize, before.as_ptr() as usize, shadow.start as usize, from, to),
                None => (0, 0, 0, 0, 0),
            }
        })
        .collect();
    find_pieces(scans)
}

fn find_pieces(scans: Vec<(usize, usize, usize, usize, usize)>) -> Vec<Vec<(usize, usize)>> {
    type Found = Vec<(usize, usize, Vec<(usize, usize)>)>;
    type Part = (usize, usize, usize, usize, usize, usize, usize);
    let found: Arc<Mutex<Found>> = Arc::default();
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<Part> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<Part>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if group.is_empty() {
            return;
        }
        let found = found.clone();
        jobs.push(Box::new(move || {
            let mut mine: Found = Vec::with_capacity(group.len());
            for (data, before, start, from, to, which, place) in group {
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    let (now, old) = unsafe {
                        (
                            std::slice::from_raw_parts((data + at) as *const u8, n),
                            std::slice::from_raw_parts((before + at) as *const u8, n),
                        )
                    };
                    if now != old {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                mine.push((which, place, pieces));
            }
            found.lock().unwrap_or_else(|e| e.into_inner()).extend(mine);
        }));
    };
    let count = scans.len();
    for (which, (data, before, start, from, to)) in scans.into_iter().enumerate() {
        let (mut at, mut place) = (from, 0);
        while at < to {
            let room = (WIDE_JOB - bytes).max(PIECE);
            let mut next = (at + room).min(to);
            if next < to {
                next -= (start + next) % PIECE;
                if next <= at {
                    next = (at + PIECE - (start + at) % PIECE).min(to);
                }
            }
            group.push((data, before, start, at, next, which, place));
            bytes += next - at;
            place += 1;
            at = next;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    wide(jobs);
    let mut found = std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()));
    found.sort_unstable_by_key(|f| (f.0, f.1));
    let mut out = vec![Vec::new(); count];
    for (which, _, pieces) in found {
        out[which].extend(pieces);
    }
    out
}

static BACK_CLASS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub(crate) fn back_line(frames: f64) {
    let c: Vec<f64> = BACK_CLASS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    let mb = |v: f64| v / (1 << 20) as f64;
    tracing::info!(
        "shader writes looked for on the CPU per frame: {:.1} MB compared in {:.0} ranges of windows outside buffers ({:.1} MB \
         snapshotted), {:.1} MB in {:.0} ranges of title buffers' copies ({:.1} MB snapshotted), of them {:.1} MB in copies \
         of 1 MiB or more (LEILA_CARD_BUFFERS_MIN_MB=1 would have the card look there)",
        mb(c[2]),
        c[5],
        mb(c[0]),
        mb(c[3]),
        c[6],
        mb(c[1]),
        mb(c[4]),
    );
}

#[cfg(test)]
mod wide_tests {
    use super::{Job, PIECE, WIDE_JOB, copy_jobs, find_pieces, wide};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn streaming_snapshot_preserves_unaligned_edges_and_surrounding_bytes() {
        if !std::is_x86_feature_detected!("avx") {
            return;
        }
        let len = (64 << 10) + 37;
        let src: Vec<u8> = (0..len + 64).map(|i| (i % 251) as u8).collect();
        for offset in [0, 1, 31, 32, 63] {
            let mut dst = vec![0xee; len + 128];
            unsafe { super::stream_snapshot(src[3..].as_ptr(), dst[offset..].as_mut_ptr(), len) };
            assert_eq!(&dst[offset..offset + len], &src[3..3 + len]);
            assert!(dst[..offset].iter().chain(&dst[offset + len..]).all(|&b| b == 0xee));
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore = "benchmark"]
    fn bench_ryzen_snapshot_jobs() {
        if !std::is_x86_feature_detected!("avx") {
            return;
        }
        const SEGMENT: usize = 1 << 20;
        let src = vec![0x5a_u8; 144 * SEGMENT];
        let mut dst = vec![0xa5_u8; src.len()];
        let from = src.as_ptr() as usize;
        let to = dst.as_mut_ptr() as usize;
        let ranges: Vec<_> = (0..src.len()).step_by(SEGMENT).map(|i| (from + i, to + i, SEGMENT)).collect();
        let mut samples = [Vec::new(), Vec::new()];
        for round in 0..12 {
            for mode in [round % 2, 1 - round % 2] {
                let copies = ranges.clone();
                let start = std::time::Instant::now();
                wide(copy_jobs(copies, mode == 1));
                if round > 0 {
                    samples[mode].push(start.elapsed());
                }
                std::hint::black_box(&dst);
            }
        }
        assert_eq!(src, dst);
        for (label, mut times) in ["ordinary", "streaming"].into_iter().zip(samples) {
            times.sort_unstable();
            eprintln!("{label}: {:?} per 144 MiB batch (median)", times[times.len() / 2]);
        }
    }

    fn busy(us: u64) {
        let began = std::time::Instant::now();
        while (began.elapsed().as_micros() as u64) < us {
            std::hint::spin_loop();
        }
    }

    static SCOPED_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn assert_all_scoped_slots_clean() {
        let workers = super::workers();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        loop {
            let q = workers.queue.lock().unwrap_or_else(|e| e.into_inner());
            let clean = q.scoped.iter().all(Option::is_none)
                && workers.scoped_ready.load(Ordering::Acquire) == 0
                && workers
                    .scoped
                    .iter()
                    .all(|s| s.running.load(Ordering::Acquire) == 0 && s.children.load(Ordering::Acquire) == 0);
            if clean {
                return;
            }
            if std::time::Instant::now() >= deadline {
                assert!(q.scoped.iter().all(Option::is_none), "a scoped slot was leaked");
                assert_eq!(workers.scoped_ready.load(Ordering::Acquire), 0, "scoped_ready bit leaked");
                for (i, slot) in workers.scoped.iter().enumerate() {
                    assert_eq!(slot.running.load(Ordering::Acquire), 0, "slot {i} running count leaked");
                    assert_eq!(slot.children.load(Ordering::Acquire), 0, "slot {i} children mask leaked");
                }
            }
            drop(q);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn wide_each_scoped_visits_every_index_once_and_handles_nesting() {
        let _guard = SCOPED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for &(len, grain) in &[(0, 1), (1, 1), (7, 8), (64, 1), (1000, 8), (1003, 13)] {
            let hits: Vec<AtomicUsize> = (0..len).map(|_| AtomicUsize::new(0)).collect();
            super::wide_each_scoped(len, grain, &|lo, hi| {
                for slot in &hits[lo..hi] {
                    slot.fetch_add(1, Ordering::Relaxed);
                }
            });
            for (i, slot) in hits.iter().enumerate() {
                assert_eq!(slot.load(Ordering::Relaxed), 1, "len={len} grain={grain} index={i}");
            }
        }
        let total = AtomicUsize::new(0);
        super::wide_each_scoped(32, 4, &|lo, hi| {
            super::wide_each_scoped(hi - lo, 2, &|a, b| {
                total.fetch_add(b - a, Ordering::Relaxed);
            });
        });
        assert_eq!(total.load(Ordering::Relaxed), 32);
        assert_all_scoped_slots_clean();
    }

    #[test]
    fn nested_wide_each_scoped_fans_out_in_parallel() {
        let _guard = SCOPED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let gate = (std::sync::Mutex::new(0usize), std::sync::Condvar::new());
        let saw_parallel = std::sync::atomic::AtomicBool::new(false);
        let outer_hits: Vec<AtomicUsize> = (0..8).map(|_| AtomicUsize::new(0)).collect();
        let inner_hits: Vec<AtomicUsize> = (0..16).map(|_| AtomicUsize::new(0)).collect();
        super::wide_each_scoped(8, 1, &|lo, hi| {
            for i in lo..hi {
                outer_hits[i].fetch_add(1, Ordering::Relaxed);
                if i == 0 {
                    super::wide_each_scoped(16, 1, &|a, b| {
                        for j in a..b {
                            inner_hits[j].fetch_add(1, Ordering::Relaxed);
                            let mut n = gate.0.lock().unwrap_or_else(|e| e.into_inner());
                            *n += 1;
                            if *n >= 2 {
                                saw_parallel.store(true, Ordering::Release);
                                gate.1.notify_all();
                            } else {
                                let (n, _) = gate
                                    .1
                                    .wait_timeout_while(n, std::time::Duration::from_secs(5), |c| *c < 2)
                                    .unwrap_or_else(|e| e.into_inner());
                                if *n >= 2 {
                                    saw_parallel.store(true, Ordering::Release);
                                }
                            }
                        }
                    });
                }
            }
        });
        assert!(outer_hits.iter().all(|h| h.load(Ordering::Relaxed) == 1));
        assert!(inner_hits.iter().all(|h| h.load(Ordering::Relaxed) == 1));
        assert!(
            saw_parallel.load(Ordering::Acquire),
            "nested wide_each_scoped serialized instead of fanning out across helpers"
        );
        assert_all_scoped_slots_clean();
    }

    #[test]
    fn waiting_owner_steals_own_descendant_and_not_foreign_caller() {
        let _guard = SCOPED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let owner_tid = std::thread::current().id();
        let helper_started = (std::sync::Mutex::new(false), std::sync::Condvar::new());
        let owner_helped = (std::sync::Mutex::new(false), std::sync::Condvar::new());
        let inner_chunks = super::wide_threads() + 4;
        let inner_hits = AtomicUsize::new(0);

        super::wide_each_scoped(2, 1, &|lo, hi| {
            for _ in lo..hi {
                if std::thread::current().id() == owner_tid {
                    let s = helper_started.0.lock().unwrap_or_else(|e| e.into_inner());
                    let (s, _) = helper_started
                        .1
                        .wait_timeout_while(s, std::time::Duration::from_secs(5), |v| !*v)
                        .unwrap_or_else(|e| e.into_inner());
                    assert!(*s, "timed out waiting for helper to claim second outer chunk");
                } else {
                    *helper_started.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    helper_started.1.notify_all();
                    super::wide_each_scoped(inner_chunks, 1, &|a, b| {
                        inner_hits.fetch_add(b - a, Ordering::Relaxed);
                        if std::thread::current().id() == owner_tid {
                            *owner_helped.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                            owner_helped.1.notify_all();
                        } else {
                            let h = owner_helped.0.lock().unwrap_or_else(|e| e.into_inner());
                            let _ = owner_helped
                                .1
                                .wait_timeout_while(h, std::time::Duration::from_secs(5), |v| !*v)
                                .unwrap_or_else(|e| e.into_inner());
                        }
                    });
                }
            }
        });
        assert_eq!(inner_hits.load(Ordering::Relaxed), inner_chunks);
        assert!(
            *owner_helped.0.lock().unwrap_or_else(|e| e.into_inner()),
            "waiting outer owner did not steal its own nested descendant"
        );

        let t1_waiting = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let t2_done = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let t1_tid_box = Arc::new(std::sync::OnceLock::new());
        let t1_waiting_c = t1_waiting.clone();
        let t2_done_c = t2_done.clone();
        let t1_tid_c = t1_tid_box.clone();
        let t1 = std::thread::spawn(move || {
            let my_tid = std::thread::current().id();
            let _ = t1_tid_c.set(my_tid);
            super::wide_each_scoped(2, 1, &|lo, hi| {
                for _ in lo..hi {
                    if std::thread::current().id() == my_tid {
                        let w = t1_waiting_c.0.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = t1_waiting_c
                            .1
                            .wait_timeout_while(w, std::time::Duration::from_secs(5), |v| !*v)
                            .unwrap_or_else(|e| e.into_inner());
                    } else {
                        *t1_waiting_c.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                        t1_waiting_c.1.notify_all();
                        let d = t2_done_c.0.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = t2_done_c
                            .1
                            .wait_timeout_while(d, std::time::Duration::from_secs(5), |v| !*v)
                            .unwrap_or_else(|e| e.into_inner());
                    }
                }
            });
        });
        {
            let w = t1_waiting.0.lock().unwrap_or_else(|e| e.into_inner());
            let (w, _) = t1_waiting
                .1
                .wait_timeout_while(w, std::time::Duration::from_secs(5), |v| !*v)
                .unwrap_or_else(|e| e.into_inner());
            assert!(*w, "t1 helper never entered");
        }
        let t1_tid = *t1_tid_box.get().expect("t1 set its thread id");
        let stolen_by_t1 = std::sync::atomic::AtomicBool::new(false);
        for _ in 0..8 {
            super::wide_each_scoped(4, 1, &|lo, hi| {
                for i in lo..hi {
                    if i == 0 {
                        super::wide_each_scoped(16, 1, &|_, _| {
                            if std::thread::current().id() == t1_tid {
                                stolen_by_t1.store(true, Ordering::Release);
                            }
                            busy(50);
                        });
                    }
                }
            });
        }
        *t2_done.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        t2_done.1.notify_all();
        t1.join().expect("t1 panicked");
        assert!(
            !stolen_by_t1.load(Ordering::Acquire),
            "waiting outer owner stole nested work from an unrelated top-level caller"
        );
        assert_all_scoped_slots_clean();
    }

    #[test]
    fn nested_wide_each_scoped_handles_overflow_concurrency_and_panics() {
        let _guard = SCOPED_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let saw_full = std::sync::atomic::AtomicBool::new(false);
        fn deep_chain(depth: usize, leaves: &AtomicUsize, saw_full: &std::sync::atomic::AtomicBool) {
            if depth == 0 {
                let q = super::workers().queue.lock().unwrap_or_else(|e| e.into_inner());
                if q.scoped.iter().all(Option::is_some) {
                    saw_full.store(true, Ordering::Release);
                }
                leaves.fetch_add(1, Ordering::Relaxed);
                return;
            }
            super::wide_each_scoped(2, 1, &|lo, hi| {
                for i in lo..hi {
                    if i == 0 {
                        deep_chain(depth - 1, leaves, saw_full);
                    } else {
                        leaves.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
        let leaves = AtomicUsize::new(0);
        deep_chain(super::MAX_SCOPED + 4, &leaves, &saw_full);
        assert_eq!(leaves.load(Ordering::Relaxed), super::MAX_SCOPED + 5);
        assert!(saw_full.load(Ordering::Acquire), "deep_chain never saturated MAX_SCOPED slots");

        fn recurse(depth: usize, leaves: &AtomicUsize) {
            if depth == 0 {
                leaves.fetch_add(1, Ordering::Relaxed);
                return;
            }
            super::wide_each_scoped(2, 1, &|lo, hi| {
                for _ in lo..hi {
                    recurse(depth - 1, leaves);
                }
            });
        }
        leaves.store(0, Ordering::Relaxed);
        recurse(6, &leaves);
        assert_eq!(leaves.load(Ordering::Relaxed), 1 << 6);

        let count = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let count = count.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..8 {
                    super::wide_each_scoped(16, 2, &|lo, hi| {
                        super::wide_each_scoped(hi - lo, 1, &|a, b| {
                            count.fetch_add(b - a, Ordering::Relaxed);
                        });
                    });
                }
            }));
        }
        for t in threads {
            t.join().expect("concurrent caller panicked");
        }
        assert_eq!(count.load(Ordering::Relaxed), 4 * 8 * 16);

        let owner_tid = std::thread::current().id();
        let helper_panicked = (std::sync::Mutex::new(false), std::sync::Condvar::new());
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::wide_each_scoped(2, 1, &|lo, hi| {
                for _ in lo..hi {
                    if std::thread::current().id() == owner_tid {
                        let p = helper_panicked.0.lock().unwrap_or_else(|e| e.into_inner());
                        let (p, _) = helper_panicked
                            .1
                            .wait_timeout_while(p, std::time::Duration::from_secs(5), |v| !*v)
                            .unwrap_or_else(|e| e.into_inner());
                        assert!(*p, "helper never claimed second chunk");
                    } else {
                        *helper_panicked.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                        helper_panicked.1.notify_all();
                        panic!("boom on helper thread");
                    }
                }
            });
        }));
        assert!(res.is_err(), "helper panic was not propagated to owner");
        assert_all_scoped_slots_clean();

        let helper_entered = (std::sync::Mutex::new(false), std::sync::Condvar::new());
        let helper_done = std::sync::atomic::AtomicBool::new(false);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::wide_each_scoped(2, 1, &|lo, hi| {
                for _ in lo..hi {
                    if std::thread::current().id() == owner_tid {
                        let e = helper_entered.0.lock().unwrap_or_else(|e| e.into_inner());
                        let (e, _) = helper_entered
                            .1
                            .wait_timeout_while(e, std::time::Duration::from_secs(5), |v| !*v)
                            .unwrap_or_else(|e| e.into_inner());
                        assert!(*e, "helper never claimed second chunk");
                        panic!("boom on owner thread");
                    } else {
                        *helper_entered.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                        helper_entered.1.notify_all();
                        busy(500);
                        helper_done.store(true, Ordering::Release);
                    }
                }
            });
        }));
        assert!(res.is_err(), "owner panic did not unwind");
        assert!(
            helper_done.load(Ordering::Acquire),
            "owner unwound before joining active helper"
        );
        assert_all_scoped_slots_clean();

        let res = std::panic::catch_unwind(|| {
            super::wide_each_scoped(8, 1, &|lo, hi| {
                for i in lo..hi {
                    if i == 0 {
                        super::wide_each_scoped(8, 1, &|a, b| {
                            for j in a..b {
                                if j == 5 {
                                    panic!("boom in nested scoped task");
                                }
                                busy(50);
                            }
                        });
                    }
                }
            });
        });
        assert!(res.is_err());
        assert_all_scoped_slots_clean();
    }

    #[test]
    #[ignore = "benchmark"]
    fn pass_overhead() {
        const WORK: u64 = 20;
        const PASSES: usize = 400;
        let pieces = super::wide_threads() + 1;
        let load: usize = std::env::var("LEILA_BENCH_LOAD").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let busy_threads: Vec<_> = (0..load)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut x = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        for i in 0..10_000u64 {
                            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(i));
                        }
                    }
                })
            })
            .collect();
        for (name, hot) in [("as before", 0), ("helpers hot", 2000)] {
            super::set_passes_hot(Some(hot));
            let _hot = super::hot();
            let mut took: Vec<f64> = Vec::with_capacity(PASSES);
            for _ in 0..PASSES {
                busy(300);
                let began = std::time::Instant::now();
                super::wide_each(pieces, |_| busy(WORK));
                took.push(began.elapsed().as_secs_f64() * 1e6 - WORK as f64);
            }
            took.sort_by(f64::total_cmp);
            let mean = took.iter().sum::<f64>() / PASSES as f64;
            println!(
                "{name} ({load} threads busy beside): {pieces} pieces of {WORK} us on {} threads and this one: beyond the work \
                 {mean:.1} us a pass in the mean, median {:.1}, p90 {:.1}; for 24 passes {:.2} ms",
                super::wide_threads(),
                took[PASSES / 2],
                took[PASSES * 9 / 10],
                mean * 24.0 / 1000.0
            );
        }
        super::set_passes_hot(None);
        stop.store(true, Ordering::Relaxed);
        busy_threads.into_iter().for_each(|t| t.join().unwrap());
    }

    #[test]
    fn hot_helpers_run_every_job() {
        super::set_passes_hot(Some(2000));
        let hot = super::hot();
        for n in [2usize, 3, 7, 40, 1000] {
            let done = Arc::new(AtomicUsize::new(0));
            let seen = done.clone();
            super::wide_each(n, move |_| {
                seen.fetch_add(1, Ordering::Relaxed);
            });
            assert_eq!(done.load(Ordering::Relaxed), n);
        }
        drop(hot);
        super::set_passes_hot(None);
    }

    #[test]
    fn all_jobs_run_before_wide_returns() {
        for n in [0usize, 1, 2, 7, 300] {
            let ran = Arc::new(AtomicUsize::new(0));
            let jobs: Vec<Job> = (0..n)
                .map(|i| {
                    let ran = ran.clone();
                    Box::new(move || {
                        ran.fetch_add(i + 1, Ordering::Relaxed);
                    }) as Job
                })
                .collect();
            wide(jobs);
            assert_eq!(ran.load(Ordering::Relaxed), n * (n + 1) / 2, "{n} jobs");
        }
    }

    #[test]
    fn copies_cut_into_jobs_copy_the_same_bytes() {
        let len = 3 * WIDE_JOB + 12345;
        let src: Vec<u8> = (0..len).map(|i| (i * 31 + i / 977) as u8).collect();
        let mut dst = vec![0u8; len];
        let (s, d) = (src.as_ptr() as usize, dst.as_mut_ptr() as usize);
        let cuts = [0, 1, 1, 4096, 70_000, WIDE_JOB + 3, 2 * WIDE_JOB + 3, 2 * WIDE_JOB + 9, len];
        let copies: Vec<(usize, usize, usize)> = cuts.windows(2).map(|w| (s + w[0], d + w[0], w[1] - w[0])).collect();
        let jobs = copy_jobs(copies, false);
        assert!(jobs.len() >= 3);
        wide(jobs);
        assert!(src == dst);
    }

    #[test]
    fn pieces_found_wide_are_those_found_one_by_one() {
        let len = 5 * WIDE_JOB / 2 + 777;
        let old: Vec<u8> = (0..len).map(|i| (i * 7 + i / 513) as u8).collect();
        let mut now = old.clone();
        for at in [0usize, 1, PIECE - 1, PIECE, 3 * PIECE + 5, WIDE_JOB - 1, WIDE_JOB, WIDE_JOB + PIECE / 2, 2 * WIDE_JOB + 9, len - 1] {
            now[at] ^= 0x5a;
        }
        for byte in &mut now[9 * PIECE - 40..9 * PIECE + 40] {
            *byte ^= 0x01;
        }
        let (data, before) = (now.as_ptr() as usize, old.as_ptr() as usize);
        let mut scans = Vec::new();
        let mut wanted = Vec::new();
        for start in [0usize, 4096, PIECE - 16, 0xd_b790_df00] {
            for (from, to) in [(0, len), (0, 1), (1, 2), (PIECE - 1, PIECE + 1), (3 * PIECE, 3 * PIECE), (12345, len - 1), (WIDE_JOB - 3, 2 * WIDE_JOB + 10)] {
                scans.push((data, before, start, from, to));
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    if now[at..at + n] != old[at..at + n] {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                wanted.push(pieces);
            }
        }
        scans.push((0, 0, 0, 0, 0));
        wanted.push(Vec::new());
        assert_eq!(find_pieces(scans), wanted);
    }
}

fn back_piece(
    host: &mut [u8],
    old: &[u8],
    title: &mut Vec<u8>,
    mask: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [u8]) -> bool,
) -> Option<(usize, usize)> {
    runs.clear();
    let first = first_difference(host, old)?;
    let last = last_difference(host, old).unwrap_or(first);
    let n = last + 1 - first;
    let (host, old) = (&mut host[first..=last], &old[first..=last]);
    title.clear();
    title.resize(n, 0);
    if !read(first, title) {
        return None;
    }
    mask.clear();
    mask.resize(n, 0);
    let mut differs = 0u8;
    for (((t, h), o), m) in title.iter_mut().zip(host.iter_mut()).zip(old).zip(mask.iter_mut()) {
        let gpu = if (*h != *o) & (*t == *o) { 0xffu8 } else { 0 };
        let merged = (*t & !gpu) | (*h & gpu);
        *m = merged ^ *t;
        differs |= *m;
        *t = merged;
        *h = merged;
    }
    if differs == 0 {
        return None;
    }
    let mut i = 0;
    while i < n {
        while i < n && mask[i] == 0 {
            i += 1;
        }
        let start = i;
        while i < n && mask[i] != 0 {
            i += 1;
        }
        if i > start {
            runs.push((start, i - start));
        }
    }
    Some((first, n))
}

static MERGED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

static STALE_WHY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn note_stale(why: usize) {
    STALE_WHY.store(why, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn stale_why() -> &'static str {
    const WHY: [&str; 4] = [
        "the memory is not watched",
        "the journal does not say what was written",
        "more changed runs than a submission sends up",
        "no snapshot",
    ];
    WHY[STALE_WHY.load(Ordering::Relaxed).min(3)]
}

pub(crate) fn merged_stats() -> [u64; 3] {
    [0, 1, 2].map(|i| MERGED[i].swap(0, Ordering::Relaxed))
}

fn changed_runs(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let scan = leila_simd::memory::byte_kernels();
    if scan.vector {
        return changed_runs_with(now, was, scan);
    }
    let n = now.len().min(was.len());
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        while i + 512 <= n && now[i..i + 512] == was[i..i + 512] {
            i += 512;
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

fn changed_runs_with(now: &[u8], was: &[u8], scan: leila_simd::memory::ByteKernels) -> Vec<(usize, usize)> {
    let n = now.len().min(was.len());
    let (now, was) = (&now[..n], &was[..n]);
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        i += (scan.common_prefix)(&now[i..], &was[i..]);
        if i >= n {
            break;
        }
        let len = (scan.differing_prefix)(&now[i..], &was[i..]);
        runs.push((i, len));
        i += len;
    }
    runs
}

const KERNEL_PAGE: usize = 4096;

fn land_echo() -> bool {
    crate::toggled!("LEILA_LAND_ECHO")
}

fn range_memo() -> bool {
    crate::toggled!("LEILA_RANGE_MEMO")
}

const MEMO_SLOTS: usize = 64;

fn memo_slot(from: usize, to: usize, slots: usize) -> usize {
    if slots == 0 {
        return 0;
    }
    let h = (from as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (to as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    ((h ^ (h >> 29)) as usize) & (slots - 1)
}

pub(crate) static MEMO_SAVED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) static ECHO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) mod mem_class {
    pub const UNKNOWN: usize = 0;
    pub const GPU_READONLY: usize = 1;
    pub const WRITE_COMBINED: usize = 2;
    pub const COHERENT: usize = 3;
    pub const NONCOHERENT: usize = 4;
    pub const CPU_ONLY: usize = 5;
    pub const COUNT: usize = 6;
    pub const NAMES: [&str; COUNT] = ["unknown", "gpu-ro", "wc", "coherent", "noncoherent", "cpu-only"];

    pub fn of_protection(p: u32) -> usize {
        const RO: u32 = 0x1000 | 0x4000 | 0x8000;
        const RW: u32 = 0x2000 | 0x1_0000;
        if p & RW != 0 {
            if p & 0x2_0000 != 0 {
                COHERENT
            } else if p & 0x400 != 0 {
                WRITE_COMBINED
            } else {
                NONCOHERENT
            }
        } else if p & RO != 0 {
            GPU_READONLY
        } else {
            CPU_ONLY
        }
    }
}

static PROTECTIONS: RwLock<std::collections::BTreeMap<u64, (u64, u32)>> =
    RwLock::new(std::collections::BTreeMap::new());

pub fn title_memory_protection(at: usize, len: usize, protect: u32) {
    if len == 0 {
        return;
    }
    let (a, b) = (at as u64, at as u64 + len as u64);
    let mut all = PROTECTIONS.write().unwrap_or_else(|e| e.into_inner());
    cut_protections(&mut all, a, b);
    all.insert(a, (b, protect));
}

fn cut_protections(all: &mut std::collections::BTreeMap<u64, (u64, u32)>, a: u64, b: u64) {
    let hit: Vec<(u64, u64, u32)> =
        all.range(..b).rev().take_while(|(_, (e, _))| *e > a).map(|(&s, &(e, p))| (s, e, p)).collect();
    for (s, e, p) in hit {
        all.remove(&s);
        if s < a {
            all.insert(s, (a, p));
        }
        if e > b {
            all.insert(b, (e, p));
        }
    }
}

pub(crate) fn protection_freed(at: usize, len: usize) {
    let mut all = PROTECTIONS.write().unwrap_or_else(|e| e.into_inner());
    if len == 0 {
        all.remove(&(at as u64));
    } else {
        cut_protections(&mut all, at as u64, at as u64 + len as u64);
    }
}

pub(crate) fn class_pieces(address: u64, len: u64) -> Vec<(u64, u64, usize)> {
    let end = address.saturating_add(len);
    let all = PROTECTIONS.read().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<(u64, u64, usize)> = Vec::new();
    let mut push = |a: u64, b: u64, c: usize| {
        if a >= b {
            return;
        }
        match out.last_mut() {
            Some(last) if last.2 == c && last.1 == a => last.1 = b,
            _ => out.push((a, b, c)),
        }
    };
    let mut at = address;
    let first = all.range(..=address).next_back().filter(|(_, (e, _))| *e > address).map(|(&s, _)| s);
    for (&s, &(e, p)) in all.range(first.unwrap_or(address)..end) {
        if s > at {
            push(at, s.min(end), mem_class::UNKNOWN);
        }
        push(s.max(at), e.min(end), mem_class::of_protection(p));
        at = e.max(at);
        if at >= end {
            break;
        }
    }
    if at < end {
        push(at, end, mem_class::UNKNOWN);
    }
    out
}

fn unified_stats() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_UNIFIED_STATS").is_some_and(|v| v == "1"))
}

static CLASS_BYTES: [[AtomicU64; mem_class::COUNT]; 3] =
    [const { [const { AtomicU64::new(0) }; mem_class::COUNT] }; 3];

fn unified_back() -> Option<[bool; mem_class::COUNT]> {
    static KEEP: std::sync::OnceLock<Option<[bool; mem_class::COUNT]>> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| {
        if crate::hwrt::requested() {
            if std::env::var_os("LEILA_UNIFIED_BACK").is_some() {
                tracing::info!("LEILA_UNIFIED_BACK: not used with hardware ray tracing (LEILA_HW_RT=1)");
            }
            return None;
        }
        let v = std::env::var("LEILA_UNIFIED_BACK").ok()?;
        if v.trim().is_empty() || v.trim() == "all" {
            return None;
        }
        let mut keep = [false; mem_class::COUNT];
        for name in v.split(',').map(str::trim) {
            match mem_class::NAMES.iter().position(|n| *n == name) {
                Some(i) => keep[i] = true,
                None => tracing::warn!(name, "LEILA_UNIFIED_BACK: no such memory class"),
            }
        }
        tracing::info!(
            kept = mem_class::NAMES.iter().zip(keep).filter(|(_, k)| *k).map(|(n, _)| *n).collect::<Vec<_>>().join(","),
            "LEILA_UNIFIED_BACK: shader writes copied back only in these memory classes"
        );
        Some(keep)
    })
}

fn unified_pieces(address: u64, len: u64, left: bool, wc_left: bool, owner: Option<&Shadow>) -> Vec<(u64, u64)> {
    let keep = unified_back();
    if keep.is_none() && !unified_stats() {
        return if left { Vec::new() } else { vec![(address, address + len)] };
    }
    let pieces = class_pieces(address, len);
    let mut out = Vec::with_capacity(pieces.len());
    for (a, b, c) in pieces {
        CLASS_BYTES[0][c].fetch_add(b - a, Ordering::Relaxed);
        let left_here = left || !keep.is_none_or(|k| k[c]) || wc_left && c == mem_class::WRITE_COMBINED;
        let aliased = left_here
            && !left
            && unified_alias()
            && owner.is_some_and(|o| o.len < unified_alias_max() && shared_with_others(o, a, b));
        if aliased {
            ALIASED_BACK.fetch_add(b - a, Ordering::Relaxed);
        }
        if !left_here || aliased {
            CLASS_BYTES[1][c].fetch_add(b - a, Ordering::Relaxed);
            out.push((a, b));
        } else {
            CLASS_BYTES[2][c].fetch_add(b - a, Ordering::Relaxed);
        }
    }
    out
}

fn unified_alias() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_UNIFIED_ALIAS").is_none_or(|v| v != "0"))
}

fn unified_alias_max() -> u64 {
    static MAX: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("LEILA_UNIFIED_ALIAS_MAX").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1 << 20)
    })
}

fn shared_with_others(owner: &Shadow, a: u64, b: u64) -> bool {
    peek_overlapping(a, b - a).iter().any(|s| !std::ptr::eq(Arc::as_ptr(s), owner))
}

static ALIASED_BACK: AtomicU64 = AtomicU64::new(0);

pub(crate) fn class_line(frames: f64) {
    if !unified_stats() {
        return;
    }
    let take = |k: usize| -> Vec<f64> {
        CLASS_BYTES[k].iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames / 1e6).collect()
    };
    let (declared, back, left) = (take(0), take(1), take(2));
    let aliased = ALIASED_BACK.swap(0, Ordering::Relaxed) as f64 / frames / 1e6;
    if declared.iter().all(|&v| v == 0.0) {
        return;
    }
    let row = |v: &[f64]| {
        mem_class::NAMES.iter().zip(v).map(|(n, v)| format!("{n} {v:.1}")).collect::<Vec<_>>().join(", ")
    };
    tracing::info!(
        "unified memory: shader writes per frame by memory class, MB: declared [{}]; to copy back [{}]; left on the host side [{}]; copied back as another copy holds them {aliased:.1}",
        row(&declared),
        row(&back),
        row(&left)
    );
}

#[cfg(test)]
mod unified_class_tests {
    use super::{class_pieces, mem_class as c, protection_freed, title_memory_protection};

    #[test]
    fn classes_follow_the_newest_protection_and_split_where_they_change() {
        let base = 0x7f00_0000_0000usize;
        title_memory_protection(base, 0x30000, 0x2404);
        title_memory_protection(base + 0x10000, 0x10000, 0x22004);
        let p = class_pieces(base as u64 - 0x1000, 0x32000);
        assert_eq!(
            p,
            vec![
                (base as u64 - 0x1000, base as u64, c::UNKNOWN),
                (base as u64, base as u64 + 0x10000, c::WRITE_COMBINED),
                (base as u64 + 0x10000, base as u64 + 0x20000, c::COHERENT),
                (base as u64 + 0x20000, base as u64 + 0x30000, c::WRITE_COMBINED),
                (base as u64 + 0x30000, base as u64 + 0x31000, c::UNKNOWN),
            ]
        );
        assert_eq!(c::of_protection(0x2004), c::NONCOHERENT);
        assert_eq!(c::of_protection(0x1404), c::GPU_READONLY);
        assert_eq!(c::of_protection(0x801), c::CPU_ONLY);
        assert_eq!(c::of_protection(0x42404), c::WRITE_COMBINED);
        protection_freed(base, 0x30000);
        assert_eq!(class_pieces(base as u64, 0x100), vec![(base as u64, base as u64 + 0x100, c::UNKNOWN)]);
    }
}

static WRITE_COMBINED: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

pub fn title_memory_write_combined(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let mut all = WRITE_COMBINED.write().unwrap_or_else(|e| e.into_inner());
    all.push((at as u64, (at + len) as u64));
}

pub(crate) fn write_combined_freed(at: usize, len: usize) {
    let (at, end) = (at as u64, at.saturating_add(len) as u64);
    let mut all = WRITE_COMBINED.write().unwrap_or_else(|e| e.into_inner());
    all.retain(|&(from, to)| {
        if len == 0 {
            from != at
        } else {
            to <= at || from >= end
        }
    });
}

fn is_write_combined(start: u64, len: u64) -> bool {
    let all = WRITE_COMBINED.read().unwrap_or_else(|e| e.into_inner());
    all.iter()
        .any(|&(from, to)| from <= start && start + len <= to)
}

static GPU_READONLY: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

static GPU_READONLY_BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn update_gpu_ro_bounds(all: &[(u64, u64)]) {
    let (lo, hi) = match (all.first(), all.last()) {
        (Some(&(first, _)), Some(&(_, last))) => (first, last),
        _ => (0, 0),
    };
    GPU_READONLY_BOUNDS[0].store(lo, Ordering::Relaxed);
    GPU_READONLY_BOUNDS[1].store(hi, Ordering::Relaxed);
}

pub(crate) fn gpu_ro_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !gpu_ro_check() && std::env::var_os("LEILA_GPU_RO_SKIP").is_none_or(|v| v != "0")
    })
}

pub(crate) fn gpu_ro_check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_GPU_RO_CHECK").is_some_and(|v| v == "1"))
}

pub(crate) static GPU_RO_LEFT: AtomicU64 = AtomicU64::new(0);

pub fn title_memory_gpu_readonly(at: usize, len: usize) {
    let Some(end) = (at as u64).checked_add(len as u64) else {
        return;
    };
    let start = at as u64;
    if len == 0 {
        return;
    }
    let mut all = GPU_READONLY.write().unwrap_or_else(|e| e.into_inner());
    let mut merged = Vec::with_capacity(all.len() + 1);
    let mut inserted = false;
    let (mut cur_s, mut cur_e) = (start, end);
    for &(a, b) in all.iter() {
        if b < cur_s {
            merged.push((a, b));
        } else if a > cur_e {
            if !inserted {
                merged.push((cur_s, cur_e));
                inserted = true;
            }
            merged.push((a, b));
        } else {
            cur_s = cur_s.min(a);
            cur_e = cur_e.max(b);
        }
    }
    if !inserted {
        merged.push((cur_s, cur_e));
    }
    *all = merged;
    update_gpu_ro_bounds(&all);
    drop(all);
    tracing::info!(
        start = format_args!("{start:#x}"),
        len = format_args!("{len:#x}"),
        "GPU-read-only title memory noted (LEILA_GPU_RO_SKIP={})",
        u8::from(gpu_ro_skip())
    );
}

pub fn title_memory_gpu_writable(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let start = at as u64;
    let end = start.saturating_add(len as u64);
    let hi = GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed);
    if hi <= start || GPU_READONLY_BOUNDS[0].load(Ordering::Relaxed) >= end {
        return;
    }
    let mut all = GPU_READONLY.write().unwrap_or_else(|e| e.into_inner());
    let mut next = Vec::with_capacity(all.len() + 1);
    for &(a, b) in all.iter() {
        if b <= start || a >= end {
            next.push((a, b));
        } else {
            if a < start {
                next.push((a, start));
            }
            if b > end {
                next.push((end, b));
            }
        }
    }
    *all = next;
    update_gpu_ro_bounds(&all);
}

pub(crate) fn has_gpu_readonly_from(at: usize) -> bool {
    GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed) > at as u64
}

pub(crate) fn gpu_readonly_freed(at: usize, len: usize) {
    let start = at as u64;
    if GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed) <= start {
        return;
    }
    if len != 0 {
        title_memory_gpu_writable(at, len);
        return;
    }
    let mut all = GPU_READONLY.write().unwrap_or_else(|e| e.into_inner());
    let before = all.len();
    all.retain(|&(a, _)| a != start);
    if all.len() != before {
        update_gpu_ro_bounds(&all);
    }
}

pub(crate) fn overlaps_gpu_readonly(start: u64, len: u64) -> bool {
    let end = start.saturating_add(len);
    if len == 0
        || GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed) <= start
        || GPU_READONLY_BOUNDS[0].load(Ordering::Relaxed) >= end
    {
        return false;
    }
    let all = GPU_READONLY.read().unwrap_or_else(|e| e.into_inner());
    let i = all.partition_point(|&(_, b)| b <= start);
    all.get(i).is_some_and(|&(a, _)| a < end)
}

fn writable_subranges(start: u64, len: u64) -> Option<Vec<(u64, u64)>> {
    let end = start.saturating_add(len);
    if len == 0
        || GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed) <= start
        || GPU_READONLY_BOUNDS[0].load(Ordering::Relaxed) >= end
    {
        return None;
    }
    let all = GPU_READONLY.read().unwrap_or_else(|e| e.into_inner());
    let mut i = all.partition_point(|&(_, b)| b <= start);
    if all.get(i).is_none_or(|&(a, _)| a >= end) {
        return None;
    }
    let mut out = Vec::new();
    let mut cursor = start;
    while let Some(&(a, b)) = all.get(i) {
        if a >= end {
            break;
        }
        if a > cursor {
            out.push((cursor, a));
        }
        cursor = cursor.max(b.min(end));
        if cursor >= end {
            break;
        }
        i += 1;
    }
    if cursor < end {
        out.push((cursor, end));
    }
    Some(out)
}

fn wc_no_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var_os("LEILA_WC_NO_BACK").is_some_and(|v| v == "1");
        asked && (!crate::hwrt::requested() || std::env::var_os("LEILA_WC_NO_BACK_RT").is_none_or(|v| v != "0"))
    })
}

fn wc_pieces() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WC_PIECES").is_some_and(|v| v == "1" || v == "2"))
}

fn wc_pieces_any() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WC_PIECES").is_some_and(|v| v == "2"))
}

fn wc_no_back_pc() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WC_NO_BACK_PC").is_some_and(|v| v == "1"))
}

fn wc_no_back_min() -> u64 {
    static MIN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| {
        if let Some(bytes) = std::env::var("LEILA_WC_NO_BACK_MIN_BYTES").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
            return bytes;
        }
        std::env::var("LEILA_WC_NO_BACK_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0) * 1024
    })
}

fn wc_no_back_cutoff() -> Option<u64> {
    wc_no_back().then(wc_no_back_min)
}

pub(crate) static WC_LEFT: AtomicU64 = AtomicU64::new(0);

fn wc_bar_mode() -> Option<&'static str> {
    static MODE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    MODE.get_or_init(|| std::env::var("LEILA_WC_BAR").ok()).as_deref()
}

fn wc_bar_is_smart() -> bool {
    matches!(wc_bar_mode(), Some("3") | Some("smart"))
}

fn wc_bar(len: u64, allow_uav: bool) -> bool {
    wc_bar_allowed_with_uav(wc_bar_mode(), wc_no_back_cutoff(), len, allow_uav)
}

#[cfg(test)]
fn wc_bar_allowed(mode: Option<&str>, cutoff: Option<u64>, len: u64) -> bool {
    wc_bar_allowed_with_uav(mode, cutoff, len, true)
}

fn wc_bar_allowed_with_uav(mode: Option<&str>, cutoff: Option<u64>, len: u64, allow_uav: bool) -> bool {
    match mode {
        Some("1") => cutoff.is_some_and(|min| len >= min),
        Some("2") => true,
        Some("3") | Some("smart") => !allow_uav || cutoff.is_some_and(|min| len >= min),
        _ => false,
    }
}

fn wc_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let (_, most) = card_limits();
    if size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > card_copy_line(budget, 80, crate::resource::room_line(budget))
    {
        return None;
    }
    if !reserve_card_copy_bytes(&CARD_BYTES[0], size, most.saturating_sub(CARD_BYTES[1].load(Ordering::Relaxed))) {
        return None;
    }
    let made = host.mapped_card_buffer(size, true);
    match &made {
        Some((buffer, _)) => crate::cardledger::retag(buffer, crate::cardledger::Kind::BufferCopyMapped),
        None => {
            CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        }
    }
    made
}

fn send_changed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::copystat::mode() != 0 {
            return false;
        }
        std::env::var_os("LEILA_SEND_CHANGED").is_some_and(|v| v != "0")
    })
}

fn keep_left() -> bool {
    crate::toggled!("LEILA_WC_KEEP_LEFT")
}

#[derive(Default, Debug)]
struct Cover {
    since: u64,
    ranges: Vec<(usize, usize)>,
}

impl Cover {
    const MOST: usize = 64;

    fn written(&mut self, write: u64) {
        if write > self.since {
            self.since = write;
            self.ranges.clear();
        }
    }

    fn holds(&self, a: usize, b: usize) -> bool {
        self.ranges.iter().any(|&(x, y)| x <= a && b <= y)
    }

    fn took(&mut self, a: usize, b: usize) {
        if a >= b || self.holds(a, b) {
            return;
        }
        let (mut a, mut b) = (a, b);
        self.ranges.retain(|&(x, y)| {
            let touches = x <= b && a <= y;
            if touches {
                a = a.min(x);
                b = b.max(y);
            }
            !touches
        });
        self.ranges.push((a, b));
        if self.ranges.len() > Self::MOST {
            self.ranges.remove(0);
        }
    }
}

static SEND: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[cfg(feature = "diagnostics")]
pub(crate) fn send_stats() -> [u64; 4] {
    [0, 1, 2, 3].map(|i| SEND[i].swap(0, Ordering::Relaxed))
}

pub(crate) fn exact_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_EXACT_BACK").is_none_or(|v| v != "0"))
}

pub(crate) static PUT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn dword_runs(at: usize, title: &[u8], merged: &[u8], gap: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (from, n) in changed_runs(merged, title) {
        let lo = ((at + from) & !3).max(at) - at;
        let hi = ((at + from + n + 3) & !3).min(at + title.len()) - at;
        match runs.last_mut() {
            Some((a, len)) if lo <= *a + *len + gap => *len = (*len).max(hi - *a),
            _ => runs.push((lo, hi - lo)),
        }
    }
    runs
}

fn word_runs(at: usize, title: &[u8], held: &[u8]) -> Vec<(usize, usize)> {
    #[cfg(target_arch = "x86_64")]
    if at.is_multiple_of(4) && title.len().is_multiple_of(4) && title.len() == held.len() && std::arch::is_x86_feature_detected!("avx2") {
        return unsafe { word_runs_avx2(title, held) };
    }
    dword_runs(at, title, held, 0)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn word_runs_avx2(title: &[u8], held: &[u8]) -> Vec<(usize, usize)> {
    use std::arch::x86_64::*;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut push = |from: usize, len: usize| match runs.last_mut() {
        Some((a, n)) if *a + *n == from => *n += len,
        _ => {
            if runs.is_empty() {
                runs.reserve(128);
            }
            runs.push((from, len));
        }
    };
    let n = title.len();
    let mut i = 0;
    while i + 256 <= n {
        let mut differ = 0u64;
        for k in 0..8 {
            let same = unsafe {
                _mm256_cmpeq_epi32(
                    _mm256_loadu_si256(title.as_ptr().add(i + 32 * k).cast()),
                    _mm256_loadu_si256(held.as_ptr().add(i + 32 * k).cast()),
                )
            };
            differ |= u64::from(!_mm256_movemask_ps(_mm256_castsi256_ps(same)) as u8) << (8 * k);
        }
        while differ != 0 {
            let first = differ.trailing_zeros();
            let count = (differ >> first).trailing_ones();
            push(i + 4 * first as usize, 4 * count as usize);
            if first + count >= 64 {
                break;
            }
            differ &= u64::MAX << (first + count);
        }
        i += 256;
    }
    while i + 4 <= n {
        if title[i..i + 4] != held[i..i + 4] {
            push(i, 4);
        }
        i += 4;
    }
    runs
}

fn word_runs_and_update(at: usize, title: &[u8], held: &mut [u8]) -> Vec<(usize, usize)> {
    #[cfg(target_arch = "x86_64")]
    if at.is_multiple_of(4) && title.len().is_multiple_of(4) && title.len() == held.len() && std::arch::is_x86_feature_detected!("avx2") {
        return unsafe { word_runs_and_update_avx2(title, held) };
    }
    let runs = dword_runs(at, title, held, 0);
    for &(a, len) in &runs {
        held[a..a + len].copy_from_slice(&title[a..a + len]);
    }
    runs
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn word_runs_and_update_avx2(title: &[u8], held: &mut [u8]) -> Vec<(usize, usize)> {
    use std::arch::x86_64::*;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut push = |from: usize, len: usize| match runs.last_mut() {
        Some((a, n)) if *a + *n == from => *n += len,
        _ => {
            if runs.is_empty() {
                runs.reserve(128);
            }
            runs.push((from, len));
        }
    };
    let n = title.len();
    let mut i = 0;
    while i + 256 <= n {
        let mut differ = 0u64;
        for k in 0..8 {
            let mask = unsafe {
                let tv = _mm256_loadu_si256(title.as_ptr().add(i + 32 * k).cast());
                let hp = held.as_mut_ptr().add(i + 32 * k).cast();
                let hv = _mm256_loadu_si256(hp);
                let same = _mm256_cmpeq_epi32(tv, hv);
                let m = !_mm256_movemask_ps(_mm256_castsi256_ps(same)) as u8;
                if m != 0 {
                    _mm256_storeu_si256(hp, tv);
                }
                m
            };
            differ |= u64::from(mask) << (8 * k);
        }
        while differ != 0 {
            let first = differ.trailing_zeros();
            let count = (differ >> first).trailing_ones();
            push(i + 4 * first as usize, 4 * count as usize);
            if first + count >= 64 {
                break;
            }
            differ &= u64::MAX << (first + count);
        }
        i += 256;
    }
    while i + 4 <= n {
        if title[i..i + 4] != held[i..i + 4] {
            held[i..i + 4].copy_from_slice(&title[i..i + 4]);
            push(i, 4);
        }
        i += 4;
    }
    runs
}

fn under_wide() -> bool {
    crate::toggled!("LEILA_UNDER_WIDE")
}

fn put_changed(at: usize, title: &[u8], merged: &[u8]) -> usize {
    let kept = crate::dxr::keep_answers(at, title, merged);
    let merged = kept.as_deref().unwrap_or(merged);
    crate::watch::landing(at, title.len());
    struct RecordEpochOnDrop(usize, usize);
    impl Drop for RecordEpochOnDrop {
        fn drop(&mut self) {
            if crate::watch::epochs_on() {
                crate::watch::record_write_epoch(self.0, self.1);
            }
        }
    }
    let _record_epoch = RecordEpochOnDrop(at, title.len());
    if !exact_back() {
        crate::host::write_mapped(at as *mut u8, merged.as_ptr(), merged.len());
        return merged.len();
    }
    if crate::safecopy::on() {
        PUT[0].fetch_add(1, Ordering::Relaxed);
        PUT[2].fetch_add(merged.len() as u64, Ordering::Relaxed);
        let since = crate::watch::changes();
        if unsafe { crate::safecopy::put_changed(at as *mut u8, title, merged) } {
            return merged.len();
        }
        let mut from = 0;
        while from < merged.len() {
            let n = (4096 - (at + from) % 4096).min(merged.len() - from);
            let (was, now) = (&title[from..from + n], &merged[from..from + n]);
            let put = || unsafe { crate::safecopy::put_changed((at + from) as *mut u8, was, now) };
            if !put() && !crate::watch::again_after_change(since, put) {
                crate::watch::lost("what shaders wrote", at + from, n);
            }
            from += n;
        }
        return merged.len();
    }
    let mut runs = word_runs(at, title, merged);
    if runs.len() > 64 {
        runs = dword_runs(at, title, merged, 32);
        PUT[3].fetch_add(1, Ordering::Relaxed);
    }
    let mut written = 0;
    for &(from, n) in &runs {
        crate::host::write_mapped((at + from) as *mut u8, merged[from..].as_ptr(), n);
        written += n;
    }
    PUT[0].fetch_add(1, Ordering::Relaxed);
    PUT[1].fetch_add(runs.len() as u64, Ordering::Relaxed);
    PUT[2].fetch_add(written as u64, Ordering::Relaxed);
    written
}

#[cfg(test)]
pub(crate) fn land_as_before(start: usize, now: usize, held: usize, n: usize, title: &mut Vec<u8>) {
    let (gpu, held) = unsafe { (std::slice::from_raw_parts(now as *const u8, n), std::slice::from_raw_parts_mut(held as *mut u8, n)) };
    let Some(first) = first_difference(gpu, held) else {
        return;
    };
    let last = last_difference(gpu, held).unwrap_or(first);
    let n = last + 1 - first;
    title.clear();
    title.resize(n, 0);
    assert!(crate::host::read_into((start + first) as *const u8, title));
    let was = title.clone();
    if merge_piece(&gpu[first..=last], &mut held[first..=last], title) {
        put_changed(start + first, &was, title);
    }
}

#[cfg(test)]
mod merge_tests {
    use super::{PIECE, back_piece, changed_runs, dword_runs, put_changed, word_runs};

    #[test]
    fn a_piece_put_back_reads_only_its_stretch() {
        let old: Vec<u8> = (0..PIECE).map(|i| (i * 7 + i / 251) as u8).collect();
        let mut title_memory = old.clone();
        title_memory[7] ^= 0x11;
        title_memory[40_000] ^= 0x22;
        let mut host = old.clone();
        for at in [5, 9] {
            host[at] ^= 0x33;
        }
        let gpu = host.clone();
        let mut scratch = Vec::new();
        let (mut mask, mut runs) = (Vec::new(), Vec::new());
        let mut asked = None;
        let read = |first: usize, into: &mut [u8]| {
            asked = Some((first, into.len()));
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), Some((5, 5)));
        assert_eq!(asked, Some((5, 5)));
        let mut wanted = title_memory[5..10].to_vec();
        wanted[0] = gpu[5];
        wanted[4] = gpu[9];
        assert_eq!(scratch, wanted);
        assert_eq!(host[5..10], wanted);
        assert_eq!(runs, [(0, 1), (4, 1)]);
        assert!(host[..5] == gpu[..5] && host[10..] == gpu[10..]);
        assert!(scratch.capacity() < PIECE / 2, "scratch of {} bytes for a stretch of 5", scratch.capacity());

        let mut same = old.clone();
        assert_eq!(back_piece(&mut same, &old, &mut scratch, &mut mask, &mut runs, |_, _| unreachable!()), None);
        let mut host = gpu.clone();
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, |_, _| false), None);
        assert!(host == gpu);
        let mut title_memory = old.clone();
        title_memory[5] = gpu[5];
        title_memory[9] = gpu[9];
        let mut host = gpu.clone();
        let read = |first: usize, into: &mut [u8]| {
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), None);
        let mut host: Vec<u8> = old.iter().map(|b| !b).collect();
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, |_, into| into.len() == PIECE), Some((0, PIECE)));
        assert_eq!(scratch.len(), PIECE);
    }

    #[test]
    fn a_byte_both_changed_keeps_the_titles_and_only_gpu_bytes_are_written() {
        let old = vec![1u8, 2, 3, 4, 5, 6];
        let mut host = old.clone();
        host[1] = 20;
        host[3] = 40;
        host[4] = 50;
        let mut title_memory = old.clone();
        title_memory[3] = 44;
        title_memory[5] = 66;
        let (mut scratch, mut mask, mut runs) = (Vec::new(), Vec::new(), Vec::new());
        let read = |first: usize, into: &mut [u8]| {
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), Some((1, 4)));
        assert_eq!(scratch, [20, 3, 44, 50], "the title's byte where both changed");
        assert_eq!(host[1..5], [20, 3, 44, 50], "the copy takes the result");
        assert_eq!(runs, [(0, 1), (3, 1)], "the GPU's bytes only");
    }

    #[test]
    fn a_put_waits_for_a_change_of_mapping() {
        use crate::memcalls::sys::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(at, 0);
        put_changed(at, &[0; 64], &[3; 64]);
        let (began, wait) = std::sync::mpsc::channel();
        let change = std::thread::spawn(move || {
            let _changing = crate::watch::title_memory_remapping();
            began.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!unsafe { VirtualAlloc(at as _, 4096, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        });
        wait.recv().unwrap();
        put_changed(at, &[0; 64], &[1; 64]);
        change.join().unwrap();
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, 64) }, [1; 64]);
        unsafe { VirtualFree(at as _, 0, MEM_RELEASE) };
    }

    #[test]
    fn dword_runs_hold_the_dwords_that_changed() {
        let title: Vec<u8> = (0..200u32).map(|i| (i * 7 + 3) as u8).collect();
        for at in [0x1000usize, 0x1001, 0x1002, 0x1003] {
            for changes in [vec![0], vec![199], vec![5, 6], vec![8, 12, 40, 41, 43, 120]] {
                let mut merged = title.clone();
                for &c in &changes {
                    merged[c] ^= 0x55;
                }
                let runs = dword_runs(at, &title, &merged, 0);
                let held: Vec<usize> = runs.iter().flat_map(|&(a, n)| a..a + n).collect();
                let mut expect: Vec<usize> = (0..200).filter(|i| changes.iter().any(|c| (at + c) / 4 == (at + i) / 4)).collect();
                expect.dedup();
                assert_eq!(held, expect, "{at:#x} {changes:?}");
                let joined = dword_runs(at, &title, &merged, 32);
                assert!(joined.len() <= runs.len());
                assert!(runs.iter().all(|r| joined.iter().any(|j| j.0 <= r.0 && r.0 + r.1 <= j.0 + j.1)));
            }
        }
        assert!(dword_runs(0, &title, &title, 0).is_empty());
    }

    #[test]
    #[ignore]
    fn runs_of_equal_pages() {
        let (a, b) = (vec![7u8; 64 << 10], vec![7u8; 64 << 10]);
        let eights = || {
            let (now, was) = (std::hint::black_box(&a), std::hint::black_box(&b));
            let mut i = 0;
            while i + 8 <= now.len() && now[i..i + 8] == was[i..i + 8] {
                i += 8;
            }
            std::hint::black_box(i);
        };
        let best = |f: &dyn Fn()| {
            (0..500)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1e6
                })
                .fold(f64::MAX, f64::min)
        };
        let runs = || drop(std::hint::black_box(changed_runs(std::hint::black_box(&a), std::hint::black_box(&b))));
        println!("64 KiB that are the same: {:.1} us by eights, {:.1} us now", best(&eights), best(&runs));
    }

    #[test]
    fn word_runs_are_the_dword_runs() {
        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        for round in 0..200 {
            let n = 4 * (random() as usize % 400);
            let was: Vec<u8> = (0..n).map(|_| random() as u8).collect();
            let mut now = was.clone();
            for _ in 0..random() % 200 {
                if n == 0 {
                    break;
                }
                let at = random() as usize % n;
                let len = (random() as usize % 24).min(n - at);
                for b in &mut now[at..at + len] {
                    *b = random() as u8;
                }
            }
            assert_eq!(word_runs(0x1000, &now, &was), dword_runs(0x1000, &now, &was, 0), "round {round}");
        }
    }

    #[test]
    fn word_runs_and_update_matches_word_runs_and_copies_exactly() {
        let mut seed = 19u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        let check = |at: usize, title: &[u8], was: &[u8], tag: &str| {
            let expected_runs = word_runs(at, title, was);
            let mut held = was.to_vec();
            let got_runs = super::word_runs_and_update(at, title, &mut held);
            assert_eq!(got_runs, expected_runs, "runs mismatch ({tag})");
            assert_eq!(held, title, "updated bytes mismatch ({tag})");
        };
        for round in 0..200 {
            let n = 4 * (random() as usize % 512);
            let was: Vec<u8> = (0..n).map(|_| random() as u8).collect();
            let mut title = was.clone();
            for _ in 0..random() % 200 {
                if n == 0 {
                    break;
                }
                let at = random() as usize % n;
                let len = (random() as usize % 32).min(n - at);
                for b in &mut title[at..at + len] {
                    *b = random() as u8;
                }
            }
            check(0x1000, &title, &was, &format!("aligned round {round}"));
        }
        for &(at, n) in &[(0x1001, 0), (0x1001, 1), (0x1001, 19), (0x1003, 275), (0x1000, 37)] {
            let was: Vec<u8> = (0..n).map(|i| (i * 7 + 3) as u8).collect();
            let title: Vec<u8> = was.iter().enumerate().map(|(i, &b)| if i % 3 == 0 { b ^ 0x5a } else { b }).collect();
            check(at, &title, &was, &format!("fallback at={at:#x} n={n}"));
        }
        for &n in &[0usize, 4, 256, 512, 772] {
            let was: Vec<u8> = (0..n).map(|i| i as u8).collect();
            let all_diff: Vec<u8> = was.iter().map(|&b| b ^ 0xff).collect();
            check(0x1000, &all_diff, &was, &format!("all-differ n={n}"));
            check(0x1000, &was, &was, &format!("none-differ n={n}"));
        }
    }

    #[test]
    fn changed_runs_are_exactly_the_bytes_that_differ() {
        let was: Vec<u8> = (0..300u32).map(|i| (i * 13 + 5) as u8).collect();
        for changes in [vec![], vec![0], vec![299], vec![7, 8, 9], vec![7, 9], vec![15, 16, 17, 23, 24, 64, 65, 66, 67, 68, 69, 70, 71, 72, 298, 299]] {
            let mut now = was.clone();
            for &at in &changes {
                now[at] ^= 0x41;
            }
            let runs = changed_runs(&now, &was);
            let mut put = was.clone();
            let mut held = Vec::new();
            for &(at, n) in &runs {
                assert!(n > 0);
                put[at..at + n].copy_from_slice(&now[at..at + n]);
                held.extend(at..at + n);
            }
            assert_eq!(put, now, "{changes:?}");
            assert_eq!(held, changes, "{changes:?}");
            assert!(runs.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0), "{changes:?}");
        }
        assert!(changed_runs(&[], &[]).is_empty());
    }

    #[test]
    fn changed_runs_are_the_same_with_the_vector_scans() {
        let Some(scan) = leila_simd::memory::vector_kernels() else { return };
        let scalar = leila_simd::memory::SCALAR;
        let mut seed = 11u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        let was: Vec<u8> = (0..5000).map(|_| random() as u8).collect();
        for density in [0, 1, 20, 200, 1000] {
            let mut now = was.clone();
            for b in &mut now {
                if random() % 1000 < density {
                    *b ^= 1 + random() as u8 % 255;
                }
            }
            for (from, to) in [(0, 5000), (1, 4999), (3, 300), (31, 33), (64, 64), (100, 357), (4000, 4096)] {
                let (a, b) = (&now[from..to], &was[from..to]);
                let want = crate::shadow::changed_runs_with(a, b, scalar);
                assert_eq!(crate::shadow::changed_runs_with(a, b, scan), want, "density {density}, {from}..{to}");
                assert_eq!(changed_runs(a, b), want, "density {density}, {from}..{to}");
            }
        }
    }
}

static LIVE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

impl Drop for Shadow {
    fn drop(&mut self) {
        if let Some(place) = &self.place {
            crate::inplace::gone(self.window, self.len);
            crate::residency::placement_freed(place.backing, self.window, self.len);
            return;
        }
        crate::residency::fallback_freed(self.fallback.0, self.fallback.1);
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(self.len, Ordering::Relaxed);
        if crate::clobber::on()
            && let Some(wrote) = self.left_ranges.get_mut().unwrap_or_else(|e| e.into_inner()).iter().map(|r| r.2).max()
        {
            crate::clobber::freed(self.start, self.len, self.id, wrote);
        }
        if self.kept.get_mut().unwrap_or_else(|e| e.into_inner()).1 {
            KEPT_BYTES.fetch_sub(self.len, Ordering::Relaxed);
        }
        let window = self.window;
        if self.mapped && window {
            WINDOW_MAPPED_BYTES.fetch_sub(self.len, Ordering::Relaxed);
        } else if self.mapped {
            CARD_BYTES[0].fetch_sub(self.width(), Ordering::Relaxed);
        }
        if let Some(card) = &mut self.card {
            if card.paged.is_none() {
                card_count(card.arena, card.system, window).fetch_sub(card.size, Ordering::Relaxed);
            }
            if crate::pagemap::on() && !card.system && card.arena != Arena::Spilled && card.me.get().is_some() {
                crate::pagemap::card_copy(self.start, self.len, false);
            }
            if let Some(before) = card.before.get_mut() {
                CARD_BYTES[1].fetch_sub(before.held, Ordering::Relaxed);
            }
            if *card.nomirror.off.get_mut() {
                NO_MIRROR_NOW.fetch_sub(card.staging.droppable().unwrap_or(0), Ordering::Relaxed);
            }
        }
    }
}

fn keeps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_KEEP_SNAPSHOTS").is_some_and(|v| v == "1"))
}

static KEPT_BYTES: AtomicU64 = AtomicU64::new(0);
fn kept_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("LEILA_KEEP_SNAPSHOTS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256) << 20
    })
}

fn pieces_of(start: usize, from: usize, to: usize) -> std::ops::Range<usize> {
    let first = start / PIECE;
    (start + from) / PIECE - first..(start + to - 1) / PIECE - first + 1
}

fn piece_at(start: usize, len: usize, piece: usize) -> (usize, usize) {
    let first = start / PIECE;
    let lo = ((first + piece) * PIECE).saturating_sub(start);
    let hi = ((first + piece + 1) * PIECE - start).min(len);
    (lo, hi)
}

#[cfg(test)]
mod piece_tests {
    use super::{PIECE, piece_at, pieces_of};

    #[test]
    fn pieces_cover_the_copy_as_the_compare_cuts_it() {
        for start in [0usize, 1, 4096, PIECE - 1, PIECE, PIECE + 77, 5 * PIECE + 12345] {
            for len in [1usize, 100, PIECE - 1, PIECE, PIECE + 1, 3 * PIECE + 500] {
                let count = pieces_of(start, 0, len).end;
                let mut at = 0;
                for piece in 0..count {
                    let (lo, hi) = piece_at(start, len, piece);
                    assert_eq!(lo, at, "{start} {len} {piece}");
                    let n = (PIECE - (start + at) % PIECE).min(len - at);
                    assert_eq!(hi, at + n, "{start} {len} {piece}");
                    assert_eq!(pieces_of(start, lo, hi), piece..piece + 1);
                    assert_eq!(pieces_of(start, hi - 1, hi), piece..piece + 1);
                    at = hi;
                }
                assert_eq!(at, len, "{start} {len}");
                assert_eq!(pieces_of(start, 0, len), 0..count);
            }
        }
    }
}

#[cfg(test)]
fn stale_pages_in(base: usize, copied: &[u64], a: usize, e: usize, written: &[(usize, u64)]) -> Vec<usize> {
    let lo = (a / PAGE).max(base);
    let hi = e.div_ceil(PAGE).min(base + copied.len());
    if lo >= hi {
        return Vec::new();
    }
    let mut wi = written.partition_point(|&(p, _)| p < lo);
    let mut out = Vec::new();
    for page in lo..hi {
        let at = copied[page - base];
        if at == 0 {
            out.push(page);
            continue;
        }
        while wi < written.len() && written[wi].0 < page {
            wi += 1;
        }
        if wi < written.len() && written[wi].0 == page && written[wi].1 > at {
            out.push(page);
        }
    }
    out
}

fn stale_pages_in_atomic(base: usize, copied: &[AtomicU64], a: usize, e: usize, written: &[(usize, u64)]) -> Vec<usize> {
    (a / PAGE..e.div_ceil(PAGE))
        .filter(|&page| page >= base)
        .filter(|&page| match copied.get(page - base).map(|a| a.load(Ordering::Acquire)) {
            None => false,
            Some(0) => true,
            Some(at) => written
                .binary_search_by_key(&page, |&(p, _)| p)
                .is_ok_and(|i| written[i].1 > at),
        })
        .collect()
}

fn by_parts(runs: Vec<(usize, usize, bool)>, pages: &[(usize, u64)], parts: &[u16]) -> Vec<(usize, usize, bool)> {
    const PART: usize = PAGE / 16;
    if parts.iter().all(|&p| p == u16::MAX) {
        return runs;
    }
    let mut out: Vec<(usize, usize, bool)> = Vec::with_capacity(runs.len() + pages.len());
    let mut pages = pages.iter().zip(parts).peekable();
    for (from, to, known) in runs {
        if !known {
            out.push((from, to, known));
            continue;
        }
        while let Some((&(page, _), &parts)) = pages.next_if(|((page, _), _)| page * PAGE < to) {
            for (first, past) in crate::watch::part_runs(parts) {
                let (a, b) = ((page * PAGE + first * PART).max(from), (page * PAGE + past * PART).min(to));
                if a >= b {
                    continue;
                }
                match out.last_mut() {
                    Some((_, end, true)) if *end == a => *end = b,
                    _ => out.push((a, b, true)),
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod landing_tests {
    use super::{KERNEL_PAGE, Shadow};

    #[test]
    fn what_a_landing_wrote_is_not_sent_up_again() {
        const PAGES: usize = 6;
        let room = vec![7u8; (PAGES + 1) * KERNEL_PAGE];
        let title = room.as_ptr() as usize;
        let title = title.next_multiple_of(KERNEL_PAGE);
        let mut side = vec![7u8; PAGES * KERNEL_PAGE];
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), side.len() as u64, true);
        let write = |page: usize| {
            unsafe { ((title + page * KERNEL_PAGE + 9) as *mut u8).write_volatile(8) }
        };
        let page = |from: usize, to: usize| (title + from * KERNEL_PAGE, title + to * KERNEL_PAGE);
        copy.note_landing(KERNEL_PAGE, 4 * KERNEL_PAGE);
        write(2);
        let (from, to) = page(0, 6);
        copy.take_landed(from, to);
        let mut dirty = copy.take_dirty();
        dirty.sort_unstable();
        let part = |a: usize, b: usize| (a * KERNEL_PAGE, b * KERNEL_PAGE);
        assert_eq!(super::joined(dirty), [part(0, 1), part(2, 3), part(4, 6)]);
        assert_eq!(side[2 * KERNEL_PAGE + 9], 8);
        let (from, to) = page(1, 2);
        copy.take_landed(from, to);
        assert_eq!(copy.take_dirty(), [part(1, 2)]);
        copy.note_landing(3 * KERNEL_PAGE, 3 * KERNEL_PAGE + 1);
        let (from, to) = page(3, 4);
        copy.take_landed(from, from + 100);
        copy.take_landed(from, to);
        assert_eq!(copy.take_dirty(), []);
        drop(room);
    }

    #[test]
    fn take_batches_dirty_runs_for_whole_and_diff_paths() {
        use super::PAGE;
        const PAGES: usize = 3;
        let mut room = vec![0x11u8; (PAGES + 1) * PAGE];
        let title = (room.as_ptr() as usize).next_multiple_of(PAGE);
        let title_off = title - room.as_ptr() as usize;
        let mut side = vec![0u8; PAGES * PAGE];
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), side.len() as u64, true);
        copy.changes_only.store(true, std::sync::atomic::Ordering::Relaxed);

        copy.take(title, title + PAGES * PAGE, false);
        assert_eq!(copy.take_dirty(), [(0, PAGES * PAGE)]);
        assert!(side.iter().all(|&b| b == 0x11));

        room[title_off + 64..title_off + 68].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        room[title_off + 2 * PAGE + 128..title_off + 2 * PAGE + 132].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());
        copy.take(title, title + PAGES * PAGE, true);
        let mut dirty = copy.take_dirty();
        dirty.sort_unstable();
        assert_eq!(dirty, [(64, 68), (2 * PAGE + 128, 2 * PAGE + 132)]);
        assert_eq!(&side[64..68], &0xDEAD_BEEFu32.to_le_bytes());
        assert_eq!(&side[2 * PAGE + 128..2 * PAGE + 132], &0xCAFE_BABEu32.to_le_bytes());

        copy.take(title, title + PAGES * PAGE, true);
        assert_eq!(copy.take_dirty(), []);
    }
}

#[cfg(test)]
mod keep_left_tests {
    use super::{Cover, MEMO_SLOTS, PAGE, Shadow, memo_slot};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    struct Two {
        room: Vec<u8>,
        title: usize,
        side: Vec<u8>,
        copy: Arc<Shadow>,
    }

    fn two(left: bool) -> Two {
        let room = vec![0x11u8; 3 * PAGE];
        let title = (room.as_ptr() as usize).next_multiple_of(PAGE);
        let mut side = vec![0u8; 2 * PAGE];
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), side.len() as u64, true);
        copy.left.store(left, Ordering::Relaxed);
        Two { room, title, side, copy }
    }

    impl Two {
        fn refresh(&self, a: usize, b: usize, now: u64, written: &[(usize, u64)]) -> Vec<(usize, usize)> {
            self.copy.copy_stale(self.title + a, self.title + b, now, written);
            let mut dirty = self.copy.take_dirty();
            dirty.sort_unstable();
            super::joined(dirty)
        }

        fn evicting(&self, a: usize, b: usize, len: usize) -> (usize, usize) {
            let slot = memo_slot(self.title + a, self.title + b, MEMO_SLOTS);
            (PAGE..2 * PAGE - len)
                .step_by(4)
                .map(|at| (at, at + len))
                .find(|&(x, y)| memo_slot(self.title + x, self.title + y, MEMO_SLOTS) == slot)
                .expect("a range with the same memo slot")
        }

        fn page(&self, offset: usize) -> usize {
            (self.title + offset) / PAGE
        }

        fn at(&self, offset: usize) -> usize {
            self.title - self.room.as_ptr() as usize + offset
        }
    }

    #[test]
    fn a_range_taken_again_without_a_title_write_keeps_what_shaders_left() {
        let (a, b) = (0x100, 0x200);
        for left in [true, false] {
            let mut t = two(left);
            assert_eq!(t.refresh(a, b, 1, &[]), [(a, b)]);
            assert!(t.side[a..b].iter().all(|&x| x == 0x11));
            assert_eq!(t.refresh(0x1000, 0x1400, 2, &[]), [(0x1000, 0x1400)]);
            let (c, d) = t.evicting(a, b, 0x800);
            assert_eq!(t.refresh(c, d, 3, &[]), [(c, d)]);
            let again = t.refresh(a, b, 4, &[]);
            if left {
                assert_eq!(again, [], "nothing changed: nothing goes over the card's bytes");
            } else {
                assert_eq!(again, [(a, b)], "shader writes come back: taken whole as before");
            }
            let i = t.at(a + 8);
            t.room[i] = 0x22;
            let page = t.page(a);
            let (c, d) = t.evicting(a, b, 0x900);
            t.refresh(c, d, 5, &[]);
            assert_eq!(t.refresh(a, b, 6, &[(page, 6)]), [(a, b)]);
            assert_eq!(t.side[a + 8], 0x22);
            let (c, d) = t.evicting(a, b, 0xa00);
            t.refresh(c, d, 7, &[]);
            let again = t.refresh(a, b, 8, &[(page, 6)]);
            assert_eq!(again.is_empty(), left);
            drop(t.room);
        }
    }

    #[test]
    fn a_word_the_title_sets_again_goes_up_although_another_range_was_taken_since() {
        let (a, b) = (0x100, 0x200);
        let (counter, past) = (0x2000, 0x2010);
        let t = two(true);
        let page = t.page(a);
        assert_eq!(t.refresh(a, b, 1, &[]), [(a, b)]);
        assert_eq!(t.refresh(counter, past, 1, &[]), [(counter, past)]);
        assert_eq!(t.refresh(a, b, 2, &[(page, 2)]), [(a, b)]);
        assert_eq!(t.refresh(counter, past, 2, &[(page, 2)]), [(counter, past)]);
        assert_eq!(t.refresh(counter, past, 3, &[(page, 2)]), []);
        drop(t.room);
    }

    #[test]
    fn a_change_the_write_watch_missed_goes_up_as_its_dwords() {
        let (a, b) = (0x100, 0x200);
        let mut t = two(true);
        assert_eq!(t.refresh(a, b, 1, &[]), [(a, b)]);
        let (c, d) = t.evicting(a, b, 0x800);
        assert_eq!(t.refresh(c, d, 2, &[]), [(c, d)]);
        let at = t.at(a + 0x40);
        t.room[at..at + 4].copy_from_slice(&0x3F80_0000u32.to_le_bytes());
        assert_eq!(t.refresh(a, b, 3, &[]), [(a + 0x40, a + 0x44)]);
        assert_eq!(&t.side[a + 0x40..a + 0x44], &0x3F80_0000u32.to_le_bytes());
        drop(t.room);
    }

    #[test]
    fn a_cover_holds_what_was_taken_since_the_last_write_and_nothing_else() {
        let mut c = Cover::default();
        assert!(!c.holds(0x10, 0x20));
        c.took(0x10, 0x20);
        c.took(0x20, 0x30);
        c.took(0x80, 0x90);
        assert!(c.holds(0x18, 0x28) && c.holds(0x80, 0x90));
        assert!(!c.holds(0x28, 0x88) && !c.holds(0x80, 0x91));
        c.written(0);
        assert!(c.holds(0x10, 0x30));
        c.written(5);
        assert!(!c.holds(0x10, 0x20));
        c.took(0x10, 0x20);
        c.written(5);
        c.written(4);
        assert!(c.holds(0x10, 0x20));
        for i in 0..2 * Cover::MOST {
            c.took(0x1000 + 0x20 * i, 0x1000 + 0x20 * i + 0x10);
        }
        assert_eq!(c.ranges.len(), Cover::MOST);
        assert!(!c.holds(0x1000, 0x1030));
    }
}

#[cfg(test)]
mod parts_tests {
    use super::{PAGE, by_parts};

    #[test]
    fn runs_are_cut_to_the_parts_written() {
        const P: usize = PAGE / 16;
        let at = |page: usize, part: usize| page * PAGE + part * P;
        let runs = vec![
            (at(10, 1) + 100, at(12, 0), true),
            (at(12, 0), at(13, 0), false),
            (at(14, 0), at(14, 9) + 7, true),
        ];
        let pages = [(10, 5), (11, 5), (14, 6)];
        assert_eq!(by_parts(runs.clone(), &pages, &[u16::MAX; 3]), runs);
        assert_eq!(
            by_parts(runs, &pages, &[0b1000_0000_0000_0011, 0b11, 0b10_0000_0000]),
            [
                (at(10, 1) + 100, at(10, 2), true),
                (at(10, 15), at(11, 2), true),
                (at(12, 0), at(13, 0), false),
                (at(14, 9), at(14, 9) + 7, true),
            ]
        );
    }
}

#[cfg(test)]
mod stale_tests {
    use super::*;

    #[test]
    fn pages_never_taken_are_stale_written_or_not() {
        let base = 0x100;
        let copied = [5, 0, 5, 5];
        let at = |page: usize| page * PAGE;
        let written = [(0x102, 6), (0x103, 4)];
        assert_eq!(stale_pages_in(base, &copied, at(0x100), at(0x104), &written), [0x101, 0x102]);
        assert_eq!(stale_pages_in(base, &copied, at(0x101) + 8, at(0x101) + 16, &[]), [0x101]);
        assert!(stale_pages_in(base, &copied, at(0x104), at(0x106), &[(0x104, 9)]).is_empty());
        let copied6 = [5, 5, 0, 5, 5, 5];
        let sparse = [(0x0f0, 9), (0x0ff, 9), (0x100, 4), (0x103, 9), (0x105, 7), (0x110, 9)];
        assert_eq!(stale_pages_in(base, &copied6, at(0x100), at(0x106), &sparse), [0x102, 0x103, 0x105]);
    }
}

static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static TAKEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[cfg(feature = "diagnostics")]
pub(crate) fn window_trim() -> [u64; 5] {
    let cut = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        trim(loose.iter().map(|(&(start, bytes), s)| {
            let asked = [s.asked[0].load(Ordering::Relaxed), s.asked[1].load(Ordering::Relaxed)];
            (start, bytes, asked, s.unsized_asks.load(Ordering::Relaxed) > 0)
        }))
    };
    [TAKEN[0].load(Ordering::Relaxed), TAKEN[1].load(Ordering::Relaxed), cut[0], cut[1], cut[2]]
}

#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
fn trim(windows: impl Iterator<Item = (u64, u64, [u64; 2], bool)>) -> [u64; 3] {
    let mut out = [0u64; 3];
    for (start, bytes, [low, high], unsized_ask) in windows {
        if low >= high {
            continue;
        }
        let below = (low & !(TAIL_STEP - 1)).saturating_sub(start).min(bytes);
        out[0] += below;
        if unsized_ask {
            out[1] += below;
        } else {
            out[2] += (start + bytes).saturating_sub(high.next_multiple_of(1 << 20).max(start + below));
        }
    }
    out
}

pub(crate) fn window_reach() -> WindowSpan {
    let loose = LOOSE.read().unwrap_or_else(|e| e.into_inner());
    let mut seen = std::collections::HashSet::new();
    asked_span(
        loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| {
                let asked = [s.asked[0].load(Ordering::Relaxed), s.asked[1].load(Ordering::Relaxed)];
                (s.start, s.len, asked, s.unsized_asks.load(Ordering::Relaxed) > 0)
            }),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WindowSpan {
    pub(crate) sized: [u64; 3],
    pub(crate) unsized_asked: [u64; 4],
    pub(crate) never: [u64; 2],
}

fn asked_span(windows: impl Iterator<Item = (u64, u64, [u64; 2], bool)>) -> WindowSpan {
    let mut out = WindowSpan::default();
    for (start, bytes, [low, high], unsized_ask) in windows {
        if low >= high {
            out.never[0] += 1;
            out.never[1] += bytes;
            continue;
        }
        let end = start + bytes;
        let between = high.min(end).saturating_sub(low.max(start)).min(bytes);
        if unsized_ask {
            out.unsized_asked[0] += 1;
            out.unsized_asked[1] += bytes;
            out.unsized_asked[2] += end.saturating_sub(low.max(start)).min(bytes);
            out.unsized_asked[3] += between;
        } else {
            out.sized[0] += 1;
            out.sized[1] += bytes;
            out.sized[2] += between;
        }
    }
    out
}

#[cfg(test)]
mod asked_span_tests {
    use super::{WindowSpan, asked_span};

    const MIB: u64 = 1 << 20;

    #[test]
    fn the_span_of_each_window_is_what_was_asked_for() {
        let windows = [
            (4 * MIB, 4 * MIB, [5 * MIB, 5 * MIB + 64 * 1024], false),
            (8 * MIB, 6 * MIB, [9 * MIB, 9 * MIB + 4096], true),
            (16 * MIB, 4 * MIB, [u64::MAX, 0], false),
        ];
        assert_eq!(
            asked_span(windows.into_iter()),
            WindowSpan {
                sized: [1, 4 * MIB, 64 * 1024],
                unsized_asked: [1, 6 * MIB, 5 * MIB, 4096],
                never: [1, 4 * MIB],
            }
        );
    }
}

#[cfg(any(test, feature = "diagnostics"))]
pub(crate) fn windows() -> [u64; 3] {
    let asked: u64 = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        loose
            .values()
            .map(|s| {
                let low = s.asked[0].load(Ordering::Relaxed);
                let high = s.asked[1].load(Ordering::Relaxed);
                high.saturating_sub(low)
            })
            .sum()
    };
    [LET_GO[0].load(Ordering::Relaxed), LET_GO[1].load(Ordering::Relaxed), asked]
}

#[cfg(feature = "diagnostics")]
pub(crate) fn window_use() -> [u64; 8] {
    let mut out = [0u64; 8];
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    for s in loose.values() {
        let pages = s.copied.iter().filter(|at| at.load(Ordering::Relaxed) != 0).count() as u64;
        out[0] += (pages * PAGE as u64).min(s.len);
        if crate::host::references(&s.buffer) > 1 {
            out[1] += 1;
            out[2] += s.len;
        }
        if Arc::strong_count(s) > 1 {
            out[3] += 1;
            out[4] += s.len;
        }
        if s.unsized_asks.load(Ordering::Relaxed) > 0 {
            out[5] += 1;
            out[6] += s.len;
        }
    }
    out[7] = window();
    out
}

pub(crate) fn let_go_idle() {
    crate::gpu_owned::sweep_idle(300);
    const IDLE_FRAMES: u64 = 4;
    crate::clobber::tick();
    release_idle_mirrors();
    trim_exact_pool(crate::residency::pressured());
    let_go_taken_over();
    let gone: Vec<Arc<Shadow>> = {
        let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        if map.is_empty() {
            return;
        }
        let held = std::time::Instant::now();
        let mut idle_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
        if shared_pressure()
            && let Some(shared_ms) = shared_pressure_idle_ms(host().and_then(|h| h.video_memory()))
        {
            idle_ms = idle_ms.min(shared_ms);
        }
        let card_ms = card_windows_idle_ms();
        let idle: Vec<(u64, u64)> = map
            .iter()
            .filter(|(_, s)| {
                let ms = if card_ms > 0 && s.card.is_some() { idle_ms.min(card_ms) } else { idle_ms };
                Arc::strong_count(s) == 1
                    && crate::host::long_ago(s.used.load(Ordering::Relaxed), ms, IDLE_FRAMES)
                    && crate::host::references(&s.buffer) == 1
                    && s.card.as_ref().is_none_or(|c| c.staging.shared().is_none_or(|b| crate::host::references(b) == 1))
            })
            .map(|(key, _)| *key)
            .collect();
        let gone = idle.into_iter().filter_map(|key| map.remove(&key)).collect();
        drop(map);
        crate::host::sweeper::held(crate::host::sweeper::Held::Windows, held);
        gone
    };
    card_late_windows();
    if !gone.is_empty() {
        let (went, bytes) = (gone.len(), gone.iter().map(|s| s.len).sum::<u64>());
        crate::host::trail(|| {
            format!("sweep: {went} host copies of windows of title memory let go ({} KiB), held by no list and no slot", bytes >> 10)
        });
    }
    for shadow in gone {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
        crate::host::retire(shadow);
    }
}

static SNAP_SIZED: AtomicU64 = AtomicU64::new(0);
static SNAP_TAKEN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn snapshot_use() -> [u64; 4] {
    let (kept, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        (pool.idle.len() as u64, pool.idle.iter().map(|v| v.bytes.capacity() as u64).sum::<u64>())
    };
    [SNAP_SIZED.swap(0, Ordering::Relaxed), SNAP_TAKEN.swap(0, Ordering::Relaxed), kept, kept_bytes]
}

pub(crate) fn live_copies() -> [u64; 2] {
    [LIVE[0].load(Ordering::Relaxed), LIVE[1].load(Ordering::Relaxed)]
}

#[cfg(any(test, feature = "diagnostics"))]
pub(crate) fn memory() -> [u64; 6] {
    #[cfg(feature = "diagnostics")]
    if census_due() {
        same_bytes();
    }
    let (windows, window_bytes) = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        let mut seen = std::collections::HashSet::new();
        let bytes: u64 = loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| s.len)
            .sum();
        (seen.len() as u64, bytes)
    };
    let (kept, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        (
            pool.idle.len() as u64,
            pool.idle.iter().map(|v| v.bytes.capacity() as u64).sum::<u64>(),
        )
    };
    [
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed),
        windows,
        window_bytes,
        kept,
        kept_bytes,
    ]
}

#[cfg(feature = "diagnostics")]
fn census_due() -> bool {
    static AFTER: std::sync::OnceLock<Option<(std::time::Instant, u64)>> = std::sync::OnceLock::new();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some((first, after)) = *AFTER.get_or_init(|| {
        let after = std::env::var("LEILA_DUP_CENSUS").ok()?.parse().ok()?;
        Some((std::time::Instant::now(), after))
    }) else {
        return false;
    };
    first.elapsed().as_secs() >= after && !DONE.swap(true, Ordering::Relaxed)
}

#[cfg(feature = "diagnostics")]
fn same_bytes() {
    let started = std::time::Instant::now();
    let mut copies: Vec<Arc<Shadow>> = Vec::new();
    {
        let mut seen = std::collections::HashSet::new();
        let mut take = |s: &Arc<Shadow>| {
            if seen.insert(Arc::as_ptr(s) as usize) {
                copies.push(s.clone());
            }
        };
        BUFFERS.read().unwrap_or_else(|e| e.into_inner()).map.values().filter_map(|e| e.shadow.as_ref()).for_each(&mut take);
        LOOSE.read().unwrap_or_else(|e| e.into_inner()).values().for_each(&mut take);
        EXACT.map.read().unwrap_or_else(|e| e.into_inner()).values().for_each(|(s, _)| take(s));
    }
    copies.retain(|s| s.place.is_none());
    let mapped = copies.iter().filter(|s| s.mapped).count();
    copies.retain(|s| !s.mapped && !s.data.is_null() && !s.mirrorless());

    let mut b = [0u64; 10];
    let (mut zero_in, mut alike_in) = ([0u64; 3], [0u64; 3]);
    let mut alike_copies = 0u64;
    let mut small = 0u64;
    let mut wholes = std::collections::HashSet::new();
    let mut pieces = std::collections::HashSet::new();
    let mut zeros: std::collections::HashMap<usize, blake3::Hash> = std::collections::HashMap::new();
    let mut spans = Vec::with_capacity(copies.len());
    for s in &copies {
        let len = s.len as usize;
        let kind = if s.card.is_some() { 2 } else if s.window { 0 } else { 1 };
        let bytes = unsafe { std::slice::from_raw_parts(s.data.cast_const(), len) };
        let mut whole = blake3::Hasher::new();
        for piece in bytes.chunks(PIECE) {
            let hash = blake3::hash(piece);
            whole.update(hash.as_bytes());
            let zero = *zeros.entry(piece.len()).or_insert_with(|| blake3::hash(&vec![0u8; piece.len()]));
            let n = piece.len() as u64;
            if hash == zero {
                b[4] += n;
                zero_in[kind] += n;
            } else if !pieces.insert((piece.len(), hash)) {
                b[1 + kind] += n;
            }
        }
        if !wholes.insert((len, whole.finalize())) {
            alike_copies += 1;
            b[5] += s.len;
            alike_in[kind] += s.len;
        }
        b[0] += s.len;
        b[6] += s.width();
        if s.len < PIECE as u64 {
            small += 1;
            b[7] += s.len;
            b[8] += s.width();
            b[9] += s.len.next_multiple_of(KERNEL_PAGE as u64);
        }
        spans.push((s.start, s.start + s.len));
    }
    spans.sort_unstable();
    let mut under = 0u64;
    let mut reach = 0u64;
    for (start, end) in spans {
        under += end.saturating_sub(start.max(reach));
        reach = reach.max(end);
    }
    let mb = |v: u64| v >> 20;
    tracing::info!(
        "memory, the same bytes in host copies of title memory (LEILA_DUP_CENSUS, once, {} ms): {} copies {} MB read, \
         {mapped} windows in card memory the CPU maps not read; {alike_copies} copies the same as another whole, {} MB \
         ({} MB windows, {} MB buffers, {} MB card copies); of 64 KiB pieces, the same as another: {} MB in windows, \
         {} MB in buffers, {} MB in copies in the card's memory, and {} MB all zeros ({} MB windows, {} MB buffers, \
         {} MB card copies); title memory under more than one copy: {} MB; host buffers {} MB for {} MB of title memory, \
         of them {small} under 64 KiB {} MB for {} KB (on 4 KiB lines {} KB)",
        started.elapsed().as_millis(),
        copies.len(),
        mb(b[0]),
        mb(b[5]),
        mb(alike_in[0]),
        mb(alike_in[1]),
        mb(alike_in[2]),
        mb(b[1]),
        mb(b[2]),
        mb(b[3]),
        mb(b[4]),
        mb(zero_in[0]),
        mb(zero_in[1]),
        mb(zero_in[2]),
        mb(b[0] - under),
        mb(b[6]),
        mb(b[0]),
        mb(b[8]),
        b[7] >> 10,
        b[9] >> 10,
    );
}

unsafe impl Send for Shadow {}
unsafe impl Sync for Shadow {}

fn refresh_already_copied(written: &[(usize, u64)], mut stamps: impl Iterator<Item = u64>, ranged: u64) -> bool {
    written.is_empty() && (ranged != 0 || stamps.all(|s| s != 0))
}

#[cfg(test)]
#[test]
fn empty_journal_refresh_requires_every_page_to_have_a_copy() {
    for mask in 0..256 {
        let stamps: Vec<u64> = (0..8).map(|p| if mask & (1 << p) == 0 { 0 } else { 7 }).collect();
        assert_eq!(refresh_already_copied(&[], stamps.iter().copied(), 0), mask == 255);
        assert!(refresh_already_copied(&[], stamps.iter().copied(), 5));
        assert!(!refresh_already_copied(&[(3, 8)], stamps.iter().copied(), 0));
        assert!(!refresh_already_copied(&[(3, 8)], stamps.iter().copied(), 5));
    }
}

impl Shadow {
    pub(crate) fn gpu(&self, address: u64) -> u64 {
        self.gpu + (address - self.start)
    }

    #[inline]
    pub(crate) fn buffer_gpu(&self) -> u64 {
        debug_assert!(self.place.is_none(), "buffer_gpu on an in-place copy");
        self.gpu
    }

    pub(crate) fn span(&self) -> (u64, u64) {
        (self.start, self.len)
    }

    pub(crate) fn offset_in(&self, address: u64) -> Option<u64> {
        address.checked_sub(self.start).filter(|&at| at < self.len)
    }

    pub(crate) fn left(&self, address: u64) -> u64 {
        (self.start + self.len).saturating_sub(address)
    }

    pub(crate) fn unwatched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == NOT_WATCHED
    }

    pub(crate) fn asked_ahead(&self) -> bool {
        let watched = self.watched.load(Ordering::Relaxed);
        watched != NOT_WATCHED && (watched != GUARDED || !crate::watch::light())
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn in_place(&self) -> bool {
        self.place.is_some()
    }

    pub(crate) fn read_over_bus(&self) -> bool {
        self.place.is_none()
            && !self.mapped
            && !self.written.load(Ordering::Relaxed)
            && self.card.as_ref().is_none_or(|c| c.paged.is_none())
            && matches!(
                crate::residency::class_of(&self.buffer),
                crate::residency::HeapClass::CpuVisible | crate::residency::HeapClass::Staging
            )
    }

    pub(crate) fn card_written(&self) -> bool {
        self.written.load(Ordering::Relaxed)
    }

    pub(crate) fn offset(&self, address: u64) -> u64 {
        address - self.start + self.place.as_ref().map_or(0, |place| place.bias)
    }

    fn placed(placed: crate::inplace::Placed, start: u64, len: u64, window: bool) -> Shadow {
        let backing = placed.backing;
        crate::host::name(&placed.buffer, || match backing {
            crate::inplace::PlacementBacking::TitleMemory => format!("title memory {start:#x}+{len:#x} in place"),
            crate::inplace::PlacementBacking::HeapTwin => format!("graphics heap twin {start:#x}+{len:#x}"),
        });
        let mut shadow = Shadow::new(placed.buffer, start as *mut u8, placed.gpu, start, len);
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(len, Ordering::Relaxed);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.window = window;
        shadow.place = Some(ShadowPlacement { _heap: placed.heap, bias: placed.bias, backing });
        shadow.place_keep = placed.keep;
        crate::residency::placement_add(backing, window, len);
        shadow
    }

    pub(crate) fn refresh(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.refresh_as(list, address, len, Some(crate::winreads::Kind::Exact));
    }

    pub(crate) fn refresh_wide(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.refresh_as(list, address, len, Some(crate::winreads::Kind::Wide));
    }

    pub(crate) fn refresh_counted(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.refresh_as(list, address, len, None);
    }

    fn refresh_as(self: &Arc<Self>, list: &HostList, address: u64, len: u64, read: Option<crate::winreads::Kind>) {
        if self.place.is_some() && crate::heap_twin::contains(self.start, self.len) {
            return;
        }
        let len = len.min(self.start + self.len - address);
        if let Some(kind) = read
            && self.window
            && crate::winreads::on()
        {
            crate::winreads::read(self, address, len, kind);
        }
        if crate::pagemap::on() {
            crate::pagemap::gpu_read(address, len, crate::frame::current());
        }
        #[cfg(feature = "diagnostics")]
        crate::facewatch::asked(self.face_side(), address, len);
        list.defer_refresh(self, address as usize, len as usize);
        self.forward(address, len, |before, address, len| before.refresh_as(list, address, len, None));
    }

    pub(crate) fn window_reads(&self) -> Option<&crate::winreads::Reads> {
        if !self.window {
            return None;
        }
        Some(self.reads.get_or_init(|| Box::new(crate::winreads::Reads::new(self.len))))
    }

    pub(crate) fn window_reads_now(&self) -> Option<&crate::winreads::Reads> {
        self.reads.get().map(|r| &**r)
    }

    pub(crate) fn read_place(&self) -> crate::winreads::Place {
        if let Some(paged) = self.card.as_ref().and_then(|c| c.paged.as_ref()) {
            return crate::winreads::Place::Paged(paged.places());
        }
        match self.side() {
            WindowSide::Card => crate::winreads::Place::Card,
            _ => crate::winreads::Place::Bus,
        }
    }

    pub(crate) fn hot_touch(&self) {
        if let Some(card) = &self.card
            && !card.touched.swap(true, Ordering::AcqRel)
            && let Some(me) = card.me.get()
        {
            TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(me.clone());
        }
    }

    fn forward(&self, address: u64, len: u64, f: impl Fn(&Arc<Shadow>, u64, u64)) {
        if !grow() {
            return;
        }
        let before: Vec<Arc<Shadow>> = {
            let mut before = self.before_me.lock().unwrap_or_else(|e| e.into_inner());
            if before.is_empty() {
                return;
            }
            before.retain(|w| w.strong_count() > 0);
            before
                .iter()
                .filter_map(std::sync::Weak::upgrade)
                .filter(|s| crate::host::references(&s.buffer) > 1)
                .collect()
        };
        for shadow in before {
            if let Some((from, bytes)) = overlap(address, len, shadow.start, shadow.len) {
                f(&shadow, from, bytes);
            }
        }
    }

    pub(crate) fn is_taken_over(&self) -> bool {
        self.taken_over.load(Ordering::Relaxed)
    }

    #[cfg(feature = "diagnostics")]
    fn face_side(&self) -> crate::facewatch::Side {
        crate::facewatch::Side {
            id: self.id,
            in_place: self.place.is_some(),
            window: self.window,
            card: self.card.is_some(),
            start: self.start,
            len: self.len,
        }
    }

    pub(crate) fn width(&self) -> u64 {
        *self.width.get_or_init(|| unsafe { self.buffer.GetDesc() }.Width)
    }

    fn new(buffer: ID3D12Resource, data: *mut u8, gpu: u64, start: u64, len: u64) -> Shadow {
        let pages = (start + len).div_ceil(PAGE as u64) - start / PAGE as u64;
        LIVE[0].fetch_add(1, Ordering::Relaxed);
        LIVE[1].fetch_add(len, Ordering::Relaxed);
        Shadow {
            landings: Mutex::default(),
            landing: Default::default(),
            width: Default::default(),
            buffer,
            data,
            gpu,
            start,
            len,
            copy_lock: Mutex::new(()),
            copied: (0..pages as usize).map(|_| AtomicU64::new(0)).collect(),
            ranged_seq: AtomicU64::new(0),
            ranged: [const { (AtomicUsize::new(0), AtomicUsize::new(0), AtomicU64::new(0)) }; 2],
            memo: (0..if range_memo() && len > 4096 { MEMO_SLOTS } else { 0 })
                .map(|_| (AtomicUsize::new(0), AtomicUsize::new(0), AtomicU64::new(0)))
                .collect(),
            watched: AtomicU8::new(0),
            pending: Mutex::default(),
            has_pending: std::sync::atomic::AtomicBool::new(false),
            flights: Mutex::default(),
            before: Mutex::default(),
            merging: Box::new(std::array::from_fn(|_| RwLock::default())),
            kept: Mutex::default(),
            used: AtomicU64::new(crate::host::moment()),
            frames: Default::default(),
            asked: [AtomicU64::new(u64::MAX), AtomicU64::new(0)],
            unsized_asks: AtomicU64::new(0),
            asks: AtomicU64::new(0),
            written: Default::default(),
            left: Default::default(),
            cover: Mutex::default(),
            left_ranges: Mutex::default(),
            id: {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                if crate::clobber::on() {
                    crate::clobber::made(start, len, id);
                }
                id
            },
            card: None,
            window: false,
            changes_only: Default::default(),
            wc: AtomicU8::new(0),
            mapped: false,
            place: None,
            place_keep: None,
            fallback: (0, crate::residency::Fallback::ViewCopy),
            before_me: Mutex::default(),
            taken_over: Default::default(),
            reads: Default::default(),
        }
    }

    fn inside(&self, address: usize, len: usize) -> (usize, usize) {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let from = address.clamp(start, end);
        (from - start, (address + len).clamp(from, end) - start)
    }

    fn merge_read_pages(&self, first_page: usize, last_page: usize) -> Vec<std::sync::RwLockReadGuard<'_, ()>> {
        let mut mask = merge_mask(first_page, last_page);
        let mut guards = Vec::with_capacity(mask.count_ones() as usize);
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            guards.push(self.merging[idx].read().unwrap_or_else(|e| e.into_inner()));
            mask &= mask - 1;
        }
        guards
    }

    fn merge_write_pages(&self, first_page: usize, last_page: usize) -> Vec<std::sync::RwLockWriteGuard<'_, ()>> {
        let mut mask = merge_mask(first_page, last_page);
        let mut guards = Vec::with_capacity(mask.count_ones() as usize);
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            guards.push(self.merging[idx].write().unwrap_or_else(|e| e.into_inner()));
            mask &= mask - 1;
        }
        guards
    }

    pub(crate) fn gpu_owned_ready(&self) -> bool {
        self.card.is_some() && self.place.is_none() && !self.mapped
    }

    pub(crate) fn block_ready_for_gpu_owned(&self, block: usize, from: usize, to: usize) -> bool {
        if !self.gpu_owned_ready() || from >= to {
            return false;
        }
        let start = self.start as usize;
        let end = start + self.len as usize;
        let block_end = block.saturating_add(crate::gpu_owned::BLOCK);
        if block < start || block_end > end {
            return false;
        }
        let Some(card) = self.card.as_ref() else {
            return false;
        };
        if !card.dirty.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            return false;
        }
        if self.has_pending.load(Ordering::Acquire)
            && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < block_end && e > block)
        {
            return false;
        }
        crate::inplace::pages_of(block).len() <= crate::gpu_owned::MOST_VIEWS
    }

    pub(crate) fn sync_from_gpu_owned(&self, address: usize, bytes: &[u8]) {
        if self.card.is_none() || self.place.is_some() {
            return;
        }
        self.end_direct();
        let Some(off) = self.offset_in(address as u64) else {
            return;
        };
        let off = off as usize;
        let n = bytes.len().min((self.len as usize).saturating_sub(off));
        if n == 0 {
            return;
        }
        let _forget = self.onepass_forget_after(off, off + n);
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(off), n) };
        self.stamp_gpu_owned_locked(address, n);
    }

    fn stamp_gpu_owned_locked(&self, address: usize, n: usize) {
        let base = self.start as usize / PAGE;
        let now = crate::watch::latest_asking();
        let first = address / PAGE;
        let last = (address + n) / PAGE;
        for page in first..last {
            if let Some(slot) = page.checked_sub(base).and_then(|at| self.copied.get(at)) {
                slot.store(now, Ordering::Release);
            }
        }
        self.changed(address, address + n);
    }

    pub(crate) fn merge_from_gpu_owned(&self, address: usize, bytes: &[u8]) -> bool {
        if self.card.is_none() || self.place.is_some() || !crate::safecopy::on() {
            return false;
        }
        self.end_direct();
        let Some(off) = self.offset_in(address as u64) else {
            return false;
        };
        let off = off as usize;
        let n = bytes.len().min((self.len as usize).saturating_sub(off));
        if n == 0 {
            return false;
        }
        const SMALL: usize = 4096;
        let _forget = self.onepass_forget_after(off, off + n);
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut at = 0;
        while at < n {
            let step = (SMALL - (address + at) % SMALL).min(n - at);
            unsafe { crate::safecopy::merge((address + at) as *mut u8, bytes.as_ptr().add(at), self.data.add(off + at), step, true) };
            at += step;
        }
        true
    }

    pub(crate) fn stamp_from_gpu_owned(&self, address: usize, len: usize) {
        if self.card.is_none() || self.place.is_some() {
            return;
        }
        let Some(off) = self.offset_in(address as u64) else {
            return;
        };
        let n = len.min((self.len as usize).saturating_sub(off as usize));
        if n == 0 {
            return;
        }
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.stamp_gpu_owned_locked(address, n);
    }

    pub(crate) fn gpu_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.forward(address, len, |before, address, len| before.gpu_writes(list, address, len));
        self.pages_declared(address, len);
        #[cfg(feature = "diagnostics")]
        crate::facewatch::wrote(self.face_side(), address, len);
        if self.place.is_some() {
            list.note_batch_write(address, len);
            self.mark_written();
            let len = len.min(self.left(address));
            list.defer_gpu_write(self, address as usize, len as usize);
            return;
        }
        if unified_back().is_some() {
            self.mark_written();
            let wc_left = if wc_pieces_any() {
                wc_no_back_cutoff().is_some_and(|min| self.len >= min) || self.mapped && !self.window
            } else {
                (self.card.is_some() && wc_no_back_cutoff().is_some_and(|min| self.len >= min)
                    || self.mapped && !self.window)
                    && (wc_pieces() || self.write_combined())
            };
            if wc_left {
                self.leaves(address, len.min(self.left(address)));
            }
            for (a, b) in unified_pieces(address, len.min(self.left(address)), false, wc_left, Some(self)) {
                list.defer_gpu_write(self, a as usize, (b - a) as usize);
            }
            return;
        }
        if (self.card.is_some() && wc_no_back_cutoff().is_some_and(|min| self.len >= min)
            || wc_no_back_pc() && self.card.is_none() && !self.mapped && wc_no_back_cutoff().is_some_and(|min| self.len >= min)
            || self.mapped && !self.window && (!wc_bar_is_smart() || wc_no_back_cutoff().is_some_and(|min| self.len >= min)))
            && self.write_combined()
        {
            let clamped = len.min(self.left(address));
            list.note_batch_write(address, clamped);
            self.mark_written();
            self.leaves(address, clamped);
            WC_LEFT.fetch_add(clamped, Ordering::Relaxed);
            if unified_stats() {
                unified_pieces(address, clamped, true, false, None);
            }
            return;
        }
        self.mark_written();
        let len = len.min(self.left(address));
        if crate::gpu_owned::on() && self.gpu_owned_ready() {
            self.note_shader_write();
            list.defer_gpu_owned(self, address as usize, len as usize);
            return;
        }
        if unified_stats() {
            unified_pieces(address, len, false, false, None);
        }
        list.defer_gpu_write(self, address as usize, len as usize);
    }

    pub(crate) fn shader_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64, pipeline: usize) {
        let _ = pipeline;
        self.pages_declared(address, len);
        if self.place.is_some() {
            list.note_batch_write(address, len);
            return;
        }
        if unified_back().is_some() {
            let len = len.min(self.left(address));
            if len == 0 {
                return;
            }
            self.mark_written();
            let wc_left = if wc_pieces_any() {
                wc_no_back() && self.len >= wc_no_back_min() || self.mapped && !self.window
            } else {
                (self.card.is_some() && wc_no_back() && self.len >= wc_no_back_min() || self.mapped && !self.window)
                    && (wc_pieces() || self.write_combined())
            };
            if wc_left {
                self.leaves(address, len);
            }
            for (a, b) in unified_pieces(address, len, false, wc_left, Some(self)) {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(a, b - a, pipeline);
                list.defer_gpu_write(self, a as usize, (b - a) as usize);
            }
            return;
        }
        if (self.card.is_some() && wc_no_back() && self.len >= wc_no_back_min()
            || wc_no_back_pc() && self.card.is_none() && !self.mapped && wc_no_back() && self.len >= wc_no_back_min()
            || self.mapped && !self.window && (!wc_bar_is_smart() || wc_no_back_cutoff().is_some_and(|min| self.len >= min)))
            && self.write_combined()
        {
            let clamped = len.min(self.left(address));
            list.note_batch_write(address, clamped);
            self.mark_written();
            self.leaves(address, clamped);
            WC_LEFT.fetch_add(clamped, Ordering::Relaxed);
            if unified_stats() {
                unified_pieces(address, clamped, true, false, None);
            }
            return;
        }
        let len = len.min(self.left(address));
        if len == 0 {
            return;
        }
        if crate::gpu_owned::on() && !gpu_ro_skip() && self.gpu_owned_ready() {
            self.note_shader_write();
            list.defer_gpu_owned(self, address as usize, len as usize);
            return;
        }
        if unified_stats() {
            unified_pieces(address, len, false, false, None);
        }
        if gpu_ro_skip()
            && let Some(ranges) = writable_subranges(address, len)
        {
            let kept: u64 = ranges.iter().map(|&(a, b)| b - a).sum();
            let clipped = len - kept;
            GPU_RO_LEFT.fetch_add(clipped, Ordering::Relaxed);
            {
                static LOGGED: Mutex<Option<std::collections::HashSet<(u64, u64)>>> = Mutex::new(None);
                let mut seen = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
                let set = seen.get_or_insert_with(Default::default);
                if set.len() < 64 && set.insert((address, len)) {
                    let kept_desc: Vec<String> = ranges.iter().map(|&(a, b)| format!("{a:#x}..{b:#x}")).collect();
                    tracing::info!(
                        declared = format_args!("{address:#x}..{:#x}", address + len),
                        clipped_mb = format_args!("{:.1}", clipped as f64 / 1e6),
                        kept = kept_desc.join(", "),
                        "shader UAV write clipped GPU-read-only prefix/sub-range (LEILA_GPU_RO_SKIP=0 disables)"
                    );
                }
            }
            if !ranges.is_empty() {
                self.mark_written();
                for (a, b) in ranges {
                    #[cfg(feature = "diagnostics")]
                    crate::host::wide_write(a, b - a, pipeline);
                    list.defer_gpu_write(self, a as usize, (b - a) as usize);
                }
            }
            return;
        }
        self.mark_written();
        #[cfg(feature = "diagnostics")]
        crate::host::wide_write(address, len, pipeline);
        list.defer_gpu_write(self, address as usize, len as usize);
    }

    fn write_combined(&self) -> bool {
        match self.wc.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => {
                let wc = is_write_combined(self.start, self.len);
                self.wc.store(if wc { 2 } else { 1 }, Ordering::Relaxed);
                if wc {
                    tracing::info!(
                        start = format_args!("{:#x}", self.start),
                        len = format_args!("{:#x}", self.len),
                        "write-combined title memory: what shaders write in its copy is not copied back (LEILA_WC_NO_BACK)"
                    );
                }
                wc
            }
        }
    }

    pub(crate) fn writing(&self, address: usize, len: usize) {
        if self.place.is_some() {
            return;
        }
        self.note_shader_write();
        let range = (address, address + len);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if relay() {
            self.flights.lock().unwrap_or_else(|e| e.into_inner()).declare(range, PREPARED.load(Ordering::Relaxed));
        }
        if pending.contains(&range) {
            return;
        }
        if self.card.is_some() {
            pending.push(range);
            self.has_pending.store(true, Ordering::Release);
            return;
        }
        let mut parts = vec![self.inside(address, len)];
        for &(a, e) in pending.iter() {
            let (a, e) = self.inside(a, e - a);
            let mut rest = Vec::with_capacity(parts.len() + 1);
            for (from, to) in parts {
                if e <= from || a >= to {
                    rest.push((from, to));
                    continue;
                }
                if from < a {
                    rest.push((from, a));
                }
                if e < to {
                    rest.push((e, to));
                }
            }
            parts = rest;
        }
        pending.push(range);
        self.has_pending.store(true, Ordering::Release);
        let taken: usize = parts.iter().map(|&(from, to)| to.saturating_sub(from)).sum();
        BACK_CLASS[usize::from(!self.window)].fetch_add(taken as u64, Ordering::Relaxed);
        SNAP_TAKEN.fetch_add(taken as u64, Ordering::Relaxed);
        let total = self.len as usize;
        let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = before.get_or_insert_with(|| {
            SNAP_SIZED.fetch_add(total as u64, Ordering::Relaxed);
            pooled(total)
        });
        if keeps() {
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if kept.0.is_empty() {
                kept.0 = vec![false; self.pieces(0, total.max(1)).end];
            }
            for (from, to) in parts {
                if from >= to {
                    continue;
                }
                for piece in self.pieces(from, to) {
                    if kept.0[piece] {
                        continue;
                    }
                    let (lo, hi) = self.piece(piece);
                    let whole = from <= lo && hi <= to;
                    let (lo, hi) = (lo.max(from), hi.min(to));
                    unsafe {
                        std::ptr::copy_nonoverlapping(self.data.add(lo), snapshot.as_mut_ptr().add(lo), hi - lo);
                    }
                    kept.0[piece] = whole;
                }
            }
            return;
        }
        if wide_back() {
            let mut snaps = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
            let (data, snapshot) = (self.data as usize, snapshot.as_mut_ptr() as usize);
            snaps.extend(parts.into_iter().filter(|&(from, to)| from < to).map(|(from, to)| (data + from, snapshot + from, to - from)));
            return;
        }
        for (from, to) in parts {
            if from < to {
                unsafe {
                    copy_wide(self.data.add(from), snapshot.as_mut_ptr().add(from), to - from);
                }
            }
        }
    }

    pub(crate) fn copy_back(&self, address: usize, len: usize) -> usize {
        self.copy_back_with(address, len, None)
    }

    fn check_gpu_ro_merge(&self, title_at: usize, len: usize, path: &'static str) {
        if !gpu_ro_check() || len == 0 {
            return;
        }
        let at = title_at as u64;
        let len = len as u64;
        if overlaps_gpu_readonly(at, len) {
            static WARNED: AtomicU64 = AtomicU64::new(0);
            let n = WARNED.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::warn!(
                    hit = n,
                    path,
                    range = format_args!("{at:#x}..{:#x}", at + len),
                    shadow = format_args!("{:#x}+{:#x}", self.start, self.len),
                    card = self.card.is_some(),
                    "LEILA_GPU_RO_CHECK: GPU write merged into a GPU-read-only region"
                );
            }
        }
    }

    pub(crate) fn copy_back_with(&self, address: usize, len: usize, found: Option<Vec<(usize, usize)>>) -> usize {
        if self.place.is_some() {
            return 0;
        }
        let snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let mut written = 0;
        let (from, to) = self.inside(address, len);
        let _forget = self.onepass_forget_after(from, to);
        let start = self.start as usize;
        self.compared(from, to);
        if let Some(before) = &*snapshot
            && from < to
        {
            let before = unsafe { std::slice::from_raw_parts(before.as_ptr().add(from), to - from) };
            #[cfg(feature = "diagnostics")]
            let scanning = std::time::Instant::now();
            let differing = match found {
                Some(found) => found,
                None => self.differing(from, to, before),
            };
            #[cfg(feature = "diagnostics")]
            let syncing = {
                use crate::copystat::{C, add};
                add(C::BackScanUs, scanning.elapsed().as_micros() as u64);
                add(C::BackDiffer, differing.len() as u64);
                std::time::Instant::now()
            };
            for &(at, n) in &differing {
                self.changed(at, at + n);
            }
            let (mut title, mut mask, mut runs) = (Vec::new(), Vec::new(), Vec::new());
            for (at, n) in differing {
                let host = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), n) };
                let old = &before[at - from..at - from + n];
                let read = |first: usize, title: &mut [u8]| crate::host::read_into((start + at + first) as *const u8, title);
                let Some((first, n)) = back_piece(host, old, &mut title, &mut mask, &mut runs, read) else {
                    continue;
                };
                let was: Vec<u8> = title.iter().zip(&mask).map(|(now, changed)| now ^ changed).collect();
                if !runs.is_empty() {
                    let put = put_changed(start + at + first, &was[..n], &title[..n]);
                    if put > 0 {
                        self.check_gpu_ro_merge(start + at + first, n, "copy_back");
                    }
                    written += put;
                }
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::BackSyncUs, syncing.elapsed().as_micros() as u64);
        }
        written
    }

    fn compared(&self, from: usize, to: usize) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackCompared, (to - from) as u64);
        let (bytes, ranges) = if self.window { (2, 5) } else { (3, 6) };
        BACK_CLASS[bytes].fetch_add((to - from) as u64, Ordering::Relaxed);
        BACK_CLASS[ranges].fetch_add(1, Ordering::Relaxed);
        if !self.window && self.len >= 1 << 20 {
            BACK_CLASS[4].fetch_add((to - from) as u64, Ordering::Relaxed);
        }
    }

    pub(crate) fn relay_compared(&self, address: usize, len: usize) {
        let (from, to) = self.inside(address, len);
        self.compared(from, to);
    }

    pub(crate) fn relay_merge(&self, at: usize, n: usize, now: &mut Vec<u8>, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_some() || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let mut snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let Some(before) = snapshot.as_mut() else {
            return 0;
        };
        now.clear();
        now.reserve(n);
        unsafe {
            std::ptr::copy_nonoverlapping(self.data.add(at), now.as_mut_ptr(), n);
            now.set_len(n);
        }
        let held = unsafe { std::slice::from_raw_parts_mut(before.as_mut_ptr().add(at), n) };
        let Some(first) = first_difference(now, held) else {
            return 0;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackDiffer, 1);
        let last = last_difference(now, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (now, held) = (&now[first..=last], &mut held[first..=last]);
        title.clear();
        title.resize(n, 0);
        if !crate::host::read_into((start + at) as *const u8, title) {
            return 0;
        }
        let was = title.clone();
        if !merge_piece(now, held, title) {
            return 0;
        }
        let put = put_changed(start + at, &was, title);
        if put > 0 {
            self.check_gpu_ro_merge(start + at, n, "relay_merge");
        }
        put
    }

    fn differing(&self, from: usize, to: usize, before: &[u8]) -> Vec<(usize, usize)> {
        let (start, data) = (self.start as usize, self.data as usize);
        let scan = |a: usize, b: usize| -> Vec<(usize, usize)> {
            let mut found = Vec::new();
            let mut at = a;
            while at < b {
                let n = (PIECE - (start + at) % PIECE).min(b - at);
                let host = unsafe { std::slice::from_raw_parts((data + at) as *const u8, n) };
                if host != &before[at - from..at - from + n] {
                    found.push((at, n));
                }
                at += n;
            }
            found
        };
        const PER_THREAD: usize = 16 << 20;
        let threads = ((to - from) / PER_THREAD).clamp(1, 8);
        if threads == 1 {
            return scan(from, to);
        }
        let cut = |i: usize| {
            if i == threads {
                return to;
            }
            let at = from + (to - from) / threads * i;
            scan_boundary(start, from, at)
        };
        let scan = &scan;
        std::thread::scope(|s| {
            let parts: Vec<_> = (0..threads)
                .map(|i| {
                    let (a, b) = (cut(i), cut(i + 1));
                    s.spawn(move || scan(a, b))
                })
                .collect();
            parts
                .into_iter()
                .flat_map(|part| match part.join() {
                    Ok(found) => found,
                    Err(panic) => std::panic::resume_unwind(panic),
                })
                .collect()
        })
    }

    pub(crate) fn copy_back_done(&self, ranges: &[(usize, usize)]) {
        #[cfg(feature = "diagnostics")]
        crate::facewatch::landed(self.face_side(), ranges);
        if self.place.is_some() {
            return;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if relay() {
            let free = self.flights.lock().unwrap_or_else(|e| e.into_inner()).done(ranges);
            pending.retain(|r| free.binary_search(r).is_err());
        } else {
            pending.retain(|r| !ranges.contains(r));
        }
        self.has_pending.store(!pending.is_empty(), Ordering::Release);
        if !pending.is_empty() || self.card.is_some() {
            return;
        }
        if keeps() {
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if !kept.1 && self.len >= 1 << 20 {
                if KEPT_BYTES.fetch_add(self.len, Ordering::Relaxed) + self.len <= kept_most() {
                    kept.1 = true;
                } else {
                    KEPT_BYTES.fetch_sub(self.len, Ordering::Relaxed);
                }
            }
            if kept.1 {
                return;
            }
            kept.0.clear();
        }
        if let Some(bytes) = self.before.lock().unwrap_or_else(|e| e.into_inner()).take() {
            give_back(bytes);
        }
    }

    fn pieces(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        pieces_of(self.start as usize, from, to)
    }

    fn piece(&self, piece: usize) -> (usize, usize) {
        piece_at(self.start as usize, self.len as usize, piece)
    }

    fn changed(&self, from: usize, to: usize) {
        if !keeps() || from >= to {
            return;
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.0.is_empty() {
            return;
        }
        for piece in self.pieces(from, to) {
            kept.0[piece] = false;
        }
    }

    fn changed_runs(&self, runs: impl IntoIterator<Item = (usize, usize)>) {
        if !keeps() {
            return;
        }
        let mut runs = runs.into_iter().filter(|r| r.0 < r.1).peekable();
        if runs.peek().is_none() {
            return;
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.0.is_empty() {
            return;
        }
        for (from, to) in runs {
            for piece in self.pieces(from, to) {
                kept.0[piece] = false;
            }
        }
    }

    pub(crate) fn writes_pending(&self) -> bool {
        self.has_pending.load(Ordering::Acquire)
    }

    pub(crate) fn writes_pending_in(&self, from: usize, to: usize) -> bool {
        self.has_pending.load(Ordering::Acquire)
            && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < to && e > from)
    }

    pub(crate) fn stale_under_writes(&self, address: usize, len: usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return false;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return true;
        }
        let base = start / PAGE;
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        busy.into_iter().any(|(a, e)| match crate::watch::asked(a, e) {
            Some((_, written)) => !stale_pages_in_atomic(base, &self.copied, a, e, &written).is_empty(),
            None => true,
        })
    }

    pub(crate) fn merge_under_writes(&self, address: usize, len: usize, runs_left: &mut usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return false;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            note_stale(0);
            return true;
        }
        let busy = if crate::watch::light() { joined(busy) } else { busy };
        let base = start / PAGE;
        for (a, e) in busy {
            let Some((now, written)) = crate::watch::writes(a, e, true) else {
                note_stale(1);
                return true;
            };
            let stale: Vec<usize> = {
                let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
                stale_pages_in_atomic(base, &self.copied, a, e, &written)
            };
            if stale.is_empty() {
                continue;
            }
            let _forget = self.onepass_forget_after(a - start, e - start);
            let merging = self.merge_write_pages(a / PAGE, e.div_ceil(PAGE));
            let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
            let held = if self.card.is_some() {
                self.data as usize
            } else {
                before.as_mut().map_or(0, |snapshot| snapshot.as_mut_ptr() as usize)
            };
            if held == 0 {
                note_stale(3);
                return true;
            }
            enum PageMerge {
                Unread,
                Over,
                Merged(Vec<(usize, usize)>, u64),
            }
            struct UnderSlots(Vec<std::cell::UnsafeCell<PageMerge>>);
            unsafe impl Sync for UnderSlots {}
            impl UnderSlots {
                unsafe fn write(&self, index: usize, value: PageMerge) {
                    unsafe { *self.0[index].get() = value };
                }
            }
            let left = std::sync::atomic::AtomicI64::new(*runs_left as i64);
            let over = std::sync::atomic::AtomicBool::new(false);
            let done = UnderSlots((0..stale.len()).map(|_| std::cell::UnsafeCell::new(PageMerge::Unread)).collect());
            let page_of = |i: usize| -> (usize, usize) { ((stale[i] * PAGE).max(a), ((stale[i] + 1) * PAGE).min(e)) };
            let one = |i: usize| {
                let (lo, hi) = page_of(i);
                if lo < hi && !over.load(Ordering::Relaxed) {
                    let outcome = match unsafe { self.merge_page_under_writes(lo, hi - lo, held as *mut u8, &left) } {
                        Ok(Some((runs, bytes))) => PageMerge::Merged(runs, bytes),
                        Ok(None) => PageMerge::Unread,
                        Err(()) => {
                            over.store(true, Ordering::Relaxed);
                            PageMerge::Over
                        }
                    };
                    unsafe { done.write(i, outcome) };
                }
            };
            if stale.len() > 2 && under_wide() {
                crate::land::each_under(stale.len(), &one);
            } else {
                (0..stale.len()).for_each(one);
            }
            *runs_left = left.into_inner().max(0) as usize;
            let done: Vec<PageMerge> = done.0.into_iter().map(std::cell::UnsafeCell::into_inner).collect();
            let mut total_runs = 0usize;
            for entry in &done {
                if let PageMerge::Merged(runs, _) = entry {
                    total_runs += runs.len();
                }
            }
            if total_runs > 0
                && let Some(card) = &self.card
            {
                let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
                dirty.reserve(total_runs);
                for (i, entry) in done.iter().enumerate() {
                    let PageMerge::Merged(runs, _) = entry else {
                        continue;
                    };
                    if runs.is_empty() {
                        continue;
                    }
                    let lo = (stale[i] * PAGE).max(a);
                    let base_off = lo - start;
                    push_dirty_runs(&mut dirty, runs.iter().map(|&(r, m)| (base_off + r, base_off + r + m)));
                }
                if !card.touched.swap(true, Ordering::AcqRel)
                    && let Some(me) = card.me.get()
                {
                    TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(me.clone());
                }
            }
            drop(before);
            drop(merging);
            let mut pages_read = 0u64;
            let mut total_bytes = 0u64;
            {
                let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
                for (i, entry) in done.iter().enumerate() {
                    match entry {
                        PageMerge::Unread => continue,
                        PageMerge::Over => {
                            pages_read += 1;
                            continue;
                        }
                        PageMerge::Merged(_, bytes) => {
                            pages_read += 1;
                            total_bytes += *bytes;
                        }
                    }
                    let (lo, hi) = ((stale[i] * PAGE).max(a), ((stale[i] + 1) * PAGE).min(e));
                    if lo < hi
                        && (stale[i] * PAGE).max(start) >= a
                        && ((stale[i] + 1) * PAGE).min(end) <= e
                        && let Some(at) = self.copied.get(stale[i] - base)
                    {
                        at.store(now, Ordering::Release);
                    }
                }
            }
            if pages_read > 0 {
                MERGED[0].fetch_add(pages_read, Ordering::Relaxed);
            }
            if total_runs > 0 {
                MERGED[1].fetch_add(total_runs as u64, Ordering::Relaxed);
            }
            if total_bytes > 0 {
                MERGED[2].fetch_add(total_bytes, Ordering::Relaxed);
            }
            drop(done);
            if over.into_inner() {
                note_stale(2);
                return true;
            }
        }
        false
    }

    unsafe fn merge_page_under_writes(
        &self,
        lo: usize,
        n: usize,
        held: *mut u8,
        left: &std::sync::atomic::AtomicI64,
    ) -> Result<Option<(Vec<(usize, usize)>, u64)>, ()> {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        TITLE.with_borrow_mut(|title| {
            title.resize(PAGE, 0);
            let title = &mut title[..n];
            if !crate::host::read_into(lo as *const u8, title) {
                return Ok(None);
            }
            let at = lo - self.start as usize;
            let held = unsafe { std::slice::from_raw_parts_mut(held.add(at), n) };
            if self.card.is_some() {
                let words_under = crate::host::words_under();
                let runs = if words_under { word_runs(lo, title, held) } else { changed_runs(title, held) };
                let copies = if words_under {
                    runs.iter().filter(|&&(r, m)| !crate::host::goes_as_words(at + r, m)).count() as i64
                } else {
                    runs.len() as i64
                };
                if copies > 0 && left.fetch_sub(copies, Ordering::Relaxed) < copies {
                    return Err(());
                }
                let was = (!runs.is_empty() && crate::host::upcheck::on()).then(|| held.to_vec());
                let mut bytes = 0u64;
                for &(r, m) in &runs {
                    held[r..r + m].copy_from_slice(&title[r..r + m]);
                    bytes += m as u64;
                }
                if let Some(was) = was {
                    crate::host::upcheck::note(self.id, at, &was, held);
                }
                return Ok(Some((runs, bytes)));
            }
            let runs = changed_runs(title, held);
            let mut bytes = 0u64;
            for &(r, m) in &runs {
                unsafe { std::ptr::copy_nonoverlapping(title.as_ptr().add(r), self.data.add(at + r), m) };
                held[r..r + m].copy_from_slice(&title[r..r + m]);
                bytes += m as u64;
            }
            Ok(Some((runs, bytes)))
        })
    }

    pub(crate) fn update(&self, address: usize, len: usize) -> usize {
        let n = self.update_ranges(address, len);
        #[cfg(feature = "diagnostics")]
        crate::facewatch::looked(self.face_side(), address as u64, len as u64, self.data.cast_const());
        n
    }

    fn update_ranges(&self, address: usize, len: usize) -> usize {
        if self.place.is_some() {
            return 0;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return 0;
        }
        if crate::gpu_owned::has_any() {
            crate::gpu_owned::ensure_for_shadow(self.id, from, to);
            if let Some(gaps) = crate::gpu_owned::free_gaps(self.id, from, to) {
                return match gaps.as_slice() {
                    [] => 0,
                    &[(a, b)] => self.update_free(a, b),
                    _ => self.update_free_gaps(&gaps),
                };
            }
        }
        if self.has_pending.load(Ordering::Acquire) {
            let mut busy: Vec<(usize, usize)> = self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .copied()
                .filter(|&(a, e)| a < to && e > from)
                .collect();
            if !busy.is_empty() {
                busy.sort_unstable();
                let mut gaps: Vec<(usize, usize)> = Vec::with_capacity(busy.len() + 1);
                let mut at = from;
                for (a, e) in busy {
                    if a > at {
                        gaps.push((at, a));
                    }
                    at = at.max(e);
                }
                if at < to {
                    gaps.push((at, to));
                }
                return match gaps.as_slice() {
                    [] => 0,
                    &[(a, b)] => self.update_free(a, b),
                    _ => self.update_free_gaps(&gaps),
                };
            }
        }
        self.update_free(from, to)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn nothing_new(&self, address: usize, len: usize) -> bool {
        if self.place.is_some() {
            return true;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return true;
        }
        if crate::gpu_owned::has_any() {
            if crate::gpu_owned::all_owned_by(self.id, from, to) {
                return true;
            }
            if crate::gpu_owned::any_in_range(from, to) {
                return false;
            }
        }
        if !matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) {
            return false;
        }
        if self.has_pending.load(Ordering::Acquire)
            && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < to && e > from)
        {
            return false;
        }
        let (slots, memo) = self.ranged_lockfree_parts(from, to);
        let same = crate::watch::nothing_new_single(from, to, start / PAGE, &self.copied, slots.max(memo));
        #[cfg(feature = "diagnostics")]
        if same {
            self.memo_answered(from, to, slots, memo, |slots| {
                crate::watch::nothing_new_single(from, to, start / PAGE, &self.copied, slots)
            });
        }
        #[cfg(feature = "diagnostics")]
        if same {
            use crate::copystat::{C, add};
            add(C::Checked, (to - from) as u64);
            add(C::Unchanged, (to - from) as u64);
        }
        same
    }

    fn new_look(&self, from: usize, to: usize) -> Result<(usize, usize, Vec<u64>, u64), bool> {
        if self.place.is_some() {
            return Err(true);
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        if from >= to {
            return Err(true);
        }
        if !matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) {
            return Err(false);
        }
        if self.has_pending.load(Ordering::Acquire)
            && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < to && e > from)
        {
            return Err(false);
        }
        let (first, last, base) = (from / PAGE, to.div_ceil(PAGE), start / PAGE);
        let Some(taken) = first.checked_sub(base).and_then(|at| self.copied.get(at..last - base)) else {
            return Err(false);
        };
        Ok((from, to, taken.iter().map(|at| at.load(Ordering::Acquire)).collect(), self.ranged_lockfree(from, to)))
    }

    #[allow(dead_code)]
    pub(crate) fn nothing_new_with(&self, ahead: &[(usize, usize)], address: usize, len: usize) -> bool {
        if self.place.is_some() {
            return true;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return true;
        }
        if crate::gpu_owned::has_any() {
            if crate::gpu_owned::all_owned_by(self.id, from, to) {
                return true;
            }
            if crate::gpu_owned::any_in_range(from, to) {
                return false;
            }
        }
        if !matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) {
            return false;
        }
        if self.has_pending.load(Ordering::Acquire)
            && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < to && e > from)
        {
            return false;
        }
        let (slots, memo) = self.ranged_lockfree_parts(from, to);
        let same = crate::watch::nothing_new_with(ahead, from, to, start / PAGE, &self.copied, slots.max(memo));
        #[cfg(feature = "diagnostics")]
        if same {
            self.memo_answered(from, to, slots, memo, |slots| {
                crate::watch::nothing_new_with(ahead, from, to, start / PAGE, &self.copied, slots)
            });
        }
        #[cfg(feature = "diagnostics")]
        if same {
            use crate::copystat::{C, add};
            add(C::Checked, (to - from) as u64);
            add(C::Unchanged, (to - from) as u64);
        }
        same
    }

    fn ranged_lockfree(&self, from: usize, to: usize) -> u64 {
        let (slots, memo) = self.ranged_lockfree_parts(from, to);
        slots.max(memo)
    }

    fn ranged_lockfree_parts(&self, from: usize, to: usize) -> (u64, u64) {
        loop {
            let s1 = self.ranged_seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let found = self.ranged_parts(from, to);
            std::sync::atomic::fence(Ordering::Acquire);
            if self.ranged_seq.load(Ordering::Relaxed) == s1 {
                return found;
            }
        }
    }

    fn ranged_parts(&self, from: usize, to: usize) -> (u64, u64) {
        let held = |slot: &(AtomicUsize, AtomicUsize, AtomicU64)| {
            let a = slot.0.load(Ordering::Relaxed);
            let b = slot.1.load(Ordering::Relaxed);
            let t = slot.2.load(Ordering::Relaxed);
            if a <= from && to <= b { t } else { 0 }
        };
        let slots = self.ranged.iter().map(held).max().unwrap_or(0);
        let memo = self.memo.get(memo_slot(from, to, self.memo.len())).map_or(0, held);
        (slots, memo)
    }

    #[cfg(feature = "diagnostics")]
    fn memo_answered(&self, from: usize, to: usize, slots: u64, memo: u64, same_without: impl FnOnce(u64) -> bool) {
        if memo > slots && !same_without(slots) {
            MEMO_SAVED[0].fetch_add(1, Ordering::Relaxed);
            MEMO_SAVED[1].fetch_add((to - from) as u64, Ordering::Relaxed);
        }
    }
    fn update_free_gaps(&self, gaps: &[(usize, usize)]) -> usize {
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return gaps.iter().map(|&(a, b)| self.update_free(a, b)).sum();
        }
        let span_from = gaps[0].0;
        let span_to = gaps[gaps.len() - 1].1;
        let Some((now, written)) = crate::watch::writes(span_from, span_to, true) else {
            return gaps.iter().map(|&(a, b)| self.update_free(a, b)).sum();
        };
        let guarded = crate::watch::guarded(span_from, span_to) || self.watched.load(Ordering::Relaxed) == GUARDED;
        self.watched.store(if guarded { GUARDED } else { 1 }, Ordering::Relaxed);
        let mut total_copied = 0;
        for &(g_from, g_to) in gaps {
            let (first, last) = (g_from / PAGE, g_to.div_ceil(PAGE));
            let lo = written.partition_point(|&(p, _)| p < first);
            let hi = written.partition_point(|&(p, _)| p < last);
            let copied = self.copy_stale(g_from, g_to, now, &written[lo..hi]);
            total_copied += copied;
            self.refresh_check(g_from, g_to);
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                add(C::Checked, (g_to - g_from) as u64);
                add(C::Unchanged, (g_to - g_from).saturating_sub(copied) as u64);
            }
        }
        total_copied
    }

    fn update_free(&self, from: usize, to: usize) -> usize {
        let prev = self.watched.load(Ordering::Relaxed);
        if prev != NOT_WATCHED {
            if let Some((now, written)) = crate::watch::writes(from, to, true) {
                let next = if prev == GUARDED || crate::watch::guarded(from, to) { GUARDED } else { 1 };
                if next != prev {
                    self.watched.store(next, Ordering::Relaxed);
                }
                let copied = self.copy_stale(from, to, now, &written);
                self.refresh_check(from, to);
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from).saturating_sub(copied) as u64);
                }
                return copied;
            }
            self.watched.store(NOT_WATCHED, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            say_not_watched(from, to);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WholeBytes, (to - from) as u64);
        #[cfg(feature = "diagnostics")]
        crate::backing::refreshed(from, to - from);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        {
            let _lock = no_mirror().then(|| self.copy_lock.lock().unwrap_or_else(|e| e.into_inner()));
            self.copy(from, to);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::whole(from, to - from, started.elapsed().as_micros() as u64);
        to - from
    }

}

#[cfg(feature = "diagnostics")]
fn say_not_watched(from: usize, to: usize) {
    use crate::memcalls::sys::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { VirtualQuery(from as *const std::ffi::c_void, &mut info, size_of_val(&info)) } == 0 {
        return;
    }
    let base = info.AllocationBase as usize;
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() >= 16 || seen.contains(&base) {
            return;
        }
        seen.push(base);
    }
    tracing::info!(
        range = format_args!("{from:#x}+{:#x}", to - from),
        allocation = format_args!("{base:#x}"),
        region = format_args!("{:#x}+{:#x}", info.BaseAddress as usize, info.RegionSize),
        kind = format_args!("{:#x}", info.Type),
        state = format_args!("{:#x}", info.State),
        protect = format_args!("{:#x}", info.Protect),
        allocation_protect = format_args!("{:#x}", info.AllocationProtect),
        "memory a copy found not write-watched (copied whole at every refresh)"
    );
}

impl Shadow {
    fn refresh_check(&self, from: usize, to: usize) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("LEILA_REFRESH_CHECK").is_some_and(|v| v == "1")) || self.mirrorless() {
            return;
        }
        const SAMPLE: usize = 256;
        static DIFFERING: Mutex<Option<std::collections::HashMap<usize, u32>>> = Mutex::new(None);
        static SAID: AtomicU64 = AtomicU64::new(0);
        let start = self.start as usize;
        let mut title = [0u8; SAMPLE];
        let mut at = from;
        while at < to {
            let n = SAMPLE.min(to - at);
            if crate::host::read_into(at as *const u8, &mut title[..n]) {
                let copy = unsafe { std::slice::from_raw_parts(self.data.add(at - start).cast_const(), n) };
                let mut map = DIFFERING.lock().unwrap_or_else(|e| e.into_inner());
                let map = map.get_or_insert_with(Default::default);
                if copy == &title[..n] {
                    map.remove(&at);
                } else {
                    let times = map.entry(at).or_insert(0);
                    *times += 1;
                    if *times == 3 {
                        let said = SAID.fetch_add(1, Ordering::Relaxed) + 1;
                        if said <= 64 || said.is_power_of_two() {
                            tracing::warn!(
                                said,
                                copy = self.id,
                                copy_start = format_args!("{start:#x}"),
                                copy_bytes = self.len,
                                address = format_args!("{at:#x}"),
                                refreshed = format_args!("{from:#x}..{to:#x}"),
                                on_the_card = self.card.is_some(),
                                window = self.window,
                                "a host copy of title memory is stale after its refresh, three times in a row:                                  the memory changed with nothing to tell of it (LEILA_REFRESH_CHECK=1)"
                            );
                        }
                    }
                }
            }
            at = (at / PAGE + 1) * PAGE;
        }
    }

    fn copy_stale(&self, from: usize, to: usize, now: u64, written: &[(usize, u64)]) -> usize {
        let base = self.start as usize / PAGE;
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut writes = written.iter().peekable();
        let (ranged, ranged_slots) = if crate::watch::light() {
            let (slots, memo) = self.ranged_parts(from, to);
            (slots.max(memo), slots)
        } else {
            (0, 0)
        };
        let last = (to - 1) / PAGE;
        let stamps = self.copied[from / PAGE - base..=last - base].iter().map(|c| c.load(Ordering::Relaxed));
        if refresh_already_copied(written, stamps, ranged_slots) {
            self.note_ranged(from, to, now);
            return 0;
        }
        let mut memo_kept = 0usize;
        let (mut runs, mut run) = (Vec::new(), None::<(usize, bool)>);
        let mut again_at: Vec<(usize, u64)> = Vec::new();
        let mut stamp: Vec<usize> = Vec::new();
        let keep = self.card.is_some() && self.left.load(Ordering::Relaxed) && keep_left();
        let mut cover = keep.then(|| self.cover.lock().unwrap_or_else(|e| e.into_inner()));
        let mut quiet: Vec<(usize, usize)> = Vec::new();
        for page in from / PAGE..=last {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let cur = self.copied[page - base].load(Ordering::Relaxed);
            let taken = cur.max(ranged);
            if ranged > ranged_slots && !(taken == 0 || write > taken) {
                let without = cur.max(ranged_slots);
                if without == 0 || write > without {
                    memo_kept += ((page + 1) * PAGE).min(to) - (page * PAGE).max(from);
                }
            }
            let (a, b) = ((page * PAGE).max(from), ((page + 1) * PAGE).min(to));
            let held = cover.as_mut().is_some_and(|cover| {
                let c = cover.entry(page).or_default();
                c.written(write);
                let held = c.holds(a, b);
                c.took(a, b);
                held
            });
            if taken == 0 || write > taken {
                let (start, end) = (self.start as usize, (self.start + self.len) as usize);
                if (page * PAGE).max(start) >= from && ((page + 1) * PAGE).min(end) <= to {
                    stamp.push(page - base);
                }
                if held {
                    if let Some((first, known)) = run.take() {
                        runs.push(((first * PAGE).max(from), (page * PAGE).min(to), known));
                    }
                    match quiet.last_mut() {
                        Some((_, end)) if *end == a => *end = b,
                        _ => quiet.push((a, b)),
                    }
                    continue;
                }
                let again = taken != 0;
                if again {
                    again_at.push((page, taken));
                }
                if let Some((first, known)) = run
                    && known != again
                {
                    runs.push(((first * PAGE).max(from), (page * PAGE).min(to), known));
                    run = None;
                }
                run.get_or_insert((page, again));
            } else if let Some((first, known)) = run.take() {
                runs.push(((first * PAGE).max(from), (page * PAGE).min(to), known));
            }
        }
        if let Some((first, known)) = run {
            runs.push(((first * PAGE).max(from), ((last + 1) * PAGE).min(to), known));
        }
        let mut bytes = if runs.is_empty() {
            0
        } else {
            let runs = if again_at.is_empty() {
                runs
            } else {
                let parts = crate::watch::parts_written(&again_at);
                by_parts(runs, &again_at, &parts)
            };
            self.take_all(runs)
        };
        drop(cover);
        for (a, b) in quiet {
            bytes += self.take_quiet(a, b);
        }
        for i in stamp {
            self.copied[i].store(now, Ordering::Release);
        }
        self.note_ranged(from, to, now);
        if memo_kept != 0 {
            MEMO_SAVED[2].fetch_add(memo_kept as u64, Ordering::Relaxed);
        }
        bytes
    }

    fn note_ranged(&self, from: usize, to: usize, now: u64) {
        if crate::watch::light() {
            let prev1_len = self.ranged[1].1.load(Ordering::Relaxed).saturating_sub(self.ranged[1].0.load(Ordering::Relaxed));
            let update_longest = to - from >= prev1_len;
            let seq = self.ranged_seq.load(Ordering::Relaxed);
            self.ranged_seq.store(seq + 1, Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Release);
            self.ranged[0].0.store(from, Ordering::Relaxed);
            self.ranged[0].1.store(to, Ordering::Relaxed);
            self.ranged[0].2.store(now, Ordering::Relaxed);
            if update_longest {
                self.ranged[1].0.store(from, Ordering::Relaxed);
                self.ranged[1].1.store(to, Ordering::Relaxed);
                self.ranged[1].2.store(now, Ordering::Relaxed);
            }
            if let Some(slot) = self.memo.get(memo_slot(from, to, self.memo.len())) {
                slot.0.store(from, Ordering::Relaxed);
                slot.1.store(to, Ordering::Relaxed);
                slot.2.store(now, Ordering::Relaxed);
            }
            self.ranged_seq.store(seq + 2, Ordering::Release);
        }
    }

    fn take_all(&self, runs: Vec<(usize, usize, bool)>) -> usize {
        const LONG: usize = 1 << 20;
        const PART: usize = 256 << 10;
        let bytes = runs.iter().map(|r| r.1 - r.0).sum();
        if bytes < LONG || !crate::watch::light() {
            for (from, to, known) in runs {
                self.take(from, to, known);
            }
            return bytes;
        }
        let mut parts = Vec::with_capacity(bytes / PART + runs.len());
        for (from, to, known) in runs {
            let mut at = from;
            while at < to {
                let next = ((at / PAGE) * PAGE + PART).min(to);
                parts.push((at, next, known));
                at = next;
            }
        }
        wide_each_scoped(parts.len(), 1, &|lo, hi| {
            for &(from, to, known) in &parts[lo..hi] {
                self.take(from, to, known);
            }
        });
        bytes
    }

    fn note_landing(&self, from: usize, to: usize) {
        let first = self.start as usize / KERNEL_PAGE;
        let pages = (self.start as usize + from) / KERNEL_PAGE - first..(self.start as usize + to).div_ceil(KERNEL_PAGE) - first;
        let mut bits = self.landings.lock().unwrap_or_else(|e| e.into_inner());
        if bits.is_empty() {
            let all = (self.start + self.len).div_ceil(KERNEL_PAGE as u64) as usize - first;
            bits.resize(all.div_ceil(64), 0);
        }
        for page in pages {
            bits[page / 64] |= 1 << (page % 64);
        }
        self.landing.store(true, Ordering::Release);
    }

    fn take_landed(&self, from: usize, to: usize) -> usize {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let start = self.start as usize;
        let first = start / KERNEL_PAGE;
        let mut runs: Vec<(usize, usize, bool)> = Vec::new();
        {
            let mut bits = self.landings.lock().unwrap_or_else(|e| e.into_inner());
            let mut at = from;
            while at < to {
                let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(to);
                let page = at / KERNEL_PAGE - first;
                let noted = bits.get(page / 64).is_some_and(|word| word >> (page % 64) & 1 != 0);
                if noted && next - at == KERNEL_PAGE {
                    bits[page / 64] &= !(1 << (page % 64));
                }
                match runs.last_mut() {
                    Some(last) if last.2 == noted && next - last.0 <= PAGE => last.1 = next,
                    _ => runs.push((at, next, noted)),
                }
                at = next;
            }
        }
        let mut dirty_runs: Vec<(usize, usize)> = Vec::new();
        let (mut echo_same, mut echo_diff) = (0u64, 0u64);
        let mut onepass = self.onepass_emitter();
        TITLE.with_borrow_mut(|title| {
            for (from, to, noted) in runs {
                if !noted {
                    self.copy(from, to);
                    continue;
                }
                title.resize(to - from, 0);
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, to - from, false);
                let mut at = from;
                while at < to {
                    let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(to);
                    let title = &title[at - from..next - from];
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at - start), next - at) };
                    if title == held {
                        echo_same += (next - at) as u64;
                    } else {
                        echo_diff += (next - at) as u64;
                        held.copy_from_slice(title);
                        let (lo, hi) = (at - start, next - start);
                        if let Some(em) = onepass.as_mut() {
                            em.run(lo, hi - lo);
                        }
                        match dirty_runs.last_mut() {
                            Some((_, end)) if *end == lo => *end = hi,
                            _ => dirty_runs.push((lo, hi)),
                        }
                    }
                    at = next;
                }
            }
        });
        if let Some(em) = onepass {
            em.finish();
        }
        if echo_same != 0 {
            ECHO[0].fetch_add(echo_same, Ordering::Relaxed);
        }
        if echo_diff != 0 {
            ECHO[1].fetch_add(echo_diff, Ordering::Relaxed);
        }
        if !dirty_runs.is_empty() {
            self.changed_runs(dirty_runs.iter().copied());
            self.card_changed_runs(dirty_runs.into_iter());
        }
        to - from
    }

    fn take(&self, from: usize, to: usize, known: bool) -> usize {
        #[cfg(feature = "diagnostics")]
        crate::backing::refreshed(from, to.saturating_sub(from));
        if self.direct_paged().is_some() {
            return self.copy(from, to);
        }
        let Some(card) = self.card.as_ref().filter(|_| self.changes_only.load(Ordering::Relaxed) || send_changed()) else {
            if known && self.card.is_some() && self.landing.load(Ordering::Acquire) && land_echo() && !crate::host::upcheck::on() {
                return self.take_landed(from, to);
            }
            return self.copy(from, to);
        };
        let whole = !known && card.before.get().is_none();
        let [send_total, send_unchanged, send_bytes, send_runs] = self.take_into(from, to, whole);
        if send_total != 0 {
            SEND[0].fetch_add(send_total, Ordering::Relaxed);
        }
        if send_unchanged != 0 {
            SEND[1].fetch_add(send_unchanged, Ordering::Relaxed);
        }
        if send_bytes != 0 {
            SEND[2].fetch_add(send_bytes, Ordering::Relaxed);
        }
        if send_runs != 0 {
            SEND[3].fetch_add(send_runs, Ordering::Relaxed);
        }
        to - from
    }

    fn take_quiet(&self, from: usize, to: usize) -> usize {
        if self.card.is_none() || self.direct_paged().is_some() {
            return self.copy(from, to);
        }
        let [looked, _, sent, _] = self.take_into(from, to, false);
        if crate::clobber::on() {
            crate::clobber::kept(looked, sent);
        }
        to - from
    }

    fn take_into(&self, from: usize, to: usize, whole: bool) -> [u64; 4] {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        if whole {
            self.watch_sent(from, to);
        }
        let start = self.start as usize;
        let upcheck = crate::host::upcheck::on();
        let (mut send_total, mut send_unchanged, mut send_bytes, mut send_runs) = (0u64, 0u64, 0u64, 0u64);
        let mut all_runs: Vec<(usize, usize)> = Vec::new();
        let mut onepass = self.onepass_emitter();
        if whole && let Some(em) = onepass.as_mut() {
            em.reserve(from - start, to - start);
        }
        TITLE.with_borrow_mut(|title| {
            title.resize(PAGE, 0);
            let mut at = from;
            while at < to {
                let n = (PAGE - at % PAGE).min(to - at);
                let title = &mut title[..n];
                crate::host::copy_mapped(title.as_mut_ptr(), at as *const u8, n, false);
                let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at - start), n) };
                let was = upcheck.then(|| held.to_vec());
                if whole {
                    held.copy_from_slice(title);
                    send_bytes += n as u64;
                    send_runs += 1;
                    if let Some(em) = onepass.as_mut() {
                        em.run(at - start, n);
                    }
                } else {
                    let runs = word_runs_and_update(at, title, held);
                    if runs.is_empty() {
                        send_unchanged += n as u64;
                    } else {
                        send_runs += runs.len() as u64;
                        let base = at - start;
                        for (a, len) in runs {
                            send_bytes += len as u64;
                            all_runs.push((base + a, base + a + len));
                            if let Some(em) = onepass.as_mut() {
                                em.run(base + a, len);
                            }
                        }
                    }
                }
                if let Some(was) = was {
                    crate::host::upcheck::note(self.id, at - start, &was, held);
                }
                send_total += n as u64;
                at += n;
            }
        });
        if let Some(em) = onepass {
            em.finish();
        }
        if whole {
            self.changed(from - start, to - start);
            self.card_changed(from - start, to - start);
        } else if !all_runs.is_empty() {
            self.changed_runs(all_runs.iter().copied());
            self.card_changed_runs(all_runs.into_iter());
        }
        [send_total, send_unchanged, send_bytes, send_runs]
    }

    fn copy(&self, from: usize, to: usize) -> usize {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        if from < to
            && let Some(paged) = self.direct_paged()
            && self.write_direct(paged, from - start, to - start)
        {
            self.changed(from - start, to - start);
            return to - from;
        }
        if from < to {
            self.watch_sent(from, to);
        }
        let at = unsafe { self.data.add(from - start) };
        if self.mirrorless() {
        } else if self.card.is_some() && from < to && crate::host::upcheck::on() {
            let _forget = self.onepass_forget_after(from - start, to - start);
            for_pieces_of(from - start, to - start, |a, b| {
                let was = self.card_held(a, b - a);
                crate::host::copy_mapped(unsafe { self.data.add(a) }, (start + a) as *const u8, b - a, false);
                crate::host::upcheck::note(self.id, a, &was, &self.card_held(a, b - a));
            });
        } else if let Some(mut em) = (from < to).then(|| self.onepass_emitter()).flatten() {
            em.reserve(from - start, to - start);
            let mut a = from;
            while a < to {
                let b = (a + ONEPASS_PIECE).min(to);
                crate::host::copy_mapped(unsafe { self.data.add(a - start) }, a as *const u8, b - a, false);
                em.run(a - start, b - a);
                a = b;
            }
            em.finish();
        } else if from < to && self.sparse_mirror() {
            crate::pagebuf::mirror_spared(sparse_copy(at, from as *const u8, to - from));
        } else {
            crate::host::copy_mapped(at, from as *const u8, to - from, false);
        }
        self.changed(from - start, to - start);
        self.card_changed(from - start, to - start);
        to - from
    }

    pub(crate) fn carded(&self) -> bool {
        self.card.is_some()
    }

    fn mirror_droppable(&self) -> bool {
        no_mirror()
            && self.place.is_none()
            && !self.mapped
            && self.card.as_ref().is_some_and(|c| c.staging.droppable().is_some() && c.arena == Arena::No && c.paged.is_none())
            && crate::host::own_sends()
            && !crate::host::upcheck::on()
            && !send_changed()
            && !self.changes_only.load(Ordering::Relaxed)
            && !self.left.load(Ordering::Relaxed)
    }

    pub(crate) fn mirrorless(&self) -> bool {
        self.card.as_ref().is_some_and(|c| c.nomirror.off.load(Ordering::Acquire))
    }

    pub(crate) unsafe fn read_side(&self, at: usize, to: *mut u8, n: usize) {
        if self.mirrorless() {
            crate::host::copy_mapped(to, (self.start as usize + at) as *const u8, n, false);
        } else {
            unsafe { std::ptr::copy_nonoverlapping(self.data.add(at).cast_const(), to, n) };
        }
    }

    fn start_mirrorless(&self) {
        let Some(card) = &self.card else {
            return;
        };
        if !self.mirror_droppable() || self.written() {
            return;
        }
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        if card.nomirror.wrote.load(Ordering::SeqCst) != 0 || card.nomirror.off.load(Ordering::SeqCst) {
            return;
        }
        card.nomirror.off.store(true, Ordering::SeqCst);
        if card.nomirror.wrote.load(Ordering::SeqCst) != 0 {
            card.nomirror.off.store(false, Ordering::SeqCst);
            return;
        }
        NO_MIRROR_NOW.fetch_add(card.staging.droppable().unwrap_or(0), Ordering::Relaxed);
    }

    pub(crate) fn note_shader_write(&self) {
        let Some(card) = &self.card else {
            return;
        };
        self.end_direct();
        if !no_mirror() {
            return;
        }
        card.nomirror.wrote.store(crate::frame::current().max(1), Ordering::SeqCst);
        if card.nomirror.off.load(Ordering::SeqCst) {
            self.revive_mirror();
        }
    }

    fn mark_written(&self) {
        self.written.store(true, Ordering::Relaxed);
        self.note_shader_write();
    }

    fn revive_mirror(&self) {
        let Some(card) = &self.card else {
            return;
        };
        let _forget = self.onepass_forget_after(0, self.len as usize);
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !card.nomirror.off.load(Ordering::SeqCst) {
            return;
        }
        let len = self.len as usize;
        crate::host::copy_mapped(self.data, self.start as *const u8, len, false);
        self.forget_taken();
        card.nomirror.off.store(false, Ordering::SeqCst);
        let size = card.staging.droppable().unwrap_or(0);
        NO_MIRROR_NOW.fetch_sub(size, Ordering::Relaxed);
        NO_MIRROR_STATS[2].fetch_add(1, Ordering::Relaxed);
        NO_MIRROR_STATS[3].fetch_add(size, Ordering::Relaxed);
        card.nomirror.revived.fetch_add(1, Ordering::Relaxed);
        self.changed(0, len);
        self.card_changed(0, len);
    }

    fn release_mirror(&self, frame: u64) {
        let Some(card) = &self.card else {
            return;
        };
        if card.nomirror.off.load(Ordering::Relaxed)
            || card.nomirror.revived.load(Ordering::Relaxed) >= NO_MIRROR_REVIVALS
            || !self.mirror_droppable()
        {
            return;
        }
        let wrote = card.nomirror.wrote.load(Ordering::SeqCst);
        if frame < wrote.saturating_add(no_mirror_frames())
            || self.has_pending.load(Ordering::Acquire)
            || self.landing.load(Ordering::Acquire)
        {
            return;
        }
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        if card.nomirror.off.load(Ordering::SeqCst) || self.has_pending.load(Ordering::Acquire) || self.landing.load(Ordering::Acquire) {
            return;
        }
        card.nomirror.off.store(true, Ordering::SeqCst);
        if card.nomirror.wrote.load(Ordering::SeqCst) != wrote {
            card.nomirror.off.store(false, Ordering::SeqCst);
            return;
        }
        self.forget_taken();
        card.staging.discard(self.data);
        card.onepass.forget(0, self.len as usize);
        let size = card.staging.droppable().unwrap_or(0);
        NO_MIRROR_NOW.fetch_add(size, Ordering::Relaxed);
        NO_MIRROR_STATS[0].fetch_add(1, Ordering::Relaxed);
        NO_MIRROR_STATS[1].fetch_add(size, Ordering::Relaxed);
    }

    fn forget_taken(&self) {
        for stamp in self.copied.iter() {
            stamp.store(0, Ordering::Release);
        }
        let seq = self.ranged_seq.load(Ordering::Relaxed);
        self.ranged_seq.store(seq + 1, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        for slot in self.ranged.iter().chain(self.memo.iter()) {
            slot.0.store(0, Ordering::Relaxed);
            slot.1.store(0, Ordering::Relaxed);
            slot.2.store(0, Ordering::Relaxed);
        }
        self.ranged_seq.store(seq + 2, Ordering::Release);
    }

    pub(crate) fn card_in_vram(&self) -> bool {
        self.card.as_ref().is_some_and(|c| !c.system && c.arena != Arena::Spilled)
    }

    pub(crate) fn declared_writes_land(&self) -> bool {
        if self.place.is_some() || unified_back().is_some() {
            return false;
        }
        let left = (self.card.is_some() && wc_no_back_cutoff().is_some_and(|min| self.len >= min)
            || wc_no_back_pc() && self.card.is_none() && !self.mapped && wc_no_back_cutoff().is_some_and(|min| self.len >= min)
            || self.mapped && !self.window && (!wc_bar_is_smart() || wc_no_back_cutoff().is_some_and(|min| self.len >= min)))
            && self.write_combined();
        !left && !(crate::gpu_owned::on() && self.gpu_owned_ready())
    }

    pub(crate) fn keep_stores(&self) {
        self.end_direct();
        self.changes_only.store(true, Ordering::Relaxed);
        if self.mirrorless() {
            self.revive_mirror();
        }
    }

    pub(crate) fn stores_kept(&self) -> bool {
        self.changes_only.load(Ordering::Relaxed)
    }

    pub(crate) fn resend(&self, from: usize, to: usize) {
        self.card_changed(from, to);
    }

    fn card_changed(&self, from: usize, to: usize) {
        self.card_changed_runs(std::iter::once((from, to)));
    }

    fn card_changed_runs(&self, runs: impl Iterator<Item = (usize, usize)>) {
        let Some(card) = &self.card else {
            return;
        };
        let mut runs = runs.filter(|r| r.0 < r.1).peekable();
        if runs.peek().is_none() {
            return;
        }
        if let Some(paged) = self.direct_paged() {
            let left: Vec<(usize, usize)> = runs.filter(|&(a, b)| !self.write_direct(paged, a, b.min(self.len as usize))).collect();
            if !left.is_empty() {
                Self::card_dirty_runs(card, left.into_iter());
            }
            return;
        }
        Self::card_dirty_runs(card, runs);
    }

    fn card_dirty_runs(card: &Card, runs: impl Iterator<Item = (usize, usize)>) {
        let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        push_dirty_runs(&mut dirty, runs);
        if !card.touched.swap(true, Ordering::AcqRel)
            && let Some(me) = card.me.get()
        {
            TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(me.clone());
        }
    }

    fn onepass_emitter(&self) -> Option<onepass::Emitter<'_>> {
        let card = self.card.as_ref()?;
        if self.mirrorless() {
            return None;
        }
        onepass::begin(&card.onepass, self.data.cast_const())
    }

    fn onepass_forget_after(&self, from: usize, to: usize) -> OnePassForget<'_> {
        OnePassForget(self, from, to)
    }

    pub(crate) fn onepass_drain(&self, number: u64) -> Vec<onepass::Record> {
        self.card.as_ref().map_or_else(Vec::new, |c| c.onepass.drain(number))
    }

    pub(crate) fn written(&self) -> bool {
        self.written.load(Ordering::Relaxed)
    }

    fn leaves(&self, address: u64, len: u64) {
        if !self.left.load(Ordering::Relaxed) {
            self.left.store(true, Ordering::Relaxed);
        }
        if crate::clobber::on() {
            let (from, to) = self.inside(address as usize, len as usize);
            let mut ranges = self.left_ranges.lock().unwrap_or_else(|e| e.into_inner());
            crate::clobber::note_range(&mut ranges, from, to, crate::clobber::frame());
        }
    }

    fn watch_sent(&self, from: usize, to: usize) {
        if !crate::clobber::on() || !self.left.load(Ordering::Relaxed) || self.card.is_none() {
            return;
        }
        let start = self.start as usize;
        let (a, b) = (from.max(start) - start, to.min(start + self.len as usize).saturating_sub(start));
        let hit = {
            let ranges = self.left_ranges.lock().unwrap_or_else(|e| e.into_inner());
            crate::clobber::recent(&ranges, a, b, crate::clobber::frame(), crate::clobber::window())
        };
        let Some((a, b, ago)) = hit else {
            return;
        };
        let mut title = vec![0u8; b - a];
        crate::host::copy_mapped(title.as_mut_ptr(), (start + a) as *const u8, b - a, false);
        let held = unsafe { std::slice::from_raw_parts(self.data.add(a), b - a) };
        crate::clobber::sent(self.id, self.start, self.len, a, b, ago, held, &title);
    }

    pub(crate) fn placed_copy(&self, address: usize, bytes: &[u8]) {
        let (from, to) = self.inside(address, bytes.len());
        if from >= to || self.place.is_some() {
            return;
        }
        let bytes = &bytes[self.start as usize + from - address..][..to - from];
        if self.mirrorless() {
            self.note_shader_write();
        }
        let _forget = self.onepass_forget_after(from, to);
        let _merging = self.merge_write_pages(
            (self.start as usize + from) / PAGE,
            (self.start as usize + to).div_ceil(PAGE),
        );
        if self.card.is_some() {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(from), bytes.len()) };
        } else if let Some(snapshot) = self.before.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), snapshot.as_mut_ptr().add(from), bytes.len()) };
        }
        self.changed(from, to);
    }

    pub(crate) fn card_data(&self) -> *const u8 {
        self.data
    }

    pub(crate) fn pages_map(&self, queue: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue, device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, plan: &crate::pagebuf::Plan) {
        if let Some(paged) = self.card.as_ref().and_then(|c| c.paged.as_ref()) {
            paged.map(queue, device, &self.buffer, plan);
        }
    }

    fn direct_paged(&self) -> Option<&Arc<crate::pagebuf::Paged>> {
        self.card.as_ref().and_then(|c| c.paged.as_ref()).filter(|p| p.is_direct())
    }

    fn write_direct(&self, paged: &crate::pagebuf::Paged, from: usize, to: usize) -> bool {
        let Some(host) = host() else {
            return false;
        };
        match paged.write_direct(&host.device, from, to, self.start as usize) {
            None => false,
            Some(0) if !paged.hot_work() => true,
            Some(_) => {
                if let Some(card) = &self.card
                    && !card.touched.swap(true, Ordering::AcqRel)
                    && let Some(me) = card.me.get()
                {
                    TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(me.clone());
                }
                true
            }
        }
    }

    pub(crate) fn end_direct(&self) {
        let Some(card) = &self.card else {
            return;
        };
        let Some(paged) = card.paged.as_ref().filter(|p| p.is_direct()) else {
            return;
        };
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !paged.is_direct() {
            return;
        }
        if !card.staging.commit() {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::error!(len = self.len, "page buffers: no memory for the mirror of a window a shader writes; it stays written straight in");
            }
            return;
        }
        if !paged.end_direct() {
            return;
        }
        let len = self.len as usize;
        crate::host::copy_mapped(self.data, self.start as *const u8, len, false);
        self.forget_taken();
        NO_MIRROR_NOW.fetch_sub(card.staging.droppable().unwrap_or(0), Ordering::Relaxed);
        card.nomirror.off.store(false, Ordering::SeqCst);
        self.changed(0, len);
        self.card_changed(0, len);
    }

    fn sparse_mirror(&self) -> bool {
        sparse_mirrors()
            && self.card.as_ref().is_some_and(|c| c.paged.is_some() && c.staging.droppable().is_some())
            && !self.mirrorless()
    }

    fn pages_freed(&self, from: usize, to: usize) {
        let Some(paged) = self.card.as_ref().and_then(|c| c.paged.as_ref()) else {
            return;
        };
        if self.mirrorless() {
            return;
        }
        let ranges = paged.freed(from, to);
        if ranges.is_empty() {
            return;
        }
        let (lo, hi) = (ranges[0].0, ranges[ranges.len() - 1].1);
        {
            let _forget = self.onepass_forget_after(lo, hi);
            let _merging = self.merge_write_pages((self.start as usize + lo) / PAGE, (self.start as usize + hi).div_ceil(PAGE));
            for &(a, b) in &ranges {
                let mut at = a;
                while at < b {
                    let step = (4096 - (self.data as usize + at) % 4096).min(b - at);
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), step) };
                    if !crate::pagebuf::zeros(held) {
                        held.fill(0);
                    }
                    at += step;
                }
            }
        }
        self.card_changed_runs(ranges.into_iter());
    }

    fn pages_declared(&self, address: u64, len: u64) {
        let Some(card) = &self.card else {
            return;
        };
        self.end_direct();
        if card.paged.is_none() && card.seen.is_none() {
            return;
        }
        let Some(from) = address.checked_sub(self.start) else {
            return;
        };
        let len = len.min(self.left(address));
        if len == 0 {
            return;
        }
        let (from, to) = (from as usize, (from + len) as usize);
        if let Some(seen) = &card.seen {
            seen.declared(from, to);
        }
        if let Some(paged) = &card.paged {
            let fresh = paged.declare(from, to);
            if !fresh.is_empty() {
                self.card_changed_runs(fresh.into_iter());
            }
        }
    }

    pub(crate) fn card_held(&self, at: usize, len: usize) -> Vec<u8> {
        let to = (at + len).min(self.len as usize);
        if self.card.is_none() || at >= to {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(self.data.add(at).cast_const(), to - at) }.to_vec()
    }

    pub(crate) fn card_dirty_now(&self) -> Vec<(usize, usize)> {
        self.card.as_ref().map_or_else(Vec::new, |c| c.dirty.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    pub(crate) fn card_sides(&self) -> Option<(Option<&ID3D12Resource>, Option<&ID3D12Resource>, u64)> {
        let card = self.card.as_ref()?;
        let before = card.before.get().map(Before::resource);
        Some((card.staging.shared(), before, card.size))
    }

    #[inline]
    pub(crate) fn card_has_before(&self) -> bool {
        self.card.as_ref().is_some_and(|c| c.before.get().is_some())
    }

    #[inline]
    pub(crate) fn card_before_gpu(&self) -> Option<u64> {
        self.card.as_ref()?.before.get().map(|b| b.gpu)
    }

    pub(crate) fn card_make_before(&self, make: impl FnOnce(u64) -> Option<BeforeSide>) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        if card.before.get().is_some() {
            return false;
        }
        let _lock = card.before_lock.lock().unwrap_or_else(|e| e.into_inner());
        if card.before.get().is_some() {
            return false;
        }
        let Some(side) = make(card.size) else {
            return false;
        };
        let (gpu, held) = match &side {
            BeforeSide::Own(buffer) => (unsafe { buffer.GetGPUVirtualAddress() }, card_before_bytes(card.size)),
            BeforeSide::Packed(slot) => (slot.gpu(), slot.bytes()),
        };
        let set = card.before.set(Before { side, gpu, held });
        debug_assert!(set.is_ok());
        CARD_BYTES[1].fetch_add(held, Ordering::Relaxed);
        true
    }

    pub(crate) fn card_span(&self, address: usize, end: usize) -> Option<CardSpan> {
        let (from, to) = self.inside(address, end.saturating_sub(address));
        (from < to).then(|| card_span_of(self.start as usize, from, to))
    }

    pub(crate) fn card_run(&self, from: usize, to: usize) -> CardSpan {
        let to = to.min(self.len as usize);
        card_span_of(self.start as usize, from.min(to.saturating_sub(1)), to)
    }

    pub(crate) fn card_piece_runs(&self, ranges: &[(usize, usize)]) -> Vec<CardSpan> {
        card_piece_runs_of(self.start as usize, self.len as usize, ranges)
    }

    pub(crate) fn card_piece(&self, span: &CardSpan, i: u32) -> (usize, usize) {
        card_piece_of(self.start as usize, self.len as usize, span, i)
    }

    pub(crate) fn card_piece_of(&self, at: usize) -> u32 {
        self.pieces(at, at + 1).start as u32
    }

    pub(crate) fn card_hashed(&self, piece: u32) -> (usize, usize) {
        let size = self.card_hash_size() as usize;
        card_hashed_of(self.start as usize, size, piece as usize)
    }

    pub(crate) fn card_hash_size(&self) -> u64 {
        static OWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let size = self.card.as_ref().map_or(self.len, |c| c.size);
        if *OWN.get_or_init(|| std::env::var_os("LEILA_CARD_HASH_LEN").is_none_or(|v| v != "0")) {
            self.len.next_multiple_of(16).min(size)
        } else {
            size
        }
    }

    pub(crate) fn walls_merged(&self, fetched: usize, written: usize) {
        if !crate::host::walls_trace() {
            return;
        }
        static SEEN: Mutex<(u64, BTreeMap<u64, (u64, u32, u64, u64)>)> = Mutex::new((0, BTreeMap::new()));
        let frame = crate::frame::current();
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.0 != frame {
            let buffers: Vec<String> = seen
                .1
                .iter()
                .map(|(at, v)| format!("{at:#x}+{:#x}: {} pieces, {} fetched, {} written", v.0, v.1, v.2, v.3))
                .take(32)
                .collect();
            if !buffers.is_empty() {
                tracing::info!(
                    frame = seen.0,
                    count = seen.1.len(),
                    buffers = ?buffers,
                    "walls trace: shader-written card buffers merged into title memory in this frame"
                );
            }
            seen.1.clear();
            seen.0 = frame;
        }
        let entry = seen.1.entry(self.start).or_insert((self.len, 0, 0, 0));
        entry.1 += 1;
        entry.2 += fetched as u64;
        entry.3 += written as u64;
    }

    pub(crate) fn card_merge(&self, at: usize, gpu: &[u8], title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_none() || at + gpu.len() > self.len as usize {
            return 0;
        }
        let _forget = self.onepass_forget_after(at, at + gpu.len());
        let old = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, old) else {
            return 0;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackDiffer, 1);
        let last = last_difference(gpu, old).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, old) = (&gpu[first..=last], &mut old[first..=last]);
        title.clear();
        title.resize(n, 0);
        let mut written = 0;
        if crate::host::read_into((start + at) as *const u8, title) {
            let mut differs = 0u8;
            let was = title.clone();
            for ((t, g), o) in title.iter_mut().zip(gpu).zip(old.iter_mut()) {
                let wrote = if *g != *o { 0xffu8 } else { 0 };
                let merged = (*t & !wrote) | (*g & wrote);
                differs |= merged ^ *t;
                *t = merged;
                *o = merged;
            }
            if differs != 0 {
                written = put_changed(start + at, &was, title);
                if written > 0 {
                    self.check_gpu_ro_merge(start + at, n, "card_merge");
                }
            }
        } else {
            old.copy_from_slice(gpu);
        }
        self.card_changed(at, at + n);
        written
    }

    pub(crate) fn card_merge_relay(&self, at: usize, gpu: &[u8], fetched_after: u64, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        let Some(card) = &self.card else {
            return 0;
        };
        if at + gpu.len() > self.len as usize {
            return 0;
        }
        let _forget = self.onepass_forget_after(at, at + gpu.len());
        let _side = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, held) else {
            return 0;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackDiffer, 1);
        let last = last_difference(gpu, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, held) = (&gpu[first..=last], &mut held[first..=last]);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            let mut skip: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < at + n && b > at).collect();
            sent.near(fetched_after, at, at + n, &mut skip);
            skip
        };
        title.clear();
        title.resize(n, 0);
        let mapped = crate::host::read_into((start + at) as *const u8, title);
        let was = title.clone();
        let mut changed = false;
        for (a, b) in outside(at, at + n, skip) {
            let (a, b) = (a - at, b - at);
            changed |= merge_piece(&gpu[a..b], &mut held[a..b], &mut title[a..b]);
        }
        if !mapped || !changed {
            return 0;
        }
        let put = put_changed(start + at, &was, title);
        if put > 0 {
            self.check_gpu_ro_merge(start + at, n, "card_merge_relay");
        }
        put
    }
}

#[cfg(test)]
impl Shadow {
    pub(crate) fn unbacked(start: u64, data: *mut u8, len: u64, card: bool) -> Arc<Shadow> {
        let none = || unsafe { std::mem::transmute::<usize, ID3D12Resource>(8) };
        let mut shadow = Shadow::new(none(), data, 0, start, len);
        if card {
            shadow.card = Some(Card {
                staging: CardCpu::Shared(none()),
                before: std::sync::OnceLock::new(),
                before_lock: Mutex::new(()),
                dirty: Mutex::default(),
                sent: Mutex::default(),
                touched: Default::default(),
                me: std::sync::OnceLock::new(),
                nomirror: NoMirror::default(),
                size: len.next_multiple_of(PIECE as u64),
                arena: Arena::No,
                system: false,
                paged: None,
                seen: None,
                onepass: Default::default(),
            });
        }
        let shadow = Arc::new(shadow);
        std::mem::forget(shadow.clone());
        shadow
    }

    pub(crate) fn put(at: usize, title: &[u8], merged: &[u8]) {
        put_changed(at, title, merged);
    }

    pub(crate) fn send_up(&self, number: u64, merged: u64) -> Vec<(usize, usize)> {
        let card = self.card.as_ref().unwrap();
        let mut dirty = card.dirty.lock().unwrap();
        let ranges = std::mem::take(&mut *dirty);
        let mut sent = card.sent.lock().unwrap();
        sent.forget(merged);
        sent.note(number, ranges.clone());
        ranges
    }

    pub(crate) fn take_dirty(&self) -> Vec<(usize, usize)> {
        std::mem::take(&mut *self.card.as_ref().unwrap().dirty.lock().unwrap())
    }
}

impl Shadow {
    pub(crate) unsafe fn land_card(&self, pieces: &[(usize, usize, usize)], fetched_after: u64, notes: &mut crate::land::Notes) -> u64 {
        let Some(card) = &self.card else {
            return 0;
        };
        if pieces.is_empty() {
            return 0;
        }
        let (from, to) = pieces.iter().fold((usize::MAX, 0), |(a, b), p| (a.min(p.0), b.max(p.1)));
        let _forget = self.onepass_forget_after(from, to);
        let waiting = std::time::Instant::now();
        let _merging = self.merge_read_pages(
            (self.start as usize + from) / PAGE,
            (self.start as usize + to).div_ceil(PAGE),
        );
        crate::land::spent(crate::land::stat::LOCK, waiting);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            let mut skip: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < to && b > from).collect();
            sent.near(fetched_after, from, to, &mut skip);
            skip
        };
        let skip = if skip.is_empty() { skip } else { joined(skip) };
        let mut parts: Vec<(usize, usize)> = Vec::new();
        let mut put = 0;
        for &(lo, hi, now) in pieces {
            if lo >= hi || hi > self.len as usize {
                continue;
            }
            let slice: &[(usize, usize)] = if skip.is_empty() {
                &[(0, hi - lo)]
            } else {
                outside_sorted_into(lo, hi, &skip, &mut parts);
                &parts
            };
            let merged =
                unsafe { crate::land::piece(self.start as usize + lo, now as *const u8, self.data.add(lo), slice, true, notes, self) };
            self.walls_merged(hi - lo, merged as usize);
            if merged > 0 {
                self.check_gpu_ro_merge(self.start as usize + lo, hi - lo, "land_card");
                self.note_landing(lo, hi);
            }
            put += merged;
        }
        put
    }

    pub(crate) fn land_back(&self, at: usize, n: usize, notes: &mut crate::land::Notes) -> u64 {
        if self.card.is_some() || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let waiting = std::time::Instant::now();
        let _merging = self.merge_read_pages(
            (self.start as usize + at) / PAGE,
            (self.start as usize + at + n).div_ceil(PAGE),
        );
        crate::land::spent(crate::land::stat::LOCK, waiting);
        let Some(held) = self.before.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(Vec::as_mut_ptr) else {
            return 0;
        };
        let merged =
            unsafe { crate::land::piece(self.start as usize + at, self.data.add(at), held.add(at), &[(0, n)], false, notes, self) };
        if merged > 0 {
            self.check_gpu_ro_merge(self.start as usize + at, n, "land_back");
        }
        merged
    }

    pub(crate) fn landed(&self, block: usize, before: u64, now: u64) -> bool {
        let Some(page) = block.checked_sub(self.start as usize / PAGE) else {
            return false;
        };
        let _lock = self.copy_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = self.copied.get(page) else {
            return false;
        };
        let cur = slot.load(Ordering::Relaxed);
        let held = cur != 0 && cur >= before && crate::watch::block_published(block);
        if held {
            slot.store(cur.max(now), Ordering::Release);
        }
        held
    }
}

#[cfg(test)]
mod land_tests {
    use super::{Card, NoMirror, PIECE, Shadow};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    #[test]
    #[ignore = "DXGI nonlocal memory measurement on a discrete adapter"]
    fn measure_cpu_mirror_nonlocal_usage() {
        use super::{CardCpu, FILE_CPU_BYTES, PRIVATE_CPU_BYTES};
        const MIB: usize = 1 << 20;
        const SIZE: usize = 32 * MIB;
        let expected_file = std::env::var("LEILA_CARD_CPU_FILE").as_deref() == Ok("1");
        if expected_file {
            let folder = std::path::PathBuf::from(std::env::var_os("LEILA_TEST_PAGE_DIR").expect("external test folder"));
            super::cpu_mirror_files(folder.join("mirrors")).unwrap();
        }
        let host = crate::host::host().expect("D3D12 device for this measurement");
        let expected_private = std::env::var("LEILA_CARD_CPU_HEAP").as_deref() == Ok("1");
        let nonlocal = || host.video_memory_groups().expect("DXGI memory groups")[1][1];
        let before = nonlocal();
        let commit_free = || crate::residency::memory_status().expect("system commit counters").ullAvailPageFile;
        let free_before = commit_free();
        let mut mirrors = Vec::new();
        for tag in 1u8..=8 {
            let (mirror, data) = CardCpu::allocate(SIZE as u64).expect("allocate CPU mirror");
            assert_eq!(mirror.shared().is_none(), expected_private || expected_file);
            unsafe { std::ptr::write_bytes(data, tag, SIZE) };
            mirrors.push((mirror, data, tag));
        }
        let live = nonlocal();
        let free_live = commit_free();
        for (_, data, tag) in &mirrors {
            assert_eq!(unsafe { data.add(SIZE - 1).read_volatile() }, *tag);
        }
        let private = PRIVATE_CPU_BYTES.load(Ordering::Relaxed);
        let file = FILE_CPU_BYTES.load(Ordering::Relaxed);
        assert_eq!(private, if expected_private && !expected_file { 8 * SIZE as u64 } else { 0 });
        assert_eq!(file, if expected_file { 8 * SIZE as u64 } else { 0 });
        eprintln!("mirror bytes {}: nonlocal before {before}, live {live}, private {private}, file {file}; global free commit before {free_before}, live {free_live}", 8 * SIZE);
        drop(mirrors);
        assert_eq!(PRIVATE_CPU_BYTES.load(Ordering::Relaxed), 0);
        assert_eq!(FILE_CPU_BYTES.load(Ordering::Relaxed), 0);
    }

    fn copy_of(title: usize, len: usize) -> Option<Shadow> {
        let (buffer, data) = crate::host::host()?.shared_buffer(len as u64)?;
        crate::cardledger::shared_use(&buffer, crate::cardledger::Use::CopyOf);
        unsafe { std::ptr::write_bytes(data, 0, len) };
        let mut shadow = Shadow::new(buffer.clone(), data, 0, title as u64, len as u64);
        shadow.card = Some(Card {
            staging: super::CardCpu::Shared(buffer),
            before: std::sync::OnceLock::new(),
            before_lock: Mutex::new(()),
            dirty: Mutex::default(),
            sent: Mutex::default(),
                touched: Default::default(),
                me: std::sync::OnceLock::new(),
                nomirror: NoMirror::default(),
            size: len as u64,
            arena: super::Arena::No,
            system: false,
            paged: None,
            seen: None,
            onepass: Default::default(),
        });
        Some(shadow)
    }

    #[test]
    fn a_copy_without_its_mirror_reads_title_memory_and_forgets_what_it_took() {
        const LEN: usize = 2 * crate::watch::PAGE;
        let title = memory(LEN, false);
        let Some(copy) = copy_of(title, LEN) else {
            return;
        };
        unsafe { std::ptr::write_bytes(title as *mut u8, 0x5a, LEN) };
        let mut out = [0xffu8; 64];
        unsafe { copy.read_side(100, out.as_mut_ptr(), out.len()) };
        assert!(out.iter().all(|&b| b == 0), "the mirror's zeros while it is kept");
        copy.card.as_ref().unwrap().nomirror.off.store(true, std::sync::atomic::Ordering::Release);
        assert!(copy.mirrorless());
        unsafe { copy.read_side(100, out.as_mut_ptr(), out.len()) };
        assert!(out.iter().all(|&b| b == 0x5a), "title memory's bytes without it");
        for stamp in copy.copied.iter() {
            stamp.store(7, std::sync::atomic::Ordering::Relaxed);
        }
        copy.ranged[0].1.store(LEN, std::sync::atomic::Ordering::Relaxed);
        copy.ranged[0].2.store(7, std::sync::atomic::Ordering::Relaxed);
        {
            let _lock = copy.copy_lock.lock().unwrap();
            copy.forget_taken();
        }
        assert!(copy.copied.iter().all(|s| s.load(std::sync::atomic::Ordering::Relaxed) == 0));
        assert_eq!(copy.ranged_lockfree(title, title + LEN), 0, "no range is known as taken whole");
        assert_eq!(copy.ranged_seq.load(std::sync::atomic::Ordering::Relaxed) & 1, 0);
        copy.card.as_ref().unwrap().nomirror.off.store(false, std::sync::atomic::Ordering::Release);
    }

    #[test]
    fn a_mirror_let_go_keeps_its_address() {
        use std::sync::atomic::Ordering;
        const LEN: usize = 4 << 16;
        use crate::memcalls::sys as mem;
        let address = unsafe { mem::VirtualAlloc(std::ptr::null(), LEN, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) } as usize;
        assert_ne!(address, 0);
        super::PRIVATE_CPU_BYTES.fetch_add(LEN as u64, Ordering::Relaxed);
        let private = super::CardCpu::Private { address, size: LEN as u64 };
        let folder = tempfile::tempdir().unwrap();
        let mut storage = crate::fileback::MappedStorage::new(folder.path(), LEN).unwrap();
        let file_data = storage.as_mut_ptr();
        super::FILE_CPU_BYTES.fetch_add(LEN as u64, Ordering::Relaxed);
        let file = super::CardCpu::File { _storage: storage, size: LEN as u64 };
        for (mirror, data) in [(&private, address as *mut u8), (&file, file_data)] {
            assert_eq!(mirror.droppable(), Some(LEN as u64));
            unsafe { std::ptr::write_bytes(data, 0x77, LEN) };
            mirror.discard(data);
            unsafe {
                std::ptr::write_bytes(data, 0x33, LEN);
                assert_eq!(data.add(LEN - 1).read_volatile(), 0x33);
            }
        }
        drop(private);
        drop(file);
    }

    fn memory(len: usize, view: bool) -> usize {
        use crate::memcalls::sys as mem;
        unsafe {
            if !view {
                return mem::VirtualAlloc(std::ptr::null(), len, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) as usize;
            }
            let section = mem::CreateFileMappingW(-1isize as _, std::ptr::null(), mem::PAGE_READWRITE, 0, len as u32, std::ptr::null());
            let at = mem::MapViewOfFile(section, mem::FILE_MAP_WRITE, 0, 0, len).Value as usize;
            crate::inplace::title_memory_section(section as usize, len as u64, true);
            crate::title_memory_remapped(at, len);
            crate::inplace::title_memory_view(at, len, section as usize, 0);
            at
        }
    }

    fn random(seed: &mut u64) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 8) as usize
    }

    #[test]
    fn pieces_land_as_the_merge_one_by_one_lands_them() {
        assert!(crate::safecopy::on());
        const LEN: usize = 3 * PIECE;
        let mut seed = 0x1234_5678_9abcu64;
        for view in [false, true] {
            let (a, b) = (memory(LEN, view), memory(LEN, view));
            let (Some(one), Some(many)) = (copy_of(a, LEN), copy_of(b, LEN)) else {
                return;
            };
            let bytes = |at: usize| unsafe { std::slice::from_raw_parts_mut(at as *mut u8, LEN) };
            for round in 0..40u32 {
                let base: Vec<u8> = (0..LEN).map(|_| random(&mut seed) as u8).collect();
                let (mut held, mut title, mut now) = (base.clone(), base.clone(), base);
                let (mut dirty, mut sent) = (Vec::new(), Vec::new());
                for k in 0..120 {
                    let at = random(&mut seed) % LEN / 4 * 4;
                    let n = (random(&mut seed) % 900 / 4 * 4).min(LEN - at);
                    match k % 4 {
                        0 | 1 => now[at..at + n].fill(random(&mut seed) as u8),
                        2 => title[at..at + n].fill(random(&mut seed) as u8),
                        _ => {
                            let byte = random(&mut seed) as u8;
                            held[at..at + n].fill(byte);
                            title[at..at + n].fill(byte);
                            if k % 8 == 3 {
                                dirty.push((at, at + n));
                            } else {
                                sent.push((at, at + n, u64::from(round % 3) + (k as u64 / 16)));
                            }
                        }
                    }
                }
                let after = 4u64;
                for (shadow, at) in [(&one, a), (&many, b)] {
                    crate::watch::writing(at, LEN);
                    bytes(at).copy_from_slice(&title);
                    bytes(shadow.data as usize).copy_from_slice(&held);
                    let card = shadow.card.as_ref().expect("made with one");
                    *card.dirty.lock().unwrap() = dirty.clone();
                    *card.sent.lock().unwrap() = super::SentRuns::of(&sent);
                }
                let pieces: Vec<(usize, usize)> = (0..3).map(|p| (p * PIECE + 16, (p + 1) * PIECE - 4)).collect();
                let mut scratch = Vec::new();
                for &(lo, hi) in &pieces {
                    one.card_merge_relay(lo, &now[lo..hi], after, &mut scratch);
                }
                let addressed: Vec<(usize, usize, usize)> =
                    pieces.iter().map(|&(lo, hi)| (lo, hi, now.as_ptr() as usize + lo)).collect();
                let mut notes = crate::land::Notes::default();
                unsafe { many.land_card(&addressed, after, &mut notes) };
                notes.flush();
                assert!(bytes(a) == bytes(b), "title memory, round {round}");
                assert!(bytes(one.data as usize) == bytes(many.data as usize), "the CPU's side, round {round}");
            }
        }
    }

    #[test]
    fn landings_and_title_bytes_going_in_keep_each_others_bytes() {
        assert!(crate::safecopy::on());
        const BLOCKS: usize = 16;
        const LEN: usize = BLOCKS * PIECE;
        let title = memory(LEN, true);
        let Some(shadow) = copy_of(title, LEN) else {
            return;
        };
        shadow.pending.lock().unwrap().push((title, title + LEN));
        shadow.has_pending.store(true, Ordering::Release);
        let dword = |i: usize| unsafe { &*((title + i * 4) as *const AtomicU32) };
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                let mut value = 1u32;
                while !stop.load(Ordering::Relaxed) {
                    for i in (1..LEN / 4).step_by(4 * 331) {
                        assert_eq!(dword(i).swap(value, Ordering::Relaxed), value - 1, "dword {i}: undone");
                    }
                    value += 1;
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                value - 1
            });
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let mut runs = usize::MAX;
                    assert!(!shadow.merge_under_writes(title, LEN, &mut runs));
                    let card = shadow.card.as_ref().expect("made with one");
                    let mut dirty = card.dirty.lock().unwrap();
                    let mut sent = card.sent.lock().unwrap();
                    sent.note(9, std::mem::take(&mut *dirty));
                }
            });
            let mut now = vec![0u8; LEN];
            for round in 1..200u32 {
                for block in (0..BLOCKS).filter(|b| !(*b as u32 * 5 + round).is_multiple_of(3)) {
                    for i in (block * PIECE / 4 + 3..(block + 1) * PIECE / 4).step_by(4) {
                        now[i * 4..i * 4 + 4].copy_from_slice(&(round << 20 | i as u32).to_le_bytes());
                    }
                }
                let at = now.as_ptr() as usize;
                crate::land::each(BLOCKS, &|b| {
                    let mut notes = crate::land::Notes::default();
                    let (lo, hi) = (b * PIECE, (b + 1) * PIECE);
                    unsafe { shadow.land_card(&[(lo, hi, at + lo)], 8, &mut notes) };
                    notes.flush();
                });
                for i in (3..LEN / 4).step_by(4 * 53) {
                    let expect = u32::from_le_bytes(now[i * 4..i * 4 + 4].try_into().expect("four"));
                    assert_eq!(dword(i).load(Ordering::Relaxed), expect, "round {round} dword {i}");
                }
            }
            stop.store(true, Ordering::Relaxed);
            let last = writer.join().expect("nothing undone");
            assert!((1..LEN / 4).step_by(4 * 331).all(|i| dword(i).load(Ordering::Relaxed) == last));
        });
    }
}

struct Entry {
    end: u64,
    allow_uav: bool,
    shadow: Option<Arc<Shadow>>,
}

struct Buffers {
    map: BTreeMap<(u64, usize), Entry>,
    sizes: BTreeMap<u64, usize>,
    index: std::sync::OnceLock<BufferIndex>,
}

impl Buffers {
    const fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            sizes: BTreeMap::new(),
            index: std::sync::OnceLock::new(),
        }
    }

    fn max_size(&self) -> u64 {
        self.sizes.keys().next_back().copied().unwrap_or(0)
    }

    fn find(&self, address: u64, end: u64) -> Option<(u64, usize)> {
        if !find_index() {
            return find_buffer(&self.map, self.max_size(), address, end);
        }
        let lowest = end.saturating_sub(self.max_size());
        if lowest > address {
            return None;
        }
        self.index.get_or_init(|| BufferIndex::of(&self.map)).find(address, end).filter(|key| key.0 >= lowest)
    }

    #[cfg(test)]
    fn insert(&mut self, resource: usize, start: u64, len: u64) {
        self.insert_with_flags(resource, start, len, true);
    }

    fn insert_with_flags(&mut self, resource: usize, start: u64, len: u64, allow_uav: bool) {
        if let Some(prev) = self.map.insert(
            (start, resource),
            Entry {
                end: start + len,
                allow_uav,
                shadow: None,
            },
        ) {
            let old_len = prev.end - start;
            if old_len == len {
                return;
            }
            self.decrement_size(old_len);
        }
        *self.sizes.entry(len).or_insert(0) += 1;
        self.index = std::sync::OnceLock::new();
    }

    fn remove(&mut self, resource: usize, start: u64) -> Option<Entry> {
        let removed = self.map.remove(&(start, resource))?;
        self.decrement_size(removed.end - start);
        self.index = std::sync::OnceLock::new();
        Some(removed)
    }

    fn decrement_size(&mut self, len: u64) {
        if let std::collections::btree_map::Entry::Occupied(mut entry) = self.sizes.entry(len) {
            if *entry.get() > 1 {
                *entry.get_mut() -= 1;
            } else {
                entry.remove();
            }
        }
    }
}

fn find_buffer(
    map: &BTreeMap<(u64, usize), Entry>,
    max_size: u64,
    address: u64,
    end: u64,
) -> Option<(u64, usize)> {
    let lowest = end.saturating_sub(max_size);
    if lowest > address {
        return None;
    }
    map.range((lowest, 0)..=(address, usize::MAX))
        .rev()
        .find(|(_, e)| e.end >= end)
        .map(|(k, _)| *k)
}

fn find_index() -> bool {
    crate::toggled!("LEILA_FIND_INDEX")
}

struct BufferIndex {
    keys: Vec<(u64, usize)>,
    ends: Vec<u64>,
    size: usize,
}

impl BufferIndex {
    fn of(map: &BTreeMap<(u64, usize), Entry>) -> Self {
        let size = map.len().next_power_of_two().max(1);
        let mut ends = vec![0u64; 2 * size];
        let mut keys = Vec::with_capacity(map.len());
        for (at, (key, entry)) in map.iter().enumerate() {
            keys.push(*key);
            ends[size + at] = entry.end;
        }
        for node in (1..size).rev() {
            ends[node] = ends[2 * node].max(ends[2 * node + 1]);
        }
        Self { keys, ends, size }
    }

    fn find(&self, address: u64, end: u64) -> Option<(u64, usize)> {
        let below = self.keys.partition_point(|key| *key <= (address, usize::MAX));
        let mut node = self.size + below.checked_sub(1)?;
        if self.ends[node] < end {
            loop {
                if node == 1 {
                    return None;
                }
                if node & 1 == 1 && self.ends[node - 1] >= end {
                    node -= 1;
                    break;
                }
                node >>= 1;
            }
            while node < self.size {
                node = if self.ends[2 * node + 1] >= end { 2 * node + 1 } else { 2 * node };
            }
        }
        self.keys.get(node - self.size).copied()
    }
}

static BUFFERS: std::sync::RwLock<Buffers> = std::sync::RwLock::new(Buffers::new());

fn buffers() -> std::sync::RwLockWriteGuard<'static, Buffers> {
    let map = BUFFERS.write().unwrap_or_else(|e| e.into_inner());
    BUFFERS_CHANGED.fetch_add(1, Ordering::SeqCst);
    map
}

static BUFFERS_CHANGED: AtomicU64 = AtomicU64::new(1);

pub(crate) fn changes() -> u64 {
    BUFFERS_CHANGED.load(Ordering::SeqCst)
}

const FOUND_MOST: usize = 1024;

type Found = (u64, u64, u64, std::sync::Weak<Shadow>);

thread_local! {
    static FOUND: std::cell::RefCell<Vec<Found>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn quick_find() -> bool {
    crate::toggled!("LEILA_QUICK_FIND")
}

fn found_at(address: u64, len: u64) -> usize {
    let h = (address ^ len.rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 54) as usize % FOUND_MOST
}

fn found(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let changed = BUFFERS_CHANGED.load(Ordering::SeqCst);
    let shadow = FOUND.with(|f| {
        let f = f.borrow();
        let (a, n, at, shadow) = f.get(found_at(address, len))?;
        ((*a, *n, *at) == (address, len, changed)).then(|| shadow.upgrade()).flatten()
    })?;
    std::sync::atomic::fence(Ordering::SeqCst);
    (BUFFERS_CHANGED.load(Ordering::SeqCst) == changed).then_some(shadow)
}

fn remember(address: u64, len: u64, changed: u64, shadow: &Arc<Shadow>) {
    FOUND.with(|f| {
        let mut f = f.borrow_mut();
        if f.is_empty() {
            f.resize_with(FOUND_MOST, || (0, 0, 0, std::sync::Weak::new()));
        }
        f[found_at(address, len)] = (address, len, changed, Arc::downgrade(shadow));
    });
}

fn buffers_read() -> std::sync::RwLockReadGuard<'static, Buffers> {
    BUFFERS.read().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn register(resource: usize, start: u64, len: u64) {
    buffers().insert_with_flags(resource, start, len, true);
}

pub(crate) fn register_with_flags(resource: usize, start: u64, len: u64, allow_uav: bool) {
    buffers().insert_with_flags(resource, start, len, allow_uav);
}

#[cfg(test)]
pub(crate) fn with_read_only_parent(host: &crate::host::Host, start: u64, len: u64, test: impl FnOnce()) {
    let (buffer, data) = host.upload_buffer_own(len).unwrap();
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let shadow = Arc::new(Shadow::new(buffer, data, gpu, start, len));
    let key = (start, usize::MAX);
    {
        let mut buffers = buffers();
        assert!(!buffers.map.contains_key(&key));
        buffers.insert(key.1, key.0, len);
        buffers.map.get_mut(&key).unwrap().shadow = Some(shadow);
    }
    struct Remove((u64, usize));
    impl Drop for Remove {
        fn drop(&mut self) {
            buffers().remove(self.0.1, self.0.0);
        }
    }
    let _remove = Remove(key);
    test();
}

pub(crate) fn unregister(resource: usize, start: u64) {
    buffers().remove(resource, start);
}

pub(crate) fn extent(address: u64) -> Option<(u64, u64)> {
    let end = address.checked_add(1)?;
    let state = buffers_read();
    let key = state.find(address, end)?;
    let entry = state.map.get(&key)?;
    Some((key.0, entry.end - key.0))
}

static PLACED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

fn remember_placed(shadow: &Arc<Shadow>) {
    let mut placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
    if placed.len() >= 64 {
        placed.retain(|weak| weak.strong_count() > 0);
    }
    placed.push(Arc::downgrade(shadow));
}

pub(crate) fn in_place_let_go(at: u64, len: u64) -> u64 {
    let end = at.saturating_add(len);
    let mut gone: Vec<Arc<Shadow>> = Vec::new();
    {
        let mut placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < placed.len() {
            match placed[i].upgrade() {
                Some(shadow) if shadow.start < end && shadow.start.saturating_add(shadow.len) > at => {
                    placed.swap_remove(i);
                    gone.push(shadow);
                }
                Some(_) => i += 1,
                None => {
                    placed.swap_remove(i);
                }
            }
        }
    }
    if gone.is_empty() {
        return 0;
    }
    {
        let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        for shadow in &gone {
            let key = (shadow.start, shadow.len);
            if map.get(&key).is_some_and(|s| Arc::ptr_eq(s, shadow)) {
                map.remove(&key);
            } else {
                map.retain(|_, s| !Arc::ptr_eq(s, shadow));
            }
        }
    }
    {
        let mut state = buffers();
        for shadow in &gone {
            let key = (shadow.start, shadow.len as usize);
            if state.map.get(&key).is_some_and(|e| e.shadow.as_ref().is_some_and(|s| Arc::ptr_eq(s, shadow))) {
                if let Some(entry) = state.map.get_mut(&key) {
                    entry.shadow = None;
                }
            } else {
                for entry in state.map.values_mut() {
                    if entry.shadow.as_ref().is_some_and(|s| Arc::ptr_eq(s, shadow)) {
                        entry.shadow = None;
                    }
                }
            }
        }
    }
    let n = gone.len() as u64;
    for shadow in gone {
        crate::host::retire(shadow);
    }
    n
}

pub(crate) fn spans() -> Vec<(u64, u64, bool)> {
    let mut spans: Vec<(u64, u64, bool)> = buffers_read().map.iter().map(|(key, entry)| (key.0, entry.end - key.0, false)).collect();
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    spans.extend(loose.keys().map(|&(start, len)| (start, len, true)));
    spans
}

pub(crate) fn find(address: u64, len: u64) -> Option<Arc<Shadow>> {
    lookup(address, len, false)
}

pub(crate) fn find_any(address: u64, len: u64) -> Option<Arc<Shadow>> {
    if !fine() && !take_longer() {
        return find(address, len);
    }
    lookup(address, len, true)
}

fn take_longer() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WINDOW_TAKE").is_some_and(|v| v == "1"))
}

pub(crate) fn peek(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let end = address.checked_add(len.max(1))?;
    let state = buffers_read();
    let key = state.find(address, end)?;
    state.map.get(&key)?.shadow.clone()
}

pub(crate) fn peek_overlapping(address: u64, len: u64) -> Vec<Arc<Shadow>> {
    let mut out = Vec::new();
    for_each_overlapping(address, len, |shadow| out.push(shadow.clone()));
    out
}

pub(crate) fn for_each_overlapping(address: u64, len: u64, mut f: impl FnMut(&Arc<Shadow>)) {
    let Some(end) = address.checked_add(len.max(1)) else {
        return;
    };
    {
        let state = buffers_read();
        for (_, entry) in state.map.range((address, 0)..(end, 0)) {
            if let Some(shadow) = &entry.shadow {
                f(shadow);
            }
        }
        let lowest = address.saturating_sub(state.max_size());
        for (_, entry) in state.map.range((lowest, 0)..(address, 0)).rev() {
            if entry.end > address
                && let Some(shadow) = &entry.shadow
            {
                f(shadow);
            }
        }
    }
    {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        for (_, shadow) in map.range((address, 0)..(end, 0)) {
            f(shadow);
        }
        for (&(start, bytes), shadow) in map.range(..(address, 0)).rev().take(32) {
            if start.saturating_add(bytes) > address {
                f(shadow);
            }
        }
    }
}

pub(crate) const ROOT_CBV_LEN: u64 = 1 << 16;

pub(crate) enum RootCbv {
    Shadow(Arc<Shadow>),
    Scratch(u64),
}

fn unsized_window_left(address: u64, reach: u64) -> u64 {
    let (start, len) = unsized_window(address, reach);
    start.saturating_add(len).saturating_sub(address)
}

pub(crate) fn find_root_cbv(address: u64) -> Option<RootCbv> {
    match lookup_buffer(address, 1) {
        BufferHit::Found(shadow) => shadow.map(RootCbv::Shadow),
        BufferHit::Miss => {
            if !address.is_multiple_of(256) && !grow() {
                let len = unsized_window_left(address, reach()).min(ROOT_CBV_LEN);
                return Some(RootCbv::Scratch(len));
            }
            let end = address.checked_add(1)?;
            loose(address, end, true, false).map(RootCbv::Shadow)
        }
    }
}

#[cfg(test)]
pub(crate) fn loose_covering(address: u64) -> Option<(u64, u64)> {
    let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
    map.iter()
        .find(|&(&(start, len), _)| start <= address && address < start.saturating_add(len))
        .map(|(&key, _)| key)
}

#[cfg(test)]
pub(crate) fn expected_root_cbv_scratch_len(address: u64) -> u64 {
    unsized_window_left(address, reach()).min(ROOT_CBV_LEN)
}

#[cfg(test)]
pub(crate) fn remove_loose_for_test(start: u64, len: u64) {
    LOOSE.write().unwrap_or_else(|e| e.into_inner()).remove(&(start, len));
}

#[cfg(test)]
pub(crate) const TEST_WINDOW: u64 = WINDOW;

#[cfg(test)]
pub(crate) fn is_grow_for_test() -> bool {
    grow()
}

enum BufferHit {
    Found(Option<Arc<Shadow>>),
    Miss,
}

fn lookup(address: u64, len: u64, any: bool) -> Option<Arc<Shadow>> {
    match lookup_buffer(address, len) {
        BufferHit::Found(shadow) => shadow,
        BufferHit::Miss => {
            let end = address.checked_add(len.max(1))?;
            loose(address, end, len <= 1, any)
        }
    }
}

fn lookup_buffer(address: u64, len: u64) -> BufferHit {
    let quick = quick_find();
    if quick && let Some(shadow) = found(address, len) {
        return BufferHit::Found(Some(shadow));
    }
    let Some(end) = address.checked_add(len.max(1)) else {
        return BufferHit::Found(None);
    };
    {
        let state = buffers_read();
        match state.find(address, end).and_then(|k| state.map.get(&k)) {
            Some(Entry { shadow: Some(shadow), .. }) => {
                if quick {
                    remember(address, len, BUFFERS_CHANGED.load(Ordering::SeqCst), shadow);
                }
                return BufferHit::Found(Some(shadow.clone()));
            }
            Some(_) => {}
            None => {
                return BufferHit::Miss;
            }
        }
    }
    let mut state = buffers();
    let Some(key) = state.find(address, end) else {
        return BufferHit::Miss;
    };
    let Some(entry) = state.map.get_mut(&key) else {
        return BufferHit::Found(None);
    };
    if entry.shadow.is_none() {
        let len = entry.end - key.0;
        let size = len.next_multiple_of(1 << 16);
        let big = cards() && (size >= card_limits().0 || card_all());
        if let Some(placed) = crate::port::place_for(key.0, len, false) {
            let shadow = Arc::new(Shadow::placed(placed, key.0, len, false));
            remember_placed(&shadow);
            entry.shadow = Some(shadow);
            return BufferHit::Found(entry.shadow.clone());
        }
        if !big && let Some(placed) = crate::inplace::place_for(key.0, len, false) {
            let shadow = Arc::new(Shadow::placed(placed, key.0, len, false));
            remember_placed(&shadow);
            entry.shadow = Some(shadow);
            return BufferHit::Found(entry.shadow.clone());
        }
        if wc_bar(len, entry.allow_uav)
            && is_write_combined(key.0, len)
            && let Some((buffer, data)) = wc_mapped_for(size)
        {
            crate::host::name(&buffer, || {
                format!("title buffer {:#x}+{len:#x} mapped on the card", key.0)
            });
            tracing::info!(
                start = format_args!("{:#x}", key.0),
                len,
                "a write-combined buffer's host copy is in card memory the CPU maps"
            );
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let mut shadow = Shadow::new(buffer, data, gpu, key.0, len);
            shadow.mapped = true;
            *shadow.wc.get_mut() = 2;
            entry.shadow = Some(Arc::new(shadow));
            return BufferHit::Found(entry.shadow.clone());
        }
        let admission = card_admission(size);
        if admission.is_err()
            && let Some(placed) = crate::inplace::place_fallback(key.0, len, false)
        {
            let shadow = Arc::new(Shadow::placed(placed, key.0, len, false));
            remember_placed(&shadow);
            entry.shadow = Some(shadow);
            return BufferHit::Found(entry.shadow.clone());
        }
        let Some((buffer, data, cpu)) = buffer_sides(size, card_for, &CARD_BYTES[0], false) else {
            return BufferHit::Found(None);
        };
        let card = cpu.map(|(staging, on_card)| {
            crate::host::name(&buffer, || format!("title buffer {:#x}+{len:#x} on the card", key.0));
            if let Some(cpu) = staging.shared() {
                crate::host::name(cpu, || format!("title buffer {:#x}+{len:#x}", key.0));
            }
            tracing::info!(start = format_args!("{:#x}", key.0), len, "a buffer's host copy is in the card's memory");
            if on_card {
                crate::cardledger::asked(&buffer, len);
            }
            Card {
                staging,
                before: std::sync::OnceLock::new(),
                before_lock: Mutex::new(()),
                dirty: Mutex::default(),
                sent: Mutex::default(),
                touched: Default::default(),
                me: std::sync::OnceLock::new(),
                nomirror: NoMirror::default(),
                size,
                arena: Arena::No,
                system: !on_card,
                paged: {
                    let paged = if on_card { None } else { crate::pagebuf::claim(&buffer) };
                    if paged.is_some() {
                        CARD_SYSTEM_BYTES.fetch_sub(size, Ordering::Relaxed);
                    }
                    paged
                },
                seen: crate::pagebuf::Seen::new(size),
                onepass: Default::default(),
            }
        });
        if card.is_none() { crate::host::name(&buffer, || format!("title buffer {:#x}+{len:#x}", key.0)); }
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        if len >= 16 << 20 {
            tracing::info!(
                start = format_args!("{:#x}", key.0),
                len,
                "large buffer copied to the host"
            );
        } else {
            tracing::debug!(
                start = format_args!("{:#x}", key.0),
                len,
                "buffer copied to the host"
            );
        }
        let mut shadow = Shadow::new(buffer, data, gpu, key.0, len);
        shadow.card = card;
        if shadow.card.as_ref().is_none_or(|c| c.paged.is_none())
            && crate::residency::class_of(&shadow.buffer) != crate::residency::HeapClass::DeviceLocal
        {
            shadow.fallback = (size, admission.err().unwrap_or(crate::residency::Fallback::AllocationFailed));
            crate::residency::fallback_add(shadow.fallback.0, shadow.fallback.1);
        }
        let shadow = Arc::new(shadow);
        if shadow.card.is_some() {
            carded(&shadow);
        }
        entry.shadow = Some(shadow);
    }
    BufferHit::Found(entry.shadow.clone())
}

const WINDOW: u64 = 4 << 20;

fn window() -> u64 {
    static GRID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *GRID.get_or_init(|| {
        let kb = std::env::var("LEILA_WINDOW_KB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        grid(kb)
    })
}

fn grid(kb: Option<u64>) -> u64 {
    match kb {
        Some(kb) if kb.is_power_of_two() && (64..=4096).contains(&kb) => kb << 10,
        _ => WINDOW,
    }
}

fn reach() -> u64 {
    static REACH: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *REACH.get_or_init(|| {
        let kb = std::env::var("LEILA_WINDOW_REACH_KB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        reach_of(kb)
    })
}

fn reach_of(kb: Option<u64>) -> u64 {
    match kb {
        Some(kb) if kb % 64 == 0 && kb <= 4096 => kb << 10,
        _ => 2 << 20,
    }
}

fn unsized_window(address: u64, reach: u64) -> (u64, u64) {
    (address & !(WINDOW - 1), WINDOW + reach)
}

fn named_window(address: u64, end: u64, unsized_ask: bool, grid: u64, reach: u64) -> (u64, u64) {
    let long = unsized_window(address, reach);
    if unsized_ask {
        return long;
    }
    let sized = window_of(address, end, grid);
    if sized == (long.0, WINDOW) { long } else { sized }
}

fn overlap(address: u64, len: u64, start: u64, bytes: u64) -> Option<(u64, u64)> {
    let from = address.max(start);
    let to = (address + len).min(start + bytes);
    (from < to).then(|| (from, to - from))
}

fn window_of(address: u64, end: u64, grid: u64) -> (u64, u64) {
    let start = address & !(grid - 1);
    (start, end.next_multiple_of(grid) - start)
}

fn tails() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WINDOW_TAILS").is_some_and(|v| v == "1"))
}

const TAIL_STEP: u64 = 256 << 10;

fn tail_of(address: u64, end: u64, reach: u64) -> (u64, u64) {
    let (cell, len) = window_of(address, end, WINDOW);
    let start = address & !(TAIL_STEP - 1);
    (start, cell + len + reach - start)
}

fn holder(windows: impl Iterator<Item = (u64, u64)>, address: u64, end: u64) -> Option<(u64, u64)> {
    windows
        .filter(|&(start, bytes)| start <= address && start + bytes >= end)
        .max_by_key(|&(start, bytes)| (bytes, std::cmp::Reverse(start)))
}

fn fine() -> bool {
    !grow() && (tails() || window() < WINDOW)
}

pub(crate) fn grow() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WINDOW_GROW").is_some_and(|v| v == "1"))
}

const GROW_STEP: u64 = TAIL_STEP;

static TAKEN_OVER: RwLock<BTreeMap<usize, Arc<Shadow>>> = RwLock::new(BTreeMap::new());
static TAKEN_OVER_N: AtomicU64 = AtomicU64::new(0);

pub(crate) static GROWN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn taken_over(buffer: &ID3D12Resource) -> bool {
    use windows::core::Interface;
    grow()
        && TAKEN_OVER_N.load(Ordering::Relaxed) > 0
        && TAKEN_OVER.read().unwrap_or_else(|e| e.into_inner()).contains_key(&(buffer.as_raw() as usize))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn copy_kind(buffer: &ID3D12Resource) -> usize {
    use windows::core::Interface;
    let raw = buffer.as_raw();
    let is = |s: &Shadow| s.buffer.as_raw() == raw;
    if TAKEN_OVER.read().unwrap_or_else(|e| e.into_inner()).values().any(|s| is(s)) {
        return 0;
    }
    if LOOSE.read().unwrap_or_else(|e| e.into_inner()).values().any(|s| is(s)) {
        return 1;
    }
    if EXACT.map.read().unwrap_or_else(|e| e.into_inner()).values().any(|(s, _)| is(s)) {
        return 2;
    }
    if buffers_read().map.values().any(|e| e.shadow.as_deref().is_some_and(is)) {
        return 3;
    }
    4
}

pub(crate) fn any_taken_over() -> bool {
    TAKEN_OVER_N.load(Ordering::Relaxed) > 0
}

fn let_go_taken_over() {
    if !any_taken_over() {
        return;
    }
    let gone: Vec<Arc<Shadow>> = {
        let mut map = TAKEN_OVER.write().unwrap_or_else(|e| e.into_inner());
        let free: Vec<usize> = map
            .iter()
            .filter(|(_, s)| Arc::strong_count(s) == 1 && crate::host::references(&s.buffer) == 1)
            .map(|(&key, _)| key)
            .collect();
        let gone: Vec<Arc<Shadow>> = free.into_iter().filter_map(|key| map.remove(&key)).collect();
        TAKEN_OVER_N.store(map.len() as u64, Ordering::Relaxed);
        gone
    };
    for shadow in gone {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
        crate::host::retire(shadow);
    }
}

pub(crate) fn taken_over_held() -> (u64, u64) {
    let map = TAKEN_OVER.read().unwrap_or_else(|e| e.into_inner());
    (map.len() as u64, map.values().map(|s| s.len).sum())
}

#[cfg(feature = "diagnostics")]
pub(crate) fn window_cover() -> u64 {
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    cover(loose.keys().copied())
}

#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
fn cover(windows: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut covered, mut reached) = (0, 0);
    for (start, bytes) in windows {
        let end = start + bytes;
        if end > reached {
            covered += end - start.max(reached);
            reached = end;
        }
    }
    covered
}

fn longest_tail(windows: impl Iterator<Item = (u64, u64)>, address: u64, end: u64, reach: u64) -> Option<(u64, u64)> {
    let (cell, len) = window_of(address, end, WINDOW);
    let step = address & !(TAIL_STEP - 1);
    windows
        .filter(|&(start, bytes)| start >= cell && start <= step && start + bytes == cell + len + reach)
        .min()
}

pub(crate) fn in_buffer(address: u64, len: u64) -> Option<(u64, u64)> {
    let end = address.checked_add(len)?;
    let state = buffers_read();
    let key = state.find(address, end)?;
    let entry = state.map.get(&key)?;
    Some((key.0, entry.end - key.0))
}

pub(crate) fn small_buffer_in(address: u64, len: u64, most: u64) -> bool {
    let state = buffers_read();
    state
        .map
        .range((address.saturating_sub(most), 0)..(address + len, 0))
        .any(|(key, entry)| entry.end > address && entry.end - key.0 <= most)
}

pub(crate) fn by_address(start: u64, len: u64) -> Option<Arc<Shadow>> {
    if crate::pagemap::on() {
        crate::pagemap::declare(start, len, crate::pagemap::RT_ARENA);
    }
    let host = host()?;
    if !cards() || !host.card_ready() {
        return None;
    }
    let room = host.video_memory().is_none_or(|[budget, used, ..]| crate::resource::card_copy_fits(budget, used, len));
    let (staging, data) = CardCpu::allocate(len)?;
    let on_card = if room && take_under(&ARENA_CARD_BYTES, len, arena_card_most()) {
        let made = host.uav_buffer(len);
        match &made {
            Some(buffer) => crate::cardledger::retag(buffer, crate::cardledger::Kind::RtArena),
            None => {
                ARENA_CARD_BYTES.fetch_sub(len, Ordering::Relaxed);
            }
        }
        made
    } else {
        None
    };
    let (buffer, arena) = match on_card {
        Some(buffer) => (buffer, Arena::OnCard),
        None => {
            let buffer = host.shared_buffer(len)?.0;
            crate::cardledger::shared_use(&buffer, crate::cardledger::Use::RtSpill);
            ARENA_SPILLED_BYTES.fetch_add(len, Ordering::Relaxed);
            (buffer, Arena::Spilled)
        }
    };
    if let Some(cpu) = staging.shared() { crate::host::name(cpu, || format!("title memory {start:#x}+{len:#x} by address, the CPU's side")); }
    crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} by address"));
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.changes_only.store(true, Ordering::Relaxed);
    shadow.card = Some(Card {
        staging,
        before: std::sync::OnceLock::new(),
        before_lock: Mutex::new(()),
        dirty: Mutex::default(),
        sent: Mutex::default(),
        touched: Default::default(),
        me: std::sync::OnceLock::new(),
        nomirror: NoMirror::default(),
        size: len,
        arena,
        system: false,
        paged: None,
        seen: None,
        onepass: Default::default(),
    });
    let shadow = Arc::new(shadow);
    carded(&shadow);
    Some(shadow)
}

static LOOSE: std::sync::RwLock<BTreeMap<(u64, u64), Arc<Shadow>>> = std::sync::RwLock::new(BTreeMap::new());

pub(crate) fn heap_used(shadow: &Shadow) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_HEAP_WINDOWS_USED").is_none_or(|v| v != "0")) || !shadow.window {
        return;
    }
    let now = crate::host::moment();
    let was = shadow.used.load(Ordering::Relaxed);
    if was != now {
        shadow.used.store(now, Ordering::Relaxed);
        if was >> 32 != now >> 32 {
            shadow.frames.fetch_add(1, Ordering::Relaxed);
        }
    }
    if count_asks() {
        shadow.asks.fetch_add(1, Ordering::Relaxed);
    }
}

fn loose(address: u64, end: u64, unsized_ask: bool, any: bool) -> Option<Arc<Shadow>> {
    let (cell, _) = window_of(address, end, WINDOW);
    let named = named_window(address, end, unsized_ask, window(), reach());
    let note = |shadow: &Shadow| {
        let now = crate::host::moment();
        let was = shadow.used.load(Ordering::Relaxed);
        if was != now {
            shadow.used.store(now, Ordering::Relaxed);
            if was >> 32 != now >> 32 {
                shadow.frames.fetch_add(1, Ordering::Relaxed);
            }
        }
        if shadow.asked[0].load(Ordering::Relaxed) > address {
            shadow.asked[0].fetch_min(address, Ordering::Relaxed);
        }
        if shadow.asked[1].load(Ordering::Relaxed) < end {
            shadow.asked[1].fetch_max(end, Ordering::Relaxed);
        }
        if unsized_ask {
            shadow.unsized_asks.fetch_add(1, Ordering::Relaxed);
        }
        if count_asks() {
            shadow.asks.fetch_add(1, Ordering::Relaxed);
        }
    };
    if grow() {
        return grown(address, end, unsized_ask, &note);
    }
    if !(unsized_ask && tails()) && !(any && fine() && !unsized_ask) {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(shadow) = map.get(&named) {
            note(shadow);
            return Some(shadow.clone());
        }
    }
    let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    let (start, len) = if unsized_ask && tails() {
        let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
        longest_tail(there, address, end, reach()).unwrap_or_else(|| tail_of(address, end, reach()))
    } else if any && (fine() || take_longer()) && !unsized_ask {
        let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
        let held = holder(there, address, end);
        if !fine()
            && let Some(held) = held
            && held != named
            && !map.contains_key(&named)
        {
            TAKEN[0].fetch_add(1, Ordering::Relaxed);
            TAKEN[1].fetch_add(named.1, Ordering::Relaxed);
        }
        held.unwrap_or(named)
    } else {
        named
    };
    if let Some(shadow) = map.get(&(start, len)) {
        note(shadow);
        return Some(shadow.clone());
    }
    let shadow = made_window(start, len)?;
    note(&shadow);
    map.insert((start, len), shadow.clone());
    Some(shadow)
}

fn made_window(start: u64, len: u64) -> Option<Arc<Shadow>> {
    if let Some(placed) = crate::port::place_for(start, len, true).or_else(|| crate::inplace::place_for(start, len, true)) {
        let shadow = Arc::new(Shadow::placed(placed, start, len, true));
        remember_placed(&shadow);
        return Some(shadow);
    }
    if let Some((buffer, data)) = window_mapped_for(len) {
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} mapped on the card"));
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, start, len);
        shadow.window = true;
        shadow.mapped = true;
        return Some(Arc::new(shadow));
    }
    let card_late_blocked = card_late() > 0 && !windows_own();
    let admission = if card_late_blocked { None } else { Some(window_admission(len)) };
    if admission.as_ref().is_some_and(|a| a.is_err())
        && let Some(placed) = crate::inplace::place_fallback(start, len, true)
    {
        let shadow = Arc::new(Shadow::placed(placed, start, len, true));
        remember_placed(&shadow);
        return Some(shadow);
    }
    let card_side: fn(u64) -> Option<CardSide> =
        |len| if card_late() > 0 && !windows_own() && !crate::pagebuf::two() { None } else { window_card_for(len) };
    let (buffer, data, cpu) = buffer_sides(len, card_side, &WINDOW_CARD_BYTES, true)?;
    let card = cpu.map(|(staging, on_card)| {
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} on the card"));
        if let Some(cpu) = staging.shared() {
            crate::host::name(cpu, || format!("title memory {start:#x}+{len:#x}"));
        }
        Card {
            staging,
            before: std::sync::OnceLock::new(),
            before_lock: Mutex::new(()),
            dirty: Mutex::default(),
            sent: Mutex::default(),
            touched: Default::default(),
            me: std::sync::OnceLock::new(),
            nomirror: NoMirror::default(),
            size: len,
            arena: Arena::No,
            system: !on_card,
            paged: {
                let paged = if on_card { None } else { crate::pagebuf::claim(&buffer) };
                if paged.as_ref().is_some_and(|p| !p.is_direct()) {
                    CARD_SYSTEM_BYTES.fetch_sub(len, Ordering::Relaxed);
                }
                paged
            },
            seen: crate::pagebuf::Seen::new(len),
            onepass: Default::default(),
        }
    });
    if let Some(card) = &card
        && card.paged.as_ref().is_some_and(|p| p.is_direct())
    {
        card.nomirror.off.store(true, Ordering::SeqCst);
    }
    if card.is_none() { crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}")); }
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::debug!(
        start = format_args!("{start:#x}"),
        len,
        "loose memory copied to the host"
    );
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.card = card;
    if let Some(admission) = admission
        && shadow.card.as_ref().is_none_or(|c| c.paged.is_none())
        && crate::residency::class_of(&shadow.buffer) != crate::residency::HeapClass::DeviceLocal
    {
        shadow.fallback = (len, admission.err().unwrap_or(crate::residency::Fallback::AllocationFailed));
        crate::residency::fallback_add(shadow.fallback.0, shadow.fallback.1);
    }
    let shadow = Arc::new(shadow);
    if shadow.card.is_some() {
        carded(&shadow);
    }
    Some(shadow)
}

fn grown_extent(address: u64, reach: u64, now: Option<(u64, u64)>) -> (u64, u64) {
    let (from, to) = (address & !(GROW_STEP - 1), reach.next_multiple_of(GROW_STEP));
    match now {
        Some((start, len)) => (from.min(start), to.max(start + len)),
        None => (from, to),
    }
}

fn holding_in<T: Clone>(map: &BTreeMap<(u64, u64), T>, cell: u64, address: u64, reach: u64) -> Option<T> {
    map.range((cell, 0)..=(address, u64::MAX))
        .rev()
        .find(|&(&(start, len), _)| start <= address && start + len >= reach)
        .map(|(_, window)| window.clone())
}

fn chained<T>(before: &[std::sync::Weak<T>], old: &Arc<T>) -> Vec<std::sync::Weak<T>> {
    let mut chain = before.to_vec();
    chain.retain(|w| w.strong_count() > 0);
    chain.push(Arc::downgrade(old));
    chain
}

fn grow_reach_in(cell: u64, end: u64, unsized_ask: bool, reach: u64, buffer: Option<(u64, u64)>) -> u64 {
    if !unsized_ask {
        return end;
    }
    let full = cell + WINDOW + reach;
    let to = buffer.map_or(full, |(start, bytes)| start.saturating_add(bytes).min(full));
    end.max(to)
}

fn buffer_end() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WINDOW_BUFFER_END").is_some_and(|v| v == "1"))
}

fn grown(address: u64, end: u64, unsized_ask: bool, note: &dyn Fn(&Shadow)) -> Option<Arc<Shadow>> {
    let (cell, _) = window_of(address, end, WINDOW);
    let buffer = (unsized_ask && buffer_end()).then(|| in_buffer(address, 1)).flatten();
    let reach = grow_reach_in(cell, end, unsized_ask, reach(), buffer);
    if let Some(shadow) = holding_in(&LOOSE.read().unwrap_or_else(|e| e.into_inner()), cell, address, reach) {
        note(&shadow);
        return Some(shadow);
    }
    let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    if let Some(shadow) = holding_in(&map, cell, address, reach) {
        note(&shadow);
        return Some(shadow);
    }
    let now = map.range((cell, 0)..(cell + WINDOW, 0)).next().map(|(&key, shadow)| (key, shadow.clone()));
    let (from, to) = grown_extent(address, reach, now.as_ref().map(|(key, _)| *key));
    let shadow = made_window(from, to - from)?;
    if let Some((key, old)) = now {
        use windows::core::Interface;
        map.remove(&key);
        let before = chained(&old.before_me.lock().unwrap_or_else(|e| e.into_inner()), &old);
        *shadow.before_me.lock().unwrap_or_else(|e| e.into_inner()) = before;
        if !old.taken_over.swap(true, Ordering::Relaxed) {
            let mut taken = TAKEN_OVER.write().unwrap_or_else(|e| e.into_inner());
            taken.insert(old.buffer.as_raw() as usize, old.clone());
            TAKEN_OVER_N.store(taken.len() as u64, Ordering::Relaxed);
        }
        shadow.asked[0].fetch_min(old.asked[0].load(Ordering::Relaxed), Ordering::Relaxed);
        shadow.asked[1].fetch_max(old.asked[1].load(Ordering::Relaxed), Ordering::Relaxed);
        shadow.unsized_asks.fetch_add(old.unsized_asks.load(Ordering::Relaxed), Ordering::Relaxed);
        GROWN[0].fetch_add(1, Ordering::Relaxed);
    }
    note(&shadow);
    map.insert((from, to - from), shadow.clone());
    Some(shadow)
}

const EXACT_MIN_ALLOC: u64 = 64 << 10;
const EXACT_MOST: u64 = 64 << 20;
const EXACT_MANY: usize = 256;
const EXACT_IDLE_FRAMES: u64 = 2;
const EXACT_QUARANTINE_FRAMES: u64 = 2;

fn exact_bucket(len: u64) -> u64 {
    len.max(EXACT_MIN_ALLOC).next_power_of_two().min(EXACT_MOST)
}

#[cfg(test)]
pub(crate) fn exact_alloc_size(len: u64) -> u64 {
    if exact_pool_limit() > 0 {
        exact_bucket(len)
    } else {
        len.next_multiple_of(256)
    }
}

fn exact_pool_limit_from(small_ram: bool, limited_ram: bool, override_mb: Option<u64>) -> u64 {
    match override_mb {
        Some(mb) => mb.saturating_mul(1 << 20),
        None if small_ram => 64 << 20,
        None if limited_ram => 256 << 20,
        None => 320 << 20,
    }
}

fn exact_pool_limit() -> u64 {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let asked = std::env::var("LEILA_EXACT_POOL_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok());
        exact_pool_limit_from(crate::residency::small_host_ram(), crate::residency::limited_host_ram(), asked)
    })
}

struct Quarantined<B> {
    evicted_frame: u64,
    retired_sub: u64,
    bucket: u64,
    item: B,
}

struct ExactPool<B> {
    quarantine: std::collections::VecDeque<Quarantined<B>>,
    ready: BTreeMap<u64, Vec<B>>,
    bytes: u64,
}

impl<B> ExactPool<B> {
    const fn new() -> Self {
        Self {
            quarantine: std::collections::VecDeque::new(),
            ready: BTreeMap::new(),
            bytes: 0,
        }
    }

    fn graduate(&mut self, now_frame: u64, finished_sub: u64) {
        while let Some(front) = self.quarantine.front() {
            if now_frame < front.evicted_frame.saturating_add(EXACT_QUARANTINE_FRAMES)
                || finished_sub < front.retired_sub
            {
                break;
            }
            if let Some(done) = self.quarantine.pop_front() {
                self.ready.entry(done.bucket).or_default().push(done.item);
            }
        }
    }

    fn push_quarantine(
        &mut self,
        evicted_frame: u64,
        retired_sub: u64,
        bucket: u64,
        item: B,
        limit: u64,
    ) -> Result<(), B> {
        if self.bytes.saturating_add(bucket) > limit {
            return Err(item);
        }
        self.bytes += bucket;
        self.quarantine.push_back(Quarantined {
            evicted_frame,
            retired_sub,
            bucket,
            item,
        });
        Ok(())
    }

    fn push_ready(&mut self, bucket: u64, item: B, limit: u64) -> Result<(), B> {
        if self.bytes.saturating_add(bucket) > limit {
            return Err(item);
        }
        self.bytes += bucket;
        self.ready.entry(bucket).or_default().push(item);
        Ok(())
    }

    fn pop_ready(&mut self, bucket: u64, now_frame: u64, finished_sub: u64) -> Option<B> {
        self.graduate(now_frame, finished_sub);
        let item = self.ready.get_mut(&bucket).and_then(Vec::pop)?;
        self.bytes = self.bytes.saturating_sub(bucket);
        Some(item)
    }

    fn drain_ready(&mut self) -> Vec<B> {
        let mut drained = Vec::new();
        for (bucket, items) in std::mem::take(&mut self.ready) {
            self.bytes = self.bytes.saturating_sub(bucket.saturating_mul(items.len() as u64));
            drained.extend(items);
        }
        drained
    }

    fn quarantined_count(&self) -> usize {
        self.quarantine.len()
    }
}

struct RecycledBuffer {
    buffer: ID3D12Resource,
    data: usize,
    dirty_len: u64,
}

struct PruneGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for PruneGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
struct ExactPolicy {
    many: usize,
    pool_limit: u64,
    count_global: bool,
}

struct ExactStore {
    map: RwLock<BTreeMap<(u64, u64), (Arc<Shadow>, AtomicU64)>>,
    pool: Mutex<ExactPool<RecycledBuffer>>,
    count: std::sync::atomic::AtomicUsize,
    tick: AtomicU64,
    next_prune: AtomicU64,
    pruning: std::sync::atomic::AtomicBool,
    stats: [AtomicU64; 3],
}

impl ExactStore {
    const fn new() -> Self {
        Self {
            map: RwLock::new(BTreeMap::new()),
            pool: Mutex::new(ExactPool::new()),
            count: std::sync::atomic::AtomicUsize::new(0),
            tick: AtomicU64::new(0),
            next_prune: AtomicU64::new(0),
            pruning: std::sync::atomic::AtomicBool::new(false),
            stats: [const { AtomicU64::new(0) }; 3],
        }
    }

    fn maybe_prune(
        &self,
        now_tick: u64,
        now_frame: u64,
        policy: ExactPolicy,
        sample_retired: impl FnOnce() -> u64,
    ) {
        if self.count.load(Ordering::Relaxed) < policy.many
            || now_tick < self.next_prune.load(Ordering::Relaxed)
            || self
                .pruning
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let _guard = PruneGuard(&self.pruning);
        let dead: Vec<Arc<Shadow>> = {
            let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
            if map.len() < policy.many {
                self.count.store(map.len(), Ordering::Relaxed);
                return;
            }
            let keys: Vec<(u64, u64)> = map
                .iter()
                .filter_map(|(&key, (shadow, last_frame))| {
                    let idle = now_frame
                        >= last_frame.load(Ordering::Relaxed).saturating_add(EXACT_IDLE_FRAMES);
                    (idle
                        && Arc::strong_count(shadow) == 1
                        && crate::host::references(&shadow.buffer) == 1)
                        .then_some(key)
                })
                .collect();
            let mut removed = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some((shadow, _)) = map.remove(&key) {
                    removed.push(shadow);
                }
            }
            let remaining = map.len();
            self.count.store(remaining, Ordering::Relaxed);
            let step = (remaining as u64 / 2).max(policy.many as u64);
            self.next_prune.store(now_tick.saturating_add(step), Ordering::Relaxed);
            removed
        };
        if dead.is_empty() {
            return;
        }
        let retired_sub = sample_retired();
        let mut to_retire: Vec<Arc<Shadow>> = Vec::new();
        if policy.pool_limit > 0 {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            for shadow in dead {
                let bucket = exact_bucket(shadow.len);
                let dirty_len = shadow.len.next_multiple_of(256).min(bucket);
                if pool.bytes.saturating_add(bucket) <= policy.pool_limit {
                    let recycled = RecycledBuffer {
                        buffer: shadow.buffer.clone(),
                        data: shadow.data as usize,
                        dirty_len,
                    };
                    drop(shadow);
                    let _ = pool.push_quarantine(
                        now_frame,
                        retired_sub,
                        bucket,
                        recycled,
                        policy.pool_limit,
                    );
                } else {
                    to_retire.push(shadow);
                }
            }
        } else {
            to_retire = dead;
        }
        for shadow in to_retire {
            crate::host::retire(shadow);
        }
    }

    fn get_or_create(
        &self,
        address: u64,
        len: u64,
        now_frame: u64,
        policy: ExactPolicy,
        sample_retired: impl FnOnce() -> u64,
        finished_sub: impl FnOnce() -> u64,
    ) -> Option<Arc<Shadow>> {
        if len == 0 || len > EXACT_MOST || !address.is_multiple_of(4) {
            return None;
        }
        self.stats[0].fetch_add(1, Ordering::Relaxed);

        {
            let map = self.map.read().unwrap_or_else(|e| e.into_inner());
            if let Some((shadow, last_frame)) = map.get(&(address, len)) {
                last_frame.store(now_frame, Ordering::Relaxed);
                shadow.used.store(crate::host::moment(), Ordering::Relaxed);
                return Some(shadow.clone());
            }
        }

        let alloc_size = if policy.pool_limit > 0 {
            exact_bucket(len)
        } else {
            len.next_multiple_of(256)
        };
        let now_tick = self.tick.fetch_add(1, Ordering::Relaxed) + 1;
        self.maybe_prune(now_tick, now_frame, policy, sample_retired);

        let pooled = if policy.pool_limit > 0 {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            pool.pop_ready(alloc_size, now_frame, finished_sub())
        } else {
            None
        };

        let (shadow, from_pool) = if let Some(recycled) = pooled {
            let data = recycled.data as *mut u8;
            if recycled.dirty_len > 0 {
                let clear = (recycled.dirty_len as usize).min(alloc_size as usize);
                unsafe { std::ptr::write_bytes(data, 0, clear) };
            }
            crate::host::name(&recycled.buffer, || format!("title view {address:#x}+{len:#x}"));
            let gpu = unsafe { recycled.buffer.GetGPUVirtualAddress() };
            (Arc::new(Shadow::new(recycled.buffer, data, gpu, address, len)), true)
        } else {
            let (buffer, data) = host()?.shared_buffer(alloc_size)?;
            crate::cardledger::shared_use(&buffer, crate::cardledger::Use::TitleView);
            crate::host::name(&buffer, || format!("title view {address:#x}+{len:#x}"));
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            (Arc::new(Shadow::new(buffer, data, gpu, address, len)), false)
        };

        let mut lost_race: Option<Arc<Shadow>> = None;
        let out = {
            let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
            if let Some((existing, last_frame)) = map.get(&(address, len)) {
                last_frame.store(now_frame, Ordering::Relaxed);
                existing.used.store(crate::host::moment(), Ordering::Relaxed);
                lost_race = Some(shadow);
                existing.clone()
            } else {
                map.insert((address, len), (shadow.clone(), AtomicU64::new(now_frame)));
                self.count.store(map.len(), Ordering::Relaxed);
                if from_pool {
                    self.stats[2].fetch_add(1, Ordering::Relaxed);
                } else {
                    self.stats[1].fetch_add(1, Ordering::Relaxed);
                    if policy.count_global {
                        OWN_MADE.fetch_add(1, Ordering::Relaxed);
                    }
                }
                shadow
            }
        };

        if let Some(unused) = lost_race {
            if policy.pool_limit > 0 {
                let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                if pool.bytes.saturating_add(alloc_size) <= policy.pool_limit {
                    let recycled = RecycledBuffer {
                        buffer: unused.buffer.clone(),
                        data: unused.data as usize,
                        dirty_len: 0,
                    };
                    drop(unused);
                    let _ = pool.push_ready(alloc_size, recycled, policy.pool_limit);
                } else {
                    drop(pool);
                    drop(unused);
                }
            } else {
                drop(unused);
            }
        }

        Some(out)
    }

    fn trim(&self, now_frame: u64, finished_sub: u64, pressured: bool) {
        let drained = {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            pool.graduate(now_frame, finished_sub);
            if pressured {
                pool.drain_ready()
            } else {
                Vec::new()
            }
        };
        drop(drained);
    }

    fn snapshot(&self) -> (usize, usize, u64) {
        let kept = self.count.load(Ordering::Relaxed);
        let pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        (kept, pool.quarantined_count(), pool.bytes)
    }
}

static EXACT: ExactStore = ExactStore::new();

fn trim_exact_pool(pressured: bool) {
    let (_, finished_sub) = crate::host::submissions();
    EXACT.trim(crate::frame::current(), finished_sub, pressured);
}

pub(crate) fn exact(address: u64, len: u64) -> Option<Arc<Shadow>> {
    EXACT.get_or_create(
        address,
        len,
        crate::frame::current(),
        ExactPolicy {
            many: EXACT_MANY,
            pool_limit: exact_pool_limit(),
            count_global: true,
        },
        || {
            let (started, _) = crate::host::submissions();
            started.saturating_add(crate::queue::queued())
        },
        || crate::host::submissions().1,
    )
}

pub(crate) static OWN_MADE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn exact_line(frames: f64) {
    let [asked, made, reused] = [0, 1, 2].map(|i| EXACT.stats[i].swap(0, Ordering::Relaxed));
    if asked == 0 {
        return;
    }
    let (kept, quarantined, pooled_bytes) = EXACT.snapshot();
    tracing::info!(
        "buffer views off their copy's elements (they were refused and read zeros; LEILA_VIEW_BYTES=0 refuses them again): \
         {:.1} asked for per frame, {:.1} new + {:.1} recycled copies per frame, {kept} kept ({quarantined} quarantined, {} MiB pooled)",
        asked as f64 / frames,
        made as f64 / frames,
        reused as f64 / frames,
        pooled_bytes >> 20,
    );
}

#[cfg(test)]
mod write_combined_tests {
    use super::{is_write_combined, title_memory_write_combined, wc_bar_allowed, write_combined_freed};

    #[test]
    fn bar_obeys_write_back_policy_unless_legacy_mode_is_selected() {
        let min = 1 << 20;
        assert!(!wc_bar_allowed(None, Some(min), min));
        assert!(!wc_bar_allowed(Some("0"), Some(min), min));
        assert!(!wc_bar_allowed(Some("1"), None, min));
        assert!(!wc_bar_allowed(Some("1"), Some(min), min - 1));
        assert!(wc_bar_allowed(Some("1"), Some(min), min));
        assert!(wc_bar_allowed(Some("1"), Some(0), 4));
        assert!(wc_bar_allowed(Some("2"), None, 4));
        assert!(wc_bar_allowed(Some("2"), Some(min), 4));
        assert!(super::wc_bar_allowed_with_uav(Some("3"), Some(min), 4, false));
        assert!(!super::wc_bar_allowed_with_uav(Some("3"), Some(min), 4, true));
        assert!(super::wc_bar_allowed_with_uav(Some("smart"), Some(min), min, true));
        assert!(super::wc_bar_allowed_with_uav(Some("smart"), None, 4, false));
    }

    #[test]
    fn write_combined_regions() {
        let base = 0x7f00_0000_0000usize;
        title_memory_write_combined(base, 0x100_0000);
        assert!(is_write_combined(base as u64, 0x1000));
        assert!(is_write_combined(base as u64 + 0xff_f000, 0x1000));
        assert!(
            !is_write_combined(base as u64 + 0xff_f000, 0x2000),
            "past its end"
        );
        assert!(
            !is_write_combined(base as u64 - 0x1000, 0x2000),
            "before its start"
        );
        write_combined_freed(base + 0x10_0000, 0x1000);
        assert!(
            !is_write_combined(base as u64, 0x1000),
            "part of it decommitted"
        );
        let other = base + 0x1000_0000;
        title_memory_write_combined(other, 0x10_0000);
        write_combined_freed(other, 0);
        assert!(
            !is_write_combined(other as u64, 0x1000),
            "the allocation released"
        );
    }
}

#[cfg(test)]
mod gpu_readonly_tests {
    use super::{
        gpu_readonly_freed, overlaps_gpu_readonly, title_memory_gpu_readonly, title_memory_gpu_writable,
        writable_subranges,
    };

    #[test]
    fn clips_gpu_readonly_prefix_and_keeps_writable_suffix() {
        let base = 0x7e10_0000_0000usize;
        let ro_len = 0x0100_0000usize;
        let rw_len = 0x09e0_0000usize;
        let total = (ro_len + rw_len) as u64;

        title_memory_gpu_readonly(base, ro_len);
        title_memory_gpu_writable(base + ro_len, rw_len);

        assert_eq!(
            writable_subranges(base as u64, total),
            Some(vec![((base + ro_len) as u64, base as u64 + total)])
        );
        assert!(overlaps_gpu_readonly(base as u64, 0x1000));
        assert!(overlaps_gpu_readonly((base + ro_len - 0x1000) as u64, 0x2000));
        assert!(!overlaps_gpu_readonly((base + ro_len) as u64, 0x1000));
        assert_eq!(writable_subranges((base + ro_len) as u64, rw_len as u64), None);

        gpu_readonly_freed(base, ro_len + rw_len);
        assert_eq!(writable_subranges(base as u64, total), None);
    }

    #[test]
    fn splits_middle_hole_suffix_and_whole_ro() {
        let base = 0x7e20_0000_0000usize;
        title_memory_gpu_readonly(base + 0x2_0000, 0x3_0000);

        assert_eq!(writable_subranges((base + 0x2_0000) as u64, 0x3_0000), Some(vec![]));
        assert_eq!(writable_subranges((base + 0x3_0000) as u64, 0x1_0000), Some(vec![]));

        assert_eq!(
            writable_subranges(base as u64, 0x8_0000),
            Some(vec![
                (base as u64, (base + 0x2_0000) as u64),
                ((base + 0x5_0000) as u64, (base + 0x8_0000) as u64),
            ])
        );

        assert_eq!(
            writable_subranges(base as u64, 0x4_0000),
            Some(vec![(base as u64, (base + 0x2_0000) as u64)])
        );

        assert_eq!(writable_subranges(base as u64, 0x2_0000), None);
        assert_eq!(writable_subranges((base + 0x5_0000) as u64, 0x3_0000), None);

        gpu_readonly_freed(base + 0x2_0000, 0);
        assert!(!overlaps_gpu_readonly((base + 0x2_0000) as u64, 0x3_0000));
    }

    #[test]
    fn merges_and_splits_gpu_readonly_intervals() {
        let base = 0x7e30_0000_0000usize;
        title_memory_gpu_readonly(base, 0x2_0000);
        title_memory_gpu_readonly(base + 0x2_0000, 0x2_0000);
        title_memory_gpu_readonly(base + 0x3_0000, 0x3_0000);

        assert_eq!(writable_subranges(base as u64, 0x6_0000), Some(vec![]));

        title_memory_gpu_writable(base + 0x2_0000, 0x2_0000);
        assert_eq!(
            writable_subranges(base as u64, 0x6_0000),
            Some(vec![((base + 0x2_0000) as u64, (base + 0x4_0000) as u64)])
        );
        assert!(overlaps_gpu_readonly(base as u64, 0x1_0000));
        assert!(!overlaps_gpu_readonly((base + 0x2_0000) as u64, 0x2_0000));
        assert!(overlaps_gpu_readonly((base + 0x5_0000) as u64, 0x1_0000));

        gpu_readonly_freed(base, 0x6_0000);
        assert!(!overlaps_gpu_readonly(base as u64, 0x6_0000));
    }

    #[test]
    fn zero_length_release_clears_readonly_range_inside_reservation() {
        use crate::memcalls::sys::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let total = 0x4_0000usize;
        let base_ptr = unsafe { VirtualAlloc(std::ptr::null(), total, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!base_ptr.is_null());
        let base = base_ptr as usize;
        let inner = base + 0x1_0000;
        let committed = unsafe { VirtualAlloc(inner as *const _, 0x1_0000, MEM_COMMIT, PAGE_READWRITE) };
        assert!(!committed.is_null());

        let other_ptr = unsafe { VirtualAlloc(std::ptr::null(), 0x2_0000, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!other_ptr.is_null());
        let other = other_ptr as usize;

        title_memory_gpu_readonly(inner, 0x3_0000);
        title_memory_gpu_writable(base + 0x2_0000, 0x1_0000);
        title_memory_gpu_readonly(other, 0x1_0000);

        assert_eq!(writable_subranges(inner as u64, 0x1_0000), Some(vec![]));
        assert_eq!(writable_subranges((base + 0x3_0000) as u64, 0x1_0000), Some(vec![]));
        assert_eq!(writable_subranges(other as u64, 0x1_0000), Some(vec![]));

        crate::watch::title_memory_freed(base, 0);
        assert_ne!(unsafe { VirtualFree(base_ptr, 0, MEM_RELEASE) }, 0);

        assert_eq!(
            writable_subranges(inner as u64, 0x1_0000),
            None,
            "interior RO range must be cleared on zero-length release"
        );
        assert_eq!(
            writable_subranges((base + 0x3_0000) as u64, 0x1_0000),
            None,
            "split RO tail inside reservation must be cleared on zero-length release"
        );
        assert_eq!(
            writable_subranges(other as u64, 0x1_0000),
            Some(vec![]),
            "unrelated reservation must remain tracked"
        );

        crate::watch::title_memory_freed(other, 0);
        assert_ne!(unsafe { VirtualFree(other_ptr, 0, MEM_RELEASE) }, 0);
        assert_eq!(writable_subranges(other as u64, 0x1_0000), None);
    }
}

#[cfg(test)]
mod window_tests {
    use super::{
        GROW_STEP, WINDOW, chained, cover, default_card_limits_mb, grid, grow_reach_in, grown_extent, holder, holding_in,
        longest_tail, named_window, overlap, reach_of, resolve_card_limits, tail_of, trim, unsized_window,
        window_of,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Weak};

    #[test]
    fn grown_windows_hold_the_asks_and_what_was_there() {
        let cell = 0xd_1200_0000u64;
        assert_eq!(GROW_STEP, 256 << 10);
        assert_eq!(grown_extent(cell + 0x5_1000, cell + 0x5_2000, None), (cell + 0x4_0000, cell + 0x8_0000));
        let now = Some((cell + 0x4_0000, 0x4_0000));
        assert_eq!(grown_extent(cell + 0x1_0000, cell + 0x1_0100, now), (cell, cell + 0x8_0000));
        assert_eq!(grown_extent(cell + 0x30_0000, cell + WINDOW, now), (cell + 0x4_0000, cell + WINDOW));
        assert_eq!(grown_extent(cell + 0x3f_0000, cell + WINDOW + 0x100, None), (cell + 0x3c_0000, cell + WINDOW + GROW_STEP));
    }

    #[test]
    fn a_window_of_the_cell_below_does_not_hold_the_ask() {
        let cell = 0xd_1200_0000u64;
        let map = BTreeMap::from([((cell - 0x4_0000, 0xc_0000), 1u32)]);
        assert_eq!(holding_in(&map, cell, cell + 0x1_0000, cell + 0x2_0000), None);
    }

    #[test]
    fn the_cells_window_holds_an_ask_only_up_to_its_end() {
        let cell = 0xd_1200_0000u64;
        let map = BTreeMap::from([((cell + 0x4_0000, 0x4_0000), 2u32)]);
        assert_eq!(holding_in(&map, cell, cell + 0x5_0000, cell + 0x6_0000), Some(2));
        assert_eq!(holding_in(&map, cell, cell + 0x4_0000, cell + 0x8_0000), Some(2));
        assert_eq!(holding_in(&map, cell, cell + 0x7_0000, cell + 0x8_0001), None);
        assert_eq!(holding_in(&map, cell, cell + 0x3_0000, cell + 0x5_0000), None);
    }

    #[test]
    fn a_window_past_the_cells_end_holds_an_ask_without_a_length() {
        let cell = 0xd_1200_0000u64;
        let map = BTreeMap::from([((cell + 0x3c_0000, 0x8_0000), 3u32)]);
        assert_eq!(holding_in(&map, cell, cell + 0x3d_0000, cell + WINDOW), Some(3));
    }

    #[test]
    fn each_grown_window_holds_the_one_before() {
        let cell = 0xd_1200_0000u64;
        let bytes = |(from, to): (u64, u64)| (from, to - from);
        let holds = |(from, to): (u64, u64), (start, len): (u64, u64)| from <= start && to >= start + len;
        let first = grown_extent(cell + 0x11_0000, cell + 0x12_0000, None);
        assert_eq!(first, (cell + 0x10_0000, cell + 0x14_0000));
        let second = grown_extent(cell + 0x21_0000, cell + 0x22_0000, Some(bytes(first)));
        assert_eq!(second, (cell + 0x10_0000, cell + 0x24_0000));
        assert!(holds(second, bytes(first)));
        let third = grown_extent(cell + 0x5_0000, cell + 0x6_0000, Some(bytes(second)));
        assert_eq!(third, (cell + 0x4_0000, cell + 0x24_0000));
        assert!(holds(third, bytes(second)));
        assert!(holds(third, bytes(first)));
    }

    #[test]
    fn a_grown_window_for_an_ask_without_a_length_holds_the_reach() {
        let cell = 0xd_1200_0000u64;
        let reach = 2 << 20;
        let ask = cell + 0x3e_0000;
        let to = grow_reach_in(cell, ask + 1, true, reach, None);
        assert_eq!(to, cell + WINDOW + reach);
        let (from, end) = grown_extent(ask, to, None);
        let (start, bytes) = unsized_window(ask, reach);
        assert!(from >= start && end == start + bytes, "{from:#x}..{end:#x}");
        assert_eq!(grow_reach_in(cell, ask + 1, true, 0, None), cell + WINDOW);
        assert_eq!(grow_reach_in(cell, ask + 0x100, false, reach, None), ask + 0x100);
        assert_eq!(grow_reach_in(cell, ask + 1, true, reach, Some((ask - 0x100, 0x1_0000))), ask - 0x100 + 0x1_0000);
        assert_eq!(grow_reach_in(cell, ask + 1, true, reach, Some((cell, 64 << 20))), cell + WINDOW + reach);
        assert_eq!(grow_reach_in(cell, ask + 0x2_0000, true, reach, Some((ask, 0x1000))), ask + 0x2_0000);
        assert_eq!(grow_reach_in(cell, ask + 1, true, reach, None), cell + WINDOW + reach);
    }

    #[test]
    fn overlap_is_the_part_both_ranges_have() {
        let part = |address, len| overlap(address, len, 0x1000, 0x2000);
        assert_eq!(part(0x1800, 0x800), Some((0x1800, 0x800)), "inside");
        assert_eq!(part(0x800, 0x1000), Some((0x1000, 0x800)), "across its start");
        assert_eq!(part(0x2800, 0x1000), Some((0x2800, 0x800)), "across its end");
        assert_eq!(part(0x5000, 0x1000), None, "apart");
        assert_eq!(part(0, 0x800), None, "apart, below");
        assert_eq!(part(0, 0x1000), None, "touching its start");
        assert_eq!(part(0x3000, 0x1000), None, "touching its end");
    }

    #[test]
    fn a_chain_drops_the_windows_gone_and_ends_with_the_old_one() {
        let (held, gone, old) = (Arc::new(1u32), Arc::new(2u32), Arc::new(3u32));
        let before = vec![Arc::downgrade(&gone), Arc::downgrade(&held)];
        drop(gone);
        let chain = chained(&before, &old);
        let values: Vec<u32> = chain.iter().filter_map(Weak::upgrade).map(|v| *v).collect();
        assert_eq!(values, [1, 3]);
        assert_eq!(chain.len(), 2);
        assert_eq!(before.len(), 2);
        assert!(before[0].upgrade().is_none());
        assert!(Weak::ptr_eq(&before[1], &Arc::downgrade(&held)));
        assert_eq!(Arc::strong_count(&old), 1);
    }

    #[test]
    fn a_chain_of_three_keeps_their_order() {
        let (first, second, third) = (Arc::new(1u32), Arc::new(2u32), Arc::new(3u32));
        let of_second = chained(&[], &first);
        let of_third = chained(&of_second, &second);
        let of_fourth = chained(&of_third, &third);
        let values: Vec<u32> = of_fourth.iter().filter_map(Weak::upgrade).map(|v| *v).collect();
        assert_eq!(values, [1, 2, 3]);
        assert_eq!((of_second.len(), of_third.len()), (1, 2));
    }

    #[test]
    fn small_card_copy_burst_can_displace_a_large_buffer() {
        use super::{AtomicU64, card_copy_size_allowed, reserve_card_copy_bytes};
        const MIB: u64 = 1 << 20;
        const LARGE: u64 = 64 * MIB;
        let (default_min, limit) = resolve_card_limits(Some(7189 * MIB), None, None);
        let run = |minimum| {
            let bytes = AtomicU64::new(0);
            let admit = |size| {
                card_copy_size_allowed(size, minimum) && reserve_card_copy_bytes(&bytes, size, limit)
            };
            let small_copies = (0..1536).filter(|_| admit(MIB)).count();
            let large_admitted = admit(LARGE);
            (small_copies, large_admitted, bytes.into_inner())
        };

        assert_eq!(run(64 << 10), (1294, false, 1294 * MIB));
        assert_eq!(run(16 * MIB), (0, true, LARGE));
        assert_eq!(default_min, 512 << 10);
        assert_eq!(run(default_min), (1294, false, 1294 * MIB));
    }

    #[test]
    fn card_limits_scale_with_local_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;

        assert_eq!(default_card_limits_mb(None), (16, 512));
        assert_eq!(default_card_limits_mb(Some(2 * GIB)), (0, 512));
        assert_eq!(default_card_limits_mb(Some(8 * GIB)), (0, 1474));
        assert_eq!(default_card_limits_mb(Some(11229 * MIB)), (0, 2021));
        assert_eq!(default_card_limits_mb(Some(12 * GIB)), (0, 2048));

        assert_eq!(default_card_limits_mb(Some(13 * GIB)), (1, 2048));
        assert_eq!(default_card_limits_mb(Some(14 * GIB)), (1, 2048));
        assert_eq!(default_card_limits_mb(Some(15 * GIB)), (1, 2048));
        assert_eq!(default_card_limits_mb(Some(16 * GIB)), (1, 2048));

        assert_eq!(default_card_limits_mb(Some(20 * GIB)), (1, 5120));
        assert_eq!(default_card_limits_mb(Some(24 * GIB)), (1, 6144));
        assert_eq!(default_card_limits_mb(Some(32 * GIB)), (1, 8192));
        assert_eq!(default_card_limits_mb(Some(48 * GIB)), (1, 8192));

        assert_eq!(resolve_card_limits(Some(32 * GIB), Some(8), Some(4096)), (8 * MIB, 4096 * MIB));
        assert_eq!(resolve_card_limits(Some(12 * GIB), Some(0), Some(1024)), (512 << 10, 1024 * MIB));
        assert_eq!(resolve_card_limits(None, Some(u64::MAX), Some(u64::MAX)), (u64::MAX, u64::MAX));
        assert_eq!(resolve_card_limits(None, None, None), (16 * MIB, 512 * MIB));
    }

    #[test]
    fn card_limits_follow_a_capped_budget() {
        const MIB: u64 = 1 << 20;
        assert_eq!(resolve_card_limits(Some(4096 * MIB), None, None), (512 << 10, 737 * MIB));
        assert_eq!(resolve_card_limits(Some(6000 * MIB), None, None), (512 << 10, 1080 * MIB));
        assert_eq!(resolve_card_limits(Some(8192 * MIB), None, None), (512 << 10, 1474 * MIB));
        assert_eq!(resolve_card_limits(Some(10500 * MIB), None, None), (512 << 10, 1890 * MIB));
        assert_eq!(resolve_card_limits(Some(14779 * MIB), None, None), (MIB, 2048 * MIB));
    }

    #[test]
    fn card_copies_stop_at_the_texture_queue_line() {
        use super::{AtomicU64, Ordering, card_copy_line, card_room_kept_of, reserve_card_copy_bytes};
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        let budget = 14_779 * MIB;
        let line = budget / 100 * 80;
        let (_, most) = resolve_card_limits(Some(budget), None, None);
        assert_eq!(most, 2048 * MIB);
        assert_eq!(card_copy_line(budget, 97, line), line);
        assert_eq!(card_copy_line(budget, 97, budget), budget / 100 * 97);
        assert_eq!(card_copy_line(budget, 80, budget), budget / 100 * 80);
        assert_eq!(card_copy_line(budget, 80, budget / 100 * 70), budget / 100 * 70);

        let kept = card_room_kept_of(most, 0, 0);
        assert_eq!(kept, GIB);
        let fill = |copy_line: u64| {
            let (held, twins) = (AtomicU64::new(0), AtomicU64::new(0));
            let mut used = line - kept;
            while used + MIB <= copy_line
                && reserve_card_copy_bytes(&held, MIB, most - twins.load(Ordering::Relaxed))
            {
                twins.fetch_add(super::card_before_bytes(MIB), Ordering::Relaxed);
                used += MIB + super::card_before_bytes(MIB);
            }
            (used, held.into_inner(), twins.into_inner())
        };
        let (used, held, twins) = fill(card_copy_line(budget, 97, line));
        assert!(used <= line);
        assert!(line - used < MIB + super::card_before_bytes(MIB));
        assert_eq!(held + twins, used - (line - kept));
        let (used, held, twins) = fill(budget / 100 * 97);
        assert!(used > line + GIB - MIB, "{} MiB past the line", (used - line) >> 20);
        assert!(held + twins <= most && most - (held + twins) < MIB + super::card_before_bytes(MIB));
    }

    #[test]
    fn card_room_kept_counts_the_twins() {
        use super::{AtomicU64, card_before_bytes, card_hash_bytes, card_room_kept_of, reserve_card_copy_bytes};
        const KIB: u64 = 1 << 10;
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        assert_eq!(card_hash_bytes(64 * KIB), 48);
        assert_eq!(card_before_bytes(64 * KIB), 64 * KIB);
        assert_eq!(card_before_bytes(MIB), 64 * KIB);
        assert_eq!(card_before_bytes(256 * MIB), 128 * KIB);
        assert_eq!(card_before_bytes(GIB - 64 * KIB), 320 * KIB);

        let most = 2048 * MIB;
        let twins = 2048 * card_before_bytes(MIB);
        assert_eq!(card_room_kept_of(most, 2 * GIB + twins, 0), 0);
        let (copies, twins) = (1800 * 512 * KIB, 1800 * card_before_bytes(512 * KIB));
        assert_eq!(card_room_kept_of(most, copies + twins, 0), 23 * MIB / 2);
        assert_eq!(card_room_kept_of(most, copies + 1800 * card_hash_bytes(512 * KIB), 0) >> 20, 123);
        assert_eq!(card_room_kept_of(most, 512 * MIB, 600 * MIB), 0);
        assert_eq!(card_room_kept_of(most, u64::MAX, u64::MAX), 0);
        let held = AtomicU64::new(1900 * MIB);
        assert!(!reserve_card_copy_bytes(&held, 64 * MIB, most - 128 * MIB));
        assert!(reserve_card_copy_bytes(&held, 20 * MIB, most - 128 * MIB));
        assert_eq!(held.into_inner(), 1920 * MIB);
    }

    #[test]
    fn second_sides_in_the_pcs_memory_are_not_card_bytes() {
        use super::{ARENA_CARD_BYTES, ARENA_SPILLED_BYTES, Arena, CARD_BYTES, CARD_SYSTEM_BYTES, WINDOW_CARD_BYTES, card_count};
        let is = |a: &'static super::AtomicU64, b: &'static super::AtomicU64| std::ptr::eq(a, b);
        assert!(is(card_count(Arena::No, false, false), &CARD_BYTES[0]));
        assert!(is(card_count(Arena::No, true, false), &CARD_SYSTEM_BYTES));
        assert!(is(card_count(Arena::No, false, true), &WINDOW_CARD_BYTES));
        assert!(is(card_count(Arena::No, true, true), &CARD_SYSTEM_BYTES));
        for system in [false, true] {
            assert!(is(card_count(Arena::OnCard, system, true), &ARENA_CARD_BYTES));
            assert!(is(card_count(Arena::Spilled, system, true), &ARENA_SPILLED_BYTES));
        }
    }

    #[test]
    fn window_room_follows_the_budget() {
        const GIB: u64 = 1 << 30;
        assert_eq!(super::default_window_card_mb(None), 0);
        assert_eq!(super::default_window_card_mb(Some(6 * GIB)), 0);
        assert_eq!(super::default_window_card_mb(Some(8 * GIB)), 737);
        assert_eq!(super::default_window_card_mb(Some(11229 << 20)), 1010);
        assert_eq!(super::default_window_card_mb(Some(12 * GIB)), 1024);
        assert_eq!(super::default_window_card_mb(Some(13 * GIB)), 2560);
        assert_eq!(super::default_window_card_mb(Some(15450 << 20)), 2560);
        assert_eq!(super::default_window_card_mb(Some(20 * GIB)), 5120);
        assert_eq!(super::default_window_card_mb(Some(24 * GIB)), 5120);
    }

    #[test]
    fn window_line_keeps_the_room_held_for_targets() {
        use super::{default_window_card_percent, window_line};
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        assert_eq!(default_window_card_percent(7400 * MIB), 80);
        assert_eq!(default_window_card_percent(11229 * MIB), 80);
        assert_eq!(default_window_card_percent(12 * GIB), 80);
        assert_eq!(default_window_card_percent(15450 * MIB), 89);
        assert_eq!(default_window_card_percent(24 * GIB), 91);
        const ANY: u64 = u64::MAX;
        let b = 11229 * MIB;
        assert_eq!(window_line(b, 80, 0, ANY), b / 100 * 80);
        assert_eq!(window_line(b, 80, 3 * GIB, ANY), b / 100 * 80);
        let b = 15450 * MIB;
        assert_eq!(window_line(b, 89, 0, ANY), b / 100 * 89);
        assert_eq!(window_line(b, 89, 3072 * MIB, ANY), b / 100 * 80);
        assert_eq!(window_line(b, 89, 512 * MIB, ANY), b / 100 * 89 - 512 * MIB);
        assert_eq!(window_line(b, 89, 0, b / 100 * 86), b / 100 * 86);
        assert_eq!(window_line(b, 89, 0, b / 100 * 80), b / 100 * 80);
        assert_eq!(window_line(b, 89, 0, b / 100 * 60), b / 100 * 80);
        assert_eq!(window_line(b, 60, 0, ANY), b / 100 * 60);
        assert_eq!(window_line(b, 60, GIB, ANY), b / 100 * 60);
    }

    #[test]
    fn an_ask_takes_the_longest_window_that_holds_it() {
        let cell = 0xd_1200_0000u64;
        let (ask, end) = (cell + 0x9_0000, cell + 0xb_0000);
        assert_eq!(holder([].into_iter(), ask, end), None);
        let there = [
            (cell, 0x4_0000),
            (cell + 0x8_0000, 0x2_0000),
            (cell + 0x8_0000, 0x4_0000),
            (cell + 0x4_0000, 0x10_0000),
            (cell + 0xa_0000, 0x40_0000),
        ];
        assert_eq!(holder(there.into_iter(), ask, end), Some((cell + 0x4_0000, 0x10_0000)));
        let two = [(cell + 0x8_0000, 0x8_0000), (cell + 0x4_0000, 0x8_0000)];
        assert_eq!(holder(two.into_iter(), ask, end), Some((cell + 0x4_0000, 0x8_0000)));
    }

    #[test]
    fn overlapping_windows_cover_their_memory_once() {
        assert_eq!(cover([].into_iter()), 0);
        let apart = [(0x10_0000u64, 0x4_0000u64), (0x20_0000, 0x4_0000)];
        assert_eq!(cover(apart.into_iter()), 0x8_0000);
        let over = [
            (0x10_0000u64, 0x10_0000u64),
            (0x14_0000, 0x4_0000),
            (0x1c_0000, 0x8_0000),
            (0x24_0000, 0x4_0000),
        ];
        assert_eq!(cover(over.into_iter()), 0x18_0000);
    }

    #[test]
    fn trim_counts_what_nothing_asked_for() {
        let cell = 0xd_1200_0000u64;
        let root = (cell, WINDOW, [cell + 0x24_0000, cell + 0x24_0001], true);
        assert_eq!(trim([root].into_iter()), [0x24_0000, 0x24_0000, 0]);
        let sized = (cell, WINDOW, [cell + 0x11_0000, cell + 0x18_0000], false);
        assert_eq!(trim([sized].into_iter()), [0x10_0000, 0, 0x20_0000]);
        let whole = (cell, WINDOW, [cell, cell + WINDOW], false);
        let none = (cell, WINDOW, [u64::MAX, 0], false);
        assert_eq!(trim([whole, none].into_iter()), [0; 3]);
        assert_eq!(trim([root, sized].into_iter()), [0x34_0000, 0x24_0000, 0x20_0000]);
    }

    #[test]
    fn tails_run_to_the_cells_end_and_the_longest_is_taken() {
        let cell = 0xd_1200_0000u64;
        let ask = cell + 0x12_3456;
        assert_eq!(tail_of(ask, ask + 1, 0), (cell + 0x10_0000, WINDOW - 0x10_0000));
        assert_eq!(tail_of(cell + 0xffff, cell + 0x1_0000, 0), (cell, WINDOW));
        let end = cell + WINDOW;
        let tail = |from: u64| (cell + from, WINDOW - from);
        assert_eq!(longest_tail([].into_iter(), ask, ask + 1, 0), None);
        assert_eq!(longest_tail([tail(0x20_0000)].into_iter(), ask, ask + 1, 0), None);
        let there = [
            (cell - WINDOW, WINDOW),
            (cell, 0x4_0000),
            tail(0x8_0000),
            tail(0x10_0000),
            (cell + 0x10_0000, 0x4_0000),
            tail(0x20_0000),
        ];
        assert_eq!(longest_tail(there.into_iter(), ask, ask + 1, 0), Some(tail(0x8_0000)));
        let (start, bytes) = tail(0x8_0000);
        assert!(start <= ask && start + bytes == end);
        let with_whole = [(cell, WINDOW), tail(0x8_0000)];
        assert_eq!(longest_tail(with_whole.into_iter(), ask, ask + 1, 0), Some((cell, WINDOW)));
    }

    #[test]
    fn an_unsized_ask_reads_past_its_cells_end() {
        let cell = 0xc_9a80_0000u64;
        let (ask, block) = (cell + 0x3e_0040, 1_155_028u64);
        let (start, bytes) = unsized_window(ask, 0);
        assert_eq!((start, bytes), (cell, WINDOW));
        assert_eq!(start + bytes - ask, 131_008);
        assert!(start + bytes < ask + block);
        let reach = reach_of(None);
        assert_eq!(reach, 2 << 20);
        let (start, bytes) = unsized_window(ask, reach);
        assert_eq!((start, bytes), (cell, WINDOW + reach));
        assert!(start + bytes >= ask + block);
        let last = cell + WINDOW - 1;
        let (start, bytes) = unsized_window(last, reach);
        assert!(start == cell && start + bytes >= last + reach);
        assert_eq!(unsized_window(cell, reach), unsized_window(last, reach));
        let long = unsized_window(ask, reach);
        assert_eq!(named_window(ask, ask + 1, true, WINDOW, reach), long);
        assert_eq!(named_window(cell + 0x1000, cell + 0x9000, false, WINDOW, reach), long);
        assert_eq!(named_window(cell + 0x1000, cell + 0x9000, false, 64 << 10, reach), (cell, 0x1_0000));
        assert_eq!(named_window(last, last + 0x1000, false, WINDOW, reach), (cell, 2 * WINDOW));
        assert_eq!(named_window(cell + 0x1000, cell + 0x9000, false, WINDOW, 0), (cell, WINDOW));
        assert_eq!(tail_of(ask, ask + 1, reach), (cell + 0x3c_0000, 0x4_0000 + reach));
        let tail = tail_of(ask, ask + 1, reach);
        assert_eq!(longest_tail([(cell, WINDOW), tail].into_iter(), ask, ask + 1, reach), Some(tail));
        assert_eq!(reach_of(Some(0)), 0);
        assert_eq!(reach_of(Some(1024)), 1 << 20);
        assert_eq!(reach_of(Some(4096)), 4 << 20);
        for bad in [1, 100, 8192] {
            assert_eq!(reach_of(Some(bad)), 2 << 20, "{bad}");
        }
    }

    #[test]
    fn the_grid_is_a_power_of_two_or_the_default() {
        assert_eq!(grid(None), WINDOW);
        assert_eq!(grid(Some(4096)), WINDOW);
        assert_eq!(grid(Some(1024)), 1 << 20);
        assert_eq!(grid(Some(256)), 256 << 10);
        assert_eq!(grid(Some(64)), 64 << 10);
        for bad in [0, 32, 100, 1000, 8192] {
            assert_eq!(grid(Some(bad)), WINDOW, "{bad}");
        }
    }

    #[test]
    fn windows_hold_their_ask_on_the_grid() {
        let (address, end) = (0xd_1234_5678u64, 0xd_1234_5678u64 + 0x9000);
        assert_eq!(window_of(address, end, WINDOW), (0xd_1200_0000, 4 << 20));
        assert_eq!(window_of(address, end, 1 << 20), (0xd_1230_0000, 1 << 20));
        assert_eq!(window_of(address, end, 256 << 10), (0xd_1234_0000, 256 << 10));
        let end = address + 0x4_0000;
        assert_eq!(window_of(address, end, 256 << 10), (0xd_1234_0000, 512 << 10));
        for g in [64u64 << 10, 256 << 10, 1 << 20, WINDOW] {
            let (start, len) = window_of(address, end, g);
            assert!(start <= address && start + len >= end);
            assert!(start % g == 0 && len % g == 0);
        }
    }
}

#[cfg(test)]
mod exact_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::core::Interface;

    use super::{
        EXACT_IDLE_FRAMES, EXACT_MIN_ALLOC, EXACT_MOST, EXACT_QUARANTINE_FRAMES, ExactPolicy,
        ExactPool, ExactStore, exact_bucket, exact_pool_limit_from,
    };

    #[test]
    fn exact_buckets_round_to_power_of_two_at_least_64k() {
        assert_eq!(exact_bucket(1), EXACT_MIN_ALLOC);
        assert_eq!(exact_bucket(456), EXACT_MIN_ALLOC);
        assert_eq!(exact_bucket(EXACT_MIN_ALLOC), EXACT_MIN_ALLOC);
        assert_eq!(exact_bucket(EXACT_MIN_ALLOC + 1), 128 << 10);
        assert_eq!(exact_bucket(300 << 10), 512 << 10);
        assert_eq!(exact_bucket(EXACT_MOST), EXACT_MOST);
    }

    #[test]
    fn exact_pool_limit_adapts_to_ram_and_override() {
        const MIB: u64 = 1 << 20;
        assert_eq!(exact_pool_limit_from(false, false, None), 320 * MIB);
        assert_eq!(exact_pool_limit_from(false, true, None), 256 * MIB);
        assert_eq!(exact_pool_limit_from(true, true, None), 64 * MIB);
        assert_eq!(exact_pool_limit_from(true, false, None), 64 * MIB);
        assert_eq!(exact_pool_limit_from(false, false, Some(0)), 0);
        assert_eq!(exact_pool_limit_from(true, true, Some(128)), 128 * MIB);
        assert_eq!(exact_pool_limit_from(false, false, Some(u64::MAX)), u64::MAX);
    }

    #[test]
    fn quarantine_waits_for_both_frames_and_gpu_submissions() {
        let mut pool: ExactPool<u32> = ExactPool::new();
        let b = EXACT_MIN_ALLOC;
        assert!(pool.push_quarantine(10, 50, b, 1, 2 * b).is_ok());
        assert!(pool.push_quarantine(10, 55, b, 2, 2 * b).is_ok());
        assert_eq!(pool.push_quarantine(10, 60, b, 3, 2 * b), Err(3));
        assert_eq!(pool.bytes, 2 * b);
        assert_eq!(pool.quarantined_count(), 2);

        assert_eq!(pool.pop_ready(b, 10 + EXACT_QUARANTINE_FRAMES - 1, 100), None);
        assert_eq!(pool.pop_ready(b, 10 + EXACT_QUARANTINE_FRAMES, 49), None);
        assert_eq!(pool.pop_ready(b, 10 + EXACT_QUARANTINE_FRAMES, 50), Some(1));
        assert_eq!(pool.quarantined_count(), 1);
        assert_eq!(pool.bytes, b);
        assert_eq!(pool.pop_ready(b, 10 + EXACT_QUARANTINE_FRAMES, 55), Some(2));
        assert_eq!(pool.quarantined_count(), 0);
        assert_eq!(pool.bytes, 0);
    }

    #[test]
    fn drain_ready_frees_retired_buffers_without_touching_quarantine() {
        let mut pool: ExactPool<u32> = ExactPool::new();
        let b = EXACT_MIN_ALLOC;
        assert!(pool.push_ready(b, 10, 3 * b).is_ok());
        assert!(pool.push_quarantine(5, 20, b, 20, 3 * b).is_ok());
        assert_eq!(pool.bytes, 2 * b);

        let drained = pool.drain_ready();
        assert_eq!(drained, vec![10]);
        assert_eq!(pool.quarantined_count(), 1);
        assert_eq!(pool.bytes, b);
    }

    #[test]
    fn exact_recycles_quarantined_gpu_buffer_and_zeroes_stale_bytes() {
        if crate::host::host().is_none() {
            return;
        }
        let store = ExactStore::new();
        let policy = ExactPolicy {
            many: 2,
            pool_limit: 4 * EXACT_MIN_ALLOC,
            count_global: false,
        };

        assert!(store.get_or_create(0x1000, 0, 1, policy, || 0, || 0).is_none());
        assert!(store.get_or_create(0x1002, 16, 1, policy, || 0, || 0).is_none());
        assert!(store.get_or_create(0x1000, EXACT_MOST + 4, 1, policy, || 0, || 0).is_none());

        let first = store.get_or_create(0x1_0000, 1024, 1, policy, || 10, || 10).unwrap();
        let hit = store.get_or_create(0x1_0000, 1024, 1, policy, || 10, || 10).unwrap();
        assert!(Arc::ptr_eq(&first, &hit));
        assert_eq!(first.width(), EXACT_MIN_ALLOC);
        drop(hit);

        unsafe { std::ptr::write_bytes(first.data, 0xAB, 1024) };
        let first_raw = first.buffer.as_raw() as usize;
        drop(first);

        let second = store.get_or_create(0x2_0000, 512, 1, policy, || 10, || 10).unwrap();
        let evict_frame = 1 + EXACT_IDLE_FRAMES;
        let sampled_after_evict = AtomicBool::new(false);
        let third = store
            .get_or_create(
                0x3_0000,
                512,
                evict_frame,
                policy,
                || {
                    sampled_after_evict.store(store.snapshot().0 == 1, Ordering::Relaxed);
                    20
                },
                || 10,
            )
            .unwrap();
        assert!(sampled_after_evict.load(Ordering::Relaxed), "watermark must be sampled after map eviction");
        assert_eq!(store.snapshot().1, 1, "idle unreferenced entry enters quarantine");
        assert_eq!(store.stats[1].load(Ordering::Relaxed), 3);
        assert_eq!(store.stats[2].load(Ordering::Relaxed), 0);

        let ready_frame = evict_frame + EXACT_QUARANTINE_FRAMES;
        let fourth = store.get_or_create(0x4_0000, 256, ready_frame, policy, || 20, || 19).unwrap();
        assert_ne!(fourth.buffer.as_raw() as usize, first_raw);
        assert_eq!(store.stats[2].load(Ordering::Relaxed), 0);

        let recycled = store.get_or_create(0x5_0000, 256, ready_frame, policy, || 20, || 20).unwrap();
        assert_eq!(recycled.buffer.as_raw() as usize, first_raw, "expected recycled D3D12 resource");
        assert_eq!(store.stats[2].load(Ordering::Relaxed), 1);
        let bytes = unsafe { std::slice::from_raw_parts(recycled.data, 1024) };
        assert!(bytes.iter().all(|&b| b == 0), "recycled buffer must not leak stale bytes");

        drop(second);
        drop(third);
        drop(fourth);
        drop(recycled);
        store.trim(ready_frame + 10, 100, true);
        assert_eq!(store.snapshot().2, 0);
    }

    #[test]
    fn exact_pool_disabled_keeps_256_byte_allocation_size() {
        if crate::host::host().is_none() {
            return;
        }
        let store = ExactStore::new();
        let disabled = ExactPolicy {
            many: 64,
            pool_limit: 0,
            count_global: false,
        };
        let s = store.get_or_create(0x20_0000, 128, 1, disabled, || 0, || 0).unwrap();
        assert_eq!(s.width(), 256, "pool_limit=0 must not round small views up to 64 KiB");
    }

    #[test]
    fn exact_concurrent_misses_return_the_same_shadow_and_pool_losers() {
        if crate::host::host().is_none() {
            return;
        }
        let store = Arc::new(ExactStore::new());
        let policy = ExactPolicy {
            many: 64,
            pool_limit: 16 * EXACT_MIN_ALLOC,
            count_global: false,
        };

        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let store = store.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut out = Vec::new();
                for k in 0..8u64 {
                    let s = store
                        .get_or_create(0x10_0000 + k * 0x1000, 456, 1, policy, || 0, || 0)
                        .unwrap();
                    out.push(s);
                }
                out
            }));
        }
        let results: Vec<Vec<Arc<super::Shadow>>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        for k in 0..8 {
            let winner = &results[0][k];
            for thread in &results[1..] {
                assert!(Arc::ptr_eq(winner, &thread[k]), "every thread sees one canonical Shadow");
            }
        }
        assert_eq!(store.snapshot().0, 8);
        assert_eq!(store.stats[1].load(Ordering::Relaxed) + store.stats[2].load(Ordering::Relaxed), 8);
    }
}

pub(crate) fn near(va: u64) -> String {
    let mut all: Vec<(u64, u64, u64)> = buffers_read()
        .map
        .values()
        .filter_map(|e| e.shadow.as_deref().map(|s| (s.gpu, s.start, s.len)))
        .collect();
    all.extend(
        LOOSE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| (s.gpu, s.start, s.len)),
    );
    let below = all.iter().filter(|c| c.0 <= va).max();
    let above = all.iter().filter(|c| c.0 > va).min();
    let mut text = match below {
        Some(&(gpu, start, len)) => format!(
            "; the nearest title memory copy below it: {start:#x}+{len:#x} at host {gpu:#x}, offset {:#x}",
            va - gpu
        ),
        None => "; no title memory copy below it".into(),
    };
    if let Some(&(gpu, start, len)) = above {
        text.push_str(&format!(
            "; the nearest above: {start:#x}+{len:#x} at host {gpu:#x} ({} copies in all)",
            all.len()
        ));
    }
    text
}

#[cfg(test)]
mod wide_chunk_tests {
    use super::{claim, shares, wide_each_from};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    #[test]
    fn numbers_are_claimed_once_each_the_single_ones_first() {
        let next = AtomicUsize::new(0);
        let mut got = Vec::new();
        while let Some(range) = claim(&next, 23, 3, 8) {
            got.push(range);
        }
        assert_eq!(got, [(0, 1), (1, 2), (2, 3), (3, 11), (11, 19), (19, 23)]);
        assert_eq!(shares(23, 3, 8), 6);
        assert_eq!(shares(2, 5, 8), 2);
        assert_eq!(shares(0, 0, 8), 0);
        assert_eq!(shares(7, 0, 8), 1);
        assert!(claim(&AtomicUsize::new(0), 0, 0, 8).is_none());
        assert_eq!(claim(&AtomicUsize::new(0), 2, 5, 8), Some((0, 1)));
    }

    #[test]
    fn every_number_is_worked_once_whatever_the_chunk() {
        for (n, single, chunk) in [(0, 0, 8), (1, 0, 8), (7, 0, 8), (100, 0, 8), (1000, 3, 16), (300, 300, 4), (257, 1, 1), (9, 2, 256)] {
            let worked: Arc<Vec<AtomicU32>> = Arc::new((0..n).map(|_| AtomicU32::new(0)).collect());
            let counted = worked.clone();
            wide_each_from(n, single, chunk, move |i| {
                counted[i].fetch_add(1, Ordering::Relaxed);
            });
            assert!(worked.iter().all(|w| w.load(Ordering::Relaxed) == 1), "n {n}, single {single}, chunk {chunk}");
        }
    }
}

#[cfg(test)]
mod arena_card_tests {
    use super::take_under;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn arenas_do_not_use_the_windows_room() {
        let windows = AtomicU64::new(0);
        let arenas = AtomicU64::new(0);
        assert!(take_under(&arenas, 3 << 30, 4 << 30));
        assert_eq!(windows.load(Ordering::Relaxed), 0);
        assert!(take_under(&windows, 1 << 30, 1 << 30), "the windows' 1024 MB is whole");
        assert!(!take_under(&arenas, 2 << 30, 4 << 30));
        assert_eq!(arenas.load(Ordering::Relaxed), 3 << 30);
        assert!(take_under(&arenas, 1 << 30, 4 << 30), "exactly the most fits");
        assert!(!take_under(&windows, 1, 1 << 30));
    }
}

#[cfg(test)]
mod root_cbv_tests {
    use std::sync::Arc;
    use crate::memcalls::sys::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
        VirtualFree,
    };

    use super::{
        ROOT_CBV_LEN, RootCbv, WINDOW, expected_root_cbv_scratch_len, find, find_root_cbv, grow,
        loose_covering, register, remove_loose_for_test, unregister, unsized_window_left,
    };

    #[test]
    fn unsized_window_left_matches_unsized_window_across_reach_modes() {
        let cell = 0xd_1200_0000u64;
        let reach_default = 2 << 20;

        assert_eq!(unsized_window_left(cell + 0x10, reach_default).min(ROOT_CBV_LEN), ROOT_CBV_LEN);
        assert_eq!(
            unsized_window_left(cell + WINDOW - 0x100 + 0x10, reach_default).min(ROOT_CBV_LEN),
            ROOT_CBV_LEN
        );
        assert_eq!(
            unsized_window_left(cell + WINDOW - 16, reach_default).min(ROOT_CBV_LEN),
            ROOT_CBV_LEN
        );

        assert_eq!(unsized_window_left(cell + 0x1010, 0).min(ROOT_CBV_LEN), ROOT_CBV_LEN);
        assert_eq!(
            unsized_window_left(cell + WINDOW - 4096 + 0x10, 0).min(ROOT_CBV_LEN),
            4096 - 0x10
        );
        assert_eq!(unsized_window_left(cell + WINDOW - 17, 0).min(ROOT_CBV_LEN), 17);
        assert_eq!(unsized_window_left(cell + WINDOW - 16, 0).min(ROOT_CBV_LEN), 16);

        assert_eq!(unsized_window_left(cell + WINDOW - 16, 64 << 10), (64 << 10) + 16);

        assert_eq!(unsized_window_left(u64::MAX - 15, reach_default).min(ROOT_CBV_LEN), 15);
        assert_eq!(unsized_window_left(u64::MAX - 15, 0).min(ROOT_CBV_LEN), 15);
    }

    #[test]
    fn find_root_cbv_unaligned_skips_loose_registered_hits_buffers_and_aligned_shares_backing() {
        assert!(find_root_cbv(u64::MAX).is_none());

        if crate::host::host().is_none() {
            return;
        }

        const RESERVE_LEN: usize = (3 * WINDOW) as usize;
        let base = unsafe { VirtualAlloc(std::ptr::null(), RESERVE_LEN, MEM_RESERVE, PAGE_NOACCESS) } as u64;
        assert_ne!(base, 0);
        let cell0 = (base + WINDOW - 1) & !(WINDOW - 1);
        let cell1 = cell0 + WINDOW;
        assert!(cell1 + WINDOW <= base + RESERVE_LEN as u64);

        for page in [cell0, cell0 + 0x1_0000, cell0 + 0x1_2000, cell1 - 4096, cell1] {
            let p = unsafe { VirtualAlloc(page as *mut _, 4096, MEM_COMMIT, PAGE_READWRITE) } as u64;
            assert_eq!(p, page);
        }

        if !grow() {
            for addr in [
                cell0 + 0x10,
                cell0 + 0x20,
                cell0 + 0x80,
                cell0 + 0xf0,
                cell1 - 4096 + 0x10,
                cell1 - 17,
                cell1 - 16,
            ] {
                assert_eq!(loose_covering(addr), None, "fresh reserved cell must have no LOOSE window before test");
                let expected = expected_root_cbv_scratch_len(addr);
                match find_root_cbv(addr) {
                    Some(RootCbv::Scratch(len)) => assert_eq!(len, expected, "scratch len mismatch at {addr:#x}"),
                    _ => panic!("unaligned loose address {addr:#x} must route to Scratch when !grow()"),
                }
                assert_eq!(
                    loose_covering(addr),
                    None,
                    "unaligned loose root CBV at {addr:#x} must not allocate any LOOSE window"
                );
            }
        } else {
            let near_end = cell1 - 17;
            assert_eq!(loose_covering(near_end), None);
            let seeded = find(near_end, 512).expect("seeded grown window");
            let expected_left = seeded.left(near_end).min(ROOT_CBV_LEN);
            assert_eq!(
                expected_left, ROOT_CBV_LEN,
                "seeded grown window past cell boundary must leave >= 64 KiB"
            );
            let got = match find_root_cbv(near_end) {
                Some(RootCbv::Shadow(s)) => s,
                _ => panic!("under LEILA_WINDOW_GROW=1, find_root_cbv must stay on grown lookup path"),
            };
            let orig = find(near_end, 1).expect("original unsized grown lookup");
            assert!(
                Arc::ptr_eq(&got, &orig),
                "find_root_cbv under grow() must select the exact same backing as find(_, 1)"
            );
            if super::reach() == 0 {
                assert!(
                    Arc::ptr_eq(&seeded, &got),
                    "under LEILA_WINDOW_GROW=1 + LEILA_WINDOW_REACH_KB=0, find_root_cbv must reuse the seeded grown backing"
                );
            }
            assert_eq!(
                got.left(near_end).min(ROOT_CBV_LEN),
                orig.left(near_end).min(ROOT_CBV_LEN),
                "scratch length must match the selected grown backing's left()"
            );
            assert_eq!(got.left(near_end).min(ROOT_CBV_LEN), ROOT_CBV_LEN);
            let (win_start, win_len) = got.span();
            drop(orig);
            drop(got);
            drop(seeded);
            remove_loose_for_test(win_start, win_len);
        }

        let reg_aligned = cell0 + 0x1_0000;
        let reg_len = 4096u64;
        register(0x2024_cb01, reg_aligned, reg_len);
        match find_root_cbv(reg_aligned) {
            Some(RootCbv::Shadow(s)) => {
                assert_eq!(s.span(), (reg_aligned, reg_len));
                assert_eq!(s.left(reg_aligned), reg_len);
                assert_eq!(s.gpu(reg_aligned) % 256, 0);
            }
            _ => panic!("aligned offset inside small registered buffer must hit BUFFERS"),
        }
        match find_root_cbv(reg_aligned + 0x10) {
            Some(RootCbv::Shadow(s)) => {
                assert_eq!(s.span(), (reg_aligned, reg_len));
                assert_eq!(s.left(reg_aligned + 0x10), reg_len - 0x10);
                assert_eq!(s.gpu(reg_aligned + 0x10) % 256, 0x10);
            }
            _ => panic!("unaligned offset inside small registered buffer must still hit BUFFERS"),
        }
        assert_eq!(loose_covering(reg_aligned), None);
        unregister(0x2024_cb01, reg_aligned);

        let reg_unaligned = cell0 + 0x1_2010;
        register(0x2024_cb02, reg_unaligned, reg_len);
        match find_root_cbv(reg_unaligned) {
            Some(RootCbv::Shadow(s)) => {
                assert_eq!(s.span(), (reg_unaligned, reg_len));
                assert_eq!(s.left(reg_unaligned), reg_len);
                assert_eq!(s.gpu(reg_unaligned) % 256, 0);
            }
            _ => panic!("unaligned-start registered buffer must hit BUFFERS directly"),
        }
        assert_eq!(loose_covering(reg_unaligned), None);
        unregister(0x2024_cb02, reg_unaligned);

        let boundary_aligned = cell1 - 256;
        assert_eq!(loose_covering(boundary_aligned), None);
        let uav_shadow = find(boundary_aligned, 0).expect("unsized window for boundary address");
        let cbv_shadow = match find_root_cbv(boundary_aligned) {
            Some(RootCbv::Shadow(s)) => s,
            _ => panic!("aligned loose root CBV near cell boundary must return Shadow"),
        };
        assert!(
            Arc::ptr_eq(&uav_shadow, &cbv_shadow),
            "aligned loose root CBV near 4 MiB boundary must share exact backing with shadow::find(_, 0)"
        );
        assert_eq!(cbv_shadow.gpu(boundary_aligned) % 256, 0);
        let (win0_start, win0_len) = uav_shadow.span();
        drop(cbv_shadow);
        drop(uav_shadow);
        remove_loose_for_test(win0_start, win0_len);

        let aligned_in_cell1 = cell1 + 0x100;
        assert_eq!(loose_covering(aligned_in_cell1), None);
        let cbv_first = match find_root_cbv(aligned_in_cell1) {
            Some(RootCbv::Shadow(s)) => s,
            _ => panic!("aligned loose root CBV in cell1 must return Shadow"),
        };
        let uav_second = find(aligned_in_cell1, 0).expect("unsized window in cell1");
        assert!(
            Arc::ptr_eq(&cbv_first, &uav_second),
            "find(_, 0) after find_root_cbv must hit the exact same backing"
        );
        let (win1_start, win1_len) = cbv_first.span();
        drop(uav_second);
        drop(cbv_first);
        remove_loose_for_test(win1_start, win1_len);

        unsafe {
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }
}

#[cfg(test)]
mod buffer_lookup_tests {
    use super::*;

    #[test]
    fn find_reaches_covering_buffer_past_many_inner_buffers() {
        use crate::object::{This, slot};
        let outer_len = 64 * 1024u64;
        let outer_res = crate::resource::test_buffer(outer_len);
        let (ptr, _) = crate::resource::buffer_bytes(outer_res).expect("test buffer bytes");
        let base = ptr as u64;
        let outer_id = outer_res as usize;

        for i in 0..128usize {
            register(outer_id + 1 + i, base + (i as u64) * 256, 128);
        }

        let target = base + 48 * 1024;
        {
            let state = buffers_read();
            assert_eq!(
                find_buffer(&state.map, state.max_size(), target, target + 64),
                Some((base, outer_id))
            );
        }
        assert_eq!(extent(target), Some((base, outer_len)));
        assert_eq!(in_buffer(target, 64), Some((base, outer_len)));
        if let Some(outer) = find(target, 64) {
            assert_eq!((outer.start, outer.len), (base, outer_len));
            assert!(peek(target, 64).is_some_and(|s| Arc::ptr_eq(&s, &outer)));
            assert!(
                peek_overlapping(target, 64)
                    .iter()
                    .any(|s| Arc::ptr_eq(s, &outer))
            );
        }

        for i in 0..128usize {
            unregister(outer_id + 1 + i, base + (i as u64) * 256);
        }
        assert_eq!(slot::<extern "system" fn(This) -> u32>(outer_res, 0x10)(outer_res), 0);
    }

    #[test]
    fn the_index_finds_what_the_walk_finds() {
        let mut state = Buffers::new();
        assert_eq!(state.find(0x1000, 0x1040), None);
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let base = 0x7d00_0000_0000_u64;
        let mut live: Vec<(usize, u64)> = Vec::new();
        let mut held = 0;
        for round in 0..40 {
            for _ in 0..60 {
                let id = 1 + (next() % 50) as usize;
                let start = base + (next() % 4096) * 64;
                let len = match next() % 8 {
                    0 => 64 << 10,
                    1 => 4 << 10,
                    _ => 64 + (next() % 8) * 64,
                };
                state.insert(id, start, len);
                live.push((id, start));
            }
            for _ in 0..(round % 3) * 20 {
                let (id, start) = live.swap_remove((next() % live.len() as u64) as usize);
                state.remove(id, start);
            }
            for _ in 0..2000 {
                let address = base - 512 + next() % (4096 * 64 + (80 << 10));
                let end = address + 1 + next() % 300;
                let found = state.find(address, end);
                assert_eq!(
                    found,
                    find_buffer(&state.map, state.max_size(), address, end),
                    "round {round}: {address:#x}..{end:#x}"
                );
                held += usize::from(found.is_some());
            }
        }
        assert!(held > 8_000 && 40 * 2000 - held > 2_000, "{held}");
    }

    #[test]
    fn find_stops_at_max_size_bound_and_tightens_on_unregister() {
        let mut state = Buffers::new();
        let base = 0x7e00_0000_0000_u64;
        let huge = 64 << 20;
        let small = 256;

        state.insert(1, base, huge);
        state.insert(2, base + 0x1000, small);
        assert_eq!(state.max_size(), huge);
        assert_eq!(
            find_buffer(&state.map, state.max_size(), base + 0x2000, base + 0x2040),
            Some((base, 1))
        );

        assert!(state.remove(1, base).is_some());
        assert_eq!(state.max_size(), small);
        assert_eq!(
            find_buffer(&state.map, state.max_size(), base + 0x2000, base + 0x2040),
            None
        );

        let mut stale = BTreeMap::new();
        stale.insert(
            (base, 3),
            Entry {
                end: base + 1024,
                allow_uav: true,
                shadow: None,
            },
        );
        assert_eq!(find_buffer(&stale, small, base + 512, base + 576), None);

        register(0x7e00_0001, base, huge);
        assert!(buffers_read().max_size() >= huge);
        unregister(0x7e00_0001, base);
        assert!(buffers_read().max_size() < huge);
    }

    #[test]
    fn max_size_tracks_equal_sizes_replacements_and_descending_removals() {
        let mut state = Buffers::new();
        let base = 0x7d00_0000_0000_u64;
        assert_eq!(state.max_size(), 0);

        state.insert(1, base, 512);
        state.insert(2, base + 0x1000, 4096);
        state.insert(3, base + 0x2000, 4096);
        state.insert(4, base + 0x3000, 4096);
        assert_eq!(state.max_size(), 4096);

        assert!(state.remove(2, base + 0x1000).is_some());
        assert_eq!(state.max_size(), 4096);
        assert!(state.remove(3, base + 0x2000).is_some());
        assert_eq!(state.max_size(), 4096);
        assert!(state.remove(4, base + 0x3000).is_some());
        assert_eq!(state.max_size(), 512);

        state.insert(5, base + 0x4000, 2048);
        assert_eq!(state.max_size(), 2048);
        state.insert(5, base + 0x4000, 2048);
        assert_eq!(state.max_size(), 2048);
        state.insert(5, base + 0x4000, 8192);
        assert_eq!(state.max_size(), 8192);
        state.insert(5, base + 0x4000, 1024);
        assert_eq!(state.max_size(), 1024);

        state.insert(6, base + 0x5000, 256);
        for (resource, addr, next_max) in [
            (5, base + 0x4000, 512),
            (1, base, 256),
            (6, base + 0x5000, 0),
        ] {
            assert!(state.remove(resource, addr).is_some());
            assert_eq!(state.max_size(), next_max);
        }
        assert!(state.map.is_empty());
        assert!(state.sizes.is_empty());
        assert_eq!(state.max_size(), 0);
    }
}

#[cfg(test)]
mod file_backing_tests;

pub(crate) mod onepass;

#[cfg(test)]
mod page_buffer_tests;

#[cfg(test)]
mod overlapping_tests {
    use super::{for_each_overlapping, peek_overlapping};

    #[test]
    fn an_address_with_no_copy_names_none() {
        let far = (1u64 << 46) - (1 << 20);
        let mut seen = 0;
        for_each_overlapping(far, 4096, |_| seen += 1);
        assert_eq!(seen, 0);
        assert!(peek_overlapping(far, 4096).is_empty());
        for_each_overlapping(far, 0, |_| seen += 1);
        assert_eq!(seen, 0, "a zero length names nothing");
    }

    #[test]
    fn a_range_past_the_address_space_is_refused() {
        let mut seen = 0;
        for_each_overlapping(u64::MAX - 1, 4096, |_| seen += 1);
        assert_eq!(seen, 0);
        assert!(peek_overlapping(u64::MAX - 1, 4096).is_empty());
    }
}

#[cfg(test)]
mod hot_window_tests {
    use super::*;

    #[test]
    fn hot_order_implies_late_moves() {
        assert_eq!(late_frames(None, false), 0);
        assert_eq!(late_frames(None, true), 2);
        assert_eq!(late_frames(Some(1), false), 2);
        assert_eq!(late_frames(Some(5), true), 5);
        assert_eq!(late_frames(Some(0), true), 0);
    }

    #[test]
    fn hot_order_takes_the_most_asked_first() {
        assert!(late_order(false, 1, 9) > late_order(false, 900, 8));
        assert!(late_order(true, 900, 8) > late_order(true, 1, 9));
        assert!(late_order(true, 5, 9) > late_order(true, 5, 8));
    }

    #[test]
    fn the_table_sums_by_side_and_lists_bus_windows_by_asks() {
        let rows = [
            (10, 0x1000, 4 << 20, 3, 1 << 20, WindowSide::Card),
            (500, 0x2000, 1 << 20, 9, 1 << 20, WindowSide::Bus),
            (0, 0x3000, 8 << 20, 1, 0, WindowSide::Bus),
            (700, 0x4000, 2 << 20, 9, 1 << 20, WindowSide::Bus),
            (40, 0x5000, 4 << 20, 9, 1 << 20, WindowSide::Paged),
        ];
        let (sums, top) = hot_table(&rows, 16);
        assert_eq!(sums[0], [1, 4 << 20, 10]);
        assert_eq!(sums[1], [1, 4 << 20, 40]);
        assert_eq!(sums[2], [3, 11 << 20, 1200]);
        assert_eq!(top.iter().map(|r| r.1).collect::<Vec<_>>(), vec![0x4000, 0x2000]);
        let (_, one) = hot_table(&rows, 1);
        assert_eq!(one.len(), 1);
    }
}
