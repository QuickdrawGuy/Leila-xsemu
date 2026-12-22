use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) const FULL: usize = 0;
pub(crate) const NOT_DRAINED: usize = 1;
pub(crate) const NEVER: usize = 2;
pub(crate) const MISSING: usize = 3;
pub(crate) const OBJ_FED: usize = 4;
pub(crate) const OBJ_MISSING: usize = 5;
pub(crate) const NEVER_READ: u32 = u32::MAX;
pub(crate) const NONE_THERE: u32 = u32::MAX - 1;

const CLAMPED: usize = 6;
const KINDS: usize = 7;
const KIND_NAMES: [&str; KINDS] = [
    "all there",
    "first copy not drained",
    "no bytes ever copied",
    "pages of a viewed level not there at its read",
    "fed",
    "fed, pages not there at its last fill",
    "viewed finer than held",
];

fn lacking(kind: usize) -> bool {
    matches!(kind, NEVER | MISSING | OBJ_MISSING)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Tex {
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    pub(crate) width: u64,
    pub(crate) height: u32,
    pub(crate) slices: u32,
    pub(crate) mips: u32,
    pub(crate) format: u32,
    pub(crate) registry: bool,
}

#[derive(Default)]
struct Row {
    binds: [u64; KINDS],
    viewed: (u32, u32),
    held: u32,
    present: u32,
}

static BOUND: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static ROWS: Mutex<Option<HashMap<Tex, Row>>> = Mutex::new(None);

pub(crate) fn bound(kind: usize, clamped: bool, tex: impl FnOnce() -> Tex, viewed: (u32, u32), held: u32, present: u32) {
    BOUND[kind.min(KINDS - 1)].fetch_add(1, Relaxed);
    if clamped {
        BOUND[CLAMPED].fetch_add(1, Relaxed);
    }
    if !lacking(kind) && !clamped {
        return;
    }
    let tex = tex();
    let mut rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
    let row = rows.get_or_insert_with(HashMap::new).entry(tex).or_default();
    row.binds[kind.min(KINDS - 1)] += 1;
    if clamped {
        row.binds[CLAMPED] += 1;
    }
    (row.viewed, row.held, row.present) = (viewed, held, present);
}

const CLASSES: usize = 6;
const CLASS_NAMES: [&str; CLASSES] = [
    "the same texture",
    "nothing",
    "a texture, the record copied",
    "another texture",
    "the same texture at other levels in place",
    "at another address",
];
pub(crate) const BEFORE_OWN: u8 = 0;
pub(crate) const BEFORE_COPIED: u8 = 1;
const BEFORES: usize = 2;
const BEFORE_NAMES: [&str; BEFORES] = ["the slot's own record (an event's)", "a record copied into it"];

static AT_ONCE: [[AtomicU64; 2]; CLASSES] = [const { [const { AtomicU64::new(0) }; 2] }; CLASSES];
static HELD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static HELD_SAME_LEVELS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static MOVED: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
static NOTHING_BEFORE: [[AtomicU64; 2]; BEFORES] = [const { [const { AtomicU64::new(0) }; 2] }; BEFORES];
static NAMED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn exposed(class: usize, held: bool, moved: Option<bool>, before: u8, in_flight: bool, name: impl FnOnce() -> String) {
    let i = usize::from(in_flight);
    if held {
        HELD[0].fetch_add(1, Relaxed);
        HELD[1].fetch_add(i as u64, Relaxed);
        if moved.is_some() {
            HELD_SAME_LEVELS[0].fetch_add(1, Relaxed);
            HELD_SAME_LEVELS[1].fetch_add(i as u64, Relaxed);
        }
        return;
    }
    let class = class.min(CLASSES - 1);
    AT_ONCE[class][0].fetch_add(1, Relaxed);
    AT_ONCE[class][1].fetch_add(i as u64, Relaxed);
    if let Some(alive) = moved {
        MOVED[0][0].fetch_add(1, Relaxed);
        MOVED[0][1].fetch_add(i as u64, Relaxed);
        if alive {
            MOVED[1][0].fetch_add(1, Relaxed);
            MOVED[1][1].fetch_add(i as u64, Relaxed);
        }
    }
    if class == 1 {
        let b = usize::from(before).min(BEFORES - 1);
        NOTHING_BEFORE[b][0].fetch_add(1, Relaxed);
        NOTHING_BEFORE[b][1].fetch_add(i as u64, Relaxed);
    }
    if in_flight && NAMED.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            showed = CLASS_NAMES[class],
            texture = %name(),
            "texture events: a slot was made at once to show a texture whose copy had not run, and a list of a \
             submission not finished then had bound it (a draw read the texture before its bytes)"
        );
    }
}

static STAMPS: Mutex<Option<HashMap<u64, [u64; 2]>>> = Mutex::new(None);
static BINDS: Mutex<Option<HashMap<usize, Vec<u64>>>> = Mutex::new(None);

pub(crate) fn bind(list: usize, handle: u64) {
    let mut binds = BINDS.lock().unwrap_or_else(|e| e.into_inner());
    let v = binds.get_or_insert_with(HashMap::new).entry(list).or_default();
    if v.last() != Some(&handle) {
        v.push(handle);
    }
}

pub(crate) fn reset(list: usize) {
    if let Some(b) = BINDS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        b.remove(&list);
    }
}

pub(crate) fn submitted(list: usize, number: u64) {
    let handles = BINDS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|b| b.get(&list).cloned());
    let Some(handles) = handles.filter(|h| !h.is_empty()) else { return };
    let mut stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    let stamps = stamps.get_or_insert_with(HashMap::new);
    for h in handles {
        let s = stamps.entry(h).or_default();
        if s[0] != number {
            *s = [number, s[0]];
        }
    }
}

pub(crate) fn in_flight(handle: u64, before: u64) -> bool {
    let finished = crate::host::finished();
    let stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    stamps.as_ref().and_then(|s| s.get(&handle)).is_some_and(|s| s.iter().any(|&n| n > finished && n < before))
}

pub(crate) fn report(frames: f64) {
    let per = |n: u64| n as f64 / frames;
    let b = BOUND.each_ref().map(|n| n.swap(0, Relaxed));
    let mut rows: Vec<(Tex, Row)> =
        ROWS.lock().unwrap_or_else(|e| e.into_inner()).take().map(|r| r.into_iter().collect()).unwrap_or_default();
    let total = |r: &Row| r.binds.iter().sum::<u64>();
    rows.sort_unstable_by(|a, b| total(&b.1).cmp(&total(&a.1)).then_with(|| a.0.address.cmp(&b.0.address)));
    let level = |l: u32| match l {
        NEVER_READ => "(no read copied)".to_owned(),
        NONE_THERE => "none".to_owned(),
        l => l.to_string(),
    };
    let top: Vec<String> = rows
        .iter()
        .take(16)
        .map(|(t, r)| {
            let why: Vec<String> = (0..KINDS)
                .filter(|&k| r.binds[k] > 0 && (lacking(k) || k == CLAMPED))
                .map(|k| format!("{} {:.1}", KIND_NAMES[k], per(r.binds[k])))
                .collect();
            format!(
                "{} {:#x}+{:#x} {}x{}x{} format {} levels {}: viewed {}-{}, held from {}, bytes there from {}: {}",
                if t.registry { "placed" } else { "object" },
                t.address,
                t.bytes,
                t.width,
                t.height,
                t.slices,
                t.format,
                t.mips,
                r.viewed.0,
                r.viewed.1.saturating_sub(1),
                r.held,
                level(r.present),
                why.join(", "),
            )
        })
        .collect();
    tracing::debug!(
        "  texture views stages bound lacking levels, per frame (table and list entries a stage names; programs \
         that pick textures by index are not seen): registry textures with every viewed level's bytes there {:.1}, \
         their first copy not drained at the bind (it runs before the list) {:.1}; lacking the bytes of a viewed \
         level: no bytes ever copied (uploads dropped) {:.2}, pages of a viewed level not there at the last read \
         (zeros) {:.2}; viewed from a level finer than the host texture holds (clamped, drawn coarser) {:.2}; texture \
         objects fed by the title's events {:.1}, fed with pages not there at the last fill {:.2}; by texture, most \
         bound first ({} textures) [{}]",
        per(b[FULL]),
        per(b[NOT_DRAINED]),
        per(b[NEVER]),
        per(b[MISSING]),
        per(b[CLAMPED]),
        per(b[OBJ_FED]),
        per(b[OBJ_MISSING]),
        rows.len(),
        top.join("; "),
    );
    let two = |a: &[AtomicU64; 2]| {
        let [n, f] = a.each_ref().map(|n| n.swap(0, Relaxed));
        format!("{:.2} ({:.2})", per(n), per(f))
    };
    let at_once: Vec<String> = (0..CLASSES).map(|c| format!("{} {}", CLASS_NAMES[c], two(&AT_ONCE[c]))).collect();
    let before: Vec<String> = (0..BEFORES).map(|c| format!("{} {}", BEFORE_NAMES[c], two(&NOTHING_BEFORE[c]))).collect();
    tracing::debug!(
        "  texture events per frame, slots made at once to show a registry texture while a list that may run before \
         its copy was unfinished (what holds do not cover), and in brackets of them those a list of a submission not \
         finished at the write had bound through a table entry (a draw read the texture before its copy; \
         programs that pick by index are not seen), by what the slot showed: [{}]; of \"another texture\", the slot's \
         old view but for its address (same description and first level: a fresh range's swap-in, held now, so \
         0) {}, of them with the old texture still in the registry {}; of \"nothing\", by whose the record is: \
         [{}]; holds begun while so exposed {} (in brackets: reads the hold kept on the old texture), of them of \
         the slot's old view but for its address {}",
        at_once.join(", "),
        two(&MOVED[0]),
        two(&MOVED[1]),
        before.join(", "),
        two(&HELD),
        two(&HELD_SAME_LEVELS),
    );
}
