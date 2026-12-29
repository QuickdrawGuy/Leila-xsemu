use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DIMENSION_BUFFER, ID3D12Resource};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

const HURRY_MS: u64 = 15_000;
const HURRY_EVERY_MS: u64 = 250;
const AGAIN_MS: [u64; 4] = [1_000, 3_000, 8_000, HURRY_MS];
const WAIT_MS: u64 = 10_000;
const REST_MS: u64 = 1_500;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_RESET_CLEAN");
        tracing::info!(on, "card memory: what a frame reset leaves behind is given back at once (LEILA_RESET_CLEAN)");
        on
    })
}

static HURRY_UNTIL: AtomicU64 = AtomicU64::new(0);

pub(crate) fn hurry() -> bool {
    let until = HURRY_UNTIL.load(Ordering::Relaxed);
    until != 0 && crate::host::now_ms() < until
}

pub(crate) fn sweep_due(now: u64, last_swept: u64) -> bool {
    now >= last_swept + HURRY_EVERY_MS && hurry()
}

pub(crate) fn placed(placement: u64) {
    if placement < 2 || !on() {
        return;
    }
    static RUNNING: AtomicBool = AtomicBool::new(false);
    HURRY_UNTIL.store(crate::host::now_ms() + HURRY_MS, Ordering::Relaxed);
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let made = std::thread::Builder::new().name("leila: after a reset".into()).spawn(|| {
        let mut done = 0;
        loop {
            while done != crate::regions::pool_placements() {
                done = crate::regions::pool_placements();
                clean(done);
            }
            RUNNING.store(false, Ordering::SeqCst);
            if done == crate::regions::pool_placements() || RUNNING.swap(true, Ordering::SeqCst) {
                return;
            }
        }
    });
    if made.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn clean(placement: u64) {
    let began = crate::host::now_ms();
    let sent = crate::host::started();
    let before = held_by_old(placement);
    let newer = || crate::regions::pool_placements() != placement;
    while crate::host::finished() < sent && crate::host::now_ms() < began + WAIT_MS {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let waited = crate::host::now_ms() - began;
    if crate::host::finished() < sent {
        tracing::warn!(waited, "frame reset: the submissions before it have not run, nothing is given back early");
        return;
    }
    let (mut slots, mut windows, mut looks) = (0, 0, 0);
    for again in std::iter::once(0).chain(AGAIN_MS) {
        while crate::host::now_ms() < began + waited + again && !newer() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        slots += crate::descriptor::let_go_ended(&|t| ended(t, placement));
        windows += crate::shadow::let_go_dead();
        looks += 1;
        if newer() || (again != 0 && held_by_old(placement).heaps == 0) {
            break;
        }
    }
    let after = held_by_old(placement);
    tracing::info!(
        "frame reset {}: old render targets {} MB in {} shared heaps before, {} MB in {} after {} ms; {slots} view slots and \
         {windows} windows let go in {looks} looks, the first after {waited} ms; the card now has {} MB in use{}",
        placement - 1,
        before.bytes >> 20,
        before.heaps,
        after.bytes >> 20,
        after.heaps,
        crate::host::now_ms() - began,
        crate::cardmem::figures().map_or(0, |f| f.used >> 20),
        if newer() { "; the title reset again" } else { "" },
    );
    if after.heaps != 0 && !newer() {
        tracing::info!("  still held: {}", after.names);
    }
}

fn ended(resource: &ID3D12Resource, placement: u64) -> bool {
    match (word(resource, &RELEASED), word(resource, &RELEASED_FRAME)) {
        (Some(sent), Some(frame)) => read_out(sent, frame, crate::host::finished(), crate::frame::current()),
        _ => crate::poolheap::placement_of(resource).is_some_and(|p| p < placement),
    }
}

fn read_out(sent: u64, frame: u64, finished: u64, now: u64) -> bool {
    sent <= finished && frame + crate::texevents::LINGER_FRAMES <= now
}

const RELEASED: GUID = GUID::from_u128(0x3c5b1e0a_7f42_4b8d_9e15_6a2d80c4f713);

const RELEASED_FRAME: GUID = GUID::from_u128(0x3c5b1e0a_7f42_4b8d_9e15_6a2d80c4f714);

pub(crate) fn released(resource: &ID3D12Resource) {
    if on() {
        mark(resource, &RELEASED_FRAME, crate::frame::current());
        mark(resource, &RELEASED, crate::host::started());
    }
}

pub(crate) fn mark<T: Interface>(object: &T, key: &GUID, value: u64) {
    if let Ok(object) = object.cast::<windows::Win32::Graphics::Direct3D12::ID3D12Object>() {
        let _ = unsafe { object.SetPrivateData(key, 8, Some((&raw const value).cast())) };
    }
}

pub(crate) fn word<T: Interface>(object: &T, key: &GUID) -> Option<u64> {
    let object = object.cast::<windows::Win32::Graphics::Direct3D12::ID3D12Object>().ok()?;
    let (mut value, mut size) = (0u64, 8u32);
    unsafe { object.GetPrivateData(key, &mut size, Some((&raw mut value).cast())) }.ok()?;
    (size == 8).then_some(value)
}

struct Old {
    heaps: usize,
    bytes: u64,
    names: String,
}

struct Alive {
    placement: u64,
    heap: u64,
    name: String,
}

static ALIVE: Mutex<BTreeMap<u64, Alive>> = Mutex::new(BTreeMap::new());

fn alive() -> std::sync::MutexGuard<'static, BTreeMap<u64, Alive>> {
    ALIVE.lock().unwrap_or_else(|e| e.into_inner())
}

fn held_by_old(placement: u64) -> Old {
    summed(alive().values().filter(|a| a.placement < placement))
}

fn summed<'a>(old: impl Iterator<Item = &'a Alive>) -> Old {
    const NAMED: usize = 8;
    let (mut heaps, mut bytes, mut names) = (0, 0, Vec::new());
    for a in old {
        if a.heap != 0 {
            heaps += 1;
            bytes += a.heap;
        } else {
            names.push(a.name.as_str());
        }
    }
    let count = names.len();
    names.truncate(NAMED);
    Old { heaps, bytes, names: format!("{count} resources: {}", names.join(", ")) }
}

pub(crate) fn note_resource(resource: &ID3D12Resource, placement: u64) {
    if !on() {
        return;
    }
    let d = unsafe { resource.GetDesc() };
    let name = if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        format!("buffer {} KB", d.Width >> 10)
    } else {
        format!("texture {}x{} f{} flags {:#x}", d.Width, d.Height, d.Format.0, d.Flags.0)
    };
    note(resource, Alive { placement, heap: 0, name });
}

pub(crate) fn note_heap(heap: &windows::Win32::Graphics::Direct3D12::ID3D12Heap, placement: u64, bytes: u64) {
    if on() {
        note(heap, Alive { placement, heap: bytes, name: String::new() });
    }
}

#[repr(C)]
struct Tag {
    methods: &'static Methods,
    refs: AtomicU32,
    id: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Tag::query, add_ref: Tag::add_ref, release: Tag::release };

fn note<T: Interface>(object: &T, entry: Alive) {
    const KEY: GUID = GUID::from_u128(0x91d7a3c2_05be_4f68_8c1b_2e4f7a90d36c);
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let Ok(object) = object.cast::<windows::Win32::Graphics::Direct3D12::ID3D12Object>() else { return };
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    alive().insert(id, entry);
    let tag = Box::into_raw(Box::new(Tag { methods: &METHODS, refs: AtomicU32::new(1), id }));
    let unknown = unsafe { IUnknown::from_raw(tag.cast()) };
    let _ = unsafe { object.SetPrivateDataInterface(&KEY, &unknown) };
}

impl Tag {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Tag::add_ref(this);
                *out = this;
                return S_OK;
            }
            *out = std::ptr::null_mut();
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe { &*this.cast::<Tag>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let left = unsafe { &*this.cast::<Tag>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let tag = unsafe { Box::from_raw(this.cast::<Tag>()) };
            alive().remove(&tag.id);
        }
        left
    }
}

static ASKED: AtomicU64 = AtomicU64::new(0);

pub fn asked() {
    ASKED.store(crate::host::now_ms().max(1), Ordering::Relaxed);
}

pub fn rested() -> bool {
    stood(ASKED.load(Ordering::Relaxed), crate::host::now_ms())
}

fn stood(asked: u64, now: u64) -> bool {
    asked == 0 || now >= asked + REST_MS
}

pub fn fits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| leila_core::switch::on("LEILA_RESET_ROOM")) {
        return true;
    }
    let Some(f) = crate::cardmem::figures() else { return true };
    room_for(f.budget, f.used, targets())
}

fn targets() -> u64 {
    use crate::hostmem::{Place, Pool};
    let pools = crate::hostmem::now().pools;
    [Pool::AliasPool, Pool::Textures].iter().map(|&p| pools[p as usize][Place::Card as usize]).sum()
}

fn room_for(budget: u64, used: u64, targets: u64) -> bool {
    budget.saturating_sub(used) >= targets
}

pub fn note_kept(key: &str) {
    let f = crate::cardmem::figures();
    tracing::info!(
        key,
        used_mb = f.as_ref().map_or(0, |f| f.used >> 20),
        budget_mb = f.as_ref().map_or(0, |f| f.budget >> 20),
        needed_mb = targets() >> 20,
        "settings: the card has no room to make the render targets again, the change is kept for the next start (LEILA_RESET_ROOM)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn a_reset_needs_room_for_the_targets_once_more() {
        assert!(!room_for(7189 * MB, 6940 * MB, 1622 * MB));
        assert!(room_for(7189 * MB, 5500 * MB, 1622 * MB));
        assert!(!room_for(7189 * MB, 8908 * MB, 1));
        assert!(room_for(7189 * MB, 8908 * MB, 0));
    }

    #[test]
    fn a_released_target_stays_until_the_lists_that_may_read_it_have_run() {
        assert!(!read_out(40, 7, 39, 60), "a submission begun before the release still runs");
        assert!(!read_out(40, 7, 40, 8), "a list of its last frame may not have been sent");
        assert!(read_out(40, 7, 40, 9));
    }

    #[test]
    fn choices_in_a_row_wait_for_the_last() {
        assert!(stood(0, 0));
        assert!(!stood(1000, 1000 + REST_MS - 1));
        assert!(stood(1000, 1000 + REST_MS));
        assert!(!stood(2400, 1000 + REST_MS));
    }

    #[test]
    fn only_older_heaps_are_counted_and_resources_named() {
        let a = |placement, heap, name: &str| Alive { placement, heap, name: name.into() };
        let all = [a(1, 571 * MB, ""), a(1, 0, "texture 1"), a(1, 0, "buffer 2"), a(2, 600 * MB, ""), a(2, 0, "texture 3")];
        let old = summed(all.iter().filter(|a| a.placement < 2));
        assert_eq!((old.heaps, old.bytes), (1, 571 * MB));
        assert_eq!(old.names, "2 resources: texture 1, buffer 2");
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter and LEILA_RESET_CLEAN=1"]
    fn a_heap_is_noted_until_the_last_resource_in_it_goes() {
        use windows::Win32::Graphics::Direct3D12::*;
        let host = crate::host::host().expect("a host");
        assert!(on());
        const PLACEMENT: u64 = 9_000_001;
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: 4 << 20,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            ..Default::default()
        };
        let mut heap: Option<ID3D12Heap> = None;
        unsafe { host.device.CreateHeap(&desc, &mut heap) }.expect("a heap");
        let heap = heap.expect("a heap");
        crate::poolheap::belongs(&heap, PLACEMENT, desc.SizeInBytes);
        let buffer = host.owned_title_buffer(1 << 16, Some((&heap, 0))).expect("a buffer");
        assert!(crate::poolheap::hold(&buffer, &heap));
        note_resource(&buffer, PLACEMENT);
        drop(heap);
        let there = || summed(alive().values().filter(|a| a.placement == PLACEMENT));
        assert_eq!((there().heaps, there().bytes), (1, 4 << 20));
        assert_eq!(crate::poolheap::placement_of(&buffer), Some(PLACEMENT));
        assert!(ended(&buffer, PLACEMENT + 1) && !ended(&buffer, PLACEMENT));
        released(&buffer);
        assert!(!ended(&buffer, PLACEMENT) && !ended(&buffer, PLACEMENT + 1));
        drop(buffer);
        assert_eq!((there().heaps, there().names.as_str()), (0, "0 resources: "));
    }
}
