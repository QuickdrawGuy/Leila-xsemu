use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

#[derive(Clone, Copy)]
pub(crate) enum By {
    Title,
    TitleSync,
    TitleLegacy,
    Clamp,
    Copy,
    Other,
    Own,
    Passes,
    NoRt,
    Constants,
}

const NAMES: [&str; 10] = [
    "title groups",
    "title sync 0x420",
    "title legacy",
    "clamps",
    "copies on the card",
    "structure copies and exposure",
    "twins and own textures",
    "layer passes",
    "no-ray-tracing dispatches",
    "constants",
];

static CALLS: [[AtomicU64; 3]; 10] = [const { [const { AtomicU64::new(0) }; 3] }; 10];

pub(crate) const NOTHING: u8 = 0;
pub(crate) const WORK: u8 = 1;
pub(crate) const WAIT: u8 = 2;

#[inline]
pub(crate) fn counted() -> bool {
    crate::feed::clock_log()
}

#[inline]
pub(crate) fn noted(list: Option<&crate::host::HostList>, by: By) {
    if counted() {
        noted_now(list, by);
    }
}

#[inline(never)]
fn noted_now(list: Option<&crate::host::HostList>, by: By) {
    let of = 3 * by as usize;
    held(|n| {
        count(&n[of], 1);
        match list.map(|l| l.waited()) {
            Some(WAIT) => count(&n[of + 1], 1),
            Some(NOTHING) => count(&n[of + 2], 1),
            _ => {}
        }
    });
}

const HELD_ENTRIES: usize = 3 * NAMES.len();
const HELD: usize = HELD_ENTRIES + ENTRY_KINDS;

const TOGETHER: u32 = 32;

fn count(of: &Cell<u64>, n: u64) {
    of.set(of.get() + n);
}

fn held(f: impl FnOnce(&[Cell<u64>; HELD])) {
    thread_local! {
        static MINE: ([Cell<u64>; HELD], Cell<u32>) = const { ([const { Cell::new(0) }; HELD], Cell::new(0)) };
    }
    MINE.with(|(counts, calls)| {
        f(counts);
        if calls.get() + 1 < TOGETHER {
            return calls.set(calls.get() + 1);
        }
        calls.set(0);
        for (to, n) in CALLS.iter().flatten().chain(&ENTRIES).zip(counts) {
            let n = n.take();
            if n != 0 {
                to.fetch_add(n, Relaxed);
            }
        }
    });
}

const GLOBAL: usize = 0;
const SAME_READ: usize = 1;
const SAME_OTHER: usize = 2;
const TO_READ: usize = 3;
const TO_WRITE: usize = 4;
const UNDEFINED: usize = 5;
const ALL_BEFORE: usize = 6;
const ALL_AFTER: usize = 7;
const FULL: usize = 8;

const ENTRY_KINDS: usize = 9;
static ENTRIES: [AtomicU64; ENTRY_KINDS] = [const { AtomicU64::new(0) }; ENTRY_KINDS];

fn class(from: u32, to: u32) -> usize {
    use crate::barriers::{LAYOUT_COMMON, LAYOUT_UNDEFINED, is_read_layout};
    let reads = |layout| layout != LAYOUT_COMMON && is_read_layout(layout);
    match (from, to) {
        (LAYOUT_UNDEFINED, _) | (_, LAYOUT_UNDEFINED) => UNDEFINED,
        _ if from == to => {
            if reads(to) {
                SAME_READ
            } else {
                SAME_OTHER
            }
        }
        _ if reads(to) => TO_READ,
        _ => TO_WRITE,
    }
}

#[inline]
pub(crate) fn sent(globals: &[crate::barriers::Global], textures: &[crate::barriers::Texture]) {
    if counted() {
        sent_now(globals, textures);
    }
}

#[inline(never)]
fn sent_now(globals: &[crate::barriers::Global], textures: &[crate::barriers::Texture]) {
    let scopes = crate::feed::clock_log_all();
    let mut n = [0u64; ENTRY_KINDS];
    n[GLOBAL] = globals.len() as u64;
    let mut wide = |sync: [u32; 2], access: [u32; 2]| {
        let all = sync.map(|s| s & crate::barriers::SYNC_ALL != 0);
        n[ALL_BEFORE] += u64::from(all[0]);
        n[ALL_AFTER] += u64::from(all[1]);
        n[FULL] += u64::from(all == [true; 2] && access == [crate::barriers::ACCESS_COMMON; 2]);
    };
    for g in globals {
        wide(g.sync, g.access);
        if scopes {
            scope([u32::MAX - 1; 2], g.sync, g.access);
        }
    }
    for t in textures {
        wide(t.sync, t.access);
        if scopes {
            scope(t.layout, t.sync, t.access);
        }
    }
    for t in textures {
        n[class(t.layout[0], t.layout[1])] += 1;
    }
    held(|held| {
        for (to, n) in held[HELD_ENTRIES..].iter().zip(n) {
            count(to, n);
        }
    });
}

struct Scope {
    key: AtomicU64,
    count: AtomicU64,
    said: [AtomicU32; 6],
}

const PLACES: usize = 512;
const TRIES: usize = 16;
static SCOPES: [Scope; PLACES] =
    [const { Scope { key: AtomicU64::new(0), count: AtomicU64::new(0), said: [const { AtomicU32::new(0) }; 6] } };
        PLACES];
static UNPLACED: AtomicU64 = AtomicU64::new(0);

fn key(said: &[u32; 6]) -> u64 {
    said.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &v| {
        let h = (h ^ u64::from(v)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^ (h >> 29)
    }) | 1
}

fn scope(layout: [u32; 2], sync: [u32; 2], access: [u32; 2]) {
    let said = [layout[0], layout[1], sync[0], sync[1], access[0], access[1]];
    let key = key(&said);
    for i in 0..TRIES {
        let place = &SCOPES[((key >> 32) as usize + i) % PLACES];
        let held = match place.key.load(Relaxed) {
            0 => place.key.compare_exchange(0, key, Relaxed, Relaxed).map_or_else(
                |other| other,
                |_| {
                    for (to, v) in place.said.iter().zip(said) {
                        to.store(v, Relaxed);
                    }
                    key
                },
            ),
            held => held,
        };
        if held == key {
            place.count.fetch_add(1, Relaxed);
            return;
        }
    }
    UNPLACED.fetch_add(1, Relaxed);
}

static EXECUTED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn executed(lists: usize) {
    if counted() {
        EXECUTED[0].fetch_add(1, Relaxed);
        EXECUTED[1].fetch_add(lists as u64, Relaxed);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Fewer {
    Ranges,
    Covered,
    Reads,
    Early,
}

const SWITCHES: [(&str, u64); 4] = [
    ("LEILA_BARRIER_LEAN", crate::flip::BARRIER_RANGES),
    ("LEILA_BARRIER_COVERED", crate::flip::BARRIER_COVERED),
    ("LEILA_BARRIER_READS", crate::flip::BARRIER_READS),
    ("LEILA_BARRIER_EARLY", crate::flip::BARRIER_EARLY),
];

static SAVED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static EVER: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

static OWED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn owed(globals: usize) {
    OWED.fetch_add(globals as u64, Relaxed);
}

impl Fewer {
    pub(crate) fn on(self) -> bool {
        static ON: OnceLock<[bool; 4]> = OnceLock::new();
        let on = ON.get_or_init(|| {
            SWITCHES.map(|(name, _)| {
                let on = leila_core::switch::on(name);
                if on {
                    tracing::info!("perf: fewer barriers ({name})");
                }
                on
            })
        });
        on[self as usize] || crate::flip::on(SWITCHES[self as usize].1)
    }

    pub(crate) fn saved(self, entries: usize) {
        if entries != 0 {
            SAVED[self as usize].fetch_add(entries as u64, Relaxed);
            EVER[self as usize].fetch_add(entries, Relaxed);
        }
    }
}

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    const WHY: [&str; 4] = [
        "no two barrier entries could be one",
        "no global barrier held a texture entry of its call",
        "no read barrier had been made already",
        "no entry could go with the call before (LEILA_COALESCE_LIST_BARRIERS=1 is needed)",
    ];
    (0..4).find(|&i| arm & SWITCHES[i].1 != 0 && EVER[i].load(Relaxed) == 0).map(|i| WHY[i])
}

pub(crate) fn line(frames: f64) {
    if !counted() {
        return;
    }
    let frames = frames.max(1.0);
    let take = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / frames;
    let mut sum = [0.0; 3];
    let mut by = Vec::new();
    for (name, of) in NAMES.iter().zip(&CALLS) {
        let of = of.each_ref().map(take);
        if of[0] > 0.0 {
            by.push(format!(
                "{name} {:.1} ({:.1} straight behind another, {:.1} first in a list)",
                of[0], of[1], of[2]
            ));
        }
        for (sum, of) in sum.iter_mut().zip(of) {
            *sum += of;
        }
    }
    let e = ENTRIES.each_ref().map(take);
    let saved = SAVED.each_ref().map(take);
    let [calls, lists] = EXECUTED.each_ref().map(take);
    tracing::info!(
        "waits recorded for the card per frame: {:.1} calls, {:.1} straight behind another, {:.1} first in a list; by \
         origin: {}; entries sent: {:.1} global, {:.1} read to read in one layout, {:.1} other in one layout, {:.1} to \
         a read layout, {:.1} to another, {:.1} from or to none; {:.1} wait for every stage before, {:.1} hold every \
         stage after, {:.1} are full; made fewer: {:.1} joined ranges, {:.1} held by a global one, {:.1} reads seen \
         already ({:.1} global ones added at lists' ends for them), {:.1} moved to the call before; {calls:.1} executions of {lists:.1} lists",
        sum[0],
        sum[1],
        sum[2],
        if by.is_empty() { "none".to_owned() } else { by.join(", ") },
        e[GLOBAL],
        e[SAME_READ],
        e[SAME_OTHER],
        e[TO_READ],
        e[TO_WRITE],
        e[UNDEFINED],
        e[ALL_BEFORE],
        e[ALL_AFTER],
        e[FULL],
        saved[0],
        saved[1],
        saved[2],
        take(&OWED),
        saved[3],
    );
    if !crate::feed::clock_log_all() {
        return;
    }
    let mut scopes: Vec<_> = SCOPES
        .iter()
        .filter(|s| s.key.load(Relaxed) != 0)
        .map(|s| (take(&s.count), s.said.each_ref().map(|v| v.load(Relaxed))))
        .filter(|s| s.0 > 0.0)
        .collect();
    scopes.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let kinds = scopes.len();
    let most: Vec<String> = scopes.iter().take(24).map(|(n, said)| format!("{n:.1} {}", text(said))).collect();
    tracing::info!(
        "waits by scope per frame, the {} most of {kinds} (D3D12_BARRIER_SYNC, _ACCESS and _LAYOUT values): {}; {:.1} \
         of kinds not kept",
        most.len(),
        if most.is_empty() { "none".to_owned() } else { most.join("; ") },
        take(&UNPLACED),
    );
}

fn text(said: &[u32; 6]) -> String {
    let [from, to, before, after, had, has] = *said;
    let sides = format!("sync {before:#x}>{after:#x} access {had:#x}>{has:#x}");
    if from == u32::MAX - 1 {
        return format!("global {sides}");
    }
    let name = |l: u32| if l == u32::MAX { "none".to_owned() } else { l.to_string() };
    format!("layout {}>{} {sides}", name(from), name(to))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_told_apart_by_their_layouts() {
        assert_eq!(class(1, 1), SAME_READ);
        assert_eq!(class(3, 3), SAME_OTHER);
        assert_eq!((class(2, 1), class(1, 6)), (TO_READ, TO_READ));
        assert_eq!((class(1, 2), class(0, 3)), (TO_WRITE, TO_WRITE));
        assert_eq!((class(u32::MAX, 2), class(2, u32::MAX)), (UNDEFINED, UNDEFINED));
    }

    #[test]
    fn pairs_of_sides_have_places_and_names() {
        let said = [2, 1, 0x40, 0x10, 0x8, 0x80];
        assert_ne!(key(&said), key(&[1, 2, 0x40, 0x10, 0x8, 0x80]));
        assert_ne!(key(&[0; 6]), 0);
        assert_eq!(text(&said), "layout 2>1 sync 0x40>0x10 access 0x8>0x80");
        assert_eq!(text(&[u32::MAX - 1, u32::MAX - 1, 1, 1, 0, 0]), "global sync 0x1>0x1 access 0x0>0x0");
        let odd = [77, 78, 1, 1, 0, 0];
        for _ in 0..2 {
            scope([odd[0], odd[1]], [1, 1], [0, 0]);
        }
        let held = SCOPES.iter().find(|s| s.key.load(Relaxed) == key(&odd)).unwrap();
        assert_eq!(held.count.load(Relaxed), 2);
        assert_eq!(held.said.each_ref().map(|v| v.load(Relaxed)), odd);
    }

    #[test]
    fn a_threads_counts_are_added_together_and_none_twice() {
        std::thread::spawn(|| {
            let (constants, full) = (3 * By::Constants as usize + 1, HELD_ENTRIES + FULL);
            let shared = || [CALLS[By::Constants as usize][1].load(Relaxed), ENTRIES[FULL].load(Relaxed)];
            let before = shared();
            for _ in 1..TOGETHER {
                held(|n| {
                    count(&n[constants], 1);
                    count(&n[full], 2);
                });
            }
            assert_eq!(shared(), before);
            held(|_| ());
            let all = [before[0] + u64::from(TOGETHER) - 1, before[1] + 2 * (u64::from(TOGETHER) - 1)];
            assert_eq!(shared(), all);
            for _ in 0..TOGETHER {
                held(|_| ());
            }
            assert_eq!(shared(), all);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn each_switch_has_its_own_arm() {
        let bits = SWITCHES.iter().fold(0, |all, s| all | s.1);
        assert_eq!(bits.count_ones(), 4);
        assert_eq!(flip_idle(0), None);
    }
}
