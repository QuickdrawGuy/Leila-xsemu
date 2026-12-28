use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{Event, Feed, QUEUED, Queued, SMALL_MAX, count, coalesce_on, direct, feed, next_seq, outside, pending_conflicts};
use crate::staging::{Made, Piece, Want};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lent {
    from: usize,
    to: usize,
    seq: u64,
    number: u64,
}

static LENT: Mutex<Vec<Lent>> = Mutex::new(Vec::new());
static EVER: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicU64 = AtomicU64::new(0);

pub(super) static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

const WAIT_MOST: Duration = Duration::from_millis(1000);

fn lent() -> std::sync::MutexGuard<'static, Vec<Lent>> {
    LENT.lock().unwrap_or_else(|e| e.into_inner())
}

fn configured(on: &OnceLock<bool>, name: &str, what: &str) -> bool {
    *on.get_or_init(|| {
        let on = leila_core::switch::on(name);
        if on {
            tracing::info!("the fed graphics heap: {what} ({name}=1)");
        }
        on
    })
}

pub(super) fn frames_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    configured(&ON, "LEILA_HEAP_IN_PLACE", "the frame heaps' write-backs are read in title memory by the copy queue")
        != crate::flip::on(crate::flip::HEAP_IN_PLACE)
}

pub(super) fn all_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    configured(&ON, "LEILA_HEAP_IN_PLACE_ALL", "every large range is read in title memory, measuring only: the picture may be wrong")
}

pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        leila_core::switch::on("LEILA_HEAP_IN_PLACE")
            || leila_core::switch::on("LEILA_HEAP_IN_PLACE_ALL")
            || super::frozen::wanted()
            || crate::flip::switches(crate::flip::HEAP_IN_PLACE)
    })
}

pub(super) fn idle() -> Option<&'static str> {
    if direct::in_use() {
        Some("announcements are written in place (LEILA_HEAP_DIRECT)")
    } else if STOPPED.load(Ordering::Relaxed) {
        Some("stopped: a copy had not run when the title came back to its bytes")
    } else if EVER.load(Ordering::Relaxed) {
        None
    } else if REFUSED.load(Ordering::Relaxed) != 0 {
        Some("the host did not open the title's memory for the copy queue (LEILA_INPLACE_STATS=1 says why)")
    } else {
        Some("no large range was announced where it could be left")
    }
}

pub(super) fn lend(from: usize, to: usize, event: Event) -> bool {
    if to - from <= SMALL_MAX || direct::in_use() || super::check_active() || STOPPED.load(Ordering::Relaxed) {
        return false;
    }
    let mut sources = Vec::new();
    if !crate::inplace::sources(from, to - from, &mut sources) {
        REFUSED.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    let mut feed = feed();
    let Some(start) = feed.heap.as_ref().map(|h| h.start) else { return false };
    if coalesce_on() {
        feed.absorb_lanes();
        let pad = if feed.cards_own.is_empty() { 0 } else { super::COALESCE_GAP };
        let (a, b) = ((from - start) as u64, (to - start) as u64);
        if !feed.pending_small.is_empty()
            && pending_conflicts(&feed.pending_small, feed.pending_min_at, feed.pending_max_end, a, b, pad)
            && feed.flush_pending(&mut None).is_err()
        {
            return false;
        }
    }
    let mut bytes = 0;
    {
        let pieces = outside(from, to, &feed.cards_own);
        let mut lent = lent();
        let finished = crate::host::finished();
        lent.retain(|l| !landed(l, finished));
        for (a, b) in pieces {
            for s in sources.iter().filter(|s| s.at < b && s.at + s.len as usize > a) {
                let (lo, hi) = (a.max(s.at), b.min(s.at + s.len as usize));
                let (seq, len) = (next_seq(), (hi - lo) as u64);
                feed.window_queued((lo - start) as u64, len, true);
                feed.queued.push(Queued {
                    seq,
                    buffer: s.buffer.clone(),
                    offset: s.offset + (lo - s.at) as u64,
                    arena: None,
                    at: (lo - start) as u64,
                    len,
                    pieces: 1,
                });
                lent.push(Lent { from: lo, to: hi, seq, number: 0 });
                crate::inplace::counted_in_place(len);
                if super::early_on() {
                    super::QUEUED_BYTES.fetch_add(len, Ordering::Relaxed);
                }
            }
            bytes += b - a;
            count(2 * event as usize, 1);
            count(2 * event as usize + 1, (b - a) as u64);
        }
    }
    if bytes < to - from {
        count(super::REFUSED, 1);
        count(super::REFUSED + 1, (to - from - bytes) as u64);
    }
    if bytes > 0 {
        QUEUED.store(true, Ordering::Release);
        EVER.store(true, Ordering::Release);
        crate::traffic::add(crate::traffic::IN_PLACE, bytes as u64);
        COUNTS[0].fetch_add(1, Ordering::Relaxed);
        COUNTS[1].fetch_add(bytes as u64, Ordering::Relaxed);
    }
    true
}

fn landed(l: &Lent, finished: u64) -> bool {
    l.number != 0 && l.number <= finished
}

pub(super) fn sent(number: u64) {
    if EVER.load(Ordering::Acquire) {
        mark_sent(&mut lent(), number);
    }
}

fn mark_sent(lent: &mut [Lent], number: u64) {
    lent.iter_mut().filter(|l| l.number == 0).for_each(|l| l.number = number);
}

fn blocking(lent: &mut Vec<Lent>, from: usize, to: usize, finished: u64) -> Option<Lent> {
    lent.retain(|l| !landed(l, finished));
    lent.iter().find(|l| l.from < to && l.to > from).copied()
}

fn forget(seq: u64) {
    lent().retain(|l| l.seq != seq);
}

pub fn reused(from: usize, to: usize) {
    super::blocks::reused(from, to);
    if !EVER.load(Ordering::Acquire) || from >= to {
        return;
    }
    let mut made: Option<Made> = None;
    let mut since: Option<Instant> = None;
    loop {
        let want = {
            let mut feed = feed();
            let Some(l) = blocking(&mut lent(), from, to, crate::host::finished()) else { break };
            if l.number == 0 {
                match feed.take_lent(l.seq, &mut made) {
                    Ok(()) => {
                        forget(l.seq);
                        COUNTS[2].fetch_add(1, Ordering::Relaxed);
                        COUNTS[3].fetch_add((l.to - l.from) as u64, Ordering::Relaxed);
                        continue;
                    }
                    Err(want) => Some((want, l)),
                }
            } else {
                None
            }
        };
        drop(made.take());
        if let Some((want, l)) = want {
            made = want.make();
            if made.is_none() {
                super::no_upload_memory();
                stop("no upload memory for a range the title comes back to");
                forget(l.seq);
            }
            continue;
        }
        let waited = since.get_or_insert_with(Instant::now).elapsed();
        if waited > WAIT_MOST {
            stop("a copy has not run a second after the title came back to its bytes");
            lent().clear();
            break;
        }
        if waited < Duration::from_micros(50) {
            std::hint::spin_loop();
        } else {
            std::thread::sleep(Duration::from_micros(100));
        }
    }
    if let Some(since) = since {
        COUNTS[4].fetch_add(1, Ordering::Relaxed);
        COUNTS[5].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

fn stop(why: &str) {
    if !STOPPED.swap(true, Ordering::AcqRel) {
        tracing::warn!("the fed graphics heap: {why}; ranges are copied into upload memory from now on (LEILA_HEAP_IN_PLACE)");
    }
}

pub fn any_lent() -> bool {
    EVER.load(Ordering::Acquire) || super::blocks::any_stated()
}

impl Feed {
    pub(super) fn take_lent(&mut self, seq: u64, made: &mut Option<Made>) -> Result<(), Want> {
        let Feed { heap: Some(heap), queued, staging, .. } = self else { return Ok(()) };
        let Some(q) = queued.iter_mut().find(|q| q.seq == seq) else { return Ok(()) };
        let Piece { buffer, offset, data, arena, .. } = staging.cut_from(q.len, made)?;
        super::take_up(heap.start + q.at as usize, data, q.len as usize);
        (q.buffer, q.offset, q.arena) = (buffer, offset, arena);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(from: usize, to: usize, seq: u64, number: u64) -> Lent {
        Lent { from, to, seq, number }
    }

    #[test]
    fn a_buffer_is_free_once_every_copy_of_it_has_landed() {
        let mut lent = vec![one(0, 100, 1, 7), one(100, 200, 2, 8), one(500, 600, 3, 9)];
        assert_eq!(blocking(&mut lent, 200, 500, 0), None);
        assert_eq!(blocking(&mut lent, 0, 200, 6), Some(one(0, 100, 1, 7)));
        assert_eq!(blocking(&mut lent, 0, 200, 7), Some(one(100, 200, 2, 8)));
        assert_eq!(blocking(&mut lent, 0, 200, 8), None);
        assert_eq!(lent, [one(500, 600, 3, 9)]);
    }

    #[test]
    fn a_copy_not_sent_holds_its_buffer_whatever_has_finished() {
        let mut lent = vec![one(0, 100, 1, 0)];
        assert_eq!(blocking(&mut lent, 99, 100, u64::MAX), Some(one(0, 100, 1, 0)));
        assert_eq!(blocking(&mut lent, 100, 200, u64::MAX), None);
        mark_sent(&mut lent, 5);
        mark_sent(&mut lent, 6);
        assert_eq!(blocking(&mut lent, 0, 1, 4), Some(one(0, 100, 1, 5)));
        assert_eq!(blocking(&mut lent, 0, 1, 5), None);
    }

    #[test]
    fn nothing_lent_is_never_waited_for() {
        crate::host::alone_in_process::alone(module_path!(), "nothing_lent_is_never_waited_for", &[("LEILA_HEAP_FROZEN", "0")], nothing_lent_is_never_waited_for_body);
    }

    fn nothing_lent_is_never_waited_for_body() {
        if !any_lent() {
            reused(0, usize::MAX);
        }
        assert!(!frames_on() && !all_on() && !wanted());
        assert!(idle().is_some());
    }
}
