use super::super::{Cast, Module, Op, Term, V, successors};
use super::{Bin, dominates, map_operands, resolve};

#[cfg(test)]
mod tests;

pub(super) struct Uniformity {
    pub uni: Vec<bool>,
    def_block: Vec<usize>,
    comp: Vec<usize>,
    divergent: Vec<bool>,
}

#[derive(Default)]
struct UniformScratch {
    visited: Vec<bool>,
    escapes: Vec<bool>,
    region: Vec<usize>,
    stack: Vec<usize>,
}

impl UniformScratch {
    fn new(n: usize) -> Self {
        Self {
            visited: vec![false; n],
            escapes: vec![false; n],
            region: Vec::new(),
            stack: Vec::new(),
        }
    }

    fn clear_region(&mut self) {
        for &u in &self.region {
            self.visited[u] = false;
            self.escapes[u] = false;
        }
        self.region.clear();
        self.stack.clear();
    }
}

impl Module {
    pub(super) fn integer_intrinsic(&self, name: &str, args: &[V]) -> bool {
        let Some(code) = args.first().and_then(|&v| self.int_value(v)) else { return false };
        matches!((name, code),
            ("dx.op.binary.i32", 37..=40)
            | ("dx.op.unary.i32", 30)
            | ("dx.op.unaryBits.i32", 31)
            | ("dx.op.tertiary.i32", 48 | 49)
        )
    }

    fn cycle_components(&self, reached: &[bool]) -> (Vec<usize>, usize) {
        let n = self.blocks.len();
        let mut index = vec![usize::MAX; n];
        let mut low = vec![0usize; n];
        let mut on_stack = vec![false; n];
        let mut stack = Vec::new();
        let mut comp = vec![usize::MAX; n];
        let mut count = 0;
        let mut next = 0;
        for root in 0..n {
            if !reached[root] || index[root] != usize::MAX {
                continue;
            }
            let mut work = vec![(root, 0usize)];
            index[root] = next;
            low[root] = next;
            next += 1;
            stack.push(root);
            on_stack[root] = true;
            while let Some(&mut (b, ref mut k)) = work.last_mut() {
                let succs = successors(self.blocks[b].term);
                if let Some(&s) = succs.get(*k) {
                    *k += 1;
                    if index[s] == usize::MAX {
                        index[s] = next;
                        low[s] = next;
                        next += 1;
                        stack.push(s);
                        on_stack[s] = true;
                        work.push((s, 0));
                    } else if on_stack[s] {
                        low[b] = low[b].min(index[s]);
                    }
                    continue;
                }
                work.pop();
                if let Some(&(p, _)) = work.last() {
                    low[p] = low[p].min(low[b]);
                }
                if low[b] == index[b] {
                    let mut members = Vec::new();
                    loop {
                        let x = stack.pop().expect("Tarjan stack");
                        on_stack[x] = false;
                        members.push(x);
                        if x == b {
                            break;
                        }
                    }
                    let cyclic = members.len() > 1 || successors(self.blocks[b].term).iter().any(|&s| s == b);
                    if cyclic {
                        for x in members {
                            comp[x] = count;
                        }
                        count += 1;
                    }
                }
            }
        }
        (comp, count)
    }

    pub(super) fn wave_uniform(&self) -> Uniformity {
        let n = self.blocks.len();
        let mut uni = vec![false; self.insts.len()];
        if n == 0 {
            return Uniformity { uni, def_block: Vec::new(), comp: Vec::new(), divergent: Vec::new() };
        }
        let tree = self.dominator_tree();
        let reached: Vec<bool> = (0..n).map(|b| tree.idom[b] != usize::MAX).collect();
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                def_block[i as usize] = b;
                uni[i as usize] = matches!(
                    self.insts[i as usize].op,
                    Op::Bin(..) | Op::Cmp(..) | Op::Cast(..) | Op::Extract(..) | Op::Select(..) | Op::Phi(..) | Op::Call(..)
                );
            }
        }
        let (comp, comps) = self.cycle_components(&reached);
        let mut divergent = vec![false; comps];
        let mut scratch = UniformScratch::new(n);
        loop {
            let mut changed = false;
            for b in 0..n {
                if let Some(Term::CondBr(c, ..)) = self.blocks[b].term
                    && reached[b]
                    && comp[b] != usize::MAX
                    && !divergent[comp[b]]
                    && !self.uniform_at(c, b, &uni, &def_block, &comp, &divergent)
                {
                    divergent[comp[b]] = true;
                    changed = true;
                }
            }
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    if uni[i as usize] && !self.uniform_inst(i, b, &tree, &uni, &def_block, &comp, &divergent, &mut scratch) {
                        uni[i as usize] = false;
                        changed = true;
                    }
                }
            }
            if !changed {
                return Uniformity { uni, def_block, comp, divergent };
            }
        }
    }

    fn uniform_at(&self, v: V, at: usize, uni: &[bool], def_block: &[usize], comp: &[usize], divergent: &[bool]) -> bool {
        match v {
            V::Inst(o) => {
                let d = def_block[o as usize];
                uni[o as usize] && d != usize::MAX && (d == at || comp[d] == usize::MAX || !divergent[comp[d]])
            }
            V::Const(_) => self.int_k(v).is_some(),
            V::Global(_) | V::Func(_) => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn uniform_inst(
        &self,
        i: u32,
        b: usize,
        tree: &super::Tree,
        uni: &[bool],
        def_block: &[usize],
        comp: &[usize],
        divergent: &[bool],
        scratch: &mut UniformScratch,
    ) -> bool {
        let is_u = |v: V| self.uniform_at(v, b, uni, def_block, comp, divergent);
        let inst = &self.insts[i as usize];
        let int = self.int_bits(inst.ty).is_some();
        match &inst.op {
            Op::Bin(op, x, y) => {
                let Some(bits) = self.int_bits(inst.ty) else { return false };
                let defined = match op {
                    Bin::UDiv | Bin::URem => self.int_k(*y).is_some_and(|(_, k)| k != 0),
                    Bin::SDiv => self.int_k(*y).is_some_and(|(w, k)| k != 0 && k != super::mask(w)),
                    Bin::Shl | Bin::LShr | Bin::AShr => self.shift_below(*y, bits),
                    _ => true,
                };
                defined && is_u(*x) && is_u(*y)
            }
            Op::Cmp(_, x, y) => self.int_bits(self.type_of(*x)).is_some() && is_u(*x) && is_u(*y),
            Op::Cast(Cast::Trunc | Cast::ZExt | Cast::SExt, x) => int && is_u(*x),
            Op::Extract(x, lane) => int && *lane < 4 && is_u(*x),
            Op::Select(c, t, f) => int && is_u(*c) && is_u(*t) && is_u(*f),
            Op::Phi(incoming) => {
                int && !incoming.is_empty()
                    && self.uniform_join(b, incoming, tree, uni, def_block, comp, divergent, scratch)
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let arg = |k: usize| args.get(k).is_some_and(|&a| is_u(a));
                match name {
                    "dx.op.groupId.i32" => arg(1),
                    "dx.op.cbufferLoadLegacy.i32" => arg(1) && arg(2),
                    "dx.op.createHandleFromBinding" => arg(2),
                    "dx.op.createHandleFromHeap" | "dx.op.annotateHandle" => arg(1),
                    _ => int && self.integer_intrinsic(name, args) && args.iter().copied().all(is_u),
                }
            }
            _ => false,
        }
    }

    pub(super) fn shift_below(&self, v: V, width: u32) -> bool {
        if let Some((_, k)) = self.int_k(v) {
            return k < u64::from(width);
        }
        match self.op_of(v) {
            Some(&Op::Bin(Bin::And, a, m)) => {
                [a, m].iter().any(|&x| self.int_k(x).is_some_and(|(_, k)| k < u64::from(width)))
            }
            _ => false,
        }
    }

    pub(super) fn op_of(&self, v: V) -> Option<&Op> {
        let V::Inst(i) = v else { return None };
        Some(&self.insts[i as usize].op)
    }

    #[allow(clippy::too_many_arguments)]
    fn uniform_join(
        &self,
        b: usize,
        incoming: &[(V, usize)],
        tree: &super::Tree,
        uni: &[bool],
        def_block: &[usize],
        comp: &[usize],
        divergent: &[bool],
        scratch: &mut UniformScratch,
    ) -> bool {
        let n = self.blocks.len();
        if b == 0 || tree.idom[b] == usize::MAX {
            return false;
        }
        let is_u = |v: V, at: usize| self.uniform_at(v, at, uni, def_block, comp, divergent);
        if !incoming.iter().all(|&(v, p)| p < n && tree.idom[p] != usize::MAX && is_u(v, p)) {
            return false;
        }
        for &(_, pred) in incoming {
            let stop = if dominates(&tree.idom, b, pred) { b } else { tree.idom[b] };
            scratch.visited[pred] = true;
            scratch.region.push(pred);
            scratch.stack.push(pred);
            let mut ok = true;
            while let Some(x) = scratch.stack.pop() {
                if x == stop {
                    continue;
                }
                if x == 0 {
                    ok = false;
                    break;
                }
                for &p in &tree.preds[x] {
                    if !scratch.visited[p] {
                        scratch.visited[p] = true;
                        scratch.region.push(p);
                        scratch.stack.push(p);
                    }
                }
            }
            if ok {
                for idx in 0..scratch.region.len() {
                    let u = scratch.region[idx];
                    if u == pred || u == stop || scratch.escapes[u] {
                        continue;
                    }
                    let out = successors(self.blocks[u].term)
                        .iter()
                        .any(|&s| !scratch.visited[s] || (stop == b && s == stop));
                    if out {
                        scratch.escapes[u] = true;
                        scratch.stack.push(u);
                    }
                }
                while let Some(v) = scratch.stack.pop() {
                    if v == pred || v == stop {
                        continue;
                    }
                    for &u in &tree.preds[v] {
                        if !scratch.visited[u] || u == pred || u == stop || scratch.escapes[u] {
                            continue;
                        }
                        scratch.escapes[u] = true;
                        scratch.stack.push(u);
                    }
                }
                for &x in &scratch.region {
                    let Some(Term::CondBr(c, t, f)) = self.blocks[x].term else {
                        continue;
                    };
                    if is_u(c, x) {
                        continue;
                    }
                    if x == pred
                        || x == stop
                        || !scratch.visited[t]
                        || !scratch.visited[f]
                        || (stop == b && (t == stop || f == stop))
                        || scratch.escapes[t]
                        || scratch.escapes[f]
                    {
                        ok = false;
                        break;
                    }
                }
            }
            scratch.clear_region();
            if !ok {
                return false;
            }
        }
        true
    }

    pub(super) fn fold_uniform_first_lane(&mut self) -> bool {
        let first: Vec<u32> = (0..self.funcs.len() as u32)
            .filter(|&f| self.funcs[f as usize].name.starts_with("dx.op.waveReadLaneFirst."))
            .collect();
        if first.is_empty() {
            return false;
        }
        let u = self.wave_uniform();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any = false;
        for (b, blk) in self.blocks.iter().enumerate() {
            for &i in &blk.body {
                let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
                if !first.contains(f) || args.first().and_then(|&o| self.int_value(o)) != Some(118) {
                    continue;
                }
                let Some(&x) = args.get(1) else { continue };
                if self.uniform_at(x, b, &u.uni, &u.def_block, &u.comp, &u.divergent)
                    && self.type_of(x) == self.insts[i as usize].ty
                    && self.int_bits(self.type_of(x)).is_some()
                {
                    repl[i as usize] = Some(x);
                    any = true;
                }
            }
        }
        if !any {
            return false;
        }
        for inst in &mut self.insts {
            map_operands(&mut inst.op, |v| resolve(&repl, v));
        }
        for blk in &mut self.blocks {
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        true
    }
}
