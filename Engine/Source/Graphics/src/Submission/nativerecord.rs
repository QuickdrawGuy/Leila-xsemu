use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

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
        let mode = mode_of(leila_core::switch::word("LEILA_NATIVE_RECORD", &["0", "off", "1", "on", "check"]));
        if mode != Mode::Off {
            tracing::info!(?mode, "native recording: the title's recording threads make their lists' calls themselves (LEILA_NATIVE_RECORD)");
        }
        mode
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Way {
    Words,
    Straight,
    Check,
}

fn way_of(asked: Mode, arm: bool, unbound: bool, failed: bool) -> Way {
    match asked {
        Mode::Check if failed => Way::Words,
        Mode::Check => Way::Check,
        _ if unbound => Way::Words,
        _ if (asked == Mode::On) != arm => Way::Straight,
        _ => Way::Words,
    }
}

pub(crate) fn way() -> Way {
    way_of(
        asked(),
        crate::flip::on_more(crate::flip::NATIVE_RECORD),
        crate::flip::on(crate::flip::LISTS_UNBOUND),
        FAILED.load(Relaxed),
    )
}

pub(crate) fn possible() -> bool {
    asked() == Mode::On || crate::flip::switches_more(crate::flip::NATIVE_RECORD)
}

static FAILED: AtomicBool = AtomicBool::new(false);

pub(crate) fn pool_priority(priority: i32) -> bool {
    priority == 0
}

static TOTAL: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn others() {
    TOTAL[5].fetch_add(1, Relaxed);
}

pub(crate) fn closed(calls: u64) {
    TOTAL[0].fetch_add(1, Relaxed);
    TOTAL[1].fetch_add(calls, Relaxed);
}

pub(crate) fn left() {
    TOTAL[2].fetch_add(1, Relaxed);
}

pub(crate) fn compared(calls: u64, moved: u64) {
    TOTAL[3].fetch_add(calls, Relaxed);
    TOTAL[4].fetch_add(moved, Relaxed);
}

#[cold]
pub(crate) fn failed(op: u64) {
    if !FAILED.swap(true, Relaxed) {
        tracing::error!(
            op,
            "native recording: a call written down is not the call the title's thread would have made; nothing is \
             compared from here on, and LEILA_NATIVE_RECORD=1 is not to be used"
        );
    }
}

#[cfg(test)]
pub(crate) fn totals() -> ([u64; 6], bool) {
    (TOTAL.each_ref().map(|t| t.load(Relaxed)), !FAILED.load(Relaxed))
}

pub(crate) fn line(frames: f64) {
    static SINCE: std::sync::Mutex<[u64; 6]> = std::sync::Mutex::new([0; 6]);
    let now = TOTAL.each_ref().map(|t| t.load(Relaxed));
    let was = std::mem::replace(&mut *SINCE.lock().unwrap_or_else(|e| e.into_inner()), now);
    if now == was {
        return;
    }
    let [lists, calls, left, compared, moved, others] =
        std::array::from_fn(|i| now[i].saturating_sub(was[i]) as f64 / frames.max(1.0));
    if asked() == Mode::Check {
        tracing::info!(
            "native recording (LEILA_NATIVE_RECORD=check), per frame: {compared:.0} calls compared, {moved:.1} with a \
             global table written in between; {}",
            if FAILED.load(Relaxed) { "a wrong one found" } else { "none wrong" }
        );
    } else {
        tracing::info!(
            "native recording (LEILA_NATIVE_RECORD), per frame: {lists:.1} lists of {calls:.0} calls made by the title's \
             own threads, {left:.1} lists went on written down; {others:.1} lists of its render and submitting threads \
             written down"
        );
    }
}

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    if arm & crate::flip::NATIVE_RECORD == 0 {
        None
    } else if asked() == Mode::Check {
        Some("LEILA_NATIVE_RECORD=check compares, it switches nothing")
    } else {
        (TOTAL[0].load(Relaxed) == 0).then_some("no list was made by a thread of the title's (LEILA_DEFER_LISTS=1 is needed)")
    }
}

pub(crate) fn digest(op: u64, words: &[u64], blobs: &[&[u8]]) -> u64 {
    const ODD: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut sum = op.wrapping_add(1).wrapping_mul(ODD);
    let mut take = |w: u64| {
        sum = (sum.rotate_left(23) ^ w).wrapping_mul(ODD);
        sum ^= sum >> 29;
    };
    words.iter().for_each(|&w| take(w));
    for blob in blobs {
        take(blob.len() as u64);
        for piece in blob.chunks(8) {
            let mut w = [0u8; 8];
            w[..piece.len()].copy_from_slice(piece);
            take(u64::from_ne_bytes(w));
        }
    }
    sum.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_is_made_at_once_when_asked_and_the_other_way_with_the_arm() {
        assert_eq!([None, Some("0"), Some("1"), Some("check")].map(mode_of), [Mode::Off, Mode::Off, Mode::On, Mode::Check]);
        let plain = |asked, arm| way_of(asked, arm, false, false);
        assert_eq!([plain(Mode::Off, false), plain(Mode::Off, true)], [Way::Words, Way::Straight]);
        assert_eq!([plain(Mode::On, false), plain(Mode::On, true)], [Way::Straight, Way::Words]);
        assert_eq!([plain(Mode::Check, false), plain(Mode::Check, true)], [Way::Check, Way::Check]);
        assert_eq!(way_of(Mode::Check, false, false, true), Way::Words);
        assert_eq!([way_of(Mode::On, false, true, false), way_of(Mode::Off, true, true, false)], [Way::Words, Way::Words]);
    }

    #[test]
    fn only_threads_the_title_left_at_normal_are_its_pool() {
        assert_eq!([-1, 0, 1, 2, i32::MAX].map(pool_priority), [false, true, false, false, false]);
    }

    #[test]
    fn a_digest_tells_every_part_of_a_call() {
        let base = digest(3, &[1, 2], &[&[7, 8, 9]]);
        assert_eq!(base, digest(3, &[1, 2], &[&[7, 8, 9]]));
        for other in [
            digest(4, &[1, 2], &[&[7, 8, 9]]),
            digest(3, &[2, 1], &[&[7, 8, 9]]),
            digest(3, &[1, 2], &[&[7, 8, 10]]),
            digest(3, &[1, 2], &[&[7, 8, 9, 0]]),
            digest(3, &[1, 2], &[&[7, 8], &[9]]),
            digest(3, &[1, 2], &[]),
        ] {
            assert_ne!(base, other);
        }
    }
}
