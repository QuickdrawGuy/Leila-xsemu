use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
const UNIT_MASK: u64 = !0xFFFF;

pub(super) const OVER_HOLD: Duration = Duration::from_secs(10);
const ABSORB_MOST: Duration = Duration::from_secs(30);
const SHED_WITHIN: Duration = ABSORB_MOST;
const BACK_OFF: Duration = Duration::from_secs(600);
pub(super) const ROOM_HOLD: Duration = Duration::from_secs(12);
const BOUNCE_WITHIN: Duration = Duration::from_secs(300);
const MOST_BOUNCES: u32 = 4;
const EVERY: Duration = Duration::from_millis(250);
const GAP: Duration = Duration::from_secs(5);

const DOWN_LEAST: u64 = 64 * MIB;
const DOWN_MOST: u64 = 512 * MIB;
const UP: u64 = 128 * MIB;
const ROOM: u64 = 512 * MIB;
const OVER_USE: u64 = 256 * MIB;
const SLACK: u64 = 64 * MIB;
const FLOOR: u64 = 2400 * MIB;
pub(super) const START: u64 = 3000 * MIB;
const SMALL_CARD: u64 = 10 << 30;
const REFUSED_HOLD: Duration = Duration::from_secs(2);
const BRIM: u64 = 128 * MIB;
const REFUSED_GAP: Duration = Duration::from_secs(1);

pub(super) fn asked(value: Option<&str>, card: u64) -> Option<u64> {
    let small = card != 0 && card < SMALL_CARD;
    let value = value.map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty())?;
    match value.as_str() {
        "0" | "off" | "false" | "no" => None,
        "1" | "on" | "true" | "yes" => Some(if small { START } else { 0 }),
        v => v.parse::<u64>().ok().filter(|mb| (512..=65_536).contains(mb)).map(|mb| mb * MIB),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Card {
    pub(super) used: u64,
    pub(super) empty: u64,
    pub(super) budget: u64,
    pub(super) target: u64,
}

#[derive(Debug)]
pub(super) struct Relief {
    own: u64,
    floor: u64,
    goal: u64,
    budget_most: u64,
    looked: Option<Instant>,
    over_since: Option<Instant>,
    room_since: Option<Instant>,
    changed: Option<Instant>,
    raised: Option<Instant>,
    bounces: u32,
    before: u64,
    shed: Option<(Instant, u64)>,
    not_until: Option<Instant>,
    undos: u32,
    undone: bool,
    refused: Option<(Instant, Instant)>,
    brim: bool,
}

fn since(now: Instant, then: Instant) -> Duration {
    now.saturating_duration_since(then)
}

impl Relief {
    pub(super) fn new(own: u64, asked: u64, start: u64) -> Self {
        let floor = FLOOR.max(own / 5 * 3).min(asked).min(own) & UNIT_MASK;
        let goal = if start == 0 { own } else { (start & UNIT_MASK).max(floor).min(own) };
        Self {
            own,
            floor,
            goal,
            budget_most: 0,
            looked: None,
            over_since: None,
            room_since: None,
            changed: None,
            raised: None,
            bounces: 0,
            before: goal,
            shed: None,
            not_until: None,
            undos: 0,
            undone: false,
            refused: None,
            brim: false,
        }
    }

    pub(super) fn goal(&self) -> u64 {
        self.goal
    }

    pub(super) fn allowed(&self) -> u64 {
        if self.brim { self.goal.saturating_add(BRIM).min(self.own) } else { self.goal }
    }

    fn wait_out(&mut self, now: Instant, pool_used: u64, refused: bool) {
        if refused {
            let from = self.refused.filter(|(_, last)| since(now, *last) <= REFUSED_GAP).map_or(now, |(from, _)| from);
            self.refused = Some((from, now));
            if since(now, from) >= REFUSED_HOLD && self.shed.is_none() {
                self.brim = true;
            }
        } else if pool_used <= self.goal {
            self.brim = false;
        }
    }

    pub(super) fn undone(&self) -> bool {
        self.undone
    }

    fn stuck(&mut self, now: Instant, pool_used: u64) -> bool {
        if pool_used <= self.allowed().saturating_add(SLACK) {
            self.shed = None;
            return false;
        }
        let (from, used) = *self.shed.get_or_insert_with(|| {
            self.before = self.goal;
            (now, pool_used)
        });
        if since(now, from) < SHED_WITHIN {
            return false;
        }
        if pool_used.saturating_add(DOWN_LEAST) <= used {
            self.shed = Some((now, pool_used));
            return false;
        }
        true
    }

    pub(super) fn due(&self, now: Instant) -> bool {
        self.looked.is_none_or(|l| since(now, l) >= EVERY)
    }

    pub(super) fn step(
        &mut self,
        now: Instant,
        card: Option<Card>,
        pool_used: u64,
        refused: bool,
        waiting: bool,
    ) -> Option<(u64, u64)> {
        let broken = waiting || self.looked.is_some_and(|l| since(now, l) > GAP);
        self.looked = Some(now);
        let card = card.filter(|c| c.budget > 0);
        if broken || card.is_none() {
            self.over_since = None;
            self.room_since = None;
        }
        if broken && let Some((from, _)) = &mut self.shed {
            *from = now;
        }
        if waiting {
            self.refused = None;
            return None;
        }
        self.wait_out(now, pool_used, refused);
        if self.stuck(now, pool_used) {
            let from = self.goal;
            self.goal = (self.before.max(pool_used.saturating_add(OVER_USE)) & UNIT_MASK).min(self.own);
            self.not_until = Some(now + BACK_OFF * (1u32 << self.undos));
            self.undos = (self.undos + 1).min(MOST_BOUNCES);
            self.shed = None;
            self.brim = false;
            self.over_since = None;
            self.room_since = None;
            self.changed = Some(now);
            self.undone = true;
            return Some((from, self.goal));
        }
        let card = card?;
        self.budget_most = self.budget_most.max(card.budget);
        let most = self.budget_most;
        let line = if self.goal == self.own { most.saturating_add(most / 32) } else { most };
        let filled = card.used.saturating_sub(card.empty);
        if filled > line {
            self.room_since = None;
            let over = *self.over_since.get_or_insert(now);
            if since(now, over) < OVER_HOLD || self.goal <= self.floor || pool_used <= self.floor {
                return None;
            }
            if self.not_until.is_some_and(|t| now < t) {
                return None;
            }
            let shedding = pool_used > self.goal.saturating_add(SLACK);
            if shedding && self.changed.is_some_and(|c| since(now, c) < ABSORB_MOST) {
                return None;
            }
            let past = (filled - most).saturating_add(most / 16).clamp(DOWN_LEAST, DOWN_MOST);
            let from = self.goal;
            self.goal = (from.min(pool_used).saturating_sub(past) & UNIT_MASK).max(self.floor);
            if self.raised.take().is_some_and(|r| since(now, r) < BOUNCE_WITHIN) {
                self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
            }
            self.over_since = None;
            self.changed = Some(now);
            self.before = from;
            self.shed = Some((now, pool_used));
            self.brim = false;
            self.undone = false;
            return Some((from, self.goal));
        }
        self.over_since = None;
        if self.goal >= self.own || card.used > card.target || filled.saturating_add(ROOM) > card.target {
            self.room_since = None;
            return None;
        }
        let room = *self.room_since.get_or_insert(now);
        if since(now, room) < ROOM_HOLD * (1u32 << self.bounces) {
            return None;
        }
        if pool_used.saturating_add(UP) < self.goal {
            return None;
        }
        let from = self.goal;
        self.goal = from.saturating_add(UP).min(self.own);
        self.room_since = None;
        self.changed = Some(now);
        self.raised = Some(now);
        self.undone = false;
        Some((from, self.goal))
    }
}

pub(super) fn pool_budget(budget: u64, goal: u64, used: u64) -> u64 {
    if goal >= budget || used <= goal {
        return goal;
    }
    let held = used.saturating_add(SLACK).saturating_add(0xFFFF) & UNIT_MASK;
    budget.min(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: u64 = 3977 * MIB;
    const LOOK: Duration = Duration::from_millis(250);

    struct Sim {
        relief: Relief,
        now: Instant,
        budget: u64,
        rest: u64,
        wants: u64,
        holds: u64,
        pool: u64,
        pool_budget: u64,
        moves: Vec<(u64, u64)>,
        empty: u64,
        refused: bool,
    }

    impl Sim {
        fn new(asked: u64, budget: u64, used: u64, pool: u64) -> Self {
            Self {
                relief: Relief::new(OWN, asked, 0),
                now: Instant::now(),
                budget,
                rest: used - pool,
                wants: pool,
                holds: 0,
                pool,
                pool_budget: OWN,
                moves: Vec::new(),
                empty: 0,
                refused: false,
            }
        }
        fn small(rest: u64, wants: u64) -> Self {
            let mut s = Self::new(3584 * MIB, 7215 * MIB, rest, 0);
            s.relief = Relief::new(OWN, 3584 * MIB, START);
            s.wants = wants;
            s
        }
        fn used(&self) -> u64 {
            self.rest + self.pool
        }
        fn run(&mut self, time: Duration) {
            let end = self.now + time;
            while self.now < end {
                self.now += LOOK;
                let card = Card {
                    used: self.used() + self.empty,
                    empty: self.empty,
                    budget: self.budget,
                    target: self.budget - self.budget / 16,
                };
                if let Some(m) = self.relief.step(self.now, Some(card), self.pool, self.refused, false) {
                    self.moves.push(m);
                }
                let allowed = self.relief.allowed();
                let least = allowed.max(self.holds);
                self.pool = if self.pool > least {
                    (self.pool - 16 * MIB).max(least)
                } else if self.pool > allowed {
                    self.pool
                } else {
                    self.wants.min(allowed)
                };
                self.pool_budget = pool_budget(self.pool_budget, allowed, self.pool);
            }
        }
    }

    #[test]
    fn a_card_within_its_budget_never_moves_the_pool() {
        let mut s = Sim::new(3559 * MIB, 7414 * MIB, 6554 * MIB, 3900 * MIB);
        s.run(Duration::from_secs(3600));
        s.budget = 5000 * MIB;
        s.run(Duration::from_secs(3600));
        s.budget = 7414 * MIB;
        s.rest = 7600 * MIB - s.pool;
        s.run(Duration::from_secs(3600));
        assert!(s.moves.is_empty(), "{:?}", s.moves);
        assert_eq!(s.pool_budget, OWN);
    }

    #[test]
    fn an_overfull_card_gets_memory_back_in_steps_and_stays_there() {
        let mut s = Sim::new(3440 * MIB, 7168 * MIB, 8806 * MIB, 3900 * MIB);
        s.run(Duration::from_secs(9));
        assert!(s.moves.is_empty());
        s.run(Duration::from_secs(2));
        assert_eq!(s.moves, [(OWN, 3388 * MIB)]);
        s.run(Duration::from_secs(120));
        assert_eq!(s.moves, [(OWN, 3388 * MIB), (3388 * MIB, 2876 * MIB), (2876 * MIB, 2400 * MIB)]);
        assert_eq!(s.pool_budget, 2400 * MIB);
        assert_eq!(s.used(), 7306 * MIB);
        s.run(Duration::from_secs(3600));
        assert_eq!(s.moves.len(), 3);
    }

    #[test]
    fn a_pool_that_gives_nothing_back_gets_its_budget_back() {
        let mut s = Sim::new(3440 * MIB, 7168 * MIB, 8806 * MIB, 3900 * MIB);
        s.holds = 3900 * MIB;
        s.run(Duration::from_secs(35));
        assert_eq!(s.moves, [(OWN, 3388 * MIB)]);
        assert_eq!(s.pool_budget, 3964 * MIB);
        s.run(Duration::from_secs(10));
        assert_eq!(s.moves, [(OWN, 3388 * MIB), (3388 * MIB, OWN)]);
        assert!(s.relief.undone());
        assert_eq!(s.pool_budget, OWN);
        s.run(Duration::from_secs(590));
        assert_eq!(s.moves.len(), 2);
        s.run(Duration::from_secs(3600));
        assert!(matches!(s.moves.len(), 4..=8), "{:?}", s.moves);
        assert!(s.moves.chunks(2).all(|m| m == [(OWN, 3388 * MIB), (3388 * MIB, OWN)]));
    }

    #[test]
    fn a_pool_that_stops_giving_back_part_of_the_way_keeps_room_over_its_use() {
        let mut s = Sim::new(3440 * MIB, 7168 * MIB, 8806 * MIB, 3900 * MIB);
        s.holds = 3200 * MIB;
        s.run(Duration::from_secs(300));
        assert_eq!(s.moves[..2], [(OWN, 3388 * MIB), (3388 * MIB, 2876 * MIB)]);
        assert_eq!(s.moves.last().map(|m| m.1), Some(3456 * MIB));
        assert!(s.relief.undone());
        assert_eq!(s.pool_budget, 3456 * MIB);
    }

    #[test]
    fn a_small_overshoot_takes_one_step_and_does_not_swing() {
        let mut s = Sim::new(3440 * MIB, 7168 * MIB, 7424 * MIB, 3900 * MIB);
        s.run(Duration::from_secs(3600));
        assert_eq!(s.moves, [(OWN, 3388 * MIB)]);
        assert!(s.used() <= 7168 * MIB);
    }

    #[test]
    fn the_pool_comes_back_when_there_is_room() {
        let mut s = Sim::new(3440 * MIB, 7168 * MIB, 8806 * MIB, 3900 * MIB);
        s.run(Duration::from_secs(120));
        assert_eq!(s.relief.goal, 2400 * MIB);
        s.rest = 1500 * MIB;
        let downs = s.moves.len();
        s.run(Duration::from_secs(11));
        assert_eq!(s.moves.len(), downs);
        s.run(Duration::from_secs(600));
        assert!(s.moves[downs..].iter().all(|(from, to)| to > from));
        assert_eq!(s.relief.goal, OWN);
        assert_eq!(s.pool_budget, OWN);
    }

    #[test]
    fn a_short_peak_a_gap_or_no_figures_move_nothing() {
        let mut r = Relief::new(OWN, 3440 * MIB, 0);
        let over = Card { used: 8806 * MIB, empty: 0, budget: 7168 * MIB, target: 6720 * MIB };
        let calm = Card { used: 6000 * MIB, ..over };
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        let mut look = |s: u64, c: Option<Card>| r.step(at(s), c, 3900 * MIB, false, false);
        for s in 0..10 {
            assert_eq!(look(s, Some(over)), None);
        }
        assert_eq!(look(10, Some(calm)), None);
        for s in 11..20 {
            assert_eq!(look(s, Some(over)), None);
        }
        assert_eq!(look(20, None), None);
        for s in 21..30 {
            assert_eq!(look(s, Some(over)), None);
        }
        for s in 60..70 {
            assert_eq!(look(s, Some(over)), None);
        }
        assert_eq!(look(70, Some(over)), Some((OWN, 3388 * MIB)));
    }

    #[test]
    fn a_pool_that_is_not_the_cause_is_left_alone() {
        let mut s = Sim::new(3440 * MIB, 7168 * MIB, 8806 * MIB, 1500 * MIB);
        s.run(Duration::from_secs(600));
        assert!(s.moves.is_empty());
    }

    #[test]
    fn a_raise_undone_soon_after_doubles_the_wait_for_the_next() {
        let mut r = Relief::new(OWN, 3440 * MIB, 0);
        r.goal = 3000 * MIB;
        r.bounces = 0;
        let t = Instant::now();
        let over = Card { used: 7300 * MIB, empty: 0, budget: 7168 * MIB, target: 6720 * MIB };
        let calm = Card { used: 6000 * MIB, ..over };
        let mut s = 0;
        let mut until = |r: &mut Relief, card: Card, limit: u64| {
            for waited in 0..=limit {
                s += 1;
                let goal = r.goal;
                if r.step(t + Duration::from_secs(s), Some(card), goal, false, false).is_some() {
                    return waited;
                }
            }
            u64::MAX
        };
        assert_eq!(until(&mut r, calm, 1000), 12);
        assert_eq!(until(&mut r, over, 1000), 10);
        assert_eq!(until(&mut r, calm, 1000), 24);
        assert_eq!(until(&mut r, over, 1000), 10);
        assert_eq!(until(&mut r, calm, 1000), 48);
    }

    #[test]
    fn the_floor_never_stands_above_the_automatic_budget() {
        assert_eq!(Relief::new(OWN, 3440 * MIB, 0).floor, 2400 * MIB);
        assert_eq!(Relief::new(OWN, 2048 * MIB, 0).floor, 2048 * MIB);
        assert_eq!(Relief::new(6236 * MIB, 3360 * MIB, 0).floor, 3360 * MIB);
        assert_eq!(Relief::new(6236 * MIB, 5000 * MIB, 0).floor, (6236 * MIB / 5 * 3) & UNIT_MASK);
    }

    #[test]
    fn off_unless_asked_and_low_only_on_a_small_card() {
        for off in [None, Some(""), Some("0"), Some("Off"), Some("what"), Some("12")] {
            assert_eq!(asked(off, 8 << 30), None, "{off:?}");
        }
        assert_eq!(asked(Some("1"), 8 << 30), Some(START));
        assert_eq!([0, 10 << 30, 16 << 30].map(|card| asked(Some(" on "), card)), [Some(0); 3]);
        assert_eq!(asked(Some("3300"), 16 << 30), Some(3300 * MIB));
        assert_eq!(Relief::new(OWN, 3584 * MIB, 512 * MIB).goal, 2400 * MIB);
        assert_eq!(Relief::new(OWN, 3584 * MIB, 5000 * MIB).goal, OWN);
        assert_eq!(Relief::new(6236 * MIB, 3360 * MIB, START).goal, 3360 * MIB);
    }

    #[test]
    fn a_small_card_starts_low_and_grows_only_into_room() {
        let mut s = Sim::small(3400 * MIB, 3900 * MIB);
        s.run(Duration::from_secs(3600));
        assert!(s.moves.is_empty() && s.pool == START, "{:?}", s.moves);
        assert_eq!(s.pool_budget, START);
        s.rest = 3000 * MIB;
        s.run(Duration::from_secs(13));
        assert_eq!(s.moves, [(START, START + UP)]);
        s.run(Duration::from_secs(600));
        assert_eq!(s.moves.len(), 2, "{:?}", s.moves);
        assert!(s.used() + ROOM > 6764 * MIB && s.used() < 6764 * MIB);
    }

    #[test]
    fn a_pool_with_room_of_its_own_is_not_raised() {
        let mut s = Sim::small(2000 * MIB, 2500 * MIB);
        s.run(Duration::from_secs(600));
        assert!(s.moves.is_empty());
    }

    #[test]
    fn empty_room_in_the_texture_heaps_cuts_nothing() {
        let mut s = Sim::new(3584 * MIB, 7215 * MIB, 6950 * MIB, 3900 * MIB);
        s.empty = 577 * MIB;
        s.run(Duration::from_secs(600));
        assert!(s.moves.is_empty(), "{:?}", s.moves);
        s.empty = 0;
        s.rest += 577 * MIB;
        s.run(Duration::from_secs(11));
        assert_eq!(s.moves.len(), 1);
        let mut s = Sim::small(2900 * MIB, 3900 * MIB);
        s.empty = 900 * MIB;
        s.run(Duration::from_secs(600));
        assert!(s.moves.is_empty());
    }

    #[test]
    fn loads_refused_for_two_seconds_get_in_a_little_over_the_goal_once() {
        let mut s = Sim::small(3700 * MIB, 3900 * MIB);
        s.run(Duration::from_secs(5));
        s.refused = true;
        s.run(Duration::from_millis(2000));
        assert_eq!(s.relief.allowed(), START);
        s.run(Duration::from_millis(500));
        assert_eq!((s.relief.allowed(), s.relief.goal()), (START + BRIM, START));
        s.run(Duration::from_secs(300));
        assert_eq!((s.relief.allowed(), s.pool), (START + BRIM, START + BRIM));
        s.refused = false;
        s.run(Duration::from_secs(5));
        assert_eq!(s.relief.allowed(), START + BRIM);
        s.wants = 2900 * MIB;
        s.pool = 2900 * MIB;
        s.run(Duration::from_secs(1));
        assert_eq!(s.relief.allowed(), START);
        for _ in 0..20 {
            s.refused = true;
            s.run(LOOK);
            s.refused = false;
            s.run(Duration::from_millis(1500));
        }
        assert_eq!(s.relief.allowed(), START);
        assert!(s.moves.is_empty());
    }

    #[test]
    fn while_the_title_waits_nothing_is_decided_and_after_it_the_pool_comes_down() {
        let mut r = Relief::new(OWN, 3584 * MIB, START);
        let over = Card { used: 8000 * MIB, empty: 0, budget: 7215 * MIB, target: 6764 * MIB };
        let calm = Card { used: 6700 * MIB, ..over };
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        for s in 0..60 {
            assert_eq!(r.step(at(s), Some(over), OWN, true, true), None);
        }
        assert_eq!(r.allowed(), START);
        let mut pool = OWN;
        for s in 60..95 {
            pool = (pool - 32 * MIB).max(START);
            assert_eq!(r.step(at(s), Some(calm), pool, false, false), None, "{s}");
        }
        assert_eq!(r.goal(), START);
        for s in 95..100 {
            assert_eq!(r.step(at(s), Some(calm), 3500 * MIB, false, true), None);
        }
        let moved: Vec<_> = (100..140).filter_map(|s| r.step(at(s), Some(calm), 3500 * MIB, false, false)).collect();
        assert_eq!(moved, [(START, 3756 * MIB)]);
        assert!(r.undone());
    }

    #[test]
    fn the_pool_budget_follows_the_use_down_and_never_up() {
        assert_eq!(pool_budget(OWN, 3388 * MIB, 3900 * MIB), 3964 * MIB);
        assert_eq!(pool_budget(3964 * MIB, 3388 * MIB, 3950 * MIB), 3964 * MIB);
        assert_eq!(pool_budget(3964 * MIB, 3388 * MIB, 3400 * MIB), 3464 * MIB);
        assert_eq!(pool_budget(3464 * MIB, 3388 * MIB, 3388 * MIB), 3388 * MIB);
        assert_eq!(pool_budget(3388 * MIB, 3388 * MIB, 3300 * MIB), 3388 * MIB);
        assert_eq!(pool_budget(3388 * MIB, 3644 * MIB, 3300 * MIB), 3644 * MIB);
    }
}
