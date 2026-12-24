use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use leila_game::hooks::Function;

const MOST: f32 = 1.5;
const ONE: u32 = 1.0f32.to_bits();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    People,
    Vehicles,
}

static ASKED: [AtomicU32; 2] = [const { AtomicU32::new(ONE) }; 2];
static PLACED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];

static PEOPLE: AtomicU32 = AtomicU32::new(ONE);
static PEOPLE_LIMIT: AtomicU32 = AtomicU32::new(ONE);
static VEHICLES: AtomicU32 = AtomicU32::new(ONE);

static LIMIT_WAS: AtomicUsize = AtomicUsize::new(0);
static WALKING_WAS: AtomicUsize = AtomicUsize::new(0);
static STANDING_WAS: AtomicUsize = AtomicUsize::new(0);
static DRIVING_WAS: AtomicUsize = AtomicUsize::new(0);

macro_rules! times {
    ($name:ident, $was:ident, $factor:ident) => {
        #[unsafe(naked)]
        extern "C" fn $name() -> f32 {
            core::arch::naked_asm!(
                "lea rsp, [rsp - 0x28]",
                "call qword ptr [rip + {was}]",
                "vmulss xmm0, xmm0, dword ptr [rip + {factor}]",
                "lea rsp, [rsp + 0x28]",
                "ret",
                was = sym $was,
                factor = sym $factor,
            )
        }
    };
}

times!(limit, LIMIT_WAS, PEOPLE_LIMIT);
times!(walking, WALKING_WAS, PEOPLE);
times!(standing, STANDING_WAS, PEOPLE);
times!(driving, DRIVING_WAS, VEHICLES);

fn factor(value: Option<f64>) -> f32 {
    match value {
        Some(v) if v.is_finite() => (v as f32).clamp(0.0, MOST),
        _ => 1.0,
    }
}

fn limit_factor(people: f32) -> f32 {
    people.min(1.0)
}

fn in_force(who: Who) -> f32 {
    if PLACED[who as usize].load(Ordering::Acquire) {
        f32::from_bits(ASKED[who as usize].load(Ordering::Acquire))
    } else {
        1.0
    }
}

fn put_in_force() {
    let people = in_force(Who::People);
    PEOPLE.store(people.to_bits(), Ordering::Release);
    PEOPLE_LIMIT.store(limit_factor(people).to_bits(), Ordering::Release);
    VEHICLES.store(in_force(Who::Vehicles).to_bits(), Ordering::Release);
}

pub fn ask(who: Who, value: Option<f64>) {
    ASKED[who as usize].store(factor(value).to_bits(), Ordering::Release);
    put_in_force();
}

pub fn status(who: Who) -> String {
    if PLACED[who as usize].load(Ordering::Acquire) {
        String::new()
    } else {
        leila_core::i18n::text("menu.status.no_hooks").to_owned()
    }
}

pub fn install(blake3_hex: &str, base: usize) {
    let Some(p) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.population.as_ref()) else {
        tracing::warn!("hook: none for this build (population): crowd_density and traffic_density have no effect");
        return;
    };
    type Hook = extern "C" fn() -> f32;
    let people: [(&str, &Function, Hook, &AtomicUsize); 3] = [
        ("share of the limit on people", &p.people_limit, limit, &LIMIT_WAS),
        ("people walking", &p.people_walking, walking, &WALKING_WAS),
        ("people standing", &p.people_standing, standing, &STANDING_WAS),
    ];
    let vehicles: [(&str, &Function, Hook, &AtomicUsize); 1] =
        [("vehicles driving", &p.vehicles_driving, driving, &DRIVING_WAS)];
    for (who, key, group) in [
        (Who::People, "crowd_density", &people[..]),
        (Who::Vehicles, "traffic_density", &vehicles[..]),
    ] {
        let whole = group.iter().all(|&(name, f, hook, was)| {
            match unsafe {
                leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook as *const () as usize, was)
            } {
                Ok(()) => {
                    tracing::debug!("hook: {name} at title+{:#x} ({key})", f.rva);
                    true
                }
                Err(e) => {
                    tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {key} has no effect", f.rva);
                    false
                }
            }
        });
        PLACED[who as usize].store(whole, Ordering::Release);
    }
    put_in_force();
}

#[cfg(test)]
pub(crate) static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn people(base: i32, density: f32) -> i32 {
        let v = base as f32 * density;
        (v + if v < 0.0 { -0.5 } else { 0.5 }) as i32
    }

    fn limit_left(limit: i32, held_by_scripts: i32, share: f32) -> i32 {
        (((limit - held_by_scripts) as f32 * share) as i32).max(0)
    }

    #[test]
    fn a_value_is_a_factor_between_none_and_half_more() {
        for (value, is) in [(0.0, 0.0), (0.25, 0.25), (0.4, 0.4), (1.0, 1.0), (1.5, 1.5), (-1.0, 0.0), (9.0, 1.5)] {
            assert_eq!(factor(Some(value)), is);
        }
        for none in [None, Some(f64::NAN), Some(f64::INFINITY)] {
            assert_eq!(factor(none).to_bits(), ONE);
        }
        assert_eq!([0.0, 0.5, 1.0, 1.5].map(limit_factor), [0.0, 0.5, 1.0, 1.0]);
    }

    #[test]
    fn whole_numbers_come_out_as_the_title_rounds_them() {
        let at = |percent: f64, base: i32| people(base, 1.0 * factor(Some(percent / 100.0)));
        assert_eq!([at(0.0, 7), at(25.0, 7), at(40.0, 7), at(50.0, 7), at(75.0, 7)], [0, 2, 3, 4, 5]);
        assert_eq!([at(100.0, 7), at(125.0, 7), at(150.0, 7)], [7, 9, 11]);
        assert_eq!([at(25.0, 1), at(40.0, 1), at(50.0, 1), at(150.0, 1)], [0, 0, 1, 2]);
        for base in 0..500 {
            assert_eq!(at(100.0, base), base);
            assert_eq!(at(0.0, base), 0);
        }
    }

    #[test]
    fn places_held_by_scripts_are_not_scaled() {
        let left = |percent: f64| limit_left(100, 30, limit_factor(factor(Some(percent / 100.0))));
        assert_eq!([left(0.0), left(50.0), left(100.0), left(150.0)], [0, 35, 70, 70]);
        assert_eq!(limit_left(10, 30, 0.5), 0);
    }

    static ANSWER: AtomicU32 = AtomicU32::new(ONE);
    extern "C" fn title() -> f32 {
        f32::from_bits(ANSWER.load(Ordering::Relaxed))
    }

    #[test]
    fn the_hooks_multiply_and_the_default_gives_the_titles_own_bits() {
        if !std::arch::is_x86_feature_detected!("avx") {
            return;
        }
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        for was in [&LIMIT_WAS, &WALKING_WAS, &STANDING_WAS, &DRIVING_WAS] {
            was.store(title as *const () as usize, Ordering::Release);
        }
        let all = || [limit(), walking(), standing(), driving()];
        ANSWER.store(0.8f32.to_bits(), Ordering::Relaxed);

        ask(Who::People, Some(0.5));
        ask(Who::Vehicles, Some(0.25));
        assert_eq!(all(), [0.8; 4]);
        assert!(!status(Who::People).is_empty() && !status(Who::Vehicles).is_empty());

        PLACED[Who::Vehicles as usize].store(true, Ordering::Release);
        put_in_force();
        assert_eq!(all(), [0.8, 0.8, 0.8, 0.8 * 0.25]);
        PLACED[Who::People as usize].store(true, Ordering::Release);
        put_in_force();
        assert_eq!(all(), [0.8 * 0.5, 0.8 * 0.5, 0.8 * 0.5, 0.8 * 0.25]);
        assert!(status(Who::People).is_empty() && status(Who::Vehicles).is_empty());

        ask(Who::People, Some(1.5));
        assert_eq!(all(), [0.8, 0.8 * 1.5, 0.8 * 1.5, 0.8 * 0.25]);
        ask(Who::People, Some(0.0));
        assert_eq!(all()[..3], [0.0; 3]);

        for full in [None, Some(1.0)] {
            ask(Who::People, full);
            ask(Who::Vehicles, full);
            for bits in [0, ONE, 0.1f32.to_bits(), 0.333_333_34f32.to_bits(), 1.7f32.to_bits(), 1e-30f32.to_bits()] {
                ANSWER.store(bits, Ordering::Relaxed);
                assert_eq!(all().map(f32::to_bits), [bits; 4]);
            }
        }
        for placed in &PLACED {
            placed.store(false, Ordering::Release);
        }
        put_in_force();
    }
}
