use super::super::{Bin, Const, Inst, Module, Op, V};
use super::{Effect, mask};

#[cfg(test)]
mod tests;

#[derive(Clone)]
struct Read {
    pos: usize,
    inst: u32,
    terms: Vec<V>,
    off: u32,
    width: u32,
    addr: V,
}

impl Module {
    pub(super) fn binary_i32(&self, op: &Op, opcode: i64) -> Option<(V, V)> {
        let Op::Call(f, args) = op else { return None };
        let &[code, a, b] = args.as_slice() else { return None };
        (self.int_value(code) == Some(opcode) && self.funcs[*f as usize].name == "dx.op.binary.i32").then_some((a, b))
    }

    pub(super) fn unsigned_max(&self, v: V, bits: u32, depth: u32) -> u64 {
        if let Some((_, k)) = self.int_k(v) {
            return k;
        }
        let full = mask(bits);
        let V::Inst(i) = v else { return full };
        if depth == 0 {
            return full;
        }
        let bound = |x| self.unsigned_max(x, bits, depth - 1);
        let constant = |x| self.int_k(x).map(|(_, k)| k);
        let op = &self.insts[i as usize].op;
        match *op {
            Op::Bin(Bin::And, a, b) => {
                let a = bound(a);
                if a == 0 { 0 } else { a.min(bound(b)) }
            }
            Op::Bin(Bin::Or | Bin::Xor, a, b) => {
                let possible = |x| constant(x).unwrap_or_else(|| u64::MAX.checked_shr(bound(x).leading_zeros()).unwrap_or(0));
                let a = possible(a);
                if a >= full { full } else { (a | possible(b)).min(full) }
            }
            Op::Bin(Bin::Add, a, b) => bound(a).saturating_add(bound(b)).min(full),
            Op::Bin(Bin::Mul, a, b) => bound(a).saturating_mul(bound(b)).min(full),
            Op::Bin(Bin::LShr | Bin::Shl, a, b) => {
                let Some(n) = constant(b).filter(|&n| n < u64::from(bits)) else {
                    return full;
                };
                let max = bound(a);
                if matches!(op, Op::Bin(Bin::LShr, ..)) {
                    max >> n
                } else if max <= full >> n {
                    max << n
                } else {
                    full & (full << n)
                }
            }
            Op::Cast(super::Cast::ZExt, x) => match self.int_bits(self.type_of(x)) {
                Some(from) => self.unsigned_max(x, from, depth - 1),
                None => full,
            },
            Op::Cast(super::Cast::Trunc, x) => match self.int_bits(self.type_of(x)) {
                Some(from) if from > bits => self.unsigned_max(x, from, depth - 1).min(full),
                _ => full,
            },
            Op::Select(_, a, b) => bound(a).max(bound(b)),
            Op::Phi(ref incoming) if !incoming.is_empty() => {
                let mut max = 0;
                for &(x, _) in incoming {
                    max = max.max(bound(x));
                    if max == full {
                        break;
                    }
                }
                max
            }
            _ => {
                if let Some((a, b)) = self.binary_i32(op, 40) {
                    bound(a).min(bound(b))
                } else if let Some((a, b)) = self.binary_i32(op, 39) {
                    bound(a).max(bound(b))
                } else {
                    full
                }
            }
        }
    }

    pub(super) fn add_cannot_wrap(&self, a: V, b: V) -> bool {
        self.unsigned_max(a, 32, 8).checked_add(self.unsigned_max(b, 32, 8)).is_some_and(|max| max <= mask(32))
    }

    pub(super) fn low_bits_zero(&self, v: V, count: u32, depth: u32) -> bool {
        if count == 0 {
            return true;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k.trailing_zeros() >= count;
        }
        if depth == 0 {
            return false;
        }
        let aligned = |x| self.low_bits_zero(x, count, depth - 1);
        match self.op_of(v) {
            Some(&Op::Bin(Bin::Shl, x, s)) => self.int_k(s).is_some_and(|(bits, s)| {
                s < u64::from(bits) && self.low_bits_zero(x, count.saturating_sub(s as u32), depth - 1)
            }),
            Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, a, b)) | Some(&Op::Select(_, a, b)) => {
                aligned(a) && aligned(b)
            }
            Some(&Op::Bin(Bin::And | Bin::Mul, a, b)) => aligned(a) || aligned(b),
            Some(&Op::Cast(super::Cast::ZExt, x)) => self
                .int_bits(self.type_of(x))
                .is_some_and(|source_bits| self.low_bits_zero(x, count.min(source_bits), depth - 1)),
            Some(&Op::Cast(super::Cast::Trunc, x)) => self
                .int_bits(self.type_of(v))
                .is_some_and(|to_bits| self.low_bits_zero(x, count.min(to_bits), depth - 1)),
            Some(op) => {
                self.binary_i32(op, 39)
                    .or_else(|| self.binary_i32(op, 40))
                    .is_some_and(|(a, b)| aligned(a) && aligned(b))
            }
            _ => false,
        }
    }

    fn split_address(&self, at: V, depth: u32, terms: &mut Vec<V>, offset: &mut u32) -> Option<()> {
        if let Some((32, k)) = self.int_k(at) {
            *offset = offset.checked_add(k as u32)?;
            return Some(());
        }
        if depth != 0
            && let Some(op) = self.op_of(at)
        {
            let next = depth - 1;
            if let Some((a, b)) = self.binary_i32(op, 40) {
                for (x, limit) in [(a, b), (b, a)] {
                    if let Some((_, limit)) = self.int_k(limit)
                        && self.unsigned_max(x, 32, 8) <= limit
                    {
                        return self.split_address(x, next, terms, offset);
                    }
                }
            }
            if let Some((a, b)) = self.binary_i32(op, 39) {
                for (sum, term) in [(a, b), (b, a)] {
                    if let Some(&Op::Bin(Bin::Add, x, y)) = self.op_of(sum)
                        && (term == x || term == y)
                        && self.add_cannot_wrap(x, y)
                    {
                        return self.split_address(sum, next, terms, offset);
                    }
                }
            }
            if let Op::Bin(Bin::Add, a, b) = *op
                && self.add_cannot_wrap(a, b)
            {
                self.split_address(a, next, terms, offset)?;
                return self.split_address(b, next, terms, offset);
            }
            if let Op::Bin(Bin::Or, a, b) = *op {
                for (base, literal) in [(a, b), (b, a)] {
                    if let Some((32, k)) = self.int_k(literal)
                        && self.low_bits_zero(base, u64::BITS - k.leading_zeros(), 6)
                    {
                        *offset = offset.checked_add(k as u32)?;
                        return self.split_address(base, next, terms, offset);
                    }
                }
            }
        }
        terms.push(at);
        Some(())
    }

    fn table_handle(&self, handle: V) -> bool {
        self.place_host_table(handle) == Some(crate::emit::shader::SLOT_TABLES)
    }

    fn narrow_raw_read(&self, i: u32, tables: bool) -> Option<(u32, V, V, u32)> {
        self.bounded_read(i, tables, false)
    }

    fn bounded_read(&self, i: u32, tables: bool, four: bool) -> Option<(u32, V, V, u32)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else { return None };
        if !matches!(self.funcs[*f as usize].name.as_str(), "dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32") {
            return None;
        }
        let &[_, handle, at, element, mask_v, align] = args.as_slice() else { return None };
        let undef = |v: V| matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef));
        if !undef(element) || undef(at) || !self.int_k(align).is_some_and(|(bits, k)| bits == 32 && k >= 4) {
            return None;
        }
        let width = match self.int_k(mask_v) {
            Some((8, 1)) => 1,
            Some((8, 3)) => 2,
            Some((8, 7)) => 3,
            Some((8, 15)) if four => 4,
            _ => return None,
        };
        let Some(Op::Call(annotate, a)) = self.op_of(handle) else { return None };
        if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
            return None;
        }
        let &V::Const(props) = a.get(2)? else { return None };
        let Const::Aggregate(words) = &self.consts[props as usize].1 else { return None };
        if self.int_k(V::Const(*words.first()?)) != Some((32, 11)) {
            return None;
        }
        let Some(Op::Call(create, args)) = self.op_of(*a.get(1)?) else { return None };
        if tables && self.table_handle(handle) {
            return Some((*f, handle, at, width));
        }
        if self.place_sized_table(handle) {
            return Some((*f, handle, at, width));
        }
        let &[code, _, sampler, _] = args.as_slice() else { return None };
        if self.funcs[*create as usize].name != "dx.op.createHandleFromHeap"
            || self.int_value(code) != Some(218)
            || self.int_k(sampler) != Some((1, 0))
        {
            return None;
        }
        Some((*f, handle, at, width))
    }

    pub(super) fn forward_lanes(&mut self, effects: &[Effect], tables: bool) -> bool {
        let mut lanes = vec![[None; 4]; self.insts.len()];
        let mut seen = super::FxHashMap::default();
        let mut found = false;
        for block in &self.blocks {
            seen.clear();
            for &i in &block.body {
                if self.has_effect(effects, i) {
                    seen.clear();
                    continue;
                }
                let Some((f, handle, at, width)) = self.bounded_read(i, tables, true) else { continue };
                if self.unsigned_max(at, 32, 8) + u64::from(4 * width - 1) > mask(32) {
                    continue;
                }
                let (mut terms, mut off) = (Vec::new(), 0u32);
                if self.split_address(at, 6, &mut terms, &mut off).is_none() {
                    continue;
                }
                terms.sort_unstable();
                for k in 0..width {
                    let key = (f, handle, terms.clone(), off + 4 * k);
                    let earlier = *seen.entry(key).or_insert((i, k));
                    if earlier.0 != i {
                        lanes[i as usize][k as usize] = Some(earlier);
                        found = true;
                    }
                }
            }
        }
        if !found {
            return false;
        }
        let mut changed = false;
        for block in &self.blocks {
            for &id in &block.body {
                let op = &mut self.insts[id as usize].op;
                if let Op::Extract(V::Inst(load), k) = *op
                    && let Some(&Some((earlier, lane))) = lanes[load as usize].get(k as usize)
                {
                    *op = Op::Extract(V::Inst(earlier), lane);
                    changed = true;
                }
            }
        }
        changed
    }

    pub(super) fn coalesce_raw_loads(&mut self, effects: &[Effect], tables: bool) -> bool {
        let n = self.insts.len();
        let mut width_of = vec![0u32; n];
        let mut any = false;
        for blk in &self.blocks {
            for &i in &blk.body {
                if let Some((_, _, _, w)) = self.narrow_raw_read(i, tables) {
                    width_of[i as usize] = w;
                    any = true;
                }
            }
        }
        if !any {
            return false;
        }
        let mut joinable = width_of.iter().map(|&w| w != 0).collect::<Vec<_>>();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                let op = &self.insts[i as usize].op;
                if let Op::Extract(V::Inst(r), k) = *op
                    && k < width_of[r as usize]
                {
                    continue;
                }
                super::super::for_each_operand(op, |v| {
                    if let V::Inst(r) = v {
                        joinable[r as usize] = false;
                    }
                });
            }
            if let Some(super::Term::CondBr(V::Inst(r), ..)) = blk.term {
                joinable[r as usize] = false;
            }
        }
        let mut def_block = vec![usize::MAX; n];
        let mut def_pos = vec![usize::MAX; n];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
            for (pos, &i) in blk.body.iter().enumerate() {
                def_block[i as usize] = b;
                def_pos[i as usize] = pos;
            }
        }
        let i32t = self.int(32);
        let mut lanes: Vec<Option<(V, u32)>> = vec![None; n];
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let before = |v: V, pos: usize| match v {
                V::Inst(i) => def_block[i as usize] != usize::MAX && (def_block[i as usize] != b || def_pos[i as usize] < pos),
                _ => true,
            };
            let body_len = self.blocks[b].body.len();
            let mut region = 0usize;
            let mut groups: std::collections::BTreeMap<(usize, u32, V, Vec<V>), Vec<Read>> = Default::default();
            for pos in 0..body_len {
                let i = self.blocks[b].body[pos];
                if self.has_effect(effects, i) {
                    region += 1;
                    continue;
                }
                if !joinable[i as usize] {
                    continue;
                }
                let Some((f, handle, at, width)) = self.narrow_raw_read(i, tables) else { continue };
                if self.unsigned_max(at, 32, 8) + u64::from(4 * width - 1) > mask(32) {
                    continue;
                }
                let (mut terms, mut off) = (Vec::new(), 0u32);
                if self.split_address(at, 6, &mut terms, &mut off).is_none() {
                    continue;
                }
                terms.sort_unstable();
                groups.entry((region, f, handle, terms.clone())).or_default().push(Read {
                    pos,
                    inst: i,
                    terms,
                    off,
                    width,
                    addr: at,
                });
            }
            let mut removed = vec![false; body_len];
            let mut insertions: Vec<(usize, u32)> = Vec::new();
            for ((_, _, handle, _), mut reads) in groups {
                if reads.len() < 2 {
                    continue;
                }
                let gap = if tables && self.table_handle(handle) { 0 } else { 4 };
                reads.sort_by_key(|r| (r.off, r.pos));
                let mut i = 0;
                while i < reads.len() {
                    let start = u64::from(reads[i].off);
                    let mut run = vec![reads[i].clone()];
                    let mut end = start + 4 * u64::from(reads[i].width);
                    let mut j = i + 1;
                    while j < reads.len() {
                        let r = &reads[j];
                        let off = u64::from(r.off);
                        let r_end = off + 4 * u64::from(r.width);
                        if off >= end && off <= end + gap && (off - start) % 4 == 0 && r_end - start <= 16 {
                            end = r_end;
                            run.push(r.clone());
                            j += 1;
                        } else if off < end {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    i = if run.len() >= 2 { j } else { i + 1 };
                    if run.len() < 2 {
                        continue;
                    }
                    let first_pos = run.iter().map(|r| r.pos).min().unwrap_or(0);
                    let lead = run[0].clone();
                    if !before(handle, first_pos) {
                        continue;
                    }
                    let addr = if before(lead.addr, first_pos) {
                        lead.addr
                    } else if !lead.terms.is_empty() && lead.terms.iter().all(|&t| before(t, first_pos)) {
                        let mut acc = lead.terms[0];
                        let mut push = |m: &mut Module, op: Op, acc: &mut V| {
                            let id = m.insts.len() as u32;
                            m.insts.push(Inst { ty: i32t, op });
                            insertions.push((first_pos, id));
                            *acc = V::Inst(id);
                        };
                        for &t in &lead.terms[1..] {
                            push(self, Op::Bin(Bin::Add, acc, t), &mut acc);
                        }
                        if lead.off != 0 {
                            let k = self.i32(lead.off);
                            push(self, Op::Bin(Bin::Add, acc, k), &mut acc);
                        }
                        acc
                    } else {
                        continue;
                    };
                    let dwords = (end - start) / 4;
                    let wide_mask = self.i8(((1u32 << dwords) - 1) as u8);
                    if let Op::Call(_, args) = &mut self.insts[lead.inst as usize].op {
                        args[2] = addr;
                        args[4] = wide_mask;
                    }
                    if lead.pos != first_pos {
                        removed[lead.pos] = true;
                        insertions.push((first_pos, lead.inst));
                    }
                    for r in &run[1..] {
                        removed[r.pos] = true;
                        lanes[r.inst as usize] = Some((V::Inst(lead.inst), (r.off - lead.off) / 4));
                    }
                    changed = true;
                }
            }
            if insertions.is_empty() && !removed.contains(&true) {
                continue;
            }
            insertions.sort_by_key(|&(pos, _)| pos);
            let old = std::mem::take(&mut self.blocks[b].body);
            let mut body = Vec::with_capacity(old.len() + insertions.len());
            let mut ins = insertions.into_iter().peekable();
            for (pos, id) in old.into_iter().enumerate() {
                while let Some(&(at, new)) = ins.peek()
                    && at == pos
                {
                    body.push(new);
                    ins.next();
                }
                if !removed[pos] {
                    body.push(id);
                }
            }
            body.extend(ins.map(|(_, id)| id));
            self.blocks[b].body = body;
        }
        if changed {
            for inst in &mut self.insts {
                if let Op::Extract(V::Inst(r), k) = inst.op
                    && let Some((wide, base)) = lanes[r as usize]
                {
                    inst.op = Op::Extract(wide, base + k);
                }
            }
        }
        changed
    }
}
