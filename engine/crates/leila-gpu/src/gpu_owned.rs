use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;
use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use crate::memcalls::sys::{PAGE_NOACCESS, VirtualProtect};

use crate::shadow::Shadow;

pub(crate) const BLOCK: usize = 64 << 10;

pub(crate) const MOST_VIEWS: usize = 8;

static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn on() -> bool {
    crate::asked_for!("LEILA_GPU_OWNED") || lazy_back::on()
}

pub(crate) mod lazy_back;

static ACTIVE_COUNT: AtomicUsize = AtomicUsize::new(0);

static LATEST_SUBMITTED_FENCE: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn has_any() -> bool {
    ACTIVE_COUNT.load(Ordering::Acquire) != 0
}

#[inline]
pub(crate) fn note_submitted_fence(value: u64) {
    LATEST_SUBMITTED_FENCE.fetch_max(value, Ordering::Release);
}

struct BlockBits([AtomicPtr<BitsPiece>; BlockBits::PIECES]);

type BitsPiece = [AtomicU64; BlockBits::WORDS];

impl BlockBits {
    const WORDS: usize = 1 << 10;
    const PIECES: usize = 1 << 15;

    const fn new() -> BlockBits {
        BlockBits([const { AtomicPtr::new(std::ptr::null_mut()) }; BlockBits::PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let piece = self.0.get(word / Self::WORDS)?.load(Ordering::Acquire);
        unsafe { piece.as_ref() }
    }

    fn set(&self, block: usize) {
        let word = block / 64;
        let Some(place) = self.0.get(word / Self::WORDS) else {
            return;
        };
        if place.load(Ordering::Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { AtomicU64::new(0) }; Self::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, Ordering::AcqRel, Ordering::Acquire).is_err() {
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        if let Some(piece) = self.piece(word) {
            piece[word % Self::WORDS].fetch_or(1 << (block % 64), Ordering::AcqRel);
        }
    }

    fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            piece[word % Self::WORDS].fetch_and(!(1 << (block % 64)), Ordering::AcqRel);
        }
    }

    fn contains(&self, block: usize) -> bool {
        let word = block / 64;
        self.piece(word).is_some_and(|piece| piece[word % Self::WORDS].load(Ordering::Acquire) & (1 << (block % 64)) != 0)
    }

    fn any(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    if piece[word % Self::WORDS].load(Ordering::Acquire) & mask != 0 {
                        return true;
                    }
                    block = until;
                }
                None => block = (word / Self::WORDS + 1) * Self::WORDS * 64,
            }
        }
        false
    }

    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % Self::WORDS].load(Ordering::Acquire) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }
}

static OWNED_BITS: BlockBits = BlockBits::new();

static DEMOTED_BITS: BlockBits = BlockBits::new();

type FenceSlot = (Mutex<u64>, Condvar);

pub(crate) struct PendingFence {
    state: Arc<FenceSlot>,
}

impl PendingFence {
    pub(crate) fn new() -> PendingFence {
        PendingFence { state: Arc::new((Mutex::new(0), Condvar::new())) }
    }

    pub(crate) fn publish(&self, fence: u64) {
        let (lock, moved) = &*self.state;
        let mut value = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *value == 0 {
            *value = fence.max(1);
            drop(value);
            moved.notify_all();
        }
    }
}

impl Default for PendingFence {
    fn default() -> PendingFence {
        PendingFence::new()
    }
}

impl Drop for PendingFence {
    fn drop(&mut self) {
        let (lock, moved) = &*self.state;
        let mut value = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *value == 0 {
            *value = u64::MAX;
            drop(value);
            moved.notify_all();
        }
    }
}

fn wait_submitted(slot: &FenceSlot) -> Option<u64> {
    let (lock, moved) = slot;
    let mut value = lock.lock().unwrap_or_else(|e| e.into_inner());
    while *value == 0 {
        value = moved.wait(value).unwrap_or_else(|e| e.into_inner());
    }
    let value = *value;
    (value != u64::MAX).then_some(value)
}

struct Entry {
    shadow: Arc<Shadow>,
    shadow_id: u64,
    canonical: usize,
    card_off: usize,
    aliases: Mutex<Vec<(usize, u32)>>,
    fence: Mutex<Arc<FenceSlot>>,
    last_frame: AtomicU64,
    block_lock: Arc<Mutex<()>>,
    gone: AtomicBool,
}

static ENTRIES: Mutex<Vec<(usize, Arc<Entry>)>> = Mutex::new(Vec::new());

fn entries() -> MutexGuard<'static, Vec<(usize, Arc<Entry>)>> {
    ENTRIES.lock().unwrap_or_else(|e| e.into_inner())
}

fn entry_of(block: usize) -> Option<Arc<Entry>> {
    let map = entries();
    map.iter().find(|(b, _)| *b == block).map(|(_, e)| e.clone())
}

pub(crate) fn any_in(first: usize, last: usize) -> bool {
    has_any() && OWNED_BITS.any(first, last)
}

pub(crate) fn any_in_range(from: usize, to: usize) -> bool {
    from < to && any_in(from / BLOCK, to.div_ceil(BLOCK))
}

pub(crate) fn all_owned_by(shadow_id: u64, from: usize, to: usize) -> bool {
    if from >= to || !has_any() {
        return false;
    }
    let (first, last) = (from / BLOCK, to.div_ceil(BLOCK));
    if !OWNED_BITS.all(first, last) {
        return false;
    }
    let map = entries();
    (first..last).all(|b| map.iter().any(|(k, e)| *k == b && e.shadow_id == shadow_id))
}

pub(crate) fn free_gaps(shadow_id: u64, from: usize, to: usize) -> Option<Vec<(usize, usize)>> {
    if from >= to || !has_any() {
        return None;
    }
    let map = entries();
    let mut gaps = Vec::new();
    let mut at = from;
    let mut any = false;
    for block in from / BLOCK..to.div_ceil(BLOCK) {
        if !OWNED_BITS.contains(block) {
            continue;
        }
        if !map.iter().any(|(k, e)| *k == block && e.shadow_id == shadow_id) {
            continue;
        }
        any = true;
        let start = (block * BLOCK).max(from);
        let end = ((block + 1) * BLOCK).min(to);
        if at < start {
            gaps.push((at, start));
        }
        at = at.max(end);
    }
    if !any {
        return None;
    }
    if at < to {
        gaps.push((at, to));
    }
    Some(gaps)
}

struct ReadbackEngine {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    event: HANDLE,
    value: u64,
    staging: ID3D12Resource,
    bytes: *mut u8,
}

unsafe impl Send for ReadbackEngine {}

impl ReadbackEngine {
    fn new(device: &ID3D12Device) -> windows::core::Result<ReadbackEngine> {
        unsafe {
            let mut staging: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: BLOCK as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut staging,
            )?;
            let staging = staging.ok_or_else(windows::core::Error::empty)?;
            let mut bytes: *mut std::ffi::c_void = std::ptr::null_mut();
            staging.Map(0, None, Some(&mut bytes))?;
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.Close()?;
            Ok(ReadbackEngine {
                queue,
                allocator,
                list,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                event: CreateEventW(None, false, false, None)?,
                value: 0,
                staging,
                bytes: bytes.cast(),
            })
        }
    }

    fn copy(&mut self, source: &ID3D12Resource, offset: u64) -> bool {
        let made = (|| -> windows::core::Result<()> {
            unsafe {
                self.allocator.Reset()?;
                self.list.Reset(&self.allocator, None)?;
                self.list.CopyBufferRegion(&self.staging, 0, source, offset, BLOCK as u64);
                self.list.Close()?;
                let lists = [Some(self.list.cast::<ID3D12CommandList>()?)];
                self.queue.ExecuteCommandLists(&lists);
                self.value += 1;
                self.queue.Signal(&self.fence, self.value)?;
                if self.fence.GetCompletedValue() < self.value {
                    self.fence.SetEventOnCompletion(self.value, self.event)?;
                    WaitForSingleObject(self.event, INFINITE);
                }
            }
            Ok(())
        })();
        made.is_ok()
    }
}

static ENGINE: Mutex<Option<ReadbackEngine>> = Mutex::new(None);

static HOST_FENCE: OnceLock<ID3D12Fence> = OnceLock::new();

pub(crate) fn init(device: &ID3D12Device, host_fence: &ID3D12Fence) {
    if !on() {
        return;
    }
    let _ = HOST_FENCE.set(host_fence.clone());
    let mut engine = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    if engine.is_some() {
        return;
    }
    match ReadbackEngine::new(device) {
        Ok(made) => *engine = Some(made),
        Err(e) => tracing::warn!(error = %e, "GPU_OWNED: no dedicated COPY queue for lazy readback; copies stay eager"),
    }
}

fn engine_ready() -> bool {
    ENGINE.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

fn install_veh_once() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        unsafe { AddVectoredExceptionHandler(1, Some(on_fault)) };
    });
}

unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || record.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let at = record.ExceptionInformation[1];
    let block = at / BLOCK;
    if !OWNED_BITS.contains(block) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let write = record.ExceptionInformation[0] == 1;
    STATS[if write { 2 } else { 1 }].fetch_add(1, Ordering::Relaxed);
    lazy_back::faulted(write);
    if materialize_block(block, true, write) {
        EXCEPTION_CONTINUE_EXECUTION
    } else {
        EXCEPTION_CONTINUE_SEARCH
    }
}

fn wait_host(value: u64) {
    let Some(fence) = HOST_FENCE.get() else {
        return;
    };
    unsafe {
        if fence.GetCompletedValue() >= value {
            return;
        }
        let Ok(event) = CreateEventW(None, false, false, None) else {
            return;
        };
        if fence.SetEventOnCompletion(value, event).is_ok() {
            let _ = WaitForSingleObject(event, INFINITE);
        }
        let _ = CloseHandle(event);
    }
}

fn unreserve(aliases: &[(usize, u32)]) {
    for &(view, old) in aliases {
        let mut was = 0u32;
        unsafe { VirtualProtect(view as *const _, BLOCK, old, &mut was) };
    }
}

fn read_back(entry: &Entry, at: usize, was_write: bool, aliases: &[(usize, u32)]) -> bool {
    let mut engine = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let copied = 'read: {
        let Some(engine) = engine.as_mut() else {
            break 'read false;
        };
        if !engine.copy(&entry.shadow.buffer, entry.card_off as u64) {
            break 'read false;
        }
        let bytes = unsafe { std::slice::from_raw_parts(engine.bytes.cast_const(), BLOCK) };
        unreserve(aliases);
        let merged = lazy_back::on() && entry.shadow.merge_from_gpu_owned(at, bytes);
        if !merged {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, BLOCK) };
        }
        if was_write {
            crate::watch::wrote(at, BLOCK);
        }
        if merged {
            entry.shadow.stamp_from_gpu_owned(at, BLOCK);
        } else {
            entry.shadow.sync_from_gpu_owned(at, bytes);
        }
        lazy_back::brought();
        true
    };
    if !copied {
        unreserve(aliases);
    }
    copied
}

fn materialize_block(block: usize, demote: bool, was_write: bool) -> bool {
    let Some(entry) = entry_of(block) else {
        return true;
    };
    let _held = entry.block_lock.lock().unwrap_or_else(|e| e.into_inner());
    if entry.gone.load(Ordering::Acquire) {
        return true;
    }
    let began = std::time::Instant::now();
    let at = entry.canonical * BLOCK;
    let aliases = entry.aliases.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let fence = entry.fence.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut copied = false;
    if let Some(signal) = wait_submitted(&fence) {
        let value = signal.max(LATEST_SUBMITTED_FENCE.load(Ordering::Acquire));
        if value > 0 {
            wait_host(value);
        }
        copied = read_back(&entry, at, was_write, &aliases);
    } else {
        STATS[5].fetch_add(1, Ordering::Relaxed);
        unreserve(&aliases);
    }
    if !copied && !engine_ready() {
        static SAID: Once = Once::new();
        SAID.call_once(|| tracing::warn!("GPU_OWNED: a block came back without a COPY queue; its bytes stay as they were"));
    }
    if demote && lazy_back::on() {
        let views: Vec<usize> = aliases.iter().map(|&(view, _)| view / BLOCK).collect();
        lazy_back::touched(entry.canonical, &views);
        STATS[3].fetch_add(1, Ordering::Relaxed);
    } else if demote && !was_write {
        for &(view, _) in &aliases {
            DEMOTED_BITS.set(view / BLOCK);
        }
        STATS[3].fetch_add(1, Ordering::Relaxed);
    }
    {
        let mut map = entries();
        map.retain(|(_, e)| !Arc::ptr_eq(e, &entry));
    }
    for &(view, _) in &aliases {
        OWNED_BITS.clear(view / BLOCK);
    }
    if !entry.gone.swap(true, Ordering::AcqRel) {
        ACTIVE_COUNT.fetch_sub(1, Ordering::AcqRel);
    }
    STATS[4].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    true
}

pub(crate) fn is_demoted(block: usize) -> bool {
    DEMOTED_BITS.contains(block)
}

pub(crate) fn ensure_cpu_accessible(at: usize, len: usize) {
    if len == 0 || !has_any() {
        return;
    }
    let last = at.saturating_add(len).div_ceil(BLOCK);
    for block in at / BLOCK..last {
        if OWNED_BITS.contains(block) {
            materialize_block(block, true, false);
        }
    }
}

pub(crate) fn ensure_for_shadow(shadow_id: u64, from: usize, to: usize) {
    if from >= to || !has_any() {
        return;
    }
    let last = to.div_ceil(BLOCK);
    for block in from / BLOCK..last {
        if !OWNED_BITS.contains(block) {
            continue;
        }
        let owner = entry_of(block).map(|e| e.shadow_id);
        if owner != Some(shadow_id) {
            materialize_block(block, true, false);
        }
    }
}

pub(crate) fn drop_range(at: usize, len: usize) {
    if len == 0 || !has_any() {
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let mut gone: Vec<Arc<Entry>> = Vec::new();
    {
        let mut map = entries();
        let mut i = 0;
        while i < map.len() {
            if !(first..last).contains(&map[i].0) {
                i += 1;
                continue;
            }
            let entry = map.remove(i).1;
            map.retain(|(_, e)| !Arc::ptr_eq(e, &entry));
            gone.push(entry);
        }
    }
    for entry in gone {
        if !entry.gone.swap(true, Ordering::AcqRel) {
            ACTIVE_COUNT.fetch_sub(1, Ordering::AcqRel);
        }
        for &(view, _) in entry.aliases.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            OWNED_BITS.clear(view / BLOCK);
            DEMOTED_BITS.clear(view / BLOCK);
        }
    }
}

pub(crate) fn sweep_idle(idle_frames: u64) {
    lazy_back::tick();
    if !has_any() {
        return;
    }
    let now = crate::frame::current();
    let still_on = on();
    let blocks: Vec<usize> = {
        let map = entries();
        map.iter()
            .filter(|(_, e)| !still_on || now.saturating_sub(e.last_frame.load(Ordering::Acquire)) >= idle_frames)
            .map(|(b, _)| *b)
            .collect()
    };
    for block in blocks {
        materialize_block(block, false, false);
    }
}

pub(crate) fn arm(items: &[(Arc<Shadow>, usize)], fence: u64) -> Option<PendingFence> {
    if items.is_empty() || fence == 0 || !on() {
        return None;
    }
    install_veh_once();
    let pending = PendingFence::new();
    pending.publish(fence);
    note_submitted_fence(fence);
    let slot = pending.state.clone();
    let frame = crate::frame::current();
    let mut seen: Vec<usize> = Vec::new();
    let mut left = 0;
    for (shadow, address) in items {
        if seen.contains(address) {
            continue;
        }
        seen.push(*address);
        left += u64::from(arm_one(shadow, *address, &slot, frame));
    }
    lazy_back::left(left);
    if !seen.is_empty() {
        STATS[0].fetch_add(seen.len() as u64, Ordering::Relaxed);
        if frame.is_multiple_of(300) {
            tracing::info!(
                blocks = seen.len(),
                active = ACTIVE_COUNT.load(Ordering::Relaxed),
                "GPU_OWNED: blocks left on the card (LEILA_GPU_OWNED=1)"
            );
        }
    }
    Some(pending)
}

fn arm_one(shadow: &Arc<Shadow>, address: usize, slot: &Arc<FenceSlot>, frame: u64) -> bool {
    let block = address / BLOCK;
    if is_demoted(block) || !shadow.block_ready_for_gpu_owned(address, address, address + BLOCK) {
        return false;
    }
    if let Some(entry) = entry_of(block) {
        if entry.shadow_id == shadow.id() {
            let _held = entry.block_lock.lock().unwrap_or_else(|e| e.into_inner());
            if !entry.gone.load(Ordering::Acquire) {
                *entry.fence.lock().unwrap_or_else(|e| e.into_inner()) = slot.clone();
                entry.last_frame.store(frame, Ordering::Release);
                return true;
            }
        } else {
            materialize_block(block, false, false);
        }
    }
    let mut views = crate::inplace::pages_of(address);
    if !views.contains(&address) {
        views.push(address);
    }
    if views.len() > MOST_VIEWS {
        return false;
    }
    let Some(card_off) = shadow.offset_in(address as u64) else {
        return false;
    };
    crate::watch::release_for_gpu_owned(block);
    let lock = Arc::new(Mutex::new(()));
    let held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let entry = Arc::new(Entry {
        shadow: shadow.clone(),
        shadow_id: shadow.id(),
        canonical: block,
        card_off: card_off as usize,
        aliases: Mutex::new(Vec::new()),
        fence: Mutex::new(slot.clone()),
        last_frame: AtomicU64::new(frame),
        block_lock: lock.clone(),
        gone: AtomicBool::new(false),
    });
    {
        let mut map = entries();
        if map.iter().any(|(b, _)| *b == block) {
            drop(map);
            drop(held);
            return false;
        }
        for &view in &views {
            map.push((view / BLOCK, entry.clone()));
        }
    }
    for &view in &views {
        OWNED_BITS.set(view / BLOCK);
    }
    ACTIVE_COUNT.fetch_add(1, Ordering::AcqRel);
    let mut done: Vec<(usize, u32)> = Vec::with_capacity(views.len());
    let mut ok = true;
    for &view in &views {
        let mut old = 0u32;
        if unsafe { VirtualProtect(view as *const _, BLOCK, PAGE_NOACCESS, &mut old) } == 0 {
            ok = false;
            break;
        }
        done.push((view, old));
    }
    if !ok {
        for &(view, old) in &done {
            let mut was = 0u32;
            unsafe { VirtualProtect(view as *const _, BLOCK, old, &mut was) };
        }
        let mut map = entries();
        map.retain(|(_, e)| !Arc::ptr_eq(e, &entry));
        for &view in &views {
            OWNED_BITS.clear(view / BLOCK);
        }
        ACTIVE_COUNT.fetch_sub(1, Ordering::AcqRel);
        return false;
    }
    *entry.aliases.lock().unwrap_or_else(|e| e.into_inner()) = done;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, Once};
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    use crate::memcalls::sys::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    #[test]
    fn block_bits_set_clear_and_range_scan() {
        let bits = BlockBits::new();
        assert!(!bits.contains(1000));
        assert!(!bits.any(0, 4096));
        bits.set(1000);
        bits.set(1001);
        assert!(bits.contains(1000));
        assert!(bits.contains(1001));
        assert!(!bits.contains(1002));
        assert!(bits.any(1000, 1002));
        assert!(!bits.any(1002, 1004));
        assert!(bits.all(1000, 1002));
        assert!(!bits.all(1000, 1003));
        bits.clear(1000);
        assert!(!bits.contains(1000));
        assert!(bits.contains(1001));
        assert!(!bits.all(1000, 1002));
        assert!(!bits.all(1002, 1002));
        bits.set(63);
        bits.set(64);
        assert!(bits.all(63, 65));
        bits.clear(63);
        assert!(bits.any(63, 65));
        bits.clear(64);
        assert!(!bits.any(63, 65));
    }

    #[test]
    fn pending_fence_publish_and_wait() {
        let pending = PendingFence::new();
        let slot = pending.state.clone();
        let waiter = std::thread::spawn(move || wait_submitted(&slot));
        std::thread::sleep(std::time::Duration::from_millis(20));
        pending.publish(7);
        assert_eq!(waiter.join().expect("waiter"), Some(7));
    }

    #[test]
    fn pending_fence_drop_guard_unblocks_waiter() {
        let pending = PendingFence::new();
        let slot = pending.state.clone();
        let waiter = std::thread::spawn(move || wait_submitted(&slot));
        std::thread::sleep(std::time::Duration::from_millis(20));
        drop(pending);
        assert_eq!(waiter.join().expect("waiter"), None);
    }

    static TEST: Mutex<Vec<(usize, Option<Vec<u8>>)>> = Mutex::new(Vec::new());
    static TEST_SERIAL: Mutex<()> = Mutex::new(());
    static TEST_READBACKS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn test_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        let record = unsafe { &*(*info).ExceptionRecord };
        if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || record.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let at = record.ExceptionInformation[1];
        let block = at / BLOCK * BLOCK;
        let _held = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = {
            let mut table = TEST.lock().unwrap_or_else(|e| e.into_inner());
            match table.iter_mut().find(|(b, _)| *b == block) {
                Some((_, pattern)) => match pattern.take() {
                    Some(bytes) => bytes,
                    None => return EXCEPTION_CONTINUE_EXECUTION,
                },
                None => return EXCEPTION_CONTINUE_SEARCH,
            }
        };
        let mut old = 0u32;
        unsafe { VirtualProtect(block as *const _, BLOCK, PAGE_READWRITE, &mut old) };
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), block as *mut u8, BLOCK) };
        TEST_READBACKS.fetch_add(1, Ordering::Relaxed);
        EXCEPTION_CONTINUE_EXECUTION
    }

    fn trap_block(pattern: u8) -> usize {
        static INSTALLED: Once = Once::new();
        INSTALLED.call_once(|| {
            unsafe { AddVectoredExceptionHandler(1, Some(test_fault)) };
        });
        let at = unsafe { VirtualAlloc(std::ptr::null(), BLOCK, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0, "VirtualAlloc");
        assert_eq!(at % BLOCK, 0, "a 64 KiB allocation starts on a 64 KiB line");
        TEST.lock().unwrap_or_else(|e| e.into_inner()).push((at, Some(vec![pattern; BLOCK])));
        let mut old = 0u32;
        assert_ne!(unsafe { VirtualProtect(at as *const _, BLOCK, PAGE_NOACCESS, &mut old) }, 0, "VirtualProtect");
        at
    }

    fn untrap(at: usize) {
        TEST.lock().unwrap_or_else(|e| e.into_inner()).retain(|(b, _)| *b != at);
        assert_ne!(unsafe { VirtualFree(at as *mut std::ffi::c_void, 0, MEM_RELEASE) }, 0, "VirtualFree");
    }

    #[test]
    fn veh_read_fault_and_partial_write_zero_clobber() {
        let read = trap_block(0x7E);
        let first = unsafe { std::ptr::read_volatile(read as *const u8) };
        assert_eq!(first, 0x7E);
        untrap(read);

        let write = trap_block(0xA5);
        unsafe { std::ptr::write_unaligned((write + 16) as *mut u32, 0xDEAD_BEEFu32) };
        let bytes = unsafe { std::slice::from_raw_parts(write as *const u8, BLOCK) };
        assert_eq!(bytes[16..20], 0xDEAD_BEEFu32.to_le_bytes());
        assert!(bytes[..16].iter().all(|&b| b == 0xA5));
        assert!(bytes[20..].iter().all(|&b| b == 0xA5));
        untrap(write);
    }

    #[test]
    fn concurrent_faults_on_same_block_serialize_single_readback() {
        TEST_READBACKS.store(0, Ordering::Relaxed);
        let at = trap_block(0x5C);
        let good = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, BLOCK) };
                    if bytes.iter().all(|&b| b == 0x5C) {
                        good.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(good.load(Ordering::Relaxed), 8, "all eight threads read the card's bytes");
        assert_eq!(TEST_READBACKS.load(Ordering::Relaxed), 1, "one readback for the block, not eight");
        untrap(at);
    }

    #[test]
    fn drop_range_clears_owned_and_demoted() {
        let first = 0x4000usize;
        let aliases = [first, first + 0x10000, first + 0x20000];
        for &view in &aliases {
            OWNED_BITS.set(view / BLOCK);
            DEMOTED_BITS.set(view / BLOCK);
        }
        assert!(OWNED_BITS.any(first / BLOCK, first / BLOCK + 3));
        for &view in &aliases {
            OWNED_BITS.clear(view / BLOCK);
            DEMOTED_BITS.clear(view / BLOCK);
        }
        for &view in &aliases {
            assert!(!OWNED_BITS.contains(view / BLOCK));
            assert!(!DEMOTED_BITS.contains(view / BLOCK));
        }
        assert!(!OWNED_BITS.any(first / BLOCK, first / BLOCK + 3));
    }
}
