use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
const UNIT_MASK: u64 = !0xFFFF;

pub(super) const OVER_HOLD: Duration = Duration::from_secs(10);
const ABSORB_MOST: Duration = Duration::from_secs(30);
const SHED_WITHIN: Duration = ABSORB_MOST;
const BACK_OFF: Duration = Duration::from_secs(600);
pub(super) const ROOM_HOLD: Duration = Duration::from_secs(60);
const BOUNCE_WITHIN: Duration = Duration::from_secs(300);
const MOST_BOUNCES: u32 = 4;
const EVERY: Duration = Duration::from_millis(250);
const GAP: Duration = Duration::from_secs(5);

const DOWN_LEAST: u64 = 64 * MIB;
const DOWN_MOST: u64 = 512 * MIB;
const UP: u64 = 256 * MIB;
const SLACK: u64 = 64 * MIB;
const FLOOR: u64 = 2400 * MIB;

#[derive(Clone, Copy, Debug)]
pub(super) struct Card {
    pub(super) used: u64,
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
}

fn since(now: Instant, then: Instant) -> Duration {
    now.saturating_duration_since(then)
}

impl Relief {
    pub(super) fn new(own: u64, asked: u64) -> Self {
        let floor = FLOOR.max(own / 5 * 3).min(asked).min(own) & UNIT_MASK;
        Self {
            own,
            floor,
            goal: own,
            budget_most: 0,
            looked: None,
            over_since: None,
            room_since: None,
            changed: None,
            raised: None,
            bounces: 0,
            before: own,
            shed: None,
            not_until: None,
            undos: 0,
            undone: false,
        }
    }

    pub(super) fn undone(&self) -> bool {
        self.undone
    }

    fn stuck(&mut self, now: Instant, pool_used: u64) -> bool {
        let Some((from, used)) = self.shed else { return false };
        if pool_used <= self.goal.saturating_add(SLACK) {
            self.shed = None;
            return false;
        }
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

    pub(super) fn step(&mut self, now: Instant, card: Option<Card>, pool_used: u64) -> Option<(u64, u64)> {
        let broken = self.looked.is_some_and(|l| since(now, l) > GAP);
        self.looked = Some(now);
        let card = card.filter(|c| c.budget > 0);
        if broken || card.is_none() {
            self.over_since = None;
            self.room_since = None;
        }
        if broken && let Some((from, _)) = &mut self.shed {
            *from = now;
        }
        if self.stuck(now, pool_used) {
            let from = self.goal;
            self.goal = (self.before.max(pool_used.saturating_add(UP)) & UNIT_MASK).min(self.own);
            self.not_until = Some(now + BACK_OFF * (1u32 << self.undos));
            self.undos = (self.undos + 1).min(MOST_BOUNCES);
            self.shed = None;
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
        if card.used > line {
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
            let past = (card.used - most).saturating_add(most / 16).clamp(DOWN_LEAST, DOWN_MOST);
            let from = self.goal;
            self.goal = (from.min(pool_used).saturating_sub(past) & UNIT_MASK).max(self.floor);
            if self.raised.take().is_some_and(|r| since(now, r) < BOUNCE_WITHIN) {
                self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
            }
            self.over_since = None;
            self.changed = Some(now);
            self.before = from;
            self.shed = Some((now, pool_used));
            self.undone = false;
            return Some((from, self.goal));
        }
        self.over_since = None;
        if self.goal >= self.own || card.used.saturating_add(2 * UP) > card.target {
            self.room_since = None;
            return None;
        }
        let room = *self.room_since.get_or_insert(now);
        if since(now, room) < ROOM_HOLD * (1u32 << self.bounces) {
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
    }

    impl Sim {
        fn new(asked: u64, budget: u64, used: u64, pool: u64) -> Self {
            Self {
                relief: Relief::new(OWN, asked),
                now: Instant::now(),
                budget,
                rest: used - pool,
                wants: pool,
                holds: 0,
                pool,
                pool_budget: OWN,
                moves: Vec::new(),
            }
        }
        fn used(&self) -> u64 {
            self.rest + self.pool
        }
        fn run(&mut self, time: Duration) {
            let end = self.now + time;
            while self.now < end {
                self.now += LOOK;
                let card = Card { used: self.used(), budget: self.budget, target: self.budget - self.budget / 16 };
                if let Some(m) = self.relief.step(self.now, Some(card), self.pool) {
                    self.moves.push(m);
                }
                let least = self.relief.goal.max(self.holds);
                self.pool = if self.pool > least {
                    (self.pool - 16 * MIB).max(least)
                } else if self.pool > self.relief.goal {
                    self.pool
                } else {
                    self.wants.min(self.relief.goal)
                };
                self.pool_budget = pool_budget(self.pool_budget, self.relief.goal, self.pool);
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
        s.run(Duration::from_secs(59));
        assert_eq!(s.moves.len(), downs);
        s.run(Duration::from_secs(600));
        assert!(s.moves[downs..].iter().all(|(from, to)| to > from));
        assert_eq!(s.relief.goal, OWN);
        assert_eq!(s.pool_budget, OWN);
    }

    #[test]
    fn a_short_peak_a_gap_or_no_figures_move_nothing() {
        let mut r = Relief::new(OWN, 3440 * MIB);
        let over = Card { used: 8806 * MIB, budget: 7168 * MIB, target: 6720 * MIB };
        let calm = Card { used: 6000 * MIB, ..over };
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        let mut look = |s: u64, c: Option<Card>| r.step(at(s), c, 3900 * MIB);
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
        let mut r = Relief::new(OWN, 3440 * MIB);
        r.goal = 3000 * MIB;
        r.bounces = 0;
        let t = Instant::now();
        let over = Card { used: 7300 * MIB, budget: 7168 * MIB, target: 6720 * MIB };
        let calm = Card { used: 6000 * MIB, ..over };
        let mut s = 0;
        let mut until = |r: &mut Relief, card: Card, limit: u64| {
            for waited in 0..=limit {
                s += 1;
                let goal = r.goal;
                if r.step(t + Duration::from_secs(s), Some(card), goal).is_some() {
                    return waited;
                }
            }
            u64::MAX
        };
        assert_eq!(until(&mut r, calm, 1000), 60);
        assert_eq!(until(&mut r, over, 1000), 10);
        assert_eq!(until(&mut r, calm, 1000), 120);
        assert_eq!(until(&mut r, over, 1000), 10);
        assert_eq!(until(&mut r, calm, 1000), 240);
    }

    #[test]
    fn the_floor_never_stands_above_the_automatic_budget() {
        assert_eq!(Relief::new(OWN, 3440 * MIB).floor, 2400 * MIB);
        assert_eq!(Relief::new(OWN, 2048 * MIB).floor, 2048 * MIB);
        assert_eq!(Relief::new(6236 * MIB, 3360 * MIB).floor, 3360 * MIB);
        assert_eq!(Relief::new(6236 * MIB, 5000 * MIB).floor, (6236 * MIB / 5 * 3) & UNIT_MASK);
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
