use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::OnceLock;

use leila_loader::callhook::{Regs, hook_entry};

const Q3: usize = 0x06B4_DA60;
const Q3_ROUGH: [usize; 2] = [Q3 + 0x60, Q3 + 0x70];
const Q3_REMAP: [usize; 3] = [Q3 + 0x80, Q3 + 0x90, Q3 + 0xA0];
const LIVE_ROUGH: [usize; 3] = [0x06B4_DF70, 0x06B4_DF80, 0x06B4_DF90];
const LIVE_REMAP: [usize; 3] = [0x0876_E160, 0x0876_E170, 0x0876_E180];
const GI_TIER: usize = 0x06B4_DEF4;
const SR_UPSCALE: usize = 0x06B4_DF58;
const TILE_BUF_A: usize = 0x0876_E640;
const TILE_VIEW_A: usize = 0x0876_E660;
const TILE_BUF_B: usize = 0x0876_E680;
const TILE_VIEW_B: usize = 0x0876_E6A0;
const SR_RESET: usize = 0x01EE_A9E0;
const SR_RESET_ENTRY: [u8; 7] = [0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const SR_DESTROY: usize = 0x0358_D170;
const SR_DESTROY_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28,
];
const SAFE_ROUGH: [f32; 4] = [1.0, 2.0, 1.0, 1.0];
const SAFE_REMAP: [f32; 4] = [0.0, 0.25, 0.0, 0.0];

static BASE: AtomicUsize = AtomicUsize::new(0);
static UPSCALE_OK: AtomicBool = AtomicBool::new(false);
static LIVE_FIXES: AtomicU32 = AtomicU32::new(0);
static DOUBLE_FREES: AtomicU32 = AtomicU32::new(0);
static OWN: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

fn keeps_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_REFLECTION_TILES"))
}

fn enabled_of(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled_of(std::env::var("LEILA_RT_FULLRES_REFLECTIONS").ok().as_deref()))
}

fn guarding(fullres: bool, raw: bool) -> bool {
    fullres || raw
}

fn at<T: Copy>(base: usize, rva: usize) -> *mut T {
    (base + rva) as *mut T
}

unsafe fn read<T: Copy>(base: usize, rva: usize) -> T {
    unsafe { at::<T>(base, rva).read_volatile() }
}

unsafe fn write<T: Copy + PartialEq>(base: usize, rva: usize, v: T) {
    unsafe {
        if at::<T>(base, rva).read_volatile() != v {
            at::<T>(base, rva).write_volatile(v);
        }
    }
}

fn degenerate(v: [f32; 4]) -> bool {
    (v[1] - v[0]).abs() < 1e-4 && v[0] > 0.5
}

fn upscale_for_tier(tier: i32, raw: bool) -> u8 {
    u8::from(tier != 3 && !raw)
}

fn alias_to_clear(a: u64, b: u64) -> bool {
    a != 0 && a == b
}

fn own_slots(a: &mut [u64; 3], b: [u64; 3], own: &mut [u64; 3]) -> usize {
    let mut shared = 0;
    for k in 0..3 {
        if alias_to_clear(a[k], b[k]) {
            a[k] = own[k];
            shared += 1;
        }
        own[k] = a[k];
    }
    shared
}

unsafe fn put_back(base: usize) -> usize {
    let mut shared = 0;
    for ((a, b), kept) in [(TILE_BUF_A, TILE_BUF_B), (TILE_VIEW_A, TILE_VIEW_B)].into_iter().zip(&OWN) {
        unsafe {
            let (mut slots, mut own) = (read(base, a), kept.each_ref().map(|v| v.load(Relaxed)));
            shared += own_slots(&mut slots, read(base, b), &mut own);
            write(base, a, slots);
            for (kept, own) in kept.iter().zip(own) {
                kept.store(own, Relaxed);
            }
        }
    }
    shared
}

unsafe fn guard_q3(base: usize) -> u32 {
    let mut n = 0;
    unsafe {
        for (rvas, safe) in [
            (&Q3_ROUGH[..], SAFE_ROUGH),
            (&Q3_REMAP[..], SAFE_REMAP),
            (&LIVE_ROUGH[..], SAFE_ROUGH),
            (&LIVE_REMAP[..], SAFE_REMAP),
        ] {
            for &rva in rvas {
                if degenerate(read(base, rva)) {
                    write(base, rva, safe);
                    n += 1;
                }
            }
        }
    }
    n
}

unsafe fn sync_upscale(base: usize) {
    if UPSCALE_OK.load(Relaxed) {
        unsafe {
            let tier: i32 = read(base, GI_TIER);
            write(base, SR_UPSCALE, upscale_for_tier(tier, crate::rr_boot::armed()));
        }
    }
}

unsafe extern "C" fn on_sr_reset(_regs: *mut Regs) {
    let base = BASE.load(Relaxed);
    if base != 0 {
        unsafe {
            if guarding(enabled(), crate::rr_boot::armed()) {
                guard_q3(base);
                sync_upscale(base);
            }
            if keeps_lists() {
                let shared = put_back(base);
                if shared > 0 {
                    tracing::info!(shared, "reflections: the first list of tiles has its own buffers again");
                }
            }
        }
    }
}

unsafe extern "C" fn on_sr_destroy(_regs: *mut Regs) {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    let cleared = unsafe { put_back(base) };
    for own in OWN.iter().flatten() {
        own.store(0, Relaxed);
    }
    if cleared > 0 && DOUBLE_FREES.fetch_add(1, Relaxed) < 4 {
        tracing::info!(
            cleared,
            "full-res reflections: the reflections' teardown would have freed aliased tiles twice; cleared first"
        );
    }
}

pub fn install(blake3_hex: &str, base: usize) {
    let guards = guarding(enabled(), crate::rr_boot::armed());
    if !guards && !keeps_lists() {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(leila_game::SERIES_MASTER_HASH) {
        tracing::warn!("full-res reflections: guards need the Series master build; left off");
        return;
    }
    BASE.store(base, Relaxed);
    if !guards {
        let placed = unsafe {
            [hook_entry(base + SR_RESET, &SR_RESET_ENTRY, on_sr_reset), hook_entry(base + SR_DESTROY, &SR_DESTROY_ENTRY, on_sr_destroy)]
        };
        if placed.iter().any(Result::is_err) {
            tracing::warn!("reflections: other code at their reset or teardown; the lists of tiles are left as the title has them");
        }
        return;
    }
    let guarded = unsafe { guard_q3(base) };
    let upscale = unsafe { read::<u8>(base, SR_UPSCALE) };
    UPSCALE_OK.store(upscale == 1, Relaxed);
    if upscale != 1 {
        tracing::warn!(upscale, "full-res reflections: the reflections' upscale switch is not the retail build's 1; left alone");
    }
    let reset = unsafe { hook_entry(base + SR_RESET, &SR_RESET_ENTRY, on_sr_reset) };
    let destroy = unsafe { hook_entry(base + SR_DESTROY, &SR_DESTROY_ENTRY, on_sr_destroy) };
    match (&reset, &destroy) {
        (Ok(()), Ok(())) => tracing::info!(
            guarded,
            "full-res reflections: ultra-tier guards installed (finite reflection constants, upscale switch, teardown)"
        ),
        _ => tracing::warn!(
            reset = reset.is_ok(),
            destroy = destroy.is_ok(),
            guarded,
            "full-res reflections: a guard hook was refused; set global_illumination_quality=high if Ultra misbehaves"
        ),
    }
    if !crate::settings::live() {
        tracing::info!("full-res reflections: the update's condition is not watched: guards held by a thread");
        let started = std::thread::Builder::new().name("leila-rtultra".to_owned()).spawn(|| loop {
            frame();
            std::thread::sleep(std::time::Duration::from_millis(500));
        });
        if let Err(error) = started {
            tracing::warn!("full-res reflections: the guard thread did not start: {error}");
        }
    }
}

pub fn frame() {
    if !guarding(enabled(), crate::rr_boot::armed()) {
        return;
    }
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    unsafe {
        let n = guard_q3(base);
        if n > 0 && LIVE_FIXES.fetch_add(1, Relaxed) < 4 {
            tracing::info!(n, "full-res reflections: an ultra tier reflection vector made finite (it would be NaN)");
        }
        sync_upscale(base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_safe_vectors_are_finite_and_the_stock_one_is_not() {
        assert!(degenerate([1.0; 4]));
        assert!(degenerate([1.0, 1.000_02, 1.0, 1.0]));
        for v in [SAFE_ROUGH, SAFE_REMAP] {
            assert!(!degenerate(v));
            assert!((1.0 / (v[1] - v[0])).is_finite());
        }
        assert!(!degenerate([0.0, 0.25, 0.0, 0.0]));
        assert!(!degenerate([0.5, 0.75, 0.5, 0.5]));
    }

    #[test]
    fn upscale_is_off_only_at_the_ultra_tier() {
        assert_eq!(upscale_for_tier(3, false), 0);
        for tier in [0, 1, 2, 4, -1] {
            assert_eq!(upscale_for_tier(tier, false), 1, "tier {tier}");
        }
    }

    #[test]
    fn upscale_is_off_at_every_tier_with_raw_reflections() {
        for tier in [0, 1, 2, 3, 4, -1] {
            assert_eq!(upscale_for_tier(tier, true), 0, "tier {tier}");
        }
    }

    #[test]
    fn guards_run_for_either_way_to_full_size() {
        assert!(!guarding(false, false));
        assert!(guarding(true, false));
        assert!(guarding(false, true));
        assert!(guarding(true, true));
    }

    fn reset(a: &mut [u64; 3], b: &mut [u64; 3], ultra: bool, next: &mut u64) {
        for k in 0..3 {
            for slot in [&mut b[k], &mut a[k]] {
                if *slot == 0 {
                    *next += 1;
                    *slot = *next;
                }
            }
        }
        if ultra {
            *a = *b;
        }
    }

    #[test]
    fn a_list_gets_its_own_buffers_back_when_the_tier_falls() {
        let (mut a, mut b, mut own, mut next) = ([0; 3], [0; 3], [0; 3], 0);
        let mut run = |a: &mut [u64; 3], b: &mut [u64; 3], own: &mut [u64; 3], ultra| {
            let shared = own_slots(a, *b, own);
            reset(a, b, ultra, &mut next);
            shared
        };
        assert_eq!(run(&mut a, &mut b, &mut own, false), 0);
        let was = (a, b);
        assert!(a.iter().all(|x| !b.contains(x)));
        for _ in 0..3 {
            assert_eq!(run(&mut a, &mut b, &mut own, true), 0);
            assert_eq!((a, b), (was.1, was.1));
            assert_eq!(run(&mut a, &mut b, &mut own, true), 3);
            assert_eq!(run(&mut a, &mut b, &mut own, false), 3);
            assert_eq!((a, b), was);
        }
        let (mut a, b, mut own) = ([7, 8, 9], [7, 8, 9], [0; 3]);
        assert_eq!(own_slots(&mut a, b, &mut own), 3);
        assert_eq!((a, own), ([0; 3], [0; 3]));
    }

    #[test]
    fn teardown_clears_only_shared_nonzero_tile_pointers() {
        assert!(alias_to_clear(0x1234, 0x1234));
        assert!(!alias_to_clear(0, 0));
        assert!(!alias_to_clear(0x1234, 0x5678));
        assert!(!alias_to_clear(0, 0x1234));
    }

    #[test]
    fn switch_is_literal_one() {
        assert!(!enabled_of(None));
        assert!(!enabled_of(Some("")));
        assert!(!enabled_of(Some("0")));
        assert!(!enabled_of(Some("true")));
        assert!(enabled_of(Some("1")));
        assert!(enabled_of(Some(" 1 ")));
    }

    #[test]
    fn writes_only_what_differs_and_reads_back() {
        let mut mem = vec![0u128; 4];
        let base = mem.as_mut_ptr() as usize;
        unsafe {
            write(base, 0, [1.0f32; 4]);
            assert_eq!(read::<[f32; 4]>(base, 0), [1.0; 4]);
            write(base, 0, SAFE_ROUGH);
            assert_eq!(read::<[f32; 4]>(base, 0), SAFE_ROUGH);
        }
    }
}
