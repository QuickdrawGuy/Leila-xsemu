use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, K32GetWsChangesEx, K32InitializeProcessForWsWatch, PROCESS_MEMORY_COUNTERS,
    PSAPI_WS_WATCH_INFORMATION_EX,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const EACH: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_millis(2);
const MAP_EACH: u64 = 12;

#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_FAULT_LOG"))
}

static FRAMES: AtomicU64 = AtomicU64::new(0);
static GUARDED: AtomicU64 = AtomicU64::new(0);
static WATCHED: AtomicU64 = AtomicU64::new(0);
static COMPARED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static KERNEL: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];
const WHERE: [&str; 4] = ["the streaming arena", "the fed heap", "views of title pages", "other title memory"];

pub(crate) fn frames(n: f64) {
    if !on() {
        return;
    }
    FRAMES.fetch_add(n as u64, Relaxed);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("leila-fault-log".into()).spawn(watch) {
            tracing::warn!("page faults: no thread to watch them: {e}");
        }
    });
}

#[inline]
pub(crate) fn guarded_write() {
    if on() {
        GUARDED.fetch_add(1, Relaxed);
    }
}

#[inline]
pub(crate) fn watched(pages: usize) {
    if on() {
        WATCHED.fetch_add(pages as u64, Relaxed);
    }
}

pub(crate) fn compared(len: usize, changed: usize) {
    COMPARED[0].fetch_add(1, Relaxed);
    COMPARED[1].fetch_add(u64::from(changed > 0), Relaxed);
    COMPARED[2].fetch_add(len as u64, Relaxed);
    COMPARED[3].fetch_add(changed as u64, Relaxed);
}

#[inline]
pub(crate) fn kernel_read(at: usize, len: usize) {
    if !on() {
        return;
    }
    let place = if crate::pager::in_arena(at, len) {
        0
    } else if crate::heapfeed::holds(at as u64, 1) {
        1
    } else if crate::titleviews::shown(at, len) {
        2
    } else {
        3
    };
    KERNEL[place][0].fetch_add(1, Relaxed);
    KERNEL[place][1].fetch_add(len as u64, Relaxed);
}

const KINDS: [&str; 8] = [
    "the streaming arena",
    "the fed heap",
    "views of title pages",
    "other memory at console addresses",
    "write-combined host memory",
    "private host memory",
    "mapped host memory",
    "a module's image",
];
const HOST: usize = 1 << 40;
const KERNEL_FROM: usize = 1 << 47;

const IN_KERNEL: usize = 1;
const IN_NONE: usize = 0;

#[derive(Default)]
struct Noted {
    all: u64,
    hard: u64,
    again: u64,
    pairs: HashMap<(usize, usize), (u64, u64)>,
    code: HashMap<usize, u64>,
    threads: HashMap<usize, u64>,
    pages: HashSet<usize>,
    regions: BTreeMap<usize, (usize, usize)>,
    modules: HashMap<usize, usize>,
}

impl Noted {
    fn clear(&mut self) {
        (self.all, self.hard, self.again) = (0, 0, 0);
        self.pairs.clear();
        self.code.clear();
        self.threads.clear();
        self.pages.clear();
        self.regions.clear();
        self.modules.clear();
    }

    fn note(&mut self, code: usize, at: usize, thread: usize, module: impl FnOnce(usize) -> usize, kind: impl FnOnce(usize) -> (usize, usize, usize)) {
        self.all += 1;
        self.hard += u64::from(at & 1 == 0);
        let at = at & !1;
        let again = !self.pages.insert(at >> 12);
        self.again += u64::from(again);
        *self.code.entry(code).or_default() += 1;
        *self.threads.entry(thread).or_default() += 1;
        let module = *self.modules.entry(code >> 16).or_insert_with(|| module(code));
        let known = self.regions.range(..=at).next_back().map(|(_, &region)| region);
        let kind = match known {
            Some((end, kind)) if at < end => kind,
            _ => {
                let (start, end, kind) = kind(at);
                if start < end {
                    self.regions.insert(start, (end, kind));
                }
                kind
            }
        };
        let pair = self.pairs.entry((module, kind)).or_default();
        pair.0 += 1;
        pair.1 += u64::from(again);
    }
}

fn kind_of(at: usize) -> (usize, usize, usize) {
    use windows_sys::Win32::System::Memory::{
        MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    let page = at & !0xFFF;
    let one = |kind| (page, page.saturating_add(0x1000), kind);
    if crate::pager::in_arena(at, 1) {
        return one(0);
    }
    if crate::heapfeed::holds(at as u64, 1) {
        return one(1);
    }
    if at < HOST {
        return one(if crate::titleviews::shown(page, 0x1000) { 2 } else { 3 });
    }
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { VirtualQuery(page as *const _, &mut m, size_of_val(&m)) } == 0 {
        return one(5);
    }
    let kind = if m.Type == MEM_IMAGE {
        7
    } else if m.Type == MEM_MAPPED {
        6
    } else if m.Protect & PAGE_WRITECOMBINE != 0 {
        4
    } else {
        5
    };
    let start = m.BaseAddress as usize;
    (start, start.saturating_add(m.RegionSize), kind)
}

fn module_of(code: usize) -> usize {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
    };
    if code >= KERNEL_FROM {
        return IN_KERNEL;
    }
    let mut module = std::ptr::null_mut();
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            code as *const u16,
            &mut module,
        )
    };
    if found == 0 { IN_NONE } else { module as usize }
}

fn module_name(base: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    match base {
        IN_KERNEL => return "the kernel".into(),
        IN_NONE => return "code in no module (the title's, and made code)".into(),
        _ => {}
    }
    let mut path = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(base as _, path.as_mut_ptr(), path.len() as u32) } as usize;
    file_name(&String::from_utf16_lossy(&path[..n.min(path.len())]))
}

fn file_name(path: &str) -> String {
    match path.rsplit(['\\', '/']).next() {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => "a module gone".into(),
    }
}

fn highest<K: Copy + Ord>(map: &HashMap<K, u64>, most: usize) -> Vec<(K, u64)> {
    let mut all: Vec<(K, u64)> = map.iter().map(|(&k, &n)| (k, n)).collect();
    all.sort_unstable_by_key(|&(k, n)| (std::cmp::Reverse(n), k));
    all.truncate(most);
    all
}

fn counters() -> PROCESS_MEMORY_COUNTERS {
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c
}

fn watch() {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS, GetLastError};
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    let watching = unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        K32InitializeProcessForWsWatch(GetCurrentProcess()) != 0
    };
    if watching {
        tracing::info!("page faults: watched and reported every {} s (LEILA_FAULT_LOG=1)", EACH.as_secs());
    } else {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "page faults: the system does not watch them; only the counts beside are reported"
        );
    }
    let mut noted = Noted::default();
    let mut found = vec![PSAPI_WS_WATCH_INFORMATION_EX::default(); 4096];
    let mut said = false;
    let mut last = (Instant::now(), counters().PageFaultCount, crate::pager::churn(), crate::mips::given_up_bytes());
    let mut reports = 0u64;
    loop {
        std::thread::sleep(LOOK);
        if watching {
            let mut bytes = size_of_val(&found[..]) as u32;
            if unsafe { K32GetWsChangesEx(GetCurrentProcess(), found.as_mut_ptr(), &mut bytes) } != 0 {
                for entry in found.iter_mut() {
                    if entry.BasicInfo.FaultingPc.is_null() {
                        break;
                    }
                    let e = std::mem::take(entry);
                    let (code, at) = (e.BasicInfo.FaultingPc as usize, e.BasicInfo.FaultingVa as usize);
                    noted.note(code, at, e.FaultingThreadId, module_of, kind_of);
                }
            } else {
                match unsafe { GetLastError() } {
                    ERROR_NO_MORE_ITEMS => {}
                    ERROR_INSUFFICIENT_BUFFER if found.len() < 1 << 18 => {
                        let more = found.len() * 2;
                        found.resize(more, PSAPI_WS_WATCH_INFORMATION_EX::default());
                    }
                    error => {
                        if !std::mem::replace(&mut said, true) {
                            tracing::warn!(error, "page faults: the system's notes could not be read (said once)");
                        }
                    }
                }
            }
        }
        let seconds = last.0.elapsed();
        if seconds < EACH {
            continue;
        }
        let now = (Instant::now(), counters(), crate::pager::churn(), crate::mips::given_up_bytes());
        let faults = u64::from(now.1.PageFaultCount.wrapping_sub(last.1));
        let frames = FRAMES.swap(0, Relaxed).max(1) as f64;
        report_faults(&noted, faults, seconds.as_secs_f64(), frames);
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        let each = |i: usize| mb(now.2[i].saturating_sub(last.2[i])) / frames;
        let kernel: Vec<String> = KERNEL
            .iter()
            .zip(WHERE)
            .map(|(k, name)| {
                let [n, b] = k.each_ref().map(|c| c.swap(0, Relaxed));
                format!("{name} {:.1} ({:.3} MB)", n as f64 / frames, mb(b) / frames)
            })
            .collect();
        let c = COMPARED.each_ref().map(|c| c.swap(0, Relaxed));
        tracing::info!(
            "memory beside the faults: {:.0} MB private, {:.0} MB resident; a frame: the streaming arena committed {:.2} MB \
             and gave back {:.2} MB ({:.0} MB committed now), {:.2} MB of loaded textures' pages given up; read through the \
             kernel: {}; closes of mirrored buffers {:.1}, {:.1} of them changed, {:.2} MB compared, {:.3} MB in blocks \
             that differ",
            mb(now.1.PagefileUsage as u64),
            mb(now.1.WorkingSetSize as u64),
            each(0),
            each(1),
            mb(now.2[2]),
            mb(now.3.saturating_sub(last.3)) / frames,
            kernel.join(", "),
            c[0] as f64 / frames,
            c[1] as f64 / frames,
            mb(c[2]) / frames,
            mb(c[3]) / frames,
        );
        reports += 1;
        if reports.is_multiple_of(MAP_EACH) {
            let _ = std::thread::Builder::new().name("leila-memory-map".into()).spawn(|| {
                for line in memory_map() {
                    tracing::info!("{line}");
                }
            });
        }
        noted.clear();
        last = (now.0, now.1.PageFaultCount, now.2, now.3);
    }
}

fn report_faults(noted: &Noted, faults: u64, seconds: f64, frames: f64) {
    let share = |n: u64| n as f64 * 100.0 / noted.all.max(1) as f64;
    tracing::info!(
        "page faults: {:.0} a second, {:.0} a frame; {} of {faults} noted: {:.1}% waited for the disk, {:.1}% were of a page \
         noted before in these {seconds:.0} s; beside them a frame: {:.1} writes into guarded blocks, {:.1} pages the write \
         watch reported",
        faults as f64 / seconds,
        faults as f64 / frames,
        noted.all,
        share(noted.hard),
        share(noted.again),
        GUARDED.swap(0, Relaxed) as f64 / frames,
        WATCHED.swap(0, Relaxed) as f64 / frames,
    );
    if noted.all == 0 {
        return;
    }
    let mut names: HashMap<usize, String> = HashMap::new();
    let mut name = |base: usize| names.entry(base).or_insert_with(|| module_name(base)).clone();
    let mut pairs: Vec<_> = noted.pairs.iter().map(|(&k, &v)| (k, v)).collect();
    pairs.sort_unstable_by_key(|&(k, v)| (std::cmp::Reverse(v.0), k));
    let by_place: Vec<String> = pairs
        .iter()
        .take(20)
        .map(|&((module, kind), (n, again))| {
            format!("{} in {} {:.1}% ({:.1}% again)", name(module), KINDS[kind], share(n), again as f64 * 100.0 / n as f64)
        })
        .collect();
    tracing::info!("page faults by whose code and what memory: {}", by_place.join("; "));
    let by_code: Vec<String> = highest(&noted.code, 32)
        .into_iter()
        .map(|(code, n)| {
            let base = noted.modules.get(&(code >> 16)).copied().unwrap_or(IN_NONE);
            let base = if base == IN_KERNEL { return format!("the kernel {:.1}%", share(n)) } else { base };
            format!("{}+{:#x} {:.1}%", name(base), code - base, share(n))
        })
        .collect();
    tracing::info!("page faults by code: {}", by_code.join("; "));
    let by_thread: Vec<String> = highest(&noted.threads, 16)
        .into_iter()
        .map(|(id, n)| format!("{id} {} {:.1}%", crate::framewaits::thread_name(id as u32), share(n)))
        .collect();
    tracing::info!("page faults by thread: {}", by_thread.join("; "));
}

fn in_memory(asked: &mut Vec<[usize; 2]>, stands: &mut Vec<(usize, u64)>, present: &mut [u64; 10]) {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let ok = unsafe {
        K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32)
    } != 0;
    if ok {
        for (a, &(kind, bytes)) in asked.iter().zip(stands.iter()) {
            if a[1] & 1 != 0 {
                present[kind] += bytes;
            }
        }
    }
    asked.clear();
    stands.clear();
}

pub(crate) fn memory_map() -> [String; 2] {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE,
        VirtualQuery,
    };
    const KINDS: [&str; 10] = [
        "the title's heaps (private, console addresses)",
        "views of the title's pages (mapped, console addresses)",
        "the title's page pool (mapped, 1 GB and more)",
        "process heap segments (private, 15.8 MB each)",
        "windows of title memory and other 4 MiB allocations",
        "write-combined (buffers shared with the card)",
        "other private allocations of 1 MB and more",
        "other private allocations under 1 MB",
        "files and other mappings at host addresses",
        "programs and libraries",
    ];
    const HOST: usize = 1 << 40;
    const STEP: usize = 64 << 10;
    let started = std::time::Instant::now();
    type Region = (usize, usize, usize, bool, u32, u32);
    let mut regions: Vec<Region> = Vec::new();
    let mut at = 0usize;
    loop {
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State != MEM_FREE {
            regions.push((
                m.AllocationBase as usize,
                m.BaseAddress as usize,
                m.RegionSize,
                m.State == MEM_COMMIT,
                m.Type,
                m.Protect,
            ));
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    let mut whole: HashMap<usize, usize> = HashMap::new();
    for r in &regions {
        *whole.entry(r.0).or_default() += r.2;
    }
    let kind = |r: &Region| -> usize {
        let size = whole.get(&r.0).copied().unwrap_or(0);
        let console = r.0 < HOST;
        if r.4 == MEM_IMAGE {
            9
        } else if r.4 == MEM_MAPPED {
            match (console, size >= 1 << 30) {
                (false, _) => 8,
                (true, true) => 2,
                (true, false) => 1,
            }
        } else if console {
            0
        } else if size == 0xfd_0000 {
            3
        } else if size == 4 << 20 {
            4
        } else if r.5 & PAGE_WRITECOMBINE != 0 {
            5
        } else if size >= 1 << 20 {
            6
        } else {
            7
        }
    };
    let mut committed = [0u64; 10];
    let mut present = [0u64; 10];
    let mut asked: Vec<[usize; 2]> = Vec::with_capacity(4096);
    let mut stands: Vec<(usize, u64)> = Vec::with_capacity(4096);
    for r in regions.iter().filter(|r| r.3) {
        let k = kind(r);
        committed[k] += r.2 as u64;
        let mut offset = 0;
        while offset < r.2 {
            asked.push([r.1 + offset, 0]);
            stands.push((k, STEP.min(r.2 - offset) as u64));
            if asked.len() == 4096 {
                in_memory(&mut asked, &mut stands, &mut present);
            }
            offset += STEP;
        }
    }
    if !asked.is_empty() {
        in_memory(&mut asked, &mut stands, &mut present);
    }
    let text: Vec<String> = (0..KINDS.len())
        .filter(|&k| committed[k] > 0)
        .map(|k| format!("{} {} MB ({} MB in memory)", KINDS[k], committed[k] >> 20, present[k] >> 20))
        .collect();
    let by_kind = format!(
        "memory map ({} regions, {} ms): {}",
        regions.len(),
        started.elapsed().as_millis(),
        text.join("; ")
    );
    let mut by_allocation: HashMap<usize, (usize, u64)> = HashMap::new();
    for r in regions.iter().filter(|r| r.3) {
        let k = kind(r);
        if k == 5 || k == 6 {
            by_allocation.entry(r.0).or_insert((k, 0)).1 += r.2 as u64;
        }
    }
    let mut groups: HashMap<(usize, usize), (u64, u64)> = HashMap::new();
    for (base, &(k, bytes)) in &by_allocation {
        let group = groups.entry((k, whole.get(base).copied().unwrap_or(0))).or_default();
        group.0 += 1;
        group.1 += bytes;
    }
    let mut groups: Vec<((usize, usize), (u64, u64))> = groups.into_iter().collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.1.1));
    let biggest: Vec<String> = groups
        .iter()
        .take(20)
        .map(|&((k, size), (n, bytes))| {
            format!(
                "{n} of {:.2} MB{}: {} MB",
                size as f64 / (1 << 20) as f64,
                if k == 5 { " write-combined" } else { "" },
                bytes >> 20
            )
        })
        .collect();
    let by_size = format!(
        "memory map, other private allocations by size, the {} biggest groups of {} (committed): {}",
        biggest.len(),
        groups.len(),
        biggest.join("; ")
    );
    [by_kind, by_size]
}

#[cfg(test)]
mod tests {
    use super::{Noted, file_name, highest};
    use std::collections::HashMap;

    #[test]
    fn a_fault_is_counted_by_code_memory_and_thread() {
        let mut noted = Noted::default();
        let asked = std::cell::Cell::new((0, 0));
        let mut fault = |code: usize, at: usize, thread: usize| {
            noted.note(
                code,
                at,
                thread,
                |code| {
                    asked.set((asked.get().0 + 1, asked.get().1));
                    code & !0xF_FFFF
                },
                |at| {
                    asked.set((asked.get().0, asked.get().1 + 1));
                    if at < 0x20_0000 { (0x10_0000, 0x20_0000, 5) } else { (0x20_0000, 0x30_0000, 4) }
                },
            );
        };
        fault(0x40_0010, 0x10_0001, 7);
        fault(0x40_0010, 0x10_0ff1, 7);
        fault(0x40_0020, 0x11_0000, 8);
        fault(0x50_0000, 0x20_0001, 8);
        assert_eq!(asked.get(), (2, 2));
        assert_eq!((noted.all, noted.hard, noted.again), (4, 1, 1));
        assert_eq!(noted.pairs[&(0x40_0000, 5)], (3, 1));
        assert_eq!(noted.pairs[&(0x50_0000, 4)], (1, 0));
        assert_eq!(noted.code[&0x40_0010], 2);
        assert_eq!((noted.threads[&7], noted.threads[&8]), (2, 2));
        noted.clear();
        assert_eq!((noted.all, noted.pages.len(), noted.regions.len()), (0, 0, 0));
    }

    #[test]
    fn a_range_ends_before_the_next_address() {
        let mut noted = Noted::default();
        for at in [0x1000usize, 0x2000] {
            noted.note(0x10, at | 1, 1, |_| 0, |at| (at, at + 0x1000, at >> 12));
        }
        assert_eq!(noted.pairs[&(0, 1)].0, 1);
        assert_eq!(noted.pairs[&(0, 2)].0, 1);
    }

    #[test]
    fn a_name_has_no_folder() {
        assert_eq!(file_name("C:\\a\\b\\x.dll"), "x.dll");
        assert_eq!(file_name("x.dll"), "x.dll");
        assert_eq!(file_name(""), "a module gone");
    }

    #[test]
    fn the_highest_come_first() {
        let map = HashMap::from([(1usize, 5u64), (2, 9), (3, 5), (4, 1)]);
        assert_eq!(highest(&map, 3), [(2, 9), (1, 5), (3, 5)]);
    }
}
