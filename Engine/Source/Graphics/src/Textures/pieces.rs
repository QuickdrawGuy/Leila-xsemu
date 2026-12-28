use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::shadow::Shadow;
use crate::storagelean::held;

pub(crate) const LARGE: u64 = 256 << 20;
const TAIL: u64 = 1 << 20;
const UNIT: u64 = 256;
const UNITS: u32 = ((LARGE - TAIL) / UNIT) as u32;
fn large_units(size: u64) -> u32 {
    ((size.saturating_sub(TAIL)) / UNIT) as u32
}
fn whole_mb(value: Option<&str>) -> u64 {
    const FLOOR: u64 = 4 << 20;
    const STEP: u64 = 4 << 20;
    let mb = value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    if mb == 0 {
        return LARGE;
    }
    let size = mb.saturating_mul(1 << 20).clamp(FLOOR, LARGE);
    (size / STEP) * STEP
}

fn whole_size() -> u64 {
    static SIZE: OnceLock<u64> = OnceLock::new();
    *SIZE.get_or_init(|| {
        let size = whole_mb(std::env::var("LEILA_PIECES_WHOLE_MB").ok().as_deref());
        if size != LARGE {
            tracing::info!(
                mb = size >> 20,
                "pieces: a large buffer made whole is this many MiB (LEILA_PIECES_WHOLE_MB)"
            );
        }
        size
    })
}
const OWN: u64 = LARGE / 2;
const CHUNK: u64 = 4 << 20;

const LOW_VRAM_BUDGET_MOST: u64 = 9_728 << 20;

fn chunk_for(value: Option<&str>, budget: Option<u64>) -> u64 {
    let Some(raw) = value else { return CHUNK };
    let raw = raw.trim();
    if raw.is_empty() || ["0", "off", "false", "no"].iter().any(|w| raw.eq_ignore_ascii_case(w)) {
        return CHUNK;
    }
    if raw.eq_ignore_ascii_case("auto") {
        return if budget.is_some_and(|b| b <= LOW_VRAM_BUDGET_MOST) { 64 << 10 } else { 256 << 10 };
    }
    let Ok(kb) = raw.parse::<u64>() else { return CHUNK };
    if kb == 0 {
        return CHUNK;
    }
    let clamped = kb.clamp(64, 16_384);
    clamped.next_power_of_two().min(16_384) << 10
}

fn chunk() -> u64 {
    static CHUNK_BYTES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CHUNK_BYTES.get_or_init(|| {
        let budget = crate::cardmem::figures().map(|f| f.budget);
        let bytes = chunk_for(std::env::var("LEILA_SPARSE_CHUNK_KB").ok().as_deref(), budget);
        if bytes != CHUNK {
            tracing::info!(kb = bytes >> 10, "pieces: reserved geometry buffers map memory in {} KiB chunks (LEILA_SPARSE_CHUNK_KB)", bytes >> 10);
        }
        bytes
    })
}
const UPLOAD: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;

fn upload_bytes() -> u64 {
    if crate::perf_flags::heap_hold() { 16 << 20 } else { UPLOAD }
}
const MOST: u64 = 256 << 20;
const REACH: usize = 1 << 16;

static RANGE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

pub fn open(base: usize, len: usize) {
    let slots = len as u64 / LARGE;
    RANGE[0].store(base as u64, Relaxed);
    RANGE[1].store(slots * LARGE, Relaxed);
    *SHADOWS.write().unwrap_or_else(|e| e.into_inner()) = vec![None; slots as usize];
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", slots * LARGE),
        slots,
        "pieces: buffers of streamed memory are named by addresses in this range"
    );
}

pub fn not_reserved(len: usize) {
    tracing::warn!(
        len = format_args!("{len:#x}"),
        "pieces: their address range could not be reserved; streamed buffers are served from title memory"
    );
}

#[inline]
pub fn holds(at: u64, len: u64) -> bool {
    let _ = len;
    let (base, size) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    at.wrapping_sub(base) < size
}

static CLASSES: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

pub fn classes(placed: usize, vertex: usize) {
    CLASSES[0].store(placed, Relaxed);
    CLASSES[1].store(vertex, Relaxed);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Placed = 0,
    VertexCopy = 1,
    Other = 2,
}

#[cfg(feature = "diagnostics")]
const KINDS: [&str; 3] = ["placed", "vertex copy", "other"];

fn kind_of(vtable: usize) -> Kind {
    if vtable != 0 && vtable == CLASSES[0].load(Relaxed) {
        Kind::Placed
    } else if vtable != 0 && vtable == CLASSES[1].load(Relaxed) {
        Kind::VertexCopy
    } else {
        Kind::Other
    }
}

struct Piece {
    id: u64,
    slot: u32,
    offset: u64,
    len: u64,
    system: usize,
    used: usize,
    object: usize,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    bind: u16,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    kind: Kind,
    written: bool,
    sum: Option<[u8; 32]>,
    asked: u64,
    again: bool,
    span: Option<crate::sparse::Span>,
    #[cfg(feature = "diagnostics")]
    bound: bool,
}

impl Piece {
    fn meets(&self, a: usize, b: usize) -> bool {
        self.system < b && a < self.system + self.used.max(1)
    }
}

struct Buffer {
    resource: ID3D12Resource,
    slots: u32,
    units: u32,
    free: Option<BTreeMap<u32, u32>>,
    sparse: Option<Arc<crate::sparse::Sparse>>,
}

enum Rest {
    Units(u32, u32, u32, Option<crate::sparse::Span>),
    Own(u32),
}

struct Asleep {
    address: u64,
    slot: u32,
    offset: u64,
    len: u64,
    used: usize,
    sum: [u8; 32],
    system: usize,
    asked: u64,
    span: Option<crate::sparse::Span>,
    since: std::time::Instant,
}

const ASLEEP_MOST: u64 = 48 << 20;
const ASLEEP_LARGEST: u64 = 16 << 20;
const ASLEEP_LEAST: usize = 4 << 10;
const ASLEEP_TIME: std::time::Duration = std::time::Duration::from_secs(4);

struct Upload {
    buffer: ID3D12Resource,
    data: *mut u8,
    used: u64,
}

#[allow(dead_code)]
enum SettledDrop {
    Span(crate::sparse::Span),
    Buffer(Buffer),
}
unsafe impl Send for SettledDrop {}

#[derive(Default)]
struct State {
    buffers: BTreeMap<u32, Buffer>,
    taken: Vec<bool>,
    pieces: BTreeMap<u64, Piece>,
    by_system: crate::host::FastMap<usize, Vec<u64>>,
    by_object: crate::host::FastMap<usize, u64>,
    resting: VecDeque<(u64, Rest)>,
    asleep: VecDeque<Asleep>,
    fills: u64,
    copies: Vec<crate::host::CopyUp>,
    bytes: u64,
    upload: Option<Upload>,
    next_id: u64,
    large_made: u64,
    own_made: u64,
}
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static HAS_COPIES: AtomicBool = AtomicBool::new(false);
static NEXT_REST: AtomicU64 = AtomicU64::new(u64::MAX);
static DRAINED: Condvar = Condvar::new();

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

static SHADOWS: RwLock<Vec<Option<Arc<Shadow>>>> = RwLock::new(Vec::new());

fn slot_of(address: u64) -> u32 {
    ((address - RANGE[0].load(Relaxed)) / LARGE) as u32
}

fn slot_address(slot: u32) -> u64 {
    RANGE[0].load(Relaxed) + u64::from(slot) * LARGE
}

impl State {
    fn at(&self, address: u64) -> Option<(&u64, &Piece)> {
        self.pieces.range(..=address).next_back().filter(|(a, p)| address < **a + p.len.max(UNIT))
    }

    fn meeting(&self, a: usize, b: usize) -> Vec<u64> {
        let mut found = Vec::new();
        for part in a / REACH..=(b.max(a + 1) - 1) / REACH {
            let Some(there) = self.by_system.get(&part) else { continue };
            found.extend(there.iter().copied().filter(|address| self.pieces.get(address).is_some_and(|p| p.meets(a, b))));
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    fn settle(&mut self) -> Vec<SettledDrop> {
        let finished = crate::host::submissions().1;
        let mut dropped = Vec::new();
        while self.resting.front().is_some_and(|r| r.0 <= finished) {
            let Some((_, rest)) = self.resting.pop_front() else { break };
            add(SETTLED, 1);
            match rest {
                Rest::Units(slot, first, n, span) => {
                    if let Some(free) = self.buffers.get_mut(&slot).and_then(|b| b.free.as_mut()) {
                        give(free, first, n);
                    }
                    if let Some(span) = span {
                        dropped.push(SettledDrop::Span(span));
                    }
                }
                Rest::Own(slot) => {
                    if let Some(b) = self.buffers.remove(&slot) {
                        let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
                        for s in slot..slot + b.slots {
                            self.taken[s as usize] = false;
                            if let Some(e) = shadows.get_mut(s as usize) {
                                *e = None;
                            }
                        }
                        let start = slot_address(slot);
                        crate::descriptor::stage::changed(start, start + u64::from(b.slots) * LARGE);
                        dropped.push(SettledDrop::Buffer(b));
                    }
                }
            }
        }
        NEXT_REST.store(self.resting.front().map_or(u64::MAX, |r| r.0), Ordering::Release);
        dropped
    }

    fn free_slots(&self, n: u32) -> Option<u32> {
        let mut run = 0;
        for (i, &t) in self.taken.iter().enumerate() {
            run = if t { 0 } else { run + 1 };
            if run == n {
                return Some(i as u32 + 1 - n);
            }
        }
        None
    }

    fn new_buffer(&mut self, slots: u32, size: u64, large: bool) -> Option<u32> {
        if self.taken.is_empty() {
            self.taken = vec![false; (RANGE[1].load(Relaxed) / LARGE) as usize];
        }
        let Some(slot) = self.free_slots(slots) else {
            add(NO_SLOT, 1);
            said_once(&SAID_SLOTS, "pieces: their address range is full; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        let host = crate::host::host()?;
        let sparse = if large {
            let sparse = crate::sparse::Sparse::new(
                size,
                chunk(),
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
                crate::sparse::Class::Geometry,
            );
            if sparse.is_none() {
                crate::sparse::whole(crate::sparse::Class::Geometry);
            }
            sparse
        } else {
            None
        };
        let size = if large && sparse.is_none() { whole_size().min(size) } else { size };
        let resource = match &sparse {
            Some(s) => {
                crate::host::note_buffer("streamed geometry's pieces, reserved", s.resource(), size);
                Some(s.resource().clone())
            }
            None => host.uav_buffer(crate::hostmem::Pool::Geometry, size),
        };
        let Some(resource) = resource else {
            add(NO_BUFFER, 1);
            said_once(&SAID_BUFFER, "pieces: no buffer on the card for more pieces; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        let start = slot_address(slot);
        crate::host::name(&resource, || {
            format!("pieces {start:#x}+{size:#x}, {}", if large { "large" } else { "a piece's own" })
        });
        let shadow = Arc::new(Shadow::pieces(resource.clone(), start, size));
        {
            let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
            for s in slot..slot + slots {
                self.taken[s as usize] = true;
                if let Some(e) = shadows.get_mut(s as usize) {
                    *e = Some(shadow.clone());
                }
            }
            crate::descriptor::stage::changed(start, start + u64::from(slots) * LARGE);
        }
        let units = if large {
            if sparse.is_some() { UNITS } else { large_units(size) }
        } else {
            0
        };
        let free = large.then(|| BTreeMap::from([(0, units)]));
        self.buffers.insert(slot, Buffer { resource, slots, units, free, sparse });
        if large {
            self.large_made += 1;
            add(LARGE_MADE, 1);
        } else {
            self.own_made += 1;
            add(OWN_MADE, 1);
        }
        Some(slot)
    }

    fn room(&mut self, len: u64) -> Option<(u32, u64, Option<crate::sparse::Span>)> {
        if len > OWN {
            let size = (len + TAIL).next_multiple_of(1 << 16);
            let slot = self.new_buffer(size.div_ceil(LARGE) as u32, size, false)?;
            return Some((slot, 0, None));
        }
        let n = (len / UNIT) as u32;
        let mut found = None;
        for (&slot, b) in &mut self.buffers {
            let Some(free) = b.free.as_mut() else { continue };
            if let Some(first) = take_units(free, n) {
                found = Some((slot, first));
                break;
            }
        }
        let (slot, first) = match found {
            Some(found) => found,
            None => {
                let capacity = self.buffers.values().filter(|b| b.free.is_some()).map(|b| b.units).max();
                let own = |room: &mut State| -> Option<(u32, u64, Option<crate::sparse::Span>)> {
                    let size = (len + TAIL).next_multiple_of(1 << 16);
                    let slot = room.new_buffer(size.div_ceil(LARGE) as u32, size, false)?;
                    Some((slot, 0, None))
                };
                if capacity.is_some_and(|capacity| n > capacity) {
                    return own(self);
                }
                let slot = self.new_buffer(1, LARGE, true)?;
                let taken = self.buffers.get_mut(&slot)?.free.as_mut().and_then(|free| take_units(free, n));
                match taken {
                    Some(first) => (slot, first),
                    None => return own(self),
                }
            }
        };
        let offset = u64::from(first) * UNIT;
        let b = self.buffers.get_mut(&slot)?;
        let span = match &b.sparse {
            Some(sparse) => match sparse.span(offset, len) {
                Some(span) => Some(span),
                None => {
                    if let Some(free) = b.free.as_mut() {
                        give(free, first, n);
                    }
                    add(NO_BUFFER, 1);
                    return None;
                }
            },
            None => None,
        };
        Some((slot, offset, span))
    }

    fn release(&mut self, address: u64) {
        let Some(p) = self.pieces.remove(&address) else { return };
        crate::descriptor::stage::left(address, address + p.len.max(1));
        for part in p.system / REACH..=(p.system + p.used.max(1) - 1) / REACH {
            if let Some(there) = self.by_system.get_mut(&part) {
                there.retain(|&a| a != address);
                if there.is_empty() {
                    self.by_system.remove(&part);
                }
            }
        }
        if self.by_object.get(&p.object) == Some(&address) {
            self.by_object.remove(&p.object);
        }
        let own = self.buffers.get(&p.slot).is_some_and(|b| b.free.is_none());
        if let Some(sum) = p.sum.filter(|_| !p.written && !own && p.len <= ASLEEP_LARGEST && keeps()) {
            let (slot, offset, len, used, span) = (p.slot, p.offset, p.len, p.used, p.span);
            let since = std::time::Instant::now();
            self.asleep.push_back(Asleep { address, slot, offset, len, used, sum, system: p.system, asked: p.asked, span, since });
            self.let_sleep(ASLEEP_MOST, since);
            return;
        }
        let started = crate::host::submissions().0;
        let rest = if own { Rest::Own(p.slot) } else { Rest::Units(p.slot, (p.offset / UNIT) as u32, (p.len / UNIT) as u32, p.span) };
        self.resting.push_back((started, rest));
        NEXT_REST.store(self.resting.front().map_or(u64::MAX, |r| r.0), Ordering::Release);
    }

    fn let_sleep(&mut self, most: u64, now: std::time::Instant) {
        let mut held: u64 = self.asleep.iter().map(|a| a.len).sum();
        while self.asleep.front().is_some_and(|a| held > most || now.saturating_duration_since(a.since) > ASLEEP_TIME) {
            let Some(a) = self.asleep.pop_front() else { break };
            held -= a.len;
            self.rest(a);
        }
    }

    fn rest(&mut self, a: Asleep) {
        let units = Rest::Units(a.slot, (a.offset / UNIT) as u32, (a.len / UNIT) as u32, a.span);
        self.resting.push_back((crate::host::submissions().0, units));
        NEXT_REST.store(self.resting.front().map_or(u64::MAX, |r| r.0), Ordering::Release);
    }

    fn asleep_at(&self, system: usize, used: usize) -> Option<(u64, [u8; 32])> {
        let a = self.asleep.iter().rfind(|a| a.system == system && a.used == used)?;
        (a.asked != 0).then_some((a.asked, a.sum))
    }

    fn wake(&mut self, used: usize, sum: &[u8; 32]) -> Option<Asleep> {
        let at = self.asleep.iter().rposition(|a| a.used == used && a.sum == *sum)?;
        self.asleep.remove(at)
    }

    fn cut(&mut self, len: u64, made: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        let made = match made {
            Some(Made::Own(buffer, data)) => {
                crate::traffic::add(crate::traffic::PIECES, len);
                return Ok(((buffer, 0, data), None));
            }
            made => made,
        };
        if len > OWN_UPLOAD {
            return Err(Want::Own(len));
        }
        let len16 = len.next_multiple_of(16);
        let spare = if self.upload.as_ref().is_none_or(|a| a.used + len16 > upload_bytes()) {
            match made {
                Some(Made::Upload(a)) => self.upload.replace(a).map(Made::Upload),
                _ => return Err(Want::Upload),
            }
        } else {
            made
        };
        let a = self.upload.as_mut().ok_or(Want::Upload)?;
        let at = a.used;
        a.used += len16;
        crate::traffic::add(crate::traffic::PIECES, len16);
        Ok(((a.buffer.clone(), at, unsafe { a.data.add(at as usize) }), spare))
    }
}

enum Want {
    Own(u64),
    Upload,
}

enum Made {
    Own(ID3D12Resource, *mut u8),
    Upload(Upload),
}

type Cut = (ID3D12Resource, u64, *mut u8);

fn make_upload(want: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match want {
        Want::Own(len) => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, len)?;
            Made::Own(buffer, data)
        }
        Want::Upload => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, upload_bytes())?;
            crate::host::name(&buffer, || "the pieces' upload memory".into());
            Made::Upload(Upload { buffer, data, used: 0 })
        }
    })
}

fn upload(len: u64) -> Option<Cut> {
    let want = {
        let mut g = state();
        match g.get_or_insert_with(State::default).cut(len, None) {
            Ok((cut, _)) => return Some(cut),
            Err(want) => want,
        }
    };
    let mut want = Some(want);
    let made = crate::uploadretry::persist(|exact| make_upload(want.take().filter(|_| !exact).unwrap_or(Want::Own(len))))?;
    let mut g = state();
    let (cut, spare) = g.get_or_insert_with(State::default).cut(len, Some(made)).ok()?;
    drop(g);
    drop(spare);
    Some(cut)
}

fn take_units(free: &mut BTreeMap<u32, u32>, n: u32) -> Option<u32> {
    let (&first, &len) = free.iter().find(|&(_, &len)| len >= n)?;
    free.remove(&first);
    if len > n {
        free.insert(first + n, len - n);
    }
    Some(first)
}

fn give(free: &mut BTreeMap<u32, u32>, mut first: u32, mut n: u32) {
    if let Some((&a, &len)) = free.range(..first).next_back()
        && a + len == first
    {
        free.remove(&a);
        first = a;
        n += len;
    }
    if let Some(&len) = free.get(&(first + n)) {
        free.remove(&(first + n));
        n += len;
    }
    free.insert(first, n);
}

fn keeps() -> bool {
    crate::storagelean::on() && !crate::cardmem::over_target()
}

pub(crate) fn look() {
    if let Some(s) = state().as_mut()
        && !s.asleep.is_empty()
    {
        s.let_sleep(if keeps() { ASLEEP_MOST } else { 0 }, std::time::Instant::now());
    }
}

const PART: usize = 32 << 10;

fn summed(system: usize, len: usize, to: Option<*mut u8>) -> Option<[u8; 32]> {
    thread_local! {
        static PARTS: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    PARTS.with_borrow_mut(|part| {
        part.resize(PART, 0);
        let mut hash = blake3::Hasher::new();
        let mut at = 0;
        while at < len {
            let n = PART.min(len - at);
            let part = &mut part[..n];
            if !crate::host::read_title((system + at) as *const u8, part) {
                return None;
            }
            hash.update(part);
            if let Some(to) = to {
                unsafe { crate::storagelean::copy_past(part, to.add(at)) };
            }
            at += n;
        }
        Some(*hash.finalize().as_bytes())
    })
}

static SAID_SLOTS: std::sync::Once = std::sync::Once::new();
static SAID_BUFFER: std::sync::Once = std::sync::Once::new();
static SAID_UPLOAD: std::sync::Once = std::sync::Once::new();

fn said_once(once: &'static std::sync::Once, text: &'static str) {
    once.call_once(|| tracing::warn!("{text}"));
}

pub fn make(object: usize, vtable: usize, system: usize, len: usize, bind: u16) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    if !crate::pager::in_arena(system, len.max(1)) {
        if let Some(s) = state().as_mut()
            && let Some(old) = s.by_object.get(&object).copied()
        {
            s.release(old);
            add(REMADE, 1);
        }
        return None;
    }
    let _zone = leila_tracy::zone!("pieces: made");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let kind = kind_of(vtable);
    let plen = (len as u64).max(1).next_multiple_of(UNIT);
    let settled_drop;
    let summing = kind == Kind::Placed && bind & 0x80 == 0 && len >= ASLEEP_LEAST && crate::storagelean::on();
    let fills = if summing {
        state().as_ref().filter(|s| s.asleep.iter().any(|a| a.used == len)).map(|s| s.fills)
    } else {
        None
    };
    let (asked, same) = if summing && len >= held::ASK_LEAST && held::on() {
        let before = state().as_ref().and_then(|s| s.asleep_at(system, len));
        match held::unwritten(system, len, before.map_or(0, |(since, _)| since)) {
            Some((asked, true)) => (asked, before.map(|(_, sum)| sum)),
            Some((asked, false)) => (asked, None),
            None => (0, None),
        }
    } else {
        (0, None)
    };
    let known = fills.and_then(|_| same.or_else(|| summed(system, len, None)));
    let (address, id, there) = {
        let mut g = state();
        let s = g.get_or_insert_with(State::default);
        settled_drop = s.settle();
        if let Some(&old) = s.by_object.get(&object) {
            s.release(old);
            add(REMADE, 1);
        }
        let meeting = s.meeting(system, system + len.max(1));
        let over = !meeting.is_empty();
        if over {
            add(OVER_LIVE, 1);
            let twice: usize = meeting
                .iter()
                .filter_map(|a| s.pieces.get(a))
                .map(|p| (system + len).min(p.system + p.used).saturating_sub(system.max(p.system)))
                .max()
                .unwrap_or(0);
            add(OVER_BYTES, twice as u64);
            #[cfg(feature = "diagnostics")]
            for old in &meeting {
                if let Some(p) = s.pieces.get(old) {
                    made_over(*old, p, s.next_id, object, vtable, system, len, bind);
                }
            }
        }
        let known = known.filter(|_| fills == Some(s.fills));
        let woken = known.and_then(|sum| s.wake(len, &sum));
        let there = woken.is_some();
        let Some((slot, offset, span)) = woken.map(|a| (a.slot, a.offset, a.span)).or_else(|| s.room(plen)) else {
            add(REFUSED, 1);
            s.let_sleep(0, std::time::Instant::now());
            return None;
        };
        let address = slot_address(slot) + offset;
        s.next_id += 1;
        let id = s.next_id;
        s.pieces.insert(
            address,
            Piece {
                id,
                slot,
                offset,
                len: plen,
                system,
                used: len,
                object,
                bind,
                kind,
                written: false,
                sum: known.filter(|_| there),
                asked,
                again: false,
                span,
                #[cfg(feature = "diagnostics")]
                bound: false,
            },
        );
        for part in system / REACH..=(system + len.max(1) - 1) / REACH {
            s.by_system.entry(part).or_default().push(address);
        }
        s.by_object.insert(object, address);
        (address, id, there)
    };
    if !settled_drop.is_empty() {
        crate::host::reap_now(0, settled_drop);
    }
    add(MADE + kind as usize, 1);
    #[cfg(feature = "diagnostics")]
    made_bind(bind, kind, vtable);
    if there {
        crate::storagelean::spared(crate::storagelean::Spared::OnCard, len);
    } else {
        go_up(address, id, system, len, 0, summing);
    }
    add(MADE_BYTES, len as u64);
    #[cfg(feature = "diagnostics")]
    add(MADE_US, began.elapsed().as_micros() as u64);
    Some(address)
}

pub fn unmade(address: u64) {
    let mut g = state();
    if let Some(s) = g.as_mut() {
        s.release(address);
    }
}

pub fn ended(object: usize, system: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    match s.by_object.get(&object).copied() {
        Some(address) => {
            s.release(address);
            add(ENDED, 1);
        }
        None if crate::pager::in_arena(system, 1) => add(ENDED_NO_PIECE, 1),
        None => {}
    }
}

fn fill_upload(into: &mut [u8], read: impl FnOnce(&mut [u8]) -> bool) -> bool {
    let ok = read(into);
    if !ok {
        into.fill(0);
    }
    ok
}

pub(crate) struct Unsent {
    address: u64,
    id: u64,
    system: usize,
    len: usize,
    at: u64,
}

pub(crate) fn go_up_again(unsent: Unsent) {
    let Unsent { address, id, system, len, at } = unsent;
    let there = state().as_ref().is_some_and(|s| s.pieces.get(&address).is_some_and(|p| p.id == id));
    if there {
        go_up(address, id, system, len, at, false);
    }
}

fn go_up(address: u64, id: u64, system: usize, len: usize, at: u64, sums: bool) {
    if len == 0 {
        return;
    }
    wait_for_room(len as u64);
    let upload = upload(len as u64);
    let Some((buffer, offset, data)) = upload else {
        add(NO_UPLOAD, 1);
        said_once(&SAID_UPLOAD, "pieces: no upload memory; a piece's bytes did not go up (said once; counted)");
        release_room(len as u64);
        crate::uploadretry::piece(Unsent { address, id, system, len, at });
        return;
    };
    let sum = if sums { summed(system, len, Some(data)) } else { None };
    if sum.is_none() {
        let into = unsafe { std::slice::from_raw_parts_mut(data, len) };
        if !fill_upload(into, |into| crate::host::read_title(system as *const u8, into)) {
            add(UNREADABLE, 1);
        }
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    if let Some(p) = s.pieces.get_mut(&address).filter(|p| p.id == id && !p.again) {
        p.sum = sum;
    }
    let Some(to) = s.pieces.get(&address).filter(|p| p.id == id).and_then(|p| Some((s.buffers.get(&p.slot)?.resource.clone(), p.offset)))
    else {
        s.bytes = s.bytes.saturating_sub(len as u64);
        return;
    };
    let (to, offset_in) = to;
    s.copies.push(crate::host::CopyUp {
        class: crate::host::CopyClass::Pieces,
        to,
        from: buffer,
        offset,
        at: offset_in + at,
        len: len as u64,
    });
    HAS_COPIES.store(true, Ordering::Release);
}

fn wait_for_room(len: u64) {
    let mut g = state();
    let busy = |g: &Option<State>| g.as_ref().is_some_and(|s| s.bytes > 0 && s.bytes + len > MOST);
    if busy(&g) && !crate::uploadretry::under_way() {
        add(WAITS, 1);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while busy(&g) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                add(WAIT_TIMEOUTS, 1);
                break;
            }
            g = DRAINED.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    g.get_or_insert_with(State::default).bytes += len;
}

fn release_room(len: u64) {
    if let Some(s) = state().as_mut() {
        s.bytes = s.bytes.saturating_sub(len);
    }
}

pub(crate) fn take() -> Vec<crate::host::CopyUp> {
    if !HAS_COPIES.load(Ordering::Acquire)
        && NEXT_REST.load(Ordering::Acquire) > crate::host::submissions().1
    {
        return Vec::new();
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return Vec::new() };
    let settled_drop = s.settle();
    let copies = std::mem::take(&mut s.copies);
    HAS_COPIES.store(false, Ordering::Release);
    let had = s.bytes;
    s.bytes = 0;
    drop(g);
    if !settled_drop.is_empty() {
        crate::host::reap_now(0, settled_drop);
    }
    if had != 0 {
        DRAINED.notify_all();
    }
    copies
}

pub(crate) fn filled(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 || len == 0 {
        return;
    }
    let found: Vec<(u64, u64, usize, usize, u64)> = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        s.fills += 1;
        let (a, b) = (system, system + len);
        let meeting = s.meeting(a, b);
        meeting
            .into_iter()
            .filter_map(|address| {
                let p = s.pieces.get_mut(&address)?;
                #[cfg(feature = "diagnostics")]
                if p.bound {
                    add(FILLED_BOUND, 1);
                    p.bound = false;
                }
                (p.sum, p.again) = (None, true);
                let from = a.max(p.system);
                let to = b.min(p.system + p.used);
                (to > from).then(|| (address, p.id, from, to - from, (from - p.system) as u64))
            })
            .collect()
    };
    if found.is_empty() {
        add(FILLS_NO_PIECE, 1);
    }
    for (address, id, from, n, at) in found {
        go_up(address, id, from, n, at, false);
        add(FILLS, 1);
        add(FILL_BYTES, n as u64);
    }
}

pub(crate) fn released(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    for address in s.meeting(system, system + len.max(1)) {
        s.release(address);
        add(RELEASED, 1);
    }
}

#[track_caller]
pub(crate) fn answer(address: u64) -> Option<Arc<Shadow>> {
    if !holds(address, 1) {
        return None;
    }
    let shadow = SHADOWS.read().unwrap_or_else(|e| e.into_inner()).get(slot_of(address) as usize)?.clone();
    #[cfg(feature = "diagnostics")]
    {
        ANSWERED.note(std::panic::Location::caller(), 1);
        if let Some(s) = state().as_mut()
            && let Some(address) = s.at(address).map(|(a, _)| *a)
            && let Some(p) = s.pieces.get_mut(&address)
        {
            p.bound = true;
        }
    }
    shadow
}

#[cfg(feature = "diagnostics")]
pub(crate) fn arena_asked(address: u64, at: &'static std::panic::Location<'static>) {
    ARENA_ASKERS.note(at, 1);
    let mut first = FIRST_ARENA.lock().unwrap_or_else(|e| e.into_inner());
    if first.len() < 8 && !first.contains(&(address >> 16)) {
        first.push(address >> 16);
    }
}

pub fn system(address: u64) -> Option<u64> {
    if !holds(address, 1) {
        return None;
    }
    let g = state();
    let (a, p) = g.as_ref()?.at(address)?;
    Some(p.system as u64 + (address - a))
}

#[derive(Clone, Copy)]
pub(crate) enum Reader {
    Fill = 0,
    Constants = 1,
    Rects = 2,
    Header = 3,
    PackedIndices = 4,
    Map = 5,
}

#[cfg(feature = "diagnostics")]
const READERS: [&str; 6] = ["fills", "constant views", "rectangles", "vertex headers", "packed indices", "maps"];

pub(crate) fn readable(at: u64, len: u64, reader: Reader) -> u64 {
    if !holds(at, len) {
        return at;
    }
    let g = state();
    let Some((a, p)) = g.as_ref().and_then(|s| s.at(at)) else {
        add(READ_NO_PIECE, 1);
        return at;
    };
    add(READS + reader as usize, 1);
    if p.written {
        add(READS_WRITTEN + reader as usize, 1);
    }
    p.system as u64 + (at - a)
}

pub(crate) fn readable_unwritten(at: u64, len: u64, reader: Reader) -> Option<u64> {
    if !holds(at, len) {
        return Some(at);
    }
    let g = state();
    let Some((a, p)) = g.as_ref().and_then(|s| s.at(at)) else {
        add(READ_NO_PIECE, 1);
        return Some(at);
    };
    if p.written {
        return None;
    }
    add(READS + reader as usize, 1);
    Some(p.system as u64 + (at - a))
}

#[track_caller]
pub(crate) fn gpu_written(address: u64, len: u64) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    let Some(a) = s.at(address).map(|(a, _)| *a) else {
        if let Some(i) = s.asleep.iter().position(|a| (a.address..a.address + a.len).contains(&address))
            && let Some(a) = s.asleep.remove(i)
        {
            s.rest(a);
        }
        add(WRITES_NO_PIECE, 1);
        return;
    };
    let Some(p) = s.pieces.get_mut(&a) else { return };
    p.written = true;
    #[cfg(feature = "diagnostics")]
    {
        WRITERS.note(std::panic::Location::caller(), 1);
        add(WRITES + p.kind as usize, 1);
        add(WRITE_BYTES, len);
        let bind = p.bind;
        drop(g);
        let mut binds = WRITE_BINDS.lock().unwrap_or_else(|e| e.into_inner());
        *binds.entry(bind).or_default() += 1;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = len;
}

#[derive(Clone, Copy)]
pub(crate) enum Refused {
    PostBuild = 0,
    ListWrite = 1,
    TitleCopy = 2,
}

const REFUSALS: [&str; 3] = ["post-build sizes", "list writes", "title copies in memory"];

pub(crate) fn refused(what: Refused, at: u64, len: u64) {
    add(REFUSED_WRITES + what as usize, 1);
    static SAID: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
    SAID[what as usize].call_once(|| {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len,
            "pieces: a write of the layer's own at a piece's address is refused ({}; said once per kind, counted)",
            REFUSALS[what as usize]
        )
    });
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
pub(crate) enum Ours {
    BottomOfPipe = 0,
    TitleCopy = 1,
}

#[cfg(feature = "diagnostics")]
pub(crate) fn ours(at: usize, len: usize, kind: Ours) {
    if RANGE[1].load(Relaxed) == 0 || !crate::pager::in_arena(at, len.max(1)) {
        return;
    }
    let meets = state().as_ref().is_some_and(|s| !s.meeting(at, at + len.max(1)).is_empty());
    if meets {
        add(OURS + kind as usize, 1);
    }
}

pub fn alias_source(object: usize, size: u64) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    let mut g = state();
    let s = g.as_mut()?;
    let Some(&address) = s.by_object.get(&object) else {
        add(ALIAS_NO_PIECE, 1);
        return None;
    };
    if let Some(p) = s.pieces.get_mut(&address) {
        (p.sum, p.again) = (None, true);
    }
    if s.at(address).is_some_and(|(a, p)| address - a + size > p.len) {
        add(ALIAS_PAST_END, 1);
    }
    Some(address)
}

pub(crate) fn header(header: u64, vb: u64) {
    if !holds(vb, 1) {
        return;
    }
    let g = state();
    let Some(s) = g.as_ref() else { return };
    let same = match (s.at(header), s.at(vb)) {
        (Some((a, _)), Some((b, _))) => a == b,
        _ => false,
    };
    if !same {
        add(HEADER_OUTSIDE, 1);
    }
}

mod at {
    pub(super) const MADE: usize = 0;
    pub(super) const MADE_BYTES: usize = 3;
    #[cfg(feature = "diagnostics")]
    pub(super) const MADE_US: usize = 4;
    pub(super) const OVER_LIVE: usize = 5;
    pub(super) const REFUSED: usize = 6;
    pub(super) const NO_SLOT: usize = 7;
    pub(super) const NO_BUFFER: usize = 8;
    pub(super) const LARGE_MADE: usize = 9;
    pub(super) const OWN_MADE: usize = 10;
    pub(super) const RELEASED: usize = 11;
    pub(super) const SETTLED: usize = 12;
    pub(super) const FILLS: usize = 13;
    pub(super) const FILL_BYTES: usize = 14;
    pub(super) const FILLS_NO_PIECE: usize = 15;
    #[cfg(feature = "diagnostics")]
    pub(super) const FILLED_BOUND: usize = 16;
    pub(super) const NO_UPLOAD: usize = 17;
    pub(super) const UNREADABLE: usize = 18;
    pub(super) const WAITS: usize = 19;
    pub(super) const WAIT_TIMEOUTS: usize = 20;
    pub(super) const READS: usize = 21;
    pub(super) const READS_WRITTEN: usize = 27;
    pub(super) const READ_NO_PIECE: usize = 33;
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITES: usize = 34;
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITE_BYTES: usize = 37;
    pub(super) const WRITES_NO_PIECE: usize = 38;
    pub(super) const REFUSED_WRITES: usize = 39;
    #[cfg(feature = "diagnostics")]
    pub(super) const OURS: usize = 42;
    pub(super) const ALIAS_NO_PIECE: usize = 44;
    pub(super) const ALIAS_PAST_END: usize = 45;
    pub(super) const HEADER_OUTSIDE: usize = 46;
    #[cfg(feature = "diagnostics")]
    pub(super) const VERTEX_CONSTANT: usize = 47;
    pub(super) const UPLOADED: usize = 48;
    pub(super) const UPLOADED_BYTES: usize = 49;
    pub(super) const REMADE: usize = 50;
    pub(super) const OVER_BYTES: usize = 51;
    pub(super) const ENDED: usize = 52;
    pub(super) const ENDED_NO_PIECE: usize = 53;
    pub(super) const COPY_WAITS: usize = 54;
    pub(super) const RECTS_GONE: usize = 55;
    pub(super) const COUNTS: usize = 56;
}
use at::*;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

pub(crate) fn copies_waited() {
    add(COPY_WAITS, 1);
}

pub(crate) fn rects_gone() {
    add(RECTS_GONE, 1);
}

pub(crate) fn sent(copies: &[crate::host::CopyUp]) {
    add(UPLOADED, copies.len() as u64);
    add(UPLOADED_BYTES, copies.iter().map(|c| c.len).sum());
}

#[cfg(feature = "diagnostics")]
struct Askers([(AtomicUsize, AtomicU64); 32]);

#[cfg(feature = "diagnostics")]
impl Askers {
    const fn new() -> Askers {
        Askers([const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 32])
    }

    fn note(&self, at: &'static std::panic::Location<'static>, n: u64) {
        let key = std::ptr::from_ref(at) as usize;
        for slot in &self.0 {
            let held = slot.0.load(Relaxed);
            let ours = held == key
                || (held == 0 && slot.0.compare_exchange(0, key, Relaxed, Relaxed).map_or_else(|now| now == key, |_| true));
            if ours {
                slot.1.fetch_add(n, Relaxed);
                return;
            }
        }
    }

    fn take(&self, frames: f64) -> (f64, String) {
        let mut v: Vec<(String, u64)> = self
            .0
            .iter()
            .filter_map(|slot| {
                let (key, n) = (slot.0.load(Relaxed), slot.1.swap(0, Relaxed));
                (key != 0 && n > 0).then(|| (unsafe { &*(key as *const std::panic::Location<'static>) }.to_string(), n))
            })
            .collect();
        v.sort_by(|x, y| y.1.cmp(&x.1));
        let all = v.iter().map(|a| a.1).sum::<u64>() as f64 / frames;
        let named = v.iter().take(8).map(|(at, n)| format!("{at} {:.1}", *n as f64 / frames)).collect::<Vec<_>>().join(", ");
        (all, named)
    }
}

#[cfg(feature = "diagnostics")]
static ANSWERED: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static ARENA_ASKERS: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static WRITERS: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static FIRST_ARENA: Mutex<Vec<u64>> = Mutex::new(Vec::new());
#[cfg(feature = "diagnostics")]
static BIND_BITS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
#[cfg(feature = "diagnostics")]
static WRITE_BINDS: Mutex<BTreeMap<u16, u64>> = Mutex::new(BTreeMap::new());
#[cfg(feature = "diagnostics")]
static OTHER_CLASSES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
static OVER: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static OVER_NAMED: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
#[allow(clippy::too_many_arguments)]
fn made_over(address: u64, old: &Piece, made: u64, object: usize, vtable: usize, system: usize, len: usize, bind: u16) {
    let word = |at: usize| {
        let mut held = [0u8; 8];
        crate::host::read_title((old.object + at) as *const u8, &mut held).then(|| u64::from_le_bytes(held))
    };
    let as_made = word(0x18) == Some(old.system as u64) && (old.bind & 4 != 0 || word(0x38) == Some(address));
    let same_bytes = old.system == system && old.used == len;
    let case = usize::from(!same_bytes) * 2 + usize::from(!as_made);
    OVER[case].fetch_add(1, Relaxed);
    static NAMED: AtomicU64 = AtomicU64::new(0);
    if NAMED.fetch_add(1, Relaxed) < 24 {
        OVER_NAMED.lock().unwrap_or_else(|e| e.into_inner()).push(format!(
            "first: object {:#x} {:?} bind {:#x} memory {:#x}+{:#x} made {} makings ago, its header {}; second: \
             object {object:#x} {:?} bind {bind:#x} memory {system:#x}+{len:#x}; by {}",
            old.object,
            old.kind,
            old.bind,
            old.system,
            old.used,
            made.saturating_sub(old.id),
            if as_made { "as it was made" } else { "changed" },
            kind_of(vtable),
            crate::writers::chain_text(&crate::writers::title_chain()),
        ));
    }
}

#[cfg(feature = "diagnostics")]
fn made_bind(bind: u16, kind: Kind, vtable: usize) {
    for (bit, n) in BIND_BITS.iter().enumerate() {
        if bind >> bit & 1 != 0 {
            n.fetch_add(1, Relaxed);
        }
    }
    if bind & 3 != 0 && bind & 4 != 0 {
        add(VERTEX_CONSTANT, 1);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                bind = format_args!("{bind:#x}"),
                vtable = format_args!("{vtable:#x}"),
                "pieces: a buffer with a vertex or index bind and the constant-buffer bit has a piece; its +0x38 is a \
                 view record, which the root view loads take for an address (said once; counted)"
            )
        });
    }
    if kind == Kind::Other {
        let mut seen = OTHER_CLASSES.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&vtable) {
            seen.push(vtable);
            tracing::debug!(
                vtable = format_args!("{vtable:#x}"),
                bind = format_args!("{bind:#x}"),
                "pieces: a piece of a buffer object of another class than placed buffers and vertex buffers (said once \
                 per class)"
            );
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let (live, live_bytes, large, own, resting, waiting) = state().as_ref().map_or((0, 0, 0, 0, 0, 0), |s| {
        (
            s.pieces.len(),
            s.pieces.values().map(|p| p.len).sum::<u64>(),
            s.buffers.values().filter(|b| b.free.is_some()).count(),
            s.buffers.values().filter(|b| b.free.is_none()).count(),
            s.resting.len(),
            s.bytes,
        )
    });
    tracing::debug!(
        "  pieces per frame: made {:.2} placed, {:.2} vertex copies, {:.2} other ({:.2} MB, {:.2} ms on the making \
         threads); vertex copies' fills {:.2} ({:.3} MB), fills with no piece {:.2}; copies sent up {:.2} ({:.2} MB); \
         released by the allocator {:.2}, at their object's end {:.2} (ends of objects in the arena with no piece \
         {:.2}), at their object's making again {:.2}; spaces free again once the submissions started at their \
         release finished {:.2}; buffer objects made over bytes a live piece has {:.2} ({:.3} MB of such bytes); large \
         buffers made {:.3}, own buffers made {:.3}; now \
         {live} pieces ({} MB), {large} large buffers, {own} own buffers, {resting} spaces waiting, {:.1} MB up \
         waiting; refused (served from title memory) {}: no slot {}, no buffer {}; upload memory refused {}, reads \
         not all there {}, waits for upload memory {:.2} ({:.2} gave up after 1 s)",
        per(MADE),
        per(MADE + 1),
        per(MADE + 2),
        mb(MADE_BYTES),
        c[MADE_US] as f64 / 1e3 / frames,
        per(FILLS),
        mb(FILL_BYTES),
        per(FILLS_NO_PIECE),
        per(UPLOADED),
        mb(UPLOADED_BYTES),
        per(RELEASED),
        per(ENDED),
        per(ENDED_NO_PIECE),
        per(REMADE),
        per(SETTLED),
        per(OVER_LIVE),
        mb(OVER_BYTES),
        per(LARGE_MADE),
        per(OWN_MADE),
        live_bytes >> 20,
        waiting as f64 / 1e6,
        c[REFUSED],
        c[NO_SLOT],
        c[NO_BUFFER],
        c[NO_UPLOAD],
        c[UNREADABLE],
        per(WAITS),
        per(WAIT_TIMEOUTS),
    );
    let n = crate::sparse::counts(crate::sparse::Class::Geometry);
    let mib = |b: u64| b as f64 / (1 << 20) as f64;
    const STEPS: [u64; 4] = [64 << 10, 256 << 10, 1 << 20, 4 << 20];
    let on_steps: [u64; 4] = state().as_ref().map_or([0; 4], |s| {
        let mut held = [0u64; 4];
        let mut next = [0u64; 4];
        for (&address, p) in &s.pieces {
            for (i, step) in STEPS.iter().enumerate() {
                let first = (address / step).max(next[i]);
                let end = (address + p.len).div_ceil(*step);
                if end > first {
                    held[i] += (end - first) * step;
                    next[i] = end;
                }
            }
        }
        held
    });
    tracing::debug!(
        "  pieces, the large buffers as reserved buffers with memory where pieces lie (tiled resources tier {}; from \
         tier 2): {} alive ({:.0} MB reserved, {:.1} MB with memory in {} chunks mapped); per frame: chunks mapped \
         {:.2}, unmapped {:.2}, the copy queue told to wait for mappings {:.2}; since the start: pieces refused for \
         want of a chunk's memory {} (expected 0), large buffers made whole instead {}; the live pieces lie on {:.0} \
         MB in steps of 64 KiB, {:.0} of 256 KiB, {:.0} of 1 MiB, {:.0} of 4 MiB (own buffers with them)",
        n.tier,
        n.buffers,
        mib(n.reserved),
        mib(n.held),
        n.mapped,
        n.maps as f64 / frames,
        n.unmaps as f64 / frames,
        per(COPY_WAITS),
        n.refused,
        n.whole,
        mib(on_steps[0]),
        mib(on_steps[1]),
        mib(on_steps[2]),
        mib(on_steps[3]),
    );
    let (answered, answerers) = ANSWERED.take(frames);
    let (arena, arena_askers) = ARENA_ASKERS.take(frames);
    let first: Vec<u64> = std::mem::take(&mut *FIRST_ARENA.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  pieces per frame, lookups answered from pieces {answered:.0} ({answerers}; a bind kept by a draw's memo or \
         a staged view asks once); arena addresses with no piece \
         answered as title memory {arena:.1} ({arena_askers}; the first blocks: {})",
        first.iter().map(|b| format!("{:#x}", b << 16)).collect::<Vec<_>>().join(", "),
    );
    let (writes, writers) = WRITERS.take(frames);
    let binds: BTreeMap<u16, u64> = std::mem::take(&mut *WRITE_BINDS.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  pieces per frame, shader writes declared into pieces {writes:.2} ({writers}; {:.2} MB), by kind {}, by bind \
         {}; into the range with no piece {:.2}",
        mb(WRITE_BYTES),
        KINDS.iter().enumerate().map(|(i, k)| format!("{k} {:.2}", per(WRITES + i))).collect::<Vec<_>>().join(", "),
        binds.iter().map(|(b, n)| format!("{b:#x} {:.2}", *n as f64 / frames)).collect::<Vec<_>>().join(", "),
        per(WRITES_NO_PIECE),
    );
    tracing::debug!(
        "  pieces per frame, the layer's reads at a piece's address, from its system copy: {}; of pieces a program was \
         declared to write (the card's bytes differ): {}; at an address of the range with no piece {:.2}; rectangles \
         whose system copy was gone at submission (not drawn) {:.2}; writes of ours refused (expected 0): {}; \
         writes of ours into a live piece's system copy (expected 0): bottom-of-pipe \
         {:.2}, title copies {:.2}",
        READERS.iter().enumerate().map(|(i, r)| format!("{r} {:.2}", per(READS + i))).collect::<Vec<_>>().join(", "),
        READERS
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{r} {:.2}", per(READS_WRITTEN + i)))
            .collect::<Vec<_>>()
            .join(", "),
        per(READ_NO_PIECE),
        per(RECTS_GONE),
        REFUSALS.iter().enumerate().map(|(i, r)| format!("{r} {:.2}", per(REFUSED_WRITES + i))).collect::<Vec<_>>().join(", "),
        per(OURS),
        per(OURS + 1),
    );
    let bits: Vec<String> = BIND_BITS
        .iter()
        .enumerate()
        .filter_map(|(bit, n)| {
            let n = n.swap(0, Relaxed);
            (n > 0).then(|| format!("{:#x} {:.2}", 1u32 << bit, n as f64 / frames))
        })
        .collect();
    tracing::debug!(
        "  pieces per frame, the title's premises: pieces made by bind bit {}; with a vertex or index bit and the \
         constant-buffer bit {:.2} (expected 0); vertex copies filled again after a lookup answered from them {:.2} (expected 0); \
         ray-tracing vertex headers outside the vertex buffer's piece {:.2}; compute graph sources with no piece \
         {:.2}, asking past their piece's end {:.2}",
        if bits.is_empty() { "none".to_owned() } else { bits.join(", ") },
        per(VERTEX_CONSTANT),
        per(FILLED_BOUND),
        per(HEADER_OUTSIDE),
        per(ALIAS_NO_PIECE),
        per(ALIAS_PAST_END),
    );
    let over: Vec<u64> = OVER.iter().map(|n| n.load(Relaxed)).collect();
    if over.iter().any(|&n| n > 0) {
        tracing::debug!(
            "  pieces, buffer objects made over bytes of a live piece since the start: over the same bytes, the first \
             object's header as it was made {}, changed {}; over other bytes that meet them, as it was made {}, \
             changed {}",
            over[0],
            over[1],
            over[2],
            over[3],
        );
        for line in std::mem::take(&mut *OVER_NAMED.lock().unwrap_or_else(|e| e.into_inner())).iter() {
            tracing::debug!("  pieces, a buffer object made over bytes of a live piece: {line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asleep(first: u32, len: u64, sum: u8, since: std::time::Instant) -> Asleep {
        let offset = u64::from(first) * UNIT;
        Asleep { address: offset, slot: 0, offset, len, used: len as usize - 3, sum: [sum; 32], system: 0, asked: 0, span: None, since }
    }

    #[test]
    fn a_kept_piece_wakes_for_its_own_bytes_only_and_the_oldest_go() {
        let start = std::time::Instant::now();
        let mut s = State::default();
        for (i, sum) in [1, 2, 1].into_iter().enumerate() {
            s.asleep.push_back(asleep(i as u32 * 4096, 1 << 20, sum, start));
        }
        let used = (1 << 20) - 3;
        assert!(s.wake(used, &[3; 32]).is_none() && s.wake(used + 1, &[1; 32]).is_none());
        assert_eq!(s.wake(used, &[1; 32]).map(|a| a.offset), Some(2 << 20), "the last released first");
        s.asleep.push_back(asleep(9 * 4096, 1 << 20, 4, start + std::time::Duration::from_secs(3)));
        s.let_sleep(2 << 20, start);
        assert_eq!((s.asleep.len(), s.resting.len()), (2, 1));
        let Rest::Units(slot, first, n, None) = &s.resting[0].1 else { panic!("a piece of a large buffer") };
        assert_eq!((*slot, *first, *n), (0, 0, 4096));
        s.let_sleep(ASLEEP_MOST, start + ASLEEP_TIME + std::time::Duration::from_millis(1));
        assert_eq!((s.asleep.len(), s.resting.len()), (1, 2), "its time is over");
        s.let_sleep(0, start);
        assert_eq!((s.asleep.len(), s.resting.len()), (0, 3));
    }

    #[test]
    fn the_hash_is_of_the_bytes_that_went_up() {
        for len in [1usize, 4096, PART, PART + 1, 3 * PART + 77] {
            let from: Vec<u8> = (0..len).map(|i| (i * 31 >> 3) as u8).collect();
            let mut up = vec![0u8; len + 64];
            let sum = summed(from.as_ptr() as usize, len, Some(up.as_mut_ptr()));
            assert_eq!(sum, Some(*blake3::hash(&from).as_bytes()));
            assert_eq!(up[..len], from[..]);
            assert!(up[len..].iter().all(|&b| b == 0));
            assert_eq!(summed(from.as_ptr() as usize, len, None), sum);
        }
        assert_eq!(summed(8, 4096, None), None, "no memory there");
    }

    #[test]
    fn whole_buffer_size_switch_keeps_large_by_default_and_aligns_down() {
        assert_eq!(whole_mb(None), LARGE);
        assert_eq!(whole_mb(Some("0")), LARGE);
        assert_eq!(whole_mb(Some("nonsense")), LARGE);
        assert_eq!(whole_mb(Some("64")), 64 << 20);
        assert_eq!(whole_mb(Some(" 128 ")), 128 << 20);
        assert_eq!(whole_mb(Some("5")), 4 << 20);
        assert_eq!(whole_mb(Some("1")), 4 << 20);
        assert_eq!(whole_mb(Some("255")), 252 << 20);
        assert_eq!(whole_mb(Some("256")), LARGE);
        assert_eq!(whole_mb(Some("1000")), LARGE);
        assert_eq!(large_units(LARGE), UNITS);
        assert_eq!(large_units(64 << 20), ((64 << 20) - TAIL) as u32 / UNIT as u32);
        assert_eq!(large_units(4 << 20), ((4 << 20) - TAIL) as u32 / UNIT as u32);
    }

    #[test]
    fn a_failed_upload_read_is_zeroed() {
        let mut buf = [0xA5u8; 64];
        assert!(fill_upload(&mut buf, |into| {
            into[..4].copy_from_slice(b"abcd");
            true
        }));
        assert_eq!(&buf[..4], b"abcd");
        assert_eq!(buf[4], 0xA5);
        let mut buf = [0xA5u8; 64];
        assert!(!fill_upload(&mut buf, |into| {
            into[..4].copy_from_slice(b"abcd");
            false
        }));
        assert!(buf.iter().all(|&b| b == 0));
    }
}

#[cfg(test)]
mod chunk_tests {
    use super::{CHUNK, LARGE, LOW_VRAM_BUDGET_MOST, chunk_for};

    #[test]
    fn sparse_chunk_switch_keeps_default_and_selects_by_budget() {
        assert_eq!(chunk_for(None, Some(24 << 30)), CHUNK);
        for off in ["", "0", "off", "false", "no"] {
            assert_eq!(chunk_for(Some(off), Some(8 << 30)), CHUNK, "{off:?}");
        }
        assert_eq!(chunk_for(Some("auto"), Some(7 << 30)), 64 << 10);
        assert_eq!(chunk_for(Some("auto"), Some(LOW_VRAM_BUDGET_MOST)), 64 << 10);
        assert_eq!(chunk_for(Some("auto"), Some(LOW_VRAM_BUDGET_MOST + 1)), 256 << 10);
        assert_eq!(chunk_for(Some("auto"), Some(13_670u64 << 20)), 256 << 10);
        assert_eq!(chunk_for(Some("auto"), Some(24 << 30)), 256 << 10);
        assert_eq!(chunk_for(Some("auto"), None), 256 << 10);
        assert_eq!(chunk_for(Some(" 256 "), Some(8 << 30)), 256 << 10);
        assert_eq!(chunk_for(Some("192"), Some(8 << 30)), 256 << 10);
        assert_eq!(chunk_for(Some("1"), Some(8 << 30)), 64 << 10);
        assert_eq!(chunk_for(Some("65536"), Some(8 << 30)), 16 << 20);
        assert_eq!(chunk_for(Some("256kb"), Some(8 << 30)), CHUNK);
    }

    #[test]
    fn every_selected_chunk_divides_the_large_buffer_and_a_tile() {
        for chunk in [64 << 10, 256 << 10, 1 << 20, 4 << 20, 16 << 20] {
            assert_eq!(chunk % (64 << 10), 0, "{chunk:#x}");
            assert_eq!(LARGE % chunk, 0, "{chunk:#x}");
        }
    }
}
