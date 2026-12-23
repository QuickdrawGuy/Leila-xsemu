pub(crate) const MAX_QUEUE_EVENT_DEPTH: usize = 1024;

pub(crate) const MAX_QUEUE_OVERFLOW_OWNERS: usize = MAX_QUEUE_EVENT_DEPTH;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeginOutcome {
    Pushed,
    Overflowed,
    Dropped,
}

impl BeginOutcome {
    #[inline]
    pub(crate) fn is_tracked(self) -> bool {
        !matches!(self, Self::Dropped)
    }
}

#[derive(Default)]
pub(crate) struct QueueEventStack {
    entries: Vec<(u64, String)>,
    overflow: Vec<(u64, u32)>,
}

impl QueueEventStack {
    pub(crate) fn begin(
        &mut self,
        owner: u64,
        name: &str,
        mut emit_begin: impl FnMut(&str),
    ) -> BeginOutcome {
        if let Some((_, count)) = self.overflow.iter_mut().find(|(id, _)| *id == owner) {
            *count = count.saturating_add(1);
            return BeginOutcome::Overflowed;
        }
        if self.entries.len() >= MAX_QUEUE_EVENT_DEPTH {
            if self.overflow.len() < MAX_QUEUE_OVERFLOW_OWNERS {
                self.overflow.push((owner, 1));
                return BeginOutcome::Overflowed;
            }
            return BeginOutcome::Dropped;
        }
        emit_begin(name);
        self.entries.push((owner, name.to_owned()));
        BeginOutcome::Pushed
    }

    pub(crate) fn end(
        &mut self,
        owner: u64,
        mut emit_begin: impl FnMut(&str),
        mut emit_end: impl FnMut(),
    ) -> bool {
        if let Some(pos) = self.overflow.iter().position(|(id, _)| *id == owner) {
            if self.overflow[pos].1 > 1 {
                self.overflow[pos].1 -= 1;
            } else {
                self.overflow.swap_remove(pos);
            }
            return true;
        }
        let Some(pos) = self.entries.iter().rposition(|(id, _)| *id == owner) else {
            return false;
        };
        if pos + 1 == self.entries.len() {
            emit_end();
            self.entries.pop();
            return true;
        }
        let tail_len = self.entries.len() - pos - 1;
        for _ in 0..=tail_len {
            emit_end();
        }
        let reopened: Vec<(u64, String)> = self.entries.drain(pos + 1..).collect();
        self.entries.pop();
        for (id, name) in reopened {
            emit_begin(&name);
            self.entries.push((id, name));
        }
        true
    }

    pub(crate) fn drop_owner(
        &mut self,
        owner: u64,
        mut emit_begin: impl FnMut(&str),
        mut emit_end: impl FnMut(),
    ) -> usize {
        if let Some(pos) = self.overflow.iter().position(|(id, _)| *id == owner) {
            self.overflow.swap_remove(pos);
        }
        let Some(first) = self.entries.iter().position(|(id, _)| *id == owner) else {
            return 0;
        };
        let unwind_len = self.entries.len() - first;
        for _ in 0..unwind_len {
            emit_end();
        }
        if self.entries[first..].iter().all(|(id, _)| *id == owner) {
            self.entries.truncate(first);
            return unwind_len;
        }
        let mut closed = 0usize;
        let drained: Vec<(u64, String)> = self.entries.drain(first..).collect();
        for (id, name) in drained {
            if id == owner {
                closed += 1;
            } else {
                emit_begin(&name);
                self.entries.push((id, name));
            }
        }
        closed
    }

    #[cfg(test)]
    pub(crate) fn depth(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn top(&self) -> Option<(u64, &str)> {
        self.entries.last().map(|(id, name)| (*id, name.as_str()))
    }

    #[cfg(test)]
    pub(crate) fn overflow_count(&self, owner: u64) -> u32 {
        self.overflow
            .iter()
            .find(|(id, _)| *id == owner)
            .map_or(0, |(_, count)| *count)
    }

    #[cfg(test)]
    pub(crate) fn overflow_owners(&self) -> usize {
        self.overflow.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_queue_stack_handles_interleaved_begin_end_and_drop_across_title_queues() {
        let mut stack = QueueEventStack::default();
        let ops: std::cell::RefCell<Vec<(char, String)>> = std::cell::RefCell::new(Vec::new());
        let begin_fn = |n: &str| ops.borrow_mut().push(('B', n.to_owned()));
        let end_fn = || ops.borrow_mut().push(('E', String::new()));

        assert_eq!(stack.begin(1, "A", begin_fn), BeginOutcome::Pushed);
        assert_eq!(stack.begin(2, "B", begin_fn), BeginOutcome::Pushed);
        assert!(stack.end(1, begin_fn, end_fn));

        assert_eq!(
            *ops.borrow(),
            vec![
                ('B', "A".to_owned()),
                ('B', "B".to_owned()),
                ('E', String::new()),
                ('E', String::new()),
                ('B', "B".to_owned()),
            ]
        );
        assert_eq!(stack.depth(), 1);

        ops.borrow_mut().clear();
        assert_eq!(stack.begin(2, "C", begin_fn), BeginOutcome::Pushed);
        assert_eq!(stack.begin(1, "D", begin_fn), BeginOutcome::Pushed);
        let closed = stack.drop_owner(2, begin_fn, end_fn);
        assert_eq!(closed, 2);
        assert_eq!(
            *ops.borrow(),
            vec![
                ('B', "C".to_owned()),
                ('B', "D".to_owned()),
                ('E', String::new()),
                ('E', String::new()),
                ('E', String::new()),
                ('B', "D".to_owned()),
            ]
        );
        assert_eq!(stack.depth(), 1);

        ops.borrow_mut().clear();
        assert!(!stack.end(99, begin_fn, end_fn));
        assert!(ops.borrow().is_empty());

        assert_eq!(stack.drop_owner(1, begin_fn, end_fn), 1);
        assert_eq!(stack.depth(), 0);
        assert_eq!(*ops.borrow(), vec![('E', String::new())]);
    }

    #[test]
    fn host_queue_stack_absorbs_single_owner_overflow_without_popping_tracked_scopes() {
        let mut stack = QueueEventStack::default();
        let host_begins = std::cell::Cell::new(0usize);
        let host_ends = std::cell::Cell::new(0usize);
        let begin_fn = |_: &str| host_begins.set(host_begins.get() + 1);
        let end_fn = || host_ends.set(host_ends.get() + 1);

        for i in 0..MAX_QUEUE_EVENT_DEPTH {
            let name = format!("scope-{i}");
            assert_eq!(stack.begin(1, &name, begin_fn), BeginOutcome::Pushed);
        }
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((1, "scope-1023")));
        assert_eq!(stack.overflow_count(1), 0);
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);

        assert_eq!(
            stack.begin(1, "overflow-1024", begin_fn),
            BeginOutcome::Overflowed
        );
        assert_eq!(
            stack.begin(1, "overflow-1025", begin_fn),
            BeginOutcome::Overflowed
        );
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((1, "scope-1023")));
        assert_eq!(stack.overflow_count(1), 2);
        assert_eq!(stack.overflow_owners(), 1);

        assert!(stack.end(1, begin_fn, end_fn));
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((1, "scope-1023")));
        assert_eq!(stack.overflow_count(1), 1);
        assert_eq!(stack.overflow_owners(), 1);

        assert!(stack.end(1, begin_fn, end_fn));
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((1, "scope-1023")));
        assert_eq!(stack.overflow_count(1), 0);
        assert_eq!(stack.overflow_owners(), 0);

        assert!(stack.end(1, begin_fn, end_fn));
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH - 1);
        assert_eq!(stack.top(), Some((1, "scope-1022")));
        assert_eq!(host_ends.get(), 1);

        for _ in 0..(MAX_QUEUE_EVENT_DEPTH - 1) {
            assert!(stack.end(1, begin_fn, end_fn));
        }
        assert_eq!(stack.depth(), 0);
        assert_eq!(stack.top(), None);
        assert_eq!(host_begins.get(), MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), MAX_QUEUE_EVENT_DEPTH);
        assert!(!stack.end(1, begin_fn, end_fn));
        assert_eq!(host_ends.get(), MAX_QUEUE_EVENT_DEPTH);
    }

    #[test]
    fn host_queue_stack_bounds_distinct_overflow_owners_and_nested_overflow_lifetimes() {
        let mut stack = QueueEventStack::default();
        let host_begins = std::cell::Cell::new(0usize);
        let host_ends = std::cell::Cell::new(0usize);
        let begin_fn = |_: &str| host_begins.set(host_begins.get() + 1);
        let end_fn = || host_ends.set(host_ends.get() + 1);

        for i in 0..(MAX_QUEUE_EVENT_DEPTH - 1) {
            assert_eq!(
                stack.begin(1, &format!("a-{i}"), begin_fn),
                BeginOutcome::Pushed
            );
        }
        assert_eq!(stack.begin(2, "b-outer", begin_fn), BeginOutcome::Pushed);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);

        assert_eq!(
            stack.begin(2, "b-overflow-parent", begin_fn),
            BeginOutcome::Overflowed
        );
        assert!(stack.end(1, begin_fn, end_fn));
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH - 1);
        assert_eq!(
            stack.begin(2, "b-overflow-child", begin_fn),
            BeginOutcome::Overflowed
        );
        assert_eq!(stack.overflow_count(2), 2);
        assert_eq!(stack.top(), Some((2, "b-outer")));

        assert!(stack.end(2, begin_fn, end_fn));
        assert!(stack.end(2, begin_fn, end_fn));
        assert_eq!(stack.overflow_count(2), 0);
        assert_eq!(stack.top(), Some((2, "b-outer")));

        assert_eq!(stack.begin(1, "a-refill", begin_fn), BeginOutcome::Pushed);
        assert_eq!(stack.depth(), MAX_QUEUE_EVENT_DEPTH);

        for owner in 10_000..(10_000 + MAX_QUEUE_OVERFLOW_OWNERS as u64) {
            assert_eq!(
                stack.begin(owner, "over", begin_fn),
                BeginOutcome::Overflowed
            );
        }
        assert_eq!(stack.overflow_owners(), MAX_QUEUE_OVERFLOW_OWNERS);

        let extra_owner = 99_999;
        let outcome = stack.begin(extra_owner, "over-cap", begin_fn);
        assert_eq!(outcome, BeginOutcome::Dropped);
        assert!(!outcome.is_tracked());
        assert_eq!(stack.overflow_owners(), MAX_QUEUE_OVERFLOW_OWNERS);
        assert!(!stack.end(extra_owner, begin_fn, end_fn));

        assert_eq!(stack.drop_owner(10_000, begin_fn, end_fn), 0);
        assert_eq!(stack.overflow_owners(), MAX_QUEUE_OVERFLOW_OWNERS - 1);
        assert_eq!(
            stack.begin(extra_owner, "reclaimed", begin_fn),
            BeginOutcome::Overflowed
        );
        assert_eq!(stack.overflow_owners(), MAX_QUEUE_OVERFLOW_OWNERS);

        assert_eq!(stack.drop_owner(extra_owner, begin_fn, end_fn), 0);
        for owner in 10_001..(10_000 + MAX_QUEUE_OVERFLOW_OWNERS as u64) {
            assert_eq!(stack.drop_owner(owner, begin_fn, end_fn), 0);
        }
        assert_eq!(stack.overflow_owners(), 0);
        assert_eq!(stack.drop_owner(2, begin_fn, end_fn), 1);
        assert_eq!(
            stack.drop_owner(1, begin_fn, end_fn),
            MAX_QUEUE_EVENT_DEPTH - 1
        );
        assert_eq!(stack.depth(), 0);
        assert_eq!(host_begins.get(), host_ends.get());
    }
}
