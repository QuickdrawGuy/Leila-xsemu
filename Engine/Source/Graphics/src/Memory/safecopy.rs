#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl leila_read_in_place",
    ".def leila_read_in_place; .scl 2; .type 32; .endef",
    ".seh_proc leila_read_in_place",
    "leila_read_in_place:",
    "push rdi",
    ".seh_pushreg rdi",
    "push rsi",
    ".seh_pushreg rsi",
    ".seh_endprologue",
    "mov rdi, rcx",
    "mov rsi, rdx",
    "mov rcx, r8",
    ".globl leila_read_in_place_at",
    "leila_read_in_place_at:",
    "rep movsb",
    "xor eax, eax",
    "pop rsi",
    "pop rdi",
    "ret",
    ".globl leila_read_in_place_fault",
    "leila_read_in_place_fault:",
    "mov eax, 1",
    "pop rsi",
    "pop rdi",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl leila_differs_avx2",
    ".def leila_differs_avx2; .scl 2; .type 32; .endef",
    ".seh_proc leila_differs_avx2",
    "leila_differs_avx2:",
    ".seh_endprologue",
    "xor eax, eax",
    "test r8, r8",
    "jz 2f",
    ".globl leila_differs_avx2_start",
    "leila_differs_avx2_start:",
    "1:",
    "vmovdqu ymm0, ymmword ptr [rcx + rax]",
    "vmovdqu ymm1, ymmword ptr [rcx + rax + 32]",
    "vpcmpeqb ymm0, ymm0, ymmword ptr [rdx + rax]",
    "vpcmpeqb ymm1, ymm1, ymmword ptr [rdx + rax + 32]",
    "vpand ymm0, ymm0, ymm1",
    "vpmovmskb r9d, ymm0",
    "cmp r9d, -1",
    "jne 2f",
    "add rax, 64",
    "cmp rax, r8",
    "jb 1b",
    ".globl leila_differs_avx2_end",
    "leila_differs_avx2_end:",
    "2:",
    "vzeroupper",
    "ret",
    ".globl leila_differs_avx2_fault",
    "leila_differs_avx2_fault:",
    "vzeroupper",
    "mov rax, -1",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl leila_read_in_place_sse2",
    ".def leila_read_in_place_sse2; .scl 2; .type 32; .endef",
    ".seh_proc leila_read_in_place_sse2",
    "leila_read_in_place_sse2:",
    ".seh_endprologue",
    ".globl leila_read_in_place_sse2_start",
    "leila_read_in_place_sse2_start:",
    "cmp r8, 64",
    "jb 2f",
    "1:",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqu xmm2, xmmword ptr [rdx + 32]",
    "movdqu xmm3, xmmword ptr [rdx + 48]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + 16], xmm1",
    "movdqu xmmword ptr [rcx + 32], xmm2",
    "movdqu xmmword ptr [rcx + 48], xmm3",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "cmp r8, 64",
    "jae 1b",
    "2:",
    "cmp r8, 16",
    "jb 4f",
    "3:",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    "sub r8, 16",
    "cmp r8, 16",
    "jae 3b",
    "4:",
    "test r8, r8",
    "jz 8f",
    "test r8, 8",
    "jz 5f",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "5:",
    "test r8, 4",
    "jz 6f",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "6:",
    "test r8, 2",
    "jz 7f",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "7:",
    "test r8, 1",
    "jz 8f",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "8:",
    ".globl leila_read_in_place_sse2_end",
    "leila_read_in_place_sse2_end:",
    "xor eax, eax",
    "ret",
    ".globl leila_read_in_place_sse2_fault",
    "leila_read_in_place_sse2_fault:",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl leila_read_in_place_avx2",
    ".def leila_read_in_place_avx2; .scl 2; .type 32; .endef",
    ".seh_proc leila_read_in_place_avx2",
    "leila_read_in_place_avx2:",
    ".seh_endprologue",
    ".globl leila_read_in_place_avx2_start",
    "leila_read_in_place_avx2_start:",
    "cmp r8, 64",
    "jb 2f",
    "1:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "cmp r8, 64",
    "jae 1b",
    "2:",
    "cmp r8, 32",
    "jb 3f",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "add rdx, 32",
    "add rcx, 32",
    "sub r8, 32",
    "3:",
    "cmp r8, 16",
    "jb 4f",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    "sub r8, 16",
    "4:",
    "test r8, r8",
    "jz 8f",
    "test r8, 8",
    "jz 5f",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "5:",
    "test r8, 4",
    "jz 6f",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "6:",
    "test r8, 2",
    "jz 7f",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "7:",
    "test r8, 1",
    "jz 8f",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "8:",
    ".globl leila_read_in_place_avx2_end",
    "leila_read_in_place_avx2_end:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl leila_read_in_place_avx2_fault",
    "leila_read_in_place_avx2_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl leila_read_in_place_avx512",
    ".def leila_read_in_place_avx512; .scl 2; .type 32; .endef",
    ".seh_proc leila_read_in_place_avx512",
    "leila_read_in_place_avx512:",
    ".seh_endprologue",
    ".globl leila_read_in_place_avx512_start",
    "leila_read_in_place_avx512_start:",
    "cmp r8, 128",
    "jb 2f",
    "1:",
    "vmovdqu64 zmm0, zmmword ptr [rdx]",
    "vmovdqu64 zmm1, zmmword ptr [rdx + 64]",
    "vmovdqu64 zmmword ptr [rcx], zmm0",
    "vmovdqu64 zmmword ptr [rcx + 64], zmm1",
    "add rdx, 128",
    "add rcx, 128",
    "sub r8, 128",
    "cmp r8, 128",
    "jae 1b",
    "2:",
    "cmp r8, 64",
    "jb 3f",
    "vmovdqu64 zmm0, zmmword ptr [rdx]",
    "vmovdqu64 zmmword ptr [rcx], zmm0",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "3:",
    "cmp r8, 32",
    "jb 4f",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "add rdx, 32",
    "add rcx, 32",
    "sub r8, 32",
    "4:",
    "cmp r8, 16",
    "jb 5f",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    "sub r8, 16",
    "5:",
    "test r8, r8",
    "jz 8f",
    "test r8, 8",
    "jz 6f",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "6:",
    "test r8, 4",
    "jz 7f",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "7:",
    "test r8, 2",
    "jz 9f",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "9:",
    "test r8, 1",
    "jz 8f",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "8:",
    ".globl leila_read_in_place_avx512_end",
    "leila_read_in_place_avx512_end:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl leila_read_in_place_avx512_fault",
    "leila_read_in_place_avx512_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
);

#[cfg(target_arch = "x86_64")]
const SMALL_COPY_MAX: usize = 1024;

#[cfg(target_arch = "x86_64")]
const COPY_REP: u8 = 1;
#[cfg(target_arch = "x86_64")]
const COPY_SSE2: u8 = 2;
#[cfg(target_arch = "x86_64")]
const COPY_AVX2: u8 = 3;
#[cfg(target_arch = "x86_64")]
const COPY_AVX512: u8 = 4;

#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyPick {
    Off,
    Sse2,
    Avx2,
    Avx512,
    Auto,
}

#[cfg(target_arch = "x86_64")]
const COPY_WORDS: [&str; 12] = [
    "0", "off", "false", "no", "1", "on", "true", "yes", "auto", "sse2", "avx2", "avx512",
];

#[cfg(target_arch = "x86_64")]
fn copy_pick_from(value: Option<&std::ffi::OsStr>) -> CopyPick {
    let unset = value.is_none_or(|v| v.to_string_lossy().trim().is_empty());
    if unset {
        return CopyPick::Auto;
    }
    match leila_core::switch::word_in("LEILA_SAFECOPY_SIMD", value, &COPY_WORDS) {
        Some("1" | "on" | "true" | "yes" | "auto") => CopyPick::Auto,
        Some("sse2") => CopyPick::Sse2,
        Some("avx2") => CopyPick::Avx2,
        Some("avx512") => CopyPick::Avx512,
        _ => CopyPick::Off,
    }
}

#[cfg(target_arch = "x86_64")]
fn copy_path_for(pick: CopyPick, avx2: bool, avx512f: bool) -> (u8, Option<CopyPick>) {
    let best = || {
        if avx512f {
            COPY_AVX512
        } else if avx2 {
            COPY_AVX2
        } else {
            COPY_SSE2
        }
    };
    match pick {
        CopyPick::Off => (COPY_REP, None),
        CopyPick::Sse2 => (COPY_SSE2, None),
        CopyPick::Avx2 if avx2 => (COPY_AVX2, None),
        CopyPick::Avx512 if avx512f => (COPY_AVX512, None),
        CopyPick::Auto => (best(), None),
        forced => (best(), Some(forced)),
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn copy_path() -> u8 {
    static PATH: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *PATH.get_or_init(|| {
        let value = std::env::var_os("LEILA_SAFECOPY_SIMD");
        let pick = copy_pick_from(value.as_deref());
        let (path, fell_back) = copy_path_for(
            pick,
            std::arch::is_x86_feature_detected!("avx2"),
            std::arch::is_x86_feature_detected!("avx512f"),
        );
        if let Some(pick) = fell_back {
            tracing::warn!(
                ?pick,
                "LEILA_SAFECOPY_SIMD: this CPU lacks the requested instruction set; using the best it has"
            );
        }
        path
    })
}

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn leila_read_in_place(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn leila_read_in_place_sse2(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn leila_read_in_place_avx2(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn leila_read_in_place_avx512(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn leila_differs_avx2(a: *const u8, b: *const u8, len: usize) -> usize;
    static leila_differs_avx2_start: u8;
    static leila_differs_avx2_end: u8;
    static leila_differs_avx2_fault: u8;
    static leila_read_in_place_at: u8;
    static leila_read_in_place_fault: u8;
    static leila_read_in_place_sse2_start: u8;
    static leila_read_in_place_sse2_end: u8;
    static leila_read_in_place_sse2_fault: u8;
    static leila_read_in_place_avx2_start: u8;
    static leila_read_in_place_avx2_end: u8;
    static leila_read_in_place_avx2_fault: u8;
    static leila_read_in_place_avx512_start: u8;
    static leila_read_in_place_avx512_end: u8;
    static leila_read_in_place_avx512_fault: u8;
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn read_in_place(dst: *mut u8, src: *const u8, len: usize) -> bool {
    let routine = if len <= SMALL_COPY_MAX { copy_path() } else { COPY_REP };
    let code = match routine {
        COPY_SSE2 => unsafe { leila_read_in_place_sse2(dst, src, len) },
        COPY_AVX2 => unsafe { leila_read_in_place_avx2(dst, src, len) },
        COPY_AVX512 => unsafe { leila_read_in_place_avx512(dst, src, len) },
        _ => unsafe { leila_read_in_place(dst, src, len) },
    };
    code == 0
}

#[cfg(target_arch = "x86_64")]
static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_arch = "x86_64")]
#[inline]
fn ready() {
    if !INSTALLED.load(std::sync::atomic::Ordering::Acquire) {
        install();
    }
}

#[cfg(target_arch = "x86_64")]
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_IN_PAGE_ERROR, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        unsafe {
            let r = &*(*info).ExceptionRecord;
            let code = r.ExceptionCode;
            if code != EXCEPTION_ACCESS_VIOLATION as NTSTATUS && code != EXCEPTION_IN_PAGE_ERROR as NTSTATUS {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let context = &mut *(*info).ContextRecord;
            let rip = context.Rip as usize;
            let in_range = |start: *const u8, end: *const u8| {
                let (start, end) = (start as usize, end as usize);
                start <= rip && rip < end
            };
            let fault = if in_range(
                std::ptr::addr_of!(leila_read_in_place_sse2_start),
                std::ptr::addr_of!(leila_read_in_place_sse2_end),
            ) {
                Some(std::ptr::addr_of!(leila_read_in_place_sse2_fault))
            } else if in_range(
                std::ptr::addr_of!(leila_read_in_place_avx2_start),
                std::ptr::addr_of!(leila_read_in_place_avx2_end),
            ) {
                Some(std::ptr::addr_of!(leila_read_in_place_avx2_fault))
            } else if in_range(
                std::ptr::addr_of!(leila_read_in_place_avx512_start),
                std::ptr::addr_of!(leila_read_in_place_avx512_end),
            ) {
                Some(std::ptr::addr_of!(leila_read_in_place_avx512_fault))
            } else if in_range(
                std::ptr::addr_of!(leila_differs_avx2_start),
                std::ptr::addr_of!(leila_differs_avx2_end),
            ) {
                Some(std::ptr::addr_of!(leila_differs_avx2_fault))
            } else if rip == std::ptr::addr_of!(leila_read_in_place_at) as usize {
                Some(std::ptr::addr_of!(leila_read_in_place_fault))
            } else {
                None
            };
            let Some(fault) = fault else {
                return EXCEPTION_CONTINUE_SEARCH;
            };
            context.Rip = fault as u64;
            EXCEPTION_CONTINUE_EXECUTION
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_fault));
        INSTALLED.store(true, std::sync::atomic::Ordering::Release);
    });
}

#[inline]
pub(crate) fn is_in_place_rip(rip: u64) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        use std::ptr::addr_of;
        let rip = rip as usize;
        let in_range = |start: *const u8, end: *const u8| {
            let (start, end) = (start as usize, end as usize);
            start <= rip && rip < end
        };
        rip == addr_of!(leila_read_in_place_at) as usize
            || in_range(addr_of!(leila_read_in_place_sse2_start), addr_of!(leila_read_in_place_sse2_end))
            || in_range(addr_of!(leila_read_in_place_avx2_start), addr_of!(leila_read_in_place_avx2_end))
            || in_range(addr_of!(leila_read_in_place_avx512_start), addr_of!(leila_read_in_place_avx512_end))
            || in_range(addr_of!(leila_differs_avx2_start), addr_of!(leila_differs_avx2_end))
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = rip;
        false
    }
}

pub(crate) static NOT_IN_PLACE: [[std::sync::atomic::AtomicU64; 2]; 6] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 6];

pub(crate) fn not_in_place(why: usize, len: usize) {
    NOT_IN_PLACE[why][0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    NOT_IN_PLACE[why][1].fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) mod how {
    pub(crate) const VIEWS: u8 = 0;
    pub(crate) const GUARDS: u8 = 1;
    #[cfg(feature = "diagnostics")]
    pub(crate) const CARD: u8 = 2;
    pub(crate) const TITLE_DST: u8 = 3;
    pub(crate) const NOT_SHOWN: u8 = 4;
    pub(crate) const CHANGING: u8 = 5;
    pub(crate) const FAULTED: u8 = 6;
    pub(crate) const HEAPS: u8 = 7;
    #[cfg(feature = "diagnostics")]
    pub(crate) const NONE: u8 = 8;
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 9;
}

#[cfg(feature = "diagnostics")]
const NOT_STEP: u8 = u8::MAX;

#[cfg(feature = "diagnostics")]
thread_local! {
    static STEP: std::cell::Cell<u8> = const { std::cell::Cell::new(NOT_STEP) };
}

pub(crate) struct Step(());

impl Step {
    #[cfg(feature = "diagnostics")]
    pub(crate) fn how(&self) -> u8 {
        STEP.with(|s| s.get())
    }
}

impl Drop for Step {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        STEP.with(|s| s.set(NOT_STEP));
    }
}

#[inline]
pub(crate) fn step() -> Step {
    #[cfg(feature = "diagnostics")]
    STEP.with(|s| s.set(how::NONE));
    Step(())
}

#[inline]
pub(crate) fn step_read(how: u8) {
    #[cfg(feature = "diagnostics")]
    STEP.with(|s| {
        if s.get() == how::NONE {
            s.set(how);
        }
    });
    #[cfg(not(feature = "diagnostics"))]
    let _ = how;
}

#[cfg(feature = "diagnostics")]
static STEPS: [[[std::sync::atomic::AtomicU64; 2]; how::N]; crate::host::StepFrom::N] =
    [const { [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; how::N] }; crate::host::StepFrom::N];

#[cfg(feature = "diagnostics")]
pub(crate) fn count_step(from: crate::host::StepFrom, how: u8, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let row = &STEPS[from as usize][usize::from(how).min(how::N - 1)];
    row[0].fetch_add(1, Relaxed);
    row[1].fetch_add(len as u64, Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn steps_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    for from in crate::host::StepFrom::ALL {
        let r: Vec<[f64; 2]> = STEPS[from as usize]
            .iter()
            .map(|r| [r[0].swap(0, Relaxed) as f64 / frames, r[1].swap(0, Relaxed) as f64 / 1e6 / frames])
            .collect();
        let (steps, mb) = r.iter().fold((0.0, 0.0), |(n, b), r| (n + r[0], b + r[1]));
        if steps == 0.0 {
            continue;
        }
        let kernel: f64 = [how::TITLE_DST, how::NOT_SHOWN, how::CHANGING, how::FAULTED]
            .iter()
            .map(|&h| r[usize::from(h)][0])
            .sum();
        let f = |h: u8| {
            let r = r[usize::from(h)];
            format!("{:.0} ({:.2} MB)", r[0], r[1])
        };
        tracing::debug!(
            "  copy and fill steps per frame, {}: {steps:.0} steps, {mb:.2} MB; in place by the runtime's views {}, \
             by the guards' rule {}, in a heap committed at its reservation {}; on the card {}; through the kernel {kernel:.0}: the destination title memory {}, \
             views not showing every byte {}, the runtime changing the mapping {}, the copy in place faulted {}; \
             no read {}",
            from.name(),
            f(how::VIEWS),
            f(how::GUARDS),
            f(how::HEAPS),
            f(how::CARD),
            f(how::TITLE_DST),
            f(how::NOT_SHOWN),
            f(how::CHANGING),
            f(how::FAULTED),
            f(how::NONE),
        );
    }
}

pub(crate) fn copy_known(src: *const u8, dst: *mut u8, len: usize) -> bool {
    if crate::pager::gone(src as usize, len) || crate::pager::gone(dst as usize, len) {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    {
        ready();
        unsafe { read_in_place(dst, src, len) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, len);
        false
    }
}

pub(crate) fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        ready();
        if crate::regions::in_committed_heap(src as usize, len) {
            let done = crate::vmcalls::timed(
                || unsafe { read_in_place(dst, src, len) },
                |_| crate::vmcalls::Vm::ReadInPlace,
            );
            step_read(if done { how::HEAPS } else { how::FAULTED });
            return done;
        }
        if crate::perf_flags::arena_in_place() && crate::pager::in_arena(src as usize, len) {
            let done = crate::vmcalls::timed(
                || unsafe { read_in_place(dst, src, len) },
                |_| crate::vmcalls::Vm::ReadInPlace,
            );
            step_read(if done { how::HEAPS } else { how::FAULTED });
            return done;
        }
        let Some(_held) = crate::watch::title_memory_reading_now(src as usize, len) else {
            not_in_place(2, len);
            step_read(how::CHANGING);
            return false;
        };
        let shown = crate::titleviews::shown(src as usize, len);
        let taken = if shown {
            how::VIEWS
        } else {
            let why = crate::watch::read_only_why(src as usize, len);
            if why != 0 {
                not_in_place(2 + usize::from(why), len);
                step_read(how::NOT_SHOWN);
                return false;
            }
            how::GUARDS
        };
        let done = crate::vmcalls::timed(
            || unsafe { read_in_place(dst, src, len) },
            |_| crate::vmcalls::Vm::ReadInPlace,
        );
        step_read(if done { taken } else { how::FAULTED });
        done
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, len);
        false
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn take_changes(
    src: *const u8,
    was: &mut [u8],
    block: usize,
    changed: impl FnMut(usize, usize),
) -> Option<bool> {
    debug_assert!(block.is_power_of_two() && block >= 64);
    if !std::arch::is_x86_feature_detected!("avx2") {
        return None;
    }
    ready();
    if crate::regions::in_committed_heap(src as usize, was.len()) {
        return Some(unsafe { walk_changes(src, was, block, changed) });
    }
    let _held = crate::watch::title_memory_reading_now(src as usize, was.len())?;
    if !crate::titleviews::shown(src as usize, was.len()) {
        return None;
    }
    Some(unsafe { walk_changes(src, was, block, changed) })
}

#[cfg(target_arch = "x86_64")]
unsafe fn walk_changes(src: *const u8, was: &mut [u8], block: usize, mut changed: impl FnMut(usize, usize)) -> bool {
    let len = was.len();
    let mut pos = 0usize;
    while pos < len {
        let whole = (len - pos) & !63;
        let off = unsafe { leila_differs_avx2(was.as_ptr().add(pos), src.add(pos), whole) };
        if off == usize::MAX {
            return false;
        }
        let mut at = pos + off;
        if off == whole {
            let rest = len - at;
            let mut last = [0u8; 64];
            if rest != 0 && !unsafe { read_in_place(last.as_mut_ptr(), src.add(at), rest) } {
                return false;
            }
            if last[..rest] == was[at..] {
                return true;
            }
            at = len - rest;
        }
        let a = at & !(block - 1);
        let b = (a + block).min(len);
        if !unsafe { read_in_place(was.as_mut_ptr().add(a), src.add(a), b - a) } {
            return false;
        }
        changed(a, b);
        pos = b;
    }
    true
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    #[test]
    fn the_walk_in_place_takes_every_changed_block() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        super::ready();
        for len in [0usize, 1, 63, 64, 65, 255, 256, 257, 4096, 4100, 65536 + 33] {
            let src: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
            for step in [1usize, 97, 256, 700, 5000, usize::MAX] {
                let mut was = src.clone();
                for i in (0..len).step_by(step.min(len.max(1))).skip(usize::from(step == usize::MAX)) {
                    was[i] ^= 0x40;
                }
                let want: Vec<(usize, usize)> = (0..len)
                    .step_by(256)
                    .map(|a| (a, (a + 256).min(len)))
                    .filter(|&(a, b)| was[a..b] != src[a..b])
                    .collect();
                let mut got = Vec::new();
                assert!(unsafe { super::walk_changes(src.as_ptr(), &mut was, 256, |a, b| got.push((a, b))) });
                assert_eq!(got, want, "len {len} step {step}");
                assert_eq!(was, src);
            }
        }
        let mut was = vec![0u8; 256];
        assert!(!unsafe { super::walk_changes(std::ptr::null(), &mut was, 256, |_, _| {}) });
    }

    use super::{
        COPY_AVX2, COPY_AVX512, COPY_REP, COPY_SSE2, CopyPick, SMALL_COPY_MAX, copy_known, copy_path_for,
        copy_pick_from, leila_read_in_place, leila_read_in_place_avx2, leila_read_in_place_avx512,
        leila_read_in_place_sse2,
    };
    use std::ffi::OsStr;

    #[test]
    fn the_copy_switch_parses_its_words() {
        let pick = |v: &str| copy_pick_from(Some(OsStr::new(v)));
        assert_eq!(copy_pick_from(None), CopyPick::Auto);
        for off in ["0", " 0 ", "off", "OFF", "false", "No"] {
            assert_eq!(pick(off), CopyPick::Off, "{off:?}");
        }
        for auto in ["", "  ", "1", " on ", "true", "Yes", "auto", "AUTO"] {
            assert_eq!(pick(auto), CopyPick::Auto, "{auto:?}");
        }
        assert_eq!(pick("sse2"), CopyPick::Sse2);
        assert_eq!(pick("AVX2"), CopyPick::Avx2);
        assert_eq!(pick("avx512"), CopyPick::Avx512);
        assert_eq!(pick("bogus"), CopyPick::Off);
    }

    #[test]
    fn in_place_copy_matches_for_all_sizes_and_alignments() {
        let src: Vec<u8> = (0..4096).map(|i| (i * 37 + 11) as u8).collect();
        let mut dst = vec![0u8; 4096];
        for len in [0usize, 1, 15, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256, 1024, 4095] {
            for offset in [0usize, 1, 7, 16, 31] {
                if offset + len > dst.len() || offset + len > src.len() {
                    continue;
                }
                dst.fill(0xAA);
                assert!(
                    copy_known(src[offset..].as_ptr(), unsafe { dst.as_mut_ptr().add(offset) }, len),
                    "len {len} offset {offset}"
                );
                assert_eq!(&dst[offset..offset + len], &src[offset..offset + len], "len {len} offset {offset}");
            }
        }
    }

    #[test]
    fn faulting_source_falls_back_on_scalar_and_simd_paths() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
        };
        let noaccess = unsafe { VirtualAlloc(std::ptr::null(), 64 << 10, MEM_RESERVE | MEM_COMMIT, PAGE_NOACCESS) } as *const u8;
        assert!(!noaccess.is_null(), "VirtualAlloc PAGE_NOACCESS failed");
        let mut dst = vec![0xA5u8; 512];
        assert!(!copy_known(noaccess, dst.as_mut_ptr(), 32), "short path must report the fault");
        assert!(!copy_known(noaccess, dst.as_mut_ptr(), 256), "SIMD path must report the fault");
        unsafe { VirtualFree(noaccess as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn the_copy_path_falls_back_when_a_forced_instruction_set_is_missing() {
        assert_eq!(copy_path_for(CopyPick::Off, true, true), (COPY_REP, None));
        assert_eq!(copy_path_for(CopyPick::Sse2, false, false), (COPY_SSE2, None));
        assert_eq!(copy_path_for(CopyPick::Avx2, true, false), (COPY_AVX2, None));
        assert_eq!(copy_path_for(CopyPick::Avx2, false, true), (COPY_AVX512, Some(CopyPick::Avx2)));
        assert_eq!(copy_path_for(CopyPick::Avx2, false, false), (COPY_SSE2, Some(CopyPick::Avx2)));
        assert_eq!(copy_path_for(CopyPick::Avx512, true, true), (COPY_AVX512, None));
        assert_eq!(copy_path_for(CopyPick::Avx512, true, false), (COPY_AVX2, Some(CopyPick::Avx512)));
        assert_eq!(copy_path_for(CopyPick::Avx512, false, false), (COPY_SSE2, Some(CopyPick::Avx512)));
        assert_eq!(copy_path_for(CopyPick::Auto, true, true), (COPY_AVX512, None));
        assert_eq!(copy_path_for(CopyPick::Auto, true, false), (COPY_AVX2, None));
        assert_eq!(copy_path_for(CopyPick::Auto, false, false), (COPY_SSE2, None));
    }

    fn routine(path: u8) -> Option<unsafe extern "C" fn(*mut u8, *const u8, usize) -> u32> {
        match path {
            COPY_REP => Some(leila_read_in_place),
            COPY_SSE2 => Some(leila_read_in_place_sse2),
            COPY_AVX2 if std::arch::is_x86_feature_detected!("avx2") => Some(leila_read_in_place_avx2),
            COPY_AVX512 if std::arch::is_x86_feature_detected!("avx512f") => Some(leila_read_in_place_avx512),
            _ => None,
        }
    }

    #[test]
    fn the_simd_copies_match_rep_movsb_across_lengths_and_alignments() {
        let max = SMALL_COPY_MAX + 256;
        let src: Vec<u8> = (0..max + 64).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
        let mut dst = vec![0xA5u8; max + 64];
        let lengths = [
            0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 48, 63, 64, 65, 95, 96, 127, 128, 129, 255,
            256, 512, 1023, SMALL_COPY_MAX, SMALL_COPY_MAX + 1, SMALL_COPY_MAX + 137,
        ];
        for path in [COPY_REP, COPY_SSE2, COPY_AVX2, COPY_AVX512] {
            let Some(copy) = routine(path) else { continue };
            for &len in &lengths {
                for &src_off in &[0usize, 1, 7, 15, 31, 63] {
                    for &dst_off in &[0usize, 1, 3, 15, 31, 63] {
                        dst.fill(0xA5);
                        let rc =
                            unsafe { copy(dst[dst_off..].as_mut_ptr(), src[src_off..].as_ptr(), len) };
                        assert_eq!(rc, 0, "path {path} len {len}");
                        assert_eq!(&dst[dst_off..dst_off + len], &src[src_off..src_off + len]);
                        assert!(dst[..dst_off].iter().all(|&b| b == 0xA5));
                        assert_eq!(dst[dst_off + len], 0xA5);
                    }
                }
            }
        }
    }

    #[test]
    fn the_copy_routines_recover_cleanly_from_faults() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect,
        };
        let mut dst = vec![0u8; SMALL_COPY_MAX + 128];
        assert!(!super::copy_known(std::ptr::null(), dst.as_mut_ptr(), 1));
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!base.is_null());
        let mut old = 0u32;
        let ok = unsafe { VirtualProtect((base as *mut u8).add(4096).cast(), 4096, PAGE_NOACCESS, &mut old) };
        assert_ne!(ok, 0);
        for path in [COPY_REP, COPY_SSE2, COPY_AVX2, COPY_AVX512] {
            let Some(copy) = routine(path) else { continue };
            for len in [1usize, 2, 4, 8, 15, 16, 32, 64, 128, 256, SMALL_COPY_MAX] {
                assert_ne!(unsafe { copy(dst.as_mut_ptr(), std::ptr::null(), len) }, 0, "path {path} len {len}");
            }
            for back in [1usize, 4, 8, 16, 32, 64, 100, 128, 200] {
                let src = unsafe { (base as *const u8).add(4096 - back) };
                let len = (back + 32).min(SMALL_COPY_MAX);
                assert_ne!(unsafe { copy(dst.as_mut_ptr(), src, len) }, 0, "path {path} back {back}");
            }
        }
        let src_large = unsafe { (base as *const u8).add(4096 - 64) };
        assert_ne!(unsafe { leila_read_in_place(dst.as_mut_ptr(), src_large, SMALL_COPY_MAX + 64) }, 0);
        unsafe {
            VirtualFree(base, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn a_page_given_back_fails_the_copy() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const PAGE: usize = 4096;
        let base = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *mut u8;
        assert!(!base.is_null());
        unsafe { std::ptr::write_bytes(base, 0x5a, 2 * PAGE) };
        let mut dst = vec![0u8; 2 * PAGE];
        assert!(super::copy_known(base, dst.as_mut_ptr(), 2 * PAGE));
        assert!(dst.iter().all(|&b| b == 0x5a));
        assert_ne!(unsafe { VirtualFree(base.add(PAGE).cast(), PAGE, MEM_DECOMMIT) }, 0);
        assert!(!super::copy_known(base, dst.as_mut_ptr(), 2 * PAGE));
        assert!(super::copy_known(base, dst.as_mut_ptr(), PAGE));
        assert!(!unsafe { VirtualAlloc(base.add(PAGE).cast(), PAGE, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        assert!(super::copy_known(base, dst.as_mut_ptr(), 2 * PAGE));
        assert!(dst[..PAGE].iter().all(|&b| b == 0x5a) && dst[PAGE..].iter().all(|&b| b == 0));
        unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
    }
}
