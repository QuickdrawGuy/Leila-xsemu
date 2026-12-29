use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::title_guards::{Code, as_known};

const TINT: (usize, [u8; 5]) = (0x52A_9BF6, [0xE8, 0xF5, 0xCF, 0x1E, 0xFB]);
const TINT_READ: usize = 0x49_6BF0;
const CORNERS: Code = (0x67_E110, &[0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xA0, 0, 0, 0]);
const CORNERS_STRENGTH: usize = 7;
const CORNERS_SET: usize = 0x765_9A80;
const EDGES: Code = (0x25F_2A60, &[0x48, 0x81, 0xEC, 0xD8, 0, 0, 0]);
const EDGE_COLOURS: [usize; 18] = [0, 1, 2, 4, 5, 6, 8, 9, 10, 17, 18, 19, 21, 22, 23, 25, 26, 27];
const EDGE_STRENGTHS: [usize; 6] = [14, 15, 16, 31, 32, 33];
const HAZE: Code = (0xAA_1290, &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE]);
const OVERLAY: Code = (0x1FB_4190, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38]);
const OVERLAY_STRENGTH: usize = 3;
const FLARES: (usize, [u8; 5]) = (0x17B_F4B9, [0xE8, 0xA2, 0x74, 0x13, 0x01]);
const FLARES_DRAW: usize = 0x28F_6960;
const FLARES_READY: usize = 0x7B9_4590;
const AIM: (usize, [u8; 5]) = (0x49_6ADA, [0xE8, 0xB1, 0x2D, 0xE1, 0x04]);
const APPLY_SET: usize = 0x52A_9890;

const VALUES: usize = 0xAB4_8D40;
const NAMES_READY: usize = 0x764_B2C0;
const NAMES: usize = 0x764_B2C8;
const NAMES_COUNT: usize = 0x764_B2D0;
const MOST_VALUES: usize = 0x57F;

const fn hash_of(name: &str) -> u32 {
    let (name, mut i, mut h) = (name.as_bytes(), 0, 0u32);
    while i < name.len() {
        h = h.wrapping_add(name[i] as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

const TINT_NAMES: [u32; 2] = [hash_of("color_temperature_target"), hash_of("color_temperature_tint")];
const CORNERS_NAME: u32 = hash_of("postfx_vignette_intensity");

static YELLOW: AtomicU8 = AtomicU8::new(100);
static CORNERS_ON: AtomicBool = AtomicBool::new(true);
static EDGES_ON: AtomicBool = AtomicBool::new(true);
static HAZE_ON: AtomicBool = AtomicBool::new(true);
static OVERLAY_ON: AtomicBool = AtomicBool::new(true);
static FLARES_ON: AtomicBool = AtomicBool::new(true);
static AIM_ON: AtomicBool = AtomicBool::new(true);
static CLEAN: AtomicBool = AtomicBool::new(false);

static SWITCHES: [(&str, &AtomicBool); 7] = [
    ("LEILA_DARK_CORNERS", &CORNERS_ON),
    ("LEILA_DARK_EDGES", &EDGES_ON),
    ("LEILA_HEAT_HAZE", &HAZE_ON),
    ("LEILA_SCREEN_OVERLAY", &OVERLAY_ON),
    ("LEILA_FLARES", &FLARES_ON),
    ("LEILA_AIM_DARK", &AIM_ON),
    ("LEILA_CLEAN_PICTURE", &CLEAN),
];

pub fn set(name: &str, value: &str) -> bool {
    let value = value.trim();
    if name == "LEILA_YELLOW" {
        let Some(share) = percent(value) else { return false };
        YELLOW.store(share, Ordering::Relaxed);
        return true;
    }
    let Some((_, look)) = SWITCHES.iter().find(|(n, _)| *n == name) else { return false };
    let on = match value.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => true,
        "0" | "off" | "false" | "no" => false,
        _ => return false,
    };
    look.store(on, Ordering::Relaxed);
    true
}

fn percent(value: &str) -> Option<u8> {
    if value.eq_ignore_ascii_case("off") {
        return Some(0);
    }
    value.trim_end_matches('%').trim_end().parse().ok().filter(|p| *p <= 100)
}

fn kept(look: &AtomicBool) -> bool {
    look.load(Ordering::Relaxed) && !CLEAN.load(Ordering::Relaxed)
}

fn yellow() -> f32 {
    if CLEAN.load(Ordering::Relaxed) { 0.0 } else { f32::from(YELLOW.load(Ordering::Relaxed)) / 100.0 }
}

static BASE: OnceLock<usize> = OnceLock::new();
static CORNERS_AS_WAS: AtomicUsize = AtomicUsize::new(0);
static EDGES_AS_WAS: AtomicUsize = AtomicUsize::new(0);
static HAZE_AS_WAS: AtomicUsize = AtomicUsize::new(0);
static OVERLAY_AS_WAS: AtomicUsize = AtomicUsize::new(0);

fn index_of(names: &[[u32; 2]], name: u32) -> Option<usize> {
    let at = names.binary_search_by_key(&name, |n| n[0]).ok()?;
    Some(names[at][1] as usize).filter(|i| *i < MOST_VALUES)
}

type Ours = Option<(u32, u32)>;

fn scaled(present: u32, ours: &mut Ours, share: f32) -> Option<u32> {
    let title = match *ours {
        Some((title, wrote)) if wrote == present => title,
        _ => present,
    };
    let value = f32::from_bits(title);
    let new = if share == 1.0 || !value.is_finite() { title } else { (value * share).to_bits() };
    *ours = Some((title, new));
    (new != present).then_some(new)
}

fn values(base: usize) {
    static OURS: Mutex<[Ours; 3]> = Mutex::new([None; 3]);
    let Ok(mut ours) = OURS.try_lock() else { return };
    let names = unsafe {
        let count = usize::from(((base + NAMES_COUNT) as *const u16).read());
        let list = ((base + NAMES) as *const usize).read() as *const [u32; 2];
        if ((base + NAMES_READY) as *const u8).read_volatile() != 1 || list.is_null() || count > MOST_VALUES {
            return;
        }
        std::slice::from_raw_parts(list, count)
    };
    let corners = if kept(&CORNERS_ON) { 1.0 } else { 0.0 };
    let shares = [(TINT_NAMES[0], yellow()), (TINT_NAMES[1], yellow()), (CORNERS_NAME, corners)];
    for ((name, share), ours) in shares.into_iter().zip(ours.iter_mut()) {
        if share == 1.0 && ours.is_none() {
            continue;
        }
        let Some(index) = index_of(names, name) else { continue };
        let value = unsafe { AtomicU32::from_ptr((base + VALUES + 4 * index) as *mut u32) };
        if let Some(new) = scaled(value.load(Ordering::Relaxed), ours, share) {
            value.store(new, Ordering::Relaxed);
        }
    }
}

extern "system" fn tint() -> usize {
    let Some(&base) = BASE.get() else { return 0 };
    values(base);
    let title: extern "system" fn() -> usize = unsafe { std::mem::transmute(base + TINT_READ) };
    title()
}

type Four = extern "system" fn(usize, *mut f32, usize, usize) -> usize;

fn as_was(of: &AtomicUsize) -> Four {
    unsafe { std::mem::transmute(of.load(Ordering::Acquire)) }
}

extern "system" fn corners(set: usize, out: *mut f32, c: usize, d: usize) -> usize {
    let answer = as_was(&CORNERS_AS_WAS)(set, out, c, d);
    if !kept(&CORNERS_ON) && BASE.get().is_some_and(|base| base + CORNERS_SET == set) {
        unsafe { *out.add(CORNERS_STRENGTH) = 0.0 };
    }
    answer
}

extern "system" fn edges(settings: usize, out: *mut f32, c: usize, d: usize) -> usize {
    let answer = as_was(&EDGES_AS_WAS)(settings, out, c, d);
    if !kept(&EDGES_ON) {
        no_edges(unsafe { std::slice::from_raw_parts_mut(out, 37) });
    }
    answer
}

fn no_edges(numbers: &mut [f32]) {
    EDGE_COLOURS.iter().for_each(|i| numbers[*i] = 1.0);
    EDGE_STRENGTHS.iter().for_each(|i| numbers[*i] = 0.0);
}

extern "system" fn haze(haze: usize, b: *mut f32, c: usize, d: usize) -> usize {
    let answer = as_was(&HAZE_AS_WAS)(haze, b, c, d);
    if kept(&HAZE_ON) { answer } else { 0 }
}

extern "system" fn overlay(of: usize, out: *mut f32, c: usize, d: usize) -> usize {
    let answer = as_was(&OVERLAY_AS_WAS)(of, out, c, d);
    if !kept(&OVERLAY_ON) {
        unsafe { *out.add(OVERLAY_STRENGTH) = 0.0 };
    }
    answer
}

fn flares_byte(byte: u8, ours: bool, on: bool) -> (u8, bool) {
    match (on, byte, ours) {
        (false, 1, _) => (0, true),
        (true, 0, true) => (1, false),
        (true, _, _) => (byte, false),
        _ => (byte, ours),
    }
}

extern "system" fn flares(a: usize, b: usize, c: usize, d: usize) -> usize {
    static OURS: AtomicBool = AtomicBool::new(false);
    let Some(&base) = BASE.get() else { return 0 };
    let ready = unsafe { AtomicU8::from_ptr((base + FLARES_READY) as *mut u8) };
    let was = ready.load(Ordering::Relaxed);
    let (byte, ours) = flares_byte(was, OURS.load(Ordering::Relaxed), kept(&FLARES_ON));
    OURS.store(ours, Ordering::Relaxed);
    if byte != was {
        ready.store(byte, Ordering::Relaxed);
    }
    let title: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(base + FLARES_DRAW) };
    title(a, b, c, d)
}

extern "system" fn aim(set: usize, strength: f32, more: i32) -> usize {
    match BASE.get() {
        Some(&base) if kept(&AIM_ON) => {
            let title: extern "system" fn(usize, f32, i32) -> usize = unsafe { std::mem::transmute(base + APPLY_SET) };
            title(set, strength, more)
        }
        _ => 0,
    }
}

fn from_environment() {
    for name in std::iter::once("LEILA_YELLOW").chain(SWITCHES.iter().map(|s| s.0)) {
        if let Ok(value) = std::env::var(name)
            && !value.trim().is_empty()
            && !set(name, &value)
        {
            tracing::warn!("{name}: {value:?} is not one of its values, left as the title has it");
        }
    }
}

pub fn install(hash: &str, base: usize) {
    if leila_core::switch::off("LEILA_LOOKS") || hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    from_environment();
    let _ = BASE.set(base);
    let calls = [
        ("yellow filter", TINT, tint as *const () as usize),
        ("lens flares", FLARES, flares as *const () as usize),
        ("darker while aiming", AIM, aim as *const () as usize),
    ];
    let entries = [
        ("dark corners", CORNERS, corners as *const () as usize, &CORNERS_AS_WAS),
        ("darker edges", EDGES, edges as *const () as usize, &EDGES_AS_WAS),
        ("heat haze", HAZE, haze as *const () as usize, &HAZE_AS_WAS),
        ("screen overlay", OVERLAY, overlay as *const () as usize, &OVERLAY_AS_WAS),
    ];
    let mut placed = 0;
    for (what, (rva, call), hook) in calls {
        match unsafe { leila_loader::call_site(base + rva, &call, hook) } {
            Ok(()) => placed += 1,
            Err(e) => tracing::warn!("looks: {what} stays the title's ({e})"),
        }
    }
    for (what, code, hook, as_was) in entries {
        let put = unsafe {
            as_known("looks", base, &[code]) && leila_loader::detour(base + code.0, code.1, &[], hook, as_was).is_ok()
        };
        match put {
            true => placed += 1,
            false => tracing::warn!("looks: {what} stays the title's"),
        }
    }
    tracing::info!("looks: {placed} of 7 places in, yellow filter {} %, clean picture {}", YELLOW.load(Ordering::Relaxed), CLEAN.load(Ordering::Relaxed));
}

#[cfg(test)]
mod tests {
    use super::*;

    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    #[test]
    fn names_hash_as_the_title_does() {
        assert_eq!(TINT_NAMES, [0x9130_F059, 0x9C27_E2F7]);
    }

    #[test]
    fn the_calls_name_the_functions_behind_them() {
        for ((rva, call), to) in [(TINT, TINT_READ), (FLARES, FLARES_DRAW), (AIM, APPLY_SET)] {
            assert!(leila_loader::callhook::is_call_to(&call, rva, to), "{rva:#x}");
        }
    }

    #[test]
    fn one_other_byte_and_the_place_is_not_known() {
        for (_, code) in [CORNERS, EDGES, HAZE, OVERLAY] {
            let there = code.to_vec();
            assert!(unsafe { as_known("test", there.as_ptr() as usize, &[(0, code)]) });
            for i in 0..there.len() {
                let mut other = there.clone();
                other[i] ^= 1;
                assert!(!unsafe { as_known("test", other.as_ptr() as usize, &[(0, code)]) });
            }
        }
    }

    #[test]
    fn a_name_is_found_in_the_sorted_table_or_not_at_all() {
        let mut names = [[TINT_NAMES[0], 0x471], [TINT_NAMES[1], 0x473], [7, 1], [u32::MAX, 0x57F]];
        names.sort();
        assert_eq!([TINT_NAMES[0], TINT_NAMES[1], 7].map(|n| index_of(&names, n)), [Some(0x471), Some(0x473), Some(1)]);
        assert_eq!([index_of(&names, 8), index_of(&names, u32::MAX), index_of(&[], 7)], [None; 3]);
    }

    #[test]
    fn one_picture_is_scaled_once() {
        let mut ours = None;
        let title = 0.8f32.to_bits();
        let half = scaled(title, &mut ours, 0.5).unwrap();
        assert_eq!(f32::from_bits(half), 0.4);
        assert_eq!(scaled(half, &mut ours, 0.5), None);
        assert_eq!(scaled(title, &mut ours, 0.5), Some(half));
        assert_eq!(scaled((-2.0f32).to_bits(), &mut ours, 0.5), Some((-1.0f32).to_bits()));
        assert_eq!(scaled((-1.0f32).to_bits(), &mut ours, 0.25), Some((-0.5f32).to_bits()));
        assert_eq!(scaled((-0.5f32).to_bits(), &mut ours, 1.0), Some((-2.0f32).to_bits()));
        assert_eq!(scaled((-2.0f32).to_bits(), &mut ours, 1.0), None);
    }

    #[test]
    fn all_of_a_value_changes_nothing() {
        for bits in [0, 1, 0x8000_0000, 0.3f32.to_bits(), f32::NAN.to_bits(), f32::INFINITY.to_bits()] {
            assert_eq!(scaled(bits, &mut None, 1.0), None);
        }
        assert_eq!(scaled(f32::INFINITY.to_bits(), &mut None, 0.0), None);
    }

    #[test]
    fn a_look_is_set_by_name_and_a_clean_picture_is_over_all() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(yellow(), 1.0);
        assert!(SWITCHES[..6].iter().all(|(_, look)| kept(look)) && !CLEAN.load(Ordering::Relaxed));
        assert!(set("LEILA_YELLOW", "75 %") && yellow() == 0.75);
        assert!(set("LEILA_HEAT_HAZE", "Off") && !kept(&HAZE_ON) && kept(&EDGES_ON));
        for (name, value) in [("LEILA_YELLOW", "101"), ("LEILA_YELLOW", "-1"), ("LEILA_FLARES", "some"), ("LEILA_X", "1")] {
            assert!(!set(name, value), "{name} {value}");
        }
        assert!(set("LEILA_CLEAN_PICTURE", "1") && yellow() == 0.0);
        assert!(SWITCHES[..6].iter().all(|(_, look)| !kept(look)));
        assert!(set("LEILA_CLEAN_PICTURE", "0") && yellow() == 0.75 && kept(&FLARES_ON) && !kept(&HAZE_ON));
        assert!(set("LEILA_HEAT_HAZE", "1") && set("LEILA_YELLOW", "100"));
    }

    #[test]
    fn edges_without_a_look_multiply_by_one_and_add_nothing() {
        let mut numbers = [0.25f32; 37];
        no_edges(&mut numbers);
        for (i, n) in numbers.iter().enumerate() {
            let expected = if EDGE_COLOURS.contains(&i) { 1.0 } else if EDGE_STRENGTHS.contains(&i) { 0.0 } else { 0.25 };
            assert_eq!(*n, expected, "{i}");
        }
    }

    #[test]
    fn the_flares_byte_comes_back_as_the_title_had_it() {
        assert_eq!([flares_byte(0, false, true), flares_byte(0, false, false)], [(0, false); 2]);
        assert_eq!(flares_byte(1, false, true), (1, false));
        assert_eq!([flares_byte(1, false, false), flares_byte(0, true, false), flares_byte(0, true, true)], [(0, true), (0, true), (1, false)]);
        assert_eq!([flares_byte(1, true, false), flares_byte(1, true, true)], [(0, true), (1, false)]);
    }
}
