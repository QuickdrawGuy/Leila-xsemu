use std::cell::RefCell;
use leila_tracy::Zone;

#[derive(Clone, Copy)]
pub(crate) enum Place {
    Lock,
    Plan,
    Blocked,
    Sweep,
    Begin,
    AskOnce,
    Steps,
    Preludes,
    Flush,
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    Execute,
    After,
    Sync,
    Queue,
    Join,
    Most,
    Land,
    Release,
    Present,
    Signal,
    Wait,
    FrameWait,
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Landings,
    Lock,
    Host,
}

thread_local! {
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    static TIMED: std::cell::Cell<Option<(usize, std::time::Instant)>> = const { std::cell::Cell::new(None) };
}

const PLACES: usize = 26;
const NAMES: [&str; PLACES] = [
    "lock", "plan", "blocked", "sweep", "begin", "ask", "steps", "preludes", "flush", "snapshots",
    "pieces", "textures", "small", "card-before", "execute", "after", "sync", "queue", "join", "most",
    "land", "release", "present", "signal", "wait", "frame-wait",
];
static SPENT: [[std::sync::atomic::AtomicU64; 2]; PLACES] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; PLACES];

fn timed_swap(next: Option<usize>) -> Option<usize> {
    use std::sync::atomic::Ordering::Relaxed;
    let now = std::time::Instant::now();
    let last = TIMED.with(|t| t.replace(next.map(|n| (n, now))));
    last.map(|(place, since)| {
        SPENT[place][0].fetch_add(now.duration_since(since).as_nanos() as u64, Relaxed);
        place
    })
}

fn timed_enter(place: usize) -> Option<usize> {
    SPENT[place][1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    timed_swap(Some(place))
}

const SUBS: [&str; 16] = [
    "ask-end", "take-snapshots", "results-settle", "open-uses", "pieces+owned", "heap-take", "copy-send-refs",
    "retire", "cut+signal-copies", "behind-copies", "send-groups", "snapshot-MB", "copy-count", "object-send", "sparse", "sends-signal",
];
static SUB: [[std::sync::atomic::AtomicU64; 2]; 16] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 16];

pub(crate) fn part<R>(i: usize, f: impl FnOnce() -> R) -> R {
    if !crate::framewaits::on() {
        return f();
    }
    let began = std::time::Instant::now();
    let r = f();
    SUB[i][0].fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    SUB[i][1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    r
}

pub(crate) fn count(i: usize, n: u64) {
    if crate::framewaits::on() {
        SUB[i][0].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        SUB[i][1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(crate) fn report(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut rows: Vec<(f64, f64, &str)> = (0..PLACES)
        .map(|i| (SPENT[i][0].swap(0, Relaxed) as f64 / 1e6 / frames, SPENT[i][1].swap(0, Relaxed) as f64 / frames, NAMES[i]))
        .filter(|r| r.1 > 0.0)
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let text: Vec<String> = rows.iter().map(|(ms, n, name)| format!("{name} {ms:.2} ({n:.1})")).collect();
    tracing::info!("the submit path by stage, ms a frame (entries a frame), threads added up: {}", text.join("; "));
    let parts: Vec<String> = (0..SUBS.len())
        .map(|i| (SUBS[i], SUB[i][0].swap(0, Relaxed) as f64 / 1e6 / frames, SUB[i][1].swap(0, Relaxed) as f64 / frames))
        .filter(|r| r.2 > 0.0)
        .map(|(name, ms, n)| format!("{name} {ms:.2} ({n:.1})"))
        .collect();
    tracing::info!("the submit path's parts, ms a frame (entries a frame): {}", parts.join("; "));
}

fn of(place: Place) -> Zone {
    use leila_tracy::location as at;
    if !leila_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    timed: Option<Option<usize>>,
}

pub(crate) fn enter(place: Place) -> Opened {
    let timed = crate::framewaits::on().then(|| timed_enter(place as usize));
    if !leila_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, timed }
}

pub(crate) fn submission() -> Opened {
    let timed = crate::framewaits::on().then(|| timed_enter(Place::Lock as usize));
    if !leila_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = leila_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, timed }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if let Some(outer) = self.timed.take() {
            timed_swap(outer);
        }
        if !leila_tracy::ON {
            return;
        }
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

pub(crate) fn to(place: Place) {
    if crate::framewaits::on() {
        timed_enter(place as usize);
    }
    if !leila_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

pub(crate) fn within(kind: Kind) -> Zone {
    use leila_tracy::location as at;
    if !leila_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}
