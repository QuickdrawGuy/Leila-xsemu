use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::title_guards::{Code, as_known};

const SET: (usize, [u8; 5]) = (0x3C1_6553, [0xE8, 0x28, 0xD1, 0, 0]);
const SET_VALUES: usize = 0x3C2_3680;
const CLEAR: (usize, [u8; 5]) = (0x3C0_670A, [0xE8, 0x31, 0xF8, 0x02, 0]);
const CLEAR_VALUES: usize = 0x3C3_5F40;
const PHONE: u32 = 0x89FC_4A95;
const SET_NOW: usize = 0xAB4_BB04;
const ANEW: usize = 0x765_9800;

const SPACING: Code = (0x1EE_803F, &[0x44, 0x8B, 0x3D, 0x42, 0x5C, 0xC6, 0x04]);
const SPACING_COMPARED: Code = (0x1EE_805E, &[0x41, 0x39, 0xF7, 0x44, 0x0F, 0x43, 0xFE]);
const SPACING_STARTS: Code = (0x6B4_DC88, &[0x20, 0, 0, 0]);
const SPACING_FIXED: [u8; 7] = [0x41, 0xBF, 0x20, 0, 0, 0, 0x90];

static BASE: OnceLock<usize> = OnceLock::new();
static PHONE_INDEX: AtomicI32 = AtomicI32::new(-1);

fn is_phones(now: i32, phones: i32) -> bool {
    now >= 0 && now == phones
}

fn number(base: usize, rva: usize) -> &'static AtomicI32 {
    unsafe { AtomicI32::from_ptr((base + rva) as *mut i32) }
}

extern "system" fn set_values(name: u32) {
    let Some(&base) = BASE.get() else { return };
    let title: extern "system" fn(u32) = unsafe { std::mem::transmute(base + SET_VALUES) };
    let anew = number(base, ANEW).load(Ordering::Relaxed);
    title(name);
    if name == PHONE {
        PHONE_INDEX.store(number(base, SET_NOW).load(Ordering::Relaxed), Ordering::Relaxed);
        number(base, ANEW).store(anew, Ordering::Relaxed);
    }
}

extern "system" fn clear_values() {
    let Some(&base) = BASE.get() else { return };
    let title: extern "system" fn() = unsafe { std::mem::transmute(base + CLEAR_VALUES) };
    let anew = number(base, ANEW).load(Ordering::Relaxed);
    let phones = is_phones(number(base, SET_NOW).load(Ordering::Relaxed), PHONE_INDEX.load(Ordering::Relaxed));
    title();
    if phones {
        number(base, ANEW).store(anew, Ordering::Relaxed);
    }
}

fn phone(base: usize) {
    let places: [Code; 2] = [(SET.0, &SET.1), (CLEAR.0, &CLEAR.1)];
    let _ = BASE.set(base);
    let put = unsafe {
        if !as_known("phone brightness", base, &places) {
            return;
        }
        crate::title_guards::all_or_none(base, places, |i, at| match i {
            0 => leila_loader::call_site(at, &SET.1, set_values as *const () as usize),
            _ => leila_loader::call_site(at, &CLEAR.1, clear_values as *const () as usize),
        })
    };
    match put {
        Ok(()) => tracing::info!("phone brightness: kept steady"),
        Err(e) => tracing::warn!("phone brightness: left as the title has it ({e})"),
    }
}

fn probes(base: usize) {
    unsafe {
        if !as_known("probe spacing", base, &[SPACING, SPACING_COMPARED, SPACING_STARTS]) {
            return;
        }
        match leila_loader::patch(base + SPACING.0, SPACING.1, &SPACING_FIXED) {
            Ok(()) => tracing::info!("probe spacing: the level's own after every change"),
            Err(e) => tracing::warn!("probe spacing: left as the title has it ({e})"),
        }
    }
}

pub fn install(hash: &str, base: usize) {
    if hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    if !leila_core::switch::off("LEILA_PHONE_STEADY") {
        phone(base);
    }
    if leila_core::switch::on("LEILA_PROBE_SPACING") {
        probes(base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_name_the_two_functions() {
        for ((rva, call), to) in [(SET, SET_VALUES), (CLEAR, CLEAR_VALUES)] {
            assert!(leila_loader::callhook::is_call_to(&call, rva, to), "{rva:#x}");
        }
    }

    #[test]
    fn only_the_phones_set_is_the_phones() {
        assert!(is_phones(4, 4) && is_phones(0, 0));
        assert!(!is_phones(5, 4) && !is_phones(-1, 4) && !is_phones(4, -1) && !is_phones(-1, -1));
    }

    #[test]
    fn the_spacing_read_is_of_the_number_that_starts_at_32() {
        let reach = i32::from_le_bytes(SPACING.1[3..].try_into().unwrap());
        assert_eq!((SPACING.0 as i64 + 7 + i64::from(reach)) as usize, SPACING_STARTS.0);
        assert_eq!(SPACING_FIXED[2..6], *SPACING_STARTS.1);
        assert_eq!(SPACING_FIXED.len(), SPACING.1.len());
    }
}
