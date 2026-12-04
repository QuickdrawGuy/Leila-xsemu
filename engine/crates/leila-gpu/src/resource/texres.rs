use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};

use crate::descriptor::WatchSlot;

use super::{REPLACED, Resource, TARGETS_AT, This, fills, small_base, table_part, textures};

const PROTECT: u64 = 4;
const PART: usize = 4096;
const HOLD_MS: u128 = 4;
const LOOK_MS: u64 = 500;
const PENDING_MS: u64 = 3_000;
const REPORT_FRAMES: u64 = 600;
const ASKED_AFTER: u64 = 30;
const TICK_MS: u64 = 100;

const MIB: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    headroom: u64,
    most: u64,
    band: u64,
    step: u64,
    idle_ms: u64,
    idle_frames: u64,
    tiny: u64,
    least: u64,
    near: u32,
    near_ms: u64,
}

impl Settings {
    fn read(mode: u8, num: impl Fn(&str) -> Option<u64>) -> Settings {
        let two = mode >= 2;
        let three = mode == 3;
        Settings {
            headroom: num("LEILA_TEX_RESIDENCY_HEADROOM_MB").unwrap_or(700).clamp(128, 4096) * MIB,
            most: num("LEILA_TEX_RESIDENCY_MAX_MB").unwrap_or(10_000).clamp(1024, 1 << 20) * MIB,
            band: num("LEILA_TEX_RESIDENCY_BAND_MB").unwrap_or(256).clamp(32, 2048) * MIB,
            step: num("LEILA_TEX_RESIDENCY_STEP_MB").unwrap_or(if three { 4096 } else { 1024 }).clamp(64, 8192) * MIB,
            idle_ms: num("LEILA_TEX_RESIDENCY_IDLE_MS")
                .unwrap_or(if three { 60_000 } else if two { 30_000 } else { 8_000 })
                .clamp(1_000, 600_000),
            idle_frames: num("LEILA_TEX_RESIDENCY_IDLE_FRAMES")
                .unwrap_or(if three { 120 } else if two { 450 } else { 240 })
                .clamp(60, 100_000),
            tiny: num("LEILA_TEX_RESIDENCY_TINY_KB").unwrap_or(if two { 64 } else { 16 }).clamp(1, 1024) << 10,
            least: if three {
                num("LEILA_TEX_RESIDENCY_LEAST_KB").unwrap_or(0).min(1 << 20) << 10
            } else {
                num("LEILA_TEX_RESIDENCY_LEAST_KB").unwrap_or(if two { 128 } else { 256 }).clamp(16, 1 << 20) << 10
            },
            near: if two { num("LEILA_TEX_RESIDENCY_NEAR").unwrap_or(if three { 4 } else { 8 }).min(256) as u32 } else { 0 },
            near_ms: num("LEILA_TEX_RESIDENCY_NEAR_MS").unwrap_or(2_000).clamp(250, 60_000),
        }
    }
}

fn settings() -> &'static Settings {
    static S: std::sync::OnceLock<Settings> = std::sync::OnceLock::new();
    S.get_or_init(|| Settings::read(mode(), |k| std::env::var(k).ok().and_then(|v| v.trim().parse::<u64>().ok())))
}

fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LEILA_TEX_RESIDENCY").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("2") => 2,
        Ok("3") => 3,
        _ => 0,
    })
}

pub(crate) fn two() -> bool {
    static TWO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TWO.get_or_init(|| on() && mode() >= 2)
}

pub(crate) fn three() -> bool {
    static THREE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *THREE.get_or_init(|| on() && mode() == 3)
}

mod three;

pub(super) use three::{grow_three, marks_cadence, marks_read};

fn defrag_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var_os("LEILA_TEX_DEFRAG").is_some_and(|v| v == "1");
        if asked && !two() {
            tracing::warn!("LEILA_TEX_DEFRAG=1 needs LEILA_TEX_RESIDENCY=2: the texture blocks are not compacted");
        }
        asked && two() && crate::pool::on() && !crate::pagemap::on()
    })
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if mode() == 0 {
            return false;
        }
        if !leila_shader::emit::sampled_marks_on() {
            tracing::warn!(
                "texture residency (LEILA_TEX_RESIDENCY=1) needs LEILA_SAMPLED_MARKS=1: without the marks no texture's use is known; it is off"
            );
            return false;
        }
        let s = settings();
        if mode() == 3 {
            three::announce(s);
            return true;
        }
        if mode() == 2 {
            tracing::info!(
                "texture residency mode 2 (LEILA_TEX_RESIDENCY=2): the card is kept at or under its budget less {} MB (never above {} MB); over it, \
                 the textures no shader sampled, no draw read through its table and no list asked for for {} s and {} frames, and none of whose \
                 neighbours within {} slots was used in {} ms, are evicted whole, least recently used first, to {} MB under it, at most {} MB a look; \
                 each keeps a tiny copy of {} KiB at most; one read again is served first by the next texture pass; textures under {} KiB stay; \
                 texture blocks compacted: {}",
                s.headroom / MIB,
                s.most / MIB,
                s.idle_ms / 1000,
                s.idle_frames,
                s.near,
                s.near_ms,
                s.band / MIB,
                s.step / MIB,
                s.tiny >> 10,
                s.least >> 10,
                if std::env::var_os("LEILA_TEX_DEFRAG").is_some_and(|v| v == "1") { "yes (LEILA_TEX_DEFRAG=1)" } else { "no" }
            );
            return true;
        }
        tracing::info!(
            "texture residency (LEILA_TEX_RESIDENCY=1): the card is kept at or under its budget less {} MB (never above {} MB); over it, \
             the textures no shader sampled and no table showed for {} s and {} frames are evicted whole, least recently used first, \
             to {} MB under it, at most {} MB a look; each keeps a tiny copy of {} KiB at most; one read again is made whole at once",
            s.headroom / MIB,
            s.most / MIB,
            s.idle_ms / 1000,
            s.idle_frames,
            s.band / MIB,
            s.step / MIB,
            s.tiny >> 10
        );
        true
    })
}

pub(crate) fn target(budget: u64) -> u64 {
    let s = settings();
    target_for(budget, s.headroom, s.most)
}

pub(super) fn target_for(budget: u64, headroom: u64, most: u64) -> u64 {
    budget.saturating_sub(headroom).min(most)
}

pub(super) fn plan(active: bool, weighed: u64, target: u64, band: u64, pending: u64, step: u64) -> (bool, u64) {
    if !active && weighed <= target {
        return (false, 0);
    }
    match weighed.saturating_sub(target.saturating_sub(band)) {
        0 => (false, 0),
        over => (true, over.saturating_sub(pending).min(step)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) at: usize,
    pub(super) last: u64,
    pub(super) back: bool,
    pub(super) bytes: u64,
    pub(super) raw: usize,
    pub(super) base: u32,
    pub(super) watch: Vec<WatchSlot>,
}

pub(super) fn idle(last: u64, back: bool, cutoff: u64, protected: u64) -> bool {
    last <= if back { protected } else { cutoff }
}

pub(super) fn choose(mut found: Vec<Candidate>, cutoff: u64, protected: u64, need: u64) -> Vec<Candidate> {
    if need == 0 {
        return Vec::new();
    }
    found.retain(|c| idle(c.last, c.back, cutoff, protected));
    found.sort_by(|a, b| a.last.cmp(&b.last).then(b.bytes.cmp(&a.bytes)).then(a.at.cmp(&b.at)));
    let mut sum = 0u64;
    found
        .into_iter()
        .take_while(|c| {
            let more = sum < need;
            sum += c.bytes;
            more
        })
        .collect()
}

fn cutoff_frame(ring: &VecDeque<(u64, u64)>, frame: u64, now_ms: u64, ms: u64, frames: u64) -> Option<u64> {
    let by_time = super::frame_at(ring, now_ms.checked_sub(ms)?)?;
    Some(by_time.min(frame.saturating_sub(frames)))
}

struct Evicted {
    base: u32,
    old: usize,
    tiny: usize,
    tiny_frame: u64,
    frame: u64,
    watch: Vec<WatchSlot>,
}

#[derive(Default)]
struct Coming {
    base: u32,
    sampled: u64,
    seen: u64,
    made: u64,
    whole: usize,
    recorded: u64,
    watch: Vec<WatchSlot>,
}

#[derive(Default)]
struct State {
    evicted: HashMap<usize, Evicted>,
    coming: HashMap<usize, Coming>,
    back: HashMap<usize, u64>,
    ring: VecDeque<(u64, u64)>,
    active: bool,
    next_look_ms: u64,
    pending: VecDeque<(u64, u64)>,
    hosted: [u64; 3],
    last_report: u64,
    census: Census,
    last_census: u64,
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(Default::default);

static EVICTED_AT: std::sync::LazyLock<Mutex<HashSet<usize>>> = std::sync::LazyLock::new(Default::default);
static EVICTED_N: AtomicUsize = AtomicUsize::new(0);

static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
const N_EVICTED: usize = 0;
const N_BYTES: usize = 1;
const N_BACK_EARLY: usize = 2;
const N_TINY_USED: usize = 3;
const N_TINY_DONE: usize = 4;
const N_TINY_FRAMES: usize = 5;
const N_TINY_MOST: usize = 6;
const N_LOOKS: usize = 7;
const N_IDLE: usize = 8;
const N_UNKNOWN: usize = 9;
const N_USED: usize = 10;

pub(crate) fn evicted_tiny(this: This) -> bool {
    !this.is_null()
        && EVICTED_N.load(Relaxed) > 0
        && EVICTED_AT.lock().unwrap_or_else(|e| e.into_inner()).contains(&(this as usize))
}

pub(crate) fn watching() -> bool {
    EVICTED_N.load(Relaxed) > 0
}

pub(crate) fn poke() {
    if EVICTED_N.load(Relaxed) == 0 {
        return;
    }
    let (lock, cv) = &WAKE;
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
    cv.notify_one();
}

fn set_evicted(at: usize, evicted: bool) {
    let mut set = EVICTED_AT.lock().unwrap_or_else(|e| e.into_inner());
    if evicted {
        set.insert(at);
    } else {
        set.remove(&at);
    }
    EVICTED_N.store(set.len(), Relaxed);
}

pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !on() {
        return;
    }
    STARTED.call_once(|| {
        if three() {
            three::start();
            return;
        }
        if two() {
            start_two();
            return;
        }
        let spawned = std::thread::Builder::new().name("leila-texres".into()).spawn(|| {
            loop {
                {
                    let (lock, cv) = &WAKE;
                    let mut woken = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if !*woken {
                        woken = cv
                            .wait_timeout(woken, std::time::Duration::from_millis(TICK_MS))
                            .map_or_else(|e| e.into_inner().0, |(g, _)| g);
                    }
                    *woken = false;
                }
                tick();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "texture residency: no thread, nothing is evicted");
        }
    });
}

fn tick() {
    if two() {
        tick_two();
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let frame = crate::frame::current();
    let now_ms = crate::host::now_ms();
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.ring.back().is_none_or(|&(_, ms)| now_ms >= ms + 250) {
        st.ring.push_back((frame, now_ms));
    }
    while st.ring.len() > 480 {
        st.ring.pop_front();
    }
    regrow(&mut st, frame);
    shown_whole(&mut st, frame);
    let s = *settings();
    let cutoff = cutoff_frame(&st.ring, frame, now_ms, s.idle_ms, s.idle_frames);
    let protected = cutoff_frame(&st.ring, frame, now_ms, s.idle_ms * PROTECT, s.idle_frames * PROTECT);
    if let Some(protected) = protected {
        st.back.retain(|_, &mut at| at > protected);
    }
    st.pending.retain(|&(ms, _)| now_ms < ms + PENDING_MS);
    let memory = host.video_memory();
    let weighed = memory.map(|m| super::queue_use(Some(m), m[1]));
    if frame >= st.last_report + REPORT_FRAMES {
        let first = st.last_report == 0;
        st.last_report = frame;
        if !first {
            drop(st);
            let hosted = count_hosted();
            st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.hosted = hosted;
            report(&st, memory, weighed, frame);
            if two() {
                report_two(&st, frame);
            }
        }
    }
    if now_ms < st.next_look_ms {
        return;
    }
    let (Some([budget, ..]), Some(weighed)) = (memory, weighed) else { return };
    let pending = st.pending.iter().map(|&(_, b)| b).sum();
    let (active, need) = plan(st.active, weighed, target(budget), s.band, pending, s.step);
    st.active = active;
    if need == 0 {
        return;
    }
    st.next_look_ms = now_ms + LOOK_MS;
    let (Some(cutoff), Some(protected)) = (cutoff, protected) else { return };
    COUNTS[N_LOOKS].fetch_add(1, Relaxed);
    let skip: HashSet<usize> = st.evicted.keys().chain(st.coming.keys()).copied().collect();
    let back: HashMap<usize, u64> = st.back.clone();
    drop(st);
    let found = look(&skip, &s);
    let raws: HashSet<usize> = found.iter().map(|c| c.2).collect();
    let uses = crate::descriptor::last_use(&raws, frame, cutoff + 1);
    let mut candidates = Vec::new();
    for (at, used, raw, bytes, base) in found {
        let Some(u) = uses.get(&raw) else {
            continue;
        };
        if u.unknown {
            COUNTS[N_UNKNOWN].fetch_add(1, Relaxed);
            continue;
        }
        let back_at = back.get(&at).copied();
        let last = u.last.max(used).max(back_at.unwrap_or(0));
        if idle(last, back_at.is_some(), cutoff, protected) {
            COUNTS[N_IDLE].fetch_add(1, Relaxed);
        } else {
            COUNTS[N_USED].fetch_add(1, Relaxed);
        }
        candidates.push(Candidate { at, last, back: back_at.is_some(), bytes, raw, base, watch: u.watch.clone() });
    }
    let chosen = choose(candidates, cutoff, protected, need);
    let evicted = evict(chosen, frame, &s);
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut bytes = 0;
    for (at, e, b) in evicted {
        bytes += b;
        st.back.remove(&at);
        st.evicted.insert(at, e);
    }
    if bytes > 0 {
        st.pending.push_back((now_ms, bytes));
    }
}

fn targets() -> HashSet<u64> {
    TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect()
}

fn may_evict(at: usize, r: &Resource, targets: &HashSet<u64>, s: &Settings) -> Option<(u64, usize, u32)> {
    may_evict_why(at, r, targets, s).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Not {
    Other = 0,
    Unplaced = 1,
    Written = 2,
    Busy = 3,
    Held = 4,
    Tiled = 5,
    Small = 6,
    NoTiny = 7,
}

pub(super) const NOTS: usize = 8;

fn may_evict_why(at: usize, r: &Resource, targets: &HashSet<u64>, s: &Settings) -> Result<(u64, usize, u32), Not> {
    if !fills(&r.desc) || r.host.small.load(Relaxed) != 0 {
        return Err(Not::Other);
    }
    if !r.host.placed.load(Relaxed) {
        return Err(Not::Unplaced);
    }
    if crate::texture::host_wrote(at) || targets.contains(&(r.data() as u64)) {
        return Err(Not::Written);
    }
    let made = r.host.made.try_lock().map_err(|_| Not::Busy)?;
    let (host, _) = made.as_ref().ok_or(Not::Other)?;
    if std::sync::Arc::strong_count(host) != 1 {
        return Err(Not::Held);
    }
    if host.tiled.is_some() || host.aliased_rt.is_some() {
        return Err(Not::Tiled);
    }
    if host.bytes < s.least {
        return Err(Not::Small);
    }
    let base = small_base(&r.desc, s.tiny);
    if base <= host.base {
        return Err(Not::NoTiny);
    }
    Ok((host.bytes, windows::core::Interface::as_raw(&host.texture) as usize, base))
}

fn look(skip: &HashSet<usize>, s: &Settings) -> Vec<(usize, u64, usize, u64, u32)> {
    let targets = targets();
    let mut out = Vec::new();
    let mut from = 0usize;
    loop {
        let all = textures();
        let (part, next) = table_part(&all, from, PART);
        for at in part {
            if skip.contains(&at) {
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            if let Some((bytes, raw, base)) = may_evict(at, r, &targets, s) {
                out.push((at, r.host.used.load(Relaxed) >> 32, raw, bytes, base));
            }
        }
        drop(all);
        match next {
            Some(next) => from = next,
            None => break,
        }
    }
    out
}

fn count_hosted() -> [u64; 3] {
    let mut hosted = [0u64; 3];
    let mut from = 0usize;
    loop {
        let all = textures();
        let (part, next) = table_part(&all, from, PART);
        for at in part {
            let r = unsafe { &*(at as *const Resource) };
            if fills(&r.desc) && r.host.made.try_lock().is_ok_and(|m| m.is_some()) {
                hosted[0] += 1;
                hosted[if r.host.small.load(Relaxed) == 0 { 1 } else { 2 }] += 1;
            }
        }
        drop(all);
        match next {
            Some(next) => from = next,
            None => break,
        }
    }
    hosted
}

fn evict(chosen: Vec<Candidate>, frame: u64, s: &Settings) -> Vec<(usize, Evicted, u64)> {
    let mut out = Vec::new();
    if chosen.is_empty() {
        return out;
    }
    let targets = targets();
    let mut rest = chosen.into_iter().peekable();
    while rest.peek().is_some() {
        let all = textures();
        let began = std::time::Instant::now();
        for c in rest.by_ref() {
            if all.contains(&c.at) {
                let r = unsafe { &*(c.at as *const Resource) };
                if let Some(e) = evict_one(&c, r, &targets, frame, s) {
                    out.push((c.at, e, c.bytes));
                }
            }
            if began.elapsed().as_millis() >= HOLD_MS {
                break;
            }
        }
        drop(all);
        std::thread::yield_now();
    }
    let bytes: u64 = out.iter().map(|(.., b)| b).sum();
    COUNTS[N_EVICTED].fetch_add(out.len() as u64, Relaxed);
    COUNTS[N_BYTES].fetch_add(bytes, Relaxed);
    out
}

fn evict_one(c: &Candidate, r: &Resource, targets: &HashSet<u64>, frame: u64, s: &Settings) -> Option<Evicted> {
    if may_evict(c.at, r, targets, s) != Some((c.bytes, c.raw, c.base)) {
        return None;
    }
    let asked = if two() { r.host.asked.load(Relaxed) } else { r.host.used.load(Relaxed) >> 32 };
    if asked > c.last {
        return None;
    }
    let mut made = r.host.made.try_lock().ok()?;
    let same = made.as_ref().is_some_and(|(host, _)| {
        std::sync::Arc::strong_count(host) == 1 && windows::core::Interface::as_raw(&host.texture) as usize == c.raw
    });
    if !same {
        return None;
    }
    r.host.small.store(c.base, Relaxed);
    set_evicted(c.at, true);
    crate::texture::unstage(c.at as This);
    r.host.grown.store(true, Relaxed);
    let old = made.take();
    drop(made);
    if let Some(old) = old {
        if crate::pagemap::on() {
            super::pagemap_host(r, false);
        }
        REPLACED.lock().unwrap_or_else(|e| e.into_inner()).push((crate::host::moment(), old));
    }
    super::remade_due(r);
    Some(Evicted { base: c.base, old: c.raw, tiny: 0, tiny_frame: 0, frame, watch: c.watch.clone() })
}

fn regrow(st: &mut State, frame: u64) {
    if st.evicted.is_empty() {
        return;
    }
    let mut asked: Vec<(usize, u64)> = Vec::new();
    {
        let all = if two() {
            super::textures()
        } else {
            let Ok(all) = super::TEXTURES.try_lock() else { return };
            all
        };
        let mut gone = Vec::new();
        for (&at, e) in st.evicted.iter_mut() {
            if !all.contains(&at) {
                gone.push(at);
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            if r.host.small.load(Relaxed) != e.base {
                gone.push(at);
                continue;
            }
            if three() && e.tiny != 0 {
                if r.host.asked.load(Relaxed) > e.tiny_frame + three::ASKED_AFTER {
                    asked.push((at, r.host.asked.load(Relaxed)));
                }
                continue;
            }
            if let Ok(made) = r.host.made.try_lock()
                && let Some((host, _)) = made.as_ref()
            {
                let raw = windows::core::Interface::as_raw(&host.texture) as usize;
                if e.tiny != raw {
                    e.tiny = raw;
                    e.tiny_frame = frame;
                }
                let used = if two() { r.host.asked.load(Relaxed) } else { r.host.used.load(Relaxed) >> 32 };
                let after = if three() { three::ASKED_AFTER } else { ASKED_AFTER };
                if used > e.tiny_frame + after {
                    asked.push((at, used));
                }
            }
        }
        for at in gone {
            st.evicted.remove(&at);
            set_evicted(at, false);
        }
    }
    for (&at, e) in st.evicted.iter() {
        let raws = [e.old, e.tiny];
        if let Some((used, raw)) = crate::descriptor::watched_use(&e.watch, &raws[..1 + usize::from(e.tiny != 0)], e.frame, frame)
        {
            asked.push((at, if e.tiny != 0 && raw == e.tiny { used.max(1) } else { 0 }));
        }
    }
    if asked.is_empty() {
        return;
    }
    let mut grew = 0u64;
    let mut back_bytes = 0u64;
    let mut requeue: Vec<WatchSlot> = Vec::new();
    {
        let all = if two() {
            super::textures()
        } else {
            let Ok(all) = super::TEXTURES.try_lock() else { return };
            all
        };
        for (at, sampled) in asked {
            let Some(e) = st.evicted.get(&at) else { continue };
            if !all.contains(&at) {
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            let Ok(mut made) = r.host.made.try_lock() else { continue };
            let base = e.base;
            if r.host.small.load(Relaxed) != base {
                st.evicted.remove(&at);
                set_evicted(at, false);
                continue;
            }
            r.host.small.store(0, Relaxed);
            if made.as_ref().is_some_and(|(host, _)| host.base > 0) {
                crate::texture::unstage(at as This);
                r.host.grown.store(true, Relaxed);
                if let Some(old) = made.take() {
                    if crate::pagemap::on() {
                        super::pagemap_host(r, false);
                    }
                    REPLACED.lock().unwrap_or_else(|e| e.into_inner()).push((crate::host::moment(), old));
                }
                drop(made);
                super::remade_due(r);
            }
            let tiny_shown = st.evicted.get(&at).is_some_and(|e| e.tiny != 0);
            let e_watch = if three() { st.evicted.get(&at).map(|e| e.watch.clone()) } else { None };
            if two()
                && let Some(e) = st.evicted.get(&at)
            {
                requeue.extend(e.watch.iter().copied());
            }
            st.evicted.remove(&at);
            set_evicted(at, false);
            st.back.insert(at, frame.max(1));
            if three() {
                back_bytes += super::quality::whole_bytes(r).unwrap_or(0);
            }
            if sampled > 0 && tiny_shown {
                COUNTS[N_TINY_USED].fetch_add(1, Relaxed);
                let watch = if three() { e_watch.unwrap_or_default() } else { Vec::new() };
                st.coming.insert(at, Coming { base, sampled, seen: frame, watch, ..Coming::default() });
            } else {
                COUNTS[N_BACK_EARLY].fetch_add(1, Relaxed);
            }
            grew += 1;
        }
    }
    if !requeue.is_empty() {
        urgent_add(&requeue);
        for w in &requeue {
            crate::descriptor::sampled_again(w.heap, w.index);
        }
    }
    if grew > 0 {
        crate::descriptor::hurry_residency();
    }
    if three() && grew > 0 {
        three::came_back(back_bytes, frame);
    }
}

fn shown_whole(st: &mut State, frame: u64) {
    if st.coming.is_empty() {
        return;
    }
    let all = if two() {
        super::textures()
    } else {
        let Ok(all) = super::TEXTURES.try_lock() else { return };
        all
    };
    st.coming.retain(|&at, c| {
        if !all.contains(&at) {
            return false;
        }
        let r = unsafe { &*(at as *const Resource) };
        let Ok(made) = r.host.made.try_lock() else { return true };
        let whole = made
            .as_ref()
            .is_some_and(|(host, _)| host.base < c.base && !host.grown.load(Relaxed));
        if whole {
            let frames = frame.saturating_sub(c.sampled);
            COUNTS[N_TINY_DONE].fetch_add(1, Relaxed);
            COUNTS[N_TINY_FRAMES].fetch_add(frames, Relaxed);
            COUNTS[N_TINY_MOST].fetch_max(frames, Relaxed);
        }
        !whole
    });
}

fn report(st: &State, memory: Option<[u64; 4]>, weighed: Option<u64>, frame: u64) {
    static LAST: Mutex<[u64; 11]> = Mutex::new([0; 11]);
    let totals = COUNTS.each_ref().map(|c| c.load(Relaxed));
    COUNTS[N_TINY_MOST].store(0, Relaxed);
    let before = std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), totals);
    let d: [u64; 11] = std::array::from_fn(|i| if i == N_TINY_MOST { totals[i] } else { totals[i].wrapping_sub(before[i]) });
    let [budget, used, ..] = memory.unwrap_or_default();
    let target = target(budget);
    let free = crate::pool::texture_room();
    let waiting_tiny = st.coming.values().filter(|c| c.sampled > 0).count();
    let [hosted, whole, small] = st.hosted;
    tracing::info!(
        "texture residency (LEILA_TEX_RESIDENCY={}), last {REPORT_FRAMES} frames to frame {frame}: card {} MB in use, weighed {} MB \
         ({} MB free in texture blocks) against a target of {} MB (budget {} MB){}; textures with a host copy {hosted}: whole {whole}, \
         small {small}, evicted to tiny now {}; evicted this period {} ({} MB freed), back before their tiny copy was shown {}; \
         tiny copies sampled {} (shown whole since {} after {:.1} frames on average, {} at most; {waiting_tiny} still tiny); \
         looks {}: idle {} , used lately {}, use not known {}; waiting to grow (LEILA_SMALL_WHEN_FULL) {}",
        mode(),
        used / MIB,
        weighed.unwrap_or(0) / MIB,
        free / MIB,
        target / MIB,
        budget / MIB,
        if weighed.is_some_and(|w| w > target) { ", over it" } else { "" },
        st.evicted.len(),
        d[N_EVICTED],
        d[N_BYTES] / MIB,
        d[N_BACK_EARLY],
        d[N_TINY_USED],
        d[N_TINY_DONE],
        d[N_TINY_FRAMES] as f64 / d[N_TINY_DONE].max(1) as f64,
        d[N_TINY_MOST],
        d[N_LOOKS],
        d[N_IDLE],
        d[N_USED],
        d[N_UNKNOWN],
        super::small_waiting(),
    );
}

const CENSUS_FRAMES: u64 = 300;

struct Seen {
    at: usize,
    raw: usize,
    bytes: u64,
    base: u32,
    asked: u64,
    used: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    Unknown = 0,
    Marked = 1,
    TableRead = 2,
    Asked = 3,
    Spanned = 4,
    MadeSlot = 5,
    NoSlot = 6,
    Idle = 7,
}

const WHYS: usize = 8;

pub(super) fn why(slots: Option<&crate::descriptor::LastUse>, asked: u64, used: u64, cut: u64) -> Why {
    if slots.is_some_and(|u| u.unknown) {
        return Why::Unknown;
    }
    if let Some(u) = slots {
        if u.marked > cut {
            return Why::Marked;
        }
        if u.table_read > cut {
            return Why::TableRead;
        }
    }
    if asked > cut {
        return Why::Asked;
    }
    match slots {
        Some(u) if u.table_spanned > cut => Why::Spanned,
        _ if used > cut => Why::MadeSlot,
        None => Why::NoSlot,
        Some(_) => Why::Idle,
    }
}

#[derive(Clone, Copy, Default)]
struct Census {
    long: [(u64, u64); WHYS],
    short: [(u64, u64); WHYS],
    under_least: (u64, u64),
    near_kept: u64,
    frame: u64,
}

impl Census {
    fn sampled(set: &[(u64, u64); WHYS]) -> (u64, u64) {
        let m = set[Why::Marked as usize];
        let t = set[Why::TableRead as usize];
        (m.0 + t.0, m.1 + t.1)
    }
}

pub(super) fn choose_two(
    mut found: Vec<Candidate>,
    cutoff: u64,
    protected: u64,
    need: u64,
    mut near: impl FnMut(&Candidate) -> bool,
) -> (Vec<Candidate>, u64) {
    if need == 0 {
        return (Vec::new(), 0);
    }
    found.retain(|c| idle(c.last, c.back, cutoff, protected));
    found.sort_by(|a, b| a.last.cmp(&b.last).then(b.bytes.cmp(&a.bytes)).then(a.at.cmp(&b.at)));
    let (mut sum, mut kept) = (0u64, 0u64);
    let mut out = Vec::new();
    for c in found {
        if sum >= need {
            break;
        }
        if near(&c) {
            kept += 1;
            continue;
        }
        sum += c.bytes;
        out.push(c);
    }
    (out, kept)
}

fn start_two() {
    let looks = std::thread::Builder::new().name("leila-texres".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(TICK_MS));
            tick();
        }
    });
    let backs = std::thread::Builder::new().name("leila-texres-back".into()).spawn(|| {
        loop {
            {
                let (lock, cv) = &WAKE;
                let mut woken = lock.lock().unwrap_or_else(|e| e.into_inner());
                if !*woken {
                    woken = cv
                        .wait_timeout(woken, std::time::Duration::from_millis(TICK_MS))
                        .map_or_else(|e| e.into_inner().0, |(g, _)| g);
                }
                *woken = false;
            }
            let frame = crate::frame::current();
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            regrow(&mut st, frame);
            shown_whole(&mut st, frame);
        }
    });
    if let Err(e) = looks.and(backs) {
        tracing::warn!(error = %e, "texture residency: no thread, nothing is evicted");
    }
}

fn tick_two() {
    let Some(host) = crate::host::host() else { return };
    let frame = crate::frame::current();
    let now_ms = crate::host::now_ms();
    if defrag_on() {
        defrag_tick(host, frame, now_ms);
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.ring.back().is_none_or(|&(_, ms)| now_ms >= ms + 250) {
        st.ring.push_back((frame, now_ms));
    }
    let s = *settings();
    let points = ((s.idle_ms * PROTECT + 60_000) / 250) as usize;
    while st.ring.len() > points.max(480) {
        st.ring.pop_front();
    }
    let cutoff = cutoff_frame(&st.ring, frame, now_ms, s.idle_ms, s.idle_frames);
    let protected = cutoff_frame(&st.ring, frame, now_ms, s.idle_ms * PROTECT, s.idle_frames * PROTECT);
    let short = cutoff_frame(&st.ring, frame, now_ms, 8_000, 240);
    let near = cutoff_frame(&st.ring, frame, now_ms, s.near_ms, 0);
    if let Some(protected) = protected {
        st.back.retain(|_, &mut at| at > protected);
    }
    st.pending.retain(|&(ms, _)| now_ms < ms + PENDING_MS);
    let memory = host.video_memory();
    let weighed = memory.map(|m| super::queue_use(Some(m), m[1]));
    if frame >= st.last_report + REPORT_FRAMES {
        let first = st.last_report == 0;
        st.last_report = frame;
        if !first {
            drop(st);
            let hosted = count_hosted();
            st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.hosted = hosted;
            report(&st, memory, weighed, frame);
            report_two(&st, frame);
        }
    }
    let (Some([budget, ..]), Some(weighed)) = (memory, weighed) else { return };
    let target = target(budget);
    let skip: HashSet<usize> = st.evicted.keys().chain(st.coming.keys()).copied().collect();
    if now_ms < st.next_look_ms {
        return;
    }
    let pending = st.pending.iter().map(|&(_, b)| b).sum();
    let (active, need) = plan(st.active, weighed, target, s.band, pending, s.step);
    st.active = active;
    let census_due = frame >= st.last_census + CENSUS_FRAMES;
    if need == 0 && !census_due {
        return;
    }
    st.next_look_ms = now_ms + LOOK_MS;
    let Some(cutoff) = cutoff else { return };
    let protected = protected.unwrap_or(0);
    st.last_census = frame;
    if need > 0 {
        COUNTS[N_LOOKS].fetch_add(1, Relaxed);
    }
    let back: HashMap<usize, u64> = st.back.clone();
    drop(st);
    let found = look_two(&skip, &s);
    let raws: HashSet<usize> = found.iter().map(|f| f.raw).collect();
    let uses = crate::descriptor::last_use(&raws, frame, cutoff + 1);
    let mut census = Census { frame, ..Census::default() };
    let mut candidates = Vec::new();
    for f in found {
        let u = uses.get(&f.raw);
        let long = why(u, f.asked, f.used, cutoff) as usize;
        census.long[long].0 += 1;
        census.long[long].1 += f.bytes;
        if let Some(short) = short {
            let short = why(u, f.asked, f.used, short) as usize;
            census.short[short].0 += 1;
            census.short[short].1 += f.bytes;
        }
        if f.base == 0 {
            continue;
        }
        if f.bytes < s.least {
            census.under_least.0 += 1;
            census.under_least.1 += f.bytes;
            continue;
        }
        let Some(u) = u else { continue };
        if need == 0 {
            continue;
        }
        if u.unknown {
            COUNTS[N_UNKNOWN].fetch_add(1, Relaxed);
            continue;
        }
        let back_at = back.get(&f.at).copied();
        let last = u.sampled().max(f.asked).max(back_at.unwrap_or(0));
        if idle(last, back_at.is_some(), cutoff, protected) {
            COUNTS[N_IDLE].fetch_add(1, Relaxed);
        } else {
            COUNTS[N_USED].fetch_add(1, Relaxed);
        }
        candidates.push(Candidate {
            at: f.at,
            last,
            back: back_at.is_some(),
            bytes: f.bytes,
            raw: f.raw,
            base: f.base,
            watch: u.watch.clone(),
        });
    }
    let (chosen, kept) = choose_two(candidates, cutoff, protected, need, |c| {
        near.is_some_and(|n| crate::descriptor::neighbours_used(&c.watch, s.near, n, frame))
    });
    census.near_kept = kept;
    let evicted = evict(chosen, frame, &s);
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.census = census;
    let mut bytes = 0;
    for (at, e, b) in evicted {
        bytes += b;
        st.back.remove(&at);
        st.evicted.insert(at, e);
    }
    if bytes > 0 {
        st.pending.push_back((now_ms, bytes));
    } else {
        st.next_look_ms = now_ms + LOOK_IDLE_MS;
    }
}

const LOOK_IDLE_MS: u64 = 4_000;

fn look_two(skip: &HashSet<usize>, s: &Settings) -> Vec<Seen> {
    let targets = targets();
    let any = Settings { least: 0, ..*s };
    let mut out = Vec::new();
    let mut from = 0usize;
    loop {
        let all = textures();
        let (part, next) = table_part(&all, from, PART_TWO);
        for at in part {
            if skip.contains(&at) {
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            if !fills(&r.desc) || r.host.small.load(Relaxed) != 0 {
                continue;
            }
            let (raw, bytes) = {
                let Ok(made) = r.host.made.try_lock() else { continue };
                let Some((host, _)) = made.as_ref() else { continue };
                if host.tiled.is_some() {
                    continue;
                }
                (windows::core::Interface::as_raw(&host.texture) as usize, host.bytes)
            };
            let base = may_evict(at, r, &targets, &any).filter(|&(_, r2, _)| r2 == raw).map_or(0, |(.., base)| base);
            out.push(Seen {
                at,
                raw,
                bytes,
                base,
                asked: r.host.asked.load(Relaxed),
                used: r.host.used.load(Relaxed) >> 32,
            });
        }
        drop(all);
        std::thread::yield_now();
        match next {
            Some(next) => from = next,
            None => break,
        }
    }
    out
}

const PART_TWO: usize = 1024;

#[derive(Default)]
struct Urgent {
    slots: Vec<(u64, u32)>,
    tries: HashMap<(u64, u32), u32>,
}

static URGENT: std::sync::LazyLock<Mutex<Urgent>> = std::sync::LazyLock::new(Default::default);
static URGENT_N: AtomicUsize = AtomicUsize::new(0);
const URGENT_TRIES: u32 = 32;

static URGENT_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn urgent_add(slots: &[WatchSlot]) {
    let mut u = URGENT.lock().unwrap_or_else(|e| e.into_inner());
    for w in slots {
        u.tries.remove(&(w.heap_id, w.index));
        if !u.slots.contains(&(w.heap_id, w.index)) {
            u.slots.push((w.heap_id, w.index));
            URGENT_COUNTS[0].fetch_add(1, Relaxed);
        }
    }
    URGENT_N.store(u.slots.len(), Relaxed);
}

pub(super) fn urgent(heap_id: u64) -> Vec<u32> {
    if URGENT_N.load(Relaxed) == 0 {
        return Vec::new();
    }
    let mut u = URGENT.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    u.slots.retain(|&(h, index)| {
        if h == heap_id {
            out.push(index);
            false
        } else {
            true
        }
    });
    URGENT_N.store(u.slots.len(), Relaxed);
    out
}

pub(super) fn urgent_again(heap_id: u64, slots: Vec<u32>) {
    let mut u = URGENT.lock().unwrap_or_else(|e| e.into_inner());
    for index in slots {
        let tries = u.tries.entry((heap_id, index)).or_insert(0);
        *tries += 1;
        if *tries <= URGENT_TRIES {
            if !u.slots.contains(&(heap_id, index)) {
                u.slots.push((heap_id, index));
            }
        } else {
            u.tries.remove(&(heap_id, index));
            URGENT_COUNTS[2].fetch_add(1, Relaxed);
        }
    }
    if u.tries.len() > 4096 {
        u.tries.clear();
    }
    URGENT_N.store(u.slots.len(), Relaxed);
}

fn report_two(st: &State, frame: u64) {
    static LAST: Mutex<([u64; 3], [u64; 4])> = Mutex::new(([0; 3], [0; 4]));
    let urgent = URGENT_COUNTS.each_ref().map(|c| c.load(Relaxed));
    let defrag = DEFRAG_COUNTS.each_ref().map(|c| c.load(Relaxed));
    let (u0, d0) = std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), (urgent, defrag));
    let c = &st.census;
    let mb = |b: u64| b / MIB;
    let part = |set: &[(u64, u64); WHYS], why: Why| {
        let (n, b) = set[why as usize];
        format!("{} MB ({n})", mb(b))
    };
    let (sampled_n, sampled_b) = Census::sampled(&c.long);
    let (_, sampled_short) = Census::sampled(&c.short);
    let kept_long = sampled_b + c.long[Why::Asked as usize].1 + c.long[Why::Unknown as usize].1;
    let all: u64 = c.long.iter().map(|&(_, b)| b).sum();
    let s = settings();
    let (slack, _) = crate::pool::texture_blocks_sparse(0, 0);
    tracing::info!(
        "texture residency mode {m} (LEILA_TEX_RESIDENCY={m}), census of frame {} (frame {frame}): title textures with a whole host copy {} MB; \
         used over the last {} s: sampled by a shader {}, read through a draw's table {}, asked for by a list {}, use not known {}; \
         not used: only spanned by a table {} and only asked for to make a slot {} (mode 1 counted both as used), no slot {}, idle {}; \
         THE SAMPLED SET: {} MB ({sampled_n} textures) over {} s, {} MB over 8 s; kept as used {} MB; evictable but under {} KiB {} MB ({}); \
         kept for their neighbours {}; slots served first by the pass: asked {}, given up {}; evicted to tiny now {} (tiny copies {} MB at most); \
         texture blocks: {} MB free in blocks that hold something, moved {} ({} MB), moves dropped as used meanwhile {}",
        c.frame,
        mb(all),
        s.idle_ms / 1000,
        part(&c.long, Why::Marked),
        part(&c.long, Why::TableRead),
        part(&c.long, Why::Asked),
        part(&c.long, Why::Unknown),
        part(&c.long, Why::Spanned),
        part(&c.long, Why::MadeSlot),
        part(&c.long, Why::NoSlot),
        part(&c.long, Why::Idle),
        mb(sampled_b),
        s.idle_ms / 1000,
        mb(sampled_short),
        mb(kept_long),
        s.least >> 10,
        mb(c.under_least.1),
        c.under_least.0,
        c.near_kept,
        urgent[0].wrapping_sub(u0[0]),
        urgent[2].wrapping_sub(u0[2]),
        st.evicted.len(),
        mb(st.evicted.len() as u64 * s.tiny),
        mb(slack),
        defrag[0].wrapping_sub(d0[0]),
        mb(defrag[1].wrapping_sub(d0[1])),
        defrag[2].wrapping_sub(d0[2]),
        m = mode(),
    );
}

pub(super) const DEFRAG_FRAME_BYTES: u64 = 48 << 20;
const DEFRAG_FRAME_MOVES: usize = 64;
const DEFRAG_PER_MILLE: u64 = 500;
const DEFRAG_BLOCKS: usize = 4;
const DEFRAG_SLACK: u64 = 256 << 20;
const DEFRAG_PLANNED_BYTES: u64 = 256 << 20;
const DEFRAG_EVERY_MS: u64 = 1_000;

struct Move {
    at: usize,
    raw: usize,
    old: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    new: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    bytes: u64,
    used: u64,
    state: u32,
}

#[derive(Default)]
struct Defrag {
    planned: VecDeque<Move>,
    planned_bytes: u64,
    recorded: Vec<Move>,
    flying: Vec<(u64, Vec<Move>)>,
    next_ms: u64,
}

static DEFRAG: std::sync::LazyLock<Mutex<Defrag>> = std::sync::LazyLock::new(Default::default);

static DEFRAG_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn defrag_plan(skip: &HashSet<usize>, frame: u64, now_ms: u64) {
    {
        let mut d = DEFRAG.lock().unwrap_or_else(|e| e.into_inner());
        if now_ms < d.next_ms || d.planned_bytes >= DEFRAG_PLANNED_BYTES / 2 {
            return;
        }
        d.next_ms = now_ms + DEFRAG_EVERY_MS;
    }
    let (slack, sparse) = crate::pool::texture_blocks_sparse(DEFRAG_PER_MILLE, DEFRAG_BLOCKS);
    if slack < DEFRAG_SLACK || sparse.is_empty() {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let sparse: HashSet<(usize, usize)> = sparse.into_iter().map(|(b, _)| b).collect();
    let flying: HashSet<usize> = {
        let d = DEFRAG.lock().unwrap_or_else(|e| e.into_inner());
        d.planned.iter().chain(d.recorded.iter()).chain(d.flying.iter().flat_map(|(_, m)| m.iter())).map(|m| m.at).collect()
    };
    let mut found = Vec::new();
    let mut from = 0usize;
    loop {
        let all = textures();
        let (part, next) = table_part(&all, from, PART_TWO);
        for at in part {
            if skip.contains(&at) || flying.contains(&at) {
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            if !fills(&r.desc)
                || r.host.small.load(Relaxed) != 0
                || r.host.asked.load(Relaxed) + 2 > frame
                || crate::texture::host_wrote(at)
            {
                continue;
            }
            let Ok(made) = r.host.made.try_lock() else { continue };
            let Some((h, twin)) = made.as_ref() else { continue };
            if twin.is_some()
                || std::sync::Arc::strong_count(h) != 1
                || h.tiled.is_some()
                || h.aliased_rt.is_some()
                || h.grown.load(Relaxed)
            {
                continue;
            }
            let Some(block) = crate::pool::block_of(&h.texture).filter(|b| sparse.contains(b)) else { continue };
            found.push((at, windows::core::Interface::as_raw(&h.texture) as usize, h.texture.clone(), h.bytes, r.host.used.load(Relaxed), block));
        }
        drop(all);
        std::thread::yield_now();
        match next {
            Some(next) => from = next,
            None => break,
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.3));
    let mut planned = Vec::new();
    let mut bytes = 0;
    for (at, raw, old, len, used, block) in found {
        if bytes >= DEFRAG_PLANNED_BYTES {
            break;
        }
        if crate::texture::staged_memory(at as This).is_some() {
            continue;
        }
        let desc = unsafe { old.GetDesc() };
        let Some(new) = (unsafe {
            crate::pool::texture_moved(
                &host.device,
                &raw const desc,
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_DEST,
                block,
            )
        }) else {
            continue;
        };
        crate::host::name(&new, || format!("texture {}x{} (moved out of a sparse block)", desc.Width, desc.Height));
        bytes += len;
        planned.push(Move { at, raw, old, new, bytes: len, used, state: 0 });
    }
    if planned.is_empty() {
        return;
    }
    DEFRAG_COUNTS[3].fetch_add(planned.len() as u64, Relaxed);
    let mut d = DEFRAG.lock().unwrap_or_else(|e| e.into_inner());
    d.planned_bytes += bytes;
    d.planned.extend(planned);
}

fn defrag_still(m: &Move, all: &std::collections::BTreeSet<usize>) -> Option<u32> {
    if !all.contains(&m.at) {
        return None;
    }
    let r = unsafe { &*(m.at as *const Resource) };
    if r.host.used.load(Relaxed) != m.used || r.host.small.load(Relaxed) != 0 {
        return None;
    }
    let made = r.host.made.try_lock().ok()?;
    let (h, twin) = made.as_ref()?;
    let same = twin.is_none()
        && std::sync::Arc::strong_count(h) == 1
        && windows::core::Interface::as_raw(&h.texture) as usize == m.raw
        && !h.grown.load(Relaxed);
    (same && crate::texture::staged_memory(m.at as This).is_none()).then(|| h.state.load(Relaxed))
}

pub(super) fn defrag_on_present(
    host: &crate::host::Host,
    list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    _frame: u64,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    if !defrag_on() {
        return false;
    }
    let _ = host;
    let Ok(mut d) = DEFRAG.try_lock() else { return false };
    if d.planned.is_empty() {
        return false;
    }
    let Ok(all) = super::TEXTURES.try_lock() else { return false };
    let transition = |resource: &ID3D12Resource, before: u32, after: u32| D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: D3D12_RESOURCE_STATES(before as i32),
                StateAfter: D3D12_RESOURCE_STATES(after as i32),
            }),
        },
    };
    let copy_source = D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32;
    let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST.0 as u32;
    let mut bytes = 0u64;
    let mut recorded = Vec::new();
    while let Some(mut m) = d.planned.pop_front() {
        if recorded.len() >= DEFRAG_FRAME_MOVES || !recorded.is_empty() && bytes + m.bytes > DEFRAG_FRAME_BYTES {
            d.planned.push_front(m);
            break;
        }
        d.planned_bytes = d.planned_bytes.saturating_sub(m.bytes);
        let Some(state) = defrag_still(&m, &all) else {
            DEFRAG_COUNTS[2].fetch_add(1, Relaxed);
            continue;
        };
        m.state = state;
        let mut before = Vec::with_capacity(1);
        if state != copy_source {
            before.push(transition(&m.old, state, copy_source));
        }
        let mut after = vec![transition(&m.new, copy_dest, state)];
        if state != copy_source {
            after.push(transition(&m.old, copy_source, state));
        }
        unsafe {
            if !before.is_empty() {
                list.ResourceBarrier(&before);
            }
            list.CopyResource(&m.new, &m.old);
            if state != copy_dest {
                list.ResourceBarrier(&after[..]);
            } else if after.len() > 1 {
                list.ResourceBarrier(&after[1..]);
            }
        }
        bytes += m.bytes;
        recorded.push(m);
    }
    if recorded.is_empty() {
        return false;
    }
    d.recorded.extend(recorded);
    true
}

pub(super) fn defrag_sent(fence: u64) {
    let mut d = DEFRAG.lock().unwrap_or_else(|e| e.into_inner());
    let recorded = std::mem::take(&mut d.recorded);
    if !recorded.is_empty() {
        d.flying.push((fence, recorded));
    }
}

fn defrag_land(host: &crate::host::Host) {
    let landed: Vec<Move> = {
        let mut d = DEFRAG.lock().unwrap_or_else(|e| e.into_inner());
        let mut landed = Vec::new();
        let mut i = 0;
        while i < d.flying.len() {
            let fence = d.flying[i].0;
            if fence != 0 && !host.fence_reached(fence) {
                i += 1;
                continue;
            }
            landed.extend(d.flying.swap_remove(i).1);
        }
        landed
    };
    if landed.is_empty() {
        return;
    }
    let all = textures();
    for m in landed {
        defrag_swap(m, &all);
    }
}

fn defrag_tick(host: &crate::host::Host, frame: u64, now_ms: u64) {
    defrag_land(host);
    let Some(memory) = host.video_memory() else { return };
    let weighed = super::queue_use(Some(memory), memory[1]);
    if weighed <= target(memory[0]).saturating_sub(settings().band) {
        return;
    }
    let skip: HashSet<usize> = {
        let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.evicted.keys().chain(st.coming.keys()).copied().collect()
    };
    defrag_plan(&skip, frame, now_ms);
}

fn defrag_swap(m: Move, all: &std::collections::BTreeSet<usize>) {
    if defrag_still(&m, all).is_none() {
        DEFRAG_COUNTS[2].fetch_add(1, Relaxed);
        return;
    }
    let r = unsafe { &*(m.at as *const Resource) };
    let Ok(mut made) = r.host.made.try_lock() else {
        DEFRAG_COUNTS[2].fetch_add(1, Relaxed);
        return;
    };
    let Some((old, twin)) = made.take() else { return };
    let mut new = super::HostTexture::new(m.new.clone(), m.state);
    new.base = old.base;
    new.filled = old.filled;
    if old.cut_saved > 0 {
        new.cut_saved = old.cut_saved;
        super::quality::alive(old.cut_saved);
    }
    if new.filled {
        super::KINDS[0].fetch_add(1, Relaxed);
        super::KINDS[1].fetch_add(new.bytes, Relaxed);
    }
    new.holds = std::sync::Arc::new(Mutex::new(*old.holds.lock().unwrap_or_else(|e| e.into_inner())));
    new.ahead.store(old.ahead.load(Relaxed), Relaxed);
    *made = Some((std::sync::Arc::new(new), twin));
    drop(made);
    REPLACED.lock().unwrap_or_else(|e| e.into_inner()).push((crate::host::moment(), (old, None)));
    super::remade_due(r);
    DEFRAG_COUNTS[0].fetch_add(1, Relaxed);
    DEFRAG_COUNTS[1].fetch_add(m.bytes, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_is_the_budget_less_the_headroom_and_never_above_the_most() {
        assert_eq!(target_for(10_723 * MIB, 700 * MIB, 10_000 * MIB), 10_000 * MIB);
        assert_eq!(target_for(7_400 * MIB, 700 * MIB, 10_000 * MIB), 6_700 * MIB);
        assert_eq!(target_for(500 * MIB, 700 * MIB, 10_000 * MIB), 0);
    }

    #[test]
    fn eviction_starts_over_the_target_and_goes_down_to_the_band() {
        let (target, band, step) = (10_000 * MIB, 256 * MIB, 1024 * MIB);
        assert_eq!(plan(false, 9_990 * MIB, target, band, 0, step), (false, 0));
        assert_eq!(plan(false, 10_000 * MIB, target, band, 0, step), (false, 0));
        assert_eq!(plan(false, 10_100 * MIB, target, band, 0, step), (true, 356 * MIB));
        assert_eq!(plan(false, 12_000 * MIB, target, band, 0, step), (true, step));
        assert_eq!(plan(true, 9_900 * MIB, target, band, 0, step), (true, 156 * MIB));
        assert_eq!(plan(true, 9_900 * MIB, target, band, 100 * MIB, step), (true, 56 * MIB));
        assert_eq!(plan(true, 9_900 * MIB, target, band, 500 * MIB, step), (true, 0));
        assert_eq!(plan(true, 9_744 * MIB, target, band, 0, step), (false, 0));
        assert_eq!(plan(false, 9_900 * MIB, target, band, 0, step), (false, 0));
    }

    fn c(at: usize, last: u64, bytes: u64, back: bool) -> Candidate {
        Candidate { at, last, back, bytes, raw: at + 1, base: 5, watch: Vec::new() }
    }

    #[test]
    fn least_recently_sampled_go_first_until_the_need_is_covered() {
        let found = vec![c(10, 500, 4 * MIB, false), c(20, 100, 4 * MIB, false), c(30, 300, 4 * MIB, false), c(40, 0, 4 * MIB, false)];
        let chosen: Vec<usize> = choose(found.clone(), 1_000, 1_000, 6 * MIB).iter().map(|c| c.at).collect();
        assert_eq!(chosen, [40, 20]);
        assert!(choose(found.clone(), 1_000, 1_000, 0).is_empty());
        let all: Vec<usize> = choose(found, 1_000, 1_000, u64::MAX).iter().map(|c| c.at).collect();
        assert_eq!(all, [40, 20, 30, 10]);
    }

    #[test]
    fn among_equally_old_the_larger_go_first() {
        let found = vec![c(10, 100, MIB, false), c(20, 100, 16 * MIB, false), c(30, 100, 4 * MIB, false)];
        let chosen: Vec<usize> = choose(found, 1_000, 1_000, 10 * MIB).iter().map(|c| c.at).collect();
        assert_eq!(chosen, [20]);
    }

    #[test]
    fn a_recently_sampled_texture_is_never_evicted() {
        let found = vec![c(10, 1_001, 64 * MIB, false), c(20, 5_000, 64 * MIB, false), c(30, 900, MIB, false)];
        let chosen: Vec<usize> = choose(found, 1_000, 400, u64::MAX).iter().map(|c| c.at).collect();
        assert_eq!(chosen, [30]);
        assert!(idle(1_000, false, 1_000, 400));
        assert!(!idle(1_001, false, 1_000, 400));
    }

    #[test]
    fn one_back_from_eviction_waits_longer_hysteresis() {
        let found = vec![c(10, 500, 8 * MIB, true), c(20, 500, 8 * MIB, false)];
        let chosen: Vec<usize> = choose(found.clone(), 1_000, 200, u64::MAX).iter().map(|c| c.at).collect();
        assert_eq!(chosen, [20]);
        let found = vec![c(10, 150, 8 * MIB, true)];
        assert_eq!(choose(found, 1_000, 200, u64::MAX).len(), 1);
    }

    #[test]
    fn the_cutoff_is_both_frames_and_time_back() {
        let ring: VecDeque<(u64, u64)> = (0..100).map(|i| (i * 10, i * 1_000)).collect();
        assert_eq!(cutoff_frame(&ring, 990, 99_000, 8_000, 240), Some(750));
        assert_eq!(cutoff_frame(&ring, 990, 99_000, 50_000, 10), Some(490));
        assert_eq!(cutoff_frame(&ring, 990, 5_000, 8_000, 240), None);
    }

    #[test]
    fn slots_count_only_when_sampled_or_tabled_and_unknown_blocks() {
        use crate::descriptor::LastUse;
        let mut u = LastUse::default();
        u.add(true, None, Some(None));
        assert_eq!((u.last, u.unknown), (0, false));
        u.add(true, None, Some(Some(300)));
        u.add(true, Some(200), Some(None));
        assert_eq!((u.slots, u.last, u.unknown), (3, 300, false));
        let mut d = LastUse::default();
        d.add(false, None, Some(None));
        assert!(d.unknown);
        let mut m = LastUse::default();
        m.add(true, Some(100), None);
        assert!(m.unknown);
    }

    #[test]
    fn mode_two_waits_longer_keeps_a_larger_tiny_copy_and_looks_at_neighbours() {
        let none = |_: &str| None;
        let one = Settings::read(1, none);
        let two = Settings::read(2, none);
        assert_eq!((one.idle_ms, one.idle_frames, one.tiny, one.least, one.near), (8_000, 240, 16 << 10, 256 << 10, 0));
        assert_eq!((two.idle_ms, two.idle_frames, two.tiny, two.least, two.near), (30_000, 450, 64 << 10, 128 << 10, 8));
        let set = |k: &str| (k == "LEILA_TEX_RESIDENCY_IDLE_MS").then_some(60_000);
        assert_eq!(Settings::read(2, set).idle_ms, 60_000);
        assert_eq!(Settings::read(1, set).idle_ms, 60_000);
    }

    #[test]
    fn use_is_what_samples_not_what_spans_or_makes_a_slot() {
        use crate::descriptor::LastUse;
        let cut = 1_000;
        let mut spanned = LastUse::default();
        spanned.add_read(true, Some(1_500), None, Some(None));
        assert_eq!(spanned.last, 1_500, "mode 1 counted it");
        assert_eq!(spanned.sampled(), 0);
        assert_eq!(why(Some(&spanned), 0, 0, cut), Why::Spanned);
        let mut quiet = LastUse::default();
        quiet.add_read(true, None, None, Some(None));
        assert_eq!(why(Some(&quiet), 0, 1_400, cut), Why::MadeSlot);
        let mut marked = LastUse::default();
        marked.add_read(true, Some(1_500), None, Some(Some(1_200)));
        assert_eq!(why(Some(&marked), 0, 1_400, cut), Why::Marked);
        let mut read = LastUse::default();
        read.add_read(true, Some(1_500), Some(1_300), Some(None));
        assert_eq!(read.sampled(), 1_300);
        assert_eq!(why(Some(&read), 0, 0, cut), Why::TableRead);
        assert_eq!(why(Some(&quiet), 1_100, 1_100, cut), Why::Asked);
        let mut old = LastUse::default();
        old.add_read(true, None, Some(400), Some(Some(900)));
        assert_eq!(why(Some(&old), 500, 900, cut), Why::Idle);
        assert_eq!(why(None, 0, 0, cut), Why::NoSlot);
        assert_eq!(why(None, 2_000, 0, cut), Why::Asked);
        let mut unknown = LastUse::default();
        unknown.add_read(true, None, None, None);
        assert_eq!(why(Some(&unknown), 0, 0, cut), Why::Unknown);
    }

    #[test]
    fn mode_two_passes_over_textures_whose_neighbours_were_just_sampled() {
        let found = vec![c(10, 100, 8 * MIB, false), c(20, 200, 8 * MIB, false), c(30, 300, 8 * MIB, false), c(40, 5_000, 8 * MIB, false)];
        let (chosen, kept) = choose_two(found.clone(), 1_000, 1_000, 16 * MIB, |c| c.at == 20);
        assert_eq!(chosen.iter().map(|c| c.at).collect::<Vec<_>>(), [10, 30]);
        assert_eq!(kept, 1);
        let (chosen, _) = choose_two(found.clone(), 1_000, 1_000, u64::MAX, |_| false);
        assert_eq!(chosen.iter().map(|c| c.at).collect::<Vec<_>>(), [10, 20, 30]);
        let mut asked = 0;
        let (chosen, _) = choose_two(found, 1_000, 1_000, 0, |_| {
            asked += 1;
            false
        });
        assert!(chosen.is_empty());
        assert_eq!(asked, 0);
    }

    #[test]
    fn urgent_slots_are_taken_by_their_heap_and_asked_again_a_while() {
        let w = |heap_id, index| WatchSlot { heap: 1, heap_id, index };
        urgent_add(&[w(9_001, 5), w(9_001, 6), w(9_002, 7), w(9_001, 5)]);
        let mut first = urgent(9_001);
        first.sort_unstable();
        assert_eq!(first, [5, 6]);
        assert!(urgent(9_001).is_empty());
        assert_eq!(urgent(9_002), [7]);
        for _ in 0..URGENT_TRIES {
            urgent_again(9_003, vec![8]);
            assert_eq!(urgent(9_003), [8]);
        }
        urgent_again(9_003, vec![8]);
        assert!(urgent(9_003).is_empty());
    }

    #[test]
    fn table_stamps_are_read_back_as_frames() {
        use crate::descriptor::tabled_frame;
        assert_eq!(tabled_frame(0, 100), None);
        assert_eq!(tabled_frame(91, 100), Some(90));
        assert_eq!(tabled_frame(101, 100), Some(100));
        let frame = (1u64 << 31) + 5;
        let stamp = ((frame - 10) as u32).wrapping_add(1) & 0x7fff_ffff;
        assert_eq!(tabled_frame(stamp, frame), Some(frame - 10));
    }
}
