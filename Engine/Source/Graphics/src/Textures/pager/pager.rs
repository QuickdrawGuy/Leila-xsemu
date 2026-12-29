use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering::{self, Relaxed}};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};
use std::time::Duration;

mod relief;

pub const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
const BIG: u64 = 61442;
const MAX_ORDER: usize = 20;

#[derive(Clone, Copy, Debug)]
pub struct Title {
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    pub categories: usize,
    pub pause: usize,
}

pub const STREAMING_PAUSE: u8 = 1 << 1;

const LOAN_STEP: u64 = 64 << 20;

const CATEGORIES: usize = 10;

static TITLE: OnceLock<Title> = OnceLock::new();
static ASKED: AtomicU64 = AtomicU64::new(0);
static OWN: AtomicU64 = AtomicU64::new(0);
static LOWERED: AtomicU64 = AtomicU64::new(0);
static OWN_CATEGORIES: [AtomicU64; CATEGORIES] = [const { AtomicU64::new(0) }; CATEGORIES];
static RAISED_LOOK: AtomicU64 = AtomicU64::new(u64::MAX);
static RAISED_SINCE: AtomicU64 = AtomicU64::new(0);
static ELASTIC: AtomicU8 = AtomicU8::new(0);
static CEILING: AtomicU64 = AtomicU64::new(0);
static CEILING_LOOK: AtomicU64 = AtomicU64::new(0);
static LOANS: AtomicU64 = AtomicU64::new(0);
static PAUSE_SAID: AtomicU8 = AtomicU8::new(0);
const SAID_LENT: u8 = 1;
const SAID_HELD: u8 = 2;
const SAID_BLIND: u8 = 4;

fn stream_keep_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_STREAM_KEEP_POOL"))
}

static RELIEF: Mutex<Option<relief::Relief>> = Mutex::new(None);
static RELIEF_ON: AtomicBool = AtomicBool::new(false);
static RELIEF_GOAL: AtomicU64 = AtomicU64::new(0);
static RELIEF_STARVED: AtomicBool = AtomicBool::new(false);
static RELIEF_REFUSED: AtomicU64 = AtomicU64::new(0);
static RELIEF_WRITTEN: AtomicU64 = AtomicU64::new(0);
static RELIEF_ASKED: AtomicU64 = AtomicU64::new(0);

static LOAD_NOW: AtomicUsize = AtomicUsize::new(0);

const DEADLOCK: (usize, &[u8]) = (
    0x227_9D93,
    &[
        0x8A, 0x1D, 0x47, 0x94, 0x8F, 0x08, 0xC5, 0xF8, 0x77, 0xE8, 0x1F, 0x4E, 0x21, 0xFE, 0x3C, 0x01, 0x77, 0x05, 0xF6,
        0xC3, 0x01, 0x74, 0x97, 0xCC,
    ],
);
const LOADS_NOW: [(usize, &[u8]); 3] = [
    (0x48_EBC0, &[0x8A, 0x05, 0xB2, 0x76, 0xFB, 0x06, 0xC3]),
    (0x1C8_2B38, &[0xC6, 0x05, 0xA1, 0x06, 0xEF, 0x08, 0x01]),
    (0x1C8_2C14, &[0xC6, 0x05, 0xC5, 0x05, 0xEF, 0x08, 0x00]),
];

fn load_now_byte(read: impl Fn(usize, usize) -> Vec<u8>) -> Option<usize> {
    let same = [DEADLOCK].iter().chain(&LOADS_NOW).all(|(at, bytes)| read(*at, bytes.len()) == *bytes);
    let after = DEADLOCK.0 + 6;
    let to = i32::from_le_bytes(DEADLOCK.1[2..6].try_into().ok()?);
    same.then(|| after.checked_add_signed(to as isize)).flatten()
}

pub unsafe fn install_load_now(base: usize) {
    let read = |at: usize, len: usize| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) }.to_vec();
    let found = load_now_byte(read);
    LOAD_NOW.store(found.map_or(0, |at| base + at), Relaxed);
    tracing::info!(found = found.is_some(), "streamed memory: the title's wait for all it asked for, during which its pool keeps its own size");
}

fn title_waits(t: &Title) -> bool {
    let load_now = LOAD_NOW.load(Relaxed);
    unsafe {
        t.pause != 0 && (t.pause as *const u8).read_volatile() & STREAMING_PAUSE != 0
            || load_now != 0 && (load_now as *const u8).read_volatile() != 0
    }
}

fn note_starved(t: &Title) {
    if unsafe { (t.starved as *const u8).read_volatile() } != 0 {
        RELIEF_STARVED.store(true, Relaxed);
    }
}

pub(crate) fn relief_tick() {
    if !RELIEF_ON.load(Relaxed) {
        return;
    }
    note_starved(title());
    let Ok(mut g) = RELIEF.try_lock() else { return };
    let Some(r) = g.as_mut() else { return };
    let now = std::time::Instant::now();
    if !r.due(now) {
        return;
    }
    let Some((refused, used, _)) = pressure_sample() else { return };
    let empty = crate::texheap::bytes().map_or(0, |[heaps, taken]| heaps.saturating_sub(taken));
    let card = crate::cardmem::figures()
        .map(|f| relief::Card { used: f.used, empty, budget: f.budget, target: f.target() });
    let starved = RELIEF_STARVED.swap(false, Relaxed) | (RELIEF_REFUSED.swap(refused, Relaxed) != refused);
    let waits = title_waits(title());
    let before = r.allowed();
    let moved = r.step(now, card, used, starved, waits);
    let allowed = r.allowed();
    let (goal, undone) = (r.goal(), r.undone());
    static WAITED: AtomicBool = AtomicBool::new(false);
    let waited = WAITED.swap(waits, Relaxed);
    if waited != waits && goal < OWN.load(Relaxed) {
        tracing::info!(
            pool_used_mb = used >> 20,
            "streamed memory: the title {} for its streaming{}",
            if waits { "waits" } else { "no longer waits" },
            if waits { ": its pool has its own size meanwhile" } else { "" }
        );
    }
    if allowed != before {
        RELIEF_GOAL.store(allowed, Relaxed);
    }
    drop(g);
    if allowed != before || waits != waited {
        Locked::take().settle();
    }
    let Some((from, to)) = moved else {
        if allowed != before {
            tracing::info!(
                pool_used_mb = used >> 20,
                "streamed memory: loads refused for a while may take the pool to {} MB, its goal is {} MB",
                allowed >> 20,
                goal >> 20
            );
        }
        return;
    };
    tracing::info!(
        card_used_mb = card.map_or(0, |c| c.used >> 20),
        card_budget_mb = card.map_or(0, |c| c.budget >> 20),
        texture_heaps_empty_mb = empty >> 20,
        pool_used_mb = used >> 20,
        "streamed memory: the kept pool's budget goes from {} MB to {} MB ({}; LEILA_STREAM_POOL_RELIEF)",
        from >> 20,
        to >> 20,
        if to < from {
            "the card stands past its budget"
        } else if undone {
            "the title let go of nothing for it"
        } else {
            "the card has room again"
        }
    );
}

fn stream_pause_loan_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_STREAM_PAUSE_LOAN")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

static ROLLBACK_WAKE: AtomicU8 = AtomicU8::new(0);

fn pager_rollback_wake_on() -> bool {
    match ROLLBACK_WAKE.load(Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let on = std::env::var_os("LEILA_PAGER_ROLLBACK_WAKE").is_some_and(|v| {
                let v = v.to_string_lossy();
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
            });
            ROLLBACK_WAKE.store(if on { 2 } else { 1 }, Relaxed);
            if on {
                tracing::info!(
                    "paged memory: a refused map's rollback wakes waiters it made room for (LEILA_PAGER_ROLLBACK_WAKE)"
                );
            }
            on
        }
    }
}

#[cfg(test)]
pub(crate) fn set_pager_rollback_wake_for_test(on: bool) {
    ROLLBACK_WAKE.store(if on { 2 } else { 1 }, Relaxed);
}

fn elastic_on() -> bool {
    match ELASTIC.load(Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let on = std::env::var_os("LEILA_STREAM_BUDGET_ELASTIC").is_some_and(|v| {
                let v = v.to_string_lossy();
                let v = v.trim();
                v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
            });
            ELASTIC.store(if on { 2 } else { 1 }, Relaxed);
            if on {
                tracing::info!(
                    on,
                    "streamed memory: elastic stream budget for spare card memory (LEILA_STREAM_BUDGET_ELASTIC)"
                );
            }
            on
        }
    }
}

#[cfg(test)]
pub(crate) fn set_elastic_for_test(on: bool) {
    ELASTIC.store(if on { 2 } else { 1 }, Relaxed);
}

fn elastic_budget(budget: u64, need: u64, available: u64) -> Option<u64> {
    if need == 0 {
        return None;
    }
    let grant = need.checked_next_multiple_of(0x1_0000)?;
    (grant <= available).then(|| budget.saturating_add(grant))
}

fn warm_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_ARENA_WARM");
        tracing::info!(on, "streamed memory: pages given back kept for their next owner (LEILA_ARENA_WARM)");
        on
    });
    configured != crate::flip::on(crate::flip::ARENA_WARM)
}

const KEPT_MOST: usize = 1024;
const DRAINED_AT_ONCE: usize = 64;
pub(crate) static WARM_HANDED: AtomicBool = AtomicBool::new(false);
fn last_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_ARENA_LAST");
        tracing::info!(on, "streamed memory: of the pages kept, the last given back stay (LEILA_ARENA_LAST)");
        on
    });
    configured != crate::flip::on(crate::flip::ARENA_LAST)
}

pub(crate) static LONGEST_WENT: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum First {
    Highest,
    Lowest,
    Longest,
}

static KEPT: RwLock<Kept> = RwLock::new(Kept::new());
static KEPT_NOW: AtomicUsize = AtomicUsize::new(0);

struct Kept {
    pages: BTreeMap<u32, u64>,
    by_turn: BTreeMap<u64, u32>,
    turn: u64,
}

impl Kept {
    const fn new() -> Kept {
        Kept { pages: BTreeMap::new(), by_turn: BTreeMap::new(), turn: 0 }
    }

    fn len(&self) -> usize {
        self.pages.len()
    }

    fn add(&mut self, pages: impl IntoIterator<Item = u32>) {
        for page in pages {
            self.turn += 1;
            if let Some(was) = self.pages.insert(page, self.turn) {
                self.by_turn.remove(&was);
            }
            self.by_turn.insert(self.turn, page);
        }
    }

    fn remove(&mut self, pages: impl IntoIterator<Item = u32>) {
        for page in pages {
            if let Some(was) = self.pages.remove(&page) {
                self.by_turn.remove(&was);
            }
        }
    }

    fn clear(&mut self) {
        self.pages.clear();
        self.by_turn.clear();
    }

    fn some(&self, n: usize, first: First) -> BTreeSet<u32> {
        match first {
            First::Highest => self.pages.keys().rev().take(n).copied().collect(),
            First::Lowest => self.pages.keys().take(n).copied().collect(),
            First::Longest => self.by_turn.values().take(n).copied().collect(),
        }
    }

    fn runs(&self, page: u32, pages: u32) -> Vec<(u32, u32, bool)> {
        let mut runs: Vec<(u32, u32, bool)> = Vec::new();
        for p in page..page.saturating_add(pages) {
            let is = self.pages.contains_key(&p);
            match runs.last_mut() {
                Some((_, n, was)) if *was == is => *n += 1,
                _ => runs.push((p, 1, is)),
            }
        }
        runs
    }
}

fn change_kept(change: impl FnOnce(&mut Kept)) {
    let mut kept = KEPT.write().unwrap_or_else(|e| e.into_inner());
    change(&mut kept);
    KEPT_NOW.store(kept.len(), Ordering::Release);
}

#[inline]
pub(crate) fn gone(at: usize, len: usize) -> bool {
    KEPT_NOW.load(Ordering::Acquire) != 0 && len != 0 && gone_slow(at, len)
}

#[cold]
fn gone_slow(at: usize, len: usize) -> bool {
    let size = ARENA[1].load(Ordering::Acquire);
    let base = ARENA[0].load(Relaxed);
    let (first, last) = (at.max(base), at.saturating_add(len - 1).min(base.saturating_add(size).saturating_sub(1)));
    if size == 0 || first > last {
        return false;
    }
    let page = |a: usize| u32::try_from((a - base) / PAGE).unwrap_or(u32::MAX);
    KEPT.read().unwrap_or_else(|e| e.into_inner()).pages.range(page(first)..=page(last)).next().is_some()
}

fn runs_of(pages: &BTreeSet<u32>) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &p in pages {
        match runs.last_mut() {
            Some((at, n)) if *at + *n == p => *n += 1,
            _ => runs.push((p, 1)),
        }
    }
    runs
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Storage {
    Read = 0,
    Copied,
    Held,
    Between,
    Decoded,
    Zeroed,
}

pub(crate) const STORAGES: usize = Storage::Zeroed as usize + 1;

#[inline]
pub fn storage_moved(what: Storage, bytes: usize) {
    crate::traffic::add(crate::traffic::STORAGE + what as usize, bytes as u64);
}

static IN_FLIGHT: OnceLock<fn(usize, usize) -> bool> = OnceLock::new();
static ARENA: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static RESERVED: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn meets_window(at: u64, len: u64) -> bool {
    let size = RESERVED.load(Ordering::Acquire) as u64;
    let base = ARENA[0].load(Relaxed) as u64;
    let Some(end) = base.checked_add(size) else {
        return false;
    };
    size != 0 && at < end && base < at.saturating_add(len.max(1))
}

pub(crate) fn in_arena(at: usize, len: usize) -> bool {
    let size = ARENA[1].load(Ordering::Acquire);
    let base = ARENA[0].load(Relaxed);
    let Some(end) = base.checked_add(size) else {
        return false;
    };
    size != 0 && at >= base && at.checked_add(len).is_some_and(|range_end| range_end <= end)
}

pub fn install(title: Title, in_flight: fn(usize, usize) -> bool, budget: Option<u64>) {
    let _ = TITLE.set(title);
    let _ = IN_FLIGHT.set(in_flight);
    ASKED.store(budget.unwrap_or(0), Relaxed);
}

#[cfg(test)]
fn auto_stream_budget(asked: u64, process_budget: u64, physical: u64, frame_gen: bool, extend_12gb: bool) -> u64 {
    auto_stream_budget_with(asked, process_budget, physical, frame_gen, extend_12gb, None)
}

fn stream_floor_clamp_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_STREAM_FLOOR_CLAMP")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn auto_stream_budget_full(
    asked: u64,
    process_budget: u64,
    physical: u64,
    frame_gen: bool,
    extend_12gb: bool,
    floor: Option<u64>,
    clamp_floor: bool,
) -> u64 {
    if asked != 0 {
        return asked;
    }
    if physical == 0 {
        return 0;
    }
    let (room, mut floor) = match floor {
        Some(floor) => {
            let (room, cap) = if process_budget == 0 {
                (physical, physical / 2)
            } else {
                (process_budget.min(physical), process_budget / 2)
            };
            (room, floor.min(cap) & !0xFFFF)
        }
        None => {
            let room = process_budget.min(physical);
            if room == 0 {
                return 0;
            }
            (room, AUTO_FLOOR)
        }
    };
    if clamp_floor {
        let limit = room & !0xFFFF;
        floor = floor.min(limit / 2) & !0xFFFF;
    }
    if physical < TEN_GB_CLASS {
        let auto = if frame_gen {
            if physical >= EIGHT_GB_CLASS { room / 5 * 2 } else { room / 4 }
        } else if physical >= EIGHT_GB_CLASS {
            room / 25 * 12
        } else {
            room / 3
        };
        return auto.max(floor) & !0xFFFF;
    }
    if extend_12gb && physical <= TWELVE_GB_CLASS {
        let auto = if frame_gen { room / 5 } else { room / 4 };
        return auto.max(floor) & !0xFFFF;
    }
    0
}

fn auto_stream_budget_with(
    asked: u64,
    process_budget: u64,
    physical: u64,
    frame_gen: bool,
    extend_12gb: bool,
    floor: Option<u64>,
) -> u64 {
    auto_stream_budget_full(asked, process_budget, physical, frame_gen, extend_12gb, floor, stream_floor_clamp_enabled())
}

#[cfg(test)]
fn auto_stream_budget_in(asked: u64, process_budget: u64, physical: u64, frame_gen: bool, clamp_floor: bool) -> u64 {
    auto_stream_budget_full(asked, process_budget, physical, frame_gen, false, None, clamp_floor)
}

fn auto_stream_budget_for_adapter(
    figures: Option<crate::cardmem::Figures>,
    dedicated: u64,
    uma: Option<bool>,
    frame_gen: bool,
) -> u64 {
    let (Some(figures), Some(uma)) = (figures, uma) else {
        return 0;
    };
    if uma && figures.budget == 0 {
        return AUTO_FLOOR;
    }
    let limit = if uma { figures.system } else { dedicated };
    if limit == 0 || limit >= (10 << 30) {
        return 0;
    }
    let room = figures.budget.min(limit);
    let auto = if frame_gen {
        if limit >= EIGHT_GB_CLASS { room / 5 * 2 } else { room / 4 }
    } else if limit >= EIGHT_GB_CLASS {
        room / 25 * 12
    } else {
        room / 3
    };
    if !uma && auto == 0 {
        return 0;
    }
    auto.max(AUTO_FLOOR) & !0xFFFF
}

fn stream_floor(value: Option<&str>) -> Option<u64> {
    let text = value?.trim();
    if text.is_empty() {
        return None;
    }
    match text.parse::<u64>() {
        Ok(mb) if (1..=1_048_576).contains(&mb) => Some(mb << 20),
        _ => {
            tracing::warn!(
                value = text,
                "LEILA_STREAM_FLOOR_MB is not a MB count: the built-in 2048 MB floor is used"
            );
            None
        }
    }
}

const SMALL_RESERVE_MAX_ALLOC: u64 = 256 << 10;
const SMALL_RESERVE_BYTES: u64 = 128 << 20;
static NATIVE_BUDGET: AtomicU64 = AtomicU64::new(0);

#[inline]
fn small_reserve_native_ceiling(from: u8, own: u64, process_budget: u64) -> u64 {
    if from == BUDGET_ASKED && process_budget > 0 { own } else { 0 }
}

#[inline]
fn budget_limit_for(bytes: u64, budget: u64, native_budget: u64) -> u64 {
    if bytes <= SMALL_RESERVE_MAX_ALLOC && native_budget > budget {
        budget.saturating_add(SMALL_RESERVE_BYTES).min(native_budget)
    } else {
        budget
    }
}

#[inline]
fn allows_handout(used: u64, alloc_bytes: u64, charge_bytes: u64, budget: u64, native_budget: u64) -> bool {
    let limit = budget_limit_for(alloc_bytes, budget, native_budget);
    used.saturating_add(charge_bytes) <= limit
}

fn small_reserve_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_STREAM_SMALL_RESERVE"))
}

const EIGHT_GB_CLASS: u64 = 7 << 30;
const TEN_GB_CLASS: u64 = 10 << 30;

fn card_class_bytes(physical: u64, asked_card_budget: Option<u64>) -> u64 {
    match asked_card_budget {
        Some(asked) if asked > 0 => asked.min(physical),
        _ => physical,
    }
}
const TWELVE_GB_CLASS: u64 = (12 << 30) + (256 << 20);

fn host_ram_stream_cap_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_HOST_RAM_STREAM_CAP");
        if on {
            tracing::info!(
                "streamed memory: automatic budget also bounded by host RAM (LEILA_HOST_RAM_STREAM_CAP): up to a quarter of installed RAM under {} GiB, at least {} MB",
                HOST_RAM_GATE >> 30,
                AUTO_FLOOR >> 20
            );
        }
        on
    })
}

const HOST_RAM_GATE: u64 = 12 << 30;

fn host_stream_cap(total_phys: Option<u64>) -> Option<u64> {
    match total_phys {
        Some(total) if total > 0 && total < HOST_RAM_GATE => Some(((total / 4) & !0xFFFF).max(AUTO_FLOOR)),
        _ => None,
    }
}

#[cfg(test)]
fn auto_stream_budget_bounded(
    asked: u64,
    process_budget: u64,
    physical: u64,
    frame_gen: bool,
    host_cap: Option<u64>,
) -> u64 {
    if asked != 0 {
        return asked;
    }
    let card = auto_stream_budget_full(asked, process_budget, physical, frame_gen, false, None, false);
    match (card, host_cap) {
        (0, None) => 0,
        (0, Some(host)) => host,
        (c, None) => c,
        (c, Some(host)) => c.min(host),
    }
}

const AUTO_FLOOR: u64 = 2048 << 20;

static BUDGET_FROM: AtomicU8 = AtomicU8::new(BUDGET_TITLES);
const BUDGET_TITLES: u8 = 0;
const BUDGET_ASKED: u8 = 1;
const BUDGET_AUTO: u8 = 2;

static RESTORE_LIMIT: AtomicU64 = AtomicU64::new(0);
static RESTORE_KEEP: AtomicBool = AtomicBool::new(false);

fn elastic_grant(budget: u64, need: u64, room: u64, already: u64, limit: u64) -> Option<u64> {
    elastic_budget(budget, need, room.saturating_sub(already).min(limit.saturating_sub(budget)))
}

fn restore_limit(from: u8, own: u64, host_cap: Option<u64>, enabled: bool, loan: bool) -> u64 {
    if enabled && from == BUDGET_AUTO && !loan { own.min(host_cap.unwrap_or(own)) } else { 0 }
}

fn budget_from(from: u8) -> &'static str {
    match from {
        BUDGET_ASKED => "asked for at launch",
        BUDGET_AUTO => "automatic for this card's memory",
        _ => "the title's own",
    }
}

fn stream_budget_floor() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_STREAM_BUDGET_FLOOR"))
}

fn refuses_asked_below_own(from: u8, asked: u64, own: u64, floor: bool) -> bool {
    floor && from == BUDGET_ASKED && own != 0 && asked < own
}

const SMALL_CATEGORY_LIMIT: u64 = 32 << 20;

fn protect_small_categories() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("LEILA_PROTECT_SMALL_CATEGORIES").ok().as_deref().map(str::trim),
            Some("1" | "on" | "true")
        )
    })
}

const KEEP_CATEGORY_BYTES: u64 = 16 << 20;

fn lowered_category_budget(original: u64, asked: u64, own: u64) -> u64 {
    if original <= KEEP_CATEGORY_BYTES {
        original.min(asked)
    } else {
        ((u128::from(original) * u128::from(asked) / u128::from(own)) as u64) & !0xFFFF
    }
}

fn lower_budget() {
    let requested = ASKED.load(Relaxed) & !0xFFFF;
    let from = if requested != 0 { BUDGET_ASKED } else { BUDGET_AUTO };
    let host = crate::host::host();
    let physical = host.map_or(0, |h| h.adapter_memory());
    let class = card_class_bytes(physical, crate::cardmem::asked_budget());
    let figures = crate::cardmem::figures();
    let process = figures.map_or(0, |f| f.budget);
    let frame_gen = crate::dlssfg::asked_count() > 0
        || std::env::var("LEILA_FRAME_GENERATION").ok().and_then(|v| v.trim().parse::<u32>().ok()).is_some_and(|n| n > 0);
    let (mut asked, source) = if requested != 0 {
        (requested, "--stream-budget")
    } else if leila_core::switch::on("LEILA_UMA_BUDGET") {
        let uma = host.and_then(|h| h.uma_classification());
        let asked = auto_stream_budget_for_adapter(figures, class, uma, frame_gen);
        let source =
            if uma == Some(true) { "auto for this UMA adapter's WDDM memory budget" } else { "auto for this card's memory" };
        (asked, source)
    } else {
        let extend_12gb = leila_core::switch::on("LEILA_STREAM_BUDGET_AUTO_12GB");
        let floor = stream_floor(std::env::var("LEILA_STREAM_FLOOR_MB").ok().as_deref());
        (auto_stream_budget_with(0, process, class, frame_gen, extend_12gb, floor), "auto for this card's memory")
    };
    let host_cap = (requested == 0 && host_ram_stream_cap_enabled())
        .then(|| host_stream_cap(crate::host::total_physical_ram()))
        .flatten();
    if requested == 0 {
        asked = match (asked, host_cap) {
            (0, Some(host)) => host,
            (asked, Some(host)) => asked.min(host),
            (asked, None) => asked,
        };
    }
    let t = title();
    let own = unsafe { (t.budget as *const u64).read_volatile() };
    if own != 0 {
        OWN.store(own, Relaxed);
        for (i, slot) in OWN_CATEGORIES.iter().enumerate() {
            let at = (t.categories + i * 8) as *const u64;
            slot.store(unsafe { at.read_volatile() }, Relaxed);
        }
    }
    if asked == 0 {
        return;
    }
    if refuses_asked_below_own(from, asked, own, stream_budget_floor()) {
        tracing::warn!(
            asked_mb = asked >> 20,
            title_mb = own >> 20,
            "streamed memory: the budget asked for (--stream-budget) is below the title's own, which stays (budgets far below the title's own crash the game in scripted scenes at +0x2279daa; LEILA_STREAM_BUDGET_FLOOR=0 allows it)"
        );
        return;
    }
    if own == 0 || asked >= own {
        tracing::warn!(
            asked_mb = asked >> 20,
            title_mb = own >> 20,
            "streamed memory: the budget asked for ({}) is not below the title's, which stays",
            source
        );
        return;
    }
    let keep = leila_core::switch::word("LEILA_STREAM_CATEGORIES", &["keep", "scale"]) == Some("keep");
    let protect_small = protect_small_categories();
    let mut categories = [[0u64; 2]; CATEGORIES];
    let mut protected_count = 0usize;
    for (i, c) in categories.iter_mut().enumerate() {
        let at = (t.categories + i * 8) as *mut u64;
        unsafe {
            c[0] = OWN_CATEGORIES[i].load(Relaxed);
            c[1] = category_budget(c[0], asked, own, keep, protect_small);
            if protect_small && c[0] > 0 && c[0] <= SMALL_CATEGORY_LIMIT {
                protected_count += 1;
            }
            if c[1] != c[0] {
                at.write_volatile(c[1]);
            }
        }
    }
    if stream_keep_pool() {
        BUDGET_FROM.store(from, Relaxed);
        RESTORE_KEEP.store(keep, Relaxed);
        RELIEF_ASKED.store(asked, Relaxed);
        RELIEF_WRITTEN.store(0, Relaxed);
        let start = relief::asked(std::env::var("LEILA_STREAM_POOL_RELIEF").ok().as_deref(), class)
            .map(|start| if t.pause != 0 && LOAD_NOW.load(Relaxed) != 0 { start } else { 0 });
        let relief = start.map(|start| relief::Relief::new(own, asked, start));
        let relieved = relief.is_some();
        let first = relief.as_ref().map(relief::Relief::allowed).filter(|&goal| goal < own);
        RELIEF_GOAL.store(first.unwrap_or(0), Relaxed);
        *RELIEF.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = relief;
        RELIEF_ON.store(relieved, Relaxed);
        if relieved {
            tracing::info!(
                start_mb = first.unwrap_or(own) >> 20,
                load_now_known = LOAD_NOW.load(Relaxed) != 0,
                "streamed memory: the kept pool's budget follows the card (LEILA_STREAM_POOL_RELIEF)"
            );
        }
        let mb = |i: usize| categories.iter().map(|c| format!("{:.1}", c[i] as f64 / 1048576.0)).collect::<Vec<_>>().join(", ");
        tracing::info!(
            protected_small_categories = protected_count,
            "streamed memory: the title's pool budget stays {} MB (LEILA_STREAM_KEEP_POOL); category target {} MB ({}), its category budgets from {} MB to {} MB",
            own >> 20,
            asked >> 20,
            source,
            mb(0),
            mb(1)
        );
        return;
    }
    unsafe { (t.budget as *mut u64).write_volatile(asked) };
    if stream_pause_loan_enabled() {
        OWN.store(own, Relaxed);
        LOWERED.store(asked, Relaxed);
    }
    let reserve_ceiling = if small_reserve_enabled() { small_reserve_native_ceiling(from, own, process) } else { 0 };
    NATIVE_BUDGET.store(reserve_ceiling, Relaxed);
    RESTORE_KEEP.store(keep, Relaxed);
    RESTORE_LIMIT.store(
        restore_limit(from, own, host_cap, leila_core::switch::on("LEILA_STREAM_BUDGET_RESTORE"), stream_pause_loan_enabled()),
        Relaxed,
    );
    BUDGET_FROM.store(from, Relaxed);
    let mb = |i: usize| categories.iter().map(|c| format!("{:.1}", c[i] as f64 / 1048576.0)).collect::<Vec<_>>().join(", ");
    if reserve_ceiling > asked {
        let reserve_mb = budget_limit_for(SMALL_RESERVE_MAX_ALLOC, asked, reserve_ceiling).saturating_sub(asked) >> 20;
        tracing::info!(
            protected_small_categories = protected_count,
            "streamed memory: the title's pool budget lowered from {} MB to {} MB (+{} MB reserve for <=256 KiB \
             allocations, {}), its category budgets from {} MB to {} MB",
            own >> 20,
            asked >> 20,
            reserve_mb,
            source,
            mb(0),
            mb(1)
        );
    } else {
        tracing::info!(
            protected_small_categories = protected_count,
            "streamed memory: the title's pool budget lowered from {} MB to {} MB ({}), its category budgets from {} MB to {} MB",
            own >> 20,
            asked >> 20,
            source,
            mb(0),
            mb(1)
        );
    }
}

fn arena_pages(len: usize) -> Option<u32> {
    let pages = u32::try_from(len / PAGE).ok()?;
    (pages > 0).then_some(pages)
}

fn clear_arena() {
    RESERVED.store(0, Ordering::Release);
    ARENA[1].store(0, Ordering::Release);
    ARENA[0].store(0, Relaxed);
    *state() = None;
}

fn category_budget(category: u64, asked: u64, own: u64, keep: bool, protect_small: bool) -> u64 {
    if protect_small && category > 0 && category <= SMALL_CATEGORY_LIMIT {
        category & !0xFFFF
    } else if keep {
        category.min(asked)
    } else {
        lowered_category_budget(category, asked, own)
    }
}

fn spare_the_small(own: [u64; CATEGORIES], lower: impl Fn(u64) -> u64) -> [u64; CATEGORIES] {
    let mut budgets = own.map(lower);
    let spared: u64 = [3, 4].iter().map(|&i| own[i] - budgets[i].min(own[i])).sum();
    if spared < budgets[0] {
        budgets[0] -= spared;
        [budgets[3], budgets[4]] = [3, 4].map(|i| budgets[i].max(own[i]));
    }
    budgets
}

pub fn open(base: usize, len: usize) {
    let Some(pages) = base.checked_add(len).and_then(|_| arena_pages(len)) else {
        tracing::error!(
            base = format_args!("{base:#x}"),
            len = format_args!("{len:#x}"),
            "streamed memory: the pager arena is empty, exceeds the address space, or exceeds the page limit; it stays closed"
        );
        clear_arena();
        return;
    };
    let arena_len = (pages as usize).saturating_mul(PAGE);
    ARENA[0].store(base, Relaxed);
    ARENA[1].store(arena_len, Ordering::Release);
    RESERVED.store(len, Ordering::Release);
    change_kept(Kept::clear);
    crate::storagelean::held::clear();
    *state() = Some(State::new(base, pages));
    lower_budget();
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{arena_len:#x}"),
        "streamed memory: the layer's allocator serves the pager's hand-outs from this arena (both of the pager's \
         windows)"
    );
    crate::rt::window_opened(base as u64, len as u64);
}

pub fn not_reserved(len: usize) {
    clear_arena();
    tracing::error!(
        len = format_args!("{len:#x}"),
        "streamed memory: the arena could not be reserved; the pager's windows stay unset"
    );
}

fn title() -> &'static Title {
    TITLE.get().expect("the allocator is installed before the title runs")
}

struct Locked(&'static Title);

impl Locked {
    fn take() -> Locked {
        let t = title();
        let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(t.lock_fn) };
        lock(t.lock);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
    }
}

impl Locked {
    fn used(&self) -> u64 {
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    fn set_used(&self, v: u64) {
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
    }

    fn elastic(&self, need: u64) -> bool {
        let from = BUDGET_FROM.load(Relaxed);
        let limit = match from {
            BUDGET_AUTO => RESTORE_LIMIT.load(Relaxed),
            BUDGET_TITLES if elastic_on() => u64::MAX,
            _ => return false,
        };
        if need == 0 || limit == 0 {
            return false;
        }
        let own = OWN.load(Relaxed);
        let budget = self.budget();
        if own == 0 || budget >= limit || (from == BUDGET_TITLES && budget < own) {
            return false;
        }
        let (look, room) = crate::cardmem::room();
        let Some(room) = room else { return false };
        let already = if RAISED_LOOK.load(Relaxed) == look { RAISED_SINCE.load(Relaxed) } else { 0 };
        let Some(new) = elastic_grant(budget, need, room, already, limit) else { return false };
        for (i, slot) in OWN_CATEGORIES.iter().enumerate() {
            let orig = slot.load(Relaxed);
            if orig == 0 {
                continue;
            }
            let scaled = if from == BUDGET_AUTO {
                category_budget(orig, new, own, RESTORE_KEEP.load(Relaxed), protect_small_categories())
            } else {
                ((u128::from(orig) * u128::from(new) / u128::from(own)) as u64) & !0xFFFF
            };
            let at = (self.0.categories + i * 8) as *mut u64;
            unsafe { at.write_volatile(scaled) };
        }
        self.set_budget(new);
        RAISED_LOOK.store(look, Relaxed);
        RAISED_SINCE.store(already.saturating_add(new - budget), Relaxed);
        tracing::info!(
            from_mb = budget >> 20,
            to_mb = new >> 20,
            need_mb = need >> 20,
            room_mb = room >> 20,
            "streamed memory: the title's pool budget raised from {} MB to {} MB (elastic for spare card memory; \
             {} MB asked, {} MB of room under the target)",
            budget >> 20,
            new >> 20,
            need >> 20,
            room >> 20,
        );
        true
    }

    fn budget(&self) -> u64 {
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
    }
    fn peak(&self) {
        let used = self.used();
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < used {
                peak.write_volatile(used);
            }
        }
    }
    fn set_budget(&self, v: u64) {
        unsafe { (self.0.budget as *mut u64).write_volatile(v) }
    }
    fn streaming_pause(&self) -> bool {
        self.0.pause != 0 && unsafe { (self.0.pause as *const u8).read_volatile() } & STREAMING_PAUSE != 0
    }

    fn lend(&self, asked: u64) -> bool {
        let pause = self.settle();
        let Some(need) = self.used().checked_add(asked) else {
            return false;
        };
        if need <= self.budget() {
            return true;
        }
        let mb = |b: u64| b >> 20;
        let (ceiling, room) = match pause {
            Pause::Off => return false,
            Pause::Blind => {
                if PAUSE_SAID.fetch_or(SAID_BLIND, Relaxed) & SAID_BLIND == 0 {
                    tracing::info!(
                        "streamed memory: the title holds the game for the streaming around a point and its pool is \
                         full at {} MB, with no figures of the card's memory: nothing is lent in this pause",
                        mb(self.used())
                    );
                }
                return false;
            }
            Pause::Held { ceiling, room } => (ceiling, room),
        };
        let Some(to) = loan(self.used(), asked, self.budget(), ceiling) else {
            return false;
        };
        if PAUSE_SAID.fetch_or(SAID_LENT, Relaxed) & SAID_LENT == 0 {
            tracing::info!(
                budget_mb = mb(self.budget()),
                own_mb = mb(OWN.load(Relaxed)),
                card_room_mb = mb(room),
                "streamed memory: the title holds the game for the streaming around a point and its pool is full at \
                 {} MB: hand-outs past the budget are lent in this pause up to {} MB, its use and the card's room \
                 (so that it does not take the pool for deadlocked)",
                mb(self.used()),
                mb(ceiling)
            );
        }
        self.set_budget(to);
        LOANS.fetch_add(1, Relaxed);
        true
    }

    fn pause_ceiling(&self, look: u64, room: u64) -> u64 {
        let ceiling = CEILING.load(Relaxed);
        if ceiling != 0 && CEILING_LOOK.load(Relaxed) == look {
            return ceiling;
        }
        let used = self.used();
        let fresh = loan_ceiling(used, OWN.load(Relaxed), Some(room));
        let ceiling = if ceiling == 0 { fresh } else { ceiling.min(fresh).max(used) };
        CEILING.store(ceiling, Relaxed);
        CEILING_LOOK.store(look, Relaxed);
        ceiling
    }

    fn loans(&self) -> (u64, u64) {
        (self.budget(), LOANS.load(Relaxed))
    }

    fn unlend(&self, before: (u64, u64)) {
        let loans = LOANS.load(Relaxed);
        LOANS.store(before.1, Relaxed);
        if loans != before.1 && self.budget() != before.0 {
            self.set_budget(before.0.max(self.used().saturating_add(0xFFFF) & !0xFFFF));
        }
    }

    fn relieve(&self) {
        let goal = RELIEF_GOAL.load(Relaxed);
        let own = OWN.load(Relaxed);
        if goal == 0 || own == 0 {
            return;
        }
        note_starved(self.0);
        let waits = title_waits(self.0);
        let budget = self.budget();
        let to = if waits { own } else { relief::pool_budget(budget, goal, self.used()) };
        if to != budget {
            self.set_budget(to);
        }
        let asked = RELIEF_ASKED.load(Relaxed);
        let target = if waits { asked } else { goal.min(asked) };
        if RELIEF_WRITTEN.swap(target, Relaxed) == target {
            return;
        }
        let budgets = spare_the_small(
            std::array::from_fn(|i| OWN_CATEGORIES[i].load(Relaxed)),
            |own_category| category_budget(own_category, target, own, RESTORE_KEEP.load(Relaxed), protect_small_categories()),
        );
        for (i, budget) in budgets.into_iter().enumerate() {
            let at = (self.0.categories + i * 8) as *mut u64;
            unsafe { at.write_volatile(budget) };
        }
    }

    fn settle(&self) -> Pause {
        let lowered = LOWERED.load(Relaxed);
        if lowered == 0 {
            self.relieve();
            return Pause::Off;
        }
        let budget = self.budget();
        let mb = |b: u64| b >> 20;
        if !self.streaming_pause() {
            if CEILING.load(Relaxed) == 0 && budget == lowered && PAUSE_SAID.load(Relaxed) == 0 {
                return Pause::Off;
            }
            CEILING.store(0, Relaxed);
            if PAUSE_SAID.swap(0, Relaxed) != 0 {
                tracing::info!(
                    loans = LOANS.load(Relaxed),
                    "streamed memory: the title's streaming pause is over with the budget at {} MB (in use {} MB); \
                     it goes back to {} MB{}",
                    mb(budget),
                    mb(self.used()),
                    mb(lowered),
                    if budget > lowered { " as the use falls" } else { "" }
                );
            }
            let to = if budget < lowered { lowered } else { repaid(budget, lowered, self.used()) };
            if to != budget {
                self.set_budget(to);
                if budget > lowered && to == lowered {
                    tracing::info!("streamed memory: the budget lent is back at {} MB", mb(lowered));
                }
            }
            return Pause::Off;
        }
        let (look, room) = crate::cardmem::room();
        let Some(room) = room else {
            return Pause::Blind;
        };
        let ceiling = self.pause_ceiling(look, room);
        let used = self.used();
        let held = (ceiling & !0xFFFF).max(used.saturating_add(0xFFFF) & !0xFFFF);
        if budget > held {
            self.set_budget(held);
            if held < lowered && PAUSE_SAID.fetch_or(SAID_HELD, Relaxed) & SAID_HELD == 0 {
                tracing::info!(
                    card_room_mb = mb(room),
                    "streamed memory: the title holds the game for the streaming around a point with {} MB of its \
                     pool in use: its budget stands at {} MB in this pause, under the {} MB asked for, so that the \
                     pool does not grow past the card's room",
                    mb(used),
                    mb(held),
                    mb(lowered)
                );
            }
        }
        Pause::Held { ceiling, room }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pause {
    Off,
    Blind,
    Held { ceiling: u64, room: u64 },
}

fn loan(used: u64, asked: u64, budget: u64, ceiling: u64) -> Option<u64> {
    let ceiling = ceiling & !0xFFFF;
    let need = used.checked_add(asked)?;
    (need <= ceiling).then(|| (need.saturating_add(LOAN_STEP) & !0xFFFF).max(budget).min(ceiling))
}

fn loan_ceiling(used: u64, own: u64, room: Option<u64>) -> u64 {
    let Some(room) = room else { return used };
    (own.min(used.saturating_add(room)) & !0xFFFF).max(used)
}

fn repaid(budget: u64, lowered: u64, used: u64) -> u64 {
    budget.min(lowered.max(used.saturating_add(0xFFFF) & !0xFFFF))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Cpu,
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    committed: u32,
}

#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
}

fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=16 - n).find(|&slot| used & (mask << slot) == 0)
}

struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        while at < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| at % (1 << k) == 0 && at as u64 + (1u64 << k) <= pages as u64)
                .unwrap_or(0);
            free[order as usize].insert(at);
            at += 1 << order;
        }
        Buddy { free }
    }

    fn take(&mut self, order: usize) -> Option<u32> {
        if order > MAX_ORDER {
            return None;
        }
        let (mut k, at) =
            (order..=MAX_ORDER).filter_map(|k| Some((k, *self.free[k].first()?))).min_by_key(|&(_, at)| at)?;
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            self.free[k].insert(at + (1 << k));
        }
        Some(at)
    }

    fn take_at(&mut self, at: u32, order: usize) -> Option<u32> {
        if order > MAX_ORDER || at & ((1 << order) - 1) != 0 {
            return None;
        }
        let mut k = (order..=MAX_ORDER).find(|&k| self.free[k].remove(&(at >> k << k)))?;
        while k > order {
            k -= 1;
            self.free[k].insert((at >> k << k) ^ (1 << k));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        if order > MAX_ORDER {
            return;
        }
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }
}

fn order_for(bytes: u64) -> usize {
    let pages = bytes.div_ceil(PAGE as u64).max(1);
    pages
        .checked_next_power_of_two()
        .map_or(MAX_ORDER + 1, |p| (p.trailing_zeros() as usize).min(MAX_ORDER + 1))
}

fn round64k_checked(bytes: u64) -> Option<u64> {
    bytes.checked_add(0xFFFF).map(|n| n & !0xFFFF)
}

fn round64k(bytes: u64) -> u64 {
    round64k_checked(bytes).unwrap_or(!0xFFFF)
}

struct State {
    base: usize,
    pages: u32,
    buddy: Buddy,
    blocks: BTreeMap<u32, Block>,
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    resting: Vec<(u32, usize, u32)>,
    counted: u64,
}

fn settle_resting(
    resting: &mut Vec<(u32, usize, u32)>,
    mut written: impl FnMut(u32, usize) -> bool,
    mut release: impl FnMut(u32, usize, u32),
) {
    let mut i = 0;
    while i < resting.len() {
        let (page, order, committed) = resting[i];
        if written(page, order) {
            i += 1;
        } else {
            resting.swap_remove(i);
            release(page, order, committed);
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn new(base: usize, pages: u32) -> State {
        State {
            base,
            pages,
            buddy: Buddy::new(pages),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            resting: Vec::new(),
            counted: 0,
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base.saturating_add((page as usize).saturating_mul(PAGE))
    }

    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = u32::try_from(off / PAGE).ok()?;
        (page < self.pages).then_some(page)
    }

    fn written(&self, page: u32, order: usize) -> bool {
        Self::written_at(self.base, page, order)
    }

    fn written_at(base: usize, page: u32, order: usize) -> bool {
        let Some(f) = IN_FLIGHT.get() else { return false };
        let started = std::time::Instant::now();
        let at = base.saturating_add((page as usize).saturating_mul(PAGE));
        let len = u32::try_from(order).ok().and_then(|o| PAGE.checked_shl(o)).unwrap_or(usize::MAX);
        let written = f(at, len);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        written
    }

    fn give(&mut self, page: u32, order: usize, committed: u32) {
        if self.written(page, order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else {
            Self::let_go(self.base, page, committed);
            self.buddy.give(page, order);
            self.drain();
        }
    }

    fn settle(&mut self) {
        let base = self.base;
        let (resting, buddy) = (&mut self.resting, &mut self.buddy);
        settle_resting(
            resting,
            |page, order| Self::written_at(base, page, order),
            |page, order, committed| {
                Self::let_go(base, page, committed);
                buddy.give(page, order);
            },
        );
    }

    fn commit(&self, page: u32, pages: u32, leave: bool) -> bool {
        self.drain();
        if KEPT_NOW.load(Relaxed) == 0 {
            return self.commit_new(page, pages);
        }
        let runs = KEPT.read().unwrap_or_else(|e| e.into_inner()).runs(page, pages);
        for (at, n, kept) in runs {
            if kept {
                self.hand_kept(at, n, leave);
            } else if !self.commit_new(at, n) {
                Self::decommit_at(self.base, page, at - page);
                Self::give_back(self.base, usize::MAX, First::Lowest);
                return self.commit_new(page, pages);
            }
        }
        true
    }

    fn hand_kept(&self, page: u32, pages: u32, leave: bool) {
        let started = std::time::Instant::now();
        let len = pages as usize * PAGE;
        if leave {
            crate::storagelean::spared(crate::storagelean::Spared::Zeroed, len);
        } else {
            unsafe { std::ptr::write_bytes(self.address(page) as *mut u8, 0, len) };
            crate::traffic::add(crate::traffic::ARENA_WARM, len as u64);
        }
        change_kept(|kept| kept.remove(page..page + pages));
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        WARM_HANDED.store(true, Relaxed);
    }

    fn let_go(base: usize, page: u32, pages: u32) {
        if warm_on() {
            let first = if last_on() { First::Longest } else { First::Highest };
            Self::keep(base, page, pages, KEPT_MOST, first);
        } else {
            Self::decommit_at(base, page, pages);
        }
    }

    fn keep(base: usize, page: u32, pages: u32, most: usize, first: First) {
        let fit = pages.min(u32::try_from(most).unwrap_or(u32::MAX));
        Self::decommit_at(base, page + fit, pages - fit);
        change_kept(|kept| kept.add(page..page + fit));
        Self::give_back(base, KEPT_NOW.load(Relaxed).saturating_sub(most), first);
    }

    fn give_back(base: usize, n: usize, first: First) {
        if n == 0 {
            return;
        }
        let out = KEPT.read().unwrap_or_else(|e| e.into_inner()).some(n, first);
        if first == First::Longest {
            LONGEST_WENT.store(true, Relaxed);
        }
        for (at, pages) in runs_of(&out) {
            Self::decommit_at(base, at, pages);
        }
        change_kept(|kept| kept.remove(out));
    }

    fn drain(&self) {
        if KEPT_NOW.load(Relaxed) == 0 || warm_on() {
            return;
        }
        Self::give_back(self.base, DRAINED_AT_ONCE, First::Lowest);
    }

    fn commit_new(&self, page: u32, pages: u32) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let _zone = leila_tracy::zone_fine!("streamed: arena pages committed");
        let started = std::time::Instant::now();
        let Some(len) = (pages as usize).checked_mul(PAGE).filter(|&n| n != 0) else {
            return false;
        };
        let Some(at) = (page as usize).checked_mul(PAGE).and_then(|off| self.base.checked_add(off)) else {
            return false;
        };
        crate::storagelean::held::emptied(at, len);
        let done = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if done.is_null() {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to commit pages of the arena; the hand-out is refused"
            );
            return false;
        }
        add(COMMITS, 1);
        CHURN[0].fetch_add(len as u64, Relaxed);
        crate::traffic::add(crate::traffic::ARENA_NEW, len as u64);
        COMMITTED.fetch_add(len as u64, Relaxed);
        true
    }

    fn decommit_at(base: usize, page: u32, pages: u32) {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let _zone = leila_tracy::zone_fine!("streamed: arena pages decommitted");
        let started = std::time::Instant::now();
        let Some(len) = (pages as usize).checked_mul(PAGE).filter(|&n| n != 0) else {
            return;
        };
        let Some(at) = (page as usize).checked_mul(PAGE).and_then(|off| base.checked_add(off)) else {
            return;
        };
        crate::storagelean::held::emptied(at, len);
        let done = unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) } != 0;
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !done {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to decommit pages of the arena; they stay committed"
            );
            return;
        }
        add(DECOMMITS, 1);
        CHURN[1].fetch_add(len as u64, Relaxed);
        COMMITTED.fetch_sub(len as u64, Relaxed);
    }

    fn block(&mut self, bytes: u64, kind: Kind) -> Option<usize> {
        if bytes == 0 {
            refuse(REFUSED_ROOM, 0);
            return None;
        }
        let order = order_for(bytes);
        if order > MAX_ORDER {
            refuse(REFUSED_ROOM, round64k(bytes));
            return None;
        }
        let Some(rounded) = round64k_checked(bytes) else {
            refuse(REFUSED_ROOM, round64k(bytes));
            return None;
        };
        self.settle();
        let place = crate::storagelean::held::place(rounded as usize, kind == Kind::Gpu).and_then(|at| self.page_of(at));
        let Some(page) = place.and_then(|page| self.buddy.take_at(page, order)).or_else(|| self.buddy.take(order)) else {
            refuse(REFUSED_ROOM, rounded);
            return None;
        };
        let Some(committed) = u32::try_from(rounded / PAGE as u64).ok() else {
            self.buddy.give(page, order);
            refuse(REFUSED_ROOM, rounded);
            return None;
        };
        let gpu = kind == Kind::Gpu;
        let parts = crate::storagelean::leaves(rounded as usize, gpu);
        let leave = parts.is_some();
        if !self.commit(page, committed, leave) {
            self.buddy.give(page, order);
            refuse(REFUSED_ROOM, rounded);
            return None;
        }
        self.blocks.insert(page, Block { order: order as u8, kind, committed });
        for (a, b) in parts.unwrap_or_default() {
            unsafe { std::ptr::write_bytes((self.address(page) + a) as *mut u8, 0, b - a) };
        }
        crate::storagelean::handed(self.address(page), rounded as usize, gpu, leave);
        self.counted = self.counted.saturating_add(rounded);
        Some(self.address(page))
    }

    fn unblock(&mut self, address: usize, bytes: u64, kind: Kind, what: &str) -> Option<Block> {
        let page = self.page_of(address).filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            breach(format_args!("{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"));
            return None;
        };
        if b.kind != kind
            || round64k_checked(bytes).is_none_or(|rounded| rounded == 0 || ((PAGE as u64) << b.order) < rounded)
        {
            breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                PAGE << b.order
            ));
            return None;
        }
        self.blocks.remove(&page);
        crate::storagelean::gone(address, b.committed as usize * PAGE, kind == Kind::Gpu);
        self.give(page, b.order as usize, b.committed);
        let committed_bytes = u64::from(b.committed).saturating_mul(PAGE as u64);
        self.counted = self.counted.saturating_sub(committed_bytes);
        crate::pieces::released(address, PAGE << b.order);
        crate::rt::released(address, PAGE << b.order);
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        let run = if s.used == u16::MAX { 0 } else { longest_free(s.used).1 } as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.gpu)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
        }
        self.index(page, s, true);
    }

    fn slots(&mut self, t: &Locked, n: u32, gpu: bool, pending: u64) -> Option<usize> {
        if n <= 15 {
            let found = (n as usize..=16)
                .filter_map(|run| self.runs[usize::from(gpu)][run].first().copied())
                .min();
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot = first_fit(s.used, n).expect("a page indexed by its longest free run has it");
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return Some(self.address(page) + slot as usize * SLOT);
            }
        }
        let asked = u64::from(n) * SLOT as u64;
        let charge = pending.saturating_add(PAGE as u64);
        let native = NATIVE_BUDGET.load(Relaxed);
        let fits = match t.used().checked_add(charge) {
            None => false,
            Some(_) if allows_handout(t.used(), asked, charge, t.budget(), native) => true,
            Some(next) => {
                if LOWERED.load(Relaxed) == 0 {
                    t.elastic(next - t.budget())
                } else {
                    t.lend(charge)
                }
            }
        };
        if !fits {
            refuse(REFUSED_BUDGET, asked);
            return None;
        }
        self.settle();
        let Some(page) = self.buddy.take(0) else {
            refuse(REFUSED_ROOM, asked);
            return None;
        };
        if !self.commit(page, 1, false) {
            self.buddy.give(page, 0);
            refuse(REFUSED_ROOM, asked);
            return None;
        }
        t.set_used(t.used().saturating_add(PAGE as u64));
        self.counted = self.counted.saturating_add(PAGE as u64);
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16 });
        add(SMALL_PAGES, 1);
        Some(self.address(page))
    }

    fn unslot(&mut self, t: &Locked, address: usize, n: u32, what: &str) -> FreedSlots {
        let Some(page) = self.page_of(address) else {
            breach(format_args!("{what}: {address:#x} is outside the arena; nothing is given back"));
            return FreedSlots::default();
        };
        let slot = address
            .checked_sub(self.address(page))
            .and_then(|off| u32::try_from(off / SLOT).ok());
        if n == 0 || address % SLOT != 0 || slot.is_none_or(|s| s.checked_add(n).is_none_or(|end| end > 16)) {
            breach(format_args!(
                "{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return FreedSlots::default();
        }
        let slot = slot.expect("slot verified above");
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.order == 0 => {
                    let gpu = b.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    self.set_small(page, Small { gpu, used: u16::MAX });
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!(
                        "{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return FreedSlots::default();
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            breach(format_args!(
                "{what}: {n} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return FreedSlots::default();
        }
        s.used &= !mask;
        crate::pieces::released(address, (n as usize) << 12);
        crate::rt::released(address, (n as usize) << 12);
        if s.used != 0 {
            self.set_small(page, s);
            return FreedSlots::single(s.gpu, longest_free(s.used).1);
        }
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give(page, 0, 1);
        t.set_used(t.used().saturating_sub(PAGE as u64));
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
        let at = self.address(page);
        crate::texevents::unmapped(at, PAGE);
        FreedSlots::single(s.gpu, MAX_REUSABLE_SLOTS as u32)
    }
}

unsafe fn chunk(map: *mut u8, i: usize) -> *mut u64 {
    unsafe { map.add(16 + 24 * i).cast::<u64>() }
}

const MAX_REUSABLE_SLOTS: usize = 15;
const REFUSAL_KINDS: usize = 1 + 2 * MAX_REUSABLE_SLOTS;

#[derive(Clone, Copy, Default)]
struct FreedSlots {
    cpu_run: u32,
    gpu_run: u32,
}

impl FreedSlots {
    fn single(gpu: bool, run: u32) -> Self {
        if gpu {
            Self { cpu_run: 0, gpu_run: run }
        } else {
            Self { cpu_run: run, gpu_run: 0 }
        }
    }

    fn merge(&mut self, other: Self) {
        self.cpu_run = self.cpu_run.max(other.cpu_run);
        self.gpu_run = self.gpu_run.max(other.gpu_run);
    }
}

struct FreeSignal<const N: usize> {
    generations: [AtomicU64; N],
    waiters: [AtomicUsize; N],
    wait: (Mutex<u64>, Condvar),
}

impl<const N: usize> FreeSignal<N> {
    const fn new() -> Self {
        Self {
            generations: [const { AtomicU64::new(0) }; N],
            waiters: [const { AtomicUsize::new(0) }; N],
            wait: (Mutex::new(0), Condvar::new()),
        }
    }

    fn epoch(&self, idx: usize) -> u64 {
        self.generations[idx].load(Ordering::Acquire)
    }

    fn notify_up_to(&self, count: usize) {
        let limit = count.min(N);
        if limit == 0 {
            return;
        }
        let mut last = 0u64;
        for g in &self.generations[..limit] {
            last = g.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        }
        if self.waiters[..limit].iter().any(|w| w.load(Ordering::SeqCst) != 0) {
            let mut guard = self.wait.0.lock().unwrap_or_else(|e| e.into_inner());
            *guard = last;
            self.wait.1.notify_all();
        }
    }

    fn wait_timeout_with_hook(
        &self,
        idx: usize,
        epoch: u64,
        backoff: Duration,
        on_enter_wait: impl FnOnce(),
    ) {
        let guard = self.wait.0.lock().unwrap_or_else(|e| e.into_inner());
        let waiter = WaiterGuard::enter(&self.waiters[idx]);
        if self.generations[idx].load(Ordering::SeqCst) == epoch {
            on_enter_wait();
            let (guard, _) = self
                .wait
                .1
                .wait_timeout_while(guard, backoff, |_| self.generations[idx].load(Ordering::Acquire) == epoch)
                .unwrap_or_else(|e| e.into_inner());
            drop(waiter);
            drop(guard);
        } else {
            drop(waiter);
            drop(guard);
        }
    }
}

static BUDGET_FREE: FreeSignal<1> = FreeSignal::new();
static CPU_SLOT_FREE: FreeSignal<MAX_REUSABLE_SLOTS> = FreeSignal::new();
static GPU_SLOT_FREE: FreeSignal<MAX_REUSABLE_SLOTS> = FreeSignal::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RefusalKind {
    Budget,
    CpuSlots(u32),
    GpuSlots(u32),
}

impl RefusalKind {
    fn for_failed_chunk(size: u64, gpu: bool) -> Self {
        if size >= BIG {
            return Self::Budget;
        }
        let slots = slots_for(size);
        if slots > MAX_REUSABLE_SLOTS as u32 {
            return Self::Budget;
        }
        if gpu { Self::GpuSlots(slots) } else { Self::CpuSlots(slots) }
    }

    fn slot_index(n: u32) -> usize {
        (n as usize).saturating_sub(1).min(MAX_REUSABLE_SLOTS - 1)
    }

    fn spin_index(self) -> usize {
        match self {
            Self::Budget => 0,
            Self::CpuSlots(n) => 1 + Self::slot_index(n),
            Self::GpuSlots(n) => 1 + MAX_REUSABLE_SLOTS + Self::slot_index(n),
        }
    }

    fn epoch(self) -> u64 {
        match self {
            Self::Budget => BUDGET_FREE.epoch(0),
            Self::CpuSlots(n) => CPU_SLOT_FREE.epoch(Self::slot_index(n)),
            Self::GpuSlots(n) => GPU_SLOT_FREE.epoch(Self::slot_index(n)),
        }
    }

    fn wait_timeout_with_hook(self, epoch: u64, backoff: Duration, on_enter_wait: impl FnOnce()) {
        match self {
            Self::Budget => BUDGET_FREE.wait_timeout_with_hook(0, epoch, backoff, on_enter_wait),
            Self::CpuSlots(n) => {
                CPU_SLOT_FREE.wait_timeout_with_hook(Self::slot_index(n), epoch, backoff, on_enter_wait)
            }
            Self::GpuSlots(n) => {
                GPU_SLOT_FREE.wait_timeout_with_hook(Self::slot_index(n), epoch, backoff, on_enter_wait)
            }
        }
    }
}

const REFUSAL_SPIN_THRESHOLD: u32 = 16;
const REFUSAL_BACKOFF: Duration = Duration::from_millis(1);

fn notify_freed(freed_budget: bool, freed_slots: FreedSlots) {
    if freed_budget {
        BUDGET_FREE.notify_up_to(1);
        CPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS);
        GPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS);
    } else {
        CPU_SLOT_FREE.notify_up_to(freed_slots.cpu_run as usize);
        GPU_SLOT_FREE.notify_up_to(freed_slots.gpu_run as usize);
    }
}

#[derive(Clone, Copy, Default)]
struct RefusalSpin {
    epoch: u64,
    streak: u32,
}

thread_local! {
    static REFUSAL_SPIN: std::cell::RefCell<[RefusalSpin; REFUSAL_KINDS]> = const {
        std::cell::RefCell::new([RefusalSpin { epoch: 0, streak: 0 }; REFUSAL_KINDS])
    };
    static REFUSAL_SPIN_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn reset_refusal_spin() {
    if REFUSAL_SPIN_ACTIVE.replace(false) {
        REFUSAL_SPIN.with(|cell| {
            for spin in cell.borrow_mut().iter_mut() {
                spin.streak = 0;
            }
        });
    }
}

struct WaiterGuard<'a>(&'a AtomicUsize);

impl<'a> WaiterGuard<'a> {
    fn enter(waiters: &'a AtomicUsize) -> Self {
        waiters.fetch_add(1, Ordering::SeqCst);
        Self(waiters)
    }
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn backoff_refusal_with_hook(kind: RefusalKind, backoff: Duration, on_enter_wait: impl FnOnce()) {
    if backoff.is_zero() {
        return;
    }
    let epoch = kind.epoch();
    if !note_refusal(kind, epoch) {
        return;
    }
    kind.wait_timeout_with_hook(epoch, backoff, on_enter_wait);
}

fn note_refusal(kind: RefusalKind, epoch: u64) -> bool {
    let idx = kind.spin_index();
    let past_threshold = REFUSAL_SPIN.with(|cell| {
        let mut spins = cell.borrow_mut();
        let spin = &mut spins[idx];
        if spin.streak == 0 || spin.epoch != epoch {
            spin.epoch = epoch;
            spin.streak = 1;
            false
        } else {
            spin.streak = spin.streak.saturating_add(1);
            spin.streak > REFUSAL_SPIN_THRESHOLD
        }
    });
    REFUSAL_SPIN_ACTIVE.set(true);
    past_threshold
}

fn backoff_refusal_with(kind: RefusalKind, backoff: Duration) {
    backoff_refusal_with_hook(kind, backoff, || {});
}

fn refusal_yield() -> bool {
    static YIELD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YIELD.get_or_init(|| leila_core::switch::on("LEILA_REFUSAL_YIELD"))
}

fn backoff_refusal(kind: RefusalKind) {
    if refusal_yield() {
        if note_refusal(kind, kind.epoch()) {
            std::thread::yield_now();
        }
    } else {
        backoff_refusal_with(kind, REFUSAL_BACKOFF);
    }
}

fn rebase_refusal_spin(kind: RefusalKind, gen_before: u64) {
    let epoch = kind.epoch();
    REFUSAL_SPIN.with(|cell| {
        let mut spins = cell.borrow_mut();
        let spin = &mut spins[kind.spin_index()];
        if spin.epoch == gen_before {
            spin.epoch = epoch;
        }
    });
}

pub unsafe fn alloc_map(map: *mut u8) -> bool {
    let t = Locked::take();
    let handed = unsafe { alloc_map_locked(&t, map) };
    t.settle();
    drop(t);
    match handed {
        Handed::Done => {
            reset_refusal_spin();
            true
        }
        Handed::Malformed => false,
        Handed::NoArena => false,
        Handed::RefusedBudget => {
            backoff_refusal(RefusalKind::Budget);
            false
        }
        Handed::RefusedChunks { kind, freed_budget, freed_slots } => {
            if pager_rollback_wake_on() || stream_pause_loan_enabled() {
                let gen_before_wake = kind.epoch();
                notify_freed(freed_budget, freed_slots);
                rebase_refusal_spin(kind, gen_before_wake);
            }
            backoff_refusal(kind);
            false
        }
    }
}

enum Handed {
    Done,
    Malformed,
    NoArena,
    RefusedBudget,
    RefusedChunks { kind: RefusalKind, freed_budget: bool, freed_slots: FreedSlots },
}

unsafe fn alloc_map_locked(t: &Locked, map: *mut u8) -> Handed {
    let (virtuals, physicals) = unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) };
    let Some(count) = virtuals.checked_add(physicals) else {
        breach(format_args!("a resource map has an overflowing chunk count; it is refused"));
        return Handed::Malformed;
    };
    let size = |i: usize| unsafe { chunk(map, i).add(2).read_unaligned() };
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        let s = size(i);
        if s < BIG {
            let rounded = ((s + 4095) & !4095) as u32;
            let Some(next) = slots.checked_add(rounded) else {
                breach(format_args!("a resource map's small-page estimate overflows; it is refused"));
                return Handed::Malformed;
            };
            slots = next;
        } else {
            let Some(rounded) = round64k_checked(s) else {
                breach(format_args!("a resource map chunk size overflows; it is refused"));
                return Handed::Malformed;
            };
            let Some(next) = blocks.checked_add(rounded) else {
                breach(format_args!("a resource map's block estimate overflows; it is refused"));
                return Handed::Malformed;
            };
            blocks = next;
        }
    }
    let Some(slots_rounded) = slots.checked_add(0xFFFF) else {
        breach(format_args!("a resource map's small-page estimate overflows; it is refused"));
        return Handed::Malformed;
    };
    let Some(total) = blocks.checked_add(u64::from(slots_rounded & 0xFFFF_0000)) else {
        breach(format_args!("a resource map's total estimate overflows; it is refused"));
        return Handed::Malformed;
    };
    t.settle();
    let before = t.loans();
    let over = !allows_handout(t.used(), total, total, t.budget(), NATIVE_BUDGET.load(Relaxed));
    let fits = if !over {
        true
    } else if LOWERED.load(Relaxed) == 0 {
        t.used().checked_add(total).is_some_and(|need| t.elastic(need - t.budget()))
    } else {
        t.lend(total)
    };
    if !fits {
        t.starve();
        refuse(REFUSED_BUDGET, total);
        return Handed::RefusedBudget;
    }
    let mut g = state();
    let Some(st) = g.as_mut() else {
        t.unlend(before);
        breach(format_args!("a resource map's hand-out before the arena was opened; it is refused"));
        return Handed::NoArena;
    };
    let mut done = 0;
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        let at = if s < BIG {
            st.slots(t, slots_for(s), gpu, blocks)
        } else {
            st.block(round64k(s), if gpu { Kind::Gpu } else { Kind::Cpu })
        };
        let Some(at) = at else { break };
        unsafe { chunk(map, i).add(1).write_unaligned(at as u64) };
        done += 1;
    }
    if done < count {
        let refusal_kind = RefusalKind::for_failed_chunk(size(done), done >= virtuals);
        let used_before = t.used();
        let mut freed_slots = FreedSlots::default();
        for i in (0..done).rev() {
            let s = size(i);
            let at = unsafe { chunk(map, i).add(1).read_unaligned() } as usize;
            if s < BIG {
                freed_slots.merge(st.unslot(t, at, slots_for(s), "a refused map's hand-out back"));
            } else {
                let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
                let _ = st.unblock(at, round64k(s), kind, "a refused map's hand-out back");
            }
        }
        let freed_budget = t.used() < used_before;
        t.unlend(before);
        add(REFUSED_MAPS, 1);
        return Handed::RefusedChunks { kind: refusal_kind, freed_budget, freed_slots };
    }
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        if s >= BIG {
            t.set_used(t.used().saturating_add(round64k(s)));
            add(if gpu { BLOCKS_GPU } else { BLOCKS_CPU }, 1);
        } else {
            add(if gpu { SLOTS_GPU } else { SLOTS_CPU }, 1);
        }
    }
    t.peak();
    unsafe { map.add(8).cast::<u64>().write_unaligned(map.add(24).cast::<u64>().read_unaligned()) };
    Handed::Done
}

fn slots_for(size: u64) -> u32 {
    size.checked_add(4095)
        .map_or(16, |rounded| (rounded >> 12).clamp(1, 16) as u32)
}

pub unsafe fn free_map(map: *mut u8) {
    if crate::releases::on() {
        let bytes: u64 = unsafe {
            (0..usize::from(map.read()) + usize::from(map.add(1).read())).map(|i| chunk(map, i).add(2).read_unaligned()).sum()
        };
        if bytes >= crate::releases::LEAST {
            crate::releases::note(bytes);
        }
    }
    let t = Locked::take();
    let (mut virtuals, physicals, kept) =
        unsafe { (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned()) };
    let field = |i: usize, f: usize| unsafe { chunk(map, i).add(f).read_unaligned() };
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's release before the arena was opened; nothing is given back"));
        return;
    };
    let used_before = t.used();
    let mut freed_slots = FreedSlots::default();
    let first_physical = virtuals;
    if kept != 0 && virtuals != 0 {
        let i = virtuals - 1;
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        freed_slots.merge(trim(st, &t, at, size, kept));
        virtuals -= 1;
    } else if kept != 0 {
        breach(format_args!("a map with a page count and no virtual chunk; the count is not read"));
    }
    if kept != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the \
             first to one before the last, as here"
        ));
    }
    for i in 0..virtuals + physicals {
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        let gpu = i >= first_physical;
        if size < BIG {
            freed_slots.merge(st.unslot(&t, at, slots_for(size), "a map's small chunk"));
            add(if gpu { FREED_SLOTS_GPU } else { FREED_SLOTS_CPU }, 1);
            continue;
        }
        let bytes = round64k(size);
        if st.unblock(at, bytes, if gpu { Kind::Gpu } else { Kind::Cpu }, "a map's chunk").is_none() {
            continue;
        }
        t.set_used(t.used().saturating_sub(bytes));
        add(if gpu { FREED_GPU } else { FREED_CPU }, 1);
        if gpu {
            crate::texevents::unmapped(at, bytes as usize);
        }
    }
    let freed_budget = t.used() < used_before;
    t.settle();
    drop(g);
    drop(t);
    notify_freed(freed_budget, freed_slots);
}

fn trim(st: &mut State, t: &Locked, at: usize, size: u64, kept: u16) -> FreedSlots {
    add(TRIMS, 1);
    let keep = (u64::from(kept) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
    let gone = (size.wrapping_add(4095) & !0xFFFF).wrapping_sub(keep);
    if size >= BIG {
        let Some(page) = st.page_of(at).filter(|&p| st.address(p) == at) else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return FreedSlots::default();
        };
        let Some(b) = st.blocks.get(&page).copied() else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return FreedSlots::default();
        };
        if b.order != 0 || gone != 0 {
            breach(format_args!(
                "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; the \
                 chunk is kept whole",
                1u32 << b.order
            ));
            return FreedSlots::default();
        }
        if kept & 0xF != 0 {
            return st.unslot(t, at + (usize::from(kept) << 12), 16 - u32::from(kept & 0xF), "a trim");
        }
        return FreedSlots::default();
    }
    if gone != 0 {
        breach(format_args!(
            "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would mishandle; \
             its slots past those go back"
        ));
    }
    let n = slots_for(size);
    if u32::from(kept) < n {
        return st.unslot(t, at + (usize::from(kept) << 12), n - u32::from(kept), "a trim of a small chunk");
    }
    FreedSlots::default()
}

fn breach(what: std::fmt::Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!("streamed memory: {what} (an invariant of the allocator broken; {} so far)", n + 1);
    } else if n == SAID {
        tracing::error!("streamed memory: further broken invariants are counted in the report only");
    }
}

const BLOCKS_CPU: usize = 0;
const BLOCKS_GPU: usize = 1;
const SLOTS_CPU: usize = 2;
const SLOTS_GPU: usize = 3;
const FREED_CPU: usize = 5;
const FREED_GPU: usize = 6;
const FREED_SLOTS_CPU: usize = 7;
const FREED_SLOTS_GPU: usize = 8;
const SMALL_PAGES: usize = 10;
const SMALL_EMPTIED: usize = 11;
const MADE_SMALL: usize = 12;
const TRIMS: usize = 13;
const REFUSED_BUDGET: usize = 14;
const REFUSED_MAPS: usize = 15;
const REFUSED_ROOM: usize = 16;
const RESTED: usize = 21;
const COMMITS: usize = 22;
const DECOMMITS: usize = 23;
const SYSTEM_NS: usize = 24;
const IN_FLIGHT_ASKS: usize = 25;
const IN_FLIGHT_NS: usize = 26;
const REFUSED_BUDGET_BYTES: usize = 27;
const REFUSED_ROOM_BYTES: usize = 28;
const COUNTS: usize = 29;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
static COMMITTED: AtomicU64 = AtomicU64::new(0);
static CHURN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn churn() -> [u64; 3] {
    [CHURN[0].load(Relaxed), CHURN[1].load(Relaxed), COMMITTED.load(Relaxed)]
}

fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
}

fn refuse(i: usize, bytes: u64) {
    add(i, 1);
    REFUSED_TOTAL.fetch_add(1, Relaxed);
    add(if i == REFUSED_BUDGET { REFUSED_BUDGET_BYTES } else { REFUSED_ROOM_BYTES }, bytes);
}

static REFUSED_TOTAL: AtomicU64 = AtomicU64::new(0);

pub(crate) fn pressure_sample() -> Option<(u64, u64, u64)> {
    if ARENA[1].load(Relaxed) == 0 {
        return None;
    }
    let (used, budget) = title_use();
    Some((REFUSED_TOTAL.load(Relaxed), used, budget))
}

const REFUSALS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Refused {
    budget: u64,
    budget_bytes: u64,
    room: u64,
    room_bytes: u64,
}

struct Refusals {
    said: Option<std::time::Instant>,
    sum: Refused,
}

impl Refusals {
    const fn new() -> Self {
        Self {
            said: None,
            sum: Refused { budget: 0, budget_bytes: 0, room: 0, room_bytes: 0 },
        }
    }

    fn note(
        &mut self,
        now: std::time::Instant,
        r: Refused,
    ) -> Option<(Refused, Option<std::time::Duration>)> {
        let sum = &mut self.sum;
        sum.budget = sum.budget.saturating_add(r.budget);
        sum.budget_bytes = sum.budget_bytes.saturating_add(r.budget_bytes);
        sum.room = sum.room.saturating_add(r.room);
        sum.room_bytes = sum.room_bytes.saturating_add(r.room_bytes);
        if sum.budget == 0 && sum.room == 0 {
            return None;
        }
        let since = self.said.map(|s| now.saturating_duration_since(s));
        if since.is_some_and(|d| d < REFUSALS_EVERY) {
            return None;
        }
        self.said = Some(now);
        Some((std::mem::take(&mut self.sum), since))
    }

    fn held(&self) -> bool {
        self.sum != Refused::default()
    }
}

fn must_note(r: Refused, held: bool) -> bool {
    held || r != Refused::default()
}

fn refusals_line(
    r: Refused,
    since: Option<std::time::Duration>,
    used: u64,
    budget: u64,
    from: &str,
) -> String {
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let since = since.map_or_else(
        || "since the start".to_owned(),
        |d| format!("in the last {} s", d.as_secs()),
    );
    let refusals = if r.budget == 1 { "refusal" } else { "refusals" };
    format!(
        "streamed memory: {} {refusals} of {:.1} MB in all for the title's budget and {} of {:.1} MB \
         for room in the arena {since} (in use {:.1} MB of a {:.1} MB budget, {from}); while \
         refused, the title may show lower-detail or missing streamed models and textures",
        r.budget,
        mb(r.budget_bytes),
        r.room,
        mb(r.room_bytes),
        mb(used),
        mb(budget),
    )
}

const STARVED_REFUSALS: u64 = 10_000;

fn starved_by_asked_budget(r: Refused, from: u8) -> bool {
    from == BUDGET_ASKED && r.budget >= STARVED_REFUSALS
}

fn starved_line(r: Refused, since: Option<std::time::Duration>, budget: u64) -> String {
    let since = since.map_or_else(
        || "since the start".to_owned(),
        |d| format!("in the last {} s", d.as_secs()),
    );
    format!(
        "streamed memory: the title's budget of {} MB was asked for at launch, and {} streamed loads were \
         refused for it {since}; the title asks for them again, so streamed models and textures stay \
         lower-detail or missing. If the card has the memory, raise the Streaming budget (stream_budget \
         in the settings menu, or --stream-budget) or leave it at default",
        budget >> 20,
        r.budget,
    )
}

static STARVED_SAID: AtomicBool = AtomicBool::new(false);

static REFUSALS: Mutex<Refusals> = Mutex::new(Refusals::new());
static REFUSALS_HELD: AtomicBool = AtomicBool::new(false);

fn title_use() -> (u64, u64) {
    let t = title();
    unsafe {
        (
            (t.used as *const u64).read_volatile(),
            (t.budget as *const u64).read_volatile(),
        )
    }
}

pub(crate) fn line(frames: f64) {
    if ARENA[1].load(Relaxed) == 0 {
        return;
    }
    let n: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let c: [f64; COUNTS] = n.map(|n| n as f64 / frames);
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let refused = Refused {
        budget: n[REFUSED_BUDGET],
        budget_bytes: n[REFUSED_BUDGET_BYTES],
        room: n[REFUSED_ROOM],
        room_bytes: n[REFUSED_ROOM_BYTES],
    };
    let said = if must_note(refused, REFUSALS_HELD.load(Relaxed)) {
        let mut r = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
        let said = r.note(std::time::Instant::now(), refused);
        REFUSALS_HELD.store(r.held(), Relaxed);
        said
    } else {
        None
    };
    if let Some((r, since)) = said {
        let (used, budget) = title_use();
        let from = BUDGET_FROM.load(Relaxed);
        let words = budget_from(from);
        tracing::info!("{}", refusals_line(r, since, used, budget, words));
        if starved_by_asked_budget(r, from) && !STARVED_SAID.swap(true, Relaxed) {
            tracing::warn!("{}", starved_line(r, since, budget));
        }
    }
    if !tracing::enabled!(tracing::Level::DEBUG) { return; }
    let (counted, resting) = state().as_ref().map_or((0, 0), |s| (s.counted, s.resting.len()));
    let (used, budget) = title_use();
    let (textures, texture_bytes, texture_pages) =
        crate::texevents::placed_in(ARENA[0].load(Relaxed) as u64, ARENA[1].load(Relaxed) as u64);
    tracing::debug!(
        "streamed memory per frame (the layer's allocator): handed out {:.1} CPU blocks, {:.1} GPU blocks, {:.1} CPU \
         slot runs, {:.1} GPU slot runs ({:.1} new small pages); given back {:.1} CPU blocks, {:.1} GPU blocks, \
         {:.1} CPU slot runs, {:.1} GPU slot runs ({:.1} small pages emptied, {:.2} trims, {:.2} blocks made small \
         pages); refused {:.2} for the budget, {:.2} maps undone, {:.2} for room in the arena; blocks given back \
         under a read {:.2} (resting now {}); now in use {:.1} MB by its count, {:.1} MB by the title's \
         (g_mem_stream_pool_used, budget {:.1} MB), arena committed {:.1} MB ({:.1} commits and {:.1} decommits a \
         frame, {:.3} ms in them); {:.1} asks whether a storage read writes a block, {:.3} ms in them; \
         textures placed in it now {} of \
         {:.1} MB, {:.1} MB of that on pages that hold nothing else; loaded textures' pages given up to the system \
         since the start {:.1} MB; broken invariants since the start {}",
        c[BLOCKS_CPU],
        c[BLOCKS_GPU],
        c[SLOTS_CPU],
        c[SLOTS_GPU],
        c[SMALL_PAGES],
        c[FREED_CPU],
        c[FREED_GPU],
        c[FREED_SLOTS_CPU],
        c[FREED_SLOTS_GPU],
        c[SMALL_EMPTIED],
        c[TRIMS],
        c[MADE_SMALL],
        c[REFUSED_BUDGET],
        c[REFUSED_MAPS],
        c[REFUSED_ROOM],
        c[RESTED],
        resting,
        mb(counted),
        mb(used),
        mb(budget),
        mb(COMMITTED.load(Relaxed)),
        c[COMMITS],
        c[DECOMMITS],
        c[SYSTEM_NS] / 1e6,
        c[IN_FLIGHT_ASKS],
        c[IN_FLIGHT_NS] / 1e6,
        textures,
        mb(texture_bytes),
        mb(texture_pages),
        mb(crate::mips::given_up_bytes()),
        BREACHES.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn category_budgets_keep_the_titles_when_asked() {
        const MIB: u64 = 1 << 20;
        let (own, asked) = (3977 * MIB, 2000 * MIB);
        for c in [1029 * MIB, 96 * MIB, 16 * MIB, 8 * MIB, MIB, 0] {
            assert_eq!(category_budget(c, asked, own, true, false), c);
        }
        assert_eq!(category_budget(4000 * MIB, asked, own, true, false), asked);
        assert_eq!(category_budget(MIB, asked, own, false, false), MIB);
        assert_eq!(category_budget(16 * MIB, asked, own, false, false), 16 * MIB);
        assert_eq!(category_budget(16 * MIB, asked, own, false, false) & 0xFFFF, 0);
        assert_eq!(
            category_budget(32 * MIB, asked, own, false, false),
            ((u128::from(32 * MIB) * u128::from(asked) / u128::from(own)) as u64) & !0xFFFF
        );
    }

    #[test]
    fn small_stream_categories_are_kept_and_large_ones_scale_when_the_pool_is_lowered() {
        const MIB: u64 = 1 << 20;
        let asked = 1024 * MIB;
        let own = 4096 * MIB;
        assert_eq!(lowered_category_budget(4 * MIB, asked, own), 4 * MIB);
        assert_eq!(lowered_category_budget(16 * MIB, asked, own), 16 * MIB);
        assert_eq!(lowered_category_budget(17 * MIB, asked, own), 4 * MIB + (256 << 10));
        assert_eq!(lowered_category_budget(1024 * MIB, asked, own), 256 * MIB);
        assert_eq!(lowered_category_budget(4 * MIB, 2 * MIB, own), 2 * MIB);
        assert_eq!(lowered_category_budget(16 * MIB + 0xFFFF, 1, own), 0);
    }

    #[test]
    fn auto_stream_budget_only_lowers_small_cards_without_an_asked_budget() {
        const MIB: u64 = 1 << 20;
        assert_eq!(auto_stream_budget(2000 * MIB, 8 << 30, 8 << 30, false, false), 2000 * MIB);
        assert_eq!(auto_stream_budget(2000 * MIB, 16 << 30, 16 << 30, false, false), 2000 * MIB);
        assert_eq!(auto_stream_budget(0, 8 << 30, 8 << 30, false, false), ((8 << 30) / 25 * 12) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, 6 << 30, 6 << 30, false, false), ((6 << 30) / 3) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, 6 << 30, 8 << 30, false, false), ((6 << 30) / 25 * 12) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, 8 << 30, 16 << 30, false, false), 0);
        assert_eq!(auto_stream_budget(0, 4 << 30, 16 << 30, false, false), 0);
        assert_eq!(auto_stream_budget(0, 10 << 30, 10 << 30, false, false), 0);
        assert_eq!(auto_stream_budget(0, 16 << 30, 16 << 30, false, false), 0);
        assert_eq!(auto_stream_budget(0, 0, 0, false, false), 0);
        assert_eq!(auto_stream_budget(0, 8 << 30, 0, false, false), 0);
        assert_eq!(auto_stream_budget(0, 0, 6 << 30, false, false), 0);
        assert_eq!(auto_stream_budget(0, 0, 8 << 30, false, false), 0);
        assert_eq!(auto_stream_budget(0, 0, 6 << 30, true, false), 0);
        assert_eq!(auto_stream_budget(0, 0, 8 << 30, true, false), 0);
        assert_eq!(auto_stream_budget(0, 8 << 30, 8 << 30, true, false), ((8 << 30) / 5 * 2) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, 6 << 30, 6 << 30, true, false), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(0, 5186 << 20, 6 << 30, true, false), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(0, 5186 << 20, 6 << 30, false, false), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(0, 4 << 30, 4 << 30, false, false), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(1000 * MIB, 6 << 30, 6 << 30, true, false), 1000 * MIB);
        assert_eq!(auto_stream_budget(2000 * MIB, 8 << 30, 8 << 30, true, false), 2000 * MIB);
        assert_eq!(auto_stream_budget(0, 16 << 30, 16 << 30, true, false), 0);
    }

    #[test]
    fn an_asked_card_budget_makes_a_large_card_stream_as_a_small_one() {
        assert_eq!(card_class_bytes(16 << 30, None), 16 << 30);
        assert_eq!(auto_stream_budget(0, 8 << 30, card_class_bytes(16 << 30, None), false, false), 0);
        let class = card_class_bytes(16 << 30, Some(8 << 30));
        assert_eq!(class, 8 << 30);
        assert_eq!(auto_stream_budget(0, 8 << 30, class, false, false), ((8 << 30) / 25 * 12) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, 8 << 30, class, true, false), ((8 << 30) / 5 * 2) & !0xFFFF);
        let class = card_class_bytes(16 << 30, Some(4 << 30));
        assert_eq!(class, 4 << 30);
        assert_eq!(auto_stream_budget(0, 4 << 30, class, false, false), AUTO_FLOOR);
        assert_eq!(card_class_bytes(16 << 30, Some(24 << 30)), 16 << 30);
        assert_eq!(card_class_bytes(8 << 30, Some(16 << 30)), 8 << 30);
        assert_eq!(card_class_bytes(8 << 30, None), 8 << 30);
    }

    #[test]
    fn auto_stream_budget_12gb_extension_is_opt_in_and_keeps_the_floor() {
        const MIB: u64 = 1 << 20;
        let (physical, process) = (12242 * MIB, 11474 * MIB);
        assert_eq!(auto_stream_budget(0, process, physical, false, false), 0);
        assert_eq!(auto_stream_budget(0, process, physical, false, true), (process / 4) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, process, physical, true, true), (process / 5) & !0xFFFF);
        assert_eq!(
            auto_stream_budget(0, process, physical, false, true) >> 20,
            2868,
            "near the 3000 MB the setup guide recommends for 12 GB Series X"
        );
        assert_eq!(auto_stream_budget(0, 9 << 30, 10 << 30, false, false), 0);
        assert_eq!(auto_stream_budget(0, 9 << 30, 10 << 30, false, true), ((9 << 30) / 4) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, 15 << 30, 16 << 30, false, true), 0);
        assert_eq!(auto_stream_budget(0, 15 << 30, 16 << 30, true, true), 0);
        assert_eq!(auto_stream_budget(0, 4 << 30, 10 << 30, true, true), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(0, 4 << 30, 10 << 30, false, true), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(2000 * MIB, process, physical, false, true), 2000 * MIB);
        assert_eq!(
            auto_stream_budget(0, 8 << 30, 8 << 30, false, true),
            auto_stream_budget(0, 8 << 30, 8 << 30, false, false)
        );
        assert_eq!(
            auto_stream_budget(0, 6 << 30, 6 << 30, true, true),
            auto_stream_budget(0, 6 << 30, 6 << 30, true, false)
        );
    }

    #[test]
    fn stream_floor_overrides_only_the_automatic_floor_with_caps() {
        const MIB: u64 = 1 << 20;
        assert_eq!(stream_floor(None), None);
        assert_eq!(stream_floor(Some("")), None);
        assert_eq!(stream_floor(Some(" 2400 ")), Some(2400 * MIB));
        for bad in ["0", "2400mb", "-1", "1048577"] {
            assert_eq!(stream_floor(Some(bad)), None, "{bad}");
        }
        assert_eq!(
            auto_stream_budget_with(1500 * MIB, 6 << 30, 6 << 30, false, false, Some(2400 * MIB)),
            1500 * MIB
        );
        assert_eq!(auto_stream_budget_with(0, 5226 * MIB, 6 << 30, true, false, Some(2400 * MIB)), 2400 * MIB);
        assert_eq!(auto_stream_budget_with(0, 5226 * MIB, 6 << 30, true, false, None), 2048 * MIB);
        assert_eq!(
            auto_stream_budget_with(0, 1800 * MIB, 2048 * MIB, false, false, Some(2400 * MIB)),
            900 * MIB
        );
        assert_eq!(
            auto_stream_budget_with(0, 8 << 30, 512 * MIB, true, false, Some(2400 * MIB)),
            2400 * MIB
        );
        assert_eq!(auto_stream_budget_with(0, 0, 6 << 30, true, false, Some(2400 * MIB)), 2400 * MIB);
        assert_eq!(auto_stream_budget_with(0, 0, 6 << 30, true, false, None), 0);
    }

    #[test]
    fn stream_budget_floor_refuses_only_an_asked_budget_below_the_titles_own() {
        const MIB: u64 = 1 << 20;
        assert!(!refuses_asked_below_own(BUDGET_ASKED, 2500 * MIB, 4096 * MIB, false));
        assert!(refuses_asked_below_own(BUDGET_ASKED, 2500 * MIB, 4096 * MIB, true));
        assert!(!refuses_asked_below_own(BUDGET_ASKED, 4096 * MIB, 4096 * MIB, true));
        assert!(!refuses_asked_below_own(BUDGET_ASKED, 5000 * MIB, 4096 * MIB, true));
        assert!(!refuses_asked_below_own(BUDGET_AUTO, 2000 * MIB, 4096 * MIB, true));
        assert!(!refuses_asked_below_own(BUDGET_ASKED, 2500 * MIB, 0, true));
        assert!(!refuses_asked_below_own(BUDGET_TITLES, 2500 * MIB, 4096 * MIB, true));
    }

    fn figures(system: u64, budget: u64) -> Option<crate::cardmem::Figures> {
        Some(crate::cardmem::Figures { system, budget, used: 0, small: false })
    }

    #[test]
    fn uma_auto_budget_uses_the_wddm_local_budget_not_the_dedicated_carveout() {
        const MIB: u64 = 1 << 20;
        let laptop = figures(8 << 30, 8 << 30);
        let dedicated = 512 * MIB;
        assert_eq!(auto_stream_budget(0, 8 << 30, dedicated, false, false), AUTO_FLOOR);
        let uma = auto_stream_budget_for_adapter(laptop, dedicated, Some(true), false);
        assert_eq!(uma, ((8 << 30) / 25 * 12) & !0xFFFF);
        assert!(uma > AUTO_FLOOR);
        assert_eq!(
            auto_stream_budget_for_adapter(laptop, dedicated, Some(true), true),
            ((8 << 30) / 5 * 2) & !0xFFFF
        );
        assert_eq!(
            auto_stream_budget_for_adapter(figures(6 << 30, 6 << 30), 128 * MIB, Some(true), false),
            ((6 << 30) / 3) & !0xFFFF
        );
        assert_eq!(auto_stream_budget_for_adapter(figures(12 << 30, 12 << 30), dedicated, Some(true), false), 0);
        assert_eq!(
            auto_stream_budget_for_adapter(figures(12 << 30, 12 << 30), 128 * MIB, Some(true), true),
            0
        );
        assert_eq!(
            auto_stream_budget_for_adapter(figures(9 << 30, 6 << 30), dedicated, Some(true), false),
            ((6 << 30) / 25 * 12) & !0xFFFF
        );
        assert_eq!(
            auto_stream_budget_for_adapter(figures(8 << 30, 3 << 30), dedicated, Some(true), false),
            AUTO_FLOOR
        );
        assert_eq!(
            auto_stream_budget_for_adapter(figures(8 << 30, 1500 * MIB), dedicated, Some(true), false),
            AUTO_FLOOR
        );
    }

    #[test]
    fn uma_auto_budget_floors_zero_or_sub_page_shares_and_keeps_unknown_alone() {
        const MIB: u64 = 1 << 20;
        for budget in [0, 1, 196_607, 196_608] {
            assert_eq!(
                auto_stream_budget_for_adapter(figures(8 << 30, budget), 512 * MIB, Some(true), false),
                AUTO_FLOOR,
                "budget = {budget}"
            );
        }
        assert_eq!(auto_stream_budget_for_adapter(None, 8 << 30, Some(true), false), 0);
        assert_eq!(auto_stream_budget_for_adapter(None, 8 << 30, Some(false), false), 0);
        assert_eq!(auto_stream_budget_for_adapter(figures(8 << 30, 4 << 30), 8 << 30, None, false), 0);
        let discrete = |dedicated, budget| {
            auto_stream_budget_for_adapter(figures(9 << 30, budget), dedicated, Some(false), false)
        };
        for budget in [0, 1, 24] {
            assert_eq!(discrete(8 << 30, budget), 0, "budget = {budget}");
        }
        assert_eq!(discrete(8 << 30, 196_607), AUTO_FLOOR);
        assert_eq!(discrete(8 << 30, 196_608), AUTO_FLOOR);
        assert_eq!(discrete(0, 8 << 30), 0);
        assert_eq!(discrete(10 << 30, 8 << 30), 0);
        assert_eq!(discrete(16 << 30, 4 << 30), 0);
        assert_eq!(discrete(8 << 30, 9 << 30), ((8 << 30) / 25 * 12) & !0xFFFF);
        assert_eq!(discrete(6 << 30, 5226 << 20), AUTO_FLOOR);
        assert_eq!(AUTO_FLOOR & 0xFFFF, 0);
    }

    #[test]
    fn stream_floor_clamp_keeps_the_automatic_budget_within_the_live_budget() {
        const MIB: u64 = 1 << 20;
        for (process, physical, frame_gen, expected) in [
            (6u64 << 30, 6u64 << 30, true, AUTO_FLOOR),
            (5186u64 << 20, 6u64 << 30, true, AUTO_FLOOR),
            (8u64 << 30, 8u64 << 30, false, ((8u64 << 30) / 25 * 12) & !0xFFFF),
            (4u64 << 30, 4u64 << 30, false, AUTO_FLOOR),
        ] {
            assert_eq!(auto_stream_budget_in(0, process, physical, frame_gen, true), expected);
        }
        for (process, physical, frame_gen) in [
            (1u64 << 30, 6u64 << 30, false),
            (1u64 << 30, 6u64 << 30, true),
            (1u64 << 30, 1u64 << 30, false),
            (1536u64 << 20, 1u64 << 30, true),
            (512u64 << 20, 2u64 << 30, false),
            (2u64 << 30, 2u64 << 30, true),
        ] {
            let got = auto_stream_budget_in(0, process, physical, frame_gen, true);
            let limit = process.min(physical) & !0xFFFF;
            assert!(got <= limit / 2, "process {process:#x} physical {physical:#x}: {got:#x} > half of {limit:#x}");
            assert_eq!(got, (limit / 2) & !0xFFFF);
        }
        assert_eq!(auto_stream_budget_in(0, 1 << 30, 1 << 30, false, false), AUTO_FLOOR);
        assert_eq!(auto_stream_budget_in(2000 * MIB, 1 << 30, 1 << 30, false, true), 2000 * MIB);
    }

    #[test]
    fn a_lower_floor_lets_a_four_gb_card_keep_its_third() {
        const MIB: u64 = 1 << 20;
        let fourth = 4 << 30;
        let third = (fourth / 3) & !0xFFFF;
        let with_floor = |asked: u64, physical: u64, floor: u64| {
            auto_stream_budget_full(asked, physical, physical, false, false, Some(floor), false)
        };
        assert_eq!(with_floor(0, fourth, AUTO_FLOOR), 2048 * MIB);
        assert_eq!(with_floor(0, fourth, 1536 * MIB), 1536 * MIB);
        assert_eq!(with_floor(0, fourth, 1024 * MIB), third);
        assert_eq!(with_floor(0, 8 << 30, 1024 * MIB), ((8 << 30) / 25 * 12) & !0xFFFF);
        assert_eq!(with_floor(1000 * MIB, fourth, 1024 * MIB), 1000 * MIB);
    }

    #[test]
    fn host_ram_stream_cap_bounds_eight_and_twelve_gib_hosts_only() {
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        assert_eq!(host_stream_cap(Some(8 * GIB)), Some(2048 * MIB));
        assert_eq!(host_stream_cap(Some(7 * GIB + (GIB / 2))), Some(2048 * MIB));
        assert_eq!(host_stream_cap(Some(12 * GIB - 1)), Some(((12 * GIB - 1) / 4) & !0xFFFF));
        assert_eq!(host_stream_cap(Some(12 * GIB)), None);
        assert_eq!(host_stream_cap(Some(16 * GIB)), None);
        assert_eq!(host_stream_cap(None), None);
        assert_eq!(host_stream_cap(Some(0)), None);

        assert_eq!(auto_stream_budget_bounded(2500 * MIB, 8 * GIB, 8 * GIB, false, Some(2048 * MIB)), 2500 * MIB);
        assert_eq!(auto_stream_budget_bounded(0, 12 * GIB, 12 * GIB, false, Some(2048 * MIB)), 2048 * MIB);
        let card8 = auto_stream_budget(0, 8 * GIB, 8 * GIB, false, false);
        assert_eq!(card8, ((8 * GIB) / 25 * 12) & !0xFFFF);
        assert_eq!(auto_stream_budget_bounded(0, 8 * GIB, 8 * GIB, false, Some(2048 * MIB)), 2048 * MIB);
        let host12 = host_stream_cap(Some(12 * GIB - 1)).unwrap();
        let card6_fg = auto_stream_budget(0, 6 * GIB, 6 * GIB, true, false);
        assert_eq!(card6_fg, AUTO_FLOOR);
        assert_eq!(auto_stream_budget_bounded(0, 6 * GIB, 6 * GIB, true, Some(host12)), AUTO_FLOOR);
        assert_eq!(auto_stream_budget_bounded(0, 16 * GIB, 16 * GIB, false, None), 0);
        assert_eq!(
            auto_stream_budget_bounded(0, 6 * GIB, 6 * GIB, true, None),
            auto_stream_budget(0, 6 * GIB, 6 * GIB, true, false)
        );
    }

    fn refused(budget: u64, budget_bytes: u64, room: u64, room_bytes: u64) -> Refused {
        Refused { budget, budget_bytes, room, room_bytes }
    }

    #[test]
    fn settling_resting_entries_reuses_capacity_while_reads_remain_in_flight() {
        let mut resting = Vec::with_capacity(8);
        resting.extend([(1u32, 0usize, 1u32), (2, 0, 1), (3, 0, 1), (4, 0, 1)]);
        let capacity = resting.capacity();
        let mut released = [0u32; 2];
        let mut released_count = 0;

        settle_resting(
            &mut resting,
            |page, _| page % 2 == 0,
            |page, _, _| {
                released[released_count] = page;
                released_count += 1;
            },
        );

        released.sort_unstable();
        assert_eq!(released, [1, 3]);
        assert_eq!(resting.len(), 2);
        assert!(resting.iter().all(|(page, _, _)| page % 2 == 0));
        assert_eq!(resting.capacity(), capacity);

        for _ in 0..32 {
            settle_resting(
                &mut resting,
                |_, _| true,
                |_, _, _| panic!("in-flight entries must remain"),
            );
            assert_eq!(resting.capacity(), capacity);
        }
    }

    #[test]
    fn refusals_quiet_until_a_hand_out_is_refused() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert_eq!(r.note(t0, Refused::default()), None);
        assert_eq!(r.note(t0 + Duration::from_secs(600), Refused::default()), None);
    }

    #[test]
    fn first_refusal_said_at_once_then_at_most_once_a_period() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert_eq!(
            r.note(t0, refused(3, 3 << 20, 1, 64 << 10)),
            Some((refused(3, 3 << 20, 1, 64 << 10), None))
        );
        assert_eq!(
            r.note(t0 + Duration::from_secs(1), refused(5, 5 << 20, 0, 0)),
            None
        );
        assert_eq!(
            r.note(
                t0 + REFUSALS_EVERY - Duration::from_millis(1),
                refused(2, 8 << 10, 4, 4 << 20)
            ),
            None
        );
        assert_eq!(
            r.note(t0 + REFUSALS_EVERY, Refused::default()),
            Some((refused(7, (5 << 20) + (8 << 10), 4, 4 << 20), Some(REFUSALS_EVERY)))
        );
        assert_eq!(r.note(t0 + 3 * REFUSALS_EVERY, Refused::default()), None);
        assert_eq!(
            r.note(t0 + 3 * REFUSALS_EVERY, refused(0, 0, 2, 128 << 10)),
            Some((refused(0, 0, 2, 128 << 10), Some(2 * REFUSALS_EVERY)))
        );
    }

    #[test]
    fn refusals_line_says_the_bytes_refused_per_reason() {
        let line = refusals_line(
            refused(12, 48 << 20, 3, 1_258_291),
            Some(REFUSALS_EVERY),
            1998 << 20,
            2000 << 20,
            budget_from(BUDGET_AUTO),
        );
        assert_eq!(
            line,
            "streamed memory: 12 refusals of 48.0 MB in all for the title's budget and 3 of 1.2 MB \
             for room in the arena in the last 60 s (in use 1998.0 MB of a 2000.0 MB budget, \
             automatic for this card's memory); while refused, the title may show lower-detail or \
             missing streamed models and textures"
        );
        let first = refusals_line(
            refused(1, 64 << 10, 0, 0),
            None,
            0,
            0,
            budget_from(BUDGET_TITLES),
        );
        assert!(first.contains(
            "1 refusal of 0.1 MB in all for the title's budget and 0 of 0.0 MB for room in the \
             arena since the start (in use 0.0 MB of a 0.0 MB budget, the title's own)"
        ));
        assert_eq!(budget_from(BUDGET_ASKED), "asked for at launch");
    }

    #[test]
    fn only_an_asked_budget_refusing_thousands_a_period_warns() {
        let storm = refused(28_034_417, 4_842_576_000_000, 0, 0);
        assert!(starved_by_asked_budget(storm, BUDGET_ASKED));
        assert!(!starved_by_asked_budget(storm, BUDGET_AUTO));
        assert!(!starved_by_asked_budget(storm, BUDGET_TITLES));
        for (n, warns) in [(4, false), (9_999, false), (10_000, true)] {
            let r = refused(n, n << 16, 0, 0);
            assert_eq!(starved_by_asked_budget(r, BUDGET_ASKED), warns, "{n}");
        }
        let room = refused(0, 0, 1_000_000, 0);
        assert!(!starved_by_asked_budget(room, BUDGET_ASKED));

        let line = starved_line(storm, Some(Duration::from_secs(60)), 2600 << 20);
        assert!(line.contains("2600 MB"), "{line}");
        assert!(line.contains("28034417 streamed loads"), "{line}");
        assert!(line.contains("in the last 60 s"), "{line}");
        assert!(line.contains("stream_budget"), "{line}");
        assert!(line.contains("--stream-budget"), "{line}");
    }

    #[test]
    fn the_lock_is_taken_only_with_refusals_new_or_held() {
        assert!(!must_note(Refused::default(), false));
        assert!(must_note(Refused::default(), true));
        assert!(must_note(refused(0, 0, 1, 0), false));
        assert!(must_note(refused(0, 64 << 10, 0, 0), false));
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert!(!r.held());
        assert!(r.note(t0, refused(1, 1, 0, 0)).is_some());
        assert!(!r.held());
        assert_eq!(r.note(t0, refused(0, 0, 1, 1)), None);
        assert!(r.held());
        assert!(r.note(t0 + REFUSALS_EVERY, Refused::default()).is_some());
        assert!(!r.held());
    }

    #[test]
    fn refusal_sums_saturate() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert!(r.note(t0, refused(1, 1, 0, 0)).is_some());
        assert_eq!(r.note(t0, refused(1, u64::MAX, 0, 0)), None);
        assert_eq!(
            r.note(t0 + REFUSALS_EVERY, Refused::default()),
            Some((refused(1, u64::MAX, 0, 0), Some(REFUSALS_EVERY)))
        );
    }

    static TEST_SERIAL: Mutex<()> = Mutex::new(());
    static TEST_TITLE_LOCK: AtomicBool = AtomicBool::new(false);
    static TEST_USED: AtomicU64 = AtomicU64::new(0);
    static TEST_BUDGET: AtomicU64 = AtomicU64::new(0);
    static TEST_STARVED: AtomicU8 = AtomicU8::new(0);
    static TEST_PEAK: AtomicU64 = AtomicU64::new(0);
    static TEST_CATEGORIES: [AtomicU64; CATEGORIES] = [const { AtomicU64::new(0) }; CATEGORIES];
    static TEST_PAUSE: AtomicU8 = AtomicU8::new(0);

    extern "system" fn test_lock(addr: usize) {
        let flag = unsafe { &*(addr as *const AtomicBool) };
        while flag.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            std::hint::spin_loop();
        }
    }

    extern "system" fn test_unlock(addr: usize) {
        let flag = unsafe { &*(addr as *const AtomicBool) };
        flag.store(false, Ordering::Release);
    }

    struct TestArena {
        base: usize,
    }

    impl TestArena {
        fn open(pages: usize, budget: u64) -> Self {
            use windows_sys::Win32::System::Memory::{MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc};
            TEST_TITLE_LOCK.store(false, Ordering::Release);
            TEST_USED.store(0, Relaxed);
            TEST_BUDGET.store(budget, Relaxed);
            TEST_STARVED.store(0, Relaxed);
            TEST_PEAK.store(0, Relaxed);
            TEST_PAUSE.store(0, Relaxed);
            TEST_USED.store(0, Relaxed);
            OWN.store(0, Relaxed);
            LOWERED.store(0, Relaxed);
            RELIEF_GOAL.store(0, Relaxed);
            RELIEF_WRITTEN.store(0, Relaxed);
            LOAD_NOW.store(0, Relaxed);
            RAISED_LOOK.store(u64::MAX, Relaxed);
            RAISED_SINCE.store(0, Relaxed);
            ELASTIC.store(1, Relaxed);
            ROLLBACK_WAKE.store(1, Relaxed);
            CEILING.store(0, Relaxed);
            CEILING_LOOK.store(0, Relaxed);
            LOANS.store(0, Relaxed);
            PAUSE_SAID.store(0, Relaxed);
            crate::cardmem::set_room(None);
            TEST_TITLE_LOCK.store(false, Ordering::Release);
            install(
                Title {
                    lock: std::ptr::addr_of!(TEST_TITLE_LOCK) as usize,
                    lock_fn: (test_lock as extern "system" fn(usize)) as usize,
                    unlock_fn: (test_unlock as extern "system" fn(usize)) as usize,
                    used: TEST_USED.as_ptr() as usize,
                    budget: TEST_BUDGET.as_ptr() as usize,
                    starved: TEST_STARVED.as_ptr() as usize,
                    peak: TEST_PEAK.as_ptr() as usize,
                    categories: TEST_CATEGORIES[0].as_ptr() as usize,
                    pause: std::ptr::addr_of!(TEST_PAUSE) as usize,
                },
                |_, _| false,
                None,
            );
            let len = pages * PAGE;
            let ptr = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_NOACCESS) };
            assert!(!ptr.is_null(), "VirtualAlloc reserve failed");
            let base = ptr as usize;
            open(base, len);
            Self { base }
        }
    }

    impl Drop for TestArena {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            *state() = None;
            ARENA[0].store(0, Relaxed);
            ARENA[1].store(0, Relaxed);
            RESERVED.store(0, Relaxed);
            let ok = unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
            assert_ne!(ok, 0, "VirtualFree release failed");
        }
    }

    const WAIT_READY_TIMEOUT: Duration = Duration::from_secs(5);

    impl RefusalKind {
        fn waiters(self) -> &'static AtomicUsize {
            match self {
                Self::Budget => &BUDGET_FREE.waiters[0],
                Self::CpuSlots(n) => &CPU_SLOT_FREE.waiters[Self::slot_index(n)],
                Self::GpuSlots(n) => &GPU_SLOT_FREE.waiters[Self::slot_index(n)],
            }
        }

        fn wait_lock(self) -> &'static Mutex<u64> {
            match self {
                Self::Budget => &BUDGET_FREE.wait.0,
                Self::CpuSlots(_) => &CPU_SLOT_FREE.wait.0,
                Self::GpuSlots(_) => &GPU_SLOT_FREE.wait.0,
            }
        }
    }

    struct ParkedWaiter {
        kind: RefusalKind,
        handle: Option<std::thread::JoinHandle<Duration>>,
    }

    impl ParkedWaiter {
        fn join(mut self) -> Duration {
            self.handle.take().expect("waiter already joined").join().expect("waiter thread should join")
        }
    }

    impl Drop for ParkedWaiter {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                match self.kind {
                    RefusalKind::Budget => BUDGET_FREE.notify_up_to(1),
                    RefusalKind::CpuSlots(_) => CPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS),
                    RefusalKind::GpuSlots(_) => GPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS),
                }
                let _ = handle.join();
            }
        }
    }

    fn spawn_parked_waiter(kind: RefusalKind, backoff: Duration) -> ParkedWaiter {
        let waiters_before = kind.waiters().load(Ordering::SeqCst);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let handle = std::thread::spawn(move || {
            reset_refusal_spin();
            for _ in 0..REFUSAL_SPIN_THRESHOLD {
                backoff_refusal_with(kind, backoff);
            }
            let wait_start = Instant::now();
            backoff_refusal_with_hook(kind, backoff, move || {
                let _ = ready_tx.send(());
            });
            wait_start.elapsed()
        });
        let waiter = ParkedWaiter { kind, handle: Some(handle) };
        ready_rx
            .recv_timeout(WAIT_READY_TIMEOUT)
            .expect("waiter should reach condvar wait boundary before timeout");
        let _guard = kind.wait_lock().lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            kind.waiters().load(Ordering::SeqCst),
            waiters_before + 1,
            "waiter exited condvar wait before the test thread acquired the wait-boundary lock"
        );
        waiter
    }

    fn assert_all_waiters_zero() {
        assert_eq!(BUDGET_FREE.waiters[0].load(Ordering::SeqCst), 0);
        assert!(CPU_SLOT_FREE.waiters.iter().all(|w| w.load(Ordering::SeqCst) == 0));
        assert!(GPU_SLOT_FREE.waiters.iter().all(|w| w.load(Ordering::SeqCst) == 0));
    }

    fn single_virtual_map(size: u64) -> [u8; 40] {
        let mut map = [0u8; 40];
        map[0] = 1;
        map[1] = 0;
        map[32..40].copy_from_slice(&size.to_le_bytes());
        map
    }

    fn single_physical_map(size: u64) -> [u8; 40] {
        let mut map = [0u8; 40];
        map[0] = 0;
        map[1] = 1;
        map[32..40].copy_from_slice(&size.to_le_bytes());
        map
    }

    fn mixed_small_map(virtual_size: u64, physical_size: u64) -> [u8; 64] {
        let mut map = [0u8; 64];
        map[0] = 1;
        map[1] = 1;
        map[32..40].copy_from_slice(&virtual_size.to_le_bytes());
        map[56..64].copy_from_slice(&physical_size.to_le_bytes());
        map
    }

    fn map_dest(map: &[u8; 40]) -> usize {
        u64::from_le_bytes(map[24..32].try_into().expect("destination slice is 8 bytes")) as usize
    }

    #[test]
    fn refusal_backoff_skips_short_bursts_and_times_out() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_refusal_spin();

        let t0 = Instant::now();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            backoff_refusal_with(RefusalKind::Budget, Duration::from_millis(200));
        }
        assert!(t0.elapsed() < Duration::from_millis(50), "short bursts must not sleep");

        reset_refusal_spin();
        let t1 = Instant::now();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            backoff_refusal_with(RefusalKind::Budget, Duration::from_millis(200));
        }
        assert!(t1.elapsed() < Duration::from_millis(50), "reset_refusal_spin must restore burst budget");

        notify_freed(true, FreedSlots::default());
        let t2 = Instant::now();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            backoff_refusal_with(RefusalKind::Budget, Duration::from_millis(200));
        }
        assert!(t2.elapsed() < Duration::from_millis(50), "notify_freed(true, _) must restore budget burst");

        let wait_start = Instant::now();
        backoff_refusal_with(RefusalKind::Budget, Duration::from_millis(60));
        let waited = wait_start.elapsed();
        assert!(waited >= Duration::from_millis(35), "timeout path must park until backoff expires (waited {waited:?})");
        assert_all_waiters_zero();
    }

    #[test]
    fn refusal_yield_path_passes_the_threshold_without_sleeping() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_refusal_spin();
        let epoch = RefusalKind::Budget.epoch();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            assert!(!note_refusal(RefusalKind::Budget, epoch), "burst must not wait");
        }
        let t0 = Instant::now();
        for _ in 0..64 {
            if note_refusal(RefusalKind::Budget, epoch) {
                std::thread::yield_now();
            }
        }
        assert!(t0.elapsed() < Duration::from_millis(100), "the yield path must not sleep out a timer tick");
        assert!(!note_refusal(RefusalKind::Budget, epoch + 1));
        reset_refusal_spin();
    }

    #[test]
    fn refusal_backoff_wakes_promptly_at_wait_boundary() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        assert_all_waiters_zero();

        let waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_secs(5));
        notify_freed(true, FreedSlots::default());

        let waited = waiter.join();
        assert!(waited < Duration::from_secs(1), "notify_freed should wake parked waiter promptly (waited {waited:?})");
        assert_all_waiters_zero();
    }

    #[test]
    fn a_range_is_split_where_kept_pages_begin_and_end() {
        let mut kept = Kept::new();
        assert_eq!(kept.runs(0, 4), [(0, 4, false)]);
        kept.add([3, 4, 7]);
        assert_eq!(kept.runs(2, 6), [(2, 1, false), (3, 2, true), (5, 2, false), (7, 1, true)]);
        assert_eq!(kept.runs(3, 2), [(3, 2, true)]);
        assert!(kept.runs(3, 0).is_empty());
        assert_eq!(runs_of(&BTreeSet::from([3, 4, 7])), [(3, 2), (7, 1)]);
        assert!(runs_of(&BTreeSet::new()).is_empty());
    }

    #[test]
    fn low_pages_nobody_takes_stay_by_the_one_order_and_go_by_the_other() {
        let mut kept = Kept::new();
        kept.add([1, 2, 9]);
        kept.remove([1]);
        kept.add([1, 9]);
        assert_eq!(kept.some(2, First::Longest), BTreeSet::from([1, 2]));
        assert_eq!(kept.some(1, First::Highest), BTreeSet::from([9]));
        assert_eq!(kept.some(1, First::Lowest), BTreeSet::from([1]));
        assert_eq!((kept.len(), kept.by_turn.len()), (3, 3));
        let after = |first: First| {
            let mut kept = Kept::new();
            kept.add(0..4);
            for page in (10..50).step_by(2) {
                kept.add([page, page + 1]);
                let out = kept.some(kept.len().saturating_sub(4), first);
                kept.remove(out);
            }
            assert_eq!(kept.by_turn.len(), 4);
            kept.pages.keys().copied().collect::<Vec<_>>()
        };
        assert_eq!(after(First::Highest), [0, 1, 2, 3]);
        assert_eq!(after(First::Longest), [46, 47, 48, 49]);
    }

    #[test]
    fn a_kept_page_is_gone_for_every_reader_and_zero_when_handed_out() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, (8 * PAGE) as u64);
        let g = state();
        let s = g.as_ref().unwrap();
        assert!(s.commit_new(2, 1));
        let at = s.address(2);
        unsafe { std::ptr::write_bytes(at as *mut u8, 0x5a, PAGE) };
        let mut bytes = [1u8; 64];
        assert!(!gone(at, PAGE) && crate::safecopy::copy_known(at as *const u8, bytes.as_mut_ptr(), 64));
        assert_eq!(bytes, [0x5a; 64]);
        change_kept(|kept| kept.add([2]));
        assert!(gone(at, 1) && gone(at + PAGE - 1, 1) && gone(at - 1, 2) && gone(0, usize::MAX));
        assert!(!gone(at, 0) && !gone(at - 1, 1) && !gone(at + PAGE, 1) && !gone(1, 64));
        assert!(!crate::host::read_title(at as *const u8, &mut bytes));
        assert!(!crate::safecopy::copy_known(at as *const u8, bytes.as_mut_ptr(), 64));
        assert!(!crate::texture::committed(at as *const u8, 64));
        let new = [7u8; 64];
        assert!(!crate::host::write_mapped(at as *mut u8, new.as_ptr(), 64));
        let runs = KEPT.read().unwrap_or_else(|e| e.into_inner()).runs(1, 3);
        for (first, n, kept) in runs {
            if kept { s.hand_kept(first, n, false) } else { assert!(s.commit_new(first, n)) }
        }
        assert!(!gone(at, PAGE));
        assert!(unsafe { std::slice::from_raw_parts(s.address(1) as *const u8, 3 * PAGE) }.iter().all(|&b| b == 0));
    }

    #[test]
    fn of_more_pages_than_may_be_kept_the_highest_or_those_kept_longest_go_back() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(16, (16 * PAGE) as u64);
        let g = state();
        let s = g.as_ref().unwrap();
        let there = |p: u32| {
            let mut byte = 0u8;
            let mut done = 0;
            unsafe {
                windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
                    windows_sys::Win32::System::Threading::GetCurrentProcess(),
                    s.address(p) as *const _,
                    (&raw mut byte).cast(),
                    1,
                    &mut done,
                ) != 0
            }
        };
        let kept = || KEPT.read().unwrap_or_else(|e| e.into_inner()).pages.keys().copied().collect::<Vec<_>>();
        assert!(s.commit_new(0, 12));
        State::keep(s.base, 8, 2, 3, First::Highest);
        State::keep(s.base, 1, 2, 3, First::Highest);
        assert_eq!(kept(), [1, 2, 8]);
        assert!(there(8) && !there(9));
        State::keep(s.base, 3, 5, 3, First::Highest);
        assert_eq!(kept(), [1, 2, 3]);
        assert!(there(3) && (4..10).all(|p| !there(p)) && there(10));
        State::keep(s.base, 10, 2, 3, First::Longest);
        assert_eq!(kept(), [3, 10, 11]);
        assert!(there(3) && !there(1) && !there(2) && there(10) && there(11));
        State::give_back(s.base, usize::MAX, First::Lowest);
        assert!(kept().is_empty() && (1..12).all(|p| !there(p)) && there(0));
    }

    #[test]
    fn with_the_switch_off_nothing_is_kept_and_what_was_goes_back() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, (8 * PAGE) as u64);
        if warm_on() {
            return;
        }
        let g = state();
        let s = g.as_ref().unwrap();
        assert!(s.commit(1, 3, false));
        change_kept(|kept| kept.add([1, 2, 3]));
        s.drain();
        assert!(!gone(s.address(1), 3 * PAGE) && !crate::texture::committed(s.address(1) as *const u8, 1));
        assert!(s.commit(1, 3, false));
        State::let_go(s.base, 1, 3);
        assert!(!crate::texture::committed(s.address(1) as *const u8, 1));
        assert_eq!(KEPT_NOW.load(Relaxed), 0);
    }

    #[test]
    fn unlowered_small_page_budget_counts_uncommitted_blocks() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, (2 * PAGE) as u64);
        reset_refusal_spin();

        let mut map = [0u8; 88];
        map[0] = 2;
        map[1] = 1;
        map[32..40].copy_from_slice(&(PAGE as u64).to_le_bytes());
        map[56..64].copy_from_slice(&(SLOT as u64).to_le_bytes());
        map[80..88].copy_from_slice(&(SLOT as u64).to_le_bytes());
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 0, "the partial map is rolled back");
        assert_eq!(TEST_BUDGET.load(Relaxed), (2 * PAGE) as u64, "unlowered budget is not lent");
        assert_eq!(TEST_STARVED.load(Relaxed), 0, "an unlowered budget is not starved");

        drop(_arena);
        let _arena = TestArena::open(4, (3 * PAGE) as u64);
        reset_refusal_spin();
        let mut fitting = [0u8; 88];
        fitting[0] = 2;
        fitting[1] = 1;
        fitting[32..40].copy_from_slice(&(PAGE as u64).to_le_bytes());
        fitting[56..64].copy_from_slice(&(SLOT as u64).to_le_bytes());
        fitting[80..88].copy_from_slice(&(SLOT as u64).to_le_bytes());
        assert!(unsafe { alloc_map(fitting.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (3 * PAGE) as u64);
        assert_eq!(TEST_BUDGET.load(Relaxed), (3 * PAGE) as u64, "unlowered budget is not lent");
        unsafe { free_map(fitting.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0, "freeing the positive control returns all charged pages");
        assert_eq!(BREACHES.load(Relaxed), breaches_before);
    }

    #[test]
    fn slot_only_free_keeps_budget_backoff_throttled_until_last_slot_empties_page() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, (2 * PAGE) as u64);

        let mut map_a = single_virtual_map(SLOT as u64);
        let mut map_b = single_virtual_map(SLOT as u64);
        assert!(unsafe { alloc_map(map_a.as_mut_ptr()) });
        assert!(unsafe { alloc_map(map_b.as_mut_ptr()) });
        assert_eq!(map_dest(&map_a) / PAGE, map_dest(&map_b) / PAGE, "both small chunks must share one 64 KiB page");
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);

        let mut map_big = single_virtual_map((2 * PAGE) as u64);
        reset_refusal_spin();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            assert!(!unsafe { alloc_map(map_big.as_mut_ptr()) });
        }
        assert_eq!(TEST_STARVED.load(Relaxed), 1);

        let budget_epoch_before = BUDGET_FREE.epoch(0);
        let cpu_epoch_before = CPU_SLOT_FREE.epoch(0);
        let gpu_epoch_before = GPU_SLOT_FREE.epoch(0);

        let cpu_slot_waiter = spawn_parked_waiter(RefusalKind::CpuSlots(1), Duration::from_secs(5));
        let budget_waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_millis(250));

        unsafe { free_map(map_a.as_mut_ptr()) };

        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64, "partially occupied small page stays charged");
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before, "slot-only free must not advance BUDGET_FREE");
        assert_eq!(GPU_SLOT_FREE.epoch(0), gpu_epoch_before, "CPU slot-only free must not advance GPU_SLOT_FREE");
        assert_eq!(CPU_SLOT_FREE.epoch(0), cpu_epoch_before + 1, "CPU slot-only free must advance CPU_SLOT_FREE");

        let cpu_waited = cpu_slot_waiter.join();
        assert!(
            cpu_waited < Duration::from_secs(1),
            "CPU slot-only free must wake CPU slot waiter promptly (waited {cpu_waited:?})"
        );

        let budget_waited = budget_waiter.join();
        assert!(
            budget_waited >= Duration::from_millis(120),
            "slot-only free must not wake parked budget waiter early (waited {budget_waited:?})"
        );

        let mut map_c = single_virtual_map(SLOT as u64);
        let churner = std::thread::spawn(move || {
            for _ in 0..4 {
                assert!(unsafe { alloc_map(map_c.as_mut_ptr()) });
                unsafe { free_map(map_c.as_mut_ptr()) };
            }
        });
        churner.join().expect("churn thread should join");
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before);
        let streak_wait_start = Instant::now();
        backoff_refusal_with(RefusalKind::Budget, Duration::from_millis(80));
        let streak_waited = streak_wait_start.elapsed();
        assert!(
            streak_waited >= Duration::from_millis(45),
            "slot-only churn on another thread must not reset budget refusal streak (waited {streak_waited:?})"
        );

        let empty_waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_secs(5));

        unsafe { free_map(map_b.as_mut_ptr()) };

        assert_eq!(TEST_USED.load(Relaxed), 0, "emptying the small page must return charged bytes");
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before + 1, "returning charged bytes must advance BUDGET_FREE");
        let empty_waited = empty_waiter.join();
        assert!(
            empty_waited < Duration::from_secs(1),
            "emptying the small page must wake parked budget waiter promptly (waited {empty_waited:?})"
        );

        assert!(unsafe { alloc_map(map_big.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        unsafe { free_map(map_big.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    #[test]
    fn partial_handout_budget_refusal_stays_throttled_across_unrelated_slot_churn() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(6, (3 * PAGE) as u64);

        let mut cpu_pinned = single_virtual_map((15 * SLOT) as u64);
        let mut gpu_pinned_a = single_physical_map((15 * SLOT) as u64);
        let mut gpu_pinned_b = single_physical_map(SLOT as u64);
        assert!(unsafe { alloc_map(cpu_pinned.as_mut_ptr()) });
        assert!(unsafe { alloc_map(gpu_pinned_a.as_mut_ptr()) });
        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(
            map_dest(&gpu_pinned_a) / PAGE,
            map_dest(&gpu_pinned_b) / PAGE,
            "both GPU chunks must fill one 64 KiB GPU small page"
        );
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);

        let mut mixed = mixed_small_map((2 * SLOT) as u64, SLOT as u64);
        reset_refusal_spin();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        }
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64, "failed mixed hand-out must roll back");

        let budget_epoch_before = BUDGET_FREE.epoch(0);
        let cpu1_epoch_before = CPU_SLOT_FREE.epoch(0);
        let cpu2_epoch_before = CPU_SLOT_FREE.epoch(1);
        let gpu1_epoch_before = GPU_SLOT_FREE.epoch(0);

        let cpu1_waiter = spawn_parked_waiter(RefusalKind::CpuSlots(1), Duration::from_secs(5));
        let gpu1_waiter = spawn_parked_waiter(RefusalKind::GpuSlots(1), Duration::from_millis(250));

        let mut map_churn = single_virtual_map(SLOT as u64);
        let churner = std::thread::spawn(move || {
            for _ in 0..4 {
                assert!(unsafe { alloc_map(map_churn.as_mut_ptr()) });
                unsafe { free_map(map_churn.as_mut_ptr()) };
            }
        });
        churner.join().expect("churn thread should join");

        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before, "CPU 1-slot churn must not advance BUDGET_FREE");
        assert_eq!(GPU_SLOT_FREE.epoch(0), gpu1_epoch_before, "CPU 1-slot churn must not advance GPU_SLOT_FREE");
        assert_eq!(
            CPU_SLOT_FREE.epoch(1),
            cpu2_epoch_before,
            "CPU 1-slot churn must not advance 2-slot CPU epoch"
        );
        assert!(CPU_SLOT_FREE.epoch(0) > cpu1_epoch_before, "CPU 1-slot churn must advance 1-slot CPU epoch");

        let cpu1_waited = cpu1_waiter.join();
        assert!(
            cpu1_waited < Duration::from_secs(1),
            "CPU 1-slot churn must wake 1-slot CPU waiter promptly (waited {cpu1_waited:?})"
        );
        let gpu1_waited = gpu1_waiter.join();
        assert!(
            gpu1_waited >= Duration::from_millis(120),
            "CPU 1-slot churn must not wake parked GpuSlots(1) waiter early (waited {gpu1_waited:?})"
        );

        let streak_start = Instant::now();
        backoff_refusal_with(RefusalKind::GpuSlots(1), Duration::from_millis(80));
        let streak_waited = streak_start.elapsed();
        assert!(
            streak_waited >= Duration::from_millis(45),
            "unrelated CPU slot churn must not reset GpuSlots(1) refusal streak (waited {streak_waited:?})"
        );

        let gpu_slot_wake = spawn_parked_waiter(RefusalKind::GpuSlots(1), Duration::from_secs(5));
        unsafe { free_map(gpu_pinned_b.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before);
        assert_eq!(GPU_SLOT_FREE.epoch(0), gpu1_epoch_before + 1);
        let gpu_slot_waited = gpu_slot_wake.join();
        assert!(
            gpu_slot_waited < Duration::from_secs(1),
            "relevant GPU slot free must wake GpuSlots(1) waiter promptly (waited {gpu_slot_waited:?})"
        );
        assert!(unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (3 * PAGE) as u64);
        unsafe { free_map(mixed.as_mut_ptr()) };

        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });

        let budget_epoch_before_empty = BUDGET_FREE.epoch(0);
        let gpu_epoch_before_empty = GPU_SLOT_FREE.epoch(0);
        let budget_wake = spawn_parked_waiter(RefusalKind::GpuSlots(1), Duration::from_secs(5));
        unsafe { free_map(cpu_pinned.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before_empty + 1);
        assert_eq!(GPU_SLOT_FREE.epoch(0), gpu_epoch_before_empty + 1);
        let budget_wake_waited = budget_wake.join();
        assert!(
            budget_wake_waited < Duration::from_secs(1),
            "freeing budget headroom must wake GpuSlots(1) waiter promptly (waited {budget_wake_waited:?})"
        );
        assert!(unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (3 * PAGE) as u64);

        unsafe {
            free_map(mixed.as_mut_ptr());
            free_map(gpu_pinned_b.as_mut_ptr());
            free_map(gpu_pinned_a.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    #[test]
    fn the_byte_is_named_only_by_this_builds_code() {
        let image = |change: Option<usize>| {
            move |at: usize, len: usize| {
                let (_, bytes) = [DEADLOCK].into_iter().chain(LOADS_NOW).find(|(a, _)| *a == at).unwrap();
                assert_eq!(bytes.len(), len);
                let mut bytes = bytes.to_vec();
                if change == Some(at) {
                    bytes[len - 1] ^= 1;
                }
                bytes
            }
        };
        assert_eq!(load_now_byte(image(None)), Some(0xAB7_31E0));
        for (at, _) in [DEADLOCK].into_iter().chain(LOADS_NOW) {
            assert_eq!(load_now_byte(image(Some(at))), None, "{at:#x}");
        }
        let named = |(at, bytes): (usize, &[u8])| {
            let to = i32::from_le_bytes(bytes[2..6].try_into().unwrap());
            (at + if bytes[0] == 0xC6 { 7 } else { 6 }).checked_add_signed(to as isize).unwrap()
        };
        assert_eq!(LOADS_NOW.map(named), [0x744_6278, 0xAB7_31E0, 0xAB7_31E0]);
    }

    #[test]
    fn two_small_classes_keep_their_size_and_the_first_pays() {
        const MIB: u64 = 1 << 20;
        let own = [1029, 96, 100, 80, 100, 16, 8, 16, 1, 0].map(|mb| mb * MIB);
        let lower = |c| lowered_category_budget(c, 3584 * MIB, 3977 * MIB);
        let budgets = spare_the_small(own, lower);
        assert_eq!([budgets[3], budgets[4]], [80 * MIB, 100 * MIB]);
        assert_eq!(budgets.iter().sum::<u64>(), own.map(lower).iter().sum());
        assert_eq!((lower(own[0]) - budgets[0]) >> 20, 17);
        for i in [1, 2, 5, 6, 7, 8, 9] {
            assert_eq!(budgets[i], lower(own[i]), "{i}");
        }
        assert_eq!(spare_the_small([0, 0, 0, 80 * MIB, 0, 0, 0, 0, 0, 0], lower)[3], lower(80 * MIB), "nothing to pay with");
    }

    #[test]
    fn the_pool_has_its_own_size_in_both_waits() {
        const MIB: u64 = 1 << 20;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(16, 3977 * MIB);
        static BYTE: AtomicU8 = AtomicU8::new(0);
        LOAD_NOW.store(std::ptr::addr_of!(BYTE) as usize, Relaxed);
        OWN.store(3977 * MIB, Relaxed);
        RELIEF_ASKED.store(3584 * MIB, Relaxed);
        RELIEF_GOAL.store(3000 * MIB, Relaxed);
        let settled = || {
            let t = Locked::take();
            t.settle();
            TEST_BUDGET.load(Relaxed) / MIB
        };
        assert_eq!(settled(), 3000);
        for wait in [&BYTE, &TEST_PAUSE] {
            wait.store(STREAMING_PAUSE, Relaxed);
            assert_eq!(settled(), 3977);
            TEST_USED.store(3500 * MIB, Relaxed);
            wait.store(0, Relaxed);
            assert_eq!(settled(), 3564);
            TEST_USED.store(2900 * MIB, Relaxed);
            assert_eq!(settled(), 3000);
        }
        TEST_PAUSE.store(1, Relaxed);
        assert_eq!(settled(), 3000);
        TEST_PAUSE.store(0, Relaxed);
        RELIEF_GOAL.store(0, Relaxed);
        LOAD_NOW.store(0, Relaxed);
    }

    #[test]
    fn a_loan_fits_the_hand_out_and_a_step_up_to_the_ceiling() {
        const MIB: u64 = 1 << 20;
        assert_eq!(loan(2000 * MIB, 4 * MIB, 2000 * MIB, 3977 * MIB), Some(2068 * MIB));
        assert_eq!(loan(3950 * MIB, 4 * MIB, 3950 * MIB, 3977 * MIB), Some(3977 * MIB));
        assert_eq!(loan(3975 * MIB, 4 * MIB, 3975 * MIB, 3977 * MIB), None);
        assert_eq!(loan(2000 * MIB, 4 * MIB, 3000 * MIB, 3977 * MIB), Some(3000 * MIB));
        assert_eq!(loan(u64::MAX, 1, 0, u64::MAX), None);
        assert_eq!(loan(2000 * MIB, 64 * MIB, 2164 * MIB, 2100 * MIB), Some(2100 * MIB));
        assert_eq!(loan(2000 * MIB, 200 * MIB, 2164 * MIB, 2100 * MIB), None);
        let k64 = 64 << 10;
        assert_eq!(loan(2000 * MIB + k64 / 2, k64, 2000 * MIB, 2000 * MIB + 7 * k64 / 4), None);
        assert_eq!(loan(2000 * MIB, k64, 2000 * MIB, 2000 * MIB + k64 + 1), Some(2000 * MIB + k64));
    }

    #[test]
    fn the_ceiling_is_the_use_and_the_cards_room_never_the_budget() {
        const MIB: u64 = 1 << 20;
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(500 * MIB)), 2000 * MIB);
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(100 * MIB)), 1600 * MIB);
        assert_eq!(loan_ceiling(2000 * MIB, 3977 * MIB, Some(700 * MIB)), 2700 * MIB);
        assert_eq!(loan_ceiling(3000 * MIB, 3977 * MIB, Some(2000 * MIB)), 3977 * MIB);
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(0)), 1500 * MIB);
        assert_eq!(loan_ceiling(4000 * MIB, 3977 * MIB, Some(0)), 4000 * MIB);
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, None), 1500 * MIB);
    }

    #[test]
    fn a_budget_lent_steps_back_with_the_use_and_never_under_it() {
        const MIB: u64 = 1 << 20;
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 2500 * MIB), 2500 * MIB);
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 2500 * MIB + 1), 2500 * MIB + 0x10000);
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 1800 * MIB), 2000 * MIB);
        assert_eq!(repaid(2500 * MIB, 2000 * MIB, 2600 * MIB), 2500 * MIB);
        assert_eq!(repaid(2000 * MIB, 2000 * MIB, 2600 * MIB), 2000 * MIB);
    }

    #[test]
    fn only_the_streaming_pause_lends_and_the_loan_is_repaid_after_it() {
        const MIB: u64 = 1 << 20;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(4, 2000 * MIB);
        TEST_USED.store(2000 * MIB, Relaxed);
        TEST_BUDGET.store(2000 * MIB, Relaxed);
        TEST_PAUSE.store(0, Relaxed);
        OWN.store(3977 * MIB, Relaxed);
        LOWERED.store(2000 * MIB, Relaxed);
        CEILING.store(0, Relaxed);
        CEILING_LOOK.store(0, Relaxed);
        LOANS.store(0, Relaxed);
        PAUSE_SAID.store(0, Relaxed);
        crate::cardmem::set_room(Some(4096 * MIB));
        let t = Locked::take();

        assert!(!t.lend(4 * MIB));
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
        TEST_PAUSE.store(1, Relaxed);
        assert!(!t.lend(4 * MIB));
        TEST_PAUSE.store(STREAMING_PAUSE | 1, Relaxed);
        assert!(t.lend(4 * MIB));
        assert_eq!(TEST_BUDGET.load(Relaxed), 2068 * MIB);
        assert_eq!(CEILING.load(Relaxed), 3977 * MIB);
        TEST_USED.store(2004 * MIB, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2068 * MIB);
        TEST_PAUSE.store(0, Relaxed);
        t.settle();
        assert_eq!(CEILING.load(Relaxed), 0);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2004 * MIB);
        TEST_USED.store(1900 * MIB, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
        drop(t);
    }

    #[test]
    fn the_kept_pool_follows_its_relief_and_is_whole_in_the_streaming_pause() {
        const MIB: u64 = 1 << 20;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(4, 2000 * MIB);
        let own = 3977 * MIB;
        let asked = 3440 * MIB;
        TEST_BUDGET.store(own, Relaxed);
        TEST_USED.store(3900 * MIB, Relaxed);
        OWN.store(own, Relaxed);
        for (i, slot) in OWN_CATEGORIES.iter().enumerate() {
            slot.store(if i == 0 { 1029 * MIB } else { 8 * MIB }, Relaxed);
        }
        let launch = category_budget(1029 * MIB, asked, own, false, false);
        TEST_CATEGORIES[0].store(launch, Relaxed);
        RESTORE_KEEP.store(false, Relaxed);
        RELIEF_ASKED.store(asked, Relaxed);
        let t = Locked::take();
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), own);
        assert_eq!(TEST_CATEGORIES[0].load(Relaxed), launch);
        RELIEF_GOAL.store(2876 * MIB, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 3964 * MIB);
        assert_eq!(TEST_CATEGORIES[0].load(Relaxed), category_budget(1029 * MIB, 2876 * MIB, own, false, false));
        assert_eq!(TEST_CATEGORIES[1].load(Relaxed), 8 * MIB);
        TEST_PAUSE.store(STREAMING_PAUSE, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), own);
        TEST_PAUSE.store(0, Relaxed);
        TEST_USED.store(2800 * MIB, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2876 * MIB);
        RELIEF_GOAL.store(own, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), own);
        assert_eq!(TEST_CATEGORIES[0].load(Relaxed), launch);
        drop(t);
        RELIEF_GOAL.store(0, Relaxed);
        RELIEF_WRITTEN.store(0, Relaxed);
        for (slot, c) in OWN_CATEGORIES.iter().zip(&TEST_CATEGORIES) {
            slot.store(0, Relaxed);
            c.store(0, Relaxed);
        }
    }

    #[test]
    fn elastic_budget_rounds_up_to_64k_and_fits_only_in_the_room_given() {
        assert_eq!(elastic_budget(10 << 20, 0, u64::MAX), None);
        assert_eq!(elastic_budget(10 << 20, 1, 64 << 10), Some((10 << 20) + (64 << 10)));
        assert_eq!(elastic_budget(10 << 20, 1, (64 << 10) - 1), None);
        assert_eq!(elastic_budget(10 << 20, (64 << 10) + 1, 128 << 10), Some((10 << 20) + (128 << 10)));
        assert_eq!(elastic_budget(10 << 20, (64 << 10) + 1, (128 << 10) - 1), None);
    }

    #[test]
    fn automatic_restore_respects_launch_limits_and_room() {
        const MIB: u64 = 1 << 20;
        let own = 3977 * MIB;
        let cap = 3584 * MIB;
        assert_eq!(restore_limit(BUDGET_AUTO, own, None, false, false), 0);
        assert_eq!(restore_limit(BUDGET_ASKED, own, None, true, false), 0);
        assert_eq!(restore_limit(BUDGET_AUTO, own, None, true, true), 0);
        assert_eq!(restore_limit(BUDGET_AUTO, own, Some(cap), true, false), cap);
        let limit = restore_limit(BUDGET_AUTO, own, None, true, false);
        assert_eq!(limit, own);
        let start = own - 2 * MIB;
        let room = 3 * MIB;
        let new = elastic_grant(start, MIB, room, 0, limit).unwrap();
        assert_eq!(elastic_grant(new, MIB + 1, room, MIB, limit), None);
        assert_eq!(elastic_grant(new, MIB, room, MIB, limit), Some(own));
        assert_eq!(elastic_grant(new, 1, MIB, MIB, limit), None);
        assert_eq!(elastic_grant(new, 1, 0, 0, limit), None);
        assert_eq!(elastic_grant(own, 1, room, 0, limit), None);
    }

    struct ElasticGuard;
    impl Drop for ElasticGuard {
        fn drop(&mut self) {
            set_elastic_for_test(false);
            crate::cardmem::set_room(None);
        }
    }

    #[test]
    fn elastic_stream_budget_raises_within_room_and_scales_categories() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        for (i, c) in TEST_CATEGORIES.iter().enumerate() {
            c.store(if i == 0 { PAGE as u64 } else if i == 1 { 2 * PAGE as u64 } else { 0 }, Relaxed);
        }
        let _arena = TestArena::open(16, (2 * PAGE) as u64);
        set_elastic_for_test(true);
        let _guard = ElasticGuard;
        crate::cardmem::set_room(Some((4 * PAGE) as u64));

        let mut map_a = single_virtual_map((3 * PAGE) as u64);
        assert!(unsafe { alloc_map(map_a.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), (3 * PAGE) as u64);
        assert_eq!(TEST_USED.load(Relaxed), (3 * PAGE) as u64);
        assert_eq!(TEST_CATEGORIES[0].load(Relaxed), PAGE as u64);
        assert_eq!(TEST_CATEGORIES[1].load(Relaxed), (3 * PAGE) as u64);

        let mut map_b = single_virtual_map((2 * PAGE) as u64);
        assert!(unsafe { alloc_map(map_b.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), (5 * PAGE) as u64);
        assert_eq!(TEST_USED.load(Relaxed), (5 * PAGE) as u64);
        assert_eq!(TEST_CATEGORIES[0].load(Relaxed), (2 * PAGE) as u64);
        assert_eq!(TEST_CATEGORIES[1].load(Relaxed), (5 * PAGE) as u64);

        let mut map_c = single_virtual_map(PAGE as u64);
        assert!(unsafe { alloc_map(map_c.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), (6 * PAGE) as u64);
        assert_eq!(TEST_USED.load(Relaxed), (6 * PAGE) as u64);
        assert_eq!(TEST_CATEGORIES[0].load(Relaxed), (3 * PAGE) as u64);
        assert_eq!(TEST_CATEGORIES[1].load(Relaxed), (6 * PAGE) as u64);

        let mut map_d = single_virtual_map(PAGE as u64);
        assert!(!unsafe { alloc_map(map_d.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), (6 * PAGE) as u64);
        assert_eq!(TEST_USED.load(Relaxed), (6 * PAGE) as u64);

        crate::cardmem::set_room(Some((2 * PAGE) as u64));
        assert!(unsafe { alloc_map(map_d.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), (7 * PAGE) as u64);
        assert_eq!(TEST_USED.load(Relaxed), (7 * PAGE) as u64);

        unsafe {
            free_map(map_d.as_mut_ptr());
            free_map(map_c.as_mut_ptr());
            free_map(map_b.as_mut_ptr());
            free_map(map_a.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    struct RollbackWakeGuard;
    impl RollbackWakeGuard {
        fn on() -> Self {
            set_pager_rollback_wake_for_test(true);
            Self
        }
    }
    impl Drop for RollbackWakeGuard {
        fn drop(&mut self) {
            set_pager_rollback_wake_for_test(false);
        }
    }

    fn map_of_kinds(virtuals: &[u64], physicals: &[u64]) -> Vec<u8> {
        let sizes: Vec<u64> = virtuals.iter().chain(physicals).copied().collect();
        let mut map = vec![0u8; 16 + 24 * sizes.len()];
        map[0] = virtuals.len() as u8;
        map[1] = physicals.len() as u8;
        for (i, size) in sizes.iter().enumerate() {
            map[16 + 24 * i + 16..16 + 24 * i + 24].copy_from_slice(&size.to_le_bytes());
        }
        map
    }

    #[test]
    fn pending_blocks_and_61441_slots_are_charged_once() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, (3 * PAGE) as u64);
        let mut over = map_of_kinds(&[4096], &[4096, 2 * PAGE as u64]);
        assert!(!unsafe { alloc_map(over.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|s| s.blocks.is_empty() && s.small.is_empty() && s.counted == 0));
        let mut exact = map_of_kinds(&[4096], &[4096, PAGE as u64]);
        assert!(unsafe { alloc_map(exact.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (3 * PAGE) as u64);
        unsafe { free_map(exact.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
        drop(_arena);
        let _arena2 = TestArena::open(8, (2 * PAGE) as u64);
        let mut full_page = map_of_kinds(&[61441], &[4096]);
        assert!(unsafe { alloc_map(full_page.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        unsafe { free_map(full_page.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
    }

    #[test]
    fn partial_handout_rollback_wakes_waiters_it_makes_room_for() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(6, (3 * PAGE) as u64);
        let _flag = RollbackWakeGuard::on();
        let mut cpu_pinned = single_virtual_map((15 * SLOT) as u64);
        let mut gpu_pinned_a = single_physical_map((15 * SLOT) as u64);
        let mut gpu_pinned_b = single_physical_map(SLOT as u64);
        assert!(unsafe { alloc_map(cpu_pinned.as_mut_ptr()) });
        assert!(unsafe { alloc_map(gpu_pinned_a.as_mut_ptr()) });
        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        let mut mixed = mixed_small_map((2 * SLOT) as u64, SLOT as u64);
        let budget_epoch_before = BUDGET_FREE.epoch(0);
        let cpu2_epoch_before = CPU_SLOT_FREE.epoch(1);
        let budget_waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_secs(5));
        let cpu2_waiter = spawn_parked_waiter(RefusalKind::CpuSlots(2), Duration::from_secs(5));
        assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64, "the failed map rolls back");
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before + 1);
        assert!(CPU_SLOT_FREE.epoch(1) > cpu2_epoch_before);
        let budget_waited = budget_waiter.join();
        assert!(budget_waited < Duration::from_secs(1), "rollback frees budget for a parked waiter ({budget_waited:?})");
        let cpu2_waited = cpu2_waiter.join();
        assert!(cpu2_waited < Duration::from_secs(1), "rollback frees slots for a parked waiter ({cpu2_waited:?})");
        unsafe {
            free_map(cpu_pinned.as_mut_ptr());
            free_map(gpu_pinned_b.as_mut_ptr());
            free_map(gpu_pinned_a.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
    }

    #[test]
    fn tight_mixed_handout_loop_parks_despite_its_own_rollback_wakes() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(6, (3 * PAGE) as u64);
        let _flag = RollbackWakeGuard::on();
        let mut cpu_pinned = single_virtual_map((15 * SLOT) as u64);
        let mut gpu_pinned_a = single_physical_map((15 * SLOT) as u64);
        let mut gpu_pinned_b = single_physical_map(SLOT as u64);
        assert!(unsafe { alloc_map(cpu_pinned.as_mut_ptr()) });
        assert!(unsafe { alloc_map(gpu_pinned_a.as_mut_ptr()) });
        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        let mut mixed = mixed_small_map((2 * SLOT) as u64, SLOT as u64);
        reset_refusal_spin();
        for _ in 0..(2 * REFUSAL_SPIN_THRESHOLD + 16) {
            assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        }
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        let parked = std::cell::Cell::new(false);
        backoff_refusal_with_hook(RefusalKind::GpuSlots(1), REFUSAL_BACKOFF, || parked.set(true));
        assert!(parked.get(), "a tight refusal loop must park despite its own rollback wakes");
        notify_freed(true, FreedSlots::default());
        let parked_after_free = std::cell::Cell::new(false);
        backoff_refusal_with_hook(RefusalKind::GpuSlots(1), REFUSAL_BACKOFF, || parked_after_free.set(true));
        assert!(!parked_after_free.get(), "an external free restores the burst budget");
        unsafe {
            free_map(cpu_pinned.as_mut_ptr());
            free_map(gpu_pinned_b.as_mut_ptr());
            free_map(gpu_pinned_a.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
    }

    #[test]
    fn a_map_refused_after_its_loan_gives_the_loan_back() {
        const MIB: u64 = 1 << 20;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(2, 2000 * MIB);
        TEST_USED.store(2000 * MIB, Relaxed);
        TEST_BUDGET.store(2000 * MIB, Relaxed);
        TEST_PAUSE.store(STREAMING_PAUSE, Relaxed);
        OWN.store(3977 * MIB, Relaxed);
        LOWERED.store(2000 * MIB, Relaxed);
        CEILING.store(0, Relaxed);
        CEILING_LOOK.store(0, Relaxed);
        LOANS.store(0, Relaxed);
        PAUSE_SAID.store(0, Relaxed);
        crate::cardmem::set_room(Some(4096 * MIB));
        let mut map = map_of_kinds(&[4096, 2 * PAGE as u64], &[]);
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 2000 * MIB, "the small page went back with the map");
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB, "the map's loan went back with it");
        assert_eq!(LOANS.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|s| s.small.is_empty() && s.blocks.is_empty()));
        let mut map = map_of_kinds(&[2 * PAGE as u64], &[]);
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 2000 * MIB + 2 * PAGE as u64);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2064 * MIB + 2 * PAGE as u64);
        assert_eq!(LOANS.load(Relaxed), 1);
        unsafe { free_map(map.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 2000 * MIB);
    }

    #[test]
    fn in_the_pause_a_hand_out_under_the_budget_is_held_to_the_cards_room() {
        let page = PAGE as u64;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(4, 3 * page);
        TEST_USED.store(0, Relaxed);
        TEST_BUDGET.store(3 * page, Relaxed);
        OWN.store(3 * page, Relaxed);
        LOWERED.store(3 * page, Relaxed);
        CEILING.store(0, Relaxed);
        CEILING_LOOK.store(0, Relaxed);
        LOANS.store(0, Relaxed);
        PAUSE_SAID.store(0, Relaxed);
        crate::cardmem::set_room(Some(4096 << 20));
        let mut cpu = map_of_kinds(&[page], &[]);
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), page);
        TEST_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(page));
        let mut gpu = map_of_kinds(&[], &[2 * page]);
        assert!(!unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), 2 * page, "the budget the title sees is the use and the room");
        assert_eq!(TEST_USED.load(Relaxed), page, "the CPU's page is kept");
        assert_eq!(LOANS.load(Relaxed), 0);
        TEST_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page, "back to the lowered budget");
        TEST_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(2 * page));
        assert!(unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 3 * page);
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page);
        assert_eq!(LOANS.load(Relaxed), 0, "under the budget: no loan");
        unsafe {
            free_map(gpu.as_mut_ptr());
            free_map(cpu.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
    }
}

#[cfg(test)]
mod small_reserve_tests {
    use super::{
        BUDGET_ASKED, BUDGET_AUTO, BUDGET_TITLES, SMALL_RESERVE_BYTES, SMALL_RESERVE_MAX_ALLOC,
        allows_handout, budget_limit_for, small_reserve_native_ceiling,
    };

    #[test]
    fn reserve_applies_only_to_small_allocations_under_a_lowered_asked_budget() {
        let budget = 2500 << 20;
        let native = 3072 << 20;
        assert_eq!(budget_limit_for(SMALL_RESERVE_MAX_ALLOC, budget, native), budget + SMALL_RESERVE_BYTES);
        assert_eq!(budget_limit_for(SMALL_RESERVE_MAX_ALLOC + 1, budget, native), budget);
        let close = native - (64 << 20);
        assert_eq!(budget_limit_for(64 << 10, close, native), native);
        assert_eq!(budget_limit_for(64 << 10, budget, 0), budget);
    }

    #[test]
    fn allows_handout_charges_small_and_large_requests_separately() {
        let budget = 2500 << 20;
        let native = 3072 << 20;
        let used = budget;
        assert!(allows_handout(used, 64 << 10, 64 << 10, budget, native));
        assert!(!allows_handout(used, SMALL_RESERVE_MAX_ALLOC + 1, SMALL_RESERVE_MAX_ALLOC + 1, budget, native));
        assert!(!allows_handout(budget + SMALL_RESERVE_BYTES, 64 << 10, 64 << 10, budget, native));
    }

    #[test]
    fn reserve_ceiling_requires_explicit_asked_budget_and_known_card_budget() {
        assert_eq!(small_reserve_native_ceiling(BUDGET_ASKED, 3072 << 20, 8192 << 20), 3072 << 20);
        assert_eq!(small_reserve_native_ceiling(BUDGET_ASKED, 3072 << 20, 0), 0);
        assert_eq!(small_reserve_native_ceiling(BUDGET_AUTO, 3072 << 20, 8192 << 20), 0);
        assert_eq!(small_reserve_native_ceiling(BUDGET_TITLES, 3072 << 20, 8192 << 20), 0);
    }
}

#[cfg(test)]
mod small_category_tests {
    use super::{SMALL_CATEGORY_LIMIT, category_budget};

    #[test]
    fn small_categories_stay_native_only_when_protected() {
        let (own, asked) = (3977u64 << 20, 2500u64 << 20);
        let ui = 16u64 << 20;
        let map = 8u64 << 20;
        let icon = 1u64 << 20;
        let big = 1200u64 << 20;
        assert_eq!(category_budget(ui, asked, own, false, true), ui);
        assert_eq!(category_budget(map, asked, own, false, true), map);
        assert_eq!(category_budget(icon, asked, own, false, true), icon);
        assert_eq!(category_budget(ui, asked, own, false, false), ui);
        assert_eq!(category_budget(map, asked, own, false, false), map);
        assert_eq!(category_budget(icon, asked, own, false, false), icon);
        assert_eq!(
            category_budget(17u64 << 20, asked, own, false, false),
            (((17u64 << 20) * asked / own) & !0xFFFF)
        );
        assert_eq!(category_budget(big, asked, own, false, true), (big * asked / own) & !0xFFFF);
        assert_eq!(category_budget(0, asked, own, false, true), 0);
        assert_eq!(category_budget(SMALL_CATEGORY_LIMIT, asked, own, false, true), SMALL_CATEGORY_LIMIT);
        assert_eq!(
            category_budget(SMALL_CATEGORY_LIMIT + 0x1_0000, asked, own, false, true),
            (((SMALL_CATEGORY_LIMIT + 0x1_0000) * asked / own) & !0xFFFF)
        );
    }
}

#[cfg(test)]
mod buddy_tests {
    use super::{Buddy, MAX_ORDER};

    #[test]
    fn a_block_is_taken_at_its_place_and_all_of_it_joins_again() {
        let pages = 3 << MAX_ORDER;
        let mut b = Buddy::new(pages);
        let whole = b.free.clone();
        assert_eq!((b.take(2), b.take_at(20, 2), b.take_at(20, 2), b.take_at(20, 0)), (Some(0), Some(20), None, None));
        assert_eq!((b.take_at(22, 2), b.take_at(16, 3), b.take_at(16, 2)), (None, None, Some(16)));
        assert_eq!((b.take_at(pages, 0), b.take_at(0, MAX_ORDER + 1)), (None, None));
        assert_eq!((b.take(2), b.take(2), b.take(2), b.take(2)), (Some(4), Some(8), Some(12), Some(24)));
        for at in [24, 0, 20, 8, 4, 16, 12] {
            b.give(at, 2);
        }
        assert!(b.free == whole);
    }
}
