use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::title_guards::{Code, all_or_none, as_known, counted};

const TINT: Code = (0x50E_B9D1, &[0xFF, 0xC0, 0xE9, 0x37, 0xFE, 0xFF, 0xFF]);
const TINT_NEXT: Code = (0x50E_B80F, &[0x44, 0x21, 0xD0, 0x48, 0x8D, 0x1C, 0xC0]);
const TINT_OUT: Code = (0x50E_B910, &[0x48, 0x83, 0xC4, 0x28, 0x5B, 0x5D, 0x5F, 0x5E]);
const FIRST: Code = (0x1_C651, &[0x45, 0x85, 0xC0, 0x75, 0x0F, 0xFF, 0xC1, 0xEB, 0xAD]);
const FIRST_NEXT: Code = (0x1_C607, &[0x21, 0xD1, 0x4C, 0x69, 0xC1, 0x10, 0x05]);
const FIRST_OUT: Code = (0x1_C665, &[0x48, 0x83, 0xC3, 0x28, 0x4C, 0x39, 0xF3]);
const SECOND: Code = (0x73F8, &[0x45, 0x85, 0xDB, 0x75, 0x07, 0x41, 0xFF, 0xC2, 0xEB, 0xAF]);
const SECOND_NEXT: Code = (0x73B1, &[0x45, 0x21, 0xC2, 0x4D, 0x69, 0xDA, 0x10, 0x05]);
const SECOND_OUT: Code = (0x7404, &[0x48, 0x81, 0xC4, 0x98, 0, 0, 0, 0x5B]);

static TO: [AtomicUsize; 6] = [const { AtomicUsize::new(0) }; 6];
static ROUNDS: AtomicU64 = AtomicU64::new(0);

extern "system" fn went_round() {
    if let Some(n) = counted(&ROUNDS) {
        tracing::warn!(count = n, "a search in a full table was ended after one round, where the title would have searched for ever");
    }
}

unsafe extern "C" {
    fn leila_search_tint();
    fn leila_search_first();
    fn leila_search_second();
}

std::arch::global_asm!(
    "
    .globl leila_search_tint
    .globl leila_search_first
    .globl leila_search_second
leila_search_tint:
    inc eax
    mov r11d, ecx
    shr r11d, 16
    xor r11d, ecx
    imul r11d, r11d, 0x85EBCA6B
    mov r14d, r11d
    shr r14d, 13
    xor r11d, r14d
    imul r11d, r11d, 0xC2B2AE35
    mov r14d, r11d
    shr r14d, 16
    xor r11d, r14d
    shr r11d, 7
    xor r11d, eax
    test r11d, r10d
    jz 2f
    jmp qword ptr [rip + {to}]
2:
    sub rsp, 0x20
    call {round}
    add rsp, 0x20
    jmp qword ptr [rip + {to} + 8]
leila_search_first:
    test r8d, r8d
    jnz 3f
    inc ecx
    mov r9d, ecx
    xor r9d, ebp
    test r9d, edx
    jz 2f
    jmp qword ptr [rip + {to} + 16]
2:
    sub rsp, 0x20
    call {round}
    add rsp, 0x20
3:
    jmp qword ptr [rip + {to} + 24]
leila_search_second:
    test r11d, r11d
    jnz 3f
    inc r10d
    mov r11d, edx
    shr r11d, 7
    xor r11d, r10d
    test r11d, r8d
    jz 2f
    jmp qword ptr [rip + {to} + 32]
2:
    sub rsp, 0x20
    call {round}
    add rsp, 0x20
    xor eax, eax
3:
    jmp qword ptr [rip + {to} + 40]
    ",
    to = sym TO,
    round = sym went_round,
);

unsafe fn put(base: usize) -> bool {
    let on = [TINT_NEXT, TINT_OUT, FIRST_NEXT, FIRST_OUT, SECOND_NEXT, SECOND_OUT];
    let places = [TINT, FIRST, SECOND];
    if !unsafe { as_known("table searches", base, &places) && as_known("table searches", base, &on) } {
        return false;
    }
    for (to, (rva, _)) in TO.iter().zip(on) {
        to.store(base + rva, Ordering::Release);
    }
    let code = [leila_search_tint, leila_search_first, leila_search_second].map(|f| f as *const () as usize);
    let done = unsafe {
        all_or_none(base, places, |i, at| leila_loader::replace(at, places[i].1, code[i]))
    };
    match &done {
        Ok(()) => tracing::info!("table searches: three end after one round"),
        Err(e) => tracing::warn!("table searches: as the title has them ({e})"),
    }
    done.is_ok()
}

pub(crate) fn install(hash: &str, base: usize) {
    if hash == crate::hooks::RETAIL_BUILD && !leila_core::switch::off("LEILA_SEARCH_BOUND") {
        unsafe { put(base) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_guards::copied;

    #[test]
    fn all_three_places_or_none() {
        copied::refuses_any_other_byte(
            &[TINT, TINT_NEXT, TINT_OUT, FIRST, FIRST_NEXT, FIRST_OUT, SECOND, SECOND_NEXT, SECOND_OUT],
            put,
        );
        let near = |code: Code, at: usize| (code.0 + at + 1).wrapping_add_signed(code.1[at] as i8 as isize);
        assert_eq!((near(FIRST, 4), near(FIRST, 8)), (FIRST_OUT.0, FIRST_NEXT.0));
        assert_eq!((near(SECOND, 4), near(SECOND, 9)), (SECOND_OUT.0, SECOND_NEXT.0));
        let far = i32::from_le_bytes(TINT.1[3..].try_into().unwrap());
        assert_eq!((TINT.0 + 7).wrapping_add_signed(far as isize), TINT_NEXT.0);
    }

    fn tint_group(key: u32) -> u32 {
        let mut h = (key ^ (key >> 16)).wrapping_mul(0x85EB_CA6B);
        h = (h ^ (h >> 13)).wrapping_mul(0xC2B2_AE35);
        (h ^ (h >> 16)) >> 7
    }

    #[test]
    fn every_group_is_looked_at_once() {
        const IN: [u8; 8] = [0x53, 0x55, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x20];
        const OUT: [u8; 11] = [0x48, 0x83, 0xC4, 0x20, 0x89, 0xD8, 0x41, 0x5E, 0x5D, 0x5B, 0xC3];
        let make = |set: &[u8], head: &[u8], quiet: &[u8]| {
            let mut code = IN.to_vec();
            code.extend([0x31, 0xDB]);
            code.extend(set);
            let next = code.len();
            code.extend([0xFF, 0xC3]);
            code.extend(head);
            code.extend(quiet);
            code.extend([0xFF, 0x25, 0, 0, 0, 0]);
            let step = code.len();
            code.extend([0; 8]);
            let out = code.len();
            code.extend(OUT);
            (code, next, step, out)
        };
        let run = |which: usize, code: unsafe extern "C" fn(), (bytes, next, step, out): (Vec<u8>, usize, usize, usize), key: u32, start: u32, mask: u32| {
            let base = copied::image(&[(0, bytes.leak())]);
            unsafe { ((base + step) as *mut usize).write_unaligned(code as *const () as usize) };
            TO[which * 2].store(base + next, Ordering::Release);
            TO[which * 2 + 1].store(base + out, Ordering::Release);
            let f: extern "system" fn(u32, u32, u32) -> u32 = unsafe { std::mem::transmute(base) };
            f(key, start, mask)
        };
        for mask in [0u32, 1, 7, 255] {
            for key in [1u32, 0xDEAD_BEEF, 0x7FFF_FFFF, 0xFFFF_FFFF] {
                let rounds = ROUNDS.load(Ordering::Relaxed);
                let tint = make(&[0x89, 0xD0, 0x45, 0x89, 0xC2], &[0x44, 0x21, 0xD0], &[]);
                assert_eq!(run(0, leila_search_tint, tint, key, tint_group(key), mask), mask + 1);
                let first = make(&[0x89, 0xD5, 0x89, 0xD1, 0x44, 0x89, 0xC2], &[0x21, 0xD1], &[0x45, 0x31, 0xC0]);
                assert_eq!(run(1, leila_search_first, first, key, key >> 7, mask), mask + 1);
                let second = make(&[0x41, 0x89, 0xD2, 0x89, 0xCA], &[0x45, 0x21, 0xC2], &[0x45, 0x31, 0xDB]);
                assert_eq!(run(2, leila_search_second, second, key, key >> 7, mask), mask + 1);
                assert_eq!(ROUNDS.load(Ordering::Relaxed), rounds + 3);
                let first = make(&[0x89, 0xD5, 0x89, 0xD1, 0x44, 0x89, 0xC2], &[0x21, 0xD1], &[0x41, 0xB8, 1, 0, 0, 0]);
                assert_eq!(run(1, leila_search_first, first, key, key >> 7, mask), 1);
                let second = make(&[0x41, 0x89, 0xD2, 0x89, 0xCA], &[0x45, 0x21, 0xC2], &[0x41, 0xBB, 1, 0, 0, 0]);
                assert_eq!(run(2, leila_search_second, second, key, key >> 7, mask), 1);
                assert_eq!(ROUNDS.load(Ordering::Relaxed), rounds + 3);
            }
        }
    }
}
