#[path = "console_insn_decode.rs"]
mod decode;

use decode::ConsoleOnly;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

const CONTINUE_EXECUTION: i32 = -1;

fn remembers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_CLZERO_ASK").is_none_or(|v| v != "1"))
}

const ANSWERS: u32 = 4096;

thread_local! {
    static WRITABLE: Cell<([(usize, usize); 4], u32)> = const { Cell::new(([(0, 0); 4], 0)) };
    static CODE: Cell<[(usize, usize); 8]> = const { Cell::new([(0, 0); 8]) };
}

static EMULATED: AtomicU64 = AtomicU64::new(0);
static ASKED: AtomicU64 = AtomicU64::new(0);
static ZEROED: AtomicU64 = AtomicU64::new(0);

fn patches_waits() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PATCH_WAITS").is_none_or(|v| v != "0"))
}

fn wait_patch(what: ConsoleOnly) -> Option<[u8; 3]> {
    match what {
        ConsoleOnly::Monitorx => Some([0x0f, 0x1f, 0x00]),
        ConsoleOnly::Mwaitx => Some([0xf3, 0x90, 0x90]),
        _ => None,
    }
}

fn patches_clzero() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PATCH_CLZERO").is_none_or(|v| v != "0"))
}

pub(crate) fn jump(at: usize, to: usize) -> Option<[u8; 5]> {
    let rel = i32::try_from(to as i64 - (at as i64 + 5)).ok()?;
    let [a, b, c, d] = rel.to_le_bytes();
    Some([0xe9, a, b, c, d])
}

fn clzero_stub(at: usize, stub: usize, cmp: [u8; 3]) -> Option<Vec<u8>> {
    if !matches!(cmp[0], 0x48 | 0x4c) || cmp[1] != 0x39 || cmp[2] & 0xc7 != 0xc0 || (cmp[0] == 0x48 && cmp[2] == 0xc0) {
        return None;
    }
    let mut code = vec![
        0x51,
        0x48, 0x89, 0xc1,
        0x48, 0x83, 0xe1, 0xc0,
    ];
    for k in 0..8 {
        code.extend([0x48, 0xc7, 0x41, k * 8, 0, 0, 0, 0]);
    }
    code.push(0x59);
    code.extend([0x48, 0x83, 0xc0, 0x40]);
    code.extend(cmp);
    let back = -(code.len() as i64 + 2);
    code.extend([0x72, i8::try_from(back).ok()? as u8]);
    let end = stub + code.len();
    code.extend(jump(end, at + 12)?);
    Some(code)
}

fn patches_sse4a() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PATCH_SSE4A").is_some_and(|v| v == "1"))
}

fn xmm_rr(prefix: u8, op: &[u8], reg: u8, rm: u8) -> Vec<u8> {
    let rex = 0x40 | (reg >> 3 & 1) << 2 | (rm >> 3 & 1);
    let mut code = vec![prefix];
    if rex != 0x40 {
        code.push(rex);
    }
    code.push(0x0f);
    code.extend(op);
    code.push(0xc0 | (reg & 7) << 3 | (rm & 7));
    code
}

fn xmm_rsp(prefix: u8, op: u8, reg: u8) -> Vec<u8> {
    let mut code = vec![prefix];
    if reg >= 8 {
        code.push(0x44);
    }
    code.extend([0x0f, op, 0x04 | (reg & 7) << 3, 0x24]);
    code
}

fn sse4a_stub(at: usize, len: usize, what: ConsoleOnly, stub: usize) -> Option<Vec<u8>> {
    let ones = |l: u8| match l & 63 {
        0 => u64::MAX,
        l => (1u64 << l) - 1,
    };
    let mut fix = Vec::new();
    let mut code = Vec::new();
    let pand_const = |code: &mut Vec<u8>, fix: &mut Vec<(usize, usize)>, reg: u8, k: usize| {
        code.push(0x66);
        if reg >= 8 {
            code.push(0x44);
        }
        code.extend([0x0f, 0xdb, 0x05 | (reg & 7) << 3, 0, 0, 0, 0]);
        fix.push((code.len(), k));
    };
    let consts: Vec<u64> = match what {
        ConsoleOnly::Extrq { dst, src: None, len: l, idx } => {
            let mut shift = xmm_rr(0x66, &[0x73], 2, dst);
            shift.push(idx & 63);
            code.extend(shift);
            pand_const(&mut code, &mut fix, dst, 0);
            vec![ones(l)]
        }
        ConsoleOnly::Insertq { dst, src, reg: false, len: l, idx } => {
            let idx = idx & 63;
            let field = ones(l) << idx;
            let t = (0..16).find(|&r| r != dst && r != src)?;
            code.extend([0x48, 0x8d, 0x64, 0x24, 0xf0]);
            code.extend(xmm_rsp(0xf3, 0x7f, t));
            code.extend(xmm_rr(0x66, &[0x6f], t, src));
            pand_const(&mut code, &mut fix, t, 0);
            let mut shift = xmm_rr(0x66, &[0x73], 6, t);
            shift.push(idx);
            code.extend(shift);
            pand_const(&mut code, &mut fix, dst, 1);
            code.extend(xmm_rr(0x66, &[0xeb], dst, t));
            code.extend(xmm_rsp(0xf3, 0x6f, t));
            code.extend([0x48, 0x8d, 0x64, 0x24, 0x10]);
            vec![ones(l), !field]
        }
        _ => return None,
    };
    code.extend(jump(stub + code.len(), at + len)?);
    code.resize(code.len().next_multiple_of(16), 0xcc);
    let base = code.len();
    for c in &consts {
        code.extend(c.to_le_bytes());
        code.extend(0u64.to_le_bytes());
    }
    for (end, k) in fix {
        let rel = i32::try_from(base + 16 * k - end).ok()?;
        code[end - 4..end].copy_from_slice(&rel.to_le_bytes());
    }
    Some(code)
}

unsafe fn patch_sse4a(at: usize, code: &[u8], what: ConsoleOnly) -> bool {
    let len = code.len();
    if !(5..=8).contains(&len) || (at & 15) + len > 16 {
        return false;
    }
    let Some(stub) = put_stub(at, |stub| sse4a_stub(at, len, what, stub)) else {
        return false;
    };
    let Some(jump) = jump(at, stub) else { return false };
    let mut new = [0x90u8; 8];
    new[..5].copy_from_slice(&jump);
    unsafe { patch(at, code, &new[..len], stub) }
}

static STUBS: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
pub(crate) const STUBS_LEN: usize = 64 << 10;

fn put_stub(at: usize, body: impl FnOnce(usize) -> Option<Vec<u8>>) -> Option<usize> {
    let reach = |place: usize| jump(at, place).is_some() && jump(at, place + STUBS_LEN).is_some();
    let mut stubs = STUBS.lock().unwrap_or_else(|e| e.into_inner());
    let room = match stubs.iter().position(|&(place, used)| reach(place) && used + 256 <= STUBS_LEN) {
        Some(i) => i,
        None => {
            stubs.push((near(at)?, 0));
            stubs.len() - 1
        }
    };
    let (place, used) = &mut stubs[room];
    let stub = *place + *used;
    let body = body(stub)?;
    if *used + body.len() > STUBS_LEN {
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), stub as *mut u8, body.len()) };
    if !flush_code(stub, body.len()) {
        return None;
    }
    *used += body.len().next_multiple_of(16);
    Some(stub)
}

pub(crate) fn near(at: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
    let at = at & !0xffff;
    (0x10_0000..0x7000_0000).step_by(0x10_0000).flat_map(|d| [at.checked_sub(d), at.checked_add(d)]).flatten().find_map(|place| {
        let got = unsafe { VirtualAlloc(place as *const _, STUBS_LEN, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        (got != 0).then_some(got)
    })
}

unsafe fn zero_through_fault(line: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let found = unsafe { VirtualQuery(line as *const _, &mut m, size_of_val(&m)) } != 0;
    ASKED.fetch_add(1, Relaxed);
    if !found || (m.State != MEM_COMMIT && m.State != MEM_RESERVE) {
        return false;
    }
    let words = line as *mut u64;
    for i in 0..8 {
        unsafe { words.add(i).write_volatile(0) };
    }
    true
}

unsafe fn patch_clzero(at: usize, code: &[u8]) -> bool {
    let &[a, b, c, d, e, _, _, x, y, z, 0x72, 0xf4] = code else {
        return false;
    };
    if (at & 15) + 5 > 16 || clzero_stub(at, at, [x, y, z]).is_none() {
        return false;
    }
    let cmp = [x, y, z];
    let mut stubs = STUBS.lock().unwrap_or_else(|e| e.into_inner());
    let mut chosen = None;
    for (i, (place, used)) in stubs.iter().enumerate() {
        if *used >= STUBS_LEN {
            continue;
        }
        let stub = *place + *used;
        let Some(body) = clzero_stub(at, stub, cmp) else { continue };
        if body.len() > STUBS_LEN - *used {
            continue;
        }
        let Some(jump) = jump(at, stub) else { continue };
        chosen = Some((i, body, jump));
        break;
    }
    if chosen.is_none() {
        let Some(place) = near(at) else {
            return false;
        };
        let pair = (clzero_stub(at, place, cmp), jump(at, place));
        stubs.push((place, 0));
        let (Some(body), Some(jump)) = pair else {
            return false;
        };
        chosen = Some((stubs.len() - 1, body, jump));
    }
    let Some((i, body, jump)) = chosen else {
        return false;
    };
    let (place, used) = &mut stubs[i];
    let stub = *place + *used;
    unsafe { std::ptr::copy_nonoverlapping(body.as_ptr(), stub as *mut u8, body.len()) };
    if !flush_code(stub, body.len()) {
        return false;
    }
    *used += body.len().next_multiple_of(16);
    unsafe { patch(at, &[a, b, c, d, e], &jump, stub) }
}

fn with_patch(word: u128, at: usize, patch: &[u8]) -> Option<u128> {
    let offset = at & 15;
    if offset + patch.len() > 16 {
        return None;
    }
    let mut bytes = word.to_le_bytes();
    bytes[offset..offset + patch.len()].copy_from_slice(patch);
    Some(u128::from_le_bytes(bytes))
}

struct Replacement {
    bytes: Box<[u8]>,
    resume: usize,
}

static PATCHING: Mutex<BTreeMap<usize, Replacement>> = Mutex::new(BTreeMap::new());

fn flush_code(at: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe { FlushInstructionCache(GetCurrentProcess(), at as *const _, len) != 0 }
}

unsafe fn patch(at: usize, was: &[u8], new: &[u8], resume: usize) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    let len = new.len();
    if len != was.len() || (at & 15) + len > 16 || !std::is_x86_feature_detected!("cmpxchg16b") {
        return false;
    }
    let mut installed = PATCHING.lock().unwrap_or_else(|e| e.into_inner());
    let word = (at & !15) as *mut u128;
    let here = (at & 15)..(at & 15) + len;
    let mut old = 0u32;
    unsafe {
        if VirtualProtect(word.cast(), 16, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return false;
        }
        let mut now = std::arch::x86_64::cmpxchg16b(word, 0, 0, SeqCst, SeqCst);
        let done = loop {
            let bytes = &now.to_le_bytes()[here.clone()];
            let Some(next) = (bytes == was).then(|| with_patch(now, at, new)).flatten() else {
                break false;
            };
            let there = std::arch::x86_64::cmpxchg16b(word, now, next, SeqCst, SeqCst);
            if there == now {
                break true;
            }
            now = there;
        };
        VirtualProtect(word.cast(), 16, old, &mut old);
        if !done {
            return false;
        }
    }
    let _ = flush_code(at, len);
    installed.insert(at, Replacement { bytes: new.into(), resume });
    true
}

#[cfg(feature = "diagnostics")]
mod sites {
    use super::{AtomicU64, Relaxed};
    use std::sync::atomic::AtomicUsize;

    static SITES: [(AtomicUsize, AtomicUsize, AtomicU64); 512] =
        [const { (AtomicUsize::new(0), AtomicUsize::new(0), AtomicU64::new(0)) }; 512];
    const NAMES: [&str; 8] = ["other", "clwb", "monitorx", "mwaitx", "clzero", "clzero loop", "rdpru", "extrq/insertq"];
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    static PATCHED: AtomicU64 = AtomicU64::new(0);

    pub(super) fn patched() {
        PATCHED.fetch_add(1, Relaxed);
    }

    pub(super) fn count(at: usize, what: super::ConsoleOnly) {
        use super::ConsoleOnly as C;
        let kind = match what {
            C::Clwb => 1,
            C::Monitorx => 2,
            C::Mwaitx => 3,
            C::Clzero => 4,
            C::ClzeroLoop { .. } => 5,
            C::Rdpru => 6,
            C::Extrq { .. } | C::Insertq { .. } => 7,
            _ => 0,
        };
        let mut i = (at ^ at >> 9) % SITES.len();
        for _ in 0..8 {
            let s = &SITES[i];
            let there = s.0.compare_exchange(0, at, Relaxed, Relaxed).unwrap_or_else(|there| there);
            if there == 0 || there == at {
                s.1.store(kind, Relaxed);
                s.2.fetch_add(1, Relaxed);
                break;
            }
            i = (i + 1) % SITES.len();
        }
        if let Ok(mut last) = LAST.try_lock() {
            let since = *last.get_or_insert_with(std::time::Instant::now);
            if since.elapsed().as_secs() >= 5 {
                let s = since.elapsed().as_secs_f64();
                *last = Some(std::time::Instant::now());
                drop(last);
                line(s);
            }
        }
    }

    fn line(seconds: f64) {
        let mut all: Vec<(u64, usize, usize)> =
            SITES.iter().map(|s| (s.2.swap(0, Relaxed), s.0.load(Relaxed), s.1.load(Relaxed))).filter(|s| s.0 > 0).collect();
        all.sort_unstable_by_key(|s| std::cmp::Reverse(s.0));
        let mut kinds = [0u64; NAMES.len()];
        for s in &all {
            kinds[s.2] += s.0;
        }
        let kinds: Vec<String> = NAMES
            .iter()
            .zip(kinds)
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| format!("{name} {:.0}", n as f64 / seconds))
            .collect();
        let top: Vec<String> =
            all.iter().take(8).map(|s| format!("{:#x} {} {:.0}", s.1, NAMES[s.2], s.0 as f64 / seconds)).collect();
        tracing::info!(
            "console CPU instructions that fault, a second: {}; places replaced so far: {}; the busiest places: {}",
            kinds.join(", "),
            PATCHED.load(Relaxed),
            top.join(", ")
        );
    }
}

fn readable(va: usize, bytes: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let found = unsafe { VirtualQuery(va as *const _, &mut m, size_of_val(&m)) } != 0;
    ASKED.fetch_add(1, Relaxed);
    found && m.State == MEM_COMMIT && m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0 && m.BaseAddress as usize + m.RegionSize >= va + bytes
}

fn writable(va: usize, bytes: usize) -> bool {
    writable_to(va, va + bytes) == Some(va + bytes)
}

fn writable_to(va: usize, end: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualQuery};
    let remember = remembers();
    if remember {
        let (regions, answers) = WRITABLE.with(Cell::get);
        if let Some(&(_, to)) = regions.iter().find(|&&(from, to)| from <= va && va < to) {
            let next = if answers >= ANSWERS { ([(0, 0); 4], 0) } else { (regions, answers + 1) };
            WRITABLE.with(|w| w.set(next));
            return Some(to.min(end));
        }
    }
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let found = unsafe { VirtualQuery(va as *const _, &mut m, size_of_val(&m)) } != 0;
    ASKED.fetch_add(1, Relaxed);
    if !found || m.State != MEM_COMMIT || m.Protect & (PAGE_READWRITE | PAGE_EXECUTE_READWRITE) == 0 {
        return None;
    }
    let (from, to) = (m.BaseAddress as usize, m.BaseAddress as usize + m.RegionSize);
    if remember {
        WRITABLE.with(|w| {
            let (mut regions, answers) = w.get();
            regions.rotate_right(1);
            regions[0] = (from, to);
            w.set((regions, answers));
        });
    }
    Some(to.min(end))
}

pub(crate) unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip as usize;
    let known = if remembers() { CODE.with(Cell::get) } else { [(0, 0); 8] };
    let n = match known.iter().find(|&&(at, n)| at == rip && n > 0) {
        Some(&(_, n)) => n,
        None => {
            if !readable(rip, 1) {
                return 0;
            }
            let n = (1..=16).rev().find(|&n| readable(rip, n)).unwrap_or(0);
            if remembers() {
                let mut known = known;
                known.rotate_right(1);
                known[0] = (rip, n);
                CODE.with(|c| c.set(known));
            }
            n
        }
    };
    let mut snapshot = [0u8; 16];
    let code = &mut snapshot[..n];
    {
        let installed = PATCHING.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, code.as_mut_ptr(), n) };
        if let Some(replacement) = installed.get(&rip)
            && code.starts_with(&replacement.bytes)
        {
            ctx.Rip = replacement.resume as u64;
            return CONTINUE_EXECUTION;
        }
    }
    let Some((what, len)) = decode::decode(code) else { return 0 };
    let code_len = len;
    static SEEN: std::sync::Mutex<Vec<std::mem::Discriminant<ConsoleOnly>>> = std::sync::Mutex::new(Vec::new());
    if let Ok(mut seen) = SEEN.lock()
        && !seen.contains(&std::mem::discriminant(&what))
    {
        seen.push(std::mem::discriminant(&what));
        if what != ConsoleOnly::Ud2 {
            tracing::warn!(instruction = ?what, at = format_args!("{rip:#x}"), "a console CPU instruction this CPU lacks: emulated (logged once)");
        }
    }
    #[cfg(feature = "diagnostics")]
    if what != ConsoleOnly::Ud2 {
        sites::count(rip, what);
    }
    match what {
        ConsoleOnly::Ud2 => return 0,
        ConsoleOnly::Clwb => {
            unsafe { patch(rip, &code[..len], &[0x90; 16][..len], rip) };
        }
        ConsoleOnly::Monitorx | ConsoleOnly::Mwaitx => {
            if len == 3
                && patches_waits()
                && let Some(new) = wait_patch(what)
                && unsafe { patch(rip, &code[..len], &new, rip) }
            {
                #[cfg(feature = "diagnostics")]
                sites::patched();
            }
            std::hint::spin_loop();
        }
        ConsoleOnly::Clzero => {
            let a32 = code[..len - 3].contains(&0x67);
            let line = (if a32 { ctx.Rax & 0xFFFF_FFFF } else { ctx.Rax } as usize) & !63;
            if writable(line, 64) {
                unsafe { std::ptr::write_bytes(line as *mut u8, 0, 64) };
            } else if !unsafe { zero_through_fault(line) } {
                return 0;
            }
        }
        ConsoleOnly::ClzeroLoop { end_reg } => {
            if len == 12
                && patches_clzero()
                && unsafe { patch_clzero(rip, &code[..12]) }
            {
                #[cfg(feature = "diagnostics")]
                sites::patched();
            }
            let regs: [u64; 16] = [
                ctx.Rax, ctx.Rcx, ctx.Rdx, ctx.Rbx, ctx.Rsp, ctx.Rbp, ctx.Rsi, ctx.Rdi, ctx.R8, ctx.R9, ctx.R10, ctx.R11, ctx.R12, ctx.R13, ctx.R14, ctx.R15,
            ];
            let end = regs[end_reg as usize & 15] as usize;
            let start = ctx.Rax as usize;
            const MOST: usize = (2 << 30) / 64;
            let wanted = if end > start { (end - start).div_ceil(64) } else { 1 };
            let passes = wanted.min(MOST);
            let first = start & !63;
            let Some(stop) = first.checked_add(passes * 64) else { return 0 };
            let mut at = first;
            while at < stop {
                let Some(to) = writable_to(at, stop) else { break };
                unsafe { std::ptr::write_bytes(at as *mut u8, 0, to - at) };
                at = to;
            }
            let mut done = (at - first) / 64;
            if done == 0 {
                if !unsafe { zero_through_fault(first) } {
                    return 0;
                }
                done = 1;
            }
            ZEROED.fetch_add((done * 64) as u64, Relaxed);
            ctx.Rax = ctx.Rax.wrapping_add((done * 64) as u64);
            if done < wanted {
                return CONTINUE_EXECUTION;
            }
            ctx.EFlags = ctx.EFlags & !crate::crash::CMP_FLAGS | crate::crash::cmp_flags(ctx.Rax, end as u64);
        }
        ConsoleOnly::Rdpru => {
            let mut v = 0i64;
            unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut v) };
            let v = if ctx.Rcx as u32 <= 1 { v as u64 } else { 0 };
            ctx.Rax = v & 0xFFFF_FFFF;
            ctx.Rdx = v >> 32;
        }
        ConsoleOnly::Rdpid(r) => {
            let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() } as u64;
            let regs: [&mut u64; 16] = [
                &mut ctx.Rax, &mut ctx.Rcx, &mut ctx.Rdx, &mut ctx.Rbx, &mut ctx.Rsp, &mut ctx.Rbp, &mut ctx.Rsi, &mut ctx.Rdi, &mut ctx.R8, &mut ctx.R9, &mut ctx.R10, &mut ctx.R11, &mut ctx.R12, &mut ctx.R13,
                &mut ctx.R14, &mut ctx.R15,
            ];
            *regs[r as usize & 15] = cpu;
        }
        ConsoleOnly::Extrq { dst, src, len, idx } => {
            if src.is_none() && patches_sse4a()
                && unsafe { patch_sse4a(rip, &code[..code_len], what) }
            {
                #[cfg(feature = "diagnostics")]
                sites::patched();
            }
            let x = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let (len, idx) = match src {
                Some(s) => {
                    let c = x[s as usize & 15].Low;
                    (c as u8, (c >> 8) as u8)
                }
                None => (len, idx),
            };
            let d = &mut x[dst as usize & 15];
            d.Low = decode::extrq(d.Low, len, idx);
            d.High = 0;
        }
        ConsoleOnly::Insertq { dst, src, reg, len, idx } => {
            if !reg && patches_sse4a()
                && unsafe { patch_sse4a(rip, &code[..code_len], what) }
            {
                #[cfg(feature = "diagnostics")]
                sites::patched();
            }
            let x = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let s = x[src as usize & 15];
            let (len, idx) = if reg { (s.High as u8, (s.High >> 8) as u8) } else { (len, idx) };
            let d = &mut x[dst as usize & 15];
            d.Low = decode::insertq(d.Low, s.Low, len, idx);
            d.High = 0;
        }
    }
    ctx.Rip += len as u64;
    let emulated = EMULATED.fetch_add(1, Relaxed) + 1;
    if emulated >= 1 << 16 && emulated.is_power_of_two() {
        tracing::info!(
            emulated,
            asked = ASKED.load(Relaxed),
            zeroed_mb = ZEROED.load(Relaxed) >> 20,
            "console CPU instructions emulated so far, the times Windows was asked about memory for them, and what clzero loops zeroed"
        );
    }
    CONTINUE_EXECUTION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_faults_resume_only_through_the_exact_installed_replacement() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        if !std::is_x86_feature_detected!("cmpxchg16b") {
            return;
        }
        let cases: &[(&[u8], bool, bool)] = &[
            (&[0xf2, 0x0f, 0x78, 0xc2, 3, 5], true, patches_sse4a()),
            (&[0x66, 0x0f, 0x78, 0xc3, 7, 9], true, patches_sse4a()),
            (&[0x0f, 0x01, 0xfa], false, patches_waits()),
            (&[0x0f, 0x01, 0xfb], false, patches_waits()),
            (&[0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x72, 0xf4], true, patches_clzero()),
            (&[0x66, 0x0f, 0xae, 0x31], false, true),
        ];
        #[repr(align(64))]
        struct Line([u8; 64]);
        let mut line = Line([0xff; 64]);
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE).cast::<u8>();
            assert!(!page.is_null());
            for (i, &(insn, jumps, enabled)) in cases.iter().enumerate() {
                if !enabled {
                    continue;
                }
                let site = page.add(0x600 + 32 * i);
                let untracked = site.add(16);
                let rip = site as u64;
                std::ptr::copy_nonoverlapping(insn.as_ptr(), site, insn.len());
                let mut first: CONTEXT = std::mem::zeroed();
                first.Rip = rip;
                first.Rax = line.0.as_mut_ptr() as u64;
                first.Rdx = first.Rax + 64;
                let mut late = first;
                assert_eq!(emulate(&mut first), CONTINUE_EXECUTION);
                assert_eq!(first.Rip, rip + insn.len() as u64);

                let patch_len = if insn.len() == 12 { 5 } else { insn.len() };
                let bytes = std::slice::from_raw_parts(site, patch_len).to_vec();
                let resume = if jumps {
                    assert_eq!(bytes[0], 0xe9);
                    let rel = i32::from_le_bytes(bytes[1..5].try_into().unwrap());
                    (rip + 5).wrapping_add_signed(i64::from(rel))
                } else {
                    assert_ne!(bytes, insn);
                    rip
                };
                assert_eq!(emulate(&mut late), CONTINUE_EXECUTION, "{insn:02x?}");
                assert_eq!(late.Rip, resume);

                std::ptr::copy_nonoverlapping(bytes.as_ptr(), untracked, bytes.len());
                late.Rip = untracked as u64;
                assert_eq!(emulate(&mut late), 0, "same replacement bytes at an untracked site");
                site.add(patch_len - 1).write(0xcc);
                late.Rip = rip;
                assert_eq!(emulate(&mut late), 0, "different bytes at a tracked site");
                PATCHING.lock().unwrap_or_else(|e| e.into_inner()).remove(&(site as usize));
            }
            VirtualFree(page.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn wait_instructions_are_replaced_inside_sixteen_aligned_bytes() {
        let word = u128::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 0x0f, 0x01, 0xfb, 11, 12, 13, 14, 15, 16]);
        let new = with_patch(word, 0x1007, &[0xf3, 0x90, 0x90]).unwrap();
        assert_eq!(new.to_le_bytes(), [1, 2, 3, 4, 5, 6, 7, 0xf3, 0x90, 0x90, 11, 12, 13, 14, 15, 16]);
        assert!(with_patch(word, 0x100d, &[0; 3]).is_some());
        assert!(with_patch(word, 0x100e, &[0; 3]).is_none(), "crosses into the next sixteen");
    }

    #[test]
    fn a_wait_faults_once_and_the_page_keeps_its_protection() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect, VirtualQuery,
        };
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
            assert!(!page.is_null());
            let code = [0x0f, 0x01, 0xfa, 0x0f, 0x01, 0xfb, 0xc3];
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.add(6), code.len());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.add(46), code.len());
            let mut old = 0;
            assert_ne!(VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old), 0);
            let at = page as usize;
            let mut context: CONTEXT = std::mem::zeroed();
            for rip in [at + 6, at + 9, at + 46] {
                context.Rip = rip as u64;
                assert_eq!(emulate(&mut context), CONTINUE_EXECUTION);
                assert_eq!(context.Rip, rip as u64 + 3);
            }
            if patches_waits() {
                let now = std::slice::from_raw_parts(page.add(6), 7);
                assert_eq!(now, [0x0f, 0x1f, 0x00, 0xf3, 0x90, 0x90, 0xc3]);
                let run: extern "system" fn() = std::mem::transmute(page.add(6));
                run();
                assert!(!patch(at + 46, &[0x0f, 0x01, 0xfa], &[0x0f, 0x1f, 0x00], at + 46), "crosses its sixteen bytes");
            }
            assert_eq!(std::slice::from_raw_parts(page.add(46), 3), [0x0f, 0x01, 0xfa]);
            let mut m: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(page.cast(), &mut m, size_of_val(&m));
            assert_eq!(m.Protect, PAGE_EXECUTE_READ);
            VirtualFree(page.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn clzero_on_a_guarded_line_goes_through_the_guard() {
        use std::sync::atomic::AtomicUsize;
        use windows_sys::Win32::Foundation::STATUS_ACCESS_VIOLATION;
        use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler};
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
        };
        static GUARDED: AtomicUsize = AtomicUsize::new(0);
        static OPENED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn guard(info: *mut EXCEPTION_POINTERS) -> i32 {
            let record = unsafe { &*(*info).ExceptionRecord };
            let page = GUARDED.load(Relaxed);
            let at = record.ExceptionInformation[1];
            if record.ExceptionCode == STATUS_ACCESS_VIOLATION && page != 0 && (page..page + 4096).contains(&at) {
                let mut old = 0;
                unsafe { VirtualProtect(page as *const _, 4096, PAGE_READWRITE, &mut old) };
                OPENED.fetch_add(1, Relaxed);
                return CONTINUE_EXECUTION;
            }
            0
        }
        unsafe {
            let code = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            assert!(code != 0 && page != 0);
            let guard_on = |page: usize| {
                std::ptr::write_bytes(page as *mut u8, 0xaa, 4096);
                let mut old = 0;
                assert_ne!(VirtualProtect(page as *const _, 4096, PAGE_READONLY, &mut old), 0);
                GUARDED.store(page, Relaxed);
            };
            let handler = AddVectoredExceptionHandler(1, Some(guard));
            assert!(!handler.is_null());
            let bytes = |at: usize, n: usize| std::slice::from_raw_parts(at as *const u8, n).to_vec();

            std::ptr::copy_nonoverlapping([0x0f, 0x01, 0xfc, 0xc3].as_ptr(), (code + 16) as *mut u8, 4);
            guard_on(page);
            let mut context: CONTEXT = std::mem::zeroed();
            context.Rip = code as u64 + 16;
            context.Rax = page as u64 + 64 + 8;
            let opened = OPENED.load(Relaxed);
            assert_eq!(emulate(&mut context), CONTINUE_EXECUTION, "a clzero on a guarded line");
            assert_eq!(context.Rip, code as u64 + 19);
            assert!(OPENED.load(Relaxed) > opened, "through the guard");
            assert!(bytes(page + 64, 64).iter().all(|&b| b == 0));
            assert!(bytes(page, 64).iter().chain(&bytes(page + 128, 4096 - 128)).all(|&b| b == 0xaa));

            std::ptr::copy_nonoverlapping(
                [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x72, 0xf4, 0xc3].as_ptr(),
                (code + 32) as *mut u8,
                13,
            );
            guard_on(page);
            let mut context: CONTEXT = std::mem::zeroed();
            context.Rip = code as u64 + 32;
            context.Rax = page as u64;
            context.Rdx = page as u64 + 192;
            assert_eq!(emulate(&mut context), CONTINUE_EXECUTION, "a clzero loop whose first line is guarded");
            assert_eq!(context.Rax, page as u64 + 64, "the first line, then the loop goes on");
            assert!(bytes(page, 64).iter().all(|&b| b == 0));

            RemoveVectoredExceptionHandler(handler);
            GUARDED.store(0, Relaxed);
            VirtualFree(page as *mut _, 0, MEM_RELEASE);
            let mut context: CONTEXT = std::mem::zeroed();
            context.Rip = code as u64 + 16;
            context.Rax = page as u64;
            assert_eq!(emulate(&mut context), 0, "a clzero on free memory");
            VirtualFree(code as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn a_clzero_loop_becomes_plain_stores() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        for (cmp, by) in [([0x48, 0x39, 0xd0], 2), ([0x48, 0x39, 0xc8], 1), ([0x4c, 0x39, 0xc0], 8)] {
            unsafe {
                let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
                assert_ne!(page, 0);
                let mut head = vec![0x48, 0x89, 0xc8];
                match by {
                    1 => head.extend([0x48, 0x89, 0xd1]),
                    8 => head.extend([0x49, 0x89, 0xd0]),
                    _ => {}
                }
                head.resize(16, 0x90);
                let mut code = head;
                code.extend([0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40]);
                code.extend(cmp);
                code.extend([0x72, 0xf4]);
                code.push(0xc3);
                std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
                let mut context: CONTEXT = std::mem::zeroed();
                let mut block = vec![0xaau8; 64 * 8 + 64];
                let base = block.as_mut_ptr() as usize;
                let first = base.next_multiple_of(64);
                context.Rip = page as u64 + 16;
                context.Rax = first as u64;
                context.Rdx = first as u64 + 128;
                context.Rcx = context.Rdx;
                context.R8 = context.Rdx;
                assert_eq!(emulate(&mut context), CONTINUE_EXECUTION);
                assert_eq!((context.Rip, context.Rax), (page as u64 + 28, first as u64 + 128));
                if patches_clzero() {
                    assert_eq!(*((page + 16) as *const u8), 0xe9, "a jump");
                    block.fill(0xaa);
                    let run: extern "system" fn(usize, usize) -> usize = std::mem::transmute(page);
                    assert_eq!(run(first + 8, first + 130), first + 8 + 128);
                    let at = first - base;
                    assert!(block[at..at + 128].iter().all(|&b| b == 0));
                    assert!(block[..at].iter().chain(&block[at + 128..]).all(|&b| b == 0xaa));
                    block.fill(0xaa);
                    assert_eq!(run(first, first), first + 64);
                    assert!(block[at..at + 64].iter().all(|&b| b == 0) && block[at + 64] == 0xaa);
                }
                VirtualFree(page as *mut _, 0, MEM_RELEASE);
            }
        }
        assert!(clzero_stub(0x1000, 0x2000, [0x48, 0x39, 0xc0]).is_none(), "against rax itself");
    }

    #[test]
    fn an_sse4a_instruction_becomes_sse2() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        let (a, b, c) = ([0x0123_4567_89ab_cdefu64, 0x1111_2222_3333_4444], [0xfedc_ba98_7654_3210u64, 0x5555_6666_7777_8888], [7u64, 9]);
        let cases: [([u8; 6], [[u64; 2]; 3]); 6] = [
            ([0xf2, 0x0f, 0x78, 0xc1, 16, 16], [[decode::insertq(a[0], b[0], 16, 16), 0], b, c]),
            ([0xf2, 0x0f, 0x78, 0xc8, 8, 4], [a, [decode::insertq(b[0], a[0], 8, 4), 0], c]),
            ([0xf2, 0x0f, 0x78, 0xc0, 4, 60], [[decode::insertq(a[0], a[0], 4, 60), 0], b, c]),
            ([0xf2, 0x0f, 0x78, 0xc1, 0, 0], [[b[0], 0], b, c]),
            ([0x66, 0x0f, 0x78, 0xc0, 12, 8], [[decode::extrq(a[0], 12, 8), 0], b, c]),
            ([0x66, 0x0f, 0x78, 0xc1, 0, 3], [a, [decode::extrq(b[0], 0, 3), 0], c]),
        ];
        for (insn, want) in cases {
            unsafe {
                let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
                assert_ne!(page, 0);
                let mut code = vec![0xf3, 0x0f, 0x6f, 0x01, 0xf3, 0x0f, 0x6f, 0x0a, 0xf3, 0x41, 0x0f, 0x6f, 0x10];
                code.resize(16, 0x90);
                code.extend(insn);
                code.extend([0xf3, 0x0f, 0x7f, 0x01, 0xf3, 0x0f, 0x7f, 0x0a, 0xf3, 0x41, 0x0f, 0x7f, 0x10, 0xc3]);
                std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
                let mut context: CONTEXT = std::mem::zeroed();
                context.Rip = page as u64 + 16;
                assert_eq!(emulate(&mut context), CONTINUE_EXECUTION);
                assert_eq!(context.Rip, page as u64 + 22);
                if patches_sse4a() {
                    assert_eq!(*((page + 16) as *const u8), 0xe9, "a jump");
                    let (mut x0, mut x1, mut x2) = (a, b, c);
                    let run: extern "system" fn(*mut [u64; 2], *mut [u64; 2], *mut [u64; 2]) = std::mem::transmute(page);
                    run(&mut x0, &mut x1, &mut x2);
                    assert_eq!([x0, x1, x2], want, "{insn:02x?}");
                }
                VirtualFree(page as *mut _, 0, MEM_RELEASE);
            }
        }
        let insertq = ConsoleOnly::Insertq { dst: 0, src: 1, reg: true, len: 0, idx: 0 };
        assert!(sse4a_stub(0x1000, 4, insertq, 0x2000).is_none(), "the register form is not replaced");
        assert!(jump(0x1000, 0x9000_0000_0000).is_none(), "out of reach");
    }

    #[test]
    fn clzero_loops_far_apart_are_each_replaced() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_TOP_DOWN: u32 = 0x0010_0000;
        if !std::is_x86_feature_detected!("cmpxchg16b") {
            return;
        }
        let mut code = vec![0x48, 0x89, 0xc8];
        code.resize(16, 0x90);
        code.extend([0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x72, 0xf4, 0xc3]);
        unsafe {
            let low = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            let high = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE | MEM_TOP_DOWN, PAGE_EXECUTE_READWRITE) as usize;
            assert!(low != 0 && high != 0);
            assert!(high.abs_diff(low) > 1 << 32, "{low:#x} and {high:#x} are within reach of each other");
            for page in [high, low] {
                std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
                assert!(patch_clzero(page + 16, &code[16..28]), "the loop at {:#x}", page + 16);
                assert_eq!(*((page + 16) as *const u8), 0xe9, "a jump at {:#x}", page + 16);
                let mut block = vec![0xaau8; 64 * 4];
                let base = block.as_mut_ptr() as usize;
                let first = base.next_multiple_of(64);
                let run: extern "system" fn(usize, usize) -> usize = std::mem::transmute(page);
                assert_eq!(run(first, first + 128), first + 128);
                let at = first - base;
                assert!(block[at..at + 128].iter().all(|&b| b == 0));
                assert!(block[..at].iter().chain(&block[at + 128..]).all(|&b| b == 0xaa));
            }
            VirtualFree(low as *mut _, 0, MEM_RELEASE);
            VirtualFree(high as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn a_loop_the_stub_cannot_take_reserves_no_room() {
        let code = [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xc0, 0x72, 0xf4];
        assert_eq!(decode::decode(&code), Some((ConsoleOnly::ClzeroLoop { end_reg: 0 }, 12)));
        let page = [0u8; 64];
        let at = (page.as_ptr() as usize).next_multiple_of(16);
        let regions = || STUBS.lock().unwrap_or_else(|e| e.into_inner()).len();
        let before = regions();
        for _ in 0..50 {
            assert!(!unsafe { patch_clzero(at, &code) });
        }
        let more = regions() - before;
        assert!(more < 10, "{more} regions reserved for a loop that was not replaced");
    }
}
