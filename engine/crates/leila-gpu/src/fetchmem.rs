use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_FETCH_STEPDOWN").is_none_or(|v| v != "0"))
}

#[allow(dead_code)]
pub(crate) fn sizes(total: u64, tight: bool) -> Vec<u64> {
    let mut sizes = Vec::with_capacity(3);
    if !tight {
        sizes.push(total.next_multiple_of(16 << 20));
    }
    sizes.push(total.next_multiple_of(1 << 20));
    sizes.push(total.next_multiple_of(1 << 16).max(1 << 16));
    sizes.dedup();
    sizes
}

static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[allow(dead_code)]
pub(crate) fn buffer<T>(
    total: u64,
    tight: bool,
    mut make: impl FnMut(u64) -> Option<T>,
    pause: impl FnOnce(),
) -> Option<(T, u64)> {
    if !on() {
        let size = total.next_multiple_of(16 << 20);
        return make(size).map(|b| (b, size));
    }
    let tries = sizes(total, tight);
    let usual = tries[0];
    for &size in &tries {
        if let Some(b) = make(size) {
            if size < usual {
                COUNTS[2].fetch_add(1, Relaxed);
            }
            return Some((b, size));
        }
    }
    pause();
    let least = tries[tries.len() - 1];
    let b = make(least)?;
    COUNTS[2].fetch_add(1, Relaxed);
    Some((b, least))
}

pub(crate) fn skipped(what: &str, total: u64, pieces: usize) {
    let n = COUNTS[0].fetch_add(1, Relaxed) + 1;
    let all = COUNTS[1].fetch_add(total, Relaxed) + total;
    if n == 1 || n.is_power_of_two() {
        tracing::error!(
            what,
            total,
            pieces,
            skipped = n,
            stale_bytes_so_far = all,
            "fetch memory: NO MEMORY TO FETCH what shaders wrote to the card's memory: the fetch is skipped and the title goes on; those bytes in title memory stay as they were until the next fetch of the pieces"
        );
    }
}

#[cfg(test)]
pub(crate) fn counts() -> [u64; 3] {
    [0, 1, 2].map(|i| COUNTS[i].load(Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_buffers_shrink_in_steps_and_always_hold_the_bytes() {
        assert_eq!(sizes(2_686_976, false), vec![16 << 20, 3 << 20, 2_686_976u64.next_multiple_of(1 << 16)]);
        assert_eq!(sizes(2_686_976, true)[0], 3 << 20);
        assert_eq!(sizes(4128, true), vec![1 << 20, 1 << 16]);
        assert_eq!(sizes(1 << 16, true), vec![1 << 20, 1 << 16]);
        assert_eq!(sizes(1 << 20, true), vec![1 << 20], "the steps that are the same are one");
        for total in [1u64, 4128, 2_686_976, 40 << 20] {
            for tight in [false, true] {
                let sizes = sizes(total, tight);
                assert!(!sizes.is_empty());
                assert!(sizes.iter().all(|&s| s >= total), "{sizes:?} for {total}");
            }
        }
    }

    #[test]
    fn the_usual_size_is_made_when_the_pc_has_room() {
        let mut asked = Vec::new();
        let made = buffer(4128, false, |s| { asked.push(s); Some(s) }, || panic!("no pause needed"));
        assert_eq!(made, Some((16 << 20, 16 << 20)));
        assert_eq!(asked, vec![16 << 20]);
    }

    #[test]
    fn a_refused_size_steps_down_to_the_one_that_fits() {
        let mut asked = Vec::new();
        let made = buffer(2_686_976, false, |s| { asked.push(s); (s <= 3 << 20).then_some(s) }, || panic!("no pause needed"));
        assert_eq!(made, Some((3 << 20, 3 << 20)));
        assert_eq!(asked, vec![16 << 20, 3 << 20]);
        let least = 2_686_976u64.next_multiple_of(1 << 16);
        let made = buffer(2_686_976, false, |s| (s == least).then_some(s), || panic!("no pause needed"));
        assert_eq!(made, Some((least, least)));
    }

    #[test]
    fn the_least_is_tried_once_more_after_a_pause_and_then_the_fetch_is_skipped() {
        let mut asked = Vec::new();
        let mut paused = false;
        let none = buffer::<u64>(4128, false, |s| { asked.push(s); None }, || paused = true);
        assert!(none.is_none(), "the caller skips the fetch");
        assert!(paused);
        assert_eq!(asked, vec![16 << 20, 1 << 20, 1 << 16, 1 << 16], "each size, then the least again");
        let mut tries = 0;
        let made = buffer(4128, true, |s| { tries += 1; (tries == 3).then_some(s) }, || {});
        assert_eq!(made, Some((1 << 16, 1 << 16)));
    }

    #[test]
    fn a_skip_is_counted_by_its_bytes() {
        let before = counts();
        skipped("a test", 4128, 3);
        let after = counts();
        assert_eq!(after[0], before[0] + 1);
        assert!(after[1] >= before[1] + 4128);
    }
}
