use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    Cache = 0,
    Placeable,
    TitleDemand,
    Required,
}

pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

fn percent_cap() -> u64 {
    static CAP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    if CAP.get().is_none() && crate::host::host_if_initialized().is_none() {
        return 0;
    }
    *CAP.get_or_init(|| {
        let Some(percent) = std::env::var("LEILA_CARD_BUDGET_PERCENT").ok().as_deref().and_then(parse_percent) else {
            return 0;
        };
        let Some(total) = crate::host::host_if_initialized().map(|h| h.adapter_memory()).filter(|&t| t > 0) else {
            return 0;
        };
        let cap = total / 100 * percent;
        tracing::info!(
            percent,
            card_mb = total >> 20,
            budget_mb = cap >> 20,
            "card memory: budget held to this share of the card's memory (LEILA_CARD_BUDGET_PERCENT); the lower of it and the system's holds"
        );
        cap
    })
}

fn parse_percent(text: &str) -> Option<u64> {
    text.trim().trim_end_matches('%').parse::<u64>().ok().map(|p| p.clamp(50, 90))
}

fn ask_cap(asked: u64, cap: u64) -> u64 {
    match (asked, cap) {
        (0, cap) => cap,
        (asked, 0) => asked,
        (asked, cap) => asked.min(cap),
    }
}

static ASKED: AtomicU64 = AtomicU64::new(0);

pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
    if trim_capped() {
        tracing::info!(
            "card memory: the kept textures' trim asks the heaps for no more free space than the reserve \
             (LEILA_TRIM_CAP=1; unset or 0 keeps the old ask, the whole overshoot)"
        );
    }
    if trim_v2() {
        tracing::info!(
            "card memory: where the trim's ask is out of reach of the heaps' free space and every kept texture, \
             the store is kept, dropped only to hold a floor of free space (LEILA_TRIM_V2=1; unset or 0 keeps the v1 \
             trim, which empties the store then)"
        );
    }
}

pub(crate) fn trim_capped() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_trim_cap(std::env::var("LEILA_TRIM_CAP").ok().as_deref()))
}

pub(crate) fn trim_v2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_trim_cap(std::env::var("LEILA_TRIM_V2").ok().as_deref()))
}

fn parse_trim_cap(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "on" | "true"))
}

pub(crate) fn asked_budget() -> Option<u64> {
    let asked = ASKED.load(Relaxed);
    (asked != 0).then_some(asked)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    pub(crate) budget: u64,
    pub(crate) system: u64,
    pub(crate) used: u64,
    #[allow(dead_code)]
    pub(crate) small: bool,
}

impl Figures {
    pub(crate) fn target(&self) -> u64 {
        target_for(self.budget, stream_pressure_on())
    }

    pub(crate) fn reserve(&self) -> u64 {
        if small_card_reserve() {
            reserve_for(self.budget, self.small)
        } else {
            (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
        }
    }

    pub(crate) fn trim_asked(&self, capped: bool) -> u64 {
        let asked = self.used.saturating_add(self.reserve()).saturating_sub(self.target());
        if capped { asked.min(self.reserve()) } else { asked }
    }
}

fn target_for(budget: u64, tight: bool) -> u64 {
    let margin = if tight {
        (budget / 32).max(TIGHT_MARGIN_LEAST)
    } else {
        (budget / 16).max(MARGIN_LEAST)
    };
    budget.saturating_sub(margin)
}

fn small_card_reserve() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SMALL_CARD_RESERVE");
        tracing::info!(on, "card memory: smaller texture heap reserve on cards under 7 GiB (LEILA_SMALL_CARD_RESERVE)");
        on
    })
}

fn reserve_for(budget: u64, small: bool) -> u64 {
    if small {
        (budget / 32).clamp(RESERVE_LEAST_SMALL, RESERVE_MOST)
    } else {
        (budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

fn small_card(physical: u64) -> bool {
    physical != 0 && physical < SMALL_CARD_MEMORY
}

const SMALL_CARD_MEMORY: u64 = 7 << 30;
const RESERVE_LEAST_SMALL: u64 = 128 << 20;

const MARGIN_LEAST: u64 = 256 << 20;
const TIGHT_MARGIN_LEAST: u64 = 160 << 20;
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

const HELD: Duration = Duration::from_millis(50);

struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
    governor: DynamicGovernor,
}

static LOOK: Mutex<Look> = Mutex::new(Look {
    frame: 0,
    at: None,
    figures: None,
    heaps: 0,
    governor: DynamicGovernor::new(),
});

static OVER_TARGET: AtomicBool = AtomicBool::new(false);

#[inline]
pub(crate) fn over_target() -> bool {
    OVER_TARGET.load(Relaxed)
}

static ROOM_LOOK: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
const ROOM_UNIT: u64 = 64 << 10;
const NO_FIGURES: u32 = u32::MAX;

fn publish_room(word: &AtomicU64, room: Option<u64>) {
    let units = room.map_or(NO_FIGURES, |r| (r / ROOM_UNIT).min(u64::from(NO_FIGURES - 1)) as u32);
    let _ = word.fetch_update(std::sync::atomic::Ordering::Release, Relaxed, |w| {
        Some(((w >> 32).wrapping_add(1) & 0xFFFF_FFFF) << 32 | u64::from(units))
    });
}

fn read_room(word: &AtomicU64) -> (u64, Option<u64>) {
    let w = word.load(std::sync::atomic::Ordering::Acquire);
    let units = w as u32;
    (w >> 32, (units != NO_FIGURES).then(|| u64::from(units) * ROOM_UNIT))
}

pub(crate) fn room() -> (u64, Option<u64>) {
    read_room(&ROOM_LOOK)
}

#[cfg(test)]
pub(crate) fn set_room(room: Option<u64>) {
    publish_room(&ROOM_LOOK, room);
}

fn look() -> (Option<Figures>, u64) {
    let Some(host) = crate::host::host_if_initialized() else {
        return (None, 0);
    };
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l.figures, l.heaps);
    }
    let asked = ask_cap(ASKED.load(Relaxed), percent_cap());
    let small = small_card_reserve() && small_card(host.adapter_memory());
    l.figures = host.video_memory().map(|[system, used, ..]| Figures {
        budget: if asked == 0 { system } else { system.min(asked) },
        system,
        used,
        small,
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    publish_room(&ROOM_LOOK, l.figures.map(|f| f.target().saturating_sub(f.used)));
    PLACED_SINCE.store(0, Relaxed);
    let now = Instant::now();
    (l.frame, l.at) = (frame, Some(now));
    add(LOOKS, 1);
    let over = l.figures.is_some_and(|f| f.used > f.target());
    OVER_TARGET.store(over, Relaxed);
    if over {
        add(LOOKS_OVER, 1);
    }
    let (figures, heaps) = (l.figures, l.heaps);
    let dynamic = TEXTURE_AUTO.load(Relaxed) || dynamic_vram_enabled();
    let gov_change = if dynamic && TEXTURE_DROP_PLACED.load(Relaxed) {
        l.governor.step(figures, now)
    } else if !dynamic && l.governor.level > 0 {
        let old = std::mem::replace(&mut l.governor, DynamicGovernor::new()).level;
        Some((old, 0, "the player chose a fixed texture detail"))
    } else {
        None
    };
    drop(l);
    crate::texheap::keep_spares(spare_blocks(figures));
    crate::texheap::release_aged_spares();
    if let Some((old, new, reason)) = gov_change {
        AUTO_TEXTURE_DROP.store(u64::from(new), Relaxed);
        tracing::info!(
            old_drop = old,
            new_drop = new,
            used_mb = figures.map_or(0, |f| f.used >> 20),
            target_mb = figures.map_or(0, |f| f.target() >> 20),
            budget_mb = figures.map_or(0, |f| f.budget >> 20),
            "card memory: dynamic VRAM texture drop {old} -> {new} ({reason})"
        );
    }
    (figures, heaps)
}

pub(crate) const SPARES_ROOM: usize = 64;
pub(crate) const SPARES_TIGHT: usize = 2;
pub(crate) const SPARES_MOST: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SparesMode {
    Off,
    Fixed(usize),
    Auto,
}

fn parse_spares(raw: Option<&str>) -> SparesMode {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else { return SparesMode::Off };
    if raw.eq_ignore_ascii_case("auto") {
        return SparesMode::Auto;
    }
    if matches!(raw.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return SparesMode::Off;
    }
    match raw.parse::<usize>() {
        Ok(n) if n <= SPARES_MOST => SparesMode::Fixed(n),
        Ok(_) => {
            tracing::warn!("LEILA_TEXHEAP_SPARES: {raw} is above {SPARES_MOST}, read as {SPARES_MOST}");
            SparesMode::Fixed(SPARES_MOST)
        }
        Err(_) => {
            tracing::warn!("LEILA_TEXHEAP_SPARES: {raw:?} is neither auto nor a count 0..={SPARES_MOST}; off");
            SparesMode::Off
        }
    }
}

fn spares_mode() -> SparesMode {
    static MODE: std::sync::OnceLock<SparesMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_spares(std::env::var("LEILA_TEXHEAP_SPARES").ok().as_deref());
        if mode != SparesMode::Off {
            tracing::info!(mode = ?mode, "placed textures: empty heaps are kept (LEILA_TEXHEAP_SPARES)");
        }
        mode
    })
}

pub(crate) fn spare_blocks(figures: Option<Figures>) -> usize {
    spare_blocks_for(spares_mode(), figures)
}

fn spare_blocks_for(mode: SparesMode, figures: Option<Figures>) -> usize {
    match mode {
        SparesMode::Off => 0,
        SparesMode::Fixed(n) => n,
        SparesMode::Auto => match figures {
            Some(f) if f.used <= f.target() => SPARES_ROOM,
            _ => SPARES_TIGHT,
        },
    }
}

pub(crate) fn figures() -> Option<Figures> {
    look().0
}

static USER_TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);
static AUTO_TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

static TEXTURE_DROP_PLACED: AtomicBool = AtomicBool::new(false);

static DYNAMIC_VRAM_ON: OnceLock<bool> = OnceLock::new();
static TEXTURE_AUTO: AtomicBool = AtomicBool::new(false);

const HARD_OVER_BUDGET_HOLD: Duration = Duration::from_secs(2);
const HARD_OVER_BUDGET_COOLDOWN: Duration = Duration::from_secs(4);
const SOFT_OVER_TARGET_HOLD: Duration = Duration::from_secs(5);
const SOFT_OVER_TARGET_COOLDOWN: Duration = Duration::from_secs(6);
const RECOVERY_HOLD: Duration = Duration::from_secs(15);
const RECOVERY_COOLDOWN: Duration = Duration::from_secs(10);
const RECOVERY_MARGIN_MIN: u64 = 512 << 20;
const RECOVERY_MARGIN_MAX: u64 = 1024 << 20;

#[derive(Debug, Clone, Copy)]
struct DynamicGovernor {
    level: u32,
    over_budget_since: Option<Instant>,
    over_target_since: Option<Instant>,
    under_recovery_since: Option<Instant>,
    last_change: Option<Instant>,
}

impl DynamicGovernor {
    const fn new() -> Self {
        Self {
            level: 0,
            over_budget_since: None,
            over_target_since: None,
            under_recovery_since: None,
            last_change: None,
        }
    }

    fn reset_sustained(&mut self) {
        self.over_budget_since = None;
        self.over_target_since = None;
        self.under_recovery_since = None;
    }

    fn cooldown_elapsed(&self, now: Instant, cooldown: Duration) -> bool {
        self.last_change
            .is_none_or(|last| now.saturating_duration_since(last) >= cooldown)
    }

    fn step(&mut self, figures: Option<Figures>, now: Instant) -> Option<(u32, u32, &'static str)> {
        let Some(f) = figures.filter(|f| f.budget > 0) else {
            self.reset_sustained();
            return None;
        };

        let target = f.target();
        if f.used > f.budget {
            self.under_recovery_since = None;
            self.over_target_since.get_or_insert(now);
            let since = *self.over_budget_since.get_or_insert(now);
            if self.level < MOST_TEXTURE_DROP
                && now.saturating_duration_since(since) >= HARD_OVER_BUDGET_HOLD
                && self.cooldown_elapsed(now, HARD_OVER_BUDGET_COOLDOWN)
            {
                let old = self.level;
                self.level += 1;
                self.reset_sustained();
                self.last_change = Some(now);
                return Some((old, self.level, "over DXGI budget"));
            }
            return None;
        }

        if f.used > target {
            self.over_budget_since = None;
            self.under_recovery_since = None;
            let since = *self.over_target_since.get_or_insert(now);
            if self.level < MOST_TEXTURE_DROP
                && now.saturating_duration_since(since) >= SOFT_OVER_TARGET_HOLD
                && self.cooldown_elapsed(now, SOFT_OVER_TARGET_COOLDOWN)
            {
                let old = self.level;
                self.level += 1;
                self.reset_sustained();
                self.last_change = Some(now);
                return Some((old, self.level, "sustained over VRAM target"));
            }
            return None;
        }

        self.over_budget_since = None;
        self.over_target_since = None;
        let recovery_margin = (f.budget / 6).clamp(RECOVERY_MARGIN_MIN, RECOVERY_MARGIN_MAX);
        if f.used.saturating_add(recovery_margin) <= f.budget {
            if self.level > 0 {
                let since = *self.under_recovery_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= RECOVERY_HOLD
                    && self.cooldown_elapsed(now, RECOVERY_COOLDOWN)
                {
                    let old = self.level;
                    self.level -= 1;
                    self.under_recovery_since = None;
                    self.last_change = Some(now);
                    return Some((old, self.level, "VRAM headroom recovered"));
                }
            } else {
                self.under_recovery_since = None;
            }
        } else {
            self.under_recovery_since = None;
        }
        None
    }
}

fn dynamic_vram_enabled() -> bool {
    *DYNAMIC_VRAM_ON.get_or_init(|| {
        let on = std::env::var("LEILA_DYNAMIC_VRAM").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
        });
        if on {
            tracing::info!("card memory: dynamic VRAM pressure governor on (LEILA_DYNAMIC_VRAM)");
        }
        on
    })
}

pub fn ask_texture_auto(on: bool) {
    if TEXTURE_AUTO.swap(on, Relaxed) != on {
        tracing::info!(on, "card memory: texture detail follows the card's memory");
    }
}

pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if USER_TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

static NEAR_TEXTURES_WHOLE: AtomicBool = AtomicBool::new(false);

pub fn ask_texture_near(whole: bool) {
    if NEAR_TEXTURES_WHOLE.swap(whole, Relaxed) != whole {
        tracing::info!(on = whole, "card memory: the nearest streamed textures keep the title's choice");
    }
}

const NEAREST_BAND: u32 = 3;

fn user_drop(levels: u64, near_whole: bool, band: u32) -> u64 {
    if near_whole && band >= NEAREST_BAND { 0 } else { levels }
}

const MOST_TEXTURE_DROP: u32 = 2;

fn combine_texture_drop(user: u64, auto: u64) -> u32 {
    user.max(auto).min(u64::from(MOST_TEXTURE_DROP)) as u32
}

pub fn texture_drop(band: u32) -> u32 {
    let user = user_drop(USER_TEXTURE_DROP.load(Relaxed), NEAR_TEXTURES_WHOLE.load(Relaxed), band);
    combine_texture_drop(user, AUTO_TEXTURE_DROP.load(Relaxed))
}

fn stream_pressure_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_STREAM_PRESSURE");
        if on {
            tracing::info!(
                "streaming pressure: far streamed textures are thinned when the card is over its target or the \
                 streamed pool refuses, and the target leaves a thirty-second of the budget (LEILA_STREAM_PRESSURE)"
            );
        }
        on
    })
}

pub fn band_drop(band: u32) -> u32 {
    if !stream_pressure_on() {
        return texture_drop(band);
    }
    BAND_CALLS.fetch_add(1, Relaxed);
    texture_drop(band).max(adaptive_drop(PRESSURE_LEVEL.load(Relaxed) as u32, band))
}

static BAND_CALLS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn adaptive_drop(level: u32, band: u32) -> u32 {
    let far = band <= 1;
    match level {
        0 => 0,
        1 => u32::from(far),
        2 => u32::from(band <= 2),
        3 => 1 + u32::from(far),
        _ => MOST_TEXTURE_DROP,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressure {
    pub(crate) level: u32,
    hot: u32,
    calm: u32,
    bounces: u32,
    since_lower: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    pub(crate) refused: u64,
    pub(crate) pool_milli: u64,
    pub(crate) card_over: bool,
}

pub(crate) const MOST_PRESSURE: u32 = 4;
const CARD_OVER_MOST: u32 = 2;
const RAISE_FRAMES: u32 = 8;
const LOWER_FRAMES: u32 = 450;
const BOUNCE_FRAMES: u32 = 300;
const MOST_BOUNCES: u32 = 3;

impl Default for Pressure {
    fn default() -> Self {
        Self::NEW
    }
}

impl Pressure {
    const NEW: Pressure = Pressure { level: 0, hot: 0, calm: 0, bounces: 0, since_lower: u32::MAX };

    pub(crate) fn step(&mut self, s: Sample) -> Option<u32> {
        self.since_lower = self.since_lower.saturating_add(1);
        let card_pressed = s.card_over && self.level < CARD_OVER_MOST;
        let pressed = s.refused > 0 || card_pressed;
        if pressed {
            self.calm = 0;
            self.hot += 1;
            if self.hot >= RAISE_FRAMES && self.level < MOST_PRESSURE {
                self.hot = 0;
                if self.since_lower <= BOUNCE_FRAMES {
                    self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
                }
                self.level += 1;
                return Some(self.level);
            }
            return None;
        }
        self.hot = 0;
        if s.pool_milli >= 900 || (s.card_over && self.level <= CARD_OVER_MOST) {
            self.calm = 0;
            return None;
        }
        self.calm += 1;
        if self.level > 0 && self.calm >= LOWER_FRAMES << self.bounces {
            self.calm = 0;
            self.level -= 1;
            self.since_lower = 0;
            if self.level == 0 {
                self.bounces = self.bounces.saturating_sub(1);
            }
            return Some(self.level);
        }
        None
    }
}

static PRESSURE_LEVEL: AtomicU64 = AtomicU64::new(0);
static PRESSURE_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static PRESSURE: Mutex<(Pressure, u64)> = Mutex::new((Pressure::NEW, 0));

pub(crate) fn pressure_tick(frame: u64) {
    if !stream_pressure_on() {
        return;
    }
    let last = PRESSURE_FRAME.load(Relaxed);
    if last == frame || PRESSURE_FRAME.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let Some((refused_total, used, budget)) = crate::pager::pressure_sample() else { return };
    let Ok(mut g) = PRESSURE.try_lock() else { return };
    let (p, seen) = &mut *g;
    let refused = refused_total.saturating_sub(*seen);
    *seen = refused_total;
    let card_over = figures().is_some_and(|f| f.used > f.target());
    let pool_milli = if budget == 0 { 0 } else { (u128::from(used) * 1000 / u128::from(budget)) as u64 };
    if frame % 600 == 0 {
        tracing::debug!(
            level = p.level,
            pool_mb = used >> 20,
            budget_mb = budget >> 20,
            refused,
            card_over,
            bands = BAND_CALLS.load(Relaxed),
            "streaming pressure"
        );
    }
    if let Some(level) = p.step(Sample { refused, pool_milli, card_over }) {
        PRESSURE_LEVEL.store(u64::from(level), Relaxed);
        tracing::info!(
            level,
            pool_mb = used >> 20,
            budget_mb = budget >> 20,
            refused,
            card_over,
            "streaming pressure: far streamed textures thinned to level {level} of {MOST_PRESSURE} (0: as the title \
             chooses); the nearest keep their detail longest"
        );
    }
}

pub fn pressure_level() -> u32 {
    PRESSURE_LEVEL.load(Relaxed) as u32
}

pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        leila_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used + grown + bytes <= f.target()
}

pub(crate) fn place_up_to_target() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COPY_PLACE_TARGET");
        tracing::info!(on, "copies in the card's memory: placed up to the card's target (LEILA_COPY_PLACE_TARGET)");
        on
    })
}

fn place_allowed(budget: u64, target: u64, used: u64, placed: u64, bytes: u64, place_target: bool) -> bool {
    let ceiling = if place_target { target } else { budget / 10 * 8 };
    used.saturating_add(placed).saturating_add(bytes) <= ceiling
}

pub(crate) fn may_place(bytes: u64) -> bool {
    let Some(f) = figures() else { return true };
    let may = place_allowed(f.budget, f.target(), f.used, PLACED_SINCE.load(Relaxed), bytes, place_up_to_target());
    if may {
        PLACED_SINCE.fetch_add(bytes, Relaxed);
    }
    may
}

fn alias_share_asked(value: Option<&std::ffi::OsStr>) -> Option<bool> {
    const WORDS: [&str; 8] = ["0", "off", "false", "no", "1", "on", "true", "yes"];
    match leila_core::switch::word_in("LEILA_ALIAS_SHARE", value, &WORDS) {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    }
}

pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| alias_share_asked(std::env::var_os("LEILA_ALIAS_SHARE").as_deref()));
    static UMA_SHARE: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| leila_core::switch::on("LEILA_UMA_SHARE"));
    static BY_CARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let asked = *ASKED;
    if let Some(share) = BY_CARD.get().copied() {
        return asked.unwrap_or(share);
    }
    if let Some(share) = asked {
        return share;
    }
    let uma = *UMA_SHARE && crate::host::is_uma_if_ready();
    let budget = figures().map(|f| f.budget);
    match share_decision(None, uma, budget) {
        Some(share) => *BY_CARD.get_or_init(|| share),
        None => false,
    }
}

fn share_decision(asked: Option<bool>, uma_share: bool, budget: Option<u64>) -> Option<bool> {
    if let Some(share) = asked {
        return Some(share);
    }
    if uma_share {
        return Some(true);
    }
    budget.map(|b| shares_at(b, alias_share_under()))
}

fn shares_at(budget: u64, under: u64) -> bool {
    budget < under
}

fn alias_share_under() -> u64 {
    static UNDER: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *UNDER.get_or_init(|| {
        if parse_alias_share_12gb(std::env::var("LEILA_ALIAS_SHARE_12GB").ok().as_deref()) {
            12 << 30
        } else {
            SHARE_UNDER
        }
    })
}

fn parse_alias_share_12gb(asked: Option<&str>) -> bool {
    asked.is_some_and(|v| matches!(v.trim(), "1" | "on" | "true" | "ON" | "TRUE"))
}

pub(crate) fn pack_copies() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("LEILA_PACK_COPIES").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    static BY_CARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_CARD.get() {
        Some(&pack) => pack,
        None => figures().is_some_and(|f| {
            *BY_CARD.get_or_init(|| {
                packs_on(
                    crate::host::host().is_some_and(|h| h.is_amd()),
                    crate::host::on_wine(),
                    f.budget,
                    pack_all_amd(),
                )
            })
        }),
    })
}

fn pack_all_amd() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| leila_core::switch::on("LEILA_PACK_COPIES_ALL_AMD"));
    *ON
}

fn packs_on(amd: bool, wine: bool, budget: u64, all_amd: bool) -> bool {
    amd && !wine && (all_amd || budget < SHARE_UNDER)
}

const SHARE_UNDER: u64 = 10 << 30;

static PLACED_SINCE: AtomicU64 = AtomicU64::new(0);

const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all, spare]| {
        format!(
            "; the streamed textures' heaps: {blocks} blocks of {} MB ({} MB pooled), {spare} of them empty and kept, {} MB in heaps of one texture",
            mb(crate::texheap::block_size()),
            mb(pooled),
            mb(all.saturating_sub(pooled))
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        CARD_OVER_MOST, DynamicGovernor, Figures, HARD_OVER_BUDGET_HOLD, LOWER_FRAMES, MOST_BOUNCES, MOST_PRESSURE,
        NO_FIGURES, Pressure, RAISE_FRAMES, RECOVERY_HOLD, ROOM_UNIT, SPARES_MOST, SPARES_ROOM, SPARES_TIGHT, Sample,
        SparesMode, adaptive_drop, alias_share_asked, ask_cap, ask_texture_drop, ask_texture_near, user_drop, band_drop, combine_texture_drop,
        dynamic_vram_enabled, packs_on, parse_percent, parse_spares, parse_trim_cap, place_allowed, publish_room,
        read_room, reserve_for, share_decision, shares_at, small_card, spare_blocks_for, target_for, SHARE_UNDER,
        parse_alias_share_12gb,
    };
    use std::ffi::OsStr;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    #[test]
    fn dynamic_governor_steps_up_under_pressure_and_recovers() {
        let mut gov = DynamicGovernor::new();
        let t0 = Instant::now();
        let over_budget = Some(Figures {
            budget: 7000 << 20,
            system: 7000 << 20,
            used: 7100 << 20,
            small: false,
        });
        assert_eq!(gov.step(over_budget, t0), None);
        let step1 = gov.step(over_budget, t0 + HARD_OVER_BUDGET_HOLD);
        assert_eq!(step1.map(|(o, n, _)| (o, n)), Some((0, 1)));

        let healthy = Some(Figures {
            budget: 7000 << 20,
            system: 7000 << 20,
            used: 5500 << 20,
            small: false,
        });
        let t1 = t0 + HARD_OVER_BUDGET_HOLD + Duration::from_secs(1);
        assert_eq!(gov.step(healthy, t1), None);
        let rec = gov.step(healthy, t1 + RECOVERY_HOLD);
        assert_eq!(rec.map(|(o, n, _)| (o, n)), Some((1, 0)));
    }

    #[test]
    fn dynamic_governor_combines_with_the_player_texture_detail() {
        assert_eq!(combine_texture_drop(0, 0), 0);
        assert_eq!(combine_texture_drop(1, 0), 1);
        assert_eq!(combine_texture_drop(0, 2), 2);
        assert_eq!(combine_texture_drop(2, 1), 2);
        assert_eq!(combine_texture_drop(5, 5), 2);
        assert!(!dynamic_vram_enabled());
    }

    #[test]
    fn the_alias_pool_shares_on_a_uma_host_or_a_small_budget_and_the_override_wins() {
        let gb = |n: u64| n << 30;
        assert_eq!(share_decision(None, false, Some(gb(6))), Some(true));
        assert_eq!(share_decision(None, false, Some(gb(10) - 1)), Some(true));
        assert_eq!(share_decision(None, false, Some(gb(10))), Some(false));
        assert_eq!(share_decision(None, false, Some(gb(16))), Some(false));
        assert_eq!(share_decision(None, false, None), None);
        assert_eq!(share_decision(None, true, Some(gb(16))), Some(true));
        assert_eq!(share_decision(None, true, Some(gb(32))), Some(true));
        assert_eq!(share_decision(None, true, None), Some(true));
        assert_eq!(share_decision(None, false, Some(gb(16))), Some(false));
        assert_eq!(share_decision(Some(false), true, Some(gb(6))), Some(false));
        assert_eq!(share_decision(Some(true), false, Some(gb(16))), Some(true));
        assert_eq!(share_decision(Some(false), true, None), Some(false));
    }

    const PRESSED: Sample = Sample { refused: 1000, pool_milli: 1000, card_over: false };
    const CALM: Sample = Sample { refused: 0, pool_milli: 700, card_over: false };

    fn run(p: &mut Pressure, s: Sample, frames: u32) -> Vec<u32> {
        (0..frames).filter_map(|_| p.step(s)).collect()
    }

    #[test]
    fn far_bands_are_thinned_first_and_the_nearest_last() {
        for level in 0..=MOST_PRESSURE {
            for band in 0..3 {
                assert!(adaptive_drop(level, band) >= adaptive_drop(level, band + 1), "level {level} band {band}");
            }
            if level < MOST_PRESSURE {
                for band in 0..=3 {
                    assert!(adaptive_drop(level, band) <= adaptive_drop(level + 1, band));
                }
            }
        }
        assert_eq!((0..=3).map(|b| adaptive_drop(0, b)).collect::<Vec<_>>(), [0, 0, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(1, b)).collect::<Vec<_>>(), [1, 1, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(MOST_PRESSURE, b)).collect::<Vec<_>>(), [2, 2, 2, 2]);
    }

    #[test]
    fn a_card_with_room_is_never_thinned() {
        let mut p = Pressure::default();
        assert!(run(&mut p, CALM, 10_000).is_empty());
        assert!(run(&mut p, Sample { refused: 0, pool_milli: 950, card_over: false }, 10_000).is_empty());
        assert_eq!(p.level, 0);
    }

    #[test]
    fn refusals_raise_fast_and_calm_lowers_slowly() {
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES * MOST_PRESSURE), [1, 2, 3, 4]);
        assert!(run(&mut p, PRESSED, 1000).is_empty());
        assert!(run(&mut p, Sample { refused: 0, pool_milli: 990, card_over: false }, 10_000).is_empty());
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES - 1), Vec::<u32>::new());
        assert_eq!(run(&mut p, CALM, 1), [3]);
        let mut q = Pressure::default();
        assert_eq!(run(&mut q, Sample { refused: 0, pool_milli: 500, card_over: true }, RAISE_FRAMES), [1]);
    }

    #[test]
    fn the_card_past_its_target_thins_far_bands_only_and_holds() {
        const OVER: Sample = Sample { refused: 0, pool_milli: 500, card_over: true };
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, OVER, 100_000), (1..=CARD_OVER_MOST).collect::<Vec<_>>());
        let hot = Sample { refused: 5, pool_milli: 1000, card_over: true };
        assert_eq!(run(&mut p, hot, RAISE_FRAMES * 2), [3, 4]);
        let levels = run(&mut p, OVER, 1_000_000);
        assert_eq!(levels.last(), Some(&CARD_OVER_MOST));
        assert!(levels.iter().all(|&l| l >= CARD_OVER_MOST));
    }

    #[test]
    fn a_lowering_undone_soon_after_asks_for_a_longer_calm() {
        let mut p = Pressure::default();
        run(&mut p, PRESSED, RAISE_FRAMES * 2);
        assert_eq!(p.level, 2);
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES), [1]);
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES), [2]);
        assert_eq!(p.bounces, 1);
        assert!(run(&mut p, CALM, LOWER_FRAMES * 2 - 1).is_empty());
        assert_eq!(run(&mut p, CALM, 1), [1]);
        for _ in 0..10 {
            run(&mut p, PRESSED, RAISE_FRAMES);
            run(&mut p, CALM, LOWER_FRAMES << MOST_BOUNCES);
        }
        assert!(p.bounces <= MOST_BOUNCES);
    }

    #[test]
    fn the_pressure_target_leaves_a_thirty_second_on_a_six_gb_card() {
        assert_eq!(target_for(5226 << 20, false), (5226 << 20) - ((5226 << 20) / 16));
        assert_eq!(target_for(4096 << 20, false), (4096 - 256) << 20);
        assert_eq!(target_for(5226 << 20, true), (5226 << 20) - ((5226 << 20) / 32));
        assert_eq!(target_for(5226 << 20, true) >> 20, 5226 - 5226 / 32 - 1);
        assert_eq!(target_for(4096 << 20, true), (4096 - 160) << 20);
        assert_eq!(target_for(16 << 30, true), (16 << 30) - (512 << 20));
        for budget in [1u64 << 30, 4 << 30, 5226 << 20, 8 << 30, 16 << 30] {
            assert!(target_for(budget, true) >= target_for(budget, false), "{budget}");
        }
        let f = Figures { budget: 5226 << 20, system: 5226 << 20, used: 0, small: false };
        assert_eq!(f.target(), target_for(5226 << 20, super::stream_pressure_on()));
        assert_eq!(target_for(0, true), 0);
    }

    static PRESSURE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn pressure_off_leaves_the_band_exactly_as_the_texture_detail_does() {
        let _guard = PRESSURE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        if super::stream_pressure_on() {
            return;
        }
        ask_texture_drop(1);
        for band in 0..=3 {
            assert_eq!(band_drop(band), 1, "band {band}");
        }
        ask_texture_near(true);
        assert_eq!([0, 1, 2, 3].map(band_drop), [1, 1, 1, 0]);
        ask_texture_near(false);
        ask_texture_drop(0);
    }

    #[test]
    fn the_nearest_band_is_left_alone_only_when_asked() {
        assert_eq!([0, 2, 3].map(|band| user_drop(1, true, band)), [1, 1, 0]);
        assert_eq!([0, 2, 3].map(|band| user_drop(2, false, band)), [2; 3]);
        assert_eq!(combine_texture_drop(user_drop(1, true, 3), 2), 2);
    }

    #[test]
    fn placing_up_to_the_target_uses_the_room_between_four_fifths_and_the_target() {
        let gb = |n: u64| n << 30;
        let budget = 7 * gb(1);
        let target = 7 * gb(1) - 448 * (1 << 20);
        let used = target - 32 * (1 << 20);
        let bytes = 16 << 20;
        assert!(used + bytes > budget / 10 * 8, "the test's use lies past four fifths");
        assert!(!place_allowed(budget, target, used, 0, bytes, false));
        assert!(place_allowed(budget, target, used, 0, bytes, true));
        assert!(!place_allowed(budget, target, used, 32 << 20, bytes, true));
        assert!(!place_allowed(budget, target, target, 0, bytes, true));
        assert!(!place_allowed(budget, target, u64::MAX, 0, bytes, true));
        assert!(!place_allowed(budget, target, u64::MAX, u64::MAX, u64::MAX, true));
        let big = 15 * gb(1);
        assert!(place_allowed(big, big - 960 * (1 << 20), used, 0, bytes, false));
        assert!(place_allowed(big, big - 960 * (1 << 20), used, 0, bytes, true));
    }

    #[test]
    fn card_budget_percent_parses_and_clamps_to_50_90() {
        assert_eq!(parse_percent("80"), Some(80));
        assert_eq!(parse_percent(" 75 "), Some(75));
        assert_eq!(parse_percent("90%"), Some(90));
        assert_eq!(parse_percent("10"), Some(50));
        assert_eq!(parse_percent("99"), Some(90));
        assert_eq!(parse_percent("off"), None);
        assert_eq!(parse_percent(""), None);
    }

    #[test]
    fn card_budget_takes_the_lower_of_asked_and_percent_cap() {
        assert_eq!(ask_cap(0, 0), 0);
        assert_eq!(ask_cap(0, 12 << 30), 12 << 30);
        assert_eq!(ask_cap(8 << 30, 0), 8 << 30);
        assert_eq!(ask_cap(8 << 30, 12 << 30), 8 << 30);
        assert_eq!(ask_cap(12 << 30, 8 << 30), 8 << 30);
    }

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

    fn figures(budget: u64, used: u64) -> Option<Figures> {
        Some(Figures { budget, system: budget, used, small: false })
    }

    #[test]
    fn texheap_spares_parse_counts_and_auto() {
        assert_eq!(parse_spares(None), SparesMode::Off);
        assert_eq!(parse_spares(Some("")), SparesMode::Off);
        assert_eq!(parse_spares(Some("0")), SparesMode::Off);
        assert_eq!(parse_spares(Some(" off ")), SparesMode::Off);
        assert_eq!(parse_spares(Some("8")), SparesMode::Fixed(8));
        let most = SPARES_MOST.to_string();
        assert_eq!(parse_spares(Some(most.as_str())), SparesMode::Fixed(SPARES_MOST));
        assert_eq!(parse_spares(Some("9999")), SparesMode::Fixed(SPARES_MOST));
        assert_eq!(parse_spares(Some("AUTO")), SparesMode::Auto);
        assert_eq!(parse_spares(Some("nonsense")), SparesMode::Off);
    }

    #[test]
    fn texheap_spares_follow_the_use_against_the_target_in_auto() {
        let f = figures(16 * GB, 8 * GB);
        assert!(8 * GB < f.unwrap().target());
        assert_eq!(spare_blocks_for(SparesMode::Auto, f), SPARES_ROOM);
        let target = figures(16 * GB, 0).unwrap().target();
        assert_eq!(spare_blocks_for(SparesMode::Auto, figures(16 * GB, target)), SPARES_ROOM);
        assert_eq!(spare_blocks_for(SparesMode::Auto, figures(16 * GB, target + 1)), SPARES_TIGHT);
        assert_eq!(spare_blocks_for(SparesMode::Auto, figures(16 * GB, 16 * GB)), SPARES_TIGHT);
        assert_eq!(spare_blocks_for(SparesMode::Auto, None), SPARES_TIGHT);
        let counts = [8 * GB, 15 * GB + GB / 2, 9 * GB].map(|used| spare_blocks_for(SparesMode::Auto, figures(16 * GB, used)));
        assert_eq!(counts, [SPARES_ROOM, SPARES_TIGHT, SPARES_ROOM]);
        assert_eq!(spare_blocks_for(SparesMode::Off, f), 0);
        assert_eq!(spare_blocks_for(SparesMode::Fixed(3), f), 3);
        assert_eq!(spare_blocks_for(SparesMode::Fixed(3), None), 3);
    }

    fn over() -> Figures {
        Figures { budget: 8704 * MB, system: 10000 * MB, used: (8160 + 1300) * MB, small: false }
    }

    #[test]
    fn over_the_target_the_capped_ask_is_at_most_the_reserve() {
        let f = over();
        assert_eq!(f.target(), 8160 * MB);
        assert_eq!(f.reserve(), 544 * MB);
        assert_eq!(f.trim_asked(true), 544 * MB);
        assert_eq!(f.trim_asked(false), (1300 + 544) * MB);
    }

    #[test]
    fn under_the_target_both_asks_are_the_same() {
        let f = Figures { budget: 9216 * MB, system: 10000 * MB, used: 7000 * MB, small: false };
        assert_eq!(f.trim_asked(true), 0);
        assert_eq!(f.trim_asked(false), 0);
        let f = Figures { budget: 9216 * MB, system: 10000 * MB, used: 8550 * MB, small: false };
        assert_eq!(f.trim_asked(true), (8550 + 576 - 8640) * MB);
        assert_eq!(f.trim_asked(true), f.trim_asked(false));
        let f = Figures { budget: 9216 * MB, system: 10000 * MB, used: 8640 * MB, small: false };
        assert_eq!(f.trim_asked(true), 576 * MB);
        assert_eq!(f.trim_asked(false), 576 * MB);
        let f = Figures { budget: 9216 * MB, system: u64::MAX, used: u64::MAX, small: false };
        assert_eq!(f.trim_asked(true), 576 * MB);
        assert_eq!(f.trim_asked(false), u64::MAX - 8640 * MB);
    }

    #[test]
    fn the_trim_switches_are_off_unless_turned_on() {
        assert!(!parse_trim_cap(None));
        assert!(!parse_trim_cap(Some("")));
        assert!(parse_trim_cap(Some("1")));
        assert!(parse_trim_cap(Some(" 1 ")));
        assert!(parse_trim_cap(Some("on")));
        assert!(parse_trim_cap(Some("true")));
        assert!(!parse_trim_cap(Some("0")));
        assert!(!parse_trim_cap(Some("off")));
        assert!(!parse_trim_cap(Some("false")));
    }

    #[test]
    fn alias_share_accepts_switch_words_and_trimmed_values() {
        let asked = |v: Option<&str>| alias_share_asked(v.map(OsStr::new));
        assert_eq!(asked(None), None);
        for empty in ["", " ", "\t\r\n"] {
            assert_eq!(asked(Some(empty)), None, "{empty:?} is unset");
        }
        for on in ["1", "on", "ON", "true", "Yes", " 1 ", "on\r"] {
            assert_eq!(asked(Some(on)), Some(true), "{on:?}");
        }
        for off in ["0", "off", "OFF", "false", "No", " 0 ", "0\r", "off\n"] {
            assert_eq!(asked(Some(off)), Some(false), "{off:?}");
        }
        for unknown in ["garbage", "2", "on,1"] {
            assert_eq!(asked(Some(unknown)), None, "{unknown:?} leaves the card's rule");
        }
    }

    #[test]
    fn copies_are_packed_only_on_an_amd_card_short_of_memory() {
        let gb = |n: u64| n << 30;
        assert!(packs_on(true, false, gb(6) + (512 << 20), false));
        assert!(packs_on(true, false, gb(10) - 1, false));
        assert!(!packs_on(true, false, gb(10), false));
        assert!(!packs_on(true, false, gb(15), false));
        assert!(!packs_on(false, false, gb(6), false));
        assert!(!packs_on(false, false, gb(23), false));
    }

    #[test]
    fn copies_are_packed_on_every_amd_card_behind_the_all_amd_switch() {
        let gb = |n: u64| n << 30;
        assert!(packs_on(true, false, gb(15), true));
        assert!(packs_on(true, false, gb(23), true));
        assert!(packs_on(true, false, gb(6), true));
        assert!(!packs_on(true, true, gb(15), true));
        assert!(!packs_on(false, false, gb(15), true));
        assert!(!packs_on(false, false, gb(6), true));
    }

    #[test]
    fn copies_are_not_packed_by_default_under_wine() {
        let gb = |n: u64| n << 30;
        assert!(!packs_on(true, true, gb(6) + (512 << 20), false));
        assert!(!packs_on(true, true, gb(10) - 1, false));
        assert!(!packs_on(false, true, gb(6), false));
    }

    #[test]
    fn a_look_is_read_with_its_own_room() {
        let word = AtomicU64::new(NO_FIGURES as u64);
        assert_eq!(read_room(&word), (0, None));
        publish_room(&word, Some(300 << 20));
        assert_eq!(read_room(&word), (1, Some(300 << 20)));
        publish_room(&word, Some((1 << 20) + 1));
        assert_eq!(read_room(&word), (2, Some(1 << 20)));
        publish_room(&word, None);
        assert_eq!(read_room(&word), (3, None));
        publish_room(&word, Some(u64::MAX));
        assert_eq!(read_room(&word), (4, Some(u64::from(NO_FIGURES - 1) * ROOM_UNIT)));
        word.store((0xFFFF_FFFF << 32) | u64::from(NO_FIGURES), Relaxed);
        publish_room(&word, Some(ROOM_UNIT));
        assert_eq!(read_room(&word), (0, Some(ROOM_UNIT)));
    }

    #[test]
    fn a_small_card_holds_half_the_free_space_a_larger_one_does() {
        assert_eq!(reserve_for(5229 * MB, true), 5229 * MB / 32);
        assert_eq!(reserve_for(2048 * MB, true), 128 * MB);
        assert_eq!(reserve_for(2048 * MB, false), 256 * MB);
        assert_eq!(reserve_for(8 << 30, false), 512 * MB);
        assert_eq!(reserve_for(32 << 30, false), 1 << 30);
    }

    #[test]
    fn the_class_is_the_cards_and_does_not_move_with_its_budget() {
        for gib in [2u64, 4, 6] {
            assert!(small_card(gib << 30), "{gib} GiB");
            assert!(small_card((gib << 30) - 200 * MB), "under {gib} GiB");
        }
        for physical in [0, (8u64 << 30) - 200 * MB, 8 << 30, 12 << 30, 24 << 30] {
            assert!(!small_card(physical), "{} MB", physical / MB);
        }
        let budgets = [7168 * MB, 6200 * MB, 6100 * MB, 6000 * MB, 5900 * MB, 6200 * MB, 7168 * MB];
        let large = small_card(8 << 30);
        for pair in budgets.windows(2) {
            let (a, b) = (reserve_for(pair[0], large), reserve_for(pair[1], large));
            assert!(a.abs_diff(b) <= pair[0].abs_diff(pair[1]) / 16 + 1, "{} -> {} MB", pair[0] / MB, pair[1] / MB);
        }
        let small = small_card(6 << 30);
        assert_eq!(reserve_for(6200 * MB, small), 6200 * MB / 32);
        assert_eq!(reserve_for(5900 * MB, small), 5900 * MB / 32);
    }

    #[test]
    fn room_word_rounds_down_and_keeps_its_look() {
        use super::{NO_FIGURES, ROOM_UNIT, publish_room, read_room};
        use std::sync::atomic::AtomicU64;
        let word = AtomicU64::new(NO_FIGURES as u64);
        assert_eq!(read_room(&word), (0, None));
        publish_room(&word, Some(ROOM_UNIT * 3 + 123));
        assert_eq!(read_room(&word), (1, Some(ROOM_UNIT * 3)));
        publish_room(&word, None);
        assert_eq!(read_room(&word), (2, None));
        publish_room(&word, Some(u64::MAX));
        assert_eq!(read_room(&word), (3, Some(u64::from(NO_FIGURES - 1) * ROOM_UNIT)));
    }

    fn room_of(count: u64) -> u64 {
        (count % 4093 + 1) * super::ROOM_UNIT
    }

    #[test]
    fn a_reader_never_pairs_one_looks_count_with_anothers_room() {
        use super::{NO_FIGURES, publish_room, read_room};
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
        static WORD: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
        static READING: AtomicUsize = AtomicUsize::new(0);
        static DONE: AtomicBool = AtomicBool::new(false);
        let readers: Vec<_> = (0..3)
            .map(|_| {
                std::thread::spawn(|| {
                    let (mut reads, mut last) = (0u64, 0u64);
                    loop {
                        let (count, room) = read_room(&WORD);
                        reads += 1;
                        if reads == 1 {
                            READING.fetch_add(1, Relaxed);
                        }
                        if count == 0 {
                            assert_eq!(room, None, "before the first look");
                        } else {
                            assert_eq!(room, Some(room_of(count)), "look {count} read with another look's room");
                        }
                        assert!(count >= last, "a look read before one already read");
                        last = count;
                        if DONE.load(Relaxed) {
                            break reads;
                        }
                    }
                })
            })
            .collect();
        while READING.load(Relaxed) < readers.len() {
            std::thread::yield_now();
        }
        for count in 1..=200_000 {
            publish_room(&WORD, Some(room_of(count)));
        }
        DONE.store(true, Relaxed);
        let reads: u64 = readers.into_iter().map(|r| r.join().expect("a reader held")).sum();
        assert!(reads > 0);
        assert_eq!(read_room(&WORD), (200_000, Some(room_of(200_000))));
    }

    #[test]
    fn twelve_gb_cards_share_the_alias_pool_only_with_the_switch() {
        const MIB: u64 = 1 << 20;
        let twelve = 12 << 30;
        for budget in [11175 * MIB, 10672 * MIB, 11347 * MIB] {
            assert!(!shares_at(budget, SHARE_UNDER), "budget {} MB", budget >> 20);
            assert!(shares_at(budget, twelve), "budget {} MB", budget >> 20);
        }
        for budget in [5226 * MIB, 7 << 30, SHARE_UNDER - 1] {
            assert!(shares_at(budget, SHARE_UNDER));
            assert!(shares_at(budget, twelve));
        }
        for budget in [15209 * MIB, 14732 * MIB, 20 << 30, 24 << 30] {
            assert!(!shares_at(budget, SHARE_UNDER));
            assert!(!shares_at(budget, twelve));
        }
        for on in [Some("1"), Some("on"), Some("TRUE"), Some(" true ")] {
            assert!(parse_alias_share_12gb(on), "{on:?}");
        }
        for off in [None, Some(""), Some("0"), Some("off"), Some("false")] {
            assert!(!parse_alias_share_12gb(off), "{off:?}");
        }
    }
}
