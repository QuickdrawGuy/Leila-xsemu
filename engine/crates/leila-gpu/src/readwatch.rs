use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use crate::memcalls::sys::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualProtect, VirtualQuery,
};

use crate::object::This;

const PAGE: usize = 4096;
const BLOCK: usize = 64 << 10;

pub(crate) const UAV: u8 = 1;
pub(crate) const TARGET: u8 = 2;
pub(crate) const DEPTH: u8 = 4;

pub(crate) fn on() -> bool {
    crate::asked_for!("LEILA_READ_WATCH")
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

fn most_bytes() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| number("LEILA_READ_WATCH_MAX_KB", 16 << 10) as usize * 1024)
}

fn every() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| number("LEILA_READ_WATCH_EVERY", 30).max(1))
}

struct Texture {
    at: usize,
    end: usize,
    how: u8,
}

static TEXTURES: Mutex<BTreeMap<usize, Texture>> = Mutex::new(BTreeMap::new());
static LABELS: Mutex<BTreeMap<usize, (usize, u8, String)>> = Mutex::new(BTreeMap::new());

static KEPT: Mutex<BTreeMap<usize, (usize, u32, usize)>> = Mutex::new(BTreeMap::new());

static HITS: Mutex<BTreeMap<(usize, usize, bool), (u64, usize, u64)>> = Mutex::new(BTreeMap::new());

static NEXT: AtomicU64 = AtomicU64::new(0);

static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn query(at: usize) -> Option<(u32, usize)> {
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    if got == 0 || info.State != MEM_COMMIT {
        return None;
    }
    Some((info.Protect, info.BaseAddress as usize + info.RegionSize - at))
}

pub(crate) fn written(resource: This, how: u8) {
    if !on() || resource.is_null() {
        return;
    }
    if how == UAV && crate::texback::wanted(resource) {
        return;
    }
    let key = resource as usize;
    {
        let mut textures = lock(&TEXTURES);
        if let Some(t) = textures.get_mut(&key) {
            if t.how & how != how {
                t.how |= how;
                if let Some(l) = lock(&LABELS).get_mut(&t.at) {
                    l.1 |= how;
                }
            }
        } else if let Some((at, size, mut label)) = crate::resource::read_watch_label(resource) {
            if crate::texback::wanted(resource) {
                label.push_str(", kind in LEILA_TEXTURE_BACK");
            }
            if size == 0 || size > most_bytes() {
                textures.insert(key, Texture { at, end: at, how });
                return;
            }
            let end = at + size;
            lock(&LABELS).insert(at, (end, how, label.clone()));
            tracing::info!(
                texture = %label,
                how = how_text(how),
                at = format_args!("{at:#x}"),
                bytes = size,
                "a texture the card writes is watched for reads by the title (LEILA_READ_WATCH)"
            );
            textures.insert(key, Texture { at, end, how });
            install();
            arm(at, end, at);
        } else {
            return;
        }
    }
    let now = crate::frame::current();
    let next = NEXT.load(Ordering::Relaxed);
    if now >= next && NEXT.compare_exchange(next, now + every(), Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let spans: Vec<(usize, usize)> = lock(&TEXTURES).values().filter(|t| t.end > t.at).map(|t| (t.at, t.end)).collect();
        for (at, end) in spans {
            arm(at, end, at);
        }
    }
}

fn how_text(how: u8) -> String {
    let mut s = Vec::new();
    if how & UAV != 0 {
        s.push("unordered access");
    }
    if how & TARGET != 0 {
        s.push("render target");
    }
    if how & DEPTH != 0 {
        s.push("depth");
    }
    s.join(" + ")
}

fn arm(at: usize, end: usize, texture: usize) {
    let mut kept = lock(&KEPT);
    let mut page = at.div_ceil(PAGE);
    let last = end / PAGE;
    while page < last {
        let block = page * PAGE / BLOCK;
        if (page * PAGE).is_multiple_of(BLOCK) {
            page += 1;
            continue;
        }
        let block_end = ((block + 1) * BLOCK / PAGE).min(last);
        if crate::watch::guarded(block * BLOCK, (block + 1) * BLOCK) {
            page = block_end;
            continue;
        }
        let Some((old, len)) = query(page * PAGE) else {
            page = block_end;
            continue;
        };
        let run_end = (page + len / PAGE).min(block_end).max(page + 1);
        let n = run_end - page;
        let mut was = 0;
        if old != PAGE_NOACCESS
            && unsafe { VirtualProtect((page * PAGE) as *const _, n * PAGE, PAGE_NOACCESS, &mut was) } != 0
        {
            kept.insert(page, (run_end, old, texture));
            COUNTS[0].fetch_add(n as u64, Ordering::Relaxed);
        }
        page = run_end;
    }
}

fn take(kept: &mut BTreeMap<usize, (usize, u32, usize)>, page: usize) -> Option<(u32, usize)> {
    let (&first, &(end, old, texture)) = kept.range(..=page).next_back()?;
    if end <= page {
        return None;
    }
    kept.remove(&first);
    if first < page {
        kept.insert(first, (page, old, texture));
    }
    if page + 1 < end {
        kept.insert(page + 1, (end, old, texture));
    }
    Some((old, texture))
}

fn disarm(at: usize, len: usize) {
    let (first, last) = (at / PAGE, (at + len).div_ceil(PAGE));
    let mut kept = lock(&KEPT);
    let runs: Vec<(usize, usize, u32, usize)> = kept
        .range(..last)
        .filter(|(_, (end, _, _))| *end > first)
        .map(|(&s, &(e, o, t))| (s, e, o, t))
        .collect();
    for (s, e, old, texture) in runs {
        kept.remove(&s);
        let (from, to) = (s.max(first), e.min(last));
        if s < from {
            kept.insert(s, (from, old, texture));
        }
        if to < e {
            kept.insert(to, (e, old, texture));
        }
        let mut page = from;
        while page < to {
            let Some((now, len)) = query(page * PAGE) else { break };
            let n = (len / PAGE).max(1).min(to - page);
            if now == PAGE_NOACCESS {
                let mut was = 0;
                unsafe { VirtualProtect((page * PAGE) as *const _, n * PAGE, old, &mut was) };
            }
            page += n;
        }
    }
}

pub(crate) fn released(resource: usize) {
    if !on() {
        return;
    }
    let Some(t) = lock(&TEXTURES).remove(&resource) else { return };
    if t.end > t.at {
        disarm(t.at, t.end - t.at);
    }
}

pub(crate) fn remapped(at: usize, len: usize) {
    if !on() {
        return;
    }
    let (first, last) = (at / PAGE, (at + len).div_ceil(PAGE));
    let mut kept = lock(&KEPT);
    let runs: Vec<usize> = kept.range(..last).filter(|(_, (end, _, _))| *end > first).map(|(&s, _)| s).collect();
    for s in runs {
        let (e, old, texture) = kept.remove(&s).unwrap_or_default();
        if s < first {
            kept.insert(s, (first, old, texture));
        }
        if last < e {
            kept.insert(last, (e, old, texture));
        }
    }
}

fn ours() -> (usize, usize) {
    static OURS: OnceLock<(usize, usize)> = OnceLock::new();
    *OURS.get_or_init(|| module_of(ours as fn() -> (usize, usize) as usize).map_or((0, 0), |(base, size, _)| (base, base + size)))
}

fn module_of(at: usize) -> Option<(usize, usize, String)> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW,
    };
    const FLAGS: u32 = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let mut module = std::ptr::null_mut();
    if unsafe { GetModuleHandleExW(FLAGS, at as *const u16, &mut module) } == 0 {
        return None;
    }
    let base = module as usize;
    let size = unsafe {
        let nt = base + std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
        std::ptr::read_unaligned((nt + 24 + 56) as *const u32) as usize
    };
    let mut name = [0u16; 260];
    let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..n.min(name.len())]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or("?").to_string();
    Some((base, size, file))
}

fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        ours();
        unsafe { AddVectoredExceptionHandler(1, Some(on_fault)) };
    });
}

unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
    let r = unsafe { &*(*info).ExceptionRecord };
    if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let (write, at) = (r.ExceptionInformation[0] == 1, r.ExceptionInformation[1]);
    let page = at / PAGE;
    let mut kept = lock(&KEPT);
    let Some((old, texture)) = take(&mut kept, page) else {
        drop(kept);
        let readable = query(at).is_some_and(|q| q.0 != PAGE_NOACCESS);
        return if !write && readable { EXCEPTION_CONTINUE_EXECUTION } else { EXCEPTION_CONTINUE_SEARCH };
    };
    let still = query(page * PAGE).is_some_and(|q| q.0 == PAGE_NOACCESS);
    let mut was = 0;
    let opened = still && unsafe { VirtualProtect((page * PAGE) as *const _, PAGE, old, &mut was) } != 0;
    drop(kept);
    if !opened {
        COUNTS[3].fetch_add(1, Ordering::Relaxed);
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let code = r.ExceptionAddress as usize;
    let (from, to) = ours();
    if (from..to).contains(&code) {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
    } else {
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
        let frame = crate::frame::current();
        lock(&HITS).entry((texture, code, write)).or_insert((0, at.saturating_sub(texture), frame)).0 += 1;
    }
    EXCEPTION_CONTINUE_EXECUTION
}

pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    static SEEN: OnceLock<Mutex<HashSet<(String, usize, bool)>>> = OnceLock::new();
    let c: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Ordering::Relaxed)).collect();
    let hits: Vec<((usize, usize, bool), (u64, usize, u64))> = std::mem::take(&mut *lock(&HITS)).into_iter().collect();
    let labels = lock(&LABELS).clone();
    let mut by_place: BTreeMap<(String, String, bool), (u64, u8, usize, u64)> = BTreeMap::new();
    let mut seen = SEEN.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let mut modules: HashMap<usize, Option<(usize, usize, String)>> = HashMap::new();
    let mut read_at: BTreeMap<usize, usize> = BTreeMap::new();
    for ((texture, code, write), (n, offset, frame)) in hits {
        if !write {
            read_at.entry(texture).or_insert(offset);
        }
        let (how, label) = labels.get(&texture).map_or((0, "?".to_string()), |(_, how, l)| (*how, l.clone()));
        let module = modules.entry(code).or_insert_with(|| module_of(code)).clone();
        let place = module.map_or(format!("{code:#x}"), |(base, _, file)| format!("{file}+{:#x}", code - base));
        let e = by_place.entry((label.clone(), place.clone(), write)).or_insert((0, how, offset, frame));
        e.0 += n;
        if seen.insert((label.clone(), code, write)) {
            tracing::info!(
                texture = %label,
                how = how_text(how),
                code = %place,
                access = if write { "write" } else { "read" },
                offset = format_args!("{offset:#x}"),
                frame,
                "title code touched a texture the card writes (LEILA_READ_WATCH)"
            );
        }
    }
    drop(seen);
    for (at, offset) in read_at {
        let Some((end, _, label)) = labels.get(&at) else { continue };
        if !lock(&TEXTURES).values().any(|t| t.at == at && t.end > t.at) {
            continue;
        }
        let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, end - at) };
        let mut counts = [0u32; 256];
        for &b in bytes {
            counts[b as usize] += 1;
        }
        let distinct = counts.iter().filter(|&&n| n != 0).count();
        let min = counts.iter().position(|&n| n != 0).unwrap_or(0);
        let max = counts.iter().rposition(|&n| n != 0).unwrap_or(0);
        let mean = bytes.iter().map(|&b| b as u64).sum::<u64>() as f64 / bytes.len().max(1) as f64;
        let mut common: Vec<(u32, usize)> = counts.iter().enumerate().filter(|(_, n)| **n != 0).map(|(v, n)| (*n, v)).collect();
        common.sort_by_key(|c| std::cmp::Reverse(c.0));
        let common: Vec<String> = common.iter().take(6).map(|(n, v)| format!("{v}:{n}")).collect();
        let near = offset.saturating_sub(8).min(bytes.len().saturating_sub(32));
        let around: Vec<String> = bytes[near..(near + 32).min(bytes.len())].iter().map(|b| format!("{b:02x}")).collect();
        tracing::info!(
            texture = %label,
            at = format_args!("{at:#x}"),
            distinct,
            min,
            max,
            mean = format_args!("{mean:.1}"),
            most = %common.join(" "),
            around_read = %around.join(""),
            read_offset = format_args!("{offset:#x}"),
            "bytes of a texture the title reads (LEILA_READ_WATCH)"
        );
    }
    let mut list: Vec<_> = by_place.into_iter().collect();
    list.sort_by_key(|(_, v)| std::cmp::Reverse(v.0));
    let top: Vec<String> = list
        .iter()
        .take(12)
        .map(|((label, place, write), (n, _, _, _))| format!("{label} {} {place} x{n}", if *write { "written" } else { "read" }))
        .collect();
    tracing::info!(
        "read watch per frame (LEILA_READ_WATCH=1): {:.0} pages made no-access, first touched by the title {:.1}, by ours {:.1}, \
         lost {:.1}; {} textures watched; most touched since the last line: {}",
        c[0] as f64 / frames,
        c[1] as f64 / frames,
        c[2] as f64 / frames,
        c[3] as f64 / frames,
        lock(&TEXTURES).values().filter(|t| t.end > t.at).count(),
        top.join(", "),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_split_at_a_touched_page_keeps_both_sides() {
        let mut kept = BTreeMap::new();
        kept.insert(10, (20, 4, 0x1000));
        assert_eq!(take(&mut kept, 15), Some((4, 0x1000)));
        assert_eq!(kept.get(&10), Some(&(15, 4, 0x1000)));
        assert_eq!(kept.get(&16), Some(&(20, 4, 0x1000)));
        assert_eq!(take(&mut kept, 15), None);
        assert_eq!(take(&mut kept, 10), Some((4, 0x1000)));
        assert_eq!(kept.get(&11), Some(&(15, 4, 0x1000)));
        assert_eq!(take(&mut kept, 19), Some((4, 0x1000)));
        assert_eq!(kept.get(&16), Some(&(19, 4, 0x1000)));
        assert_eq!(take(&mut kept, 25), None);
    }

    #[test]
    fn an_armed_page_opens_on_its_first_read_and_the_rest_stay_armed() {
        use crate::memcalls::sys::{MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let block = unsafe { VirtualAlloc(std::ptr::null(), 2 * BLOCK, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(block, 0);
        assert!(block.is_multiple_of(BLOCK));
        unsafe { std::ptr::write_bytes(block as *mut u8, 7, 2 * BLOCK) };
        install();
        let ours_before = COUNTS[2].load(Ordering::Relaxed);
        arm(block, block + 2 * BLOCK, block);
        assert_eq!(query(block).unwrap().0, PAGE_READWRITE);
        assert_eq!(query(block + BLOCK).unwrap().0, PAGE_READWRITE);
        assert_eq!(query(block + PAGE).unwrap().0, PAGE_NOACCESS);
        let at = block + 3 * PAGE + 5;
        assert_eq!(unsafe { std::ptr::read_volatile(at as *const u8) }, 7);
        assert_eq!(query(at).unwrap().0, PAGE_READWRITE);
        assert_eq!(query(block + 2 * PAGE).unwrap().0, PAGE_NOACCESS);
        assert_eq!(query(block + 4 * PAGE).unwrap().0, PAGE_NOACCESS);
        assert!(COUNTS[2].load(Ordering::Relaxed) > ours_before);
        disarm(block, 2 * BLOCK);
        assert_eq!(query(block + PAGE).unwrap().0, PAGE_READWRITE);
        assert_eq!(query(block + BLOCK + PAGE).unwrap().0, PAGE_READWRITE);
        assert!(lock(&KEPT).range(block / PAGE..(block + 2 * BLOCK) / PAGE).next().is_none());
    }
}
