use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use crate::ShaderError;
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, VCC, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bool(u32);

impl Bool {
    pub const FALSE: Bool = Bool(0);
    pub const TRUE: Bool = Bool(1);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Atom {
    Lane(Value),
    Uniform(Value),
    Phi(Value),
    Quad(Value),
    QuadLive(Value),
    Opaque(Value, Value),
    Constant(u64),
}

impl Atom {
    pub fn values(self) -> impl Iterator<Item = Value> {
        let (a, b) = match self {
            Atom::Lane(v) | Atom::Uniform(v) | Atom::Phi(v) | Atom::Quad(v) | Atom::QuadLive(v) => (Some(v), None),
            Atom::Opaque(lo, hi) => (Some(lo), (hi != lo).then_some(hi)),
            Atom::Constant(_) => (None, None),
        };
        a.into_iter().chain(b)
    }
}

#[derive(Debug)]
pub struct Bools {
    nodes: Vec<(u32, Bool, Bool)>,
    unique: Vec<u32>,
    memo: Vec<[u32; 4]>,
    memo_stored: usize,
    atoms: Vec<Atom>,
    born: Vec<usize>,
    ids: Map<Atom, u32>,
    overflow: bool,
}

impl Clone for Bools {
    fn clone(&self) -> Self {
        Bools {
            nodes: self.nodes.clone(),
            unique: self.unique.clone(),
            memo: vec![[u32::MAX; 4]; MEMO_MIN],
            memo_stored: 0,
            atoms: self.atoms.clone(),
            born: self.born.clone(),
            ids: self.ids.clone(),
            overflow: self.overflow,
        }
    }
}

type Map<K, V> = HashMap<K, V, BuildHasherDefault<Fx>>;
type Set<K> = HashSet<K, BuildHasherDefault<Fx>>;

#[derive(Default)]
struct Fx(u64);

impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

const TERMINAL: u32 = u32::MAX;
const MAX_NODES: usize = 1 << 21;
const MAX_MEET: usize = 1 << 16;
const MAX_MEETS: usize = 1 << 18;

#[derive(Debug, Default)]
pub struct Meets {
    short: Set<(u64, u64)>,
    long: HashSet<Box<[u32]>, BuildHasherDefault<FxWords>>,
    work: Vec<u32>,
}

#[derive(Default)]
struct FxWords(Fx);

impl Hasher for FxWords {
    fn finish(&self) -> u64 {
        self.0.finish()
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut words = bytes.chunks_exact(8);
        for w in &mut words {
            self.0.write_u64(u64::from_le_bytes(w.try_into().expect("eight bytes")));
        }
        let rest = words.remainder();
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.0.write_u64(u64::from_le_bytes(last));
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.0.write_u32(n);
    }

    fn write_u64(&mut self, n: u64) {
        self.0.write_u64(n);
    }

    fn write_usize(&mut self, n: usize) {
        self.0.write_usize(n);
    }
}

impl Meets {
    fn short_key(codes: &[u32]) -> Option<(u64, u64)> {
        if codes.is_empty() || codes.len() > 4 {
            return None;
        }
        let mut key = [0u64; 2];
        for (i, &code) in codes.iter().enumerate() {
            key[i / 2] |= u64::from(code) << (32 * (i % 2));
        }
        Some((key[0], key[1]))
    }

    fn contains(&self, codes: &[u32]) -> bool {
        match Self::short_key(codes) {
            Some(key) => self.short.contains(&key),
            None => self.long.contains(codes),
        }
    }

    fn insert(&mut self, codes: &[u32]) {
        if self.short.len() + self.long.len() >= MAX_MEETS {
            return;
        }
        match Self::short_key(codes) {
            Some(key) => {
                self.short.insert(key);
            }
            None => {
                self.long.insert(codes.into());
            }
        }
    }
}

const NODE_BITS: u32 = MAX_NODES.trailing_zeros();
const _: () = assert!(MAX_NODES.is_power_of_two() && NODE_BITS < 32);
const UNIQUE_MIN: usize = 1 << 8;

#[inline]
fn unique_hash(v: u32, lo: Bool, hi: Bool) -> u64 {
    let k = u64::from(lo.0) | u64::from(hi.0) << NODE_BITS | u64::from(v) << (2 * NODE_BITS);
    let k = (k ^ k >> 33).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    let k = (k ^ k >> 33).wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    k ^ k >> 33
}

#[inline]
fn unique_slot(h: u64, b: Bool) -> u32 {
    ((h >> (32 + NODE_BITS)) as u32) << NODE_BITS | b.0
}

const MEMO_MIN: usize = 1 << 8;
const MEMO_MAX: usize = 1 << 20;

#[inline]
fn memo_slot(f: Bool, g: Bool, h: Bool, len: usize) -> usize {
    let x = (u64::from(f.0) | u64::from(g.0) << 32).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(h.0).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    ((x ^ x >> 29) as usize) & (len - 1)
}

impl Bools {
    fn new() -> Self {
        Bools {
            nodes: vec![
                (TERMINAL, Bool::FALSE, Bool::FALSE),
                (TERMINAL, Bool::TRUE, Bool::TRUE),
            ],
            unique: vec![0; UNIQUE_MIN],
            memo: vec![[u32::MAX; 4]; MEMO_MIN],
            memo_stored: 0,
            atoms: Vec::new(),
            born: Vec::new(),
            ids: Map::default(),
            overflow: false,
        }
    }

    fn clear(&mut self) {
        self.nodes.truncate(2);
        self.unique.fill(0);
        self.memo.fill([u32::MAX; 4]);
        self.memo_stored = 0;
        self.atoms.clear();
        self.born.clear();
        self.ids.clear();
        self.overflow = false;
    }

    fn reversed(&self) -> Self {
        let mut b = Bools::new();
        b.atoms = self.atoms.iter().rev().copied().collect();
        b.born = self.born.iter().rev().copied().collect();
        b.ids = b.atoms.iter().enumerate().map(|(v, &a)| (a, v as u32)).collect();
        b
    }

    fn same_nodes(&self) -> Self {
        self.clone()
    }

    fn import(&mut self, other: &Bools, x: Bool, memo: &mut Map<Bool, Bool>) -> Bool {
        if x == Bool::TRUE || x == Bool::FALSE {
            return x;
        }
        if let Some(&r) = memo.get(&x) {
            return r;
        }
        let (v, lo, hi) = other.nodes[x.0 as usize];
        let lo = self.import(other, lo, memo);
        let hi = self.import(other, hi, memo);
        let var = self.ids[&other.atoms[v as usize]];
        let var = self.mk(var, Bool::FALSE, Bool::TRUE);
        let r = self.ite(var, hi, lo);
        memo.insert(x, r);
        r
    }

    pub fn node(&self, b: Bool) -> Option<(Atom, Bool, Bool)> {
        let (v, lo, hi) = self.nodes[b.0 as usize];
        (v != TERMINAL).then(|| (self.atoms[v as usize], lo, hi))
    }

    pub fn support(&self, b: Bool) -> Vec<Atom> {
        let mut vars = self.vars(b);
        vars.sort_unstable();
        vars.into_iter().map(|v| self.atoms[v as usize]).collect()
    }

    fn vars(&self, b: Bool) -> Vec<u32> {
        let mut seen: Set<Bool> = Set::default();
        let mut have: Set<u32> = Set::default();
        let (mut vars, mut stack) = (Vec::new(), vec![b]);
        while let Some(b) = stack.pop() {
            let (v, lo, hi) = self.nodes[b.0 as usize];
            if v == TERMINAL || !seen.insert(b) {
                continue;
            }
            if have.insert(v) {
                vars.push(v);
            }
            stack.extend([lo, hi]);
        }
        vars
    }

    fn atom(&mut self, atom: Atom, born: usize) -> Bool {
        let v = *self.ids.entry(atom).or_insert_with(|| {
            self.atoms.push(atom);
            self.born.push(born);
            (self.atoms.len() - 1) as u32
        });
        self.mk(v, Bool::FALSE, Bool::TRUE)
    }

    fn mk(&mut self, v: u32, lo: Bool, hi: Bool) -> Bool {
        if lo == hi {
            return lo;
        }
        let h = unique_hash(v, lo, hi);
        let tag = unique_slot(h, Bool::FALSE);
        let mask = self.unique.len() - 1;
        let mut at = h as usize & mask;
        loop {
            let slot = self.unique[at];
            if slot == 0 {
                break;
            }
            let b = Bool(slot & ((1 << NODE_BITS) - 1));
            if slot ^ b.0 == tag && self.nodes[b.0 as usize] == (v, lo, hi) {
                return b;
            }
            at = (at + 1) & mask;
        }
        if self.nodes.len() >= MAX_NODES {
            self.overflow = true;
            return Bool::FALSE;
        }
        let b = Bool(self.nodes.len() as u32);
        self.nodes.push((v, lo, hi));
        if 2 * (self.nodes.len() - 2) > self.unique.len() {
            self.remake_unique(2 * self.unique.len());
        } else {
            self.unique[at] = unique_slot(h, b);
        }
        b
    }

    fn remake_unique(&mut self, slots: usize) {
        self.unique.clear();
        self.unique.resize(slots, 0);
        let mask = slots - 1;
        for (b, &(v, lo, hi)) in self.nodes.iter().enumerate().skip(2) {
            let h = unique_hash(v, lo, hi);
            let mut at = h as usize & mask;
            while self.unique[at] != 0 {
                at = (at + 1) & mask;
            }
            self.unique[at] = unique_slot(h, Bool(b as u32));
        }
    }

    fn split(&self, b: Bool, v: u32) -> (Bool, Bool) {
        match self.nodes[b.0 as usize] {
            (bv, lo, hi) if bv == v => (lo, hi),
            _ => (b, b),
        }
    }

    fn ite(&mut self, mut f: Bool, mut g: Bool, mut h: Bool) -> Bool {
        if f == g {
            g = Bool::TRUE;
        }
        if f == h {
            h = Bool::FALSE;
        }
        if f == Bool::TRUE || g == h {
            return g;
        }
        if f == Bool::FALSE {
            return h;
        }
        if (g, h) == (Bool::TRUE, Bool::FALSE) {
            return f;
        }
        if h == Bool::FALSE && g.0 < f.0 {
            std::mem::swap(&mut f, &mut g);
        } else if g == Bool::TRUE && h.0 < f.0 {
            std::mem::swap(&mut f, &mut h);
        }
        let slot = memo_slot(f, g, h, self.memo.len());
        let e = self.memo[slot];
        if e[0] == f.0 && e[1] == g.0 && e[2] == h.0 {
            return Bool(e[3]);
        }
        let top = |b: Bool| self.nodes[b.0 as usize].0;
        let v = top(f).min(top(g)).min(top(h));
        let ((f0, f1), (g0, g1), (h0, h1)) = (self.split(f, v), self.split(g, v), self.split(h, v));
        let lo = self.ite(f0, g0, h0);
        let hi = self.ite(f1, g1, h1);
        let r = self.mk(v, lo, hi);
        self.memo_put(f, g, h, r);
        r
    }

    pub(crate) fn and(&mut self, mut a: Bool, mut b: Bool) -> Bool {
        if a == Bool::FALSE || b == Bool::FALSE {
            return Bool::FALSE;
        }
        if a == Bool::TRUE {
            return b;
        }
        if b == Bool::TRUE || a == b {
            return a;
        }
        if b.0 < a.0 {
            std::mem::swap(&mut a, &mut b);
        }
        let slot = memo_slot(a, b, Bool::FALSE, self.memo.len());
        let e = self.memo[slot];
        if e[0] == a.0 && e[1] == b.0 && e[2] == Bool::FALSE.0 {
            return Bool(e[3]);
        }
        let (va, a0, a1) = self.nodes[a.0 as usize];
        let (vb, b0, b1) = self.nodes[b.0 as usize];
        let (v, lo, hi) = match va.cmp(&vb) {
            std::cmp::Ordering::Less => (va, self.and(a0, b), self.and(a1, b)),
            std::cmp::Ordering::Greater => (vb, self.and(a, b0), self.and(a, b1)),
            std::cmp::Ordering::Equal => (va, self.and(a0, b0), self.and(a1, b1)),
        };
        let r = self.mk(v, lo, hi);
        self.memo_put(a, b, Bool::FALSE, r);
        r
    }

    pub(crate) fn or(&mut self, mut a: Bool, mut b: Bool) -> Bool {
        if a == Bool::TRUE || b == Bool::TRUE {
            return Bool::TRUE;
        }
        if a == Bool::FALSE {
            return b;
        }
        if b == Bool::FALSE || a == b {
            return a;
        }
        if b.0 < a.0 {
            std::mem::swap(&mut a, &mut b);
        }
        let slot = memo_slot(a, Bool::TRUE, b, self.memo.len());
        let e = self.memo[slot];
        if e[0] == a.0 && e[1] == Bool::TRUE.0 && e[2] == b.0 {
            return Bool(e[3]);
        }
        let (va, a0, a1) = self.nodes[a.0 as usize];
        let (vb, b0, b1) = self.nodes[b.0 as usize];
        let (v, lo, hi) = match va.cmp(&vb) {
            std::cmp::Ordering::Less => (va, self.or(a0, b), self.or(a1, b)),
            std::cmp::Ordering::Greater => (vb, self.or(a, b0), self.or(a, b1)),
            std::cmp::Ordering::Equal => (va, self.or(a0, b0), self.or(a1, b1)),
        };
        let r = self.mk(v, lo, hi);
        self.memo_put(a, Bool::TRUE, b, r);
        r
    }

    pub(crate) fn not(&mut self, a: Bool) -> Bool {
        if a == Bool::FALSE {
            return Bool::TRUE;
        }
        if a == Bool::TRUE {
            return Bool::FALSE;
        }
        let slot = memo_slot(a, Bool::FALSE, Bool::TRUE, self.memo.len());
        let e = self.memo[slot];
        if e[0] == a.0 && e[1] == Bool::FALSE.0 && e[2] == Bool::TRUE.0 {
            return Bool(e[3]);
        }
        let (va, a0, a1) = self.nodes[a.0 as usize];
        let lo = self.not(a0);
        let hi = self.not(a1);
        let r = self.mk(va, lo, hi);
        self.memo_put(a, Bool::FALSE, Bool::TRUE, r);
        r
    }

    #[inline]
    fn memo_put(&mut self, f: Bool, g: Bool, h: Bool, r: Bool) {
        self.memo_stored += 1;
        if self.memo_stored * 8 > self.memo.len() && self.memo.len() < MEMO_MAX {
            let grown = (self.memo.len() * 4).min(MEMO_MAX);
            let old = std::mem::replace(&mut self.memo, vec![[u32::MAX; 4]; grown]);
            for e in old.into_iter().filter(|e| e[0] != u32::MAX) {
                let at = memo_slot(Bool(e[0]), Bool(e[1]), Bool(e[2]), self.memo.len());
                self.memo[at] = e;
            }
            self.memo_stored = 0;
        }
        let slot = memo_slot(f, g, h, self.memo.len());
        self.memo[slot] = [f.0, g.0, h.0, r.0];
    }

    pub(crate) fn xor(&mut self, a: Bool, b: Bool) -> Bool {
        let nb = self.not(b);
        self.ite(a, nb, b)
    }

    pub fn meet(&self, all: &[(Bool, bool)]) -> bool {
        self.meet_seen(all, &mut Meets::default())
    }

    pub fn meet_seen(&self, all: &[(Bool, bool)], seen: &mut Meets) -> bool {
        self.meet_within(all, MAX_MEET, seen)
    }

    fn meet_within(&self, all: &[(Bool, bool)], mut budget: usize, seen: &mut Meets) -> bool {
        let mut work = std::mem::take(&mut seen.work);
        work.clear();
        work.extend(all.iter().map(|&(b, holds)| b.0 << 1 | u32::from(holds)));
        let holds = self.meet_in(0, &mut work, &mut budget, seen);
        work.clear();
        seen.work = work;
        holds
    }

    fn meet_in(
        &self,
        at: usize,
        work: &mut Vec<u32>,
        budget: &mut usize,
        seen: &mut Meets,
    ) -> bool {
        let mut kept = at;
        for i in at..work.len() {
            let (b, holds) = (work[i] >> 1, work[i] & 1 != 0);
            if b > Bool::TRUE.0 {
                work[kept] = work[i];
                kept += 1;
            } else if (b == Bool::TRUE.0) != holds {
                work.truncate(at);
                return false;
            }
        }
        work.truncate(kept);
        if kept == at || *budget == 0 {
            work.truncate(at);
            return true;
        }
        work[at..].sort_unstable();
        let mut end = at + 1;
        for i in at + 1..kept {
            if work[i] != work[end - 1] {
                work[end] = work[i];
                end += 1;
            }
        }
        work.truncate(end);
        if seen.contains(&work[at..]) {
            work.truncate(at);
            return false;
        }
        *budget -= 1;
        let top = |code: u32| self.nodes[(code >> 1) as usize].0;
        let v = work[at..].iter().map(|&c| top(c)).min().expect("not empty");
        let mut found = false;
        for value in [false, true] {
            for i in at..end {
                let (lo, hi) = self.split(Bool(work[i] >> 1), v);
                work.push((if value { hi } else { lo }).0 << 1 | work[i] & 1);
            }
            if self.meet_in(end, work, budget, seen) {
                found = true;
                break;
            }
        }
        if !found {
            seen.insert(&work[at..end]);
        }
        work.truncate(at);
        found
    }

    pub(crate) fn implies(&self, a: Bool, b: Bool) -> bool {
        if a == Bool::FALSE || b == Bool::TRUE || a == b {
            return true;
        }
        if a == Bool::TRUE || b == Bool::FALSE {
            return false;
        }
        let mut seen: Set<(Bool, Bool)> = Set::default();
        self.implies_with(a, b, &mut seen)
    }

    fn implies_with(&self, a: Bool, b: Bool, seen: &mut Set<(Bool, Bool)>) -> bool {
        if a == Bool::FALSE || b == Bool::TRUE || a == b {
            return true;
        }
        if a == Bool::TRUE || b == Bool::FALSE {
            return false;
        }
        seen.clear();
        self.implies_in(a, b, seen)
    }

    fn implies_in(&self, a: Bool, b: Bool, seen: &mut Set<(Bool, Bool)>) -> bool {
        if a == Bool::FALSE || b == Bool::TRUE || a == b {
            return true;
        }
        if a == Bool::TRUE || b == Bool::FALSE {
            return false;
        }
        if !seen.insert((a, b)) {
            return true;
        }
        let v = self.nodes[a.0 as usize].0.min(self.nodes[b.0 as usize].0);
        let (a0, a1) = self.split(a, v);
        let (b0, b1) = self.split(b, v);
        self.implies_in(a0, b0, seen) && self.implies_in(a1, b1, seen)
    }

    fn disjoint_with(&self, a: Bool, b: Bool, seen: &mut Set<(Bool, Bool)>) -> bool {
        if a == Bool::FALSE || b == Bool::FALSE {
            return true;
        }
        if a == Bool::TRUE || b == Bool::TRUE || a == b {
            return false;
        }
        seen.clear();
        self.disjoint_in(a, b, seen)
    }

    fn disjoint_in(&self, mut a: Bool, mut b: Bool, seen: &mut Set<(Bool, Bool)>) -> bool {
        if a == Bool::FALSE || b == Bool::FALSE {
            return true;
        }
        if a == Bool::TRUE || b == Bool::TRUE || a == b {
            return false;
        }
        if b.0 < a.0 {
            std::mem::swap(&mut a, &mut b);
        }
        if !seen.insert((a, b)) {
            return true;
        }
        let v = self.nodes[a.0 as usize].0.min(self.nodes[b.0 as usize].0);
        let (a0, a1) = self.split(a, v);
        let (b0, b1) = self.split(b, v);
        self.disjoint_in(a0, b0, seen) && self.disjoint_in(a1, b1, seen)
    }

    fn forget(&mut self, b: Bool, from: usize, memo: &mut Map<Bool, Bool>) -> Bool {
        let (v, lo, hi) = self.nodes[b.0 as usize];
        if v == TERMINAL {
            return b;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let lo = self.forget(lo, from, memo);
        let hi = self.forget(hi, from, memo);
        let r = if self.born[v as usize] >= from {
            self.or(lo, hi)
        } else {
            self.mk(v, lo, hi)
        };
        memo.insert(b, r);
        r
    }

    fn restrict(&mut self, b: Bool, v: u32, value: bool, memo: &mut Map<Bool, Bool>) -> Bool {
        let (bv, lo, hi) = self.nodes[b.0 as usize];
        if bv == TERMINAL || bv > v {
            return b;
        }
        if bv == v {
            return if value { hi } else { lo };
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let l = self.restrict(lo, v, value, memo);
        let h = self.restrict(hi, v, value, memo);
        let r = self.mk(bv, l, h);
        memo.insert(b, r);
        r
    }

    pub(crate) fn overflowed(&self) -> bool {
        self.overflow
    }

    pub(crate) fn var(&mut self, atom: Atom) -> Option<Bool> {
        let v = *self.ids.get(&atom)?;
        Some(self.mk(v, Bool::FALSE, Bool::TRUE))
    }

    pub(crate) fn compose(&mut self, b: Bool, var: Bool, f: Bool) -> Bool {
        let v = self.nodes[var.0 as usize].0;
        if v == TERMINAL {
            return b;
        }
        let hi = self.restrict(b, v, true, &mut Map::default());
        let lo = self.restrict(b, v, false, &mut Map::default());
        self.ite(f, hi, lo)
    }

    pub(crate) fn forget_where(&mut self, b: Bool, gone: &dyn Fn(usize) -> bool) -> Bool {
        fn go(s: &mut Bools, b: Bool, gone: &dyn Fn(usize) -> bool, memo: &mut Map<Bool, Bool>) -> Bool {
            let (v, lo, hi) = s.nodes[b.0 as usize];
            if v == TERMINAL {
                return b;
            }
            if let Some(&r) = memo.get(&b) {
                return r;
            }
            let lo = go(s, lo, gone, memo);
            let hi = go(s, hi, gone, memo);
            let r = if gone(s.born[v as usize]) { s.or(lo, hi) } else { s.mk(v, lo, hi) };
            memo.insert(b, r);
            r
        }
        go(self, b, gone, &mut Map::default())
    }

    fn forced_vars(&self, known: Bool) -> Option<Vec<u8>> {
        if known == Bool::FALSE {
            return None;
        }
        if known == Bool::TRUE {
            return Some(Vec::new());
        }
        let n = self.atoms.len();
        if n == 0 {
            return Some(Vec::new());
        }
        let root_v = self.nodes[known.0 as usize].0 as usize;
        let mut branch_seen = vec![0u8; n];
        let mut diff = vec![0i32; n + 1];
        if root_v > 0 {
            diff[0] += 1;
            diff[root_v] -= 1;
        }
        let mut visited: Set<Bool> = Set::default();
        let mut stack = vec![known];
        visited.insert(known);
        while let Some(u) = stack.pop() {
            let (v, lo, hi) = self.nodes[u.0 as usize];
            if v == TERMINAL {
                continue;
            }
            let vu = v as usize;
            for (child, bit) in [(lo, 1u8), (hi, 2u8)] {
                if child == Bool::FALSE {
                    continue;
                }
                branch_seen[vu] |= bit;
                let cv = if child == Bool::TRUE {
                    n
                } else {
                    if visited.insert(child) {
                        stack.push(child);
                    }
                    self.nodes[child.0 as usize].0 as usize
                };
                if vu + 1 < cv {
                    diff[vu + 1] += 1;
                    diff[cv] -= 1;
                }
            }
        }
        let mut forced = vec![0u8; n];
        let mut skipped = 0i32;
        let mut any = false;
        for v in 0..n {
            skipped += diff[v];
            if skipped == 0 {
                let s = branch_seen[v];
                if s == 1 || s == 2 {
                    forced[v] = s;
                    any = true;
                }
            }
        }
        if any { Some(forced) } else { Some(Vec::new()) }
    }

    fn restrict_many(&mut self, b: Bool, forced: &[u8], memo: &mut Map<Bool, Bool>) -> Bool {
        let (bv, lo, hi) = self.nodes[b.0 as usize];
        if bv == TERMINAL {
            return b;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let r = match forced.get(bv as usize).copied().unwrap_or(0) {
            1 => self.restrict_many(lo, forced, memo),
            2 => self.restrict_many(hi, forced, memo),
            _ => {
                let l = self.restrict_many(lo, forced, memo);
                let h = self.restrict_many(hi, forced, memo);
                self.mk(bv, l, h)
            }
        };
        memo.insert(b, r);
        r
    }

    fn given_with(&mut self, b: Bool, forced: Option<&[u8]>) -> Bool {
        match forced {
            None => {
                let mut cur = b;
                loop {
                    let (v, _, hi) = self.nodes[cur.0 as usize];
                    if v == TERMINAL {
                        return cur;
                    }
                    cur = hi;
                }
            }
            Some([]) => b,
            Some(f) => {
                let mut memo: Map<Bool, Bool> = Map::default();
                self.restrict_many(b, f, &mut memo)
            }
        }
    }

    fn given(&mut self, b: Bool, known: Bool) -> Bool {
        let forced = self.forced_vars(known);
        self.given_with(b, forced.as_deref())
    }
}

pub(crate) struct Reordered {
    b: Bools,
    from: Map<Bool, Bool>,
    back: Option<(Bools, Map<Bool, Bool>)>,
}

impl Reordered {
    pub(crate) fn new(of: &Bools) -> Self {
        Reordered {
            b: of.reversed(),
            from: Map::default(),
            back: None,
        }
    }

    pub(crate) fn import(&mut self, of: &Bools, x: Bool) -> Option<Bool> {
        let r = self.b.import(of, x, &mut self.from);
        if self.b.overflowed() {
            return None;
        }
        if cfg!(feature = "diagnostics") {
            let (back, memo) = self.back.get_or_insert_with(|| (of.same_nodes(), Map::default()));
            let again = back.import(&self.b, r, memo);
            assert!(
                back.overflowed() || again == x,
                "a lane boolean reordered for lowering is another function"
            );
        }
        Some(r)
    }

    pub(crate) fn node(&self, b: Bool) -> Option<(Atom, Bool, Bool)> {
        self.b.node(b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneExit {
    Jump(usize),
    Branch {
        when: Bool,
        taken: usize,
        not_taken: usize,
    },
    End,
    Indirect,
}

#[derive(Debug, Clone)]
pub struct Structured {
    pub bools: Bools,
    pub exits: Vec<LaneExit>,
    pub guards: Vec<Vec<Option<Bool>>>,
    pub reach: Vec<Bool>,
    pub masks: HashMap<Value, Bool>,
    paired_masks: Map<Key, Bool>,
    pub highs: HashMap<Value, Value>,
    pub active: HashSet<Value>,
    pub phi_masks: HashMap<Value, Vec<Bool>>,
    pub wide: HashSet<usize>,
    pub wave_any: Vec<Option<bool>>,
    pub scc_some: HashMap<Value, Bool>,
    pub left: HashMap<usize, Bool>,
    pub revived: HashSet<(usize, usize)>,
    pub leaks: HashSet<usize>,
}

impl Structured {
    pub(crate) fn mask_bits(&self, low: Value, high: Option<Value>) -> Option<Bool> {
        match high {
            Some(high) => self.paired_masks.get(&(low, high)),
            None => self.masks.get(&low),
        }
        .copied()
    }
}

pub fn live_quad_sources(program: &Program) -> HashSet<Value> {
    let mut sources = HashSet::new();
    for inst in program.blocks.iter().flat_map(|b| &b.insts) {
        if inst.name().starts_with("s_wqm_b") {
            sources.extend(inst.reads.iter().filter(|r| matches!(r.0, Reg::S(_))).map(|r| r.1));
        }
    }
    sources
}

thread_local! {
    static LIVE_QUADS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub fn without_live_quads<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIVE_QUADS.set(self.0);
        }
    }
    let _restore = Restore(LIVE_QUADS.replace(false));
    f()
}

pub fn structure(program: &Program) -> Result<Structured, ShaderError> {
    structure_wide(program, &HashSet::new())
}

pub fn structure_wide(program: &Program, wide: &HashSet<usize>) -> Result<Structured, ShaderError> {
    let _zone = leila_tracy::zone!("shader: structurise");
    let mut l = Lanes::new(program)?;
    l.wide = wide.clone();
    for &b in wide {
        if let Some(slot) = l.wide_bits.get_mut(b) {
            *slot = true;
        }
    }
    loop {
        let execs = l.masks_in_order();
        let cond = l.paths()?;
        let (wrong, new_derived) = l.check_joins(&cond);
        if l.b.overflow {
            return Err(TOO_LARGE);
        }
        if wrong.is_empty() && new_derived.is_empty() {
            return l.finish(&execs, &cond);
        }
        l.unresolved.extend(wrong);
        l.derived_phis.extend(new_derived);
        l.reset();
    }
}

type Key = (Value, Value);

struct Lanes<'a> {
    p: &'a Program,
    order: Vec<usize>,
    index: Vec<usize>,
    incoming: Vec<Vec<(usize, bool)>>,
    defs: Map<Value, (usize, usize)>,
    phis: Map<Value, (usize, usize)>,
    unresolved: HashSet<Value>,
    derived_phis: HashSet<Value>,
    b: Bools,
    masks: Map<Key, Bool>,
    other: Map<Key, Bool>,
    seen: Vec<Key>,
    scc_lane: Map<Value, Bool>,
    joins: Vec<Join>,
    phi_joins: Vec<PhiJoin>,
    phi_join_ids: HashSet<Value>,
    first: Vec<Bool>,
    when: Vec<Option<Bool>>,
    active: HashSet<Value>,
    wide: HashSet<usize>,
    wide_bits: Vec<bool>,
    scc_every: HashSet<Value>,
    wave_any: Vec<Option<bool>>,
    left: Vec<Option<Bool>>,
    quad_sources: HashSet<Value>,
    scc_quad: Map<Value, Bool>,
}

struct Join {
    block: usize,
    id: Value,
    value: bool,
    derived: bool,
    args: Vec<Key>,
}

struct PhiJoin {
    block: usize,
    id: Value,
    derived: bool,
    args: Vec<Key>,
}

struct SopMasks {
    dst: Option<(Key, Bool)>,
    exec: Option<(Key, Bool)>,
    derived: bool,
    scc: Option<Bool>,
}

const MAX_ROUNDS: usize = 256;

impl<'a> Lanes<'a> {
    fn new(p: &'a Program) -> Result<Self, ShaderError> {
        let blocks = &p.blocks;
        let order = crate::ir::reverse_postorder(blocks);
        let mut index = vec![usize::MAX; blocks.len()];
        for (i, &b) in order.iter().enumerate() {
            index[b] = i;
        }
        check_reducible(p, &order, &index)?;
        let mut incoming = vec![Vec::new(); blocks.len()];
        let (mut defs, mut phis) = (Map::default(), Map::default());
        for (b, block) in blocks.iter().enumerate() {
            for (k, s) in block.exit.successors().into_iter().enumerate() {
                incoming[s].push((b, k == 0));
            }
            for (i, phi) in block.phis.iter().enumerate() {
                phis.insert(phi.value, (b, i));
            }
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    defs.insert(v, (b, i));
                }
            }
        }
        Ok(Lanes {
            p,
            order,
            index,
            incoming,
            defs,
            phis,
            unresolved: HashSet::new(),
            derived_phis: HashSet::new(),
            b: Bools::new(),
            masks: Map::default(),
            other: Map::default(),
            seen: Vec::new(),
            scc_lane: Map::default(),
            joins: Vec::new(),
            phi_joins: Vec::new(),
            phi_join_ids: HashSet::new(),
            first: vec![Bool::FALSE; blocks.len()],
            when: vec![None; blocks.len()],
            active: HashSet::new(),
            wide: HashSet::new(),
            wide_bits: vec![false; blocks.len()],
            scc_every: HashSet::new(),
            wave_any: vec![None; blocks.len()],
            left: vec![None; blocks.len()],
            quad_sources: if LIVE_QUADS.get() { live_quad_sources(p) } else { HashSet::new() },
            scc_quad: Map::default(),
        })
    }

    fn reset(&mut self) {
        self.b.clear();
        self.masks.clear();
        self.other.clear();
        self.seen.clear();
        self.scc_lane.clear();
        self.scc_quad.clear();
        self.scc_every.clear();
        self.wave_any.fill(None);
        self.joins.clear();
        self.phi_joins.clear();
        self.phi_join_ids.clear();
        self.first.fill(Bool::FALSE);
        self.when.fill(None);
        self.left.fill(None);
        self.active.clear();
    }

    fn masks_in_order(&mut self) -> Vec<Vec<Option<Bool>>> {
        let p = self.p;
        let input = |reg| p.inputs.iter().find(|i| i.0 == reg).map(|i| i.1);
        if let Some(lo) = input(Reg::S(EXEC)) {
            let hi = if p.wave64 {
                input(Reg::S(EXEC + 1)).unwrap_or(lo)
            } else {
                lo
            };
            self.masks.insert((lo, hi), Bool::TRUE);
            self.active.insert(lo);
        }
        let mut execs: Vec<Vec<Option<Bool>>> =
            p.blocks.iter().map(|b| vec![None; b.insts.len()]).collect();
        for n in 0..self.order.len() {
            let b = self.order[n];
            let mut c = if n == 0 { Bool::TRUE } else { Bool::FALSE };
            for k in 0..self.incoming[b].len() {
                let (q, taken) = self.incoming[b][k];
                if self.index[q] < n {
                    let e = self.edge(self.first[q], q, taken);
                    c = self.b.or(c, e);
                }
            }
            self.first[b] = c;
            for phi in &p.blocks[b].phis {
                if phi.reg == Reg::S(EXEC) {
                    self.active.insert(phi.value);
                }
            }
            let mut now = None;
            for (i, inst) in p.blocks[b].insts.iter().enumerate() {
                if inst.read(Reg::S(EXEC)).is_some() {
                    let e = self.exec(inst);
                    execs[b][i] = Some(e);
                    now = Some(e);
                }
                self.step(inst, now);
                if let Some(k) = self.key(|r| inst.write(r), EXEC) {
                    now = self.masks.get(&k).or(self.other.get(&k)).copied();
                }
            }
            if let Exit::Branch { .. } = p.blocks[b].exit
                && let Some(last) = p.blocks[b].insts.last()
            {
                self.when[b] = Some(self.branch(last));
                self.wave_any[b] = self.wave_kind(last);
            }
            if let Exit::Jump(_) = p.blocks[b].exit
                && let Some(last) = p.blocks[b].insts.last()
                && last.name() == "s_cbranch_execz"
            {
                self.left[b] = Some(self.branch(last));
            }
        }
        execs
    }

    fn edge(&mut self, c: Bool, q: usize, taken: bool) -> Bool {
        if self.wide_bits.get(q).copied().unwrap_or(false) {
            return c;
        }
        match self.when[q] {
            Some(w) if taken => self.b.and(c, w),
            Some(w) => {
                let nw = self.b.not(w);
                self.b.and(c, nw)
            }
            None => c,
        }
    }

    fn check_joins(&mut self, cond: &[Bool]) -> (Vec<Value>, Vec<Value>) {
        let mut wrong = Vec::new();
        let mut new_derived = Vec::new();
        let mut seen_derived = HashSet::new();
        let mut bdd_seen: Set<(Bool, Bool)> = Set::default();
        let mut j = 0;
        let mut p = 0;
        while j < self.joins.len() || p < self.phi_joins.len() {
            while j < self.joins.len() {
                let (block, id, value, was_derived) = (
                    self.joins[j].block,
                    self.joins[j].id,
                    self.joins[j].value,
                    self.joins[j].derived,
                );
                let mut failed = false;
                for (n, a) in self.joins[j].args.clone().into_iter().enumerate() {
                    let (q, taken) = self.incoming[block][n];
                    let e = self.edge(cond[q], q, taken);
                    let (m, d) = self.mask(a);
                    if !was_derived
                        && d
                        && !self.derived_phis.contains(&id)
                        && seen_derived.insert(id)
                    {
                        new_derived.push(id);
                    }
                    if !failed
                        && !(if value {
                            self.b.implies_with(e, m, &mut bdd_seen)
                        } else {
                            self.b.disjoint_with(e, m, &mut bdd_seen)
                        })
                    {
                        wrong.push(id);
                        failed = true;
                    }
                }
                j += 1;
            }
            while p < self.phi_joins.len() {
                let (id, was_derived) = (self.phi_joins[p].id, self.phi_joins[p].derived);
                for a in self.phi_joins[p].args.clone() {
                    let (_, d) = self.mask(a);
                    if !was_derived
                        && d
                        && !self.derived_phis.contains(&id)
                        && seen_derived.insert(id)
                    {
                        new_derived.push(id);
                    }
                }
                p += 1;
            }
        }
        (wrong, new_derived)
    }

    fn finish(
        mut self,
        execs: &[Vec<Option<Bool>>],
        cond: &[Bool],
    ) -> Result<Structured, ShaderError> {
        let phi_joins = std::mem::take(&mut self.phi_joins);
        let mut phi_masks = HashMap::with_capacity(phi_joins.len());
        let sites = crate::ir::left(self.p);
        let mut joined: Vec<(Value, usize, Vec<Bool>)> = Vec::new();
        for pj in phi_joins {
            let mut brought = Vec::new();
            let incoming: Vec<Bool> = pj
                .args
                .into_iter()
                .enumerate()
                .map(|(n, a)| {
                    let (q, taken) = self.incoming[pj.block][n];
                    let e = self.edge(cond[q], q, taken);
                    let m = self.mask(a).0;
                    if !sites.is_empty() {
                        brought.push(self.b.and(m, e));
                    }
                    self.b.given(m, e)
                })
                .collect();
            if !sites.is_empty() {
                joined.push((pj.id, pj.block, brought));
            }
            phi_masks.insert(pj.id, incoming);
        }
        let blocks = &self.p.blocks;
        let b = &mut self.b;
        let mut forced_cache: Map<Bool, Option<Vec<u8>>> = Map::default();
        let mut gcache: Map<(Bool, Bool), Option<Bool>> = Map::default();
        let mut bdd_seen: Set<(Bool, Bool)> = Set::default();
        let guards = blocks
            .iter()
            .enumerate()
            .map(|(n, block)| {
                let cn = cond[n];
                block
                    .insts
                    .iter()
                    .zip(&execs[n])
                    .map(|(inst, exec)| match (exec, &inst.fields) {
                        (None, _)
                        | (_, Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. }) => {
                            None
                        }
                        (&Some(e), _) => *gcache.entry((e, cn)).or_insert_with(|| {
                            if b.implies_with(cn, e, &mut bdd_seen) {
                                None
                            } else {
                                let f = forced_cache.entry(cn).or_insert_with(|| b.forced_vars(cn));
                                Some(b.given_with(e, f.as_deref()))
                            }
                        }),
                    })
                    .collect()
            })
            .collect();
        let mut when_cache: Map<(Bool, Bool), Bool> = Map::default();
        let exits = blocks
            .iter()
            .enumerate()
            .map(|(n, block)| match block.exit {
                Exit::Jump(t) => LaneExit::Jump(t),
                Exit::End => LaneExit::End,
                Exit::Indirect => LaneExit::Indirect,
                Exit::Branch { taken, not_taken } => {
                    let w = self.when[n].unwrap_or(Bool::FALSE);
                    let cn = cond[n];
                    let when = *when_cache.entry((w, cn)).or_insert_with(|| {
                        let f = forced_cache.entry(cn).or_insert_with(|| b.forced_vars(cn));
                        b.given_with(w, f.as_deref())
                    });
                    LaneExit::Branch {
                        when,
                        taken,
                        not_taken,
                    }
                }
            })
            .collect();
        if self.b.overflow {
            return Err(TOO_LARGE);
        }
        let (mut high, mut split) = (Map::default(), HashSet::new());
        let keys = self.masks.keys().chain(self.other.keys());
        for &(lo, hi) in keys.chain(&self.seen) {
            if *high.entry(lo).or_insert(hi) != hi {
                split.insert(lo);
            }
        }
        self.masks.retain(|k, _| !split.contains(&k.0));
        self.active.retain(|lo| !split.contains(lo));
        let mut left = HashMap::new();
        let mut revived = HashSet::new();
        let mut exec_reads = Vec::new();
        if !sites.is_empty() {
            exec_reads.reserve(blocks.len());
            for (t, block) in blocks.iter().enumerate() {
                let mut reads = Vec::new();
                for inst in &block.insts {
                    let Some(k) = self.key(|r| inst.read(r), EXEC) else { continue };
                    if let Some(&(x, _)) = self.defs.get(&k.0).or_else(|| self.phis.get(&k.0))
                        && x != t
                    {
                        reads.push((x, k));
                    }
                }
                exec_reads.push(reads);
            }
        }
        let mut leaks = HashSet::new();
        for site in &sites {
            let Some(gone) = self.left[site.block] else { continue };
            let stayed = self.b.not(gone);
            let mut tame: Vec<usize> =
                (0..joined.len()).filter(|&j| site.region[joined[j].1]).collect();
            let mut known;
            loop {
                known = Bool::TRUE;
                for &j in &tame {
                    let born = self.index[joined[j].1];
                    let phi = self.b.atom(Atom::Phi(joined[j].0), born);
                    let not = self.b.not(phi);
                    let within = self.b.or(not, stayed);
                    known = self.b.and(known, within);
                }
                let before = tame.len();
                tame.retain(|&j| {
                    joined[j].2.iter().all(|&m| {
                        let m = self.b.and(m, known);
                        self.b.implies(m, stayed)
                    })
                });
                if tame.len() == before {
                    break;
                }
            }
            for x in (0..blocks.len()).filter(|&x| site.region[x]) {
                for (i, e) in execs[x].iter().enumerate() {
                    let &Some(e) = e else { continue };
                    let e = self.b.and(e, cond[x]);
                    let e = self.b.and(e, known);
                    if !self.b.implies(e, stayed) {
                        revived.insert((x, i));
                    }
                }
            }
            let wave64 = self.p.wave64;
            let mut handed: Vec<(Key, Bool)> = Vec::new();
            for (t, block) in blocks.iter().enumerate().filter(|(t, _)| !site.region[*t]) {
                let arg = |reg: Reg, n: usize| block.phis.iter().find(|f| f.reg == reg).map(|f| f.args[n]);
                for n in 0..self.incoming[t].len() {
                    let (q, taken) = self.incoming[t][n];
                    if !site.region[q] {
                        continue;
                    }
                    let Some(lo) = arg(Reg::S(EXEC), n) else { continue };
                    let hi = if wave64 { arg(Reg::S(EXEC + 1), n).unwrap_or(lo) } else { lo };
                    let e = self.edge(cond[q], q, taken);
                    handed.push(((lo, hi), e));
                }
                for &(x, k) in &exec_reads[t] {
                    if site.region[x] {
                        handed.push((k, Bool::TRUE));
                    }
                }
            }
            for (k, e) in handed {
                let Some(&m) = self.masks.get(&k).or(self.other.get(&k)) else { continue };
                let m = self.b.and(m, e);
                let m = self.b.and(m, known);
                if !self.b.implies(m, stayed) {
                    leaks.insert(site.block);
                }
            }
            left.insert(site.block, self.b.given(gone, cond[site.block]));
        }
        if !sites.is_empty() && self.b.overflow {
            return Err(TOO_LARGE);
        }
        Ok(Structured {
            masks: self.masks.iter().map(|(&(lo, _), &m)| (lo, m)).collect(),
            highs: self
                .masks
                .keys()
                .filter(|(lo, hi)| lo != hi)
                .map(|&(lo, hi)| (hi, lo))
                .collect(),
            paired_masks: if self.p.wave64 { self.masks } else { Map::default() },
            active: self.active,
            wide: self.wide,
            wave_any: self.wave_any,
            scc_some: self
                .scc_lane
                .iter()
                .filter(|(scc, _)| !self.scc_every.contains(scc))
                .map(|(&scc, &m)| (scc, m))
                .collect(),
            phi_masks,
            left,
            revived,
            leaks,
            bools: self.b,
            exits,
            guards,
            reach: cond.to_vec(),
        })
    }

    fn key(&self, value: impl Fn(Reg) -> Option<Value>, code: u8) -> Option<Key> {
        let lo = value(Reg::S(code))?;
        let hi = if self.p.wave64 {
            value(Reg::S(code + 1))?
        } else {
            lo
        };
        Some((lo, hi))
    }

    fn born(&self, v: Value) -> usize {
        match (self.defs.get(&v), self.phis.get(&v)) {
            (Some(&(b, _)), _) | (_, Some(&(b, _))) => self.index[b],
            _ => 0,
        }
    }

    fn exec(&mut self, inst: &Inst) -> Bool {
        match self.key(|r| inst.read(r), EXEC) {
            Some(k) => self.mask(k).0,
            None => Bool::TRUE,
        }
    }

    fn mask(&mut self, k: Key) -> (Bool, bool) {
        if let Some(&m) = self.masks.get(&k) {
            return (m, true);
        }
        if let Some(&m) = self.other.get(&k) {
            return (m, false);
        }
        let p = self.p;
        let (m, derived) = match self.join(k) {
            Some(join) => join,
            None => {
                let (lo, hi) = (self.defs.get(&k.0).copied(), self.defs.get(&k.1).copied());
                let def = |d: Option<(usize, usize)>| d.map(|(b, i)| &p.blocks[b].insts[i]);
                let m = match (lo, hi) {
                    (Some(at), Some(hi)) if at == hi => def(lo)
                        .and_then(|i| self.sop(i))
                        .and_then(|r| r.dst)
                        .map(|d| d.1),
                    _ => None,
                };
                let exec_write = |d: Option<(usize, usize)>, v: Value| {
                    def(d).is_some_and(|i| {
                        i.write(Reg::S(EXEC)) == Some(v) || i.write(Reg::S(EXEC + 1)) == Some(v)
                    })
                };
                let derived = exec_write(lo, k.0) || exec_write(hi, k.1);
                let m = m.unwrap_or_else(|| {
                    let born = self.born(k.0).max(self.born(k.1));
                    self.b.atom(Atom::Opaque(k.0, k.1), born)
                });
                (m, derived)
            }
        };
        let cache = if derived {
            &mut self.masks
        } else {
            &mut self.other
        };
        cache.insert(k, m);
        (m, derived)
    }

    fn join(&mut self, k: Key) -> Option<(Bool, bool)> {
        let p = self.p;
        let (lo, hi) = (self.phis.get(&k.0).copied(), self.phis.get(&k.1).copied());
        let block = match (lo, hi) {
            (Some((a, _)), Some((b, _))) if a != b => return None,
            (Some((b, _)), _) | (_, Some((b, _))) => b,
            _ => return None,
        };
        let target = &p.blocks[block];
        let arg = |phi: Option<(usize, usize)>, own: Value, n: usize| {
            phi.map_or(own, |(_, i)| target.phis[i].args[n])
        };
        let args: Vec<Key> = (0..target.preds.len())
            .map(|n| (arg(lo, k.0, n), arg(hi, k.1, n)))
            .collect();
        let id = lo.map_or(k.1, |_| k.0);
        let mut derived = self.derived_phis.contains(&id);
        let mut forward = Vec::new();
        for (n, &a) in args.iter().enumerate() {
            let (q, taken) = self.incoming[block][n];
            if self.index[q] < self.index[block] {
                let (m, d) = self.mask(a);
                derived |= d;
                let e = self.edge(self.first[q], q, taken);
                forward.push((e, m));
            } else {
                self.seen.push(a);
            }
        }
        if forward.len() == args.len()
            && let Some(&(_, m)) = forward.first()
            && forward.iter().all(|f| f.1 == m)
        {
            return Some((m, derived));
        }
        if !self.unresolved.contains(&id) {
            let mut bdd_seen: Set<(Bool, Bool)> = Set::default();
            for value in [true, false] {
                let b = &mut self.b;
                let holds = forward.iter().all(|&(e, m)| {
                    if value {
                        b.implies_with(e, m, &mut bdd_seen)
                    } else {
                        b.disjoint_with(e, m, &mut bdd_seen)
                    }
                });
                if holds {
                    self.joins.push(Join {
                        block,
                        id,
                        value,
                        derived,
                        args,
                    });
                    let m = if value { Bool::TRUE } else { Bool::FALSE };
                    return Some((m, derived));
                }
            }
        }
        if self.phi_join_ids.insert(id) {
            self.phi_joins.push(PhiJoin {
                block,
                id,
                derived,
                args,
            });
        }
        let born = self.index[block];
        Some((self.b.atom(Atom::Phi(id), born), derived))
    }

    fn operand(&mut self, inst: &Inst, op: &Operand) -> Option<(Bool, bool)> {
        let wave64 = self.p.wave64;
        let constant = |b: &mut Bools, v: u64| {
            let v = if wave64 { v } else { v & 0xFFFF_FFFF };
            match v {
                0 => Bool::FALSE,
                _ if v == u64::MAX >> (32 * u8::from(!wave64)) => Bool::TRUE,
                _ => b.atom(Atom::Constant(v), 0),
            }
        };
        Some(match *op {
            Operand::Scalar { code, .. } if code != NULL => {
                let k = self.key(|r| inst.read(r), code)?;
                self.mask(k)
            }
            Operand::Const(c @ 128..=208) => {
                let v = if c <= 192 {
                    i64::from(c) - 128
                } else {
                    192 - i64::from(c)
                };
                (constant(&mut self.b, v as u64), false)
            }
            Operand::Literal(x) => (constant(&mut self.b, u64::from(x)), false),
            _ => return None,
        })
    }

    fn sop(&mut self, inst: &Inst) -> Option<SopMasks> {
        let Fields::Sop { dst, src, .. } = &inst.fields else {
            return None;
        };
        let width = if self.p.wave64 { "_b64" } else { "_b32" };
        let op = inst.name().strip_prefix("s_")?.strip_suffix(width)?;
        let dst = match dst {
            Some(Operand::Scalar { code, .. }) if *code != NULL => {
                self.key(|r| inst.write(r), *code)
            }
            _ => None,
        };
        let exec_out = self.key(|r| inst.write(r), EXEC);
        let (save, f) = match (op.strip_suffix("_saveexec"), op.strip_suffix("_wrexec")) {
            (Some(f), _) => (Some(true), f),
            (_, Some(f)) => (Some(false), f),
            _ => (None, op),
        };
        let mut derived = exec_out.is_some() || save.is_some();
        let mut arg = |n: usize, l: &mut Self| {
            let (m, d) = l.operand(inst, src.get(n)?)?;
            derived |= d;
            Some(m)
        };
        if let Some(saveexec) = save {
            let s = arg(0, self)?;
            let exec = self.exec(inst);
            let new = self.combine(f, s, exec)?;
            let saved = if saveexec { exec } else { new };
            return Some(SopMasks {
                dst: dst.map(|d| (d, saved)),
                exec: exec_out.map(|e| (e, new)),
                derived,
                scc: Some(new),
            });
        }
        let (result, scc) = match op {
            "mov" => (arg(0, self)?, None),
            "not" => {
                let a = arg(0, self)?;
                let r = self.b.not(a);
                (r, Some(r))
            }
            "wqm" => {
                let a = arg(0, self)?;
                let lo = dst.or(exec_out)?.0;
                let born = self.born(lo);
                let q = self.b.atom(Atom::Quad(lo), born);
                let r = self.b.or(a, q);
                (r, Some(r))
            }
            "cselect" => {
                let (a, c) = (arg(0, self)?, arg(1, self)?);
                let scc = inst.read(Reg::Scc)?;
                if self.clear_after_loop(scc) {
                    (c, None)
                } else {
                    let born = self.born(scc);
                    let u = self.b.atom(Atom::Uniform(scc), born);
                    (self.b.ite(u, a, c), None)
                }
            }
            _ => {
                let (a, c) = (arg(0, self)?, arg(1, self)?);
                let r = self.combine(op, a, c)?;
                (r, Some(r))
            }
        };
        Some(SopMasks {
            dst: dst.map(|d| (d, result)),
            exec: exec_out.map(|e| (e, result)),
            derived,
            scc,
        })
    }

    fn clear_after_loop(&self, scc: Value) -> bool {
        let Some(&(b, i)) = self.defs.get(&scc) else {
            return false;
        };
        let block = &self.p.blocks[b];
        let (Some(writer), Some(last)) = (block.insts.get(i), block.insts.last()) else {
            return false;
        };
        let exec = writer.write(Reg::S(EXEC));
        let back = match block.exit {
            Exit::Branch { taken, .. } => self.index[taken] <= self.index[b],
            _ => false,
        };
        back && i + 2 == block.insts.len()
            && exec.is_some()
            && last.name() == "s_cbranch_execnz"
            && last.read(Reg::S(EXEC)) == exec
            && (!self.p.wave64 || last.read(Reg::S(EXEC + 1)) == writer.write(Reg::S(EXEC + 1)))
    }

    fn combine(&mut self, f: &str, a: Bool, c: Bool) -> Option<Bool> {
        let b = &mut self.b;
        Some(match f {
            "and" => b.and(a, c),
            "or" => b.or(a, c),
            "xor" => b.xor(a, c),
            "andn2" => {
                let nc = b.not(c);
                b.and(a, nc)
            }
            "orn2" => {
                let nc = b.not(c);
                b.or(a, nc)
            }
            "andn1" => {
                let na = b.not(a);
                b.and(na, c)
            }
            "orn1" => {
                let na = b.not(a);
                b.or(na, c)
            }
            "nand" => {
                let r = b.and(a, c);
                b.not(r)
            }
            "nor" => {
                let r = b.or(a, c);
                b.not(r)
            }
            "xnor" => {
                let r = b.xor(a, c);
                b.not(r)
            }
            _ => return None,
        })
    }

    fn step(&mut self, inst: &Inst, exec: Option<Bool>) {
        let name = inst.name();
        match &inst.fields {
            Fields::Sop { src, .. } => {
                let mut takes_mask = false;
                for s in src {
                    if let Operand::Scalar { code, .. } = *s
                        && code != NULL
                        && let Some(k) = self.key(|r| inst.read(r), code)
                    {
                        let phi = self.phis.contains_key(&k.0) || self.phis.contains_key(&k.1);
                        takes_mask |= self.masks.contains_key(&k) || phi && self.mask(k).1;
                    }
                }
                let touches_exec =
                    inst.write(Reg::S(EXEC)).is_some() || inst.read(Reg::S(EXEC)).is_some();
                if (takes_mask || touches_exec)
                    && let Some(r) = self.sop(inst).filter(|r| r.derived)
                {
                    for (k, m) in r.dst.into_iter().chain(r.exec) {
                        self.masks.insert(k, m);
                        if r.exec.is_some_and(|e| e.0 == k)
                            || exec.is_some_and(|e| self.b.implies(m, e))
                        {
                            self.active.insert(k.0);
                        }
                    }
                    if let (Some(scc), Some(m)) = (inst.write(Reg::Scc), r.scc) {
                        self.scc_lane.insert(scc, m);
                        if let (Some((k, d)), None) = (r.dst, r.exec)
                            && d == m
                            && self.quad_sources.contains(&k.0)
                        {
                            let born = self.born(k.0);
                            let q = self.b.atom(Atom::QuadLive(k.0), born);
                            self.scc_quad.insert(scc, q);
                        }
                    }
                }
                let width = if self.p.wave64 { "64" } else { "32" };
                if takes_mask
                    && let (Some(rest), Some(scc)) =
                        (name.strip_prefix("s_cmp_"), inst.write(Reg::Scc))
                    && rest
                        .strip_suffix(width)
                        .is_some_and(|r| r == "eq_u" || r == "lg_u")
                    && let [a, c] = &src[..]
                    && let (Some((a, _)), Some((c, _))) =
                        (self.operand(inst, a), self.operand(inst, c))
                {
                    let ne = self.b.xor(a, c);
                    let m = if rest.starts_with("eq") {
                        self.b.not(ne)
                    } else {
                        ne
                    };
                    self.scc_lane.insert(scc, m);
                    if rest.starts_with("eq") {
                        self.scc_every.insert(scc);
                    }
                }
                if takes_mask
                    && name.starts_with("s_bcnt1_i32_b")
                    && let Some(scc) = inst.write(Reg::Scc)
                    && let [a] = &src[..]
                    && let Some((m, true)) = self.operand(inst, a)
                {
                    let e = exec.unwrap_or(Bool::TRUE);
                    let own = self.b.given(m, e);
                    if self.b.implies(m, e)
                        && self.b.support(own).iter().all(|a| matches!(a, Atom::Uniform(_)))
                    {
                        self.scc_lane.insert(scc, own);
                    }
                }
            }
            Fields::Valu(v) => {
                let exec = self.exec(inst);
                let lane = |l: &mut Self, k: Key| {
                    let born = l.born(k.0);
                    let a = l.b.atom(Atom::Lane(k.0), born);
                    let m = l.b.and(exec, a);
                    l.masks.insert(k, m);
                    l.active.insert(k.0);
                };
                if (name == "v_cndmask_b32" || name.contains("_co_ci_"))
                    && let Some(&Operand::Scalar { code, .. }) = v.src.get(2)
                    && code != NULL
                    && let Some(k) = self.key(|r| inst.read(r), code)
                {
                    if name == "v_cndmask_b32" {
                        self.mask(k);
                    } else {
                        self.seen.push(k);
                    }
                }
                if matches!(name, "v_div_fmas_f32" | "v_div_fmas_f64")
                    && let Some(k) = self.key(|r| inst.read(r), VCC)
                {
                    self.mask(k);
                }
                if name.starts_with("v_cmpx") {
                    if let Some(k) = self.key(|r| inst.write(r), EXEC) {
                        lane(self, k);
                    }
                } else {
                    let compare = v.dst.filter(|_| name.starts_with("v_cmp"));
                    for op in compare.iter().chain(&v.carry) {
                        if let Operand::Scalar { code, .. } = *op
                            && let Some(k) = self.key(|r| inst.write(r), code)
                        {
                            lane(self, k);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn wave_kind(&self, inst: &Inst) -> Option<bool> {
        match inst.name() {
            "s_cbranch_execnz" | "s_cbranch_vccnz" => Some(true),
            "s_cbranch_execz" | "s_cbranch_vccz" => Some(false),
            n @ ("s_cbranch_scc0" | "s_cbranch_scc1") => {
                let scc = inst.read(Reg::Scc)?;
                self.scc_lane.get(&scc)?;
                let every = self.scc_every.contains(&scc);
                Some((n == "s_cbranch_scc1") != every)
            }
            _ => None,
        }
    }

    fn branch(&mut self, inst: &Inst) -> Bool {
        let exec = self.exec(inst);
        match inst.name() {
            "s_cbranch_execz" => self.b.not(exec),
            "s_cbranch_execnz" => exec,
            n @ ("s_cbranch_vccz" | "s_cbranch_vccnz") => {
                let vcc = match self.key(|r| inst.read(r), VCC) {
                    Some(k) => self.mask(k).0,
                    None => Bool::FALSE,
                };
                let any = self.b.and(vcc, exec);
                if n.ends_with("nz") {
                    any
                } else {
                    self.b.not(any)
                }
            }
            n => {
                let Some(scc) = inst.read(Reg::Scc) else {
                    return Bool::FALSE;
                };
                let set = match self.scc_quad.get(&scc).or(self.scc_lane.get(&scc)) {
                    Some(&m) => m,
                    None => {
                        let born = self.born(scc);
                        self.b.atom(Atom::Uniform(scc), born)
                    }
                };
                if n == "s_cbranch_scc1" {
                    set
                } else {
                    self.b.not(set)
                }
            }
        }
    }

    fn paths(&mut self) -> Result<Vec<Bool>, ShaderError> {
        let n = self.p.blocks.len();
        let mut cond = vec![Bool::FALSE; n];
        let mut changed_at = vec![0u32; n];
        let mut done_at = vec![0u32; n];
        let mut stamp = 1u32;
        if let Some(&entry) = self.order.first() {
            cond[entry] = Bool::TRUE;
            changed_at[entry] = stamp;
        }
        let mut forget_cache: Map<(Bool, usize), Bool> = Map::default();
        let mut forget_memo: Map<Bool, Bool> = Map::default();
        for _ in 0..MAX_ROUNDS {
            let mut changed = false;
            for i in 1..self.order.len() {
                let s = self.order[i];
                let d = done_at[s];
                if d != 0 && self.incoming[s].iter().all(|&(q, _)| changed_at[q] < d) {
                    continue;
                }
                let mut c = Bool::FALSE;
                for k in 0..self.incoming[s].len() {
                    let (q, taken) = self.incoming[s][k];
                    let mut e = self.edge(cond[q], q, taken);
                    if i <= self.index[q] {
                        e = *forget_cache.entry((e, i)).or_insert_with(|| {
                            forget_memo.clear();
                            self.b.forget(e, i, &mut forget_memo)
                        });
                    }
                    c = self.b.or(c, e);
                }
                stamp = stamp.wrapping_add(1);
                done_at[s] = stamp;
                if c != cond[s] {
                    cond[s] = c;
                    changed = true;
                    stamp = stamp.wrapping_add(1);
                    changed_at[s] = stamp;
                }
            }
            if self.b.overflow {
                return Err(TOO_LARGE);
            }
            if !changed {
                return Ok(cond);
            }
        }
        Err(ShaderError::Isa {
            offset: 0,
            reason: "lane conditions do not settle",
        })
    }
}

const TOO_LARGE: ShaderError = ShaderError::Isa {
    offset: 0,
    reason: "lane conditions too large",
};

fn check_reducible(p: &Program, order: &[usize], index: &[usize]) -> Result<(), ShaderError> {
    match crate::ir::irreducible_edge(&p.blocks, order, index) {
        Some((from, _)) => Err(ShaderError::Unsupported {
            offset: p.blocks[from].offset,
            what: "irreducible control flow",
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    struct Reference {
        nodes: Vec<(u32, u32, u32)>,
        unique: HashMap<(u32, u32, u32), u32>,
        memo: HashMap<(u32, u32, u32), u32>,
    }

    impl Reference {
        fn new() -> Self {
            Reference {
                nodes: vec![(TERMINAL, 0, 0), (TERMINAL, 1, 1)],
                unique: HashMap::new(),
                memo: HashMap::new(),
            }
        }

        fn mk(&mut self, v: u32, lo: u32, hi: u32) -> u32 {
            if lo == hi {
                return lo;
            }
            if let Some(&b) = self.unique.get(&(v, lo, hi)) {
                return b;
            }
            let b = self.nodes.len() as u32;
            self.nodes.push((v, lo, hi));
            self.unique.insert((v, lo, hi), b);
            b
        }

        fn ite(&mut self, f: u32, g: u32, h: u32) -> u32 {
            if f == 1 || g == h {
                return g;
            }
            if f == 0 {
                return h;
            }
            if (g, h) == (1, 0) {
                return f;
            }
            if let Some(&r) = self.memo.get(&(f, g, h)) {
                return r;
            }
            let top = |b: u32| self.nodes[b as usize].0;
            let v = top(f).min(top(g)).min(top(h));
            let split = |s: &Self, b: u32| match s.nodes[b as usize] {
                (bv, lo, hi) if bv == v => (lo, hi),
                _ => (b, b),
            };
            let ((f0, f1), (g0, g1), (h0, h1)) = (split(self, f), split(self, g), split(self, h));
            let lo = self.ite(f0, g0, h0);
            let hi = self.ite(f1, g1, h1);
            let r = self.mk(v, lo, hi);
            self.memo.insert((f, g, h), r);
            r
        }
    }

    fn same_as_reference(b: &mut Bools, seed: u64, atoms: u32, steps: usize, wipe: usize) {
        let mut state = seed;
        let mut r = Reference::new();
        let mut pool: Vec<Bool> = vec![Bool::FALSE, Bool::TRUE];
        for a in 0..atoms {
            let x = b.atom(Atom::Lane(Value(a)), a as usize);
            assert_eq!(x.0, r.mk(a, 0, 1));
            pool.push(x);
        }
        for step in 1..=steps {
            let mut pick = || pool[next(&mut state) as usize % pool.len()];
            let (f, g, h) = (pick(), pick(), pick());
            let (got, want) = match next(&mut state) % 4 {
                0 => (b.and(f, g), r.ite(f.0, g.0, 0)),
                1 => (b.or(f, g), r.ite(f.0, 1, g.0)),
                2 => {
                    let ng = r.ite(g.0, 0, 1);
                    (b.xor(f, g), r.ite(f.0, ng, g.0))
                }
                _ => (b.ite(f, g, h), r.ite(f.0, g.0, h.0)),
            };
            assert_eq!(got.0, want, "step {step}");
            pool.push(got);
            if step % wipe == 0 {
                b.memo.fill([u32::MAX; 4]);
            }
            if r.nodes.len() > MAX_NODES / 8 {
                break;
            }
        }
        let nodes: Vec<(u32, u32, u32)> =
            b.nodes.iter().map(|&(v, lo, hi)| (v, lo.0, hi.0)).collect();
        assert_eq!(nodes, r.nodes);
        assert!(!b.overflowed());
    }

    fn unique_holds_every_node(b: &mut Bools) {
        let count = b.nodes.len();
        for n in 2..count {
            let (v, lo, hi) = b.nodes[n];
            assert_eq!(b.mk(v, lo, hi), Bool(n as u32));
        }
        assert_eq!(b.nodes.len(), count, "a node made again");
        let mut held = vec![false; count];
        for &slot in b.unique.iter().filter(|&&s| s != 0) {
            let n = (slot & ((1 << NODE_BITS) - 1)) as usize;
            let (v, lo, hi) = b.nodes[n];
            let want = unique_slot(unique_hash(v, lo, hi), Bool(n as u32));
            assert_eq!(slot, want, "node {n} mistagged");
            let again = std::mem::replace(&mut held[n], true);
            assert!(!again, "node {n} held twice");
        }
        assert!(!held[0] && !held[1], "a constant held");
        assert!(held[2..].iter().all(|&h| h), "a node not held");
        let (used, slots) = (count - 2, b.unique.len());
        assert!(2 * used <= slots, "{used} nodes in {slots} slots");
    }

    #[test]
    fn nodes_are_numbered_as_with_maps() {
        let mut b = Bools::new();
        same_as_reference(&mut b, 0x9E37_79B9_7F4A_7C15, 12, 20_000, usize::MAX);
        assert!(b.nodes.len() > 16 * UNIQUE_MIN, "{} nodes", b.nodes.len());
        assert!(b.memo.len() > MEMO_MIN);
        unique_holds_every_node(&mut b);
    }

    #[test]
    fn a_memo_that_forgets_makes_no_other_node() {
        let mut b = Bools::new();
        same_as_reference(&mut b, 0xD1B5_4A32_D192_ED03, 10, 5_000, 7);
        unique_holds_every_node(&mut b);
    }

    #[test]
    fn cleared_is_new() {
        let mut b = Bools::new();
        same_as_reference(&mut b, 0xA076_1D64_78BD_642F, 12, 10_000, usize::MAX);
        b.clear();
        assert_eq!(b.nodes.len(), 2);
        assert!(b.unique.iter().all(|&s| s == 0) && b.memo.iter().all(|e| e[0] == u32::MAX));
        same_as_reference(&mut b, 0xE703_7ED1_A0B4_28DB, 9, 4_000, usize::MAX);
        unique_holds_every_node(&mut b);
        let mut fresh = Bools::new();
        same_as_reference(&mut fresh, 0xE703_7ED1_A0B4_28DB, 9, 4_000, usize::MAX);
        assert_eq!(b.nodes, fresh.nodes);
    }

    #[test]
    fn same_nodes_keeps_the_numbering() {
        let mut b = Bools::new();
        same_as_reference(&mut b, 0x8EBC_6AF0_9C88_C6E3, 8, 3_000, usize::MAX);
        let mut c = b.same_nodes();
        unique_holds_every_node(&mut c);
        let n = b.nodes.len() as u32;
        let (x, y) = (Bool(n - 1), Bool(n - 2));
        assert_eq!(b.xor(x, y), c.xor(x, y));
        assert_eq!(b.nodes, c.nodes);
    }

    #[test]
    fn clone_keeps_the_numbering_and_drops_only_the_memo() {
        let mut a = Bools::new();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut pool = vec![Bool::FALSE, Bool::TRUE];
        for i in 0..10u32 {
            pool.push(a.atom(Atom::Uniform(Value(i)), i as usize));
        }
        for _ in 0..200 {
            let pick = |s: &mut u64, pool: &[Bool]| pool[next(s) as usize % pool.len()];
            let (x, y, z) = (pick(&mut state, &pool), pick(&mut state, &pool), pick(&mut state, &pool));
            let r = match next(&mut state) % 4 {
                0 => a.and(x, y),
                1 => a.or(x, y),
                2 => a.not(x),
                _ => a.ite(x, y, z),
            };
            pool.push(r);
        }
        assert!(a.memo.iter().any(|e| e[0] != u32::MAX), "the original's memo has entries");
        let mut b = a.clone();
        assert!(b.memo.iter().all(|e| e[0] == u32::MAX), "the copy starts with no memo");
        assert_eq!(b.nodes, a.nodes);
        assert_eq!(b.unique, a.unique);
        for _ in 0..400 {
            let pick = |s: &mut u64, pool: &[Bool]| pool[next(s) as usize % pool.len()];
            let (x, y, z) = (pick(&mut state, &pool), pick(&mut state, &pool), pick(&mut state, &pool));
            let (ra, rb) = match next(&mut state) % 4 {
                0 => (a.and(x, y), b.and(x, y)),
                1 => (a.or(x, y), b.or(x, y)),
                2 => (a.not(x), b.not(x)),
                _ => (a.ite(x, y, z), b.ite(x, y, z)),
            };
            assert_eq!(ra, rb, "same operation, same node");
            pool.push(ra);
        }
        assert_eq!(b.nodes, a.nodes);
        assert_eq!(b.unique, a.unique);
        assert!(!a.overflowed() && !b.overflowed());
    }

    #[test]
    fn implies_and_disjoint_match_bdd_operations() {
        let mut b = Bools::new();
        let mut state = 0x517C_C1B7_2722_0A95u64;
        let mut pool = vec![Bool::FALSE, Bool::TRUE];
        for i in 0..8u32 {
            pool.push(b.atom(Atom::Uniform(Value(i)), i as usize));
        }
        for _ in 0..120 {
            let pick = |s: &mut u64, pool: &[Bool]| pool[next(s) as usize % pool.len()];
            let (x, y) = (pick(&mut state, &pool), pick(&mut state, &pool));
            let r = match next(&mut state) % 4 {
                0 => b.and(x, y),
                1 => b.or(x, y),
                2 => b.not(x),
                _ => b.xor(x, y),
            };
            pool.push(r);
        }
        let sample = &pool[..pool.len().min(60)];
        let mut seen: Set<(Bool, Bool)> = Set::default();
        let nodes_before = b.nodes.len();
        let mut imp_results = Vec::new();
        let mut disj_results = Vec::new();
        for &a in sample {
            for &c in sample {
                imp_results.push((a, c, b.implies_with(a, c, &mut seen)));
                disj_results.push((a, c, b.disjoint_with(a, c, &mut seen)));
            }
        }
        assert_eq!(
            b.nodes.len(),
            nodes_before,
            "implies/disjoint must not allocate BDD nodes"
        );
        for (a, c, got) in imp_results {
            let nc = b.not(c);
            let want = b.and(a, nc) == Bool::FALSE;
            assert_eq!(got, want, "implies({a:?}, {c:?})");
        }
        for (a, c, got) in disj_results {
            let want = b.and(a, c) == Bool::FALSE;
            assert_eq!(got, want, "disjoint({a:?}, {c:?})");
        }
    }

    #[test]
    fn given_matches_naive_implies_restrict() {
        let mut b = Bools::new();
        let mut state = 0x94D0_49BB_1331_11EBu64;
        let mut pool = vec![Bool::FALSE, Bool::TRUE];
        for i in 0..7u32 {
            pool.push(b.atom(Atom::Uniform(Value(i)), i as usize));
        }
        for _ in 0..100 {
            let pick = |s: &mut u64, pool: &[Bool]| pool[next(s) as usize % pool.len()];
            let (x, y) = (pick(&mut state, &pool), pick(&mut state, &pool));
            let r = match next(&mut state) % 4 {
                0 => b.and(x, y),
                1 => b.or(x, y),
                2 => b.not(x),
                _ => b.xor(x, y),
            };
            pool.push(r);
        }
        let sample = &pool[..pool.len().min(50)];
        for &known in sample {
            let forced = b.forced_vars(known);
            for &f in sample {
                let got = b.given_with(f, forced.as_deref());
                let mut want = f;
                let mut memo: Map<Bool, Bool> = Map::default();
                for v in b.vars(f) {
                    let x = b.mk(v, Bool::FALSE, Bool::TRUE);
                    let nx = b.not(x);
                    if b.and(known, nx) == Bool::FALSE {
                        memo.clear();
                        want = b.restrict(want, v, true, &mut memo);
                    } else if b.and(known, x) == Bool::FALSE {
                        memo.clear();
                        want = b.restrict(want, v, false, &mut memo);
                    }
                }
                assert_eq!(got, want, "given({f:?}, {known:?})");
                assert_eq!(b.given(f, known), want, "given wrapper({f:?}, {known:?})");
            }
        }
    }

    #[test]
    fn fx_words_hashes_a_boxed_condition_set_as_its_slice() {
        use std::hash::BuildHasher;
        let words = BuildHasherDefault::<FxWords>::default();
        let work: Vec<u32> = (0..9).map(|n| 0x9E37_79B9u32.wrapping_mul(n + 1)).collect();
        let mut set: HashSet<Box<[u32]>, BuildHasherDefault<FxWords>> = HashSet::default();
        for len in 0..=6 {
            let cut = &work[3..3 + len];
            let boxed: Box<[u32]> = cut.into();
            assert_eq!(words.hash_one(&boxed), words.hash_one(cut), "length {len}");
            assert!(!set.contains(cut), "length {len}");
            set.insert(boxed);
            assert!(set.contains(cut), "length {len}");
        }
        assert_eq!(set.len(), 7);
        for len in 0..=6 {
            let padded: Vec<u32> = work[3..3 + len].iter().copied().chain([0]).collect();
            assert!(!set.contains(&padded[..]), "length {len} and a zero");
        }
    }

    #[test]
    fn meets_keeps_short_and_long_condition_sets_apart() {
        let codes = [4u32, 6, 9, 11, 13, 15, 17];
        let mut seen = Meets::default();
        let mut reference: std::collections::BTreeSet<Vec<u32>> = Default::default();
        for len in 1..=7 {
            let set: Vec<u32> = codes[..len].to_vec();
            assert!(!seen.contains(&set), "len {len} before insert");
            seen.insert(&set);
            assert!(seen.contains(&set), "len {len} after insert");
            reference.insert(set);
        }
        let other: Vec<u32> = vec![4, 6, 13];
        assert!(!seen.contains(&other));
        seen.insert(&other);
        assert!(seen.contains(&other));
        reference.insert(other);
        assert_eq!(seen.short.len() + seen.long.len(), reference.len());
    }

    #[test]
    fn meet_matches_a_truth_table_with_its_cache() {
        let mut b = Bools::new();
        let mut state = 0x243F_6A88_85A3_08D3u64;
        let mut pool = vec![Bool::FALSE, Bool::TRUE];
        for i in 0..5u32 {
            pool.push(b.atom(Atom::Uniform(Value(i)), i as usize));
        }
        for _ in 0..40 {
            let pick = |s: &mut u64, pool: &[Bool]| pool[next(s) as usize % pool.len()];
            let (x, y) = (pick(&mut state, &pool), pick(&mut state, &pool));
            let r = match next(&mut state) % 4 {
                0 => b.and(x, y),
                1 => b.or(x, y),
                2 => b.not(x),
                _ => b.xor(x, y),
            };
            pool.push(r);
        }
        let eval = |mut node: Bool, assignment: u32| -> bool {
            loop {
                if node == Bool::TRUE {
                    return true;
                }
                if node == Bool::FALSE {
                    return false;
                }
                let (v, lo, hi) = b.nodes[node.0 as usize];
                node = if assignment >> v & 1 != 0 { hi } else { lo };
            }
        };
        let sample = &pool[..pool.len().min(40)];
        let mut seen = Meets::default();
        for _ in 0..300 {
            let pick = |s: &mut u64| sample[next(s) as usize % sample.len()];
            let count = (next(&mut state) % 7) as usize + 1;
            let conditions: Vec<(Bool, bool)> =
                (0..count).map(|_| (pick(&mut state), next(&mut state) % 2 == 0)).collect();
            let want = (0..32u32).any(|assignment| {
                conditions.iter().all(|&(node, holds)| eval(node, assignment) == holds)
            });
            assert_eq!(b.meet_seen(&conditions, &mut seen), want, "{conditions:?}");
            assert_eq!(b.meet(&conditions), want, "{conditions:?}");
        }
    }

    #[test]
    fn without_live_quads_restores_its_thread_local_flag_after_unwind() {
        assert!(LIVE_QUADS.get());
        assert!(!without_live_quads(|| LIVE_QUADS.get()));
        assert!(LIVE_QUADS.get());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            without_live_quads(|| panic!("without live quads"));
        }));
        assert!(result.is_err());
        assert!(LIVE_QUADS.get());
    }
}
