use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{REPLACED, Resource, TARGETS_AT, This, fills, table_part, textures};

const IDLE_MS: u64 = 5_000;
const IDLE_FRAMES: u64 = 30;
const RECENT_MS: u64 = 1_000;
const EVERY_MS: u64 = 1_000;
const MOVE_MOST: u64 = 256 << 20;
const BAND: u64 = 384 << 20;
const PROTECT_MS: u64 = 30_000;
const PENDING_MS: u64 = 15_000;
const LEAST: u64 = 64 << 10;
const PART: usize = 4096;

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::pool::park_on() && std::env::var("LEILA_TEX_PARK").is_ok_and(|v| v.trim() == "2");
        if on {
            tracing::info!(
                "texture park moves (LEILA_TEX_PARK=2): over the card's target the copies used least go to the PC's memory whole \
                 (no slot first, then idle, then use not known; emptiest block first), under it less {} MB the parked ones used \
                 lately come back whole; {} MB a look at most each way",
                BAND >> 20,
                MOVE_MOST >> 20
            );
        }
        on
    })
}

pub(crate) static MOVES: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
pub(crate) const PARKED_N: usize = 0;
pub(crate) const PARKED_BYTES: usize = 1;
pub(crate) const PROMOTED_N: usize = 2;
pub(crate) const PROMOTED_BYTES: usize = 3;
pub(crate) const LOOKS: usize = 4;

#[derive(Default)]
struct State {
    ring: VecDeque<(u64, u64)>,
    next_ms: u64,
    moved: HashMap<usize, u64>,
    pending: VecDeque<(u64, u64)>,
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(Default::default);

pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !on() {
        return;
    }
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("leila-park".into()).spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                tick();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "texture park: no thread, no copy moves");
        }
    });
}

fn plan(used: u64, target: u64, pending: u64) -> (u64, u64) {
    let park = used.saturating_sub(target).saturating_sub(pending).min(MOVE_MOST);
    let promote = if pending > 0 { 0 } else { target.saturating_sub(BAND).saturating_sub(used).min(MOVE_MOST) };
    (park, promote)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Use {
    NoSlot,
    Idle,
    Unknown,
    Used,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Candidate {
    at: usize,
    raw: usize,
    bytes: u64,
    used: u64,
    parked: bool,
    block_full: u64,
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
    st.moved.retain(|_, &mut ms| now_ms < ms + PROTECT_MS);
    st.pending.retain(|&(ms, _)| now_ms < ms + PENDING_MS);
    if now_ms < st.next_ms {
        return;
    }
    st.next_ms = now_ms + EVERY_MS;
    let Some([_, used, ..]) = host.video_memory() else { return };
    let pending = st.pending.iter().map(|&(_, b)| b).sum();
    let (mut park_need, promote_room) = plan(used, crate::pool::park_card_target(), pending);
    if !crate::pool::park_shared_room() {
        park_need = 0;
    }
    if park_need == 0 && promote_room == 0 {
        return;
    }
    let Some(idle_cutoff) = super::frame_at(&st.ring, now_ms.saturating_sub(IDLE_MS)) else { return };
    let recent_cutoff = super::frame_at(&st.ring, now_ms.saturating_sub(RECENT_MS)).unwrap_or(frame.saturating_sub(1));
    let protected: HashSet<usize> = st.moved.keys().copied().collect();
    drop(st);
    MOVES[LOOKS].fetch_add(1, Relaxed);
    let found = look(&protected, park_need > 0, promote_room > 0);
    let raws: HashSet<usize> = found.iter().map(|c| c.raw).collect();
    let cutoff = if park_need > 0 { idle_cutoff } else { recent_cutoff };
    let uses = crate::descriptor::slot_use(&raws, frame, cutoff);
    let use_of = |c: &Candidate| -> Use {
        let asked_lately = !crate::host::long_ago(c.used, IDLE_MS, IDLE_FRAMES);
        match uses.get(&c.raw) {
            _ if asked_lately => Use::Used,
            None => Use::NoSlot,
            Some(s) if s.used => Use::Used,
            Some(s) if s.idle() => Use::Idle,
            Some(_) => Use::Unknown,
        }
    };
    let mut moved = Vec::new();
    let mut parked_bytes = 0;
    if park_need > 0 {
        let chosen = choose_park(found.iter().filter(|c| !c.parked).map(|c| (*c, use_of(c))).collect(), park_need);
        let done = move_copies(&chosen, true);
        parked_bytes = chosen.iter().filter(|c| done.contains(&c.at)).map(|c| c.bytes).sum();
        moved.extend(done);
    } else {
        let wanted = |c: &Candidate| {
            !crate::host::long_ago(c.used, RECENT_MS, 0) || uses.get(&c.raw).is_some_and(|s| s.used)
        };
        let chosen = choose_promote(found.iter().filter(|c| c.parked && wanted(c)).copied().collect(), promote_room);
        moved.extend(move_copies(&chosen, false));
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    for at in moved {
        st.moved.insert(at, now_ms);
    }
    if parked_bytes > 0 {
        st.pending.push_back((now_ms, parked_bytes));
    }
}

fn choose_park(mut found: Vec<(Candidate, Use)>, need: u64) -> Vec<Candidate> {
    found.retain(|(_, u)| *u != Use::Used);
    found.sort_by_key(|(c, u)| (*u, c.block_full, c.used, c.at));
    covering(found.into_iter().map(|(c, _)| c), need)
}

fn choose_promote(mut found: Vec<Candidate>, room: u64) -> Vec<Candidate> {
    found.sort_by_key(|c| (std::cmp::Reverse(c.used), c.at));
    let mut sum = 0u64;
    found
        .into_iter()
        .filter(|c| {
            let fits = sum + c.bytes <= room;
            if fits {
                sum += c.bytes;
            }
            fits
        })
        .collect()
}

fn covering(ordered: impl Iterator<Item = Candidate>, need: u64) -> Vec<Candidate> {
    let mut sum = 0u64;
    ordered
        .take_while(|c| {
            let more = sum < need;
            sum += c.bytes;
            more
        })
        .collect()
}

fn targets() -> HashSet<u64> {
    TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect()
}

fn may_move(at: usize, r: &Resource, targets: &HashSet<u64>) -> Option<(usize, u64, bool)> {
    if !fills(&r.desc)
        || r.host.small.load(Relaxed) != 0
        || r.host.moved.load(Relaxed)
        || crate::texture::host_wrote(at)
        || targets.contains(&(r.data() as u64))
    {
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
    let parked = crate::pool::is_parked(&host.texture)?;
    Some((windows::core::Interface::as_raw(&host.texture) as usize, host.bytes, parked))
}

fn look(protected: &HashSet<usize>, cards: bool, parked: bool) -> Vec<Candidate> {
    let targets = targets();
    let fullness = crate::pool::card_block_fullness();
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
            let Some((raw, bytes, is_parked)) = may_move(at, r, &targets) else { continue };
            if (is_parked && !parked) || (!is_parked && !cards) {
                continue;
            }
            let block_full = if is_parked {
                0
            } else {
                r.host
                    .made
                    .try_lock()
                    .ok()
                    .and_then(|m| m.as_ref().and_then(|(h, _)| crate::pool::block_of(&h.texture)))
                    .and_then(|b| fullness.get(&b).copied())
                    .unwrap_or(1000)
            };
            out.push(Candidate { at, raw, bytes, used: r.host.used.load(Relaxed), parked: is_parked, block_full });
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

fn move_copies(chosen: &[Candidate], park: bool) -> Vec<usize> {
    let mut out = Vec::new();
    if chosen.is_empty() {
        return out;
    }
    let mut bytes = 0u64;
    let targets = targets();
    let all = textures();
    for c in chosen {
        if !all.contains(&c.at) {
            continue;
        }
        let r = unsafe { &*(c.at as *const Resource) };
        if may_move(c.at, r, &targets) != Some((c.raw, c.bytes, c.parked)) {
            continue;
        }
        let Ok(mut made) = r.host.made.try_lock() else { continue };
        let same = made.as_ref().is_some_and(|(host, _)| {
            std::sync::Arc::strong_count(host) == 1 && windows::core::Interface::as_raw(&host.texture) as usize == c.raw
        });
        if !same {
            continue;
        }
        r.host.park.store(park, Relaxed);
        r.host.moved.store(true, Relaxed);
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
        out.push(c.at);
    }
    drop(all);
    let (n, b) = if park { (PARKED_N, PARKED_BYTES) } else { (PROMOTED_N, PROMOTED_BYTES) };
    MOVES[n].fetch_add(out.len() as u64, Relaxed);
    MOVES[b].fetch_add(bytes, Relaxed);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn c(at: usize, bytes: u64, used: u64, block_full: u64) -> Candidate {
        Candidate { at, raw: at + 1, bytes, used, parked: false, block_full }
    }

    #[test]
    fn a_look_parks_over_the_target_and_promotes_under_it_less_the_band() {
        let target = 9600 * MIB;
        assert_eq!(plan(9700 * MIB, target, 0), (100 * MIB, 0));
        assert_eq!(plan(12_000 * MIB, target, 0), (MOVE_MOST, 0));
        assert_eq!(plan(target, target, 0), (0, 0));
        assert_eq!(plan(target - BAND, target, 0), (0, 0));
        assert_eq!(plan(target - BAND - 10 * MIB, target, 0), (0, 10 * MIB));
        assert_eq!(plan(1000 * MIB, target, 0), (0, MOVE_MOST));
    }

    #[test]
    fn bytes_parked_lately_are_not_parked_again() {
        let target = 9600 * MIB;
        assert_eq!(plan(9800 * MIB, target, 200 * MIB), (0, 0));
        assert_eq!(plan(9800 * MIB, target, 150 * MIB), (50 * MIB, 0));
        assert_eq!(plan(1000 * MIB, target, MIB), (0, 0));
    }

    #[test]
    fn parking_takes_no_slot_then_idle_then_unknown_never_used() {
        let found = vec![
            (c(1, 4 * MIB, 50, 100), Use::Unknown),
            (c(2, 4 * MIB, 10, 900), Use::Idle),
            (c(3, 4 * MIB, 5, 10), Use::Used),
            (c(4, 4 * MIB, 70, 500), Use::NoSlot),
            (c(5, 4 * MIB, 60, 200), Use::Idle),
        ];
        let order: Vec<usize> = choose_park(found.clone(), u64::MAX).iter().map(|c| c.at).collect();
        assert_eq!(order, [4, 5, 2, 1]);
        let some: Vec<usize> = choose_park(found, 6 * MIB).iter().map(|c| c.at).collect();
        assert_eq!(some, [4, 5]);
    }

    #[test]
    fn promotion_brings_back_the_latest_used_within_the_room() {
        let mut found = vec![c(1, 8 * MIB, 10, 0), c(2, 8 * MIB, 90, 0), c(3, 2 * MIB, 50, 0), c(4, 8 * MIB, 70, 0)];
        for f in &mut found {
            f.parked = true;
        }
        let back: Vec<usize> = choose_promote(found.clone(), 12 * MIB).iter().map(|c| c.at).collect();
        assert_eq!(back, [2, 3]);
        assert!(choose_promote(found, MIB).is_empty());
    }

    #[test]
    fn uses_order_as_parking_takes_them() {
        assert!(Use::NoSlot < Use::Idle && Use::Idle < Use::Unknown && Use::Unknown < Use::Used);
    }
}
