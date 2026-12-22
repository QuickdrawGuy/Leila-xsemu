use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
#[cfg(feature = "diagnostics")]
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{Host, HostList};

pub mod buffers;
pub(crate) mod readbacks;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

pub(crate) fn writes(state: u32) -> bool {
    const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x400 | 0x1000;
    state & WRITE_STATES != 0
}

pub(crate) struct Back(Arc<buffers::Kept>, u64);

fn first_pointer<T>(items: &[T], index: usize, pointer: impl Fn(&T) -> usize) -> bool {
    let current = pointer(&items[index]);
    !items[..index].iter().any(|item| pointer(item) == current)
}

const MAP_READ: usize = 0;
const MAP_READ_TITLE: usize = 1;
const MAP_WRITE: usize = 2;
const MAP_NO_LOCK: usize = 3;
const MAP_BUFFER: usize = 4;
const MAP_REFUSED: usize = 5;
const MAP_OFFSET: usize = 6;
#[cfg(feature = "diagnostics")]
const WATER_READS: usize = 7;
#[cfg(feature = "diagnostics")]
const WATER_UNWRITTEN: usize = 9;
const N: usize = 10;

static EVER: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    EVER[i].fetch_add(n, Relaxed);
}

fn lock_mode(resource: crate::object::This, out: *mut *mut u8) -> Option<u8> {
    let mut lock = [0u8; 64];
    if out.is_null() || !crate::host::read_title(out.cast_const().cast(), &mut lock) {
        return None;
    }
    let object = usize::from_le_bytes(lock[0x30..0x38].try_into().ok()?);
    if object == 0 {
        return None;
    }
    let mut d3d = [0u8; 8];
    if !crate::host::read_title(object.wrapping_add(0x20) as *const u8, &mut d3d)
        || usize::from_le_bytes(d3d) != resource as usize
    {
        return None;
    }
    Some(lock[0x3C])
}

pub(crate) fn mapped(
    resource: crate::object::This,
    read: *const std::ffi::c_void,
    out: *mut *mut u8,
) -> Option<*mut u8> {
    const READ: u8 = 1;
    match lock_mode(resource, out) {
        None => {
            add(MAP_NO_LOCK, 1);
            return None;
        }
        Some(READ) => {}
        Some(_) => {
            add(MAP_WRITE, 1);
            return None;
        }
    }
    if crate::resource::title_fills(resource) && !crate::resource::host_wrote(resource) {
        add(MAP_READ_TITLE, 1);
        return None;
    }
    add(MAP_READ, 1);
    let mut begin = [0u8; 8];
    let offset = if read.is_null() || !crate::host::read_title(read.cast(), &mut begin) {
        0
    } else {
        usize::from_le_bytes(begin)
    };
    if offset != 0 {
        add(MAP_OFFSET, 1);
        once!(
            resource = resource as usize,
            offset,
            "a read Map of a texture the card writes adds an offset to its answer: answered with title memory, \
             which holds no copy of the card's"
        );
        return None;
    }
    match buffers::texture_buffer(resource as usize, buffers::Case::ReadMap) {
        Ok(address) => {
            add(MAP_BUFFER, 1);
            #[cfg(feature = "diagnostics")]
            buffers::judge_read(address);
            Some(address as *mut u8)
        }
        Err(why) => {
            add(MAP_REFUSED, 1);
            once!(
                resource = resource as usize,
                why,
                "a read Map of a texture the card writes has no readback buffer: answered with title memory, which \
                 holds no copy of the card's"
            );
            None
        }
    }
}

pub(crate) struct Behind {
    pub(crate) list: ID3D12CommandList,
    pub(crate) sources: Vec<(usize, bool, bool)>,
}

pub(crate) fn behind(
    host: &Host,
    runs: &[&HostList],
    number: u64,
    moved: &mut Vec<usize>,
) -> Option<Behind> {
    let last = runs.last()?;
    let mut scope = Vec::new();
    let kept = buffers::written(runs);
    let buffer_copies = readbacks::copies(host, runs, number);
    if kept.is_empty() && buffer_copies.is_empty() {
        return None;
    }
    let frame = crate::frame::current();
    let mut to = Vec::new();
    let mut from = Vec::new();
    for (i, (_, copy)) in kept.iter().enumerate() {
        if !first_pointer(&kept, i, |(_, copy)| Arc::as_ptr(copy) as usize) {
            continue;
        }
        let (there, back) = crate::barriers::bracket(copy, crate::barriers::ACCESS_COPY_SOURCE);
        if !there.is_empty() {
            moved.push(Arc::as_ptr(copy) as usize);
        }
        let before_none = there.iter().any(|b| b.sync[0] == crate::barriers::SYNC_NONE);
        let after_none = back.iter().any(|b| b.sync[1] == crate::barriers::SYNC_NONE);
        scope.push((Arc::as_ptr(copy) as usize, before_none, after_none));
        to.extend(there);
        from.extend(back);
    }
    let list = last.record_behind(|list| {
        crate::barriers::record_textures(list, &to);
        buffers::record(list, &kept);
        crate::barriers::record_textures(list, &from);
        readbacks::record(list, &buffer_copies);
    });
    let Some(list) = list else {
        buffers::not_recorded(&kept);
        readbacks::not_recorded(&buffer_copies);
        return None;
    };
    readbacks::recorded(last, buffer_copies, frame);
    buffers::sent(&kept, frame);
    if !kept.is_empty() {
        last.defer_texture_backs(kept.into_iter().map(|(k, _)| Back(k, frame)).collect());
    }
    Some(Behind { list, sources: scope })
}

pub(crate) fn ran(backs: Vec<Back>) {
    for Back(k, sent) in backs {
        buffers::ran(&k, sent);
    }
}

#[cfg(feature = "diagnostics")]
pub mod check {
    use super::{WATER_READS, WATER_UNWRITTEN, add, buffers};

    pub fn read_buffer(address: usize) {
        buffers::judge_read(address);
    }

    pub fn read_views(query: usize) {
        if query == 0 {
            return;
        }
        unsafe {
            let count = (query as *const u8).add(12).cast::<u32>().read_unaligned().min(3) as usize;
            for k in 0..count {
                for at in [24 + 32 * k, 120 + 32 * k] {
                    buffers::judge_read((query as *const u8).add(at).cast::<usize>().read_unaligned());
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WaterSet {
        A = 0,
        B = 1,
    }

    pub fn read_water(set: WaterSet, cpus: &[usize], written: Option<bool>) {
        add(WATER_READS + set as usize, 1);
        if written == Some(false) {
            add(WATER_UNWRITTEN, 1);
            return;
        }
        for &cpu in cpus {
            buffers::judge_read(cpu);
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<[u64; N]> = Mutex::new([0; N]);
    let ever: [u64; N] = std::array::from_fn(|i| EVER[i].load(Relaxed));
    let d: [u64; N] = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::array::from_fn(|i| ever[i] - last[i]);
        *last = ever;
        d
    };
    let per = |i: usize| d[i] as f64 / frames;
    tracing::debug!(
        "  texture Maps per frame: of a read lock of a texture the host writes or wrote {:.2}: answered with its \
         readback buffer {:.2}, with title memory as the buffer was refused {:.2}, as the lock's offset is not 0 \
         {:.2}; of a read lock of one the title fills and the host never wrote, left alone {:.2}; of a lock that may \
         write {:.2}; not through a lock of tex_lock's, mode not known {:.2}; since the start answered with the \
         buffer {}, refused {}, an offset {}; the Map waits for no copy (0 ms)",
        per(MAP_READ),
        per(MAP_BUFFER),
        per(MAP_REFUSED),
        per(MAP_OFFSET),
        per(MAP_READ_TITLE),
        per(MAP_WRITE),
        per(MAP_NO_LOCK),
        ever[MAP_BUFFER],
        ever[MAP_REFUSED],
        ever[MAP_OFFSET],
    );
    buffers::report(frames);
    readbacks::report(frames);
    tracing::debug!(
        "  copies back checked, the CPU water query's samplers per frame: set B (the height fields' ring) {:.1}, \
         of them of a slot whose written flag is not set {:.2} (zeros by the title's rule); set A (the composite) \
         {:.1}; since the start {} / {}",
        per(WATER_READS + 1),
        per(WATER_UNWRITTEN),
        per(WATER_READS),
        ever[WATER_READS + 1],
        ever[WATER_READS],
    );
}


#[cfg(test)]
mod source_dedup_tests {
    use super::first_pointer;
    use std::sync::Arc;

    #[test]
    fn first_pointer_skips_only_prior_occurrences_of_the_same_allocation() {
        let shared = Arc::new(1u8);
        let items = vec![(0, shared.clone()), (1, Arc::new(2)), (2, shared.clone())];
        let pointer = |item: &(u8, Arc<u8>)| Arc::as_ptr(&item.1) as usize;

        assert!(first_pointer(&items, 0, pointer));
        assert!(first_pointer(&items, 1, pointer));
        assert!(!first_pointer(&items, 2, pointer));
    }
}
