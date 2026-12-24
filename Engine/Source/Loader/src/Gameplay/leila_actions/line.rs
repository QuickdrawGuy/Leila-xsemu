use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub(super) const STALE: Duration = Duration::from_secs(5);

pub(super) struct Line<T>(VecDeque<(Instant, T)>);

impl<T> Line<T> {
    pub(super) const fn new() -> Line<T> {
        Line(VecDeque::new())
    }

    pub(super) fn join(&mut self, now: Instant, asked: T, replaces: impl Fn(&T, &T) -> bool) {
        self.0.retain(|(_, old)| !replaces(&asked, old));
        self.0.push_back((now, asked));
    }

    pub(super) fn take(&mut self, now: Instant, stays: impl Fn(&T) -> bool) -> (Vec<T>, usize) {
        let all = self.0.len();
        let kept: Vec<T> =
            self.0.drain(..).filter(|(at, asked)| now.duration_since(*at) < STALE || stays(asked)).map(|(_, asked)| asked).collect();
        let dropped = all - kept.len();
        (kept, dropped)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn waited(&self, now: Instant) -> Duration {
        self.0.front().map_or(Duration::ZERO, |(at, _)| now.duration_since(*at))
    }
}

pub(super) const LARGE: i64 = 100_000;
const SMALL: i64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    Wait,
    Send(i64),
    Done,
    Stop,
}

#[derive(Debug)]
pub(super) struct Purse {
    pub(super) want: i64,
    pub(super) got: i64,
    part: i64,
    before: i64,
    late: i64,
    most: i64,
}

impl Purse {
    pub(super) fn new(want: i64) -> Purse {
        Purse { want, got: 0, part: 0, before: 0, late: 0, most: LARGE }
    }

    pub(super) fn next(&self) -> Next {
        let left = self.want - self.got;
        if left <= 0 { Next::Done } else { Next::Send(left.min(self.most)) }
    }

    pub(super) fn sent(&mut self, part: i64, total: i64) {
        (self.part, self.before) = (part, total);
    }

    pub(super) fn look(&mut self, total: i64, waited: Duration) -> Next {
        let rise = total - self.before;
        let patience = Duration::from_secs(if self.part > SMALL { 4 } else { 10 });
        if rise < self.part && waited < patience {
            return Next::Wait;
        }
        if rise < 0 || rise == 0 && self.part <= SMALL {
            return Next::Stop;
        }
        if rise == 0 {
            self.most = SMALL;
        }
        let came = rise.min(self.part + self.late);
        self.late += self.part - came;
        self.got += came;
        self.part = 0;
        self.next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_millis(60);
    const LONG: Duration = Duration::from_secs(11);

    #[test]
    fn a_switch_pressed_many_times_arrives_once_and_as_it_was_left() {
        let mut line = Line::new();
        let now = Instant::now();
        let same = |new: &(u32, bool), old: &(u32, bool)| new.0 == old.0;
        for on in [true, false, true, false] {
            line.join(now, (1, on), same);
        }
        line.join(now, (2, true), same);
        assert_eq!(line.take(now, |_| true), (vec![(1, false), (2, true)], 0));
        assert!(line.is_empty());
    }

    #[test]
    fn what_was_asked_long_ago_is_dropped_unless_it_stays_true() {
        let mut line = Line::new();
        let then = Instant::now();
        let now = then + STALE + SOON;
        line.join(then, "jump", |_, _| false);
        line.join(then, "switch", |_, _| false);
        line.join(now, "late jump", |_, _| false);
        assert_eq!(line.waited(now), STALE + SOON);
        assert_eq!(line.take(now, |a| *a == "switch"), (vec!["switch", "late jump"], 1));
        assert_eq!(line.waited(now), Duration::ZERO);
    }

    fn give(purse: &mut Purse, total: &mut i64, mut game: impl FnMut(i64) -> i64) -> Next {
        let mut next = purse.next();
        for _ in 0..500 {
            let Next::Send(part) = next else { return next };
            purse.sent(part, *total);
            *total += game(part);
            next = purse.look(*total, SOON);
            if next == Next::Wait {
                next = purse.look(*total, LONG);
            }
        }
        panic!("it never ends");
    }

    #[test]
    fn a_million_arrives_in_parts() {
        let (mut purse, mut total) = (Purse::new(1_000_000), 1_528);
        assert_eq!(give(&mut purse, &mut total, |part| part), Next::Done);
        assert_eq!((total, purse.got), (1_001_528, 1_000_000));
    }

    #[test]
    fn more_asked_for_meanwhile_is_added_too() {
        let mut purse = Purse::new(1_000);
        purse.sent(1_000, 0);
        purse.want += 5_000;
        assert_eq!(purse.look(0, SOON), Next::Wait);
        assert_eq!(purse.look(1_000, SOON), Next::Send(5_000));
    }

    #[test]
    fn a_game_that_takes_only_small_parts_still_gets_it_all() {
        let (mut purse, mut total) = (Purse::new(1_000_000), 0);
        assert_eq!(give(&mut purse, &mut total, |part| if part > SMALL { 0 } else { part }), Next::Done);
        assert_eq!(total, 1_000_000);
    }

    #[test]
    fn a_full_purse_stops_and_tells_what_came() {
        let (mut purse, mut total) = (Purse::new(1_000_000), 0);
        let mut room = 130_000;
        let game = |part: i64| {
            let came = part.min(room);
            room -= came;
            came
        };
        assert_eq!(give(&mut purse, &mut total, game), Next::Stop);
        assert_eq!((total, purse.got), (130_000, 130_000));
    }

    #[test]
    fn a_late_part_is_counted() {
        let mut purse = Purse::new(200_000);
        purse.sent(100_000, 0);
        assert_eq!(purse.look(0, LONG), Next::Send(10_000));
        purse.sent(10_000, 0);
        assert_eq!(purse.look(110_000, SOON), Next::Send(10_000));
        assert_eq!((purse.got, purse.late), (110_000, 0));
    }

    #[test]
    fn money_spent_meanwhile_stops_it() {
        let mut purse = Purse::new(100_000);
        purse.sent(100_000, 500);
        assert_eq!(purse.look(400, SOON), Next::Wait);
        assert_eq!(purse.look(400, LONG), Next::Stop);
        assert_eq!(purse.got, 0);
    }
}
