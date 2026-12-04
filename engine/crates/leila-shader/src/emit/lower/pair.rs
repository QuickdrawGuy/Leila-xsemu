use super::*;
use crate::emit::shader::{PAIR_MISS_ENTRIES, SLOT_PAIR_MISSES};

pub(crate) fn pair_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_WAVE_PAIR.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WAVE_PAIR").is_none_or(|v| v != "0"))
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_WAVE_PAIR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    static KEPT_OUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static PROGRAM_KEY: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(crate) fn pair_allowed() -> bool {
    pair_on() && !KEPT_OUT.get()
}

pub(crate) fn keep_out(container: &[u8]) {
    static LIST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let list = LIST.get_or_init(|| std::env::var("LEILA_WAVE_PAIR_NOT").unwrap_or_default());
    KEPT_OUT.set(listed(list, container));
}

pub(crate) fn listed(list: &str, container: &[u8]) -> bool {
    let mut names = list.split([',', ' ', ';']).map(str::trim).filter(|h| !h.is_empty()).peekable();
    if names.peek().is_none() {
        return false;
    }
    let hash = blake3::hash(container).to_hex();
    names.any(|h| hash.starts_with(h.to_lowercase().as_str()))
}

pub(super) const AREA_DWORDS: u32 = 3;

impl Lower<'_> {
    fn area_ptr(&mut self, k: V) -> V {
        let first = self.pairs.expect("console waves meeting on their own");
        let e = self.s.entry;
        let thread = self.console_thread();
        let six = self.s.m.i32(6);
        let wave = self.s.m.bin(e, Bin::LShr, thread, six);
        let width = self.s.m.i32(AREA_DWORDS);
        let at = self.s.m.bin(e, Bin::Mul, wave, width);
        let base = self.s.m.i32(first + 9 * self.pair_waves);
        let at = self.s.m.bin(e, Bin::Add, at, base);
        let at = self.s.m.bin(e, Bin::Add, at, k);
        let lds = self.s.lds();
        self.s.m.element(e, lds, at)
    }

    fn pair_halves(&mut self) -> (V, V) {
        let e = self.s.entry;
        let cl = self.console_lane();
        let five = self.s.m.i32(5);
        let half = self.s.m.bin(e, Bin::LShr, cl, five);
        let one = self.s.m.i32(1);
        let other = self.s.m.bin(e, Bin::Xor, half, one);
        (half, other)
    }

    pub(super) fn pair_zero(&mut self, e: usize) {
        let Some(first) = self.pairs else { return };
        let i32t = self.s.t.i32;
        let flat = self.s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let dwords = AREA_DWORDS * self.pair_waves;
        let last = self.s.m.i32(dwords - 1);
        let past = self.s.m.cmp(e, pred::IUGT, flat, last);
        let n = self.s.m.select(e, past, last, flat);
        let base = self.s.m.i32(first + 9 * self.pair_waves);
        let at = self.s.m.bin(e, Bin::Add, base, n);
        let lds = self.s.lds();
        let ptr = self.s.m.element(e, lds, at);
        let zero = self.s.m.i32(0);
        self.s.m.store(e, ptr, zero);
    }

    pub(super) fn pair_leave(&mut self, block: usize) {
        if self.pairs.is_none() || !self.pair_safe {
            return;
        }
        let (half, _) = self.pair_halves();
        let left = self.area_ptr(half);
        let one = self.s.m.i32(1);
        self.s.m.atomic(block, Rmw::Add, left, one);
    }

    fn other_gone(&mut self, at: usize) -> V {
        let (_, other) = self.pair_halves();
        let left = self.area_ptr(other);
        let i32t = self.s.t.i32;
        let n = self.s.m.load(at, left);
        let n = self.s.op(at, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[n]);
        let all = self.s.m.i32(32);
        self.s.m.cmp(at, pred::IUGE, n, all)
    }

    pub(super) fn zero_if_absent(&mut self, absent: Option<V>, owner: V, value: V) -> V {
        let Some(absent) = absent else { return value };
        let c = self.cur;
        let (_, other) = self.pair_halves();
        let theirs = self.s.m.cmp(c, pred::EQ, owner, other);
        let zero = self.s.m.i32(0);
        let drop = self.s.m.bin(c, Bin::And, absent, theirs);
        self.s.m.select(c, drop, zero, value)
    }

    pub(super) fn meet_pair(&mut self) -> Option<V> {
        let (i1t, i32t, void) = (self.s.t.i1, self.s.t.i32, self.s.t.void);
        let fence = self.s.m.i32(8);
        let head = self.cur;
        self.s.op(head, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
        if crate::emit::group_sync() == 0 {
            return None;
        }
        let safe = self.pair_safe;
        let index = self.meeting_index();
        let lds = self.s.lds();
        let ptr = self.s.m.element(head, lds, index);
        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
        let first = self.s.op(head, "waveIsFirstLane", Attr::NoUnwind, i1t, 110, &[]);
        self.s.flags |= flags::WAVE_OPS;
        let gone_before = if safe { Some(self.other_gone(head)) } else { None };
        let at = self.begin_guarded(Some(first));
        let old = self.s.m.atomic(self.cur, Rmw::Add, ptr, one);
        let none = self.s.m.undef(i32t);
        let old = self.end_guarded(at, &[(old, none)])[0];
        let c = self.cur;
        let old = self.s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[old]);
        let (even, two) = (self.s.m.i32(!1u32), self.s.m.i32(2));
        let base = self.s.m.bin(c, Bin::And, old, even);
        let target = self.s.m.bin(c, Bin::Add, base, two);
        let (my_left, mark) = if safe {
            let (half, _) = self.pair_halves();
            let k2 = self.s.m.i32(2);
            (Some(self.area_ptr(half)), Some(self.area_ptr(k2)))
        } else {
            (None, None)
        };
        let (wait, done) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::Br(wait));
        let n = self.s.m.phi(wait, i32t);
        self.s.op(wait, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
        let now = self.s.m.load(wait, ptr);
        let now = self.s.op(wait, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[now]);
        let short = self.s.m.bin(wait, Bin::Sub, now, target);
        let early = self.s.m.cmp(wait, pred::SLT, short, zero);
        let n1 = self.s.m.bin(wait, Bin::Add, n, one);
        let limit = self.s.m.i32(MEETING_POLLS);
        let more = self.s.m.cmp(wait, pred::IULT, n1, limit);
        let (waiting, gone, quit) = match mark {
            Some(mark) => {
                let gone = self.other_gone(wait);
                let m = self.s.m.load(wait, mark);
                let m = self.s.op(wait, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[m]);
                let quit = self.s.m.cmp(wait, pred::NE, m, zero);
                let t = self.s.m.bool(true);
                let (not_gone, not_quit) = (self.s.m.bin(wait, Bin::Xor, gone, t), self.s.m.bin(wait, Bin::Xor, quit, t));
                let waiting = self.s.m.bin(wait, Bin::And, early, not_gone);
                let waiting = self.s.m.bin(wait, Bin::And, waiting, not_quit);
                (waiting, Some(gone), Some(quit))
            }
            None => (early, None, None),
        };
        let again = self.s.m.bin(wait, Bin::And, waiting, more);
        self.s.m.terminate(wait, Term::CondBr(again, wait, done));
        self.s.m.set_phi(n, vec![(zero, c), (n1, wait)]);
        self.cur = done;
        let (Some(my_left), Some(mark), Some(gone), Some(quit), Some(gone_before)) =
            (my_left, mark, gone, quit, gone_before)
        else {
            self.s.op(done, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
            return None;
        };
        let (t, never) = (self.s.m.bool(true), self.s.m.bin(done, Bin::And, early, gone));
        let absent = self.s.m.bin(done, Bin::Or, gone_before, never);
        let not_more = self.s.m.bin(done, Bin::Xor, more, t);
        let missed = self.s.m.bin(done, Bin::And, waiting, not_more);
        let note = self.s.m.bin(done, Bin::And, missed, first);
        let (write, after) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(done, Term::CondBr(note, write, after));
        let h = self.s.root_uav_handle(SLOT_PAIR_MISSES);
        let key = PROGRAM_KEY.get();
        let slot = self.s.m.i32(key % PAIR_MISS_ENTRIES * 8);
        let key = self.s.m.i32(key);
        let (iu, mask, align) = (self.s.m.undef(i32t), self.s.m.i8(1), self.s.m.i32(4));
        self.s
            .op(write, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[h, slot, iu, key, iu, iu, iu, mask, align]);
        let four = self.s.m.i32(4);
        let count = self.s.m.bin(write, Bin::Add, slot, four);
        self.s.op(write, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, zero, count, iu, iu, one]);
        self.s.m.terminate(write, Term::Br(after));
        let leave = self.s.m.bin(after, Bin::Or, missed, quit);
        let (away, cont) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(after, Term::CondBr(leave, away, cont));
        let marks = self.s.m.cast(away, Cast::ZExt, missed, i32t);
        self.s.m.atomic(away, Rmw::Or, mark, marks);
        let all = self.s.m.i32(32);
        self.s.m.store(away, my_left, all);
        self.s.op(away, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
        self.s.m.terminate(away, Term::Ret);
        self.cur = cont;
        self.s.op(cont, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
        Some(absent)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_program_is_kept_out_of_the_pair_form_by_the_hash_the_log_names_it_by() {
        let container = b"not a container, but bytes to hash";
        let hash = blake3::hash(container).to_hex()[..16].to_uppercase();
        assert!(super::listed(&format!("0123456789abcdef, {hash}"), container));
        assert!(super::listed(&hash[..6], container));
        assert!(!super::listed("0123456789abcdef", container));
        assert!(!super::listed(" , ", container));
    }
}
