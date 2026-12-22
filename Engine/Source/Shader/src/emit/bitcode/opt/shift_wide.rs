use super::super::{Bin, Const, Module, Op, V};
use super::Effect;
use super::super::pred;

#[derive(Clone)]
struct Read {
    pos: usize,
    inst: u32,
    off: u32,
    width: u32,
    addr: V,
}

impl Module {
    pub(crate) fn base_and_constant(&self, mut x: V) -> (Option<V>, u32) {
        let mut k = 0u32;
        for _ in 0..8 {
            if let Some((32, c)) = self.int_k(x) {
                return (None, k.wrapping_add(c as u32));
            }
            let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(x) else { break };
            if let Some((32, c)) = self.int_k(b) {
                k = k.wrapping_add(c as u32);
                x = a;
            } else if let Some((32, c)) = self.int_k(a) {
                k = k.wrapping_add(c as u32);
                x = b;
            } else {
                break;
            }
        }
        (Some(x), k)
    }

    fn shifted_parts(&self, at: V) -> Option<((Option<V>, V, Option<u64>), u32)> {
        let mut sel = at;
        let mut clamp = None;
        if let Some(op) = self.op_of(at)
            && let Some((a, b)) = self.binary_i32(op, 40)
        {
            let (x, limit) = match (self.int_k(a), self.int_k(b)) {
                (_, Some((32, l))) => (a, l),
                (Some((32, l)), _) => (b, l),
                _ => return None,
            };
            sel = x;
            clamp = Some(limit);
        }
        if !matches!(self.op_of(sel), Some(Op::Select(..))) {
            let (Some(t), k) = self.base_and_constant(sel) else { return None };
            if self.unsigned_max(t, 32, 8) + u64::from(k) + 16 > 0xffff_ffff {
                return None;
            }
            return Some(((Some(t), t, clamp), k));
        }
        let &Op::Select(cond, x, biased) = self.op_of(sel)? else { return None };
        let &Op::Cmp(p, l, shift) = self.op_of(cond)? else { return None };
        if p != pred::IULT || l != biased {
            return None;
        }
        let &Op::Bin(Bin::Add, a, b) = self.op_of(biased)? else { return None };
        if !((a == x && b == shift) || (a == shift && b == x)) {
            return None;
        }
        let (base, k) = self.base_and_constant(x);
        if !self.sized_tables.is_empty()
            && base.map_or(0, |t| self.unsigned_max(t, 32, 8)) + u64::from(k) + 16 > 0xffff_ffff
        {
            return None;
        }
        Some(((base, shift, clamp), k))
    }

    fn heap_raw_read(&self, i: u32) -> Option<(u32, V, V, u32)> {
        self.heap_raw_read_up_to(i, 3)
    }

    fn heap_raw_read_up_to(&self, i: u32, most: u32) -> Option<(u32, V, V, u32)> {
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
            Some((8, 15)) if most >= 4 => 4,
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

    pub(super) fn coalesce_shifted_loads(&mut self, effects: &[Effect], reverse: bool) -> bool {
        let n = self.insts.len();
        let mut width_of = vec![0u32; n];
        let mut any = false;
        for blk in &self.blocks {
            for &i in &blk.body {
                if let Some((_, _, _, w)) = self.heap_raw_read(i) {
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
        let mut lanes: Vec<Option<(V, u32)>> = vec![None; n];
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let before = |v: V, pos: usize| match v {
                V::Inst(i) => def_block[i as usize] != usize::MAX && (def_block[i as usize] != b || def_pos[i as usize] < pos),
                _ => true,
            };
            let body_len = self.blocks[b].body.len();
            let mut region = 0usize;
            type Key = (usize, u32, V, Option<V>, V, Option<u64>);
            let mut groups: std::collections::BTreeMap<Key, Vec<Read>> = Default::default();
            for pos in 0..body_len {
                let i = self.blocks[b].body[pos];
                if self.has_effect(effects, i) {
                    region += 1;
                    continue;
                }
                if !joinable[i as usize] {
                    continue;
                }
                let Some((f, handle, at, width)) = self.heap_raw_read(i) else { continue };
                let Some(((base, shift, clamp), off)) = self.shifted_parts(at) else { continue };
                if clamp.is_some_and(|c| c > 0x7fff_ffc0) {
                    continue;
                }
                groups
                    .entry((region, f, handle, base, shift, clamp))
                    .or_default()
                    .push(Read { pos, inst: i, off, width, addr: at });
            }
            let mut removed = vec![false; body_len];
            let mut insertions: Vec<(usize, u32)> = Vec::new();
            for ((_, _, handle, ..), mut reads) in groups {
                if reads.len() < 2 {
                    continue;
                }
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
                        if off >= end && off <= end + 4 && (off - start) % 4 == 0 && r_end - start <= 16 {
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
                    if !before(lead.addr, first_pos) {
                        if !reverse {
                            continue;
                        }
                        let Some(op @ Op::Call(f, args)) = self.op_of(lead.addr) else { continue };
                        let Some((sum, limit)) = self.binary_i32(op, 40) else { continue };
                        if self.int_k(limit) != Some((32, 0x7fff_ffc0)) {
                            continue;
                        }
                        let (f, mut args) = (*f, args.clone());
                        let ty = self.type_of(lead.addr);
                        if !before(sum, first_pos) {
                            let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(sum) else { continue };
                            if !before(a, first_pos) || !before(b, first_pos) {
                                continue;
                            }
                            let id = self.insts.len() as u32;
                            self.insts.push(super::super::Inst { ty, op: Op::Bin(Bin::Add, a, b) });
                            insertions.push((first_pos, id));
                            args[1] = V::Inst(id);
                        }
                        let id = self.insts.len() as u32;
                        self.insts.push(super::super::Inst { ty, op: Op::Call(f, args) });
                        insertions.push((first_pos, id));
                        if let Op::Call(_, args) = &mut self.insts[lead.inst as usize].op {
                            args[2] = V::Inst(id);
                        }
                    }
                    let dwords = (end - start) / 4;
                    let wide_mask = self.i8(((1u32 << dwords) - 1) as u8);
                    if let Op::Call(_, args) = &mut self.insts[lead.inst as usize].op {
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
            let mut body = Vec::with_capacity(old.len());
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

    pub(super) fn widen_dominating_loads(&mut self, effects: &[Effect]) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let n = self.insts.len();
        let mut width_of = vec![0u32; n];
        let mut any = false;
        for blk in &self.blocks {
            for &i in &blk.body {
                if let Some((_, _, _, w)) = self.heap_raw_read_up_to(i, 4) {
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
        let tree = self.dominator_tree();
        let regions = self.memory_regions(&tree, effects);
        let blocks = self.blocks.len();
        struct Far {
            block: usize,
            pos: usize,
            inst: u32,
            off: u32,
            width: u32,
            addr: V,
        }
        type Key = (usize, u32, V, Option<V>, V, Option<u64>);
        let mut groups: std::collections::BTreeMap<Key, Vec<Far>> = Default::default();
        for &b in &tree.order {
            let mut region = regions[b];
            for (pos, &i) in self.blocks[b].body.iter().enumerate() {
                if self.class(effects, i) == Effect::Writes {
                    region = blocks + i as usize;
                    continue;
                }
                if !joinable[i as usize] {
                    continue;
                }
                let Some((f, handle, at, width)) = self.heap_raw_read_up_to(i, 4) else { continue };
                let Some(((base, shift, clamp), off)) = self.shifted_parts(at) else { continue };
                if clamp.is_some_and(|c| c > 0x7fff_ffc0) {
                    continue;
                }
                groups
                    .entry((region, f, handle, base, shift, clamp))
                    .or_default()
                    .push(Far { block: b, pos, inst: i, off, width, addr: at });
            }
        }
        let mut lanes: Vec<Option<(V, u32)>> = vec![None; n];
        let mut gone = vec![false; n];
        let mut insertions: Vec<(usize, usize, u32)> = Vec::new();
        let mut changed = false;
        for reads in groups.into_values() {
            if reads.len() < 2 {
                continue;
            }
            let mut taken = vec![false; reads.len()];
            for a in 0..reads.len() {
                if taken[a] {
                    continue;
                }
                let lead = &reads[a];
                let lead_off = u64::from(lead.off);
                let lead_end = lead_off + 4 * u64::from(lead.width);
                let below = |r: &Far| {
                    if r.block == lead.block { lead.pos < r.pos } else { super::dominates(&tree.idom, lead.block, r.block) }
                };
                let fits = |r: &Far, start: u64| {
                    let off = u64::from(r.off);
                    off >= start && (off - start) % 4 == 0 && off + 4 * u64::from(r.width) - start <= 16
                };
                let others: Vec<usize> = (a + 1..reads.len()).filter(|&b| !taken[b] && below(&reads[b])).collect();
                if others.is_empty() {
                    continue;
                }
                let mut start = lead_off;
                let mut count = others.iter().filter(|&&b| fits(&reads[b], lead_off)).count();
                let sum = self.plain_sum(lead.addr);
                if sum.is_some() {
                    for &b in &others {
                        let low = u64::from(reads[b].off);
                        if low >= lead_off || (lead_off - low) % 4 != 0 || lead_end - low > 16 {
                            continue;
                        }
                        let c = others.iter().filter(|&&o| fits(&reads[o], low)).count();
                        if c > count || (c == count && start != lead_off && low > start) {
                            count = c;
                            start = low;
                        }
                    }
                }
                if count == 0 {
                    continue;
                }
                let mut end = lead_end;
                for &b in &others {
                    let r = &reads[b];
                    if !fits(r, start) {
                        continue;
                    }
                    let off = u64::from(r.off);
                    end = end.max(off + 4 * u64::from(r.width));
                    taken[b] = true;
                    gone[r.inst as usize] = true;
                    lanes[r.inst as usize] = Some((V::Inst(lead.inst), ((off - start) / 4) as u32));
                }
                let (lead_inst, lead_block, lead_pos, lead_addr) = (lead.inst, lead.block, lead.pos, lead.addr);
                if start != lead_off {
                    let Some((t, clamp)) = sum else { continue };
                    let ty = self.type_of(lead_addr);
                    let k = self.i32(start as u32);
                    let id = self.insts.len() as u32;
                    self.insts.push(super::super::Inst { ty, op: Op::Bin(Bin::Add, t, k) });
                    insertions.push((lead_block, lead_pos, id));
                    let mut at = V::Inst(id);
                    if let Some((f, mut args, place)) = clamp {
                        args[place] = at;
                        let id = self.insts.len() as u32;
                        self.insts.push(super::super::Inst { ty, op: Op::Call(f, args) });
                        insertions.push((lead_block, lead_pos, id));
                        at = V::Inst(id);
                    }
                    if let Op::Call(_, args) = &mut self.insts[lead_inst as usize].op {
                        args[2] = at;
                    }
                    if lanes.len() < self.insts.len() {
                        lanes.resize(self.insts.len(), None);
                        gone.resize(self.insts.len(), false);
                    }
                    lanes[lead_inst as usize] = Some((V::Inst(lead_inst), ((lead_off - start) / 4) as u32));
                }
                let dwords = (end - start) / 4;
                let wide_mask = self.i8(((1u32 << dwords) - 1) as u8);
                if let Op::Call(_, args) = &mut self.insts[lead_inst as usize].op {
                    args[4] = wide_mask;
                }
                changed = true;
            }
        }
        if changed {
            gone.resize(self.insts.len(), false);
            lanes.resize(self.insts.len(), None);
            insertions.sort_by_key(|&(b, pos, id)| (b, pos, id));
            let mut ins = insertions.into_iter().peekable();
            for (b, blk) in self.blocks.iter_mut().enumerate() {
                let old = std::mem::take(&mut blk.body);
                let mut body = Vec::with_capacity(old.len());
                for (pos, i) in old.into_iter().enumerate() {
                    while let Some(&(ib, ipos, id)) = ins.peek()
                        && (ib, ipos) == (b, pos)
                    {
                        body.push(id);
                        ins.next();
                    }
                    if !gone[i as usize] {
                        body.push(i);
                    }
                }
                blk.body = body;
            }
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

    #[allow(clippy::type_complexity)]
    fn plain_sum(&self, at: V) -> Option<(V, Option<(u32, Vec<V>, usize)>)> {
        let mut sel = at;
        let mut clamp = None;
        if let Some(op @ Op::Call(f, args)) = self.op_of(at)
            && let Some((a, b)) = self.binary_i32(op, 40)
        {
            let place = match (self.int_k(a), self.int_k(b)) {
                (_, Some((32, _))) => 1,
                (Some((32, _)), _) => 2,
                _ => return None,
            };
            if args.len() != 3 {
                return None;
            }
            sel = args[place];
            clamp = Some((*f, args.clone(), place));
        }
        if matches!(self.op_of(sel), Some(Op::Select(..))) {
            return None;
        }
        let (Some(t), _) = self.base_and_constant(sel) else { return None };
        Some((t, clamp))
    }
}

pub(crate) fn dom_wide_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_DOM_WIDE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}
