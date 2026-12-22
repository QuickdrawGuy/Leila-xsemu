use std::sync::OnceLock;

const MIN_COPY: usize = 128;
const MIN_EQUAL: usize = 64;

#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".globl leila_sb_copy_range_start",
    "leila_sb_copy_range_start:",
    ".p2align 4",
    ".globl leila_sb_copy_avx512",
    "leila_sb_copy_avx512:",
    "mov r9, rcx",
    "and r9, 63",
    "jz leila_sb_c512_aligned",
    "mov r10, 64",
    "sub r10, r9",
    "cmp r10, r8",
    "cmova r10, r8",
    "mov r9, r10",
    "leila_sb_c512_h8:",
    "cmp r9, 8",
    "jb leila_sb_c512_htail",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp leila_sb_c512_h8",
    "leila_sb_c512_htail:",
    "test r9, 4",
    "jz leila_sb_c512_h4",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "leila_sb_c512_h4:",
    "test r9, 2",
    "jz leila_sb_c512_h2",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "leila_sb_c512_h2:",
    "test r9, 1",
    "jz leila_sb_c512_h1",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "inc rdx",
    "inc rcx",
    "leila_sb_c512_h1:",
    "sub r8, r10",
    "leila_sb_c512_aligned:",
    "cmp r8, 128",
    "jb leila_sb_c512_one",
    "leila_sb_c512_loop:",
    "vmovdqu64 zmm0, zmmword ptr [rdx]",
    "vmovdqu64 zmm1, zmmword ptr [rdx + 64]",
    "vmovdqa64 zmmword ptr [rcx], zmm0",
    "vmovdqa64 zmmword ptr [rcx + 64], zmm1",
    "add rdx, 128",
    "add rcx, 128",
    "sub r8, 128",
    "cmp r8, 128",
    "jae leila_sb_c512_loop",
    "leila_sb_c512_one:",
    "cmp r8, 64",
    "jb leila_sb_c512_tail",
    "vmovdqu64 zmm0, zmmword ptr [rdx]",
    "vmovdqa64 zmmword ptr [rcx], zmm0",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "leila_sb_c512_tail:",
    "mov r9, r8",
    "leila_sb_c512_t8:",
    "cmp r9, 8",
    "jb leila_sb_c512_ttail",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp leila_sb_c512_t8",
    "leila_sb_c512_ttail:",
    "test r9, 4",
    "jz leila_sb_c512_t4",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "leila_sb_c512_t4:",
    "test r9, 2",
    "jz leila_sb_c512_t2",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "leila_sb_c512_t2:",
    "test r9, 1",
    "jz leila_sb_c512_t1",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "leila_sb_c512_t1:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl leila_sb_copy_avx512_fault",
    "leila_sb_copy_avx512_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",

    ".p2align 4",
    ".globl leila_sb_copy_avx512_nt",
    "leila_sb_copy_avx512_nt:",
    "mov r9, rcx",
    "and r9, 63",
    "jz leila_sb_c512nt_aligned",
    "mov r10, 64",
    "sub r10, r9",
    "cmp r10, r8",
    "cmova r10, r8",
    "mov r9, r10",
    "leila_sb_c512nt_h8:",
    "cmp r9, 8",
    "jb leila_sb_c512nt_htail",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp leila_sb_c512nt_h8",
    "leila_sb_c512nt_htail:",
    "test r9, 4",
    "jz leila_sb_c512nt_h4",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "leila_sb_c512nt_h4:",
    "test r9, 2",
    "jz leila_sb_c512nt_h2",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "leila_sb_c512nt_h2:",
    "test r9, 1",
    "jz leila_sb_c512nt_h1",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "inc rdx",
    "inc rcx",
    "leila_sb_c512nt_h1:",
    "sub r8, r10",
    "leila_sb_c512nt_aligned:",
    "cmp r8, 128",
    "jb leila_sb_c512nt_one",
    "leila_sb_c512nt_loop:",
    "vmovdqu64 zmm0, zmmword ptr [rdx]",
    "vmovdqu64 zmm1, zmmword ptr [rdx + 64]",
    "vmovntdq zmmword ptr [rcx], zmm0",
    "vmovntdq zmmword ptr [rcx + 64], zmm1",
    "add rdx, 128",
    "add rcx, 128",
    "sub r8, 128",
    "cmp r8, 128",
    "jae leila_sb_c512nt_loop",
    "leila_sb_c512nt_one:",
    "cmp r8, 64",
    "jb leila_sb_c512nt_tail",
    "vmovdqu64 zmm0, zmmword ptr [rdx]",
    "vmovntdq zmmword ptr [rcx], zmm0",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "leila_sb_c512nt_tail:",
    "mov r9, r8",
    "leila_sb_c512nt_t8:",
    "cmp r9, 8",
    "jb leila_sb_c512nt_ttail",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp leila_sb_c512nt_t8",
    "leila_sb_c512nt_ttail:",
    "test r9, 4",
    "jz leila_sb_c512nt_t4",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "leila_sb_c512nt_t4:",
    "test r9, 2",
    "jz leila_sb_c512nt_t2",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "leila_sb_c512nt_t2:",
    "test r9, 1",
    "jz leila_sb_c512nt_t1",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "leila_sb_c512nt_t1:",
    "sfence",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl leila_sb_copy_avx512_nt_fault",
    "leila_sb_copy_avx512_nt_fault:",
    "sfence",
    "vzeroupper",
    "mov eax, 1",
    "ret",

    ".p2align 4",
    ".globl leila_sb_copy_avx2",
    "leila_sb_copy_avx2:",
    "mov r9, rcx",
    "and r9, 31",
    "jz leila_sb_c32_aligned",
    "mov r10, 32",
    "sub r10, r9",
    "cmp r10, r8",
    "cmova r10, r8",
    "mov r9, r10",
    "leila_sb_c32_h8:",
    "cmp r9, 8",
    "jb leila_sb_c32_htail",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp leila_sb_c32_h8",
    "leila_sb_c32_htail:",
    "test r9, 4",
    "jz leila_sb_c32_h4",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "leila_sb_c32_h4:",
    "test r9, 2",
    "jz leila_sb_c32_h2",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "leila_sb_c32_h2:",
    "test r9, 1",
    "jz leila_sb_c32_h1",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "inc rdx",
    "inc rcx",
    "leila_sb_c32_h1:",
    "sub r8, r10",
    "leila_sb_c32_aligned:",
    "cmp r8, 64",
    "jb leila_sb_c32_one",
    "leila_sb_c32_loop:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqa ymmword ptr [rcx], ymm0",
    "vmovdqa ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "cmp r8, 64",
    "jae leila_sb_c32_loop",
    "leila_sb_c32_one:",
    "cmp r8, 32",
    "jb leila_sb_c32_tail",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqa ymmword ptr [rcx], ymm0",
    "add rdx, 32",
    "add rcx, 32",
    "sub r8, 32",
    "leila_sb_c32_tail:",
    "mov r9, r8",
    "leila_sb_c32_t8:",
    "cmp r9, 8",
    "jb leila_sb_c32_ttail",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp leila_sb_c32_t8",
    "leila_sb_c32_ttail:",
    "test r9, 4",
    "jz leila_sb_c32_t4",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "leila_sb_c32_t4:",
    "test r9, 2",
    "jz leila_sb_c32_t2",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "leila_sb_c32_t2:",
    "test r9, 1",
    "jz leila_sb_c32_t1",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "leila_sb_c32_t1:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl leila_sb_copy_avx2_fault",
    "leila_sb_copy_avx2_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",

    ".p2align 4",
    ".globl leila_sb_copy_avx2_nt",
    "leila_sb_copy_avx2_nt:",
    "mov r9, rcx",
    "and r9, 31",
    "jz leila_sb_c32nt_aligned",
    "mov r10, 32",
    "sub r10, r9",
    "cmp r10, r8",
    "cmova r10, r8",
    "mov r9, r10",
    "leila_sb_c32nt_h8:",
    "cmp r9, 8",
    "jb leila_sb_c32nt_htail",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp leila_sb_c32nt_h8",
    "leila_sb_c32nt_htail:",
    "test r9, 4",
    "jz leila_sb_c32nt_h4",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "leila_sb_c32nt_h4:",
    "test r9, 2",
    "jz leila_sb_c32nt_h2",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "leila_sb_c32nt_h2:",
    "test r9, 1",
    "jz leila_sb_c32nt_h1",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "inc rdx",
    "inc rcx",
    "leila_sb_c32nt_h1:",
    "sub r8, r10",
    "leila_sb_c32nt_aligned:",
    "cmp r8, 64",
    "jb leila_sb_c32nt_one",
    "leila_sb_c32nt_loop:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovntdq ymmword ptr [rcx], ymm0",
    "vmovntdq ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    "sub r8, 64",
    "cmp r8, 64",
    "jae leila_sb_c32nt_loop",
    "leila_sb_c32nt_one:",
    "cmp r8, 32",
    "jb leila_sb_c32nt_tail",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovntdq ymmword ptr [rcx], ymm0",
    "add rdx, 32",
    "add rcx, 32",
    "sub r8, 32",
    "leila_sb_c32nt_tail:",
    "mov r9, r8",
    "leila_sb_c32nt_t8:",
    "cmp r9, 8",
    "jb leila_sb_c32nt_ttail",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    "sub r9, 8",
    "jmp leila_sb_c32nt_t8",
    "leila_sb_c32nt_ttail:",
    "test r9, 4",
    "jz leila_sb_c32nt_t4",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    "leila_sb_c32nt_t4:",
    "test r9, 2",
    "jz leila_sb_c32nt_t2",
    "movzx eax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    "leila_sb_c32nt_t2:",
    "test r9, 1",
    "jz leila_sb_c32nt_t1",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "leila_sb_c32nt_t1:",
    "sfence",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl leila_sb_copy_avx2_nt_fault",
    "leila_sb_copy_avx2_nt_fault:",
    "sfence",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    ".globl leila_sb_copy_range_end",
    "leila_sb_copy_range_end:",
    ".globl leila_sb_copy_fault",
    "leila_sb_copy_fault:",
    "sfence",
    "vzeroupper",
    "mov eax, 1",
    "ret",

    ".p2align 4",
    ".globl leila_sb_equal_avx512",
    "leila_sb_equal_avx512:",
    "cmp r8, 64",
    "jb leila_sb_e512_tail",
    "leila_sb_e512_loop:",
    "vmovdqu64 zmm0, zmmword ptr [rcx]",
    "vpcmpeqb k1, zmm0, zmmword ptr [rdx]",
    "kortestq k1, k1",
    "jnc leila_sb_e512_neq",
    "add rcx, 64",
    "add rdx, 64",
    "sub r8, 64",
    "cmp r8, 64",
    "jae leila_sb_e512_loop",
    "leila_sb_e512_tail:",
    "cmp r8, 8",
    "jb leila_sb_e512_bytes",
    "leila_sb_e512_q:",
    "mov rax, qword ptr [rcx]",
    "cmp rax, qword ptr [rdx]",
    "jne leila_sb_e512_neq",
    "add rcx, 8",
    "add rdx, 8",
    "sub r8, 8",
    "cmp r8, 8",
    "jae leila_sb_e512_q",
    "leila_sb_e512_bytes:",
    "test r8, r8",
    "jz leila_sb_e512_eq",
    "leila_sb_e512_b:",
    "mov al, byte ptr [rcx]",
    "cmp al, byte ptr [rdx]",
    "jne leila_sb_e512_neq",
    "inc rcx",
    "inc rdx",
    "dec r8",
    "jnz leila_sb_e512_b",
    "leila_sb_e512_eq:",
    "mov eax, 1",
    "vzeroupper",
    "ret",
    "leila_sb_e512_neq:",
    "xor eax, eax",
    "vzeroupper",
    "ret",

    ".p2align 4",
    ".globl leila_sb_equal_avx2",
    "leila_sb_equal_avx2:",
    "cmp r8, 32",
    "jb leila_sb_e32_tail",
    "leila_sb_e32_loop:",
    "vmovdqu ymm0, ymmword ptr [rcx]",
    "vpcmpeqb ymm0, ymm0, ymmword ptr [rdx]",
    "vpmovmskb eax, ymm0",
    "cmp eax, -1",
    "jne leila_sb_e32_neq",
    "add rcx, 32",
    "add rdx, 32",
    "sub r8, 32",
    "cmp r8, 32",
    "jae leila_sb_e32_loop",
    "leila_sb_e32_tail:",
    "cmp r8, 8",
    "jb leila_sb_e32_bytes",
    "leila_sb_e32_q:",
    "mov rax, qword ptr [rcx]",
    "cmp rax, qword ptr [rdx]",
    "jne leila_sb_e32_neq",
    "add rcx, 8",
    "add rdx, 8",
    "sub r8, 8",
    "cmp r8, 8",
    "jae leila_sb_e32_q",
    "leila_sb_e32_bytes:",
    "test r8, r8",
    "jz leila_sb_e32_eq",
    "leila_sb_e32_b:",
    "mov al, byte ptr [rcx]",
    "cmp al, byte ptr [rdx]",
    "jne leila_sb_e32_neq",
    "inc rcx",
    "inc rdx",
    "dec r8",
    "jnz leila_sb_e32_b",
    "leila_sb_e32_eq:",
    "mov eax, 1",
    "vzeroupper",
    "ret",
    "leila_sb_e32_neq:",
    "xor eax, eax",
    "vzeroupper",
    "ret",
);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn leila_sb_copy_avx512(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn leila_sb_copy_avx512_nt(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn leila_sb_copy_avx2(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn leila_sb_copy_avx2_nt(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn leila_sb_equal_avx512(a: *const u8, b: *const u8, len: usize) -> u32;
    fn leila_sb_equal_avx2(a: *const u8, b: *const u8, len: usize) -> u32;
    static leila_sb_copy_range_start: u8;
    static leila_sb_copy_range_end: u8;
    static leila_sb_copy_fault: u8;
}

#[cfg(target_arch = "x86_64")]
fn install_copy_fault_handler() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_IN_PAGE_ERROR, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_copy_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        unsafe {
            let r = &*(*info).ExceptionRecord;
            let code = r.ExceptionCode;
            if code != EXCEPTION_ACCESS_VIOLATION as NTSTATUS && code != EXCEPTION_IN_PAGE_ERROR as NTSTATUS {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let context = &mut *(*info).ContextRecord;
            let rip = context.Rip as usize;
            let start = std::ptr::addr_of!(leila_sb_copy_range_start) as usize;
            let end = std::ptr::addr_of!(leila_sb_copy_range_end) as usize;
            if rip < start || rip >= end {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            context.Rip = std::ptr::addr_of!(leila_sb_copy_fault) as u64;
            EXCEPTION_CONTINUE_EXECUTION
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_copy_fault));
    });
}

pub(crate) fn can_copy_upload() -> bool {
    let (avx512, avx2) = features();
    avx512 || avx2
}

#[cfg(target_arch = "x86_64")]
pub(crate) unsafe fn copy_upload_safe(src: *const u8, dst: *mut u8, len: usize) -> bool {
    let (avx512, avx2) = features();
    if !avx512 && !avx2 {
        return false;
    }
    install_copy_fault_handler();
    let result = match (avx512, avx2) {
        (true, _) => unsafe { leila_sb_copy_avx512(dst, src, len) },
        (false, true) => unsafe { leila_sb_copy_avx2(dst, src, len) },
        _ => return false,
    };
    result == 0
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) unsafe fn copy_upload_safe(src: *const u8, dst: *mut u8, len: usize) -> bool {
    let _ = (src, dst, len);
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Avx512,
    Avx2,
    Scalar,
}

fn features() -> (bool, bool) {
    static F: OnceLock<(bool, bool)> = OnceLock::new();
    #[cfg(target_arch = "x86_64")]
    {
        *F.get_or_init(|| {
            (
                std::arch::is_x86_feature_detected!("avx512f") && std::arch::is_x86_feature_detected!("avx512bw"),
                std::arch::is_x86_feature_detected!("avx2"),
            )
        })
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        *F.get_or_init(|| (false, false))
    }
}

fn level(need: bool) -> Level {
    let (avx512, avx2) = features();
    if avx512 && need {
        Level::Avx512
    } else if avx2 {
        Level::Avx2
    } else {
        Level::Scalar
    }
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "LEILA_SIMD_BYTES", "SIMD byte equality and copy kernels")
}

#[inline]
pub(crate) fn equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if a.len() < MIN_EQUAL || !enabled() {
        return a == b;
    }
    equal_simd(a, b)
}

fn equal_simd(a: &[u8], b: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    match level(true) {
        Level::Avx512 => {
            return unsafe { leila_sb_equal_avx512(a.as_ptr(), b.as_ptr(), a.len()) != 0 };
        }
        Level::Avx2 => {
            return unsafe { leila_sb_equal_avx2(a.as_ptr(), b.as_ptr(), a.len()) != 0 };
        }
        Level::Scalar => {}
    }
    a == b
}

#[inline]
pub(crate) unsafe fn copy(src: *const u8, dst: *mut u8, len: usize) {
    if len < MIN_COPY || !enabled() {
        unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
        return;
    }
    unsafe { copy_simd_method(src, dst, len, false) };
}

unsafe fn copy_simd_method(src: *const u8, dst: *mut u8, len: usize, nt: bool) {
    #[cfg(target_arch = "x86_64")]
    {
        let (avx512, avx2) = features();
        let stream = nt && !crate::host::on_wine();
        match (avx512, avx2, stream) {
            (true, _, false) => {
                unsafe { leila_sb_copy_avx512(dst, src, len) };
                return;
            }
            (true, _, true) => {
                unsafe { leila_sb_copy_avx512_nt(dst, src, len) };
                return;
            }
            (false, true, false) => {
                unsafe { leila_sb_copy_avx2(dst, src, len) };
                return;
            }
            (false, true, true) => {
                unsafe { leila_sb_copy_avx2_nt(dst, src, len) };
                return;
            }
            _ => {}
        }
    }
    unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
}

#[cfg(test)]
pub(crate) unsafe fn copy_forced(src: *const u8, dst: *mut u8, len: usize, level: u8, nt: bool) {
    #[cfg(target_arch = "x86_64")]
    {
        let (avx512, avx2) = features();
        match (level, nt) {
            (2, false) if avx512 => unsafe {
                leila_sb_copy_avx512(dst, src, len);
            },
            (2, true) if avx512 => unsafe {
                leila_sb_copy_avx512_nt(dst, src, len);
            },
            (1, false) if avx2 => unsafe {
                leila_sb_copy_avx2(dst, src, len);
            },
            (1, true) if avx2 => unsafe {
                leila_sb_copy_avx2_nt(dst, src, len);
            },
            _ => unsafe { std::ptr::copy_nonoverlapping(src, dst, len) },
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (level, nt);
        unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
    }
}

#[cfg(test)]
pub(crate) fn equal_forced(a: &[u8], b: &[u8], level: u8) -> bool {
    assert_eq!(a.len(), b.len());
    #[cfg(target_arch = "x86_64")]
    {
        let (avx512, avx2) = features();
        match level {
            2 if avx512 => return unsafe { leila_sb_equal_avx512(a.as_ptr(), b.as_ptr(), a.len()) != 0 },
            1 if avx2 => return unsafe { leila_sb_equal_avx2(a.as_ptr(), b.as_ptr(), a.len()) != 0 },
            _ => {}
        }
    }
    let _ = level;
    a == b
}

#[cfg(test)]
pub(crate) fn levels() -> Vec<u8> {
    let (avx512, avx2) = features();
    let mut v = vec![0u8];
    if avx2 {
        v.push(1);
    }
    if avx512 {
        v.push(2);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn equal_matches_slice_equality_for_every_length_and_alignment() {
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let len_max = 600;
        let src: Vec<u8> = (0..len_max + 256).map(|_| next(&mut state) as u8).collect();
        for &lvl in &levels() {
            for len in 0..=len_max {
                for off in [0usize, 1, 7, 15, 16, 31, 32, 33, 63, 64, 65] {
                    let a = &src[off..off + len];
                    let mut b = a.to_vec();
                    assert!(equal_forced(a, &b, lvl), "lvl {lvl} off {off} len {len} equal");
                    if len > 0 {
                        for &at in &[0usize, len / 2, len - 1] {
                            b[at] ^= 0x40;
                            assert!(!equal_forced(a, &b, lvl), "lvl {lvl} off {off} len {len} diff at {at}");
                            b[at] ^= 0x40;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn copy_matches_library_for_every_length_and_alignment() {
        let mut state = 0xDEAD_BEEF_CAFE_BABEu64;
        let len_max = 600;
        let src: Vec<u8> = (0..len_max + 128).map(|_| next(&mut state) as u8).collect();
        for &lvl in &levels() {
            for &nt in &[false, true] {
                for len in 0..=len_max {
                    for &soff in &[0usize, 1, 13, 31, 32, 45, 63, 64] {
                        for &doff in &[0usize, 1, 5, 31, 32, 63, 64] {
                            let mut dst = vec![0xAAu8; len_max + 128];
                            let expected = {
                                let mut e = vec![0xAAu8; len_max + 128];
                                e[doff..doff + len].copy_from_slice(&src[soff..soff + len]);
                                e
                            };
                            unsafe { copy_forced(src.as_ptr().add(soff), dst.as_mut_ptr().add(doff), len, lvl, nt) };
                            assert_eq!(dst, expected, "lvl {lvl} nt {nt} len {len} soff {soff} doff {doff}");
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn kernels_never_read_or_write_past_len() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect,
        };
        let page = 4096usize;
        let map = |protect: u32| -> *mut u8 {
            let p = unsafe { VirtualAlloc(std::ptr::null(), 2 * page, MEM_COMMIT | MEM_RESERVE, protect) };
            assert!(!p.is_null());
            p.cast()
        };
        let a = map(PAGE_READWRITE);
        let b = map(PAGE_READWRITE);
        let dst = map(PAGE_READWRITE);
        for p in [a, b, dst] {
            let mut old = 0u32;
            assert_ne!(unsafe { VirtualProtect(p.add(page).cast(), page, PAGE_NOACCESS, &mut old) }, 0);
        }
        unsafe {
            for i in 0..page {
                a.add(i).write((i * 7 + 3) as u8);
            }
            std::ptr::copy_nonoverlapping(a, b, page);
        }
        for &lvl in &levels() {
            for len in [64usize, 65, 127, 128, 129, 255, 256, 511, 512, 1000, 4096] {
                let start = page - len;
                let sa = unsafe { std::slice::from_raw_parts(a.add(start), len) };
                let sb = unsafe { std::slice::from_raw_parts(b.add(start), len) };
                assert!(equal_forced(sa, sb, lvl), "lvl {lvl} len {len}");
                let mut sbm = sb.to_vec();
                sbm[0] ^= 1;
                assert!(!equal_forced(sa, &sbm, lvl));
                sbm[0] ^= 1;
                assert!(equal_forced(sa, &sbm, lvl));
                for &nt in &[false, true] {
                    unsafe { copy_forced(a.add(start), dst.add(start), len, lvl, nt) };
                    let got = unsafe { std::slice::from_raw_parts(dst.add(start), len) };
                    assert_eq!(got, sa, "lvl {lvl} nt {nt} len {len}");
                }
            }
        }
        unsafe {
            for p in [a, b, dst] {
                VirtualFree(p.cast(), 0, MEM_RELEASE);
            }
        }
    }

    #[test]
    fn forced_levels_cover_what_the_cpu_has() {
        let lv = levels();
        assert_eq!(lv[0], 0);
        if lv.contains(&1) {
            assert!(std::arch::is_x86_feature_detected!("avx2"));
        }
        if lv.contains(&2) {
            assert!(std::arch::is_x86_feature_detected!("avx512bw"));
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore = "microbenchmark: run in debug with -- --ignored --nocapture"]
    fn bench_copy_and_equal() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualAlloc, VirtualFree,
        };
        let big = 64usize << 20;
        let normal = unsafe {
            VirtualAlloc(std::ptr::null(), big, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
        } as *mut u8;
        let wc = unsafe {
            VirtualAlloc(std::ptr::null(), big, MEM_COMMIT | MEM_RESERVE, PAGE_WRITECOMBINE)
        } as *mut u8;
        assert!(!normal.is_null());
        eprintln!("wc alloc: {}", if wc.is_null() { "failed" } else { "ok" });
        let src = vec![0x5Au8; big];
        for (name, dst) in [("normal", normal), ("wc", wc)] {
            if dst.is_null() {
                continue;
            }
            for size in [4096usize, 65536, 1 << 20, 16 << 20] {
                let iters = (64 << 20) / size;
                let mut line = format!("{name} {size}:");
                for (mname, lvl, nt) in [
                    ("rep", 255u8, false),
                    ("libc", 0u8, false),
                    ("avx2", 1u8, false),
                    ("avx2nt", 1u8, true),
                    ("avx512", 2u8, false),
                    ("avx512nt", 2u8, true),
                ] {
                    let (avx512, avx2) = features();
                    if (lvl == 1 && !avx2) || (lvl == 2 && !avx512) {
                        continue;
                    }
                    let f = |d: *mut u8, s: *const u8, n: usize| unsafe {
                        if lvl == 255 {
                            unsafe extern "C" {
                                fn leila_read_in_place(dst: *mut u8, src: *const u8, len: usize) -> u32;
                            }
                            leila_read_in_place(d, s, n);
                        } else if lvl == 0 {
                            std::ptr::copy_nonoverlapping(s, d, n);
                        } else {
                            copy_forced(s, d, n, lvl, nt);
                        }
                    };
                    unsafe { std::ptr::write_bytes(dst, 0, size) };
                    f(dst, src.as_ptr(), size);
                    assert_eq!(unsafe { *dst.add(size - 1) }, 0x5A, "{mname}");
                    let mut best = f64::MAX;
                    for _ in 0..3 {
                        let t = std::time::Instant::now();
                        for _ in 0..iters {
                            f(std::hint::black_box(dst), std::hint::black_box(src.as_ptr()), std::hint::black_box(size));
                        }
                        best = best.min(t.elapsed().as_secs_f64() / iters as f64);
                    }
                    line.push_str(&format!(
                        " {mname}={:.1}us({:.0}GB/s)",
                        best * 1e6,
                        size as f64 / best / 1e9
                    ));
                }
                eprintln!("{line}");
            }
        }
        let a = vec![0x33u8; 16 << 20];
        let b = a.clone();
        for size in [65536usize, 1 << 20, 16 << 20] {
            let iters = (128 << 20) / size;
            let mut line = format!("eq {size}:");
            for (mname, lvl) in [("libc", 0u8), ("avx2", 1u8), ("avx512", 2u8)] {
                let (avx512, avx2) = features();
                if (lvl == 1 && !avx2) || (lvl == 2 && !avx512) {
                    continue;
                }
                let f = |x: &[u8], y: &[u8]| -> bool {
                    if lvl == 0 {
                        x == y
                    } else {
                        equal_forced(x, y, lvl)
                    }
                };
                assert!(f(&a[..size], &b[..size]));
                let mut best = f64::MAX;
                for _ in 0..3 {
                    let t = std::time::Instant::now();
                    let mut acc = 0u64;
                    for _ in 0..iters {
                        if f(std::hint::black_box(&a[..size]), std::hint::black_box(&b[..size])) {
                            acc += 1;
                        }
                    }
                    std::hint::black_box(acc);
                    best = best.min(t.elapsed().as_secs_f64() / iters as f64);
                }
                line.push_str(&format!(
                    " {mname}={:.1}us({:.0}GB/s)",
                    best * 1e6,
                    2.0 * size as f64 / best / 1e9
                ));
            }
            eprintln!("{line}");
        }
        unsafe {
            VirtualFree(normal.cast(), 0, MEM_RELEASE);
            if !wc.is_null() {
                VirtualFree(wc.cast(), 0, MEM_RELEASE);
            }
        }
    }
}
