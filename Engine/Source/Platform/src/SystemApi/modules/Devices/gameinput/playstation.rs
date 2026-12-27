use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const SONY: u16 = 0x054C;
const DONGLE: u16 = 0x0BA0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sony {
    DualShock4,
    DualSense,
}

impl Sony {
    pub(super) fn of(vendor: u16, product: u16) -> Option<Sony> {
        match (vendor, product) {
            (SONY, 0x05C4 | 0x09CC | DONGLE) => Some(Sony::DualShock4),
            (SONY, 0x0CE6 | 0x0DF2) => Some(Sony::DualSense),
            _ => None,
        }
    }

    #[cfg(windows)]
    fn full_reports_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x02,
            Sony::DualSense => 0x05,
        }
    }

    #[cfg(windows)]
    fn pairing_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x12,
            Sony::DualSense => 0x09,
        }
    }

    #[cfg(windows)]
    fn name(self) -> &'static str {
        match self {
            Sony::DualShock4 => "DualShock 4",
            Sony::DualSense => "DualSense",
        }
    }
}

pub(super) type Trigger = [u8; 11];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Triggers {
    pub left: Trigger,
    pub right: Trigger,
}

pub(super) mod title_presets {
    use super::{Trigger, encode_multi_position};

    pub const RIFLE_SHOTGUN_SNIPER: [u8; 10] = [1, 1, 1, 1, 1, 1, 1, 2, 2, 1];
    pub const VEH_BRAKE_HEAVY: [u8; 10] = [0, 0, 0, 2, 3, 5, 5, 3, 2, 2];

    pub const LIGHTBAR_MAGENTA: [u8; 3] = [0xF3, 0x30, 0xD9];
    pub const LIGHTBAR_RED: [u8; 3] = [0xFF, 0x00, 0x00];
    pub const LIGHTBAR_AMBER: [u8; 3] = [0x94, 0x4F, 0x00];
    pub const LIGHTBAR_WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

    pub fn resistance(strengths: [u8; 10]) -> Trigger {
        encode_multi_position(0x21, strengths, 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerSetting {
    Off,
    Auto,
    ForceOn,
    Test,
    Demo,
}

fn parse_trigger_setting(raw: Option<&str>) -> TriggerSetting {
    let Some(val) = raw.map(str::trim) else {
        return TriggerSetting::Auto;
    };
    if val.is_empty() {
        return TriggerSetting::Auto;
    }
    if val == "0"
        || val.eq_ignore_ascii_case("off")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
    {
        return TriggerSetting::Off;
    }
    match val {
        "1" => TriggerSetting::ForceOn,
        "2" => TriggerSetting::Test,
        "3" => TriggerSetting::Demo,
        _ if val.eq_ignore_ascii_case("on")
            || val.eq_ignore_ascii_case("true")
            || val.eq_ignore_ascii_case("yes") =>
        {
            TriggerSetting::ForceOn
        }
        _ => TriggerSetting::Auto,
    }
}

fn trigger_setting() -> TriggerSetting {
    static SETTING: std::sync::LazyLock<TriggerSetting> = std::sync::LazyLock::new(|| {
        parse_trigger_setting(std::env::var("LEILA_DS_TRIGGERS").ok().as_deref())
    });
    *SETTING
}

pub(super) fn parse_flag(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

pub(super) fn env_flag(name: &str) -> bool {
    parse_flag(std::env::var(name).ok().as_deref())
}

static CONNECTED_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static RELEASING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn hooks_enabled() -> bool {
    match trigger_setting() {
        TriggerSetting::Off => false,
        TriggerSetting::ForceOn | TriggerSetting::Test | TriggerSetting::Demo => true,
        TriggerSetting::Auto => {
            #[cfg(windows)]
            {
                mode() != Mode::Off
            }
            #[cfg(not(windows))]
            {
                false
            }
        }
    }
}

pub(super) fn enabled() -> bool {
    use std::sync::atomic::Ordering;
    match trigger_setting() {
        TriggerSetting::Off => false,
        TriggerSetting::ForceOn | TriggerSetting::Test | TriggerSetting::Demo => true,
        TriggerSetting::Auto => {
            #[cfg(windows)]
            {
                (mode() != Mode::Off && CONNECTED_NOW.load(Ordering::Acquire)) || super::flydigi::connected()
            }
            #[cfg(not(windows))]
            {
                false
            }
        }
    }
}

#[cfg(windows)]
fn sync_active_hooks() {
    let active = enabled();
    leila_loader::vehicle_notch::set_active(active);
    leila_loader::ps5_rumble::set_active(active);
}

fn clear_effects() {
    *HOOKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Triggers::default();
    *LEVELS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Triggers::default();
    *TITLE_LIGHTBAR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

pub(super) fn configured_lightbar() -> Option<[u8; 3]> {
    static LIGHTBAR: std::sync::LazyLock<Option<[u8; 3]>> = std::sync::LazyLock::new(|| {
        let raw = std::env::var("LEILA_DS_LIGHTBAR").ok()?;
        parse_lightbar_color(&raw)
    });
    *LIGHTBAR
}

fn parse_lightbar_color(raw: &str) -> Option<[u8; 3]> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("off") {
        return Some([0, 0, 0]);
    }
    if s.eq_ignore_ascii_case("blue") {
        return Some(LIGHTBAR_DEFAULT);
    }
    if s.eq_ignore_ascii_case("red") {
        return Some(title_presets::LIGHTBAR_RED);
    }
    if s.eq_ignore_ascii_case("amber") || s.eq_ignore_ascii_case("orange") {
        return Some(title_presets::LIGHTBAR_AMBER);
    }
    if s.eq_ignore_ascii_case("magenta") || s.eq_ignore_ascii_case("pink") {
        return Some(title_presets::LIGHTBAR_MAGENTA);
    }
    if s.eq_ignore_ascii_case("white") {
        return Some(title_presets::LIGHTBAR_WHITE);
    }
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

fn test_effect() -> Triggers {
    Triggers {
        left: zone_effect(0x21, 7, 0),
        right: zone_effect(0x21, 7, 0),
    }
}

fn title_demo_effect() -> Triggers {
    Triggers {
        left: title_presets::resistance(title_presets::VEH_BRAKE_HEAVY),
        right: title_presets::resistance(title_presets::RIFLE_SHOTGUN_SNIPER),
    }
}

pub(super) const fn effect_off() -> Trigger {
    [0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

pub(super) fn encode_multi_position(mode: u8, strengths: [u8; 10], frequency_hz: u8) -> Trigger {
    let mut effect = [0u8; 11];
    let mut mask = 0u16;
    let mut packed = 0u32;
    for (zone, &strength) in strengths.iter().enumerate() {
        if strength == 0 {
            continue;
        }
        mask |= 1u16 << zone;
        let force = u32::from(strength.min(8) - 1);
        packed |= force << (3 * zone);
    }
    if mask == 0 {
        return effect_off();
    }
    effect[0] = mode;
    effect[1] = (mask & 0xFF) as u8;
    effect[2] = ((mask >> 8) & 0x03) as u8;
    effect[3..7].copy_from_slice(&packed.to_le_bytes());
    effect[9] = frequency_hz;
    effect
}

fn zone_effect(mode: u8, force: u8, frequency: u8) -> Trigger {
    let mut effect = [0u8; 11];
    effect[0] = mode;
    effect[1] = 0xFF;
    effect[2] = 0x03;
    let force = u32::from(force.min(7));
    let mut bits = 0u32;
    for zone in 0..10 {
        bits |= force << (3 * zone);
    }
    effect[3..7].copy_from_slice(&bits.to_le_bytes());
    effect[9] = frequency;
    effect
}

static HOOKED: std::sync::Mutex<Triggers> = std::sync::Mutex::new(Triggers {
    left: [0; 11],
    right: [0; 11],
});
static LEVELS: std::sync::Mutex<Triggers> = std::sync::Mutex::new(Triggers {
    left: [0; 11],
    right: [0; 11],
});

fn lock_triggers(slot: &'static std::sync::Mutex<Triggers>) -> Triggers {
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

static LIVE_TRIGGER_INTENSITY: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0xFF);

fn configured_trigger_intensity() -> super::ps5_trigger::Intensity {
    static INTENSITY: std::sync::LazyLock<super::ps5_trigger::Intensity> =
        std::sync::LazyLock::new(|| {
            let word = leila_core::switch::word(
                "LEILA_DS_TRIGGER_STRENGTH",
                &["strong", "medium", "weak", "off"],
            );
            super::ps5_trigger::Intensity::parse(word)
        });
    *INTENSITY
}

pub(super) fn trigger_intensity() -> super::ps5_trigger::Intensity {
    let raw = LIVE_TRIGGER_INTENSITY.load(std::sync::atomic::Ordering::Acquire);
    if raw == 0xFF {
        configured_trigger_intensity()
    } else {
        super::ps5_trigger::Intensity::from_raw(raw)
    }
}

pub(super) fn set_live_trigger_intensity(spec: &str) {
    let intensity = super::ps5_trigger::Intensity::parse(Some(spec));
    LIVE_TRIGGER_INTENSITY.store(intensity as u8, std::sync::atomic::Ordering::Release);
}

pub(super) fn triggers() -> Triggers {
    if RELEASING.load(std::sync::atomic::Ordering::Acquire) || !enabled() {
        return Triggers::default();
    }
    match trigger_setting() {
        TriggerSetting::Test => return test_effect(),
        TriggerSetting::Demo => return title_demo_effect(),
        _ => {}
    }
    let intensity = trigger_intensity();
    if intensity == super::ps5_trigger::Intensity::Off {
        return Triggers::default();
    }
    let raw = per_trigger(lock_triggers(&HOOKED), lock_triggers(&LEVELS));
    Triggers {
        left: super::ps5_trigger::scale_encoded(raw.left, intensity),
        right: super::ps5_trigger::scale_encoded(raw.right, intensity),
    }
}

fn per_trigger(built: Triggers, levels: Triggers) -> Triggers {
    let pick = |own: Trigger, level: Trigger| if own[0] != 0 { own } else { level };
    Triggers {
        left: pick(built.left, levels.left),
        right: pick(built.right, levels.right),
    }
}

pub(super) fn resolve_trigger_transition(sent: Triggers, wanted: Triggers) -> Triggers {
    let transition = |prev: Trigger, next: Trigger| -> Trigger {
        if next[0] != 0 {
            next
        } else if prev[0] != 0 && prev[0] != 0x05 {
            effect_off()
        } else {
            [0u8; 11]
        }
    };
    Triggers {
        left: transition(sent.left, wanted.left),
        right: transition(sent.right, wanted.right),
    }
}

pub(super) const SDL_EFFECT_LEN: usize = 47;

pub(super) fn sdl_effect(triggers: Triggers, lightbar: Option<[u8; 3]>) -> [u8; SDL_EFFECT_LEN] {
    let mut e = [0u8; SDL_EFFECT_LEN];
    if triggers.right[0] != 0 {
        e[0] |= 0x04;
        e[10..21].copy_from_slice(&triggers.right);
    }
    if triggers.left[0] != 0 {
        e[0] |= 0x08;
        e[21..32].copy_from_slice(&triggers.left);
    }
    if let Some([red, green, blue]) = lightbar {
        e[1] |= 0x04;
        e[38] |= 0x02;
        e[41] = 0x02;
        e[44] = red;
        e[45] = green;
        e[46] = blue;
    }
    e
}

pub(super) fn sdl_release_effect(reset_lightbar: bool) -> [u8; SDL_EFFECT_LEN] {
    sdl_effect(
        Triggers {
            left: effect_off(),
            right: effect_off(),
        },
        reset_lightbar.then_some(LIGHTBAR_DEFAULT),
    )
}

pub(super) fn releasing() -> bool {
    RELEASING.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(windows)]
pub(super) fn set_sdl_connected(connected: bool) {
    use std::sync::atomic::Ordering;
    if RELEASING.load(Ordering::Acquire) {
        return;
    }
    if CONNECTED_NOW.swap(connected, Ordering::AcqRel) != connected {
        sync_active_hooks();
        if !enabled() {
            clear_effects();
        }
    }
}

pub(super) fn set_levels(left: f32, right: f32) {
    if RELEASING.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut levels = LEVELS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *levels = Triggers {
        left: vibration(left),
        right: vibration(right),
    };
}

fn parse_wall_mode(raw: Option<&str>) -> bool {
    let raw = raw.map(std::ffi::OsStr::new);
    leila_core::switch::word_in("LEILA_DS_TRIGGER_RUMBLE", raw, &["wall"]).is_some()
}

fn trigger_rumble_wall() -> bool {
    static WALL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        parse_wall_mode(std::env::var("LEILA_DS_TRIGGER_RUMBLE").ok().as_deref())
    });
    *WALL
}

fn vibration(level: f32) -> Trigger {
    vibration_for_mode(level, trigger_rumble_wall())
}

fn vibration_for_mode(level: f32, wall: bool) -> Trigger {
    if level <= 0.0 {
        return [0u8; 11];
    }
    let clamped = level.clamp(0.0, 1.0);
    let force = (clamped * 7.0).round() as u8;
    if force == 0 {
        return [0u8; 11];
    }
    if wall {
        zone_effect(0x21, force, 0)
    } else {
        let freq = (28.0 + clamped * 52.0).round() as u8;
        zone_effect(0x26, force, freq)
    }
}

#[cfg(windows)]
const APPLY_RVA: usize = 0xc16250;
#[cfg(windows)]
const APPLY_SLOT_RVA: usize = 0x65f1cf0;
#[cfg(windows)]
const IMAGE_MAX: usize = 0xb06c200;

static TITLE_LIGHTBAR: std::sync::Mutex<Option<[u8; 3]>> = std::sync::Mutex::new(None);

static LIVE_LIGHTBAR: std::sync::Mutex<Option<Option<[u8; 3]>>> = std::sync::Mutex::new(None);

pub(super) fn set_live_lightbar(spec: Option<&str>) {
    let parsed = spec.and_then(|s| {
        let s = s.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("dynamic") {
            None
        } else {
            parse_lightbar_color(s)
        }
    });
    if parsed.is_none() {
        let mut title = TITLE_LIGHTBAR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if title.is_none() {
            *title = Some(LIGHTBAR_DEFAULT);
        }
    }
    *LIVE_LIGHTBAR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(parsed);
}

pub(super) fn lightbar() -> Option<[u8; 3]> {
    let live = *LIVE_LIGHTBAR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match live {
        Some(Some(rgb)) => Some(rgb),
        Some(None) => *TITLE_LIGHTBAR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        None => configured_lightbar().or_else(|| {
            *TITLE_LIGHTBAR
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }),
    }
}

const LIGHTBAR_DEFAULT: [u8; 3] = [0, 0, 0x40];

#[cfg(windows)]
pub(super) fn install_hook() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    CONNECTED_NOW.store(present(), Ordering::Release);
    if !hooks_enabled() {
        tracing::debug!("adaptive triggers: disabled (LEILA_DS_TRIGGERS=0 or LEILA_DUALSENSE=0)");
        return;
    }
    let active = enabled();
    let Some(base) = crate::runtime::main_image() else {
        return;
    };
    let size = crate::runtime::image_size(base);
    if APPLY_SLOT_RVA + std::mem::size_of::<usize>() > size {
        return;
    }
    let slot = (base + APPLY_SLOT_RVA) as *mut usize;
    let original = base + APPLY_RVA;
    if unsafe { std::ptr::read_volatile(slot) } != original {
        tracing::debug!("adaptive triggers: the pad apply slot is not this build's");
        return;
    }
    let mut old = 0;
    if unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old,
        )
    } == 0
    {
        tracing::warn!("adaptive triggers: could not make the pad apply slot writable");
        return;
    }
    unsafe { std::ptr::write_volatile(slot, apply_hook as *const () as usize) };
    unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            old,
            &mut old,
        )
    };
    ORIGINAL.store(original, Ordering::Release);
    if active {
        tracing::info!("adaptive triggers: forwarding the title's DualSense effects");
    } else {
        tracing::info!(
            "adaptive triggers: hooks ready in standby (will activate automatically when a PlayStation pad connects; LEILA_DS_TRIGGERS=0 disables)"
        );
    }
    let log = env_flag("LEILA_PAD_EFFECTS_LOG");
    unsafe {
        leila_loader::vehicle_notch::install(base, size, log, active);
        leila_loader::ps5_rumble::install(base, size, active);
    }
}

#[cfg(windows)]
static ORIGINAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
unsafe extern "system" fn apply_hook(
    pad: *mut std::ffi::c_void,
    list: *const std::ffi::c_void,
) -> u8 {
    use std::sync::atomic::Ordering;
    leila_loader::vehicle_notch::set_pad(pad as usize);
    let original = ORIGINAL.load(Ordering::Acquire);
    if original == 0 {
        return 0;
    }
    let original: unsafe extern "system" fn(*mut std::ffi::c_void, *const std::ffi::c_void) -> u8 =
        unsafe { std::mem::transmute(original) };
    let result = unsafe { original(pad, list) };
    if (enabled() || super::lights::wanted())
        && !RELEASING.load(Ordering::Acquire)
        && let Some(base) = crate::runtime::main_image()
    {
        unsafe { capture(base, list) };
    }
    result
}

#[cfg(windows)]
fn note_target(ty: i32, target: u32) {
    static SEEN: std::sync::Mutex<Vec<(i32, u32)>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.len() < 64 && !seen.contains(&(ty, target)) {
        seen.push((ty, target));
        tracing::info!(kind = ty, target, "adaptive triggers: first effect of this kind for this target (0/1 motors, 2 L2, 3 R2, 4 light bar)");
    }
}

#[cfg(windows)]
unsafe fn capture(base: usize, list: *const std::ffi::c_void) {
    if list.is_null() {
        return;
    }
    let objects =
        unsafe { std::ptr::read_unaligned(list.cast::<*const *const std::ffi::c_void>()) };
    let count = unsafe { std::ptr::read_unaligned((list as *const u8).add(8).cast::<u32>()) };
    if objects.is_null() || count == 0 || count > 64 {
        return;
    }
    let in_image = |address: usize, size: usize| {
        address >= base && address.saturating_add(size) <= base.saturating_add(IMAGE_MAX)
    };
    let mut found = lock_triggers(&HOOKED);
    for index in 0..count as usize {
        let object = unsafe { std::ptr::read_unaligned(objects.add(index)) };
        if object.is_null() {
            continue;
        }
        let vtable = unsafe { std::ptr::read_unaligned(object.cast::<usize>()) };
        if !in_image(vtable, 16) {
            continue;
        }
        let getter = unsafe { std::ptr::read_unaligned((vtable as *const usize).add(1)) };
        if !in_image(getter, 1) {
            continue;
        }
        let getter: unsafe extern "system" fn(*const std::ffi::c_void) -> i32 =
            unsafe { std::mem::transmute(getter) };
        let ty = unsafe { getter(object) };
        let target = unsafe { std::ptr::read_unaligned((object as *const u8).add(8).cast::<u32>()) };
        let values = unsafe { std::ptr::read_unaligned((object as *const u8).add(0x10).cast::<[u8; 16]>()) };
        note_target(ty, target);
        if target == 4 {
            let colour = match ty {
                1 => Some([values[0], values[1], values[2]]),
                2 => Some(LIGHTBAR_DEFAULT),
                _ => None,
            };
            if let Some(colour) = colour {
                *TITLE_LIGHTBAR
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(colour);
            }
            continue;
        }
        let slot = match target {
            2 => &mut found.left,
            3 => &mut found.right,
            _ => continue,
        };
        let Some(effect) = super::ps5_trigger::decode(ty, &values) else {
            continue;
        };
        let bytes = super::ps5_trigger::encode(effect);
        *slot = if bytes[0] == 0x05 { [0; 11] } else { bytes };
    }
    *HOOKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = found;
}

fn hat(value: u8) -> u32 {
    match value & 0xF {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    }
}

const BUTTONS: [(usize, u8, u32); 11] = [
    (0, 0x10, X),
    (0, 0x20, A),
    (0, 0x40, B),
    (0, 0x80, Y),
    (1, 0x01, LEFT_SHOULDER),
    (1, 0x02, RIGHT_SHOULDER),
    (1, 0x10, VIEW),
    (1, 0x20, MENU),
    (1, 0x40, LEFT_STICK),
    (1, 0x80, RIGHT_STICK),
    (2, 0x02, VIEW),
];

fn report_offsets(pad: Sony, report_id: u8, bluetooth: bool) -> Option<(usize, usize, usize)> {
    match (pad, report_id, bluetooth) {
        (Sony::DualSense, 0x01, false) => Some((1, 5, 8)),
        (Sony::DualSense, 0x31, true) => Some((2, 6, 9)),
        (Sony::DualSense, 0x01, true) => Some((1, 8, 5)),
        (Sony::DualShock4, 0x01, _) => Some((1, 8, 5)),
        (Sony::DualShock4, 0x11, _) => Some((3, 10, 7)),
        _ => None,
    }
}

#[cfg(any(windows, test))]
fn raw_clicks(pad: Sony, report: &[u8], bluetooth: bool) -> (bool, bool) {
    let Some(&report_id) = report.first() else {
        return (false, false);
    };
    let Some((_, _, buttons)) = report_offsets(pad, report_id, bluetooth) else {
        return (false, false);
    };
    if report.len() < buttons + 3 {
        return (false, false);
    }
    let bytes = &report[buttons..buttons + 3];
    (bytes[1] & 0x10 != 0, bytes[2] & 0x02 != 0)
}

#[cfg(any(windows, test))]
fn apply_split_click(state: &mut PadState, create_held: bool) {
    if !create_held {
        state.buttons &= !VIEW;
    }
    state.buttons |= MENU;
}

pub(super) fn parse(pad: Sony, report: &[u8], bluetooth: bool) -> Option<PadState> {
    let (sticks, triggers, buttons) = report_offsets(pad, *report.first()?, bluetooth)?;
    if report.len() < sticks + 4 || report.len() < triggers + 2 || report.len() < buttons + 3 {
        return None;
    }
    let bytes = &report[buttons..buttons + 3];
    let axis = |v: u8| ((f32::from(v) - 127.5) / 127.5).clamp(-1.0, 1.0);
    Some(PadState {
        buttons: BUTTONS
            .iter()
            .filter(|&&(byte, mask, _)| bytes[byte] & mask != 0)
            .fold(hat(bytes[0]), |all, &(_, _, bit)| all | bit),
        left_trigger: f32::from(report[triggers]) / 255.0,
        right_trigger: f32::from(report[triggers + 1]) / 255.0,
        left_x: axis(report[sticks]),
        left_y: -axis(report[sticks + 1]),
        right_x: axis(report[sticks + 2]),
        right_y: -axis(report[sticks + 3]),
    })
}

#[cfg(any(windows, test))]
const FULL_PRESS: f32 = 0.95;

#[cfg(any(windows, test))]
fn full_press_short_of_end(state: &mut PadState) {
    let stretch = |value: f32| (value / FULL_PRESS).min(1.0);
    state.left_trigger = stretch(state.left_trigger);
    state.right_trigger = stretch(state.right_trigger);
}

fn mac(pairing: &[u8]) -> Option<[u8; 6]> {
    let mac: [u8; 6] = pairing.get(1..7)?.try_into().ok()?;
    (mac != [0; 6]).then_some(mac)
}

fn serial_mac(serial: &str) -> Option<[u8; 6]> {
    let digits: Vec<u8> = serial
        .bytes()
        .filter(|c| !matches!(c, b':' | b'-'))
        .map(|c| char::from(c).to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    if digits.len() != 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (byte, pair) in mac.iter_mut().rev().zip(digits.chunks(2)) {
        *byte = pair[0] << 4 | pair[1];
    }
    (mac != [0; 6]).then_some(mac)
}

fn dongle_empty(report: &[u8]) -> bool {
    report.len() >= 64 && report[0] == 0x01 && report[31] & 0x04 != 0
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[cfg(test)]
pub(super) fn rumble_report(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
) -> Vec<u8> {
    rumble_report_with_lightbar(pad, bluetooth, length, low, high, triggers, None)
}

fn quiet_motor_flags() -> bool {
    static QUIET: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| env_flag("LEILA_DS_HAPTICS_FLAGS"));
    *QUIET
}

pub(super) fn rumble_report_with_lightbar(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
    lightbar: Option<[u8; 3]>,
) -> Vec<u8> {
    report(pad, bluetooth, length, low, high, triggers, lightbar, false, quiet_motor_flags() || super::speaker::on())
}

#[allow(clippy::too_many_arguments)]
fn report(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
    lightbar: Option<[u8; 3]>,
    stop_motors: bool,
    quiet: bool,
) -> Vec<u8> {
    let (low, high) = ((low >> 8) as u8, (high >> 8) as u8);
    let min_usb = if pad == Sony::DualSense && lightbar.is_some() {
        48
    } else {
        32
    };
    let mut r = vec![0u8; if bluetooth { 78 } else { length.max(min_usb) }];
    let common = match (pad, bluetooth) {
        (Sony::DualSense, false) => {
            r[0] = 0x02;
            1
        }
        (Sony::DualSense, true) => {
            r[0] = 0x31;
            r[1] = 0x00;
            r[2] = 0x10;
            3
        }
        (Sony::DualShock4, false) => {
            r[0] = 0x05;
            1
        }
        (Sony::DualShock4, true) => {
            r[0] = 0x11;
            r[1] = 0xC0;
            3
        }
    };
    r[common] = match pad {
        Sony::DualSense if !quiet || stop_motors || low != 0 || high != 0 => 0x03,
        Sony::DualSense => 0x00,
        Sony::DualShock4 => 0x01,
    };
    let motors = match pad {
        Sony::DualSense => common + 2,
        Sony::DualShock4 => common + 3,
    };
    r[motors] = high;
    r[motors + 1] = low;
    match pad {
        Sony::DualSense => {
            if triggers.right[0] != 0 {
                r[common] |= 0x04;
                r[common + 10..common + 21].copy_from_slice(&triggers.right);
            }
            if triggers.left[0] != 0 {
                r[common] |= 0x08;
                r[common + 21..common + 32].copy_from_slice(&triggers.left);
            }
            if let Some([red, green, blue]) = lightbar
                && r.len() > common + 46
            {
                r[common + 1] |= 0x04;
                r[common + 38] |= 0x02;
                r[common + 41] = 0x02;
                r[common + 44] = red;
                r[common + 45] = green;
                r[common + 46] = blue;
            }
        }
        Sony::DualShock4 => {
            if let Some([red, green, blue]) = lightbar
                && r.len() > common + 7
            {
                r[common] |= 0x02;
                r[common + 5] = red;
                r[common + 6] = green;
                r[common + 7] = blue;
            }
        }
    }
    if bluetooth {
        let crc = crc32(&[&[0xA2], &r[..74]]);
        r[74..].copy_from_slice(&crc.to_le_bytes());
        r.resize(length.max(78), 0);
    }
    r
}

pub(super) fn release_report(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    reset_lightbar: bool,
) -> Vec<u8> {
    report(
        pad,
        bluetooth,
        length,
        0,
        0,
        Triggers {
            left: effect_off(),
            right: effect_off(),
        },
        reset_lightbar.then_some(LIGHTBAR_DEFAULT),
        true,
        quiet_motor_flags(),
    )
}

#[cfg(windows)]
pub(super) use host::{hid_paths, identity, pads_into, rumble, stop_rumble};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Auto,
    Both,
}

fn parse_dualsense_mode(raw: Option<&str>) -> Mode {
    let Some(val) = raw.map(str::trim) else {
        return Mode::Auto;
    };
    if val == "0"
        || val.eq_ignore_ascii_case("off")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
    {
        return Mode::Off;
    }
    if val == "1" {
        return Mode::Both;
    }
    Mode::Auto
}

#[cfg(windows)]
pub(super) fn mode() -> Mode {
    static MODE: std::sync::LazyLock<Mode> = std::sync::LazyLock::new(|| {
        parse_dualsense_mode(std::env::var("LEILA_DUALSENSE").ok().as_deref())
    });
    *MODE
}

pub(crate) fn touchpad_map_enabled() -> bool {
    #[cfg(windows)]
    {
        mode() != Mode::Off && super::touchpad::mode().map_enabled()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
pub(super) fn present() -> bool {
    mode() != Mode::Off && hid_paths().iter().any(|path| in_path(&String::from_utf16_lossy(path)).is_some())
}

pub(super) fn in_path(path: &str) -> Option<Sony> {
    let (vendor, product) = usb_in_path(path)?;
    Sony::of(vendor, product)
}

fn usb_in_path(path: &str) -> Option<super::remap::UsbId> {
    let path = path.to_ascii_lowercase();
    let hex = |key: &str| -> Option<u16> {
        let at = path.find(key)? + key.len();
        u16::from_str_radix(path.get(at..at + 4)?, 16).ok()
    };
    let vendor = hex("vid_").or_else(|| hex("vid&0002"))?;
    let product = hex("pid_").or_else(|| hex("pid&"))?;
    Some((vendor, product))
}

#[cfg(test)]
pub(super) fn slots(
    mode: Mode,
    mut xinput: [Option<PadState>; super::PADS],
    assigned: &mut [Option<u64>; super::PADS],
    hid: impl FnOnce() -> Vec<(u64, PadState)>,
) -> [Option<PadState>; super::PADS] {
    if mode == Mode::Off || mode == Mode::Auto && xinput.iter().any(Option::is_some) {
        assigned.fill(None);
        return xinput;
    }
    let pads = hid();
    for (slot, owner) in xinput.iter_mut().zip(assigned.iter_mut()) {
        if slot.is_none()
            && let Some((_, state)) = pads.iter().find(|(id, _)| Some(*id) == *owner)
        {
            *slot = Some(*state);
        } else {
            *owner = None;
        }
    }
    for (id, state) in pads {
        if assigned.contains(&Some(id)) {
            continue;
        }
        let Some(slot) = xinput.iter().position(Option::is_none) else {
            break;
        };
        xinput[slot] = Some(state);
        assigned[slot] = Some(id);
    }
    xinput
}

#[cfg(windows)]
mod host {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Condvar, LazyLock, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid, HidD_GetPreparsedData,
        HidD_GetSerialNumberString, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{
        CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
    };
    use windows_sys::Win32::System::Threading::CreateEventW;

    use super::{
        CONNECTED_NOW, DONGLE, PadState, RELEASING, SONY, Sony, Triggers, apply_split_click,
        clear_effects, dongle_empty, effect_off, enabled, full_press_short_of_end, lightbar, mac,
        parse, raw_clicks, release_report, resolve_trigger_transition, rumble_report_with_lightbar,
        serial_mac, sync_active_hooks, triggers,
    };

    const SCAN: Duration = Duration::from_secs(2);

    const QUIET_MS: u32 = 500;

    const WRITE_MS: u32 = 100;

    struct Pad {
        id: u64,
        handle: usize,
        path: Vec<u16>,
        mac: Option<[u8; 6]>,
        state: Option<PadState>,
        touch_pulse: Option<(u32, Instant)>,
        rumble: (u16, u16),
        releasing: bool,
    }

    static PADS: Mutex<Vec<Pad>> = Mutex::new(Vec::new());
    static RELEASED: Condvar = Condvar::new();

    fn lock() -> std::sync::MutexGuard<'static, Vec<Pad>> {
        PADS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    static TWINS: Mutex<Vec<(Vec<u16>, [u8; 6])>> = Mutex::new(Vec::new());

    fn fill_states_at(pads: &[Pad], now: Instant, out: &mut Vec<(u64, PadState)>) {
        out.clear();
        out.extend(pads.iter().filter_map(|pad| {
            let mut state = pad.state?;
            if let Some((buttons, expires)) = pad.touch_pulse
                && now < expires
            {
                state.buttons |= buttons;
            }
            Some((pad.id, state))
        }));
    }

    fn fill_states(pads: &[Pad], out: &mut Vec<(u64, PadState)>) {
        fill_states_at(pads, Instant::now(), out);
    }

    pub(in super::super) fn pads_into(out: &mut Vec<(u64, PadState)>) {
        static STARTED: LazyLock<()> = LazyLock::new(|| {
            std::thread::spawn(|| {
                while !RELEASING.load(Ordering::Acquire) {
                    scan();
                    std::thread::sleep(SCAN);
                }
            });
        });
        LazyLock::force(&STARTED);
        let pads = lock();
        fill_states(&pads, out)
    }

    pub(in super::super) fn identity(id: u64) -> Option<(&'static str, Option<super::super::remap::UsbId>)> {
        let pads = lock();
        let pad = pads.iter().find(|p| p.id == id)?;
        let path = String::from_utf16_lossy(&pad.path);
        let usb = super::usb_in_path(&path);
        let name = usb.and_then(|(v, p)| Sony::of(v, p)).map_or("PlayStation controller", Sony::name);
        Some((name, usb))
    }

    pub(in super::super) fn rumble(id: u64, low: u16, high: u16) {
        if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
            pad.rumble = (low, high);
        }
    }

    pub(in super::super) fn stop_rumble() -> bool {
        RELEASING.store(true, Ordering::Release);
        CONNECTED_NOW.store(false, Ordering::Release);
        sync_active_hooks();
        clear_effects();
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut pads = lock();
        if pads.is_empty() {
            return false;
        }
        let cancel_waiting = |pads: &mut Vec<Pad>| {
            for pad in pads.iter_mut() {
                pad.rumble = (0, 0);
                if !pad.releasing {
                    unsafe { CancelIoEx(pad.handle as HANDLE, std::ptr::null()) };
                }
            }
        };
        cancel_waiting(&mut pads);
        while !pads.is_empty() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let step = left.min(Duration::from_millis(50));
            let (guard, wait_result) = RELEASED
                .wait_timeout(pads, step)
                .unwrap_or_else(PoisonError::into_inner);
            pads = guard;
            if wait_result.timed_out() && !pads.is_empty() {
                cancel_waiting(&mut pads);
            }
        }
        true
    }

    pub(super) fn on_pad_disconnected(id: u64) {
        let any_open = {
            let mut pads = lock();
            pads.retain(|pad| pad.id != id);
            let any = !pads.is_empty();
            CONNECTED_NOW.store(any, Ordering::Release);
            RELEASED.notify_all();
            any
        };
        if !any_open {
            sync_active_hooks();
            if !enabled() {
                clear_effects();
            }
        }
    }

    #[cfg(test)]
    pub(super) fn insert_test_pad(id: u64, releasing: bool) {
        lock().push(Pad {
            id,
            handle: 0,
            path: Vec::new(),
            mac: None,
            state: None,
            touch_pulse: None,
            rumble: (0x8000, 0x4000),
            releasing,
        });
        CONNECTED_NOW.store(true, Ordering::Release);
        sync_active_hooks();
    }

    #[cfg(test)]
    #[test]
    fn fill_states_reuses_capacity_and_skips_silent_pads() {
        let state = PadState {
            buttons: 0x4,
            ..Default::default()
        };
        let pad = |id, state, touch_pulse| Pad {
            id,
            handle: 0,
            path: Vec::new(),
            mac: None,
            state,
            touch_pulse,
            rumble: (0, 0),
            releasing: false,
        };
        let t0 = Instant::now();
        let pads = [
            pad(1, Some(state), Some((super::UP, t0 + Duration::from_millis(80)))),
            pad(2, None, Some((super::DOWN, t0 + Duration::from_millis(80)))),
        ];
        let mut out = Vec::with_capacity(2);
        out.push((99, PadState::default()));
        let pointer = out.as_ptr();
        let capacity = out.capacity();

        fill_states_at(&pads, t0 + Duration::from_millis(20), &mut out);
        assert_eq!(
            out,
            [(
                1,
                PadState {
                    buttons: 0x4 | super::UP,
                    ..Default::default()
                }
            )]
        );
        assert_eq!(out.capacity(), capacity);
        assert_eq!(out.as_ptr(), pointer);

        fill_states_at(&pads, t0 + Duration::from_millis(80), &mut out);
        assert_eq!(out, [(1, state)]);
    }

    #[cfg(test)]
    #[test]
    fn split_click_override_keeps_create_view_bit_when_both_held() {
        let mut only_touchpad = PadState {
            buttons: super::VIEW,
            ..Default::default()
        };
        apply_split_click(&mut only_touchpad, false);
        assert_eq!(only_touchpad.buttons, super::MENU);

        let mut with_create = PadState {
            buttons: super::VIEW,
            ..Default::default()
        };
        apply_split_click(&mut with_create, true);
        assert_eq!(with_create.buttons, super::VIEW | super::MENU);
    }

    struct Reports {
        input: Vec<u8>,
        feature: Vec<u8>,
        output: usize,
    }

    impl Reports {
        fn for_device(handle: HANDLE) -> Option<Self> {
            let mut data = 0;
            if !unsafe { HidD_GetPreparsedData(handle, &mut data) } {
                return None;
            }
            let mut caps = HIDP_CAPS::default();
            let status = unsafe { HidP_GetCaps(data, &mut caps) };
            unsafe { HidD_FreePreparsedData(data) };
            if status != HIDP_STATUS_SUCCESS
                || caps.InputReportByteLength == 0
                || caps.FeatureReportByteLength == 0
            {
                return None;
            }
            Some(Self {
                input: vec![0; usize::from(caps.InputReportByteLength)],
                feature: vec![0; usize::from(caps.FeatureReportByteLength)],
                output: usize::from(caps.OutputReportByteLength),
            })
        }
    }

    fn feature(handle: HANDLE, id: u8, buffer: &mut [u8]) -> bool {
        buffer.fill(0);
        buffer[0] = id;
        unsafe { HidD_GetFeature(handle, buffer.as_mut_ptr().cast(), buffer.len() as u32) }
    }

    fn full_reports(handle: HANDLE, pad: Sony, buffer: &mut [u8]) -> bool {
        feature(handle, pad.full_reports_feature(), buffer)
    }

    fn address(handle: HANDLE, pad: Sony, bluetooth: bool, buffer: &mut [u8]) -> Option<[u8; 6]> {
        if pad == Sony::DualShock4 && bluetooth {
            let mut serial = [0u16; 128];
            let ok = unsafe {
                HidD_GetSerialNumberString(
                    handle,
                    serial.as_mut_ptr().cast(),
                    size_of_val(&serial) as u32,
                )
            };
            let end = serial.iter().position(|&c| c == 0).unwrap_or(serial.len());
            return ok
                .then(|| serial_mac(&String::from_utf16_lossy(&serial[..end])))
                .flatten();
        }
        feature(handle, pad.pairing_feature(), buffer)
            .then(|| mac(buffer))
            .flatten()
    }

    fn write(handle: HANDLE, event: HANDLE, report: &[u8]) -> bool {
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event;
        let mut put = 0;
        let started = unsafe {
            WriteFile(
                handle,
                report.as_ptr(),
                report.len() as u32,
                std::ptr::null_mut(),
                &mut overlapped,
            )
        };
        if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
            return false;
        }
        if unsafe { GetOverlappedResultEx(handle, &overlapped, &mut put, WRITE_MS, 0) } != 0 {
            return true;
        }
        unsafe {
            CancelIoEx(handle, &overlapped);
            GetOverlappedResult(handle, &overlapped, &mut put, 1);
        }
        false
    }

    fn scan() {
        if RELEASING.load(Ordering::Acquire) {
            return;
        }
        let paths = hid_paths();
        {
            let pads = lock();
            TWINS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(path, mac)| {
                    paths.contains(path) && pads.iter().any(|pad| pad.mac == Some(*mac))
                });
        }
        for path in paths {
            if RELEASING.load(Ordering::Acquire) {
                return;
            }
            let lower = String::from_utf16_lossy(&path).to_ascii_lowercase();
            if !lower.contains("054c") {
                continue;
            }
            if lock().iter().any(|pad| pad.path == path)
                || TWINS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .any(|(twin, _)| *twin == path)
            {
                continue;
            }
            let Some((handle, mut reports, pad, dongle)) = open(&path) else {
                continue;
            };
            let bluetooth = lower.contains("{00001124-") || reports.input.len() > 64;
            let link = Link {
                pad,
                dongle,
                bluetooth,
            };
            let name = pad.name();
            if !full_reports(handle, pad, &mut reports.feature) {
                tracing::debug!(path = %lower, pad = name, "PlayStation pad listed but not answering");
                unsafe { CloseHandle(handle) };
                continue;
            }
            let mac = address(handle, pad, bluetooth, &mut reports.feature);
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let raw = handle as usize;
            let id = {
                let mut pads = lock();
                if RELEASING.load(Ordering::Acquire) {
                    None
                } else {
                    let twin = mac.is_some() && pads.iter().any(|pad| pad.mac == mac);
                    (!twin).then(|| {
                        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                        pads.push(Pad {
                            id,
                            handle: raw,
                            path: path.clone(),
                            mac,
                            state: None,
                            touch_pulse: None,
                            rumble: (0, 0),
                            releasing: false,
                        });
                        id
                    })
                }
            };
            let Some(id) = id else {
                if !RELEASING.load(Ordering::Acquire) {
                    tracing::info!(path = %lower, pad = name, bluetooth, "PlayStation pad already open over the other transport");
                    if let Some(mac) = mac {
                        TWINS
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((path, mac));
                    }
                }
                unsafe { CloseHandle(handle) };
                continue;
            };
            tracing::info!(path = %lower, pad = name, bluetooth, "PlayStation pad connected");
            let was_connected = CONNECTED_NOW.swap(true, Ordering::AcqRel);
            sync_active_hooks();
            super::super::haptics::on_playstation_connected();
            if !was_connected && enabled() {
                tracing::info!(
                    "PlayStation pad active: DualSense adaptive triggers, light bar, R2 notch, and PS5 rumble curve enabled"
                );
            }
            if let Err(error) = std::thread::Builder::new()
                .name("PlayStation pad reader".into())
                .spawn(move || read(raw as HANDLE, id, link, reports))
            {
                on_pad_disconnected(id);
                unsafe { CloseHandle(handle) };
                tracing::warn!(%error, "could not start a PlayStation pad reader");
            }
        }
        let any_open = !lock().is_empty();
        if CONNECTED_NOW.swap(any_open, Ordering::AcqRel) != any_open {
            sync_active_hooks();
        }
    }

    #[derive(Clone, Copy)]
    struct Link {
        pad: Sony,
        dongle: bool,
        bluetooth: bool,
    }

    fn read(handle: HANDLE, id: u64, link: Link, mut reports: Reports) {
        let Link {
            pad: kind,
            dongle,
            bluetooth,
        } = link;
        let set = |state: Option<PadState>, pulse: Option<Option<(u32, Instant)>>| {
            lock().iter_mut().find(|pad| pad.id == id).map(|pad| {
                pad.state = state;
                if let Some(pulse) = pulse {
                    pad.touch_pulse = pulse;
                }
                pad.rumble
            })
        };
        let touchpad_mode = super::super::touchpad::mode();
        let mut touchpad = super::super::touchpad::TouchpadTracker::new();
        let (event, wrote) = unsafe {
            (
                CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
                CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
            )
        };
        let (mut sent, mut wanted) = ((0, 0), (0, 0));
        let mut sent_triggers = Triggers {
            left: [0xFF; 11],
            right: [0xFF; 11],
        };
        let mut sent_lightbar: Option<[u8; 3]> = None;
        let mut write_failed = false;
        release_adaptive_triggers(handle, wrote, kind, bluetooth, reports.output);
        let why = 'pad: loop {
            if RELEASING.load(Ordering::Acquire) {
                break 'pad "exiting";
            }
            if event.is_null() {
                break 'pad "no event";
            }
            let wanted_triggers = triggers();
            let lightbar = lightbar();
            let need_lightbar = lightbar.is_some() && lightbar != sent_lightbar;
            if (wanted != sent || wanted_triggers != sent_triggers || need_lightbar)
                && reports.output > 0
                && !wrote.is_null()
            {
                let outgoing_triggers = resolve_trigger_transition(sent_triggers, wanted_triggers);
                sent = wanted;
                sent_triggers = wanted_triggers;
                sent_lightbar = lightbar;
                let report = rumble_report_with_lightbar(
                    kind,
                    bluetooth,
                    reports.output,
                    wanted.0,
                    wanted.1,
                    outgoing_triggers,
                    lightbar,
                );
                if !write(handle, wrote, &report) && !write_failed && !RELEASING.load(Ordering::Acquire)
                {
                    write_failed = true;
                    tracing::info!(
                        pad = kind.name(),
                        bluetooth,
                        "a PlayStation pad rumble report did not go out"
                    );
                }
            }
            if RELEASING.load(Ordering::Acquire) {
                break 'pad "exiting";
            }
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event;
            let mut got = 0;
            let started = unsafe {
                ReadFile(
                    handle,
                    reports.input.as_mut_ptr(),
                    reports.input.len() as u32,
                    std::ptr::null_mut(),
                    &mut overlapped,
                )
            };
            if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                break 'pad if RELEASING.load(Ordering::Acquire) {
                    "exiting"
                } else {
                    "read failed"
                };
            }
            loop {
                let done =
                    unsafe { GetOverlappedResultEx(handle, &overlapped, &mut got, QUIET_MS, 0) };
                if done != 0 {
                    if got == 0 {
                        break 'pad "read nothing";
                    }
                    break;
                }
                if unsafe { GetLastError() } != WAIT_TIMEOUT {
                    break 'pad if RELEASING.load(Ordering::Acquire) {
                        "exiting"
                    } else {
                        "read failed"
                    };
                }
                if RELEASING.load(Ordering::Acquire) {
                    unsafe {
                        CancelIoEx(handle, &overlapped);
                        GetOverlappedResult(handle, &overlapped, &mut got, 1);
                    }
                    break 'pad "exiting";
                }
                touchpad.reset();
                set(None, Some(None));
                if !full_reports(handle, kind, &mut reports.feature) {
                    unsafe {
                        CancelIoEx(handle, &overlapped);
                        GetOverlappedResult(handle, &overlapped, &mut got, 1);
                    }
                    break 'pad "not answering";
                }
            }
            let report = &reports.input[..got as usize];
            let mut pulse_update: Option<Option<(u32, Instant)>> = None;
            let state = if dongle && dongle_empty(report) {
                touchpad.reset();
                pulse_update = Some(None);
                Some(None)
            } else {
                parse(kind, report, bluetooth).map(|mut state| {
                    if kind == Sony::DualSense {
                        full_press_short_of_end(&mut state);
                    }
                    if touchpad_mode != super::super::touchpad::TouchpadMode::Off {
                        let packets =
                            super::super::touchpad::parse_report(kind, report, bluetooth);
                        let (create_held, click_held) = raw_clicks(kind, report, bluetooth);
                        let now = Instant::now();
                        let out = touchpad.update(
                            touchpad_mode,
                            &packets,
                            click_held,
                            crate::mapmouse::is_map_active(),
                            crate::settings::is_open(),
                            now,
                        );
                        if out.click_as_menu {
                            apply_split_click(&mut state, create_held);
                        }
                        if out.map_pan != [0.0, 0.0] {
                            crate::mapmouse::on_touchpad_drag(out.map_pan[0], out.map_pan[1]);
                        }
                        if out.map_zoom != 0 {
                            crate::mapmouse::on_touchpad_zoom(out.map_zoom);
                        }
                        if out.clear_pulse {
                            pulse_update = Some(None);
                        }
                        if out.pulse_buttons != 0 {
                            pulse_update = Some(Some((
                                out.pulse_buttons,
                                now + super::super::touchpad::PULSE_DURATION,
                            )));
                        }
                    }
                    Some(state)
                })
            };
            if let Some(state) = state
                && let Some(asked) = set(state, pulse_update)
            {
                wanted = asked;
            }
        };
        if RELEASING.load(Ordering::Acquire) {
            if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
                pad.releasing = true;
            }
            if reports.output > 0 && !wrote.is_null() {
                let report =
                    release_report(kind, bluetooth, reports.output, sent_lightbar.is_some());
                let _ = write(handle, wrote, &report);
            }
        }
        tracing::info!(
            why,
            pad = kind.name(),
            bluetooth,
            "PlayStation pad disconnected"
        );
        release_adaptive_triggers(handle, wrote, kind, bluetooth, reports.output);
        on_pad_disconnected(id);
        unsafe {
            for event in [event, wrote] {
                if !event.is_null() {
                    CloseHandle(event);
                }
            }
            CloseHandle(handle);
        }
    }

    fn release_adaptive_triggers(
        handle: HANDLE,
        wrote: HANDLE,
        kind: Sony,
        bluetooth: bool,
        output_len: usize,
    ) {
        if kind != Sony::DualSense || output_len == 0 || wrote.is_null() {
            return;
        }
        let off = Triggers {
            left: effect_off(),
            right: effect_off(),
        };
        let report = rumble_report_with_lightbar(kind, bluetooth, output_len, 0, 0, off, None);
        if !write(handle, wrote, &report) {
            tracing::debug!(
                pad = kind.name(),
                bluetooth,
                "DualSense adaptive-trigger release report did not go out"
            );
        }
    }

    fn open(path: &[u16]) -> Option<(HANDLE, Reports, Sony, bool)> {
        let mut name = path.to_vec();
        name.push(0);
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut attributes = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        let ours = unsafe { HidD_GetAttributes(handle, &mut attributes) }
            .then(|| Sony::of(attributes.VendorID, attributes.ProductID))
            .flatten();
        if let Some(pad) = ours
            && let Some(reports) = Reports::for_device(handle)
        {
            let dongle = attributes.VendorID == SONY && attributes.ProductID == DONGLE;
            return Some((handle, reports, pad, dongle));
        }
        unsafe { CloseHandle(handle) };
        None
    }

    pub(in super::super) fn hid_paths() -> Vec<Vec<u16>> {
        let mut paths = Vec::new();
        unsafe {
            let mut guid = std::mem::zeroed();
            HidD_GetHidGuid(&mut guid);
            let set = SetupDiGetClassDevsW(
                &guid,
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if set == INVALID_HANDLE_VALUE as isize {
                return paths;
            }
            for index in 0.. {
                let mut interface = SP_DEVICE_INTERFACE_DATA {
                    cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..std::mem::zeroed()
                };
                if SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, index, &mut interface)
                    == 0
                {
                    break;
                }
                let mut size = 0;
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    std::ptr::null_mut(),
                    0,
                    &mut size,
                    std::ptr::null_mut(),
                );
                if size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
                let detail = buffer
                    .as_mut_ptr()
                    .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    detail,
                    size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) == 0
                {
                    continue;
                }
                let start = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
                let room = (size as usize
                    - std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath))
                    / 2;
                let wide = std::slice::from_raw_parts(start, room);
                let end = wide.iter().position(|&c| c == 0).unwrap_or(room);
                paths.push(wide[..end].to_vec());
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_trigger_reads_full_a_little_before_its_end() {
        use super::super::PadState;
        use super::full_press_short_of_end;
        let read = |left: u8, right: u8| {
            let mut state = PadState {
                left_trigger: f32::from(left) / 255.0,
                right_trigger: f32::from(right) / 255.0,
                ..PadState::default()
            };
            full_press_short_of_end(&mut state);
            (state.left_trigger, state.right_trigger)
        };

        assert_eq!(read(243, 255), (1.0, 1.0));
        assert_eq!(read(249, 243), (1.0, 1.0));
        let (short, rest) = read(242, 0);
        assert!(
            short < 1.0 && (short - 242.0 / 255.0 / 0.95).abs() < 1e-6,
            "{short}"
        );
        assert_eq!(rest, 0.0);
        let (half, _) = read(121, 0);
        assert!((half - 121.0 / 255.0 / 0.95).abs() < 1e-6, "{half}");
    }

    #[test]
    fn an_effect_on_one_trigger_leaves_the_other_to_its_level() {
        use super::{Triggers, per_trigger};
        let mut weapon = [0u8; 11];
        weapon[..4].copy_from_slice(&[0x25, 0x44, 0x00, 0x07]);
        let mut level = [0u8; 11];
        level[0] = 0x26;
        level[9] = 40;
        let built = Triggers { left: [0; 11], right: weapon };
        let levels = Triggers { left: level, right: level };
        assert_eq!(per_trigger(built, levels), Triggers { left: level, right: weapon });
        assert_eq!(per_trigger(Triggers::default(), levels), levels, "no effect: the levels");
        assert_eq!(per_trigger(built, Triggers::default()), built, "no level: the effects");
    }

    #[test]
    fn a_playstation_pad_is_found_by_its_device_path() {
        use super::{Sony, in_path};
        let usb = r"\\?\HID#VID_054C&PID_0CE6&MI_03#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let bluetooth = r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let edge = r"\\?\HID#VID_054C&PID_0DF2#7&aa&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let ds4 = r"\\?\HID#VID_054C&PID_09CC#7&bb&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let xbox = r"\\?\HID#VID_045E&PID_0B13&IG_00#7&cc&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let sony_other = r"\\?\HID#VID_054C&PID_1234#7&dd&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(usb), Some(Sony::DualSense));
        assert_eq!(in_path(bluetooth), Some(Sony::DualSense));
        assert_eq!(in_path(edge), Some(Sony::DualSense));
        assert_eq!(in_path(ds4), Some(Sony::DualShock4));
        assert_eq!(in_path(xbox), None);
        assert_eq!(in_path(sony_other), None);
        let headphones = r"\\?\hid#{0000111e-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0d58#a&2&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(headphones), None);
        assert_eq!(in_path("no ids here"), None);
    }

    use super::*;

    #[test]
    fn automatic_input_prefers_the_remapper_in_any_slot_and_falls_back_to_hid() {
        let physical = PadState {
            buttons: A,
            ..PadState::default()
        };
        let remapped = PadState {
            buttons: Y,
            ..PadState::default()
        };
        let mut assigned = [None; super::super::PADS];
        let none = [None; super::super::PADS];
        let xinput = [None, None, Some(remapped), None];

        assert_eq!(
            slots(Mode::Auto, none, &mut assigned, || vec![(1, physical)])[0],
            Some(physical)
        );
        assert_eq!(
            slots(Mode::Auto, xinput, &mut assigned, || panic!(
                "HID not needed"
            )),
            xinput
        );
        assert_eq!(
            slots(Mode::Off, none, &mut assigned, || panic!("HID disabled")),
            none
        );
        assert_eq!(
            slots(Mode::Auto, none, &mut assigned, || vec![(2, physical)])[0],
            Some(physical)
        );
    }

    #[test]
    fn a_surviving_hid_pad_keeps_its_slot_through_disconnect_and_reconnect() {
        let a = PadState {
            buttons: A,
            ..PadState::default()
        };
        let b = PadState {
            buttons: B,
            ..PadState::default()
        };
        let x = PadState {
            buttons: X,
            ..PadState::default()
        };
        let xinput = [None, Some(x), None, None];
        let mut assigned = [None; super::super::PADS];
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(7, a), (8, b)]),
            [Some(a), Some(x), Some(b), None]
        );
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(8, b)]),
            [None, Some(x), Some(b), None]
        );
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(8, b), (9, a)]),
            [Some(a), Some(x), Some(b), None]
        );
    }

    #[test]
    fn the_pairing_report_holds_the_address() {
        let mut pairing = [0u8; 20];
        pairing[0] = 0x09;
        pairing[1..7].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(mac(&pairing), Some([1, 2, 3, 4, 5, 6]));
        assert_eq!(mac(&[0x09; 1]), None);
        assert_eq!(mac(&[0x09, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn a_usb_report_reads_as_a_pad() {
        let mut report = [0u8; 64];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[0, 255, 128, 128]);
        report[5] = 255;
        report[8] = 0x20 | 2;
        report[9] = 0x20 | 0x01;
        let pad = parse(Sony::DualSense, &report, false).unwrap();
        assert_eq!(pad.buttons, A | RIGHT | MENU | LEFT_SHOULDER);
        assert_eq!(
            (pad.left_x, pad.left_y, pad.left_trigger),
            (-1.0, -1.0, 1.0)
        );
        assert!(pad.right_x.abs() < 0.01 && pad.right_y.abs() < 0.01);
    }

    #[test]
    fn bluetooth_reports_read_one_byte_further_in() {
        let mut report = [0u8; 78];
        report[0] = 0x31;
        report[2..6].copy_from_slice(&[128, 0, 255, 128]);
        report[7] = 255;
        report[9] = 0x80 | 8;
        let pad = parse(Sony::DualSense, &report, true).unwrap();
        assert_eq!(pad.buttons, Y);
        assert_eq!(
            (pad.left_y, pad.right_x, pad.right_trigger),
            (1.0, 1.0, 1.0)
        );
        assert_eq!(parse(Sony::DualSense, &report, false), None);
    }

    #[test]
    fn the_short_bluetooth_report_reads_too() {
        let mut report = [0u8; 78];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[128; 4]);
        report[5] = 0x40 | 4;
        report[7] = 0x02;
        report[8] = 128;
        let pad = parse(Sony::DualSense, &report, true).unwrap();
        assert_eq!(pad.buttons, B | DOWN | VIEW);
        assert!((pad.left_trigger - 0.5).abs() < 0.01);
    }

    fn dualsense_usb(sticks: [u8; 4], triggers: [u8; 2], buttons: [u8; 3]) -> Vec<u8> {
        let mut r = vec![0u8; 64];
        r[0] = 0x01;
        r[1..5].copy_from_slice(&sticks);
        r[5..7].copy_from_slice(&triggers);
        r[8..11].copy_from_slice(&buttons);
        r
    }

    fn at_rest(v: f32) -> bool {
        v.abs() < 0.01
    }

    #[test]
    fn a_dualsense_on_usb_reads_as_a_console_pad() {
        let r = dualsense_usb([0, 0, 128, 128], [255, 0], [0x20 | 5, 0x02 | 0x20, 0]);
        let pad = parse(Sony::DualSense, &r, false).unwrap();
        assert_eq!(pad.buttons, A | RIGHT_SHOULDER | MENU | DOWN | LEFT);
        assert_eq!((pad.left_x, pad.left_y), (-1.0, 1.0));
        assert!(at_rest(pad.right_x) && at_rest(pad.right_y));
        assert_eq!((pad.left_trigger, pad.right_trigger), (1.0, 0.0));
    }

    #[test]
    fn a_dualsense_on_bluetooth_reads_in_both_report_forms() {
        let usb = dualsense_usb([255, 255, 0, 255], [0, 128], [0x80 | 8, 0x40, 0x02]);
        let mut full = vec![0x31, 0x00];
        full.extend(&usb[1..]);
        full.resize(78, 0);
        let pad = parse(Sony::DualSense, &full, true).unwrap();
        assert_eq!(pad, parse(Sony::DualSense, &usb, false).unwrap());
        assert_eq!(pad.buttons, Y | LEFT_STICK | VIEW);
        assert_eq!(
            (pad.left_x, pad.left_y, pad.right_x, pad.right_y),
            (1.0, -1.0, -1.0, -1.0)
        );
        let short = [0x01, 128, 128, 128, 128, 0x10, 0x01, 0, 0, 255];
        let pad = parse(Sony::DualSense, &short, true).unwrap();
        assert_eq!(pad.buttons, X | UP | LEFT_SHOULDER);
        assert_eq!(pad.right_trigger, 1.0);
    }

    #[test]
    fn a_dualshock_4_reads_on_usb_and_bluetooth() {
        let mut usb = vec![0u8; 64];
        usb[0] = 0x01;
        usb[1..5].copy_from_slice(&[128, 128, 255, 0]);
        usb[5] = 0x40 | 2;
        usb[6] = 0x10 | 0x80;
        usb[7] = 0x02;
        usb[8] = 0;
        usb[9] = 255;
        let pad = parse(Sony::DualShock4, &usb, false).unwrap();
        assert_eq!(pad.buttons, B | RIGHT | VIEW | RIGHT_STICK);
        assert_eq!(
            (pad.right_x, pad.right_y, pad.right_trigger),
            (1.0, 1.0, 1.0)
        );
        assert!(at_rest(pad.left_x) && at_rest(pad.left_y) && pad.left_trigger == 0.0);
        assert_eq!(parse(Sony::DualShock4, &usb[..10], true), Some(pad));
        let mut bt = vec![0x11, 0xC0, 0x00];
        bt.extend(&usb[1..]);
        bt.resize(547, 0);
        assert_eq!(parse(Sony::DualShock4, &bt, true), Some(pad));
        assert_eq!(parse(Sony::DualShock4, &[0x05, 0, 0], false), None);
        assert_eq!(parse(Sony::DualShock4, &usb[..9], false), None);
        assert_eq!(parse(Sony::DualSense, &[], false), None);
        assert_eq!(parse(Sony::DualSense, &bt, true), None);
        assert_eq!(parse(Sony::DualShock4, &[0x31; 78], true), None);
    }

    #[test]
    fn the_adapter_without_a_pad_reads_as_no_pad() {
        let mut report = [0u8; 64];
        report[0] = 0x01;
        assert!(!dongle_empty(&report));
        report[31] = 0x04;
        assert!(dongle_empty(&report));
        assert!(!dongle_empty(&report[..32]));
    }

    #[test]
    fn a_bluetooth_serial_number_holds_the_address_last_byte_first() {
        let pairing = Some([0x56, 0x34, 0x12, 0xEF, 0xCD, 0xAB]);
        assert_eq!(serial_mac("abcdef123456"), pairing);
        assert_eq!(serial_mac("AB:CD:EF:12:34:56"), pairing);
        assert_eq!(serial_mac("ab-cd-ef-12-34-56"), pairing);
        assert_eq!(serial_mac("000000000000"), None);
        assert_eq!(serial_mac("abcdef12345"), None);
        assert_eq!(serial_mac("abcdef1234567"), None);
        assert_eq!(serial_mac("Wireless Controller"), None);
        assert_eq!(serial_mac(""), None);
    }

    #[test]
    fn the_crc_is_ieee_crc_32() {
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
    }

    #[test]
    fn rumble_reports_put_the_motors_where_sony_reads_them() {
        let r = rumble_report(Sony::DualSense, false, 48, 0xFF00, 0x8000, Triggers::default());
        assert_eq!(r.len(), 48);
        assert_eq!(&r[..5], &[0x02, 0x03, 0x00, 0x80, 0xFF]);
        let r = rumble_report(Sony::DualShock4, false, 32, 0x1000, 0x2000, Triggers::default());
        assert_eq!(r.len(), 32);
        assert_eq!(&r[..6], &[0x05, 0x01, 0x00, 0x00, 0x20, 0x10]);
        for pad in [Sony::DualSense, Sony::DualShock4] {
            for length in [78, 547] {
                let r = rumble_report(pad, true, length, 0xFFFF, 0, Triggers::default());
                assert_eq!(r.len(), length);
                let crc = crc32(&[&[0xA2], &r[..74]]);
                assert_eq!(&r[74..78], &crc.to_le_bytes());
                assert!(r[78..].iter().all(|&b| b == 0));
            }
        }
        let r = rumble_report(Sony::DualSense, true, 547, 0xFFFF, 0, Triggers::default());
        assert_eq!(&r[..7], &[0x31, 0x00, 0x10, 0x03, 0x00, 0x00, 0xFF]);
        let r = rumble_report(Sony::DualShock4, true, 547, 0xFFFF, 0, Triggers::default());
        assert_eq!(&r[..8], &[0x11, 0xC0, 0x00, 0x01, 0x00, 0x00, 0x00, 0xFF]);
    }

    #[test]
    fn quiet_dualsense_reports_leave_the_motor_bits_clear_while_no_motor_runs() {
        let triggers = Triggers {
            right: [0x06, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            left: [0; 11],
        };
        let quiet =
            report(Sony::DualSense, false, 48, 0, 0, Triggers::default(), None, false, true);
        assert_eq!(quiet[1], 0x00);
        let quiet_triggers =
            report(Sony::DualSense, true, 547, 0, 0, triggers, None, false, true);
        assert_eq!(quiet_triggers[3], 0x04, "only the trigger's bit, no motor bits");
        let running =
            report(Sony::DualSense, false, 48, 0xFF00, 0, Triggers::default(), None, false, true);
        assert_eq!(running[1], 0x03);
        let stopping =
            report(Sony::DualSense, false, 48, 0, 0, Triggers::default(), None, true, true);
        assert_eq!(stopping[1], 0x03, "the exit report stops the motors for sure");
        let ds4 = report(Sony::DualShock4, false, 32, 0, 0, Triggers::default(), None, false, true);
        assert_eq!(ds4[1], 0x01, "DualShock 4 reports unchanged");
        let old = report(Sony::DualSense, false, 48, 0, 0, Triggers::default(), None, false, false);
        assert_eq!(old[1], 0x03);
    }

    #[test]
    fn dualsense_reports_carry_trigger_effects() {
        let triggers = Triggers {
            right: [0x06, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            left: [0x03, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20],
        };
        let r = rumble_report(Sony::DualSense, false, 48, 0, 0, triggers);
        assert_eq!(r[1], 0x03 | 0x04 | 0x08);
        assert_eq!(&r[11..22], &triggers.right);
        assert_eq!(&r[22..33], &triggers.left);

        let r = rumble_report(Sony::DualSense, true, 547, 0, 0, triggers);
        assert_eq!(r[3], 0x03 | 0x04 | 0x08);
        assert_eq!(&r[13..24], &triggers.right);
        assert_eq!(&r[24..35], &triggers.left);

        let r = rumble_report(Sony::DualShock4, false, 32, 0, 0, triggers);
        assert_eq!(r[1], 0x01);
        assert!(r[2..].iter().all(|&b| b == 0));
    }

    #[test]
    fn trigger_levels_use_the_vibration_form_and_release_cleanly() {
        let eff = vibration(1.0);
        assert_eq!(eff[0], 0x26);
        assert_eq!(&eff[1..3], &[0xFF, 0x03]);
        assert_eq!(&eff[3..7], &[0xFF, 0xFF, 0xFF, 0x3F]);
        assert_eq!(eff[9], 80);
        assert_eq!(vibration(0.0), [0u8; 11]);

        let active = Triggers {
            left: eff,
            right: [0u8; 11],
        };
        let released = resolve_trigger_transition(active, Triggers::default());
        assert_eq!(released.left, effect_off());
        assert_eq!(released.right, [0u8; 11]);
    }

    #[test]
    fn the_sdl_effect_is_the_usb_report_without_its_id_or_motors() {
        let triggers = Triggers {
            left: title_presets::resistance(title_presets::VEH_BRAKE_HEAVY),
            right: title_presets::resistance(title_presets::RIFLE_SHOTGUN_SNIPER),
        };
        let lightbar = Some(title_presets::LIGHTBAR_MAGENTA);
        let usb = rumble_report_with_lightbar(
            Sony::DualSense,
            false,
            48,
            0x8000,
            0x4000,
            triggers,
            lightbar,
        );
        let sdl = sdl_effect(triggers, lightbar);
        assert_eq!(usb[0], 0x02);
        assert_eq!(sdl[0], usb[1] & !0x03);
        assert_eq!(sdl[0], 0x04 | 0x08);
        assert_eq!(&sdl[2..4], &[0, 0]);
        assert_eq!(sdl[1], usb[2]);
        assert_eq!(&sdl[4..], &usb[5..48]);

        let right_only = sdl_effect(
            Triggers {
                left: [0; 11],
                right: triggers.right,
            },
            None,
        );
        assert_eq!(right_only[0], 0x04);
        assert_eq!(right_only[1], 0);
        assert_eq!(&right_only[21..32], &[0; 11]);
        assert_eq!(&right_only[38..], &[0; SDL_EFFECT_LEN - 38]);
    }

    #[test]
    fn the_sdl_release_lets_both_triggers_go() {
        let kept = sdl_release_effect(false);
        assert_eq!(kept[0], 0x04 | 0x08);
        assert_eq!(&kept[10..21], &effect_off());
        assert_eq!(&kept[21..32], &effect_off());
        assert_eq!(kept[1], 0, "the light bar is left as it is");
        let reset = sdl_release_effect(true);
        assert_eq!(reset[1], 0x04);
        assert_eq!(&reset[44..47], &LIGHTBAR_DEFAULT);
    }

    #[test]
    fn title_presets_encode_multi_position_and_lightbar() {
        let pistol = title_presets::resistance([1, 1, 1, 1, 1, 1, 1, 1, 2, 1]);
        assert_eq!(pistol[0], 0x21);
        assert_eq!(&pistol[1..3], &[0xFF, 0x03]);
        let packed = u32::from_le_bytes(pistol[3..7].try_into().unwrap());
        assert_eq!((packed >> (3 * 8)) & 0x7, 1);
        assert_eq!((packed >> (3 * 7)) & 0x7, 0);

        let brake = title_presets::resistance(title_presets::VEH_BRAKE_HEAVY);
        assert_eq!(brake[0], 0x21);
        assert_eq!(&brake[1..3], &[0xF8, 0x03]);

        let usb = rumble_report_with_lightbar(
            Sony::DualSense,
            false,
            48,
            0,
            0,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_MAGENTA),
        );
        assert_eq!(usb[2] & 0x04, 0x04);
        assert_eq!(&usb[45..48], &[0xF3, 0x30, 0xD9]);

        let bt = rumble_report_with_lightbar(
            Sony::DualSense,
            true,
            547,
            0,
            0,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_RED),
        );
        assert_eq!(bt[4] & 0x04, 0x04);
        assert_eq!(&bt[47..50], &[0xFF, 0x00, 0x00]);
    }

    #[test]
    fn dualshock4_lightbar_report_sets_rgb_over_usb_and_bluetooth_and_resets_on_exit() {
        let usb = rumble_report_with_lightbar(
            Sony::DualShock4,
            false,
            32,
            0x8000,
            0x4000,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_MAGENTA),
        );
        assert_eq!(usb[0], 0x05);
        assert_eq!(usb[1], 0x03);
        assert_eq!((usb[4], usb[5]), (0x40, 0x80));
        assert_eq!(&usb[6..9], &title_presets::LIGHTBAR_MAGENTA);

        let bt = rumble_report_with_lightbar(
            Sony::DualShock4,
            true,
            547,
            0x2000,
            0x1000,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_RED),
        );
        assert_eq!(bt[0], 0x11);
        assert_eq!(bt[1], 0xC0);
        assert_eq!(bt[3], 0x03);
        assert_eq!((bt[6], bt[7]), (0x10, 0x20));
        assert_eq!(&bt[8..11], &title_presets::LIGHTBAR_RED);
        let crc = crc32(&[&[0xA2], &bt[..74]]);
        assert_eq!(&bt[74..78], &crc.to_le_bytes());

        let reset_usb = release_report(Sony::DualShock4, false, 32, true);
        assert_eq!(reset_usb[1], 0x03);
        assert_eq!((reset_usb[4], reset_usb[5]), (0, 0));
        assert_eq!(&reset_usb[6..9], &LIGHTBAR_DEFAULT);

        let no_led = rumble_report(Sony::DualShock4, false, 32, 0x8000, 0, Triggers::default());
        assert_eq!(no_led[1], 0x01);
        assert_eq!(&no_led[6..9], &[0, 0, 0]);
    }

    #[test]
    fn sony_pads_are_known_by_vendor_and_product() {
        assert_eq!(Sony::of(0x054C, 0x0CE6), Some(Sony::DualSense));
        assert_eq!(Sony::of(0x054C, 0x0DF2), Some(Sony::DualSense));
        assert_eq!(Sony::of(0x054C, 0x05C4), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x09CC), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x0BA0), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x0268), None);
        assert_eq!(Sony::of(0x045E, 0x0B12), None);
    }

    #[test]
    fn env_parsers_trim_cmd_trailing_spaces() {
        assert_eq!(parse_trigger_setting(None), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some("")), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some("   ")), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some("0")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some("0 ")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some(" off ")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some("FALSE")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some("1 ")), TriggerSetting::ForceOn);
        assert_eq!(parse_trigger_setting(Some(" true ")), TriggerSetting::ForceOn);
        assert_eq!(parse_trigger_setting(Some("2 ")), TriggerSetting::Test);
        assert_eq!(parse_trigger_setting(Some(" 3 ")), TriggerSetting::Demo);

        assert_eq!(parse_dualsense_mode(None), Mode::Auto);
        assert_eq!(parse_dualsense_mode(Some("0 ")), Mode::Off);
        assert_eq!(parse_dualsense_mode(Some(" off ")), Mode::Off);
        assert_eq!(parse_dualsense_mode(Some("1 ")), Mode::Both);

        assert!(parse_flag(Some("1")));
        assert!(parse_flag(Some("1 ")));
        assert!(parse_flag(Some(" true ")));
        assert!(!parse_flag(Some("0 ")));
        assert!(!parse_flag(None));

        assert!(parse_wall_mode(Some("wall")));
        assert!(parse_wall_mode(Some("wall ")));
        assert!(parse_wall_mode(Some(" WALL ")));
        assert!(!parse_wall_mode(Some("0 ")));
        assert!(!parse_wall_mode(None));

        let wall = vibration_for_mode(1.0, true);
        assert_eq!(wall[0], 0x21);
        assert_eq!(wall[9], 0);
        let vib = vibration_for_mode(1.0, false);
        assert_eq!(vib[0], 0x26);
        assert_eq!(vib[9], 80);
    }

    #[test]
    fn exit_release_report_releases_both_triggers_and_stops_motors() {
        let usb = release_report(Sony::DualSense, false, 48, false);
        assert_eq!(usb[0], 0x02);
        assert_eq!(usb[1], 0x03 | 0x04 | 0x08);
        assert_eq!(usb[2] & 0x04, 0);
        assert_eq!((usb[3], usb[4]), (0, 0));
        assert_eq!(&usb[11..22], &effect_off());
        assert_eq!(&usb[22..33], &effect_off());

        let bt = release_report(Sony::DualSense, true, 547, true);
        assert_eq!(bt[0], 0x31);
        assert_eq!(bt[3], 0x03 | 0x04 | 0x08);
        assert_eq!(bt[4] & 0x04, 0x04);
        assert_eq!((bt[5], bt[6]), (0, 0));
        assert_eq!(&bt[13..24], &effect_off());
        assert_eq!(&bt[24..35], &effect_off());
        assert_eq!(&bt[47..50], &LIGHTBAR_DEFAULT);
        let crc = crc32(&[&[0xA2], &bt[..74]]);
        assert_eq!(&bt[74..78], &crc.to_le_bytes());

        let ds4 = release_report(Sony::DualShock4, false, 32, false);
        assert_eq!(&ds4[..6], &[0x05, 0x01, 0x00, 0x00, 0x00, 0x00]);
    }

    #[cfg(windows)]
    fn pads() -> Vec<(u64, PadState)> {
        let mut out = Vec::new();
        pads_into(&mut out);
        out
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a pad: cargo test -p leila-hle connected_playstation_triggers -- --ignored --nocapture"]
    fn connected_playstation_triggers() {
        use std::time::{Duration, Instant};
        unsafe { std::env::set_var("LEILA_DS_TRIGGERS", "2") };
        let found = Instant::now();
        while pads().is_empty() && found.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("sending the fixed trigger effect for 8 seconds");
        std::thread::sleep(Duration::from_secs(8));
    }

    #[test]
    fn zero_strength_vibration_releases_trigger_off() {
        let zero_vib = super::super::ps5_trigger::encode(super::super::ps5_trigger::Trigger::Vibration {
            position: 0,
            amplitude: 0,
            frequency: 40,
        });
        assert_eq!(zero_vib, effect_off());
        assert_eq!(vibration_for_mode(0.05, false), [0u8; 11]);
        assert_eq!(vibration_for_mode(0.05, true), [0u8; 11]);
        let active = Triggers {
            left: [0; 11],
            right: vibration(0.5),
        };
        let released = resolve_trigger_transition(active, Triggers::default());
        assert_eq!(released.right, effect_off());
    }

    #[test]
    fn lightbar_color_parser_supports_off_and_named_presets() {
        assert_eq!(parse_lightbar_color("off"), Some([0, 0, 0]));
        assert_eq!(parse_lightbar_color(" OFF "), Some([0, 0, 0]));
        assert_eq!(parse_lightbar_color("blue"), Some(LIGHTBAR_DEFAULT));
        assert_eq!(parse_lightbar_color("#FF0080"), Some([0xFF, 0x00, 0x80]));
        assert_eq!(parse_lightbar_color("red "), Some(title_presets::LIGHTBAR_RED));
        assert_eq!(parse_lightbar_color("invalid"), None);
    }

    #[test]
    fn lightbar_color_parser_takes_six_hex_digits_only() {
        assert_eq!(parse_lightbar_color("0a1B2c"), Some([0x0A, 0x1B, 0x2C]));
        for other in [
            "€€",
            "#a\u{e9}bcd",
            "\u{200b}fff",
            "+1+2+3",
            "#+f+f+f",
            "12345",
            "1234567",
            "#",
        ] {
            assert_eq!(parse_lightbar_color(other), None, "{other:?}");
        }
    }

    static STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn live_lightbar_override_updates_and_returns_to_dynamic() {
        let _guard = STATE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                *LIVE_LIGHTBAR
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                *TITLE_LIGHTBAR
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            }
        }
        let _reset = Reset;

        set_live_lightbar(Some("off"));
        assert_eq!(lightbar(), Some([0, 0, 0]));
        set_live_lightbar(Some("magenta"));
        assert_eq!(lightbar(), Some(title_presets::LIGHTBAR_MAGENTA));
        set_live_lightbar(Some("blue"));
        assert_eq!(lightbar(), Some(LIGHTBAR_DEFAULT));
        set_live_lightbar(Some("dynamic"));
        assert_eq!(lightbar(), Some(LIGHTBAR_DEFAULT));
        *TITLE_LIGHTBAR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(title_presets::LIGHTBAR_RED);
        assert_eq!(lightbar(), Some(title_presets::LIGHTBAR_RED));
    }

    #[cfg(windows)]
    #[test]
    fn live_trigger_intensity_scales_and_releases_active_effects() {
        use std::sync::atomic::Ordering;

        let _guard = STATE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                LIVE_TRIGGER_INTENSITY.store(0xFF, Ordering::Release);
                RELEASING.store(false, Ordering::Release);
                CONNECTED_NOW.store(false, Ordering::Release);
                sync_active_hooks();
                clear_effects();
            }
        }
        let _reset = Reset;

        CONNECTED_NOW.store(true, Ordering::Release);
        let weapon = super::super::ps5_trigger::encode(super::super::ps5_trigger::Trigger::Weapon {
            start: 2,
            end: 6,
            strength: 8,
        });
        *HOOKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Triggers {
            left: [0; 11],
            right: weapon,
        };

        set_live_trigger_intensity("strong");
        assert_eq!(triggers().right[3], 7);
        set_live_trigger_intensity("medium");
        assert_eq!(triggers().right[3], 4);
        set_live_trigger_intensity("weak");
        assert_eq!(triggers().right[3], 2);
        set_live_trigger_intensity("off");
        assert_eq!(triggers(), Triggers::default());
        assert_eq!(
            resolve_trigger_transition(Triggers { left: [0; 11], right: weapon }, triggers()).right,
            effect_off()
        );
        set_live_trigger_intensity("strong");
        assert_eq!(triggers().right, weapon);
    }

    #[cfg(windows)]
    #[test]
    fn shutdown_is_idempotent_uninitialized_and_through_disconnect_with_active_trigger() {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        let _guard = STATE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                RELEASING.store(false, Ordering::Release);
                CONNECTED_NOW.store(false, Ordering::Release);
                sync_active_hooks();
                clear_effects();
                super::super::haptics::reset_for_test();
            }
        }
        let _reset = Reset;

        super::super::shutdown();
        super::super::shutdown();
        assert!(!super::super::stop_playstation_rumble());
        assert!(!super::super::haptics::player_started_for_test());
        assert_eq!(triggers(), Triggers::default());

        RELEASING.store(false, Ordering::Release);
        super::super::haptics::reset_for_test();

        let weapon = super::super::ps5_trigger::encode(super::super::ps5_trigger::Trigger::Weapon {
            start: 2,
            end: 6,
            strength: 8,
        });
        let active = Triggers {
            left: [0; 11],
            right: weapon,
        };
        host::insert_test_pad(9001, true);
        *HOOKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = active;
        *TITLE_LIGHTBAR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(title_presets::LIGHTBAR_RED);
        assert_eq!(triggers(), active);
        assert_eq!(lightbar(), Some(title_presets::LIGHTBAR_RED));

        host::on_pad_disconnected(9001);
        assert!(!CONNECTED_NOW.load(Ordering::Acquire));
        assert_eq!(triggers(), Triggers::default());
        assert_eq!(lightbar(), None);
        let transition = resolve_trigger_transition(active, triggers());
        assert_eq!(transition.right, effect_off());

        super::super::shutdown();
        super::super::shutdown();
        assert!(!super::super::stop_playstation_rumble());

        RELEASING.store(false, Ordering::Release);
        super::super::haptics::reset_for_test();
        host::insert_test_pad(9002, true);
        *HOOKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = active;
        let disconnector = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(15));
            let rel = release_report(Sony::DualSense, false, 48, true);
            assert_eq!(&rel[11..22], &effect_off());
            assert_eq!(&rel[22..33], &effect_off());
            host::on_pad_disconnected(9002);
        });
        let started = Instant::now();
        assert!(stop_rumble());
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "shutdown should wake promptly when the pad finishes releasing"
        );
        disconnector.join().unwrap();
        super::super::shutdown();
        assert!(!stop_rumble());
        set_levels(1.0, 1.0);
        assert_eq!(triggers(), Triggers::default());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a pad: cargo test -p leila-hle connected_playstation_pads -- --ignored --nocapture"]
    fn connected_playstation_pads() {
        use std::time::{Duration, Instant};
        let found = Instant::now();
        while pads().is_empty() && found.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let ids: Vec<u64> = pads().iter().map(|&(id, _)| id).collect();
        eprintln!("PlayStation pads: {ids:?}");
        for &id in &ids {
            rumble(id, 0xFFFF, 0x8000);
        }
        std::thread::sleep(Duration::from_secs(1));
        for &id in &ids {
            rumble(id, 0, 0);
        }
        let seconds = std::env::var("LEILA_PAD_SECONDS")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(20);
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut last = Vec::new();
        while Instant::now() < end {
            let now = pads();
            if now != last {
                for (id, pad) in &now {
                    eprintln!(
                        "pad {id}: buttons {:#06x} lt {:.2} rt {:.2} left ({:.2}, {:.2}) right ({:.2}, {:.2})",
                        pad.buttons,
                        pad.left_trigger,
                        pad.right_trigger,
                        pad.left_x,
                        pad.left_y,
                        pad.right_x,
                        pad.right_y
                    );
                }
                last = now;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}
