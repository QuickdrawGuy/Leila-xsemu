#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{self, DESCRIPTOR_HEAP, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid};
use crate::resource::{Memory, PAGEABLE_IIDS};

pub(crate) mod host;
#[cfg(test)]
mod read_tests;
pub(crate) mod stage;

pub fn translate_as_host(null_slot: u32) {
    leila_shader::emit::set_view_heap_limit(null_slot);
    leila_shader::emit::set_view_title_limit(host::title_end(null_slot.saturating_add(1)));
}

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

#[repr(C)]
pub(crate) struct Heap {
    object: Object,
    desc: HeapDesc,
    pub(crate) start: u64,
    memory: Option<Memory>,
    host: std::sync::OnceLock<Option<host::HostHeap>>,
    pending: std::sync::Mutex<Vec<u32>>,
}

pub(crate) fn heap<'a>(this: This) -> &'a Heap {
    unsafe { &*this.cast::<Heap>() }
}

impl Heap {
    pub(crate) fn samplers(&self) -> bool {
        self.desc.kind == SAMPLERS
    }

    pub(crate) fn host(&self) -> Option<&host::HostHeap> {
        if let Some(h) = self.host.get() {
            return h.as_ref();
        }
        if self.desc.flags & SHADER_VISIBLE == 0 || !matches!(self.desc.kind, VIEWS_KIND | SAMPLERS)
        {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        self.host
            .get_or_init(|| {
                let step = u64::from(increment(self.desc.kind)?);
                let h = host::HostHeap::new(self.samplers(), self.desc.count)?;
                for i in pending.drain(..) {
                    h.mirror(i, self.start + u64::from(i) * step, false);
                }
                Some(h)
            })
            .as_ref()
    }

    pub(crate) fn handle(&self, index: u32) -> Option<u64> {
        let step = u64::from(increment(self.desc.kind)?);
        (index < self.desc.count).then(|| self.start + u64::from(index) * step)
    }

    pub(crate) fn index(&self, handle: u64) -> Option<u32> {
        let step = u64::from(increment(self.desc.kind)?);
        let at = handle.checked_sub(self.start)?;
        let index = at / step;
        (index < u64::from(self.desc.count)).then_some(index as u32)
    }

    pub(crate) fn end(&self) -> u64 {
        increment(self.desc.kind).map_or(self.start, |step| self.start + u64::from(step) * u64::from(self.desc.count))
    }
}

const VIEWS_KIND: u32 = 0;
const SAMPLERS: u32 = 1;
const SHADER_VISIBLE: u32 = 1;

#[cfg(test)]
pub(crate) fn test_view_heap() -> Box<Heap> {
    Box::new(Heap { object: Object::new(&FUNCTIONS),
        desc: HeapDesc { kind: VIEWS_KIND, count: 32, flags: SHADER_VISIBLE, nodes: 0 },
        start: 0, memory: None, host: Default::default(), pending: Default::default() })
}

static SHADER_HEAPS: std::sync::RwLock<Vec<(u64, u64, usize)>> = std::sync::RwLock::new(Vec::new());

static SHADER_HEAPS_READ: std::sync::atomic::AtomicPtr<Vec<(u64, u64, usize)>> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

fn shader_heaps_change(f: impl FnOnce(&mut Vec<(u64, u64, usize)>)) {
    let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
    f(&mut heaps);
    let read = Box::leak(Box::new(heaps.clone()));
    SHADER_HEAPS_READ.store(read, std::sync::atomic::Ordering::Release);
}

fn shader_slot<'a>(handle: u64) -> Option<(&'a Heap, u32)> {
    let heaps = unsafe { SHADER_HEAPS_READ.load(std::sync::atomic::Ordering::Acquire).as_ref() }?;
    let &(_, _, at) = heaps
        .iter()
        .find(|&&(start, end, _)| (start..end).contains(&handle))?;
    let heap = unsafe { &*(at as *const Heap) };
    Some((heap, heap.index(handle)?))
}

fn mirror_heap(heap: &Heap, index: u32, handle: u64, by: host::By) {
    if let Some(host) = heap.host.get() {
        if let Some(host) = host {
            host.mirror_by_discard(index, handle, by);
        }
        return;
    }
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.push(index),
        Some(host) => {
            drop(pending);
            if let Some(host) = host {
                host.mirror_by_discard(index, handle, by);
            }
        }
    }
}

fn mirror(handle: u64, by: host::By) {
    if let Some((heap, index)) = shader_slot(handle) {
        mirror_heap(heap, index, handle, by);
    }
}

fn desc_copy_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_on_unless_off("LEILA_OPT_DESC_COPY"))
}

fn desc_shape_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| opt_on_unless_off("LEILA_OPT_DESC_SHAPE"))
}

fn opt_on_unless_off(name: &str) -> bool {
    std::env::var_os(name).is_none() || leila_core::switch::on(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeHeap {
    None,
    Single(usize),
    Fallback,
}

fn batch_heap(heaps: &[(u64, u64, usize)], dst: u64, end: u64) -> RangeHeap {
    let Some(&(start, heap_end, at)) = heaps.iter().find(|&&(start, heap_end, _)| start < end && heap_end > dst) else {
        return RangeHeap::None;
    };
    if start <= dst && end <= heap_end {
        RangeHeap::Single(at)
    } else {
        RangeHeap::Fallback
    }
}

fn mirror_range(dst: u64, count: u32, step: u64, by: host::By) {
    if count == 0 || step == 0 {
        return;
    }
    let Some(heaps) = (unsafe { SHADER_HEAPS_READ.load(std::sync::atomic::Ordering::Acquire).as_ref() }) else {
        return;
    };
    let Some(len) = u64::from(count).checked_mul(step) else {
        for i in 0..u64::from(count) {
            mirror(dst.wrapping_add(i.wrapping_mul(step)), by);
        }
        return;
    };
    let Some(end) = dst.checked_add(len) else {
        for i in 0..u64::from(count) {
            mirror(dst.wrapping_add(i.wrapping_mul(step)), by);
        }
        return;
    };
    match batch_heap(heaps, dst, end) {
        RangeHeap::None => return,
        RangeHeap::Single(at) => {
            let heap = unsafe { &*(at as *const Heap) };
            if u64::from(increment(heap.desc.kind).unwrap_or(0)) == step
                && let Some(base) = heap.index(dst)
                && u64::from(base) + u64::from(count) <= u64::from(heap.desc.count)
                && let Some(host) = heap.host.get()
            {
                if let Some(host) = host {
                    for i in 0..count {
                        host.mirror_by_discard(base + i, dst + u64::from(i) * step, by);
                    }
                }
                return;
            }
        }
        RangeHeap::Fallback => {}
    }
    for i in 0..u64::from(count) {
        mirror(dst + i * step, by);
    }
}

pub(crate) fn mirror_now(handle: u64) {
    mirror(handle, host::By::Drain);
}

pub fn view_slot_freeing(handle: u64) {
    crate::texevents::slot_freed(handle);
    if crate::slotfree::active()
        && let Some((heap, index)) = shader_slot(handle)
        && let Some(Some(host)) = heap.host.get()
    {
        host.buffer_slot_freeing(index);
    }
}

pub fn view_slot_freed(handle: u64) {
    if let Some((heap, index)) = shader_slot(handle)
        && let Some(Some(host)) = heap.host.get()
    {
        host.buffer_slot_freed(index);
    }
}

pub(crate) fn view_slot_returning(handle: u64) {
    if let Some((heap, index)) = shader_slot(handle)
        && let Some(Some(host)) = heap.host.get()
    {
        host.buffer_slot_returning(index);
        if host.keeps(index) {
            mirror_now(handle);
        }
    }
}

pub(crate) fn remake(handle: u64, by: host::By) {
    let Some((heap, index)) = shader_slot(handle) else {
        return;
    };
    if let Some(Some(host)) = heap.host.get() {
        host.remake(index, handle, by);
    }
}

pub(crate) fn structure_view_at(handle: u64) -> Option<u64> {
    shader_slot(handle)?;
    view(handle).as_ref().and_then(structure_address)
}

pub(crate) fn structure_address(view: &View) -> Option<u64> {
    match view {
        View::Shader(_, Some(d)) if d[1] == 11 => Some(u64::from(d[4]) | u64::from(d[5]) << 32),
        _ => None,
    }
}

pub(crate) fn unmake_shown(handle: u64, texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> bool {
    let Some((heap, index)) = shader_slot(handle) else {
        return false;
    };
    match heap.host.get() {
        Some(Some(host)) => host.unmake_shown(index, handle, texture),
        _ => false,
    }
}

pub(crate) fn let_go_ended(ended: &dyn Fn(&windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> bool) -> usize {
    const BUFFER: u32 = 1;
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let mut went = 0;
    for &(_, _, at) in heaps.iter() {
        let heap = unsafe { &*(at as *const Heap) };
        if heap.samplers() {
            continue;
        }
        let Some(Some(host)) = heap.host.get() else { continue };
        let gone = host.let_go_ended(ended);
        went += gone.len();
        for slot in gone {
            if let Some(handle) = heap.handle(slot)
                && let Some(View::Placed(_, resource, desc)) = view(handle)
                && resource[0] != BUFFER
                && crate::regions::pool_range_of(desc[10] as usize | (desc[11] as usize) << 32).is_some()
            {
                host.remake(slot, handle, host::By::Write);
            }
        }
    }
    went
}

pub(crate) fn release_dynamic(heap: usize, first: u32, n: u32) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.release(first, n);
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        let at = std::ptr::from_ref::<Heap>(self) as usize;
        shader_heaps_change(|heaps| heaps.retain(|&(_, _, h)| h != at));
        if let Some(Some(host)) = self.host.get() {
            crate::draw::forget_heap(host);
            crate::memory::forget_heap(host);
        }
    }
}

fn increment(kind: u32) -> Option<u32> {
    [32, 16, 128, 128].get(kind as usize).copied()
}

pub(crate) extern "system" fn increment_size(_: This, kind: u32) -> u32 {
    increment(kind).unwrap_or(0)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RtvRecord {
    tag: u32,
    described: u32,
    pub(crate) resource: This,
    desc: [u32; 6],
}
unsafe impl Send for RtvRecord {}
const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
const _: () = assert!(size_of::<RtvRecord>() <= 112);

impl RtvRecord {
    pub(crate) fn desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC> {
        const TEXTURE_2D: u32 = 4;
        self.host_desc(TEXTURE_2D)
    }

    pub(crate) fn depth_desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC> {
        const TEXTURE_2D: u32 = 3;
        self.host_desc(TEXTURE_2D)
    }

    fn host_desc<T>(&self, dimension: u32) -> Option<T> {
        assert!(size_of::<T>() <= size_of::<[u32; 6]>());
        let mut words = if self.described != 0 {
            self.desc
        } else {
            [
                crate::resource::view_format(self.resource)?,
                dimension,
                0,
                0,
                0,
                0,
            ]
        };
        words[0] = crate::resource::target_format(crate::resource::pc_format(words[0]));
        Some(unsafe { (&raw const words).cast::<T>().read_unaligned() })
    }
}

pub(crate) extern "system" fn create_rtv(
    _: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    if handle == 0 {
        return;
    }
    let described = unsafe { desc.as_ref() };
    let record = RtvRecord {
        tag: RTV_TAG,
        described: u32::from(described.is_some()),
        resource,
        desc: described.copied().unwrap_or_default(),
    };
    unsafe { (handle as *mut RtvRecord).write_unaligned(record) };
}

pub(crate) extern "system" fn create_dsv(
    this: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    create_rtv(this, resource, desc, handle);
    if handle != 0 {
        unsafe { (handle as *mut u32).write_unaligned(DSV_TAG) };
    }
}
const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum View {
    Constant(u64, u32),
    Shader(usize, Option<[u32; 10]>),
    Unordered(usize, usize, Option<[u32; 10]>),
    Sampler([u32; 13]),
    ConsoleSampler([u32; 27]),
    Placed(bool, [u32; 14], [u32; 16]),
}

impl View {
    pub(crate) fn is_buffer(&self) -> bool {
        const BUFFER: u32 = 1;
        match self {
            View::Placed(unordered, resource, _) => *unordered || resource[0] == BUFFER,
            View::Constant(..) => true,
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                crate::resource::buffer_bytes(*r as This).is_some()
            }
            View::Sampler(_) | View::ConsoleSampler(_) => false,
        }
    }
}

struct Views {
    list: Vec<(View, u32)>,
    index: std::collections::BTreeMap<View, u32>,
    by_resource: std::collections::BTreeMap<usize, Vec<u32>>,
    free: Vec<u32>,
    ownerless: std::collections::VecDeque<(u32, u32)>,
    asked_again: Vec<u64>,
    shapes: usize,
}

static VIEWS: std::sync::Mutex<Views> = std::sync::Mutex::new(Views {
    list: Vec::new(),
    index: std::collections::BTreeMap::new(),
    by_resource: std::collections::BTreeMap::new(),
    free: Vec::new(),
    ownerless: std::collections::VecDeque::new(),
    asked_again: Vec::new(),
    shapes: 0,
});
const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

const KIND_SHIFT: u32 = 30;
const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
const CONSTANT: u32 = 1;
const PLACED: u32 = 2;
const MIP: u32 = 3;
const CONSTANT_ADDRESS_BITS: u32 = 47;
const PLACED_ADDRESS_BITS: u32 = 40;
const SHAPES: usize = 1 << (62 - PLACED_ADDRESS_BITS);

type Shape = (bool, [u32; 14], [u32; 14]);

static SHAPE_PAGES: [std::sync::OnceLock<Box<[std::sync::OnceLock<Shape>]>>; SHAPES / SHAPE_PAGE] =
    [const { std::sync::OnceLock::new() }; SHAPES / SHAPE_PAGE];
const SHAPE_PAGE: usize = 1 << 10;

fn shape_at(n: usize) -> Option<&'static Shape> {
    SHAPE_PAGES.get(n / SHAPE_PAGE)?.get()?.get(n % SHAPE_PAGE)?.get()
}

static SHAPE_INDEX: [std::sync::atomic::AtomicU32; SHAPES * 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; SHAPES * 2];

fn shape_hash(shape: &Shape) -> u64 {
    if desc_shape_opt() { shape_hash_fast(shape) } else { shape_hash_serial(shape) }
}

fn shape_hash_serial(shape: &Shape) -> u64 {
    let mut h = u64::from(shape.0);
    for &word in shape.1.iter().chain(&shape.2) {
        h = (h ^ u64::from(word)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 29;
    }
    h
}

fn shape_hash_fast(shape: &Shape) -> u64 {
    const MIX: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut lanes = [
        MIX ^ u64::from(shape.0),
        0x243F_6A88_85A3_08D3,
        0x1319_8A2E_0370_7344,
        0xA409_3822_299F_31D0,
    ];
    for i in 0..14 {
        let pair = u64::from(shape.1[i]) | u64::from(shape.2[i]) << 32;
        let lane = &mut lanes[i & 3];
        *lane = (*lane ^ pair).wrapping_mul(MIX).rotate_left(29);
    }
    let mut h = lanes[0] ^ lanes[1].rotate_left(13) ^ lanes[2].rotate_left(29) ^ lanes[3].rotate_left(47);
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^ (h >> 31)
}

fn shape_cache2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_OPT_SHAPE_CACHE");
        if on {
            tracing::info!("descriptor views: 2-way tagged shape cache and 32-byte record loads (LEILA_OPT_SHAPE_CACHE)");
        }
        on
    })
}

const SHAPE_INDEX_MASK: u32 = (1 << 23) - 1;
const SHAPE_TAG_SHIFT: u32 = 23;
const SHAPE_TAG_MASK: u32 = !SHAPE_INDEX_MASK;

#[inline(always)]
fn shape_tag(h: u64) -> u32 {
    ((h as u32) << SHAPE_TAG_SHIFT) & SHAPE_TAG_MASK
}

fn shape_index_entry(n: u32, h: u64, tagged: bool) -> u32 {
    if tagged { shape_tag(h) | (n + 1) } else { n + 1 }
}

fn shape_indexed(shape: &Shape, h: u64) -> Result<u32, usize> {
    const _: () = assert!((SHAPES * 2).is_power_of_two());
    const _: () = assert!(SHAPES <= SHAPE_INDEX_MASK as usize);
    let tagged = shape_cache2();
    let mask = (SHAPES * 2) - 1;
    let mut at = (h >> (64 - (SHAPES * 2).trailing_zeros())) as usize;
    let tag = shape_tag(h);
    loop {
        let entry = SHAPE_INDEX[at].load(std::sync::atomic::Ordering::Acquire);
        if entry == 0 {
            return Err(at);
        }
        if tagged {
            if (entry & SHAPE_TAG_MASK) == tag {
                let n = entry & SHAPE_INDEX_MASK;
                if n >= 1 && shape_at(n as usize - 1) == Some(shape) {
                    return Ok(n - 1);
                }
            }
        } else if shape_at(entry as usize - 1) == Some(shape) {
            return Ok(entry - 1);
        }
        at = (at + 1) & mask;
    }
}

const SHAPE_NUMBERS_KEPT: usize = 1 << 9;
const SHAPE_NUMBERS_SETS: usize = 1 << 9;

#[derive(Clone)]
struct CachedShape {
    hash: u64,
    number: u32,
    shape: Shape,
}

#[cfg(feature = "diagnostics")]
static SHAPES_NUMBERED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
pub(crate) fn shapes_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let [own, indexed, locked] = [0, 1, 2].map(|i| SHAPES_NUMBERED[i].swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  placed views' shapes numbered per frame: {own:.0} from the thread's own list, {indexed:.0} from the index, \
         {locked:.1} under the views' lock"
    );
}

thread_local! {
    static SHAPE_NUMBERS: std::cell::RefCell<Vec<[Option<CachedShape>; 2]>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn shape_number(shape: Shape) -> Option<u32> {
    #[cfg(feature = "diagnostics")]
    let had = |by: usize| SHAPES_NUMBERED[by].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let h = shape_hash(&shape);
    let tagged = shape_cache2();
    let sets = if tagged { SHAPE_NUMBERS_SETS } else { SHAPE_NUMBERS_KEPT };
    let at = h as usize & (sets - 1);
    let known = SHAPE_NUMBERS.with_borrow(|kept| {
        let Some(ways) = kept.get(at) else { return None };
        if tagged {
            if let Some(c) = &ways[0] && c.hash == h && c.shape == shape {
                return Some(c.number);
            }
            if let Some(c) = &ways[1] && c.hash == h && c.shape == shape {
                return Some(c.number);
            }
            None
        } else {
            ways[0].as_ref().filter(|c| c.shape == shape).map(|c| c.number)
        }
    });
    if known.is_some() {
        #[cfg(feature = "diagnostics")]
        had(0);
        return known;
    }
    let n = match shape_indexed(&shape, h) {
        Ok(n) => {
            #[cfg(feature = "diagnostics")]
            had(1);
            n
        }
        Err(_) => {
            #[cfg(feature = "diagnostics")]
            had(2);
            VIEWS.lock().unwrap_or_else(|e| e.into_inner()).shape(shape, h)?
        }
    };
    SHAPE_NUMBERS.with_borrow_mut(|kept| {
        if kept.is_empty() {
            kept.resize_with(sets, || [None, None]);
        }
        let ways = &mut kept[at];
        if tagged {
            ways[1] = ways[0].take();
            ways[0] = Some(CachedShape { hash: h, number: n, shape });
        } else {
            ways[0] = Some(CachedShape { hash: 0, number: n, shape });
        }
    });
    Some(n)
}

#[cfg(feature = "diagnostics")]
static NAMED_WHOLE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn kind_words(kind: u32, payload: u64) -> [u32; 2] {
    [payload as u32, kind << KIND_SHIFT | (payload >> 32) as u32]
}

fn payload(i: u32, generation: u32) -> u64 {
    u64::from(generation & GENERATIONS) << 32 | u64::from(i)
}

fn constant_words(address: u64, size: u32) -> Option<[u32; 2]> {
    if address >> CONSTANT_ADDRESS_BITS != 0 {
        return None;
    }
    let code = if size < 1 << 14 {
        u64::from(size)
    } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
        1 << 14 | u64::from(size >> 8)
    } else {
        return None;
    };
    Some(kind_words(CONSTANT, code << CONSTANT_ADDRESS_BITS | address))
}

fn constant_of(i: u32, generation: u32) -> View {
    let payload = payload(i, generation);
    let code = (payload >> CONSTANT_ADDRESS_BITS) as u32;
    let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
    View::Constant(payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), size)
}

fn normalize_placed_desc(unordered: bool, desc: &[u32; 16]) -> [u32; 16] {
    let mut out = [0u32; 16];
    let used = if unordered {
        match desc[1] {
            1 => 9,
            2 => 3,
            3 => 5,
            4 => 4,
            5 => 6,
            8 => 5,
            _ => 10,
        }
    } else {
        match desc[1] {
            1 => 9,
            2 => 7,
            3 => 9,
            4 => 8,
            5 => 10,
            6 => 4,
            7 => 6,
            8 => 7,
            9 => 7,
            10 => 9,
            11 => 6,
            _ => 10,
        }
    };
    out[..used].copy_from_slice(&desc[..used]);
    if !unordered {
        out[3] = 0;
    }
    out[10] = desc[10];
    out[11] = desc[11];
    out
}

fn shape_of(unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> (Shape, u64) {
    let resource = crate::resource::placed_desc_key(resource);
    let desc = normalize_placed_desc(unordered, desc);
    let mut rest = [0u32; 14];
    rest[..10].copy_from_slice(&desc[..10]);
    rest[10..].copy_from_slice(&desc[12..]);
    (
        (unordered, resource, rest),
        u64::from(desc[10]) | u64::from(desc[11]) << 32,
    )
}

fn placed_words(shape: u32, address: u64) -> [u32; 2] {
    kind_words(PLACED, u64::from(shape) << PLACED_ADDRESS_BITS | address)
}

fn placed_of(i: u32, generation: u32) -> Option<View> {
    let payload = payload(i, generation);
    let bits = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
    let address = if generation >> KIND_SHIFT == MIP { crate::mips::from_record(bits) } else { bits };
    let &(unordered, resource, rest) = shape_at((payload >> PLACED_ADDRESS_BITS) as usize)?;
    let mut desc = [0u32; 16];
    desc[..10].copy_from_slice(&rest[..10]);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    desc[12..].copy_from_slice(&rest[10..]);
    Some(View::Placed(unordered, resource, desc))
}

fn mip_words(shape: u32, handle: u64) -> [u32; 2] {
    const _: () = assert!(crate::mips::RECORD_BITS == PLACED_ADDRESS_BITS);
    kind_words(MIP, u64::from(shape) << PLACED_ADDRESS_BITS | crate::mips::to_record(handle))
}

fn ownerless_cap() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("LEILA_OWNERLESS_VIEWS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1 << 20)
    })
}

static FILL: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
static FILL_TOLD: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];

fn tell_once(which: usize, text: impl FnOnce() -> String) {
    use std::sync::atomic::Ordering::Relaxed;
    if !FILL_TOLD[which].load(Relaxed) && !FILL_TOLD[which].swap(true, Relaxed) {
        tracing::warn!("{}", text());
    }
}

fn due(next: &std::sync::atomic::AtomicU64, now: u64, every: u64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let at = next.load(Relaxed);
    now >= at && next.compare_exchange(at, now + every, Relaxed, Relaxed).is_ok()
}

fn fill_text(shapes: u64, ownerless: u64, cap: usize, full: u64) -> String {
    let cap = if cap == 0 { "no cap".to_owned() } else { format!("cap {cap}") };
    format!(
        "views' table: placed views' shapes {shapes} of {SHAPES} ({:.1}%); entries without a resource {ownerless} \
         ({cap}); placed views that found the shapes full since the last line: {full}",
        shapes as f64 * 100.0 / SHAPES as f64,
    )
}

pub(crate) fn fill_line() {
    use std::sync::atomic::Ordering::Relaxed;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !due(&NEXT, crate::host::now_ms(), 300_000) {
        return;
    }
    let text = fill_text(FILL[0].load(Relaxed), FILL[1].load(Relaxed), ownerless_cap(), FILL[2].swap(0, Relaxed));
    tracing::info!("{text}");
}

impl Views {
    fn shape(&mut self, shape: Shape, h: u64) -> Option<u32> {
        let place = match shape_indexed(&shape, h) {
            Ok(n) => return Some(n),
            Err(place) => place,
        };
        if self.shapes >= SHAPES {
            FILL[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tell_once(0, || format!("views' table: placed views' shapes are full ({SHAPES}); new ones become entries"));
            return None;
        }
        let at = self.shapes;
        let page = SHAPE_PAGES[at / SHAPE_PAGE].get_or_init(|| (0..SHAPE_PAGE).map(|_| std::sync::OnceLock::new()).collect());
        let _ = page[at % SHAPE_PAGE].set(shape);
        self.shapes += 1;
        FILL[0].store(self.shapes as u64, std::sync::atomic::Ordering::Relaxed);
        SHAPE_INDEX[place].store(shape_index_entry(at as u32, h, shape_cache2()), std::sync::atomic::Ordering::Release);
        Some(at as u32)
    }

    fn entry(&mut self, view: View) -> [u32; 2] {
        self.entry_kept(view, ownerless_cap())
    }

    fn entry_kept(&mut self, view: View, cap: usize) -> [u32; 2] {
        let ownerless = view.resources() == [0, 0] && matches!(view, View::Constant(..) | View::Placed(..));
        let fresh = !self.index.contains_key(&view);
        let words = self.entry_made(view);
        if !ownerless {
            return words;
        }
        let i = words[0] as usize;
        if self.asked_again.len() <= i / 64 {
            self.asked_again.resize(i / 64 + 1, 0);
        }
        let bit = 1u64 << (i % 64);
        if !fresh {
            self.asked_again[i / 64] |= bit;
            return words;
        }
        self.asked_again[i / 64] &= !bit;
        while cap != 0 && self.ownerless.len() >= cap {
            tell_once(1, || format!("views' table: entries without a resource reached their cap ({cap})"));
            let (i, generation) = self.ownerless.pop_front().expect("as long as cap");
            let (word, bit) = (i as usize / 64, 1u64 << (i % 64));
            let current = self.list.get(i as usize).is_some_and(|&(_, g)| g == generation);
            if current && self.asked_again[word] & bit != 0 {
                self.asked_again[word] &= !bit;
                self.ownerless.push_back((i, generation));
            } else {
                self.free_ownerless(i, generation);
            }
        }
        self.ownerless.push_back((words[0], words[1]));
        FILL[1].store(self.ownerless.len() as u64, std::sync::atomic::Ordering::Relaxed);
        words
    }

    fn free_ownerless(&mut self, i: u32, generation: u32) {
        let Some((view, current)) = self.list.get(i as usize).cloned() else {
            return;
        };
        if current != generation || self.index.get(&view) != Some(&i) {
            return;
        }
        self.index.remove(&view);
        self.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        self.free.push(i);
    }

    fn entry_made(&mut self, view: View) -> [u32; 2] {
        let i = match self.index.get(&view) {
            Some(&i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.list[i as usize].0 = view.clone();
                        i
                    }
                    None => {
                        self.list.push((view.clone(), 1));
                        self.list.len() as u32 - 1
                    }
                };
                for r in view.resources().into_iter().filter(|&r| r != 0) {
                    self.by_resource.entry(r).or_default().push(i);
                }
                self.index.insert(view, i);
                i
            }
        };
        [i, self.list[i as usize].1]
    }
}

fn words_for(view: View) -> [u32; 2] {
    match &view {
        View::Constant(address, size) => {
            if let Some(words) = constant_words(*address, *size) {
                #[cfg(feature = "diagnostics")]
                NAMED_WHOLE[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return words;
            }
        }
        View::Placed(unordered, resource, desc) => {
            let (shape, address) = shape_of(*unordered, resource, desc);
            if crate::mips::is_handle(address)
                && let Some(shape) = shape_number(shape)
            {
                return mip_words(shape, address);
            }
            if address >> PLACED_ADDRESS_BITS == 0
                && let Some(shape) = shape_number(shape)
            {
                #[cfg(feature = "diagnostics")]
                NAMED_WHOLE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return placed_words(shape, address);
            }
        }
        _ => {}
    }
    VIEWS.lock().unwrap_or_else(|e| e.into_inner()).entry(view)
}

pub(crate) fn views_counts() -> [u64; 8] {
    let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    [
        views.shapes as u64,
        SHAPES as u64,
        views.list.len() as u64,
        views.list.capacity() as u64,
        views.free.len() as u64,
        views.ownerless.len() as u64,
        ownerless_cap() as u64,
        size_of::<(View, u32)>() as u64,
    ]
}

#[cfg(test)]
#[test]
fn the_views_counts_are_lengths_within_their_room() {
    let [shapes, most, entries, room, free, ownerless, _cap, bytes] = views_counts();
    assert!(shapes <= most && entries <= room && free <= entries && ownerless <= entries);
    assert_eq!(most, 1 << 22);
    assert!(bytes > 0);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn views_kept() -> [u64; 8] {
    use std::sync::atomic::Ordering::Relaxed;
    let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let each = size_of::<(View, u32)>() as u64;
    let shape = size_of::<Shape>() as u64;
    let (mut constants, mut placed) = (0, 0);
    for (view, _) in &views.list {
        match view {
            View::Constant(..) => constants += 1,
            View::Placed(..) => placed += 1,
            _ => {}
        }
    }
    [
        views.list.len() as u64,
        views.free.len() as u64,
        views.list.capacity() as u64 * each
            + views.index.len() as u64 * each * 3 / 2
            + views.asked_again.capacity() as u64 * 8
            + views.shapes.next_multiple_of(SHAPE_PAGE) as u64 * shape
            + (views.shapes as u64 * 4096).min(SHAPES as u64 * 8),
        constants,
        placed,
        views.shapes as u64,
        NAMED_WHOLE[0].load(Relaxed),
        NAMED_WHOLE[1].load(Relaxed),
    ]
}

impl View {
    fn resources(&self) -> [usize; 2] {
        match *self {
            View::Shader(r, _) => [r, 0],
            View::Unordered(r, counter, _) => [r, counter],
            _ => [0, 0],
        }
    }

    fn waiting_texture(&self) -> Option<usize> {
        match *self {
            View::Shader(r, _) | View::Unordered(r, _, _)
                if crate::resource::host_waits(r as This) =>
            {
                Some(r)
            }
            _ => None,
        }
    }
}

static WAITING: std::sync::Mutex<std::collections::BTreeMap<usize, Vec<u64>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

static MADE_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

static STATED_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn stated_late(resource: usize) {
    STATED_LATE.lock().unwrap_or_else(|e| e.into_inner()).push(resource);
}

pub(crate) fn waits(resource: usize) -> bool {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).get(&resource).is_some_and(|slots| !slots.is_empty())
}

#[cfg(feature = "diagnostics")]
pub(crate) static MAKINGS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
#[cfg(feature = "diagnostics")]
pub(crate) const PLACED_AT_WRITE: usize = 0;
#[cfg(feature = "diagnostics")]
pub(crate) const PLACED_AT_WRITE_NULL: usize = 1;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_AT_WRITE: usize = 2;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_LEFT_BY_DRAIN: usize = 3;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_AT_STATEMENT: usize = 4;

#[cfg(feature = "diagnostics")]
pub(crate) fn makings_line() {
    let [placed, null, write, drain, statement] = MAKINGS.each_ref().map(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    tracing::debug!(
        "texture views made at the title's statements since the start: {placed} slots made at the write of a view \
         placed at an object's memory ({null} of them null: the host made no view); host copies of textures the \
         title fills made because the title had stated them written: {write} at a view's write ({drain} more found \
         by a slot made inside a drain and left to the next submission), {statement} at the statement for slots \
         that waited"
    );
}

pub(crate) fn texture_made(resource: usize) {
    MADE_LATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(resource);
}

fn wait_for(resource: usize, handle: u64) {
    const MOST: usize = 64;
    let many = {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let slots = waiting.entry(resource).or_default();
        if !slots.contains(&handle) {
            slots.push(handle);
        }
        slots.len() > MOST
    };
    if many {
        let _ = crate::resource::host_copy(resource as This);
    } else if !crate::resource::host_waits(resource as This) {
        texture_made(resource);
    }
}

pub(crate) fn make_waiting() {
    let stated = std::mem::take(&mut *STATED_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in stated {
        crate::resource::host_copy_stated(resource as This);
    }
    let made = std::mem::take(&mut *MADE_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in made {
        let handles = WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&resource);
        for handle in handles.into_iter().flatten() {
            let Some((heap, index)) = shader_slot(handle) else {
                continue;
            };
            let same = match view(handle) {
                Some(View::Shader(r, _) | View::Unordered(r, _, _)) => r == resource,
                _ => false,
            };
            if same && let Some(Some(host)) = heap.host.get() {
                host.mirror(index, handle, true);
            }
        }
    }
}

fn record(handle: u64, view: View) {
    if write_record(handle, view) {
        mirror(handle, host::By::Write);
    }
}

fn write_record(handle: u64, view: View) -> bool {
    if handle == 0 {
        return false;
    }
    let carried = (!matches!(view, View::Sampler(_) | View::ConsoleSampler(_))).then_some([0; 5]);
    let [i, generation] = words_for(view);
    write_words(handle, i, generation, carried);
    true
}

fn write_words(handle: u64, i: u32, generation: u32, carried: Option<[u32; 5]>) {
    crate::tablefill::will_write(handle, 1);
    let _writing = writing(handle);
    match carried {
        Some([a, b, c, d, e]) => {
            unsafe { (handle as *mut [u32; 8]).write_unaligned([VIEW_TAG, i, generation, a, b, c, d, e]) };
        }
        None => unsafe { (handle as *mut [u32; 3]).write_unaligned([VIEW_TAG, i, generation]) },
    }
}

#[repr(align(128))]
struct Stripe(std::sync::atomic::AtomicU64);
const STRIPES: usize = 64;
static STRIPE: [Stripe; STRIPES] = [const { Stripe(std::sync::atomic::AtomicU64::new(0)) }; STRIPES];
const STRIPE_DONE: u64 = 1 << 16;

fn stripe(handle: u64) -> &'static std::sync::atomic::AtomicU64 {
    &STRIPE[(handle >> 5) as usize % STRIPES].0
}

fn stripe_ids(first_handle: u64, last_handle: u64, out: &mut [u8; STRIPES]) -> usize {
    let lo = (first_handle >> 5) as usize;
    let hi = (last_handle >> 5) as usize;
    let span = hi - lo;
    if span >= STRIPES - 1 {
        for (i, id) in out.iter_mut().enumerate() {
            *id = i as u8;
        }
        STRIPES
    } else {
        for k in 0..=span {
            out[k] = ((lo + k) % STRIPES) as u8;
        }
        span + 1
    }
}

struct WritingRun {
    ids: [u8; STRIPES],
    n: usize,
}

impl Drop for WritingRun {
    fn drop(&mut self) {
        for &id in &self.ids[..self.n] {
            STRIPE[id as usize].0.fetch_add(STRIPE_DONE - 1, std::sync::atomic::Ordering::Release);
        }
    }
}

fn writing_run(first_handle: u64, last_handle: u64) -> WritingRun {
    use std::sync::atomic::{Ordering, fence};
    let mut run = WritingRun { ids: [0; STRIPES], n: 0 };
    run.n = stripe_ids(first_handle, last_handle, &mut run.ids);
    for &id in &run.ids[..run.n] {
        STRIPE[id as usize].0.fetch_add(1, Ordering::Relaxed);
    }
    fence(Ordering::Release);
    run
}

pub(crate) struct Writing(&'static std::sync::atomic::AtomicU64);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.fetch_add(STRIPE_DONE - 1, std::sync::atomic::Ordering::Release);
    }
}

pub(crate) fn writing(handle: u64) -> Writing {
    use std::sync::atomic::{Ordering, fence};
    let stripe = stripe(handle);
    stripe.fetch_add(1, Ordering::Relaxed);
    fence(Ordering::Release);
    Writing(stripe)
}

const READ_SPINS: u32 = 2048;

pub(crate) fn read_record<const N: usize>(handle: u64) -> [u32; N] {
    #[cfg(test)]
    use read_tests::{read_words, sleep, spin_loop};
    #[cfg(not(test))]
    use std::{hint::spin_loop, thread::sleep};
    use std::sync::atomic::{Ordering, fence};
    let stripe = stripe(handle);
    let mut spins_left = READ_SPINS;
    #[cfg(feature = "diagnostics")]
    let mut again = false;
    loop {
        let before = stripe.load(Ordering::Acquire);
        if before.is_multiple_of(STRIPE_DONE) {
            let words = read_words::<N>(handle);
            fence(Ordering::Acquire);
            if stripe.load(Ordering::Relaxed) == before {
                #[cfg(feature = "diagnostics")]
                if again {
                    RECORDS[READS_RETRIED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                return words;
            }
        }
        #[cfg(feature = "diagnostics")]
        {
            again = true;
        }
        if spins_left > 0 {
            spins_left -= 1;
            spin_loop();
        } else {
            sleep(std::time::Duration::from_millis(1));
        }
    }
}

fn read_words<const N: usize>(handle: u64) -> [u32; N] {
    #[cfg(target_arch = "x86_64")]
    if handle.is_multiple_of(16) {
        if shape_cache2() && N == 8 {
            let p = handle as *const core::arch::x86_64::__m128i;
            let pair = unsafe { [p.read_volatile(), p.add(1).read_volatile()] };
            let mut out = [0u32; N];
            unsafe {
                std::ptr::copy_nonoverlapping((&raw const pair).cast::<u32>(), out.as_mut_ptr(), 8);
            }
            return out;
        }
        let mut words = [0; N];
        for (k, part) in words.chunks_mut(4).enumerate() {
            let four: [u32; 4] = unsafe {
                std::mem::transmute(((handle + 16 * k as u64) as *const core::arch::x86_64::__m128i).read_volatile())
            };
            part.copy_from_slice(&four[..part.len()]);
        }
        return words;
    }
    unsafe { (handle as *const [u32; N]).read_unaligned() }
}

#[cfg(feature = "diagnostics")]
pub(crate) static RECORDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
#[cfg(feature = "diagnostics")]
pub(crate) const READS_RETRIED: usize = 0;
#[cfg(feature = "diagnostics")]
pub(crate) const EVENT_WRITES: usize = 1;
#[cfg(feature = "diagnostics")]
pub(crate) const EVENT_WRITES_WAITED: usize = 2;
#[cfg(feature = "diagnostics")]
pub(crate) const LINGER_REFUSED: usize = 3;
#[cfg(feature = "diagnostics")]
pub(crate) const REMADE: usize = 4;
#[cfg(feature = "diagnostics")]
pub(crate) const REMADE_KEPT: usize = 5;

#[cfg(feature = "diagnostics")]
pub(crate) fn records_line(frames: f64) {
    let [retried, events, waited, refused, remade, kept] =
        RECORDS.each_ref().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "  view records per frame: {retried:.2} reads read again for a write under way; {events:.1} written by \
         texture events, {waited:.2} of them after a making of their slot; {refused:.2} ends of a linger refused at \
         the null (the slot held, shown or made again since); {remade:.1} slots made again whatever their record, \
         {kept:.2} of them kept on what they showed"
    );
}

static ENDED: std::sync::Mutex<std::collections::VecDeque<(u64, u32)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
static ENDED_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const ENDED_LOG: usize = 1 << 18;

pub(crate) fn ended_count() -> u64 {
    ENDED_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn ended_in(after: u64, upto: u64) -> Option<Vec<u32>> {
    if upto <= after {
        return Some(Vec::new());
    }
    ended_from(&ENDED.lock().unwrap_or_else(|e| e.into_inner()), after, upto)
}

fn ended_from(log: &std::collections::VecDeque<(u64, u32)>, after: u64, upto: u64) -> Option<Vec<u32>> {
    if upto <= after {
        return Some(Vec::new());
    }
    let first = log.front()?.0;
    if first > after + 1 {
        return None;
    }
    let start = usize::try_from(after + 1 - first).unwrap_or(log.len()).min(log.len());
    let end = usize::try_from(upto.saturating_sub(first).saturating_add(1))
        .unwrap_or(log.len())
        .min(log.len());
    debug_assert!(start == end || (log[start].0 == after + 1 && log[end - 1].0 <= upto));
    Some(log.range(start..end).rev().map(|e| e.1).collect())
}

fn log_ended(log: &mut std::collections::VecDeque<(u64, u32)>, ended: (u64, u32)) {
    if log.len() == ENDED_LOG {
        log.pop_front();
    }
    log.push_back(ended);
}

pub(crate) fn entry_at(handle: u64) -> Option<u32> {
    if handle == 0 {
        return None;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    (tag == VIEW_TAG && generation >> KIND_SHIFT == 0).then_some(i)
}

pub(crate) fn forget(resource: usize) {
    WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&resource);
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entries) = views.by_resource.remove(&resource) else {
        return;
    };
    let mut ended = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    let mut staged = Vec::new();
    for i in entries {
        let (view, generation) = views.list[i as usize].clone();
        if views.index.get(&view) != Some(&i) || !view.resources().contains(&resource) {
            continue;
        }
        views.index.remove(&view);
        views.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        views.free.push(i);
        log_ended(&mut ended, (ENDED_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1, i));
        if stage::forgot(i, generation) {
            staged.push((i, generation));
        }
    }
    drop(ended);
    drop(views);
    stage::retire_released(&staged);
}

pub(super) fn view_alive(i: u32, generation: u32) -> bool {
    match generation >> KIND_SHIFT {
        0 => VIEWS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list
            .get(i as usize)
            .is_some_and(|&(_, current)| current == generation),
        CONSTANT => true,
        PLACED | MIP => shape_at((payload(i, generation) >> PLACED_ADDRESS_BITS) as usize).is_some(),
        _ => false,
    }
}

fn view_at(i: u32, generation: u32) -> Option<View> {
    match generation >> KIND_SHIFT {
        0 => {
            let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
            let (view, current) = views.list.get(i as usize)?;
            (*current == generation).then(|| view.clone())
        }
        CONSTANT => Some(constant_of(i, generation)),
        PLACED | MIP => placed_of(i, generation),
        _ => None,
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) enum Named {
    Outside,
    None(u32),
    Ended,
    View(View),
}

#[cfg(feature = "diagnostics")]
pub(crate) fn named(handle: u64) -> Named {
    if !shader_slot(handle).is_some_and(|(heap, _)| !heap.samplers()) {
        return Named::Outside;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    if tag != VIEW_TAG {
        return Named::None(tag);
    }
    view_at(i, generation).map_or(Named::Ended, Named::View)
}

pub(crate) fn view(handle: u64) -> Option<View> {
    if handle == 0 {
        return None;
    }
    let [tag, i, generation] = read_record::<3>(handle);
    if tag != VIEW_TAG {
        return None;
    }
    view_at(i, generation)
}

pub(crate) fn placed_address(i: u32, generation: u32) -> Option<u64> {
    (generation >> KIND_SHIFT == PLACED).then(|| payload(i, generation) & ((1 << PLACED_ADDRESS_BITS) - 1))
}

#[derive(Clone, Copy)]
pub(crate) struct Record {
    pub(crate) i: u32,
    pub(crate) generation: u32,
    pub(crate) carried: [u32; 5],
}

pub(crate) fn staged_record(handle: u64) -> Option<Record> {
    let [tag, i, generation, a, b, c, d, e] = read_record::<8>(handle);
    (tag == VIEW_TAG && generation >> KIND_SHIFT != CONSTANT).then_some(Record { i, generation, carried: [a, b, c, d, e] })
}

#[inline]
pub(crate) fn ordinary_view(handle: u64) -> Option<u32> {
    let word = |k: u64| {
        unsafe { ((handle + 4 * k) as *const u32).read_volatile() }
    };
    (word(0) == VIEW_TAG && word(2) >> KIND_SHIFT == 0).then(|| word(1))
}

fn words<const N: usize>(desc: *const [u32; N]) -> Option<[u32; N]> {
    (!desc.is_null()).then(|| unsafe { desc.read_unaligned() })
}

pub(crate) extern "system" fn create_cbv(_: This, desc: *const [u32; 4], handle: u64) {
    let _zone = leila_tracy::zone_fine!("views: the title creates a view");
    if let Some([lo, hi, size, _]) = words(desc) {
        let address = u64::from(lo) | u64::from(hi) << 32;
        let view = View::Constant(address, size);
        if handle != 0
            && crate::perf_flags::opt_desc_cbv()
            && let Some([i, generation]) = constant_words(address, size)
            && let Some((heap, index)) = shader_slot(handle)
            && !heap.samplers()
            && let Some(Some(host)) = heap.host.get()
        {
            crate::tablefill::will_write(handle, 1);
            if host.cbv_write_fast(index, handle, &view, || {
                let _writing = writing(handle);
                unsafe { (handle as *mut [u32; 8]).write_unaligned([VIEW_TAG, i, generation, 0, 0, 0, 0, 0]) };
            }) {
                return;
            }
        }
        record(handle, view);
    }
}

pub(crate) extern "system" fn create_srv(
    _: This,
    resource: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let _zone = leila_tracy::zone_fine!("views: the title creates a view");
    record(handle, View::Shader(resource as usize, words(desc)));
}

pub(crate) extern "system" fn create_uav(
    _: This,
    resource: This,
    counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let _zone = leila_tracy::zone_fine!("views: the title creates a view");
    let view = View::Unordered(resource as usize, counter as usize, words(desc));
    record(handle, view);
}

pub(crate) extern "system" fn create_placed_srv(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    let _zone = leila_tracy::zone_fine!("views: the title creates a view");
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        let resource = crate::resource::placed_desc_key(&resource);
        let desc = normalize_placed_desc(false, &desc);
        if crate::mips::is_handle(u64::from(desc[10]) | u64::from(desc[11]) << 32) {
            crate::mips::view_of(&resource, &desc, handle, true);
            return;
        }
        let view = View::Placed(false, resource, desc);
        if crate::texevents::takes(&view) {
            crate::texevents::placed(&view);
            if handle != 0 {
                event_record(handle, view);
            }
            return;
        }
        crate::texevents::left(&view);
        placed_record(handle, view);
    }
}

pub(crate) fn write_mip_view(handle: u64, view: View) {
    event_record(handle, view);
}

fn event_record(handle: u64, view: View) {
    let host = view.clone();
    let [i, generation] = words_for(view);
    let carried = stage::carry(&host, i, generation);
    #[cfg(feature = "diagnostics")]
    RECORDS[EVENT_WRITES].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    crate::tablefill::will_write(handle, 1);
    apart_from_makings(handle, || {
        crate::texevents::slot_writing(handle, u64::from(generation) << 32 | u64::from(i));
        write_words(handle, i, generation, Some(carried));
    });
    crate::texevents::slot_written(handle);
}

fn apart_from_makings<R>(handle: u64, f: impl FnOnce() -> R) -> R {
    let Some((heap, index)) = shader_slot(handle) else {
        return f();
    };
    if let Some(host) = heap.host.get() {
        return match host {
            Some(host) => host.apart(index, f),
            None => f(),
        };
    }
    let pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        Some(Some(host)) => {
            drop(pending);
            host.apart(index, f)
        }
        _ => f(),
    }
}

pub(crate) extern "system" fn create_placed_uav(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    let _zone = leila_tracy::zone_fine!("views: the title creates a view");
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        let resource = crate::resource::placed_desc_key(&resource);
        let desc = normalize_placed_desc(true, &desc);
        placed_record(handle, View::Placed(true, resource, desc));
    }
}

fn placed_record(handle: u64, view: View) {
    if handle == 0 {
        return;
    }
    let host = view.clone();
    let [i, generation] = words_for(view);
    let carried = stage::carry(&host, i, generation);
    write_words(handle, i, generation, Some(carried));
    if let Some((heap, index)) = shader_slot(handle)
        && let Some(Some(host)) = heap.host.get()
    {
        host.remake(index, handle, host::By::Write);
        return;
    }
    mirror(handle, host::By::Write);
}

pub(crate) extern "system" fn create_sampler(_: This, desc: *const [u32; 13], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::Sampler(desc));
    }
}

pub(crate) extern "system" fn create_sampler_x(_: This, desc: *const [u32; 27], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::ConsoleSampler(desc));
    }
}

#[inline(always)]
fn copy_fixed_slots<const N: usize>(count: u32, dst: u64, src: u64, back: bool) {
    for k in 0..u64::from(count) {
        let at = (if back { u64::from(count) - 1 - k } else { k }) * N as u64;
        let _writing = writing(dst + at);
        unsafe { std::ptr::copy((src + at) as *const u8, (dst + at) as *mut u8, N) };
    }
}

pub(crate) extern "system" fn copy_simple(_: This, count: u32, dst: u64, src: u64, kind: u32) {
    let _zone = leila_tracy::zone_fine!("views: the title copies views");
    if dst == 0 || src == 0 || count == 0 {
        return;
    }
    copy_simple_impl(count, dst, src, kind, desc_copy_opt());
}

fn copy_simple_impl(count: u32, dst: u64, src: u64, kind: u32, fast: bool) {
    let Some(step_u32) = increment(kind) else {
        return;
    };
    let step = u64::from(step_u32);
    let Some(len) = u64::from(count).checked_mul(step) else {
        return;
    };
    if !fast {
        let back = dst > src && dst < src.saturating_add(len);
        if kind == VIEWS_KIND {
            crate::tablefill::will_write(dst, len);
        }
        match step_u32 {
            32 => copy_fixed_slots::<32>(count, dst, src, back),
            16 => copy_fixed_slots::<16>(count, dst, src, back),
            _ => {
                for k in 0..u64::from(count) {
                    let at = (if back { u64::from(count) - 1 - k } else { k }) * step;
                    let _writing = writing(dst + at);
                    unsafe { std::ptr::copy((src + at) as *const u8, (dst + at) as *mut u8, step as usize) };
                }
            }
        }
        mirror_slots(dst, count, step);
        if kind == VIEWS_KIND {
            crate::tablefill::written(dst, len);
        }
        return;
    }
    if !matches!(kind, VIEWS_KIND | SAMPLERS) {
        unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len as usize) };
        return;
    }
    if kind == VIEWS_KIND {
        crate::tablefill::will_write(dst, len);
    }
    const BATCH: u64 = 512;
    let total = u64::from(count);
    let batches = total.div_ceil(BATCH);
    let back = dst > src && dst < src.saturating_add(len);
    for b in 0..batches {
        let batch = if back { batches - 1 - b } else { b };
        let first = batch * BATCH;
        let last = (first + BATCH).min(total);
        let offset = first * step;
        let bytes = (last - first) * step;
        let _writing = writing_run(dst + offset, dst + offset + bytes - step);
        unsafe { std::ptr::copy((src + offset) as *const u8, (dst + offset) as *mut u8, bytes as usize) };
    }
    mirror_slots(dst, count, step);
    if kind == VIEWS_KIND {
        crate::tablefill::written(dst, len);
    }
}

fn mirror_slots(dst: u64, count: u32, step: u64) {
    mirror_range(dst, count, step, host::By::Write);
}

#[allow(clippy::too_many_arguments)]
pub(crate) extern "system" fn copy(
    _: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let _zone = leila_tracy::zone_fine!("views: the title copies views");
    let Some(step) = increment(kind) else {
        return;
    };
    let ranges = |n: u32, starts: *const u64, sizes: *const u32| -> Vec<(u64, u32)> {
        (0..n as usize)
            .map(|i| {
                unsafe {
                    (
                        *starts.add(i),
                        if sizes.is_null() { 1 } else { *sizes.add(i) },
                    )
                }
            })
            .collect()
    };
    if dst_starts.is_null() || src_starts.is_null() {
        return;
    }
    let src = ranges(src_ranges, src_starts, src_sizes);
    let mut dst = ranges(dst_ranges, dst_starts, dst_sizes).into_iter();
    let (mut to, mut room) = dst.next().unwrap_or((0, 0));
    for (mut from, mut left) in src {
        while left > 0 {
            while room == 0 {
                let Some(next) = dst.next() else { return };
                (to, room) = next;
            }
            let n = left.min(room);
            copy_simple(std::ptr::null(), n, to, from, kind);
            let bytes = u64::from(n) * u64::from(step);
            (to, from, room, left) = (to + bytes, from + bytes, room - n, left - n);
        }
    }
}

pub(crate) fn rtv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, RTV_TAG)
}

pub(crate) fn dsv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, DSV_TAG)
}

fn tagged_record(handle: u64, tag: u32) -> Option<RtvRecord> {
    if handle == 0 {
        return None;
    }
    let record = unsafe { (handle as *const RtvRecord).read_unaligned() };
    (record.tag == tag).then_some(record)
}

pub(crate) extern "system" fn create_heap(
    _: This,
    desc_ptr: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(&desc) = (unsafe { desc_ptr.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(size) = increment(desc.kind).map(|i| u64::from(i) * u64::from(desc.count.max(1)))
    else {
        return E_INVALIDARG;
    };
    let placement = unsafe { desc_ptr.add(1).cast::<Placement>().read_unaligned() };
    let placed = placement.address != 0 && placement.size == size;
    tracing::debug!(?desc, placed, "descriptor heap: created");
    let (start, memory) = if placed {
        (placement.address, None)
    } else {
        match Memory::zeroed(size, 64) {
            Ok(memory) => (memory.address(), Some(memory)),
            Err(hr) => return hr,
        }
    };
    let visible = desc.flags & SHADER_VISIBLE != 0 && matches!(desc.kind, VIEWS_KIND | SAMPLERS);
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        start,
        memory,
        host: std::sync::OnceLock::new(),
        pending: Default::default(),
    });
    if visible {
        let at = std::ptr::from_ref::<Heap>(&heap) as usize;
        shader_heaps_change(|heaps| heaps.push((start, start + size, at)));
    }
    object::hand_out(DESCRIPTOR_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &HEAP_IIDS).then_some(this);
    object::answer(DESCRIPTOR_HEAP, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}
extern "system" fn desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        unsafe { out.write(heap(this).desc) };
    }
}
extern "system" fn start(this: This) -> u64 {
    heap(this).start
}

static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<DESCRIPTOR_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = desc as *const ();
    f[9] = start as *const ();
    f[10] = start as *const ();
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::{
        ENDED_LOG, SHAPE_INDEX_MASK, SHAPE_TAG_MASK, SHAPE_TAG_SHIFT, SHAPES, View, Views, due, ended_from,
        fill_text, log_ended, normalize_placed_desc, shape_index_entry, shape_of, shape_tag,
    };

    #[test]
    fn shape_index_entries_carry_a_tag_without_losing_the_number() {
        assert_eq!(SHAPE_TAG_SHIFT, 23);
        assert_eq!(SHAPE_INDEX_MASK | SHAPE_TAG_MASK, u32::MAX);
        assert!(SHAPES <= SHAPE_INDEX_MASK as usize);
        for h in [0u64, 1, 0x9E37_79B9_7F4A_7C15, u64::MAX] {
            let n = 0x3F_FFFFu32;
            let plain = shape_index_entry(n, h, false);
            let tagged = shape_index_entry(n, h, true);
            assert_eq!(plain, n + 1);
            assert_eq!(tagged & SHAPE_INDEX_MASK, n + 1);
            assert_eq!(tagged & SHAPE_TAG_MASK, shape_tag(h));
            assert_ne!(tagged, 0);
        }
    }

    #[test]
    fn ended_log_keeps_a_burst_and_says_when_it_lost_some() {
        let mut log = std::collections::VecDeque::new();
        let burst = 3 * (1u64 << 14);
        for count in 1..=burst {
            log_ended(&mut log, (count, count as u32));
        }
        let all = ended_from(&log, 0, burst).expect("the whole burst is kept");
        assert_eq!(all.len() as u64, burst);
        assert_eq!((all[0], all[all.len() - 1]), (burst as u32, 1));
        assert_eq!(ended_from(&log, burst - 2, burst - 1), Some(vec![(burst - 1) as u32]));
        let full = ENDED_LOG as u64 + 10;
        for count in burst + 1..=full {
            log_ended(&mut log, (count, count as u32));
        }
        assert_eq!(log.len(), ENDED_LOG);
        assert_eq!(ended_from(&log, 9, full), None);
        assert_eq!(ended_from(&log, 10, full).map(|v| v.len()), Some(ENDED_LOG));
        assert_eq!(ended_from(&log, 10, 11), Some(vec![11]));
        assert_eq!(ended_from(&log, 12, 15), Some(vec![15, 14, 13]));
        let wrap = ENDED_LOG as u64;
        assert_eq!(
            ended_from(&log, wrap - 2, wrap + 2),
            Some(vec![(wrap + 2) as u32, (wrap + 1) as u32, wrap as u32, (wrap - 1) as u32])
        );
        assert_eq!(ended_from(&log, full, full + 5), Some(Vec::new()));
        assert_eq!(ended_from(&log, 15, 12), Some(Vec::new()));
        assert_eq!(ended_from(&std::collections::VecDeque::new(), 0, 1), None);
    }

    #[test]
    fn fill_line_is_due_once_per_interval() {
        let next = std::sync::atomic::AtomicU64::new(0);
        assert!(due(&next, 10, 300_000));
        assert!(!due(&next, 10, 300_000));
        assert!(!due(&next, 300_009, 300_000));
        assert!(due(&next, 300_010, 300_000));
        assert!(!due(&next, 300_011, 300_000));
    }

    #[test]
    fn fill_text_names_counts_and_cap() {
        let full = fill_text(SHAPES as u64, 1 << 20, 1 << 20, 42);
        assert!(full.contains(&format!("shapes {SHAPES} of {SHAPES} (100.0%)")), "{full}");
        assert!(full.contains("entries without a resource 1048576 (cap 1048576)"), "{full}");
        assert!(full.ends_with("since the last line: 42"), "{full}");
        let empty = fill_text(0, 0, 0, 0);
        assert!(empty.contains("(0.0%)") && empty.contains("(no cap)"), "{empty}");
    }

    fn views() -> Views {
        Views {
            list: Vec::new(),
            index: std::collections::BTreeMap::new(),
            by_resource: std::collections::BTreeMap::new(),
            free: Vec::new(),
            ownerless: std::collections::VecDeque::new(),
            asked_again: Vec::new(),
            shapes: 0,
        }
    }

    fn ownerless(n: u64) -> View {
        View::Constant(0x1_0000 + n * 256, 256)
    }

    fn kept(views: &Views, n: u64) -> bool {
        views.index.contains_key(&ownerless(n))
    }

    #[test]
    fn past_the_cap_the_oldest_view_not_asked_for_again_goes() {
        let mut v = views();
        for n in 0..4 {
            v.entry_kept(ownerless(n), 4);
        }
        v.entry_kept(ownerless(0), 4);
        v.entry_kept(ownerless(4), 4);
        assert!(kept(&v, 0), "a view asked for again keeps its entry");
        assert!(!kept(&v, 1));
        assert!((2..5).all(|n| kept(&v, n)));
        assert_eq!(v.ownerless.len(), 4);
    }

    #[test]
    fn a_second_chance_is_used_up_when_not_asked_for_again() {
        let mut v = views();
        for n in 0..4 {
            v.entry_kept(ownerless(n), 4);
        }
        v.entry_kept(ownerless(0), 4);
        for n in 4..8 {
            v.entry_kept(ownerless(n), 4);
        }
        assert!(!kept(&v, 0));
        assert!((4..8).all(|n| kept(&v, n)));
        assert_eq!(v.ownerless.len(), 4);
    }

    #[test]
    fn every_view_asked_for_again_still_keeps_the_cap() {
        let mut v = views();
        for n in 0..4 {
            v.entry_kept(ownerless(n), 4);
        }
        for n in 0..4 {
            v.entry_kept(ownerless(n), 4);
        }
        v.entry_kept(ownerless(4), 4);
        assert_eq!(v.ownerless.len(), 4);
        assert_eq!((0..5).filter(|&n| kept(&v, n)).count(), 4);
        assert!(!kept(&v, 0) && kept(&v, 4));
    }

    #[test]
    fn a_freed_entry_made_again_for_another_view_starts_without_a_chance() {
        let mut v = views();
        for n in 0..2 {
            v.entry_kept(ownerless(n), 2);
        }
        v.entry_kept(ownerless(1), 2);
        v.entry_kept(ownerless(2), 2);
        assert!(!kept(&v, 0));
        let [i, _] = v.entry_kept(ownerless(3), 2);
        assert!(kept(&v, 1) && !kept(&v, 2) && kept(&v, 3));
        assert_eq!(v.list[i as usize].0, ownerless(3));
    }

    #[test]
    fn normalize_placed_desc_preserves_tex1d_array_srv_min_lod_clamp() {
        let mut a = [0xDEAD_BEEF; 16];
        a[0] = 28;
        a[1] = 3;
        a[2] = 0x1688;
        a[3] = 0xCAFE_BABE;
        a[4] = 0;
        a[5] = 4;
        a[6] = 1;
        a[7] = 2;
        a[8] = 2.0f32.to_bits();
        a[9] = 0xBAAD_F00D;
        a[10] = 0x1111_2222;
        a[11] = 0x0000_0001;

        let norm_a = normalize_placed_desc(false, &a);
        assert_eq!(norm_a[3], 0, "SRV alignment padding word 3 must be zeroed");
        assert_eq!(
            norm_a[8],
            2.0f32.to_bits(),
            "Texture1DArray SRV ResourceMinLODClamp (word 8) must be preserved"
        );
        assert_eq!(norm_a[9], 0, "SRV union tail word 9 must be zeroed");
        assert_eq!(norm_a[10], a[10]);
        assert_eq!(norm_a[11], a[11]);
        assert_eq!(&norm_a[12..], &[0, 0, 0, 0], "console trailing words 12..16 must be zeroed");

        let mut b = a;
        b[8] = 3.0f32.to_bits();
        let resource = [0u32; 14];
        assert_ne!(
            shape_of(false, &resource, &a).0,
            shape_of(false, &resource, &b).0,
            "Texture1DArray SRVs with different ResourceMinLODClamp must produce distinct Shape keys"
        );

        let mut a_dirty = a;
        a_dirty[3] = 0x1234_5678;
        a_dirty[9] = 0x8765_4321;
        a_dirty[12] = 0xAAAA_BBBB;
        assert_eq!(
            shape_of(false, &resource, &a).0,
            shape_of(false, &resource, &a_dirty).0,
            "identical Texture1DArray SRVs with different padding/tail garbage must produce the same Shape key"
        );

        let mut uav = [0xDEAD_BEEF; 16];
        uav[0] = 28;
        uav[1] = 3;
        uav[2] = 0;
        uav[3] = 1;
        uav[4] = 2;
        uav[10] = 0x3333_4444;
        uav[11] = 0x0000_0002;
        let norm_uav = normalize_placed_desc(true, &uav);
        assert_eq!(&norm_uav[..5], &uav[..5]);
        assert_eq!(&norm_uav[5..10], &[0; 5]);
        assert_eq!(norm_uav[10], uav[10]);
        assert_eq!(norm_uav[11], uav[11]);
        assert_eq!(&norm_uav[12..], &[0; 4]);
    }

    #[test]
    fn view_alive_matches_table_constant_and_placed_records() {
        use super::{SAMPLERS, VIEWS_KIND, View, copy_simple, forget, view_alive, view_at, words_for};

        let [ci, cg] = words_for(View::Constant(0x1_0000, 256));
        assert!(view_alive(ci, cg));
        assert!(view_at(ci, cg).is_some());

        let mut res = [0u32; 14];
        res[0] = 1;
        res[4] = 64;
        let mut desc = [0u32; 16];
        desc[1] = 1;
        desc[10] = 0x2_0000;
        let [pi, pg] = words_for(View::Placed(false, res, desc));
        assert!(view_alive(pi, pg));
        assert!(view_at(pi, pg).is_some());

        let sentinel_resource = 0xDEAD_BEEF_1000usize;
        let [ti, tg] = words_for(View::Shader(sentinel_resource, None));
        assert!(view_alive(ti, tg));
        assert!(view_at(ti, tg).is_some());
        forget(sentinel_resource);
        assert!(!view_alive(ti, tg));
        assert!(view_at(ti, tg).is_none());

        assert!(!view_alive(ti, 0));

        copy_simple(std::ptr::null(), 0, 0x1000, 0x2000, VIEWS_KIND);
        copy_simple(std::ptr::null(), 1, 0, 0x2000, SAMPLERS);
    }

    #[test]
    fn copy_simple_copies_forward_overlapping_backward_and_samplers() {
        use super::{SAMPLERS, VIEWS_KIND, copy_simple};

        let mut buf = vec![0u8; 32 * 8 + 15];
        let off = (16 - (buf.as_ptr() as usize & 15)) & 15;
        for s in 0..4usize {
            for b in 0..32usize {
                buf[off + s * 32 + b] = ((s * 31 + b) & 0xFF) as u8;
            }
        }
        let base = unsafe { buf.as_mut_ptr().add(off) } as u64;
        copy_simple(std::ptr::null(), 4, base + 4 * 32, base, VIEWS_KIND);
        for s in 0..4usize {
            assert_eq!(
                &buf[off + s * 32..off + (s + 1) * 32],
                &buf[off + (s + 4) * 32..off + (s + 5) * 32]
            );
        }
        let expected_self = buf[off..off + 4 * 32].to_vec();
        let base = unsafe { buf.as_mut_ptr().add(off) } as u64;
        copy_simple(std::ptr::null(), 4, base, base, VIEWS_KIND);
        assert_eq!(&buf[off..off + 4 * 32], &expected_self[..]);

        let expected_back = buf[off..off + 4 * 32].to_vec();
        let base = unsafe { buf.as_mut_ptr().add(off) } as u64;
        copy_simple(std::ptr::null(), 4, base + 32, base, VIEWS_KIND);
        assert_eq!(&buf[off + 32..off + 5 * 32], &expected_back[..]);

        let expected_fwd = buf[off + 32..off + 5 * 32].to_vec();
        let base = unsafe { buf.as_mut_ptr().add(off) } as u64;
        copy_simple(std::ptr::null(), 4, base, base + 32, VIEWS_KIND);
        assert_eq!(&buf[off..off + 4 * 32], &expected_fwd[..]);

        let mut unaligned = vec![0u8; 32 * 4 + 8];
        for i in 0..64usize {
            unaligned[4 + i] = (i as u8).wrapping_mul(3);
        }
        let ubase = unsafe { unaligned.as_mut_ptr().add(4) } as u64;
        copy_simple(std::ptr::null(), 2, ubase + 64, ubase, VIEWS_KIND);
        for i in 0..64usize {
            assert_eq!(unaligned[4 + 64 + i], (i as u8).wrapping_mul(3));
        }

        let mut sbuf = [0u8; 16 * 6];
        for (i, byte) in sbuf[..48].iter_mut().enumerate() {
            *byte = (i as u8) ^ 0x5A;
        }
        let sbase = sbuf.as_mut_ptr() as u64;
        copy_simple(std::ptr::null(), 3, sbase + 48, sbase, SAMPLERS);
        assert_eq!(&sbuf[..48], &sbuf[48..96]);
        let s_expected = sbuf[..48].to_vec();
        let sbase = sbuf.as_mut_ptr() as u64;
        copy_simple(std::ptr::null(), 3, sbase + 16, sbase, SAMPLERS);
        assert_eq!(&sbuf[16..64], &s_expected[..]);

        let mut uninit_sampler = [std::mem::MaybeUninit::<u8>::uninit(); 16 * 3];
        for (i, slot) in uninit_sampler[..12].iter_mut().enumerate() {
            slot.write((i as u8) ^ 0xA5);
        }
        let usbase = uninit_sampler.as_mut_ptr() as u64;
        copy_simple(std::ptr::null(), 1, usbase + 16, usbase, SAMPLERS);
        for (i, slot) in uninit_sampler[16..28].iter().enumerate() {
            assert_eq!(unsafe { slot.assume_init_read() }, (i as u8) ^ 0xA5);
        }
    }

    #[test]
    fn batch_heap_preserves_first_match_order_on_overlapping_heaps() {
        use super::{RangeHeap, batch_heap};

        let p = 0x10_0000u64;
        let bab = [(p + 32, p + 64, 0xA), (p, p + 96, 0xB)];
        assert_eq!(batch_heap(&bab, p, p + 96), RangeHeap::Fallback);

        let b_first = [(p, p + 96, 0xB), (p + 32, p + 64, 0xA)];
        assert_eq!(batch_heap(&b_first, p, p + 96), RangeHeap::Single(0xB));

        let split = [(p, p + 64, 0xA), (p + 64, p + 128, 0xB)];
        assert_eq!(batch_heap(&split, p + 32, p + 96), RangeHeap::Fallback);

        let disjoint = [(p + 128, p + 256, 0xA)];
        assert_eq!(batch_heap(&disjoint, p, p + 96), RangeHeap::None);
    }

    #[test]
    fn mirror_range_handles_empty_and_overflow_inputs() {
        use super::{host, mirror_range};

        mirror_range(0, 0, 32, host::By::Write);
        mirror_range(0x1000, 4, 0, host::By::Write);
        mirror_range(u64::MAX - 16, 2, 32, host::By::Write);
    }
}

#[cfg(test)]
mod desc_opt_tests {
    use super::*;

    #[test]
    fn stripe_ids_names_each_touched_stripe_once() {
        let mut ids = [0u8; STRIPES];
        assert_eq!(stripe_ids(0, 32 * 5 - 32, &mut ids), 5);
        assert_eq!(&ids[..5], &[0, 1, 2, 3, 4]);
        assert_eq!(stripe_ids(62 * 32, 62 * 32 + 32 * 3, &mut ids), 4);
        assert_eq!(&ids[..4], &[62, 63, 0, 1]);
        let n = stripe_ids(5 * 32, 5 * 32 + 32 * 99, &mut ids);
        assert_eq!(n, STRIPES);
        let mut sorted = ids[..n].to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..STRIPES as u8).collect::<Vec<_>>());
    }

    #[test]
    fn copy_simple_paths_agree_on_forward_and_overlapping_copies() {
        const COUNT: usize = 700;
        for kind in [VIEWS_KIND, SAMPLERS, 2, 3] {
            let step = increment(kind).expect("kind") as usize;
            let slots = COUNT + 4;
            let src: Vec<u8> = (0..slots * step).map(|i| (i * 7 + i / step * 13) as u8).collect();
            for fast in [false, true] {
                let mut dst = vec![0u8; slots * step];
                copy_simple_impl(COUNT as u32, dst.as_mut_ptr() as u64, src.as_ptr() as u64, kind, fast);
                assert_eq!(&dst[..COUNT * step], &src[..COUNT * step], "kind {kind} fast {fast}");
                let mut buf = src.clone();
                let initial = buf.clone();
                let base = buf.as_mut_ptr() as u64;
                copy_simple_impl(COUNT as u32, base + step as u64, base, kind, fast);
                let mut expected = initial.clone();
                for k in 0..COUNT {
                    expected[(k + 1) * step..(k + 2) * step]
                        .copy_from_slice(&initial[k * step..(k + 1) * step]);
                }
                assert_eq!(buf, expected, "back overlap kind {kind} fast {fast}");
                let mut buf = src.clone();
                let initial = buf.clone();
                let base = buf.as_mut_ptr() as u64;
                copy_simple_impl(COUNT as u32, base, base + step as u64, kind, fast);
                let mut expected = initial.clone();
                for k in 0..COUNT {
                    expected[k * step..(k + 1) * step]
                        .copy_from_slice(&initial[(k + 1) * step..(k + 2) * step]);
                }
                assert_eq!(buf, expected, "front overlap kind {kind} fast {fast}");
            }
        }
        let mut dst = vec![0x5Au8; 64];
        let src = vec![0u8; 64];
        copy_simple_impl(4, dst.as_mut_ptr() as u64, src.as_ptr() as u64, 99, true);
        assert!(dst.iter().all(|&b| b == 0x5A));
    }

    #[test]
    fn fast_shape_hash_reads_every_word_and_dedups_like_the_serial_hash() {
        let mut desc = [0x1111_2222u32; 16];
        desc[..10].copy_from_slice(&[28, 3, 0x1688, 0, 0, 0, 1, 2, 2.0f32.to_bits(), 0]);
        let resource = [0u32; 14];
        let a = shape_of(false, &resource, &desc).0;
        let same = shape_of(false, &resource, &desc).0;
        assert_eq!(shape_hash_fast(&a), shape_hash_fast(&same));
        assert_eq!(shape_hash_serial(&a), shape_hash_serial(&same));
        for i in 0..14 {
            let mut b = a.clone();
            b.1[i] ^= 1;
            assert_ne!(shape_hash_fast(&a), shape_hash_fast(&b), "shape.1[{i}]");
            let mut b = a.clone();
            b.2[i] ^= 1;
            assert_ne!(shape_hash_fast(&a), shape_hash_fast(&b), "shape.2[{i}]");
        }
        let mut b = a.clone();
        b.0 = !b.0;
        assert_ne!(shape_hash_fast(&a), shape_hash_fast(&b));
        let n = shape_number(a.clone()).expect("a shape number");
        assert_eq!(shape_number(a).expect("cached shape number"), n);
        assert_ne!(shape_number(b).expect("another shape's number"), n);
    }
}
