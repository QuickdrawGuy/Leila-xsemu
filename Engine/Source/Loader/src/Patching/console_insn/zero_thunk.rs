const SWITCH: &str = "LEILA_PATCH_CLZERO";
const LOOP: usize = 12;
const SLOT: usize = 128;
const REGISTERS: usize = 16;
const MOST: u32 = 0x1_0000;
const AROUND: usize = 4096;

fn loop_bytes(limit: usize) -> Option<[u8; LOOP]> {
    if limit >= REGISTERS || limit == 0 || limit == 4 {
        return None;
    }
    let (high, low) = ((limit >> 3) as u8, (limit & 7) as u8);
    Some([
        0x0F,
        0x01,
        0xFC,
        0x48,
        0x83,
        0xC0,
        0x40,
        0x48 | high << 2,
        0x39,
        0xC0 | low << 3,
        0x72,
        0xF4,
    ])
}

fn thunk(limit: usize) -> Option<Vec<u8>> {
    let old = loop_bytes(limit)?;
    let (high, low) = ((limit >> 3) as u8, (limit & 7) as u8);
    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&[0xA8, 0x3F, 0x75, 0]);
    let unaligned = code.len();
    code.extend_from_slice(&[0x48 | high, 0x29, 0xC0 | low]);
    code.extend_from_slice(&[0x48 | high, 0x81, 0xF8 | low]);
    code.extend_from_slice(&MOST.to_le_bytes());
    code.extend_from_slice(&[
        0x48 | high << 2 | high << 1,
        0x8D,
        0x04 | low << 3,
        low << 3,
    ]);
    code.extend_from_slice(&[0x77, 0]);
    let long = code.len();
    for i in 0..8u8 {
        code.extend_from_slice(&[0x48, 0xC7, 0x40, i * 8, 0, 0, 0, 0]);
    }
    code.extend_from_slice(&old[3..10]);
    code.extend_from_slice(&[0x72, 0]);
    let again = code.len();
    code[again - 1] = (long as i8 - again as i8) as u8;
    code.push(0xC3);
    let slow = code.len();
    code.extend_from_slice(&old);
    code.push(0xC3);
    code[unaligned - 1] = (slow - unaligned) as u8;
    code[long - 1] = (slow - long) as u8;
    (code.len() <= SLOT).then_some(code)
}

fn first_bytes(limit: usize) -> Option<[[u8; 2]; 2]> {
    let code = thunk(limit)?;
    Some([[code[0], code[1]], [0xEB, code[3] + 2]])
}

fn page_bytes() -> Vec<u8> {
    let mut bytes = vec![0xCC; SLOT * REGISTERS];
    for (limit, slot) in bytes.chunks_exact_mut(SLOT).enumerate() {
        if let Some(code) = thunk(limit) {
            slot[..code.len()].copy_from_slice(&code);
        }
    }
    bytes
}

fn site_bytes(at: u64, thunk: u64) -> Option<[u8; LOOP]> {
    let rel = i32::try_from(thunk as i64 - (at as i64 + 5)).ok()?;
    let mut new = [0xE8, 0, 0, 0, 0, 0x0F, 0x1F, 0x80, 0, 0, 0, 0];
    new[1..5].copy_from_slice(&rel.to_le_bytes());
    Some(new)
}

fn entered(code: &[u8], start: u64, at: u64) -> bool {
    let long = |i: usize| -> Option<i64> {
        let bytes = code.get(i..i + 4)?;
        Some(i64::from(i32::from_le_bytes(bytes.try_into().ok()?)))
    };
    (0..code.len()).any(|i| {
        let target = match code[i] {
            0x70..=0x7F | 0xEB | 0xE0..=0xE3 => code.get(i + 1).map(|&d| 2 + i64::from(d as i8)),
            0xE8 | 0xE9 => long(i + 1).map(|d| 5 + d),
            0x0F if code.get(i + 1).is_some_and(|b| (0x80..=0x8F).contains(b)) => {
                long(i + 2).map(|d| 6 + d)
            }
            _ => None,
        };
        target.is_some_and(|t| {
            let to = (start + i as u64).wrapping_add_signed(t);
            to > at && to < at + LOOP as u64
        })
    })
}

#[cfg(windows)]
pub(super) use host::{configure, fault_again, patch, resumes};

#[cfg(windows)]
mod host {
    use super::super::{REPLACING, Sites, exchange, span};
    use super::{AROUND, LOOP, REGISTERS, SLOT, SWITCH, entered, first_bytes, loop_bytes, page_bytes, site_bytes};
    use std::sync::atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
        fence,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_RELEASE, PAGE_EXECUTE_READ, VirtualFree, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    static ON: AtomicBool = AtomicBool::new(false);
    static TRIED: Sites = Sites::new();
    static PAGE: AtomicU64 = AtomicU64::new(0);

    pub(in super::super) fn configure() {
        let on = leila_core::switch::on(SWITCH);
        ON.store(on, Relaxed);
        if on {
            tracing::info!(
                "console instructions: clzero loops become calls to native code where they fault ({SWITCH}=1)"
            );
        }
    }

    pub(in super::super) fn resumes(at: u64) -> bool {
        fence(Acquire);
        ON.load(Relaxed) && TRIED.find(at) == Some(true)
    }

    pub(in super::super) fn fault_again(on: bool) -> bool {
        let page = PAGE.load(Acquire);
        if page == 0 || REPLACING.swap(true, Acquire) {
            return false;
        }
        let done = unsafe { turn(page, on) };
        REPLACING.store(false, Release);
        done
    }

    pub(super) unsafe fn turn(page: u64, on: bool) -> bool {
        (0..REGISTERS).filter_map(|limit| Some((limit, first_bytes(limit)?))).all(|(limit, [native, faults])| {
            let (old, new) = if on { (native, faults) } else { (faults, native) };
            span(page + (limit * SLOT) as u64, 2).is_some_and(|span| unsafe { exchange(span, &old, &new) }.is_ok())
        })
    }

    pub(in super::super) unsafe fn patch(at: u64, next: u64, limit: usize) {
        if !ON.load(Relaxed) || TRIED.find(at).is_some() || TRIED.full() {
            return;
        }
        if REPLACING.swap(true, Acquire) {
            return;
        }
        if TRIED.find(at).is_none() && !TRIED.full() {
            match unsafe { in_title(at, next) } {
                None => {}
                Some(found) => {
                    let done = found.and_then(|()| unsafe { replace(&PAGE, &TRIED, at, limit) });
                    match done {
                        Ok(()) => tracing::info!(
                            at = format_args!("{at:#x}"),
                            "console instruction: clzero loop calls native code"
                        ),
                        Err(why) => {
                            if TRIED.find(at).is_none() {
                                TRIED.put(at, false);
                            }
                            tracing::debug!(
                                at = format_args!("{at:#x}"),
                                "console instruction: clzero loop left to emulation: {why}"
                            );
                        }
                    }
                }
            }
        }
        REPLACING.store(false, Release);
    }

    unsafe fn in_title(at: u64, next: u64) -> Option<Result<(), &'static str>> {
        if next.wrapping_sub(at) != LOOP as u64 {
            return Some(Err("not the 12-byte loop"));
        }
        let Some(from) = (at as usize).checked_sub(AROUND) else {
            return Some(Err("outside the title's code"));
        };
        let len = 2 * AROUND + LOOP;
        if !crate::threads::in_title_code(from, len as u32)? {
            return Some(Err("outside the title's code, or at its edge"));
        }
        let code = unsafe { std::slice::from_raw_parts(from as *const u8, len) };
        Some(if entered(code, from as u64, at) {
            Err("a branch may enter it")
        } else {
            Ok(())
        })
    }

    unsafe fn thunks(page: &AtomicU64, at: u64) -> Result<u64, &'static str> {
        let made = page.load(Relaxed);
        if made != 0 {
            return Ok(made);
        }
        let bytes = page_bytes();
        let fresh = crate::tls::near_block(at as usize & !0xFFFF, 0x1_0000, 4096)
            .map_err(|_| "no free page near it")?;
        let mut was = 0;
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), fresh, bytes.len());
            if VirtualProtect(fresh.cast(), 4096, PAGE_EXECUTE_READ, &mut was) == 0 {
                VirtualFree(fresh.cast(), 0, MEM_RELEASE);
                return Err("its thunk page cannot be made executable");
            }
            FlushInstructionCache(GetCurrentProcess(), fresh.cast(), bytes.len());
        }
        page.store(fresh as u64, Relaxed);
        Ok(fresh as u64)
    }

    pub(super) unsafe fn replace(
        page: &AtomicU64,
        tried: &Sites,
        at: u64,
        limit: usize,
    ) -> Result<(), &'static str> {
        let span = span(at, LOOP).ok_or("crosses a 16-byte boundary")?;
        let old = loop_bytes(limit).ok_or("a limit register no thunk takes")?;
        let thunk = unsafe { thunks(page, at) }? + (limit * SLOT) as u64;
        let new = site_bytes(at, thunk).ok_or("its thunk out of reach")?;
        if !tried.put(at, true) {
            return Err("no slot left to remember it");
        }
        let written = unsafe { exchange(span, &old, &new) };
        if written.is_err() {
            tried.refuse(at);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_x86::{Code, Decoder, DecoderOptions, Instruction, Mnemonic};

    fn limits() -> impl Iterator<Item = usize> {
        (0..REGISTERS).filter(|n| ![0, 4].contains(n))
    }

    fn decoded(code: &[u8], ip: u64) -> Vec<Instruction> {
        Decoder::with_ip(64, code, ip, DecoderOptions::NONE)
            .into_iter()
            .collect()
    }

    #[test]
    fn the_loop_is_the_one_the_emulator_knows() {
        for limit in limits() {
            let bytes = loop_bytes(limit).expect("a loop");
            let found = super::super::classify(&bytes, 0x1000);
            assert_eq!(found.op, Some(super::super::Op::ZeroLoop { limit }));
            assert_eq!(found.next, 0x1000 + LOOP as u64);
        }
        assert_eq!(loop_bytes(0), None);
        assert_eq!(loop_bytes(4), None);
        assert_eq!(loop_bytes(16), None);
        let r10 = [
            0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4C, 0x39, 0xD0, 0x72, 0xF4,
        ];
        let rdx = [
            0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4,
        ];
        assert_eq!(loop_bytes(10), Some(r10));
        assert_eq!(loop_bytes(2), Some(rdx));
    }

    #[test]
    fn a_thunk_is_the_code_meant_for_every_limit() {
        for limit in limits() {
            let code = thunk(limit).expect("a thunk");
            let ins = decoded(&code, 0x1000);
            assert!(ins.iter().all(|i| !i.is_invalid()), "limit {limit}");
            let names: Vec<Mnemonic> = ins.iter().map(|i| i.mnemonic()).collect();
            let mut want = vec![
                Mnemonic::Test,
                Mnemonic::Jne,
                Mnemonic::Sub,
                Mnemonic::Cmp,
                Mnemonic::Lea,
                Mnemonic::Ja,
            ];
            want.extend([Mnemonic::Mov; 8]);
            want.extend([Mnemonic::Add, Mnemonic::Cmp, Mnemonic::Jb, Mnemonic::Ret]);
            want.extend([
                Mnemonic::Clzero,
                Mnemonic::Add,
                Mnemonic::Cmp,
                Mnemonic::Jb,
                Mnemonic::Ret,
            ]);
            assert_eq!(names, want, "limit {limit}");
            assert_eq!(ins[1].near_branch_target(), ins[18].ip());
            assert_eq!(ins[5].near_branch_target(), ins[18].ip());
            assert_eq!(ins[16].near_branch_target(), ins[6].ip());
            assert_eq!(ins[21].near_branch_target(), ins[18].ip());
            let number = |r: iced_x86::Register| r.number();
            assert_eq!(number(ins[2].op0_register()), limit);
            assert_eq!(number(ins[3].op0_register()), limit);
            assert_eq!(ins[3].immediate(1), u64::from(MOST));
            assert_eq!(number(ins[4].op0_register()), limit);
            assert_eq!(ins[4].memory_base(), iced_x86::Register::RAX);
            assert_eq!(number(ins[4].memory_index()), limit);
            assert_eq!(ins[4].memory_index_scale(), 1);
            assert_eq!(ins[4].memory_displacement64(), 0);
            assert_eq!(ins[15].op0_register(), iced_x86::Register::RAX);
            assert_eq!(number(ins[15].op1_register()), limit);
            for (i, store) in ins[6..14].iter().enumerate() {
                assert_eq!(store.code(), Code::Mov_rm64_imm32);
                assert_eq!(store.memory_base(), iced_x86::Register::RAX);
                assert_eq!(store.memory_displacement64(), i as u64 * 8);
                assert_eq!(store.immediate(1), 0);
            }
        }
    }

    #[test]
    fn a_page_holds_a_thunk_per_register() {
        let page = page_bytes();
        assert!(page.len() <= 4096);
        for limit in limits() {
            let code = thunk(limit).expect("a thunk");
            assert_eq!(page[limit * SLOT..][..code.len()], code);
        }
        assert!(page[..SLOT].iter().all(|&b| b == 0xCC));
        assert!(page[4 * SLOT..5 * SLOT].iter().all(|&b| b == 0xCC));
    }

    #[test]
    fn a_site_becomes_a_call_and_a_nop_of_its_length() {
        for (at, to) in [
            (0x1_4000_0000u64, 0x1_3FFF_0100u64),
            (0x1_4000_0000, 0x1_4001_0080),
        ] {
            let new = site_bytes(at, to).expect("in reach");
            let ins = decoded(&new, at);
            assert_eq!(ins.len(), 2);
            assert_eq!(ins[0].near_branch_target(), to);
            assert_eq!(ins[1].mnemonic(), Mnemonic::Nop);
            assert_eq!(ins[1].next_ip(), at + LOOP as u64);
        }
        assert_eq!(site_bytes(0x1_4000_0000, 0x2_4000_0000), None);
    }

    #[test]
    fn a_branch_past_the_start_is_seen() {
        let base = 0x1000u64;
        let at = base + 0x40;
        let mut code = vec![0x90u8; 0x100];
        code[0x40..0x40 + LOOP].copy_from_slice(&loop_bytes(10).expect("a loop"));
        assert!(!entered(&code, base, at));
        let with = |i: usize, bytes: &[u8]| {
            let mut code = code.clone();
            code[i..i + bytes.len()].copy_from_slice(bytes);
            entered(&code, base, at)
        };
        assert!(!with(0x10, &[0xEB, 0x2E]));
        assert!(with(0x10, &[0xEB, 0x35]));
        assert!(!with(0x10, &[0xEB, 0x3A]));
        assert!(with(0x60, &[0x75, 0xE1]));
        assert!(with(0x10, &[0xE9, 0x2E, 0, 0, 0]));
        assert!(with(0x10, &[0x0F, 0x84, 0x2D, 0, 0, 0]));
        assert!(!with(0x10, &[0x0F, 0x84, 0x2A, 0, 0, 0]));
        assert!(!entered(&[0x0F, 0x84, 0], base, at));
        assert!(!entered(&[0xEB], base, at));
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    mod native {
        use super::*;
        use std::sync::atomic::AtomicU64;
        use windows_sys::Win32::Foundation::EXCEPTION_ILLEGAL_INSTRUCTION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        unsafe extern "system" fn emulating(info: *mut EXCEPTION_POINTERS) -> i32 {
            unsafe {
                if (*(*info).ExceptionRecord).ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
                    return 0;
                }
                super::super::super::emulate(&mut *(*info).ContextRecord)
            }
        }

        struct Page(*mut u8);

        impl Page {
            fn new(bytes: &[u8]) -> Page {
                assert!(bytes.len() <= 4096);
                unsafe {
                    let page = VirtualAlloc(
                        std::ptr::null(),
                        4096,
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_EXECUTE_READWRITE,
                    ) as *mut u8;
                    assert!(!page.is_null());
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), page, bytes.len());
                    Page(page)
                }
            }
        }

        impl Drop for Page {
            fn drop(&mut self) {
                unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
            }
        }

        unsafe fn call(code: u64, limit: usize, rax: u64, end: u64) -> (u64, u64, u64) {
            let (mut a, mut l) = (rax, end);
            let flags: u64;
            macro_rules! run {
                ($reg:tt) => {
                    unsafe {
                        std::arch::asm!(
                            "call {code}",
                            "pushfq",
                            "pop {flags}",
                            code = in(reg) code,
                            flags = lateout(reg) flags,
                            inout("rax") a,
                            inout($reg) l,
                        )
                    }
                };
            }
            match limit {
                1 => run!("rcx"),
                2 => run!("rdx"),
                8 => run!("r8"),
                9 => run!("r9"),
                10 => run!("r10"),
                12 => run!("r12"),
                13 => run!("r13"),
                _ => panic!("no call for register {limit}"),
            }
            (a, l, flags)
        }

        #[repr(C, align(64))]
        #[derive(Clone, Copy)]
        struct Line([u8; 64]);

        fn check(code: u64, limit: usize, skew: u64, bytes: i64) {
            let lines = (bytes.max(0) as usize).div_ceil(64) + 4;
            let mut memory = vec![Line([0xA5; 64]); lines];
            let base = memory.as_mut_ptr() as u64;
            let rax = base + 64 + skew;
            let end = rax.wrapping_add_signed(bytes);
            let (after, left, flags) = unsafe { call(code, limit, rax, end) };
            let run = super::super::super::zero_loop_run(rax, end, u64::MAX);
            let what = format!("limit {limit}, skew {skew}, {bytes} bytes");
            assert_eq!(after, run.rax, "rax: {what}");
            assert_eq!(left, end, "the limit: {what}");
            assert_eq!(
                flags as u32 & super::super::super::ARITHMETIC,
                run.flags,
                "flags: {what}"
            );
            let zeroed = 1..1 + run.iterations as usize;
            for (i, line) in memory.iter().enumerate() {
                let want = if zeroed.contains(&i) { 0 } else { 0xA5 };
                assert!(line.0.iter().all(|&b| b == want), "line {i}: {what}");
            }
        }

        const CALLED: [usize; 7] = [1, 2, 8, 9, 10, 12, 13];

        #[test]
        fn thunks_do_what_the_loop_does() {
            let page = Page::new(&page_bytes());
            let veh = unsafe { AddVectoredExceptionHandler(1, Some(emulating)) };
            assert!(!veh.is_null());
            for limit in CALLED {
                let code = page.0 as u64 + (limit * SLOT) as u64;
                for bytes in [
                    0x3980, 0x1B80, 0xCC0, 0xEC0, 0x380, 64, 1, 65, 0, -64, 0x1_0000, 0x1_0001,
                    0x2_0000,
                ] {
                    check(code, limit, 0, bytes);
                    check(code, limit, 24, bytes);
                }
            }
            unsafe { RemoveVectoredExceptionHandler(veh) };
        }

        #[test]
        fn a_turned_thunk_faults_and_does_the_same() {
            use std::sync::atomic::Ordering::Relaxed;
            let page = Page::new(&page_bytes());
            let faults = || super::super::super::BY_KIND[0].load(Relaxed);
            let veh = unsafe { AddVectoredExceptionHandler(1, Some(emulating)) };
            assert!(!veh.is_null());
            let lacks = std::arch::x86_64::__cpuid(0x8000_0008).ebx & 1 == 0;
            for on in [true, false] {
                assert!(unsafe { super::super::host::turn(page.0 as u64, on) }, "{on}");
                for limit in CALLED {
                    let before = faults();
                    check(page.0 as u64 + (limit * SLOT) as u64, limit, 0, 0x3980);
                    if on && lacks {
                        assert!(faults() > before, "limit {limit}: no exception");
                    }
                }
            }
            let now = unsafe { std::slice::from_raw_parts(page.0, SLOT * REGISTERS) };
            assert_eq!(now, page_bytes(), "as it was");
            unsafe { RemoveVectoredExceptionHandler(veh) };
        }

        #[test]
        fn a_replaced_loop_runs_its_thunk() {
            let sites = super::super::super::Sites::new();
            let thunks = AtomicU64::new(0);
            for limit in CALLED {
                let mut bytes = loop_bytes(limit).expect("a loop").to_vec();
                bytes.push(0xC3);
                let page = Page::new(&bytes);
                let at = page.0 as u64;
                let done = unsafe { super::super::host::replace(&thunks, &sites, at, limit) };
                if done == Err("its thunk out of reach") {
                    continue;
                }
                assert_eq!(done, Ok(()));
                assert_eq!(sites.find(at), Some(true));
                check(at, limit, 0, 0x3980);
                std::mem::forget(page);
            }
        }

        #[test]
        fn other_code_is_left_alone() {
            let sites = super::super::super::Sites::new();
            let thunks = AtomicU64::new(0);
            let mut bytes = loop_bytes(10).expect("a loop").to_vec();
            bytes.extend_from_slice(&[0xC3, 0x90, 0x90, 0x90]);
            let page = Page::new(&bytes);
            let at = page.0 as u64;
            let done = unsafe { super::super::host::replace(&thunks, &sites, at, 9) };
            assert!(done.is_err());
            assert_eq!(sites.find(at), Some(false));
            let now = unsafe { std::slice::from_raw_parts(page.0, bytes.len()) };
            assert_eq!(now, bytes);
            let across = unsafe { super::super::host::replace(&thunks, &sites, at + 5, 10) };
            assert_eq!(across, Err("crosses a 16-byte boundary"));
        }
    }
}
