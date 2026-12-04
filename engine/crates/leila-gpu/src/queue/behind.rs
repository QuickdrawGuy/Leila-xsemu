use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::This;
use crate::host::gaps::{self, Change, Lane as Reason};

pub(super) trait Work: Send {
    type Ask;
    fn ask(&self) -> Option<Self::Ask>;
    fn met(ask: &Self::Ask) -> bool;
    fn reason(_: &Self::Ask) -> Reason { Reason::Unknown }
    fn shows(&self) -> bool;
    fn runs(&self) -> bool;
    fn folded(&self) -> bool {
        false
    }
    fn ask_ranges(&self, _out: &mut Vec<(usize, usize)>) -> Option<bool> {
        Some(false)
    }
    fn unfold(self) -> Vec<Self>
    where
        Self: Sized,
    {
        vec![self]
    }
    fn settle(_: &Self::Ask) {}
    fn take_along(&mut self, next: Self) -> Result<bool, Self>
    where
        Self: Sized,
    {
        Err(next)
    }
    fn go(self, forced: bool);
    fn mark_now() -> u64 {
        0
    }
    fn mark_later() -> u64 {
        0
    }
    fn raises(&self) -> bool {
        true
    }
    fn marked(&mut self, _mark: u64) {}
}

struct Entry<W> {
    number: u64,
    queue: usize,
    what: W,
    mark: u64,
}

struct State<W> {
    items: VecDeque<Entry<W>>,
    next: u64,
    running: Option<usize>,
    asked: u64,
    served: u64,
    presents: usize,
    runs: usize,
    floors: Vec<(usize, u64)>,
    stuck: Option<Instant>,
    force_before: u64,
}

impl<W> State<W> {
    fn floor(&self, queue: usize) -> u64 {
        self.floors.iter().find(|f| f.0 == queue).map_or(0, |f| f.1)
    }

    fn raise(&mut self, queue: usize, mark: u64) {
        match self.floors.iter_mut().find(|f| f.0 == queue) {
            Some(f) => f.1 = f.1.max(mark),
            None => self.floors.push((queue, mark)),
        }
    }
}

struct Idle(u64, bool);

impl Drop for Idle {
    fn drop(&mut self) {
        if self.0 != 0 {
            crate::chain::submit_idle(self.1, crate::chain::stamp().saturating_sub(self.0));
        }
    }
}

pub(super) struct Lane<W: Work> {
    state: Mutex<State<W>>,
    work: Condvar,
    moved: Condvar,
    fold_force: OnceLock<Option<Duration>>,
}

fn fold_force() -> Option<Duration> {
    let ms: u64 = std::env::var("LEILA_FOLD_FORCE_MS").ok()?.trim().parse().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

impl<W: Work> Lane<W> {
    pub(super) const fn new() -> Self {
        Lane {
            state: Mutex::new(State {
                items: VecDeque::new(),
                next: 0,
                running: None,
                asked: 0,
                served: 0,
                presents: 0,
                runs: 0,
                floors: Vec::new(),
                stuck: None,
                force_before: 0,
            }),
            work: Condvar::new(),
            moved: Condvar::new(),
            fold_force: OnceLock::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<W>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put(state: &mut State<W>, queue: usize, what: W, mark: u64) {
        state.presents += usize::from(what.shows());
        state.runs += usize::from(what.runs());
        let number = state.next;
        state.next += 1;
        state.items.push_back(Entry { number, queue, what, mark });
    }

    pub(super) fn push(&self, queue: usize, what: impl IntoIterator<Item = W>) {
        let what: Vec<W> = what.into_iter().collect();
        let mark = if what.iter().any(W::runs) { W::mark_now() } else { 0 };
        let mut state = self.lock();
        for what in what {
            Self::put(&mut state, queue, what, mark);
        }
        state.asked += 1;
        gaps::change(Change::Notify);
        drop(state);
        self.work.notify_one();
    }

    pub(super) fn push_behind(&self, queue: usize, always: bool, what: W, now: impl FnOnce()) {
        let mut state = self.lock();
        if always || state.running == Some(queue) || state.items.iter().any(|e| e.queue == queue) {
            Self::put(&mut state, queue, what, 0);
        } else {
            now();
        }
        state.asked += 1;
        gaps::change(Change::Notify);
        drop(state);
        self.work.notify_one();
    }

    pub(super) fn wake(&self) {
        let mut state = self.lock();
        if state.items.is_empty() {
            return;
        }
        state.asked += 1;
        gaps::change(Change::Notify);
        drop(state);
        self.work.notify_one();
    }

    pub(super) fn force(&self) {
        let mut state = self.lock();
        if state.items.is_empty() {
            return;
        }
        state.force_before = state.next;
        state.asked += 1;
        gaps::change(Change::Notify);
        drop(state);
        self.work.notify_one();
    }

    pub(super) fn drain(&self) {
        let folded: Vec<W::Ask> =
            self.lock().items.iter().filter(|e| e.what.folded()).filter_map(|e| e.what.ask()).collect();
        folded.iter().for_each(W::settle);
        let mut state = self.lock();
        if state.items.is_empty() && state.running.is_none() {
            return;
        }
        state.asked += 1;
        gaps::change(Change::Notify);
        let ticket = state.asked;
        self.work.notify_one();
        while state.served < ticket {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn wait_presents(&self, most: usize) {
        let mut state = self.lock();
        while state.presents > most {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn wait_runs(&self, most: usize) {
        let mut state = self.lock();
        while state.runs > most && state.served < state.asked {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn waiting(&self, after: u64, most: usize) -> Vec<(u64, Vec<(usize, usize)>)> {
        let mut out: Vec<(u64, Vec<(usize, usize)>)> = Vec::new();
        let mut blocked: Vec<usize> = Vec::new();
        let mut refused: Vec<u64> = Vec::new();
        let state = self.lock();
        for e in &state.items {
            if blocked.contains(&e.queue) {
                refused.push(e.number);
                continue;
            }
            if e.what.folded() || e.what.ask().is_some() {
                blocked.push(e.queue);
                refused.push(e.number);
                continue;
            }
            if e.number < after {
                continue;
            }
            let mut ranges = Vec::new();
            match e.what.ask_ranges(&mut ranges) {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    refused.push(e.number);
                    continue;
                }
            }
            match out.iter_mut().find(|o| o.0 == e.number) {
                Some(o) => o.1.extend(ranges),
                None => {
                    if out.len() >= most {
                        continue;
                    }
                    out.push((e.number, ranges));
                }
            }
        }
        drop(state);
        out.retain(|o| !refused.contains(&o.0));
        out
    }

    fn serve(&self) -> ! {
        let mut blocked = Reason::Unknown;
        loop {
            let (asked, limit) = {
                let mut state = self.lock();
                while state.asked == state.served {
                    gaps::change(Change::Park(if state.items.is_empty() { Reason::NoEntries } else { blocked }));
                    let empty = state.items.is_empty();
                    let idle = crate::chain::stamp();
                    let _idle = Idle(idle, empty);
                    if empty {
                        state = self.work.wait(state).unwrap_or_else(|e| e.into_inner());
                    } else {
                        let (back, out) =
                            self.work.wait_timeout(state, Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner());
                        state = back;
                        if out.timed_out() {
                            break;
                        }
                    }
                }
                gaps::change(Change::Resume);
                (state.asked, state.next)
            };
            blocked = self.look(limit);
            let mut state = self.lock();
            state.served = state.served.max(asked);
            drop(state);
            self.moved.notify_all();
        }
    }

    fn look(&self, limit: u64) -> Reason {
        loop {
            if let Err(blocked) = self.step(limit) { return blocked; }
        }
    }

    fn unfold(state: &mut State<W>, at: usize, entry: Entry<W>) {
        let began = Instant::now();
        let (number, queue, runs, mark) = (entry.number, entry.queue, usize::from(entry.what.runs()), entry.mark);
        let parts = entry.what.unfold();
        STATS[UNFOLDING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        state.runs -= runs;
        state.runs += parts.iter().filter(|p| p.runs()).count();
        for (i, what) in parts.into_iter().enumerate() {
            state.items.insert(at + i, Entry { number, queue, what, mark });
        }
    }

    fn past_folded(&self, limit: u64) -> Option<u64> {
        let most = (*self.fold_force.get_or_init(fold_force))?;
        let mut state = self.lock();
        let present = state.items.iter().find(|e| e.number < limit && e.what.shows())?.number;
        let since = *state.stuck.get_or_insert_with(Instant::now);
        if since.elapsed() < most {
            return None;
        }
        tracing::warn!(
            ms = since.elapsed().as_millis() as u64,
            "a present went past work whose parts are not known yet: the frame is shown without its draws"
        );
        Some(present)
    }

    fn step(&self, limit: u64) -> Result<(), Reason> {
        let mut heads: Vec<(u64, usize, Option<W::Ask>, bool)> = Vec::new();
        let mut folded = false;
        {
            let state = self.lock();
            for e in state.items.iter().take_while(|e| e.number < limit) {
                if !heads.iter().any(|h| h.1 == e.queue) {
                    heads.push((e.number, e.queue, e.what.ask(), e.what.shows()));
                    folded |= e.what.folded();
                }
            }
        }
        let Some(&(first, ..)) = heads.first() else {
            return Err(Reason::Unknown);
        };
        let ready = heads.iter().find(|(number, _, ask, shows)| match ask {
            Some(ask) => W::met(ask),
            None => !shows || *number == first || !super::forces(),
        });
        let (number, forced) = match ready {
            Some(head) => (head.0, false),
            None => {
                let blocked = || {
                    #[cfg(feature = "diagnostics")]
                    let tracing = crate::timeline::on();
                    #[cfg(not(feature = "diagnostics"))]
                    let tracing = false;
                    if cfg!(test) || gaps::enabled() || tracing {
                        Reason::heads(heads.iter().map(|h| h.2.as_ref().map_or(Reason::Unknown, W::reason)))
                    } else {
                        Reason::Unknown
                    }
                };
                if folded {
                    let Some(present) = self.past_folded(limit) else {
                        return Err(blocked());
                    };
                    (present, true)
                } else {
                    let state = self.lock();
                    let present = state.items.iter().any(|e| e.number < limit && e.what.shows());
                    if !super::forces() || !(present || first < state.force_before) {
                        return Err(blocked());
                    }
                    (first, true)
                }
            }
        };
        let mut entry = {
            let mut state = self.lock();
            let Some(at) = state.items.iter().position(|e| e.number == number) else {
                return Err(Reason::Unknown);
            };
            let Some(entry) = state.items.remove(at) else {
                return Err(Reason::Unknown);
            };
            state.stuck = None;
            state.running = Some(entry.queue);
            entry
        };
        let (shows, mut runs) = (entry.what.shows(), usize::from(entry.what.runs()));
        let mut mark = entry.mark;
        if entry.what.ask().is_some() && !entry.what.folded() && entry.what.raises() {
            let later = W::mark_later();
            self.lock().raise(entry.queue, later);
        }
        if entry.what.folded() {
            let mut state = self.lock();
            state.running = None;
            let at = state.items.iter().position(|e| e.number > entry.number).unwrap_or(state.items.len());
            Self::unfold(&mut state, at, entry);
            drop(state);
            self.moved.notify_all();
            return Ok(());
        }
        let mut joined = false;
        while runs > 0 && !forced {
            let next = {
                let mut state = self.lock();
                let at = state.items.iter().position(|e| e.queue == entry.queue && e.number < limit);
                at.and_then(|at| Some((at, state.items.remove(at)?)))
            };
            let Some((at, next)) = next else {
                break;
            };
            if next.what.folded() {
                let free = next.what.ask().is_none_or(|ask| W::met(&ask));
                let mut state = self.lock();
                if free {
                    Self::unfold(&mut state, at, next);
                    continue;
                }
                state.items.insert(at, next);
                break;
            }
            let Entry { number, queue, what, mark: theirs } = next;
            let waits = what.ask().is_some() && what.raises();
            match entry.what.take_along(what) {
                Ok(run) => {
                    joined = true;
                    runs += usize::from(run);
                    mark = mark.max(theirs);
                    if waits {
                        let later = W::mark_later();
                        self.lock().raise(queue, later);
                    }
                }
                Err(what) => {
                    self.lock().items.insert(at, Entry { number, queue, what, mark: theirs });
                    break;
                }
            }
        }
        if runs > 0 {
            let floor = self.lock().floor(entry.queue);
            entry.what.marked(mark.max(floor));
        }
        if crate::askline::on() {
            crate::askline::serving((!joined && !forced && runs > 0).then_some(entry.number));
            crate::askline::line_moved();
        }
        entry.what.go(forced);
        if crate::askline::on() {
            crate::askline::serving(None);
        }
        {
            let mut state = self.lock();
            state.running = None;
            state.presents -= usize::from(shows);
            state.runs -= runs;
        }
        self.moved.notify_all();
        Ok(())
    }
}

type Recordings = std::sync::Arc<[std::sync::Arc<crate::list::thin::Recording>]>;

fn let_go(recordings: Recordings) {
    static TO: std::sync::OnceLock<Option<std::sync::mpsc::Sender<Recordings>>> = std::sync::OnceLock::new();
    let to = TO.get_or_init(|| {
        let (to, from) = std::sync::mpsc::channel::<Recordings>();
        std::thread::Builder::new().name("leila-let-go".into()).spawn(move || from.into_iter().for_each(drop)).ok().map(|_| to)
    });
    if let Some(Err(back)) = to.as_ref().map(|to| to.send(recordings)) {
        drop(back.0);
    }
}

enum Job {
    Wait(crate::fence::FenceRef, u64),
    Value(usize, crate::list::ValueWait),
    Run(usize, Vec<crate::list::Detached>, Vec<usize>),
    Lists(usize, Recordings),
    Joined(usize, Vec<crate::list::Detached>, Vec<usize>, Vec<usize>, Vec<(crate::fence::FenceRef, u64)>),
    Signal(crate::fence::FenceRef, u64),
    Present(
        Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
        Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
        super::Shown,
    ),
}

unsafe impl Send for Job {}

enum Ask {
    Wait(crate::fence::FenceRef, u64),
    Value(crate::list::ValueWait),
    Lists(Recordings),
}

impl Work for Job {
    type Ask = Ask;

    fn ask(&self) -> Option<Ask> {
        match self {
            Job::Wait(fence, value) => Some(Ask::Wait(fence.clone(), *value)),
            Job::Value(_, wait) => Some(Ask::Value(*wait)),
            Job::Lists(_, lists) => Some(Ask::Lists(lists.clone())),
            _ => None,
        }
    }

    fn folded(&self) -> bool {
        matches!(self, Job::Lists(..))
    }

    fn ask_ranges(&self, out: &mut Vec<(usize, usize)>) -> Option<bool> {
        let (lists, order) = match self {
            Job::Run(_, lists, order) | Job::Joined(_, lists, order, ..) => (lists, order),
            _ => return Some(false),
        };
        for &i in order {
            let list = lists.get(i)?;
            if !crate::host::refresh_spans(list.host(), out) {
                return None;
            }
        }
        Some(true)
    }

    fn unfold(self) -> Vec<Self> {
        let Job::Lists(queue, recordings) = self else {
            return vec![self];
        };
        let lists: Vec<This> = recordings.iter().map(|r| r.back()).collect();
        if crate::heap_twin::active() {
            for (r, &l) in recordings.iter().zip(&lists) {
                if let Some(host) = crate::list::host_list_held(l) {
                    host.twin_seq.store(r.twin_seq.load(std::sync::atomic::Ordering::SeqCst), std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        let jobs = jobs_of(queue as This, &lists);
        let runs = jobs.iter().filter(|j| j.runs()).count() as u64;
        QUEUED.fetch_add(runs, Relaxed);
        QUEUED.fetch_sub(1, Relaxed);
        STATS[RUNS].fetch_add(runs, Relaxed);
        let_go(recordings);
        jobs
    }

    fn settle(ask: &Ask) {
        if let Ask::Lists(recordings) = ask {
            recordings.iter().for_each(|r| r.wait());
        }
    }

    fn mark_now() -> u64 {
        if crate::heap_marks::on() { crate::descriptor::round_after_now() } else { 0 }
    }

    fn mark_later() -> u64 {
        if crate::heap_marks::on() { crate::descriptor::round_after_now() } else { 0 }
    }

    fn raises(&self) -> bool {
        if !crate::heap_marks::on() {
            return true;
        }
        match self {
            Job::Value(_, wait) => wait.met(),
            _ => true,
        }
    }

    fn marked(&mut self, mark: u64) {
        crate::heap_marks::set_mark(mark);
    }

    fn reason(ask: &Ask) -> Reason {
        match ask {
            Ask::Lists(recordings) => {
                #[cfg(feature = "diagnostics")]
                if crate::timeline::on() {
                    for r in recordings.iter().filter(|r| !r.done()) {
                        crate::timeline::point("lane awaiting recording", std::sync::Arc::as_ptr(r) as u64);
                    }
                }
                let _ = recordings;
                Reason::Recording
            }
            Ask::Wait(..) => Reason::Fence,
            Ask::Value(..) => Reason::Value,
        }
    }

    fn met(ask: &Ask) -> bool {
        match ask {
            Ask::Wait(fence, value) => crate::fence::completed(fence.as_this()) >= *value,
            Ask::Value(wait) => super::value_met(wait),
            Ask::Lists(recordings) => recordings.iter().all(|r| r.done()),
        }
    }

    fn shows(&self) -> bool {
        matches!(self, Job::Present(..))
    }

    fn runs(&self) -> bool {
        matches!(self, Job::Run(..) | Job::Joined(..) | Job::Lists(..))
    }

    fn take_along(&mut self, next: Job) -> Result<bool, Job> {
        let (most, most_lists) = crate::host::joins();
        if most < 2 {
            return Err(next);
        }
        let (queue, count, lists, signals) = match self {
            Job::Run(queue, lists, order) => (*queue, 1, (&*lists, &*order), &[][..]),
            Job::Joined(queue, lists, order, parts, signals) => (*queue, 1 + parts.len(), (&*lists, &*order), &signals[..]),
            _ => return Err(next),
        };
        let hosts = || lists.1.iter().map(|&i| lists.0[i].host());
        match &next {
            Job::Value(_, wait) => {
                let met = wait.met();
                let ahead = !met && crate::host::late_met_known(wait) == Some(true);
                if !met && !ahead && !hosts().any(|list| crate::host::will_meet(list, wait)) {
                    return Err(next);
                }
                if ahead && crate::host::two_queues::on() && !hosts().any(|list| crate::host::will_meet(list, wait)) {
                    crate::host::two_queues::value_passed(queue, wait);
                }
            }
            Job::Wait(fence, value) => {
                let value = *value;
                if crate::fence::completed(fence.as_this()) < value
                    && !signals.iter().any(|(f, v)| f.as_this() == fence.as_this() && *v >= value)
                {
                    return Err(next);
                }
            }
            Job::Signal(..) => {}
            Job::Run(_, more, order) => {
                let runs: Vec<&crate::host::HostList> = order.iter().map(|&i| more[i].host()).collect();
                if count >= most || lists.1.len() + runs.len() > most_lists || !crate::host::joinable(hosts(), &runs) {
                    return Err(next);
                }
            }
            Job::Joined(..) | Job::Present(..) | Job::Lists(..) => return Err(next),
        }
        let taken = std::mem::replace(self, Job::Wait(crate::fence::FenceRef::none(), 0));
        let (queue, mut lists, mut order, mut parts, mut signals) = match taken {
            Job::Run(queue, lists, order) => (queue, lists, order, Vec::new(), Vec::new()),
            Job::Joined(queue, lists, order, parts, signals) => (queue, lists, order, parts, signals),
            other => {
                *self = other;
                return Err(next);
            }
        };
        let run = matches!(next, Job::Run(..));
        match next {
            Job::Run(_, more, then) => {
                parts.push(order.len());
                order.extend(then.into_iter().map(|i| i + lists.len()));
                lists.extend(more);
                STATS[JOINED].fetch_add(1, Relaxed);
            }
            Job::Signal(fence, value) => signals.push((fence, value)),
            _ => {}
        }
        *self = Job::Joined(queue, lists, order, parts, signals);
        Ok(run)
    }

    fn go(self, forced: bool) {
        let began = Instant::now();
        let stamp = crate::chain::stamp();
        let shown = match &self {
            Job::Present(_, _, shown) => Some(shown.frame),
            _ => None,
        };
        let operation = match self {
            Job::Run(..) => "the line: a submission",
            Job::Joined(..) => "the line: submissions joined",
            Job::Present(..) => "the line: a present",
            Job::Signal(..) => "the line: a signal",
            _ => "the line: a wait that is met",
        };
        let _doing = crate::timeline::span(operation);
        if forced {
            STATS[FORCED].fetch_add(1, Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Forced, 1);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a queue still stood at a wait at a present: it was not met"));
        }
        match self {
            Job::Wait(..) | Job::Lists(..) => {}
            Job::Value(queue, wait) => {
                if !forced {
                    crate::host::two_queues::value_passed(queue, &wait);
                }
            }
            Job::Run(queue, lists, order) => {
                #[cfg(feature = "diagnostics")]
                crate::capture::op(queue, || format!("RUN submission of {} lists (its thread's)", order.len()));
                let after = crate::host::two_queues::take_after(queue);
                crate::host::two_queues::for_title(super::kind_of(queue), after, || match crate::host::host() {
                    Some(host) => host.execute_late(lists, order),
                    None => drop(lists),
                });
                QUEUED.fetch_sub(1, Relaxed);
            }
            Job::Joined(queue, lists, order, parts, signals) => {
                #[cfg(feature = "diagnostics")]
                crate::capture::op(queue, || {
                    format!("RUN {} parts of submissions in one, {} lists (its thread's)", 1 + parts.len(), order.len())
                });
                let after = crate::host::two_queues::take_after(queue);
                crate::host::two_queues::for_title(super::kind_of(queue), after, || match crate::host::host() {
                    Some(host) => host.execute_parts(lists, order, &parts),
                    None => drop(lists),
                });
                QUEUED.fetch_sub(1 + parts.len() as u64, Relaxed);
                for (fence, value) in signals {
                    if !crate::host::late_signal(fence.as_this(), value) {
                        crate::fence::set(fence.as_this(), value);
                    }
                }
            }
            Job::Signal(fence, value) => {
                if !crate::host::late_signal(fence.as_this(), value) {
                    crate::fence::set(fence.as_this(), value);
                }
            }
            Job::Present(texture, overlay, shown) => {
                if let Some((texture, state)) = texture {
                    let state = if state == u32::MAX { texture.state.load(Relaxed) } else { state };
                    let over = overlay.as_ref().map(|(ov, ov_state)| {
                        let st = if *ov_state == u32::MAX { ov.state.load(Relaxed) } else { *ov_state };
                        (&ov.texture, st)
                    });
                    super::show_planes(&texture.texture, state, over, shown);
                }
                QUEUED.fetch_sub(1, Relaxed);
            }
        }
        crate::heap_marks::set_mark(0);
        if stamp != 0 {
            crate::chain::job(stamp, shown);
        }
        let elapsed_us = began.elapsed().as_micros() as u64;
        STATS[BUSY].fetch_add(elapsed_us, Relaxed);
        if elapsed_us >= 10_000 && crate::host::submission_timing() {
            tracing::info!(operation, elapsed_us, queued = QUEUED.load(Relaxed), forced, "slow submission worker job");
        }
    }
}

static LANE: Lane<Job> = Lane::new();

static QUEUED: AtomicU64 = AtomicU64::new(0);

static STATS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
const RUNS: usize = 0;
const PRESENTS: usize = 1;
const DEPTH: usize = 2;
const DEEPEST: usize = 3;
const ROOM: usize = 4;
const AT_PRESENT: usize = 5;
const DRAINING: usize = 6;
const DRAINS: usize = 7;
const BUSY: usize = 8;
const FORCED: usize = 9;
const JOINED: usize = 10;
const UNFOLDING: usize = 11;

fn runs_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| number("LEILA_SUBMIT_DEPTH").unwrap_or(64).max(1))
}

fn frames_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| number("LEILA_SUBMIT_FRAMES").unwrap_or(1))
}

fn number(name: &str) -> Option<usize> {
    std::env::var(name).ok()?.trim().parse().ok()
}

thread_local! {
    static OURS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn on() -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab::pick("LEILA_ASYNC_SUBMIT") {
        return on && started();
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        (std::env::var_os("LEILA_ASYNC_SUBMIT").is_some_and(|v| v == "1") || crate::list::thin::wanted()) && started()
    })
}

#[cfg(any(feature = "diagnostics", feature = "ab"))]
pub(super) fn leave() {
    LANE.wait_presents(0);
    LANE.drain();
}

fn started() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !crate::host::late_free_present() || !super::cuts() {
            tracing::warn!("LEILA_ASYNC_SUBMIT=1 needs the relay and lists cut at their waits: submissions are prepared by the thread that makes them");
            return false;
        }
        let worker = || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            crate::cores::keep_submit_core("leila-submit");
            crate::host::watch_pipe::ensure_started();
            OURS.set(true);
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| LANE.serve()));
            if ended.is_err() {
                crate::host::fail(format_args!("the thread that prepares and sends submissions panicked"));
            }
        };
        match std::thread::Builder::new().name("leila-submit".into()).spawn(worker) {
            Ok(_) => {
                tracing::info!(
                    frames = frames_most(),
                    runs = runs_most(),
                    "submissions are prepared and sent by a thread of ours, not by the thread that submits (LEILA_ASYNC_SUBMIT=1)"
                );
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "no thread to prepare submissions: the threads that make them do");
                false
            }
        }
    })
}

pub(super) fn queued() -> u64 {
    QUEUED.load(Relaxed)
}

pub(super) fn waiting_ranges(after: u64, most: usize) -> Vec<(u64, Vec<(usize, usize)>)> {
    LANE.waiting(after, most)
}

pub(super) fn wake() {
    LANE.wake();
}

pub(super) fn force() {
    LANE.force();
}

pub(super) fn no_drain_here() {
    OURS.set(true);
}

pub(super) fn drain() {
    if OURS.get() {
        return;
    }
    let began = Instant::now();
    LANE.drain();
    STATS[DRAINING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    STATS[DRAINS].fetch_add(1, Relaxed);
}

pub(super) fn submit(this: This, lists: &[This]) {
    let queue = this as usize;
    crate::chain::title_submit(super::presented());
    if crate::list::thin::on() {
        let recordings = crate::list::thin::submitted(lists);
        if recordings.is_empty() {
            return;
        }
        let before = QUEUED.fetch_add(1, Relaxed);
        STATS[DEPTH].fetch_add(before, Relaxed);
        STATS[DEEPEST].fetch_max(before + 1, Relaxed);
        LANE.push(queue, [Job::Lists(queue, recordings)]);
        room(before + 1);
        return;
    }
    let jobs = jobs_of(this, lists);
    let runs = jobs.iter().filter(|j| j.runs()).count() as u64;
    let before = QUEUED.fetch_add(runs, Relaxed);
    STATS[RUNS].fetch_add(runs, Relaxed);
    STATS[DEPTH].fetch_add(before, Relaxed);
    STATS[DEEPEST].fetch_max(before + runs, Relaxed);
    LANE.push(queue, jobs);
    room(before + runs);
}

fn room(queued: u64) {
    if queued > runs_most() as u64 {
        let began = Instant::now();
        let _waiting = crate::timeline::span("a submission waits for room in the line");
        LANE.wait_runs(runs_most());
        STATS[ROOM].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    }
}

fn jobs_of(this: This, lists: &[This]) -> Vec<Job> {
    let queue = this as usize;
    let first = lists.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(lists.len());
    #[cfg(feature = "diagnostics")]
    crate::capture::op(queue, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {:?} lists {named:?} to the line (the first {first} in one piece)",
            super::kind_of(queue)
        )
    });
    let mut jobs: Vec<Job> = Vec::new();
    if first > 0 {
        let (taken, order) = crate::list::detach(&lists[..first]);
        jobs.push(Job::Run(queue, taken, order));
    }
    if first < lists.len() {
        for (waits, taken, order) in crate::list::detach_parts(&lists[first..]) {
            jobs.extend(waits.into_iter().map(|wait| Job::Value(queue, wait)));
            jobs.push(Job::Run(queue, taken, order));
        }
    }
    jobs
}

pub(super) fn signal(this: This, fence: This, value: u64) {
    LANE.push_behind(this as usize, false, Job::Signal(crate::fence::FenceRef::retain(fence), value), || {
        if !crate::host::late_signal(fence, value) {
            crate::fence::set(fence, value);
        }
    });
}

pub(super) fn wait(this: This, fence: This, value: u64) {
    let always = crate::fence::completed(fence) < value;
    LANE.push_behind(this as usize, always, Job::Wait(crate::fence::FenceRef::retain(fence), value), || {});
}

pub(super) fn present(
    this: This,
    texture: Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
    overlay: Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
    shown: super::Shown,
) {
    QUEUED.fetch_add(1, Relaxed);
    STATS[PRESENTS].fetch_add(1, Relaxed);
    let frame = shown.frame;
    LANE.push(this as usize, [Job::Present(texture, overlay, shown)]);
    let began = Instant::now();
    let _waiting = crate::timeline::span("a present waits for the one before it to be sent");
    LANE.wait_presents(frames_most());
    let waited = began.elapsed().as_micros() as u64;
    STATS[AT_PRESENT].fetch_add(waited, Relaxed);
    crate::chain::present_gate(frame, waited);
}

pub(super) fn line(frames: f64) {
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64).collect();
    let ms = |i: usize| s[i] / 1000.0 / frames;
    tracing::info!(
        "submissions prepared by a thread of ours, per frame (LEILA_ASYNC_SUBMIT): {:.1} in {:.1} presents, {:.1} in the line \
         when one was added (at most {:.0}); that thread worked {:.1} ms, and {:.2} ms more taking translated lists out of the \
         line (under its lock); threads of the title waited {:.1} ms for room in the \
         line, {:.1} ms at presents, {:.1} ms in {:.1} drains; waits not met at a present {:.2}; {:.1} of the \
         submissions were prepared together with the one before them (LEILA_JOIN_PARTS)",
        s[RUNS] / frames,
        s[PRESENTS] / frames,
        s[DEPTH] / s[RUNS].max(1.0),
        s[DEEPEST],
        ms(BUSY),
        ms(UNFOLDING),
        ms(ROOM),
        ms(AT_PRESENT),
        ms(DRAINING),
        s[DRAINS] / frames,
        s[FORCED] / frames,
        s[JOINED] / frames
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    type Log = Arc<Mutex<Vec<String>>>;

    enum T {
        Wait(usize, u64),
        Run(&'static str, Log),
        Slow(&'static str, Log, Arc<(Mutex<bool>, Condvar)>),
        Signal(usize, u64, Log),
        Present(&'static str, Log),
        Group(Vec<&'static str>, Log, Vec<(usize, u64)>),
        Folded(usize, u64, Vec<T>),
    }

    impl Work for T {
        type Ask = (usize, u64);
        fn ask(&self) -> Option<(usize, u64)> {
            match self {
                &T::Wait(fence, value) | &T::Folded(fence, value, _) => Some((fence, value)),
                _ => None,
            }
        }
        fn reason(_: &Self::Ask) -> Reason { Reason::Fence }
        fn met(ask: &(usize, u64)) -> bool {
            crate::fence::completed(ask.0 as This) >= ask.1
        }
        fn shows(&self) -> bool {
            matches!(self, T::Present(..))
        }
        fn runs(&self) -> bool {
            matches!(self, T::Run(..) | T::Slow(..) | T::Group(..) | T::Folded(..))
        }
        fn folded(&self) -> bool {
            matches!(self, T::Folded(..))
        }
        fn unfold(self) -> Vec<T> {
            match self {
                T::Folded(_, _, parts) => parts,
                other => vec![other],
            }
        }
        fn take_along(&mut self, next: T) -> Result<bool, T> {
            let T::Group(names, _, signals) = self else {
                return Err(next);
            };
            match next {
                T::Group(more, ..) if names.len() < 3 => {
                    names.extend(more);
                    Ok(true)
                }
                T::Wait(f, v) if crate::fence::completed(f as This) >= v || signals.contains(&(f, v)) => Ok(false),
                T::Signal(f, v, _) => {
                    signals.push((f, v));
                    Ok(false)
                }
                other => Err(other),
            }
        }
        fn go(self, forced: bool) {
            match self {
                T::Folded(..) => unreachable!("a folded one is unfolded"),
                T::Wait(..) => {
                    if forced {
                        FORCED_HERE.with(|f| f.set(f.get() + 1));
                    }
                }
                T::Run(name, log) | T::Present(name, log) => log.lock().unwrap().push(name.into()),
                T::Slow(name, log, gate) => {
                    let mut open = gate.0.lock().unwrap();
                    while !*open {
                        open = gate.1.wait(open).unwrap();
                    }
                    log.lock().unwrap().push(name.into());
                }
                T::Signal(fence, value, log) => {
                    log.lock().unwrap().push(format!("signal {value}"));
                    crate::fence::set(fence as This, value);
                }
                T::Group(names, log, signals) => {
                    log.lock().unwrap().push(names.join("+"));
                    for (fence, value) in signals {
                        crate::fence::set(fence as This, value);
                    }
                }
            }
        }
        fn ask_ranges(&self, out: &mut Vec<(usize, usize)>) -> Option<bool> {
            match self {
                T::Run(name, _) => {
                    out.push((name.len() << 16, (name.len() << 16) + 1));
                    Some(true)
                }
                T::Slow(..) => None,
                _ => Some(false),
            }
        }
        fn mark_now() -> u64 {
            NOW.get()
        }
        fn mark_later() -> u64 {
            LATER.get()
        }
        fn marked(&mut self, mark: u64) {
            let name = match self {
                T::Run(name, _) | T::Slow(name, ..) => name.to_string(),
                T::Group(names, ..) => names.join("+"),
                _ => "?".into(),
            };
            MARKS.with(|m| m.borrow_mut().push((name, mark)));
        }
    }

    #[test]
    fn asked_ahead_are_the_submissions_behind_no_wait() {
        let lane: Lane<T> = Lane::new();
        let log: Log = Arc::default();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let fence = 0x7a5c_0001usize;
        lane.push(0, [T::Run("a", log.clone()), T::Wait(fence, 1), T::Run("bb", log.clone())]);
        lane.push(1, [T::Run("ccc", log.clone()), T::Slow("d", log.clone(), gate), T::Present("p", log.clone())]);
        lane.push(1, [T::Run("eeee", log.clone())]);
        lane.push(2, [T::Folded(fence, 1, vec![]), T::Run("fffff", log.clone())]);
        let waiting = lane.waiting(0, 8);
        let numbers: Vec<u64> = waiting.iter().map(|w| w.0).collect();
        assert_eq!(numbers, vec![0, 3, 6]);
        assert_eq!(waiting[1].1, vec![(3 << 16, (3 << 16) + 1)]);
        assert_eq!(lane.waiting(1, 8).iter().map(|w| w.0).collect::<Vec<_>>(), vec![3, 6]);
        assert_eq!(lane.waiting(0, 1).iter().map(|w| w.0).collect::<Vec<_>>(), vec![0]);
    }

    thread_local! {
        static FORCED_HERE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static LATER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static MARKS: std::cell::RefCell<Vec<(String, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    #[test]
    fn a_submission_needs_what_was_written_before_it_and_its_queues_waits() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        NOW.set(5);
        lane.push(1, [run("a")]);
        NOW.set(6);
        lane.push(1, [T::Wait(f, 1), run("b")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("a".to_string(), 5)], "b stands at its wait");
        LATER.set(9);
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(MARKS.take(), [("b".to_string(), 9)]);
        NOW.set(7);
        lane.push(2, [run("c")]);
        NOW.set(3);
        lane.push(1, [run("d")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("c".to_string(), 7), ("d".to_string(), 9)]);
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        NOW.set(10);
        LATER.set(12);
        lane.push(3, [part("x"), T::Wait(f, 1), part("y")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("x+y".to_string(), 12)]);
        lane.push(3, [T::Present("present", log.clone())]);
        look(&lane);
        assert!(MARKS.take().is_empty());
        assert_eq!(*log.lock().unwrap(), ["a", "b", "c", "d", "x+y", "present"]);
    }

    fn fence() -> usize {
        let mut f = std::ptr::null();
        assert_eq!(crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut f), super::super::S_OK);
        f as usize
    }

    fn value(f: usize) -> u64 {
        crate::fence::completed(f as This)
    }

    fn look(lane: &Lane<T>) {
        let limit = lane.lock().next;
        lane.look(limit);
    }

    #[test]
    fn a_delayed_fence_reports_its_head_until_the_producer_finishes() {
        let lane = Lane::new();
        let f = fence();
        let log: Log = Default::default();
        lane.push(1, [T::Wait(f, 2), T::Run("after", log.clone())]);
        assert_eq!(lane.look(u64::MAX), Reason::Fence);
        assert!(log.lock().unwrap().is_empty());
        lane.push(2, [T::Signal(f, 2, log.clone())]);
        lane.look(u64::MAX);
        assert!(lane.lock().items.is_empty());
        assert_eq!(*log.lock().unwrap(), ["signal 2", "after"]);
    }

    #[test]
    fn queues_keep_their_order_and_wait_for_each_others_fences() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        lane.push(2, [T::Wait(f, 1), run("compute")]);
        lane.push(1, [run("draw 1")]);
        lane.push_behind(1, false, T::Signal(f, 1, log.clone()), || panic!("the queue is not empty"));
        lane.push(1, [run("draw 2")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw 1", "signal 1", "compute", "draw 2"]);
        assert_eq!(value(f), 1);
        let mut done = false;
        lane.push_behind(1, false, T::Signal(f, 2, log.clone()), || done = true);
        assert!(done);
    }

    #[test]
    fn submissions_take_those_behind_them_along() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        lane.push(1, [part("a"), T::Wait(f, 0), part("b")]);
        lane.push(2, [part("other queue"), T::Wait(f, 1), part("behind a's signal")]);
        lane.push(1, [T::Signal(f, 1, log.clone()), T::Wait(f, 1), part("c"), part("d")]);
        lane.push(1, [T::Wait(f, 9), part("held"), T::Present("present", log.clone()), part("next frame")]);
        let limit = lane.lock().next;
        lane.push(1, [part("later")]);
        lane.look(limit);
        assert_eq!(
            *log.lock().unwrap(),
            ["a+b+c", "other queue+behind a's signal", "d", "held", "present", "next frame"],
            "{:?}",
            lane.lock().items.len()
        );
        look(&lane);
        assert_eq!(log.lock().unwrap().last().unwrap(), "later");
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len()), (0, 0, 0));
    }

    #[test]
    fn a_present_goes_behind_everything_before_it_met_or_not() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        lane.push(2, [T::Wait(f, 9), run("held")]);
        lane.push(1, [run("draw")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw"], "the wait holds its queue and no other");
        lane.push(1, [T::Present("present", log.clone())]);
        lane.push(1, [run("next frame")]);
        lane.push(2, [T::Wait(f, 10), run("held again")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw", "held", "present", "next frame"]);
        assert_eq!(FORCED_HERE.get(), 1);
        crate::fence::set(f as This, 10);
        look(&lane);
        assert_eq!(log.lock().unwrap().last().unwrap(), "held again");
        assert_eq!(FORCED_HERE.get(), 1);
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len()), (0, 0, 0));
    }

    #[test]
    fn a_forced_fence_wait_has_what_is_before_it_go_without_a_present() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        lane.push(2, [T::Wait(f, 9), run("held")]);
        look(&lane);
        assert!(log.lock().unwrap().is_empty(), "the wait holds its queue");
        let forced = FORCED_HERE.get();
        lane.force();
        lane.push(2, [T::Wait(f, 10), run("held again")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["held"]);
        assert_eq!(FORCED_HERE.get(), forced + 1);
        assert_eq!(lane.lock().items.len(), 2, "what came after the force waits");
    }

    #[test]
    fn a_present_goes_past_folded_work_only_after_the_limit() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        lane.push(1, [T::Folded(f, 1, vec![run("lists")])]);
        lane.push(1, [T::Present("present", log.clone())]);
        look(&lane);
        assert!(log.lock().unwrap().is_empty(), "without the switch it stands");
        let lane = Lane::new();
        lane.fold_force.set(Some(Duration::from_millis(30))).unwrap();
        lane.push(1, [T::Folded(f, 1, vec![run("lists")])]);
        lane.push(1, [T::Present("present", log.clone())]);
        lane.push(1, [run("next frame")]);
        look(&lane);
        assert!(log.lock().unwrap().is_empty(), "not before the limit");
        std::thread::sleep(Duration::from_millis(40));
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["present"], "what is behind the folded work on its queue stays");
        assert_eq!(lane.lock().presents, 0);
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["present", "lists", "next frame"]);
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len(), state.stuck), (0, 0, 0, None));
    }

    #[test]
    fn the_title_goes_on_and_is_told_in_order() {
        let lane: &'static Lane<T> = Box::leak(Box::new(Lane::new()));
        std::thread::spawn(|| lane.serve());
        let log: Log = Default::default();
        let f = fence();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        lane.push(1, [T::Slow("slow", log.clone(), gate.clone())]);
        lane.push_behind(1, false, T::Signal(f, 1, log.clone()), || panic!("behind the submission"));
        lane.push(1, [T::Present("present 1", log.clone())]);
        lane.wait_presents(1);
        assert_eq!(value(f), 0);
        assert!(log.lock().unwrap().is_empty());
        while lane.lock().running.is_none() {
            std::thread::yield_now();
        }
        lane.push(1, [T::Run("second", log.clone())]);
        lane.push(1, [T::Present("present 2", log.clone())]);
        let opener = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                *gate.0.lock().unwrap() = true;
                gate.1.notify_all();
            })
        };
        lane.wait_presents(1);
        assert!(value(f) == 1, "the first frame was done");
        lane.drain();
        assert_eq!(*log.lock().unwrap(), ["slow", "signal 1", "present 1", "second", "present 2"]);
        opener.join().unwrap();
        lane.push(1, [T::Wait(f, 5), T::Run("after the wait", log.clone())]);
        lane.drain();
        assert_eq!(log.lock().unwrap().len(), 5);
        lane.wait_runs(0);
        crate::fence::set(f as This, 5);
        while log.lock().unwrap().len() < 6 {
            std::thread::yield_now();
        }
    }
}
