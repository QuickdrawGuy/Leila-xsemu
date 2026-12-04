use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const HOST: usize = 1 << 40;
const BIGGEST: usize = 4;

static HEAP_BLOCKS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static SECTIONS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static TITLE_PRIVATE: AtomicU64 = AtomicU64::new(0);
static WALKED: AtomicBool = AtomicBool::new(false);

pub fn title_own() -> Option<u64> {
    WALKED.load(Relaxed).then(|| {
        own_sum(TITLE_PRIVATE.load(Relaxed), crate::inplace::live_section_bytes(), HEAP_BLOCKS[1].load(Relaxed))
    })
}

fn own_sum(private: u64, sections: u64, heap: u64) -> u64 {
    private.saturating_add(sections).saturating_add(heap)
}

pub fn heap_block(size: usize, made: bool) {
    if made {
        HEAP_BLOCKS[0].fetch_add(1, Relaxed);
        HEAP_BLOCKS[1].fetch_add(size as u64, Relaxed);
    } else {
        HEAP_BLOCKS[0].fetch_sub(1, Relaxed);
        HEAP_BLOCKS[1].fetch_sub(size as u64, Relaxed);
    }
}

pub fn section_made(bytes: u64) {
    SECTIONS[0].fetch_add(1, Relaxed);
    SECTIONS[1].fetch_add(bytes, Relaxed);
}

static CARD_MAPPED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn card_mapped() -> Option<u64> {
    CARD_MAPPED.load(Relaxed).checked_sub(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Private,
    Mapped,
    Image,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Region {
    pub(crate) base: usize,
    pub(crate) size: u64,
    pub(crate) kind: Kind,
    pub(crate) wc: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Census {
    pub(crate) regions: u64,
    pub(crate) private: [u64; 2],
    pub(crate) write_combined: u64,
    pub(crate) mapped: [u64; 2],
    pub(crate) image: u64,
    pub(crate) biggest: Vec<(usize, u64, Kind)>,
}

pub(crate) fn tally(regions: impl IntoIterator<Item = Region>, in_title: impl Fn(usize) -> bool) -> Census {
    let mut c = Census::default();
    for r in regions {
        c.regions += 1;
        let title = r.kind != Kind::Image && in_title(r.base);
        match (r.kind, title) {
            (Kind::Private, true) => c.private[0] += r.size,
            (Kind::Private, false) => {
                c.private[1] += r.size;
                if r.wc {
                    c.write_combined += r.size;
                }
            }
            (Kind::Mapped, true) => c.mapped[0] += r.size,
            (Kind::Mapped, false) => c.mapped[1] += r.size,
            (Kind::Image, _) => c.image += r.size,
        }
        if !title && r.kind != Kind::Image {
            let at = c.biggest.partition_point(|&(_, b, _)| b >= r.size);
            if at < BIGGEST {
                c.biggest.insert(at, (r.base, r.size, r.kind));
                c.biggest.truncate(BIGGEST);
            }
        }
    }
    c
}

fn committed_regions() -> Vec<Region> {
    use crate::memcalls::sys::{
        MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    let mut out = Vec::new();
    let mut at = 0usize;
    loop {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let read = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if read == 0 || info.RegionSize == 0 {
            break;
        }
        if info.State == MEM_COMMIT {
            let kind = match info.Type {
                MEM_PRIVATE => Some(Kind::Private),
                MEM_MAPPED => Some(Kind::Mapped),
                MEM_IMAGE => Some(Kind::Image),
                _ => None,
            };
            if let Some(kind) = kind {
                let wc = info.Protect & PAGE_WRITECOMBINE != 0;
                out.push(Region { base: info.BaseAddress as usize, size: info.RegionSize as u64, kind, wc });
            }
        }
        match (info.BaseAddress as usize).checked_add(info.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    out
}

pub(crate) fn process_memory() -> (u64, u64) {
    use crate::memcalls::ps::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

pub(crate) fn system_memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullAvailPhys, m.ullAvailPageFile)
}

fn heaps() -> (u64, u64, usize) {
    use crate::memcalls::sys::{GetProcessHeaps, HEAP_SUMMARY, HeapSummary};
    unsafe {
        let n = GetProcessHeaps(0, std::ptr::null_mut()) as usize;
        let mut handles = vec![std::ptr::null_mut(); n + 8];
        let n = (GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) as usize).min(handles.len());
        let (mut allocated, mut committed) = (0u64, 0u64);
        for &h in &handles[..n] {
            let mut s: HEAP_SUMMARY = std::mem::zeroed();
            s.cb = size_of::<HEAP_SUMMARY>() as u32;
            if HeapSummary(h, 0, &mut s) != 0 {
                allocated += s.cbAllocated as u64;
                committed += s.cbCommitted as u64;
            }
        }
        (allocated, committed, n)
    }
}

fn heap_walk() -> Option<String> {
    use crate::memcalls::sys::{
        GetProcessHeap, GetProcessHeaps, HeapLock, HeapUnlock, HeapWalk, PROCESS_HEAP_ENTRY,
    };
    const PROCESS_HEAP_ENTRY_BUSY: u16 = 0x0004;
    let mb = |b: u64| b >> 20;
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if last != 0 && now.saturating_sub(last) < 60_000 {
        return None;
    }
    LAST.store(now.max(1), Relaxed);
    let began = std::time::Instant::now();
    let mut per_heap: Vec<(u64, u64, bool)> = Vec::new();
    let mut classes = [(0u64, 0u64); 40];
    unsafe {
        let own = GetProcessHeap();
        let n = GetProcessHeaps(0, std::ptr::null_mut()) as usize;
        let mut handles = vec![std::ptr::null_mut(); n + 8];
        let n = (GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) as usize).min(handles.len());
        for &h in &handles[..n] {
            if HeapLock(h) == 0 {
                continue;
            }
            let mut e: PROCESS_HEAP_ENTRY = std::mem::zeroed();
            let (mut blocks, mut bytes) = (0u64, 0u64);
            while HeapWalk(h, &mut e) != 0 {
                if e.wFlags & PROCESS_HEAP_ENTRY_BUSY != 0 {
                    let size = e.cbData as u64;
                    blocks += 1;
                    bytes += size;
                    let class = (64 - size.max(1).leading_zeros()) as usize;
                    let c = &mut classes[class.min(39)];
                    c.0 += 1;
                    c.1 += size;
                }
            }
            HeapUnlock(h);
            per_heap.push((bytes, blocks, h == own));
        }
    }
    per_heap.sort_by_key(|h| std::cmp::Reverse(h.0));
    let heaps: Vec<String> = per_heap
        .iter()
        .take(5)
        .map(|&(bytes, blocks, own)| format!("{} MB in {blocks} blocks{}", mb(bytes), if own { " (the process's own)" } else { "" }))
        .collect();
    let mut by_class: Vec<(usize, (u64, u64))> = classes.iter().copied().enumerate().filter(|(_, c)| c.1 > 0).collect();
    by_class.sort_by_key(|c| std::cmp::Reverse(c.1.1));
    let sizes: Vec<String> = by_class
        .iter()
        .take(8)
        .map(|&(class, (n, bytes))| {
            let from = if class == 0 { 0 } else { 1u64 << (class - 1) };
            format!("{} MB in {n} blocks of {}..{} KiB", mb(bytes), from >> 10, (1u64 << class) >> 10)
        })
        .collect();
    Some(format!(
        "; walked in {} ms: heaps {}; by size {}",
        began.elapsed().as_millis(),
        heaps.join(", "),
        sizes.join(", ")
    ))
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LEILA_PROCESS_MEMORY").is_some_and(|v| v == "1")
            || std::env::var("LEILA_TITLE_MEMORY").is_ok_and(|v| v.trim().eq_ignore_ascii_case("own"))
    })
}

fn walk_due() -> bool {
    static EVERY_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let every = *EVERY_MS.get_or_init(|| {
        std::env::var("LEILA_PROCESS_MEMORY_S").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60) * 1000
    });
    let now = crate::host::now_ms().max(1);
    let last = LAST.load(Relaxed);
    if last != 0 && now.saturating_sub(last) < every {
        return false;
    }
    LAST.store(now, Relaxed);
    true
}

pub(crate) fn line() {
    static WALKING: AtomicBool = AtomicBool::new(false);
    if !on() || !walk_due() || WALKING.swap(true, Relaxed) {
        return;
    }
    let started = std::thread::Builder::new().name("leila-process-memory".into()).spawn(|| {
        log();
        WALKING.store(false, Relaxed);
    });
    if started.is_err() {
        WALKING.store(false, Relaxed);
    }
}

fn log() {
    static N: AtomicU64 = AtomicU64::new(0);
    let started = std::time::Instant::now();
    let (working, private) = process_memory();
    let census = tally(committed_regions(), |at| at < HOST);
    TITLE_PRIVATE.store(census.private[0], Relaxed);
    WALKED.store(true, Relaxed);
    let walked = started.elapsed();
    let card = crate::host::host().and_then(|h| h.video_memory_groups()).map_or(0, |[own, _]| own[1]);
    CARD_MAPPED.store(census.write_combined + 1, Relaxed);
    let mb = |b: u64| b >> 20;
    let (free, _) = system_memory();
    let [shaders, shader_bytes, translated, translated_bytes, library, saved, trimmed] = crate::pipeline::kept();
    let copies = crate::shadow::live_copies();
    let staging = crate::texture::live_staging_bytes();
    let [lists_held, lists_held_bytes] = [crate::host::ALIVE[6].load(Relaxed), crate::host::ALIVE[7].load(Relaxed)];
    let heap = [HEAP_BLOCKS[0].load(Relaxed), HEAP_BLOCKS[1].load(Relaxed)];
    let sections = [SECTIONS[0].load(Relaxed), SECTIONS[1].load(Relaxed)];
    let [_, file_mirrors, mirrors_off] = crate::shadow::mirror_bytes();
    let mapped_other = census.mapped[1].saturating_sub(library);
    let ours = shader_bytes + translated_bytes + copies[1].saturating_sub(file_mirrors) + heap[1];
    let found = census.private[0] + ours + census.write_combined;
    let lists = [
        crate::host::ALIVE[0].load(Relaxed),
        crate::host::PRELUDES_ALIVE.load(Relaxed),
        crate::host::preludes_idle() as u64,
        crate::list::TRIMMED_LISTS.load(Relaxed),
    ];
    let seen = census.private[0] + census.private[1] + census.mapped[0] + mapped_other;
    static HEAPS_LAST: AtomicU64 = AtomicU64::new(0);
    let heaps_due = {
        let now = crate::host::now_ms();
        let last = HEAPS_LAST.load(Relaxed);
        (last == 0 || now.saturating_sub(last) >= 60_000) && {
            HEAPS_LAST.store(now.max(1), Relaxed);
            true
        }
    };
    let heaps = if heaps_due && std::env::var_os("LEILA_PROCESS_HEAPS").is_some_and(|v| v != "0") {
        let (allocated, committed, n) = heaps();
        let walk = if std::env::var_os("LEILA_PROCESS_HEAPS").is_some_and(|v| v == "2") { heap_walk() } else { None };
        format!(
            "; the process's {n} heaps hold {} MB in blocks and {} MB committed ({} MB free but kept){}",
            mb(allocated),
            mb(committed),
            mb(committed.saturating_sub(allocated)),
            walk.unwrap_or_default()
        )
    } else {
        String::new()
    };
    let biggest: Vec<String> = census
        .biggest
        .iter()
        .map(|&(at, b, k)| format!("{at:#x} {} MB {}", mb(b), if k == Kind::Private { "private" } else { "mapped" }))
        .collect();
    tracing::info!(
        n = N.fetch_add(1, Relaxed) + 1,
        "process memory: {} MB private by the system ({} MB in memory), {} MB committed found by address in {} regions \
         ({} ms): at console addresses (the title's own) {} MB private and {} MB mapped ({} sections made, {} MB \
         reserved), at host addresses {} MB private (the layer's heap, stacks, the driver; {} MB of it write-combined, the \
         card's memory the driver maps into the process: the card's own in use {} MB) and {} MB mapped (without the \
         pipeline library's file, {} MB; of it {} MB the copies' mirror files), images {} MB; the PC has {} MB free | held by us, \
         in the process: shader containers {} ({} MB), translated shaders {} ({} MB host code), host copies of title \
         memory {} ({} MB, of them {} MB CPU mirrors in files' views, mapped and not private; {} MB of all mirrors not \
         kept now), XMem heap blocks {} ({} MB); the pipeline library file {} MB, last save {} MB, {} MB let go from memory | in the \
         PC's memory shared with the card: staging of textures {} MB, upload buffers held by lists {} ({} MB) | named \
         {} MB, unnamed {} MB of the private bytes (the driver's own: host lists {}, preludes {} of them {} kept, \
         idle lists trimmed {}); largest at host addresses: {}{heaps}",
        mb(private),
        mb(working),
        mb(seen),
        census.regions,
        walked.as_millis(),
        mb(census.private[0]),
        mb(census.mapped[0]),
        sections[0],
        mb(sections[1]),
        mb(census.private[1]),
        mb(census.write_combined),
        mb(card),
        mb(mapped_other),
        mb(library),
        mb(file_mirrors),
        mb(census.image),
        mb(free),
        shaders,
        mb(shader_bytes),
        translated,
        mb(translated_bytes),
        copies[0],
        mb(copies[1]),
        mb(file_mirrors),
        mb(mirrors_off),
        heap[0],
        mb(heap[1]),
        mb(library),
        mb(saved),
        mb(trimmed),
        mb(staging),
        lists_held,
        mb(lists_held_bytes),
        mb(found),
        mb(private.saturating_sub(found)),
        lists[0],
        lists[1],
        lists[2],
        lists[3],
        if biggest.is_empty() { "none".to_owned() } else { biggest.join(", ") },
    );
    let [sized, taken, kept, kept_bytes] = crate::shadow::snapshot_use();
    tracing::info!(
        "snapshots since the last line: {} MB sized for {} MB declared; {} idle kept for reuse, {} MB",
        mb(sized),
        mb(taken),
        kept,
        mb(kept_bytes)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(base: usize, size: u64, kind: Kind) -> Region {
        Region { base, size, kind, wc: false }
    }

    #[test]
    fn regions_are_sorted_by_owner() {
        let title = |at: usize| (0x1000..0x9000).contains(&at);
        let c = tally(
            [
                region(0x1000, 10, Kind::Private),
                region(0x2000, 20, Kind::Mapped),
                region(0x10000, 30, Kind::Private),
                region(0x20000, 40, Kind::Mapped),
                region(0x30000, 50, Kind::Image),
                region(0x4000, 60, Kind::Image),
            ],
            title,
        );
        assert_eq!(c.private, [10, 30]);
        assert_eq!(c.mapped, [20, 40]);
        assert_eq!(c.image, 110, "an image is an image wherever it lies");
        assert_eq!(c.regions, 6);
    }

    #[test]
    fn write_combined_private_pages_at_host_addresses_are_counted_apart() {
        let wc = |base: usize, size: u64, kind: Kind| Region { base, size, kind, wc: true };
        let c = tally(
            [
                wc(0x1000, 10, Kind::Private),
                wc(0x10000, 30, Kind::Private),
                region(0x20000, 40, Kind::Private),
                wc(0x30000, 50, Kind::Mapped),
            ],
            |at| at < 0x9000,
        );
        assert_eq!(c.private, [10, 70]);
        assert_eq!(c.write_combined, 30);
        assert_eq!(c.mapped, [0, 50]);
    }

    #[test]
    fn the_largest_regions_at_host_addresses_are_named_in_order() {
        let c = tally((0..10).map(|i| region(0x10_0000 + i * 0x1000, (i as u64 % 5) * 7 + 1, Kind::Private)), |_| false);
        let sizes: Vec<u64> = c.biggest.iter().map(|b| b.1).collect();
        assert_eq!(sizes.len(), BIGGEST);
        assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
        assert_eq!(sizes[0], 29);
        let inside = tally([region(0x10, 1 << 30, Kind::Private)], |_| true);
        assert!(inside.biggest.is_empty(), "the title's own are not asked about");
    }

    #[test]
    fn the_titles_own_memory_is_its_three_parts() {
        assert_eq!(own_sum(3 << 30, 4 << 30, 1 << 20), (7 << 30) + (1 << 20));
        assert_eq!(own_sum(u64::MAX, 1, 1), u64::MAX, "saturates");
    }

    #[test]
    fn the_titles_own_memory_counts_only_live_sections() {
        const CHILD: &str = "LEILA_TEST_TITLE_OWN_LIVE_SECTIONS";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "procmem::tests::the_titles_own_memory_counts_only_live_sections"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        const SECTION: usize = 1;
        assert_eq!(title_own(), None);
        WALKED.store(true, Relaxed);
        assert_eq!(title_own(), Some(0));
        for bytes in [64 << 10, 128 << 10] {
            crate::inplace::title_memory_section(SECTION, bytes, false);
            section_made(bytes);
            assert_eq!(title_own(), Some(bytes));
            crate::inplace::title_memory_section_gone(SECTION);
            assert_eq!(title_own(), Some(0), "released sections no longer belong to the title");
        }
    }

    #[test]
    fn a_walk_of_this_process_finds_what_it_holds() {
        let big = vec![1u8; 64 << 20];
        let c = tally(committed_regions(), |_| false);
        assert!(c.private[1] >= 64 << 20, "{} MB private", c.private[1] >> 20);
        assert!(c.image > 0);
        assert!(c.regions > 10);
        drop(big);
    }
}
