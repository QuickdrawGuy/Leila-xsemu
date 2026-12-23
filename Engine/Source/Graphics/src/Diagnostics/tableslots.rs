use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::descriptor::{Named, View};

pub const BIND: usize = 0;
pub const HIT: usize = 1;
const PLACES: [&str; 2] = ["a draw's bind", "a hit record"];

const TEXTURE: usize = 0;
const NULL_TEXTURE: usize = 1;
const UNORDERED: usize = 2;
const BUFFER: usize = 3;
const CONSTANT: usize = 4;
const WAITING: usize = 5;
const ENDED: usize = 6;
const EMPTY: usize = 7;
const OTHER_WORD: usize = 8;
const OUTSIDE: usize = 9;
const KINDS: [&str; 10] = [
    "a texture view",
    "a null texture view of the title's",
    "an unordered-access view of a texture",
    "a buffer view",
    "a constant view",
    "a freed slot held back from the pool",
    "a record whose view has ended",
    "no record, first word 0",
    "no record, another first word",
    "no slot of the view heap",
];

static TABLES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static ENTRIES: [[AtomicU64; KINDS.len()]; 2] = [const { [const { AtomicU64::new(0) }; KINDS.len()] }; 2];

type Key = (u8, usize, u16, u32, u8);

struct Seen {
    frames: [u64; 2],
    times: u64,
    material: usize,
}

const KEPT: usize = 1 << 16;
const SAID: u64 = 80;

static SEEN: Mutex<Option<std::collections::HashMap<Key, Seen>>> = Mutex::new(None);
static SAID_OF: [AtomicU64; KINDS.len()] = [const { AtomicU64::new(0) }; KINDS.len()];
static NOT_KEPT: AtomicU64 = AtomicU64::new(0);

fn kind(handle: u64) -> (usize, String) {
    const BUFFER_DIMENSION: u32 = 1;
    match crate::descriptor::named(handle) {
        Named::Outside => (OUTSIDE, String::new()),
        Named::None(_) if crate::slotfree::waits(handle) => (WAITING, String::new()),
        Named::None(0) => (EMPTY, String::new()),
        Named::None(word) => (OTHER_WORD, format!("{word:#x}")),
        Named::Ended => (ENDED, String::new()),
        Named::View(view) => {
            let kind = match &view {
                View::Constant(..) => CONSTANT,
                View::Shader(r, desc) => {
                    if view.is_buffer() || desc.is_some_and(|d| d[1] == BUFFER_DIMENSION) {
                        BUFFER
                    } else if *r == 0 {
                        NULL_TEXTURE
                    } else {
                        TEXTURE
                    }
                }
                View::Unordered(_, _, desc) => {
                    if view.is_buffer() || desc.is_some_and(|d| d[1] == BUFFER_DIMENSION) { BUFFER } else { UNORDERED }
                }
                View::Placed(unordered, resource, _) => {
                    if resource[0] == BUFFER_DIMENSION {
                        BUFFER
                    } else if *unordered {
                        UNORDERED
                    } else {
                        TEXTURE
                    }
                }
                View::Sampler(_) | View::ConsoleSampler(_) => OTHER_WORD,
            };
            let what = if matches!(kind, TEXTURE | NULL_TEXTURE) { String::new() } else { format!("{view:?}") };
            (kind, what)
        }
    }
}

pub fn table(place: usize, material: usize, table: usize, base: u64, slots: &[u32]) {
    const STEP: u64 = 32;
    TABLES[place].fetch_add(1, Relaxed);
    for (entry, &slot) in slots.iter().enumerate() {
        let handle = base.wrapping_add(u64::from(slot) * STEP);
        let (kind, what) = kind(handle);
        ENTRIES[place][kind].fetch_add(1, Relaxed);
        if matches!(kind, TEXTURE | NULL_TEXTURE) {
            continue;
        }
        let frame = crate::frame::current();
        let first = {
            let mut guard = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let seen = guard.get_or_insert_with(Default::default);
            let key: Key = (place as u8, table, entry as u16, slot, kind as u8);
            if let Some(s) = seen.get_mut(&key) {
                s.frames[1] = frame;
                s.times += 1;
                false
            } else if seen.len() < KEPT {
                seen.insert(key, Seen { frames: [frame; 2], times: 1, material });
                true
            } else {
                NOT_KEPT.fetch_add(1, Relaxed);
                false
            }
        };
        if first && SAID_OF[kind].fetch_add(1, Relaxed) < SAID {
            tracing::debug!(
                "material tables: at {} the table at {table:#x} of material {material:#x} names, in entry {entry} of {}, \
                 slot {slot}: {}{}{what} (frame {frame})",
                PLACES[place],
                slots.len(),
                KINDS[kind],
                if what.is_empty() { "" } else { ", " },
            );
        }
    }
}

pub(crate) fn line(frames: f64) {
    for (place, name) in PLACES.iter().enumerate() {
        let tables = TABLES[place].swap(0, Relaxed);
        let entries: [u64; KINDS.len()] = std::array::from_fn(|k| ENTRIES[place][k].swap(0, Relaxed));
        if tables == 0 {
            continue;
        }
        let by: Vec<String> = entries
            .iter()
            .enumerate()
            .filter(|&(k, &n)| n != 0 && k != TEXTURE)
            .map(|(k, &n)| format!("{:.2} {}", n as f64 / frames, KINDS[k]))
            .collect();
        tracing::debug!(
            "  material tables at {name}, per frame: {:.1} tables, {:.1} entries that name a texture view; others: {}",
            tables as f64 / frames,
            entries[TEXTURE] as f64 / frames,
            if by.is_empty() { "none".to_owned() } else { by.join(", ") }
        );
    }
    let guard = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(seen) = guard.as_ref().filter(|s| !s.is_empty()) else {
        return;
    };
    let now = crate::frame::current();
    let mut count = [[0u64; 2]; KINDS.len()];
    for (key, s) in seen {
        count[usize::from(key.4)][0] += 1;
        count[usize::from(key.4)][1] += u64::from(now.saturating_sub(s.frames[1]) < 600);
    }
    let by: Vec<String> = count
        .iter()
        .enumerate()
        .filter(|(_, c)| c[0] != 0)
        .map(|(k, c)| format!("{} of {} ({} seen in the last 600 frames)", c[0], KINDS[k], c[1]))
        .collect();
    let mut long: Vec<(&Key, &Seen)> =
        seen.iter().filter(|(k, _)| matches!(usize::from(k.4), BUFFER | CONSTANT | UNORDERED | WAITING | ENDED)).collect();
    long.sort_unstable_by_key(|(k, s)| (std::cmp::Reverse(s.frames[1] - s.frames[0]), **k));
    let long: Vec<String> = long
        .iter()
        .take(8)
        .map(|(k, s)| {
            format!(
                "at {} table {:#x} of material {:#x} entry {} slot {}, {}: frames {} to {}, {} times",
                PLACES[usize::from(k.0)],
                k.1,
                s.material,
                k.2,
                k.3,
                KINDS[usize::from(k.4)],
                s.frames[0],
                s.frames[1],
                s.times
            )
        })
        .collect();
    tracing::debug!(
        "  material tables: entries that named no texture since the start: {}; {} more not kept; of a view of another \
         kind, a held-back or an ended one, the 8 seen over the most frames: {}",
        by.join(", "),
        NOT_KEPT.load(Relaxed),
        if long.is_empty() { "none".to_owned() } else { long.join("; ") }
    );
}
