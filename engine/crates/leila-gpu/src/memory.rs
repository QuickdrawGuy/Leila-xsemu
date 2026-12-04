use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use leila_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES, MEMORY_READ_ONLY};
use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

const COPIES: u32 = (1 << 12) - 1;
const PAGE: u64 = 1 << 16;
const ARENA: u64 = 64 << 20;
const PIECE: usize = 4096;
const MOST: usize = 3 << 14;
const WINDOWS: usize = 512;
const PACKED: u64 = 64 << 20;
const YOUNG: u64 = 4;
const SPARE: usize = 1024;
const AGAIN: u64 = 8;
const VIEW: u64 = 256 << 10;
const BUILT: u64 = 4 << 20;
const BACK: u64 = 256 << 10;
const FAULTS: usize = 128;
const FAULTS_ALL: usize = 2048;
const SWEEP: usize = 128;
const FAULT_MB: u64 = 1024;

fn fault_pages(value: Option<&str>) -> usize {
    let mb = value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(FAULT_MB);
    (mb.saturating_mul(1 << 20) / PAGE) as usize
}

fn fault_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| fault_pages(std::env::var("LEILA_RT_FAULT_MB").ok().as_deref()))
}

fn recycle_faults(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

fn fault_recycle() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| recycle_faults(std::env::var("LEILA_RT_FAULT_KEEP").ok().as_deref()))
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Use {
    Reads,
    Builds { back: bool },
}

struct Held {
    at: usize,
    copy: usize,
    taken: u64,
    looked: u64,
    born: u64,
    owners: u32,
    theirs: bool,
}

struct Packed {
    frame: u64,
    len: u64,
    header: u64,
}

struct Memory {
    directory: (*mut u32, Arc<Shadow>),
    faults: (ID3D12Resource, *mut u32, u64),
    copies: Vec<Arc<Shadow>>,
    numbers: HashMap<usize, usize>,
    arenas: Vec<(usize, usize)>,
    pages: HashMap<u64, Held>,
    order: Vec<u64>,
    sweep: usize,
    windows: usize,
    packed: HashMap<u64, Packed>,
    packed_order: Vec<u64>,
    packed_sweep: usize,
    free: Vec<(usize, usize)>,
    open: std::collections::HashSet<usize>,
    fault_held: Faults,
    heaps: HashMap<usize, (u32, u32)>,
    frame: u64,
    refused: std::collections::HashSet<u64>,
    stats: Stats,
    #[cfg(feature = "diagnostics")]
    dump: dump::Dump,
    #[cfg(feature = "diagnostics")]
    trace: trace::Trace,
}

#[derive(Default)]
struct Stats {
    from: Option<(std::time::Instant, u64)>,
    uses: [u64; 2],
    faults: u64,
    unknown: u64,
    back: u64,
    looked: u64,
    changed: u64,
    packed: u64,
    packed_bytes: u64,
    gone: u64,
    came: [u64; 4],
    micros: u64,
    put_off: u64,
    asked: u64,
}

#[derive(Default)]
struct Faults {
    live: HashSet<u64>,
    order: VecDeque<u64>,
}

impl Faults {
    fn add(&mut self, page: u64) {
        if self.live.insert(page) {
            self.order.push_back(page);
        }
    }

    fn forgot(&mut self, page: u64) {
        self.live.remove(&page);
    }

    fn len(&self) -> usize {
        self.live.len()
    }

    fn retire(&mut self, limit: usize, mut protected: impl FnMut(u64) -> bool) -> Vec<u64> {
        let mut gone = Vec::new();
        for _ in 0..self.order.len() {
            if self.live.len() <= limit {
                break;
            }
            let Some(page) = self.order.pop_front() else { break };
            if !self.live.contains(&page) {
                continue;
            }
            if protected(page) {
                self.order.push_back(page);
                continue;
            }
            self.live.remove(&page);
            gone.push(page);
        }
        gone
    }
}

unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

static WAITED: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);

struct Taken(std::sync::MutexGuard<'static, Option<Memory>>, std::time::Instant);

fn take() -> Taken {
    let asked = std::time::Instant::now();
    let guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    WAITED.fetch_add(asked.elapsed().as_nanos() as u64, Relaxed);
    Taken(guard, std::time::Instant::now())
}

impl Drop for Taken {
    fn drop(&mut self) {
        HELD.fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
    }
}

impl std::ops::Deref for Taken {
    type Target = Option<Memory>;
    fn deref(&self) -> &Option<Memory> {
        &self.0
    }
}

impl std::ops::DerefMut for Taken {
    fn deref_mut(&mut self) -> &mut Option<Memory> {
        &mut self.0
    }
}

mod timing {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) static READY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static WAIT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static ANOTHER: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static LAND: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static BRING_UP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    pub(super) struct Timed(&'static [AtomicU64; 2], std::time::Instant);

    impl Timed {
        pub(super) fn new(what: &'static [AtomicU64; 2]) -> Timed {
            Timed(what, std::time::Instant::now())
        }
    }

    impl Drop for Timed {
        fn drop(&mut self) {
            self.0[0].fetch_add(1, Relaxed);
            self.0[1].fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    pub(super) fn take(what: &[AtomicU64; 2]) -> (u64, u64) {
        (what[0].swap(0, Relaxed), what[1].swap(0, Relaxed))
    }
}

pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    pub(crate) base: u32,
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let bytes = u64::from(MEMORY_PAGES) * 8;
        let entries = crate::upload::reserve(bytes as usize)?;
        let directory = crate::shadow::by_address(entries as u64, bytes)?;
        crate::watch::own(entries, bytes as usize);
        crate::host::name(&directory.buffer, || "title memory by address: directory".into());
        let (faults, data) = host.shared_buffer(u64::from(MEMORY_FAULTS) * 4)?;
        crate::host::name(&faults, || "title memory by address: faults".into());
        unsafe { std::ptr::write_bytes(data, 0, MEMORY_FAULTS as usize * 4) };
        let gpu = unsafe { faults.GetGPUVirtualAddress() };
        tracing::info!("title memory by address: a shader reads or writes through raw addresses");
        Some(Memory {
            directory: (entries as *mut u32, directory),
            faults: (faults, data.cast::<u32>(), gpu),
            copies: Vec::new(),
            numbers: HashMap::new(),
            arenas: Vec::new(),
            pages: HashMap::new(),
            order: Vec::new(),
            sweep: 0,
            windows: 0,
            packed: HashMap::new(),
            packed_order: Vec::new(),
            packed_sweep: 0,
            free: Vec::new(),
            open: Default::default(),
            fault_held: Faults::default(),
            heaps: HashMap::new(),
            frame: u64::MAX,
            refused: Default::default(),
            stats: Stats::default(),
            #[cfg(feature = "diagnostics")]
            dump: Default::default(),
            #[cfg(feature = "diagnostics")]
            trace: Default::default(),
        })
    }

    fn entry(&self, page: u64) -> *mut u32 {
        debug_assert!(page < u64::from(MEMORY_PAGES));
        unsafe { self.directory.0.add(page as usize * 2) }
    }

    fn copy_of(&self, page: u64) -> Option<usize> {
        if page >= u64::from(MEMORY_PAGES) {
            return None;
        }
        ((unsafe { self.entry(page).read() } & !MEMORY_READ_ONLY) as usize).checked_sub(1)
    }

    fn possible(&mut self, page: u64) -> bool {
        if page < 0x1_0000 || page >= u64::from(MEMORY_PAGES) - 1 || self.refused.contains(&page) {
            return false;
        }
        let at = (page * PAGE) as usize;
        let ours = crate::texture::committed(at as *const u8, PAGE as usize)
            && crate::watch::writes(at, at + PAGE as usize, true).is_some();
        if !ours {
            self.refused.insert(page);
            self.stats.unknown += 1;
        }
        ours
    }

    fn number(&mut self, shadow: Arc<Shadow>) -> Option<usize> {
        let key = Arc::as_ptr(&shadow) as usize;
        if let Some(&n) = self.numbers.get(&key) {
            return Some(n);
        }
        if self.copies.len() >= COPIES as usize {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(COPIES, "title memory by address: no number left for another copy; its pages read zeros"));
            return None;
        }
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return None;
        }
        self.copies.push(shadow);
        let n = self.copies.len() - 1;
        self.numbers.insert(key, n);
        Some(n)
    }

    fn map(&mut self, page: u64) -> bool {
        if self.copy_of(page).is_some() {
            return true;
        }
        if !self.possible(page) {
            return false;
        }
        let start = page * PAGE;
        if crate::shadow::in_buffer(start, PAGE).is_some() {
            let Some(shadow) = crate::shadow::find(start, PAGE) else {
                return false;
            };
            let fresh = !self.numbers.contains_key(&(Arc::as_ptr(&shadow) as usize));
            let Some(n) = self.number(shadow.clone()) else {
                return false;
            };
            if fresh {
                let (first, len) = shadow.span();
                let mut at = first.next_multiple_of(PAGE);
                while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                    let entry = self.entry(at / PAGE);
                    if unsafe { entry.read() } == 0 {
                        close(entry, n, at - first);
                    }
                    at += PAGE;
                }
            }
            if unsafe { self.entry(page).read() } == 0 {
                close(self.entry(page), n, start - shadow.span().0);
            }
            return true;
        }
        if self.windows < WINDOWS && crate::shadow::small_buffer_in(start, PAGE, BACK) {
            if let Some(shadow) = crate::shadow::by_address(start, PAGE)
                && let Some(n) = self.number(shadow)
            {
                self.windows += 1;
                fill(self.entry(page), n, 0);
                return true;
            }
            return false;
        }
        if self.pages.len() >= MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(MOST, "title memory by address: no more pages are taken; others read zeros"));
            return false;
        }
        if let Some((copy, at)) = self.free.pop() {
            self.hold(page, at, copy);
            return true;
        }
        if !self.another() {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        true
    }

    fn another(&mut self) -> bool {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static FAILED: AtomicU64 = AtomicU64::new(u64::MAX);
        static WHY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        let frame = crate::frame::current();
        if FAILED.load(Relaxed) == frame {
            return false;
        }
        let _timed = timing::Timed::new(&timing::ANOTHER);
        let arenas = self.arenas.len();
        let failed = |why: usize| {
            FAILED.store(frame, Relaxed);
            let n = WHY[why].fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    arenas,
                    times = n,
                    "title memory by address: no other arena ({}); none tried again this frame",
                    ["the address range has no room for one", "its copy could not be made"][why]
                );
            }
        };
        let Some(at) = crate::upload::reserve(ARENA as usize) else {
            failed(0);
            return false;
        };
        crate::watch::own(at, ARENA as usize);
        let Some(n) = crate::shadow::by_address(at as u64, ARENA).and_then(|s| self.number(s)) else {
            failed(1);
            crate::watch::disown(at);
            unsafe {
                crate::memcalls::sys::VirtualFree(at as *mut _, 0, crate::memcalls::sys::MEM_RELEASE)
            };
            return false;
        };
        self.arenas.push((n, at));
        self.free.extend((0..(ARENA / PAGE) as usize).rev().map(|i| (n, at + i * PAGE as usize)));
        true
    }

    fn hold(&mut self, page: u64, at: usize, copy: usize) {
        self.pages.insert(page, Held { at, copy, taken: 0, looked: u64::MAX, born: self.frame, owners: 0, theirs: false });
        self.order.push(page);
        fill(self.entry(page), copy, at as u64 - self.copies[copy].span().0);
    }

    fn release(&mut self, page: u64) {
        self.fault_held.forgot(page);
        let Some(held) = self.pages.remove(&page) else { return };
        self.free.push((held.copy, held.at));
        unsafe { self.entry(page).write_volatile(0) };
    }

    fn gone(&mut self, address: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in address / PAGE..=(address + packed.len - 1) / PAGE {
            let Some(held) = self.pages.get_mut(&page) else { continue };
            held.owners = held.owners.saturating_sub(1);
            if held.owners == 0 && held.theirs {
                self.release(page);
                crate::watch::owner_wrote(self.entry(page) as usize, 8);
            }
        }
        self.stats.gone += 1;
    }

    fn retire_faults(&mut self) {
        let frame = self.frame;
        let pages = &self.pages;
        let gone = self.fault_held.retire(fault_limit(), |page| {
            pages.get(&page).is_some_and(|held| {
                held.owners != 0
                    || held.theirs
                    || held.born.saturating_add(YOUNG) >= frame
                    || held.looked.saturating_add(YOUNG) >= frame
            })
        });
        for page in gone {
            self.release(page);
        }
    }

    fn replaced(&mut self, address: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in address / PAGE..=(address + packed.len - 1) / PAGE {
            if let Some(held) = self.pages.get_mut(&page) {
                held.owners = held.owners.saturating_sub(1);
            }
        }
        self.stats.gone += 1;
    }

    fn there(&self, address: u64) -> bool {
        let mut header = [0u8; 8];
        crate::texture::committed(address as *const u8, 8) && {
            crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
            self.packed.get(&address).is_some_and(|p| p.header == u64::from_le_bytes(header))
        }
    }

    fn look_again(&mut self) {
        for _ in 0..self.order.len().div_ceil(SWEEP) {
            self.sweep = (self.sweep + 1) % self.order.len();
            let page = self.order[self.sweep];
            if self.pages.contains_key(&page) {
                self.bring(page, page + 1);
            } else {
                self.order.swap_remove(self.sweep);
                if self.order.is_empty() {
                    break;
                }
            }
        }
        for _ in 0..self.packed_order.len().div_ceil(SWEEP) {
            self.packed_sweep = (self.packed_sweep + 1) % self.packed_order.len();
            let address = self.packed_order[self.packed_sweep];
            if !self.packed.contains_key(&address) {
                self.packed_order.swap_remove(self.packed_sweep);
                if self.packed_order.is_empty() {
                    break;
                }
            } else if !self.there(address) {
                self.gone(address);
            }
        }
    }

    fn opens(&mut self, address: u64) {
        let Some(n) = self.map(address / PAGE).then(|| self.copy_of(address / PAGE)).flatten() else {
            return;
        };
        if self.pages.contains_key(&(address / PAGE)) || !self.open.insert(n) {
            return;
        }
        self.copies[n].keep_stores();
        let (first, len) = self.copies[n].span();
        tracing::info!(
            start = format_args!("{first:#x}"),
            len,
            "title memory by address: the structure builder may store in a title buffer"
        );
        for page in first.div_ceil(PAGE)..(first + len) / PAGE {
            if self.copy_of(page) == Some(n) {
                fill(self.entry(page), n, page * PAGE - first);
            }
        }
    }

    fn ready(&mut self, address: u64, len: u64) {
        let first = address / PAGE;
        let mut end = first;
        while end * PAGE < address + len && self.map(end) {
            end += 1;
        }
        self.bring(first, end);
    }

    fn bring(&mut self, first: u64, end: u64) {
        let frame = self.frame;
        if !(first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame)) {
            return;
        }
        let never = (first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame && h.taken == 0));
        if !never && no_wait() && crate::watch::would_wait((first * PAGE) as usize, (end * PAGE) as usize, true) {
            self.stats.put_off += 1;
            return;
        }
        let started = std::time::Instant::now();
        let answer = crate::watch::writes((first * PAGE) as usize, (end * PAGE) as usize, true);
        self.stats.asked += started.elapsed().as_micros() as u64;
        for page in first..end {
            let Some(held) = self.pages.get_mut(&page) else {
                continue;
            };
            if held.looked == frame {
                continue;
            }
            held.looked = frame;
            self.stats.looked += 1;
            let wrote = answer
                .as_ref()
                .map(|(_, w)| w.binary_search_by_key(&(page as usize), |w| w.0).map_or(0, |i| w[i].1));
            let now = answer.as_ref().map_or(1, |a| a.0);
            let stale = held.taken == 0 || wrote.is_none_or(|w| w > held.taken);
            if !stale {
                continue;
            }
            let never = std::mem::replace(&mut held.taken, now.max(1)) == 0;
            let shadow = &self.copies[held.copy];
            let base = held.at - shadow.span().0 as usize;
            let mut title = [0u8; PIECE];
            let mut wrote = (usize::MAX, 0);
            for piece in (0..PAGE as usize).step_by(PIECE) {
                let from = (page * PAGE) as usize + piece;
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, PIECE, false);
                let ours = unsafe { std::slice::from_raw_parts_mut((held.at + piece) as *mut u8, PIECE) };
                let changed = merge(&title, ours, never);
                if changed != 0 {
                    wrote = (wrote.0.min(piece), piece + PIECE);
                }
                self.stats.changed += changed as u64 * 4;
            }
            if wrote.0 < wrote.1 {
                crate::watch::owner_wrote(held.at + wrote.0, wrote.1 - wrote.0);
            }
            if never {
                shadow.resend(base, base + PAGE as usize);
            }
        }
        self.stats.micros += started.elapsed().as_micros() as u64;
    }

    fn packed_at(&self, address: u64) -> Option<(u64, u64)> {
        if address & 0xFF != 0 {
            return None;
        }
        let mut header = [0u8; 8];
        crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
        let header = u64::from_le_bytes(header);
        Some((packed_len(header)?, header))
    }

    fn land(&mut self, address: u64) {
        let page = address / PAGE;
        if !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize) {
            return;
        }
        let Some((len, header)) = self.packed_at(address) else {
            for page in page..=(address + VIEW - 1) / PAGE {
                if self.pages.get(&page).is_some_and(|h| h.born + YOUNG >= self.frame) {
                    self.take(page, 0, PAGE as usize, false);
                }
            }
            return;
        };
        if let Some(known) = self.packed.get_mut(&address) {
            let soon = known.frame + AGAIN >= self.frame;
            known.frame = self.frame;
            if known.header == header && soon {
                return;
            }
            if known.header != header {
                self.replaced(address);
            }
        }
        let last = (address + len - 1) / PAGE;
        if !self.packed.contains_key(&address) {
            self.packed.insert(address, Packed { frame: self.frame, len, header });
            self.packed_order.push(address);
            for page in page..=last {
                let new = self.copy_of(page).is_none();
                if new && !self.place(page) {
                    continue;
                }
                if let Some(held) = self.pages.get_mut(&page) {
                    held.owners += 1;
                    held.theirs |= new;
                }
            }
            self.stats.packed_bytes += len;
        }
        for page in page..=last {
            let from = address.max(page * PAGE) - page * PAGE;
            let to = (address + len).min((page + 1) * PAGE) - page * PAGE;
            self.take(page, from as usize, to as usize, true);
        }
        self.stats.packed += 1;
    }

    fn place(&mut self, page: u64) -> bool {
        if page < 0x1_0000
            || page >= u64::from(MEMORY_PAGES) - 1
            || !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize)
            || crate::shadow::in_buffer(page * PAGE, PAGE).is_some()
        {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        self.take(page, 0, PAGE as usize, true);
        true
    }

    fn take(&mut self, page: u64, from: usize, to: usize, whole: bool) {
        let Some(held) = self.pages.get(&page) else { return };
        let shadow = &self.copies[held.copy];
        let base = held.at - shadow.span().0 as usize;
        let mut title = [0u8; PIECE];
        let mut at = from;
        while at < to {
            let n = (PIECE - at % PIECE).min(to - at);
            crate::host::copy_mapped(title.as_mut_ptr(), (page as usize * PAGE as usize + at) as *const u8, n, false);
            let ours = unsafe { std::slice::from_raw_parts_mut((held.at + at) as *mut u8, n) };
            if *ours != title[..n] {
                ours.copy_from_slice(&title[..n]);
                crate::watch::owner_wrote(held.at + at, n);
            }
            at += n;
        }
        if whole {
            shadow.resend(base + from, base + to);
        }
    }

    fn take_faults(&mut self) {
        let mut pages = Vec::new();
        for i in 1..MEMORY_FAULTS as usize {
            let at = unsafe { self.faults.1.add(i) };
            let page = unsafe { at.read_volatile() };
            if page != 0 {
                pages.push(u64::from(page));
                unsafe { at.write_volatile(0) };
            }
        }
        if pages.is_empty() {
            return;
        }
        pages.sort_unstable();
        let mut made = 0;
        let limit = if fault_recycle() { fault_limit() } else { FAULTS_ALL };
        for &page in &pages {
            if made < FAULTS
                && self.fault_held.len() < limit
                && self.copy_of(page).is_none()
                && self.map(page)
            {
                made += 1;
                if self.pages.contains_key(&page) {
                    self.fault_held.add(page);
                }
            }
            if self.pages.contains_key(&page) {
                self.bring(page, page + 1);
            }
        }
        if fault_recycle() {
            self.retire_faults();
        }
        self.stats.faults += pages.len() as u64;
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let said = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if said < 40 || said.is_multiple_of(100) {
            let some: Vec<String> = pages
                .iter()
                .step_by(pages.len().div_ceil(12))
                .map(|&p| format!("{:#x}", p * PAGE))
                .collect();
            tracing::warn!(
                frame = self.frame,
                pages = pages.len(),
                made,
                held = self.pages.len(),
                ?some,
                "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); those that are the title's are there now"
            );
        }
    }

    fn named_in_upload(&mut self, address: u64) {
        let Some((from, len)) = crate::upload::block(address as usize) else {
            return;
        };
        let words = unsafe { std::slice::from_raw_parts(from as *const u64, len / 8) };
        let mut seen = std::collections::HashSet::new();
        for &word in words {
            if word & 0xFF == 0 && (1 << 32..1 << 37).contains(&word) && seen.insert(word / PAGE) && self.map(word / PAGE) {
                let page = word / PAGE;
                self.bring(page, page + 1);
            }
        }
    }

    fn small(&mut self, list: &HostList, start: u64, len: u64) {
        let mut at = start;
        while at < start + len {
            let page = at / PAGE;
            let n = ((page + 1) * PAGE).min(start + len) - at;
            self.map(page);
            if let Some(k) = self.copy_of(page)
                && !self.pages.contains_key(&page)
            {
                self.copies[k].refresh(list, at, n);
                self.copies[k].shader_writes(list, at, n, 1);
                self.stats.back += 1;
            }
            at += n;
        }
    }

    fn bring_up(&self, list: &HostList) {
        let _timed = timing::Timed::new(&timing::BRING_UP);
        let (start, len) = self.directory.1.span();
        self.directory.1.refresh(list, start, len);
        for shadow in &self.copies {
            let (start, len) = shadow.span();
            shadow.refresh(list, start, len);
        }
    }

    fn report(&mut self) {
        let now = std::time::Instant::now();
        let (since, frame) = *self.stats.from.get_or_insert((now, self.frame));
        if now.duration_since(since).as_secs_f64() < 10.0 {
            return;
        }
        let frames = self.frame.wrapping_sub(frame).max(1) as f64;
        let s = std::mem::take(&mut self.stats);
        let (on_card, spilled, most) = crate::shadow::arena_bytes();
        let ms = |(_, nanos): (u64, u64)| nanos as f64 / 1e6 / frames;
        let calls = |(calls, _): (u64, u64)| calls as f64 / frames;
        let (ready, wait, another, land, bring_up) = (
            timing::take(&timing::READY),
            timing::take(&timing::WAIT),
            timing::take(&timing::ANOTHER),
            timing::take(&timing::LAND),
            timing::take(&timing::BRING_UP),
        );
        tracing::info!(
            "title memory by address: {} pages ({} MB) in {} arenas ({} MB on the card of at most {}, {} MB in shared memory), {} copies in all; per frame {:.0} dispatches that read, {:.0} that build, \
             {:.1} pages that had no copy, {:.1} pages turned down, {:.1} results brought back; {:.0} pages looked at, {:.1} KB changed, \
             {:.1} packed structures ({} there), {:.2} ms ({:.2} ms asking the write watch), {:.1} looks put off; the mutex held {:.2} ms and waited for {:.2} ms over all threads; {} windows; since the last line {} KB of packed structures came and {} of them went, \
             and pages for constants {}, views written {}, others {}, upload memory {}, faults in all {}; \
             timings per frame: {:.3} ms in ready over {:.0} calls, of it {:.3} ms waiting for the lock ({:.1} waits), \
             {:.3} ms making arenas ({:.2} tried), {:.3} ms in bring-ups ({:.1}), {:.3} ms landing at submissions ({:.0})",
            self.pages.len(),
            (self.pages.len() as u64 * PAGE) >> 20,
            self.arenas.len(),
            on_card >> 20,
            most >> 20,
            spilled >> 20,
            self.copies.len(),
            s.uses[0] as f64 / frames,
            s.uses[1] as f64 / frames,
            s.faults as f64 / frames,
            s.unknown as f64 / frames,
            s.back as f64 / frames,
            s.looked as f64 / frames,
            s.changed as f64 / 1024.0 / frames,
            s.packed as f64 / frames,
            self.packed.len(),
            s.micros as f64 / 1000.0 / frames,
            s.asked as f64 / 1000.0 / frames,
            s.put_off as f64 / frames,
            HELD.swap(0, Relaxed) as f64 / 1e6 / frames,
            WAITED.swap(0, Relaxed) as f64 / 1e6 / frames,
            self.windows,
            s.packed_bytes >> 10,
            s.gone,
            s.came[0],
            s.came[1],
            s.came[2],
            s.came[3],
            self.fault_held.len(),
            ms(ready),
            calls(ready),
            ms(wait),
            calls(wait),
            ms(another),
            calls(another),
            ms(bring_up),
            calls(bring_up),
            ms(land),
            calls(land)
        );
        self.stats.from = Some((now, self.frame));
    }
}

const SIZES: usize = usize::MAX - (9 << 33);

fn no_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_MEMORY_NO_WAIT").is_some_and(|v| v == "1"))
}

fn sizes_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_BVH_SIZES_WAIT").is_some_and(|v| v == "1"))
}

fn asks_size(written: &[u64], constants: &[u32], threads: Option<[u32; 3]>) -> bool {
    threads == Some([1, 1, 1])
        && matches!(*constants, [_, hi, 1..=3, ..] if (1..0x20).contains(&hi))
        && written.first().is_some_and(|&at| crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK))
}

static SIZE_PAGES: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());

fn size_page(at: u64) {
    SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner()).insert(at / 4096);
}

pub(crate) fn in_size_pages(at: u64, len: u64) -> bool {
    let pages = SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner());
    len > 0 && (at / 4096..=(at + len - 1) / 4096).all(|p| pages.contains(&p))
}

pub(crate) fn asked_sizes<'a>(lists: impl Iterator<Item = &'a HostList>) -> bool {
    let mut lists = lists;
    let asked = sizes_wait() && lists.any(|l| l.used(SIZES));
    if asked {
        static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() || n.is_multiple_of(100) {
            tracing::info!(n, frame = crate::frame::current(), "submissions that ask for structures' sizes, waited for");
        }
    }
    asked
}

fn close(entry: *mut u32, n: usize, offset: u64) {
    fill(entry, n | MEMORY_READ_ONLY as usize, offset);
}

fn fill(entry: *mut u32, n: usize, offset: u64) {
    unsafe {
        entry.add(1).write_volatile(offset as u32);
        entry.write_volatile(n as u32 + 1);
    }
    crate::watch::owner_wrote(entry as usize, 8);
}

fn packed_len(header: u64) -> Option<u64> {
    let (version, nodes) = (header as u32, header >> 32);
    let marks = version >> 16;
    let len = (nodes + 1) * 64;
    (version & 0xFFFF == 6 && marks & 0x8100 == 0x8100 && nodes > 0 && len <= PACKED).then_some(len)
}

fn merge(title: &[u8; PIECE], ours: &mut [u8], never: bool) -> usize {
    if never {
        ours.copy_from_slice(title);
        return PIECE / 4;
    }
    if ours == title {
        return 0;
    }
    let mut changed = 0;
    for (t, o) in title.chunks_exact(4).zip(ours.chunks_exact_mut(4)) {
        if t != o {
            o.copy_from_slice(t);
            changed += 1;
        }
    }
    changed
}

pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    written: &[u64],
    constants: &[u32],
    use_: Use,
    threads: Option<[u32; 3]>,
) -> Option<Ready> {
    let _timed = timing::Timed::new(&timing::READY);
    let mut guard = take();
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    if m.frame != frame {
        m.frame = frame;
        m.refused.clear();
        m.take_faults();
        m.look_again();
        m.report();
        #[cfg(feature = "diagnostics")]
        m.trace.look(frame);
    }
    #[cfg(feature = "diagnostics")]
    if use_ != Use::Reads {
        m.trace.dispatch(frame, list, addresses, written, constants, threads);
    }
    let builds = use_ != Use::Reads;
    if builds && sizes_wait() && asks_size(written, constants, threads) {
        list.first_use(SIZES);
    }
    if builds && crate::host::place::by_address_sources() && asks_size(written, constants, threads) {
        size_page(written[0]);
    }
    while builds && m.free.len() < SPARE && m.pages.len() + m.free.len() < MOST && m.another() {}
    m.stats.uses[usize::from(builds)] += 1;
    const READ: usize = usize::MAX - 0x6d;
    let named = |kind: usize, at: u64| list.first_use(usize::MAX - (kind << 26) - (at / PAGE) as usize);
    let held = |m: &Memory| m.pages.len() as u64;
    let before = held(m);
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0x1F).contains(&high)
            && c >= 0x1_0000
        {
            let at = u64::from(c) | u64::from(high) << 32;
            if named(1, at) {
                m.ready(at, 1);
            }
        }
        if builds && (0x0100_0000..0x2000_0000).contains(&c) {
            let at = u64::from(c) << 8;
            if named(1, at) {
                m.ready(at, 1);
            }
        }
    }
    let mut came = [held(m) - before, 0, 0, 0];
    for &at in addresses.iter().filter(|&&a| a >= 1 << 32) {
        let mut packed = false;
        if builds
            && list.first_use(usize::MAX - (3 << 33) - (at >> 8) as usize)
            && crate::shadow::in_buffer(at, 1).is_none()
            && m.possible(at / PAGE)
        {
            if let Some((len, _)) = m.packed_at(at) {
                packed = true;
                for page in at / PAGE..=(at + len - 1) / PAGE {
                    let new = m.copy_of(page).is_none();
                    if m.map(page)
                        && new
                        && let Some(held) = m.pages.get_mut(&page)
                    {
                        held.theirs = true;
                    }
                }
                m.bring(at / PAGE, (at + len - 1) / PAGE + 1);
            }
            list.defer_host(move || {
                let _timed = timing::Timed::new(&timing::LAND);
                if let Some(m) = take().as_mut() {
                    m.land(at);
                }
            });
            m.bring_up(list);
        }
        if builds && written.contains(&at) && list.first_use(usize::MAX - (4 << 33) - (at >> 2 & 0x7FFF_FFFF) as usize) {
            if let Some((start, len)) = crate::shadow::in_buffer(at, 1)
                && len <= BACK
                && use_ == (Use::Builds { back: true })
                && list.first_use(usize::MAX - (5 << 33) - (start >> 2 & 0x7FFF_FFFF) as usize)
            {
                m.small(list, start, len);
            }
            m.opens(at);
            if !packed && crate::shadow::in_buffer(at, 1).is_none() {
                #[cfg(feature = "diagnostics")]
                {
                    let built = m.dump.built.entry(at).or_insert((frame, frame, 0));
                    (built.1, built.2) = (frame, built.2 + 1);
                }
                let before = held(m);
                m.ready(at, BUILT);
                came[1] += held(m).saturating_sub(before);
            }
        }
        if packed || !named(2, at) {
            continue;
        }
        let before = held(m);
        match crate::shadow::in_buffer(at, 1) {
            Some(_) => {
                m.ready(at, 1);
                m.named_in_upload(at);
                came[3] += held(m).saturating_sub(before);
            }
            None => {
                m.ready(at, if builds { VIEW } else { PAGE });
                came[2] += held(m).saturating_sub(before);
            }
        }
    }
    for (sum, n) in m.stats.came.iter_mut().zip(came) {
        *sum += n;
    }
    let key = std::ptr::from_ref(heap) as usize;
    let (base, made) = match m.heaps.get(&key) {
        Some(&run) => run,
        None => {
            let base = heap.dynamic(COPIES + 1)?;
            for n in 0..=COPIES {
                heap.null_raw_uav_at(base + n);
            }
            (base, 0)
        }
    };
    for (n, shadow) in m.copies.iter().enumerate().skip(made as usize) {
        let (_, len) = shadow.span();
        heap.raw_uav_at(base + 1 + n as u32, &shadow.buffer, 0, len);
    }
    m.heaps.insert(key, (base, m.copies.len() as u32));
    let first_read = list.first_use(READ);
    if list.first_use(usize::MAX - (6 << 33) - m.copies.len()) {
        m.bring_up(list);
    }
    if first_read {
        list.keep(&m.faults.0);
        #[cfg(feature = "diagnostics")]
        m.dump(list, addresses);
    }
    #[cfg(feature = "diagnostics")]
    if use_ == Use::Reads {
        m.dump.walked(addresses);
    }
    let directory = &m.directory.1;
    Some(Ready {
        directory: directory.gpu(directory.span().0),
        faults: m.faults.2,
        base,
    })
}

pub(crate) fn release_heap(key: usize) {
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = guard.as_mut() {
        m.heaps.remove(&key);
    }
}

#[cfg(test)]
pub(crate) fn has_heap(key: usize) -> bool {
    let guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|m| m.heaps.contains_key(&key))
}

#[cfg(feature = "diagnostics")]
mod trace {
    use super::*;

    #[derive(Default)]
    pub(super) struct Trace {
        asked: Vec<(u64, u64, u64, u64)>,
        sizes: HashMap<u64, (u64, u64)>,
        said: u32,
        slots: HashMap<u64, u64>,
        recent: std::collections::VecDeque<(u64, u64, u64)>,
        tally: Tally,
    }

    #[derive(Default)]
    struct Tally {
        since: u64,
        copies: u64,
        unseen: u64,
        stale: u64,
        same: u64,
        near: u64,
        over: u64,
    }

    const SUMMARY: u64 = 600;
    const NEAR: u64 = 10;

    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LEILA_BVH_TRACE").is_some_and(|v| v == "1"))
    }

    fn value(at: u64) -> u64 {
        let mut b = [0u8; 8];
        crate::host::copy_mapped(b.as_mut_ptr(), at as *const u8, 8, false);
        u64::from_le_bytes(b)
    }

    impl Trace {
        fn say(&mut self, text: String) {
            self.said += 1;
            if self.said < 6000 {
                tracing::info!("bvh trace: {text}");
            }
        }

        pub(super) fn look(&mut self, frame: u64) {
            if !on() {
                return;
            }
            let mut gone = Vec::new();
            for i in 0..self.asked.len() {
                let (then, at, structure, was) = self.asked[i];
                let now = value(at);
                if now != was {
                    self.sizes.insert(structure, (now, frame));
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: {was:#x} -> {now:#x}"));
                } else if frame > then + 60 {
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: still {was:#x}"));
                }
            }
            for i in gone.into_iter().rev() {
                self.asked.swap_remove(i);
            }
            while self.recent.front().is_some_and(|r| r.0 + NEAR < frame) {
                self.recent.pop_front();
            }
            let t = &mut self.tally;
            if t.since == 0 {
                t.since = frame;
            } else if frame >= t.since + SUMMARY {
                tracing::info!(
                    "bvh trace summary: frames {}-{frame}: {} copies to a place of the compacted size, {} of a structure whose size never came, \
                     {} made while the size's place held another value (read stale), {} landing on a copy of the same frame and {} on one of the {NEAR} before \
                     ({} KB written over)",
                    t.since,
                    t.copies,
                    t.unseen,
                    t.stale,
                    t.same,
                    t.near,
                    t.over >> 10
                );
                self.tally = Tally { since: frame, ..Tally::default() };
            }
        }

        pub(super) fn dispatch(
            &mut self,
            frame: u64,
            list: &HostList,
            addresses: &[u64],
            written: &[u64],
            constants: &[u32],
            threads: Option<[u32; 3]>,
        ) {
            if !on() {
                return;
            }
            let _ = addresses;
            let list = std::ptr::from_ref(list) as usize & 0xFFFF_FFFF;
            if threads == Some([1, 1, 1])
                && let [lo, hi, mode, ..] = *constants
                && (1..=3).contains(&mode)
                && hi < 0x20
                && let Some(&at) = written.first()
                && crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK)
            {
                let structure = u64::from(lo) | u64::from(hi) << 32;
                let was = value(at);
                self.say(format!("frame {frame} list {list:x}: asks mode {mode} of {structure:#x} to {at:#x}, there {was:#x}"));
                if mode == 1 {
                    self.asked.push((frame, at, structure, was));
                    self.slots.insert(structure, at);
                }
            } else if threads == Some([32, 1, 1])
                && let [from, to] = *written
                && [from, to].iter().all(|&a| a >= 1 << 32 && crate::shadow::in_buffer(a, 1).is_none())
            {
                let known = self.sizes.get(&from).copied();
                if constants.get(2) == Some(&0xc) {
                    let t = &mut self.tally;
                    t.copies += 1;
                    match known {
                        None => t.unseen += 1,
                        Some((size, _)) => {
                            if self.slots.get(&from).is_some_and(|&at| value(at) != size) {
                                t.stale += 1;
                            }
                            for &(then, there, len) in &self.recent {
                                let over = (to + size).min(there + len).saturating_sub(to.max(there));
                                if over > 0 && there != to {
                                    if then == frame {
                                        t.same += 1;
                                    } else {
                                        t.near += 1;
                                    }
                                    t.over += over;
                                }
                            }
                            self.recent.push_back((frame, to, size));
                        }
                    }
                }
                self.say(format!("frame {frame} list {list:x}: copies {from:#x} to {to:#x} constants {:x?}, its size was {known:x?}", &constants[..constants.len().min(4)]));
            }
        }
    }
}

#[cfg(feature = "diagnostics")]
mod dump {
    use super::*;

    #[derive(Default)]
    pub(super) struct Dump {
        walked: std::collections::BTreeSet<u64>,
        pub(super) built: std::collections::BTreeMap<u64, (u64, u64, u64)>,
        due: Option<(u64, Vec<(ID3D12Resource, usize)>)>,
        done: bool,
    }

    impl Dump {
        pub(super) fn walked(&mut self, addresses: &[u64]) {
            if !self.done && self.walked.len() < 64 {
                self.walked.extend(addresses);
            }
        }
    }

    fn folder() -> Option<&'static std::path::PathBuf> {
        static FOLDER: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        FOLDER.get_or_init(|| std::env::var_os("LEILA_MEMORY_DUMP").map(Into::into)).as_ref()
    }

    fn turn(buffer: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(buffer) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    impl Memory {
        pub(super) fn dump(&mut self, list: &HostList, _: &[u64]) {
            let Some(folder) = folder() else { return };
            if let Some((due, _)) = &self.dump.due {
                if self.frame < *due {
                    return;
                }
                let copies = self.dump.due.take().map(|d| d.1).unwrap_or_default();
                let mut text = String::new();
                for a in &self.dump.walked {
                    text += &format!("walked {a:#x}\n");
                }
                for (a, (first, last, n)) in &self.dump.built {
                    text += &format!("built {a:#x} {first} {last} {n}\n");
                }
                for (a, p) in &self.packed {
                    text += &format!("packed {a:#x} {} {}\n", p.len, p.frame);
                }
                text += &format!("frame {}\n", self.frame);
                for (page, held) in &self.pages {
                    let arena = self.arenas.iter().position(|a| a.0 == held.copy).unwrap_or(usize::MAX);
                    let at = held.at - self.arenas[arena].1;
                    text += &format!("{:#x} {arena} {at:#x}\n", page * PAGE);
                }
                let _ = std::fs::write(folder.join("pages.txt"), text);
                for (n, (_, data)) in copies.iter().enumerate() {
                    let bytes = unsafe { std::slice::from_raw_parts(*data as *const u8, ARENA as usize) };
                    let _ = std::fs::write(folder.join(format!("arena-{n}.bin")), bytes);
                }
                tracing::info!(arenas = copies.len(), "title memory by address: the arenas are written out");
                return;
            }
            if self.dump.done || !folder.join("go").exists() {
                return;
            }
            self.dump.done = true;
            let Some(host) = host() else { return };
            let mut copies = Vec::new();
            for &(n, _) in &self.arenas {
                let buffer = &self.copies[n].buffer;
                let Some((to, data)) = host.shared_buffer(ARENA) else { break };
                unsafe {
                    crate::barstat::rb(&list.list, &[turn(buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&to, 0, buffer, 0, ARENA);
                    crate::barstat::rb(&list.list, &[turn(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
                list.keep(&to);
                copies.push((to, data as usize));
            }
            self.dump.due = Some((self.frame + 12, copies));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn size_pages_are_recorded_and_found_by_the_page() {
        assert!(!super::in_size_pages(0x7777_1000, 8));
        super::size_page(0x7777_1234);
        assert!(super::in_size_pages(0x7777_1230, 8));
        assert!(super::in_size_pages(0x7777_1000, 4096));
        assert!(!super::in_size_pages(0x7777_1ffc, 8));
        assert!(!super::in_size_pages(0x7777_1230, 0));
        super::size_page(0x7777_2000);
        assert!(super::in_size_pages(0x7777_1ffc, 8));
        assert!(!super::in_size_pages(0x7777_2ffc, 8));
    }

    use super::*;

    #[test]
    fn timings_are_taken_once() {
        use std::sync::atomic::AtomicU64;
        static WHAT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        drop(timing::Timed::new(&WHAT));
        {
            let _timed = timing::Timed::new(&WHAT);
            std::hint::black_box(0);
        }
        let (calls, _nanos) = timing::take(&WHAT);
        assert_eq!(calls, 2);
        assert_eq!(timing::take(&WHAT), (0, 0));
    }

    #[test]
    fn a_piece_takes_what_changed() {
        let mut title = [7u8; PIECE];
        let mut ours = vec![0u8; PIECE];
        assert_eq!(merge(&title, &mut ours, true), PIECE / 4);
        assert_eq!(ours, title);
        assert_eq!(merge(&title, &mut ours, false), 0);
        title[41] = 8;
        assert_eq!(merge(&title, &mut ours, false), 1);
        assert_eq!(ours, title);
    }

    #[test]
    fn a_packed_structure_is_known_by_its_header() {
        let header = |version: u32, nodes: u32| u64::from(version) | u64::from(nodes) << 32;
        assert_eq!(packed_len(header(0x8102_0006, 0x9a1a)), Some(0x9a1b * 64));
        assert_eq!(packed_len(header(0x8002_0006, 0x9a1a)), None);
        assert_eq!(packed_len(header(0x0000_0006, 5)), None);
        assert_eq!(packed_len(header(0x8102_0007, 5)), None);
        assert_eq!(packed_len(header(0x8102_0006, 0)), None);
        assert_eq!(packed_len(header(0x8102_0006, 1 << 21)), None);
    }

    #[test]
    fn fault_budget_and_switch_have_sane_defaults() {
        assert_eq!(fault_pages(None), 16 << 10);
        assert_eq!(fault_pages(Some(" 2 ")), 32);
        assert_eq!(fault_pages(Some("0")), 16 << 10);
        assert_eq!(fault_pages(Some("nope")), 16 << 10);
        assert!(recycle_faults(None));
        assert!(recycle_faults(Some("1")));
        assert!(!recycle_faults(Some(" 0 ")));
    }

    #[test]
    fn the_oldest_idle_fault_pages_go_back_first() {
        let mut held = Faults::default();
        for page in 1..=4 {
            held.add(page);
        }
        let gone = held.retire(2, |page| page == 2);
        assert_eq!(gone, [1, 3]);
        assert_eq!(held.len(), 2);
        assert!(held.live.contains(&2) && held.live.contains(&4));

        held.forgot(4);
        held.add(5);
        let gone = held.retire(1, |page| page == 5);
        assert_eq!(gone, [2]);
        assert_eq!(held.len(), 1);
        assert!(held.live.contains(&5));
    }
}
