#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};
use std::time::Instant;

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

#[cfg(feature = "diagnostics")]
pub fn timing_probe() {
    if !tracing::enabled!(tracing::Level::TRACE) {
        return;
    }
    let _ = std::thread::Builder::new().name("leila timing probe".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let at = Instant::now();
            unsafe { windows_sys::Win32::System::Threading::Sleep(1) };
            let ms = at.elapsed().as_secs_f32() * 1000.0;
            tracing::trace!(ms, "Sleep(1): took");
        }
    });
}

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Backing {
    ptr: *mut u8,
    layout: Layout,
    locked: bool,
}

unsafe impl Send for Backing {}
unsafe impl Sync for Backing {}

impl Drop for Backing {
    fn drop(&mut self) {
        if self.locked {
            unlock_audio_pages(self.ptr, self.layout.size());
        }
        unsafe { std::alloc::dealloc(self.ptr, self.layout) };
    }
}

struct Block {
    size: usize,
    apu: u32,
    backing: Arc<Backing>,
    non_cached: bool,
}

struct Heap {
    blocks: BTreeMap<usize, Block>,
    by_apu: BTreeMap<u32, usize>,
    free: BTreeMap<u32, u32>,
    created: bool,
    sizes: [u32; 2],
}

static HEAP: Mutex<Heap> = Mutex::new(Heap {
    blocks: BTreeMap::new(),
    by_apu: BTreeMap::new(),
    free: BTreeMap::new(),
    created: false,
    sizes: [0; 2],
});

const APU_BASE: u32 = 0x0001_0000;

impl Heap {
    fn take(&mut self, size: u32, align: u32) -> Option<u32> {
        if self.free.is_empty() && !self.created {
            self.free.insert(APU_BASE, u32::MAX);
        }
        self.created = true;
        let (start, end, apu) = self.free.iter().find_map(|(&start, &end)| {
            let apu = start.checked_next_multiple_of(align)?;
            (apu.checked_add(size)? <= end).then_some((start, end, apu))
        })?;
        self.free.remove(&start);
        if start < apu {
            self.free.insert(start, apu);
        }
        if apu + size < end {
            self.free.insert(apu + size, end);
        }
        Some(apu)
    }

    fn give_back(&mut self, mut start: u32, mut end: u32) {
        if let Some((&before, &before_end)) = self.free.range(..start).next_back()
            && before_end == start
        {
            self.free.remove(&before);
            start = before;
        }
        if let Some(after_end) = self.free.remove(&end) {
            end = after_end;
        }
        self.free.insert(start, end);
    }
}

#[derive(Debug)]
enum HeapRefusal {
    NoDeviceRange { size: usize, align: usize },
    HostAllocator { len_bytes: usize },
}

impl HeapRefusal {
    fn report(&self) {
        match *self {
            Self::NoDeviceRange { size, align } => tracing::warn!(
                size,
                align,
                "no free APU device-address range fits the request"
            ),
            Self::HostAllocator { len_bytes } => tracing::warn!(
                len_bytes,
                "host allocator refused APU heap allocation"
            ),
        }
    }
}

fn heap_alloc(size: usize, align: usize, non_cached: bool) -> Result<(*mut u8, u32), HeapRefusal> {
    let mut heap = lock(&HEAP);
    let fit = Layout::from_size_align(size.max(1), align.max(16))
        .ok()
        .and_then(|layout| {
            let apu = heap.take(u32::try_from(layout.size()).ok()?, align as u32)?;
            Some((layout, apu))
        });
    let Some((layout, apu)) = fit else {
        return Err(HeapRefusal::NoDeviceRange { size, align });
    };
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        heap.give_back(apu, apu + layout.size() as u32);
        return Err(HeapRefusal::HostAllocator {
            len_bytes: layout.size(),
        });
    }
    let locked = lock_audio_pages(ptr, layout.size());
    heap.blocks.insert(
        ptr as usize,
        Block {
            size,
            apu,
            backing: Arc::new(Backing { ptr, layout, locked }),
            non_cached,
        },
    );
    heap.by_apu.insert(apu, ptr as usize);
    if size >= 32 << 20 {
        tracing::info!(mb = size >> 20, at = ?ptr, "audio memory for the title from our allocator");
    }
    Ok((ptr, apu))
}

fn heap_free(ptr: *mut u8) {
    let block = {
        let mut heap = lock(&HEAP);
        let Some(block) = heap.blocks.remove(&(ptr as usize)) else {
            return;
        };
        heap.by_apu.remove(&block.apu);
        heap.give_back(block.apu, block.apu + block.backing.layout.size() as u32);
        block
    };
    drop(block);
}

fn env_switch_on(name: &str) -> bool {
    match std::env::var(name) {
        Ok(v) => {
            let v = v.trim();
            !v.is_empty()
                && v != "0"
                && !v.eq_ignore_ascii_case("off")
                && !v.eq_ignore_ascii_case("false")
        }
        Err(_) => false,
    }
}

#[cfg(test)]
fn env_switch_on_value(var: Option<&str>) -> bool {
    match var {
        Some(v) => {
            let v = v.trim();
            !v.is_empty()
                && v != "0"
                && !v.eq_ignore_ascii_case("off")
                && !v.eq_ignore_ascii_case("false")
        }
        None => false,
    }
}

fn audio_realtime() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_switch_on("LEILA_AUDIO_REALTIME");
        if on {
            tracing::info!(
                "LEILA_AUDIO_REALTIME=1: audio worker threads real-time, denormal floats flushed"
            );
        }
        on
    })
}

fn console_float_mode() {
    #[cfg(target_arch = "x86_64")]
    {
        const FTZ_DAZ: u32 = 0x8000 | 0x0040;
        let mut csr = 0u32;
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
            csr |= FTZ_DAZ;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
        }
    }
}

#[cfg(windows)]
fn raise_for_audio() -> &'static str {
    use windows_sys::Win32::System::Threading::{
        AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
        THREAD_PRIORITY_TIME_CRITICAL,
    };
    let name: Vec<u16> = "Pro Audio".encode_utf16().chain([0]).collect();
    let mut index = 0u32;
    let (critical, mmcss) = unsafe {
        (
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) != 0,
            !AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut index).is_null(),
        )
    };
    match (mmcss, critical) {
        (true, _) => "Pro Audio (MMCSS)",
        (false, true) => "time critical (MMCSS refused)",
        (false, false) => "normal (raising refused)",
    }
}

#[cfg(not(windows))]
fn raise_for_audio() -> &'static str {
    "normal (not Windows)"
}

pub(crate) fn audio_worker_start() -> Option<&'static str> {
    audio_realtime().then(|| {
        console_float_mode();
        raise_for_audio()
    })
}

fn audio_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_switch_on("LEILA_AUDIO_LOCK"))
}

static AUDIO_LOCKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const AUDIO_LOCK_CAP: usize = 1 << 30;

fn lock_audio_pages(ptr: *mut u8, size: usize) -> bool {
    if !audio_lock() || size == 0 {
        return false;
    }
    let held = AUDIO_LOCKED.load(std::sync::atomic::Ordering::Relaxed);
    if held.saturating_add(size) > AUDIO_LOCK_CAP {
        tracing::warn!(size, held, "audio heap block not locked: 1 GiB cap");
        return false;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::VirtualLock;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetProcessWorkingSetSize, SetProcessWorkingSetSize,
        };
        let process = unsafe { GetCurrentProcess() };
        let (mut min, mut max) = (0usize, 0usize);
        let got = unsafe { GetProcessWorkingSetSize(process, &mut min, &mut max) } != 0;
        if got {
            let need = size.saturating_mul(2).max(64 << 20);
            let min = min.saturating_add(need);
            let max = max.max(min).saturating_add(need);
            unsafe { SetProcessWorkingSetSize(process, min, max) };
        }
        let ok = unsafe { VirtualLock(ptr.cast(), size) } != 0;
        if ok {
            AUDIO_LOCKED.fetch_add(size, std::sync::atomic::Ordering::Relaxed);
            if size >= 1 << 20 {
                tracing::info!(
                    mb = size >> 20,
                    "audio heap kept in the working set (LEILA_AUDIO_LOCK)"
                );
            }
        } else {
            tracing::warn!(size, "VirtualLock of an audio heap block was refused");
        }
        ok
    }
    #[cfg(not(windows))]
    {
        let _ = ptr;
        false
    }
}

fn unlock_audio_pages(ptr: *mut u8, size: usize) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::VirtualUnlock;
        unsafe { VirtualUnlock(ptr.cast(), size) };
        AUDIO_LOCKED.fetch_sub(size, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(windows))]
    {
        let _ = (ptr, size);
    }
}

pub extern "system" fn ApuCreateHeap(cached: u32, non_cached: u32) -> HRESULT {
    const ALREADY_ALLOCATED: HRESULT = 0x8ACA_0001_u32 as i32;
    if cached == 0 {
        return E_INVALIDARG;
    }
    let mut heap = lock(&HEAP);
    if heap.created {
        return ALREADY_ALLOCATED;
    }
    heap.created = true;
    heap.sizes = [cached, non_cached];
    heap.free.insert(APU_BASE, u32::MAX);
    S_OK
}

pub extern "system" fn ApuMapApuAddress(apu: u32) -> *mut c_void {
    heap_unmap(apu).map_or(std::ptr::null_mut(), |p| p.cast())
}

fn heap_map(ptr: usize) -> u32 {
    let heap = lock(&HEAP);
    match heap.blocks.range(..=ptr).next_back() {
        Some((&start, block)) if ptr < start + block.size.max(1) => {
            block.apu + (ptr - start) as u32
        }
        _ => 0,
    }
}

fn heap_unmap(apu: u32) -> Option<*mut u8> {
    let heap = lock(&HEAP);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = &heap.blocks[&host];
    (apu < start.saturating_add(block.size.max(1) as u32))
        .then(|| (host + (apu - start) as usize) as *mut u8)
}

fn heap_range_fits(size: usize, offset: usize, len: usize) -> bool {
    offset.checked_add(len).is_some_and(|end| end <= size)
}

struct HeapSlice {
    _backing: Arc<Backing>,
    ptr: *mut u8,
    len: usize,
}

impl HeapSlice {
    fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.cast_const(), self.len) }
    }

    fn copy_into(&self, dst: &mut [u8]) {
        assert_eq!(self.len, dst.len());
        unsafe { std::ptr::copy_nonoverlapping(self.ptr.cast_const(), dst.as_mut_ptr(), self.len) };
    }

    fn write_at(&self, offset: usize, src: &[u8]) {
        assert!(heap_range_fits(self.len, offset, src.len()));
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), self.ptr.add(offset), src.len()) };
    }
}

fn heap_slice(apu: u32, len: usize) -> Option<HeapSlice> {
    let heap = lock(&HEAP);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = &heap.blocks[&host];
    let offset = (apu - start) as usize;
    heap_range_fits(block.size, offset, len).then(|| HeapSlice {
        _backing: Arc::clone(&block.backing),
        ptr: unsafe { block.backing.ptr.add(offset) },
        len,
    })
}

pub extern "system" fn ApuAlloc(
    out: *mut *mut c_void,
    apu: *mut u32,
    size: u32,
    align: u32,
    flags: u32,
) -> HRESULT {
    if out.is_null() || size == 0 || align < 4 || !align.is_power_of_two() {
        return E_INVALIDARG;
    }
    const NON_CACHED: u32 = 2;
    let (ptr, address) = match heap_alloc(size as usize, align as usize, flags & NON_CACHED != 0) {
        Ok(block) => block,
        Err(refusal) => {
            refusal.report();
            return E_OUTOFMEMORY;
        }
    };
    unsafe {
        out.write(ptr.cast());
        if !apu.is_null() {
            apu.write(address);
        }
    }
    S_OK
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApuHeapState {
    pub bytes_free: u32,
    pub bytes_allocated: u32,
    pub bytes_lost: u32,
    pub largest_free_block: u32,
    pub allocations: u32,
}

pub extern "system" fn ApuHeapGetState(state: *mut ApuHeapState, flags: u32) -> HRESULT {
    const NOT_ALLOCATED: HRESULT = 0x8ACA_0002_u32 as i32;
    let non_cached = match flags {
        1 => false,
        2 => true,
        _ => return E_INVALIDARG,
    };
    if state.is_null() {
        return E_INVALIDARG;
    }
    let heap = lock(&HEAP);
    if !heap.created {
        return NOT_ALLOCATED;
    }
    let mut s = ApuHeapState::default();
    let mut used = 0u64;
    for block in heap.blocks.values().filter(|b| b.non_cached == non_cached) {
        s.allocations += 1;
        s.bytes_allocated = s.bytes_allocated.saturating_add(block.size as u32);
        s.bytes_lost = s.bytes_lost.saturating_add((block.backing.layout.size() - block.size) as u32);
        used += block.backing.layout.size() as u64;
    }
    s.bytes_free = u64::from(heap.sizes[usize::from(non_cached)]).saturating_sub(used) as u32;
    s.largest_free_block = s.bytes_free;
    unsafe { state.write(s) };
    S_OK
}

pub extern "system" fn ApuFree(ptr: *mut c_void) {
    heap_free(ptr.cast());
}

pub extern "system" fn ApuMapVirtualAddress(ptr: *const c_void) -> u32 {
    heap_map(ptr as usize)
}

pub extern "system" fn ApuIsVirtualAddressValid(ptr: *const c_void, align: u32) -> bool {
    let apu = heap_map(ptr as usize);
    apu != 0 && (align == 0 || apu.is_multiple_of(align))
}

#[repr(C, packed)]
pub struct ShapeContexts {
    counts: [u32; 6],
    arrays: [*mut c_void; 6],
    apu: [u32; 6],
}

const CONTEXT_BYTES: [usize; 6] = [32, 256, 256, 16, 64, 256];

static CONTEXTS: Mutex<Option<[usize; 6]>> = Mutex::new(None);

pub extern "system" fn AcpHalAllocateShapeContexts(contexts: *mut ShapeContexts) -> HRESULT {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    let mut allocated = lock(&CONTEXTS);
    if allocated.is_some() {
        return E_FAIL;
    }
    let counts = unsafe { std::ptr::addr_of!((*contexts).counts).read_unaligned() };
    let mut arrays: [*mut c_void; 6] = [std::ptr::null_mut(); 6];
    let mut addresses = [0u32; 6];
    for i in 0..6 {
        if counts[i] == 0 {
            continue;
        }
        let (ptr, apu) = match heap_alloc(counts[i] as usize * CONTEXT_BYTES[i], 256, false) {
            Ok(block) => block,
            Err(refusal) => {
                arrays.iter().for_each(|&p| heap_free(p.cast()));
                drop(allocated);
                refusal.report();
                return E_OUTOFMEMORY;
            }
        };
        (arrays[i], addresses[i]) = (ptr.cast(), apu);
    }
    unsafe {
        std::ptr::addr_of_mut!((*contexts).arrays).write_unaligned(arrays);
        std::ptr::addr_of_mut!((*contexts).apu).write_unaligned(addresses);
    }
    *allocated = Some(arrays.map(|p| p as usize));
    let mut xma = XMA.write().unwrap_or_else(|e| e.into_inner());
    xma.array = arrays[4] as usize;
    xma.slots = (0..counts[4]).map(|_| Slot::default()).collect();
    xma.states = (0..counts[4]).map(|_| AtomicU8::new(SLOT_INACTIVE)).collect();
    drop(xma);
    if super::apu::audio_pool_on() {
        let voices = counts[4] as usize;
        let mut pool = lock(&BUFFERS);
        pool.room = voices;
        pool.spare.clear();
        pool.spare.reserve(voices);
        while pool.spare.len() < voices {
            pool.spare.push(empty_voice_buffers());
        }
    }
    S_OK
}

pub extern "system" fn AcpHalReleaseShapeContexts() -> HRESULT {
    match lock(&CONTEXTS).take() {
        Some(arrays) => {
            *XMA.write().unwrap_or_else(|e| e.into_inner()) = Xma::EMPTY;
            { let mut pool = lock(&BUFFERS); pool.room = 0; pool.spare.clear(); }
            lock(&CARRIES).kept.clear();
            lock(&SEEN_FLOWGRAPHS).clear();
            arrays.iter().for_each(|&p| heap_free(p as *mut u8));
            S_OK
        }
        None => E_FAIL,
    }
}

use leila_formats::xma;

const ENABLE_XMA: u32 = 5;
const ENABLE_XMAS: u32 = 6;
const DISABLE_XMA: u32 = 7;
const DISABLE_XMAS: u32 = 8;
const ADVANCE_XMA_READ: u32 = 18;

const BLOCK_BYTES: usize = 256;
const SAMPLES_PER_BLOCK: usize = BLOCK_BYTES / 2;
const INPUT_INVALID: u32 = 4;

const CARRY_TAG: [u8; 4] = *b"VXO2";
const CARRY_MARK_BYTES: usize = 16;
const CARRIES_KEPT: usize = 1024;

struct Carries {
    next: u64,
    kept: BTreeMap<u64, xma::Carry>,
}

static CARRIES: Mutex<Carries> = Mutex::new(Carries { next: 1, kept: BTreeMap::new() });

fn carry_mark(bytes: &[u8], channels: usize) -> Option<u64> {
    (bytes[..4] == CARRY_TAG && usize::from(bytes[4]) == channels)
        .then(|| u64::from_le_bytes(bytes[8..16].try_into().unwrap()))
}

fn save_carry(context: ContextWords, decoder: &xma::Decoder) -> bool {
    let address = context.get(8);
    let channels = decoder.channels();
    if address == 0 {
        return false;
    }
    let Some(out) = heap_slice(address, CARRY_MARK_BYTES) else {
        return false;
    };
    let mut buf = [0u8; CARRY_MARK_BYTES];
    out.copy_into(&mut buf);
    let mut carries = lock(&CARRIES);
    if let Some(old) = carry_mark(&buf, channels) {
        carries.kept.remove(&old);
    }
    let key = carries.next;
    carries.next += 1;
    carries.kept.insert(key, decoder.carry());
    while carries.kept.len() > CARRIES_KEPT {
        carries.kept.pop_first();
    }
    buf[..4].copy_from_slice(&CARRY_TAG);
    buf[4] = channels as u8;
    buf[5..8].fill(0);
    buf[8..16].copy_from_slice(&key.to_le_bytes());
    out.write_at(0, &buf);
    true
}

fn resume_carry(context: ContextWords, channels: usize, rate: u32) -> Option<Box<xma::Decoder>> {
    let address = context.get(8);
    if address == 0 {
        return None;
    }
    let bytes = heap_slice(address, CARRY_MARK_BYTES)?;
    let mut buf = [0u8; CARRY_MARK_BYTES];
    bytes.copy_into(&mut buf);
    let key = carry_mark(&buf, channels)?;
    bytes.write_at(0, &[0u8; 4]);
    let carry = lock(&CARRIES).kept.remove(&key)?;
    let mut decoder = take_decoder(channels, rate);
    decoder.resume(&carry).then_some(decoder)
}

struct Voice {
    decoder: Option<Box<xma::Decoder>>,
    pcm: VecDeque<i16>,
    scratch: Vec<i16>,
    frame_buf: Vec<u8>,
    frame_cursor: xma::PacketCursor,
    skip: usize,
    ended: bool,
    trace: Trace,
}

const SLOT_INACTIVE: u8 = 0;
const SLOT_ACTIVE: u8 = 1;
const SLOT_DRAINED: u8 = 2;

struct Trace {
    since: Instant,
    produced: usize,
    frames: u32,
    bad_frames: u32,
    peak: i16,
    ended_ms: Option<u128>,
}

#[derive(Clone, Copy, Default)]
struct Taken {
    blocks: usize,
    takes: u32,
    partial_takes: u32,
}

#[derive(Default)]
struct Slot {
    voice: Mutex<Option<Voice>>,
    ring: Mutex<Taken>,
}

struct Xma {
    array: usize,
    slots: Vec<Slot>,
    states: Vec<AtomicU8>,
}

impl Xma {
    const EMPTY: Xma = Xma {
        array: 0,
        slots: Vec::new(),
        states: Vec::new(),
    };
}

static XMA: RwLock<Xma> = RwLock::new(Xma::EMPTY);

fn xma() -> RwLockReadGuard<'static, Xma> {
    XMA.read().unwrap_or_else(|e| e.into_inner())
}

type VoiceBuffers = (VecDeque<i16>, Vec<i16>, Vec<u8>);

struct VoicePool {
    room: usize,
    spare: Vec<VoiceBuffers>,
    decoders: Vec<Box<xma::Decoder>>,
}

static BUFFERS: Mutex<VoicePool> = Mutex::new(VoicePool { room: 0, spare: Vec::new(), decoders: Vec::new() });

fn empty_voice_buffers() -> VoiceBuffers {
    (
        VecDeque::with_capacity(xma::FRAME_SAMPLES * 2),
        Vec::with_capacity(xma::FRAME_SAMPLES * 2),
        Vec::with_capacity(xma::PACKET_BYTES),
    )
}

fn take_voice_buffers() -> VoiceBuffers {
    if super::apu::audio_pool_on() {
        let mut pool = lock(&BUFFERS);
        if let Some((mut pcm, mut scratch, mut frame)) = pool.spare.pop() {
            pcm.clear();
            scratch.clear();
            frame.clear();
            return (pcm, scratch, frame);
        }
    }
    empty_voice_buffers()
}

fn take_decoder(channels: usize, rate: u32) -> Box<xma::Decoder> {
    let kept = if super::apu::audio_pool_on() { lock(&BUFFERS).decoders.pop() } else { None };
    match kept {
        Some(mut decoder) => {
            *decoder = xma::Decoder::new(channels, rate);
            decoder
        }
        None => Box::new(xma::Decoder::new(channels, rate)),
    }
}

fn give_decoder(decoder: Box<xma::Decoder>) {
    if !super::apu::audio_pool_on() {
        return;
    }
    let mut pool = lock(&BUFFERS);
    if pool.decoders.len() < pool.room {
        pool.decoders.push(decoder);
    }
}

fn give_voice_buffers(mut pcm: VecDeque<i16>, mut scratch: Vec<i16>, mut frame: Vec<u8>) {
    if !super::apu::audio_pool_on() {
        return;
    }
    pcm.clear();
    scratch.clear();
    frame.clear();
    let mut pool = lock(&BUFFERS);
    if pool.spare.len() < pool.room {
        pool.spare.push((pcm, scratch, frame));
    }
}

#[derive(Clone, Copy)]
struct Context(*mut u32);

impl Context {
    fn get(self, word: usize) -> u32 {
        unsafe { self.0.add(word).read_volatile() }
    }

    fn set(self, word: usize, value: u32) {
        unsafe { self.0.add(word).write_volatile(value) }
    }

    fn field(self, word: usize, shift: u32, bits: u32) -> u32 {
        (self.get(word) >> shift) & ((1 << bits) - 1)
    }

    fn set_field(self, word: usize, shift: u32, bits: u32, value: u32) {
        let mask = ((1u32 << bits) - 1) << shift;
        self.set(word, (self.get(word) & !mask) | ((value << shift) & mask));
    }

    fn snapshot(self, _ring: &MutexGuard<'_, Taken>) -> ContextWords {
        ContextWords(std::array::from_fn(|word| self.get(word)))
    }
}

#[derive(Clone, Copy)]
struct ContextWords([u32; 16]);

impl ContextWords {
    fn get(&self, word: usize) -> u32 {
        self.0[word]
    }

    fn field(&self, word: usize, shift: u32, bits: u32) -> u32 {
        (self.get(word) >> shift) & ((1 << bits) - 1)
    }

    fn set_field(&mut self, word: usize, shift: u32, bits: u32, value: u32) {
        let mask = ((1u32 << bits) - 1) << shift;
        self.0[word] = (self.get(word) & !mask) | ((value << shift) & mask);
    }

    fn channels(&self) -> usize {
        1 + self.field(1, 29, 1) as usize
    }

    fn rate(&self) -> u32 {
        const RATES: [u32; 4] = [24_000, 32_000, 44_100, 48_000];
        RATES[self.field(1, 27, 2) as usize]
    }
}

struct DecoderContext<'a> {
    live: Context,
    words: ContextWords,
    ring: &'a Mutex<Taken>,
}

impl<'a> DecoderContext<'a> {
    fn new(live: Context, ring: &'a Mutex<Taken>) -> Self {
        let words = live.snapshot(&lock(ring));
        Self { live, words, ring }
    }

    fn get(&self, word: usize) -> u32 {
        self.words.get(word)
    }

    fn field(&self, word: usize, shift: u32, bits: u32) -> u32 {
        self.words.field(word, shift, bits)
    }

    fn channels(&self) -> usize {
        self.words.channels()
    }

    fn rate(&self) -> u32 {
        self.words.rate()
    }

    fn set_field(&mut self, word: usize, shift: u32, bits: u32, value: u32) {
        self.words.set_field(word, shift, bits, value);
        let _ring = lock(self.ring);
        self.live.set_field(word, shift, bits, value);
    }
}

impl Xma {
    fn context(&self, index: u32) -> Option<Context> {
        ((index as usize) < self.slots.len() && self.array != 0)
            .then(|| Context((self.array + index as usize * 64) as *mut u32))
    }

    fn enable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let mut voice = lock(&slot.voice);
        let words = {
            let mut ring = lock(&slot.ring);
            context.set_field(2, 26, 6, 0);
            *ring = Taken::default();
            context.snapshot(&ring)
        };
        tracing::debug!(
            index,
            words = ?words.0[..10].iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>(),
            "XMA voice enabled"
        );
        #[cfg(feature = "diagnostics")]
        dump_input(index, words);
        let channels = words.channels();
        let decoder = resume_carry(words, channels, words.rate());
        if decoder.is_some() {
            tracing::debug!(index, "XMA voice goes on from its overlap buffer");
        }
        let (mut pcm, mut scratch, mut frame_buf) = match voice.take() {
            Some(old) => {
                if let Some(decoder) = old.decoder {
                    give_decoder(decoder);
                }
                (old.pcm, old.scratch, old.frame_buf)
            }
            None => take_voice_buffers(),
        };
        pcm.clear();
        scratch.clear();
        frame_buf.clear();
        *voice = Some(Voice {
            decoder,
            pcm,
            scratch,
            frame_buf,
            frame_cursor: xma::PacketCursor::default(),
            skip: words.field(1, 24, 3) as usize * xma::SUBFRAME_SAMPLES,
            ended: false,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        });
        self.states[index as usize].store(SLOT_ACTIVE, Ordering::Release);
        drop(voice);
        wake_decoder_slot(index);
    }

    fn disable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let (voice, taken, words) = {
            let mut voice = lock(&slot.voice);
            let ring = lock(&slot.ring);
            self.states[index as usize].store(SLOT_INACTIVE, Ordering::Release);
            (voice.take(), *ring, context.snapshot(&ring))
        };
        let Some(voice) = voice else {
            return;
        };
        let t = &voice.trace;
        tracing::debug!(
            index,
            ms = t.since.elapsed().as_millis(),
            produced = t.produced,
            taken = taken.blocks * SAMPLES_PER_BLOCK / words.channels(),
            takes = taken.takes,
            partial_takes = taken.partial_takes,
            frames = t.frames,
            bad_frames = t.bad_frames,
            peak = t.peak,
            input_ended_ms = ?t.ended_ms,
            read_bit = words.field(2, 0, 26),
            input_bits = words.field(0, 0, 12) * xma::PACKET_BYTES as u32 * 8,
            "XMA voice disabled"
        );
        give_voice_buffers(voice.pcm, voice.scratch, voice.frame_buf);
        if let Some(decoder) = voice.decoder {
            give_decoder(decoder);
        }
    }

    fn advance_read_no_wake(&self, index: u32, blocks: u32) -> bool {
        let Some(context) = self.context(index) else {
            return false;
        };
        let mut taken = lock(&self.slots[index as usize].ring);
        let size = context.field(0, 22, 5).max(1);
        let read = (context.field(9, 0, 5) + blocks % size) % size;
        context.set_field(9, 0, 5, read);
        if blocks > 0 {
            context.set_field(1, 31, 1, 1);
        }
        taken.blocks += blocks as usize;
        taken.takes += 1;
        taken.partial_takes += u32::from(blocks < size);
        true
    }

    fn advance_read(&self, index: u32, blocks: u32) {
        if self.advance_read_no_wake(index, blocks) {
            wake_decoder_slot(index);
        }
    }

    #[cfg(test)]
    fn pump(&self, busy: &mut Vec<u32>) {
        self.pump_partition(busy, 0, 1);
    }

    fn pump_partition(&self, busy: &mut Vec<u32>, worker_id: usize, workers: usize) {
        if self.array == 0 {
            return;
        }
        let start = Instant::now();
        busy.clear();
        busy.extend((worker_id..self.slots.len()).step_by(workers).filter_map(|i| {
            (self.states[i].load(Ordering::Acquire) != SLOT_INACTIVE).then_some(i as u32)
        }));
        let mut active = 0;
        let mut first = true;
        while !busy.is_empty() {
            busy.retain(|&index| {
                let Some(context) = self.context(index) else {
                    return false;
                };
                let slot = &self.slots[index as usize];
                let state = self.states[index as usize].load(Ordering::Acquire);
                if state == SLOT_INACTIVE {
                    return false;
                }
                if state == SLOT_DRAINED {
                    let ring = lock(&slot.ring);
                    if context.field(0, 20, 2) == 0 {
                        return false;
                    }
                    drop(ring);
                }
                let mut voice = lock(&slot.voice);
                let Some(voice) = &mut *voice else {
                    return false;
                };
                active += u32::from(first);
                let more = step(context, voice, &slot.ring);
                let next_state = if voice.ended && voice.pcm.is_empty() {
                    SLOT_DRAINED
                } else {
                    SLOT_ACTIVE
                };
                self.states[index as usize].store(next_state, Ordering::Release);
                more
            });
            first = false;
        }
        let took = start.elapsed();
        if took.as_millis() >= 4 {
            tracing::debug!(active, ms = took.as_millis(), "slow XMA decoding pass");
        }
    }
}

fn step_output_address(base: u32, write: u32) -> Option<u32> {
    write
        .checked_mul(BLOCK_BYTES as u32)
        .and_then(|offset| base.checked_add(offset))
}

fn step(context: Context, voice: &mut Voice, ring: &Mutex<Taken>) -> bool {
    let mut decoding = DecoderContext::new(context, ring);
    let size = decoding.field(0, 22, 5);
    if size == 0 || decoding.field(1, 31, 1) == 0 {
        return false;
    }
    for _ in 0..8 {
        if voice.pcm.len() >= SAMPLES_PER_BLOCK || !decode(&mut decoding, voice) {
            break;
        }
    }
    if voice.pcm.is_empty() || (voice.pcm.len() < SAMPLES_PER_BLOCK && !voice.ended) {
        return false;
    }
    let write = decoding.field(0, 27, 5) % size;
    let Some(address) = step_output_address(decoding.get(7), write) else {
        return false;
    };
    let Some(out) = heap_slice(address, BLOCK_BYTES) else {
        return false;
    };
    let mut pcm_bytes = [0u8; BLOCK_BYTES];
    let take = voice.pcm.len().min(SAMPLES_PER_BLOCK);
    let (s0, s1) = voice.pcm.as_slices();
    let n0 = take.min(s0.len());
    let n1 = take - n0;
    let dst = pcm_bytes.as_chunks_mut::<2>().0;
    let mut peak = voice.trace.peak;
    for (dst_pair, &sample) in dst[..n0].iter_mut().zip(&s0[..n0]) {
        peak = peak.max(sample.saturating_abs());
        *dst_pair = sample.to_le_bytes();
    }
    for (dst_pair, &sample) in dst[n0..n0 + n1].iter_mut().zip(&s1[..n1]) {
        peak = peak.max(sample.saturating_abs());
        *dst_pair = sample.to_le_bytes();
    }
    out.write_at(0, &pcm_bytes);
    voice.trace.peak = peak;
    voice.pcm.drain(..take);
    voice.trace.produced += SAMPLES_PER_BLOCK / decoding.channels();
    publish(context, size, (write + 1) % size, ring);
    true
}

fn publish(context: Context, size: u32, write: u32, ring: &Mutex<Taken>) {
    let _ring = lock(ring);
    context.set_field(0, 27, 5, write);
    if write == context.field(9, 0, 5) % size {
        context.set_field(1, 31, 1, 0);
    }
}

fn decode(context: &mut DecoderContext<'_>, voice: &mut Voice) -> bool {
    let valid = context.field(0, 20, 2);
    if voice.ended {
        if valid == 0 {
            return false;
        }
        voice.ended = false;
        if context.field(2, 26, 5) == INPUT_INVALID {
            context.set_field(2, 26, 6, 0);
        }
    }
    let channels = context.channels();
    let mut current = context.field(4, 31, 1);
    if valid & (1 << current) == 0 {
        if valid & (1 << (1 - current)) == 0 {
            if let Some(decoder) = &mut voice.decoder
                && !save_carry(context.words, decoder)
            {
                voice.scratch.clear();
                decoder.flush(&mut voice.scratch);
                voice.pcm.extend(&voice.scratch);
            }
            voice.ended = true;
            voice.frame_cursor = xma::PacketCursor::default();
            voice.trace.ended_ms = Some(voice.trace.since.elapsed().as_millis());
            context.set_field(2, 26, 5, INPUT_INVALID);
            context.set_field(2, 31, 1, 1);
            return !voice.pcm.is_empty();
        }
        current = 1 - current;
        voice.frame_cursor = xma::PacketCursor::default();
        context.set_field(4, 31, 1, current);
        context.set_field(2, 0, 26, 0);
    }
    let (address, packets) = match current {
        0 => (context.get(5), context.field(0, 0, 12)),
        _ => (context.get(6), context.field(1, 0, 12)),
    };
    let Some(data_slice) = heap_slice(address & !0x7ff, packets as usize * xma::PACKET_BYTES) else {
        voice.frame_cursor = xma::PacketCursor::default();
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    let data = data_slice.as_bytes();
    let mut at = context.field(2, 0, 26) as usize;
    if at < 32 {
        at = 32 + xma::packet(data, 0).map_or(0, |p| p.first_frame_bit as usize);
        voice.frame_cursor = xma::PacketCursor::default();
    }
    let Some(frame) = xma::read_frame_into_with_cursor(data, at, &mut voice.frame_buf, &mut voice.frame_cursor) else {
        voice.frame_cursor = xma::PacketCursor::default();
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    let decoder = voice.decoder.get_or_insert_with(|| take_decoder(channels, context.rate()));
    voice.scratch.clear();
    voice.trace.frames += 1;
    if let Err(e) = decoder.decode(&voice.frame_buf, frame.bits, &mut voice.scratch) {
        voice.trace.bad_frames += 1;
        if voice.trace.bad_frames <= 2 {
            tracing::debug!(
                at,
                bits = frame.bits,
                head = ?&voice.frame_buf[..voice.frame_buf.len().min(8)],
                %e,
                "XMA frame did not decode"
            );
        }
    }
    let mut next = frame.next.unwrap_or(0);
    let loops = context.field(0, 12, 8);
    let loop_end = context.field(4, 0, 26) as usize;
    let ends_loop = loop_end != 0
        && (frame.start == loop_end
            || (frame.start < loop_end && frame.next.is_none_or(|n| loop_end < n)));
    let looping = loops > 0 && ends_loop;
    if looping {
        let keep = (context.field(1, 12, 2) as usize + 1) * xma::SUBFRAME_SAMPLES * channels;
        voice.scratch.truncate(keep);
        next = context.field(3, 0, 26) as usize;
        if loops != 255 {
            context.set_field(0, 12, 8, loops - 1);
        }
    }
    let skip = (voice.skip * channels).min(voice.scratch.len());
    voice.skip -= skip / channels;
    voice.pcm.extend(&voice.scratch[skip..]);
    if looping {
        voice.skip = context.field(1, 17, 3) as usize * xma::SUBFRAME_SAMPLES;
        voice.frame_cursor = xma::PacketCursor::default();
    }
    if next == 0 {
        context.set_field(0, 20 + current, 1, 0);
    }
    context.set_field(2, 0, 26, next as u32);
    true
}

#[cfg(feature = "diagnostics")]
fn dump_input(index: u32, context: ContextWords) {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let Some(dir) = std::env::var_os("LEILA_XMA_DUMP") else {
        return;
    };
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n >= 32 {
        return;
    }
    let dir = std::path::PathBuf::from(dir);
    let words: Vec<u8> = (0..16).flat_map(|w| context.get(w).to_le_bytes()).collect();
    let input = heap_slice(
        context.get(5) & !0x7ff,
        context.field(0, 0, 12) as usize * xma::PACKET_BYTES,
    );
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("{n:02}-{index}.ctx")), words);
    let _ = std::fs::write(
        dir.join(format!("{n:02}-{index}.xma")),
        input.as_ref().map_or(&[][..], HeapSlice::as_bytes),
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn voice_log_ms() -> Option<u128> {
    static MS: OnceLock<Option<u128>> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LEILA_VOICE_LOG")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&ms| ms > 0)
    })
}

#[cfg(feature = "diagnostics")]
fn voice_log(xma: &Xma) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Some(ms) = voice_log_ms() else {
        return;
    };
    let mut last = lock(&LAST);
    if last.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    *last = Some(Instant::now());
    drop(last);
    for (index, slot) in xma.slots.iter().enumerate() {
        if xma.states[index].load(Ordering::Acquire) == SLOT_INACTIVE {
            continue;
        }
        let Some(context) = xma.context(index as u32) else {
            continue;
        };
        let voice = lock(&slot.voice);
        let Some(voice) = voice.as_ref() else {
            continue;
        };
        let (taken, words) = {
            let ring = lock(&slot.ring);
            (*ring, context.snapshot(&ring))
        };
        let taken = taken.blocks * SAMPLES_PER_BLOCK / words.channels();
        tracing::info!(
            index,
            ms = voice.trace.since.elapsed().as_millis(),
            produced = voice.trace.produced,
            taken,
            read_bit = words.field(2, 0, 26),
            ended = voice.ended,
            "XMA voice position"
        );
    }
}

pub(crate) fn sound_threads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_switch_on("LEILA_SOUND_THREADS");
        tracing::info!(on, "audio: sound threads in Windows' Pro Audio class (LEILA_SOUND_THREADS)");
        on
    })
}

pub(crate) struct SoundClass {
    handle: usize,
    revert: fn(usize),
    place: Option<&'static AtomicU32>,
}

impl SoundClass {
    pub(crate) fn holding(mut self, places: &'static AtomicU32) -> Self {
        self.place = Some(places);
        self
    }

    #[cfg(test)]
    pub(crate) fn fake(revert: fn(usize)) -> Self {
        Self {
            handle: 0,
            revert,
            place: None,
        }
    }
}

impl Drop for SoundClass {
    fn drop(&mut self) {
        (self.revert)(self.handle);
        if let Some(places) = self.place {
            places.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[cfg(windows)]
fn leave_sound_class(handle: usize) {
    use windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics;
    unsafe { AvRevertMmThreadCharacteristics(handle as _) };
}

pub(crate) fn sound_class() -> Option<SoundClass> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
        let name: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        let mut index = 0u32;
        let handle = unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut index) };
        (!handle.is_null()).then(|| SoundClass {
            handle: handle as usize,
            revert: leave_sound_class,
            place: None,
        })
    }
    #[cfg(not(windows))]
    None
}

thread_local! {
    static SOUND_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SOUND_CLASSES: std::cell::RefCell<Vec<SoundClass>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn keep_sound_class(class: SoundClass) {
    let _ = SOUND_CLASSES.try_with(|classes| classes.borrow_mut().push(class));
}

pub(crate) fn join_sound_class_once(put: impl FnOnce() -> Option<SoundClass>) -> bool {
    if SOUND_CLASSES.try_with(|classes| !classes.borrow().is_empty()).unwrap_or(false) {
        return true;
    }
    put().map(keep_sound_class).is_some()
}

pub(crate) fn sound_thread_seen() {
    if SOUND_THREAD.replace(true) || !sound_threads() {
        return;
    }
    let class = join_sound_class_once(sound_class);
    #[cfg(windows)]
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    #[cfg(not(windows))]
    let thread = 0u32;
    tracing::info!(
        thread,
        class,
        "a thread of the title works on its sound: in Windows' class for sound threads"
    );
}

const XMA_WORKERS: usize = 2;

fn xma_worker_slots(spawned_ok: &[bool]) -> Vec<(usize, usize)> {
    let total = spawned_ok.iter().filter(|&&ok| ok).count();
    if total == 0 {
        return Vec::new();
    }
    let mut next_id = 0usize;
    let mut out = Vec::with_capacity(total);
    for &ok in spawned_ok {
        if ok {
            out.push((next_id, total));
            next_id += 1;
        }
    }
    out
}

fn spawn_xma_workers_with<T>(
    mut spawn: impl FnMut(usize) -> Result<T, std::io::Error>,
) -> (Vec<(usize, T)>, usize) {
    let mut ok_mask = [false; XMA_WORKERS];
    let mut handles: Vec<Option<T>> = Vec::with_capacity(XMA_WORKERS);
    for attempt in 0..XMA_WORKERS {
        let worker_id = handles.iter().filter(|h| h.is_some()).count();
        match spawn(worker_id) {
            Ok(handle) => {
                ok_mask[attempt] = true;
                handles.push(Some(handle));
            }
            Err(e) => {
                tracing::warn!(attempt, error = %e, "XMA decoder: worker failed to spawn");
                handles.push(None);
            }
        }
    }
    let plan = xma_worker_slots(&ok_mask);
    let total = plan.len();
    let mut out = Vec::with_capacity(total);
    for (handle, (worker_id, _)) in handles.into_iter().flatten().zip(plan) {
        out.push((worker_id, handle));
    }
    (out, total)
}

#[repr(align(64))]
struct WakeFlags {
    parked: AtomicBool,
    dirty: AtomicBool,
}

struct WorkerWake {
    flags: [WakeFlags; XMA_WORKERS],
}

impl WorkerWake {
    const fn new() -> Self {
        Self {
            flags: [const {
                WakeFlags {
                    parked: AtomicBool::new(false),
                    dirty: AtomicBool::new(false),
                }
            }; XMA_WORKERS],
        }
    }

    fn take_dirty(&self, worker_id: usize) -> bool {
        self.flags[worker_id].dirty.swap(false, Ordering::SeqCst)
    }

    fn park_if_clean(&self, worker_id: usize, timeout: std::time::Duration) {
        let flags = &self.flags[worker_id];
        if flags.dirty.load(Ordering::Acquire) {
            return;
        }
        flags.parked.store(true, Ordering::SeqCst);
        if !flags.dirty.load(Ordering::SeqCst) {
            std::thread::park_timeout(timeout);
        }
        flags.parked.store(false, Ordering::Release);
    }

    fn wake_target(&self, threads: &[(usize, std::thread::Thread)], slot_index: Option<usize>) {
        let wake_one = |(worker_id, thread): &(usize, std::thread::Thread)| {
            let flags = &self.flags[*worker_id];
            flags.dirty.store(true, Ordering::SeqCst);
            if flags.parked.load(Ordering::SeqCst)
                && flags.parked.swap(false, Ordering::AcqRel)
            {
                thread.unpark();
            }
        };
        if let Some(slot) = slot_index {
            let owner = slot % threads.len();
            wake_one(&threads[owner]);
        } else {
            for entry in threads {
                wake_one(entry);
            }
        }
    }
}

fn wake_decoder_impl(slot_index: Option<usize>) {
    static DECODERS: OnceLock<Vec<(usize, std::thread::Thread)>> = OnceLock::new();
    static ACTIVE_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    static WORKERS_READY: AtomicBool = AtomicBool::new(false);
    static WAKE: WorkerWake = WorkerWake::new();
    let threads = DECODERS.get_or_init(|| {
        let asked = std::env::var("LEILA_XMA_PRIORITY")
            .ok()
            .and_then(|v| v.trim().parse::<i32>().ok());
        let priority = asked.map_or(1, |p| p.clamp(-2, 2));
        let classed = asked.is_none() && sound_threads();
        let (spawned, total) = spawn_xma_workers_with(|worker_id| {
            let res = std::thread::Builder::new()
                .name(format!("leila XMA decoder {worker_id}"))
                .spawn(move || {
                    super::placement::console_float_mode();
                    #[cfg(windows)]
                    {
                        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
                        if priority != 0 {
                            unsafe { SetThreadPriority(GetCurrentThread(), priority) };
                        }
                        if classed {
                            let class = sound_class().map(keep_sound_class).is_some();
                            tracing::info!(class, priority, worker_id, "XMA decoder: sound class, keeps its priority");
                        }
                    }
                    while !WORKERS_READY.load(Ordering::Acquire) {
                        std::thread::yield_now();
                    }
                    let workers = ACTIVE_WORKERS.load(Ordering::Acquire).max(1);
                    let mut busy = Vec::new();
                    loop {
                        let _ = WAKE.take_dirty(worker_id);
                        #[cfg(feature = "diagnostics")]
                        if worker_id == 0 {
                            voice_log(&xma());
                        }
                        xma().pump_partition(&mut busy, worker_id, workers);
                        WAKE.park_if_clean(worker_id, std::time::Duration::from_millis(2));
                    }
                });
            decoder_thread(res).ok_or_else(|| std::io::Error::other("XMA decoder thread did not start"))
        });
        ACTIVE_WORKERS.store(total.max(1), Ordering::Release);
        WORKERS_READY.store(true, Ordering::Release);
        tracing::info!(
            priority,
            classed,
            workers = total,
            "XMA decoder: threads (LEILA_XMA_PRIORITY)"
        );
        spawned
    });
    if threads.is_empty() {
        return;
    }
    WAKE.wake_target(threads, slot_index);
}

fn wake_decoder_slot(slot_index: u32) {
    wake_decoder_impl(Some(slot_index as usize));
}

#[cfg(test)]
mod xma_worker_tests {
    use super::{WorkerWake, spawn_xma_workers_with, xma_worker_slots};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn targeted_wake_unparks_owning_worker_without_lost_notification() {
        let wake = Arc::new(WorkerWake::new());
        let stop = Arc::new(AtomicBool::new(false));
        let wakes = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let mut handles = Vec::new();
        let mut threads = Vec::new();

        for worker_id in 0..2usize {
            let w = wake.clone();
            let s = stop.clone();
            let c = wakes.clone();
            let h = std::thread::spawn(move || {
                while !s.load(Ordering::Acquire) {
                    w.park_if_clean(worker_id, Duration::from_secs(5));
                    if s.load(Ordering::Acquire) {
                        break;
                    }
                    if w.take_dirty(worker_id) {
                        c[worker_id].fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
            threads.push((worker_id, h.thread().clone()));
            handles.push(h);
        }

        let wait_until = |cond: &dyn Fn() -> bool, msg: &str| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !cond() {
                assert!(Instant::now() < deadline, "timed out waiting for: {msg}");
                std::thread::sleep(Duration::from_millis(1));
            }
        };

        wait_until(
            &|| wake.flags.iter().all(|flags| flags.parked.load(Ordering::SeqCst)),
            "both workers parked",
        );

        wake.wake_target(&threads, Some(1));
        wait_until(&|| wakes[1].load(Ordering::SeqCst) == 1, "worker 1 woke for slot 1");
        assert_eq!(wakes[0].load(Ordering::SeqCst), 0, "worker 0 must stay parked for odd slot");

        wait_until(&|| wake.flags[1].parked.load(Ordering::SeqCst), "worker 1 re-parked");
        wake.wake_target(&threads, Some(4));
        wait_until(&|| wakes[0].load(Ordering::SeqCst) == 1, "worker 0 woke for slot 4");
        assert_eq!(wakes[1].load(Ordering::SeqCst), 1, "worker 1 must stay parked for even slot");

        wait_until(
            &|| wake.flags.iter().all(|flags| flags.parked.load(Ordering::SeqCst)),
            "both workers re-parked before broadcast",
        );
        wake.wake_target(&threads, None);
        wait_until(
            &|| wakes[0].load(Ordering::SeqCst) == 2 && wakes[1].load(Ordering::SeqCst) == 2,
            "both workers woke on broadcast",
        );

        stop.store(true, Ordering::Release);
        wake.wake_target(&threads, None);
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn partial_spawn_failure_falls_back_to_single_worker_covering_all_slots() {
        assert_eq!(xma_worker_slots(&[true, true]), vec![(0, 2), (1, 2)]);
        assert_eq!(xma_worker_slots(&[true, false]), vec![(0, 1)]);
        assert_eq!(xma_worker_slots(&[false, true]), vec![(0, 1)]);
        assert_eq!(xma_worker_slots(&[false, false]), Vec::<(usize, usize)>::new());

        let mut attempt = 0usize;
        let (workers, total) = spawn_xma_workers_with(|worker_id| {
            let cur = attempt;
            attempt += 1;
            if cur == 0 {
                Err(std::io::Error::other("simulated spawn failure"))
            } else {
                Ok(worker_id)
            }
        });
        assert_eq!(total, 1);
        assert_eq!(workers, vec![(0, 0)]);

        for plan in [xma_worker_slots(&[true, true]), xma_worker_slots(&[false, true])] {
            let mut covered: Vec<usize> = plan
                .iter()
                .flat_map(|&(id, total)| (id..17).step_by(total))
                .collect();
            covered.sort_unstable();
            assert_eq!(covered, (0..17).collect::<Vec<_>>());
        }
    }
}

fn decoder_thread<T>(
    spawned: std::io::Result<std::thread::JoinHandle<T>>,
) -> Option<std::thread::Thread> {
    match spawned {
        Ok(handle) => Some(handle.thread().clone()),
        Err(error) => {
            tracing::error!(%error, "XMA decoder thread did not start: XMA voices stay silent");
            None
        }
    }
}

fn xma_command(command: u32, word: impl Fn(usize) -> Option<u32>) -> bool {
    let xma = xma();
    match command {
        ENABLE_XMA => xma.enable(word(0).unwrap_or(u32::MAX)),
        DISABLE_XMA => xma.disable(word(0).unwrap_or(u32::MAX)),
        ENABLE_XMAS | DISABLE_XMAS => {
            for i in 0..xma.slots.len() as u32 {
                if word(i as usize / 32).unwrap_or(0) & (1 << (i % 32)) != 0 {
                    match command {
                        ENABLE_XMAS => xma.enable(i),
                        _ => xma.disable(i),
                    }
                }
            }
        }
        ADVANCE_XMA_READ => {
            sound_thread_seen();
            xma.advance_read(word(0).unwrap_or(u32::MAX), word(1).unwrap_or(0))
        }
        _ => return false,
    }
    true
}

const LOAD_FLOWGRAPH: u32 = 1;
const REGISTER_MESSAGES: u32 = 2;
const UNREGISTER_MESSAGES: u32 = 3;

const FLOWGRAPH_COMPLETED: u32 = 0x02;
const COMMAND_COMPLETED: u32 = 0x10;
const DISCONNECTED: u32 = 0x80;

static SEEN_FLOWGRAPHS: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

fn should_report_flowgraph(seen: &mut BTreeSet<u32>, flowgraph: u32) -> bool {
    seen.insert(flowgraph)
}

const FRAMES_PER_SECOND: u64 = 375;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Message {
    kind: u32,
    dropped: u32,
    usec: u32,
    data: [u8; 16],
}

struct State {
    connected: bool,
    mask: u32,
    messages: VecDeque<Message>,
    capacity: usize,
    dropped: u32,
    since: Instant,
}

impl State {
    fn usec(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    fn frame(&self) -> u32 {
        (self.usec() * FRAMES_PER_SECOND / 1_000_000) as u32
    }

    fn post(&mut self, kind: u32, data: &[u8]) {
        if self.mask & kind == 0 {
            return;
        }
        if self.messages.len() >= self.capacity {
            self.dropped = self.dropped.saturating_add(1);
            tracing::debug!(kind, dropped = self.dropped, "coprocessor message dropped");
            return;
        }
        let mut message = Message {
            kind,
            dropped: std::mem::take(&mut self.dropped),
            usec: self.usec() as u32,
            data: [0; 16],
        };
        message.data[..data.len()].copy_from_slice(data);
        self.messages.push_back(message);
    }
}

#[repr(C)]
pub struct Acp {
    vtable: &'static AcpMethods,
    state: Mutex<State>,
}

extern "system" fn beyond<const SLOT: usize>(_: *mut Acp) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "audio coprocessor method not implemented"
    );
    E_NOTIMPL
}

#[repr(C)]
struct AcpMethods {
    connect: extern "system" fn(*mut Acp, u32, u32) -> HRESULT,
    disconnect: extern "system" fn(*mut Acp) -> HRESULT,
    submit: extern "system" fn(*mut Acp, u32, u64, u32, *const c_void, u32) -> HRESULT,
    pop_message: extern "system" fn(*mut Acp, *mut Message) -> bool,
    message_count: extern "system" fn(*mut Acp) -> u32,
    release: extern "system" fn(*mut Acp),
    spare: [extern "system" fn(*mut Acp) -> HRESULT; 8],
}

static ACP_METHODS: AcpMethods = AcpMethods {
    connect,
    disconnect,
    submit,
    pop_message,
    message_count,
    release,
    spare: [
        beyond::<0x30>,
        beyond::<0x38>,
        beyond::<0x40>,
        beyond::<0x48>,
        beyond::<0x50>,
        beyond::<0x58>,
        beyond::<0x60>,
        beyond::<0x68>,
    ],
};

fn state(this: *mut Acp) -> MutexGuard<'static, State> {
    lock(unsafe { &(*this).state })
}

extern "system" fn connect(this: *mut Acp, commands: u32, messages: u32) -> HRESULT {
    if commands == 0 {
        return E_INVALIDARG;
    }
    let mut state = state(this);
    state.connected = true;
    state.capacity = messages as usize;
    S_OK
}

extern "system" fn disconnect(this: *mut Acp) -> HRESULT {
    let mut state = state(this);
    if !state.connected {
        return E_FAIL;
    }
    state.post(DISCONNECTED, &[]);
    state.connected = false;
    S_OK
}

fn write_notification(notification: u32) -> bool {
    if notification == 0 || !notification.is_multiple_of(4) {
        return false;
    }
    let Some(word) = heap_slice(notification, size_of::<u32>()) else {
        return false;
    };
    debug_assert!(word.ptr.cast::<u32>().is_aligned());
    unsafe { &*word.ptr.cast::<AtomicU32>() }.store(1, Ordering::Release);
    true
}

extern "system" fn submit(
    this: *mut Acp,
    command: u32,
    id: u64,
    _frame: u32,
    data: *const c_void,
    notification: u32,
) -> HRESULT {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if command < 64 {
        let bit = 1u64 << command;
        if SEEN.load(Ordering::Relaxed) & bit == 0 && SEEN.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
            tracing::info!(command, "first coprocessor command of this kind");
        }
    }
    let mut state = state(this);
    let word = |at: usize| -> Option<u32> {
        (!data.is_null()).then(|| unsafe { data.cast::<u32>().add(at).read_unaligned() })
    };
    match command {
        REGISTER_MESSAGES => state.mask |= word(0).unwrap_or(0),
        UNREGISTER_MESSAGES => state.mask &= !word(0).unwrap_or(0),
        LOAD_FLOWGRAPH => {
            let flowgraph = word(1).unwrap_or(0);
            if should_report_flowgraph(&mut lock(&SEEN_FLOWGRAPHS), flowgraph) {
                tracing::warn!(
                    flowgraph,
                    "audio flowgraph acknowledged without processing (SHAPE graph execution is not emulated)"
                );
            }
            state.post(FLOWGRAPH_COMPLETED, &flowgraph.to_le_bytes());
        }
        _ if xma_command(command, word) => {}
        _ => {}
    }
    if id != 0 {
        let mut done = [0u8; 16];
        done[..4].copy_from_slice(&command.to_le_bytes());
        done[4..12].copy_from_slice(&id.to_le_bytes());
        done[12..].copy_from_slice(&state.frame().to_le_bytes());
        state.post(COMMAND_COMPLETED, &done);
    }
    write_notification(notification);
    S_OK
}

extern "system" fn pop_message(this: *mut Acp, out: *mut Message) -> bool {
    let Some(message) = state(this).messages.pop_front() else {
        return false;
    };
    if !out.is_null() {
        unsafe { out.write_unaligned(message) };
    }
    true
}

extern "system" fn message_count(this: *mut Acp) -> u32 {
    state(this).messages.len() as u32
}

extern "system" fn release(this: *mut Acp) {
    drop(unsafe { Box::from_raw(this) });
}

pub extern "system" fn AcpHalCreate(out: *mut *mut Acp) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let acp = Box::new(Acp {
        vtable: &ACP_METHODS,
        state: Mutex::new(State {
            connected: false,
            mask: 0,
            messages: VecDeque::new(),
            capacity: 0,
            dropped: 0,
            since: Instant::now(),
        }),
    });
    unsafe { out.write(Box::into_raw(acp)) };
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "audio",
        dlls: &["acphal.dll"],
        exports: vec![
            hle_export!(AcpHalAllocateShapeContexts),
            hle_export!(AcpHalReleaseShapeContexts),
            hle_export!(AcpHalCreate),
            hle_export!(ApuAlloc),
            hle_export!(ApuCreateHeap),
            hle_export!(ApuFree),
            hle_export!(ApuHeapGetState),
            hle_export!(ApuIsVirtualAddressValid),
            hle_export!(ApuMapApuAddress),
            hle_export!(ApuMapVirtualAddress),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_range_check_rejects_overflow_and_out_of_bounds() {
        assert!(heap_range_fits(16, 8, 8));
        assert!(heap_range_fits(16, 16, 0));
        assert!(!heap_range_fits(16, 8, 9));
        assert!(!heap_range_fits(16, usize::MAX - 7, 16));
    }

    #[test]
    fn audio_lock_is_off_until_asked() {
        assert!(!env_switch_on_value(None));
        assert!(!env_switch_on_value(Some("")));
        assert!(!env_switch_on_value(Some("0")));
        assert!(!env_switch_on_value(Some(" off ")));
        assert!(!env_switch_on_value(Some("False")));
        assert!(env_switch_on_value(Some("1")));
        assert!(env_switch_on_value(Some("on")));
        assert!(env_switch_on_value(Some("TRUE")));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn console_float_mode_flushes_denormals_on_the_thread() {
        std::thread::spawn(|| {
            console_float_mode();
            let mut csr = 0u32;
            unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack)) };
            assert_eq!(csr & 0x8040, 0x8040, "FTZ and DAZ set (mxcsr {csr:#x})");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_coprocessor_table_has_room_after_its_last_method() {
        let bytes = size_of::<AcpMethods>();
        assert!(bytes >= (6 + 8) * 8, "{bytes} bytes of table");
        let table = std::ptr::from_ref(&ACP_METHODS).cast::<*const ()>();
        let mut seen = Vec::new();
        for index in 6..6 + 8 {
            let entry = unsafe { table.add(index).read() };
            assert!(!entry.is_null(), "entry {index}");
            assert!(!seen.contains(&entry), "entry {index} repeats");
            seen.push(entry);
            type Spare = extern "system" fn(*mut Acp) -> HRESULT;
            let spare: Spare = unsafe { std::mem::transmute(entry) };
            assert_eq!(
                spare(std::ptr::null_mut()),
                crate::modules::xasync::E_NOTIMPL
            );
        }
    }

    #[test]
    fn heap_maps_every_byte_of_a_block() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 0x100, 128, 1), S_OK);
        assert!(apu != 0 && apu.is_multiple_of(128));
        let inner = ptr.cast::<u8>().wrapping_add(0x40).cast_const().cast();
        assert_eq!(ApuMapVirtualAddress(inner), apu + 0x40);
        assert!(ApuIsVirtualAddressValid(ptr, 128));
        assert_eq!(heap_unmap(apu + 4), Some(ptr.cast::<u8>().wrapping_add(4)));
        ApuFree(ptr);
        assert_eq!(ApuMapVirtualAddress(ptr), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 0x100, 6, 1), E_INVALIDARG);
    }

    static CONTEXT_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn heap_reuses_freed_addresses() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut a, mut b, mut c) = (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let (mut apu_a, mut apu_b, mut apu_c) = (0, 0, 0);
        assert_eq!(ApuAlloc(&mut a, &mut apu_a, 0x1000, 0x1000, 1), S_OK);
        assert_eq!(ApuAlloc(&mut b, &mut apu_b, 0x1000, 0x1000, 1), S_OK);
        ApuFree(a);
        assert_eq!(ApuAlloc(&mut c, &mut apu_c, 0x800, 0x800, 1), S_OK);
        assert!(
            lock(&HEAP)
                .free
                .iter()
                .any(|(&s, &e)| s <= apu_a + 0x800 && apu_a + 0x1000 <= e)
                || apu_c == apu_a
        );
        assert_eq!(
            ApuMapApuAddress(apu_b + 8),
            b.cast::<u8>().wrapping_add(8).cast()
        );
        assert!(ApuMapApuAddress(0).is_null());
        assert_eq!(
            ApuCreateHeap(64 << 20, 0),
            0x8ACA_0001_u32 as i32,
            "too late"
        );
        ApuFree(b);
        ApuFree(c);
    }

    #[test]
    fn heap_state_counts_each_heap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut ptr = std::ptr::null_mut();
        assert_eq!(ApuAlloc(&mut ptr, std::ptr::null_mut(), 100, 64, 2), S_OK);
        let mut state = ApuHeapState::default();
        assert_eq!(ApuHeapGetState(&mut state, 2), S_OK);
        assert!(state.allocations >= 1 && state.bytes_allocated >= 100, "{state:?}");
        assert_eq!(ApuHeapGetState(&mut state, 3), E_INVALIDARG);
        assert_eq!(ApuHeapGetState(std::ptr::null_mut(), 1), E_INVALIDARG);
        assert_eq!(size_of::<ApuHeapState>(), 20);
        ApuFree(ptr);
    }

    fn silent_stream() -> Vec<u8> {
        silent_packets(0, 3)
    }

    fn silent_packets(first_frame_bit: usize, frames: usize) -> Vec<u8> {
        let mut data = vec![0xffu8; 2 * xma::PACKET_BYTES];
        let mut put = |at: usize, value: u32, width: usize| {
            for i in 0..width {
                let (p, bit) = (at + i, (value >> (width - 1 - i)) & 1);
                data[p / 8] = (data[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
            }
        };
        for packet in 0..2 {
            let base = packet * xma::PACKET_BYTES * 8;
            put(base, (frames as u32) << 26 | (first_frame_bit as u32) << 11, 32);
            for frame in 0..frames {
                let at = base + 32 + first_frame_bit + frame * 31;
                put(at, 31, 15);
                put(at + 15, 0b10, 2);
                put(at + 17, 0, 8 + 1 + 3 + 2);
            }
        }
        data
    }

    fn observed_context(index: u32) -> ContextWords {
        let xma = xma();
        let ring = lock(&xma.slots[index as usize].ring);
        xma.context(index).unwrap().snapshot(&ring)
    }

    fn set_context_field(index: u32, word: usize, shift: u32, bits: u32, value: u32) {
        let xma = xma();
        let _ring = lock(&xma.slots[index as usize].ring);
        xma.context(index).unwrap().set_field(word, shift, bits, value);
    }

    #[test]
    fn xma_decode_and_mixer_reads_share_context_safely() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 16];
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, 4 * BLOCK_BYTES as u32, 256, 2), S_OK);
        let mut voice = queued_voice(0);
        voice.ended = false;
        let state = std::sync::Arc::new(Xma {
            array: words.as_mut_ptr() as usize,
            slots: vec![Slot {
                voice: Mutex::new(Some(voice)),
                ring: Mutex::new(Taken::default()),
            }],
            states: vec![AtomicU8::new(SLOT_ACTIVE)],
        });
        let context = state.context(0).unwrap();
        context.set(0, 2 | 20 << 12 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, 63);
        context.set(5, input_apu);
        context.set(7, output_apu);
        let start = std::sync::Arc::new(std::sync::Barrier::new(2));
        let decoder = state.clone();
        let decoder_start = start.clone();
        let worker = std::thread::spawn(move || {
            decoder_start.wait();
            let mut busy = Vec::new();
            for _ in 0..1000 {
                decoder.pump(&mut busy);
                #[cfg(feature = "diagnostics")]
                voice_log(&decoder);
                std::thread::yield_now();
            }
        });
        start.wait();
        for _ in 0..1000 {
            state.advance_read(0, 1);
            std::thread::yield_now();
        }
        worker.join().unwrap();
        assert_eq!(lock(&state.slots[0].ring).blocks, 1000);
        assert!(lock(&state.slots[0].voice).as_ref().unwrap().trace.frames > 0);
        ApuFree(input);
        ApuFree(output);
    }

    #[test]
    fn a_used_decoder_starts_as_a_new_one() {
        let mut used = Box::new(xma::Decoder::new(2, 32_000));
        assert!(used.resume(&xma::Carry { block_len: [128, 256], samples: vec![0.25; xma::FRAME_SAMPLES] }));
        assert_ne!(used.carry(), xma::Decoder::new(2, 32_000).carry());
        {
            let mut pool = lock(&BUFFERS);
            pool.room = pool.room.max(4);
        }
        give_decoder(used);
        for (channels, rate) in [(1, 48_000), (2, 24_000), (2, 48_000)] {
            let mut got = take_decoder(channels, rate);
            let mut new = xma::Decoder::new(channels, rate);
            assert_eq!((got.channels(), got.carry()), (new.channels(), new.carry()));
            for seed in 0..40u32 {
                let data: Vec<u8> = (0..300u32).map(|i| (i.wrapping_mul(seed * 2 + 77) >> 3) as u8).collect();
                let (mut a, mut b) = (Vec::new(), Vec::new());
                let (x, y) = (got.decode(&data, 2400, &mut a), new.decode(&data, 2400, &mut b));
                assert_eq!((x.is_ok(), &a), (y.is_ok(), &b));
            }
            assert_eq!(got.carry(), new.carry());
            give_decoder(got);
        }
        println!("a voice is {} bytes, a slot {}, a decoder {}", size_of::<Voice>(), size_of::<Slot>(), size_of::<xma::Decoder>());
    }

    #[test]
    fn disabled_voice_buffers_return_cleared_and_are_reused() {
        let _serial = lock(&CONTEXT_TESTS);
        {
            let mut pool = lock(&BUFFERS);
            pool.room = 1;
            pool.spare.clear();
        }
        let (mut pcm, mut scratch, mut frame) = take_voice_buffers();
        pcm.extend([1i16, 2, 3]);
        scratch.extend([4i16, 5]);
        frame.extend([6u8, 7]);
        give_voice_buffers(pcm, scratch, frame);
        assert_eq!(lock(&BUFFERS).spare.len(), 1);
        let (pcm, scratch, frame) = take_voice_buffers();
        assert!(pcm.is_empty() && scratch.is_empty() && frame.is_empty());
        assert!(pcm.capacity() >= xma::FRAME_SAMPLES * 2);
        assert!(scratch.capacity() >= xma::FRAME_SAMPLES * 2);
        assert!(frame.capacity() >= xma::PACKET_BYTES);
        let mut pool = lock(&BUFFERS);
        pool.room = 0;
        pool.spare.clear();
    }

    #[test]
    fn xma_snapshot_keeps_format_and_merges_only_changed_fields() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 16];
        let state = Xma { array: words.as_mut_ptr() as usize, slots: vec![Slot::default()], states: vec![AtomicU8::new(SLOT_INACTIVE)] };
        let context = state.context(0).unwrap();
        context.set(0, 2 | 1 << 20 | 4 << 22 | 3 << 27);
        context.set(1, 3 | 2 << 12 | 5 << 17 | 2 << 24 | 3 << 27 | 1 << 29);
        let mut decoding = DecoderContext::new(context, &state.slots[0].ring);
        state.advance_read(0, 1);
        {
            let _ring = lock(&state.slots[0].ring);
            context.set_field(0, 0, 12, 9);
            context.set_field(0, 27, 5, 2);
        }
        decoding.set_field(0, 20, 1, 0);
        let live = context.snapshot(&lock(&state.slots[0].ring));
        assert_eq!(decoding.channels(), 2);
        assert_eq!(decoding.rate(), 48_000);
        assert_eq!(decoding.field(1, 0, 12), 3);
        assert_eq!(decoding.field(1, 12, 2), 2);
        assert_eq!(decoding.field(1, 17, 3), 5);
        assert_eq!(decoding.field(1, 24, 3), 2);
        assert_eq!(decoding.field(1, 31, 1), 0, "format reads use the private snapshot");
        assert_eq!(live.field(1, 31, 1), 1, "the mixer's update survives");
        assert_eq!(live.field(9, 0, 5), 1);
        assert_eq!(live.field(0, 20, 1), 0, "decoder change was applied");
        assert_eq!(live.field(0, 0, 12), 9, "unrelated live fields were not overwritten");
        assert_eq!(live.field(0, 27, 5), 2);
    }

    #[test]
    fn xma_publication_uses_the_live_read_position() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 16];
        let state = Xma { array: words.as_mut_ptr() as usize, slots: vec![Slot::default()], states: vec![AtomicU8::new(SLOT_INACTIVE)] };
        let context = state.context(0).unwrap();
        context.set(0, 4 << 22 | 3 << 27);
        context.set(1, 1 << 31);
        let ring = &state.slots[0].ring;
        let decoding = DecoderContext::new(context, ring);
        assert_eq!(decoding.field(9, 0, 5), 0);
        state.advance_read(0, 1);
        publish(context, 4, 0, ring);
        let live = context.snapshot(&lock(ring));
        assert_eq!(live.field(0, 27, 5), 0);
        assert_eq!(live.field(9, 0, 5), 1);
        assert_eq!(live.field(1, 31, 1), 1, "do not lose the mixer's freed space");
        state.advance_read(0, 3);
        publish(context, 4, 0, ring);
        assert_eq!(context.snapshot(&lock(ring)).field(1, 31, 1), 0);
    }

    #[test]
    fn xma_read_commands_do_not_wait_for_decoder_state() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 16];
        let state = std::sync::Arc::new(Xma {
            array: words.as_mut_ptr() as usize,
            slots: vec![Slot::default()],
            states: vec![AtomicU8::new(SLOT_INACTIVE)],
        });
        let context = state.context(0).unwrap();
        context.set(0, 4 << 22);
        let decoding = lock(&state.slots[0].voice);
        let reader = state.clone();
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            reader.advance_read(0, 1);
            done.send(()).unwrap();
        });
        let completed = finished.recv_timeout(std::time::Duration::from_secs(5)).is_ok();
        drop(decoding);
        worker.join().unwrap();
        assert!(completed, "the mixer waited for the decoder's voice lock");
        assert_eq!(context.field(9, 0, 5), 1);
        assert_eq!(context.field(1, 31, 1), 1);
        assert_eq!(lock(&state.slots[0].ring).blocks, 1);
    }

    fn queued_voice(blocks: usize) -> Voice {
        Voice {
            decoder: None,
            pcm: std::iter::repeat_n(0, blocks * SAMPLES_PER_BLOCK).collect(),
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: true,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        }
    }

    #[test]
    fn xma_visits_the_next_voice_before_refilling_the_first() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 32];
        let state = std::sync::Arc::new(Xma {
            array: words.as_mut_ptr() as usize,
            slots: (0..2).map(|_| Slot {
                voice: Mutex::new(Some(queued_voice(4))),
                ring: Mutex::new(Taken::default()),
            }).collect(),
            states: (0..2).map(|_| AtomicU8::new(SLOT_ACTIVE)).collect(),
        });
        let mut outputs = Vec::new();
        for i in 0..2 {
            let (mut output, mut apu) = (std::ptr::null_mut(), 0);
            assert_eq!(ApuAlloc(&mut output, &mut apu, 4 * BLOCK_BYTES as u32, 256, 2), S_OK);
            outputs.push(output);
            let context = state.context(i).unwrap();
            context.set(0, 4 << 22);
            context.set(1, 1 << 31);
            context.set(7, apu);
        }
        let second = lock(&state.slots[1].voice);
        let decoder = state.clone();
        let worker = std::thread::spawn(move || decoder.pump(&mut Vec::new()));
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let first = loop {
            let produced = state.slots[0].voice.try_lock().ok()
                .and_then(|v| v.as_ref().map(|v| v.trace.produced));
            if produced.is_some_and(|n| n > 0) || Instant::now() >= deadline {
                break produced;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        drop(second);
        worker.join().unwrap();
        outputs.into_iter().for_each(|p| ApuFree(p));
        assert_eq!(first, Some(SAMPLES_PER_BLOCK), "one voice filled before the next got a turn");
    }

    #[test]
    fn xma_read_blocks_past_the_ring_end_wrap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x400) };

        context.set(0, 2 | 255 << 12 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, (xma::PACKET_BYTES * 8 + 32 + 2 * 31) as u32);
        context.set(5, input_apu);
        context.set(7, output_apu);
        context.set(9, 6);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        let (done, passed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma().pump(&mut Vec::new());
            let _ = done.send(());
        });
        let five = std::time::Duration::from_secs(5);
        let wait = || passed.recv_timeout(five).is_ok();
        let ended = wait();
        if !ended {
            set_context_field(1, 1, 31, 1, 0);
            assert!(wait(), "the XMA pass did not end on a full ring either");
        }
        let words = observed_context(1);
        let (write, writable) = (words.field(0, 27, 5), words.field(1, 31, 1));
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x400) }.to_vec();

        submit(DISABLE_XMA, &[1]);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ended, "the XMA pass never ended");
        assert_eq!((write, writable), (2, 0));
        assert!(ring[..0x200].iter().all(|&b| b == 0));
        assert!(ring[0x200..].iter().all(|&b| b == 0x55));
    }

    #[test]
    fn xma_write_blocks_past_the_ring_end_wrap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x800, 0x100, 2),
            S_OK
        );
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x800) };

        context.set(0, 2 | 255 << 12 | 1 << 20 | 4 << 22 | 6 << 27);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, (xma::PACKET_BYTES * 8 + 32 + 2 * 31) as u32);
        context.set(5, input_apu);
        context.set(7, output_apu);
        context.set(9, 1);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        let (done, passed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma().pump(&mut Vec::new());
            let _ = done.send(());
        });
        let five = std::time::Duration::from_secs(5);
        let wait = || passed.recv_timeout(five).is_ok();
        let ended = wait();
        if !ended {
            set_context_field(1, 1, 31, 1, 0);
            assert!(wait(), "the XMA pass did not end on a full ring either");
        }
        let words = observed_context(1);
        let (write, writable) = (words.field(0, 27, 5), words.field(1, 31, 1));
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x800) }.to_vec();

        submit(DISABLE_XMA, &[1]);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ended, "the XMA pass never ended");
        assert_eq!((write, writable), (1, 0));
        assert!(ring[0x400..].iter().all(|&b| b == 0x55), "written past the ring");
        let block = |n: usize| &ring[n * 0x100..(n + 1) * 0x100];
        assert!([0, 2, 3].iter().all(|&n| block(n).iter().all(|&b| b == 0)));
        assert!(block(1).iter().all(|&b| b == 0x55));
    }

    #[test]
    fn xma_contexts_decode_into_their_output_rings() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));

        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x400) };

        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(7, output_apu);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        xma().pump(&mut Vec::new());
        assert_eq!(observed_context(1).field(0, 27, 5), 0);
        assert_eq!(observed_context(1).field(1, 31, 1), 0);
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x400) };
        assert!(ring.iter().all(|&b| b == 0));

        for _ in 0..20 {
            submit(ADVANCE_XMA_READ, &[1, 4]);
            xma().pump(&mut Vec::new());
            let words = observed_context(1);
            if words.field(2, 31, 1) == 1 && words.field(1, 31, 1) == 1 {
                break;
            }
        }
        let produced = |x: &Xma| lock(&x.slots[1].voice).as_ref().map(|v| v.trace.produced);
        assert_eq!(produced(&xma()), Some(26 * SAMPLES_PER_BLOCK));
        assert_eq!(observed_context(1).field(0, 20, 2), 0, "input used up");
        assert_eq!(observed_context(1).field(2, 26, 5), INPUT_INVALID);

        set_context_field(1, 9, 0, 5, 3);
        submit(ADVANCE_XMA_READ, &[1, u32::MAX]);
        assert_eq!(observed_context(1).field(9, 0, 5), 2);

        {
            let state = xma();
            let _ring = lock(&state.slots[1].ring);
            context.set(6, input_apu);
            context.set_field(1, 0, 12, 2);
            context.set_field(0, 21, 1, 1);
        }
        xma().pump(&mut Vec::new());
        assert!(produced(&xma()).unwrap() > 26 * SAMPLES_PER_BLOCK);
        let words = observed_context(1);
        assert_eq!(words.field(4, 31, 1), 1, "switched to the refilled input");
        assert_eq!(words.field(2, 26, 6), 0, "input exhaustion flags cleared");

        submit(DISABLE_XMA, &[1]);
        assert_eq!(produced(&xma()), None);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }

    #[test]
    fn consecutive_contexts_go_on_through_the_overlap_buffer() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut overlap, mut overlap_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut overlap, &mut overlap_apu, 0x100, 0x80, 2), S_OK);
        unsafe { overlap.cast::<u8>().write_bytes(0x55, 0x100) };

        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(8, overlap_apu);
        let mut voice = Voice {
            decoder: None,
            pcm: VecDeque::new(),
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: false,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        let mut decoding = DecoderContext::new(context, &ring);
        for _ in 0..32 {
            if !decode(&mut decoding, &mut voice) || voice.ended {
                break;
            }
        }
        assert!(voice.ended);
        assert_eq!(voice.pcm.len(), 6 * xma::FRAME_SAMPLES);
        let kept = unsafe { std::slice::from_raw_parts(overlap.cast::<u8>(), 0x100) }.to_vec();
        assert_eq!((&kept[..4], kept[4]), (&CARRY_TAG[..], 1));
        assert!(kept[CARRY_MARK_BYTES..].iter().all(|&b| b == 0x55), "written past the marker");

        let mut next = [0u32; 16];
        let following = Context(next.as_mut_ptr());
        following.set(1, 3 << 27);
        following.set(8, overlap_apu);
        let following = following.snapshot(&lock(&ring));
        assert!(resume_carry(following, 1, following.rate()).is_some());
        assert!(resume_carry(following, 1, following.rate()).is_none(), "gone on from once");
        assert!(save_carry(decoding.words, voice.decoder.as_ref().unwrap()));
        assert!(resume_carry(following, 2, 48_000).is_none());

        let (mut copy, mut copy_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut copy, &mut copy_apu, 0x100, 0x80, 2), S_OK);
        unsafe { std::ptr::copy_nonoverlapping(overlap.cast::<u8>(), copy.cast::<u8>(), 0x100) };
        let following = overlap_context(copy_apu);
        assert!(resume_carry(following, 1, following.rate()).is_some(), "went on from the copy");
        ApuFree(input);
        ApuFree(overlap);
        ApuFree(copy);
    }

    fn overlap_context(apu: u32) -> ContextWords {
        let mut words = [0u32; 16];
        words[1] = 3 << 27;
        words[8] = apu;
        ContextWords(words)
    }

    #[test]
    fn the_oldest_carry_is_dropped_and_its_marker_fails_closed() {
        let _serial = lock(&CONTEXT_TESTS);
        let decoder = xma::Decoder::new(1, 48_000);
        let (mut a, mut a_apu) = (std::ptr::null_mut(), 0);
        let (mut b, mut b_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut a, &mut a_apu, 0x100, 0x80, 2), S_OK);
        assert_eq!(ApuAlloc(&mut b, &mut b_apu, 0x100, 0x80, 2), S_OK);
        lock(&CARRIES).kept.clear();
        let (context_a, context_b) = (overlap_context(a_apu), overlap_context(b_apu));

        assert!(save_carry(context_a, &decoder));
        for _ in 0..CARRIES_KEPT {
            unsafe { b.cast::<u8>().write_bytes(0, CARRY_MARK_BYTES) };
            assert!(save_carry(context_b, &decoder));
        }
        assert_eq!(lock(&CARRIES).kept.len(), CARRIES_KEPT);

        let kept_before = lock(&CARRIES).kept.len();
        assert!(resume_carry(context_a, 1, 48_000).is_none(), "dropped");
        let tag = unsafe { std::slice::from_raw_parts(a.cast::<u8>(), 4) };
        assert_eq!(tag, [0; 4], "the stale marker is cleared");
        assert_eq!(
            lock(&CARRIES).kept.len(),
            kept_before,
            "no other carry taken"
        );
        assert!(resume_carry(context_a, 1, 48_000).is_none());

        assert!(resume_carry(context_b, 1, 48_000).is_some());
        assert!(resume_carry(context_b, 1, 48_000).is_none());
        lock(&CARRIES).kept.clear();
        ApuFree(a);
        ApuFree(b);
    }

    #[test]
    fn releasing_the_contexts_drops_the_carries() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 1, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let (mut buffer, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut buffer, &mut apu, 0x100, 0x80, 2), S_OK);
        let context = overlap_context(apu);
        assert!(save_carry(context, &xma::Decoder::new(1, 48_000)));
        assert!(!lock(&CARRIES).kept.is_empty());

        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(lock(&CARRIES).kept.is_empty());
        assert!(resume_carry(context, 1, 48_000).is_none());
        ApuFree(buffer);
    }

    #[test]
    fn a_loop_skips_subframes_of_its_first_frame() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };

        let (first, second, third) = (32, 63, 94);
        let (end_subframe, skip_subframes) = (1, 2);
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(0, 2 | 1 << 12 | 1 << 20 | 4 << 22);
        context.set(
            1,
            1 << 31 | 3 << 27 | end_subframe << 12 | skip_subframes << 17,
        );
        context.set(2, first);
        context.set(3, first);
        context.set(4, second);
        context.set(5, input_apu);
        let mut voice = Voice {
            decoder: None,
            pcm: VecDeque::new(),
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: false,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        let mut decoding = DecoderContext::new(context, &ring);
        let mut step = |expect_next: u32| {
            let before = voice.pcm.len();
            assert!(decode(&mut decoding, &mut voice));
            assert_eq!(context.field(2, 0, 26), expect_next);
            voice.pcm.len() - before
        };
        let subframe = xma::SUBFRAME_SAMPLES;
        assert_eq!(step(second), 4 * subframe);
        assert_eq!(step(first), 2 * subframe, "the loop's last frame");
        assert_eq!(context.field(0, 12, 8), 0, "one loop, taken");
        assert_eq!(step(second), 2 * subframe, "the loop's first frame");
        assert_eq!(step(third), 4 * subframe);
        ApuFree(input);
    }

    #[test]
    fn a_refill_of_the_same_allocation_does_not_reuse_the_frame_cursor() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };

        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27 | 2);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(6, input_apu);
        let mut voice = Voice {
            decoder: None,
            pcm: VecDeque::new(),
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: false,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        };
        let ring = Mutex::new(Taken::default());

        assert!(decode(&mut DecoderContext::new(context, &ring), &mut voice));
        assert_eq!(context.field(2, 0, 26), 63);
        assert_ne!(voice.frame_cursor, xma::PacketCursor::default());

        let refill = silent_packets(31, 2);
        unsafe { std::ptr::copy_nonoverlapping(refill.as_ptr(), input.cast(), refill.len()) };
        context.set_field(0, 20, 2, 0b10);
        let expected = xma::read_frame(&refill, 63).unwrap();
        assert_eq!(expected.next, Some(94), "frame 0 of 2: the next one is in this packet");

        assert!(decode(&mut DecoderContext::new(context, &ring), &mut voice));
        assert_eq!(context.field(4, 31, 1), 1, "swapped to input 1");
        assert_eq!(Some(context.field(2, 0, 26) as usize), expected.next);
        ApuFree(input);
    }

    #[test]
    fn each_unprocessed_audio_flowgraph_is_reported_once() {
        let mut seen = BTreeSet::new();
        assert!(should_report_flowgraph(&mut seen, 0x1234));
        assert!(!should_report_flowgraph(&mut seen, 0x1234));
        assert!(should_report_flowgraph(&mut seen, 0x5678));
    }

    #[test]
    fn full_message_queues_count_drops() {
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 16, 2), S_OK);
        let mask = COMMAND_COMPLETED;
        assert_eq!(
            (m.submit)(
                acp,
                REGISTER_MESSAGES,
                0,
                u32::MAX,
                (&raw const mask).cast(),
                0
            ),
            S_OK
        );
        for id in 1..=4 {
            assert_eq!((m.submit)(acp, 12, id, u32::MAX, std::ptr::null(), 0), S_OK);
        }
        assert_eq!((m.message_count)(acp), 2);
        let mut message = Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        };
        assert!((m.pop_message)(acp, &mut message) && (m.pop_message)(acp, &mut message));
        assert_eq!((m.submit)(acp, 12, 5, u32::MAX, std::ptr::null(), 0), S_OK);
        assert!((m.pop_message)(acp, &mut message));
        let dropped = message.dropped;
        assert_eq!(dropped, 2);
        (m.release)(acp);
    }

    #[test]
    fn serial_and_two_worker_partitions_produce_identical_output() {
        let _serial = lock(&CONTEXT_TESTS);
        const SLOTS: usize = 6;
        const ROUNDS: usize = 60;
        let stream = silent_stream();

        let make_state = || -> (Xma, Vec<u32>, Vec<(*mut std::ffi::c_void, *mut std::ffi::c_void, u32)>) {
            let mut words = vec![0u32; SLOTS * 16];
            let mut slots = Vec::with_capacity(SLOTS);
            let mut bufs = Vec::with_capacity(SLOTS);
            for i in 0..SLOTS {
                let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
                let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
                assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
                assert_eq!(ApuAlloc(&mut output, &mut output_apu, 0x4000, 0x800, 1), S_OK);
                unsafe {
                    std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len());
                    output.cast::<u8>().write_bytes(0, 0x4000);
                }
                let mut voice = queued_voice(0);
                voice.pcm = (0..(ROUNDS + 4) * SAMPLES_PER_BLOCK)
                    .map(|k| (((i as i32 + 1) * 977 + (k as i32) * 31) & 0x7fff) as i16)
                    .collect();
                voice.ended = false;
                slots.push(Slot {
                    voice: Mutex::new(Some(voice)),
                    ring: Mutex::new(Taken::default()),
                });
                bufs.push((input, output, output_apu));
                let ctx = Context(unsafe { words.as_mut_ptr().add(i * 16) });
                ctx.set(0, 2 | 20 << 12 | 1 << 20 | 4 << 22);
                ctx.set(1, 1 << 31 | 3 << 27);
                ctx.set(2, 32);
                ctx.set(3, 32);
                ctx.set(4, 63);
                ctx.set(5, input_apu);
                ctx.set(7, output_apu);
            }
            let xma = Xma {
                array: words.as_mut_ptr() as usize,
                states: slots.iter().map(|_| AtomicU8::new(SLOT_ACTIVE)).collect(),
                slots,
            };
            (xma, words, bufs)
        };

        let (serial_xma, _serial_words, serial_bufs) = make_state();
        let (par_xma, _par_words, par_bufs) = make_state();

        assert!(!serial_xma.advance_read_no_wake(SLOTS as u32, 1));
        let mut busy = Vec::new();
        let par_xma = std::sync::Arc::new(par_xma);
        let step_in = std::sync::Arc::new(std::sync::Barrier::new(3));
        let step_out = std::sync::Arc::new(std::sync::Barrier::new(3));
        let p0 = par_xma.clone();
        let (in0, out0) = (step_in.clone(), step_out.clone());
        let w0 = std::thread::spawn(move || {
            let mut b0 = Vec::new();
            for _ in 0..ROUNDS {
                in0.wait();
                p0.pump_partition(&mut b0, 0, 2);
                out0.wait();
            }
        });
        let p1 = par_xma.clone();
        let (in1, out1) = (step_in.clone(), step_out.clone());
        let w1 = std::thread::spawn(move || {
            let mut b1 = Vec::new();
            for _ in 0..ROUNDS {
                in1.wait();
                p1.pump_partition(&mut b1, 1, 2);
                out1.wait();
            }
        });
        let mut mismatch = None;
        for round in 0..ROUNDS {
            for slot in 0..SLOTS as u32 {
                assert!(serial_xma.advance_read_no_wake(slot, 1));
                assert!(par_xma.advance_read_no_wake(slot, 1));
            }
            serial_xma.pump_partition(&mut busy, 0, 1);
            step_in.wait();
            step_out.wait();
            for i in 0..SLOTS {
                let (serial, parallel) = unsafe {
                    (
                        std::slice::from_raw_parts(serial_bufs[i].1.cast::<u8>(), 4 * 256),
                        std::slice::from_raw_parts(par_bufs[i].1.cast::<u8>(), 4 * 256),
                    )
                };
                if serial != parallel {
                    mismatch.get_or_insert((round, i));
                }
            }
        }
        w0.join().unwrap();
        w1.join().unwrap();
        assert_eq!(mismatch, None, "first PCM mismatch (round, slot)");

        let mut prev_pcm: Option<Vec<u8>> = None;
        for i in 0..SLOTS {
            let s_blocks = lock(&serial_xma.slots[i].ring).blocks;
            let p_blocks = lock(&par_xma.slots[i].ring).blocks;
            assert_eq!(p_blocks, s_blocks, "slot {i} block count mismatch");
            let s_pcm = unsafe { std::slice::from_raw_parts(serial_bufs[i].1.cast::<u8>(), 0x4000) };
            let p_pcm = unsafe { std::slice::from_raw_parts(par_bufs[i].1.cast::<u8>(), 0x4000) };
            assert!(s_pcm.iter().any(|&b| b != 0), "slot {i} produced all-zero PCM");
            if let Some(prev) = &prev_pcm {
                assert_ne!(s_pcm, prev.as_slice(), "slots must have distinguishable PCM output");
            }
            prev_pcm = Some(s_pcm.to_vec());
            assert_eq!(p_pcm, s_pcm, "slot {i} PCM output mismatch between serial and 2-worker");
            ApuFree(serial_bufs[i].0);
            ApuFree(serial_bufs[i].1);
            ApuFree(par_bufs[i].0);
            ApuFree(par_bufs[i].1);
        }
    }

    #[test]
    fn startup_as_fmod_does_it() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0x200, 0, 0, 0x400, 0x200, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(size_of::<ShapeContexts>(), 0x60);
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let arrays = request.arrays;
        assert!(!arrays[0].is_null() && !arrays[3].is_null() && !arrays[4].is_null());
        assert!(arrays[1].is_null());
        unsafe { arrays[0].cast::<u8>().write_bytes(0, 0x200 << 5) };

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x804, 0x804), S_OK);
        let mask = 0xfe_u32;
        let data = (&raw const mask).cast();
        assert_eq!(
            (m.submit)(acp, REGISTER_MESSAGES, 1, u32::MAX, data, 0),
            S_OK
        );
        let mut message = Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        };
        assert!((m.pop_message)(acp, &mut message));
        let (kind, dropped) = (message.kind, message.dropped);
        assert_eq!((kind, dropped), (COMMAND_COMPLETED, 0));
        assert_eq!(
            u64::from_le_bytes(message.data[4..12].try_into().unwrap()),
            1
        );
        assert!(!(m.pop_message)(acp, &mut message));
        assert_eq!((m.disconnect)(acp), S_OK);
        assert_eq!((m.message_count)(acp), 1, "disconnected");
        (m.release)(acp);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }

    #[test]
    fn step_copies_wrapped_pcm_ring_via_as_slices() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2), S_OK);

        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(0, 2 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(7, output_apu);
        context.set(9, 1);

        let mut pcm = VecDeque::with_capacity(SAMPLES_PER_BLOCK + 16);
        let cap = pcm.capacity();
        let keep_first = 16usize;
        let pop_count = cap - 32;
        for _ in 0..pop_count {
            pcm.push_back(0);
        }
        for i in 0..keep_first as i16 {
            pcm.push_back((i - 64) * 10);
        }
        for _ in 0..pop_count {
            pcm.pop_front();
        }
        for i in keep_first as i16..SAMPLES_PER_BLOCK as i16 {
            pcm.push_back((i - 64) * 10);
        }
        let (s0, s1) = pcm.as_slices();
        assert!(!s0.is_empty() && !s1.is_empty(), "expected wrapped VecDeque slices");

        let mut voice = Voice {
            decoder: None,
            pcm,
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: true,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        assert!(step(context, &mut voice, &ring));
        assert!(voice.pcm.is_empty());
        assert_eq!(voice.trace.peak, 640);
        let written = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), BLOCK_BYTES) };
        for (i, chunk) in written.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(i16::from_le_bytes(*chunk), (i as i16 - 64) * 10);
        }
        ApuFree(output);
    }

    #[test]
    fn a_decoder_thread_that_does_not_start_is_not_the_caller() {
        let failed: std::io::Result<std::thread::JoinHandle<()>> =
            Err(std::io::Error::other("injected spawn failure"));
        assert!(decoder_thread(failed).is_none());
        let handle = std::thread::Builder::new().spawn(|| {}).unwrap();
        let id = handle.thread().id();
        let started = decoder_thread(Ok(handle)).expect("a started thread is the decoder");
        assert_eq!(started.id(), id);
        assert_ne!(started.id(), std::thread::current().id());
    }

    #[test]
    fn step_output_address_rejects_u32_overflow_wraparound() {
        assert_eq!(step_output_address(0x1_0000, 0), Some(0x1_0000));
        assert_eq!(
            step_output_address(0x1_0000, 3),
            Some(0x1_0000 + 3 * BLOCK_BYTES as u32)
        );
        assert_eq!(step_output_address(0xFFFF_FE00, 2), None);
        assert_eq!(step_output_address(0xFFFF_FF00, 1), None);

        let _serial = lock(&CONTEXT_TESTS);
        let (mut base_ptr, mut base_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut base_ptr, &mut base_apu, 0x200, 256, 1), S_OK);
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(0, (2 << 22) | (1 << 27));
        context.set(1, 1 << 31);
        context.set(7, 0xFFFF_FF00);
        context.set(9, 0);

        let mut voice = Voice {
            decoder: None,
            pcm: VecDeque::from(vec![123i16; SAMPLES_PER_BLOCK]),
            scratch: Vec::new(),
            frame_buf: Vec::new(),
            frame_cursor: xma::PacketCursor::default(),
            skip: 0,
            ended: true,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                ended_ms: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        assert!(!step(context, &mut voice, &ring));
        assert_eq!(voice.pcm.len(), SAMPLES_PER_BLOCK);
        assert!(unsafe { std::slice::from_raw_parts(base_ptr.cast::<u8>(), 0x200) }.iter().all(|&b| b == 0));
        ApuFree(base_ptr);
    }

    #[test]
    fn write_notification_rejects_unaligned_and_tail_out_of_bounds() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 10, 16, 1), S_OK);
        let read = |ptr: *mut c_void| -> [u8; 10] {
            let mut buf = [0u8; 10];
            unsafe { std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), buf.as_mut_ptr(), 10) };
            buf
        };

        assert!(!write_notification(0));
        assert!(!write_notification(apu + 1));
        assert_eq!(read(ptr), [0; 10]);
        assert!(!write_notification(apu + 8));
        assert_eq!(read(ptr), [0; 10]);

        assert!(write_notification(apu + 4));
        let bytes = read(ptr);
        assert_eq!(&bytes[..4], &[0, 0, 0, 0]);
        assert_eq!(&bytes[4..8], &1u32.to_le_bytes());
        assert_eq!(&bytes[8..10], &[0, 0]);

        ApuFree(ptr);
        assert!(!write_notification(apu + 4));
    }

    #[test]
    fn retained_heap_slice_survives_concurrent_apu_free() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 512, 16, 1), S_OK);

        let slice = heap_slice(apu, BLOCK_BYTES).expect("live slice inside block");
        let weak = Arc::downgrade(&slice._backing);

        ApuFree(ptr);
        assert_eq!(ApuMapVirtualAddress(ptr), 0);
        assert!(ApuMapApuAddress(apu).is_null());
        assert!(weak.upgrade().is_some());

        let payload = [0x5Au8; BLOCK_BYTES];
        slice.write_at(0, &payload);
        assert_eq!(slice.as_bytes(), &payload);

        drop(slice);
        assert!(weak.upgrade().is_none());
    }
}

#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ShapeContexts, 96, { counts: 0, arrays: 24, apu: 72 });
        assert_layout!(Message, 28, { kind: 0, dropped: 4, usec: 8, data: 12 });
    }
}
