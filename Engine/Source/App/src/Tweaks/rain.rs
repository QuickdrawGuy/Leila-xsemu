use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use crate::weather::matches;
use crate::weather_chapters::{Use, reach};

const UPDATE_CALL: usize = 0xb0_c9bd;
const UPDATE_CALL_BYTES: [u8; 5] = [0xe8, 0x8e, 0x45, 0x86, 0x01];
const UPDATE: usize = 0x237_0f50;

const TYPE_COUNT: usize = 0xab4_5e80;
const LOOK_COUNT: usize = 0xab4_5e84;
const LOOKS: usize = 0xab4_5e98;
const TYPES: usize = 0xab4_5eb8;
const FROM: usize = 0xab4_6190;
const TO: usize = 0xab4_6194;
const BLEND: usize = 0xab4_6198;
const OVER: usize = 0xab4_61b0;
const OVER_BLEND: usize = 0xab4_61bc;
const RAIN_OVERRIDE: usize = 0x9e6_ffd0;
const KEPT: usize = 0x9e6_ffe0;
const ON_MISSION: usize = 0x9e4_0e38;
const ATMOSPHERES: usize = 0x856_e340;
const PLACE: usize = 0xa02_d000;
const NO_RAIN_PLACE: u32 = 2;
const FRAME_SECONDS: usize = 0xabb_ef4c;

const TYPE_SIZE: usize = 0x38;
const TYPE_LOOK: usize = 0x28;
const TYPE_KIND: usize = 0x30;
const LOOK_SIZE: usize = 0x170;
const LOOK_RAIN: usize = 0x18;
const BASE_TYPES: usize = 17;
const MOST_TYPES: usize = 512;
const MOST_LOOKS: usize = 4096;

const PER_SECOND: f32 = 0.2;

const USES: [Use; 18] = [
    (0xb0_c9c8, 6, 2, &[0x8b, 0x0d], TYPE_COUNT, "the count of weather types"),
    (0xb0_c9d2, 6, 2, &[0x8b, 0x15], FROM, "the blend's first type"),
    (0xb0_c9ec, 7, 3, &[0x48, 0x8b, 0x0d], TYPES, "the weather types"),
    (0xb0_ca06, 6, 2, &[0x8b, 0x05], TO, "the blend's second type"),
    (0xb0_ca2c, 6, 2, &[0x8b, 0x05], BLEND, "the blend"),
    (0x237_143e, 6, 2, &[0x8b, 0x0d], OVER, "the scripted type"),
    (0x538_4efe, 9, 5, &[0xc4, 0xe2, 0x71, 0xb9, 0x05], OVER_BLEND, "the scripted type's blend"),
    (0x236_fef0, 6, 2, &[0x8b, 0x15], LOOK_COUNT, "the count of looks"),
    (0x236_fefb, 7, 3, &[0x48, 0x8b, 0x05], LOOKS, "the looks"),
    (0x336_e6e0, 8, 4, &[0xc5, 0xfb, 0x10, 0x05], RAIN_OVERRIDE, "the rain override"),
    (0x336_e6fa, 8, 4, &[0xc5, 0xfb, 0x11, 0x05], KEPT, "the override kept aside"),
    (0x336_e760, 8, 4, &[0xc5, 0xfb, 0x10, 0x05], KEPT, "the kept override put back"),
    (0xe5_f923, 8, 4, &[0xc5, 0x78, 0x28, 0x0d], RAIN_OVERRIDE, "the rain effect's read of the override"),
    (0xe5_f8c2, 7, 3, &[0x48, 0x8b, 0x05], PLACE, "the rain effect's read of the place"),
    (0x3e9_5de0, 6, 2, &[0x38, 0x0d], ON_MISSION, "the mission flag"),
    (0x334_5fc5, 7, 3, &[0x48, 0x8b, 0x05], ATMOSPHERES, "the scripted atmospheres"),
    (0x237_09b1, 8, 4, &[0xc5, 0xf2, 0x58, 0x0d], FRAME_SECONDS, "the frame's time"),
    (UPDATE_CALL, 5, 1, &[0xe8], UPDATE, "the weather update's call"),
];

const SHAPES: [(usize, &[u8]); 4] = [
    (0x236_ff06, &[0x48, 0x05, 0x70, 0x01, 0x00, 0x00]),
    (0x245_ef66, &[0xc5, 0xfa, 0x10, 0x40, 0x18]),
    (0x236_f50e, &[0x4b, 0x89, 0x44, 0x3e, 0x28]),
    (0x236_f51b, &[0x4b, 0x89, 0x44, 0x3e, 0x30]),
];

const DRIZZLE: u32 = 0x995c_7f44;
const RAIN: u32 = 0x54a6_9840;
const THUNDERSTORM: u32 = 0x7c1c_4a13;
const HURRICANE: u32 = 0x320d_0951;
const SHOWER: u32 = 0xe726_79d5;

fn wet_base(kind: u32) -> Option<u32> {
    Some(match kind {
        DRIZZLE => DRIZZLE,
        RAIN => RAIN,
        SHOWER | 0x031e_5073 => SHOWER,
        THUNDERSTORM | 0x7d71_0bf6 | 0xe7cb_5783 | 0x606d_fa69 => THUNDERSTORM,
        HURRICANE | 0x6515_d1fa => HURRICANE,
        _ => return None,
    })
}

unsafe fn read<T: Copy>(address: usize) -> T {
    unsafe { (address as *const T).read_unaligned() }
}

#[derive(Clone, Copy, Debug)]
struct Tables {
    types: usize,
    count: usize,
    looks: usize,
    look_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Swap {
    index: usize,
    own: usize,
    wet: usize,
}

impl Tables {
    fn new(types: usize, count: u32, looks: usize, look_count: u32) -> Option<Self> {
        let (count, look_count) = (count as usize, look_count as usize);
        let sound = types >= 0x10000 && looks >= 0x10000 && types.is_multiple_of(8) && looks.is_multiple_of(4);
        (sound && (BASE_TYPES..=MOST_TYPES).contains(&count) && (1..=MOST_LOOKS).contains(&look_count))
            .then_some(Self { types, count, looks, look_count })
    }

    fn slot(&self, index: usize) -> Option<&AtomicUsize> {
        (index < self.count).then(|| unsafe { AtomicUsize::from_ptr((self.types + index * TYPE_SIZE + TYPE_LOOK) as *mut usize) })
    }

    fn rain(&self, look: usize) -> Option<f32> {
        let at = look.checked_sub(self.looks)?;
        if !at.is_multiple_of(LOOK_SIZE) || at / LOOK_SIZE >= self.look_count {
            return None;
        }
        let rain: f32 = unsafe { read(look + LOOK_RAIN) };
        rain.is_finite().then(|| rain.clamp(0.0, 1.0))
    }

    fn kind(&self, index: usize) -> Option<u32> {
        let record = (index < self.count).then(|| self.types + index * TYPE_SIZE)?;
        unsafe {
            match read::<usize>(record + TYPE_KIND) {
                0 if index < BASE_TYPES => Some(read(record)),
                kind if kind >= 0x10000 && kind.is_multiple_of(4) => Some(read(kind)),
                _ => None,
            }
        }
    }

    fn base(&self, name: u32) -> Option<usize> {
        (0..BASE_TYPES).find(|i| unsafe { read::<u32>(self.types + i * TYPE_SIZE) } == name)
    }

    fn wanted(&self, index: usize, swaps: &[Option<Swap>; 3]) -> Option<(f32, Option<Swap>)> {
        let now = self.slot(index)?.load(Relaxed);
        let own = swaps.iter().flatten().find(|s| s.index == index && s.wet == now).map_or(now, |s| s.own);
        let rain = self.rain(own)?;
        if rain > 0.0 {
            return Some((rain, None));
        }
        let Some(base) = self.kind(index).and_then(wet_base).and_then(|name| self.base(name)) else {
            return Some((0.0, None));
        };
        let wet = self.slot(base)?.load(Relaxed);
        match self.rain(wet)? {
            rain if rain > 0.0 && wet != own => Some((rain, Some(Swap { index, own, wet }))),
            _ => Some((0.0, None)),
        }
    }

    fn put(&self, index: usize, from: usize, to: usize) -> bool {
        self.rain(to).is_some() && self.slot(index).is_some_and(|slot| slot.compare_exchange(from, to, Relaxed, Relaxed).is_ok())
    }
}

#[derive(Clone, Copy, Debug)]
struct Sky {
    from: u32,
    to: u32,
    blend: f32,
    over: Option<(u32, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Say {
    Ours,
    Indoors,
    Story,
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    if t.is_finite() { a + (b - a) * t.clamp(0.0, 1.0) } else { a }
}

struct Rain {
    types: usize,
    swaps: [Option<Swap>; 3],
    strength: f32,
    held: Option<(u32, u32)>,
}

impl Rain {
    const NEW: Self = Self { types: 0, swaps: [None; 3], strength: 0.0, held: None };

    fn dress(&mut self, tables: &Tables, sky: Option<Sky>) -> (f32, f32) {
        if self.types != tables.types {
            (self.types, self.swaps) = (tables.types, [None; 3]);
        }
        let mut wanted = [None; 3];
        let (mut rain, mut own) = (0.0, 0.0);
        if let Some(sky) = sky {
            let of = |index: u32| tables.wanted(index as usize, &self.swaps).unwrap_or((0.0, None));
            let (from, to) = (of(sky.from), of(sky.to));
            let dry = |of: (f32, Option<Swap>)| if of.1.is_some() { 0.0 } else { of.0 };
            rain = mix(from.0, to.0, sky.blend);
            own = mix(dry(from), dry(to), sky.blend);
            wanted = [from.1, to.1.filter(|_| sky.to != sky.from), None];
            if let Some((over, blend)) = sky.over {
                let over_look = of(over);
                rain = mix(rain, over_look.0, blend);
                own = mix(own, dry(over_look), blend);
                wanted[2] = over_look.1.filter(|_| over != sky.from && over != sky.to);
            }
        }
        for old in self.swaps.iter().flatten().filter(|old| !wanted.contains(&Some(**old))) {
            tables.put(old.index, old.wet, old.own);
        }
        for new in &mut wanted {
            if let Some(swap) = *new
                && !tables.slot(swap.index).is_some_and(|slot| slot.load(Relaxed) == swap.wet)
                && !tables.put(swap.index, swap.own, swap.wet)
            {
                *new = None;
            }
        }
        self.swaps = wanted;
        (rain, own)
    }

    fn unkeep(&self, kept: &AtomicU32) {
        if let Some((was, ours)) = self.held {
            let _ = kept.compare_exchange(ours, was, Relaxed, Relaxed);
        }
    }

    fn pour(&mut self, rain_override: &AtomicU32) {
        let now = rain_override.load(Relaxed);
        let was = match self.held {
            Some((was, ours)) if ours == now => was,
            _ if f32::from_bits(now) < 0.0 => now,
            _ => {
                self.held = None;
                return;
            }
        };
        let ours = self.strength.to_bits();
        self.held = rain_override.compare_exchange(now, ours, Relaxed, Relaxed).is_ok().then_some((was, ours));
    }

    fn stop(&mut self, rain_override: &AtomicU32) {
        if let Some((was, ours)) = self.held.take() {
            let _ = rain_override.compare_exchange(ours, was, Relaxed, Relaxed);
        }
    }

    fn update(&mut self, tables: Option<Tables>, sky: Sky, say: Say, seconds: f32, rain_override: &AtomicU32, kept: &AtomicU32) {
        self.unkeep(kept);
        let Some(tables) = tables else {
            self.strength = 0.0;
            self.stop(rain_override);
            return;
        };
        let (goal, own) = self.dress(&tables, (say != Say::Story).then_some(sky));
        if say == Say::Story {
            self.strength = 0.0;
            self.stop(rain_override);
            return;
        }
        let step = if seconds.is_finite() { seconds.clamp(0.0, 0.1) * PER_SECOND } else { 0.0 };
        self.strength = (self.strength + (goal - self.strength).clamp(-step, step)).max(own);
        if say == Say::Ours && self.strength > 0.0 {
            self.pour(rain_override);
        } else {
            self.stop(rain_override);
        }
    }
}

static BASE: OnceLock<usize> = OnceLock::new();
static STATE: Mutex<Rain> = Mutex::new(Rain::NEW);
static SAID: AtomicU32 = AtomicU32::new(0);

extern "system" fn weather_updated() {
    let Some(&base) = BASE.get() else { return };
    unsafe { std::mem::transmute::<usize, extern "system" fn()>(base + UPDATE)() };
    unsafe { rain(base) };
}

unsafe fn rain(base: usize) {
    let (tables, sky, story, indoors, seconds, rain_override, kept) = unsafe {
        let over: u32 = read(base + OVER);
        let atmospheres: usize = read(base + ATMOSPHERES);
        let place: usize = read(base + PLACE);
        (
            Tables::new(read(base + TYPES), read(base + TYPE_COUNT), read(base + LOOKS), read(base + LOOK_COUNT)),
            Sky {
                from: read(base + FROM),
                to: read(base + TO),
                blend: read(base + BLEND),
                over: (over != u32::MAX).then(|| (over, read(base + OVER_BLEND))),
            },
            read::<u8>(base + ON_MISSION) != 0 || (atmospheres != 0 && read::<u32>(atmospheres + 4) != 0),
            place != 0 && read::<u32>(place) == NO_RAIN_PLACE,
            read(base + FRAME_SECONDS),
            AtomicU32::from_ptr((base + RAIN_OVERRIDE) as *mut u32),
            AtomicU32::from_ptr((base + KEPT) as *mut u32),
        )
    };
    let say = match (story, indoors) {
        (true, _) => Say::Story,
        (_, true) => Say::Indoors,
        _ => Say::Ours,
    };
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.update(tables, sky, say, seconds, rain_override, kept);
    let now = match state.held {
        Some(_) => 1,
        None if story => 2,
        None => 0,
    };
    if say != Say::Indoors && SAID.swap(now, Relaxed) != now {
        match now {
            1 => tracing::info!(from = sky.from, to = sky.to, looks = state.swaps.iter().flatten().count(), "rain: it rains"),
            2 => tracing::info!("rain: left to the mission"),
            _ => tracing::info!("rain: over"),
        }
    }
}

fn checks(base: usize, size: usize) -> Result<(), String> {
    reach(base, size, &USES)?;
    match SHAPES.iter().find(|(at, code)| !matches(base, size, *at, code)) {
        Some((at, _)) => Err(format!("the code at title+{at:#x} is not the one expected")),
        None => Ok(()),
    }
}

pub fn install(hash: &str, base: usize, size: usize) {
    if !leila_core::switch::on("LEILA_RAIN") {
        return;
    }
    if hash != leila_game::SERIES_MASTER_HASH {
        tracing::info!("rain: LEILA_RAIN left out (made for 1.0.2.1 only)");
        return;
    }
    if let Err(why) = checks(base, size) {
        tracing::warn!("rain: LEILA_RAIN left out ({why})");
        return;
    }
    if BASE.set(base).is_err() {
        return;
    }
    match unsafe { leila_loader::call_site(base + UPDATE_CALL, &UPDATE_CALL_BYTES, weather_updated as *const () as usize) } {
        Ok(()) => tracing::info!("rain: rainy skies rain (LEILA_RAIN; after KetcappDev, Enlil and kGierek)"),
        Err(e) => tracing::warn!("rain: LEILA_RAIN left out ({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use leila_loader::leila_actions::joaat;

    const SUNNY: u32 = 0x614a_1f91;
    const DRY_LOOK: usize = 0;
    const WET_LOOK: usize = 1;
    const FRAME: f32 = 0.05;

    struct World {
        types: Vec<usize>,
        looks: Vec<u64>,
        kinds: Vec<u32>,
        rain_override: AtomicU32,
        kept: AtomicU32,
    }

    impl World {
        fn new(kinds: [u32; 3]) -> Self {
            let mut w = Self {
                types: vec![0; 20 * TYPE_SIZE / 8],
                looks: vec![0; 2 * LOOK_SIZE / 8],
                kinds: kinds.to_vec(),
                rain_override: AtomicU32::new((-1.0f32).to_bits()),
                kept: AtomicU32::new((-1.0f32).to_bits()),
            };
            w.looks[(WET_LOOK * LOOK_SIZE + LOOK_RAIN) / 8] = u64::from(0.8f32.to_bits());
            for i in 0..20 {
                let look = if i == 8 { WET_LOOK } else { DRY_LOOK };
                w.types[i * TYPE_SIZE / 8] = if i == 8 { RAIN as usize } else { i + 1 };
                w.types[(i * TYPE_SIZE + TYPE_LOOK) / 8] = w.look(look);
                w.types[(i * TYPE_SIZE + TYPE_KIND) / 8] = if i < BASE_TYPES { 0 } else { &raw const w.kinds[i - 17] as usize };
            }
            w
        }

        fn look(&self, i: usize) -> usize {
            self.looks.as_ptr() as usize + i * LOOK_SIZE
        }

        fn tables(&mut self) -> Tables {
            Tables::new(self.types.as_mut_ptr() as usize, 20, self.looks.as_ptr() as usize, 2).unwrap()
        }

        fn strength(&self) -> f32 {
            f32::from_bits(self.rain_override.load(Relaxed))
        }
    }

    fn sky(from: u32, to: u32, blend: f32) -> Sky {
        Sky { from, to, blend, over: None }
    }

    fn on(tables: &Tables, index: usize) -> usize {
        tables.slot(index).unwrap().load(Relaxed)
    }

    #[test]
    fn the_kinds_are_the_names_they_say() {
        for (name, base) in [
            ("rain", "rain"),
            ("drizzle", "drizzle"),
            ("shower", "shower"),
            ("showers", "shower"),
            ("heavyrain", "thunderstorm"),
            ("heavyshower", "thunderstorm"),
            ("thunderstorm", "thunderstorm"),
            ("thunderlightning", "thunderstorm"),
            ("tropicalstorm", "hurricane"),
            ("hurricane", "hurricane"),
        ] {
            assert_eq!(wet_base(joaat(name)), Some(joaat(base)), "{name}");
        }
        for name in ["sunny", "clear", "overcast", "thunder", "fog"] {
            assert_eq!(wet_base(joaat(name)), None, "{name}");
        }
    }

    #[test]
    fn a_wet_type_gets_a_wet_look_and_gives_it_back() {
        let mut w = World::new([RAIN, SUNNY, RAIN]);
        let t = w.tables();
        let (dry, wet) = (w.look(DRY_LOOK), w.look(WET_LOOK));
        let mut rain = Rain::NEW;
        assert_eq!(rain.dress(&t, Some(sky(18, 17, 0.5))), (0.4, 0.0));
        assert_eq!((on(&t, 17), on(&t, 18)), (wet, dry));
        assert_eq!(rain.dress(&t, Some(sky(17, 17, 0.0))), (0.8, 0.0));
        assert_eq!(rain.swaps, [Some(Swap { index: 17, own: dry, wet }), None, None]);
        assert_eq!(rain.dress(&t, Some(sky(18, 18, 0.0))), (0.0, 0.0));
        assert_eq!(on(&t, 17), dry);
        assert_eq!(rain.dress(&t, Some(Sky { over: Some((19, 0.5)), ..sky(18, 18, 0.0) })), (0.4, 0.0));
        assert_eq!(on(&t, 19), wet);
        assert_eq!(rain.dress(&t, None), (0.0, 0.0));
        assert_eq!((on(&t, 17), on(&t, 19)), (dry, dry));
    }

    #[test]
    fn rain_comes_slowly_and_a_mission_ends_it_at_once() {
        let mut w = World::new([RAIN, SUNNY, RAIN]);
        let t = w.tables();
        let mut rain = Rain::NEW;
        let wet = sky(17, 17, 0.0);
        rain.update(Some(t), wet, Say::Ours, FRAME, &w.rain_override, &w.kept);
        assert!(w.strength() > 0.0 && w.strength() <= FRAME * PER_SECOND * 1.01);
        for _ in 0..200 {
            rain.update(Some(t), wet, Say::Ours, FRAME, &w.rain_override, &w.kept);
        }
        assert_eq!(w.strength(), 0.8);
        rain.update(Some(t), wet, Say::Indoors, FRAME, &w.rain_override, &w.kept);
        assert_eq!(w.strength(), -1.0);
        rain.update(Some(t), wet, Say::Ours, FRAME, &w.rain_override, &w.kept);
        assert_eq!(w.strength(), 0.8);
        rain.update(Some(t), wet, Say::Story, FRAME, &w.rain_override, &w.kept);
        assert_eq!(w.strength(), -1.0);
        assert_eq!(on(&t, 17), w.look(DRY_LOOK));
    }

    #[test]
    fn rain_of_the_title_s_own_goes_on() {
        let mut w = World::new([RAIN, SUNNY, RAIN]);
        let t = w.tables();
        let mut rain = Rain::NEW;
        let own = sky(8, 8, 0.0);
        rain.update(Some(t), own, Say::Story, FRAME, &w.rain_override, &w.kept);
        assert_eq!(w.strength(), -1.0);
        rain.update(Some(t), own, Say::Ours, FRAME, &w.rain_override, &w.kept);
        assert_eq!(w.strength(), 0.8);
        assert_eq!(rain.swaps, [None; 3]);
    }

    #[test]
    fn a_strength_the_title_kept_does_not_come_back() {
        let mut w = World::new([RAIN, SUNNY, RAIN]);
        let t = w.tables();
        let mut rain = Rain::NEW;
        let wet = sky(17, 17, 0.0);
        rain.update(Some(t), wet, Say::Ours, FRAME, &w.rain_override, &w.kept);
        w.kept.store(w.rain_override.load(Relaxed), Relaxed);
        rain.update(Some(t), wet, Say::Ours, FRAME, &w.rain_override, &w.kept);
        assert_eq!(f32::from_bits(w.kept.load(Relaxed)), -1.0);
        w.rain_override.store(w.kept.load(Relaxed), Relaxed);
        rain.update(Some(t), wet, Say::Story, FRAME, &w.rain_override, &w.kept);
        assert_eq!(w.strength(), -1.0);
    }

    #[test]
    fn what_the_title_writes_is_left() {
        let mut w = World::new([RAIN, SUNNY, RAIN]);
        let t = w.tables();
        let mut rain = Rain::NEW;
        w.rain_override.store(0.25f32.to_bits(), Relaxed);
        rain.update(Some(t), sky(17, 17, 0.0), Say::Ours, FRAME, &w.rain_override, &w.kept);
        assert_eq!(w.strength(), 0.25);
        w.rain_override.store((-1.0f32).to_bits(), Relaxed);
        rain.update(Some(t), sky(17, 17, 0.0), Say::Ours, FRAME, &w.rain_override, &w.kept);
        assert!(w.strength() > 0.0);
        w.rain_override.store(0.5f32.to_bits(), Relaxed);
        rain.update(None, sky(17, 17, 0.0), Say::Ours, FRAME, &w.rain_override, &w.kept);
        assert_eq!(w.strength(), 0.5);
        t.slot(17).unwrap().store(w.look(DRY_LOOK), Relaxed);
        rain.update(Some(t), sky(18, 18, 0.0), Say::Ours, FRAME, &w.rain_override, &w.kept);
        assert_eq!(on(&t, 17), w.look(DRY_LOOK));
    }

    #[test]
    fn unsound_tables_and_looks_are_refused() {
        let mut w = World::new([RAIN, SUNNY, RAIN]);
        let t = w.tables();
        for (types, count, looks, look_count) in
            [(0, 20, t.looks, 2), (t.types, 16, t.looks, 2), (t.types, 513, t.looks, 2), (t.types + 4, 20, t.looks, 2), (t.types, 20, t.looks, 0)]
        {
            assert!(Tables::new(types, count, looks, look_count).is_none());
        }
        assert_eq!(t.rain(0), None);
        assert_eq!(t.rain(t.looks + 4), None);
        assert_eq!(t.rain(t.looks + 2 * LOOK_SIZE), None);
        assert!(t.wanted(20, &[None; 3]).is_none());
        assert!(t.wanted(usize::MAX, &[None; 3]).is_none());
    }

    #[test]
    fn other_bytes_are_left_alone() {
        let image = vec![0xccu8; 0x600_0000];
        assert!(checks(image.as_ptr() as usize, image.len()).is_err());
        assert!(checks(image.as_ptr() as usize, 16).is_err());
    }
}
