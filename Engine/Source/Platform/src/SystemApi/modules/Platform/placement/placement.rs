#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

mod jobs;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

const CONSOLE_PROCESSORS: usize = 14;

#[derive(Clone, Copy)]
enum NoCores {
    NotTold,
    Groups,
    Few(usize),
}

fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

const CORE: u32 = 0;
const CACHE: u32 = 2;

fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

fn largest_cache_mask(caches: &[(u64, u64)], fast: u64) -> u64 {
    cache_mask_of(caches, fast, CONSOLE_PROCESSORS as u32)
}

fn cache_mask_of(caches: &[(u64, u64)], fast: u64, least: u32) -> u64 {
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= least)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

const FIT_LEAST: u32 = 10;

fn cores_fit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_CORES_FIT");
        if on {
            tracing::info!("thread placement: asks whether the better cores are enough (LEILA_CORES_FIT)");
        }
        on
    })
}

static LET_GO: AtomicBool = AtomicBool::new(false);

fn let_go() -> bool {
    places().is_none() && LET_GO.load(Relaxed)
}

fn too_few(better: u64, apart: Option<u64>) -> bool {
    apart.is_none() && better.count_ones() < FIT_LEAST
}

struct Placement {
    title: u64,
    fast: u64,
    preload_large: u64,
    preload_small: u64,
}

fn select(cores: &[(u8, u64)], caches: &[(u64, u64)], mode: Mode, fit: bool) -> Option<Placement> {
    if !matches!(mode, Mode::Fast | Mode::Together) {
        return None;
    }
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    let under = if fit && mode == Mode::Fast {
        cache_mask_of(caches, fast, FIT_LEAST)
    } else {
        largest_cache_mask(caches, fast)
    };
    let title = if under != 0 { under } else { fast };
    let (preload_large, preload_small) = preload_cores(cores, caches).unwrap_or_default();
    Some(Placement { title, fast, preload_large, preload_small })
}

fn preload_cores(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<(u64, u64)> {
    let &[(a, first), (b, second)] = caches else { return None };
    if a == b || a == 0 || b == 0 || first & second != 0 || first == 0 || second == 0 {
        return None;
    }
    let (large, small) = if a > b { (first, second) } else { (second, first) };
    let mut seen = 0;
    let mut large_cpus = 0;
    let mut small_cpus = 0;
    for &(_, core) in cores {
        let in_large = core & large != 0;
        let in_small = core & small != 0;
        if core == 0
            || core & seen != 0
            || (in_large && core & large != core)
            || (in_small && core & small != core)
            || (in_large && in_small)
        {
            return None;
        }
        seen |= core;
        let first_sibling = core & core.wrapping_neg();
        if in_large {
            large_cpus |= first_sibling;
        } else if in_small {
            small_cpus |= first_sibling;
        }
    }
    (seen == (first | second) && large_cpus != 0).then_some((large_cpus, small_cpus))
}

fn single_group_cache(entry: &[u8]) -> bool {
    word(entry, 16, 4) == 0 && word(entry, 38, 2) <= 1
}

fn better(system: u64) -> Option<Placement> {
    let cores = classed_cores().ok()?;
    let entries = described(CACHE).unwrap_or_default();
    let mut complete = true;
    let mut caches = Vec::new();
    for entry in entries {
        if entry.len() < 56 || entry[8] > 3 {
            complete = false;
            continue;
        }
        if entry[8] == 3 {
            if word(&entry, 48, 2) != 0 {
                complete = false;
                continue;
            }
            complete &= single_group_cache(&entry);
            caches.push((word(&entry, 12, 4), word(&entry, 40, 8)));
        }
    }
    let mut placement = select(&cores, &caches, mode(), cores_fit())?;
    if !complete || cores.iter().fold(0, |all, core| all | core.1) != system {
        placement.preload_large = 0;
        placement.preload_small = 0;
    }
    Some(placement)
}

fn preload_cores_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_PRELOAD_CORES"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Fast,
    Together,
    Title,
    Free,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_mode(std::env::var_os("LEILA_CORES").as_deref());
        if mode == Mode::Free {
            tracing::info!("thread placement: LEILA_CORES=free; nothing is bound");
        }
        mode
    })
}

fn parse_mode(value: Option<&std::ffi::OsStr>) -> Mode {
    match leila_core::switch::word_in("LEILA_CORES", value, &["fast", "together", "title", "free"]) {
        Some("together") => Mode::Together,
        Some("title") => Mode::Title,
        Some("free") => Mode::Free,
        _ => Mode::Fast,
    }
}

pub fn start() {
    if jobs::on() {
        leila_gpu::on_recording_thread(recording_thread);
        leila_gpu::on_placement_line(jobs::line);
    }
    if bound_to().is_some() {
        leila_gpu::on_frame_thread(frame_thread);
        if apart().is_some() {
            leila_gpu::on_recording_thread(recording_thread);
        }
        #[cfg(feature = "diagnostics")]
        leila_gpu::on_report(report);
    }
}

fn bound_to() -> Option<usize> {
    places().map(|places| places.0)
}

fn apart() -> Option<usize> {
    places()?.1
}

fn places() -> Option<(usize, Option<usize>)> {
    static PLACES: OnceLock<Option<(usize, Option<usize>)>> = OnceLock::new();
    *PLACES.get_or_init(|| match mode() {
        Mode::Fast => chosen(true),
        Mode::Together => chosen(false),
        Mode::Title | Mode::Free => None,
    })
}

fn chosen(split: bool) -> Option<(usize, Option<usize>)> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some(placement) = better(system as u64) else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    let wanted = placement.title & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if preload_cores_on() && allowed == system && placement.preload_large != 0 {
        leila_gpu::set_preload_cores(
            system,
            placement.preload_large as usize,
            placement.preload_small as usize,
        );
    }
    let apart = if split { apart_of(wanted, placement.fast & allowed as u64) } else { None };
    if split && cores_fit() && too_few(wanted, apart) {
        LET_GO.store(true, Relaxed);
        tracing::info!(
            better = listed(wanted),
            free = listed(allowed as u64),
            "thread placement: the host's better cores are too few for the title's threads; nothing is bound \
             (LEILA_CORES_FIT)"
        );
        return None;
    }
    match apart {
        None => tracing::info!(
            bound = listed(wanted),
            free = listed(allowed as u64),
            "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
             as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
             libraries' threads) runs on all of the process's processors"
        ),
        Some(others) => tracing::info!(
            recording = listed(wanted),
            others = listed(others),
            free = listed(allowed as u64),
            "thread placement: the title's threads that record lists and the layer's frame threads are bound to the \
             host's better cores, the title's other threads to its other cores of the same class \
             (LEILA_CORES=together: all on the better cores); every other thread runs on all of the process's processors"
        ),
    }
    Some((wanted as usize, apart.map(|others| others as usize)))
}

fn apart_of(better: u64, fast: u64) -> Option<u64> {
    let others = fast & !better;
    (better != 0 && others.count_ones() >= better.count_ones()).then_some(others)
}

#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
    Recording,
}

fn mask_of(side: Side, (better, apart): (usize, Option<usize>)) -> usize {
    match side {
        Side::Title => apart.unwrap_or(better),
        Side::Layer | Side::Recording => better,
    }
}

const REFUSED: usize = 3;

static BOUND_THREADS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn bind(thread: *mut c_void, side: Side) {
    let Some(places) = places() else { return };
    if !place(thread, mask_of(side, places)) {
        if BOUND_THREADS[REFUSED].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn place(thread: *mut c_void, mask: usize) -> bool {
    host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask) != 0
}

fn held(thread: *mut c_void) -> usize {
    let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
    let mut has = GroupAffinity { mask: 0, group: 0, reserved: [0; 3] };
    if get(thread, &mut has) == 0 { 0 } else { has.mask }
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

const FTZ_DAZ: u32 = 0x8000 | 0x0040;

fn denormals_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = flush_denormals_from(std::env::var("LEILA_DENORMALS").ok().as_deref());
        if on {
            tracing::info!(
                "title threads: denormal floats flushed to zero as on the console (LEILA_DENORMALS=1; default off)"
            );
        }
        on
    })
}

fn flush_denormals_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes" | "flush"))
}

pub(crate) fn console_float_mode() {
    if !denormals_enabled() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        #[allow(deprecated)]
        unsafe {
            use std::arch::x86_64::{_mm_getcsr, _mm_setcsr};
            _mm_setcsr(_mm_getcsr() | FTZ_DAZ);
        }
    }
}

struct Start {
    start: extern "system" fn(*mut c_void) -> u32,
    parameter: *mut c_void,
}

extern "system" fn title_start(start: *mut c_void) -> u32 {
    let Start { start, parameter } = *unsafe { Box::from_raw(start.cast::<Start>()) };
    console_float_mode();
    start(parameter)
}

pub fn title_thread() {
    console_float_mode();
    bind(current_thread(), Side::Title);
}

fn frame_thread() {
    bind(current_thread(), Side::Layer);
}

fn recording_thread() {
    jobs::records();
    if apart().is_some() {
        bind(current_thread(), Side::Recording);
    }
}

#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 4]> = Mutex::new([0; 4]);
    let now: [u64; 4] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound so far: {} title threads, {} of the title's threads again to the better cores \
         as each recorded its first list, {} of the layer's frame threads; {} binds refused",
        now[Side::Title as usize],
        now[Side::Recording as usize],
        now[Side::Layer as usize],
        now[REFUSED]
    );
}

const CREATE_SUSPENDED: u32 = 4;

pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    let title_start_at = start;
    let (start, parameter, wrapped) = if !start.is_null() && denormals_enabled() {
        let routine = unsafe { std::mem::transmute::<*const c_void, extern "system" fn(*mut c_void) -> u32>(start) };
        let wrapped = Box::into_raw(Box::new(Start { start: routine, parameter }));
        (title_start as *const c_void, wrapped.cast::<c_void>(), Some(wrapped))
    } else {
        (start, parameter, None)
    };
    let free_if_not_made = |thread: *mut c_void| {
        if thread.is_null()
            && let Some(wrapped) = wrapped
        {
            drop(unsafe { Box::from_raw(wrapped) });
        }
        thread
    };
    if bound_to().is_none() && !jobs::on() {
        return free_if_not_made(create(attributes, stack, start, parameter, flags, id));
    }
    let thread = free_if_not_made(create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id));
    if thread.is_null() {
        return thread;
    }
    bind(thread, Side::Title);
    jobs::made(thread, title_start_at);
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

fn place_affinity_mask(mode: Mode, mask: usize) -> Placed {
    if mask == 0 {
        return Placed::AsItIs;
    }
    match mode {
        Mode::Title => placed(mask as u64),
        Mode::Fast | Mode::Together | Mode::Free => Placed::Dropped,
    }
}

fn host_set_affinity(thread: *mut c_void, mask: usize) -> usize {
    host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask)
}

fn apply_affinity_mask(
    thread: *mut c_void,
    mask: usize,
    action: Placed,
    set: impl FnOnce(*mut c_void, usize) -> usize,
    current: impl FnOnce(*mut c_void) -> usize,
    note: impl FnOnce(u64, Option<u64>, bool),
) -> usize {
    match action {
        Placed::AsItIs => set(thread, mask),
        Placed::Host(host_mask) => {
            let previous = set(thread, host_mask as usize);
            note(mask as u64, Some(host_mask), previous != 0);
            previous
        }
        Placed::Dropped => {
            note(mask as u64, None, true);
            current(thread)
        }
    }
}

fn affinity_fix() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !leila_core::switch::off("LEILA_CORES_MASK_FIX"))
}

fn not_passed_on(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::debug!(
            asked = listed(mask as u64),
            "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
        )
    });
    held(thread)
}

pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    if !affinity_fix() {
        if bound_to().is_none() {
            return host_set_affinity(thread, mask);
        }
        return not_passed_on(thread, mask);
    }
    let action = place_affinity_mask(mode(), mask);
    apply_affinity_mask(thread, mask, action, host_set_affinity, held, said)
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    let found = classed_cores()?;
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

pub fn physical_cores() -> Option<usize> {
    let cores = classed_cores().ok()?;
    let process =
        host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    let allowed = if get(process, &mut allowed, &mut system) != 0 { allowed as u64 } else { u64::MAX };
    let n = cores.iter().filter(|&&(_, mask)| mask & allowed != 0).count();
    (n > 0).then_some(n)
}

fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placed {
    Host(u64),
    Dropped,
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

fn parse_priority_boost(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(value) = value else { return false };
    matches!(
        value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes" | "keep"
    )
}

fn keep_priority_boost() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_priority_boost(std::env::var_os("LEILA_PRIORITY_BOOST").as_deref());
        if on {
            tracing::info!(
                "priority boost: absorbing the title's SetProcessPriorityBoost(disable=1) (LEILA_PRIORITY_BOOST)"
            );
        }
        on
    })
}

pub extern "system" fn SetProcessPriorityBoost(process: *mut c_void, disable: i32) -> i32 {
    if disable != 0 && keep_priority_boost() {
        tracing::info!(
            "priority boost (LEILA_PRIORITY_BOOST): absorbed title SetProcessPriorityBoost(disable=1) to preserve host wake boosts"
        );
        return 1;
    }
    host!("kernel32.dll", "SetProcessPriorityBoost": extern "system" fn(*mut c_void, i32) -> i32)(process, disable)
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![
        hle_export!(SetThreadGroupAffinity),
        hle_export!(SetThreadAffinityMask),
        hle_export!(CreateThread),
    ];
    if keep_priority_boost() {
        exports.push(hle_export!(SetProcessPriorityBoost));
    }
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CONSOLE_PROCESSORS, Mode, Placed, Side, apart_of, apply_affinity_mask, current_thread, flush_denormals_from,
        held, largest_cache_mask, mask_of, parse_mode, parse_priority_boost, place, place_affinity_mask, placed,
        preload_cores,
    };
    use std::ffi::{OsStr, c_void};

    #[test]
    fn denormals_switch_defaults_off_and_reads_each_on_word() {
        assert!(!flush_denormals_from(None));
        assert!(!flush_denormals_from(Some("")));
        assert!(!flush_denormals_from(Some("0")));
        assert!(!flush_denormals_from(Some("off")));
        for v in ["1", "on", "ON", " true ", "yes", "flush"] {
            assert!(flush_denormals_from(Some(v)), "{v:?}");
        }
    }

    #[test]
    fn priority_boost_switch_is_off_by_default_and_reads_its_words() {
        assert!(!parse_priority_boost(None));
        for value in ["", " ", "0", "off", "false", "no"] {
            assert!(!parse_priority_boost(Some(OsStr::new(value))), "{value:?}");
        }
        for value in ["1", "on", "YES", "true", "keep", " Keep "] {
            assert!(parse_priority_boost(Some(OsStr::new(value))), "{value:?}");
        }
    }

    #[test]
    fn cores_mode_reads_each_word_whatever_its_case() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        assert_eq!(parse_mode(None), Mode::Fast, "unset");
        assert_eq!(mode("fast"), Mode::Fast);
        assert_eq!(mode("together"), Mode::Together);
        assert_eq!(mode("title"), Mode::Title);
        assert_eq!(mode("free"), Mode::Free);
        assert_eq!(mode("FREE"), Mode::Free);
        assert_eq!(mode(" Title\r"), Mode::Title);
    }

    #[test]
    fn cores_mode_reads_empty_and_other_values_as_fast() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        for value in ["", " ", "fre", "freely", "1"] {
            assert_eq!(mode(value), Mode::Fast, "{value:?}");
        }
    }

    #[test]
    fn two_dies_of_one_class_keep_the_better_one_for_recording() {
        let (better, other) = (0xffff, 0xffff_0000);
        assert_eq!(apart_of(better, better | other), Some(other));
        assert_eq!(apart_of(0xfff, 0xff_ffff), Some(0xff_f000));
    }

    #[test]
    fn cores_of_a_slower_class_take_none_of_the_titles_threads() {
        let fast = 0xffff;
        assert_eq!(apart_of(fast, fast), None);
    }

    #[test]
    fn fewer_other_processors_than_better_ones_take_none() {
        assert_eq!(apart_of(0xffff, 0xffff | 0x00ff_0000), None);
        assert_eq!(apart_of(0, 0xffff), None);
    }

    #[test]
    fn only_the_titles_threads_that_record_no_lists_run_on_the_other_cores() {
        let (better, others) = (0xffff, 0xffff_0000);
        let apart = (better, Some(others));
        assert_eq!(mask_of(Side::Title, apart), others);
        assert_eq!(mask_of(Side::Recording, apart), better);
        assert_eq!(mask_of(Side::Layer, apart), better);
        for side in [Side::Title, Side::Recording, Side::Layer] {
            assert_eq!(mask_of(side, (better, None)), better);
        }
    }

    fn not_passed_on(thread: *mut c_void, mask: usize) -> usize {
        apply_affinity_mask(
            thread,
            mask,
            Placed::Dropped,
            |_, _| unreachable!("a dropped mask must not reach the host"),
            held,
            |_, _, _| {},
        )
    }

    #[test]
    fn a_mask_not_passed_on_is_answered_with_the_one_the_thread_has() {
        std::thread::spawn(|| {
            let me = current_thread();
            let all = held(me);
            assert_ne!(all, 0, "the host says what the thread runs on");
            let lowest = all & all.wrapping_neg();
            let (better, others) = if all == lowest { (all, all) } else { (lowest, all & !lowest) };
            let places = (better, Some(others));
            let asked = lowest;

            assert!(place(me, mask_of(Side::Title, places)));
            assert_eq!(not_passed_on(me, asked), others);
            assert_eq!(held(me), others);

            assert!(place(me, mask_of(Side::Recording, places)));
            assert_eq!(not_passed_on(me, asked), better);
            assert_eq!(held(me), better);

            assert!(place(me, others));
            let kept = not_passed_on(me, asked);
            assert!(place(me, better));
            assert!(place(me, kept));
            assert_eq!(held(me), others);
        })
        .join()
        .expect("the thread ran");
    }

    #[test]
    fn set_thread_affinity_mask_drops_console_masks_in_fast_together_and_free() {
        let slot_a = 0u8;
        let slot_b = 1u8;
        let thread_a = (&raw const slot_a).cast_mut().cast::<c_void>();
        let thread_b = (&raw const slot_b).cast_mut().cast::<c_void>();

        for mode in [Mode::Fast, Mode::Together, Mode::Free] {
            for mask in [1 << 4, 0x1f00, 0xffff] {
                let action = place_affinity_mask(mode, mask);
                assert_eq!(action, Placed::Dropped, "{mode:?} mask {mask:#x}");

                for (thread, live_mask) in [(thread_a, 0x303c03), (thread_b, 0x00ff_ffff)] {
                    let mut noted = None;
                    let returned = apply_affinity_mask(
                        thread,
                        mask,
                        action,
                        |_, _| panic!("must not pass mask through in {mode:?}"),
                        |t| {
                            assert_eq!(t, thread);
                            live_mask
                        },
                        |asked, host, done| noted = Some((asked, host, done)),
                    );
                    assert_eq!(returned, live_mask, "{mode:?} must return thread's live mask");
                    assert_eq!(noted, Some((mask as u64, None, true)));
                }
            }
        }
    }

    #[test]
    fn set_thread_affinity_mask_passes_zero_through_in_every_mode() {
        let slot = 0u8;
        let thread = (&raw const slot).cast_mut().cast::<c_void>();

        for mode in [Mode::Fast, Mode::Together, Mode::Title, Mode::Free] {
            let action = place_affinity_mask(mode, 0);
            assert_eq!(action, Placed::AsItIs, "{mode:?}");

            let mut forwarded = None;
            let returned = apply_affinity_mask(
                thread,
                0,
                action,
                |t, m| {
                    forwarded = Some((t, m));
                    0
                },
                |_| panic!("mask == 0 must not fall back to the live mask"),
                |_, _, _| panic!("mask == 0 must not log"),
            );
            assert_eq!(forwarded, Some((thread, 0)), "{mode:?}");
            assert_eq!(returned, 0, "{mode:?}");
        }
    }

    #[test]
    fn set_thread_affinity_mask_translates_drops_or_passes_through_in_title_mode() {
        let slot = 0u8;
        let thread = (&raw const slot).cast_mut().cast::<c_void>();

        assert_eq!(place_affinity_mask(Mode::Title, 1 << 2), placed(1 << 2));
        assert_eq!(place_affinity_mask(Mode::Title, 1 << 13), placed(1 << 13));

        let action = Placed::Host(0x30);
        for (host_prev, expected_accepted) in [(0xffffusize, true), (0usize, false)] {
            let mut forwarded = None;
            let mut noted = None;
            let returned = apply_affinity_mask(
                thread,
                1 << 2,
                action,
                |t, m| {
                    forwarded = Some((t, m));
                    host_prev
                },
                |_| panic!("Host translation must not query the live mask"),
                |asked, host, done| noted = Some((asked, host, done)),
            );
            assert_eq!(forwarded, Some((thread, 0x30)));
            assert_eq!(noted, Some((1 << 2, Some(0x30), expected_accepted)));
            assert_eq!(returned, host_prev);
        }

        let mut noted = None;
        let returned = apply_affinity_mask(
            thread,
            1 << 2,
            Placed::Dropped,
            |_, _| panic!("Dropped must not call host SetThreadAffinityMask"),
            |t| {
                assert_eq!(t, thread);
                0x0fff
            },
            |asked, host, done| noted = Some((asked, host, done)),
        );
        assert_eq!(noted, Some((1 << 2, None, true)));
        assert_eq!(returned, 0x0fff);

        let all_host = 1usize << CONSOLE_PROCESSORS;
        assert_eq!(place_affinity_mask(Mode::Title, all_host), placed(all_host as u64));
        let mut forwarded = None;
        let returned = apply_affinity_mask(
            thread,
            all_host,
            Placed::AsItIs,
            |t, m| {
                forwarded = Some((t, m));
                0xffff
            },
            |_| panic!("AsItIs must not query the live mask"),
            |_, _, _| panic!("AsItIs must not log"),
        );
        assert_eq!(forwarded, Some((thread, all_host)));
        assert_eq!(returned, 0xffff);

        assert_eq!(place_affinity_mask(Mode::Title, 0), Placed::AsItIs);
    }

    #[test]
    fn held_reports_live_non_zero_affinity_and_rejects_null() {
        assert_ne!(held(current_thread()), 0);
        assert_eq!(held(std::ptr::null_mut()), 0);
    }

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, second), (32, first)], first | second),
            first
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (32, second)], first | second),
            first | second
        );
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_fourteen), (32, fourteen)],
                fourteen | second_fourteen
            ),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_thirteen), (32, thirteen)],
                thirteen | second_thirteen
            ),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn with_fit_a_die_of_six_cores_stands_alone_and_a_smaller_one_does_not() {
        use super::{FIT_LEAST, cache_mask_of, too_few};
        let (first, second) = (0x0fffu64, 0x0fff_0000u64);
        let all = first | second;
        assert_eq!(cache_mask_of(&[(32, second), (32, first)], all, FIT_LEAST), first);
        assert_eq!(apart_of(first, all), Some(second));
        let parts: Vec<_> = (0..4).map(|i| (16, 0x3fu64 << (6 * i))).collect();
        assert_eq!(cache_mask_of(&parts, 0xff_ffff, FIT_LEAST), 0xff_ffff);

        let cores: Vec<_> = (0..14).filter(|i| !(6..8).contains(i)).map(|i| (0u8, 3u64 << (2 * i))).collect();
        let caches = [(32, first), (32, second)];
        let title = |mode, fit| super::select(&cores, &caches, mode, fit).unwrap().title;
        assert_eq!(title(Mode::Fast, true), first);
        assert_eq!(title(Mode::Fast, false), all);
        assert_eq!(title(Mode::Together, true), all);

        assert!(too_few(0xff, None) && too_few(0xf, None));
        assert!(!too_few(0xfff, None) && !too_few(0xff, Some(0xff00)));
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (96, second)], first | second),
            second
        );
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(
                &[(96, larger_cache), (32, smaller_cache)],
                larger_cache | smaller_cache
            ),
            larger_cache
        );
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX), 0);
    }

    #[test]
    fn preload_cores_picks_one_sibling_per_core_large_l3_first() {
        let cores: Vec<(u8, u64)> = (0..16).map(|i| (0u8, 3u64 << (2 * i))).collect();
        let first = 0xffffu64;
        let second = 0xffff_0000u64;
        let large_cpus = 0x5555u64;
        let small_cpus = 0x5555_0000u64;
        for caches in [
            [(96u64 << 20, first), (32u64 << 20, second)],
            [(32u64 << 20, second), (96u64 << 20, first)],
        ] {
            assert_eq!(preload_cores(&cores, &caches), Some((large_cpus, small_cpus)));
        }
    }

    #[test]
    fn preload_cores_refuses_uniform_incomplete_or_overlapping_domains() {
        let cores = [(0u8, 0b11u64), (0u8, 0b1100u64)];
        let full = 0b1111u64;
        let a = (96u64 << 20, 0b0011u64);
        let b = (32u64 << 20, 0b1100u64);
        assert_eq!(preload_cores(&cores, &[(a.0, a.1), (a.0, b.1)]), None);
        assert_eq!(preload_cores(&cores, &[a]), None);
        assert_eq!(preload_cores(&cores, &[a, b, b]), None);
        assert_eq!(preload_cores(&cores, &[a, (b.0, 0)]), None);
        assert_eq!(preload_cores(&cores, &[a, (b.0, 0b0100)]), None);
        assert_eq!(preload_cores(&cores[..1], &[a, b]), None);
        assert_eq!(preload_cores(&[(0, full)], &[a, b]), None);
        let cores3 = [cores[0], cores[1], (0, 0b1_0000)];
        assert_eq!(preload_cores(&cores3, &[a, b]), None);
    }

    #[test]
    fn set_thread_affinity_mask_action_by_mode() {
        let ask = 1usize << 2;
        for mask in [ask, 0x1f00, 0xffff] {
            for mode in [Mode::Fast, Mode::Together, Mode::Free] {
                assert_eq!(place_affinity_mask(mode, mask), Placed::Dropped, "{mode:?} mask {mask:#x}");
            }
        }
        for mode in [Mode::Fast, Mode::Together, Mode::Title, Mode::Free] {
            assert_eq!(place_affinity_mask(mode, 0), Placed::AsItIs);
        }
        assert_eq!(place_affinity_mask(Mode::Title, ask), placed(ask as u64));
        assert_eq!(place_affinity_mask(Mode::Title, all_host()), placed(all_host() as u64));
        assert_eq!(place_affinity_mask(Mode::Title, all_host()), Placed::AsItIs);
        fn all_host() -> usize {
            1usize << CONSOLE_PROCESSORS
        }
    }

    #[test]
    fn apply_affinity_mask_sets_translates_or_keeps_the_threads_mask() {
        let slot = 0u8;
        let thread = (&raw const slot).cast_mut().cast::<c_void>();

        let mut noted = None;
        let returned = apply_affinity_mask(
            thread,
            1 << 4,
            Placed::Dropped,
            |_, _| panic!("a dropped mask must not be set"),
            |t| {
                assert_eq!(t, thread);
                0x0fff
            },
            |asked, host, done| noted = Some((asked, host, done)),
        );
        assert_eq!(returned, 0x0fff);
        assert_eq!(noted, Some((1 << 4, None, true)));

        let mut forwarded = None;
        let mut noted = None;
        let returned = apply_affinity_mask(
            thread,
            1 << 2,
            Placed::Host(0x30),
            |t, m| {
                forwarded = Some((t, m));
                0xffff
            },
            |_| panic!("a translated mask must not query the live mask"),
            |asked, host, done| noted = Some((asked, host, done)),
        );
        assert_eq!(forwarded, Some((thread, 0x30)));
        assert_eq!(returned, 0xffff);
        assert_eq!(noted, Some((1 << 2, Some(0x30), true)));

        let mut forwarded = None;
        let returned = apply_affinity_mask(
            thread,
            1 << 20,
            Placed::AsItIs,
            |t, m| {
                forwarded = Some((t, m));
                0x55
            },
            |_| panic!("an unmapped mask must not query the live mask"),
            |_, _, _| panic!("an unmapped mask is not noted"),
        );
        assert_eq!(forwarded, Some((thread, 1 << 20)));
        assert_eq!(returned, 0x55);
    }

    #[test]
    fn legacy_and_current_single_group_cache_records_are_usable() {
        let mut entry = [0u8; 56];
        entry[8] = 3;
        entry[40..48].copy_from_slice(&0x5555u64.to_le_bytes());
        for groups in [1u16, 2, 0] {
            entry[38..40].copy_from_slice(&groups.to_le_bytes());
            assert_eq!(super::single_group_cache(&entry), groups < 2, "{groups}");
        }
        entry[16] = 1;
        assert!(!super::single_group_cache(&entry));
    }

    #[test]
    fn both_cache_orders_and_both_chiplet_layouts_pick_large_l3_first_with_one_sibling_per_core() {
        let (first, second) = (0xffffu64, 0xffff_0000u64);
        let cores: Vec<_> = (0..16).rev().map(|i| (0u8, 3u64 << (2 * i))).collect();
        for (big, small, large_cpus, small_cpus) in [
            (first, second, 0x5555u64, 0x5555_0000u64),
            (second, first, 0x5555_0000u64, 0x5555u64),
        ] {
            let a = (96 << 20, big);
            let b = (32 << 20, small);
            for caches in [[a, b], [b, a]] {
                for mode in [parse_mode(None), Mode::Fast, Mode::Together] {
                    let p = super::select(&cores, &caches, mode, false).unwrap();
                    assert_eq!(p.title, big);
                    assert_eq!(p.preload_large, large_cpus);
                    assert_eq!(p.preload_small, small_cpus);
                }
                for mode in [Mode::Title, Mode::Free] {
                    assert!(super::select(&cores, &caches, mode, false).is_none());
                }
            }
        }
    }

    #[test]
    fn incomplete_overlapping_or_uniform_topology_has_no_preload_processors() {
        let (first, second) = (0xffffu64, 0xffff_0000u64);
        let cores = [(0u8, first), (0u8, second)];
        let a = (96 << 20, first);
        let b = (32 << 20, second);
        let preload = |cores: &[(u8, u64)], caches: &[(u64, u64)]| {
            let p = super::select(cores, caches, Mode::Fast, false).unwrap();
            (p.preload_large, p.preload_small)
        };
        assert_eq!(preload(&cores, &[a, b]), (1, 1 << 16));
        for caches in [
            &[a][..],
            &[a, b, b],
            &[a, (a.0, second)],
            &[a, (b.0, second | 1)],
            &[a, (b.0, second & !(1 << 16))],
        ] {
            assert_eq!(preload(&cores, caches), (0, 0));
        }
        assert_eq!(preload(&cores[..1], &[a, b]), (0, 0));
        assert_eq!(preload(&[(0, first | second)], &[a, b]), (0, 0));
        assert_eq!(preload(&[(0, first), (0, second), (0, 1)], &[a, b]), (0, 0));
    }
}
