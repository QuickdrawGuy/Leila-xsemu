use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use crate::title_guards::{Code, as_known};

const SIZES: (usize, [u8; 5]) = (0xBF_B0D8, [0xE8, 0x63, 0x36, 0x66, 0x02]);
const SIZES_SET: usize = 0x325_E740;
const STORE: usize = 0x842_07DC;
const LOW: u32 = 0x10_0000;
const MEDIUM: u32 = 0x30_0000;
const ROOM_FOR: Code = (0x7_51C0, &[0x03, 0x0D, 0x46, 0x87, 0x39, 0x08, 0x8B, 0x05, 0x10, 0xB6, 0x3A, 0x08]);
const USED: usize = 0x840_D90C;

const TAKES: u64 = 40 << 20;
const SPARE: u64 = 512 << 20;

static BASE: OnceLock<usize> = OnceLock::new();
static ROOM_FOR_AS_WAS: AtomicUsize = AtomicUsize::new(0);
static MOST_USED: AtomicU32 = AtomicU32::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn store_for(level: u32, size: u32, free: Option<u64>) -> Option<u32> {
    (level == 0 && size == LOW && free.is_some_and(|f| f >= TAKES + SPARE)).then_some(MEDIUM)
}

fn number(base: usize, rva: usize) -> &'static AtomicU32 {
    unsafe { AtomicU32::from_ptr((base + rva) as *mut u32) }
}

extern "system" fn sizes(level: u32) {
    let Some(&base) = BASE.get() else { return };
    let title: extern "system" fn(u32) = unsafe { std::mem::transmute(base + SIZES_SET) };
    title(level);
    let store = number(base, STORE);
    let size = store.load(Ordering::Relaxed);
    match store_for(level, size, leila_gpu::cardmem::free()) {
        Some(more) => {
            store.store(more, Ordering::Relaxed);
            tracing::info!("ray scene: Medium's room for moving things at Low ({more:#x}, the title's {size:#x})");
        }
        None => tracing::info!("ray scene: the title's room for moving things ({size:#x}, level {level})"),
    }
}

fn asked(points: u32, used: u32, size: u32) {
    let wanted = used.saturating_add(points);
    MOST_USED.fetch_max(wanted, Ordering::Relaxed);
    if wanted > size {
        REFUSED.fetch_add(1, Ordering::Relaxed);
    }
}

extern "system" fn room_for(points: u32, more: u32) -> u8 {
    let title: extern "system" fn(u32, u32) -> u8 = unsafe { std::mem::transmute(ROOM_FOR_AS_WAS.load(Ordering::Acquire)) };
    if let Some(&base) = BASE.get() {
        let size = number(base, STORE).load(Ordering::Relaxed);
        asked(points, number(base, USED).load(Ordering::Relaxed), size);
        once_a_minute(size);
    }
    title(points, more)
}

fn once_a_minute(size: u32) {
    static START: OnceLock<Instant> = OnceLock::new();
    static MINUTE: AtomicU64 = AtomicU64::new(0);
    static SAID: AtomicU64 = AtomicU64::new(u64::MAX);
    let minute = START.get_or_init(Instant::now).elapsed().as_secs() / 60;
    if minute == MINUTE.load(Ordering::Relaxed) || MINUTE.swap(minute, Ordering::Relaxed) == minute {
        return;
    }
    let (most, refused) = (MOST_USED.load(Ordering::Relaxed), REFUSED.load(Ordering::Relaxed));
    let now = refused << 32 | u64::from(most);
    if SAID.swap(now, Ordering::Relaxed) != now {
        tracing::info!("ray scene: at most {most:#x} of {size:#x} asked for, {refused} things refused so far");
    }
}

pub fn install(hash: &str, base: usize) {
    if leila_core::switch::off("LEILA_RAY_ROOM") || hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    unsafe {
        if !as_known("ray scene", base, &[(SIZES.0, &SIZES.1), ROOM_FOR]) {
            return;
        }
        let _ = BASE.set(base);
        if let Err(e) = leila_loader::call_site(base + SIZES.0, &SIZES.1, sizes as *const () as usize) {
            tracing::warn!("ray scene: the title's room kept ({e})");
            return;
        }
        if let Err(e) = leila_loader::detour(base + ROOM_FOR.0, ROOM_FOR.1, &[2, 8], room_for as *const () as usize, &ROOM_FOR_AS_WAS) {
            tracing::warn!("ray scene: its use is not counted ({e})");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_name_what_they_should() {
        assert!(leila_loader::callhook::is_call_to(&SIZES.1, SIZES.0, SIZES_SET));
        let operand = |at: usize| {
            let reach = i32::from_le_bytes(ROOM_FOR.1[at..at + 4].try_into().unwrap());
            (ROOM_FOR.0 as i64 + at as i64 + 4 + i64::from(reach)) as usize
        };
        assert_eq!([operand(2), operand(8)], [USED, STORE]);
    }

    #[test]
    fn only_low_with_room_gets_more() {
        let enough = Some(TAKES + SPARE);
        assert_eq!(store_for(0, LOW, enough), Some(MEDIUM));
        assert_eq!(store_for(0, LOW, Some(TAKES + SPARE - 1)), None);
        assert_eq!(store_for(0, LOW, None), None);
        for (level, size) in [(1, MEDIUM), (2, MEDIUM), (3, 0x60_0000), (0, MEDIUM), (1, LOW)] {
            assert_eq!(store_for(level, size, enough), None, "{level}");
        }
    }

    #[test]
    fn the_highest_use_and_the_refusals_are_counted() {
        asked(10, 0x100, 0x200);
        asked(0x100, 0x100, 0x200);
        asked(1, 0x10, 0x200);
        assert_eq!((MOST_USED.load(Ordering::Relaxed), REFUSED.load(Ordering::Relaxed)), (0x200, 0));
        asked(u32::MAX, 0x1FF, 0x200);
        assert_eq!((MOST_USED.load(Ordering::Relaxed), REFUSED.load(Ordering::Relaxed)), (u32::MAX, 1));
    }
}
