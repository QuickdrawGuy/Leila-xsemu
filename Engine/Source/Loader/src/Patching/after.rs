use std::cell::RefCell;

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::detour::{DetourError, call_site};

#[derive(Clone, Copy)]
struct Site {
    callee: usize,
    after: fn(usize, usize),
    cookie: usize,
}

thread_local! {
    static UNDER_WAY: RefCell<Vec<(*const Site, usize, usize)>> = const { RefCell::new(Vec::new()) };
}

extern "C" fn enter(site: *const Site, back: usize, first: usize) -> usize {
    UNDER_WAY.with_borrow_mut(|calls| calls.push((site, back, first)));
    unsafe { (*site).callee }
}

extern "C" fn leave() -> usize {
    let (site, back, first) = UNDER_WAY.with_borrow_mut(|calls| calls.pop()).expect("a call that was entered");
    let site = unsafe { *site };
    (site.after)(first, site.cookie);
    back
}

unsafe extern "C" {
    fn leila_after_thunk();
}

std::arch::global_asm!(
    "
    .globl leila_after_thunk
    .def leila_after_thunk; .scl 2; .type 32; .endef
leila_after_thunk:
    push rcx
    push rdx
    push r8
    push r9
    sub rsp, 0x68
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    mov [rsp + 0x60], r10
    mov r8, rcx
    mov rdx, [rsp + 0x88]
    mov rcx, r11
    call {enter}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    mov r10, [rsp + 0x60]
    add rsp, 0x68
    pop r9
    pop r8
    pop rdx
    pop rcx
    lea r11, [rip + 2f]
    mov [rsp], r11
    jmp rax
2:
    sub rsp, 0x40
    mov [rsp + 0x20], rax
    movups [rsp + 0x28], xmm0
    call {leave}
    mov r11, rax
    mov rax, [rsp + 0x20]
    movups xmm0, [rsp + 0x28]
    add rsp, 0x40
    jmp r11
    ",
    enter = sym enter,
    leave = sym leave,
);

#[cfg(not(test))]
unsafe fn make_stub_executable(stub: usize, size: usize) -> bool {
    let mut was = 0u32;
    unsafe { VirtualProtect(stub as *const _, size, PAGE_EXECUTE_READ, &mut was) != 0 }
}

#[cfg(test)]
thread_local! {
    static FAIL_STUB_PROTECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn make_stub_executable(stub: usize, size: usize) -> bool {
    if FAIL_STUB_PROTECT.with(|fail| fail.get()) {
        return false;
    }
    let mut was = 0u32;
    unsafe { VirtualProtect(stub as *const _, size, PAGE_EXECUTE_READ, &mut was) != 0 }
}

pub unsafe fn call_after(target: usize, old: &[u8; 5], after: fn(usize, usize), cookie: usize) -> Result<(), DetourError> {
    const STUB: usize = 24;
    let callee = (target + 5).wrapping_add_signed(i32::from_le_bytes([old[1], old[2], old[3], old[4]]) as isize);
    let site_ptr = Box::into_raw(Box::new(Site { callee, after, cookie }));
    let mut code = [0xCCu8; STUB];
    code[..2].copy_from_slice(&[0x49, 0xBB]);
    code[2..10].copy_from_slice(&(site_ptr as usize as u64).to_le_bytes());
    code[10..12].copy_from_slice(&[0x48, 0xB8]);
    code[12..20].copy_from_slice(&(leila_after_thunk as *const () as u64).to_le_bytes());
    code[20..22].copy_from_slice(&[0xFF, 0xE0]);
    let res = unsafe {
        let stub = VirtualAlloc(std::ptr::null(), STUB, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
        if stub == 0 {
            Err(DetourError::NoRoom(target))
        } else {
            std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, STUB);
            if !make_stub_executable(stub, STUB) {
                Err(DetourError::Protect(stub))
            } else {
                FlushInstructionCache(GetCurrentProcess(), stub as *const _, STUB);
                call_site(target, old, stub)
            }
        }
    };
    if res.is_err() {
        unsafe { drop(Box::from_raw(site_ptr)) };
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static CALLBACK_SUM: AtomicUsize = AtomicUsize::new(0);

    fn record_cb(first: usize, cookie: usize) {
        CALLBACK_SUM.fetch_add(first.wrapping_add(cookie), Ordering::Relaxed);
    }

    #[test]
    fn enter_and_leave_handle_nested_calls_and_multithreaded_sites() {
        let outer = Site { callee: 0x1111, after: record_cb, cookie: 10 };
        let inner = Site { callee: 0x2222, after: record_cb, cookie: 20 };

        let before = CALLBACK_SUM.load(Ordering::Relaxed);
        assert_eq!(enter(&outer, 0xAAAA, 1), 0x1111);
        assert_eq!(enter(&inner, 0xBBBB, 2), 0x2222);
        assert_eq!(leave(), 0xBBBB);
        assert_eq!(leave(), 0xAAAA);
        assert_eq!(CALLBACK_SUM.load(Ordering::Relaxed) - before, (1 + 10) + (2 + 20));
    }
}

#[cfg(all(test, windows))]
mod stub_tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};

    fn read_stub(stub: usize) -> [u8; 24] {
        unsafe { std::slice::from_raw_parts(stub as *const u8, 24) }.try_into().expect("24 bytes")
    }

    fn after(_first: usize, _cookie: usize) {}

    #[test]
    fn call_after_patches_call_site_to_stub() {
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(page, 0);
            let rel = 0x10i32;
            let mut old = [0xE8u8; 5];
            old[1..].copy_from_slice(&rel.to_le_bytes());
            std::ptr::copy_nonoverlapping(old.as_ptr(), page as *mut u8, 5);
            *(page as *mut u8).add(5) = 0xC3;
            let mut was = 0u32;
            assert_ne!(VirtualProtect(page as *const _, 0x1000, PAGE_EXECUTE_READ, &mut was), 0);

            call_after(page, &old, after, 0).expect("a healthy page must protect");
            let bytes = std::slice::from_raw_parts(page as *const u8, 5);
            assert_eq!(bytes[0], 0xE8, "the call site is still a call");
            let stub = (page + 5).wrapping_add_signed(i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as isize);
            let code = read_stub(stub);
            assert_eq!(&code[..2], &[0x49, 0xBB]);
            assert_eq!(&code[10..12], &[0x48, 0xB8]);
            assert_eq!(&code[20..22], &[0xFF, 0xE0]);
            assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn call_after_returns_protect_and_leaves_call_site_unchanged() {
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(page, 0);
            let rel = 0x10i32;
            let mut old = [0xE8u8; 5];
            old[1..].copy_from_slice(&rel.to_le_bytes());
            std::ptr::copy_nonoverlapping(old.as_ptr(), page as *mut u8, 5);
            *(page as *mut u8).add(5) = 0xC3;
            let mut was = 0u32;
            assert_ne!(VirtualProtect(page as *const _, 0x1000, PAGE_EXECUTE_READ, &mut was), 0);

            FAIL_STUB_PROTECT.with(|fail| fail.set(true));
            let result = std::panic::catch_unwind(|| call_after(page, &old, after, 0));
            FAIL_STUB_PROTECT.with(|fail| fail.set(false));
            let err: DetourError = result
                .expect("the failed protect must be returned, not panicked on")
                .expect_err("a failed stub protect is an error");
            assert!(matches!(err, DetourError::Protect(_)), "unexpected error: {err:?}");
            assert_eq!(
                std::slice::from_raw_parts(page as *const u8, 5),
                &old,
                "the call site must be as it was"
            );
            assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
        }
    }
}
