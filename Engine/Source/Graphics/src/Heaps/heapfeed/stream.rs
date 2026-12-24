use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub(super) const LEAST: usize = 1024;

pub(super) static STREAMED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static EVER: AtomicBool = AtomicBool::new(false);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_HEAP_STREAM");
        if on {
            tracing::info!(
                usable = usable(),
                "the fed graphics heap: large ranges copied past the shared cache (LEILA_HEAP_STREAM=1)"
            );
        }
        on
    });
    configured != crate::flip::on(crate::flip::HEAP_STREAM)
}

#[cfg(target_arch = "x86_64")]
fn usable() -> bool {
    std::arch::is_x86_feature_detected!("avx2")
}

#[cfg(not(target_arch = "x86_64"))]
fn usable() -> bool {
    false
}

pub(super) fn idle() -> Option<&'static str> {
    if !usable() {
        Some("the processor has no AVX2")
    } else {
        (!EVER.load(Ordering::Relaxed)).then_some("no announced range of 1 KiB or more was copied")
    }
}

#[inline]
pub(super) fn copy(src: usize, dst: *mut u8, len: usize) -> bool {
    if len < LEAST || !on() || !usable() {
        return false;
    }
    if !unsafe { stream(src as *const u8, dst, len) } {
        return false;
    }
    if crate::feed::clock_log() {
        STREAMED[0].fetch_add(1, Ordering::Relaxed);
        STREAMED[1].fetch_add(len as u64, Ordering::Relaxed);
    }
    if !EVER.load(Ordering::Relaxed) {
        EVER.store(true, Ordering::Relaxed);
    }
    true
}

#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl leila_heap_stream",
    ".globl leila_heap_stream_start",
    "leila_heap_stream:",
    "leila_heap_stream_start:",
    "mov r9, rcx",
    "neg r9",
    "and r9, 63",
    "cmp r9, r8",
    "cmova r9, r8",
    "sub r8, r9",
    "2:",
    "cmp r9, 8",
    "jb 3f",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp 2b",
    "3:",
    "test r9, r9",
    "jz 4f",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "inc rdx",
    "inc rcx",
    "dec r9",
    "jmp 3b",
    "4:",
    "cmp r8, 576",
    "jb 7f",
    "xor eax, eax",
    "5:",
    "prefetchnta byte ptr [rdx + rax]",
    "add rax, 64",
    "cmp rax, 512",
    "jb 5b",
    "6:",
    "prefetchnta byte ptr [rdx + 512]",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovntdq ymmword ptr [rcx], ymm0",
    "vmovntdq ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "cmp r8, 576",
    "jae 6b",
    "7:",
    "cmp r8, 64",
    "jb 8f",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovntdq ymmword ptr [rcx], ymm0",
    "vmovntdq ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "jmp 7b",
    "8:",
    "cmp r8, 8",
    "jb 9f",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r8, 8",
    "jmp 8b",
    "9:",
    "test r8, r8",
    "jz 22f",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "inc rdx",
    "inc rcx",
    "dec r8",
    "jmp 9b",
    "22:",
    ".globl leila_heap_stream_end",
    "leila_heap_stream_end:",
    "sfence",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl leila_heap_stream_fault",
    "leila_heap_stream_fault:",
    "sfence",
    "vzeroupper",
    "mov eax, 1",
    "ret",
);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn leila_heap_stream(dst: *mut u8, src: *const u8, len: usize) -> u32;
    static leila_heap_stream_start: u8;
    static leila_heap_stream_end: u8;
    static leila_heap_stream_fault: u8;
}

#[cfg(target_arch = "x86_64")]
unsafe fn stream(src: *const u8, dst: *mut u8, len: usize) -> bool {
    catch_faults();
    unsafe { leila_heap_stream(dst, src, len) == 0 }
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn stream(_: *const u8, _: *mut u8, _: usize) -> bool {
    false
}

#[cfg(target_arch = "x86_64")]
fn catch_faults() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_IN_PAGE_ERROR, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        unsafe {
            let code = (*(*info).ExceptionRecord).ExceptionCode;
            if code != EXCEPTION_ACCESS_VIOLATION as NTSTATUS && code != EXCEPTION_IN_PAGE_ERROR as NTSTATUS {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let context = &mut *(*info).ContextRecord;
            let from = std::ptr::addr_of!(leila_heap_stream_start) as u64;
            let to = std::ptr::addr_of!(leila_heap_stream_end) as u64;
            if !(from..to).contains(&context.Rip) {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            context.Rip = std::ptr::addr_of!(leila_heap_stream_fault) as u64;
            EXCEPTION_CONTINUE_EXECUTION
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_fault));
    });
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn every_length_and_alignment_is_copied_and_nothing_beside_it() {
        if !usable() {
            return;
        }
        let most = 1400usize;
        let src: Vec<u8> = (0..most + 128).map(|i| (i * 31 % 251) as u8).collect();
        for len in (0..200).chain(500..720).chain([1023, 1024, 1025, 1151, 1152, 1153, most]) {
            for from in [0usize, 1, 13, 32, 63] {
                for to in [0usize, 1, 7, 31, 32, 33, 63, 64] {
                    let mut got = vec![0xaau8; most + 128];
                    let mut want = got.clone();
                    want[to..to + len].copy_from_slice(&src[from..from + len]);
                    assert!(unsafe { stream(src.as_ptr().add(from), got.as_mut_ptr().add(to), len) });
                    assert!(got == want, "len {len} from {from} to {to}");
                }
            }
        }
    }

    #[test]
    fn a_page_that_is_gone_ends_the_copy_and_the_last_byte_before_it_is_read() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
        };
        if !usable() {
            return;
        }
        const PAGE: usize = 4096;
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as *mut u8;
            assert!(!at.is_null());
            (0..PAGE).for_each(|i| at.add(i).write((i * 7 + 3) as u8));
            let mut old = 0;
            assert_ne!(VirtualProtect(at.add(PAGE).cast(), PAGE, PAGE_NOACCESS, &mut old), 0);
            let mut to = vec![0u8; 2 * PAGE];
            for len in [1024, 1025, 3000, PAGE] {
                let from = at.add(PAGE - len);
                assert!(stream(from, to.as_mut_ptr(), len));
                assert!(to[..len] == *std::slice::from_raw_parts(from, len));
                assert!(!stream(from.add(1), to.as_mut_ptr(), len), "{len}");
            }
            VirtualFree(at.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn off_or_short_copies_nothing() {
        let (src, mut to) = ([7u8; 4096], [0u8; 4096]);
        assert!(!copy(src.as_ptr() as usize, to.as_mut_ptr(), LEAST - 1));
        if !leila_core::switch::on("LEILA_HEAP_STREAM") {
            assert!(!copy(src.as_ptr() as usize, to.as_mut_ptr(), 4096));
        }
        assert!(to.iter().all(|b| *b == 0));
    }
}
