use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_CLOBBER_WATCH").is_some_and(|v| v == "1");
        if on {
            tracing::info!(frames = window(), "clobber watch on (LEILA_CLOBBER_WATCH=1): lines name what puts older bytes over what the card wrote");
        }
        on
    })
}

pub(crate) fn window() -> u64 {
    static FRAMES: OnceLock<u64> = OnceLock::new();
    *FRAMES.get_or_init(|| {
        std::env::var("LEILA_CLOBBER_FRAMES").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n > 0).unwrap_or(16)
    })
}

pub(crate) fn frame() -> u64 {
    crate::frame::current()
}

pub(crate) fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

fn says(n: u64) -> bool {
    n < 64 || n.is_multiple_of(256)
}

const MOST_RANGES: usize = 32;

pub(crate) fn note_range(ranges: &mut Vec<(usize, usize, u64)>, from: usize, to: usize, frame: u64) {
    if from >= to {
        return;
    }
    let (mut a, mut b) = (from, to);
    ranges.retain(|&(f, t, _)| {
        let touches = f <= b && a <= t;
        if touches {
            a = a.min(f);
            b = b.max(t);
        }
        !touches
    });
    ranges.push((a, b, frame));
    if ranges.len() > MOST_RANGES {
        let lo = ranges.iter().map(|r| r.0).min().unwrap_or(a);
        let hi = ranges.iter().map(|r| r.1).max().unwrap_or(b);
        ranges.clear();
        ranges.push((lo, hi, frame));
    }
}

pub(crate) fn recent(ranges: &[(usize, usize, u64)], from: usize, to: usize, now: u64, window: u64) -> Option<(usize, usize, u64)> {
    let mut found: Option<(usize, usize, u64)> = None;
    for &(f, t, at) in ranges {
        let ago = now.saturating_sub(at);
        let (a, b) = (f.max(from), t.min(to));
        if ago > window || a >= b {
            continue;
        }
        found = Some(match found {
            Some((x, y, z)) => (x.min(a), y.max(b), z.min(ago)),
            None => (a, b, ago),
        });
    }
    found
}

fn first_change(before: &[u8], after: &[u8]) -> Option<(usize, u32, u32)> {
    let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    before.chunks_exact(4).zip(after.chunks_exact(4)).enumerate().find(|(_, (x, y))| x != y).map(|(i, (x, y))| (4 * i, word(x), word(y)))
}

struct Counts {
    sent: [AtomicU64; 2],
    made: AtomicU64,
    jumps: AtomicU64,
    keep: [AtomicU64; 3],
    events: [AtomicU64; 3],
    line: Mutex<Option<std::time::Instant>>,
}

static COUNTS: Counts = Counts {
    sent: [const { AtomicU64::new(0) }; 2],
    made: AtomicU64::new(0),
    jumps: AtomicU64::new(0),
    keep: [const { AtomicU64::new(0) }; 3],
    events: [const { AtomicU64::new(0) }; 3],
    line: Mutex::new(None),
};

fn event(kind: usize) -> u64 {
    COUNTS.events[kind].fetch_add(1, Ordering::Relaxed)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sent(id: u64, start: u64, len: u64, from: usize, to: usize, ago: u64, held: &[u8], title: &[u8]) {
    let Some((at, was, now)) = first_change(held, title) else {
        return;
    };
    COUNTS.sent[0].fetch_add(1, Ordering::Relaxed);
    COUNTS.sent[1].fetch_add((to - from) as u64, Ordering::Relaxed);
    let n = event(0);
    if says(n) {
        tracing::warn!(
            frame = frame(),
            copy = id,
            title = format_args!("{start:#x}"),
            bytes = len,
            range = format_args!("{from:#x}..{to:#x}"),
            frames_since_shader_write = ago,
            held_hash = format_args!("{:016x}", hash(held)),
            title_hash = format_args!("{:016x}", hash(title)),
            first_changed = format_args!("{:#x}: {was:#010x} ({}) -> {now:#010x} ({})", from + at, f32::from_bits(was), f32::from_bits(now)),
            events = n + 1,
            "clobber watch: a refresh sends title bytes over shader writes left on the card"
        );
    }
    count_line();
}

pub(crate) fn made_again(id: u64, start: u64, len: u64, old: u64, old_start: u64, old_len: u64, ago: u64) {
    COUNTS.made.fetch_add(1, Ordering::Relaxed);
    let n = event(1);
    if says(n) {
        tracing::warn!(
            frame = frame(),
            copy = id,
            title = format_args!("{start:#x}"),
            bytes = len,
            freed_copy = old,
            freed_title = format_args!("{old_start:#x}"),
            freed_bytes = old_len,
            frames_since_shader_write = ago,
            events = n + 1,
            "clobber watch: a copy is made again from title memory where the one freed held shader writes left on the card"
        );
    }
    count_line();
}

static FREED: Mutex<Vec<(u64, u64, u64, u64)>> = Mutex::new(Vec::new());

const MOST_FREED: usize = 64;

pub(crate) fn freed(start: u64, len: u64, id: u64, wrote: u64) {
    let mut freed = FREED.lock().unwrap_or_else(|e| e.into_inner());
    remember(&mut freed, (start, len, id, wrote), frame(), window());
}

fn remember(list: &mut Vec<(u64, u64, u64, u64)>, entry: (u64, u64, u64, u64), now: u64, window: u64) {
    list.retain(|e| now.saturating_sub(e.3) <= window && !(e.0 == entry.0 && e.1 == entry.1));
    if list.len() >= MOST_FREED {
        list.remove(0);
    }
    list.push(entry);
}

pub(crate) fn made(start: u64, len: u64, id: u64) {
    let now = frame();
    let hit = {
        let mut freed = FREED.lock().unwrap_or_else(|e| e.into_inner());
        if freed.is_empty() {
            return;
        }
        overlapping(&mut freed, start, len, now, window())
    };
    if let Some((old_start, old_len, old, wrote)) = hit {
        made_again(id, start, len, old, old_start, old_len, now.saturating_sub(wrote));
    }
}

fn overlapping(list: &mut Vec<(u64, u64, u64, u64)>, start: u64, len: u64, now: u64, window: u64) -> Option<(u64, u64, u64, u64)> {
    let i = list.iter().position(|e| now.saturating_sub(e.3) <= window && e.0 < start + len && start < e.0 + e.1)?;
    Some(list.remove(i))
}

pub(crate) fn jump(before: &[f32], now: &[f32]) -> Option<&'static str> {
    const FACTOR: f32 = 16.0;
    if now.iter().any(|v| !v.is_finite()) {
        return Some("a value that is not finite");
    }
    if before.len() != now.len() || before.iter().any(|v| !v.is_finite()) {
        return None;
    }
    if now.iter().all(|&v| v == 0.0) && before.iter().any(|&v| v != 0.0) {
        return Some("all zeros after values that were not");
    }
    let tiny = 1e-30;
    before
        .iter()
        .zip(now)
        .any(|(&b, &n)| b.abs() > tiny && n.abs() > tiny && (n.abs() / b.abs() >= FACTOR || b.abs() / n.abs() >= FACTOR))
        .then_some("a value 16 times the one before it, or a sixteenth")
}

static READ_BACKS: Mutex<BTreeMap<usize, Vec<f32>>> = Mutex::new(BTreeMap::new());

const MOST_READ_BACKS: usize = 256;

pub(crate) fn read_back(at: usize, values: &[f32]) {
    let before = {
        let mut map = READ_BACKS.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MOST_READ_BACKS && !map.contains_key(&at) {
            map.clear();
        }
        map.insert(at, values.to_vec())
    };
    let Some(before) = before else {
        return;
    };
    let Some(what) = jump(&before, values) else {
        return;
    };
    COUNTS.jumps.fetch_add(1, Ordering::Relaxed);
    let n = event(2);
    if says(n) {
        tracing::warn!(
            frame = frame(),
            to = format_args!("{at:#x}"),
            bytes = 4 * values.len(),
            before = ?before,
            now = ?values,
            events = n + 1,
            "clobber watch: a small read-back jumps: {what}"
        );
    }
    count_line();
}

pub(crate) fn kept(looked: u64, sent: u64) {
    COUNTS.keep[0].fetch_add(1, Ordering::Relaxed);
    COUNTS.keep[1].fetch_add(looked, Ordering::Relaxed);
    COUNTS.keep[2].fetch_add(sent, Ordering::Relaxed);
}

fn count_line() {
    const EVERY: std::time::Duration = std::time::Duration::from_secs(5);
    let now = std::time::Instant::now();
    {
        let mut line = COUNTS.line.lock().unwrap_or_else(|e| e.into_inner());
        match *line {
            Some(last) if now.duration_since(last) < EVERY => return,
            None => {
                *line = Some(now);
                return;
            }
            _ => *line = Some(now),
        }
    }
    let take = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
    tracing::info!(
        "clobber watch (LEILA_CLOBBER_WATCH), last 5 s: {} refreshes sent title bytes over shader writes left on the card ({} KB), {} copies made again over them, {} small read-backs jumped; re-takes the title wrote nothing for that sent only what changed (LEILA_WC_KEEP_LEFT): {} runs, {} KB looked at, {} KB sent",
        take(&COUNTS.sent[0]),
        take(&COUNTS.sent[1]) >> 10,
        take(&COUNTS.made),
        take(&COUNTS.jumps),
        take(&COUNTS.keep[0]),
        take(&COUNTS.keep[1]) >> 10,
        take(&COUNTS.keep[2]) >> 10,
    );
}

pub(crate) fn tick() {
    if on() && COUNTS.keep[0].load(Ordering::Relaxed) != 0 {
        count_line();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_join_where_they_touch_and_stay_few() {
        let mut ranges = Vec::new();
        note_range(&mut ranges, 0x100, 0x200, 1);
        note_range(&mut ranges, 0x200, 0x300, 2);
        note_range(&mut ranges, 0x1000, 0x1010, 3);
        ranges.sort_unstable();
        assert_eq!(ranges, [(0x100, 0x300, 2), (0x1000, 0x1010, 3)]);
        note_range(&mut ranges, 0x5000, 0x5000, 4);
        assert_eq!(ranges.len(), 2);
        for i in 0..MOST_RANGES - 1 {
            note_range(&mut ranges, 0x10_0000 + 0x100 * i * 2, 0x10_0000 + 0x100 * i * 2 + 0x10, 9);
        }
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].0, 0x100);
        assert_eq!(ranges[0].2, 9);
        assert!(ranges[0].1 > 0x10_0000);
    }

    #[test]
    fn only_recent_ranges_count_and_only_where_they_overlap() {
        let ranges = [(0x100, 0x200, 20), (0x400, 0x500, 30)];
        assert_eq!(recent(&ranges, 0x180, 0x480, 31, 16), Some((0x180, 0x480, 1)));
        assert_eq!(recent(&ranges, 0x180, 0x480, 40, 16), Some((0x400, 0x480, 10)));
        assert_eq!(recent(&ranges, 0x200, 0x400, 31, 16), None);
        assert_eq!(recent(&ranges, 0x0, 0x1000, 100, 16), None);
    }

    #[test]
    fn the_first_change_is_found_by_dword() {
        let a = [1u8, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0];
        let mut b = a;
        assert_eq!(first_change(&a, &b), None);
        b[5] = 9;
        assert_eq!(first_change(&a, &b), Some((4, 2, 0x902)));
    }

    #[test]
    fn a_copy_made_again_is_told_once_while_recent() {
        let mut list = Vec::new();
        remember(&mut list, (0x1000, 0x100, 7, 50), 50, 16);
        assert_eq!(overlapping(&mut list, 0x2000, 0x10, 52, 16), None);
        assert_eq!(overlapping(&mut list.clone(), 0x1080, 0x10, 70, 16), None);
        assert_eq!(overlapping(&mut list, 0x1080, 0x1000, 60, 16), Some((0x1000, 0x100, 7, 50)));
        assert!(list.is_empty());
        remember(&mut list, (0x1000, 0x100, 7, 1), 1, 16);
        remember(&mut list, (0x3000, 0x100, 8, 30), 30, 16);
        remember(&mut list, (0x3000, 0x100, 9, 31), 31, 16);
        assert_eq!(list, [(0x3000, 0x100, 9, 31)]);
        for i in 0..2 * MOST_FREED as u64 {
            remember(&mut list, (0x10_0000 + 0x1000 * i, 0x10, i, 40), 40, 16);
        }
        assert_eq!(list.len(), MOST_FREED);
    }

    #[test]
    fn read_backs_that_jump_are_told_and_others_are_not() {
        assert_eq!(jump(&[0.5, 0.25, 1.0, 1.0], &[0.55, 0.2, 1.0, 1.0]), None);
        assert!(jump(&[0.5, 0.5], &[f32::NAN, 0.5]).is_some());
        assert!(jump(&[0.5, 0.5], &[f32::INFINITY, 0.5]).is_some());
        assert!(jump(&[0.5, 0.0], &[0.0, 0.0]).is_some());
        assert_eq!(jump(&[0.0, 0.0], &[0.0, 0.0]), None);
        assert!(jump(&[0.5, 1.0], &[8.0, 1.0]).is_some());
        assert!(jump(&[0.5, 1.0], &[0.5, 1.0 / 16.0]).is_some());
        assert_eq!(jump(&[0.5, 1.0], &[7.9, 1.0]), None);
        assert_eq!(jump(&[0.0, 1.0], &[5.0, 1.0]), None);
        assert_eq!(jump(&[0.5], &[0.5, 9.0]), None);
    }

    #[test]
    fn lines_are_the_first_ones_then_a_few() {
        assert!((0..64).all(says));
        assert!(!says(64) && !says(255) && says(256) && says(512) && !says(513));
    }

    #[test]
    fn hashes_tell_bytes_apart() {
        assert_eq!(hash(&[]), 0xcbf2_9ce4_8422_2325);
        assert_ne!(hash(&[1, 2, 3, 4]), hash(&[1, 2, 3, 5]));
    }
}
