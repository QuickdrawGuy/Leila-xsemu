use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) enum C {
    Submissions,
    Copies,
    CopyBytes,
    Refreshes,
    RefreshBytes,
    Skipped,
    SkippedBytes,
    Runs,
    RunUs,
    Queries,
    QueryUs,
    MoveUs,
    Unmapped,
    Watches,
    WatchUs,
    Checked,
    Unchanged,
    Fallbacks,
    GuardFaults,
    Frames,
    RecordCalls,
    RecordNs,
    PipelineWaitUs,
    DynamicAsked,
    DynamicRefused,
    DynamicNs,
    NoteNs,
    GpuWrites,
    SnapshotUs,
    BackCompared,
    SparseUs,
    GuardUs,
    WholeBytes,
    BackSubmissions,
    PaceWaits,
    PaceUs,
    UntilRecordUs,
    UntilSubmitUs,
    TailUs,
    ResetNs,
    BackScanUs,
    BackDiffer,
    BackSyncUs,
    Forced,
    GpuWritesLeftOut,
    GpuWritesLeftOutBytes,
    WaitChecks,
    WaitCheckNs,
    HostLists,
    HostListNs,
    HostListsNotRun,
    HostListsOver,
    PartsTogether,
    WholeUs,
    CardUnder2,
    Card2To8,
    Card8To32,
    CardOver32,
    CardUnder2Us,
    Card2To8Us,
    Card8To32Us,
    CardOver32Us,
    NothingBack,
    NothingBackUs,
    WaitsForGroups,
    WaitsForBuffers,
    IndirectBounded,
    TimedGroups,
    TimedOutsideUs,
    TimedOutsideFirstUs,
    UntimedCommands,
}
const COUNTERS: usize = 80;
static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];

pub(crate) fn add(c: C, n: u64) {
    COUNT[c as usize].fetch_add(n, Relaxed);
}

pub(crate) fn count(c: C) -> u64 {
    COUNT[c as usize].load(Relaxed)
}

type Ranges = HashMap<(usize, usize), (u64, u64, u64, u32)>;
static RANGES: Mutex<Option<Ranges>> = Mutex::new(None);

static WHOLE: Mutex<Option<HashMap<(usize, usize), (u64, u64)>>> = Mutex::new(None);

pub(crate) fn whole(src: usize, len: usize, us: u64) {
    add(C::WholeUs, us);
    let mut map = WHOLE.lock().unwrap_or_else(|e| e.into_inner());
    let e = map.get_or_insert_with(HashMap::new).entry((src, len)).or_insert((0, 0));
    e.0 += 1;
    e.1 += us;
}

static LONGEST: Mutex<(u64, String)> = Mutex::new((0, String::new()));

static WAITS_BY_WORK: Mutex<Option<HashMap<String, (u64, u64)>>> = Mutex::new(None);

static COMMANDS_BY_WORK: Mutex<Option<HashMap<String, (u64, u64, u64)>>> = Mutex::new(None);

const MEM_WORDS: [&str; 9] = ["pcw", "pcb", "mapped", "card", "up", "dir-pc", "dir-card", "faults-pc", "strides-pc"];

const PC_WORDS: [&str; 4] = ["pcw", "pcb", "dir-pc", "strides-pc"];

static MEM_TIMED: Mutex<[(u64, u64); 4 + MEM_WORDS.len()]> = Mutex::new([(0, 0); 4 + MEM_WORDS.len()]);

const WHERE_COUNT: usize = 24;

static WHERE_WANTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

static WHERE_SEEN: Mutex<Option<HashMap<String, (String, u64)>>> = Mutex::new(None);

pub(crate) fn where_wanted(op: &str) -> Option<String> {
    let wanted = WHERE_WANTED.lock().unwrap_or_else(|e| e.into_inner());
    if wanted.is_empty() {
        return None;
    }
    let key = command_key(op);
    wanted.contains(&key).then_some(key)
}

pub(crate) fn where_note(key: String, text: String) {
    let mut seen = WHERE_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let e = seen.get_or_insert_with(HashMap::new).entry(key).or_insert((String::new(), 0));
    e.0 = text;
    e.1 += 1;
}

pub(crate) fn command_took(op: &str, ms: f64) {
    let us = (ms * 1e3) as u64;
    if let Some(at) = op.rfind("{mem ") {
        let list = op[at + 5..].split('}').next().unwrap_or("");
        let has = |w: &str| list.split(',').any(|p| p == w);
        let pc = has("pcw") || has("pcb");
        let any_pc = PC_WORDS.iter().any(|w| has(w));
        let mut by = MEM_TIMED.lock().unwrap_or_else(|e| e.into_inner());
        let mut add = |i: usize| {
            by[i].0 += 1;
            by[i].1 += us;
        };
        if pc {
            add(0);
        } else {
            add(1);
        }
        if any_pc {
            add(2);
        } else {
            add(3);
        }
        for (i, w) in MEM_WORDS.iter().enumerate() {
            if has(w) {
                add(4 + i);
            }
        }
    }
    let mut by = COMMANDS_BY_WORK.lock().unwrap_or_else(|e| e.into_inner());
    let e = by.get_or_insert_with(HashMap::new).entry(command_key(op)).or_insert((0, 0, 0));
    e.0 += 1;
    e.1 += us;
    e.2 = e.2.max(us);
}

fn command_key(op: &str) -> String {
    let head = op.split(" | ").next().unwrap_or(op);
    let word = head.split(' ').next().unwrap_or("");
    match (head.find('['), head.find(']')) {
        (Some(a), Some(b)) if a < b => format!("{word} {}", &head[a..=b]),
        _ => head.split(' ').take(2).collect::<Vec<_>>().join(" "),
    }
}

pub(crate) fn card_waited(us: u64, what: impl FnOnce() -> String) {
    let (n, t) = match us {
        0..2_000 => (C::CardUnder2, C::CardUnder2Us),
        2_000..8_000 => (C::Card2To8, C::Card2To8Us),
        8_000..32_000 => (C::Card8To32, C::Card8To32Us),
        _ => (C::CardOver32, C::CardOver32Us),
    };
    add(n, 1);
    add(t, us);
    let text = what();
    {
        let mut by = WAITS_BY_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let e = by.get_or_insert_with(HashMap::new).entry(text.clone()).or_insert((0, 0));
        e.0 += 1;
        e.1 += us;
    }
    let mut longest = LONGEST.lock().unwrap_or_else(|e| e.into_inner());
    if us > longest.0 {
        *longest = (us, text);
    }
}

static COMPARED: Mutex<Option<HashMap<(usize, usize), (u64, u64)>>> = Mutex::new(None);

pub(crate) fn compared(src: usize, len: usize, written: usize) {
    crate::regions::compared(src, len, written);
    let mut map = COMPARED.lock().unwrap_or_else(|e| e.into_inner());
    let e = map.get_or_insert_with(HashMap::new).entry((src, len)).or_insert((0, 0));
    e.0 += 1;
    e.1 += written as u64;
}

pub(crate) fn range(src: usize, len: usize, us: u64, kind: u32) {
    crate::regions::refreshed(src, len, us);
    let mut map = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let e = map
        .get_or_insert_with(HashMap::new)
        .entry((src, len))
        .or_insert((0, 0, 0, kind));
    e.0 += 1;
    e.1 += len as u64;
    e.2 += us;
}

static OWN: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

fn block_class(size: usize) -> usize {
    match size {
        0..0x1000 => 0,
        0x1000..0x1_0000 => 1,
        0x1_0000..0x10_0000 => 2,
        _ => 3,
    }
}

fn own(size: usize, made: bool) {
    let class = block_class(size);
    if made {
        OWN[class].fetch_add(size as u64, Relaxed);
        OWN[4 + class].fetch_add(1, Relaxed);
    } else {
        OWN[class].fetch_sub(size as u64, Relaxed);
        OWN[4 + class].fetch_sub(1, Relaxed);
    }
}

static BIG_AT: [std::sync::atomic::AtomicUsize; 64] = [const { std::sync::atomic::AtomicUsize::new(0) }; 64];
static BIG_BYTES: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
const BIG: usize = 32 << 20;

fn big(at: *mut u8, size: usize, made: bool) {
    if size < BIG {
        return;
    }
    for (place, bytes) in BIG_AT.iter().zip(&BIG_BYTES) {
        if made {
            if place.compare_exchange(0, at as usize, Relaxed, Relaxed).is_ok() {
                bytes.store(size as u64, Relaxed);
                return;
            }
        } else if place.load(Relaxed) == at as usize {
            bytes.store(0, Relaxed);
            place.store(0, Relaxed);
            return;
        }
    }
}

fn big_blocks() -> String {
    let mut sizes: Vec<u64> = BIG_BYTES.iter().map(|b| b.load(Relaxed)).filter(|&b| b != 0).collect();
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    let text: Vec<String> = sizes.iter().map(|b| format!("{:.2}", *b as f64 / (1 << 20) as f64)).collect();
    if text.is_empty() { "none".into() } else { text.join(", ") }
}

pub struct Counting<A>(pub A);

unsafe impl<A: std::alloc::GlobalAlloc> std::alloc::GlobalAlloc for Counting<A> {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let at = unsafe { self.0.alloc(layout) };
        if !at.is_null() {
            own(layout.size(), true);
            big(at, layout.size(), true);
        }
        at
    }

    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        let at = unsafe { self.0.alloc_zeroed(layout) };
        if !at.is_null() {
            own(layout.size(), true);
            big(at, layout.size(), true);
        }
        at
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: std::alloc::Layout) {
        own(layout.size(), false);
        big(at, layout.size(), false);
        unsafe { self.0.dealloc(at, layout) };
    }

    unsafe fn realloc(&self, at: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        big(at, layout.size(), false);
        let moved = unsafe { self.0.realloc(at, layout, size) };
        if moved.is_null() {
            big(at, layout.size(), true);
        } else {
            own(layout.size(), false);
            own(size, true);
            big(moved, size, true);
        }
        moved
    }
}

fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

fn system_memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullAvailPhys, m.ullAvailPageFile)
}

fn log_memory_map() {
    for line in crate::faultlog::memory_map() {
        tracing::debug!("{line}");
    }
}

fn log_memory() {
    use std::sync::atomic::Ordering::Relaxed;
    let mb = |v: u64| v as f64 / (1 << 20) as f64;
    let (working, private) = process_memory();
    let (free, left) = system_memory();
    let copies = crate::shadow::memory();
    let textures = [0, 1].map(|i| crate::resource::HOST_TEXTURES[i].load(Relaxed));
    let made: Vec<u64> = crate::host::MADE.iter().map(|m| m.load(Relaxed)).collect();
    let windows = crate::shadow::windows();
    let textures_now = crate::resource::census();
    let census = textures_now.counts;
    let copies_made = crate::resource::COPIES_MADE.load(Relaxed);
    let card = crate::host::host_if_initialized()
        .and_then(|h| h.video_memory())
        .unwrap_or_default();
    if let Some(h) = crate::host::host_if_initialized() {
        h.log_video_memory("with the memory line");
    }
    static LINES: AtomicU64 = AtomicU64::new(0);
    static WALKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if LINES.fetch_add(1, Relaxed) % 6 == 5 && !WALKING.swap(true, Relaxed) {
        let walk = std::thread::Builder::new().name("leila-memory-map".into()).spawn(|| {
            log_memory_map();
            WALKING.store(false, Relaxed);
        });
        if walk.is_err() {
            WALKING.store(false, Relaxed);
        }
    }
    let kept = crate::pipeline::kept();
    tracing::debug!(
        "memory kept beside the lines below: {} shader containers {:.0} MB, {} translations \
         {:.0} MB",
        kept[0],
        mb(kept[1]),
        kept[2],
        mb(kept[3]),
    );
    tracing::debug!(
        "memory of textures: {} title textures have no host copy yet ({:.0} MB of title memory); \
         host copies the host renders to or writes: {} alive {:.0} MB; host copies the title \
         fills: {} alive {:.0} MB ({} of them placed); {} host copies made in all; the card: \
         {:.0} MB in use of a budget of {:.0} MB, {:.0} MB of the PC's memory shared with it in use",
        census[2],
        mb(census[3]),
        census[0],
        mb(census[1]),
        census[4],
        mb(census[5]),
        census[6],
        copies_made,
        mb(card[1]),
        mb(card[0]),
        mb(card[3]),
    );
    log_texture_kinds(&textures_now);
    crate::regions::log_pool(&textures_now.in_pool, &textures_now.pool_all);
    crate::poolheap::report();
    tracing::debug!(
        "memory let go since the start: {} windows outside buffers {:.0} MB; of the windows alive, \
         {:.0} MB lie between the lowest and highest address asked for in each",
        windows[0],
        mb(windows[1]),
        mb(windows[2]),
    );
    tracing::debug!(
        "memory: {:.0} MB private ({:.0} MB of it in memory; the PC has {:.0} MB free and {:.0} MB \
         left to commit); host copies of title memory: {} alive {:.0} MB, of them {} windows \
         outside buffers {:.0} MB; snapshot buffers kept: {} reserving {:.0} MB; host textures: {} \
         alive {:.0} MB, \
         {} placed in title memory; made so far: {} upload buffers {:.0} MB, {} shared buffers \
         {:.0} MB, {} card buffers {:.0} MB",
        mb(private),
        mb(working),
        mb(free),
        mb(left),
        copies[0],
        mb(copies[1]),
        copies[2],
        mb(copies[3]),
        copies[4],
        mb(copies[5]),
        textures[0],
        mb(textures[1]),
        crate::resource::placed_textures(),
        made[0],
        mb(made[1]),
        made[2],
        mb(made[3]),
        made[4],
        mb(made[5]),
    );
    tracing::debug!(
        "memory, placed textures: {} of them were asked for again with other filler words in their description (one resource and host copy each since the filler left the key)",
        crate::resource::placed_filler_twins()
    );
    let alive: Vec<u64> = crate::host::ALIVE.iter().map(|a| a.load(Relaxed)).collect();
    let window = crate::shadow::window_use();
    let views = crate::descriptor::views_kept();
    let own: Vec<u64> = OWN.iter().map(|o| o.load(Relaxed)).collect();
    tracing::debug!(
        "memory, what holds it: {} host lists alive; their scratch memory: {} chunks {:.0} MB, of them {} chunks {:.0} MB spare ({} taken from the spare ones so far); their other upload buffers: {} alive {:.0} MB; windows outside buffers: {:.0} MB of their pages ever copied, {} shown by descriptor slots {:.0} MB, {} held by lists or the pass over the heap {:.0} MB, {} asked for without a length {:.0} MB; buffer views of the heap whose slot showed another copy than the one brought up to date: {}; distinct views kept: {} ({} free) {:.0} MB; our own allocations: {:.0} MB in {} blocks (under 4 KiB {:.0} MB in {}, to 64 KiB {:.0} MB in {}, to 1 MiB {:.0} MB in {}, larger {:.0} MB in {})",
        alive[0],
        alive[1],
        mb(alive[2]),
        alive[3],
        mb(alive[4]),
        alive[5],
        alive[6],
        mb(alive[7]),
        mb(window[0]),
        window[1],
        mb(window[2]),
        window[3],
        mb(window[4]),
        window[5],
        mb(window[6]),
        crate::draw::HEAP_VIEWS_ELSEWHERE.load(Relaxed),
        views[0],
        views[1],
        mb(views[2]),
        mb(own[..4].iter().sum()),
        own[4..].iter().sum::<u64>(),
        mb(own[0]),
        own[4],
        mb(own[1]),
        own[5],
        mb(own[2]),
        own[6],
        mb(own[3]),
        own[7],
    );
    let lists: Vec<u64> = crate::host::LISTS.iter().map(|l| l.load(Relaxed)).collect();
    tracing::debug!(
        "memory, more: views named whole in their records since the start: {} constant buffer \
         views, {} views of placed memory; of the view table's entries {} are constant buffer \
         views and {} views of placed memory; shapes of placed views kept: {}; host lists: {} \
         made by the host, {} preludes made for them, private bytes grew {:.0} MB while \
         lists were made; twins of depth textures: {:.0} MB; host copies of \
         placed textures whose title memory is not mapped any more (estimate): {:.0} MB, of \
         them still shown by a descriptor slot {:.0} MB; our own blocks of 32 MB and more, in MB: {}",
        views[6],
        views[7],
        views[3],
        views[4],
        views[5],
        lists[0],
        lists[1],
        lists[2] as i64 as f64 / (1 << 20) as f64,
        mb(census[7]),
        mb(census[8]),
        mb(census[9]),
        big_blocks(),
    );
    tracing::debug!(
        "memory, windows: the {:.0} MB of windows lie over {:.0} MB of title memory (the rest is \
         memory that is in more than one window, and is copied once for each); host lists never \
         reset since they were made: {}",
        mb(copies[3]),
        mb(crate::shadow::window_cover()),
        lists[3],
    );
}

fn log_texture_kinds(c: &crate::resource::Census) {
    use crate::resource::{KINDS, SIZES};
    let mib = |v: u64| v as f64 / (1 << 20) as f64;
    let place = |by: &[[[u64; 2]; SIZES.len()]; KINDS.len()]| {
        let sum = |cells: &[[u64; 2]]| cells.iter().fold([0u64; 2], |a, c| [a[0] + c[0], a[1] + c[1]]);
        let all = sum(by.iter().map(|k| sum(&k[..])).collect::<Vec<_>>().as_slice());
        let kinds: Vec<String> = KINDS
            .iter()
            .zip(by)
            .filter(|(_, k)| k.iter().any(|c| c[0] > 0))
            .map(|(name, k)| {
                let [n, bytes] = sum(&k[..]);
                let sizes: Vec<String> = SIZES
                    .iter()
                    .zip(k)
                    .filter(|(_, c)| c[0] > 0)
                    .map(|(size, c)| format!("{size} {} {:.1} MiB", c[0], mib(c[1])))
                    .collect();
                format!("{name} {n} {:.1} MiB ({})", mib(bytes), sizes.join(", "))
            })
            .collect();
        format!("{} {:.1} MiB: {}", all[0], mib(all[1]), if kinds.is_empty() { "none".to_owned() } else { kinds.join(", ") })
    };
    tracing::debug!(
        "memory of textures, host copies by place, kind and size: in the alias pool {}; outside the alias pool {}; \
         no host copy yet: in the alias pool {} ({:.1} MiB of title memory), outside it {} ({:.1} MiB)",
        place(&c.by[0]),
        place(&c.by[1]),
        c.unmade[0][0],
        mib(c.unmade[0][1]),
        c.unmade[1][0],
        mib(c.unmade[1][1]),
    );
    tracing::debug!(
        "memory of textures, the {} largest host copies: {}",
        c.largest.len(),
        c.largest.iter().map(|(_, what)| what.as_str()).collect::<Vec<_>>().join("; "),
    );
    let t = &c.twins;
    tracing::debug!(
        "memory of textures, depth twins: {} colour twins {:.1} MiB, {} depth plane twins {:.1} MiB, {} through \
         buffers {:.1} MiB; asked for an unordered access view or barrier since made: {} colour twins {:.1} MiB, {} \
         depth plane twins {:.1} MiB; depth textures none of whose twins was ever asked for: {}, their twins and \
         through buffers {:.1} MiB",
        t[0],
        mib(t[1]),
        t[2],
        mib(t[3]),
        t[4],
        mib(t[5]),
        t[6],
        mib(t[7]),
        t[8],
        mib(t[9]),
        t[10],
        mib(t[11]),
    );
}

fn now_us() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

static PRESENTED_AT: AtomicU64 = AtomicU64::new(0);
static SUBMITTED_AT: AtomicU64 = AtomicU64::new(0);
static RECORDED_SINCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static SUBMITTED_SINCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[derive(Default, Clone, Copy)]
struct Submitter {
    submissions: u64,
    between: u64,
    between_user: u64,
    between_kernel: u64,
    between_ours: u64,
    lock: u64,
    before: u64,
    inside_user: u64,
    inside_kernel: u64,
    inside_wall: u64,
}

static SUBMITTERS: Mutex<Vec<(u32, Submitter)>> = Mutex::new(Vec::new());
static RECORDERS: Mutex<Vec<(u32, u64, u64)>> = Mutex::new(Vec::new());

thread_local! {
    static LEFT: std::cell::Cell<Option<(u64, u64, u64)>> = const { std::cell::Cell::new(None) };
    static ENTERED: std::cell::Cell<(u64, u64, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    static OURS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static UNSENT: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

fn thread_id() -> u32 {
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

fn micros(t: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) / 10
}

fn thread_times() -> (u64, u64) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) };
    (micros(user), micros(kernel))
}

fn process_times() -> (u64, u64) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    (micros(user), micros(kernel))
}

fn submitter(all: &mut Vec<(u32, Submitter)>, id: u32) -> &mut Submitter {
    let at = match all.iter().position(|s| s.0 == id) {
        Some(at) => at,
        None => {
            all.push((id, Submitter::default()));
            all.len() - 1
        }
    };
    &mut all[at].1
}

pub(crate) fn recorded(started: std::time::Instant) {
    let ns = started.elapsed().as_nanos() as u64;
    add(C::RecordCalls, 1);
    add(C::RecordNs, ns);
    if !RECORDED_SINCE.load(Relaxed) && !RECORDED_SINCE.swap(true, Relaxed) {
        let began = now_us().saturating_sub(ns / 1000);
        add(C::UntilRecordUs, began.saturating_sub(PRESENTED_AT.load(Relaxed)));
        first_call_after_present(began);
    }
    OURS.with(|o| o.set(o.get() + ns));
    let (unsent, calls) = UNSENT.with(|u| u.get());
    let (unsent, calls) = (unsent + ns, calls + 1);
    if unsent < 2_000_000 {
        UNSENT.with(|u| u.set((unsent, calls)));
        return;
    }
    UNSENT.with(|u| u.set((0, 0)));
    let id = thread_id();
    let mut all = RECORDERS.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|r| r.0 == id) {
        Some(r) => (r.1, r.2) = (r.1 + unsent, r.2 + calls),
        None => all.push((id, unsent, calls)),
    }
}

pub(crate) fn submission_begins() {
    let now = now_us();
    if !SUBMITTED_SINCE.load(Relaxed) && !SUBMITTED_SINCE.swap(true, Relaxed) {
        add(C::UntilSubmitUs, now.saturating_sub(PRESENTED_AT.load(Relaxed)));
    }
    let (user, kernel) = thread_times();
    ENTERED.with(|e| e.set((user, kernel, now)));
    let ours = OURS.with(|o| o.replace(0));
    if let Some((left, u, k)) = LEFT.with(|l| l.get()) {
        let mut all = SUBMITTERS.lock().unwrap_or_else(|e| e.into_inner());
        let s = submitter(&mut all, thread_id());
        s.between += now.saturating_sub(left);
        s.between_user += user.saturating_sub(u);
        s.between_kernel += kernel.saturating_sub(k);
        s.between_ours += ours;
    }
}

pub(crate) fn submission_ends(lock: u64, before: u64) {
    let now = now_us();
    SUBMITTED_AT.store(now, Relaxed);
    let (user, kernel) = thread_times();
    let (u, k, called) = ENTERED.with(|e| e.get());
    LEFT.with(|l| l.set(Some((now, user, kernel))));
    OURS.with(|o| o.set(0));
    let mut all = SUBMITTERS.lock().unwrap_or_else(|e| e.into_inner());
    let s = submitter(&mut all, thread_id());
    s.submissions += 1;
    s.lock += lock;
    s.before += before;
    s.inside_user += user.saturating_sub(u);
    s.inside_kernel += kernel.saturating_sub(k);
    s.inside_wall += now.saturating_sub(called);
}

pub(crate) fn present_begins() {
    add(C::TailUs, now_us().saturating_sub(SUBMITTED_AT.load(Relaxed)));
}

pub(crate) fn presented() {
    add(C::Frames, 1);
    PRESENTED_AT.store(now_us(), Relaxed);
    RECORDED_SINCE.store(false, Relaxed);
    SUBMITTED_SINCE.store(false, Relaxed);
}

fn page_faults() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    u64::from(c.PageFaultCount)
}

fn timing_top_of(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(40)
}

fn timing_top() -> usize {
    static TOP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *TOP.get_or_init(|| timing_top_of(std::env::var("LEILA_GPU_TIMING_TOP").ok().as_deref()))
}

pub(crate) fn log(frames: f64) {
    let counted = COUNT[C::Frames as usize].swap(0, Relaxed);
    let frames = if counted > 0 { counted as f64 } else { frames };
    static FAULTS: AtomicU64 = AtomicU64::new(0);
    let faults = page_faults();
    let faults = faults - FAULTS.swap(faults, Relaxed).min(faults);
    let c: Vec<f64> = COUNT
        .iter()
        .map(|a| a.swap(0, Relaxed) as f64 / frames)
        .collect();
    let mb = |v: f64| v / 1e6;
    let ms = |v: f64| v / 1e3;
    tracing::debug!(
        "copies per frame: {:.1} submissions; {:.0} title copies {:.1} MB; {:.0} refreshes {:.1} MB, \
         {:.0} skipped {:.1} MB; {:.0} runs {:.1} ms; {:.0} queries {:.2} ms, moves {:.2} ms, \
         {:.2} MB unmapped; {:.0} page faults; {:.0} watches {:.2} ms, {:.1} MB checked, {:.1} MB \
         unchanged; {:.1} fallbacks; {:.0} guard faults",
        c[C::Submissions as usize],
        c[C::Copies as usize],
        mb(c[C::CopyBytes as usize]),
        c[C::Refreshes as usize],
        mb(c[C::RefreshBytes as usize]),
        c[C::Skipped as usize],
        mb(c[C::SkippedBytes as usize]),
        c[C::Runs as usize],
        ms(c[C::RunUs as usize]),
        c[C::Queries as usize],
        ms(c[C::QueryUs as usize]),
        ms(c[C::MoveUs as usize]),
        mb(c[C::Unmapped as usize]),
        faults as f64 / frames,
        c[C::Watches as usize],
        ms(c[C::WatchUs as usize]),
        mb(c[C::Checked as usize]),
        mb(c[C::Unchanged as usize]),
        c[C::Fallbacks as usize],
        c[C::GuardFaults as usize],
    );
    tracing::debug!(
        "recording per frame ({frames:.0} frames): {:.0} list calls {:.1} ms (all recording \
         threads); {:.1} ms waiting for pipelines; dynamic slots: {:.0} runs asked, {:.0} \
         refused, {:.1} ms searching; notes {:.1} ms; shader-written ranges: {:.0} steps in \
         {:.1} submissions, snapshots {:.1} ms, {:.1} MB compared back; sparse reads {:.1} ms; \
         guards {:.1} ms; {:.1} MB copied whole (memory not watched); {:.1} frame waits \
         sleeping {:.1} ms (all threads); ranges of shaders that cannot store to buffers: \
         {:.0} steps {:.1} MB left out",
        c[C::RecordCalls as usize],
        c[C::RecordNs as usize] / 1e6,
        ms(c[C::PipelineWaitUs as usize]),
        c[C::DynamicAsked as usize],
        c[C::DynamicRefused as usize],
        c[C::DynamicNs as usize] / 1e6,
        c[C::NoteNs as usize] / 1e6,
        c[C::GpuWrites as usize],
        c[C::BackSubmissions as usize],
        ms(c[C::SnapshotUs as usize]),
        mb(c[C::BackCompared as usize]),
        ms(c[C::SparseUs as usize]),
        ms(c[C::GuardUs as usize]),
        mb(c[C::WholeBytes as usize]),
        c[C::PaceWaits as usize],
        ms(c[C::PaceUs as usize]),
        c[C::GpuWritesLeftOut as usize],
        mb(c[C::GpuWritesLeftOutBytes as usize]),
    );
    let [aliased, mapped, many] = [0, 1, 2].map(|n| crate::watch::ALIASES[n].load(std::sync::atomic::Ordering::Relaxed));
    tracing::debug!(
        "other views of guarded blocks, since the start: {aliased} blocks guarded with other views of their bytes, \
         {mapped} noted written because a view of their bytes was mapped, {many} pages of more than {} views guarded at \
         one address",
        crate::watch::MANY_VIEWS
    );
    static CPU: Mutex<(u64, u64)> = Mutex::new((0, 0));
    let (user, kernel) = process_times();
    let (user, kernel) = {
        let mut last = CPU.lock().unwrap_or_else(|e| e.into_inner());
        let spent = (user.saturating_sub(last.0), kernel.saturating_sub(last.1));
        *last = (user, kernel);
        (spent.0 as f64 / 1e3 / frames, spent.1 as f64 / 1e3 / frames)
    };
    tracing::debug!(
        "frame account per frame: after a present {:.1} ms until the first list call and {:.1} ms \
         until the first submission; {:.1} ms from the last submission to the present call; \
         lists reset in {:.1} ms; the process ran {user:.0} ms user + {kernel:.0} ms kernel on \
         all threads; what shaders wrote: {:.1} ms finding {:.0} pieces that differ, {:.1} ms \
         putting them back; {:.1} held \
         submissions run at the present with their waits not met; waits for memory values: \
         {:.0} looks {:.1} ms; {:.0} host lists made {:.1} ms, {:.0} dropped at their landing as not run by their \
         submission and {:.0} as over the idle pool's bounds; {:.0} parts of held submissions \
         ran alone that the next part could have run with",
        ms(c[C::UntilRecordUs as usize]),
        ms(c[C::UntilSubmitUs as usize]),
        ms(c[C::TailUs as usize]),
        c[C::ResetNs as usize] / 1e6,
        ms(c[C::BackScanUs as usize]),
        c[C::BackDiffer as usize],
        ms(c[C::BackSyncUs as usize]),
        c[C::Forced as usize],
        c[C::WaitChecks as usize],
        c[C::WaitCheckNs as usize] / 1e6,
        c[C::HostLists as usize],
        c[C::HostListNs as usize] / 1e6,
        c[C::HostListsNotRun as usize],
        c[C::HostListsOver as usize],
        c[C::PartsTogether as usize],
    );
    let whole = WHOLE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut whole: Vec<_> = whole.into_iter().flatten().collect();
    whole.sort_by_key(|&((_, len), (n, _))| std::cmp::Reverse(len as u64 * n));
    tracing::debug!(
        "  copied whole (memory not watched): {:.1} ms per frame in {} ranges; the largest follow",
        ms(c[C::WholeUs as usize]),
        whole.len()
    );
    for ((src, len), (n, us)) in whole.into_iter().take(6) {
        tracing::debug!(
            "  copied whole from {src:#x}+{len:#x}: {:.1}x/frame, {:.2} MB/frame, {:.2} ms/frame",
            n as f64 / frames,
            (len as u64 * n) as f64 / 1e6 / frames,
            us as f64 / 1e3 / frames
        );
    }
    let longest = std::mem::take(&mut *LONGEST.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  waiting for the card per frame: {:.1} submissions under 2 ms ({:.1} ms), {:.1} of 2-8 ms \
         ({:.1} ms), {:.1} of 8-32 ms ({:.1} ms), {:.1} longer ({:.1} ms); {:.1} submissions hand \
         nothing back to the title ({:.1} ms of the waiting); the longest since the last line: \
         {:.1} ms, {}",
        c[C::CardUnder2 as usize],
        ms(c[C::CardUnder2Us as usize]),
        c[C::Card2To8 as usize],
        ms(c[C::Card2To8Us as usize]),
        c[C::Card8To32 as usize],
        ms(c[C::Card8To32Us as usize]),
        c[C::CardOver32 as usize],
        ms(c[C::CardOver32Us as usize]),
        c[C::NothingBack as usize],
        ms(c[C::NothingBackUs as usize]),
        longest.0 as f64 / 1e3,
        longest.1
    );
    let by = WAITS_BY_WORK.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut by: Vec<_> = by.into_iter().flatten().collect();
    by.sort_by_key(|&(_, (_, us))| std::cmp::Reverse(us));
    for (what, (n, us)) in by.into_iter().take(12) {
        tracing::debug!(
            "  the card's time by what ran: {:.1} ms a frame in {:.1} submissions a frame: {}",
            us as f64 / 1e3 / frames,
            n as f64 / frames,
            what.chars().take(700).collect::<String>()
        );
    }
    let by = COMMANDS_BY_WORK.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut by: Vec<_> = by.into_iter().flatten().collect();
    by.sort_by_key(|&(_, (_, us, _))| std::cmp::Reverse(us));
    if !by.is_empty() {
        let mut kinds: Vec<(String, u64, u64)> = Vec::new();
        for (what, (n, us, _)) in &by {
            let word = what.split(' ').next().unwrap_or("").to_owned();
            match kinds.iter_mut().find(|k| k.0 == word) {
                Some(k) => (k.1, k.2) = (k.1 + n, k.2 + us),
                None => kinds.push((word, *n, *us)),
            }
        }
        kinds.sort_by_key(|k| std::cmp::Reverse(k.2));
        let all: u64 = kinds.iter().map(|k| k.2).sum();
        let text: Vec<String> =
            kinds.iter().map(|(word, n, us)| format!("{word} {:.1} ms in {:.0}", *us as f64 / 1e3 / frames, *n as f64 / frames)).collect();
        tracing::debug!(
            "  the card's time by command (timing run), all {} kinds together: {:.1} ms a frame; by first word: {}",
            by.len(),
            all as f64 / 1e3 / frames,
            text.join(", ")
        );
    }
    if !by.is_empty() {
        crate::bvh::timing_line(&by, frames);
        let mem = std::mem::take(&mut *MEM_TIMED.lock().unwrap_or_else(|e| e.into_inner()));
        let part = |(n, us): (u64, u64)| format!("{:.1} ms in {:.0}", us as f64 / 1e3 / frames, n as f64 / frames);
        let words: Vec<String> = MEM_WORDS
            .iter()
            .zip(&mem[4..])
            .map(|(w, &v)| format!("{w} {}", part(v)))
            .collect();
        tracing::debug!(
            "  the card's time by where commands' buffers live (timing run): reading host copies in the PC's memory {}, \
             the rest {}; binding anything in the PC's memory that they read on every access (a copy, our directory of \
             title memory by address or our stride table there) {}, binding none {}; by what \
             they read (a command counts under each): {} (pcw: windows in the PC's memory, pcb: title buffers' copies \
             there, mapped: windows mapped in the card's memory, card: copies in the card's \
             memory, up: constant buffers filled in scratch memory, dir-pc/dir-card: our directory of title memory by \
             address, read before every access by address, faults-pc: our fault notes, written only where an access \
             finds no copy, strides-pc: our element strides by heap slot, read before every access through a view \
             picked from the heap; views picked from the heap by index are not looked at)",
            part(mem[0]),
            part(mem[1]),
            part(mem[2]),
            part(mem[3]),
            words.join(", ")
        );
    }
    let wanted: Vec<String> = by.iter().take(WHERE_COUNT).map(|(what, _)| what.clone()).collect();
    let seen = WHERE_SEEN.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    for (rank, (what, (n, us, _))) in by.iter().take(WHERE_COUNT).enumerate() {
        if let Some((text, noted)) = seen.get(what) {
            tracing::debug!(
                "  where the slowest programs' memory is (timing run) #{}: {what}: {:.2} ms a frame in {:.1} commands \
                 a frame ({noted} noted since the last report; the last one): {text}",
                rank + 1,
                *us as f64 / 1e3 / frames,
                *n as f64 / frames,
            );
        }
    }
    *WHERE_WANTED.lock().unwrap_or_else(|e| e.into_inner()) = wanted;
    for (what, (n, us, longest)) in by.into_iter().take(timing_top()) {
        tracing::debug!(
            "  the card's time by command (timing run): {:.2} ms a frame in {:.1} commands a frame, the longest {:.2} ms: {what}",
            us as f64 / 1e3 / frames,
            n as f64 / frames,
            longest as f64 / 1e3
        );
    }
    tracing::debug!(
        "  waits for every earlier shader write, per frame: {:.0} for the title's barrier groups, {:.0} \
         for its barriers on buffers; {:.0} indirect commands bounded (a dispatch of ours between two \
         such waits each)",
        c[C::WaitsForGroups as usize],
        c[C::WaitsForBuffers as usize],
        c[C::IndirectBounded as usize],
    );
    if c[C::TimedGroups as usize] > 0.0 {
        tracing::debug!(
            "  the timing run's waits past the timed commands, per frame: {:.1} lists waited for on their own; {:.1} ms \
             in the first list of each submission (with the card copies' list sent ahead of it), {:.1} ms in the others \
             (submission and wake-up, each list's start); {:.0} commands past a list's {} timestamps, not timed",
            c[C::TimedGroups as usize],
            ms(c[C::TimedOutsideFirstUs as usize]),
            ms(c[C::TimedOutsideUs as usize]),
            c[C::UntimedCommands as usize],
            crate::host::STAMPS
        );
    }
    crate::draw::window_report(frames);
    crate::barriers::stats::report(frames);
    crate::passes::report(frames);
    crate::rootsize::report(frames);
    crate::pipeline::blobs_report();
    crate::pipeline::live_quads_report();
    crate::draw::input_report(frames);
    crate::shadow::kept_report(frames);
    crate::heapfeed::report(frames);
    crate::pipeline::lane_reads_report();
    crate::pipeline::lds_meetings_report();
    crate::shader_replace::report();
    crate::writers::report();
    crate::vmcalls::report(frames);
    crate::pieces::report(frames);
    crate::bvh::report(frames);
    crate::dlss::report(frames);
    crate::sharpen::report(frames);
    crate::dlssfg::report(frames);
    crate::slfg::line(frames);
    crate::rt::report(frames);
    crate::loopreport::report();
    crate::query::report(frames);
    crate::texevents::report(frames);
    crate::formatviews::report(frames);
    crate::halves::report(frames);
    crate::copyback::report(frames);
    let compared = COMPARED.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut compared: Vec<_> = compared.into_iter().flatten().collect();
    compared.sort_by_key(|&((_, len), (n, _))| std::cmp::Reverse(len as u64 * n));
    tracing::debug!("  compared after submissions: {} ranges; the largest follow", compared.len());
    for ((src, len), (n, written)) in compared.into_iter().take(8) {
        tracing::debug!(
            "  compared {src:#x}+{len:#x}: {:.1}x/frame, {:.2} MB/frame, {:.3} MB/frame of it written back",
            n as f64 / frames,
            (len as u64 * n) as f64 / 1e6 / frames,
            written as f64 / 1e6 / frames
        );
    }
    let mut submitters = std::mem::take(&mut *SUBMITTERS.lock().unwrap_or_else(|e| e.into_inner()));
    submitters.sort_by_key(|s| std::cmp::Reverse(s.1.submissions));
    for &(id, s) in submitters.iter().take(4) {
        let per = |v: u64| v as f64 / 1e3 / frames;
        tracing::debug!(
            "  thread {id} submitted {:.1}x/frame: between its submissions {:.1} ms (running \
             {:.1} ms user + {:.1} ms kernel; {:.1} ms in list calls), in them {:.1} ms (running \
             {:.1} ms user + {:.1} ms kernel; {:.1} ms waiting for the submission lock itself, \
             {:.1} ms from holding it to the preparing: settles for flights in the air and the sweep)",
            s.submissions as f64 / frames,
            per(s.between),
            per(s.between_user),
            per(s.between_kernel),
            s.between_ours as f64 / 1e6 / frames,
            per(s.inside_wall),
            per(s.inside_user),
            per(s.inside_kernel),
            per(s.lock),
            per(s.before),
        );
    }
    let mut recorders = std::mem::take(&mut *RECORDERS.lock().unwrap_or_else(|e| e.into_inner()));
    recorders.sort_by_key(|r| std::cmp::Reverse(r.1));
    let busiest: Vec<String> = recorders
        .iter()
        .take(6)
        .map(|r| format!("thread {} {:.0} ms in {:.0} calls", r.0, r.1 as f64 / 1e6 / frames, r.2 as f64 / frames))
        .collect();
    tracing::debug!("  list calls by thread: {} threads; {}", recorders.len(), busiest.join(", "));
    log_threads(frames);
    log_memory();
    let ranges = RANGES.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut ranges: Vec<_> = ranges.into_iter().flatten().collect();
    {
        let (n, us): (u64, u64) = ranges.iter().fold((0, 0), |a, &(_, (n, _, us, _))| (a.0 + n, a.1 + us));
        let mut by_time = ranges.clone();
        by_time.sort_by_key(|&(_, (_, _, us, _))| std::cmp::Reverse(us));
        let top: u64 = by_time.iter().take(10).map(|&(_, (_, _, us, _))| us).sum();
        tracing::debug!(
            "  refreshed ranges: {} distinct, {:.0} refreshes {:.1} ms a frame; the ten slowest {:.1} ms of it; \
             under 1 ms a refresh: {:.1} ms in {:.0}",
            by_time.len(),
            n as f64 / frames,
            us as f64 / 1e3 / frames,
            top as f64 / 1e3 / frames,
            by_time.iter().filter(|&&(_, (n, _, us, _))| us < 1000 * n.max(1)).map(|&(_, (_, _, us, _))| us).sum::<u64>() as f64
                / 1e3
                / frames,
            by_time.iter().filter(|&&(_, (n, _, us, _))| us < 1000 * n.max(1)).map(|&(_, (n, _, _, _))| n).sum::<u64>() as f64
                / frames,
        );
        for ((src, len), (n, bytes, us, _)) in by_time.into_iter().take(10) {
            tracing::debug!(
                "  slow refresh of {src:#x}+{len:#x}: {:.1}x/frame, {:.2} MB/frame asked, {:.2} ms/frame",
                n as f64 / frames,
                bytes as f64 / 1e6 / frames,
                us as f64 / 1e3 / frames
            );
        }
    }
    ranges.sort_by_key(|&(_, (_, bytes, _, _))| std::cmp::Reverse(bytes));
    for ((src, len), (n, bytes, us, _)) in ranges.into_iter().take(10) {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        unsafe { VirtualQuery(src as *const _, &mut info, size_of_val(&info)) };
        let kind = info.Type;
        tracing::debug!(
            "  copied from {src:#x}+{len:#x} (memory {kind:#x}): {:.1}x/frame, {:.2} MB/frame, {:.2} ms/frame",
            n as f64 / frames,
            bytes as f64 / 1e6 / frames,
            us as f64 / 1e3 / frames
        );
    }
    crate::regions::log(frames);
    crate::finals::report(frames);
    crate::shadow::padded_report(frames);
    crate::askwhy::report(frames);
}

thread_local! {
    static OWN_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn own_thread() {
    OWN_THREAD.with(|o| o.set(true));
}

static FENCE_ASKS: Mutex<Vec<(usize, u64, u32)>> = Mutex::new(Vec::new());
static FENCE_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
static FENCE_ASKERS: Mutex<Vec<(u32, u64, u64)>> = Mutex::new(Vec::new());
static FENCE_LAST_SET: Mutex<(u64, u32)> = Mutex::new((0, 0));

pub(crate) fn fence_asked(event: usize) {
    let mut asks = FENCE_ASKS.lock().unwrap_or_else(|e| e.into_inner());
    asks.retain(|a| a.0 != event);
    asks.push((event, now_us(), thread_id()));
}

pub(crate) fn fence_set(event: usize) {
    let now = now_us();
    let ask = {
        let mut asks = FENCE_ASKS.lock().unwrap_or_else(|e| e.into_inner());
        asks.iter().position(|a| a.0 == event).map(|i| asks.swap_remove(i))
    };
    let Some((_, asked, asker)) = ask else {
        return;
    };
    let waited = now.saturating_sub(asked);
    FENCE_STATS[0].fetch_add(1, Relaxed);
    FENCE_STATS[1].fetch_add(waited, Relaxed);
    FENCE_STATS[2].fetch_max(waited, Relaxed);
    if OWN_THREAD.with(|o| o.get()) {
        FENCE_STATS[3].fetch_add(1, Relaxed);
    }
    {
        let mut askers = FENCE_ASKERS.lock().unwrap_or_else(|e| e.into_inner());
        match askers.iter_mut().find(|a| a.0 == asker) {
            Some(a) => (a.1, a.2) = (a.1 + 1, a.2 + waited),
            None => askers.push((asker, 1, waited)),
        }
    }
    *FENCE_LAST_SET.lock().unwrap_or_else(|e| e.into_inner()) = (now, asker);
}

fn first_call_after_present(began: u64) {
    let (set, asker) = *FENCE_LAST_SET.lock().unwrap_or_else(|e| e.into_inner());
    if set > PRESENTED_AT.load(Relaxed) && set <= began {
        FENCE_STATS[4].fetch_add(1, Relaxed);
        FENCE_STATS[5].fetch_add(began - set, Relaxed);
        FENCE_STATS[6].fetch_add(u64::from(asker == thread_id()), Relaxed);
    }
}

fn log_threads(frames: f64) {
    let per = |us: u64| us as f64 / 1e3 / frames;
    let fence = FENCE_STATS.each_ref().map(|f| f.swap(0, Relaxed));
    let mut askers = std::mem::take(&mut *FENCE_ASKERS.lock().unwrap_or_else(|e| e.into_inner()));
    askers.sort_by_key(|a| std::cmp::Reverse(a.2));
    let asked: Vec<String> = askers
        .iter()
        .take(6)
        .map(|a| format!("thread {} {:.1} events {:.1} ms", a.0, a.1 as f64 / frames, per(a.2)))
        .collect();
    tracing::debug!(
        "  the title's fence events per frame: {:.1} asked for a value not reached yet, set {:.1} ms after the \
         asking on average ({:.1} ms in all, the longest since the last line {:.1} ms), {:.1} of them by a thread \
         of ours landing flights (fence signals sent ahead wait for the flights before them); by the thread that \
         asked: {}; an event was set between a present and the first list call after it in {:.0}% of frames, the \
         call {:.1} ms after it on average, on the thread that had asked for it in {:.0}% of those",
        fence[0] as f64 / frames,
        fence[1] as f64 / 1e3 / fence[0].max(1) as f64,
        per(fence[1]),
        fence[2] as f64 / 1e3,
        fence[3] as f64 / frames,
        if asked.is_empty() { "none".to_owned() } else { asked.join(", ") },
        100.0 * fence[4] as f64 / frames,
        fence[5] as f64 / 1e3 / fence[4].max(1) as f64,
        100.0 * fence[6] as f64 / fence[4].max(1) as f64,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout};

    const MB: usize = 1 << 20;
    const OLD: usize = 0x7100_0000_0000;
    const NEW: usize = 0x7200_0000_0000;
    const FILLER: usize = 0x7300_0000_0000;
    const FAIL_OLD: usize = 0x7400_0000_0000;
    const FAIL_NEW: usize = 0x7500_0000_0000;

    #[test]
    fn timing_top_reads_a_count_and_keeps_forty_otherwise() {
        assert_eq!(super::timing_top_of(None), 40);
        assert_eq!(super::timing_top_of(Some("")), 40);
        assert_eq!(super::timing_top_of(Some("lots")), 40);
        assert_eq!(super::timing_top_of(Some(" 200 ")), 200);
        assert_eq!(super::timing_top_of(Some("0")), 0);
    }

    struct Clears(&'static [usize]);

    impl Drop for Clears {
        fn drop(&mut self) {
            for (place, bytes) in BIG_AT.iter().zip(&BIG_BYTES) {
                if self.0.contains(&place.load(Relaxed)) {
                    bytes.store(0, Relaxed);
                    place.store(0, Relaxed);
                }
            }
        }
    }

    struct At(usize);

    unsafe impl GlobalAlloc for At {
        unsafe fn alloc(&self, _: Layout) -> *mut u8 {
            self.0 as *mut u8
        }
        unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
    }

    struct MovesAndReuses;

    unsafe impl GlobalAlloc for MovesAndReuses {
        unsafe fn alloc(&self, _: Layout) -> *mut u8 {
            unreachable!()
        }
        unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
        unsafe fn realloc(&self, _: *mut u8, _: Layout, _: usize) -> *mut u8 {
            let reused = Layout::from_size_align(48 * MB, 8).unwrap();
            unsafe { Counting(At(OLD)).alloc(reused) };
            NEW as *mut u8
        }
    }

    struct Fails;

    unsafe impl GlobalAlloc for Fails {
        unsafe fn alloc(&self, _: Layout) -> *mut u8 {
            unreachable!()
        }
        unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
        unsafe fn realloc(&self, _: *mut u8, _: Layout, _: usize) -> *mut u8 {
            std::ptr::null_mut()
        }
    }

    fn big_at(at: usize) -> Vec<u64> {
        BIG_AT
            .iter()
            .zip(&BIG_BYTES)
            .filter(|(p, _)| p.load(Relaxed) == at)
            .map(|(_, b)| b.load(Relaxed))
            .collect()
    }

    #[test]
    fn realloc_moving_keeps_a_reused_address() {
        let _clears = Clears(&[OLD, NEW, FILLER]);
        let filler = Layout::from_size_align(32 * MB, 8).unwrap();
        let old = Layout::from_size_align(64 * MB, 8).unwrap();
        unsafe {
            Counting(At(FILLER)).alloc(filler);
            let at = Counting(At(OLD)).alloc(old);
            Counting(At(FILLER)).dealloc(FILLER as *mut u8, filler);
            Counting(MovesAndReuses).realloc(at, old, 128 * MB);
        }
        assert_eq!(big_at(NEW), [(128 * MB) as u64]);
        assert_eq!(big_at(OLD), [(48 * MB) as u64]);
    }

    #[test]
    fn realloc_that_fails_keeps_the_old_entry() {
        let _clears = Clears(&[FAIL_OLD, FAIL_NEW]);
        let old = Layout::from_size_align(64 * MB, 8).unwrap();
        let failed = unsafe {
            let at = Counting(At(FAIL_OLD)).alloc(old);
            Counting(Fails).realloc(at, old, 128 * MB)
        };
        assert!(failed.is_null());
        assert_eq!(big_at(FAIL_OLD), [(64 * MB) as u64]);
        assert_eq!(big_at(FAIL_NEW), Vec::<u64>::new());
    }
}
