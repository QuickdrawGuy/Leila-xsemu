use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const KEPT: usize = 256;

static NOTES: Mutex<VecDeque<(Instant, String)>> = Mutex::new(VecDeque::new());
static HITCHES: AtomicU64 = AtomicU64::new(0);

fn threshold() -> Option<Duration> {
    static AT: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        let ms = std::env::var("LEILA_HITCH_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
        (ms > 0).then(|| Duration::from_millis(ms))
    })
}

pub fn note(what: impl Into<String>, took: Option<Duration>) {
    if threshold().is_none() {
        return;
    }
    let mut text = what.into();
    if let Some(t) = took {
        text.push_str(&format!(" ({} ms)", t.as_millis()));
    }
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    if notes.len() == KEPT {
        notes.pop_front();
    }
    notes.push_back((Instant::now(), text));
}

fn taken(notes: &mut VecDeque<(Instant, String)>, from: Instant, now: Instant) -> Vec<String> {
    let start = from.checked_sub(Duration::from_millis(5)).unwrap_or(from);
    let within: Vec<String> = notes
        .iter()
        .filter(|(t, _)| *t >= start && *t <= now)
        .map(|(t, w)| format!("+{} ms {w}", t.saturating_duration_since(from).as_millis()))
        .collect();
    notes.retain(|(t, _)| *t > now);
    within
}

pub(crate) fn presented(now: Instant, gap: Duration) {
    let Some(at) = threshold() else { return };
    if gap < at {
        return;
    }
    let since = now.checked_sub(gap).unwrap_or(now);
    let what = {
        let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
        taken(&mut notes, since, now)
    };
    let n = HITCHES.fetch_add(1, Relaxed) + 1;
    let frame = crate::frame::current();
    if what.is_empty() {
        tracing::warn!(
            ms = gap.as_millis() as u64,
            frame,
            hitch = n,
            "hitch: no present for this long, and the layer noted nothing it did meanwhile (the title's own work, \
             the card, or loading)"
        );
    } else {
        tracing::warn!(
            ms = gap.as_millis() as u64,
            frame,
            hitch = n,
            "hitch: no present for this long; meanwhile: {}",
            what.join("; ")
        );
    }
}

pub fn count() -> u64 {
    HITCHES.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::taken;
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    #[test]
    fn notes_made_during_a_gap_are_named_and_older_or_later_ones_kept_as_they_should_be() {
        let base = Instant::now() + Duration::from_millis(100);
        let mut notes: VecDeque<(Instant, String)> = VecDeque::new();
        notes.push_back((base - Duration::from_millis(50), "before the gap".to_owned()));
        notes.push_back((base - Duration::from_millis(2), "just before (slack)".to_owned()));
        notes.push_back((base + Duration::from_millis(10), "inside the gap".to_owned()));
        notes.push_back((base + Duration::from_millis(300), "after the gap".to_owned()));
        let now = base + Duration::from_millis(100);
        let from = base;
        let named = taken(&mut notes, from, now);
        assert_eq!(named, ["+0 ms just before (slack)", "+10 ms inside the gap"]);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].1, "after the gap");
    }

    #[test]
    fn no_notes_gives_an_empty_list() {
        let now = Instant::now();
        let mut notes: VecDeque<(Instant, String)> = VecDeque::new();
        notes.push_back((now - Duration::from_secs(5), "old".to_owned()));
        assert!(taken(&mut notes, now, now).is_empty());
        assert!(notes.is_empty(), "an old note is forgotten once a present passes it");
    }
}
