mod decode;

use crate::watch::Beside;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

pub(crate) static DONE: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

fn add(what: usize) {
    DONE[what].fetch_add(1, Relaxed);
}

fn copies_on() -> bool {
    #[cfg(test)]
    if ON_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("LEILA_COPY_BESIDE")
}

fn stores_on() -> bool {
    #[cfg(test)]
    if ON_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("LEILA_STORE_BESIDE")
}

#[cfg(test)]
thread_local! {
    pub(crate) static ON_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static REAL: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

type Copy = unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8;
type Set = unsafe extern "system-unwind" fn(*mut u8, i32, usize) -> *mut u8;

pub fn import(name: &str, address: usize) -> usize {
    let (which, ours) = match name {
        "memcpy" => (0, copy as *const () as usize),
        "memmove" => (1, shift as *const () as usize),
        "memset" => (2, set as *const () as usize),
        _ => return address,
    };
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    let on = crate::ab::bit("LEILA_COPY_BESIDE").is_some() || copies_on();
    #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
    let on = copies_on();
    if !on {
        return address;
    }
    REAL[which].store(address, Relaxed);
    ours
}

#[cfg(test)]
pub(crate) fn copy_for_test(real: usize) -> usize {
    REAL[0].store(real, Relaxed);
    copy as *const () as usize
}

pub(crate) const MOST: u32 = 32;
const A_STORE: u32 = 8;

unsafe extern "system-unwind" fn copy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
    unsafe { copied(to, from, n, REAL[0].load(Relaxed)) }
}

unsafe extern "system-unwind" fn shift(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
    unsafe { copied(to, from, n, REAL[1].load(Relaxed)) }
}

#[inline]
unsafe fn copied(to: *mut u8, from: *const u8, n: usize, real: usize) -> *mut u8 {
    let real: Copy = unsafe { std::mem::transmute(real) };
    if n == 0 || !crate::watch::guards_any(to as usize, n) || !copies_on() || overlap(to as usize, from as usize, n) {
        return unsafe { real(to, from, n) };
    }
    let same = |at: usize, offset: usize, len: usize| {
        unsafe { std::slice::from_raw_parts(at as *const u8, len) == std::slice::from_raw_parts(from.add(offset), len) }
    };
    in_pieces(to as usize, n, same, |at, offset, len| {
        unsafe { real(at as *mut u8, from.add(offset), len) };
    });
    to
}

unsafe extern "system-unwind" fn set(to: *mut u8, byte: i32, n: usize) -> *mut u8 {
    let real: Set = unsafe { std::mem::transmute(REAL[2].load(Relaxed)) };
    if n == 0 || !crate::watch::guards_any(to as usize, n) || !copies_on() {
        return unsafe { real(to, byte, n) };
    }
    let same = |at: usize, _: usize, len: usize| {
        unsafe { std::slice::from_raw_parts(at as *const u8, len) }.iter().all(|&there| there == byte as u8)
    };
    in_pieces(to as usize, n, same, |at, _, len| {
        unsafe { real(at as *mut u8, byte, len) };
    });
    to
}

pub(crate) unsafe fn put(to: *mut u8, from: *const u8, n: usize) {
    unsafe {
        let there = || std::slice::from_raw_parts(to.cast_const(), n) == std::slice::from_raw_parts(from, n);
        if crate::toggled!("LEILA_SAME_RECORDS") && there() {
            add(8);
            return;
        }
        if n == 0 || !copies_on() || !crate::watch::guards_any(to as usize, n) || overlap(to as usize, from as usize, n) {
            std::ptr::copy(from, to, n);
            return;
        }
        in_pieces(to as usize, n, |_, _, _| false, |at, offset, len| std::ptr::copy_nonoverlapping(from.add(offset), at as *mut u8, len));
    }
}

fn overlap(to: usize, from: usize, n: usize) -> bool {
    const BLOCK: usize = crate::watch::PAGE;
    let (first, last) = (to / BLOCK * BLOCK, to.saturating_add(n).next_multiple_of(BLOCK));
    from < last && first < from.saturating_add(n)
}

fn in_pieces(to: usize, n: usize, same: impl Fn(usize, usize, usize) -> bool, put: impl Fn(usize, usize, usize)) {
    const BLOCK: usize = crate::watch::PAGE;
    add(0);
    let mut offset = 0;
    while offset < n {
        let at = to + offset;
        let len = (BLOCK - at % BLOCK).min(n - offset);
        if crate::watch::guards_any(at, len) {
            if same(at, offset, len) {
                add(7);
                offset += len;
                continue;
            }
            match crate::watch::put_beside(at / BLOCK, 1, |delta| put(at.wrapping_add(delta), offset, len)) {
                Beside::Done => {
                    add(1);
                    offset += len;
                    continue;
                }
                _ => crate::watch::opened_for_writing(at),
            }
            add(2);
        }
        put(at, offset, len);
        offset += len;
    }
}

static SITES: [AtomicU64; 1 << 10] = [const { AtomicU64::new(0) }; 1 << 10];

fn site(rip: usize) -> &'static AtomicU64 {
    &SITES[(rip as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) as usize >> 54 & 1023]
}

fn sparse(counts: u64) -> bool {
    let (done, full) = (counts & 0xffff_ffff, counts >> 32);
    full < 4 || full * 12 < done
}

static LEARNED: [(AtomicUsize, AtomicU64); 1 << 9] = [const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 1 << 9];

fn learn(rip: usize, same: bool, can_look: bool) {
    let slot = &LEARNED[(rip as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) as usize >> 55 & 511];
    let there = slot.0.compare_exchange(0, rip, Relaxed, Relaxed).unwrap_or_else(|there| there);
    if there != 0 && there != rip {
        return;
    }
    let counts = slot.1.fetch_add(if same { 1 } else { 1 << 32 }, Relaxed);
    let (stayed, changed) = (counts & 0xffff_ffff, counts >> 32);
    if !same || !can_look || stayed != 256 || changed * 4 > stayed {
        return;
    }
    let Some(file) = std::env::var_os("LEILA_WRITE_SITES").filter(|f| f != "auto") else {
        return;
    };
    std::thread::spawn(move || {
        let Some((image, offset)) = place(rip) else {
            return;
        };
        use std::io::Write;
        let line = format!("{image} {offset:x}\n");
        let known = std::fs::read_to_string(&file).unwrap_or_default();
        if known.lines().any(|l| l.starts_with(line.trim_end())) {
            return;
        }
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).create(true).open(&file) {
            let _ = file.write_all(line.as_bytes());
        }
        tracing::info!(image, offset = format_args!("{offset:#x}"), stayed, changed, "a write of the title's that mostly changes nothing, noted");
    });
}

pub(crate) fn place(address: usize) -> Option<(String, usize)> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
    };
    const FLAGS: u32 = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let mut module = std::ptr::null_mut();
    let mut name = [0u16; 1024];
    let n = unsafe {
        if GetModuleHandleExW(FLAGS, address as *const u16, &mut module) == 0 {
            return None;
        }
        GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32)
    } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    let file = path.rsplit(['\\', '/']).next()?.to_owned();
    (!file.is_empty()).then(|| (file, address - module as usize))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn busiest() -> String {
    let mut all: Vec<(u64, u64, usize)> = LEARNED
        .iter()
        .map(|(rip, counts)| (counts.load(Relaxed), rip.load(Relaxed)))
        .filter(|s| s.1 != 0)
        .map(|(counts, rip)| (counts & 0xffff_ffff, counts >> 32, rip))
        .collect();
    all.sort_unstable_by_key(|s| std::cmp::Reverse(s.0 + s.1));
    let of = |&(stayed, changed, rip): &(u64, u64, usize)| {
        let (image, offset) = place(rip).unwrap_or_default();
        format!("{}+{offset:x} {stayed}/{changed}", image.chars().skip(14).take(4).collect::<String>())
    };
    all.iter().take(16).map(of).collect::<Vec<_>>().join(", ")
}

pub(crate) fn store(context: &mut windows_sys::Win32::System::Diagnostics::Debug::CONTEXT, at: usize) -> bool {
    if !stores_on() {
        return false;
    }
    let rip = context.Rip as usize;
    let site = site(rip);
    let counts = site.load(Relaxed);
    let mut code = [0u8; 15];
    let left = 4096 - rip % 4096;
    let there = crate::host::read_into(rip as *const u8, &mut code) || {
        let n = left.min(15);
        n < 15 && crate::host::read_into(rip as *const u8, &mut code[..n])
    };
    let Some(store) = there.then(|| decode::store(&code, context)).flatten() else {
        add(4);
        return false;
    };
    const BLOCK: usize = crate::watch::PAGE;
    let end = store.at.wrapping_add(store.size);
    if !(store.at..end).contains(&at) || store.at / BLOCK != (end - 1) / BLOCK {
        add(4);
        return false;
    }
    if let Some((same, flags)) = unsafe { store.same(context) } {
        learn(rip, same, store.can_look(&code));
        if same && crate::watch::nothing_put(store.at / BLOCK) {
            context.EFlags = flags;
            context.Rip += store.len as u64;
            add(6);
            return true;
        }
    }
    if !sparse(counts) {
        if site.fetch_add(1 << 32, Relaxed) >> 32 > 4096 {
            site.store(0, Relaxed);
        }
        return false;
    }
    let mut done = false;
    let put = crate::watch::put_beside(store.at / BLOCK, A_STORE, |delta| {
        done = unsafe { store.run(context, store.at.wrapping_add(delta)) };
    });
    if put != Beside::Done {
        if put == Beside::Full {
            site.fetch_add(1 << 32, Relaxed);
            add(5);
        }
        return false;
    }
    if !done {
        add(4);
        return false;
    }
    context.Rip += store.len as u64;
    site.fetch_add(1, Relaxed);
    add(3);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Stored, rip, at / BLOCK, 0);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_that_fill_blocks_are_told_from_others() {
        assert!(sparse(0) && sparse(1000) && sparse(3 << 32));
        assert!(!sparse(4 << 32 | 16) && sparse(4 << 32 | 60));
    }

    #[test]
    fn copies_that_meet_are_left_to_the_runtime() {
        const B: usize = crate::watch::PAGE;
        assert!(overlap(10 * B + 5, 10 * B + 900, 8), "in one block");
        assert!(!overlap(10 * B + 5, 12 * B, 8) && !overlap(10 * B, 9 * B, B));
        assert!(overlap(10 * B, 9 * B, B + 1));
    }
}
