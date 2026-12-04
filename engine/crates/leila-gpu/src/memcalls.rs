use std::panic::Location;
use std::sync::Mutex;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, fence};

#[inline]
pub fn on() -> bool {
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let on = std::env::var_os("LEILA_MEM_CALLS").is_some_and(|v| v == "1");
            if !on {
                if START.get_or_init(std::time::Instant::now).elapsed().as_secs() >= 30 {
                    ON.store(1, Relaxed);
                }
                return false;
            }
            if ON.swap(2, Relaxed) == 0 {
                tracing::info!(
                    "mem calls: every memory-management call is timed per call site, a report every 600 frames, and the write-watch asks over 1 ms are matched with what ran (LEILA_MEM_CALLS=1)"
                );
            }
            on
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Api {
    VirtualAlloc = 0,
    VirtualAlloc2,
    VirtualFree,
    VirtualProtect,
    VirtualQuery,
    VirtualQueryEx,
    VirtualLock,
    VirtualUnlock,
    MapViewOfFile,
    MapViewOfFileEx,
    MapViewOfFile3,
    UnmapViewOfFile,
    UnmapViewOfFile2,
    UnmapViewOfFileEx,
    CreateFileMapping,
    DiscardVirtualMemory,
    OfferVirtualMemory,
    ReclaimVirtualMemory,
    PrefetchVirtualMemory,
    FlushViewOfFile,
    SetWorkingSetSize,
    GetWriteWatch,
    ResetWriteWatch,
    EmptyWorkingSet,
    QueryWorkingSetEx,
    ReadProcessMemory,
    WriteProcessMemory,
    NtWriteVirtualMemory,
    D3d12Made,
}

const APIS: usize = Api::D3d12Made as usize + 1;

impl Api {
    pub fn name(self) -> &'static str {
        NAMES[self as usize]
    }

    fn from(n: u8) -> Api {
        ALL[(n as usize).min(APIS - 1)]
    }
}

const ALL: [Api; APIS] = [
    Api::VirtualAlloc,
    Api::VirtualAlloc2,
    Api::VirtualFree,
    Api::VirtualProtect,
    Api::VirtualQuery,
    Api::VirtualQueryEx,
    Api::VirtualLock,
    Api::VirtualUnlock,
    Api::MapViewOfFile,
    Api::MapViewOfFileEx,
    Api::MapViewOfFile3,
    Api::UnmapViewOfFile,
    Api::UnmapViewOfFile2,
    Api::UnmapViewOfFileEx,
    Api::CreateFileMapping,
    Api::DiscardVirtualMemory,
    Api::OfferVirtualMemory,
    Api::ReclaimVirtualMemory,
    Api::PrefetchVirtualMemory,
    Api::FlushViewOfFile,
    Api::SetWorkingSetSize,
    Api::GetWriteWatch,
    Api::ResetWriteWatch,
    Api::EmptyWorkingSet,
    Api::QueryWorkingSetEx,
    Api::ReadProcessMemory,
    Api::WriteProcessMemory,
    Api::NtWriteVirtualMemory,
    Api::D3d12Made,
];

const NAMES: [&str; APIS] = [
    "VirtualAlloc",
    "VirtualAlloc2",
    "VirtualFree",
    "VirtualProtect",
    "VirtualQuery",
    "VirtualQueryEx",
    "VirtualLock",
    "VirtualUnlock",
    "MapViewOfFile",
    "MapViewOfFileEx",
    "MapViewOfFile3",
    "UnmapViewOfFile",
    "UnmapViewOfFile2",
    "UnmapViewOfFileEx",
    "CreateFileMapping",
    "DiscardVirtualMemory",
    "OfferVirtualMemory",
    "ReclaimVirtualMemory",
    "PrefetchVirtualMemory",
    "FlushViewOfFile",
    "SetProcessWorkingSetSize",
    "GetWriteWatch",
    "ResetWriteWatch",
    "EmptyWorkingSet",
    "QueryWorkingSetEx",
    "ReadProcessMemory",
    "WriteProcessMemory",
    "NtWriteVirtualMemory",
    "D3D12 heap or mapped buffer made",
];

pub const BUCKETS: usize = 5;

pub fn bucket(ns: u64) -> usize {
    match ns {
        0..10_000 => 0,
        10_000..50_000 => 1,
        50_000..200_000 => 2,
        200_000..1_000_000 => 3,
        _ => 4,
    }
}

pub const LONG_NS: u64 = 1_000_000;

pub struct Site {
    key: AtomicUsize,
    api: AtomicU8,
    count: AtomicU64,
    ns: AtomicU64,
    longest: AtomicU64,
    bytes: AtomicU64,
    fresh: AtomicU64,
    first: AtomicU64,
    hist: [AtomicU64; BUCKETS],
}

impl Site {
    const fn new() -> Site {
        Site {
            key: AtomicUsize::new(0),
            api: AtomicU8::new(0),
            count: AtomicU64::new(0),
            ns: AtomicU64::new(0),
            longest: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            fresh: AtomicU64::new(0),
            first: AtomicU64::new(0),
            hist: [const { AtomicU64::new(0) }; BUCKETS],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Taken {
    pub key: usize,
    pub api: Api,
    pub count: u64,
    pub ns: u64,
    pub longest: u64,
    pub bytes: u64,
    pub fresh: u64,
    pub first: u64,
    pub hist: [u64; BUCKETS],
}

pub struct Table<const N: usize> {
    sites: [Site; N],
}

impl<const N: usize> Table<N> {
    pub const fn new() -> Self {
        Table { sites: [const { Site::new() }; N] }
    }

    fn site(&self, key: usize, api: Api) -> Option<&Site> {
        let start = ((key >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 20) % N;
        for i in 0..N {
            let site = &self.sites[(start + i) % N];
            let at = site.key.load(Acquire);
            if at == key {
                return Some(site);
            }
            if at == 0 {
                match site.key.compare_exchange(0, key, AcqRel, Acquire) {
                    Ok(_) => {
                        site.api.store(api as u8, Relaxed);
                        return Some(site);
                    }
                    Err(now) if now == key => return Some(site),
                    Err(_) => {}
                }
            }
        }
        None
    }

    pub fn add(&self, key: usize, api: Api, ns: u64, bytes: u64, fresh: u64) {
        let Some(site) = self.site(key, api) else { return };
        site.count.fetch_add(1, Relaxed);
        site.ns.fetch_add(ns, Relaxed);
        site.longest.fetch_max(ns, Relaxed);
        site.bytes.fetch_add(bytes, Relaxed);
        site.fresh.fetch_add(fresh, Relaxed);
        site.hist[bucket(ns)].fetch_add(1, Relaxed);
    }

    pub fn blame(&self, key: usize, api: Api, ns: u64, first: bool) {
        let Some(site) = self.site(key, api) else { return };
        site.count.fetch_add(1, Relaxed);
        site.ns.fetch_add(ns, Relaxed);
        site.longest.fetch_max(ns, Relaxed);
        site.first.fetch_add(u64::from(first), Relaxed);
        site.hist[bucket(ns)].fetch_add(1, Relaxed);
    }

    pub fn take(&self) -> Vec<Taken> {
        let mut all: Vec<Taken> = self
            .sites
            .iter()
            .filter(|s| s.key.load(Acquire) != 0 && s.count.load(Relaxed) != 0)
            .map(|s| Taken {
                key: s.key.load(Relaxed),
                api: Api::from(s.api.load(Relaxed)),
                count: s.count.swap(0, Relaxed),
                ns: s.ns.swap(0, Relaxed),
                longest: s.longest.swap(0, Relaxed),
                bytes: s.bytes.swap(0, Relaxed),
                fresh: s.fresh.swap(0, Relaxed),
                first: s.first.swap(0, Relaxed),
                hist: std::array::from_fn(|i| s.hist[i].swap(0, Relaxed)),
            })
            .collect();
        all.sort_by(|a, b| b.ns.cmp(&a.ns).then(b.count.cmp(&a.count)));
        all
    }
}

impl<const N: usize> Default for Table<N> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Call {
    seq: AtomicU32,
    key: AtomicUsize,
    api: AtomicU8,
    bytes: AtomicU64,
    start: AtomicU64,
    end: AtomicU64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub key: usize,
    pub api: Api,
    pub bytes: u64,
    pub start: u64,
    pub end: u64,
}

impl Call {
    const fn new() -> Call {
        Call {
            seq: AtomicU32::new(0),
            key: AtomicUsize::new(0),
            api: AtomicU8::new(0),
            bytes: AtomicU64::new(0),
            start: AtomicU64::new(0),
            end: AtomicU64::new(0),
        }
    }

    fn write(&self, seen: Seen) {
        self.seq.fetch_add(1, Relaxed);
        fence(Release);
        self.key.store(seen.key, Relaxed);
        self.api.store(seen.api as u8, Relaxed);
        self.bytes.store(seen.bytes, Relaxed);
        self.start.store(seen.start, Relaxed);
        self.end.store(seen.end, Relaxed);
        self.seq.fetch_add(1, Release);
    }

    fn ended(&self, end: u64) {
        self.seq.fetch_add(1, Relaxed);
        fence(Release);
        self.end.store(end, Relaxed);
        self.seq.fetch_add(1, Release);
    }

    fn read(&self) -> Option<Seen> {
        let before = self.seq.load(Acquire);
        if before & 1 != 0 {
            return None;
        }
        let seen = Seen {
            key: self.key.load(Relaxed),
            api: Api::from(self.api.load(Relaxed)),
            bytes: self.bytes.load(Relaxed),
            start: self.start.load(Relaxed),
            end: self.end.load(Relaxed),
        };
        fence(Acquire);
        (self.seq.load(Relaxed) == before && seen.start != 0).then_some(seen)
    }
}

pub const RECENT: usize = 8;

pub const RECENT_NS: u64 = 20_000;

pub struct Lane {
    used: AtomicBool,
    thread: AtomicU32,
    now: Call,
    recent: [Call; RECENT],
    next: AtomicUsize,
}

impl Lane {
    const fn new() -> Lane {
        Lane {
            used: AtomicBool::new(false),
            thread: AtomicU32::new(0),
            now: Call::new(),
            recent: [const { Call::new() }; RECENT],
            next: AtomicUsize::new(0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overlap {
    pub key: usize,
    pub api: Api,
    pub thread: u32,
    pub bytes: u64,
    pub ticks: u64,
    pub first: bool,
    pub running: bool,
    pub ahead: u64,
}

pub struct Lanes<const N: usize> {
    lanes: [Lane; N],
}

impl<const N: usize> Lanes<N> {
    pub const fn new() -> Self {
        Lanes { lanes: [const { Lane::new() }; N] }
    }

    pub fn take(&self, thread: u32) -> Option<usize> {
        let i = self.lanes.iter().position(|l| l.used.compare_exchange(false, true, Acquire, Relaxed).is_ok())?;
        let lane = &self.lanes[i];
        lane.thread.store(thread, Relaxed);
        lane.now.write(Seen { key: 0, api: Api::VirtualAlloc, bytes: 0, start: 0, end: 0 });
        for c in &lane.recent {
            c.write(Seen { key: 0, api: Api::VirtualAlloc, bytes: 0, start: 0, end: 0 });
        }
        Some(i)
    }

    pub fn give_back(&self, i: usize) {
        self.lanes[i].used.store(false, Release);
    }

    pub fn begin(&self, i: usize, key: usize, api: Api, bytes: u64, start: u64) {
        self.lanes[i].now.write(Seen { key, api, bytes, start, end: 0 });
    }

    pub fn end(&self, i: usize, end: u64, keep: u64) {
        let lane = &self.lanes[i];
        let Some(mut call) = lane.now.read() else { return };
        lane.now.ended(end);
        if end.saturating_sub(call.start) >= keep {
            call.end = end;
            let n = lane.next.fetch_add(1, Relaxed);
            lane.recent[n % RECENT].write(call);
        }
    }

    pub fn during(&self, own: Option<usize>, start: u64, end: u64) -> Vec<Overlap> {
        let mut out = Vec::new();
        for (i, lane) in self.lanes.iter().enumerate() {
            if Some(i) == own || !lane.used.load(Acquire) {
                continue;
            }
            let thread = lane.thread.load(Relaxed);
            let mut seen: Vec<Seen> = lane.recent.iter().filter_map(Call::read).collect();
            if let Some(now) = lane.now.read() {
                if now.end == 0 {
                    seen.push(now);
                }
            }
            for c in seen {
                let c_end = if c.end == 0 { end } else { c.end };
                if c.start < end && c_end > start {
                    out.push(Overlap {
                        key: c.key,
                        api: c.api,
                        thread,
                        bytes: c.bytes,
                        ticks: c_end.min(end) - c.start.max(start),
                        first: c.start < start,
                        running: c.end == 0,
                        ahead: start.saturating_sub(c.start),
                    });
                }
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.ticks));
        out
    }
}

impl<const N: usize> Default for Lanes<N> {
    fn default() -> Self {
        Self::new()
    }
}

static SITES: Table<4096> = Table::new();
static BLAME: Table<1024> = Table::new();
static LANES: Lanes<256> = Lanes::new();

static LONG: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub const LONG_SAID: u64 = 40;

#[inline]
fn ticks() -> u64 {
    let mut t = 0i64;
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    t as u64
}

fn ns_per_tick() -> f64 {
    static NS: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *NS.get_or_init(|| {
        let mut f = 0i64;
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
        1e9 / f.max(1) as f64
    })
}

fn to_ns(ticks: u64) -> u64 {
    (ticks as f64 * ns_per_tick()) as u64
}

struct Own(Option<usize>);

impl Drop for Own {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            LANES.give_back(i);
        }
    }
}

thread_local! {
    static OWN: std::cell::OnceCell<Own> = const { std::cell::OnceCell::new() };
}

fn own_lane() -> Option<usize> {
    OWN.try_with(|own| {
        own.get_or_init(|| {
            let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            Own(LANES.take(thread))
        })
        .0
    })
    .ok()
    .flatten()
}

pub struct Started {
    key: usize,
    api: Api,
    bytes: u64,
    fresh: u64,
    start: u64,
    lane: Option<usize>,
    faults: u64,
}

#[inline]
pub fn begin(site: &'static Location<'static>, api: Api, bytes: usize, fresh: usize) -> Option<Started> {
    if !on() {
        return None;
    }
    begin_on(site, api, bytes, fresh)
}

#[inline(never)]
fn begin_on(site: &'static Location<'static>, api: Api, bytes: usize, fresh: usize) -> Option<Started> {
    let key = site as *const Location<'static> as usize;
    let lane = own_lane();
    let faults = if api == Api::GetWriteWatch { page_faults() } else { 0 };
    let start = ticks();
    if let Some(i) = lane {
        LANES.begin(i, key, api, bytes as u64, start);
    }
    Some(Started { key, api, bytes: bytes as u64, fresh: fresh as u64, start, lane, faults })
}

#[inline]
pub fn end(started: Option<Started>) {
    if let Some(s) = started {
        end_on(s);
    }
}

#[inline(never)]
fn end_on(s: Started) {
    let end = ticks();
    let ns = to_ns(end - s.start);
    if let Some(i) = s.lane {
        LANES.end(i, end, (RECENT_NS as f64 / ns_per_tick()) as u64);
    }
    SITES.add(s.key, s.api, ns, s.bytes, s.fresh);
    if s.api == Api::GetWriteWatch && ns >= LONG_NS {
        long_ask(&s, end, ns);
    }
}

#[cold]
fn long_ask(s: &Started, end: u64, ns: u64) {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    let error = unsafe { GetLastError() };
    let during = LANES.during(s.lane, s.start, end);
    let faults = page_faults().saturating_sub(s.faults);
    LONG[4].fetch_add(faults, Relaxed);
    LONG[0].fetch_add(1, Relaxed);
    LONG[1].fetch_add(ns, Relaxed);
    if during.is_empty() {
        LONG[2].fetch_add(1, Relaxed);
    }
    let mut blamed: Vec<usize> = Vec::new();
    for o in &during {
        if blamed.contains(&o.key) {
            continue;
        }
        blamed.push(o.key);
        BLAME.blame(o.key, o.api, to_ns(o.ticks), o.first);
    }
    if LONG[3].fetch_add(1, Relaxed) < LONG_SAID {
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let mut what = String::new();
        for o in during.iter().take(6) {
            use std::fmt::Write;
            let _ = write!(
                what,
                "; {} {} thread {} ({} KB, began {:.2} ms {}, ran {:.2} ms of it, {})",
                site_name(o.key),
                o.api.name(),
                o.thread,
                o.bytes >> 10,
                to_ns(o.ahead) as f64 / 1e6,
                if o.first { "before it" } else { "after it began" },
                to_ns(o.ticks) as f64 / 1e6,
                if o.running { "still running" } else { "ended" },
            );
        }
        if what.is_empty() {
            what.push_str("; no memory call of ours ran during it (a page-fault storm, the driver's own calls, or a call of a thread without a lane)");
        }
        tracing::info!(
            "mem calls: write-watch ask at {} took {:.2} ms on thread {thread} ({} pages of 64 KiB; the process took {faults} page faults meanwhile){what}",
            site_name(s.key),
            ns as f64 / 1e6,
            s.bytes >> 16,
        );
    }
    unsafe { SetLastError(error) };
}

fn site_name(key: usize) -> String {
    if key == 0 {
        return "?".into();
    }
    let at = unsafe { &*(key as *const Location<'static>) };
    let file = at.file().replace('\\', "/");
    let file = file.rsplit_once("crates/").map_or(file.as_str(), |(_, f)| f).to_owned();
    format!("{file}:{}", at.line())
}

#[track_caller]
#[inline]
pub fn metered<T>(api: Api, bytes: usize, call: impl FnOnce() -> T) -> T {
    let s = begin(Location::caller(), api, bytes, 0);
    let r = call();
    end(s);
    r
}

#[derive(Clone, Copy, Debug)]
pub enum Fix {
    SectionKept = 0,
    SectionReused,
    SectionZeroed,
    SectionLetGo,
    SectionMissed,
    GuardKept,
    GuardKeptAgain,
    GuardKeptAsked,
    ViewsMappedTitle,
    ViewsNotedTitle,
    ViewsRemainder,
    ViewsUnmapped,
    ViewsReadWindow,
    ViewsReadWindowBytes,
    ViewsLazyFellBack,
    GuardMergedRuns,
    GuardMergedBlocks,
    GuardRunsCut,
    GuardRunsCutPieces,
    GuardWidened,
    GuardWidenedBlocks,
    GuardWidenRefused,
}

const FIXES: usize = Fix::GuardWidenRefused as usize + 1;
const FIX_NAMES: [&str; FIXES] = [
    "freed sections kept (LEILA_SECTION_KEEP)",
    "allocations served by a kept one",
    "MB zeroed for them",
    "kept ones let go",
    "allocations with none of their size kept",
    "guarded blocks kept writable (LEILA_GUARD_STREAK)",
    "kept again at once after a re-try",
    "askings that left a kept block open, told as written",
    "title page views mapped on the host",
    "title page views kept in the books alone",
    "views mapped again for the rest of a cut view",
    "host views unmapped",
    "reads of title views from the sections' own views (LEILA_VIEW_READ_WINDOW)",
    "MB read so",
    "views to keep in the books mapped on the host after all",
    "runs of other views guarded in one call (LEILA_GUARD_MERGE)",
    "blocks in them",
    "runs to guard over several views, cut at the views' ends",
    "pieces they were cut into",
    "write faults that opened the blocks after theirs too (LEILA_GUARD_WIDEN)",
    "blocks opened so",
    "widened openings the host refused",
];
static FIX_N: [AtomicU64; FIXES] = [const { AtomicU64::new(0) }; FIXES];

pub fn fix(what: Fix, n: u64) {
    FIX_N[what as usize].fetch_add(n, Relaxed);
}

#[cfg(test)]
pub(crate) fn fixed(what: Fix) -> u64 {
    FIX_N[what as usize].load(Relaxed)
}

static FRAMES: Mutex<f64> = Mutex::new(0.0);

pub fn line(frames: f64) {
    let all = {
        let mut since = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        *since += frames;
        if *since < 600.0 {
            return;
        }
        std::mem::replace(&mut *since, 0.0)
    };
    if on() {
        report(all);
    }
    let fixes: [u64; FIXES] = std::array::from_fn(|i| FIX_N[i].swap(0, Relaxed));
    if fixes.iter().any(|&n| n != 0) {
        let mut said = String::new();
        for (i, n) in fixes.iter().enumerate() {
            use std::fmt::Write;
            let mb = i == Fix::SectionZeroed as usize || i == Fix::ViewsReadWindowBytes as usize;
            let n = if mb { *n as f64 / (1u64 << 20) as f64 } else { *n as f64 };
            let _ = write!(said, "{}{}: {:.2} a frame", if said.is_empty() { "" } else { "; " }, FIX_NAMES[i], n / all);
        }
        tracing::info!("mem fixes, over {all:.0} frames: {said}");
    }
}

fn page_faults() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(windows_sys::Win32::System::Threading::GetCurrentProcess(), &mut c, c.cb) };
    u64::from(c.PageFaultCount)
}

fn report(frames: f64) {
    static FAULTS: AtomicU64 = AtomicU64::new(0);
    let faults = page_faults();
    let was = FAULTS.swap(faults, Relaxed);
    let sites = SITES.take();
    let blame = BLAME.take();
    let long: [u64; 5] = std::array::from_fn(|i| LONG[i].swap(0, Relaxed));
    let per = |n: u64| n as f64 / frames;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let mb = |b: u64| b as f64 / (1u64 << 20) as f64 / frames;
    let (calls, ns, bytes, fresh) = sites.iter().fold((0, 0, 0, 0), |a, s| (a.0 + s.count, a.1 + s.ns, a.2 + s.bytes, a.3 + s.fresh));
    tracing::info!(
        "mem calls, over {frames:.0} frames, all: {:.1} calls a frame, {:.2} ms a frame, {:.1} MB a frame, {:.1} MB newly committed or mapped a frame, {:.0} page faults a frame{}; write-watch asks over 1 ms: {:.2} a frame, {:.2} ms a frame, {:.2} a frame with no memory call of ours running, {:.0} page faults during them a frame; {} sites",
        per(calls),
        ms(ns),
        mb(bytes),
        mb(fresh),
        if was == 0 { 0.0 } else { per(faults.saturating_sub(was)) },
        if was == 0 { " (from the next report on)" } else { "" },
        per(long[0]),
        ms(long[1]),
        per(long[2]),
        per(long[4]),
        sites.len(),
    );
    for s in sites.iter().take(60) {
        tracing::info!(
            "mem calls, over {frames:.0} frames: {} {}: {:.2} a frame, {:.3} ms a frame, longest {:.2} ms, {:.2} MB a frame (new {:.2}); <10us {:.1} / 10-50 {:.2} / 50-200 {:.2} / 0.2-1ms {:.2} / >1ms {:.2} a frame",
            site_name(s.key),
            s.api.name(),
            per(s.count),
            ms(s.ns),
            s.longest as f64 / 1e6,
            mb(s.bytes),
            mb(s.fresh),
            per(s.hist[0]),
            per(s.hist[1]),
            per(s.hist[2]),
            per(s.hist[3]),
            per(s.hist[4]),
        );
    }
    if !blame.is_empty() {
        let mut said = String::new();
        for b in blame.iter().take(20) {
            use std::fmt::Write;
            let _ = write!(
                said,
                "; {} {}: in {} asks ({} began first), {:.2} ms overlapped, longest {:.2} ms",
                site_name(b.key),
                b.api.name(),
                b.count,
                b.first,
                b.ns as f64 / 1e6,
                b.longest as f64 / 1e6,
            );
        }
        tracing::info!("mem calls, long write-watch asks overlapped by, over {frames:.0} frames ({} asks){said}", long[0]);
    }
}

#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
pub mod sys {
    use super::{Api, begin, end};
    use core::ffi::c_void;
    use std::panic::Location;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Memory as m;
    pub use windows_sys::Win32::System::Memory::*;
    use windows_sys::core::{BOOL, PCWSTR};

    fn commits(kind: u32, size: usize) -> usize {
        if kind & (m::MEM_COMMIT | m::MEM_REPLACE_PLACEHOLDER) != 0 { size } else { 0 }
    }

    macro_rules! metered {
        ($api:expr, $bytes:expr, $fresh:expr, $call:expr) => {{
            let s = begin(Location::caller(), $api, $bytes, $fresh);
            let r = $call;
            end(s);
            r
        }};
    }

    #[track_caller]
    #[inline]
    pub unsafe fn VirtualAlloc(at: *const c_void, size: usize, kind: VIRTUAL_ALLOCATION_TYPE, protect: PAGE_PROTECTION_FLAGS) -> *mut c_void {
        metered!(Api::VirtualAlloc, size, commits(kind, size), unsafe { m::VirtualAlloc(at, size, kind, protect) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn VirtualAlloc2(
        process: HANDLE,
        at: *const c_void,
        size: usize,
        kind: VIRTUAL_ALLOCATION_TYPE,
        protect: u32,
        params: *mut MEM_EXTENDED_PARAMETER,
        count: u32,
    ) -> *mut c_void {
        metered!(Api::VirtualAlloc2, size, commits(kind, size), unsafe { m::VirtualAlloc2(process, at, size, kind, protect, params, count) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn VirtualFree(at: *mut c_void, size: usize, kind: VIRTUAL_FREE_TYPE) -> BOOL {
        metered!(Api::VirtualFree, size, 0, unsafe { m::VirtualFree(at, size, kind) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn VirtualProtect(at: *const c_void, size: usize, new: PAGE_PROTECTION_FLAGS, old: *mut PAGE_PROTECTION_FLAGS) -> BOOL {
        metered!(Api::VirtualProtect, size, 0, unsafe { m::VirtualProtect(at, size, new, old) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn VirtualQuery(at: *const c_void, info: *mut MEMORY_BASIC_INFORMATION, len: usize) -> usize {
        metered!(Api::VirtualQuery, 0, 0, unsafe { m::VirtualQuery(at, info, len) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn VirtualQueryEx(process: HANDLE, at: *const c_void, info: *mut MEMORY_BASIC_INFORMATION, len: usize) -> usize {
        metered!(Api::VirtualQueryEx, 0, 0, unsafe { m::VirtualQueryEx(process, at, info, len) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn VirtualLock(at: *const c_void, size: usize) -> BOOL {
        metered!(Api::VirtualLock, size, 0, unsafe { m::VirtualLock(at, size) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn VirtualUnlock(at: *const c_void, size: usize) -> BOOL {
        metered!(Api::VirtualUnlock, size, 0, unsafe { m::VirtualUnlock(at, size) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn MapViewOfFile(section: HANDLE, access: FILE_MAP, high: u32, low: u32, size: usize) -> MEMORY_MAPPED_VIEW_ADDRESS {
        metered!(Api::MapViewOfFile, size, size, unsafe { m::MapViewOfFile(section, access, high, low, size) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn MapViewOfFileEx(section: HANDLE, access: FILE_MAP, high: u32, low: u32, size: usize, at: *const c_void) -> MEMORY_MAPPED_VIEW_ADDRESS {
        metered!(Api::MapViewOfFileEx, size, size, unsafe { m::MapViewOfFileEx(section, access, high, low, size, at) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn MapViewOfFile3(
        section: HANDLE,
        process: HANDLE,
        at: *const c_void,
        offset: u64,
        size: usize,
        kind: VIRTUAL_ALLOCATION_TYPE,
        protect: u32,
        params: *mut MEM_EXTENDED_PARAMETER,
        count: u32,
    ) -> MEMORY_MAPPED_VIEW_ADDRESS {
        metered!(Api::MapViewOfFile3, size, size, unsafe {
            m::MapViewOfFile3(section, process, at, offset, size, kind, protect, params, count)
        })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn UnmapViewOfFile(at: MEMORY_MAPPED_VIEW_ADDRESS) -> BOOL {
        metered!(Api::UnmapViewOfFile, 0, 0, unsafe { m::UnmapViewOfFile(at) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn UnmapViewOfFile2(process: HANDLE, at: MEMORY_MAPPED_VIEW_ADDRESS, flags: UNMAP_VIEW_OF_FILE_FLAGS) -> BOOL {
        metered!(Api::UnmapViewOfFile2, 0, 0, unsafe { m::UnmapViewOfFile2(process, at, flags) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn UnmapViewOfFileEx(at: MEMORY_MAPPED_VIEW_ADDRESS, flags: UNMAP_VIEW_OF_FILE_FLAGS) -> BOOL {
        metered!(Api::UnmapViewOfFileEx, 0, 0, unsafe { m::UnmapViewOfFileEx(at, flags) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn CreateFileMappingW(
        file: HANDLE,
        attributes: *const SECURITY_ATTRIBUTES,
        protect: PAGE_PROTECTION_FLAGS,
        high: u32,
        low: u32,
        name: PCWSTR,
    ) -> HANDLE {
        let size = ((high as u64) << 32 | low as u64) as usize;
        metered!(Api::CreateFileMapping, size, 0, unsafe { m::CreateFileMappingW(file, attributes, protect, high, low, name) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn DiscardVirtualMemory(at: *mut c_void, size: usize) -> u32 {
        metered!(Api::DiscardVirtualMemory, size, 0, unsafe { m::DiscardVirtualMemory(at, size) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn OfferVirtualMemory(at: *mut c_void, size: usize, priority: OFFER_PRIORITY) -> u32 {
        metered!(Api::OfferVirtualMemory, size, 0, unsafe { m::OfferVirtualMemory(at, size, priority) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn ReclaimVirtualMemory(at: *const c_void, size: usize) -> u32 {
        metered!(Api::ReclaimVirtualMemory, size, 0, unsafe { m::ReclaimVirtualMemory(at, size) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn PrefetchVirtualMemory(process: HANDLE, n: usize, ranges: *const WIN32_MEMORY_RANGE_ENTRY, flags: u32) -> BOOL {
        let size = if ranges.is_null() {
            0
        } else {
            unsafe { std::slice::from_raw_parts(ranges, n) }.iter().map(|r| r.NumberOfBytes).sum()
        };
        metered!(Api::PrefetchVirtualMemory, size, 0, unsafe { m::PrefetchVirtualMemory(process, n, ranges, flags) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn FlushViewOfFile(at: *const c_void, size: usize) -> BOOL {
        metered!(Api::FlushViewOfFile, size, 0, unsafe { m::FlushViewOfFile(at, size) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn SetProcessWorkingSetSizeEx(process: HANDLE, least: usize, most: usize, flags: SETPROCESSWORKINGSETSIZEEX_FLAGS) -> BOOL {
        metered!(Api::SetWorkingSetSize, 0, 0, unsafe { m::SetProcessWorkingSetSizeEx(process, least, most, flags) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn GetWriteWatch(
        flags: u32,
        at: *const c_void,
        size: usize,
        found: *mut *mut c_void,
        count: *mut usize,
        granularity: *mut u32,
    ) -> u32 {
        metered!(Api::GetWriteWatch, size, 0, unsafe { m::GetWriteWatch(flags, at, size, found, count, granularity) })
    }

    #[track_caller]
    #[inline]
    pub unsafe fn ResetWriteWatch(at: *const c_void, size: usize) -> u32 {
        metered!(Api::ResetWriteWatch, size, 0, unsafe { m::ResetWriteWatch(at, size) })
    }
}

#[allow(non_snake_case, clippy::missing_safety_doc)]
pub mod ps {
    use super::{Api, begin, end};
    use core::ffi::c_void;
    use std::panic::Location;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::ProcessStatus as p;
    pub use windows_sys::Win32::System::ProcessStatus::*;
    use windows_sys::core::BOOL;

    #[track_caller]
    #[inline]
    pub unsafe fn K32EmptyWorkingSet(process: HANDLE) -> BOOL {
        let s = begin(Location::caller(), Api::EmptyWorkingSet, 0, 0);
        let r = unsafe { p::K32EmptyWorkingSet(process) };
        end(s);
        r
    }

    #[track_caller]
    #[inline]
    pub unsafe fn K32QueryWorkingSetEx(process: HANDLE, info: *mut c_void, len: u32) -> BOOL {
        let s = begin(Location::caller(), Api::QueryWorkingSetEx, (len as usize / 16) << 12, 0);
        let r = unsafe { p::K32QueryWorkingSetEx(process, info, len) };
        end(s);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_split_at_10_50_200_us_and_1_ms() {
        assert_eq!(bucket(0), 0);
        assert_eq!(bucket(9_999), 0);
        assert_eq!(bucket(10_000), 1);
        assert_eq!(bucket(49_999), 1);
        assert_eq!(bucket(50_000), 2);
        assert_eq!(bucket(199_999), 2);
        assert_eq!(bucket(200_000), 3);
        assert_eq!(bucket(999_999), 3);
        assert_eq!(bucket(1_000_000), 4);
        assert_eq!(bucket(u64::MAX), 4);
    }

    #[test]
    fn api_names_follow_the_order() {
        for (i, api) in ALL.iter().enumerate() {
            assert_eq!(*api as usize, i);
            assert_eq!(Api::from(i as u8), *api);
        }
        assert_eq!(Api::GetWriteWatch.name(), "GetWriteWatch");
        assert_eq!(Api::NtWriteVirtualMemory.name(), "NtWriteVirtualMemory");
    }

    #[test]
    fn a_table_counts_per_site_and_takes_largest_first() {
        let t: Table<16> = Table::new();
        t.add(0x1000, Api::VirtualProtect, 5_000, 4096, 0);
        t.add(0x1000, Api::VirtualProtect, 2_000_000, 65536, 0);
        t.add(0x2000, Api::MapViewOfFile3, 300_000, 65536, 65536);
        let taken = t.take();
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].key, 0x1000);
        assert_eq!(taken[0].api, Api::VirtualProtect);
        assert_eq!(taken[0].count, 2);
        assert_eq!(taken[0].ns, 2_005_000);
        assert_eq!(taken[0].longest, 2_000_000);
        assert_eq!(taken[0].bytes, 69632);
        assert_eq!(taken[0].hist, [1, 0, 0, 0, 1]);
        assert_eq!(taken[1].fresh, 65536);
        assert_eq!(taken[1].hist, [0, 0, 0, 1, 0]);
        assert!(t.take().is_empty());
        t.add(0x2000, Api::MapViewOfFile3, 1, 0, 0);
        assert_eq!(t.take()[0].count, 1);
    }

    #[test]
    fn a_full_table_drops_new_sites_and_keeps_old_ones() {
        let t: Table<4> = Table::new();
        for k in 1..=6usize {
            t.add(k * 8, Api::VirtualAlloc, 10, 0, 0);
        }
        t.add(8, Api::VirtualAlloc, 10, 0, 0);
        let taken = t.take();
        assert_eq!(taken.len(), 4);
        assert_eq!(taken.iter().map(|s| s.count).sum::<u64>(), 5);
    }

    #[test]
    fn blame_counts_asks_and_those_begun_first() {
        let t: Table<8> = Table::new();
        t.blame(0x10, Api::UnmapViewOfFile2, 1_500_000, true);
        t.blame(0x10, Api::UnmapViewOfFile2, 500_000, false);
        let taken = t.take();
        assert_eq!(taken[0].count, 2);
        assert_eq!(taken[0].first, 1);
        assert_eq!(taken[0].longest, 1_500_000);
    }

    #[test]
    fn a_call_running_through_an_ask_is_found() {
        let lanes: Lanes<4> = Lanes::new();
        let me = lanes.take(1).unwrap();
        let other = lanes.take(2).unwrap();
        lanes.begin(other, 0xAA, Api::UnmapViewOfFile2, 65536, 100);
        let during = lanes.during(Some(me), 150, 400);
        assert_eq!(during.len(), 1);
        assert_eq!(during[0].key, 0xAA);
        assert_eq!(during[0].thread, 2);
        assert!(during[0].running && during[0].first);
        assert_eq!(during[0].ticks, 250);
        assert_eq!(during[0].ahead, 50);
    }

    #[test]
    fn a_call_ended_during_an_ask_is_found_and_short_or_older_ones_not() {
        let lanes: Lanes<4> = Lanes::new();
        let me = lanes.take(1).unwrap();
        let other = lanes.take(2).unwrap();
        lanes.begin(other, 0x01, Api::VirtualProtect, 0, 10);
        lanes.end(other, 90, 20);
        lanes.begin(other, 0x02, Api::VirtualFree, 0, 120);
        lanes.end(other, 300, 20);
        lanes.begin(other, 0x03, Api::VirtualQuery, 0, 310);
        lanes.end(other, 315, 20);
        lanes.begin(me, 0x04, Api::GetWriteWatch, 0, 150);
        let during = lanes.during(Some(me), 150, 400);
        assert_eq!(during.len(), 1, "{during:?}");
        assert_eq!(during[0].key, 0x02);
        assert!(!during[0].running);
        assert_eq!(during[0].ticks, 150);
        assert!(during[0].first);
    }

    #[test]
    fn a_lane_keeps_its_last_calls_and_is_given_back() {
        let lanes: Lanes<2> = Lanes::new();
        let a = lanes.take(7).unwrap();
        let b = lanes.take(8).unwrap();
        assert!(lanes.take(9).is_none());
        for k in 0..(RECENT as u64 + 3) {
            lanes.begin(a, 0x100 + k as usize, Api::VirtualAlloc, 0, 1000 + k * 100);
            lanes.end(a, 1000 + k * 100 + 50, 1);
        }
        let during = lanes.during(Some(b), 0, u64::MAX);
        assert_eq!(during.len(), RECENT);
        assert!(during.iter().all(|o| o.key >= 0x103));
        lanes.give_back(a);
        assert!(lanes.during(Some(b), 0, u64::MAX).is_empty());
        let c = lanes.take(9).unwrap();
        assert_eq!(c, a);
        assert!(lanes.during(Some(b), 0, u64::MAX).is_empty());
    }
}
