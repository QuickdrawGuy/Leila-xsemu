use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use crate::title_guards::{Code, as_known};
use crate::trees::pointed_at;

const READ: Code = (0xB1_8F8C, &[0xC5, 0xFA, 0x10, 0x05, 0x44, 0xDF, 0x4A, 0x05]);
const FRAME: (usize, [u8; 5]) = (0xB1_8F14, [0xE8, 0x07, 0, 0, 0]);
const FRAME_CALLED: usize = 0xB1_8F20;

const FREE_FOR_MORE: u64 = 1 << 30;
const FREE_AT_LEAST: u64 = 640 << 20;
const SMALL_MB: u64 = 8_704;
const STEP: f32 = 0.125;
const STEP_EVERY_MS: u64 = 2_000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Choice {
    Off,
    Automatic,
    Always,
}

static BASE: OnceLock<usize> = OnceLock::new();
static CHOICE: OnceLock<Choice> = OnceLock::new();
static SCALE: OnceLock<usize> = OnceLock::new();
static WANTED: AtomicU32 = AtomicU32::new(0);

fn choice(word: Option<&str>) -> Choice {
    match word.map(|w| w.trim().to_ascii_lowercase()).as_deref() {
        Some("auto" | "automatic") => Choice::Automatic,
        Some("always" | "1" | "on") => Choice::Always,
        _ => Choice::Off,
    }
}

pub fn widths(drawn: i32, shown: i32) {
    WANTED.store(wanted(drawn, shown).to_bits(), Ordering::Relaxed);
}

fn wanted(drawn: i32, shown: i32) -> f32 {
    if drawn <= 0 || shown <= 0 { 1.0 } else { (shown as f32 / drawn as f32).clamp(1.0, 2.0) }
}

fn next(choice: Choice, now: f32, wanted: f32, free: Option<u64>, card_mb: Option<u64>) -> f32 {
    match choice {
        Choice::Off => 1.0,
        Choice::Always => wanted,
        Choice::Automatic => {
            let (Some(free), Some(card)) = (free, card_mb) else { return 1.0 };
            let step = match free {
                _ if card <= SMALL_MB => return 1.0,
                f if f < FREE_AT_LEAST => -2.0 * STEP,
                f if f >= FREE_FOR_MORE => STEP,
                _ => 0.0,
            };
            (now + step).clamp(1.0, wanted)
        }
    }
}

extern "system" fn frame() {
    beat();
    let Some(&base) = BASE.get() else { return };
    let title: extern "system" fn() = unsafe { std::mem::transmute(base + FRAME_CALLED) };
    title()
}

fn beat() {
    static START: OnceLock<Instant> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static CARD: OnceLock<Option<u64>> = OnceLock::new();
    let (Some(&at), Some(&choice)) = (SCALE.get(), CHOICE.get()) else { return };
    let ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    if ms < NEXT.load(Ordering::Relaxed) {
        return;
    }
    NEXT.store(ms + STEP_EVERY_MS, Ordering::Relaxed);
    let bits = WANTED.load(Ordering::Relaxed);
    let wanted = if bits == 0 { 1.0 } else { f32::from_bits(bits) };
    let scale = unsafe { AtomicU32::from_ptr(at as *mut u32) };
    let now = f32::from_bits(scale.load(Ordering::Relaxed));
    let card = || *CARD.get_or_init(leila_gpu::high_performance_adapter_vram_mb);
    let new = match choice {
        Choice::Automatic => next(choice, now, wanted, leila_gpu::cardmem::free(), card()),
        _ => next(choice, now, wanted, None, None),
    };
    if new != now {
        scale.store(new.to_bits(), Ordering::Relaxed);
        tracing::info!("texture scale: {new:.3} (the upscaler's {wanted:.3})");
    }
}

pub fn install(hash: &str, base: usize) {
    let choice = choice(std::env::var("LEILA_TEXTURE_SCALE").ok().as_deref());
    if choice == Choice::Off || hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    unsafe {
        if !as_known("texture scale", base, &[READ, (FRAME.0, &FRAME.1)]) {
            return;
        }
        let Ok(at) = leila_loader::near_data(base + READ.0, 4) else {
            tracing::warn!("texture scale: no room near the title's code, left at 1");
            return;
        };
        (at as *mut f32).write(1.0);
        let Some(new) = pointed_at(READ.1, base + READ.0, at) else { return };
        let _ = (BASE.set(base), CHOICE.set(choice), SCALE.set(at));
        let put = leila_loader::call_site(base + FRAME.0, &FRAME.1, frame as *const () as usize)
            .and_then(|()| leila_loader::patch(base + READ.0, READ.1, &new));
        match put {
            Ok(()) => tracing::info!("texture scale: {choice:?}"),
            Err(e) => tracing::warn!("texture scale: left at 1 ({e})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn the_call_names_the_function_that_reads_the_scale() {
        assert!(leila_loader::callhook::is_call_to(&FRAME.1, FRAME.0, FRAME_CALLED));
        assert_eq!(pointed_at(READ.1, READ.0, 0x5FC_6ED8).unwrap(), READ.1);
    }

    #[test]
    fn the_scale_wanted_follows_the_mode() {
        assert_eq!([wanted(1280, 2560), wanted(2560, 2560), wanted(2880, 2560), wanted(853, 2560)], [2.0, 1.0, 1.0, 2.0]);
        assert_eq!(wanted(1707, 2560), 2560.0 / 1707.0);
        assert_eq!([wanted(0, 2560), wanted(1280, 0), wanted(-1, -1)], [1.0; 3]);
    }

    #[test]
    fn words_that_are_none_leave_it_off() {
        assert_eq!([None, Some(""), Some("0"), Some("off"), Some("maybe")].map(choice), [Choice::Off; 5]);
        assert_eq!([choice(Some("Automatic")), choice(Some(" auto")), choice(Some("always"))], [Choice::Automatic, Choice::Automatic, Choice::Always]);
    }

    #[test]
    fn automatic_goes_up_slowly_and_comes_back_early() {
        let auto = |now, free, card| next(Choice::Automatic, now, 1.5, free, card);
        let big = Some(12_288);
        let mut scale = 1.0;
        for expected in [1.125, 1.25, 1.375, 1.5, 1.5] {
            scale = auto(scale, Some(GIB), big);
            assert_eq!(scale, expected);
        }
        assert_eq!(auto(1.5, Some(GIB - 1), big), 1.5);
        assert_eq!([auto(1.5, Some(FREE_AT_LEAST - 1), big), auto(1.125, Some(0), big)], [1.25, 1.0]);
        assert_eq!(next(Choice::Automatic, 2.0, 1.25, Some(GIB), big), 1.25);
        assert_eq!([auto(1.5, Some(8 * GIB), Some(8_192)), auto(1.5, None, big), auto(1.5, Some(GIB), None)], [1.0; 3]);
        assert_eq!(auto(1.0, Some(GIB), Some(10_240)), 1.125);
    }

    #[test]
    fn off_is_the_titles_and_always_the_upscalers() {
        assert_eq!(next(Choice::Off, 1.5, 2.0, Some(GIB), Some(24_576)), 1.0);
        assert_eq!(next(Choice::Always, 1.0, 1.7, None, None), 1.7);
    }
}
