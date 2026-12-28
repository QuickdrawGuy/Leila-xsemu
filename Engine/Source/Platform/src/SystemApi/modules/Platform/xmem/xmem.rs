#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_COMMITMENT_LIMIT, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, DELETE, FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT,
    SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQueryEx,
};
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::BOOL;

use crate::{HleModule, hle_export};

pub(crate) mod late;

const MIB: usize = 1 << 20;

static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reservation {
    size: usize,
    id: u64,
}

static RESERVATIONS: Mutex<BTreeMap<usize, Reservation>> = Mutex::new(BTreeMap::new());
static NEXT_RESERVATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn reservations() -> MutexGuard<'static, BTreeMap<usize, Reservation>> {
    RESERVATIONS.lock().unwrap_or_else(|e| e.into_inner())
}

fn record_reservation(base: usize, size: usize) {
    let id = NEXT_RESERVATION.fetch_add(1, Ordering::Relaxed);
    reservations().insert(base, Reservation { size, id });
}

fn tracking() -> bool {
    cfg!(test) || report_title_memory()
}

fn records(kind: u32) -> bool {
    kind & MEM_RESERVE != 0 && kind & MEM_RESERVE_PLACEHOLDER == 0
}
static HEAP_BYTES: AtomicUsize = AtomicUsize::new(0);
static REGISTRY: std::sync::OnceLock<Mutex<HashMap<usize, Layout>>> = std::sync::OnceLock::new();

fn registry() -> &'static Mutex<HashMap<usize, Layout>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_block(
    registry: &Mutex<HashMap<usize, Layout>>,
    user: usize,
    layout: Layout,
    reserve: impl FnOnce(&mut HashMap<usize, Layout>) -> Result<(), std::collections::TryReserveError>,
) -> bool {
    let mut registry = registry.lock().unwrap_or_else(|e| e.into_inner());
    if reserve(&mut registry).is_err() {
        return false;
    }
    registry.insert(user, layout);
    true
}
static PHYSICAL_BYTES: AtomicUsize = AtomicUsize::new(0);

fn committed_private(reservations: &mut Vec<(usize, usize)>) -> Option<usize> {
    committed_private_with(reservations, |at| {
        use windows_sys::Win32::System::Memory::VirtualQuery;
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let known = unsafe { VirtualQuery(at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
        known.then_some(info)
    })
}

fn committed_private_with(
    reservations: &mut Vec<(usize, usize)>,
    mut query: impl FnMut(usize) -> Option<MEMORY_BASIC_INFORMATION>,
) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_FREE, MEM_PRIVATE};
    let mut total = 0;
    let mut complete = true;
    reservations.retain(|&(base, size)| {
        let end = base.saturating_add(size);
        let mut at = base;
        let mut committed = 0;
        while at < end {
            let Some(info) = query(at).filter(|info| info.RegionSize != 0) else {
                complete = false;
                break;
            };
            if info.State == MEM_FREE || info.AllocationBase as usize != base {
                return false;
            }
            let next = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
            if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
                committed += next - at;
            }
            at = next;
        }
        total += committed;
        true
    });
    complete.then_some(total)
}

fn release_reservation(base: usize, free: impl FnOnce() -> bool) -> bool {
    let before = reservations().get(&base).copied();
    let freed = free();
    if freed && let Some(entry) = before {
        let mut map = reservations();
        if map.get(&base) == Some(&entry) {
            map.remove(&base);
        }
    }
    freed
}

extern "system" fn title_virtual_free(address: *mut c_void, size: usize, kind: u32) -> BOOL {
    let free = || unsafe { VirtualFree(address, size, kind) };
    if kind & MEM_RELEASE == 0 {
        return free();
    }
    late::settle_all();
    let mut freed = 0;
    release_reservation(address as usize, || {
        freed = free();
        freed != 0
    });
    freed
}

fn forget_walked_out(recorded: &[(usize, Reservation)], walked: &[(usize, usize)]) {
    let mut live = reservations();
    for (base, entry) in recorded {
        if walked.binary_search_by_key(base, |&(at, _)| at).is_err() && live.get(base) == Some(entry) {
            live.remove(base);
        }
    }
}

#[derive(Default)]
struct ReservationWalk {
    recorded: Vec<(usize, Reservation)>,
    walked: Vec<(usize, usize)>,
}

impl ReservationWalk {
    fn snapshot(&mut self, live: &BTreeMap<usize, Reservation>) {
        self.recorded.clear();
        self.recorded.extend(live.iter().map(|(&base, &entry)| (base, entry)));
        self.walked.clear();
        self.walked.extend(self.recorded.iter().map(|&(base, entry)| (base, entry.size)));
    }
}

static RESERVATION_WALK: LazyLock<Mutex<ReservationWalk>> =
    LazyLock::new(|| Mutex::new(ReservationWalk::default()));

fn title_used() -> Option<usize> {
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<(Instant, usize)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, used)) = *last
        && at.elapsed() < Duration::from_millis(250)
    {
        return Some(used);
    }
    let mut walk = RESERVATION_WALK.lock().unwrap_or_else(|e| e.into_inner());
    let live = reservations();
    walk.snapshot(&live);
    drop(live);
    let private = committed_private(&mut walk.walked);
    if walk.walked.len() < walk.recorded.len() {
        forget_walked_out(&walk.recorded, &walk.walked);
    }
    let Some(private) = private else {
        return last.map(|(_, used)| used);
    };
    let used = private + HEAP_BYTES.load(Ordering::Relaxed) + PHYSICAL_BYTES.load(Ordering::Relaxed);
    *last = Some((Instant::now(), used));
    Some(used)
}

pub(crate) fn report_title_memory() -> bool {
    static TITLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TITLE.get_or_init(|| {
        let value = std::env::var("LEILA_TITLE_MEMORY").ok();
        let title = title_mode(value.as_deref()).unwrap_or_else(|| {
            tracing::warn!(value = ?value, "LEILA_TITLE_MEMORY is neither `title` nor `process`: taken as `process`");
            false
        });
        tracing::info!(title, "title memory: what the title is told it uses (LEILA_TITLE_MEMORY=title|process)");
        title
    })
}

fn title_mode(value: Option<&str>) -> Option<bool> {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "process") => Some(false),
        Some("title") => Some(true),
        Some(_) => None,
    }
}

fn told(own: Option<usize>, process: usize, title: bool) -> usize {
    own.filter(|_| title).unwrap_or(process)
}

const PAGES_2M: u32 = 0x2000_0000;
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
const HOST_PROTECTION: u32 = 0x1ff;
const GRAPHICS: u64 = 3;
const ADDRESS_32BIT: u64 = 4;
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;

static LOW4G_CUSHION: Mutex<Option<usize>> = Mutex::new(None);

pub fn reserve_low4g_cushion() {
    let mut slot = LOW4G_CUSHION.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some() {
        return;
    }
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: std::ptr::null_mut(),
        HighestEndingAddress: u32::MAX as usize as *mut c_void,
        Alignment: 0,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    for mb in [512usize, 384, 256] {
        let at = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                mb * MIB,
                MEM_RESERVE,
                PAGE_NOACCESS,
                &mut parameter,
                1,
            )
        };
        if !at.is_null() {
            *slot = Some(at as usize);
            tracing::info!(
                at = format_args!("{at:p}"),
                size_mb = mb,
                "xmem: reserved low-4GiB cushion for 32-bit title allocations"
            );
            return;
        }
    }
}

fn release_low4g_cushion() -> bool {
    let mut slot = LOW4G_CUSHION.lock().unwrap_or_else(|e| e.into_inner());
    let Some(at) = slot.take() else {
        return false;
    };
    unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) };
    tracing::info!(
        at = format_args!("{at:#x}"),
        "xmem: released low-4GiB cushion for 32-bit title allocation"
    );
    true
}

fn address_range(flags: u64) -> (usize, usize) {
    let bits = match (flags & ADDRESS_32BIT, flags >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (0, u32::MAX as usize),
    };
    (1 << 32, (1 << bits) - 1)
}

pub extern "system" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    let (asked_kind, asked_protect) = (kind, protect);
    let (lowest, highest) = address_range(flags);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M {
            2 * MIB
        } else {
            0
        },
    };
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder {
        if kind & MEM_REPLACE_PLACEHOLDER != 0 {
            leila_gpu::regions::reserved(base as usize, size, asked_kind, flags, asked_protect, true);
            return base;
        }
        protect = PAGE_NOACCESS;
    }
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    let on_demand = base.is_null() && leila_gpu::wcdemand::on_demand(asked_kind, flags, asked_protect);
    if on_demand {
        kind &= !MEM_COMMIT;
    }
    if placeholder {
        kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let constrained = base.is_null();
    if constrained {
        kind |= MEM_RESERVE;
        if kind & MEM_RESERVE_PLACEHOLDER == 0 {
            kind |= MEM_WRITE_WATCH;
        }
    }
    let mut at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            base,
            size,
            kind,
            protect,
            if constrained {
                &mut parameter
            } else {
                std::ptr::null_mut()
            },
            constrained.into(),
        )
    };
    if at.is_null() && constrained && flags & ADDRESS_32BIT != 0 && release_low4g_cushion() {
        at = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                base,
                size,
                kind,
                protect,
                &mut parameter,
                1,
            )
        };
    }
    if at.is_null() {
        let error = std::io::Error::last_os_error();
        tracing::warn!(
            base = format_args!("{base:p}"),
            size,
            size_mb = size / MIB,
            asked_kind = format_args!("{asked_kind:#x}"),
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            lowest = format_args!("{lowest:#x}"),
            highest = format_args!("{highest:#x}"),
            %error,
            "XMemVirtualAlloc: failed"
        );
        if base.is_null() && flags & ADDRESS_32BIT != 0 {
            log_low4g_map();
        }
    } else if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc: placed by the host"
        );
    }
    if !at.is_null() {
        leila_gpu::regions::reserved(at as usize, size, asked_kind, flags, asked_protect, !base.is_null());
        if tracking() && records(kind) {
            record_reservation(at as usize, size);
        }
    }
    if on_demand && !at.is_null() {
        leila_gpu::wcdemand::reserved(at as usize, size, protect);
    }
    if kind & MEM_RESERVE_PLACEHOLDER != 0 && !at.is_null() {
        physical().reservations.insert(at as usize, size);
    }
    at
}

fn log_low4g_map() {
    use windows_sys::Win32::System::Memory::MEM_FREE;
    let mut addr: usize = 0;
    let limit: usize = 1usize << 32;
    let mut max_free: usize = 0;
    let mut total_free: usize = 0;
    let mut busy = Vec::new();
    while addr < limit {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let got = unsafe {
            VirtualQueryEx(
                GetCurrentProcess(),
                addr as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 || info.RegionSize == 0 {
            break;
        }
        let end = addr.saturating_add(info.RegionSize).min(limit);
        let span = end.saturating_sub(addr);
        if info.State == MEM_FREE {
            max_free = max_free.max(span);
            total_free += span;
        } else if span >= 32 * MIB {
            busy.push(format!(
                "{addr:#x}..{end:#x} ({} MiB, state={:#x}, type={:#x})",
                span / MIB,
                info.State,
                info.Type
            ));
        }
        addr = end;
    }
    tracing::warn!(
        max_free_mb = max_free / MIB,
        total_free_mb = total_free / MIB,
        large_regions = ?busy,
        "XMemVirtualAlloc: low 4 GiB address space map"
    );
}

#[repr(C)]
pub struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

pub extern "system" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    out: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    unsafe {
        if VirtualQueryEx(process, address, out.cast(), size) == 0 {
            return 0;
        }
        let info = &mut *out;
        info.flags = if info.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        info.tag_code = 0;
        info.tag = [0; 4];
    }
    1
}

const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
const HEADER: usize = 2 * size_of::<usize>();

fn layout(size: usize, attributes: u64) -> Option<Layout> {
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    Layout::from_size_align(size.checked_add(align)?, align).ok()
}

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);

fn hooks() -> [usize; 2] {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let at = match AT.get() {
        Some(&at) => at,
        None => match crate::runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                let at = unsafe {
                    GetProcAddress(base as _, c"__XMemAllocationHooks__".as_ptr().cast())
                }
                .map_or(0, |f| f as usize);
                tracing::debug!(found = at != 0, "xmem allocation hooks: looked up");
                at
            }),
            None => 0,
        },
    };
    if at == 0 {
        return [0; 2];
    }
    unsafe { (at as *const [usize; 2]).read() }
}

pub extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            let alloc: AllocRoutine = unsafe { std::mem::transmute(hook) };
            alloc(size, attributes)
        }
    }
}

pub extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            let free: FreeRoutine = unsafe { std::mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

pub extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    if attributes & ALLOC_32BIT != 0 {
        return XMemVirtualAlloc(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE,
        );
    }
    alloc_default(size, attributes, |user, layout| {
        register_block(registry(), user, layout, |registry| registry.try_reserve(1))
    })
}

fn alloc_default(
    size: usize,
    attributes: u64,
    register: impl FnOnce(usize, Layout) -> bool,
) -> *mut c_void {
    let Some(layout) = layout(size, attributes) else {
        return std::ptr::null_mut();
    };
    let block = unsafe { alloc(layout) };
    if block.is_null() {
        return block.cast();
    }
    let user = unsafe { block.add(layout.align()) };
    if !register(user as usize, layout) {
        unsafe { dealloc(block, layout) };
        return std::ptr::null_mut();
    }
    HEAP_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
    unsafe {
        user.sub(HEADER)
            .cast::<[usize; 2]>()
            .write([layout.size(), layout.align()]);
    }
    user.cast()
}

pub extern "system" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    unsafe {
        if attributes & ALLOC_32BIT != 0 {
            let free = || VirtualFree(address, 0, MEM_RELEASE) != 0;
            if tracking() {
                release_reservation(address as usize, free);
            } else {
                free();
            }
            return;
        }
        let user = address.cast::<u8>();
        let layout = registry().lock().unwrap_or_else(|e| e.into_inner()).remove(&(user as usize));
        let Some(layout) = layout else {
            tracing::warn!(
                "xmem: free of {:#x}, which is no live block of this allocator; nothing is freed",
                user as usize
            );
            return;
        };
        HEAP_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        dealloc(user.sub(layout.align()), layout);
    }
}

pub extern "system" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

const PAGE: usize = 64 << 10;

struct Section(HANDLE, Box<[std::sync::atomic::AtomicU64]>, usize, Mutex<Places>, bool);

static ALIAS_POOL_PAGES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ALIAS_POOL_TOUCHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn alias_pool_pages(count: usize) {
    ALIAS_POOL_PAGES.store(count, std::sync::atomic::Ordering::Relaxed);
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn touched(info: *mut EXCEPTION_POINTERS) -> i32 {
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 || r.ExceptionInformation[0] > 1 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let at = r.ExceptionInformation[1];
        use windows_sys::Win32::System::Memory::{MEM_MAPPED, VirtualQuery};
        let page = at & !0xFFF;
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let known = unsafe { VirtualQuery(page as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
        if !known || info.Type != MEM_MAPPED || info.State != MEM_RESERVE {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if unsafe { VirtualAlloc(page as *const c_void, 0x1000, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let n = ALIAS_POOL_TOUCHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::warn!(
                n,
                at = format_args!("{at:#x}"),
                code = format_args!("{:#x}", r.ExceptionAddress as usize),
                write = r.ExceptionInformation[0] == 1,
                "alias pool: the title accessed its memory, the page committed"
            );
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(touched));
    });
}

#[derive(Default)]
struct Places {
    taken: Vec<u64>,
    next: usize,
}

impl Section {
    fn take(&self, wanted: Option<usize>) -> usize {
        let n = self.2 / PAGE;
        let mut places = self.3.lock().unwrap_or_else(|e| e.into_inner());
        if places.taken.is_empty() {
            places.taken = vec![0; n.div_ceil(64)];
        }
        let free = |places: &Places, i: usize| places.taken[i / 64] >> (i % 64) & 1 == 0;
        let at = match wanted.filter(|&i| i < n && free(&places, i)) {
            Some(i) => i,
            None => {
                while places.next < n && !free(&places, places.next) {
                    places.next += 1;
                }
                places.next.min(n.saturating_sub(1))
            }
        };
        places.taken[at / 64] |= 1 << (at % 64);
        at
    }
}

unsafe impl Send for Section {}
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        leila_gpu::inplace::section_gone(self.0 as usize);
        unsafe { CloseHandle(self.0) };
    }
}

#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

struct Page {
    section: Arc<Section>,
    place: Option<usize>,
}

#[derive(Default)]
struct Physical {
    next_page: usize,
    pages: HashMap<usize, Page>,
    reservations: BTreeMap<usize, usize>,
    views: BTreeMap<usize, (usize, Slice)>,
    placeholders: Placeholders,
    hits: Vec<usize>,
}

#[derive(Default)]
struct Placeholders(BTreeMap<usize, usize>);

impl Placeholders {
    fn exact(&self, base: usize, len: usize) -> bool {
        self.0.get(&base) == Some(&len)
    }

    fn starts(&self, at: usize) -> bool {
        self.0.contains_key(&at)
    }

    fn ends(&self, at: usize) -> bool {
        self.0.range(..at).next_back().is_some_and(|(&start, &len)| start + len == at)
    }

    fn forget(&mut self, base: usize, len: usize) {
        if self.0.is_empty() {
            return;
        }
        let end = base + len;
        if let Some((&at, &size)) = self.0.range(..base).next_back()
            && at + size > base
        {
            self.0.remove(&at);
        }
        while let Some(at) = self.0.range(base..end).next().map(|(&at, _)| at) {
            self.0.remove(&at);
        }
    }

    fn one(&mut self, base: usize, len: usize) {
        self.forget(base, len);
        self.0.insert(base, len);
    }

    fn split(&mut self, base: usize, len: usize) {
        let end = base + len;
        let holder = self
            .0
            .range(..=base)
            .next_back()
            .map(|(&at, &size)| (at, at + size))
            .filter(|&(_, past)| past >= end);
        self.one(base, len);
        if let Some((at, past)) = holder {
            if at < base {
                self.0.insert(at, base - at);
            }
            if past > end {
                self.0.insert(end, past - end);
            }
        }
    }
}

impl Physical {
    fn place(&mut self, page: usize, wanted: Option<usize>) {
        let Some(p) = self.pages.get_mut(&page) else {
            return;
        };
        if p.place.is_none() {
            p.place = Some(p.section.take(wanted));
        }
    }

    fn placed_at(&self, page: usize) -> Option<(*const Section, usize)> {
        let p = self.pages.get(&page)?;
        Some((Arc::as_ptr(&p.section), p.place?))
    }

    fn placed(&self, page: usize) -> Option<Slice> {
        let p = self.pages.get(&page)?;
        Some(Slice { section: p.section.clone(), index: p.place? })
    }

    fn wanted(&self, address: usize) -> Option<usize> {
        let (&base, &len) = self.reservations.range(..=address).next_back()?;
        (address < base + len).then(|| (address - base) / PAGE)
    }
}

static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(|| {
    Mutex::new(Physical {
        next_page: 0x10_0000,
        ..Default::default()
    })
});

fn physical() -> MutexGuard<'static, Physical> {
    PHYSICAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn physical_pages_file() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = parse_physical_pages_file(std::env::var("LEILA_PHYSICAL_PAGES_FILE").ok().as_deref());
        if on {
            tracing::info!(
                "physical pages: sections are backed by sparse temporary files (LEILA_PHYSICAL_PAGES_FILE=1)"
            );
        }
        on
    });
    *ON
}

fn parse_physical_pages_file(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

#[cfg(windows)]
fn file_backed_section_at(size: usize, path: &std::path::Path) -> Option<HANDLE> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let raw = unsafe {
        CreateFileW(
            wide.as_mut_ptr(),
            GENERIC_READ | GENERIC_WRITE | DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            CREATE_NEW,
            FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE,
            std::ptr::null_mut(),
        )
    };
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return None;
    }
    let file = unsafe { std::fs::File::from_raw_handle(raw as std::os::windows::io::RawHandle) };
    let handle = file.as_raw_handle() as HANDLE;
    let mut returned = 0u32;
    let sparse = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    } != 0;
    if !sparse || file.set_len(size as u64).is_err() {
        return None;
    }
    let mapping = unsafe {
        CreateFileMappingW(handle, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, 0, 0, std::ptr::null())
    };
    drop(file);
    if mapping.is_null() {
        return None;
    }
    Some(mapping)
}

#[cfg(windows)]
fn file_backed_section(size: usize) -> Option<HANDLE> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("leila-physical-{}-{}.bin", std::process::id(), seq));
    file_backed_section_at(size, &path)
}

pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    let n = unsafe { *count };
    let Some(size) = n.checked_mul(PAGE).filter(|&s| s > 0) else {
        return 0;
    };
    let make = |kind| {
        unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | kind,
                (size as u64 >> 32) as u32,
                size as u32,
                std::ptr::null(),
            )
        }
    };
    let pool = n == ALIAS_POOL_PAGES.load(std::sync::atomic::Ordering::Relaxed);
    let mut handle = if !pool && physical_pages_file() {
        let made = file_backed_section(size);
        if made.is_none() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    "physical pages: no sparse temporary file section, the page file backs them (LEILA_PHYSICAL_PAGES_FILE)"
                );
            });
        }
        made.unwrap_or(std::ptr::null_mut())
    } else {
        std::ptr::null_mut()
    };
    if handle.is_null() {
        handle = if pool { make(SEC_RESERVE) } else { make(SEC_COMMIT) };
    }
    let mut whole = !pool && !handle.is_null();
    if !whole && !pool {
        let error = std::io::Error::last_os_error();
        tracing::warn!(
            n,
            %error,
            "physical pages: a section could not be committed whole, made reserved with its pages committed as they are mapped"
        );
        handle = make(SEC_RESERVE);
        whole = false;
    }
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        tracing::warn!(n, %error, "XMemAllocatePhysicalPages: failed");
        unsafe { count.write(0) };
        return 0;
    }
    tracing::debug!(
        n,
        flags = format_args!("{flags:#x}"),
        "XMemAllocatePhysicalPages: allocated"
    );
    let committed = (0..n.div_ceil(64)).map(|_| std::sync::atomic::AtomicU64::new(if whole { u64::MAX } else { 0 })).collect();
    leila_gpu::inplace::section_made(handle as usize, size as u64, whole);
    let section = Arc::new(Section(handle, committed, size, Mutex::default(), pool));
    PHYSICAL_BYTES.fetch_add(size, Ordering::Relaxed);
    let mut physical = physical();
    let first = physical.next_page;
    physical.next_page += n * FRAMES;
    for index in 0..n {
        let number = first + index * FRAMES;
        physical.pages.insert(number, Page { section: section.clone(), place: None });
        unsafe { pages.add(index).write(number) };
    }
    1
}

const FRAMES: usize = PAGE >> 12;

pub extern "system" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    let mut physical = physical();
    for i in 0..n {
        if physical.pages.remove(&unsafe { *pages.add(i) }).is_some() {
            PHYSICAL_BYTES.fetch_sub(PAGE, Ordering::Relaxed);
        }
    }
    1
}

pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    map_pages(address, n, pages, None)
}

#[inline]
fn map_pages(address: *mut c_void, n: usize, pages: *const usize, settled: Option<late::Settled>) -> *mut c_void {
    let base = address as usize;
    #[cfg(feature = "diagnostics")]
    count_change(n, !pages.is_null());
    let mut physical = physical();
    late::settle(&mut physical, n, settled, |i| {
        (base + i * PAGE, (!pages.is_null()).then(|| unsafe { *pages.add(i) }))
    });
    if !pages.is_null() && n > 0 {
        let wanted = unsafe { std::slice::from_raw_parts(pages, n) };
        if shown_already(&physical, base, wanted) {
            leila_gpu::mapping_note(3, n as u64);
            return address;
        }
    }
    if pages.is_null() {
        take_away(&mut physical, base, n * PAGE);
        return address;
    }
    let (from, to) = reach(&physical, base, n * PAGE);
    let (from, to) = joins(&physical, from, to);
    let _changing = leila_gpu::title_memory_remapping(from, to - from);
    unmap(&mut physical, base, n * PAGE);
    let pages = unsafe { std::slice::from_raw_parts(pages, n) };
    let wanted = physical.wanted(base);
    for (k, page) in pages.iter().enumerate() {
        physical.place(*page, wanted.map(|w| w + k));
    }
    let mut i = 0;
    while i < n {
        let Some(first) = physical.placed(pages[i]) else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        let first_section = Arc::as_ptr(&first.section);
        let run = 1 + pages[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(page, k)| {
                physical
                    .placed_at(*page)
                    .is_some_and(|(section, index)| section == first_section && index == first.index + k)
            })
            .count();
        if let Some((section, _)) = pages.get(i + run).and_then(|page| physical.placed_at(*page)) {
            let why = if section == first_section {
                leila_gpu::ViewShort::Place
            } else {
                leila_gpu::ViewShort::Section
            };
            leila_gpu::title_memory_view_short(why, 1);
        }
        if !map_joined(&mut physical, base + i * PAGE, run * PAGE, first) {
            return std::ptr::null_mut();
        }
        i += run;
    }
    address
}

#[cfg(feature = "diagnostics")]
thread_local! {
    static IN_SCATTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "diagnostics")]
#[inline(never)]
fn count_change(n: usize, map: bool) {
    let origin = if IN_SCATTER.get() {
        leila_gpu::MappingOrigin::Scatter
    } else {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
        let mut frame = std::ptr::null_mut();
        let found = unsafe { RtlCaptureStackBackTrace(2, 1, &mut frame, std::ptr::null_mut()) } == 1;
        leila_gpu::MappingOrigin::Title {
            at: if found { frame as usize } else { 0 },
            image: crate::runtime::main_image().unwrap_or(0),
        }
    };
    leila_gpu::mapping_change(origin, map, n as u64);
}

fn mapped_pages(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool {
    let physical = match PHYSICAL.try_lock() {
        Ok(physical) => physical,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return false,
    };
    let first = physical
        .views
        .range(..=from)
        .next_back()
        .filter(|(base, (len, _))| **base + len > from)
        .map_or(from, |(&base, _)| base);
    for (&base, (len, slice)) in physical.views.range(first..to) {
        let section = Arc::as_ptr(&slice.section) as usize;
        let mut at = if base < from { base + (from - base).next_multiple_of(PAGE) } else { base };
        while at < (base + len).min(to) {
            out.push((at, [section, slice.index + (at - base) / PAGE]));
            at += PAGE;
        }
    }
    true
}

fn shown_at(physical: &Physical, at: usize, page: usize) -> bool {
    if physical.views.is_empty() {
        return false;
    }
    let Some((section, index)) = physical.placed_at(page) else {
        return false;
    };
    let Some((&start, view)) = physical.views.range(..=at).next_back() else {
        return false;
    };
    let (size, slice) = view;
    at < start + *size
        && Arc::as_ptr(&slice.section) == section
        && slice.index + (at - start) / PAGE == index
}

fn shown_already(physical: &Physical, base: usize, pages: &[usize]) -> bool {
    if physical.views.is_empty() {
        return false;
    }
    pages
        .iter()
        .enumerate()
        .all(|(k, &page)| shown_at(physical, base + k * PAGE, page))
}

pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    #[cfg(feature = "diagnostics")]
    {
        let (addresses, pages) = unsafe {
            (std::slice::from_raw_parts(addresses, n), (!pages.is_null()).then(|| std::slice::from_raw_parts(pages, n)))
        };
        let clear = |i: usize| pages.is_none_or(|p| p[i] == 0);
        let runs = (0..n)
            .filter(|&i| i == 0 || addresses[i] as usize != addresses[i - 1] as usize + PAGE || clear(i) != clear(i - 1))
            .count();
        leila_gpu::mapping_note(0, 1);
        leila_gpu::mapping_note(1, n as u64);
        leila_gpu::mapping_note(2, runs as u64);
    }
    #[cfg(feature = "diagnostics")]
    let _scattering = {
        struct Scattering;
        impl Drop for Scattering {
            fn drop(&mut self) {
                IN_SCATTER.set(false);
            }
        }
        IN_SCATTER.set(true);
        Scattering
    };
    if pages.is_null() {
        let since = std::time::Instant::now();
        let done = late::hand_over(unsafe { std::slice::from_raw_parts(addresses, n) }) || scatter(addresses, n, pages);
        late::cleared(n, since);
        return done.into();
    }
    scatter(addresses, n, pages).into()
}

fn scatter(addresses: *const *mut c_void, n: usize, pages: *const usize) -> bool {
    let address = |i: usize| unsafe { *addresses.add(i) };
    let clear = |i: usize| pages.is_null() || unsafe { *pages.add(i) } == 0;
    let (settled, shown): (_, Vec<bool>) = {
        let mut physical = physical();
        let settled = late::settle(&mut physical, n, None, |i| {
            (address(i) as usize, (!clear(i)).then(|| unsafe { *pages.add(i) }))
        });
        let shown = (0..n)
            .map(|i| {
                !clear(i) && shown_at(&physical, address(i) as usize, unsafe { *pages.add(i) })
            })
            .collect();
        (settled, shown)
    };
    let mut i = 0;
    while i < n {
        if shown[i] {
            leila_gpu::mapping_note(3, 1);
            i += 1;
            continue;
        }
        let mut run = 1;
        while i + run < n
            && !shown[i + run]
            && address(i + run) as usize == address(i) as usize + run * PAGE
            && clear(i + run) == clear(i)
        {
            run += 1;
        }
        let page = if clear(i) { std::ptr::null() } else { unsafe { pages.add(i) } };
        if map_pages(address(i), run, page, Some(settled)).is_null() {
            return false;
        }
        i += run;
    }
    true
}

const VIEW_MOST: usize = 64 * PAGE;

fn map_joined(physical: &mut Physical, mut base: usize, mut len: usize, mut slice: Slice) -> bool {
    let fresh = (base, base + len);
    let mut joined = 0;
    if let Some((&at, (size, s))) = physical.views.range(..base).next_back()
        && at + size == base
        && size + len <= VIEW_MOST
        && Arc::ptr_eq(&s.section, &slice.section)
        && s.index + size / PAGE == slice.index
    {
        let (size, s) = (*size, s.clone());
        lift(physical, at);
        (base, len, slice) = (at, len + size, s);
        joined += 1;
    }
    if let Some((size, s)) = physical.views.get(&(base + len))
        && size + len <= VIEW_MOST
        && Arc::ptr_eq(&s.section, &slice.section)
        && s.index == slice.index + len / PAGE
    {
        let size = *size;
        lift(physical, base + len);
        len += size;
        joined += 1;
    }
    if joined > 0 {
        leila_gpu::title_memory_view_short(leila_gpu::ViewShort::Joined, joined);
        join(physical, base, len);
    }
    map(physical, base, len, slice, fresh)
}

fn joins(physical: &Physical, from: usize, to: usize) -> (usize, usize) {
    let mut reach = (from, to);
    if let Some((&at, &(size, _))) = physical.views.range(..from).next_back()
        && at + size == from
        && size < VIEW_MOST
    {
        reach.0 = at;
    }
    if let Some(&(size, _)) = physical.views.get(&to)
        && size < VIEW_MOST
    {
        reach.1 = to + size;
    }
    reach
}

fn lift(physical: &mut Physical, at: usize) {
    let Some((size, _)) = physical.views.remove(&at) else {
        return;
    };
    leila_gpu::title_memory_view_again(at, size);
    let unmapped = leila_gpu::mapping_call(true, || unsafe {
        UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut c_void }, MEM_PRESERVE_PLACEHOLDER)
    });
    if unmapped != 0 {
        physical.placeholders.one(at, size);
    }
    leila_gpu::title_memory_view_call(false, size / PAGE, physical.views.len());
}

fn join(physical: &mut Physical, base: usize, len: usize) -> bool {
    if physical.placeholders.exact(base, len) {
        return true;
    }
    let known = [physical.placeholders.starts(base), physical.placeholders.ends(base + len)];
    join_split(physical, base, len, known) || (known != [false; 2] && join_split(physical, base, len, [false; 2]))
}

fn join_split(physical: &mut Physical, base: usize, len: usize, spared: [bool; 2]) -> bool {
    for (edge, spared) in [base, base + len - PAGE].into_iter().zip(spared) {
        if spared {
            continue;
        }
        let split = leila_gpu::mapping_call_of(
            leila_gpu::MappingCall::Split,
            || unsafe { VirtualFree(edge as *mut c_void, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) != 0 },
            |&split| split,
        );
        if split {
            physical.placeholders.split(edge, PAGE);
        }
    }
    let joined = leila_gpu::mapping_call_of(
        leila_gpu::MappingCall::Split,
        || unsafe { VirtualFree(base as *mut c_void, len, MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS) != 0 },
        |&joined| joined,
    );
    if joined {
        physical.placeholders.one(base, len);
    }
    joined
}

fn map(physical: &mut Physical, base: usize, len: usize, slice: Slice, fresh: (usize, usize)) -> bool {
    let replace = || {
        leila_gpu::mapping_call(false, || unsafe {
            MapViewOfFile3(
                slice.section.0,
                GetCurrentProcess(),
                base as *const c_void,
                (slice.index * PAGE) as u64,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        })
    };
    let mut view = MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() };
    if physical.placeholders.exact(base, len) {
        leila_gpu::mapping_note(4, 1);
        view = replace();
        if view.Value as usize != base {
            leila_gpu::mapping_note(5, 1);
            physical.placeholders.forget(base, len);
        }
    }
    if view.Value as usize != base {
        let split = leila_gpu::mapping_call_of(
            leila_gpu::MappingCall::Split,
            || unsafe { VirtualFree(base as *mut c_void, len, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) != 0 },
            |&split| split,
        );
        if split {
            physical.placeholders.split(base, len);
        }
        view = replace();
    }
    if view.Value as usize != base && len > PAGE && join(physical, base, len) {
        view = replace();
    }
    if view.Value as usize != base && len > PAGE {
        leila_gpu::title_memory_view_short(leila_gpu::ViewShort::Placeholders, len / PAGE);
        return (0..len / PAGE).all(|k| {
            let slice = Slice { index: slice.index + k, section: slice.section.clone() };
            map(physical, base + k * PAGE, PAGE, slice, fresh)
        });
    }
    if view.Value as usize != base {
        tracing::warn!(
            address = format_args!("{base:#x}"),
            len,
            error = %std::io::Error::last_os_error(),
            "physical pages: mapping failed"
        );
        return false;
    }
    physical.placeholders.forget(base, len);
    if !commit(base, len, &slice) {
        if unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) } != 0 {
            physical.placeholders.one(base, len);
        }
        return false;
    }
    let (from, to) = (fresh.0.clamp(base, base + len), fresh.1.clamp(base, base + len));
    if from < to {
        leila_gpu::title_memory_remapped(from, to - from);
    }
    leila_gpu::title_memory_view(base, len, slice.section.0 as usize, (slice.index * PAGE) as u64);
    physical.views.insert(base, (len, slice));
    leila_gpu::title_memory_view_call(true, len / PAGE, physical.views.len());
    true
}

fn commit(base: usize, len: usize, slice: &Slice) -> bool {
    use std::sync::atomic::Ordering::{Acquire, Release};
    let pages = slice.index..slice.index + len.div_ceil(PAGE);
    if slice.section.4 {
        return true;
    }
    let committed = &slice.section.1;
    if pages.clone().all(|i| committed[i / 64].load(Acquire) >> (i % 64) & 1 != 0) {
        return true;
    }
    if !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        for i in pages {
            committed[i / 64].fetch_or(1 << (i % 64), Release);
        }
        return true;
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_COMMITMENT_LIMIT as i32) {
        let mut info = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        let queried = unsafe { K32GetPerformanceInfo(&mut info, info.cb) } != 0;
        leila_loader::log_crash(&commit_limit_message(len, &error, queried.then_some(&info)));
    } else {
        tracing::warn!(len, %error, "physical pages: committing failed");
    }
    false
}

fn commit_limit_message(
    len: usize,
    error: &std::io::Error,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    let mut message = format!(
        "leila: Windows commit limit reached while committing {len} bytes of physical pages: {error}.\n"
    );
    if let Some(info) = info {
        use std::fmt::Write;

        let committed = info.CommitTotal * info.PageSize / MIB;
        let limit = info.CommitLimit * info.PageSize / MIB;
        let _ = writeln!(
            message,
            "System commit: {committed} MiB of {limit} MiB in use."
        );
    }
    message.push_str(
        "Close other applications or increase the Windows paging file size, then retry.\n",
    );
    message
}

fn reach(physical: &Physical, base: usize, len: usize) -> (usize, usize) {
    let end = base.saturating_add(len);
    if len == 0 {
        return (base, end);
    }
    let mut reach = (base, end);
    if let Some((&at, &(size, _))) = physical.views.range(..=base).next_back()
        && at + size > base
    {
        reach = (at, end.max(at + size));
    }
    if let Some((&at, &(size, _))) = physical.views.range(base + 1..end).next_back() {
        reach.1 = reach.1.max(at + size);
    }
    reach
}

fn take_away(physical: &mut Physical, base: usize, len: usize) {
    let (from, to) = reach(physical, base, len);
    let _changing = leila_gpu::title_memory_remapping(from, to - from);
    unmap(physical, base, len);
}

fn unmap(physical: &mut Physical, base: usize, len: usize) {
    if len == 0 {
        return;
    }
    let end = base + len;
    let first = physical
        .views
        .range(..=base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .map(|(at, _)| *at);
    let mut hit = std::mem::take(&mut physical.hits);
    hit.clear();
    hit.extend(first);
    hit.extend(physical.views.range(base + 1..end).map(|(at, _)| *at));
    for at in hit.drain(..) {
        let Some((size, slice)) = physical.views.remove(&at) else {
            continue;
        };
        let (gone, gone_end) = (at.max(base), (at + size).min(end));
        leila_gpu::title_memory_remapped(gone, gone_end - gone);
        if at < gone {
            leila_gpu::title_memory_view_again(at, gone - at);
        }
        if gone_end < at + size {
            leila_gpu::title_memory_view_again(gone_end, at + size - gone_end);
        }
        let unmapped = leila_gpu::mapping_call(true, || unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: at as *mut c_void,
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        });
        if unmapped != 0 {
            physical.placeholders.one(at, size);
        }
        leila_gpu::title_memory_view_call(false, size / PAGE, physical.views.len());
        let again = base.saturating_sub(at) + (at + size).saturating_sub(end);
        if again > 0 {
            leila_gpu::title_memory_view_cut(again / PAGE);
        }
        if at < base {
            map(physical, at, base - at, slice.clone(), (at, at));
        }
        if at + size > end {
            let index = slice.index + (end - at) / PAGE;
            map(physical, end, at + size - end, Slice { index, ..slice }, (end, end));
        }
    }
    physical.hits = hit;
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

fn needs_process_usage(title_memory: bool, own: Option<usize>, logged: bool) -> bool {
    !title_memory || own.is_none() || logged
}

pub extern "system" fn XMemGetWorkingSetStatistics(_which: u32, out: *mut WorkingSet) -> BOOL {
    if out.is_null() {
        return 0;
    }
    let (gpu_optimal, standard) = leila_gpu::console::current().title_memory();
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed);
    let logged = asked.is_multiple_of(1024);
    let title = report_title_memory();
    let own = title.then(title_used).flatten();
    let process = if needs_process_usage(title, own, logged) {
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        counters.PagefileUsage
    } else {
        0
    };
    let stats = WorkingSet {
        title_limit: gpu_optimal + standard - TRANSFERRED.load(Ordering::Relaxed),
        title_used: told(own, process, title),
        gpu_optimal_limit: gpu_optimal,
        ..Default::default()
    };
    if logged {
        tracing::info!(
            asked = asked + 1,
            which = _which,
            limit_mb = stats.title_limit >> 20,
            told_mb = stats.title_used >> 20,
            title_mb = ?own.map(|own| own >> 20),
            process_mb = process >> 20,
            "title memory: the title asked how much it uses"
        );
    }
    unsafe { out.write(stats) };
    1
}

pub extern "system" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::debug!(kind, size, "XMemTransferMemory: called");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = leila_gpu::console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM
        && TRANSFERRED
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |t| {
                t.checked_add(size).filter(|&t| t <= standard)
            })
            .is_ok();
    moved.into()
}

pub(crate) fn module() -> HleModule {
    leila_gpu::regions::mapped_pages_from(mapped_pages);
    HleModule {
        name: "xmem",
        dlls: &["xmem.dll"],
        exports: vec![
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
        ],
    }
}

pub(crate) fn release_module() -> HleModule {
    HleModule {
        name: "xmem release",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-memory-*"],
        exports: vec![crate::HleExport {
            name: "VirtualFree",
            address: title_virtual_free as *const () as usize,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static HEAP_BYTES_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn heap_bytes_guard() -> MutexGuard<'static, ()> {
        HEAP_BYTES_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn physical_pages_file_switch_takes_the_usual_on_words() {
        assert!(parse_physical_pages_file(Some("1")));
        assert!(parse_physical_pages_file(Some(" on ")));
        assert!(parse_physical_pages_file(Some("TRUE")));
        assert!(parse_physical_pages_file(Some("yes")));
        for off in [None, Some("0"), Some("off"), Some("no"), Some("false"), Some("junk"), Some("")] {
            assert!(!parse_physical_pages_file(off), "{off:?}");
        }
    }

    #[test]
    fn a_file_backed_physical_page_section_is_sized_maps_and_leaves_no_file() {
        let dir = std::env::temp_dir().join(format!("leila-xmem-file-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pages.bin");
        let section = file_backed_section_at(2 * PAGE, &path).expect("a sparse file-backed section");
        assert!(
            !path.exists(),
            "delete-on-close unlinks the temporary file as soon as the file handle closes"
        );
        use windows_sys::Win32::System::Memory::{FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        let view = unsafe { MapViewOfFile(section, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 2 * PAGE) };
        assert!(!view.Value.is_null(), "the sparse section maps its 2 pages");
        unsafe {
            let first = view.Value.cast::<u8>();
            assert_eq!(*first, 0, "a fresh sparse page reads zero");
            *first = 0x5a;
            assert_eq!(*first, 0x5a);
            assert_ne!(UnmapViewOfFile(view), 0);
        }
        assert_ne!(unsafe { CloseHandle(section) }, 0);
        assert!(!path.exists(), "nothing is left in the temp folder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn walk(reservations: &mut Vec<(usize, usize)>) -> usize {
        committed_private(reservations).expect("a complete walk")
    }

    #[test]
    fn title_memory_walk_with_a_failed_query_gives_no_total() {
        use windows_sys::Win32::System::Memory::MEM_PRIVATE;
        const BASE: usize = 0x10_0000_0000;
        let region = |at: usize, size: usize| {
            MEMORY_BASIC_INFORMATION {
                BaseAddress: at as *mut c_void,
                AllocationBase: BASE as *mut c_void,
                RegionSize: size,
                State: MEM_COMMIT,
                Type: MEM_PRIVATE,
                ..Default::default()
            }
        };
        let mut reservations = vec![(BASE, 4 * MIB)];
        let mut asked = 0;
        let total = committed_private_with(&mut reservations, |at| {
            asked += 1;
            (at == BASE).then(|| region(at, MIB))
        });
        assert_eq!(total, None, "a partial total is not given");
        assert_eq!(asked, 2);
        assert!(reservations.iter().any(|&(base, _)| base == BASE), "kept, to be walked again");
        let total = committed_private_with(&mut reservations, |at| Some(region(at, if at == BASE { MIB } else { 0 })));
        assert_eq!(total, None);
        let total = committed_private_with(&mut reservations, |at| Some(region(at, MIB)));
        assert_eq!(total, Some(4 * MIB));
    }

    #[test]
    fn title_memory_counts_committed_pages_of_its_reservations() {
        const SIZE: usize = 4 * MIB;
        let base = unsafe { VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let mut reservations = vec![(base, SIZE)];
        assert_eq!(walk(&mut reservations), 0, "reserved only");
        for (at, len) in [(base, 64 << 10), (base + 2 * MIB, MIB)] {
            assert!(!unsafe { VirtualAlloc(at as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        }
        assert_eq!(walk(&mut reservations), (64 << 10) + MIB);
        assert_eq!(reservations.len(), 1);
        assert_ne!(unsafe { VirtualFree(base as *mut c_void, 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn title_memory_forgets_a_reservation_whose_base_is_reused_smaller() {
        use windows_sys::Win32::System::Memory::MEM_PRIVATE;
        const BASE: usize = 0x11_0000_0000;
        const SIZE: usize = 4 * MIB;
        const SMALL: usize = 64 << 10;
        let mut reservations = vec![(BASE, SIZE)];
        let total = committed_private_with(&mut reservations, |at| {
            Some(MEMORY_BASIC_INFORMATION {
                BaseAddress: at as *mut c_void,
                AllocationBase: (if at < BASE + SMALL { BASE } else { BASE + SMALL }) as *mut c_void,
                RegionSize: SMALL,
                State: MEM_COMMIT,
                Type: MEM_PRIVATE,
                ..Default::default()
            })
        });
        assert_eq!(total, Some(0), "nothing of another allocation is counted");
        assert!(reservations.is_empty(), "the stale reservation is forgotten");
    }

    #[test]
    fn title_memory_forgets_a_reservation_at_its_release() {
        const SIZE: usize = 4 * MIB;
        let base = unsafe { VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        record_reservation(base, SIZE);
        assert_eq!(walk(&mut vec![(base, SIZE)]), SIZE, "counted before the release");
        assert_ne!(title_virtual_free(base as *mut c_void, 0, MEM_RELEASE), 0);
        assert!(!reservations().contains_key(&base), "forgotten at the release");
    }

    #[test]
    fn a_release_forgets_only_the_reservation_it_released() {
        const SIZE: usize = 4 * MIB;
        let (raced, plain, failed) = (0x7d_0000_0000, 0x7d_1000_0000, 0x7d_2000_0000);
        record_reservation(raced, SIZE);
        let first = reservations()[&raced];
        assert!(release_reservation(raced, || {
            record_reservation(raced, SIZE);
            true
        }));
        let after = reservations().get(&raced).copied();
        assert!(after.is_some_and(|r| r != first), "the new reservation stays: {after:?}");
        record_reservation(plain, SIZE);
        assert!(release_reservation(plain, || true));
        assert!(!reservations().contains_key(&plain));
        record_reservation(failed, SIZE);
        assert!(!release_reservation(failed, || false));
        assert!(reservations().contains_key(&failed), "not released, not forgotten");
        reservations().retain(|&at, _| at != raced && at != failed);
    }

    #[test]
    fn xmem_records_its_reservations_but_not_placeholders() {
        const SIZE: usize = 4 * MIB;
        let at = XMemVirtualAlloc(std::ptr::null_mut(), SIZE, MEM_RESERVE | MEM_COMMIT, 0, PAGE_READWRITE) as usize;
        assert_ne!(at, 0);
        assert_eq!(reservations().get(&at).map(|r| r.size), Some(SIZE));
        assert_ne!(title_virtual_free(at as *mut c_void, 0, MEM_RELEASE), 0);
        assert!(!reservations().contains_key(&at));
        assert!(records(MEM_RESERVE) && records(MEM_RESERVE | MEM_COMMIT));
        assert!(!records(MEM_COMMIT) && !records(MEM_RESERVE | MEM_RESERVE_PLACEHOLDER));
        let placeholder = XMemVirtualAlloc(std::ptr::null_mut(), SIZE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        assert_ne!(placeholder, 0);
        assert!(!reservations().contains_key(&placeholder), "a placeholder is not recorded");
        let block = XMemAllocDefault(SIZE, ALLOC_32BIT);
        assert!(!block.is_null());
        assert!(reservations().contains_key(&(block as usize)), "a 32-bit block is a reservation");
        XMemFreeDefault(block, ALLOC_32BIT);
        assert!(!reservations().contains_key(&(block as usize)), "forgotten at its free");
    }

    #[test]
    fn the_title_is_told_its_own_memory_only_when_asked_and_known() {
        assert_eq!(title_mode(None), Some(false));
        assert_eq!(title_mode(Some("process")), Some(false));
        assert_eq!(title_mode(Some(" Title ")), Some(true));
        for unknown in ["1", "on", "titel"] {
            assert_eq!(title_mode(Some(unknown)), None, "{unknown}");
        }
        assert_eq!(told(Some(5), 9, true), 5);
        assert_eq!(told(Some(5), 9, false), 9);
        assert_eq!(told(None, 9, true), 9, "no figure yet: the process'");
    }

    #[test]
    fn the_release_hook_is_listed_only_with_title_memory() {
        let hook = release_module();
        assert_eq!(hook.dlls, ["kernel32.dll", "kernelbase.dll", "api-ms-win-core-memory-*"]);
        assert_eq!(hook.exports[0].address, title_virtual_free as *const () as usize);
        let listed = |title| super::super::all_with(title).iter().any(|m| m.name == hook.name);
        assert!(listed(true) && !listed(false));
    }

    #[test]
    fn title_memory_walk_reuses_snapshot_storage() {
        let first = BTreeMap::from([
            (0x7f_0000_0000, Reservation { size: MIB, id: 1 }),
            (0x7f_0002_0000, Reservation { size: 2 * MIB, id: 2 }),
        ]);
        let mut walk = ReservationWalk::default();
        walk.snapshot(&first);
        let recorded_capacity = walk.recorded.capacity();
        let walked_capacity = walk.walked.capacity();
        assert_eq!(walk.walked, vec![(0x7f_0000_0000, MIB), (0x7f_0002_0000, 2 * MIB)]);

        walk.snapshot(&first);
        assert_eq!(walk.recorded.capacity(), recorded_capacity);
        assert_eq!(walk.walked.capacity(), walked_capacity);

        let next = BTreeMap::from([
            (0x7f_0002_0000, Reservation { size: 3 * MIB, id: 3 }),
            (0x7f_0004_0000, Reservation { size: 4 * MIB, id: 4 }),
        ]);
        walk.snapshot(&next);
        assert_eq!(walk.recorded.len(), 2);
        assert_eq!(walk.walked, vec![(0x7f_0002_0000, 3 * MIB), (0x7f_0004_0000, 4 * MIB)]);
    }

    #[test]
    #[ignore = "manual synthetic A/B benchmark; run with --ignored --nocapture"]
    fn bench_title_memory_walk_snapshot_reuse() {
        use std::time::Instant;

        const COUNT: usize = 4096;
        const ITERATIONS: usize = 128;
        const REGION: usize = 64 << 10;
        let source: BTreeMap<usize, Reservation> = (0..COUNT)
            .map(|i| (0x20_0000_0000 + i * (2 * REGION), Reservation { size: REGION, id: i as u64 }))
            .collect();
        let expected: Vec<(usize, usize)> =
            source.iter().map(|(&base, entry)| (base, entry.size)).collect();

        let start = Instant::now();
        for _ in 0..ITERATIONS {
            let recorded: Vec<(usize, Reservation)> =
                source.iter().map(|(&base, &entry)| (base, entry)).collect();
            let walked: BTreeMap<usize, usize> =
                recorded.iter().map(|&(base, entry)| (base, entry.size)).collect();
            std::hint::black_box((recorded, walked));
        }
        let baseline = start.elapsed();

        let mut scratch = ReservationWalk::default();
        let start = Instant::now();
        for _ in 0..ITERATIONS {
            scratch.snapshot(&source);
            std::hint::black_box((&scratch.recorded, &scratch.walked));
        }
        let reused = start.elapsed();
        assert_eq!(scratch.walked, expected);
        println!(
            "title-memory snapshot A/B: {COUNT} reservations x {ITERATIONS} samples; Vec+BTreeMap={baseline:?}, reused Vec={reused:?}, speedup={:.2}x",
            baseline.as_secs_f64() / reused.as_secs_f64()
        );
    }

    #[test]
    fn title_memory_walk_forgets_released_but_keeps_one_recorded_since() {
        use windows_sys::Win32::System::Memory::MEM_FREE;
        const SIZE: usize = 4 * MIB;
        let base = 0x7e_0000_0000;
        record_reservation(base, SIZE);
        let first = reservations()[&base];
        let recorded = [(base, first)];
        let mut walked = vec![(base, SIZE)];
        let free = |at: usize| {
            Some(MEMORY_BASIC_INFORMATION {
                BaseAddress: at as *mut c_void,
                RegionSize: SIZE,
                State: MEM_FREE,
                ..Default::default()
            })
        };
        assert_eq!(committed_private_with(&mut walked, free), Some(0));
        assert!(walked.is_empty(), "found released");
        record_reservation(base, SIZE);
        let second = reservations()[&base];
        assert_ne!(first, second);
        forget_walked_out(&recorded, &walked);
        assert_eq!(reservations().get(&base), Some(&second), "the newer one stays");
        forget_walked_out(&[(base, second)], &walked);
        assert!(!reservations().contains_key(&base));
    }

    #[test]
    fn title_memory_counts_physical_pages_while_they_are_held() {
        let before = PHYSICAL_BYTES.load(Ordering::Relaxed);
        let mut count = 3usize;
        let mut pages = [0usize; 3];
        assert_eq!(XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()), 1);
        assert_eq!(count, 3);
        assert_eq!(PHYSICAL_BYTES.load(Ordering::Relaxed), before + 3 * PAGE);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
        assert_eq!(PHYSICAL_BYTES.load(Ordering::Relaxed), before + PAGE);
        let again = [pages[0], pages[2]];
        assert_eq!(XMemFreePhysicalPages(2, again.as_ptr()), 1);
        assert_eq!(PHYSICAL_BYTES.load(Ordering::Relaxed), before);
        let mut none = 0usize;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut none, pages.as_mut_ptr()), 0);
        assert_eq!(PHYSICAL_BYTES.load(Ordering::Relaxed), before);
    }

    #[test]
    fn title_memory_counts_default_allocator_blocks() {
        let _guard = heap_bytes_guard();
        let before = HEAP_BYTES.load(Ordering::Relaxed);
        let block = XMemAllocDefault(1000, 0);
        assert!(!block.is_null());
        assert!(HEAP_BYTES.load(Ordering::Relaxed) >= before + 1000);
        XMemFreeDefault(block, 0);
        assert_eq!(HEAP_BYTES.load(Ordering::Relaxed), before);
    }

    #[test]
    fn a_free_that_names_no_live_block_frees_nothing() {
        let _guard = heap_bytes_guard();
        let before = HEAP_BYTES.load(Ordering::Relaxed);
        let block = XMemAllocDefault(1000, 0);
        assert!(!block.is_null());
        let counted = HEAP_BYTES.load(Ordering::Relaxed);
        assert!(counted >= before + 1000);
        XMemFreeDefault((block as *const u8).wrapping_add(8) as *mut _, 0);
        XMemFreeDefault(0x1_0000usize as *mut _, 0);
        assert_eq!(HEAP_BYTES.load(Ordering::Relaxed), counted);
        XMemFreeDefault(block, 0);
        let freed = HEAP_BYTES.load(Ordering::Relaxed);
        XMemFreeDefault(block, 0);
        assert_eq!(HEAP_BYTES.load(Ordering::Relaxed), freed);
    }

    #[test]
    fn a_forged_header_does_not_change_the_free() {
        let _guard = heap_bytes_guard();
        let before = HEAP_BYTES.load(Ordering::Relaxed);
        let block = XMemAllocDefault(1000, 0);
        assert!(!block.is_null());
        unsafe {
            (block as *mut u8)
                .sub(HEADER)
                .cast::<[usize; 2]>()
                .write([2048, 32]);
        }
        XMemFreeDefault(block, 0);
        assert_eq!(HEAP_BYTES.load(Ordering::Relaxed), before);
    }

    #[test]
    fn a_failed_registry_reserve_records_nothing() {
        let registry = Mutex::new(HashMap::new());
        let layout = layout(1000, 0).expect("a plain block's layout");
        let failed = register_block(&registry, 42, layout, |map| map.try_reserve(usize::MAX));
        assert!(!failed, "an impossible reserve fails");
        assert!(registry.lock().unwrap().is_empty(), "nothing is recorded on failure");
        let recorded = register_block(&registry, 42, layout, |map| map.try_reserve(1));
        assert!(recorded);
        assert_eq!(registry.lock().unwrap().get(&42), Some(&layout));
    }

    #[test]
    fn an_allocation_whose_registration_fails_is_null_and_uncounted() {
        let _guard = heap_bytes_guard();
        let before = HEAP_BYTES.load(Ordering::Relaxed);
        let block = alloc_default(1000, 0, |_, _| false);
        assert!(block.is_null());
        assert_eq!(HEAP_BYTES.load(Ordering::Relaxed), before);
    }

    fn placeholders_cut(cuts: &[usize], known: &[(usize, usize)], view: Option<usize>) -> (usize, Physical) {
        let base = unsafe {
            VirtualAlloc2(
                std::ptr::null_mut(),
                std::ptr::null(),
                PAGES * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        } as usize;
        assert_ne!(base, 0);
        let mut from = 0;
        for &cut in cuts {
            let split = unsafe {
                VirtualFree((base + from * PAGE) as *mut c_void, (cut - from) * PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER)
            };
            assert_ne!(split, 0);
            if view == Some(from) {
                let len = (cut - from) * PAGE;
                let mapped = unsafe {
                    let section =
                        CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_RESERVE, 0, len as u32, std::ptr::null());
                    assert!(!section.is_null());
                    let mapped = MapViewOfFile3(
                        section,
                        GetCurrentProcess(),
                        (base + from * PAGE) as *const c_void,
                        0,
                        len,
                        MEM_REPLACE_PLACEHOLDER,
                        PAGE_READWRITE,
                        std::ptr::null_mut(),
                        0,
                    );
                    CloseHandle(section);
                    mapped
                };
                assert_eq!(mapped.Value as usize, base + from * PAGE);
            }
            from = cut;
        }
        let mut physical = Physical::default();
        for &(at, len) in known {
            physical.placeholders.0.insert(base + at * PAGE, len * PAGE);
        }
        (base, physical)
    }
    const PAGES: usize = 16;

    fn placeholders_there(base: usize) -> Vec<(usize, usize)> {
        let (mut there, mut at) = (Vec::new(), base);
        while at < base + PAGES * PAGE {
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            let got = unsafe { VirtualQueryEx(GetCurrentProcess(), at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
            assert_ne!(got, 0);
            assert_eq!(info.AllocationBase as usize, at, "a placeholder starts where the one before ends");
            there.push(((at - base) / PAGE, info.RegionSize / PAGE));
            let released = unsafe {
                if info.Type == windows_sys::Win32::System::Memory::MEM_MAPPED {
                    UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut c_void }, 0)
                } else {
                    VirtualFree(at as *mut c_void, 0, MEM_RELEASE)
                }
            };
            assert_ne!(released, 0);
            at += info.RegionSize;
        }
        there
    }

    #[test]
    fn a_join_that_spares_known_ends_leaves_what_both_splits_left() {
        type Case = (&'static str, &'static [usize], &'static [(usize, usize)], (usize, usize), Option<usize>);
        let cases: [Case; 10] = [
            ("a page joins the view lifted before it", &[2, 6], &[(2, 4)], (2, 5), None),
            ("a page joins the view lifted after it", &[7, 11], &[(7, 4)], (6, 5), None),
            ("a page between two views lifted", &[2, 6, 7, 10], &[(2, 4), (7, 3)], (2, 8), None),
            ("nothing known", &[], &[], (3, 5), None),
            ("pages taken away one by one", &[4, 5, 6, 7, 8], &[(4, 1), (5, 1), (6, 1), (7, 1)], (4, 4), None),
            ("a start wrongly believed", &[], &[(3, 2)], (3, 5), None),
            ("an end wrongly believed", &[2], &[(2, 6)], (2, 5), None),
            ("both ends wrongly believed", &[], &[(3, 2), (6, 2)], (3, 5), None),
            ("a view after the view lifted", &[2, 6, 8], &[(2, 4)], (2, 5), Some(6)),
            ("a view in a range with nothing known", &[4, 6], &[], (3, 5), Some(4)),
        ];
        for (what, cuts, known, (at, len), view) in cases {
            let after = |spare: bool| {
                let (base, mut physical) = placeholders_cut(cuts, known, view);
                let joined = if spare {
                    join(&mut physical, base + at * PAGE, len * PAGE)
                } else {
                    join_split(&mut physical, base + at * PAGE, len * PAGE, [false; 2])
                };
                let believed: Vec<(usize, usize)> =
                    physical.placeholders.0.iter().map(|(&start, &len)| ((start - base) / PAGE, len / PAGE)).collect();
                (joined, placeholders_there(base), believed)
            };
            let (spared, both) = (after(true), after(false));
            assert_eq!(spared, both, "{what}");
            assert_eq!(spared.0, view.is_none(), "{what}");
            assert_eq!(spared.1.contains(&(at, len)), spared.0, "{what}: the system's, {:?}", spared.1);
            assert_eq!(spared.2.contains(&(at, len)), spared.0, "{what}: believed, {:?}", spared.2);
        }
    }

    #[test]
    fn placeholders_known_to_start_and_end() {
        let mut known = Placeholders::default();
        known.one(4 * PAGE, 2 * PAGE);
        assert!(known.starts(4 * PAGE) && known.ends(6 * PAGE));
        assert!(!known.starts(5 * PAGE) && !known.starts(6 * PAGE));
        assert!(!known.ends(4 * PAGE) && !known.ends(5 * PAGE) && !known.ends(7 * PAGE));
        known.one(6 * PAGE, PAGE);
        assert!(known.starts(6 * PAGE) && known.ends(6 * PAGE) && known.ends(7 * PAGE));
    }

    #[test]
    fn process_usage_is_only_queried_when_it_is_used() {
        assert!(needs_process_usage(false, Some(5), false));
        assert!(needs_process_usage(false, None, false));
        assert!(needs_process_usage(true, None, false));
        assert!(needs_process_usage(true, Some(5), true));
        assert!(!needs_process_usage(true, Some(5), false));
    }

    #[test]
    fn forgetting_placeholders_removes_overlapping_and_keeps_touching() {
        let mut known = Placeholders::default();
        known.one(0, 2 * PAGE);
        known.one(2 * PAGE, 2 * PAGE);
        known.one(4 * PAGE, 2 * PAGE);
        known.forget(2 * PAGE, 2 * PAGE);
        assert!(known.starts(0) && known.ends(2 * PAGE));
        assert!(!known.starts(2 * PAGE));
        assert!(known.starts(4 * PAGE), "a placeholder that only touches the range stays");
        known.forget(PAGE, PAGE);
        assert!(!known.starts(0));
        assert!(known.starts(4 * PAGE));
    }

    #[test]
    fn placed_pages_are_matched_without_cloning_sections() {
        use std::sync::atomic::AtomicU64;
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                (2 * PAGE) as u32,
                std::ptr::null(),
            )
        };
        assert!(!handle.is_null());
        let section = Arc::new(Section(
            handle,
            vec![AtomicU64::new(0)].into_boxed_slice(),
            2 * PAGE,
            Mutex::default(),
            false,
        ));
        let mut physical = Physical::default();
        physical.pages.insert(0x1000, Page { section: section.clone(), place: None });
        physical.pages.insert(0x2000, Page { section: section.clone(), place: None });
        physical.place(0x1000, Some(1));
        physical.place(0x2000, None);
        assert_eq!(
            physical.placed_at(0x1000).map(|(at, index)| (at == Arc::as_ptr(&section), index)),
            Some((true, 1))
        );
        assert_eq!(physical.placed_at(0x2000).map(|(_, index)| index), Some(0));
        physical.place(0x2000, Some(1));
        assert_eq!(physical.placed_at(0x2000).map(|(_, index)| index), Some(0));
        physical.place(0x3000, Some(0));
        assert!(physical.placed_at(0x3000).is_none());
        physical.views.insert(0x1000, (PAGE, Slice { section: section.clone(), index: 1 }));
        let strong = Arc::strong_count(&section);
        assert!(shown_already(&physical, 0x1000, &[0x1000]));
        assert!(shown_at(&physical, 0x1000, 0x1000));
        assert!(!shown_already(&physical, 0x1000, &[0x2000]));
        assert!(!shown_at(&physical, 0x11000, 0x1000));
        assert_eq!(Arc::strong_count(&section), strong, "the checks clone no section");
    }

    #[test]
    fn unmap_keeps_its_hit_buffer_for_the_next_call() {
        use std::sync::atomic::AtomicU64;
        let base = unsafe {
            VirtualAlloc2(
                std::ptr::null_mut(),
                std::ptr::null(),
                4 * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        } as usize;
        assert_ne!(base, 0);
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                (4 * PAGE) as u32,
                std::ptr::null(),
            )
        };
        assert!(!handle.is_null());
        let section = Arc::new(Section(
            handle,
            vec![AtomicU64::new(0)].into_boxed_slice(),
            4 * PAGE,
            Mutex::default(),
            false,
        ));
        let mapped = unsafe {
            MapViewOfFile3(
                section.0,
                GetCurrentProcess(),
                base as *const c_void,
                0,
                4 * PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(mapped.Value as usize, base);
        let mut physical = Physical::default();
        physical.views.insert(base, (4 * PAGE, Slice { section: section.clone(), index: 0 }));
        unmap(&mut physical, base, 4 * PAGE);
        assert!(physical.views.is_empty());
        assert!(physical.hits.capacity() > 0, "the hit buffer is reused");
        assert_ne!(unsafe { VirtualFree(base as *mut c_void, 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn pages_cleared_late_are_gone_before_anything_that_could_tell() {
        what_waits_is_looked_through_once_for_a_call();
        let mut count = 16;
        let mut pages = [0usize; 16];
        assert_eq!(XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()), 1);
        let base = unsafe {
            VirtualAlloc2(
                std::ptr::null_mut(),
                std::ptr::null(),
                16 * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        } as usize;
        assert_ne!(base, 0);
        let at = |k: usize| (base + k * PAGE) as *mut c_void;
        let map = |k: usize, page: usize| assert!(!XMemMapPhysicalPages(at(k), 1, &pages[page]).is_null());
        let mapped = |k: usize| physical().views.range(..=at(k) as usize).next_back().is_some_and(|(&b, v)| b + v.0 > at(k) as usize);
        for k in [0, 4, 8, 12] {
            map(k, k);
            unsafe { *at(k).cast::<u32>() = 100 + k as u32 };
        }
        late::queue_for_test(&[(at(0) as usize, PAGE), (at(4) as usize, PAGE), (at(8) as usize, PAGE)]);
        map(14, 14);
        assert_eq!(late::still_waiting().len(), 3);
        assert!(mapped(0) && mapped(4) && mapped(8));
        let (addresses, wanted) = ([at(4)], [pages[4]]);
        assert_eq!(XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, wanted.as_ptr()), 1);
        assert!(late::still_waiting().is_empty());
        assert!(!mapped(0) && mapped(4) && !mapped(8) && mapped(12));
        assert_eq!(unsafe { *at(4).cast::<u32>() }, 104);
        late::queue_for_test(&[(at(12) as usize, PAGE)]);
        map(11, 3);
        assert!(!mapped(12) && mapped(11) && late::still_waiting().is_empty());
        map(12, 12);
        late::queue_for_test(&[(at(12) as usize, PAGE)]);
        map(6, 12);
        assert!(!mapped(12) && late::still_waiting().is_empty());
        assert_eq!(unsafe { *at(6).cast::<u32>() }, 112);
        late::queue_for_test(&[(at(4) as usize, PAGE), (at(6) as usize, PAGE), (at(11) as usize, PAGE), (at(14) as usize, PAGE)]);
        late::settle_now();
        assert!(late::still_waiting().is_empty() && physical().views.range(base..base + 16 * PAGE).next().is_none());
        for k in [1, 2, 9] {
            map(k, k);
        }
        assert!(late::queue_and_wake(&[at(1), at(2), at(9)]));
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while (mapped(1) || mapped(2) || mapped(9)) && std::time::Instant::now() < end {
            std::thread::yield_now();
        }
        assert!(!mapped(1) && !mapped(2) && !mapped(9));
        assert_eq!(XMemFreePhysicalPages(16, pages.as_ptr()), 1);
    }

    fn what_waits_is_looked_through_once_for_a_call() {
        const MANY: usize = 512;
        let mut count = 2 * MANY;
        let mut pages = vec![0usize; 2 * MANY];
        assert_eq!(XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()), 1);
        let base = unsafe {
            VirtualAlloc2(
                std::ptr::null_mut(),
                std::ptr::null(),
                4 * MANY * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        } as usize;
        assert_ne!(base, 0);
        let every_other = |from: usize| (0..MANY).map(|k| (base + (from + 2 * k) * PAGE) as *mut c_void).collect::<Vec<_>>();
        let (first, second) = (every_other(0), every_other(2 * MANY + 1));
        assert_eq!(XMemMapPhysicalPagesScatter(first.as_ptr(), MANY, pages.as_ptr()), 1);
        assert_eq!(XMemMapPhysicalPagesScatter(second.as_ptr(), MANY, pages[MANY..].as_ptr()), 1);
        assert_eq!(XMemMapPhysicalPagesScatter(second.as_ptr(), MANY, std::ptr::null()), 1);
        late::queue_for_test(&first.iter().map(|&at| (at as usize, PAGE)).collect::<Vec<_>>());
        late::looked_at();
        assert_eq!(XMemMapPhysicalPagesScatter(second.as_ptr(), MANY, pages[MANY..].as_ptr()), 1);
        assert_eq!(late::looked_at(), MANY);
        assert_eq!(late::still_waiting().len(), MANY);
        assert!(!late::room(late::MOST - MANY + 1) && late::room(late::MOST - MANY));
        late::settle_now();
        assert!(late::still_waiting().is_empty() && late::room(late::MOST));
        assert_eq!(XMemMapPhysicalPagesScatter(second.as_ptr(), MANY, std::ptr::null()), 1);
        assert_eq!(XMemFreePhysicalPages(2 * MANY, pages.as_ptr()), 1);
    }
}
