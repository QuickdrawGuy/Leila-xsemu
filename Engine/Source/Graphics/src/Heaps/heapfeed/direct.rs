use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};

const SPAN: usize = 64 << 10;

const PENDING: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    Queue,
    Stripes,
    Window,
}

fn ask_of(text: Option<&str>) -> Ask {
    match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "auto" | "1" | "on" | "true" | "yes") => Ask::Stripes,
        Some("2") => Ask::Window,
        _ => Ask::Queue,
    }
}

fn asked() -> Ask {
    static ASKED: OnceLock<Ask> = OnceLock::new();
    *ASKED.get_or_init(|| ask_of(std::env::var("LEILA_HEAP_DIRECT").ok().as_deref()))
}

pub(crate) fn wanted() -> bool {
    asked() == Ask::Stripes && crate::cardwindow::asked() != crate::cardwindow::Ask::Off
}

pub(crate) fn by_window() -> bool {
    asked() == Ask::Window
}

fn may_write(copy: u64, direct: u64, finished: u64, cut: u64) -> bool {
    let copy_landed = copy <= finished;
    let seen_in_flight = direct > finished && direct <= cut;
    copy_landed && !seen_in_flight
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    InPlace,
    CopyPending,
    InFlight,
}

struct Marks {
    copy: Box<[AtomicU64]>,
    direct: Box<[AtomicU64]>,
}

fn stripes_of(from: usize, to: usize) -> std::ops::RangeInclusive<usize> {
    from / SPAN..=(to - 1) / SPAN
}

impl Marks {
    fn new(heap_len: usize) -> Marks {
        let stripes = heap_len.div_ceil(SPAN);
        Marks {
            copy: (0..stripes).map(|_| AtomicU64::new(PENDING)).collect(),
            direct: (0..stripes).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    fn check(&self, from: usize, to: usize, finished: u64, cut: u64) -> Verdict {
        let mut verdict = Verdict::InPlace;
        for s in stripes_of(from, to) {
            let (Some(c), Some(d)) = (self.copy.get(s), self.direct.get(s)) else { return Verdict::CopyPending };
            let (c, d) = (c.load(Relaxed), d.load(Relaxed));
            if !may_write(c, d, finished, cut) {
                if c > finished {
                    return Verdict::CopyPending;
                }
                verdict = Verdict::InFlight;
            }
        }
        verdict
    }

    fn wrote(&self, from: usize, to: usize, cut: u64) {
        for s in stripes_of(from, to) {
            if let Some(d) = self.direct.get(s) {
                d.fetch_max(cut + 1, Relaxed);
            }
        }
    }

    fn queued(&self, from: usize, to: usize) {
        for s in stripes_of(from, to) {
            if let Some(c) = self.copy.get(s) {
                c.store(PENDING, Relaxed);
            }
        }
    }

    fn sent(&self, at: u64, len: u64, number: u64) {
        if len == 0 {
            return;
        }
        for s in stripes_of(at as usize, (at + len) as usize) {
            if let Some(c) = self.copy.get(s) {
                c.store(number, Relaxed);
            }
        }
    }
}

static MARKS: OnceLock<Marks> = OnceLock::new();

static MAP: AtomicUsize = AtomicUsize::new(0);

static CUT: AtomicU64 = AtomicU64::new(0);

static EXECUTED: AtomicU64 = AtomicU64::new(0);

static WRITE_ORDER: std::sync::Mutex<()> = std::sync::Mutex::new(());

static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(super) fn in_use() -> bool {
    MARKS.get().is_some()
}

pub(super) fn start(map: *mut u8, heap_len: usize) {
    MAP.store(map as usize, Relaxed);
    let _ = MARKS.set(Marks::new(heap_len));
}

pub(super) fn post_cut() -> bool {
    post_cut_at(CUT.load(Ordering::Acquire), EXECUTED.load(Ordering::Acquire))
}

fn post_cut_at(cut: u64, executed: u64) -> bool {
    cut > executed
}

pub(super) fn write_order() -> std::sync::MutexGuard<'static, ()> {
    WRITE_ORDER.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn place(from: usize, to: usize) -> Option<*mut u8> {
    let m = MARKS.get()?;
    let cut = CUT.load(Ordering::Acquire);
    if post_cut() {
        COUNTS[4].fetch_add(1, Relaxed);
        COUNTS[5].fetch_add((to - from) as u64, Relaxed);
        return None;
    }
    let bytes = (to - from) as u64;
    match m.check(from, to, crate::host::finished(), cut) {
        Verdict::InPlace => {
            m.wrote(from, to, cut);
            COUNTS[0].fetch_add(1, Relaxed);
            COUNTS[1].fetch_add(bytes, Relaxed);
            Some((MAP.load(Relaxed) + from) as *mut u8)
        }
        Verdict::CopyPending => {
            COUNTS[2].fetch_add(1, Relaxed);
            COUNTS[3].fetch_add(bytes, Relaxed);
            None
        }
        Verdict::InFlight => {
            COUNTS[4].fetch_add(1, Relaxed);
            COUNTS[5].fetch_add(bytes, Relaxed);
            None
        }
    }
}

pub(super) fn queued(from: usize, to: usize) {
    if let Some(m) = MARKS.get() {
        m.queued(from, to);
    }
}

pub(super) fn sent(at: u64, len: u64, number: u64) {
    if let Some(m) = MARKS.get() {
        m.sent(at, len, number);
    }
}

pub(super) fn cut(number: u64) {
    CUT.fetch_max(number, Ordering::Release);
}

pub(super) fn executed(number: u64) {
    EXECUTED.fetch_max(number, Ordering::Release);
}

pub(super) fn line(frames: f64) {
    let c: [u64; 6] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if !in_use() {
        return;
    }
    let all = c[0] + c[2] + c[4];
    tracing::info!(
        "the fed graphics heap written in place (LEILA_HEAP_DIRECT) per frame: {:.0} ranges ({:.2} MB); \
         queued instead, a copy into the stripe still pending {:.1} ({:.3} MB), \
         the stripe seen by a submission in flight {:.1} ({:.3} MB); {:.2} % in place",
        c[0] as f64 / frames,
        c[1] as f64 / 1e6 / frames,
        c[2] as f64 / frames,
        c[3] as f64 / 1e6 / frames,
        c[4] as f64 / frames,
        c[5] as f64 / 1e6 / frames,
        if all == 0 { 0.0 } else { 100.0 * c[0] as f64 / all as f64 },
    );
}

#[cfg(test)]
mod tests {
    use super::{Ask, Marks, PENDING, SPAN, Verdict, WRITE_ORDER, ask_of, may_write, post_cut_at, write_order};

    #[test]
    fn unset_is_this_way_and_only_two_is_the_window() {
        assert_eq!([None, Some(""), Some(" Auto "), Some("1"), Some("on")].map(ask_of), [Ask::Stripes; 5]);
        assert_eq!(ask_of(Some(" 2 ")), Ask::Window);
        assert_eq!([Some("0"), Some("off"), Some("3")].map(ask_of), [Ask::Queue; 3]);
    }

    #[test]
    fn write_order_keeps_a_second_memcpy_out_until_the_first_drains() {
        let held = write_order();
        std::thread::scope(|s| {
            s.spawn(|| assert!(WRITE_ORDER.try_lock().is_err(), "a second direct write must wait"));
        });
        drop(held);
        assert!(WRITE_ORDER.try_lock().is_ok(), "the order is free once the bytes drained");
    }

    #[test]
    fn a_cut_not_yet_executed_queues_writes_in_place() {
        assert!(post_cut_at(7, 6));
        assert!(post_cut_at(1, 0));
        assert!(!post_cut_at(7, 7));
        assert!(!post_cut_at(7, 8));
        assert!(!post_cut_at(0, 0));
    }

    #[test]
    fn a_pending_copy_keeps_the_stripe_queued() {
        assert!(!may_write(10, 0, 9, 9));
        assert!(!may_write(10, 0, 9, 12));
        assert!(may_write(10, 0, 10, 12));
        assert!(!may_write(PENDING, 0, u64::MAX - 1, u64::MAX - 1));
    }

    #[test]
    fn a_submission_in_flight_that_sees_the_stripe_keeps_it_queued() {
        assert!(!may_write(0, 7, 6, 7));
        assert!(may_write(0, 7, 6, 6));
        assert!(may_write(0, 7, 7, 9));
    }

    #[test]
    fn untouched_stripes_are_written_in_place() {
        assert!(may_write(0, 0, 0, 0));
        assert!(may_write(3, 2, 5, 8));
    }

    #[test]
    fn a_copy_not_taken_yet_holds_past_finished_submissions() {
        let m = Marks::new(4 * SPAN);
        m.sent(0, 4 * SPAN as u64, 10);
        m.queued(SPAN + 5, SPAN + 9);
        assert_eq!(m.check(SPAN, SPAN + 16, 11, 11), Verdict::CopyPending);
        assert_eq!(m.check(0, 16, 11, 11), Verdict::InPlace);
        m.sent((SPAN + 5) as u64, 4, 12);
        assert_eq!(m.check(SPAN, SPAN + 16, 11, 12), Verdict::CopyPending);
        assert_eq!(m.check(SPAN, SPAN + 16, 12, 12), Verdict::InPlace);
        assert_eq!(m.check(SPAN - 4, SPAN + 4, 11, 12), Verdict::CopyPending);
    }

    #[test]
    fn the_first_fill_holds_every_stripe_until_it_has_run() {
        let m = Marks::new(3 * SPAN + 1);
        assert_eq!(m.check(0, 1, 50, 50), Verdict::CopyPending);
        assert_eq!(m.check(3 * SPAN, 3 * SPAN + 1, 50, 50), Verdict::CopyPending);
        m.sent(0, (3 * SPAN + 1) as u64, 51);
        assert_eq!(m.check(0, 3 * SPAN + 1, 50, 51), Verdict::CopyPending);
        assert_eq!(m.check(0, 3 * SPAN + 1, 51, 51), Verdict::InPlace);
        assert_eq!(m.check(4 * SPAN, 4 * SPAN + 1, 51, 51), Verdict::CopyPending);
    }

    #[test]
    fn a_write_in_place_holds_its_stripe_while_its_first_viewer_runs() {
        let m = Marks::new(2 * SPAN);
        m.sent(0, 2 * SPAN as u64, 1);
        m.wrote(10, 20, 7);
        assert_eq!(m.check(0, 30, 7, 7), Verdict::InPlace);
        assert_eq!(m.check(0, 30, 7, 8), Verdict::InFlight);
        assert_eq!(m.check(SPAN, SPAN + 30, 7, 8), Verdict::InPlace);
        assert_eq!(m.check(0, 30, 8, 9), Verdict::InPlace);
        m.wrote(10, 20, 9);
        m.queued(0, 4);
        assert_eq!(m.check(0, 30, 9, 10), Verdict::CopyPending);
    }

    #[test]
    fn an_empty_take_marks_nothing() {
        let m = Marks::new(SPAN);
        m.sent(0, 0, 5);
        assert_eq!(m.check(0, 8, 100, 100), Verdict::CopyPending);
    }
}
