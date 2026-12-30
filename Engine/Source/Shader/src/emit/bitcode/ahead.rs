use super::*;
use std::collections::{HashMap, HashSet};

type Rows = Vec<V>;

const MOST: usize = 4;

struct Side {
    parent: usize,
    stop: usize,
    entry: usize,
    out: usize,
    takes: Rows,
    values: HashMap<u32, Rows>,
    exits: Vec<(usize, HashMap<u32, Rows>)>,
}

struct Fork {
    join: usize,
    side: Option<usize>,
    other: Option<usize>,
}

struct Plan {
    order: Vec<usize>,
    varies: HashSet<u32>,
    lanes: HashSet<u32>,
    forks: HashMap<usize, Fork>,
    side_of: Vec<Option<usize>>,
    parents: Vec<usize>,
    stops: Vec<usize>,
}

struct Work {
    passes: usize,
    plan: Plan,
    sides: Vec<Side>,
    phis: Vec<Vec<u32>>,
    incoming: HashMap<u32, Vec<(V, usize)>>,
    edges: Vec<Vec<(usize, HashMap<u32, Rows>)>>,
    made: Vec<(usize, u32, Option<Rows>)>,
}

impl Module {
    pub(crate) fn mesh_reads_ahead(&mut self, passes: u32, i32t: Ty) -> bool {
        if !(2..=4).contains(&passes) || self.blocks.is_empty() {
            return false;
        }
        let whole = self.blocks.clone();
        let reached = self.reached();
        let effects = self.effects();
        let mut again: HashMap<u32, u32> = HashMap::new();
        let mut reads = Vec::new();
        for b in (0..whole.len()).filter(|&b| reached[b]) {
            for &i in whole[b].phis.iter().chain(&whole[b].body) {
                if self.class(&effects, i) != opt::Effect::Writes {
                    again.insert(i, self.insts.len() as u32);
                    let inst = self.insts[i as usize].clone();
                    self.insts.push(inst);
                }
                if let Op::Extract(V::Inst(from), _) = self.insts[i as usize].op
                    && let Op::Call(_, a) = &self.insts[from as usize].op
                    && matches!(self.int_value(a[0]), Some(68 | 139))
                {
                    reads.push(i);
                }
            }
        }
        let new = |v: V| match v {
            V::Inst(i) => again.get(&i).map_or(v, |&n| V::Inst(n)),
            _ => v,
        };
        for &n in again.values() {
            map_operands(&mut self.insts[n as usize].op, |v| *v = new(*v));
        }
        let blocks = whole.iter().enumerate().map(|(b, old)| {
            if !reached[b] {
                return Block { term: Some(Term::Ret), ..Block::default() };
            }
            let of = |all: &[u32]| all.iter().filter_map(|i| again.get(i).copied()).collect();
            let term = old.term.map(|t| match t {
                Term::CondBr(c, t, f) => Term::CondBr(new(c), t, f),
                t => t,
            });
            Block { phis: of(&old.phis), body: of(&old.body), term }
        });
        self.blocks = blocks.collect();
        let reads: Vec<(u32, u32)> = reads.into_iter().map(|i| (i, again[&i])).collect();
        let ahead = self.reads_beside(passes, i32t, &reads);
        let ahead_blocks = std::mem::replace(&mut self.blocks, whole);
        let Some((end, rows)) = ahead else { return false };
        let header = self.blocks.len() + 1;
        if !self.fold_mesh_wave32(passes, i32t) {
            return false;
        }
        let [iter] = self.blocks[header].phis[..] else { return true };
        let Op::Phi(ways) = &self.insts[iter as usize].op else { return true };
        let Some(before) = ways.first().map(|x| x.1).filter(|&b| matches!(self.blocks[b].term, Some(Term::Br(t)) if t == header)) else { return true };
        let mut inside = vec![header];
        let mut next = 0;
        while let Some(&b) = inside.get(next) {
            for &s in self.successors(b).iter() {
                if !inside.contains(&s) {
                    inside.push(s);
                }
            }
            next += 1;
        }
        if inside.contains(&before) {
            return true;
        }
        let by = self.blocks.len();
        for mut block in ahead_blocks {
            for &p in &block.phis {
                if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                    inc.iter_mut().for_each(|x| x.1 += by);
                }
            }
            block.term = block.term.map(|t| match t {
                Term::Br(t) => Term::Br(t + by),
                Term::CondBr(c, t, f) => Term::CondBr(c, t + by, f + by),
                t => t,
            });
            self.blocks.push(block);
        }
        self.blocks[by + end].term = Some(Term::Br(header));
        self.blocks[before].term = Some(Term::Br(by));
        if let Op::Phi(inc) = &mut self.insts[iter as usize].op {
            inc.iter_mut().filter(|x| x.1 == before).for_each(|x| x.1 = by + end);
        }
        let mut is = Vec::new();
        for k in 1..passes {
            let k = self.i32(k);
            is.push(self.cmp(header, pred::EQ, V::Inst(iter), k));
        }
        let mut taken: HashMap<u32, V> = HashMap::new();
        for (i, rows) in rows {
            let mut v = rows[0];
            if rows.iter().any(|&x| x != v) {
                for (&k, &x) in is.iter().zip(&rows[1..]) {
                    v = self.select(header, k, x, v);
                }
            }
            taken.insert(i, v);
        }
        for b in inside {
            for i in self.blocks[b].phis.iter().chain(&self.blocks[b].body).copied().collect::<Vec<_>>() {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    if let V::Inst(x) = *v
                        && let Some(&t) = taken.get(&x)
                    {
                        *v = t;
                    }
                });
            }
        }
        let effects = self.effects();
        self.drop_dead_insts(&effects);
        true
    }

    fn reads_beside(&mut self, passes: u32, i32t: Ty, reads: &[(u32, u32)]) -> Option<(usize, Vec<(u32, Rows)>)> {
        let plan = self.side_plan()?;
        let mut ends = plan.order.iter().copied().filter(|&b| matches!(self.blocks[b].term, Some(Term::Ret)));
        let (end, None) = (ends.next()?, ends.next()) else { return None };
        let at = |b: usize| plan.order.iter().position(|&x| x == b);
        if plan.order.iter().any(|&b| self.successors(b).iter().any(|&s| at(s) <= at(b))) {
            return None;
        }
        let reads = self.worth_reading(&plan, reads);
        if !reads.iter().any(|r| plan.varies.contains(&r.1)) {
            return None;
        }
        let phis: Vec<Vec<u32>> = self.blocks.iter().map(|b| b.phis.clone()).collect();
        let mut incoming = HashMap::new();
        for &i in phis.iter().flatten() {
            if let Op::Phi(inc) = &self.insts[i as usize].op {
                incoming.insert(i, inc.clone());
            }
        }
        let sides = plan.parents.iter().zip(&plan.stops).map(|(&parent, &stop)| Side {
            parent,
            stop,
            entry: 0,
            out: 0,
            takes: Vec::new(),
            values: HashMap::new(),
            exits: Vec::new(),
        });
        let sides = sides.collect();
        let n = self.blocks.len();
        let mut w = Work { passes: passes as usize, plan, sides, phis, incoming, edges: vec![Vec::new(); n], made: Vec::new() };
        let body = std::mem::take(&mut self.blocks[0].body);
        let fty = self.func_ty(i32t, vec![i32t]);
        self.ptr(fty);
        let f = self.function("dx.op.flattenedThreadIdInGroup.i32", fty, Some(Attr::ReadNone), false);
        let op = self.i32(96);
        let lane = self.call(0, f, vec![op]);
        let mut rows = vec![lane];
        for k in 1..passes {
            let by = self.i32(k * 32);
            rows.push(self.bin(0, Bin::Add, lane, by));
        }
        for &t in &w.plan.lanes {
            w.sides[0].values.insert(t, rows.clone());
        }
        let first = std::mem::replace(&mut self.blocks[0].body, body);
        self.side_blocks(&mut w, 0, first);
        for (block, old, new) in std::mem::take(&mut w.made) {
            let into = &w.edges[block];
            match new {
                None => {
                    let inc = into.iter().map(|(from, v)| (v[&old][0], *from)).collect();
                    self.insts[old as usize].op = Op::Phi(inc);
                }
                Some(rows) => {
                    for (k, phi) in rows.into_iter().enumerate() {
                        self.set_phi(phi, into.iter().map(|(from, v)| (v[&old][k], *from)).collect());
                    }
                }
            }
        }
        let mut out = Vec::new();
        let (order, preds, _) = self.analyze();
        for (i, here, b) in reads {
            let side = w.plan.side_of[b].unwrap_or(0);
            let rows = if w.plan.varies.contains(&here) { w.sides[side].values[&here].clone() } else { vec![V::Inst(here); w.passes] };
            let mut done: HashMap<V, V> = HashMap::new();
            let rows = rows.into_iter().map(|v| *done.entry(v).or_insert_with(|| self.carried(v, b, end, &order, &preds)));
            out.push((i, rows.collect::<Rows>()));
        }
        Some((end, out))
    }

    fn worth_reading(&self, plan: &Plan, reads: &[(u32, u32)]) -> Vec<(u32, u32, usize)> {
        let mut unknown: HashSet<u32> = HashSet::new();
        let mut hazy: HashSet<usize> = HashSet::new();
        for (b, fork) in &plan.forks {
            let straight = |s: usize| s == fork.join || Some(s) == fork.other;
            let known = self.successors(*b).iter().filter(|s| straight(**s)).count() + usize::from(fork.side.is_some());
            if known < 2 || fork.side.is_none() {
                hazy.insert(fork.join);
            }
        }
        let mut out: Vec<(u32, u32, usize)> = Vec::new();
        let (mut taken, mut held) = (HashMap::new(), 0);
        for &b in &plan.order {
            let blk = &self.blocks[b];
            for &i in blk.phis.iter().chain(&blk.body) {
                let mut any = plan.side_of[b].is_none() || hazy.contains(&b) && blk.phis.contains(&i);
                for_each_operand(&self.insts[i as usize].op, |v| any |= matches!(v, V::Inst(x) if unknown.contains(&x)));
                if let Some(&(old, _)) = reads.iter().find(|r| r.1 == i && !any)
                    && let Op::Extract(from, _) = self.insts[i as usize].op
                {
                    let all = reads.iter().filter(|r| matches!(self.insts[r.1 as usize].op, Op::Extract(x, _) if x == from)).count();
                    let varies = plan.varies.contains(&i);
                    let take = *taken.entry(from).or_insert_with(|| {
                        let fits = !varies || held + all <= MOST;
                        held += if varies && fits { all } else { 0 };
                        fits
                    });
                    if take {
                        out.push((old, i, b));
                    }
                    any = !take;
                }
                if any {
                    unknown.insert(i);
                }
            }
        }
        out
    }

    fn carried(&mut self, v: V, from: usize, to: usize, order: &[usize], preds: &[Vec<usize>]) -> V {
        let ty = self.type_of(v);
        let none = self.undef(ty);
        let mut at: HashMap<usize, V> = HashMap::new();
        for &b in order {
            let here = if b == from {
                v
            } else {
                let came: Vec<_> = preds[b].iter().map(|&p| (at[&p], p)).collect();
                match came.first() {
                    None => none,
                    Some(&(one, _)) if came.iter().all(|x| x.0 == one) => one,
                    _ => {
                        let phi = self.phi(b, ty);
                        self.set_phi(phi, came);
                        phi
                    }
                }
            };
            at.insert(b, here);
        }
        at[&to]
    }

    fn side_plan(&self) -> Option<Plan> {
        if self.blocks.is_empty() || !self.blocks[0].phis.is_empty() || self.globals.iter().any(|g| g.init.is_none() || g.mutable) {
            return None;
        }
        let (order, preds, _) = self.analyze();
        if !preds[0].is_empty() {
            return None;
        }
        let effects = self.effects();
        let mut lanes = HashSet::new();
        for &b in &order {
            for &i in &self.blocks[b].body {
                let (f, args) = match &self.insts[i as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return None,
                    Op::Call(f, args) => (f, args),
                    _ => continue,
                };
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                let code = args.first().and_then(|&a| self.int_value(a));
                match code {
                    Some(96) => _ = lanes.insert(i),
                    Some(95) if args.get(1).and_then(|&a| self.int_value(a)) == Some(0) => _ = lanes.insert(i),
                    Some(93 | 95 | 80) => return None,
                    Some(118) => {}
                    _ if short.starts_with("quad") || short.starts_with("wave") => return None,
                    _ if self.class(&effects, i) == opt::Effect::Writes => return None,
                    _ => {}
                }
            }
        }
        if lanes.is_empty() {
            return None;
        }
        let ends = self.ends(&order)?;
        let mut varies = lanes.clone();
        let mut joins: HashSet<usize> = HashSet::new();
        let hangs = |varies: &HashSet<u32>, v: V| matches!(v, V::Inst(i) if varies.contains(&i));
        loop {
            let before = (varies.len(), joins.len());
            for &b in &order {
                let blk = &self.blocks[b];
                for &i in blk.phis.iter().chain(&blk.body) {
                    let mut any = blk.phis.contains(&i) && joins.contains(&b);
                    for_each_operand(&self.insts[i as usize].op, |v| any |= hangs(&varies, v));
                    if any {
                        varies.insert(i);
                    }
                }
                if let Some(Term::CondBr(c, ..)) = blk.term
                    && hangs(&varies, c)
                {
                    joins.insert(ends[b]?);
                }
            }
            if before == (varies.len(), joins.len()) {
                break;
            }
        }
        let mut plan = Plan { order, varies, lanes, forks: HashMap::new(), side_of: vec![Some(0); self.blocks.len()], parents: vec![0], stops: vec![usize::MAX] };
        for b in plan.order.clone() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else { continue };
            if t == f {
                return None;
            }
            let (true, Some(outer)) = (hangs(&plan.varies, c), plan.side_of[b]) else { continue };
            let join = ends[b]?;
            let mut fork = Fork { join, side: None, other: None };
            for (n, start) in [t, f].into_iter().enumerate() {
                if start == join {
                    continue;
                }
                let mut inside = HashSet::from([start]);
                let mut stack = vec![start];
                while let Some(x) = stack.pop() {
                    for &s in self.successors(x).iter() {
                        if s != join && inside.insert(s) {
                            stack.push(s);
                        }
                    }
                }
                let alone = |x: usize| if x == start { preds[x] == [b] } else { preds[x].iter().all(|p| inside.contains(p)) };
                if inside.contains(&b) || !inside.iter().all(|&x| alone(x)) {
                    return None;
                }
                let mut into = None;
                if n == 0 && self.below(c, &plan) {
                    into = Some(plan.parents.len());
                    fork.side = into;
                    plan.parents.push(outer);
                    plan.stops.push(join);
                }
                if inside.len() == 1 && self.blocks[start].body.is_empty() && self.blocks[start].phis.is_empty() {
                    fork.other = fork.other.or((into.is_none()).then_some(start));
                }
                for x in inside {
                    plan.side_of[x] = into;
                }
            }
            plan.forks.insert(b, fork);
        }
        let mut made_in = HashMap::new();
        for &b in &plan.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                made_in.insert(i, plan.side_of[b]);
            }
        }
        let plain = |i: u32| matches!(self.types[self.insts[i as usize].ty.0 as usize], TypeDef::Int(_) | TypeDef::Float);
        let fits = |v: V, side: usize| match v {
            V::Inst(i) if plan.varies.contains(&i) => made_in[&i] == Some(side) || plain(i),
            _ => true,
        };
        for &b in &plan.order {
            let Some(side) = plan.side_of[b] else { continue };
            let blk = &self.blocks[b];
            for &i in &blk.body {
                let op = &self.insts[i as usize].op;
                if let Op::Call(_, a) = op
                    && side != 0
                    && a.first().and_then(|&a| self.int_value(a)) == Some(118)
                    && plan.varies.contains(&i)
                {
                    return None;
                }
                let mut ok = true;
                for_each_operand(op, |v| ok &= fits(v, side));
                if !ok {
                    return None;
                }
            }
            for &i in &blk.phis {
                let Op::Phi(inc) = &self.insts[i as usize].op else { return None };
                if plan.varies.contains(&i) && !plain(i) {
                    return None;
                }
                if preds[b].iter().any(|p| inc.iter().filter(|x| x.1 == *p).count() != 1) {
                    return None;
                }
            }
        }
        Some(plan)
    }

    fn ends(&self, order: &[usize]) -> Option<Vec<Option<usize>>> {
        let n = self.blocks.len();
        let mut after: Vec<Option<HashSet<usize>>> = vec![None; n];
        loop {
            let mut changed = false;
            for &b in order.iter().rev() {
                let mut all: Option<HashSet<usize>> = None;
                let next = self.successors(b);
                for s in next.iter() {
                    if let Some(x) = &after[*s] {
                        all = Some(match all {
                            None => x.clone(),
                            Some(a) => a.intersection(x).copied().collect(),
                        });
                    }
                }
                if all.is_none() && !next.is_empty() {
                    continue;
                }
                let mut all = all.unwrap_or_default();
                all.insert(b);
                if after[b].as_ref() != Some(&all) {
                    after[b] = Some(all);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut out = vec![None; n];
        for &b in order {
            let mine = after[b].as_ref()?;
            out[b] = mine.iter().copied().filter(|&x| x != b).max_by_key(|&x| after[x].as_ref().map_or(0, HashSet::len));
        }
        Some(out)
    }

    fn of_lane(&self, v: V, lane: u32, lanes: &HashSet<u32>, depth: u32) -> Option<u32> {
        if let Some(c) = self.int_value(v) {
            return Some(c as u32);
        }
        let V::Inst(i) = v else { return None };
        if lanes.contains(&i) {
            return Some(lane);
        }
        if depth > 12 {
            return None;
        }
        let of = |v: V| self.of_lane(v, lane, lanes, depth + 1);
        let whole = |v: V| matches!(self.types[self.type_of(v).0 as usize], TypeDef::Int(32));
        Some(match self.insts[i as usize].op {
            Op::Call(_, ref a) => match (self.int_value(a[0]), &a[1..]) {
                (Some(40), &[x, y]) => of(x)?.min(of(y)?),
                (Some(39), &[x, y]) => of(x)?.max(of(y)?),
                (Some(52), &[bits, first, x]) => {
                    let (bits, first, x) = (of(bits)? & 31, of(first)? & 31, of(x)?);
                    (x >> first) & ((1 << bits) - 1)
                }
                _ => return None,
            },
            Op::Bin(op, a, b) if whole(a) => {
                let (a, b) = (of(a)?, of(b)?);
                match op {
                    Bin::Add => a.wrapping_add(b),
                    Bin::Sub => a.wrapping_sub(b),
                    Bin::Mul => a.wrapping_mul(b),
                    Bin::And => a & b,
                    Bin::Or => a | b,
                    Bin::Xor => a ^ b,
                    Bin::Shl if b < 32 => a << b,
                    Bin::LShr if b < 32 => a >> b,
                    _ => return None,
                }
            }
            Op::Cmp(p, a, b) if whole(a) => {
                let (a, b) = (of(a)?, of(b)?);
                let (s, t) = (a as i32, b as i32);
                u32::from(match p {
                    pred::EQ => a == b,
                    pred::NE => a != b,
                    pred::IUGT => a > b,
                    pred::IUGE => a >= b,
                    pred::IULT => a < b,
                    pred::IULE => a <= b,
                    pred::SGT => s > t,
                    pred::SGE => s >= t,
                    pred::SLT => s < t,
                    pred::SLE => s <= t,
                    _ => return None,
                })
            }
            Op::Select(c, a, b) => {
                if of(c)? & 1 != 0 {
                    of(a)?
                } else {
                    of(b)?
                }
            }
            _ => return None,
        })
    }

    fn below(&self, c: V, plan: &Plan) -> bool {
        let V::Inst(i) = c else { return false };
        let (lane, all) = match self.insts[i as usize].op {
            Op::Cmp(pred::IUGT, n, lane) | Op::Cmp(pred::IULT, lane, n) => (lane, n),
            _ => return false,
        };
        !matches!(all, V::Inst(n) if plan.varies.contains(&n)) && (0..128).all(|l| self.of_lane(lane, l, &plan.lanes, 0) == Some(l))
    }

    fn rows(&mut self, w: &mut Work, side: usize, v: V) -> Rows {
        let V::Inst(i) = v else { return vec![v; w.passes] };
        if !w.plan.varies.contains(&i) {
            return vec![v; w.passes];
        }
        if let Some(r) = w.sides[side].values.get(&i) {
            return r.clone();
        }
        let outside = self.rows(w, w.sides[side].parent, v);
        let (at, takes) = (w.sides[side].entry, w.sides[side].takes.clone());
        let mut rows = vec![outside[0]];
        for k in 1..w.passes {
            rows.push(self.select(at, takes[k], outside[k], outside[0]));
        }
        w.sides[side].values.insert(i, rows.clone());
        rows
    }

    fn handed(&mut self, w: &mut Work, side: usize, from: usize, to: usize) -> HashMap<u32, Rows> {
        let mut out = HashMap::new();
        for p in w.phis[to].clone() {
            let v = w.incoming[&p].iter().find(|x| x.1 == from).map(|x| x.0);
            let v = v.expect("a value from every way in");
            out.insert(p, self.rows(w, side, v));
        }
        out
    }

    fn goes(w: &mut Work, side: usize, from: usize, to: usize, handed: HashMap<u32, Rows>) -> usize {
        if side != 0 && to == w.sides[side].stop {
            w.sides[side].exits.push((from, handed));
            w.sides[side].out
        } else {
            w.edges[to].push((from, handed));
            to
        }
    }

    fn side_blocks(&mut self, w: &mut Work, side: usize, mut ahead: Vec<u32>) {
        for b in w.plan.order.clone() {
            if w.plan.side_of[b] != Some(side) {
                continue;
            }
            for p in w.phis[b].clone() {
                let new = w.plan.varies.contains(&p).then(|| {
                    let ty = self.insts[p as usize].ty;
                    let all: Rows = (0..w.passes).map(|_| self.phi(b, ty)).collect();
                    self.blocks[b].phis.retain(|&x| x != p);
                    w.sides[side].values.insert(p, all.clone());
                    all
                });
                w.made.push((b, p, new));
            }
            let body = std::mem::replace(&mut self.blocks[b].body, std::mem::take(&mut ahead));
            for i in body {
                if w.plan.lanes.contains(&i) {
                    continue;
                }
                if !w.plan.varies.contains(&i) {
                    self.blocks[b].body.push(i);
                    continue;
                }
                let Inst { ty, op } = self.insts[i as usize].clone();
                let mut of: HashMap<V, Rows> = HashMap::new();
                let mut used = Vec::new();
                for_each_operand(&op, |v| used.push(v));
                for v in used {
                    let rows = self.rows(w, side, v);
                    of.insert(v, rows);
                }
                let copies = (0..w.passes).map(|k| {
                    let mut op = op.clone();
                    map_operands(&mut op, |v| *v = of[v][k]);
                    self.push(b, ty, op)
                });
                let copies = copies.collect();
                w.sides[side].values.insert(i, copies);
            }
            match self.blocks[b].term {
                Some(Term::Br(to)) => {
                    let handed = self.handed(w, side, b, to);
                    self.blocks[b].term = Some(Term::Br(Self::goes(w, side, b, to, handed)));
                }
                Some(Term::CondBr(c, t, f)) if !w.plan.forks.contains_key(&b) => {
                    let [t, f] = [t, f].map(|to| {
                        let handed = self.handed(w, side, b, to);
                        Self::goes(w, side, b, to, handed)
                    });
                    self.blocks[b].term = Some(Term::CondBr(c, t, f));
                }
                Some(Term::CondBr(c, start, _)) => self.fork(w, side, b, c, start),
                _ => {}
            }
        }
    }

    fn fork(&mut self, w: &mut Work, side: usize, b: usize, c: V, start: usize) {
        let Fork { join, side: inner, other } = w.plan.forks.remove(&b).expect("a branch that hangs on the lane");
        let direct = w.phis[join].first().is_none_or(|p| w.incoming[p].iter().any(|x| x.1 == b));
        let from = if direct { Some(b) } else { other };
        let mut handed = match from {
            Some(from) if inner.is_some() => self.handed(w, side, from, join),
            _ => {
                let none = w.phis[join].clone().into_iter().map(|p| {
                    let ty = self.insts[p as usize].ty;
                    (p, vec![self.undef(ty); w.passes])
                });
                none.collect()
            }
        };
        let mut at = b;
        if let Some(inner) = inner {
            let takes = self.rows(w, side, c);
            let (entry, out) = (self.new_block(), self.new_block());
            self.blocks[b].term = Some(Term::CondBr(takes[0], entry, out));
            let s = &mut w.sides[inner];
            (s.entry, s.out, s.takes) = (entry, out, takes.clone());
            self.blocks[entry].term = Some(Term::Br(start));
            let first = self.handed(w, inner, b, start);
            w.edges[start].push((entry, first));
            self.side_blocks(w, inner, Vec::new());
            let exits = std::mem::take(&mut w.sides[inner].exits);
            for (p, rows) in &mut handed {
                let ty = self.insts[*p as usize].ty;
                let none = self.undef(ty);
                for (k, row) in rows.iter_mut().enumerate() {
                    let phi = self.phi(out, ty);
                    self.set_phi(phi, exits.iter().map(|(from, v)| (v[p][k], *from)).chain([(none, b)]).collect());
                    *row = self.select(out, takes[k], phi, *row);
                }
            }
            at = out;
        }
        let next = Self::goes(w, side, at, join, handed);
        self.blocks[at].term = Some(Term::Br(next));
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::shader::{Mesh, Shader};
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    type Did = (BTreeMap<[u32; 4], u32>, BTreeSet<u32>);

    fn mix(x: u32) -> u32 {
        let x = (x ^ (x >> 15)).wrapping_mul(0x2C1B_3C6D);
        (x ^ (x >> 12)).wrapping_mul(0x297A_2D39) ^ (x >> 7)
    }

    fn run(m: &Module, lane: u32, did: &mut Did) {
        let mut vals: HashMap<u32, Option<u32>> = HashMap::new();
        let (mut from, mut b) = (usize::MAX, 0);
        for step in 0.. {
            assert!(step < 10_000, "a loop without an end");
            let get = |vals: &HashMap<u32, Option<u32>>, v: V| match v {
                V::Inst(i) => vals[&i],
                _ => m.int_value(v).map(|c| c as u32),
            };
            let phis: Vec<_> = m.blocks[b].phis.iter().map(|&p| {
                let Op::Phi(inc) = &m.insts[p as usize].op else { panic!() };
                assert_eq!(inc.iter().filter(|x| x.1 == from).count(), 1, "one value from the block before");
                (p, get(&vals, inc.iter().find(|x| x.1 == from).unwrap().0))
            }).collect();
            vals.extend(phis);
            for &i in &m.blocks[b].body {
                let of = |v: V| get(&vals, v);
                let sure = |v: V| of(v).expect("a value that was made");
                let bit = |v: V| of(v).map(|c| c & 1);
                let is_bit = m.types[m.insts[i as usize].ty.0 as usize] == TypeDef::Int(1);
                let v = match &m.insts[i as usize].op {
                    Op::Select(c, x, y) => if bit(*c).expect("a test that was made") != 0 { of(*x) } else { of(*y) },
                    Op::Bin(op, x, y) => of(*x).zip(of(*y)).map(|(x, y)| match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::Shl => x << (y & 31),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        _ => panic!("{op:?}"),
                    }).map(|v| if is_bit { v & 1 } else { v }),
                    Op::Cmp(p, x, y) => of(*x).zip(of(*y)).map(|(x, y)| u32::from(match *p {
                        pred::EQ => x == y,
                        pred::IUGT => x > y,
                        pred::IULT => x < y,
                        p => panic!("{p}"),
                    })),
                    Op::Extract(x, _) => of(*x),
                    Op::Call(_, a) => match m.int_value(a[0]).unwrap() {
                        96 => Some(lane),
                        40 => of(a[1]).zip(of(a[2])).map(|(x, y)| x.min(y)),
                        139 => {
                            let at = sure(a[2]);
                            did.1.insert(at);
                            Some(mix(at))
                        }
                        168 => None,
                        171 => {
                            did.0.insert([171, sure(a[1]), sure(a[3]), sure(a[5])], sure(a[4]));
                            None
                        }
                        169 => {
                            did.0.insert([169, 0, 0, sure(a[1])], sure(a[2]) ^ (sure(a[3]) << 8) ^ (sure(a[4]) << 16));
                            None
                        }
                        _ => None,
                    },
                    op => panic!("{op:?}"),
                };
                vals.insert(i, v);
            }
            let to = match m.blocks[b].term.unwrap() {
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => if get(&vals, c).expect("a branch on a value that was made") & 1 != 0 { t } else { f },
                Term::Ret => return,
            };
            (from, b) = (b, to);
        }
    }

    struct Made {
        s: Shader,
        seed: u32,
        lane: V,
        from: V,
        ret: Ty,
        read: Vec<V>,
    }

    impl Made {
        fn any(&mut self, n: u32) -> u32 {
            self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.seed >> 13) % n
        }

        fn one(&mut self) -> V {
            let n = self.any(self.read.len() as u32);
            self.read[n as usize]
        }

        fn load(&mut self, b: usize, at: V) -> V {
            let (none, one, four) = (self.s.m.undef(self.s.t.i32), self.s.m.i8(1), self.s.m.i32(4));
            let r = self.s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, self.ret, 139, &[self.from, at, none, one, four]);
            self.s.m.extract(b, r, 0)
        }

        fn store(&mut self, b: usize, id: u32, v: V) {
            let args = [self.s.m.i32(id), self.s.m.i32(0), self.s.m.i8(0), v, self.lane];
            self.s.op(b, "storeVertexOutput.i32", Attr::NoUnwind, self.s.t.void, 171, &args);
        }

        fn part(&mut self, mut b: usize, depth: u32) -> usize {
            for _ in 0..2 + self.any(3) {
                let (x, y) = (self.one(), self.one());
                let op = [Bin::Add, Bin::Mul, Bin::Xor, Bin::And][self.any(4) as usize];
                let v = self.s.m.bin(b, op, x, y);
                let v = if self.any(2) == 0 { self.load(b, v) } else { v };
                self.read.push(v);
            }
            if self.any(3) == 0 {
                let (id, v) = (self.any(3), self.read[self.read.len() - 1]);
                self.store(b, id, v);
            }
            if depth == 0 {
                return b;
            }
            for _ in 0..1 + self.any(2) {
                let x = self.one();
                let k = self.any(140);
                let k = self.s.m.i32(k);
                let test = match self.any(4) {
                    0 => self.s.m.cmp(b, pred::IUGT, k, self.lane),
                    1 => self.s.m.cmp(b, pred::EQ, self.lane, k),
                    2 => {
                        let two = self.s.m.i32(2);
                        let v = self.s.m.bin(b, Bin::And, x, two);
                        self.s.m.cmp(b, pred::EQ, v, two)
                    }
                    _ => {
                        let v = self.load(b, k);
                        self.s.m.cmp(b, pred::IULT, v, self.read[0])
                    }
                };
                let outside = self.read.len();
                let (yes, join) = (self.s.m.new_block(), self.s.m.new_block());
                let end = self.part(yes, depth - 1);
                let made = self.read[self.read.len() - 1];
                self.read.truncate(outside);
                self.s.m.terminate(end, Term::Br(join));
                let (no, other) = if self.any(2) == 0 {
                    let no = self.s.m.new_block();
                    let end = self.part(no, depth - 1);
                    let v = self.read[self.read.len() - 1];
                    self.read.truncate(outside);
                    self.s.m.terminate(end, Term::Br(join));
                    (no, (v, end))
                } else {
                    (join, (x, b))
                };
                self.s.m.terminate(b, Term::CondBr(test, yes, no));
                let phi = self.s.m.phi(join, self.s.t.i32);
                self.s.m.set_phi(phi, vec![(made, end), other]);
                self.read.push(phi);
                b = join;
            }
            b
        }
    }

    fn program(seed: u32, loops: bool, counts: bool) -> Shader {
        let mut s = Shader::new(false);
        s.threads = Some([128, 1, 1]);
        s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
        let (mut b, i32t) = (s.entry, s.t.i32);
        let from = s.root_srv_handle(0);
        let all = s.m.i32(128);
        if !counts {
            s.op(b, "setMeshOutputCounts", Attr::NoUnwind, s.t.void, 168, &[all, all]);
        }
        let lane = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let ret = s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        let mut p = Made { s, seed, lane, from, ret, read: Vec::new() };
        let at = p.s.m.i32(seed);
        let shared = p.load(b, at);
        let done = p.s.m.new_block();
        if counts {
            let most = p.s.m.i32(127);
            let rows = p.s.m.bin(b, Bin::And, shared, most);
            p.s.op(b, "setMeshOutputCounts", Attr::NoUnwind, p.s.t.void, 168, &[rows, rows]);
            let (test, body) = (p.s.m.cmp(b, pred::IULT, lane, rows), p.s.m.new_block());
            p.s.m.terminate(b, Term::CondBr(test, body, done));
            b = body;
        }
        p.read = vec![shared, lane];
        let mut end = p.part(b, 3);
        if loops {
            let outside = p.read.len();
            let (around, behind) = (p.s.m.new_block(), p.s.m.new_block());
            p.s.m.terminate(end, Term::Br(around));
            let (n, v) = (p.s.m.phi(around, i32t), p.s.m.phi(around, i32t));
            let (zero, one, three) = (p.s.m.i32(0), p.s.m.i32(1), p.s.m.i32(3));
            let first = p.one();
            p.read.extend([n, v]);
            let last = p.part(around, 1);
            let made = p.read[p.read.len() - 1];
            p.read.truncate(outside);
            let next = p.s.m.bin(last, Bin::Add, n, one);
            let most = p.s.m.bin(last, Bin::And, lane, three);
            let on = p.s.m.cmp(last, pred::IULT, next, most);
            p.s.m.terminate(last, Term::CondBr(on, around, behind));
            p.s.m.set_phi(n, vec![(zero, end), (next, last)]);
            p.s.m.set_phi(v, vec![(first, end), (made, last)]);
            p.read.push(made);
            end = p.part(behind, 2);
        }
        for id in 0..3 {
            let v = p.read[p.read.len() - 1 - id as usize];
            p.store(end, id + 3, v);
        }
        p.s.m.terminate(end, if counts { Term::Br(done) } else { Term::Ret });
        p.s.m.terminate(done, Term::Ret);
        p.s
    }

    #[test]
    fn with_the_reads_ahead_the_passes_write_and_read_the_same() {
        let (mut branched, mut taken, mut counted) = (0, 0, 0);
        for (seed, loops, counts) in (1..400).flat_map(|seed| [(seed, false, false), (seed, true, false), (seed, false, true), (seed, true, true)]) {
            let mut did = |side: bool| {
                let mut s = program(seed, loops, counts);
                let done = if side { s.m.mesh_reads_ahead(4, s.t.i32) } else { s.m.fold_mesh_wave32(4, s.t.i32) };
                if side && !done {
                    assert!(s.m.fold_mesh_wave32(4, s.t.i32));
                }
                assert!(!(side && done && loops));
                taken += usize::from(side && done && !counts);
                counted += usize::from(side && done && counts);
                let mut did = Did::default();
                for lane in 0..32 {
                    run(&s.m, lane, &mut did);
                }
                (did, s.m.reached().iter().filter(|r| **r).count())
            };
            let ((wrote, read), blocks) = did(false);
            let ((beside, read_beside), _) = did(true);
            assert_eq!(beside, wrote, "program {seed}");
            assert!(read_beside.is_subset(&read), "program {seed}: a read that was not made before");
            assert!(counts || wrote.len() >= 3 * 128);
            branched += usize::from(blocks > 12);
        }
        assert!(branched > 100 && taken > 150 && counted > 150, "{branched} {taken} {counted}");
    }

    #[test]
    fn a_program_whose_lanes_wait_for_each_other_is_left() {
        let mut s = program(3, false, false);
        let entry = s.entry;
        let nine = s.m.i32(9);
        s.op(entry, "barrier", Attr::NoDuplicate, s.t.void, 80, &[nine]);
        let before = s.m.listing();
        assert!(!s.m.mesh_reads_ahead(4, s.t.i32));
        assert_eq!(s.m.listing(), before);
    }
}
