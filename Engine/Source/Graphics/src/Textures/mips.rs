use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Shape};

pub const HANDLE: u64 = 1 << 62;

pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

pub(crate) fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Whole,
    InPlace,
}

#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    pub texinfo: usize,
    pub class: u64,
    pub desc: [u32; 14],
    pub first: u32,
    pub size: u64,
    pub cpu_read: bool,
    pub shifted: bool,
    pub content: Option<Content>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

struct Change {
    id: u64,
    first: u32,
    new: (u32, u32),
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    open: u32,
    issued: bool,
    done: BTreeSet<(u32, u32)>,
    name: Option<Name>,
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    hashes: Hashes,
}

struct Record {
    range: Range,
    key: [u32; 14],
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    target: u32,
    changes: VecDeque<Change>,
    next_change: u64,
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    cpu_image: Option<CpuImage>,
    loaded: Option<Box<Loading>>,
}

struct Buffer {
    handle: u64,
    change: Option<u64>,
    offset: u64,
    memory: Arc<Memory>,
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    check: Option<Box<Check>>,
}

struct Memory {
    at: *mut u8,
    len: usize,
}

unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    fn zeroed(len: usize) -> Arc<Memory> {
        let at = Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>();
        Arc::new(Memory { at, len })
    }

    unsafe fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) });
    }
}

pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
    compact: compact::Compact,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

#[path = "compact.rs"]
pub(crate) mod compact;

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    use std::sync::TryLockError;
    let mut g = match MIPS.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let _noted = crate::stall::doing(crate::stall::Doing::MipsLock, 0);
            MIPS.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    crate::stall::took(crate::stall::MIPS_LOCK);
    f(g.get_or_insert_with(Mips::default))
}

static BUFFERS: AtomicU64 = AtomicU64::new(0);

pub(crate) enum Op {
    Upload { into: Arc<Hosted>, buffer: ID3D12Resource, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> },
    GpuUpload { into: Arc<Hosted>, subresource: u32, prepared: crate::detile_gpu::Prepared },
    Copy { from: Arc<Hosted>, into: Arc<Hosted>, subresources: Vec<(u32, u32)> },
    Shows { handle: u64, hosted: Arc<Hosted> },
}
unsafe impl Send for Op {}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());

fn queue(ops: impl IntoIterator<Item = Op>) {
    OPS.lock().unwrap_or_else(|e| e.into_inner()).extend(ops);
}

pub(crate) fn take() -> Vec<Op> {
    std::mem::take(&mut *OPS.lock().unwrap_or_else(|e| e.into_inner()))
}

fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

fn record_in(slots: &mut [Slot], handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

fn open_change(store: &mut Store, r: &mut Record, first: u32, new: (u32, u32)) {
    let shape = crate::texevents::handle_shape(&r.key, first);
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &r.key, r.range.texinfo),
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(Hosted::for_handle), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    let id = r.next_change;
    r.next_change += 1;
    r.target = first;
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        issued: false,
        done: BTreeSet::new(),
        name,
        found,
        found_hashes,
        hashes: Hashes::new(),
    });
}

fn levels_of(r: &Record) -> u32 {
    crate::texevents::handle_shape(&r.key, 0).map_or(0, |s| s.layout().desc.mips)
}

const MIN_MAX_TEX_DIM: u32 = 64;

fn parse_max_tex_dim(raw: &str) -> u32 {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "off" | "none" | "unlimited" | "uncapped"
        )
    {
        return 0;
    }
    trimmed
        .parse::<u32>()
        .ok()
        .filter(|&v| v > 0)
        .map_or(0, |v| v.max(MIN_MAX_TEX_DIM))
}

fn max_tex_dim() -> u32 {
    static MAX: OnceLock<u32> = OnceLock::new();
    *MAX.get_or_init(|| {
        let cap = std::env::var("LEILA_MAX_TEX_DIM")
            .ok()
            .map_or(0, |raw| parse_max_tex_dim(&raw));
        if cap > 0 {
            tracing::info!(
                max_dim = cap,
                "mip handles: streamed mip dimension cap (LEILA_MAX_TEX_DIM={cap})"
            );
        }
        cap
    })
}

#[allow(clippy::too_many_arguments)]
fn clamped_first_mip(
    width: u32,
    height: u32,
    mips: u32,
    requested_first: u32,
    max_dim: u32,
    cpu_read: bool,
    shifted: bool,
    is_3d: bool,
) -> u32 {
    if max_dim == 0 || cpu_read || shifted || is_3d || mips <= 1 {
        return requested_first;
    }
    let mut first = requested_first.min(mips.saturating_sub(1));
    while first + 1 < mips {
        let w = width.checked_shr(first).unwrap_or(0).max(1);
        let h = height.checked_shr(first).unwrap_or(0).max(1);
        if w <= max_dim && h <= max_dim {
            break;
        }
        first += 1;
    }
    first
}

fn effective_first(r: &Record, requested_first: u32) -> u32 {
    let max_dim = max_tex_dim();
    if max_dim == 0 {
        return requested_first;
    }
    let Some(shape) = crate::texevents::handle_shape(&r.key, 0) else {
        return requested_first;
    };
    let d = &shape.layout().desc;
    clamped_first_mip(
        d.width,
        d.height,
        d.mips,
        requested_first,
        max_dim,
        r.range.cpu_read,
        r.range.shifted,
        d.dimension == leila_formats::texture::Dimension::Tex3d,
    )
}

pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    let key = crate::resource::placed_desc_key(&range.desc);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record {
        range: *range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: range.first,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: None,
    };
    let first = effective_first(&record, range.first);
    record.target = first;
    let mips = levels_of(&record);
    with_mips(|m| {
        open_change(&mut m.store, &mut record, first, (first, mips.max(first)));
        insert(m, record)
    })
}

fn insert(m: &mut Mips, record: Record) -> u64 {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let_go(&mut m.store, &record);
            return HANDLE;
        }
    };
    let slot = &mut m.slots[index as usize];
    slot.record = Some(record);
    handle_of(index, slot.generation)
}

fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

fn free(m: &mut Mips, handle: u64) {
    let Some((index, _)) = parts(handle) else { return };
    let Some(slot) = m.slots.get_mut(index as usize) else { return };
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    crate::texevents::handle_released(handle);
}

pub fn set_levels(handle: u64, first: u32) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("set_levels({handle:#x}, {first})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        let first = effective_first(r, first);
        let before = r.target;
        add(if first < before { GROWN } else { SHRUNK }, 1);
        if let Some(c) = r.range.content {
            let mut levels = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
            levels.get_or_insert_with(Levels::default).set((c.path, c.index), before, first, crate::host::now_ms());
        }
        open_change(&mut m.store, r, first, (first, before.max(first)));
    });
}

pub(crate) const AGAIN_MS: u64 = 60_000;

#[derive(Default)]
struct Levels {
    gone: HashMap<(u32, u32), (u32, u32, u64)>,
    counts: [u64; 2],
}

static LEVELS: Mutex<Option<Levels>> = Mutex::new(None);

impl Levels {
    fn set(&mut self, of: (u32, u32), before: u32, first: u32, now: u64) {
        let late = |at: u64| now.saturating_sub(at) > AGAIN_MS;
        if first > before {
            self.counts[0] += u64::from(first - before);
            if self.gone.len() >= 8192 {
                self.gone.retain(|_, g| !late(g.2));
            }
            let had = self.gone.get(&of).filter(|g| !late(g.2)).map_or(before, |g| g.0.min(before));
            self.gone.insert(of, (had, first, now));
        } else if first < before
            && let Some((had, left, at)) = self.gone.remove(&of)
            && !late(at)
        {
            self.counts[1] += u64::from(left.min(before).saturating_sub(first.max(had)));
        }
    }
}

pub(crate) fn levels_dropped() -> [u64; 2] {
    LEVELS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or([0; 2], |l| l.counts)
}

#[test]
fn levels_that_come_back_within_a_minute_are_counted() {
    let mut levels = Levels::default();
    levels.set((1, 1), 0, 2, 1_000);
    levels.set((1, 1), 2, 1, 2_000);
    assert_eq!(levels.counts, [2, 1], "one of two came back");
    levels.set((1, 2), 0, 1, 1_000);
    levels.set((1, 2), 1, 0, 1_001 + AGAIN_MS);
    assert_eq!(levels.counts, [3, 1], "too late");
    levels.set((1, 3), 1, 2, 5_000);
    levels.set((1, 3), 2, 4, 6_000);
    levels.set((1, 3), 4, 0, 7_000);
    assert_eq!(levels.counts, [6, 4]);
    levels.set((9, 9), 3, 0, 8_000);
    assert_eq!(levels.counts, [6, 4], "nothing was let go");
}

pub fn wants_reads(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.found),
        Err(_) => true,
    })
}

pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
}

pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    let memory = Memory::zeroed(len as usize);
    with_mips(move |m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        let at = memory.at;
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: BTreeMap::new(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

pub fn issued(handle: u64) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("issued({handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => c.issued = true,
            None => return premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open")),
        }
        advance(&mut m.store, handle, r);
    });
}

pub fn reads_pending(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

pub fn release(handle: u64) {
    with_mips(|m| {
        let pending = match mip_record(m, handle) {
            Ok(r) => r.changes.iter().any(|c| c.open > 0),
            Err(kind) => return premise(kind, || format!("release({handle:#x})")),
        };
        if pending {
            premise(UNLANDED, || format!("handle {handle:#x} released with reads still to land (dropped as they land)"));
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, handle) {
            let_go(&mut m.store, r);
        }
        free(m, handle);
    });
}

fn let_go(store: &mut Store, r: &Record) {
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        store.release(name, hosted);
    }
}

pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    view_of(&resource, &desc, slot, false);
}

pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let _zone = leila_tracy::zone_fine!("mips: a view of a handle");
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = crate::resource::first_mip(desc);
    with_mips(|m| match record(m, handle) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if crate::resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            if let Some((shown, ..)) = r.shown
                && first < shown
                && r.changes.iter().any(|c| c.first <= first)
            {
                premise(UNLANDED, || {
                    format!("a view of handle {handle:#x} from level {first}, whose reads have not all landed (shown from {shown})")
                });
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, View::Placed(false, *resource, *desc));
    }
}

pub enum Destination {
    Title,
    Buffer(Hold),
    Refused,
}

pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips(|m| {
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> =
        landed.range(..=to).rev().take_while(|&(_, &end)| end >= from).map(|(&s, &e)| (s, e)).collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<leila_formats::texture::Layout>, u32)>;
    let complete = with_mips(|m| {
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        if from + len > size {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        }
        let (added, twice) = cover(&mut b.landed, from, from + len);
        b.covered += added;
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        if b.failed {
            premise(UNLANDED, || format!("a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"));
        }
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), b.failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted_layout(&r.key, c.first), c.first));
            return Some((b, Work::Change { id, shape, hosted, new: c.new, cpu, image, origin }));
        }
        c.open -= 1;
        advance(&mut m.store, handle, r);
        None
    });
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let shifted_image = |image: Image| match image {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true, false);
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check(), true);
            if d.upload.is_some() || !d.gpu.is_empty() {
                made_ahead(&hosted);
            }
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    drop(b);
    with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        if let Some(upload) = d.upload {
            queue([upload]);
        }
        queue(d.gpu);
        for (slice, image) in d.cpu {
            r.cpu_slices.insert(slice, image);
        }
        if r.range.cpu_read && r.cpu_image.is_none() {
            r.cpu_image = cpu_image_of(r, &shape);
        }
        let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else { return };
        c.done.extend(d.done);
        c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
        c.open -= 1;
        advance(&mut m.store, handle, r);
    });
}

fn made_ahead(hosted: &Arc<Hosted>) {
    if hosted.made().is_some() || hosted.unmade() || !hosted.give_early() {
        return;
    }
    static MAKER: OnceLock<Option<Ahead<Arc<Hosted>>>> = OnceLock::new();
    let maker = MAKER.get_or_init(|| Ahead::start("leila-mips-textures", EARLY_MOST as usize, make_early));
    let given = maker.as_ref().map_or(Given::Stopped, |maker| maker.give(hosted.clone()));
    if given != Given::Queued {
        add(if given == Given::Full { EARLY_FULL } else { EARLY_NO_THREAD }, 1);
        hosted.not_given_early();
    }
}

fn make_early(hosted: Arc<Hosted>) {
    use crate::texevents::MadeEarly;
    if Arc::strong_count(&hosted) <= 1 {
        add(EARLY_UNHELD, 1);
        hosted.early_dealt_with();
        return;
    }
    let room = hosted
        .bytes_estimate()
        .is_some_and(|bytes| crate::texevents::early_has_room(bytes, EARLY_MOST, EARLY_BYTES_MOST));
    if !room {
        let full = crate::texevents::early_undrained().count >= EARLY_MOST;
        add(if full { EARLY_HELD_BACK } else { EARLY_HELD_BYTES }, 1);
        hosted.not_given_early();
        return;
    }
    let made = hosted.make_early();
    add(
        match made {
            MadeEarly::Made => EARLY_MADE,
            MadeEarly::NotMade => EARLY_NOT_MADE,
            MadeEarly::Already => EARLY_ALREADY,
        },
        1,
    );
    hosted.early_dealt_with();
}

const EARLY_MOST: u64 = 256;

const EARLY_BYTES_MOST: u64 = 64 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Given {
    Queued,
    Full,
    Stopped,
}

struct Ahead<T> {
    to: std::sync::mpsc::SyncSender<T>,
    name: &'static str,
    stop_said: std::sync::atomic::AtomicBool,
}

impl<T: Send + 'static> Ahead<T> {
    fn start(name: &'static str, most: usize, work: impl Fn(T) + Send + 'static) -> Option<Ahead<T>> {
        let (to, from) = std::sync::mpsc::sync_channel::<T>(most);
        let run = move || {
            leila_tracy::thread_name(name);
            let mut panics = 0u64;
            while let Ok(thing) = from.recv() {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(thing))).is_err() {
                    panics += 1;
                    if panics == 1 {
                        tracing::error!("{name}: its work panicked; it goes on with the next (said once; counted)");
                    }
                    add(EARLY_PANICKED, 1);
                }
            }
        };
        match std::thread::Builder::new().name(name.into()).spawn(run) {
            Ok(_) => Some(Ahead { to, name, stop_said: Default::default() }),
            Err(e) => {
                tracing::warn!(error = %e, "{name}: no thread of its own: its work is left undone");
                None
            }
        }
    }

    fn give(&self, thing: T) -> Given {
        match self.to.try_send(thing) {
            Ok(()) => Given::Queued,
            Err(std::sync::mpsc::TrySendError::Full(_)) => Given::Full,
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                if !self.stop_said.swap(true, Relaxed) {
                    let name = self.name;
                    tracing::error!("{name}: its thread stopped: its work is left undone from here on (said once)");
                }
                Given::Stopped
            }
        }
    }
}

const PLACEMENT: u64 = 512;

struct Detiled {
    upload: Option<Op>,
    gpu: Vec<Op>,
    base: *const u8,
    done: Vec<(u32, u32)>,
    misplaced: bool,
    cpu: Vec<(u32, Vec<u8>)>,
    hashes: Vec<((u32, u32), u64)>,
}

unsafe fn piece_hash(data: *const u8, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> u64 {
    let mut h = blake3::Hasher::new();
    let (rows, pitch) = (rows as usize, f.Footprint.RowPitch as usize);
    for row in 0..f.Footprint.Depth as usize * rows {
        h.update(unsafe { std::slice::from_raw_parts(data.add(f.Offset as usize + row * pitch), row_bytes as usize) });
    }
    let bytes = h.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

fn shifted_layout(key: &[u32; 14], first: u32) -> Option<leila_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    crate::resource::placed_layout(&k)
}

fn place(layout: &leila_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

fn subresource(shape: &Shape, hosted: &Hosted, level: u32, slice: u32) -> Option<u32> {
    let (base, held) = shape.levels();
    if level < held.max(base) {
        return None;
    }
    let d = hosted.desc();
    let mips = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

fn footprint(d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
    let host = crate::host::host()?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
    unsafe {
        host.device.GetCopyableFootprints(
            d,
            sub,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut bytes),
        );
    }
    (bytes != u64::MAX && bytes > 0).then_some((footprint, rows, row_bytes, bytes))
}

fn relocated(
    layout: &leila_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> leila_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        m.offset = if pieces.contains(&(level as u32 + shift, slice)) { place(layout, level as u32, slice).0 - offset } else { 0 };
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(leila_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
    gpu: bool,
) -> Detiled {
    let _zone = leila_tracy::zone!("mips: detile a read");
    let mut d = Detiled {
        upload: None,
        gpu: Vec::new(),
        base: std::ptr::null(),
        done: Vec::new(),
        misplaced: false,
        cpu: Vec::new(),
        hashes: Vec::new(),
    };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == leila_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let end = offset + len;
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 1 } else { layout.slices };
    let mut pieces = Vec::new();
    for level in new.0.max(shift)..new.1.min(layout.desc.mips + shift) {
        for slice in 0..slices {
            if whole {
                pieces.push((level, slice));
                continue;
            }
            let (a, b) = place(layout, level - shift, slice);
            if a >= offset && b <= end {
                pieces.push((level, slice));
            } else if a < end && b > offset {
                d.misplaced = true;
            }
        }
    }
    if pieces.is_empty() {
        d.misplaced = true;
        return d;
    }
    let mut parts = Vec::with_capacity(pieces.len());
    let mut total = 0u64;
    for &(level, slice) in &pieces {
        let Some(sub) = subresource(shape, hosted, level, slice) else {
            d.misplaced = true;
            continue;
        };
        let Some((mut f, rows, row_bytes, n)) = footprint(hosted.desc(), sub) else {
            d.misplaced = true;
            continue;
        };
        total = total.next_multiple_of(PLACEMENT);
        f.Offset = total;
        total += n;
        parts.push((level, slice, sub, f, rows, row_bytes, n));
    }
    if parts.is_empty() {
        return d;
    }
    if gpu && !cpu && !hashes && crate::detile_gpu::enabled() {
        let mut here = Vec::with_capacity(parts.len());
        for (level, slice, sub, f, rows, row_bytes, n) in parts {
            let prepared = (|| {
                let m = &layout.mips[(level - shift) as usize];
                if rows != m.height || row_bytes != u64::from(m.width) * u64::from(layout.desc.element_bytes) || f.Footprint.Depth != 1 {
                    return None;
                }
                let (start, end) = place(layout, level - shift, slice);
                let source = bytes.get(usize::try_from(start.checked_sub(offset)?).ok()?..usize::try_from(end.checked_sub(offset)?).ok()?)?;
                crate::detile_gpu::prepare(layout, level - shift, source, f, n)
            })();
            match prepared {
                Some(prepared) => {
                    d.done.push((level, slice));
                    add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
                    d.gpu.push(Op::GpuUpload { into: hosted.clone(), subresource: sub, prepared });
                }
                None => here.push((level, slice, sub, f, rows, row_bytes, n)),
            }
        }
        if here.is_empty() {
            return d;
        }
        total = 0;
        for p in &mut here {
            total = total.next_multiple_of(PLACEMENT);
            p.3.Offset = total;
            total += p.6;
        }
        parts = here;
    }
    let Some((buffer, at, data)) = crate::texevents::upload_memory(total) else {
        add(NO_UPLOAD, 1);
        return d;
    };
    let mut copies = Vec::with_capacity(parts.len());
    let slices: BTreeSet<u32> = parts.iter().map(|p| p.1).collect();
    let mut these: Vec<&(u32, u32, u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> = Vec::new();
    let mut detile_parts: Vec<crate::texture::Part> = Vec::new();
    for slice in slices {
        let relocated_layout;
        let (r, in_layout) = if whole {
            (layout, slice)
        } else {
            relocated_layout = relocated(layout, slice, offset, len, &pieces, shift);
            (&relocated_layout, 0)
        };
        these.clear();
        these.extend(parts.iter().filter(|p| p.1 == slice));
        detile_parts.clear();
        detile_parts.extend(these.iter().map(|&&(mip, _, _, footprint, rows, _, _)| crate::texture::Part {
            mip: mip - shift,
            slice: in_layout,
            footprint,
            rows,
        }));
        if !crate::texture::detile_into(r, bytes, data, &detile_parts) {
            add(NOT_DETILED, 1);
            continue;
        }
        for &&(level, slice, sub, f, rows, row_bytes, _) in &these {
            d.done.push((level, slice));
            if hashes {
                d.hashes.push(((level, slice), unsafe { piece_hash(data, &f, rows, row_bytes) }));
            }
            add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
            let mut f = f;
            f.Offset += at;
            copies.push((sub, f));
        }
        if cpu && these.iter().any(|p| p.0 == 0) {
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
            let mut image = vec![0u8; row_bytes * m.height as usize];
            let slice_bytes = image.len();
            if r.detile(bytes, 0, in_layout, &mut image, row_bytes, slice_bytes).is_ok() {
                d.cpu.push((slice, image));
            }
        }
    }
    if !copies.is_empty() {
        d.upload = Some(Op::Upload { into: hosted.clone(), buffer, copies });
        d.base = data.wrapping_sub(at as usize).cast_const();
    }
    d
}

fn cpu_image_of(r: &mut Record, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (r.cpu_slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    let slices = std::mem::take(&mut r.cpu_slices);
    let bytes: Vec<u8> = slices.into_values().flatten().collect();
    Some(CpuImage {
        bytes: bytes.into(),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

fn advance(store: &mut Store, handle: u64, r: &mut Record) {
    while r.changes.front().is_some_and(|c| c.issued && c.open == 0) {
        let Some(c) = r.changes.pop_front() else { break };
        complete(store, handle, r, c);
    }
}

fn complete(store: &mut Store, handle: u64, r: &mut Record, c: Change) {
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return };
    if c.found {
        let Some(name) = c.name else { return };
        if r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted)) {
            store.release(name, &hosted);
            return;
        }
        exchange(handle, r, c.first, shape.clone(), hosted.clone(), Vec::new());
        if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old);
        }
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_whole, r.shown_hashes) = (Some(name), true, c.found_hashes);
        return;
    }
    let layout = shape.layout();
    let slices = if layout.desc.dimension == leila_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let missing = (c.new.0..c.new.1.min(layout.desc.mips))
        .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
        .filter(|p| !c.done.contains(p))
        .count();
    if missing > 0 {
        premise(PLACE, || {
            format!(
                "handle {handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it brings were in no read \
                 whole: not uploaded",
                c.new.0, c.new.1
            )
        });
    }
    if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, ..)| *first == c.first) {
        return;
    }
    let mut whole = missing == 0;
    let mut hashes = c.hashes;
    let mut ops = Vec::new();
    let kept: Vec<u32> = (c.first..layout.desc.mips).filter(|l| !(c.new.0..c.new.1).contains(l)).collect();
    if !kept.is_empty() {
        match &r.shown {
            Some((_, old_shape, old)) => {
                whole &= r.shown_whole;
                let mut subresources = Vec::new();
                let mut lacking = 0;
                #[cfg(feature = "diagnostics")]
                let mut bytes = 0;
                for &level in &kept {
                    for slice in 0..slices {
                        match (subresource(old_shape, old, level, slice), subresource(&shape, &hosted, level, slice)) {
                            (Some(from), Some(to)) => {
                                subresources.push((from, to));
                                #[cfg(feature = "diagnostics")]
                                {
                                    bytes += footprint(hosted.desc(), to).map_or(0, |f| f.3);
                                }
                                if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                                    hashes.insert((level, slice), h);
                                }
                            }
                            _ => lacking += 1,
                        }
                    }
                }
                if lacking > 0 {
                    whole = false;
                    premise(PLACE, || format!("handle {handle:#x}: {lacking} pieces of the levels it keeps are not in its texture"));
                }
                add(CARD_COPIES, subresources.len() as u64);
                #[cfg(feature = "diagnostics")]
                add(CARD_BYTES, bytes);
                if !subresources.is_empty() {
                    ops.push(Op::Copy { from: old.clone(), into: hosted.clone(), subresources });
                }
            }
            None => {
                whole = false;
                premise(PLACE, || {
                    format!("handle {handle:#x} keeps levels {kept:?} it never held (its first change brought none): not uploaded")
                });
            }
        }
    }
    exchange(handle, r, c.first, shape.clone(), hosted.clone(), ops);
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match c.name {
        Some(name) if whole => store.enter(name, r.key, &hosted, hashes.clone()).then_some(name),
        _ => None,
    };
    if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_whole, r.shown_hashes) = (indexed, whole, hashes);
}

fn exchange(handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>, mut ops: Vec<Op>) {
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    add(EXCHANGED, 1);
    let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
    crate::texevents::handle_shows(handle, r.key, first, shape, hosted);
    queued.extend(ops);
}

#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub row_bytes: u32,
    pub rows: u32,
}

pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

const GOING_FRAMES: u64 = 3;

struct DropBatch {
    started: u64,
    frame: u64,
    bytes: u64,
}

#[derive(Default)]
struct PendingDrops {
    batches: VecDeque<DropBatch>,
    bytes: u64,
}

impl PendingDrops {
    fn record(&mut self, started: u64, frame: u64, bytes: u64) {
        self.bytes += bytes;
        if let Some(last) = self.batches.back_mut()
            && last.started == started
            && last.frame == frame
        {
            last.bytes += bytes;
        } else {
            self.batches.push_back(DropBatch { started, frame, bytes });
        }
    }

    fn expire(&mut self, finished: u64, frame: u64) {
        while let Some(batch) = self.batches.front() {
            if finished < batch.started || frame < batch.frame + GOING_FRAMES {
                break;
            }
            self.bytes -= batch.bytes;
            self.batches.pop_front();
        }
    }
}

struct Stored {
    hosted: Arc<Hosted>,
    key: [u32; 14],
    users: u32,
    since: u64,
    bytes: u64,
    hashes: Option<Arc<Hashes>>,
}

#[derive(Default)]
struct Store {
    by_name: HashMap<Name, Stored>,
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    going: PendingDrops,
    looked: Option<u64>,
    limit: u64,
}

impl Store {
    fn find(&mut self, name: Name, key: &[u32; 14], texinfo: usize) -> Option<(Arc<Hosted>, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(FROM_KEPT, 1);
        } else {
            add(FROM_SHOWN, 1);
        }
        s.users += 1;
        Some((s.hosted.clone(), s.hashes.clone()))
    }

    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &Arc<Hosted>, hashes: Option<Arc<Hashes>>) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(SUPERSEDED, 1);
        }
        self.by_name.insert(name, Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, hashes });
        true
    }

    fn release(&mut self, name: Name, hosted: &Arc<Hosted>) {
        let Some(s) = self.by_name.get_mut(&name).filter(|s| Arc::ptr_eq(&s.hosted, hosted)) else { return };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let Some(bytes) = s.hosted.bytes() else {
            self.by_name.remove(&name);
            return;
        };
        self.tick += 1;
        (s.since, s.bytes) = (self.tick, bytes);
        self.kept.insert(self.tick, name);
        self.kept_bytes += bytes;
        add(KEPT_ENTERED, 1);
        self.trim();
    }

    fn trim(&mut self) {
        if self.kept.is_empty() {
            return;
        }
        let frame = crate::frame::current();
        if self.looked == Some(frame) {
            self.trim_to_limit(frame);
            return;
        }
        self.looked = Some(frame);
        self.going.expire(crate::host::finished(), frame);
        let Some(f) = crate::cardmem::figures() else {
            premise(KEPT_NO_BUDGET, || {
                "the system reports no budget for the card's memory: nothing is kept, or up to LEILA_KEPT_MIPS_MB if set"
                    .into()
            });
            self.limit = kept_limit(None, kept_cap());
            self.trim_to_limit(frame);
            return;
        };
        self.limit = kept_limit(Some(f.target()), kept_cap());
        self.trim_to_limit(frame);
        let asked = f.trim_asked(crate::cardmem::trim_capped());
        let asked = if crate::cardpack::textures() { crate::cardpack::trim_ask(asked, f.used, f.budget, crate::cardpack::hurried()) } else { asked };
        let over = f.used.saturating_sub(f.target());
        let over_target = trim_over_target_enabled();
        if self.kept.is_empty() || (asked == 0 && !(over_target && over > 0)) {
            return;
        }
        let going: u64 = self.going.bytes;
        let Some([heaps, taken]) = crate::texheap::bytes() else { return };
        let heap_free = heaps.saturating_sub(taken);
        let free = heap_free.saturating_add(going);
        let asked = if over_target && over > 0 {
            asked.max(heap_free.saturating_add(over))
        } else {
            asked
        };
        let floor = trim_floor(asked, f.reserve(), self.limit);
        let (goal, _in_reach) = trim_goal(free, self.kept_bytes, asked, floor, crate::cardmem::trim_v2() && !crate::cardroom::short());
        let _ = make_free(free, goal, || self.drop_oldest(frame));
    }

    fn trim_to_limit(&mut self, frame: u64) {
        while self.limit == 0 || self.kept_bytes > self.limit {
            if self.drop_oldest(frame).is_none() {
                break;
            }
        }
    }

    fn drop_oldest(&mut self, frame: u64) -> Option<u64> {
        let (_, name) = self.kept.pop_first()?;
        let s = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        self.going.record(crate::host::started(), frame, s.bytes);
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED, 1);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED_BYTES, s.bytes);
        Some(s.bytes)
    }
}

const KEPT_AUTO_CAP_SMALL_CARD_MAX: u64 = 12 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeptAutoCap {
    EveryCard,
    SmallCards,
    Never,
}

fn kept_auto_cap() -> KeptAutoCap {
    static MODE: std::sync::OnceLock<KeptAutoCap> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_kept_auto_cap(leila_core::switch::word("LEILA_KEPT_AUTO_CAP", &["always", "small-cards", "off"]));
        if mode != KeptAutoCap::EveryCard {
            tracing::info!(?mode, "kept mip levels: automatic ceiling (LEILA_KEPT_AUTO_CAP)");
        }
        mode
    })
}

fn parse_kept_auto_cap(word: Option<&str>) -> KeptAutoCap {
    match word {
        Some("small-cards") => KeptAutoCap::SmallCards,
        Some("off") => KeptAutoCap::Never,
        _ => KeptAutoCap::EveryCard,
    }
}

fn kept_limit_with(mode: KeptAutoCap, target: Option<u64>, cap: Option<u64>) -> u64 {
    let automatic = |target: u64| (target / 24).clamp(128 << 20, 512 << 20);
    match (cap, target) {
        (Some(cap), _) => cap,
        (None, Some(target)) => match mode {
            KeptAutoCap::EveryCard => automatic(target),
            KeptAutoCap::SmallCards if target <= KEPT_AUTO_CAP_SMALL_CARD_MAX => automatic(target),
            KeptAutoCap::SmallCards | KeptAutoCap::Never => u64::MAX,
        },
        (None, None) => 0,
    }
}

fn trim_over_target_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_MIP_TRIM_OVER_TARGET");
        if on {
            tracing::info!("kept mip levels: over the card's target, drop for the excess despite fragmented heap free space (LEILA_MIP_TRIM_OVER_TARGET)");
        }
        on
    })
}

#[cfg(test)]
fn trim_drops_needed_with(
    used: u64,
    target: u64,
    reserve: u64,
    heap_free: u64,
    going: u64,
    over_target: bool,
) -> u64 {
    let asked = used.saturating_add(reserve).saturating_sub(target);
    let need_reserve = asked.saturating_sub(heap_free.saturating_add(going));
    if over_target {
        let over = used.saturating_sub(target);
        over.saturating_sub(going).max(need_reserve)
    } else {
        need_reserve
    }
}

fn trim_goal(free: u64, kept: u64, asked: u64, floor: u64, v2: bool) -> (u64, bool) {
    let in_reach = free.saturating_add(kept) >= asked;
    if in_reach || !v2 { (asked, in_reach) } else { (floor.min(asked), false) }
}

fn trim_floor(asked: u64, reserve: u64, limit: u64) -> u64 {
    asked.min(reserve).saturating_sub(limit).max(crate::texheap::BLOCK).min(asked)
}

fn make_free(mut free: u64, asked: u64, mut drop: impl FnMut() -> Option<u64>) -> bool {
    while free < asked {
        let Some(bytes) = drop() else { return false };
        free += bytes;
    }
    true
}

#[cfg(test)]
fn trim_drops_needed(used: u64, target: u64, reserve: u64, heap_free: u64, going: u64) -> u64 {
    trim_drops_needed_with(used, target, reserve, heap_free, going, true)
}

fn kept_limit(target: Option<u64>, cap: Option<u64>) -> u64 {
    kept_limit_with(kept_auto_cap(), target, cap)
}

fn kept_cap() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = parse_kept_cap(std::env::var("LEILA_KEPT_MIPS_MB").ok().as_deref());
        if let Some(bytes) = cap {
            tracing::info!(mb = bytes >> 20, "kept mip levels: no more than this kept (LEILA_KEPT_MIPS_MB)");
        }
        cap
    })
}

fn parse_kept_cap(value: Option<&str>) -> Option<u64> {
    let mb: u64 = value?.trim().parse().ok()?;
    Some(mb.min(1 << 20) << 20)
}

#[cfg(test)]
mod trim_tests {
    use super::{kept_limit, make_free, trim_floor, trim_goal};

    const MB: u64 = 1 << 20;

    #[test]
    fn over_the_target_the_capped_ask_keeps_the_store() {
        let f = crate::cardmem::Figures { budget: 8704 * MB, system: 10000 * MB, used: 9460 * MB, small: false };
        let free = 800 * MB;
        let mut kept: Vec<u64> = vec![2 * MB; 180];
        let reached = make_free(free, f.trim_asked(true), || kept.pop());
        assert!(reached);
        assert_eq!(kept.len(), 180);
        let reached = make_free(free, f.trim_asked(false), || kept.pop());
        assert!(!reached);
        assert!(kept.is_empty());
    }

    #[test]
    fn under_the_reserve_the_capped_ask_drops_to_it() {
        let f = crate::cardmem::Figures { budget: 8704 * MB, system: 10000 * MB, used: 9460 * MB, small: false };
        let mut kept: Vec<u64> = vec![2 * MB; 180];
        assert!(make_free(500 * MB, f.trim_asked(true), || kept.pop()));
        assert_eq!(kept.len(), 180 - 22);
    }

    fn trim(free: u64, n: usize, asked: u64, floor: u64, v2: bool) -> (usize, bool, bool) {
        let mut kept: Vec<u64> = vec![2 * MB; n];
        let (goal, in_reach) = trim_goal(free, n as u64 * 2 * MB, asked, floor, v2);
        let reached = make_free(free, goal, || kept.pop());
        (n - kept.len(), reached, in_reach)
    }

    #[test]
    fn v2_keeps_the_store_when_the_ask_is_out_of_reach_and_v1_empties_it() {
        let (dropped, reached, in_reach) = trim(420 * MB, 180, 2444 * MB, 204 * MB, true);
        assert!(!in_reach);
        assert!(reached);
        assert_eq!(dropped, 0);
        let (dropped, reached, in_reach) = trim(420 * MB, 180, 2444 * MB, 204 * MB, false);
        assert!(!in_reach);
        assert!(!reached);
        assert_eq!(dropped, 180);
    }

    #[test]
    fn in_reach_both_versions_drop_to_the_ask() {
        let (d1, r1, in1) = trim(100 * MB, 100, 250 * MB, 204 * MB, true);
        let (d2, r2, in2) = trim(100 * MB, 100, 250 * MB, 204 * MB, false);
        assert!(in1 && in2 && r1 && r2);
        assert_eq!(d1, d2);
        assert_eq!(d1, 75);
    }

    #[test]
    fn floor_is_reserve_less_limit_within_bounds() {
        let asked = 544 * MB;
        let limit = kept_limit(Some(8704 * MB * 15 / 16), None);
        assert_eq!(limit, (8704 * MB * 15 / 16) / 24);
        assert_eq!(trim_floor(asked, 544 * MB, limit), 544 * MB - limit);
        assert_eq!(trim_floor(100 * MB, 544 * MB, 40 * MB), crate::texheap::BLOCK);
        assert_eq!(trim_floor(10 * MB, 544 * MB, 40 * MB), 10 * MB);
        assert_eq!(trim_floor(asked, 544 * MB, 600 * MB), crate::texheap::BLOCK);
    }
}

#[cfg(test)]
mod ahead_tests {
    use super::{Ahead, Given};
    use std::sync::{Arc, Mutex, mpsc};

    #[test]
    fn work_given_from_many_threads_is_done_on_one_in_each_givers_order() {
        let done: Arc<Mutex<Vec<(std::thread::ThreadId, usize, usize)>>> = Arc::default();
        let (finished, all_done) = mpsc::channel();
        let ahead = {
            let done = done.clone();
            Ahead::start("ahead-test", 16 * 500, move |(giver, n): (usize, usize)| {
                let mut done = done.lock().unwrap();
                done.push((std::thread::current().id(), giver, n));
                if done.len() == 16 * 500 {
                    finished.send(()).unwrap();
                }
            })
            .expect("a thread")
        };
        let ahead = Arc::new(ahead);
        let givers: Vec<_> = (0..16)
            .map(|giver| {
                let ahead = ahead.clone();
                std::thread::spawn(move || {
                    for n in 0..500 {
                        assert_eq!(ahead.give((giver, n)), Given::Queued);
                    }
                    std::thread::current().id()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        all_done.recv_timeout(std::time::Duration::from_secs(10)).expect("all done");
        let done = done.lock().unwrap();
        assert_eq!(done.len(), 16 * 500);
        let worker = done[0].0;
        assert!(done.iter().all(|&(t, _, _)| t == worker), "all on one thread");
        assert!(!givers.contains(&worker) && worker != std::thread::current().id(), "not a giver's thread");
        for giver in 0..16 {
            let order: Vec<usize> = done.iter().filter(|d| d.1 == giver).map(|d| d.2).collect();
            assert_eq!(order, (0..500).collect::<Vec<_>>(), "giver {giver} in order");
        }
    }

    #[test]
    fn past_the_most_waiting_a_thing_is_not_taken() {
        let (go, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (done, all_done) = mpsc::channel();
        let ahead = Ahead::start("ahead-test-most", 2, move |n: u32| {
            wait.lock().unwrap().recv().unwrap();
            done.send(n).unwrap();
        })
        .expect("a thread");
        let given: Vec<Given> = (0..8).map(|n| ahead.give(n)).collect();
        let queued = given.iter().filter(|&&g| g == Given::Queued).count();
        assert!((2..=3).contains(&queued), "{given:?}");
        assert!(given[queued..].iter().all(|&g| g == Given::Full), "{given:?}");
        for _ in 0..queued {
            go.send(()).unwrap();
        }
        let ten = std::time::Duration::from_secs(10);
        let got: Vec<u32> = (0..queued).map(|_| all_done.recv_timeout(ten).unwrap()).collect();
        assert_eq!(got, (0..queued as u32).collect::<Vec<_>>());
    }

    #[test]
    fn a_panic_in_the_work_does_not_stop_the_thread() {
        let (done, all_done) = mpsc::channel();
        let ahead = Ahead::start("ahead-test-panic", 4, move |n: u32| {
            if n == 0 {
                panic!("the work panics");
            }
            done.send(n).unwrap();
        })
        .expect("a thread");
        assert_eq!(ahead.give(0), Given::Queued);
        assert_eq!(ahead.give(1), Given::Queued);
        assert_eq!(all_done.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), 1);
        assert_eq!(ahead.give(2), Given::Queued);
        assert_eq!(all_done.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), 2);
    }
}

#[cfg(test)]
mod kept_cap_tests {
    use super::{
        GOING_FRAMES, KEPT_AUTO_CAP_SMALL_CARD_MAX, KeptAutoCap, PendingDrops, kept_limit, kept_limit_with,
        parse_kept_auto_cap, parse_kept_cap, trim_drops_needed, trim_drops_needed_with,
    };

    #[test]
    fn a_burst_of_drops_shares_one_entry_until_both_deadlines_pass() {
        let mut pending = PendingDrops::default();
        for _ in 0..1024 {
            pending.record(9, 1, 4096);
        }
        assert_eq!(pending.batches.len(), 1);
        pending.record(10, 1, 32);
        pending.record(10, 2, 64);
        pending.expire(9, GOING_FRAMES);
        assert_eq!(pending.bytes, (4 << 20) + 96);
        pending.expire(9, 1 + GOING_FRAMES);
        assert_eq!(pending.bytes, 96);
        pending.expire(10, 1 + GOING_FRAMES);
        assert_eq!(pending.bytes, 64);
        pending.expire(10, 2 + GOING_FRAMES);
        assert_eq!(pending.bytes, 0);
        assert!(pending.batches.is_empty());
    }

    #[test]
    fn over_the_target_drops_for_the_excess_despite_fragmented_heap_free_space() {
        let gib = 1u64 << 30;
        let (used, target, reserve, heap_free) = (7 * gib + (300 << 20), 7 * gib, 448 << 20, gib);
        assert_eq!(trim_drops_needed_with(used, target, reserve, heap_free, 0, false), 0);
        assert_eq!(trim_drops_needed_with(used, target, reserve, heap_free, 0, true), 300 << 20);
        assert_eq!(trim_drops_needed_with(used, target, reserve, heap_free, 100 << 20, true), 200 << 20);
        assert_eq!(trim_drops_needed_with(used, target, reserve, heap_free, 400 << 20, true), 0);
    }

    #[test]
    fn at_or_under_the_target_the_over_target_rule_changes_nothing() {
        let gib = 1u64 << 30;
        let target = 7 * gib;
        let reserve = 448 << 20;
        let used = target - (100 << 20);
        let expect = reserve - (100 << 20);
        for over in [false, true] {
            assert_eq!(trim_drops_needed_with(used, target, reserve, 0, 0, over), expect);
            assert_eq!(trim_drops_needed_with(used, target, reserve, 0, 64 << 20, over), expect - (64 << 20));
            assert_eq!(trim_drops_needed_with(used, target, reserve, expect, 0, over), 0);
        }
        assert_eq!(trim_drops_needed_with(target, target, reserve, reserve, 0, true), 0);
        let used2 = target + (512 << 20);
        let plenty = reserve + (512 << 20) + (64 << 20);
        assert_eq!(trim_drops_needed_with(used2, target, reserve, plenty, 0, false), 0);
        assert_eq!(trim_drops_needed_with(used2, target, reserve, plenty, 0, true), 512 << 20);
        assert_eq!(trim_drops_needed_with(used2, target, reserve, 0, 0, true), (512 << 20) + reserve);
    }

    #[test]
    fn the_mip_ceiling_scales_with_the_target_and_honours_explicit_limits() {
        assert_eq!(kept_limit(Some(0), None), 128 << 20);
        assert_eq!(kept_limit(Some(7680 << 20), None), 320 << 20);
        assert_eq!(kept_limit(Some(u64::MAX), None), 512 << 20);
        assert_eq!(kept_limit(Some(7680 << 20), Some(0)), 0);
        assert_eq!(kept_limit(Some(7680 << 20), Some(1024 << 20)), 1024 << 20);
    }

    #[test]
    fn with_no_card_budget_only_an_explicit_limit_keeps_anything() {
        assert_eq!(kept_limit(None, None), 0);
        assert_eq!(kept_limit(None, Some(256 << 20)), 256 << 20);
        assert_eq!(kept_limit(None, Some(0)), 0);
    }

    #[test]
    fn the_cap_is_megabytes_and_unset_or_unreadable_is_no_cap() {
        assert_eq!(parse_kept_cap(None), None);
        assert_eq!(parse_kept_cap(Some("")), None);
        assert_eq!(parse_kept_cap(Some("lots")), None);
        assert_eq!(parse_kept_cap(Some("-1")), None);
        assert_eq!(parse_kept_cap(Some(" 512 ")), Some(512 << 20));
        assert_eq!(parse_kept_cap(Some("0")), Some(0));
        assert_eq!(parse_kept_cap(Some("18446744073709551615")), Some(1 << 40));
    }

    #[test]
    fn the_auto_cap_mode_bounds_only_the_cards_it_names() {
        const GIB: u64 = 1 << 30;
        assert_eq!(kept_limit_with(KeptAutoCap::EveryCard, Some(22 * GIB), None), 512 << 20);
        assert_eq!(kept_limit_with(KeptAutoCap::SmallCards, Some(22 * GIB), None), u64::MAX);
        assert_eq!(kept_limit_with(KeptAutoCap::SmallCards, Some(16 * GIB), None), u64::MAX);
        assert_eq!(
            kept_limit_with(KeptAutoCap::SmallCards, Some(KEPT_AUTO_CAP_SMALL_CARD_MAX), None),
            512 << 20
        );
        assert_eq!(kept_limit_with(KeptAutoCap::SmallCards, Some(8 * GIB), None), (8 * GIB) / 24);
        assert_eq!(kept_limit_with(KeptAutoCap::SmallCards, Some(22 * GIB), Some(1024 << 20)), 1024 << 20);
        assert_eq!(kept_limit_with(KeptAutoCap::Never, Some(8 * GIB), Some(0)), 0);
        assert_eq!(kept_limit_with(KeptAutoCap::Never, Some(8 * GIB), None), u64::MAX);
        assert_eq!(kept_limit_with(KeptAutoCap::Never, None, None), 0);
        assert_eq!(parse_kept_auto_cap(None), KeptAutoCap::EveryCard);
        assert_eq!(parse_kept_auto_cap(Some("always")), KeptAutoCap::EveryCard);
        assert_eq!(parse_kept_auto_cap(Some("small-cards")), KeptAutoCap::SmallCards);
        assert_eq!(parse_kept_auto_cap(Some("off")), KeptAutoCap::Never);
    }

    #[test]
    fn over_target_evicts_even_when_fragmented_heap_free_exceeds_asked() {
        const MB: u64 = 1 << 20;
        assert_eq!(trim_drops_needed(12_000 * MB, 14_000 * MB, 900 * MB, 0, 0), 0);
        assert_eq!(trim_drops_needed(13_500 * MB, 14_000 * MB, 900 * MB, 100 * MB, 0), 300 * MB);
        assert_eq!(trim_drops_needed(13_500 * MB, 14_000 * MB, 900 * MB, 500 * MB, 0), 0);
        assert_eq!(trim_drops_needed(14_500 * MB, 14_000 * MB, 900 * MB, 1_500 * MB, 0), 500 * MB);
        assert_eq!(trim_drops_needed(14_500 * MB, 14_000 * MB, 900 * MB, 1_500 * MB, 200 * MB), 300 * MB);
        assert_eq!(trim_drops_needed(14_500 * MB, 14_000 * MB, 900 * MB, 1_500 * MB, 500 * MB), 0);
        assert_eq!(trim_drops_needed(14_500 * MB, 14_000 * MB, 900 * MB, 0, 100 * MB), 1_300 * MB);
        assert_eq!(trim_drops_needed(u64::MAX, u64::MAX - 10, 100, u64::MAX, 0), 10);
    }

    #[test]
    fn over_target_eviction_is_opt_in_and_off_matches_the_legacy_rule() {
        const MB: u64 = 1 << 20;
        assert_eq!(
            trim_drops_needed_with(14_500 * MB, 14_000 * MB, 900 * MB, 1_500 * MB, 0, false),
            0
        );
        assert_eq!(
            trim_drops_needed_with(14_500 * MB, 14_000 * MB, 900 * MB, 1_500 * MB, 0, true),
            500 * MB
        );
        assert_eq!(
            trim_drops_needed_with(14_500 * MB, 14_000 * MB, 900 * MB, 0, 100 * MB, false),
            1_300 * MB
        );
    }
}
pub(crate) fn kept_bytes() -> u64 {
    with_mips(|m| m.store.kept_bytes)
}

static SUBMISSION_TRIMMED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn submission() {
    if SUBMISSION_TRIMMED.load(Relaxed) <= crate::frame::current() {
        trim_store_for_submission(&MIPS, &SUBMISSION_TRIMMED, crate::frame::current, Store::trim);
    }
}

fn trim_store_for_submission(
    mips: &Mutex<Option<Mips>>,
    trimmed: &AtomicU64,
    frame: impl FnOnce() -> u64,
    trim: impl FnOnce(&mut Store),
) {
    let mut mips = mips.lock().unwrap_or_else(|e| e.into_inner());
    let checked = frame() + 1;
    if trimmed.load(Relaxed) < checked {
        trim(&mut mips.get_or_insert_with(Mips::default).store);
        trimmed.store(checked, Relaxed);
    }
}

#[cfg(test)]
mod submission_tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn mip_submissions_in_the_same_title_frame_skip_rechecking_the_store() {
        let mips = Mutex::new(None);
        let trimmed = AtomicU64::new(0);
        let mut checks = 0;
        for frame in [0, 0, 0, 1, 1, 3, 2, 3] {
            trim_store_for_submission(&mips, &trimmed, || frame, |_| checks += 1);
        }
        assert_eq!(checks, 3);
    }

    #[test]
    fn concurrent_mip_submissions_recheck_under_the_store_lock() {
        let mips = Mutex::new(None);
        let trimmed = AtomicU64::new(0);
        let frame = AtomicU64::new(0);
        let checks = AtomicU64::new(0);
        let ready = Barrier::new(3);
        let wait = Barrier::new(3);

        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    assert!(trimmed.load(Relaxed) <= frame.load(Relaxed));
                    ready.wait();
                    wait.wait();
                    trim_store_for_submission(&mips, &trimmed, || frame.load(Relaxed), |_| {
                        checks.fetch_add(1, Relaxed);
                    });
                });
            }
            ready.wait();
            frame.store(1, Relaxed);
            wait.wait();
        });

        assert_eq!(checks.load(Relaxed), 1);
        assert_eq!(trimmed.load(Relaxed), 2);
    }
}

fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LEILA_KEPT_CHECK").is_some_and(|v| v == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    pub texture: usize,
    pub desc: [u32; 14],
    pub memory: usize,
    pub size: u64,
    pub row_prefix_len: usize,
}

struct Loading {
    field: bool,
    told: bool,
    objects: u32,
    had_object: bool,
    row_prefix: Option<Arc<[u8]>>,
    small: Option<Arc<Small>>,
    unsent: Option<Unsent>,
    sent: bool,
    moved_from: Option<Arc<Hosted>>,
    landing: Option<Arc<Land>>,
}

struct Land(Mutex<bool>, Condvar);

impl Land {
    fn fresh() -> Self {
        Land(Mutex::new(false), Condvar::new())
    }

    fn land(&self) {
        let mut done = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        self.1.notify_all();
    }

    fn wait(&self) {
        let mut done = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            done = self.1.wait(done).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct Unsent {
    buffer: ID3D12Resource,
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
unsafe impl Send for Unsent {}

thread_local! {
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn hand_out_loaded(l: &Loaded) -> u64 {
    let _zone = leila_tracy::zone!("mips: a loaded texture handed out");
    add(LOADED_HANDED, 1);
    let key = crate::resource::placed_desc_key(&l.desc);
    let shape = crate::texevents::handle_shape(&key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = l.texture;
    let bytes: &[u8] = if l.memory == 0 || l.size == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) }
    };
    let prefix_len = l.row_prefix_len.min(bytes.len());
    let row_prefix = (prefix_len != 0).then(|| Arc::from(&bytes[..prefix_len]));
    let detile_possible = hosted.is_some() && !bytes.is_empty();
    let cap = staged_cap();
    let staged = detile_possible.then(|| STAGED.fetch_add(bytes.len(), Relaxed)).unwrap_or(0);
    let defer = detile_possible && staged_fits(staged, bytes.len(), cap);
    if detile_possible && !defer {
        STAGED.fetch_sub(bytes.len(), Relaxed);
    }
    let land = defer.then(Land::fresh).map(Arc::new);
    let range = Range {
        kind: Kind::Whole,
        texinfo: l.texture,
        class: 0,
        desc: l.desc,
        first: 0,
        size: l.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record {
        range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: 0,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: Some(Box::new(Loading {
            field: false,
            told: false,
            objects: 0,
            had_object: false,
            row_prefix,
            small: shape.as_deref().zip(hosted.as_deref()).and_then(|(shape, hosted)| keep_small(shape, hosted, bytes)),
            unsent: None,
            sent: false,
            moved_from: None,
            landing: land.clone(),
        })),
    };
    let mut job = defer.then(|| {
        let shape = shape.as_ref().expect("a deferred detile's shape");
        let hosted = hosted.as_ref().expect("a deferred detile's texture");
        Job {
            handle: 0,
            named: texture,
            shape: shape.clone(),
            hosted: hosted.clone(),
            bytes: Arc::from(bytes),
            mips: shape.layout().desc.mips,
            size: bytes.len(),
            land: land.expect("a deferred detile's landing"),
        }
    });
    let mut ops = Vec::new();
    match (&shape, &hosted) {
        (Some(shape), Some(hosted)) if !bytes.is_empty() => {
            record.shown = Some((0, shape.clone(), hosted.clone()));
            if job.is_none() {
                let mips = shape.layout().desc.mips;
                let d = detile(shape, hosted, (0, mips), 0, bytes, false, None, LOADED_BYTES, false, false);
                if d.upload.is_some() {
                    made_ahead(hosted);
                }
                let layout = shape.layout();
                let slices = if layout.desc.dimension == leila_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
                let missing = (mips * slices) as usize - d.done.len().min((mips * slices) as usize);
                if d.misplaced || missing > 0 {
                    premise(PLACE, || {
                        format!(
                            "loaded texture {texture:#x}: {missing} of its (level, slice) pieces are not in its {:#x} bytes \
                             where the layout puts them (size {:#x}): not uploaded",
                            l.size, layout.size
                        )
                    });
                }
                if let Some(Op::Upload { buffer, copies, .. }) = &d.upload
                    && let Some(loading) = record.loaded.as_mut()
                {
                    loading.unsent = Some(Unsent { buffer: buffer.clone(), base: d.base, copies: copies.clone() });
                }
                if d.upload.is_none()
                    && let Some(loading) = record.loaded.as_mut()
                {
                    loading.sent = true;
                }
                ops.extend(d.upload);
                ops.push(Op::Shows { handle: 0, hosted: hosted.clone() });
            }
        }
        _ => premise(PLACE, || {
            format!(
                "the layout library knows no console layout of loaded texture {texture:#x}'s description, or it has \
                 no bytes: it is not uploaded"
            )
        }),
    }
    let handle = with_mips(|m| {
        let handle = insert(m, record);
        if handle == HANDLE {
            return handle;
        }
        if let (Some(shape), Some(hosted)) = (&shape, &hosted) {
            if job.is_some() {
                crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
            } else if let Some(Op::Shows { handle: h, .. }) = ops.last_mut() {
                *h = handle;
                let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
                crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
                queued.extend(ops);
            }
        }
        handle
    });
    if handle == HANDLE {
        if let Some(job) = job.take() {
            STAGED.fetch_sub(job.size, Relaxed);
            job.land.land();
        }
        return HANDLE;
    }
    if let Some(job) = job.as_mut() {
        job.handle = handle;
    }
    if let Some(job) = job.take() {
        match send_detile(job) {
            Ok(()) => add(DEFERRED, 1),
            Err(job) => {
                add(FALLBACK, 1);
                let landed =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_detile(&job))).is_ok();
                if !landed {
                    detile_failed(job.handle);
                }
                STAGED.fetch_sub(job.size, Relaxed);
                job.land.land();
            }
        }
    }
    NOTES.with(|n| n.borrow_mut().push((handle, l.memory, l.size as usize)));
    handle
}

static STAGED: AtomicUsize = AtomicUsize::new(0);

const STAGED_BUDGET_MAX: usize = 256 << 20;

const STAGED_BUDGET_MIN: usize = 32 << 20;

const STAGED_BUDGET_SHARE: u64 = 8;

fn staged_memory_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_STAGED_MEMORY_GUARD");
        if on {
            tracing::info!("mips: staged detile snapshots are capped by commit headroom too (LEILA_STAGED_MEMORY_GUARD)");
        }
        on
    })
}

fn staged_cap_for(avail_phys: Option<u64>, commit_headroom: Option<u64>, guard: bool) -> usize {
    let share = |bytes: u64| usize::try_from(bytes / STAGED_BUDGET_SHARE).unwrap_or(STAGED_BUDGET_MAX);
    if !guard {
        return match avail_phys {
            Some(avail) => share(avail).clamp(STAGED_BUDGET_MIN, STAGED_BUDGET_MAX),
            None => STAGED_BUDGET_MAX,
        };
    }
    let tightest = match (avail_phys, commit_headroom) {
        (None, None) => return STAGED_BUDGET_MAX,
        (Some(phys), None) => phys,
        (None, Some(commit)) => commit,
        (Some(phys), Some(commit)) => phys.min(commit),
    };
    share(tightest).min(STAGED_BUDGET_MAX)
}

fn staged_cap() -> usize {
    let guard = staged_memory_guard();
    let phys = crate::host::available_physical_ram();
    let commit = guard.then(crate::host::available_commit_headroom).flatten();
    staged_cap_for(phys, commit, guard)
}

fn staged_fits(staged: usize, add: usize, cap: usize) -> bool {
    staged.saturating_add(add) <= cap
}

struct Job {
    handle: u64,
    named: usize,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    bytes: Arc<[u8]>,
    mips: u32,
    size: usize,
    land: Arc<Land>,
}

fn send_detile(job: Job) -> Result<(), Job> {
    static THREAD: OnceLock<Option<Mutex<mpsc::Sender<Job>>>> = OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        let (send, receive) = mpsc::channel::<Job>();
        let work = move || {
            crate::host::frame_thread();
            for job in receive {
                let landed =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_detile(&job))).is_ok();
                if !landed {
                    detile_failed(job.handle);
                }
                STAGED.fetch_sub(job.size, Relaxed);
                job.land.land();
            }
        };
        match std::thread::Builder::new().name("leila-detile".into()).spawn(work) {
            Ok(_) => Some(Mutex::new(send)),
            Err(e) => {
                tracing::warn!("mips: no detile thread, loaded textures detile on the placing thread: {e}");
                None
            }
        }
    });
    match thread {
        Some(send) => send_or_take(send, job),
        None => Err(job),
    }
}

fn send_or_take<T>(send: &Mutex<mpsc::Sender<T>>, value: T) -> Result<(), T> {
    let send = send.lock().unwrap_or_else(|e| e.into_inner());
    send.send(value).map_err(|e| e.0)
}

fn run_detile(job: &Job) {
    let live = with_mips(|m| record(m, job.handle).is_ok());
    if !live {
        return;
    }
    let d = detile(&job.shape, &job.hosted, (0, job.mips), 0, &job.bytes, false, None, LOADED_BYTES, false, false);
    if d.upload.is_some() {
        made_ahead(&job.hosted);
    }
    let layout = job.shape.layout();
    let slices = if layout.desc.dimension == leila_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let missing = (job.mips * slices) as usize - d.done.len().min((job.mips * slices) as usize);
    if d.misplaced || missing > 0 {
        premise(PLACE, || {
            format!(
                "loaded texture {:#x}: {missing} of its (level, slice) pieces are not in its {:#x} bytes \
                 where the layout puts them (size {:#x}): not uploaded",
                job.named, job.bytes.len(), layout.size
            )
        });
    }
    let base = d.base;
    let (ops, unsent) = loaded_ops(job.handle, d.upload, base, &job.hosted);
    publish_detiled(job.handle, ops, unsent);
}

fn publish_detiled(handle: u64, ops: Vec<Op>, unsent: Option<Unsent>) -> bool {
    with_mips(|m| match record(m, handle) {
        Ok(r) => match r.loaded.as_mut() {
            Some(l) => {
                let no_upload = unsent.is_none();
                if let Some(u) = unsent {
                    l.unsent = Some(u);
                }
                l.landing = None;
                if no_upload {
                    l.sent = true;
                }
                queue(ops);
                true
            }
            None => false,
        },
        Err(_) => false,
    })
}

fn detile_failed(handle: u64) {
    with_mips(|m| {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
        {
            l.landing = None;
            if l.unsent.is_none() {
                l.sent = true;
            }
        }
    });
}

fn loaded_ops(handle: u64, upload: Option<Op>, base: *const u8, hosted: &Arc<Hosted>) -> (Vec<Op>, Option<Unsent>) {
    let unsent = match &upload {
        Some(Op::Upload { buffer, copies, .. }) => Some(Unsent { buffer: buffer.clone(), base, copies: copies.clone() }),
        _ => None,
    };
    let mut ops = Vec::with_capacity(2);
    if let Some(op) = upload {
        ops.push(op);
    }
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    (ops, unsent)
}

#[cfg(test)]
mod loaded_detile_tests {
    use super::{
        detile_failed, publish_detiled, send_or_take, staged_cap, staged_cap_for, staged_fits, Land, STAGED,
        STAGED_BUDGET_MAX, STAGED_BUDGET_MIN,
    };
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn the_snapshot_budget_refuses_only_what_does_not_fit() {
        let cap = staged_cap();
        assert!(staged_fits(0, 256 << 20, cap));
        assert!(!staged_fits(1, 256 << 20, cap));
        assert!(staged_fits((256 << 20) - 1, 1, cap));
        assert!(!staged_fits((256 << 20) - 1, 2, cap));
        assert!(!staged_fits(0, (256 << 20) + 1, cap));
    }

    #[test]
    fn the_staged_guard_also_cuts_the_budget_to_commit_headroom() {
        let gib = 1u64 << 30;
        let mib = 1u64 << 20;
        let planned = |bytes: u64| (bytes / 8) as usize;
        assert_eq!(staged_cap_for(Some(8 * gib), Some(0), false), STAGED_BUDGET_MAX);
        assert_eq!(staged_cap_for(Some(1 * gib), Some(0), false), planned(1 * gib));
        assert_eq!(staged_cap_for(Some(0), Some(0), false), STAGED_BUDGET_MIN);
        assert_eq!(staged_cap_for(None, Some(0), false), STAGED_BUDGET_MAX);
        assert_eq!(staged_cap_for(Some(8 * gib), Some(1 * gib), true), planned(1 * gib));
        assert_eq!(staged_cap_for(Some(1 * gib), Some(8 * gib), true), planned(1 * gib));
        assert_eq!(staged_cap_for(Some(8 * gib), Some(64 * gib), true), STAGED_BUDGET_MAX);
        assert_eq!(staged_cap_for(Some(8 * gib), Some(0), true), 0);
        assert_eq!(staged_cap_for(Some(8 * gib), Some(15 * mib), true), planned(15 * mib));
        assert_eq!(staged_cap_for(Some(1 * gib), None, true), planned(1 * gib));
        assert_eq!(staged_cap_for(None, Some(1 * gib), true), planned(1 * gib));
        assert_eq!(staged_cap_for(None, None, true), STAGED_BUDGET_MAX);
    }

    #[test]
    fn the_snapshot_budget_leaves_no_trace_behind_a_refusal() {
        let cap = staged_cap();
        let was = STAGED.load(Relaxed);
        let staged = STAGED.fetch_add(1 << 20, Relaxed);
        assert!(staged_fits(staged, 1 << 20, cap));
        let staged = STAGED.fetch_add((256 << 20) + 1, Relaxed);
        assert!(!staged_fits(staged, (256 << 20) + 1, cap));
        STAGED.fetch_sub((256 << 20) + 1, Relaxed);
        STAGED.fetch_sub(1 << 20, Relaxed);
        assert_eq!(STAGED.load(Relaxed), was);
    }

    #[test]
    fn a_landing_is_told_once_and_wakes_every_waiter() {
        let land = Arc::new(Land::fresh());
        land.land();
        land.land();
        for _ in 0..4 {
            let land = land.clone();
            std::thread::spawn(move || land.wait()).join().expect("a waiter of a told landing");
        }
    }

    #[test]
    fn waiters_wait_until_a_later_landing_wakes_them() {
        let land = Arc::new(Land::fresh());
        let waiters: Vec<_> = (0..4)
            .map(|_| {
                let land = land.clone();
                std::thread::spawn(move || land.wait())
            })
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        land.land();
        land.land();
        for waiter in waiters {
            waiter.join().expect("a woken waiter");
        }
    }

    #[test]
    fn a_send_fails_whole_when_the_receiver_is_gone() {
        let (send, receive) = std::sync::mpsc::channel::<usize>();
        let send = Mutex::new(send);
        assert_eq!(send_or_take(&send, 7), Ok(()));
        assert_eq!(receive.recv(), Ok(7));
        drop(receive);
        assert_eq!(send_or_take(&send, 9), Err(9));
    }

    static NEXT: AtomicU64 = AtomicU64::new(0xE000_0000);

    fn a_loaded_record(landing: Option<Arc<Land>>) -> u64 {
        let desc = [7u32; 14];
        let record = super::Record {
            range: super::Range {
                kind: super::Kind::Whole,
                texinfo: NEXT.fetch_add(1 << 20, Relaxed) as usize,
                class: 0,
                desc,
                first: 0,
                size: 1 << 20,
                cpu_read: false,
                shifted: false,
                content: None,
            },
            key: crate::resource::placed_desc_key(&desc),
            shown: None,
            shown_name: None,
            shown_whole: false,
            shown_hashes: None,
            target: 0,
            changes: std::collections::VecDeque::new(),
            next_change: 0,
            cpu_slices: std::collections::BTreeMap::new(),
            cpu_image: None,
            loaded: Some(Box::new(super::Loading {
                field: false,
                told: false,
                objects: 0,
                had_object: false,
                row_prefix: None,
                small: None,
                unsent: None,
                sent: false,
                moved_from: None,
                landing,
            })),
        };
        let handle = super::with_mips(|m| super::insert(m, record));
        assert_ne!(handle, super::HANDLE, "the synthetic record is in");
        handle
    }

    #[test]
    fn a_failed_detile_stops_the_wait_and_says_what_is_read() {
        let handle = a_loaded_record(Some(Arc::new(Land::fresh())));
        let land = super::with_mips(|m| {
            let r = super::record(m, handle).expect("the record");
            r.loaded.as_ref().expect("the loaded record").landing.clone().expect("the landing")
        });
        let waiter = {
            let land = land.clone();
            std::thread::spawn(move || land.wait())
        };
        std::thread::sleep(Duration::from_millis(50));
        detile_failed(handle);
        land.land();
        waiter.join().expect("a woken waiter");
        let seen = super::with_mips(|m| {
            let r = super::record(m, handle).expect("the record");
            let l = r.loaded.as_ref().expect("the loaded record");
            (l.landing.is_some(), l.sent, l.unsent.is_some())
        });
        assert_eq!(seen, (false, true, false), "no wait, and the defined no-upload read");
        super::field_names(handle, false);
    }

    #[test]
    fn a_no_upload_publication_leaves_no_gap_for_its_reader() {
        let handle = a_loaded_record(Some(Arc::new(Land::fresh())));
        let land = super::with_mips(|m| {
            let r = super::record(m, handle).expect("the record");
            r.loaded.as_ref().expect("the loaded record").landing.clone().expect("the landing")
        });
        let waiter = {
            let land = land.clone();
            std::thread::spawn(move || land.wait())
        };
        std::thread::sleep(Duration::from_millis(50));
        assert!(publish_detiled(handle, Vec::new(), None), "published while it lives");
        land.land();
        waiter.join().expect("a woken waiter");
        let seen = super::with_mips(|m| {
            let r = super::record(m, handle).expect("the record");
            let l = r.loaded.as_ref().expect("the loaded record");
            (l.landing.is_some(), l.unsent.is_some(), l.sent)
        });
        assert_eq!(seen, (false, false, true), "no gap: the woken reader reads the card");
        super::field_names(handle, false);
    }

    #[test]
    fn a_gone_handle_is_owed_no_publication() {
        let handle = a_loaded_record(Some(Arc::new(Land::fresh())));
        assert!(publish_detiled(handle, Vec::new(), None), "published while it lives");
        super::field_names(handle, false);
        assert!(!publish_detiled(handle, Vec::new(), None), "a gone handle is owed nothing");
    }

    #[test]
    fn the_snapshot_cap_tracks_available_ram_within_bounds() {
        let cap = staged_cap();
        assert!((STAGED_BUDGET_MIN..=STAGED_BUDGET_MAX).contains(&cap), "cap {cap} in bounds");
        assert!(staged_fits(0, STAGED_BUDGET_MIN, cap));
        assert!(staged_fits(0, cap, cap));
        assert!(!staged_fits(0, cap + 1, cap));
    }
}

pub fn is_loaded(handle: u64) -> bool {
    with_mips(|m| record(m, handle).is_ok_and(|r| r.loaded.is_some()))
}

pub fn field_names(handle: u64, names: bool) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        let first = !l.told;
        l.told = true;
        l.field = names;
        if l.field || l.objects > 0 {
            return;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

pub(crate) enum AtHandle {
    Mip,
    Loaded(ID3D12Resource, u32),
    Refused,
}

pub(crate) fn object_asked(handle: u64, words: &[u32; 14], layout: u32) -> AtHandle {
    let hosted = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                add(OBJECTS_ASKED, 1);
                premise(kind, || format!("a resource object asked for at {handle:#x}"));
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        let mut asked = crate::resource::placed_desc_key(words);
        if asked[11] == 0 {
            asked[11] = r.key[11];
        }
        if asked != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) with description \
                     {words:x?}, not the handle's {:x?}: refused",
                    r.key
                )
            });
            return Err(AtHandle::Refused);
        }
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, which has no texture: refused"));
            return Err(AtHandle::Refused);
        };
        if let Some(l) = r.loaded.as_mut() {
            l.objects += 1;
            l.had_object = true;
        }
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    match hosted.texture(crate::texevents::Maker::Slot) {
        Some(texture) => {
            with_mips(|m| {
                if let Ok(r) = record(m, handle)
                    && let Some(l) = r.loaded.as_mut()
                {
                    l.row_prefix = None;
                    l.small = None;
                }
            });
            add(OBJECTS_MADE, 1);
            AtHandle::Loaded(texture.clone(), hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, whose texture the host did not make: refused"));
            object_gone(handle);
            AtHandle::Refused
        }
    }
}

pub(crate) fn object_gone(handle: u64) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        l.objects = l.objects.saturating_sub(1);
        if !l.told || l.field || l.objects > 0 {
            return;
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

pub(crate) fn object_mapped(handle: u64) {
    premise(MAPPED, || format!("the resource object at loaded handle {handle:#x} was mapped: given the handle"));
}

pub(crate) fn arena_texture(address: u64, view: bool, desc: &[u32; 14]) {
    if crate::finals::in_class(crate::finals::Class::Streamed, address as usize) {
        in_chunk(address, view, desc);
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, view, *desc));
    });
}

pub(crate) fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    for (address, view, desc) in notes {
        let at = address as usize;
        if chunks.iter().any(|&(c, n)| at >= c && at - c < n) {
            in_chunk(address, view, &desc);
        }
    }
}

fn in_chunk(address: u64, view: bool, desc: &[u32; 14]) {
    let kind = if view { "view" } else { "object" };
    premise(ARENA, || format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}"));
    let mut seen = ARENA_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ARENA_SAID && seen.insert((view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

const ARENA_NOTED: usize = 256;

thread_local! {
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

pub(crate) fn sent(handle: u64) {
    with_mips(|m| {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
        {
            l.unsent = None;
            l.sent = true;
            l.moved_from = None;
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmallKeep {
    Off,
    On,
    Check,
}

fn small_keep_of(check: bool, on: impl FnOnce() -> bool) -> SmallKeep {
    if check {
        SmallKeep::Check
    } else if on() {
        SmallKeep::On
    } else {
        SmallKeep::Off
    }
}

fn small_keep() -> SmallKeep {
    static KEEP: OnceLock<SmallKeep> = OnceLock::new();
    *KEEP.get_or_init(|| {
        const NAME: &str = "LEILA_SMALL_TEXTURE_KEEP";
        let check = std::env::var(NAME).is_ok_and(|v| v.trim().eq_ignore_ascii_case("check"));
        let keep = small_keep_of(check, || leila_core::switch::on(NAME));
        if keep != SmallKeep::Off {
            tracing::info!(?keep, "mips: small loaded textures are read from the bytes they were placed with ({NAME})");
        }
        keep
    })
}

const SMALL_BYTES: usize = 4096;
const SMALL_MOST: usize = 1024;
static SMALLS: AtomicUsize = AtomicUsize::new(0);

struct Small(Box<[u8]>);

impl Small {
    fn new(bytes: &[u8]) -> Option<Arc<Self>> {
        if bytes.len() != SMALL_BYTES {
            return None;
        }
        SMALLS.fetch_update(Relaxed, Relaxed, |n| (n < SMALL_MOST).then_some(n + 1)).ok()?;
        Some(Arc::new(Small(bytes.into())))
    }
}

impl Drop for Small {
    fn drop(&mut self) {
        SMALLS.fetch_sub(1, Relaxed);
    }
}

fn keep_small(shape: &Shape, hosted: &Hosted, bytes: &[u8]) -> Option<Arc<Small>> {
    use leila_formats::texture::Dimension;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
    if bytes.len() != SMALL_BYTES || small_keep() == SmallKeep::Off {
        return None;
    }
    let (layout, host) = (shape.layout(), hosted.desc());
    let kept = host.Format == DXGI_FORMAT_R8G8B8A8_UNORM
        && host.Width == 32
        && layout.size == SMALL_BYTES as u64
        && layout.slices == 1
        && layout.desc.samples == 1
        && layout.desc.dimension != Dimension::Tex3d
        && shape.levels().0 == 0;
    if kept { Small::new(bytes) } else { None }
}

fn small_image(layout: &leila_formats::texture::Layout, tiled: &[u8], rows: u32, row_bytes: u32) -> Option<Vec<u8>> {
    let m = layout.mips.first()?;
    if m.depth != 1 || m.height != rows || m.width.checked_mul(layout.desc.element_bytes)? != row_bytes {
        return None;
    }
    let row = row_bytes as usize;
    let size = row.checked_mul(rows as usize)?;
    if size > SMALL_BYTES {
        return None;
    }
    let mut image = vec![0u8; size];
    layout.detile(tiled, 0, 0, &mut image, row, size).ok()?;
    Some(image)
}

pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    let _zone = leila_tracy::zone!("mips: a loaded level's image");
    enum Got {
        Upload(ID3D12Resource, *const u8, Plan),
        Card(Arc<Hosted>, Plan, Option<Vec<u8>>),
    }
    let got = loop {
        let looked = with_mips(|m| -> Result<Option<Got>, Arc<Land>> {
            let r = match record(m, handle) {
                Ok(r) => r,
                Err(kind) => {
                    premise(kind, || format!("level_image({handle:#x}, {level})"));
                    return Ok(None);
                }
            };
            let texinfo = r.range.texinfo;
            let Some(l) = r.loaded.as_ref() else {
                premise(OTHER_KIND, || format!("level_image({handle:#x}, {level}) of a mip handle"));
                return Ok(None);
            };
            if l.objects > 0 {
                premise(READ_OBJECT, || {
                    format!("level {level} of loaded texture {texinfo:#x} (handle {handle:#x}) asked for: it has a resource object")
                });
                return Ok(None);
            }
            let Some((_, shape, hosted)) = r.shown.clone() else {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it has no texture"));
                return Ok(None);
            };
            let Some(mut plan) = plan(&shape, &hosted, level) else {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it does not hold it"));
                return Ok(None);
            };
            if let Some(land) = l.landing.clone() {
                return Err(land);
            }
            match &l.unsent {
                Some(u) => {
                    if let Err(sub) = upload_footprints(&mut plan.parts, &u.copies) {
                        premise(NOT_READ, || {
                            format!("level {level} of loaded handle {handle:#x} asked for: subresource {sub} was not detiled")
                        });
                        return Ok(None);
                    }
                    Ok(Some(Got::Upload(u.buffer.clone(), u.base, plan)))
                }
                None if l.sent => {
                    let small = match (&l.small, plan.parts.as_slice()) {
                        (Some(small), [(0, _)]) if level == 0 && plan.depth == 1 => {
                            small_image(shape.layout(), &small.0, plan.rows, plan.row_bytes)
                        }
                        _ => None,
                    };
                    Ok(Some(Got::Card(l.moved_from.clone().unwrap_or(hosted), plan, small)))
                }
                None => {
                    premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it had no upload memory"));
                    Ok(None)
                }
            }
        });
        match looked {
            Ok(got) => break got,
            Err(land) => {
                let began = std::time::Instant::now();
                land.wait();
                add(LANDING_US, u64::try_from(began.elapsed().as_micros()).unwrap_or(u64::MAX));
            }
        }
    };
    let Some(got) = got else { return None };
    let (hosted, plan, small) = match got {
        Got::Upload(buffer, base, plan) => {
            let bytes = unsafe { tight_upload(base, &plan.parts, plan.rows, plan.row_bytes) };
            drop(buffer);
            add(IMAGES_UPLOAD, 1);
            return Some(plan.image(bytes));
        }
        Got::Card(hosted, plan, small) => (hosted, plan, small),
    };
    let small = match small {
        Some(bytes) if small_keep() == SmallKeep::On => return Some(plan.image(bytes)),
        small => small,
    };
    let began = std::time::Instant::now();
    let read = crate::host::host()
        .zip(hosted.made())
        .and_then(|(host, texture)| host.read_now(texture, &plan.parts, plan.total));
    let waited = began.elapsed();
    add(WAIT_US, waited.as_micros() as u64);
    let Some(bytes) = read else {
        premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} could not be read back from the card"));
        return None;
    };
    add(IMAGES_CARD, 1);
    let bytes = unsafe { tight(bytes.as_ptr(), &plan.parts, plan.rows, plan.row_bytes) };
    if let Some(small) = small {
        small_checked(small == bytes, waited);
    }
    Some(plan.image(bytes))
}

fn small_checked(same: bool, waited: std::time::Duration) {
    static READ: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    let us = waited.as_micros() as u64;
    let reads = READ[0].fetch_add(1, Relaxed) + 1;
    let all_us = READ[1].fetch_add(us, Relaxed) + us;
    let different = READ[2].fetch_add(u64::from(!same), Relaxed) + u64::from(!same);
    if reads.is_power_of_two() || (!same && different <= 16) {
        tracing::info!(
            reads,
            different,
            this_ms = us as f64 / 1e3,
            all_ms = all_us as f64 / 1e3,
            "mips: small textures read back from the card, against the bytes kept (LEILA_SMALL_TEXTURE_KEEP=check)"
        );
    }
}

#[cfg(test)]
mod small_texture_tests {
    use super::{Small, SmallKeep, small_image, small_keep_of};
    use leila_formats::texture::{Desc, Dimension, Layout, Swizzle};

    #[test]
    fn the_switch_is_off_on_or_a_check() {
        assert_eq!(small_keep_of(false, || false), SmallKeep::Off);
        assert_eq!(small_keep_of(false, || true), SmallKeep::On);
        assert_eq!(small_keep_of(true, || true), SmallKeep::Check);
    }

    #[test]
    fn only_a_whole_tile_is_kept_and_a_reader_keeps_it() {
        assert!(Small::new(&[0; 4095]).is_none() && Small::new(&[0; 8192]).is_none());
        let mut title = vec![3u8; 4096];
        let small = Small::new(&title).expect("room for one");
        let reader = small.clone();
        drop(small);
        title.fill(0);
        assert!(reader.0.iter().all(|&b| b == 3));
    }

    #[test]
    fn a_kept_tile_gives_back_its_rows() {
        for height in [1, 32] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex2d,
                width: 32,
                height,
                depth: 1,
                mips: 1,
                element_bytes: 4,
                block: 1,
                samples: 1,
                swizzle: Swizzle(5),
            })
            .expect("a layout");
            let rows: Vec<u8> = (0..128 * height).map(|i| (i * 7 + i / 251) as u8).collect();
            let mut tiled = vec![0u8; layout.size as usize];
            layout.tile(&mut tiled, 0, 0, &rows, 128, rows.len()).expect("tiled");
            assert_eq!(small_image(&layout, &tiled, height, 128).as_deref(), Some(rows.as_slice()));
            assert!(small_image(&layout, &tiled, height + 1, 128).is_none());
            assert!(small_image(&layout, &tiled, height, 64).is_none());
            assert!(small_image(&layout, &tiled[..100], height, 128).is_none());
        }
    }
}

pub fn placed_row_prefix(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    with_mips(|m| {
        let r = record(m, handle).ok()?;
        let bytes = r.loaded.as_ref()?.row_prefix.as_ref()?;
        (bytes.len() >= len.min(r.range.size as usize)).then(|| bytes.clone())
    })
}

pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let _zone = leila_tracy::zone!("mips: a loaded texture's memory rebuilt");
    let layout = with_mips(|m| match record(m, handle) {
        Ok(r) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || format!("the memory of loaded handle {handle:#x} asked for: it has no texture"));
        return None;
    };
    let len = len.min(layout.size as usize);
    let three_d = layout.desc.dimension == leila_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = vec![0u8; layout.size as usize];
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut image = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= len as u64 {
                continue;
            }
            if image.is_none() {
                image = Some(level_image(handle, level)?);
            }
            let i = image.as_ref()?;
            let slice_bytes = i.row_bytes as usize * i.rows as usize;
            let rows = if three_d { i.bytes.get(..) } else { i.bytes.get(slice as usize * slice_bytes..) };
            let put = rows.map(|rows| layout.tile(&mut tiled, level, slice, rows, i.row_bytes as usize, slice_bytes));
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!("the memory of loaded handle {handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})")
                });
                return None;
            }
        }
    }
    tiled.truncate(len);
    Some(tiled)
}

struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, bytes: Vec<u8>) -> CpuImage {
        CpuImage {
            bytes: bytes.into(),
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = crate::host::host()?;
    let d = hosted.desc();
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let (base, _) = shape.levels();
    let mut parts = Vec::with_capacity(slices as usize);
    let (mut total, mut rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape, hosted, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        unsafe {
            host.device.GetCopyableFootprints(d, sub, 1, total, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes));
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        total += bytes;
        parts.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d { (u32::from(d.DepthOrArraySize) >> host_level).max(1) } else { slices };
    Some(Plan {
        parts,
        total,
        rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((d.Width >> host_level).max(1)).ok()?,
        height: (d.Height >> host_level).max(1),
        depth,
    })
}

fn upload_footprints(
    parts: &mut [(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    copies: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
) -> Result<(), u32> {
    for (sub, footprint) in parts {
        *footprint = copies.iter().find(|c| c.0 == *sub).ok_or(*sub)?.1;
    }
    Ok(())
}

unsafe fn tight(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Vec<u8> {
    unsafe { tight_rows(base, parts, rows, row_bytes, Vec::extend_from_slice) }
}

unsafe fn tight_upload(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    {
        let aligned = |align: u32| {
            parts.iter().all(|(_, f)| {
                base.wrapping_add(f.Offset as usize).addr().is_multiple_of(align as usize)
                    && f.Footprint.RowPitch.is_multiple_of(align)
            })
        };
        if row_bytes >= 64
            && std::arch::is_x86_feature_detected!("avx512f")
            && aligned(64)
        {
            return unsafe { tight_upload_avx512(base, parts, rows, row_bytes) };
        }
        if row_bytes >= 32 && std::arch::is_x86_feature_detected!("avx2") && aligned(32) {
            return unsafe { tight_upload_avx2(base, parts, rows, row_bytes) };
        }
    }
    unsafe { tight(base, parts, rows, row_bytes) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn tight_upload_avx512(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    use std::arch::x86_64::{_mm512_stream_load_si512, _mm512_storeu_si512, _mm_mfence};
    unsafe {
        let out = tight_rows(base, parts, rows, row_bytes, |out, from| {
            let n = from.len();
            let end = n - n % 64;
            let src = from.as_ptr();
            out.reserve(n);
            let dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();
            for at in (0..end).step_by(64) {
                let v = _mm512_stream_load_si512(src.add(at).cast());
                _mm512_storeu_si512(dst.add(at).cast(), v);
            }
            std::ptr::copy_nonoverlapping(src.add(end), dst.add(end), n - end);
            out.set_len(out.len() + n);
        });
        _mm_mfence();
        out
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tight_upload_avx2(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    use std::arch::x86_64::{_mm_mfence, _mm256_storeu_si256, _mm256_stream_load_si256};
    unsafe {
        let out = tight_rows(base, parts, rows, row_bytes, |out, from| {
            let n = from.len();
            let end = n - n % 32;
            let src = from.as_ptr();
            out.reserve(n);
            let dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();
            for at in (0..end).step_by(32) {
                _mm256_storeu_si256(dst.add(at).cast(), _mm256_stream_load_si256(src.add(at).cast()));
            }
            std::ptr::copy_nonoverlapping(src.add(end), dst.add(end), n - end);
            out.set_len(out.len() + n);
        });
        _mm_mfence();
        out
    }
}

unsafe fn tight_rows(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
    mut append: impl FnMut(&mut Vec<u8>, &[u8]),
) -> Vec<u8> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let mut out = Vec::with_capacity(parts.iter().map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes).sum());
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        for row in 0..f.Footprint.Depth as usize * rows {
            let from = unsafe { std::slice::from_raw_parts(base.add(f.Offset as usize + row * pitch), row_bytes) };
            append(&mut out, from);
        }
    }
    out
}

#[cfg(test)]
mod upload_image_tests {
    use super::*;

    #[test]
    fn unsent_image_uses_upload_footprints_in_level_order() {
        let footprint = |offset, pitch| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: 1, ..Default::default() },
        };
        let mut level = [(2, footprint(0, 2)), (6, footprint(4, 2))];
        let copies = [(6, footprint(0, 3)), (2, footprint(8, 4))];
        upload_footprints(&mut level, &copies).unwrap();

        let mapped = [21, 22, 0, 23, 24, 0, 0, 0, 11, 12, 0, 0, 13, 14];
        let image = unsafe { tight(mapped.as_ptr(), &level, 2, 2) };
        assert_eq!(image, [11, 12, 13, 14, 21, 22, 23, 24]);
        assert_eq!(upload_footprints(&mut level, &copies[..1]), Err(2));
    }
}

#[cfg(test)]
mod upload_row_tests {
    use super::*;

    #[test]
    fn upload_rows_keep_slice_order_and_exclude_padding() {
        #[repr(align(32))]
        struct Mapped([u8; 512]);
        let mapped = Mapped(std::array::from_fn(|i| (i ^ (i >> 4)) as u8));
        for (offset, pitch) in [(32, 64), (33, 64), (32, 65)] {
            let footprint = |at| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: at as u64,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch as u32, Depth: 2, ..Default::default() },
                ..Default::default()
            };
            let parts = [(5, footprint(256 + offset)), (1, footprint(offset))];
            for width in [31, 32, 49] {
                let got = unsafe { tight_upload(mapped.0.as_ptr(), &parts, 1, width as u32) };
                let expected: Vec<_> = [256 + offset, 256 + offset + pitch, offset, offset + pitch]
                    .into_iter()
                    .flat_map(|at| mapped.0[at..at + width].iter().copied())
                    .collect();
                assert_eq!(got, expected, "offset={offset}, pitch={pitch}, width={width}");
            }
        }
    }

    #[test]
    fn upload_rows_are_identical_on_the_64_byte_path() {
        #[repr(align(64))]
        struct Mapped([u8; 1024]);
        let mapped = Mapped(std::array::from_fn(|i| (i ^ (i >> 3)) as u8));
        let footprint = |at: usize| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: at as u64,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: 0, Depth: 2, ..Default::default() },
            ..Default::default()
        };
        for (offset, pitch) in [(0usize, 64usize), (64, 128), (64, 129)] {
            let mut a = footprint(offset);
            a.Footprint.RowPitch = pitch as u32;
            let mut b = footprint(offset + 128);
            b.Footprint.RowPitch = pitch as u32;
            let parts = [(5, a), (1, b)];
            for width in [31, 32, 49, 63, 64, 65, 127, 128, 129, 193] {
                let got = unsafe { tight_upload(mapped.0.as_ptr(), &parts, 1, width as u32) };
                let expected: Vec<_> = [offset, offset + pitch, offset + 128, offset + 128 + pitch]
                    .into_iter()
                    .flat_map(|at| mapped.0[at..at + width].iter().copied())
                    .collect();
                assert_eq!(got, expected, "offset={offset}, pitch={pitch}, width={width}");
            }
        }
    }
}

pub(crate) fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    const SMALL: usize = 4096;
    let notes = NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    let live: Vec<bool> = with_mips(|m| notes.iter().map(|&(h, ..)| record(m, h).is_ok_and(|r| r.loaded.is_some())).collect());
    let mut ranges = Vec::with_capacity(notes.len());
    for (&(_, at, len), live) in notes.iter().zip(live) {
        if !crate::pager::in_arena(at, len.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, len as u64);
            continue;
        }
        if !live || !chunks.iter().any(|&(c, n)| at >= c && at + len <= c + n) {
            add(NOTES_UNUSED, 1);
            continue;
        }
        ranges.push((at, at + len));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let noted: usize = merged.iter().map(|&(a, b)| b - a).sum();
    let pages: Vec<(usize, usize)> = merged
        .into_iter()
        .filter_map(|(a, b)| {
            let (a, b) = (a.next_multiple_of(SMALL), b / SMALL * SMALL);
            (a < b).then_some((a, b))
        })
        .collect();
    let given: usize = pages.iter().map(|&(a, b)| b - a).sum();
    add(SHARED_BYTES, (noted - given) as u64);
    pages
}

static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

pub(crate) fn given_up(discarded: u64, reset: u64, refused: u64) {
    GIVEN_UP.fetch_add(discarded + reset, Relaxed);
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if refused > 0 {
        premise(NOT_GIVEN, || format!("{refused:#x} bytes of loaded textures' pages the system would not take back"));
    }
}

pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP.load(Relaxed)
}

const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
const LAYOUT: usize = 8;
const MAPPED: usize = 9;
const ARENA: usize = 10;
const READ_OBJECT: usize = 11;
const NOT_READ: usize = 12;
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
const KEPT_NO_BUDGET: usize = 18;
const PREMISES: usize = 19;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (LEILA_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
];
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
const CARD_COPIES: usize = 8;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
const LOADED_HANDED: usize = 17;
const LOADED_RELEASED: usize = 18;
const LOADED_BYTES: usize = 19;
const UNNAMED: usize = 20;
const OBJECTS_MADE: usize = 21;
const IMAGES_UPLOAD: usize = 22;
const IMAGES_CARD: usize = 23;
const WAIT_US: usize = 24;
const DISCARDED_BYTES: usize = 25;
const RESET_BYTES: usize = 26;
const SHARED_BYTES: usize = 27;
const OUTSIDE_ARENA: usize = 28;
const OUTSIDE_BYTES: usize = 29;
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const EARLY_MADE: usize = 44;
const EARLY_NOT_MADE: usize = 45;
const EARLY_ALREADY: usize = 46;
const EARLY_UNHELD: usize = 47;
const EARLY_HELD_BACK: usize = 48;
const EARLY_FULL: usize = 49;
const EARLY_NO_THREAD: usize = 50;
const EARLY_PANICKED: usize = 51;
const EARLY_HELD_BYTES: usize = 52;
const DEFERRED: usize = 53;
const FALLBACK: usize = 54;
const LANDING_US: usize = 55;
const COUNTS: usize = 56;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

pub(crate) fn line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |i: usize| c[i] / 1e6;
        if c.iter().any(|&n| n > 0.0) {
            let (live, buffers) = with_mips(|m| (m.slots.iter().filter(|s| s.record.is_some()).count(), m.buffers.len()));
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB; detiled {:.2} MB (reads with no upload \
                 memory {:.2}, slices not detiled {:.2}); card copies {:.1} subresources, {:.2} MB; views of handles \
                 {:.1}, through device 0x230 {:.2}; textures exchanged {:.2}, slots made again {:.1}; resource \
                 objects asked for at a handle {:.2}; now {live} handles, {buffers} buffers waiting for bytes",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); detiled at the place {:.2} MB ({:.2} handed to the detile thread, {:.2} on the placing thread, {:.3} ms spent at landings); staged at the detile thread {:.3} MB of a {:.3} MB cap; resource objects made at a handle {:.2}; level images from upload memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[DEFERRED],
                c[FALLBACK],
                c[LANDING_US] / 1e3,
                STAGED.load(Relaxed) as f64 / 1e6,
                staged_cap() as f64 / 1e6,
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        let [waits, wait_ns, wait_most_ns] = crate::texevents::early_waits();
        if (EARLY_MADE..=EARLY_HELD_BYTES).any(|i| c[i] > 0.0) || waits > 0 {
            let u = crate::texevents::early_undrained();
            tracing::debug!(
                "mip handles' textures made early per frame: made {:.2}, the host had no memory for {:.2} (left to the \
                 drain), made already {:.2}, held by nothing {:.2}; not made early: {EARLY_MOST} made early waiting \
                 for their drain {:.2}, {} MB of them {:.2}, the queue full {:.2}, no thread {:.2}; panics {:.2}; made \
                 early and not drained now {} ({:.1} MB), at most {} and {:.1} MB; drains that waited for one being \
                 made early {:.3} ({waits} in all, {:.1} us each, at most {:.1} us)",
                c[EARLY_MADE],
                c[EARLY_NOT_MADE],
                c[EARLY_ALREADY],
                c[EARLY_UNHELD],
                c[EARLY_HELD_BACK],
                EARLY_BYTES_MOST >> 20,
                c[EARLY_HELD_BYTES],
                c[EARLY_FULL],
                c[EARLY_NO_THREAD],
                c[EARLY_PANICKED],
                u.count,
                u.bytes as f64 / 1048576.0,
                u.count_most,
                u.bytes_most as f64 / 1048576.0,
                waits as f64 / frames,
                wait_ns as f64 / 1e3 / waits.max(1) as f64,
                wait_most_ns as f64 / 1e3,
            );
        }
        let (kept, kept_bytes, stored) = with_mips(|m| (m.store.kept.len(), m.store.kept_bytes, m.store.by_name.len()));
        let found = [FROM_SHOWN, FROM_KEPT, NOT_FOUND, KEPT_ENTERED, DROPPED, CHECK_COMPARED, CHECK_UNCOMPARED];
        if kept > 0 || found.iter().any(|&i| c[i] > 0.0) {
            let card = crate::cardmem::figures().map_or("not reported".to_owned(), |f| {
                let heaps = crate::texheap::bytes().map_or(String::new(), |[heaps, taken]| {
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(taken) >> 20,
                        (f.used + f.reserve()).saturating_sub(f.target()) >> 20
                    )
                });
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    f.used >> 20,
                    f.target() >> 20,
                    f.budget >> 20,
                    f.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    if sum != SAID.swap(sum, Relaxed) {
        let all: Vec<String> =
            wrong.iter().zip(PREMISE_NAMES).filter(|(n, _)| **n > 0).map(|(n, name)| format!("{name} {n}")).collect();
        tracing::warn!("mip handles: premises found wrong since the start (each said once): {}", all.join("; "));
    }
}

#[cfg(test)]
mod max_tex_dim_tests {
    use super::*;

    #[test]
    fn parse_max_tex_dim_accepts_numbers_and_disable_words() {
        assert_eq!(parse_max_tex_dim(""), 0);
        assert_eq!(parse_max_tex_dim("off"), 0);
        assert_eq!(parse_max_tex_dim("0"), 0);
        assert_eq!(parse_max_tex_dim("abc"), 0);
        assert_eq!(parse_max_tex_dim("1"), MIN_MAX_TEX_DIM);
        assert_eq!(parse_max_tex_dim(" 1024 "), 1024);
        assert_eq!(parse_max_tex_dim("2048"), 2048);
    }

    #[test]
    fn clamped_first_mip_respects_bounds_and_opt_out_cases() {
        assert_eq!(clamped_first_mip(4096, 4096, 13, 0, 0, false, false, false), 0);
        assert_eq!(clamped_first_mip(4096, 4096, 13, 0, 2048, false, false, false), 1);
        assert_eq!(clamped_first_mip(4096, 2048, 13, 0, 1024, false, false, false), 2);
        assert_eq!(clamped_first_mip(2048, 2048, 12, 0, 2048, false, false, false), 0);
        assert_eq!(clamped_first_mip(4096, 4096, 13, 3, 2048, false, false, false), 3);
        assert_eq!(clamped_first_mip(4096, 4096, 2, 0, 64, false, false, false), 1);
        assert_eq!(clamped_first_mip(4096, 4096, 1, 0, 1024, false, false, false), 0);
        assert_eq!(clamped_first_mip(4096, 4096, 13, 0, 1024, true, false, false), 0);
        assert_eq!(clamped_first_mip(4096, 4096, 13, 0, 1024, false, true, false), 0);
        assert_eq!(clamped_first_mip(4096, 4096, 13, 0, 1024, false, false, true), 0);
    }
}
