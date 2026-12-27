use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

pub(crate) const WAYS: usize = 4;
pub(crate) const MOST: u32 = 64;
pub(crate) const SLOTS: u32 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    On,
    Check,
}

fn mode_of(word: Option<&str>) -> Mode {
    match word {
        Some("1" | "on") => Mode::On,
        Some("check") => Mode::Check,
        _ => Mode::Off,
    }
}

fn asked() -> Mode {
    static ASKED: OnceLock<Mode> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let mode = mode_of(leila_core::switch::word("LEILA_NATIVE_DRAWS", &["0", "off", "1", "on", "check"]));
        if mode != Mode::Off {
            tracing::info!(?mode, "native draws: the title's tables are taken over where they are filled (LEILA_NATIVE_DRAWS)");
        }
        mode
    })
}

static KNOWN: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);

pub fn known() {
    KNOWN.store(true, Relaxed);
}

pub(crate) fn on() -> bool {
    if (asked() != Mode::Off) == crate::flip::on_more(crate::flip::NATIVE_DRAWS) || FAILED.load(Relaxed) {
        return false;
    }
    let known = KNOWN.load(Relaxed);
    if !known {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!("native draws: this title build's table fills are not known, its tables are read as without LEILA_NATIVE_DRAWS")
        });
    }
    known
}

#[inline]
pub(crate) fn check() -> bool {
    asked() == Mode::Check
}

static TOTAL: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn compared(entries: u64, missed: u64) {
    TOTAL[4].fetch_add(entries, Relaxed);
    TOTAL[5].fetch_add(missed, Relaxed);
}

#[cold]
pub(crate) fn failed(handle: u64, k: u32) {
    if !FAILED.swap(true, Relaxed) {
        tracing::error!(
            handle = format_args!("{handle:#x}"),
            k,
            "native draws: a table's record is not what was told of it; tables are read as without LEILA_NATIVE_DRAWS from here on"
        );
    }
}

pub(crate) fn line(frames: f64) {
    static SINCE: std::sync::Mutex<[u64; 6]> = std::sync::Mutex::new([0; 6]);
    if TOTAL[0].load(Relaxed) == 0 {
        return;
    }
    let now = TOTAL.each_ref().map(|t| t.load(Relaxed));
    let was = std::mem::replace(&mut *SINCE.lock().unwrap_or_else(|e| e.into_inner()), now);
    let [tables, slots, same, turns, entries, missed] =
        std::array::from_fn(|i| now[i].saturating_sub(was[i]) as f64 / frames.max(1.0));
    if tables == 0.0 {
        return;
    }
    tracing::info!(
        "native draws (LEILA_NATIVE_DRAWS), per frame: {tables:.0} tables told, {same:.0} of their {slots:.0} slots the same, \
         {turns:.0} tables of another layout than the last at their root slot{}",
        if check() {
            format!(
                "; checked: {entries:.0} entries, {missed:.0} the same and not told, {}",
                if FAILED.load(Relaxed) { "a wrong one found" } else { "none wrong" }
            )
        } else {
            String::new()
        }
    );
}

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    if arm & crate::flip::NATIVE_DRAWS == 0 {
        None
    } else if FAILED.load(Relaxed) {
        Some("a check found a difference and turned it off")
    } else {
        (TOTAL[0].load(Relaxed) == 0).then_some("no table was told (LEILA_DEFER_LISTS and a known title build are needed)")
    }
}

type Record = [u64; 4];

#[derive(Default)]
struct Way {
    era: u64,
    layout: u64,
    bound: u64,
    reach: usize,
    records: Vec<Record>,
}

#[derive(Default)]
struct Slot {
    ways: [Way; WAYS],
    last: usize,
}

#[derive(Default)]
struct Seen {
    slots: [Vec<Slot>; 2],
    era: u64,
    binds: u64,
    mark: u64,
    counts: [u64; 4],
}

impl Seen {
    fn begin(&mut self) {
        self.era += 1;
        for (total, count) in TOTAL.iter().zip(&mut self.counts) {
            total.fetch_add(std::mem::take(count), Relaxed);
        }
    }

    unsafe fn table(&mut self, compute: bool, slot: u32, handle: u64, layout: u64, reach: u32) -> (u8, u64) {
        let slots = &mut self.slots[usize::from(compute)];
        if slots.len() <= slot as usize {
            slots.resize_with(slot as usize + 1, Slot::default);
        }
        let slot = &mut slots[slot as usize];
        self.binds += 1;
        let era = self.era;
        let kept = |w: &Way| w.era == era && w.layout == layout;
        let at = if kept(&slot.ways[slot.last]) {
            slot.last
        } else if let Some(at) = slot.ways.iter().position(kept) {
            at
        } else {
            let oldest = |w: &Way| if w.era == era { w.bound } else { 0 };
            (0..WAYS).min_by_key(|&i| oldest(&slot.ways[i])).unwrap_or(0)
        };
        self.counts[3] += u64::from(at != slot.last);
        slot.last = at;
        let way = &mut slot.ways[at];
        let before = if kept(way) { way.reach } else { 0 };
        let reach = reach.min(MOST) as usize;
        if way.records.len() < reach {
            way.records.resize(reach, [0; 4]);
        }
        let mut same = 0u64;
        for (k, saved) in way.records[..reach].iter_mut().enumerate() {
            let record = unsafe { (handle as *const Record).add(k).read_unaligned() };
            if k < before && *saved == record {
                same |= 1 << k;
            } else {
                *saved = record;
            }
        }
        (way.era, way.layout, way.bound, way.reach) = (era, layout, self.binds, reach);
        self.counts[0] += 1;
        self.counts[1] += reach as u64;
        self.counts[2] += u64::from(same.count_ones());
        (at as u8, same)
    }
}

thread_local! {
    static SEEN: RefCell<Seen> = RefCell::default();
}

fn next_mark() -> u64 {
    thread_local! {
        static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    static THREADS: AtomicU64 = AtomicU64::new(1);
    NEXT.with(|n| {
        let next = if n.get() == 0 { THREADS.fetch_add(1, Relaxed) << 40 } else { n.get() };
        n.set(next + 1);
        next
    })
}

pub(crate) fn told(mark: &mut u64, compute: bool, slot: u32, handle: u64, layout: u64) -> Option<(u8, u64)> {
    let reach = crate::tablefill::reach(layout).filter(|&n| n <= MOST && slot < SLOTS)?;
    SEEN.try_with(|seen| {
        let seen = &mut *seen.borrow_mut();
        if *mark == 0 || *mark != seen.mark {
            seen.begin();
        }
        let told = unsafe { seen.table(compute, slot, handle, layout, reach) };
        seen.mark = next_mark();
        *mark = seen.mark;
        told
    })
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(views: u8) -> [u32; 6 + 64] {
        let mut l = [0u32; 6 + 64];
        l[2] = u32::from(views) | u32::from(views) << 24;
        for k in 0..u32::from(views) {
            l[6 + k as usize] = k << 16 | k;
        }
        l
    }

    fn at<T>(of: &T) -> u64 {
        std::ptr::from_ref(of) as u64
    }

    #[test]
    fn words_are_read() {
        for (word, mode) in [(None, Mode::Off), (Some("0"), Mode::Off), (Some("off"), Mode::Off), (Some("1"), Mode::On)] {
            assert_eq!(mode_of(word), mode);
        }
        assert_eq!((mode_of(Some("on")), mode_of(Some("check"))), (Mode::On, Mode::Check));
    }

    #[test]
    fn off_it_tells_nothing_and_an_unknown_build_neither() {
        crate::host::alone_in_process::alone(module_path!(), "off_it_tells_nothing_and_an_unknown_build_neither", &[("LEILA_NATIVE_DRAWS", "0")], || {
            known();
            assert!(!on() && !check());
            assert!(flip_idle(crate::flip::NATIVE_DRAWS).is_some_and(|why| !why.contains(';')));
            assert_eq!(flip_idle(!crate::flip::NATIVE_DRAWS), None);
        });
    }

    #[test]
    fn a_known_build_is_needed_and_a_difference_ends_it() {
        crate::host::alone_in_process::alone(module_path!(), "a_known_build_is_needed_and_a_difference_ends_it", &[("LEILA_NATIVE_DRAWS", "check")], || {
            assert!(!on() && check());
            known();
            assert!(on());
            failed(0x1000, 3);
            assert!(!on());
        });
    }

    #[test]
    fn the_same_records_are_told_and_a_changed_one_is_not() {
        let l = layout(3);
        let mut table = [[1u64, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]];
        let mut mark = 0;
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&l)), Some((0, 0)));
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&l)), Some((0, 0b111)));
        table[1][3] = 0;
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&l)), Some((0, 0b101)));
        table[1][3] = 8;
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&l)), Some((0, 0b101)));
        assert_eq!(told(&mut mark, false, 1, at(&table), at(&l)), Some((0, 0)));
        assert_eq!(told(&mut mark, true, 0, at(&table), at(&l)), Some((0, 0)));
    }

    #[test]
    fn layouts_that_take_turns_keep_a_way_each_and_the_oldest_goes() {
        let layouts: Vec<_> = (0..WAYS + 1).map(|_| layout(2)).collect();
        let table = [[7u64; 4]; 2];
        let mut mark = 0;
        for (i, l) in layouts[..WAYS].iter().enumerate() {
            assert_eq!(told(&mut mark, false, 0, at(&table), at(l)), Some((i as u8, 0)));
        }
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&layouts[0])), Some((0, 0b11)));
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&layouts[WAYS])), Some((1, 0)));
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&layouts[0])), Some((0, 0b11)));
    }

    #[test]
    fn another_recording_or_thread_in_between_forgets() {
        let l = layout(1);
        let table = [[7u64; 4]; 1];
        let (mut one, mut two) = (0, 0);
        told(&mut one, false, 0, at(&table), at(&l));
        assert_eq!(told(&mut one, false, 0, at(&table), at(&l)), Some((0, 1)));
        assert_eq!(told(&mut two, false, 0, at(&table), at(&l)), Some((0, 0)));
        assert_eq!(told(&mut one, false, 0, at(&table), at(&l)), Some((0, 0)));
        assert_eq!(told(&mut one, false, 0, at(&table), at(&l)), Some((0, 1)));
        std::thread::scope(|s| {
            s.spawn(|| assert_eq!(told(&mut one, false, 0, at(&table), at(&l)), Some((0, 0))));
        });
        assert_eq!(told(&mut one, false, 0, at(&table), at(&l)), Some((0, 0)));
    }

    #[test]
    fn a_table_too_large_or_odd_is_not_told() {
        let table = [[0u64; 4]; 1];
        let mut mark = 0;
        assert_eq!(told(&mut mark, false, SLOTS, at(&table), at(&layout(1))), None);
        let mut odd = layout(1);
        odd[2] |= 1 << 16;
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&odd)), None);
        let mut far = layout(1);
        (far[2], far[6]) = (100 | 1 << 24, 64 << 16);
        assert_eq!(told(&mut mark, false, 0, at(&table), at(&far)), None);
        assert_eq!(mark, 0);
        assert_eq!(told(&mut mark, false, 0, 0, at(&layout(0))), Some((0, 0)));
    }
}
