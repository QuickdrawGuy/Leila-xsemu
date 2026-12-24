use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use leila_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES};
use windows::Win32::Graphics::Direct3D12::*;

use crate::askwhy::{Ask, Who};
use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

const COPIES: u32 = 1023;
type CopyNumber = u16;
const _: () = assert!(COPIES <= CopyNumber::MAX as u32);
const CELL: u64 = 4 << 20;
const PAGE: u64 = 1 << 16;
const SECTION: u64 = crate::pieces::LARGE;

struct Memory {
    directory: (ID3D12Resource, *mut u32, u64),
    copy_numbers: Vec<CopyNumber>,
    faults: (ID3D12Resource, *mut u32, u64),
    copies: Vec<Option<Numbered>>,
    by_shadow: HashMap<(usize, u64), CopyNumber>,
    free: Vec<CopyNumber>,
    handed: u64,
    heaps: HashMap<usize, HeapRun>,
    frame: u64,
    now: u64,
    refused: std::collections::HashSet<u64>,
    revived: bool,
}

struct Numbered {
    shadow: Arc<Shadow>,
    id: u64,
    used: std::cell::Cell<u64>,
    pages: Vec<u32>,
    section: Option<(u64, u64)>,
}

impl Numbered {
    fn span(&self) -> (u64, u64) {
        let (start, len) = self.shadow.span();
        self.section.map_or((start, len), |(at, n)| (start + at, n))
    }

    fn key(&self) -> (usize, u64) {
        (Arc::as_ptr(&self.shadow) as usize, self.section.map_or(u64::MAX, |s| s.0))
    }
}

struct HeapRun {
    base: u32,
    shown: Vec<u64>,
    handed: u64,
}

const IDLE_FRAMES: u64 = 8;

static GIVEN_BACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NO_NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static ORPHANS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn orphaned(holders: usize, used: u64, now: u64) -> bool {
    holders == 1 && used + IDLE_FRAMES <= now
}

fn orphans_let_go() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_MEMORY_ORPHANS").is_some_and(|v| v == "1"))
}

struct LetGo(Vec<Arc<Shadow>>);

impl Drop for LetGo {
    fn drop(&mut self) {
        for shadow in self.0.drain(..) {
            crate::host::retire(shadow);
        }
    }
}

pub(crate) fn held() -> [u64; 6] {
    use std::sync::atomic::Ordering::Relaxed;
    let mut out = [0u64; 6];
    if let Some(m) = memory().as_ref() {
        let now = crate::frame::current();
        for c in m.copies.iter().flatten() {
            let (_, len) = c.span();
            out[0] += 1;
            out[1] += len;
            if c.used.get() + IDLE_FRAMES <= now {
                out[2] += 1;
                out[3] += len;
            }
        }
    }
    out[4] = ORPHANS[0].load(Relaxed);
    out[5] = ORPHANS[1].load(Relaxed);
    out
}

static WHOLE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
const W_LISTS: usize = 0;
const W_REFRESHED: usize = 1;
const W_IDLE: usize = 3;

unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    pub(crate) base: u32,
}

fn directory_offset(offset: u64) -> Option<u32> {
    u32::try_from(offset).ok()
}

fn direct_fill_offset(offset: u64) -> Result<u32, &'static str> {
    directory_offset(offset).ok_or("past the directory's 32-bit offsets")
}

const VIEW_MOST: u64 = (1 << 27) * 4;

fn section_of(first: u64, len: u64, address: u64, pieces: bool) -> Option<(u64, u64)> {
    if !pieces && len <= VIEW_MOST {
        return None;
    }
    let at = address.saturating_sub(first) / SECTION * SECTION;
    Some((at, SECTION.min(len.saturating_sub(at))))
}

fn whole_copy_fills(first: u64, len: u64, has_copy: impl Fn(u64) -> bool) -> Vec<(u64, u32)> {
    let mut fills = Vec::new();
    let mut at = first.next_multiple_of(PAGE);
    while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
        if !has_copy(at / PAGE)
            && let Some(off) = directory_offset(at - first)
        {
            fills.push((at / PAGE, off));
        }
        at += PAGE;
    }
    fills
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let make = |dwords: u64, what: &str| {
            let (buffer, data) = host.shared_buffer(crate::hostmem::Pool::Bind, dwords * 4)?;
            crate::host::name(&buffer, || format!("title memory by address: {what}"));
            unsafe { std::ptr::write_bytes(data, 0, (dwords * 4) as usize) };
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Some((buffer, data.cast::<u32>(), gpu))
        };
        tracing::debug!("title memory by address: a shader reads or writes through raw addresses");
        let dwords = u64::from(MEMORY_PAGES) * 2;
        let directory = match host.card_mapped_buffer(crate::hostmem::Pool::Bind, dwords * 4) {
            Some((buffer, data)) => {
                crate::host::name(&buffer, || "title memory by address: directory, in the card's memory".into());
                unsafe { std::ptr::write_bytes(data, 0, (dwords * 4) as usize) };
                let gpu = unsafe { buffer.GetGPUVirtualAddress() };
                tracing::debug!("title memory by address: the directory is in the card's memory");
                (buffer, data.cast::<u32>(), gpu)
            }
            None => {
                tracing::debug!(
                    "title memory by address: the host maps no buffer in the card's memory; the directory is in the PC's"
                );
                make(dwords, "directory")?
            }
        };
        #[cfg(feature = "diagnostics")]
        DIRECTORY_ON_CARD.store(
            if crate::host::heap_kind(&directory.0).contains("PC memory") { 1 } else { 2 },
            std::sync::atomic::Ordering::Relaxed,
        );
        let fault_dwords = u64::from(MEMORY_FAULTS);
        let faults = make(fault_dwords, "faults")?;
        Some(Memory {
            directory,
            copy_numbers: vec![0; MEMORY_PAGES as usize],
            faults,
            copies: Vec::new(),
            by_shadow: HashMap::new(),
            free: Vec::new(),
            handed: 0,
            heaps: HashMap::new(),
            frame: u64::MAX,
            now: crate::frame::current(),
            refused: Default::default(),
            revived: false,
        })
    }

    fn map(&mut self, address: u64) -> Result<(), &'static str> {
        let page = address / PAGE;
        if page >= u64::from(MEMORY_PAGES) - 1 {
            return Err("past the directory");
        }
        let n = self.copy_number(page);
        if n != 0 {
            let revived = match self.copies.get(usize::from(n) - 1) {
                Some(Some(c)) => c_used(c, self.now),
                _ => false,
            };
            self.revived |= revived;
            return Ok(());
        }
        let start = page * PAGE;
        if self.refused.contains(&page) {
            return Err("not the title's memory");
        }
        if !crate::pieces::holds(start, PAGE) && !crate::texture::committed(start as *const u8, PAGE as usize) {
            self.refused.insert(page);
            return Err("not the title's memory");
        }
        let whole = |s: &Arc<Shadow>| s.offset_in(start).is_some_and(|_| s.left(start) >= PAGE);
        let Some(shadow) = crate::shadow::find(start, 1)
            .filter(whole)
            .or_else(|| crate::shadow::find(start, PAGE).filter(whole))
        else {
            return Err("no copy holds the page");
        };
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return Err("its copy cannot be written by shaders");
        }
        let (first, len) = shadow.span();
        let section = section_of(first, len, start, shadow.pieces_buffer());
        let key = (Arc::as_ptr(&shadow) as usize, section.map_or(u64::MAX, |s| s.0));
        let n = match self.by_shadow.get(&key) {
            Some(&n) => usize::from(n),
            None => {
                let Some(n) = self.number() else {
                    NO_NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            COPIES,
                            "title memory by address: no number left for another copy (none given back: every \
                             numbered copy was named in the last frames); its pages read zeros"
                        )
                    });
                    return Err("no number left for another copy");
                };
                self.handed += 1;
                self.by_shadow.insert(
                    key,
                    CopyNumber::try_from(n).expect("copy index is bounded by COPIES"),
                );
                let (first, len) = section.map_or((first, len), |(at, n)| (first + at, n));
                let fills = whole_copy_fills(first, len, |page| self.copy_number(page) != 0);
                self.fill_many(
                    &fills,
                    CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES"),
                );
                let pages: Vec<u32> = fills.iter().map(|&(page, _)| page as u32).collect();
                self.copies[n] = Some(Numbered {
                    shadow: shadow.clone(),
                    id: self.handed,
                    used: std::cell::Cell::new(self.now),
                    pages,
                    section,
                });
                n
            }
        };
        let offset = shadow.offset_in(start).unwrap_or(0) - section.map_or(0, |s| s.0);
        if self.copy_number(page) == 0 {
            let off = match direct_fill_offset(offset) {
                Ok(off) => off,
                Err(fault) => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            offset,
                            "title memory by address: a page past the directory's 32-bit offsets is left unmapped"
                        )
                    });
                    return Err(fault);
                }
            };
            self.fill(
                page,
                CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES"),
                off,
            );
            if let Some(Some(c)) = self.copies.get_mut(n) {
                c.pages.push(page as u32);
            }
        }
        let revived = match self.copies.get(n) {
            Some(Some(c)) => c_used(c, self.now),
            _ => false,
        };
        self.revived |= revived;
        Ok(())
    }

    fn copy_number(&self, page: u64) -> CopyNumber {
        self.copy_numbers[page as usize]
    }

    fn fill(&mut self, page: u64, n: CopyNumber, offset: u32) {
        self.fill_many(&[(page, offset)], n);
    }

    fn fill_many(&mut self, entries: &[(u64, u32)], n: CopyNumber) {
        let number = u32::from(n);
        unsafe {
            for &(page, offset) in entries {
                self.copy_numbers[page as usize] = n;
                self.directory.1.add((page as usize) * 2 + 1).write_volatile(offset);
            }
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            for &(page, _) in entries {
                self.directory.1.add((page as usize) * 2).write_volatile(number);
            }
        }
    }

    fn empty(&mut self, page: u64) {
        let page = page as usize;
        let at = page * 2;
        self.copy_numbers[page] = 0;
        unsafe {
            let entry = self.directory.1.add(at);
            entry.write_volatile(0);
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            entry.add(1).write_volatile(0);
        }
    }

    fn number(&mut self) -> Option<usize> {
        if let Some(n) = self.free.pop() {
            return Some(usize::from(n));
        }
        if self.copies.len() < COPIES as usize {
            self.copies.push(None);
            return Some(self.copies.len() - 1);
        }
        let n = self
            .copies
            .iter()
            .enumerate()
            .filter_map(|(n, c)| c.as_ref().map(|c| (n, c)))
            .filter(|(_, c)| c.used.get() + IDLE_FRAMES <= self.now)
            .min_by_key(|(_, c)| c.used.get())
            .map(|(n, _)| n)?;
        self.give_back(n);
        self.free.pop().map(usize::from)
    }

    fn give_back(&mut self, n: usize) {
        drop(self.take_back(n));
    }

    fn take_back(&mut self, n: usize) -> Option<Numbered> {
        let c = self.copies.get_mut(n).and_then(Option::take)?;
        let number = CopyNumber::try_from(n + 1).expect("copy number is bounded by COPIES");
        for &page in &c.pages {
            if self.copy_number(u64::from(page)) == number {
                self.empty(u64::from(page));
            }
        }
        self.by_shadow.remove(&c.key());
        self.free
            .push(CopyNumber::try_from(n).expect("copy index is bounded by COPIES"));
        GIVEN_BACK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(c)
    }

    fn orphans(&mut self) -> Vec<Arc<Shadow>> {
        let now = self.now;
        let numbers: Vec<usize> = self
            .copies
            .iter()
            .enumerate()
            .filter_map(|(n, c)| c.as_ref().map(|c| (n, c)))
            .filter(|(_, c)| orphaned(Arc::strong_count(&c.shadow), c.used.get(), now))
            .map(|(n, _)| n)
            .collect();
        let gone: Vec<Arc<Shadow>> = numbers.into_iter().filter_map(|n| self.take_back(n)).map(|c| c.shadow).collect();
        if !gone.is_empty() {
            self.handed += 1;
            ORPHANS[0].fetch_add(gone.len() as u64, std::sync::atomic::Ordering::Relaxed);
            ORPHANS[1].fetch_add(gone.iter().map(|s| s.span().1).sum::<u64>(), std::sync::atomic::Ordering::Relaxed);
        }
        gone
    }

    fn take_faults(&mut self) {
        let mut pages = Vec::new();
        for i in 1..MEMORY_FAULTS as usize {
            let at = unsafe { self.faults.1.add(i) };
            let page = unsafe { at.read_volatile() };
            if page != 0 {
                pages.push(page);
                unsafe { at.write_volatile(0) };
            }
        }
        if !pages.is_empty() {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 50 {
                tracing::warn!(
                    pages = pages.len(),
                    first = format_args!("{:#x}", u64::from(pages[0]) * PAGE),
                    "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); the copies are made now"
                );
            }
        }
        for page in pages {
            let _ = self.map(u64::from(page) * PAGE);
        }
    }

    fn name(&mut self, address: u64) {
        let _ = self.map(address);
        let _ = self.map((address & !(CELL - 1)) + CELL);
    }
}

fn c_used(c: &Numbered, now: u64) -> bool {
    mark_used(&c.used, now)
}

fn mark_used(used: &std::cell::Cell<u64>, now: u64) -> bool {
    let was = used.get();
    if now > was {
        used.set(now);
        was + IDLE_FRAMES <= now
    } else {
        false
    }
}

fn memory() -> std::sync::MutexGuard<'static, Option<Memory>> {
    MEMORY.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn forget_heap(host: &HostHeap) {
    let gone = memory()
        .as_mut()
        .and_then(|m| m.heaps.remove(&(std::ptr::from_ref(host) as usize)));
    drop(gone);
}

#[cfg(feature = "diagnostics")]
static DIRECTORY_ON_CARD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(feature = "diagnostics")]
pub(crate) fn directory_in_pc() -> Option<bool> {
    match DIRECTORY_ON_CARD.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn where_text() -> String {
    let guard = memory();
    let Some(m) = guard.as_ref() else {
        return "directory not made yet".into();
    };
    let mut by: Vec<(&'static str, u64, u64, u64, u64)> = Vec::new();
    for c in m.copies.iter().flatten() {
        let (_, len) = c.span();
        let now = c.used.get() == m.now;
        let place = c.shadow.placement();
        match by.iter_mut().find(|b| b.0 == place) {
            Some(b) => {
                b.1 += 1;
                b.2 += len;
                b.3 += u64::from(now);
                b.4 += if now { len } else { 0 };
            }
            None => by.push((place, 1, len, u64::from(now), if now { len } else { 0 })),
        }
    }
    let copies: Vec<String> = by
        .iter()
        .map(|(p, n, len, n_now, len_now)| {
            format!("{p} {n} ({:.1} MB; named this frame {n_now}, {:.1} MB)", *len as f64 / 1e6, *len_now as f64 / 1e6)
        })
        .collect();
    format!(
        "directory {}, fault notes {}, numbered copies by placement: {}",
        crate::host::heap_kind(&m.directory.0),
        crate::host::heap_kind(&m.faults.0),
        copies.join(", ")
    )
}

#[cfg(feature = "diagnostics")]
pub(crate) fn numbered() -> (usize, usize, u32, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let (now, recent) = memory().as_ref().map_or((0, 0), |m| {
        let now = crate::frame::current();
        let live = m.copies.iter().flatten();
        (live.clone().count(), live.filter(|c| c.used.get() + IDLE_FRAMES > now).count())
    });
    (now, recent, COPIES, GIVEN_BACK.swap(0, Relaxed), NO_NUMBER.swap(0, Relaxed))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if memory().is_none() {
        return;
    }
    let (copies, recent, cap, given_back, no_number) = numbered();
    let w: [u64; 5] = std::array::from_fn(|i| WHOLE[i].swap(0, Relaxed));
    let per = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / frames / (1 << 20) as f64;
    tracing::debug!(
        "  title memory by address: numbered copies {copies} of {cap}, {recent} of them named in the last \
         {IDLE_FRAMES} frames; per frame {:.1} numbers given back, {:.1} pages left without a copy for want of a \
         number, {:.1} lists looked over the numbered copies and brought {:.0} copies up to date ({:.1} MB), left \
         out {:.0} named by none in the last {IDLE_FRAMES} frames ({:.1} MB)",
        per(given_back),
        per(no_number),
        per(w[W_LISTS]),
        per(w[W_REFRESHED]),
        mb(w[W_REFRESHED + 1]),
        per(w[W_IDLE]),
        mb(w[W_IDLE + 1]),
    );
}

pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    constants: &[u32],
    writes: bool,
) -> Option<Ready> {
    let mut let_go = LetGo(Vec::new());
    let mut guard = memory();
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    m.now = frame;
    m.revived = false;
    if m.frame != frame {
        m.frame = frame;
        m.refused.clear();
        m.take_faults();
        if orphans_let_go() {
            let_go.0.extend(m.orphans());
        }
    }
    for &address in addresses {
        m.name(address);
    }
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0xFF).contains(&high)
            && c >= 0x1_0000
        {
            m.name(u64::from(c) | u64::from(high) << 32);
        }
        if c >= 0x0100_0000 {
            m.name(u64::from(c) << 8);
        }
    }
    let revived = std::mem::take(&mut m.revived);
    let key = std::ptr::from_ref(heap) as usize;
    if !m.heaps.contains_key(&key) {
        let base = heap.dynamic(COPIES + 1)?;
        heap.null_raw_uav_at(base);
        m.heaps.insert(key, HeapRun { base, shown: Vec::new(), handed: 0 });
    }
    let (handed, copies) = (m.handed, &m.copies);
    let run = m.heaps.get_mut(&key)?;
    if run.handed != handed {
        run.shown.resize(copies.len(), 0);
        for (n, c) in copies.iter().enumerate() {
            let id = c.as_ref().map_or(0, |c| c.id);
            if run.shown[n] == id {
                continue;
            }
            match c {
                Some(c) => {
                    let (_, len) = c.span();
                    let at = c.section.map_or(0, |s| s.0);
                    heap.raw_uav_at(run.base + 1 + n as u32, &c.shadow.buffer, at, len);
                }
                None => heap.null_raw_uav_at(run.base + 1 + n as u32),
            }
            run.shown[n] = id;
        }
        run.handed = handed;
    }
    let base = run.base;
    const READ: usize = usize::MAX - 0x6d;
    let first_read = list.first_use(READ);
    let key = |kind: usize, value: u64| 3 << 62 | kind << 59 | (value as usize & ((1 << 59) - 1));
    let looks = [(0, 2, true), (1, 3, writes)];
    let now = m.now;
    for (epoch, each, wanted) in looks {
        if !wanted {
            continue;
        }
        if !list.first_use(key(epoch, m.handed)) && !revived {
            continue;
        }
        let count = |w: usize, bytes: u64| {
            WHOLE[w].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            WHOLE[w + 1].fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        };
        if each == 2 {
            WHOLE[W_LISTS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        for c in m.copies.iter().flatten() {
            let (start, len) = c.span();
            if c.used.get() + IDLE_FRAMES <= now {
                if each == 2 && list.first_use(key(4, c.id)) {
                    count(W_IDLE, len);
                }
                if each == 3 {
                    c.shadow.card_may_write();
                }
                continue;
            }
            if !list.first_use(key(each, c.id)) {
                continue;
            }
            if each == 2 {
                count(W_REFRESHED, len);
                c.shadow.refresh(list, start, len, Ask::sizeless(Who::RtWhole));
            } else if c.shadow.uploaded() {
                crate::bufobj::directory_declared();
            } else if c.shadow.writes_stay() {
                list.hold_copy(&c.shadow);
            } else {
                c.shadow.gpu_writes(list, start, len);
            }
        }
    }
    if first_read {
        list.keep(&m.directory.0);
        list.keep(&m.faults.0);
    }
    Some(Ready { directory: m.directory.2, faults: m.faults.2, base })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_longer_than_a_raw_view_are_numbered_by_section() {
        assert_eq!(section_of(0x1000, PAGE, 0x1000, false), None);
        assert_eq!(section_of(0, SECTION, SECTION - PAGE, false), None);
        assert_eq!(section_of(0, VIEW_MOST, VIEW_MOST - PAGE, false), None);
        assert_eq!(section_of(0, 4096, 0, true), Some((0, 4096)));
        assert_eq!(section_of(0x8000, 4096, 0x8000, true), Some((0, 4096)));
        let len = 5 * SECTION + PAGE;
        assert_eq!(section_of(0, len, PAGE, false), Some((0, SECTION)));
        assert_eq!(section_of(0, len, SECTION + PAGE, false), Some((SECTION, SECTION)));
        assert_eq!(section_of(0, len, 5 * SECTION + PAGE, false), Some((5 * SECTION, PAGE)));
        assert_eq!(section_of(0, VIEW_MOST + PAGE, VIEW_MOST, false), Some((VIEW_MOST, PAGE)));
        assert!(SECTION <= VIEW_MOST);
        assert!(SECTION / 4 <= 1 << 27);
        assert!(SECTION <= u64::from(u32::MAX));
    }

    #[test]
    fn reviving_an_idle_copy_is_said_once() {
        let used = std::cell::Cell::new(100);
        assert!(!mark_used(&used, 100));
        assert_eq!(used.get(), 100);
        assert!(!mark_used(&used, 107), "7 frames, not idle yet");
        assert_eq!(used.get(), 107, "named again, so the idle clock restarts");
        let idle = std::cell::Cell::new(100);
        assert!(mark_used(&idle, 108), "idle 8 frames, named again");
        assert!(!mark_used(&idle, 108), "named once in a frame: said once");
        assert_eq!(idle.get(), 108);
        assert!(!mark_used(&idle, 115), "7 frames after named at 108");
        assert_eq!(idle.get(), 115);
        let again = std::cell::Cell::new(107);
        assert!(mark_used(&again, 115), "idle 8 frames from 107");
        assert_eq!(again.get(), 115);
        let later = std::cell::Cell::new(200);
        assert!(!mark_used(&later, 150));
        assert_eq!(later.get(), 200);
    }

    #[test]
    fn directory_offsets_fit_or_stay_unmapped() {
        assert_eq!(directory_offset(0), Some(0));
        assert_eq!(directory_offset(u64::from(u32::MAX)), Some(u32::MAX));
        assert_eq!(directory_offset(1 << 32), None);
        assert_eq!(directory_offset(u64::MAX), None);
    }

    #[test]
    fn a_whole_copy_past_the_directory_offsets_leaves_the_page_unmapped() {
        let fills = whole_copy_fills(0, (1 << 32) + PAGE, |_| false);
        assert!(fills.contains(&(0, 0)));
        assert!(fills.contains(&((1 << 16) - 1, 0xffff_0000)));
        assert!(
            !fills.iter().any(|&(page, _)| page == 1 << 16),
            "the page at offset 1 << 32 stays unmapped"
        );
        assert_eq!(whole_copy_fills(0, 2 * PAGE, |page| page == 1), vec![(0, 0)]);
        let last = (u64::from(MEMORY_PAGES) - 1) * PAGE;
        assert!(whole_copy_fills(last, PAGE, |_| false).is_empty());
    }

    #[test]
    fn the_direct_address_path_faults_past_the_directory_offsets() {
        assert_eq!(direct_fill_offset(0), Ok(0));
        assert_eq!(direct_fill_offset(u64::from(u32::MAX)), Ok(u32::MAX));
        assert_eq!(
            direct_fill_offset(1 << 32),
            Err("past the directory's 32-bit offsets")
        );
        assert_eq!(
            direct_fill_offset(u64::MAX),
            Err("past the directory's 32-bit offsets")
        );
    }

    #[test]
    fn a_numbered_copy_another_holder_has_keeps_its_number() {
        for holders in [2, 3, 64] {
            assert!(!orphaned(holders, 0, 0), "{holders} holders, named this frame");
            assert!(!orphaned(holders, 0, IDLE_FRAMES), "{holders} holders, idle");
            assert!(!orphaned(holders, 0, u64::from(u32::MAX)), "{holders} holders, idle for a run");
        }
    }

    #[test]
    fn a_numbered_copy_only_the_table_holds_goes_once_idle() {
        let used = 100;
        for now in used..used + IDLE_FRAMES {
            assert!(!orphaned(1, used, now), "named in frame {used}, asked in frame {now}");
        }
        assert!(orphaned(1, used, used + IDLE_FRAMES));
        assert!(orphaned(1, used, used + 10 * IDLE_FRAMES));
        assert!(!orphaned(1, used, used - 1));
    }
}
