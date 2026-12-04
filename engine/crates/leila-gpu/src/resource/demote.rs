use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{REPLACED, Resource, TARGETS_AT, This, fills, footprint, small_base, small_copy_most, table_part, textures};

const IDLE_MS: u64 = 5_000;
const IDLE_FRAMES: u64 = 30;
const EVERY_MS: u64 = 1_000;
const SETTLE_MS: u64 = 3_000;
const PENDING_MS: u64 = 10_000;
const PROTECT_MS: u64 = 60_000;
const LEAST: u64 = 1 << 20;
const SHRINK: u64 = 16;
const PART: usize = 4096;

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("LEILA_DEMOTE");
        if on {
            let (headroom, most) = settings();
            tracing::info!(
                "demotion: over the card's budget, the textures unused longest are made small down to the budget less {} MB, at most {} MB a look (LEILA_DEMOTE=1){}",
                headroom >> 20,
                most >> 20,
                if leila_shader::emit::sampled_marks_on() {
                    ""
                } else {
                    "; without LEILA_SAMPLED_MARKS=1 textures shaders pick by index are never known idle and are kept"
                }
            );
        }
        on
    })
}

fn settings() -> (u64, u64) {
    static S: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<u64>().ok());
        (
            num("LEILA_DEMOTE_HEADROOM_MB").unwrap_or(512).clamp(64, 4096) << 20,
            num("LEILA_DEMOTE_MB").unwrap_or(256).clamp(16, 2048) << 20,
        )
    })
}

fn plan(demoting: bool, used: u64, budget: u64, headroom: u64, cap: u64, pending: u64) -> (bool, u64) {
    if !demoting && used <= budget {
        return (false, 0);
    }
    match used.saturating_sub(budget.saturating_sub(headroom)) {
        0 => (false, 0),
        over => (true, over.saturating_sub(pending).min(cap)),
    }
}

struct Demoted {
    base: u32,
    old: usize,
    small_seen: u64,
}

#[derive(Default)]
struct State {
    demoted: HashMap<usize, Demoted>,
    back: HashMap<usize, u64>,
    ring: VecDeque<(u64, u64)>,
    demoting: bool,
    next_ms: u64,
    pending: VecDeque<(u64, u64)>,
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(Default::default);

static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !on() {
        return;
    }
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("leila-demote".into()).spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                tick();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "demotion: no thread, nothing is demoted");
        }
    });
}

fn tick() {
    let Some(host) = crate::host::host() else { return };
    let frame = crate::frame::current();
    let now_ms = crate::host::now_ms();
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.ring.back().is_none_or(|&(_, ms)| now_ms >= ms + 1000) {
        st.ring.push_back((frame, now_ms));
    }
    while st.ring.len() > 120 {
        st.ring.pop_front();
    }
    let recent = super::frame_at(&st.ring, now_ms.saturating_sub(1000)).unwrap_or(frame.saturating_sub(1));
    regrow(&mut st, frame, recent);
    let memory = host.video_memory();
    let (headroom, cap) = settings();
    if let Some([budget, used, ..]) = memory {
        line(&st, used, budget, headroom);
    }
    st.back.retain(|_, &mut at| !crate::host::long_ago(at, PROTECT_MS, 0));
    st.pending.retain(|&(ms, _)| now_ms < ms + PENDING_MS);
    if now_ms < st.next_ms {
        return;
    }
    st.next_ms = now_ms + EVERY_MS;
    let Some([budget, used, ..]) = memory else { return };
    let pending = st.pending.iter().map(|&(_, b)| b).sum();
    let (demoting, need) = plan(st.demoting, used, budget, headroom, cap, pending);
    st.demoting = demoting;
    if need == 0 {
        return;
    }
    let Some(cutoff) = super::frame_at(&st.ring, now_ms.saturating_sub(IDLE_MS)) else { return };
    COUNTS[3].fetch_add(1, Relaxed);
    let protected: HashSet<usize> = st.back.keys().chain(st.demoted.keys()).copied().collect();
    drop(st);
    let found = look(&protected);
    let raws: HashSet<usize> = found.iter().map(|c| c.raw).collect();
    let uses = crate::descriptor::slot_use(&raws, frame, cutoff);
    let (idle, unknown) = found.iter().fold((0, 0), |(i, u), c| match uses.get(&c.raw) {
        Some(s) if s.idle() => (i + 1, u),
        Some(s) if s.unknown => (i, u + 1),
        _ => (i, u),
    });
    COUNTS[4].fetch_add(idle, Relaxed);
    COUNTS[5].fetch_add(unknown, Relaxed);
    let chosen = choose(found, |raw| uses.get(&raw).is_some_and(|s| s.idle()), need);
    let (n, bytes) = demote(chosen);
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    for (at, d) in n {
        st.demoted.insert(at, d);
    }
    if bytes > 0 {
        st.pending.push_back((now_ms, bytes));
        st.next_ms = now_ms + SETTLE_MS;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Candidate {
    at: usize,
    used: u64,
    bytes: u64,
    raw: usize,
    base: u32,
}

fn demoted_base(r: &Resource, now: u32) -> Option<u32> {
    let whole = footprint(&r.desc)?.size;
    let base = small_base(&r.desc, (whole / SHRINK).max(small_copy_most()));
    (base > now).then_some(base)
}

fn targets() -> HashSet<u64> {
    TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect()
}

fn may_demote(at: usize, r: &Resource, targets: &HashSet<u64>) -> Option<(u64, usize, u32)> {
    if !fills(&r.desc)
        || !r.host.placed.load(Relaxed)
        || r.host.small.load(Relaxed) != 0
        || crate::texture::host_wrote(at)
        || targets.contains(&(r.data() as u64))
    {
        return None;
    }
    let stamp = r.host.used.load(Relaxed);
    if stamp == 0 || !crate::host::long_ago(stamp, IDLE_MS, IDLE_FRAMES) {
        return None;
    }
    let made = r.host.made.try_lock().ok()?;
    let (host, _) = made.as_ref()?;
    if std::sync::Arc::strong_count(host) != 1 || host.tiled.is_some() || host.aliased_rt.is_some() || host.bytes < LEAST {
        return None;
    }
    if super::shares_copy(host) {
        return None;
    }
    let base = demoted_base(r, host.base)?;
    Some((host.bytes, windows::core::Interface::as_raw(&host.texture) as usize, base))
}

fn look(protected: &HashSet<usize>) -> Vec<Candidate> {
    let targets = targets();
    let mut out = Vec::new();
    let mut from = 0usize;
    loop {
        let all = textures();
        let (part, next) = table_part(&all, from, PART);
        for at in part {
            if protected.contains(&at) {
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            if let Some((bytes, raw, base)) = may_demote(at, r, &targets) {
                out.push(Candidate { at, used: r.host.used.load(Relaxed) & 0xffff_ffff, bytes, raw, base });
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

fn choose(mut found: Vec<Candidate>, idle: impl Fn(usize) -> bool, need: u64) -> Vec<Candidate> {
    found.retain(|c| idle(c.raw));
    found.sort_by_key(|c| (c.used, c.at));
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

fn demote(chosen: Vec<Candidate>) -> (Vec<(usize, Demoted)>, u64) {
    let mut out = Vec::new();
    let mut bytes = 0u64;
    if chosen.is_empty() {
        return (out, 0);
    }
    let targets = targets();
    let all = textures();
    for c in chosen {
        if !all.contains(&c.at) {
            continue;
        }
        let r = unsafe { &*(c.at as *const Resource) };
        if may_demote(c.at, r, &targets) != Some((c.bytes, c.raw, c.base)) {
            continue;
        }
        let Ok(mut made) = r.host.made.try_lock() else { continue };
        let same = made.as_ref().is_some_and(|(host, _)| {
            std::sync::Arc::strong_count(host) == 1 && windows::core::Interface::as_raw(&host.texture) as usize == c.raw
        });
        if !same {
            continue;
        }
        r.host.small.store(c.base, Relaxed);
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
        bytes += c.bytes;
        out.push((c.at, Demoted { base: c.base, old: c.raw, small_seen: 0 }));
    }
    drop(all);
    COUNTS[0].fetch_add(out.len() as u64, Relaxed);
    COUNTS[1].fetch_add(bytes, Relaxed);
    (out, bytes)
}

fn regrow(st: &mut State, frame: u64, recent: u64) {
    if st.demoted.is_empty() {
        return;
    }
    let mut raws: HashMap<usize, usize> = HashMap::new();
    let mut asked = HashSet::new();
    {
        let Ok(all) = super::TEXTURES.try_lock() else { return };
        st.demoted.retain(|&at, d| {
            if !all.contains(&at) {
                return false;
            }
            let r = unsafe { &*(at as *const Resource) };
            if r.host.small.load(Relaxed) != d.base {
                return false;
            }
            raws.insert(d.old, at);
            if let Ok(made) = r.host.made.try_lock()
                && let Some((host, _)) = made.as_ref()
            {
                raws.insert(windows::core::Interface::as_raw(&host.texture) as usize, at);
                let used = r.host.used.load(Relaxed);
                if d.small_seen == 0 {
                    d.small_seen = crate::host::moment();
                } else if (used >> 32) > (d.small_seen >> 32) + IDLE_FRAMES
                    && (used & 0xffff_ffff) > (d.small_seen & 0xffff_ffff) + 20
                {
                    asked.insert(at);
                }
            }
            true
        });
    }
    let set: HashSet<usize> = raws.keys().copied().collect();
    let uses = crate::descriptor::slot_use(&set, frame, recent);
    for (raw, u) in uses {
        if u.used
            && let Some(&at) = raws.get(&raw)
        {
            asked.insert(at);
        }
    }
    if asked.is_empty() {
        return;
    }
    let mut grew = 0;
    {
        let Ok(all) = super::TEXTURES.try_lock() else { return };
        for at in asked {
            let Some(d) = st.demoted.get(&at) else { continue };
            if !all.contains(&at) {
                continue;
            }
            let r = unsafe { &*(at as *const Resource) };
            let Ok(mut made) = r.host.made.try_lock() else { continue };
            if r.host.small.load(Relaxed) != d.base {
                st.demoted.remove(&at);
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
            st.demoted.remove(&at);
            st.back.insert(at, crate::host::moment().max(1));
            grew += 1;
        }
    }
    COUNTS[2].fetch_add(grew, Relaxed);
}

fn line(st: &State, used: u64, budget: u64, headroom: u64) {
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static LAST: Mutex<[u64; 6]> = Mutex::new([0; 6]);
    let now = crate::host::now_ms();
    let last = LAST_MS.load(Relaxed);
    if now < last + 10_000 || LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let totals = COUNTS.each_ref().map(|c| c.load(Relaxed));
    let before = std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), totals);
    let d: [u64; 6] = std::array::from_fn(|i| totals[i].wrapping_sub(before[i]));
    if d[0] + d[2] == 0 {
        return;
    }
    let waiting = st.demoted.len();
    tracing::info!(
        "demotion (LEILA_DEMOTE=1) in 10 s: {} textures made small ({} MB), {} grown back on use; {} looks found {} idle and {} whose slots' use is not known; {waiting} small now; card {} MB of budget {}, down to {}",
        d[0],
        d[1] >> 20,
        d[2],
        d[3],
        d[4],
        d[5],
        used >> 20,
        budget >> 20,
        budget.saturating_sub(headroom) >> 20
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn demotion_starts_over_the_budget_and_goes_down_to_the_headroom() {
        let (budget, headroom, cap) = (10_000 * MIB, 512 * MIB, 256 * MIB);
        assert_eq!(plan(false, 9_900 * MIB, budget, headroom, cap, 0), (false, 0));
        assert_eq!(plan(false, 10_100 * MIB, budget, headroom, cap, 0), (true, cap));
        assert_eq!(plan(false, 10_001 * MIB, budget, headroom, 1024 * MIB, 0), (true, 513 * MIB));
        assert_eq!(plan(true, 9_700 * MIB, budget, headroom, cap, 0), (true, 212 * MIB));
        assert_eq!(plan(true, 9_700 * MIB, budget, headroom, cap, 200 * MIB), (true, 12 * MIB));
        assert_eq!(plan(true, 9_700 * MIB, budget, headroom, cap, 900 * MIB), (true, 0));
        assert_eq!(plan(true, 9_488 * MIB, budget, headroom, cap, 0), (false, 0));
    }

    #[test]
    fn the_longest_unused_idle_textures_go_first_until_the_need_is_covered() {
        let c = |at: usize, used: u64, bytes: u64| Candidate { at, used, bytes, raw: at + 1, base: 2 };
        let found = vec![c(10, 50, 4 * MIB), c(20, 10, 4 * MIB), c(30, 30, 4 * MIB), c(40, 5, 4 * MIB)];
        let idle = |raw: usize| raw != 41;
        let chosen: Vec<usize> = choose(found.clone(), idle, 6 * MIB).iter().map(|c| c.at).collect();
        assert_eq!(chosen, [20, 30]);
        assert!(choose(found.clone(), idle, 0).is_empty());
        let all: Vec<usize> = choose(found, idle, u64::MAX).iter().map(|c| c.at).collect();
        assert_eq!(all, [20, 30, 10]);
    }

    #[test]
    fn slots_are_idle_only_when_their_use_is_known() {
        use crate::descriptor::SlotUse;
        let of = |slots: &[(bool, bool, bool, Option<bool>)]| {
            let mut u = SlotUse::default();
            for &(lately, tabled, indexed, sampled) in slots {
                u.add(lately, tabled, indexed, sampled);
            }
            u
        };
        assert!(!SlotUse::default().idle());
        assert!(of(&[(false, true, false, None)]).idle());
        assert!(!of(&[(true, true, false, None)]).idle());
        assert!(of(&[(false, true, false, None), (false, false, true, Some(false))]).idle());
        assert!(!of(&[(false, false, true, Some(true))]).idle());
        let unknown = of(&[(false, false, true, None)]);
        assert!(!unknown.idle() && unknown.unknown && !unknown.used);
        assert!(!of(&[(false, false, false, None)]).idle());
    }
}
