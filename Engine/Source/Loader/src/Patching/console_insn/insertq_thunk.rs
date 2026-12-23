const SWITCH: &str = "LEILA_PATCH_INSERTQ";

const SLOT: usize = 128;

const SITES: usize = 64;

const PROLOG: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0xF0];
const EPILOG: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0x10];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    bytes: Vec<u8>,
    ret: usize,
    unwind: usize,
    unwind_ret: usize,
    functions: usize,
}

fn layout(dst: usize, src: usize, len: u8, index: u8) -> Option<Layout> {
    let len = match len & 63 {
        0 => 64u32,
        n => u32::from(n),
    };
    let index = u32::from(index & 63);
    if dst > 15 || src > 15 || len + index > 64 {
        return None;
    }
    let scratch = (0..16u8).find(|&r| usize::from(r) != dst && usize::from(r) != src)?;
    let (d, s, from) = (dst as u8, scratch, src as u8);
    let sse = |code: &mut Vec<u8>, prefix: u8, op: u8, reg: u8, rm: u8, mode: u8| {
        code.push(prefix);
        let rex = 0x40 | (reg >> 3) << 2 | rm >> 3;
        if rex != 0x40 {
            code.push(rex);
        }
        code.extend_from_slice(&[0x0F, op, mode | (reg & 7) << 3 | (rm & 7)]);
    };
    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&PROLOG);
    sse(&mut code, 0xF3, 0x7F, s, 4, 0x00);
    code.push(0x24);
    sse(&mut code, 0x66, 0x6F, s, from, 0xC0);
    sse(&mut code, 0x66, 0x73, 6, s, 0xC0);
    code.push((64 - len) as u8);
    sse(&mut code, 0x66, 0x73, 2, s, 0xC0);
    code.push((64 - len - index) as u8);
    sse(&mut code, 0xF3, 0x7E, s, s, 0xC0);
    sse(&mut code, 0x66, 0xDB, d, 5, 0x00);
    let keep_disp = code.len();
    code.extend_from_slice(&[0; 4]);
    sse(&mut code, 0x66, 0xEB, d, s, 0xC0);
    sse(&mut code, 0xF3, 0x6F, s, 4, 0x00);
    code.push(0x24);
    code.extend_from_slice(&EPILOG);
    let ret = code.len();
    code.push(0xC3);
    code.resize(code.len().next_multiple_of(16), 0xCC);
    let keep = code.len();
    let field = if len == 64 {
        u64::MAX
    } else {
        ((1u64 << len) - 1) << index
    };
    code.extend_from_slice(&(!field).to_le_bytes());
    code.extend_from_slice(&0u64.to_le_bytes());
    let disp = (keep - (keep_disp + 4)) as i32;
    code[keep_disp..keep_disp + 4].copy_from_slice(&disp.to_le_bytes());
    let unwind = code.len();
    code.extend_from_slice(&[
        0x01,
        PROLOG.len() as u8,
        1,
        0,
        PROLOG.len() as u8,
        0x12,
        0,
        0,
    ]);
    let unwind_ret = code.len();
    code.extend_from_slice(&[0x01, 0, 0, 0]);
    let functions = code.len();
    (functions + 2 * 12 <= SLOT).then_some(Layout {
        bytes: code,
        ret,
        unwind,
        unwind_ret,
        functions,
    })
}

fn site_bytes(rel: i32, n: usize) -> Option<[u8; 8]> {
    let mut new = [0u8; 8];
    new[0] = 0xE8;
    new[1..5].copy_from_slice(&rel.to_le_bytes());
    match n {
        6 => new[5] = 0x90,
        7 => new[5..7].copy_from_slice(&[0x66, 0x90]),
        _ => return None,
    }
    Some(new)
}

fn span(at: u64, n: usize) -> Option<(u64, usize)> {
    [8usize, 16].into_iter().find_map(|width| {
        let start = at & !(width as u64 - 1);
        (at + n as u64 <= start + width as u64).then_some((start, width))
    })
}

#[cfg(windows)]
pub(super) use host::{configure, patch, resumes};

#[cfg(windows)]
mod host {
    use super::{Layout, SITES, SLOT, SWITCH, layout, site_bytes, span};
    use std::sync::atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        FlushInstructionCache, IMAGE_RUNTIME_FUNCTION_ENTRY, IMAGE_RUNTIME_FUNCTION_ENTRY_0,
        RtlAddFunctionTable,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_IMAGE, MEM_RELEASE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, VirtualFree, VirtualProtect, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    pub(super) struct Pool {
        pub(super) page: AtomicU64,
        pub(super) used: AtomicU64,
    }

    impl Pool {
        pub(super) const fn new() -> Self {
            Self {
                page: AtomicU64::new(0),
                used: AtomicU64::new(0),
            }
        }

        pub(super) unsafe fn place(&self, at: u64, slot: &Layout) -> Result<u64, &'static str> {
            let reach = |page: u64| page.abs_diff(at) < (1u64 << 31) - 4096;
            let mut page = self.page.load(Relaxed);
            let mut used = self.used.load(Relaxed) as usize;
            let fresh_page = page == 0 || !reach(page) || used + SLOT > 4096;
            if fresh_page {
                let fresh = crate::tls::near_block(at as usize & !0xFFFF, 0x1_0000, 4096)
                    .map_err(|_| "no free page near it")?;
                page = fresh as u64;
                used = 0;
            }
            let thunk = page + used as u64;
            let rva = |offset: usize| (thunk - page) as u32 + offset as u32;
            let entry = |begin: usize, end: usize, unwind: usize| IMAGE_RUNTIME_FUNCTION_ENTRY {
                BeginAddress: rva(begin),
                EndAddress: rva(end),
                Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                    UnwindInfoAddress: rva(unwind),
                },
            };
            let table = [
                entry(0, slot.ret, slot.unwind),
                entry(slot.ret, slot.ret + 1, slot.unwind_ret),
            ];
            let functions = (thunk + slot.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY;
            let mut was = 0;
            unsafe {
                if !fresh_page
                    && VirtualProtect(page as _, 4096, PAGE_EXECUTE_READWRITE, &mut was) == 0
                {
                    return Err("its thunk page cannot be written");
                }
                std::ptr::copy_nonoverlapping(
                    slot.bytes.as_ptr(),
                    thunk as *mut u8,
                    slot.bytes.len(),
                );
                std::ptr::copy_nonoverlapping(table.as_ptr(), functions, 2);
                if VirtualProtect(page as _, 4096, PAGE_EXECUTE_READ, &mut was) == 0 && fresh_page {
                    VirtualFree(page as _, 0, MEM_RELEASE);
                    return Err("its thunk page cannot be made executable");
                }
                FlushInstructionCache(GetCurrentProcess(), thunk as _, SLOT);
            }
            if fresh_page {
                self.page.store(page, Relaxed);
            }
            self.used.store((used + SLOT) as u64, Relaxed);
            if !unsafe { RtlAddFunctionTable(functions, 2, page) } {
                return Err("its unwind data was refused");
            }
            Ok(thunk)
        }
    }

    pub(super) struct State<'a> {
        pub(super) pool: &'a Pool,
        pub(super) tried: &'a [AtomicU64],
    }

    static ON: AtomicBool = AtomicBool::new(false);
    static TRIED: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    static POOL: Pool = Pool::new();

    pub(in super::super) fn configure() {
        let on = std::env::var_os(SWITCH).is_none() || leila_core::switch::on(SWITCH);
        ON.store(on, Relaxed);
    }

    pub(super) fn tried_in(table: &[AtomicU64], at: u64) -> Option<bool> {
        if at == 0 {
            return None;
        }
        table
            .iter()
            .map(|s| s.load(Acquire))
            .find(|&v| v != 0 && v >> 1 == at)
            .map(|v| v & 1 == 1)
    }

    pub(super) fn has_free_slot_in(table: &[AtomicU64]) -> bool {
        table.iter().any(|s| s.load(Acquire) == 0)
    }

    pub(super) fn remember_in(table: &[AtomicU64], at: u64, patched: bool) -> bool {
        if at == 0 {
            return false;
        }
        let value = at << 1 | u64::from(patched);
        let mut free: Option<&AtomicU64> = None;
        for slot in table {
            let cur = slot.load(Acquire);
            if cur == 0 {
                if free.is_none() {
                    free = Some(slot);
                }
            } else if cur >> 1 == at {
                slot.store(value, Release);
                return true;
            }
        }
        let Some(slot) = free else {
            return false;
        };
        slot.store(value, Release);
        true
    }

    pub(super) fn forget_patch_in(table: &[AtomicU64], at: u64) {
        if at == 0 {
            return;
        }
        for s in table {
            let _ = s.compare_exchange(at << 1 | 1, at << 1, Release, Relaxed);
        }
    }

    pub(in super::super) fn resumes(at: u64) -> bool {
        ON.load(Relaxed) && tried_in(&TRIED, at) == Some(true)
    }

    pub(in super::super) unsafe fn patch(
        at: u64,
        next: u64,
        dst: usize,
        src: usize,
        len: u8,
        index: u8,
    ) {
        if !ON.load(Relaxed) || tried_in(&TRIED, at).is_some() || !has_free_slot_in(&TRIED) {
            return;
        }
        if super::super::REPLACING.swap(true, Acquire) {
            return;
        }
        if tried_in(&TRIED, at).is_none() && has_free_slot_in(&TRIED) {
            let state = State {
                pool: &POOL,
                tried: &TRIED,
            };
            match unsafe { replace_with(&state, at, next, dst, src, len, index) } {
                Ok(()) => tracing::debug!(
                    at = format_args!("{at:#x}"),
                    "console instruction: insertq calls a native thunk"
                ),
                Err(why) => {
                    remember_in(&TRIED, at, false);
                    tracing::debug!(
                        at = format_args!("{at:#x}"),
                        "console instruction: insertq left to emulation: {why}"
                    );
                }
            }
        }
        super::super::REPLACING.store(false, Release);
    }

    pub(super) unsafe fn replace_with(
        state: &State<'_>,
        at: u64,
        next: u64,
        dst: usize,
        src: usize,
        len: u8,
        index: u8,
    ) -> Result<(), &'static str> {
        let n = next.wrapping_sub(at) as usize;
        if !matches!(n, 6 | 7) {
            return Err("not 6 or 7 bytes");
        }
        let (start, width) = span(at, n).ok_or("its bytes cross a 16-byte boundary")?;
        if width == 16 && !std::arch::is_x86_feature_detected!("cmpxchg16b") {
            return Err("no 16-byte compare-exchange");
        }
        if !in_image_code(at) {
            return Err("not code of a mapped image");
        }
        let slot = layout(dst, src, len, index).ok_or("a field past bit 63")?;
        if !has_free_slot_in(state.tried) {
            return Err("no slot left to remember it");
        }
        let thunk = unsafe { state.pool.place(at, &slot) }?;
        let rel =
            i32::try_from(thunk as i64 - (at as i64 + 5)).map_err(|_| "its thunk out of reach")?;
        let new = site_bytes(rel, n).ok_or("not 6 or 7 bytes")?;
        let mut old = [0u8; 8];
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, old.as_mut_ptr(), n) };
        if !remember_in(state.tried, at, true) {
            return Err("no slot left to remember it");
        }
        let written =
            unsafe { exchange(start, width, (at - start) as usize, &old[..n], &new[..n]) };
        if written.is_err() {
            forget_patch_in(state.tried, at);
        }
        written
    }

    fn in_image_code(at: u64) -> bool {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let got = unsafe {
            VirtualQuery(
                at as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        got != 0
            && info.Type == MEM_IMAGE
            && matches!(
                info.Protect & 0xFF,
                PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
            )
    }

    unsafe fn exchange(
        start: u64,
        width: usize,
        offset: usize,
        old: &[u8],
        new: &[u8],
    ) -> Result<(), &'static str> {
        use std::sync::atomic::Ordering::SeqCst;
        let word = start as *mut u8;
        let mut was = 0;
        if unsafe { VirtualProtect(word.cast(), width, PAGE_EXECUTE_READWRITE, &mut was) } == 0 {
            return Err("its protection cannot be changed");
        }
        let swap = |now: u128, next: u128| -> u128 {
            if width == 8 {
                let cell = unsafe { AtomicU64::from_ptr(word.cast()) };
                u128::from(
                    cell.compare_exchange(now as u64, next as u64, SeqCst, SeqCst)
                        .unwrap_or_else(|v| v),
                )
            } else {
                unsafe { std::arch::x86_64::cmpxchg16b(word.cast(), now, next, SeqCst, SeqCst) }
            }
        };
        let now = swap(0, 0);
        let mut bytes = now.to_le_bytes();
        let result = if bytes[offset..offset + old.len()] != *old {
            Err("its bytes are not the instruction's")
        } else {
            bytes[offset..offset + new.len()].copy_from_slice(new);
            if swap(now, u128::from_le_bytes(bytes)) == now {
                Ok(())
            } else {
                Err("its bytes changed meanwhile")
            }
        };
        unsafe {
            VirtualProtect(word.cast(), width, was, &mut was);
            FlushInstructionCache(GetCurrentProcess(), word.cast(), width);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{EPILOG, PROLOG, SLOT, layout, site_bytes, span};

    #[test]
    fn a_site_becomes_a_call_and_a_nop_of_its_length() {
        assert_eq!(
            site_bytes(0x1234, 6),
            Some([0xE8, 0x34, 0x12, 0, 0, 0x90, 0, 0])
        );
        assert_eq!(
            site_bytes(-5, 7),
            Some([0xE8, 0xFB, 0xFF, 0xFF, 0xFF, 0x66, 0x90, 0])
        );
        assert_eq!(site_bytes(0, 5), None);
        assert_eq!(site_bytes(0, 8), None);
    }

    #[test]
    fn a_span_holds_the_site_or_there_is_none() {
        assert_eq!(span(0x1000, 7), Some((0x1000, 8)));
        assert_eq!(span(0x1003, 6), Some((0x1000, 16)));
        assert_eq!(span(0x1006, 6), Some((0x1000, 16)));
        assert_eq!(span(0x100A, 6), Some((0x1008, 8)));
        assert_eq!(span(0x100B, 6), None);
    }

    #[test]
    fn fields_past_bit_63_are_left_to_emulation() {
        assert!(layout(1, 2, 16, 56).is_none());
        assert!(layout(1, 2, 0, 1).is_none());
        assert!(layout(1, 2, 0, 0).is_some());
        assert!(layout(16, 2, 8, 0).is_none());
    }

    #[test]
    fn the_unwind_data_matches_the_prolog() {
        for (dst, src) in [(1, 2), (9, 14), (0, 0)] {
            let slot = layout(dst, src, 8, 0).expect("a thunk");
            assert_eq!(slot.bytes[..5], PROLOG);
            assert_eq!(slot.bytes[slot.ret], 0xC3);
            assert_eq!(slot.bytes[slot.ret - 5..slot.ret], EPILOG);
            assert_eq!(
                slot.bytes[slot.unwind..slot.unwind + 8],
                [0x01, 5, 1, 0, 5, 0x12, 0, 0]
            );
            assert_eq!(
                slot.bytes[slot.unwind_ret..slot.unwind_ret + 4],
                [0x01, 0, 0, 0]
            );
            assert_eq!(
                (slot.unwind % 4, slot.unwind_ret % 4, slot.functions % 4),
                (0, 0, 0)
            );
            assert!(slot.functions + 24 <= SLOT);
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn thunks_do_what_the_emulator_does_and_keep_everything_else() {
        use std::arch::x86_64::__m128i;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let fields = [
            (8u8, 0u8),
            (0x18, 0),
            (0x10, 0x10),
            (0x10, 0x30),
            (8, 8),
            (8, 0x10),
            (8, 0x18),
            (0, 0),
            (1, 63),
            (63, 1),
        ];
        let pairs = [
            (1usize, 2usize),
            (0, 0),
            (9, 7),
            (14, 13),
            (0, 1),
            (8, 12),
            (5, 5),
            (15, 0),
        ];
        let (d0, s0) = (0x0123_4567_89AB_CDEFu64, 0xFEDC_BA98_7654_3210u64);
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());
        let m = |v: [u64; 2]| -> __m128i {
            unsafe { std::mem::transmute(v) }
        };
        let back = |v: __m128i| -> [u64; 2] {
            unsafe { std::mem::transmute(v) }
        };
        for &(len, index) in &fields {
            for &(dst, src) in &pairs {
                let slot = layout(dst, src, len, index).expect("a thunk");
                unsafe {
                    std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page, slot.bytes.len())
                };
                let mut regs = [[0u64; 2]; 16];
                for (r, v) in regs.iter_mut().enumerate() {
                    *v = [0x0101_0101_0101_0101 * (r as u64 + 1), !(r as u64)];
                }
                regs[src] = [s0, 0x7777];
                if dst != src {
                    regs[dst] = [d0, 0x5555];
                }
                let want = super::super::insertq(regs[dst][0], regs[src][0], len, index);
                let mut x = regs.map(m);
                let (flags_in, flags_out, rsp_in, rsp_out): (u64, u64, u64, u64);
                unsafe {
                    std::arch::asm!(
                        "stc",
                        "pushfq", "pop {fi}",
                        "mov {ri}, rsp",
                        "call {thunk}",
                        "mov {ro}, rsp",
                        "pushfq", "pop {fo}",
                        thunk = in(reg) page,
                        fi = out(reg) flags_in, fo = out(reg) flags_out,
                        ri = out(reg) rsp_in, ro = out(reg) rsp_out,
                        inout("xmm0") x[0], inout("xmm1") x[1], inout("xmm2") x[2], inout("xmm3") x[3],
                        inout("xmm4") x[4], inout("xmm5") x[5], inout("xmm6") x[6], inout("xmm7") x[7],
                        inout("xmm8") x[8], inout("xmm9") x[9], inout("xmm10") x[10], inout("xmm11") x[11],
                        inout("xmm12") x[12], inout("xmm13") x[13], inout("xmm14") x[14], inout("xmm15") x[15],
                    );
                }
                for (r, v) in x.into_iter().map(back).enumerate() {
                    let expected = if r == dst { [want, 0] } else { regs[r] };
                    assert_eq!(
                        v, expected,
                        "xmm{r} after insertq xmm{dst}, xmm{src}, {len}, {index}"
                    );
                }
                assert_eq!(flags_out, flags_in, "flags");
                assert_eq!(rsp_out, rsp_in, "stack pointer");
            }
        }
        unsafe { VirtualFree(page as _, 0, MEM_RELEASE) };
    }

    #[cfg(windows)]
    #[test]
    fn tried_table_updates_in_place_and_stops_at_capacity() {
        use super::host::{forget_patch_in, has_free_slot_in, remember_in, tried_in};
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        let table = [const { AtomicU64::new(0) }; 4];
        let count_used = || table.iter().filter(|s| s.load(Relaxed) != 0).count();

        assert_eq!(tried_in(&table, 0), None);
        assert!(!remember_in(&table, 0, true));
        assert_eq!(count_used(), 0);

        let addr1 = 0x1_4000_1000u64;
        assert!(remember_in(&table, addr1, true));
        assert_eq!(tried_in(&table, addr1), Some(true));
        assert_eq!(count_used(), 1);

        forget_patch_in(&table, addr1);
        assert_eq!(tried_in(&table, addr1), Some(false));
        assert_eq!(count_used(), 1);

        assert!(remember_in(&table, addr1, false));
        assert_eq!(tried_in(&table, addr1), Some(false));
        assert_eq!(count_used(), 1);

        for addr in [0x1_4000_2000u64, 0x1_4000_3000, 0x1_4000_4000] {
            assert!(has_free_slot_in(&table));
            assert!(remember_in(&table, addr, true));
        }
        assert!(!has_free_slot_in(&table));
        assert_eq!(count_used(), 4);
        assert!(!remember_in(&table, 0x1_4000_5000, true));
        assert_eq!(tried_in(&table, 0x1_4000_5000), None);
        assert!(remember_in(&table, 0x1_4000_2000, false));
        assert_eq!(tried_in(&table, 0x1_4000_2000), Some(false));
    }

    #[cfg(windows)]
    #[test]
    fn replace_rejects_full_table_and_bad_length_before_placing() {
        use super::host::{Pool, State, remember_in, replace_with};
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        fn anchor() {}
        let at = (anchor as *const () as usize as u64) & !0xF;

        let pool = Pool::new();
        let empty = [const { AtomicU64::new(0) }; 2];
        let state = State {
            pool: &pool,
            tried: &empty,
        };
        let err = unsafe { replace_with(&state, at, at + 8, 1, 2, 8, 0) }.unwrap_err();
        assert_eq!(err, "not 6 or 7 bytes");
        assert_eq!(pool.page.load(Relaxed), 0);
        assert_eq!(pool.used.load(Relaxed), 0);

        let full = [const { AtomicU64::new(0) }; 2];
        assert!(remember_in(&full, 0x1_4000_1000, true));
        assert!(remember_in(&full, 0x1_4000_2000, true));
        let full_state = State {
            pool: &pool,
            tried: &full,
        };
        let err = unsafe { replace_with(&full_state, at, at + 6, 1, 2, 8, 0) }.unwrap_err();
        assert_eq!(err, "no slot left to remember it");
        assert_eq!(pool.page.load(Relaxed), 0);
        assert_eq!(pool.used.load(Relaxed), 0);
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn placing_more_thunks_keeps_existing_thunks_executable_concurrently() {
        use super::host::Pool;
        use std::arch::x86_64::__m128i;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use windows_sys::Win32::System::Diagnostics::Debug::{
            IMAGE_RUNTIME_FUNCTION_ENTRY, RtlDeleteFunctionTable,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, VirtualFree, VirtualQuery,
        };

        let protect_of = |addr: u64| -> u32 {
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            let got = unsafe {
                VirtualQuery(
                    addr as *const _,
                    &mut info,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            assert_ne!(got, 0);
            info.Protect
        };

        let anchor = placing_more_thunks_keeps_existing_thunks_executable_concurrently
            as *const () as usize as u64;
        let pool = Pool::new();
        let slot0 = layout(1, 2, 8, 0x18).expect("slot0");
        let thunk0 = unsafe { pool.place(anchor, &slot0) }.expect("first thunk");
        let page0 = pool.page.load(Ordering::Relaxed);
        assert_eq!(thunk0, page0);
        assert_eq!(protect_of(page0), PAGE_EXECUTE_READ);

        let mut registered = vec![(thunk0 + slot0.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY];

        let stop = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicU64::new(0));
        let worker_stop = Arc::clone(&stop);
        let worker_calls = Arc::clone(&calls);

        let worker = std::thread::spawn(move || {
            let d0 = 0x0123_4567_89AB_CDEFu64;
            let s0 = 0xFEDC_BA98_7654_3210u64;
            let want = super::super::insertq(d0, s0, 8, 0x18);
            while !worker_stop.load(Ordering::Acquire) {
                let mut x1: __m128i = unsafe { std::mem::transmute([d0, 0x5555u64]) };
                let x2: __m128i = unsafe { std::mem::transmute([s0, 0x7777u64]) };
                unsafe {
                    std::arch::asm!(
                        "call {thunk}",
                        thunk = in(reg) thunk0,
                        inout("xmm1") x1,
                        in("xmm2") x2,
                    );
                }
                let got: [u64; 2] = unsafe { std::mem::transmute(x1) };
                assert_eq!(got, [want, 0]);
                worker_calls.fetch_add(1, Ordering::Relaxed);
            }
        });

        while calls.load(Ordering::Relaxed) < 1_000 {
            std::thread::yield_now();
        }

        for i in 1..(4096 / SLOT) {
            let before = calls.load(Ordering::Relaxed);
            let slot = layout(1, 2, 8, ((i % 7) * 8) as u8).expect("slot");
            let thunk = unsafe { pool.place(anchor, &slot) }.expect("reuse thunk page");
            assert_eq!(thunk, page0 + (i * SLOT) as u64);
            assert_eq!(pool.page.load(Ordering::Relaxed), page0);
            assert_eq!(pool.used.load(Ordering::Relaxed), ((i + 1) * SLOT) as u64);
            assert_eq!(protect_of(page0), PAGE_EXECUTE_READ);
            registered.push((thunk + slot.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY);
            while calls.load(Ordering::Relaxed) == before {
                std::thread::yield_now();
            }
        }

        let slot_next = layout(1, 2, 16, 0).expect("rollover slot");
        let thunk_next = unsafe { pool.place(anchor, &slot_next) }.expect("second thunk page");
        let page1 = pool.page.load(Ordering::Relaxed);
        assert_ne!(page1, page0);
        assert_eq!(thunk_next, page1);
        assert_eq!(pool.used.load(Ordering::Relaxed), SLOT as u64);
        assert_eq!(protect_of(page1), PAGE_EXECUTE_READ);
        registered.push((thunk_next + slot_next.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY);

        stop.store(true, Ordering::Release);
        worker.join().expect("worker executed thunk0 without fault");
        assert!(calls.load(Ordering::Relaxed) >= 1_000);

        unsafe {
            for table in registered {
                RtlDeleteFunctionTable(table);
            }
            VirtualFree(page0 as _, 0, MEM_RELEASE);
            VirtualFree(page1 as _, 0, MEM_RELEASE);
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    #[ignore = "a measurement, not a check"]
    fn insertq_cost_emulated_and_as_a_thunk() {
        use std::time::Instant;
        use windows_sys::Win32::Foundation::EXCEPTION_ILLEGAL_INSTRUCTION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
            unsafe {
                if (*(*info).ExceptionRecord).ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
                    return 0;
                }
                super::super::emulate(&mut *(*info).ContextRecord)
            }
        }
        let sse4a = std::arch::x86_64::__cpuid(0x8000_0001).ecx & 1 << 6 != 0;
        if sse4a {
            eprintln!("insertq cost: this host has SSE4a, nothing faults");
            return;
        }
        let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }
            as *mut u8;
        assert!(!page.is_null());
        let site: [u8; 7] = [0xF2, 0x0F, 0x78, 0xCA, 0x08, 0x18, 0xC3];
        let slot = layout(1, 2, 8, 0x18).expect("a thunk");
        unsafe {
            std::ptr::copy_nonoverlapping(site.as_ptr(), page, site.len());
            std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page.add(0x100), slot.bytes.len());
        }
        let run = |target: u64, n: u32| -> f64 {
            let start = Instant::now();
            for _ in 0..n {
                unsafe {
                    std::arch::asm!("call {t}", t = in(reg) target, out("xmm1") _, out("xmm2") _);
                }
            }
            start.elapsed().as_secs_f64() * 1e9 / f64::from(n)
        };
        let veh = unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
        assert!(!veh.is_null());
        let (emulated, thunk) = (page as u64, page as u64 + 0x100);
        run(emulated, 1_000);
        run(thunk, 100_000);
        for round in 1..=5 {
            let e = run(emulated, 20_000);
            let t = run(thunk, 2_000_000);
            eprintln!("insertq cost round {round}: emulated {e:.0} ns, thunk {t:.2} ns, {:.0}x", e / t);
        }
        unsafe {
            RemoveVectoredExceptionHandler(veh);
            VirtualFree(page as _, 0, MEM_RELEASE);
        }
    }
}
