use std::collections::HashMap;

use super::super::{Bin, Cast, Const, Module, Op, V, for_each_operand};
use super::{Tree, map_operands};
use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_STRIDES_COUNT, SLOT_TABLES, USER_DATA_SPACE};

struct Placed {
    inst: u32,
    common: usize,
    move_to: Option<usize>,
    across_blocks: bool,
}

fn depths(tree: &Tree) -> Vec<usize> {
    let mut depth = vec![0usize; tree.idom.len()];
    for &b in tree.order.iter().skip(1) {
        depth[b] = depth[tree.idom[b]] + 1;
    }
    depth
}

fn common(tree: &Tree, depth: &[usize], mut a: usize, mut b: usize) -> usize {
    while a != b {
        if depth[a] >= depth[b] {
            a = tree.idom[a];
        } else {
            b = tree.idom[b];
        }
    }
    a
}

fn loop_preheaders(tree: &Tree, depth: &[usize]) -> Vec<Option<usize>> {
    let n = tree.preds.len();
    let mut headers = vec![None::<usize>; n];
    let mut seen = vec![usize::MAX; n];
    for &header in tree.order.iter().skip(1) {
        let mut stack: Vec<usize> = tree.preds[header]
            .iter()
            .copied()
            .filter(|&tail| tree.idom[tail] != usize::MAX && common(tree, depth, header, tail) == header)
            .collect();
        if stack.is_empty() {
            continue;
        }
        stack.push(header);
        while let Some(b) = stack.pop() {
            if seen[b] == header || tree.idom[b] == usize::MAX {
                continue;
            }
            seen[b] = header;
            if headers[b].is_none_or(|old| depth[header] < depth[old]) {
                headers[b] = Some(header);
            }
            if b != header {
                stack.extend(&tree.preds[b]);
            }
        }
    }
    headers.into_iter().map(|h| h.map(|h| tree.idom[h])).collect()
}

impl Module {
    fn place_call_args(&self, v: V, name: &str) -> Option<&[V]> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        (self.funcs[*f as usize].name == name).then_some(&args[..])
    }

    fn place_undef(&self, v: V) -> bool {
        matches!(v, V::Const(c) if self.consts[c as usize].1 == Const::Undef)
    }

    fn place_binding(&self, handle: V) -> Option<(u64, u64, u64)> {
        let made = match self.place_call_args(handle, "dx.op.annotateHandle") {
            Some(a) => self.place_call_args(*a.get(1)?, "dx.op.createHandleFromBinding")?,
            None => self.place_call_args(handle, "dx.op.createHandleFromBinding")?,
        };
        let V::Const(bind) = *made.get(1)? else { return None };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return None;
        };
        let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
            Const::Int(x) => Some(x as u64 & 0xffff_ffff),
            _ => None,
        };
        (field(0)? == field(1)?).then_some(())?;
        Some((field(0)?, field(2)?, field(3)?))
    }

    pub(super) fn place_sized_table(&self, handle: V) -> bool {
        if self.sized_tables.is_empty() {
            return false;
        }
        self.place_binding(handle).is_some_and(|(reg, space, class)| {
            space == u64::from(ROOT_CBV_SPACE) && class == 0
                && u8::try_from(reg).is_ok_and(|reg| self.sized_tables.contains(&reg))
        })
    }

    pub(super) fn place_host_table(&self, handle: V) -> Option<u8> {
        let (reg, space, class) = self.place_binding(handle)?;
        let reg = u8::try_from(reg).ok()?;
        (matches!(reg, SLOT_TABLES | SLOT_SHIFTS | SLOT_STRIDES) && space == u64::from(ROOT_CBV_SPACE) && class == 0)
            .then_some(reg)
    }

    fn table_word(&self, mut v: V, slot: u8) -> bool {
        if let Some(&Op::Cast(Cast::Bitcast, raw)) = self.op_of(v) {
            v = raw;
        }
        let Some(&Op::Extract(load, lane @ 0..=3)) = self.op_of(v) else { return false };
        let Some(&[_, h, at, unused, mask, _]) = self.place_call_args(load, "dx.op.rawBufferLoad.f32")
            .or_else(|| self.place_call_args(load, "dx.op.rawBufferLoad.i32"))
        else { return false };
        self.place_undef(unused)
            && self.int_value(mask).is_some_and(|m| m & (1 << lane) != 0)
            && self.place_host_table(h) == Some(slot)
            && (slot != SLOT_TABLES || self.place_table_offset(at))
    }

    fn bounded_shift(&self, v: V) -> bool {
        let Some(&Op::Select(cond, yes, no)) = self.op_of(v) else {
            return self.table_word(v, SLOT_SHIFTS);
        };
        matches!(self.op_of(cond), Some(&Op::Cmp(super::pred::SLT, word, z))
            if self.int_value(z) == Some(0)
                && matches!(self.op_of(yes), Some(&Op::Bin(Bin::Shl, x, k))
                    if x == word && self.int_value(k) == Some(4))
                && self.table_word(word, SLOT_TABLES)
                && (self.int_value(no) == Some(0) || self.table_word(no, SLOT_SHIFTS)))
    }

    pub(crate) fn trim_table_bounds(&mut self) -> bool {
        let mut repl = Vec::new();
        for block in &self.blocks {
            for &i in &block.body {
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && let Some((v, limit)) = self.umin_limit(*f, args)
                    && u64::from(limit) == crate::emit::shader::CONSTANTS_REACH
                    && self.bounded_shift(v)
                {
                    if repl.is_empty() {
                        repl.resize(self.insts.len(), None);
                    }
                    repl[i as usize] = Some(v);
                }
            }
        }
        if repl.is_empty() {
            return false;
        }
        for block in &mut self.blocks {
            block.body.retain(|&i| repl[i as usize].is_none());
        }
        self.rewrite_values(&repl);
        true
    }

    fn fixed_user_row(&self, row: V) -> bool {
        if self.int_k(row).is_some() {
            return true;
        }
        let Some(zero) = self.mesh_row_bias else { return false };
        row == zero || matches!(self.op_of(row), Some(&Op::Bin(Bin::Add, a, b))
            if (a == zero && self.int_k(b).is_some()) || (b == zero && self.int_k(a).is_some()))
    }

    fn place_userdata_row(&self, v: V) -> bool {
        matches!(self.place_call_args(v, "dx.op.cbufferLoadLegacy.i32"), Some([_, h, row])
            if self.place_binding(*h) == Some((0, u64::from(USER_DATA_SPACE), 2))
                && self.fixed_user_row(*row))
    }

    fn place_table_offset(&self, mut at: V) -> bool {
        if let Some(Op::Call(f, args)) = self.op_of(at)
            && let Some((input, limit)) = self.umin_limit(*f, args)
            && self.unsigned_max(input, 32, 6) <= u64::from(limit)
        {
            at = input;
        }
        let small = |v: V| matches!(self.int_k(v), Some((32, k)) if k % 4 == 0 && k < 0x10_0000);
        if let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(at) {
            at = if small(a) {
                b
            } else if small(b) {
                a
            } else {
                return false;
            };
        }
        let Some(&Op::Bin(Bin::Shl, index, two)) = self.op_of(at) else {
            return false;
        };
        let Some(&Op::Bin(Bin::LShr, mut byte, five)) = self.op_of(index) else {
            return false;
        };
        if self.int_k(two) != Some((32, 2)) || self.int_k(five) != Some((32, 5)) {
            return false;
        }
        if let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(byte) {
            byte = if self.int_k(a).is_some() {
                b
            } else if self.int_k(b).is_some() {
                a
            } else {
                return false;
            };
        }
        matches!(self.op_of(byte), Some(&Op::Extract(row, _)) if self.place_userdata_row(row))
    }

    fn place_op(&self, i: u32) -> Option<(bool, Option<V>)> {
        let inst = &self.insts[i as usize];
        let helper = Some((false, None));
        match &inst.op {
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::And | Bin::Or | Bin::Xor, ..)
                if self.int_bits(inst.ty).is_some() =>
            {
                helper
            }
            Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, amount)
                if self.int_k(*amount).zip(self.int_bits(inst.ty)).is_some_and(|((_, k), bits)| k < u64::from(bits)) =>
            {
                helper
            }
            Op::Cast(Cast::Bitcast | Cast::Trunc | Cast::ZExt | Cast::SExt, _)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..) => helper,
            Op::Call(f, args) => match (self.funcs[*f as usize].name.as_str(), &args[..]) {
                ("dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32", [_, h, at, unused, mask, _])
                    if self.place_undef(*unused) && at != unused =>
                {
                    let slot = self.place_host_table(*h)?;
                    let safe = if slot == SLOT_TABLES {
                        self.int_k(*mask) == Some((8, 1)) && self.place_table_offset(*at)
                    } else {
                        let lanes = self.int_k(*mask)?.1.count_ones();
                        lanes > 0 && self.unsigned_max(*at, 32, 8) <= 4 * u64::from(SLOT_STRIDES_COUNT - lanes)
                    };
                    safe.then_some((true, Some(*unused)))
                }
                ("dx.op.cbufferLoadLegacy.i32", _) if self.place_userdata_row(V::Inst(i)) => helper,
                ("dx.op.createHandleFromBinding", [_, _, index, uniform])
                    if self.int_k(*index).is_some() && self.int_k(*uniform) == Some((1, 0)) =>
                {
                    helper
                }
                ("dx.op.binary.i32", [opcode, _, _]) if matches!(self.int_k(*opcode), Some((32, 37..=40))) => helper,
                ("dx.op.createHandleFromHeap", [_, _, _, non_uniform]) if self.int_k(*non_uniform) == Some((1, 0)) => {
                    Some((true, None))
                }
                ("dx.op.annotateHandle", [_, handle, _]) => {
                    Some((self.place_call_args(*handle, "dx.op.createHandleFromHeap").is_some(), None))
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn place_descriptors(&mut self) -> bool {
        if self.blocks.is_empty() || !self.funcs.iter().any(|f| f.name == "dx.op.createHandleFromHeap") {
            return false;
        }
        let tree = self.dominator_tree();
        let depth = depths(&tree);
        let preheader = loop_preheaders(&tree, &depth);
        let outside_loops = |mut b: usize| {
            while let Some(p) = preheader[b] {
                b = p;
            }
            b
        };
        let mut own = vec![false; self.insts.len()];
        for blk in &self.blocks {
            for &i in &blk.body {
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                    && let [_, V::Inst(index), _, non_uniform] = args[..]
                    && self.int_k(non_uniform) != Some((1, 0))
                {
                    own[index as usize] = true;
                }
            }
        }

        let pixel = crate::emit::shader::pixel_table(crate::emit::by_hash::current_hash());
        let mut slots = std::collections::BTreeMap::new();
        let mut keys: HashMap<String, usize> = HashMap::new();
        let mut values: Vec<Placed> = Vec::new();
        let mut numbers = vec![None::<usize>; self.insts.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                if own[i as usize] {
                    continue;
                }
                let Some((target, unused)) = self.place_op(i) else {
                    continue;
                };
                let mut canonical = self.insts[i as usize].op.clone();
                let mut invariant = true;
                map_operands(&mut canonical, |v| match v {
                    V::Const(_) if !self.place_undef(v) || Some(v) == unused => v,
                    V::Inst(j) if numbers[j as usize].is_some() => V::Inst(values[numbers[j as usize].unwrap()].inst),
                    _ => {
                        invariant = false;
                        v
                    }
                });
                if !invariant {
                    continue;
                }
                let key = format!("{:?}|{:?}", self.insts[i as usize].ty, canonical);
                let n = *keys.entry(key).or_insert_with(|| {
                    values.push(Placed { inst: i, common: b, move_to: None, across_blocks: false });
                    values.len() - 1
                });
                numbers[i as usize] = Some(n);
                let value = &mut values[n];
                value.across_blocks |= b != value.common;
                value.common = common(&tree, &depth, b, value.common);
                if pixel && unused.is_some()
                    && let Op::Call(_, args) = &self.insts[i as usize].op
                    && self.place_host_table(args[1]) == Some(SLOT_TABLES)
                    && let (Some(V::Inst(base)), off) = self.base_and_constant(args[2])
                    && let Some(base) = numbers[base as usize]
                {
                    slots.insert((base, off), n);
                }
                if target && (value.across_blocks || preheader[b].is_some()) {
                    value.move_to = Some(value.common);
                }
            }
        }

        group_table_slots(&tree, &depth, &mut values, slots);

        for n in (0..values.len()).rev() {
            if values[n].move_to.is_none() {
                continue;
            }
            let i = values[n].inst;
            let at = outside_loops(values[n].common);
            values[n].move_to = Some(at);
            let mut operands = Vec::new();
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(j) = v {
                    operands.push(numbers[j as usize].expect("fixed operand"));
                }
            });
            for o in operands {
                let c = common(&tree, &depth, values[o].common, at);
                values[o].common = c;
                values[o].move_to = Some(c);
            }
        }
        if values.iter().all(|v| v.move_to.is_none()) {
            return false;
        }

        let mut prefix = vec![Vec::new(); self.blocks.len()];
        let mut repl = vec![None; self.insts.len()];
        for value in &values {
            if let Some(b) = value.move_to {
                prefix[b].push(value.inst);
            }
        }
        let mut changed = false;
        for &b in &tree.order {
            let mut body = std::mem::take(&mut prefix[b]);
            let old = std::mem::take(&mut self.blocks[b].body);
            for i in old {
                if let Some(n) = numbers[i as usize]
                    && values[n].move_to.is_some()
                {
                    if values[n].inst != i {
                        repl[i as usize] = Some(V::Inst(values[n].inst));
                    }
                    if values[n].inst != i || values[n].move_to != Some(b) {
                        changed = true;
                    }
                } else {
                    body.push(i);
                }
            }
            self.blocks[b].body = body;
        }
        self.rewrite_values(&repl);
        changed
    }
}

#[test]
fn only_the_recorded_mesh_bias_and_literal_offsets_are_fixed() {
    let mut m = Module::default();
    let b = m.new_block();
    let k = m.i32(3);
    let z = m.bin(b, Bin::Sub, k, k);
    let other = m.bin(b, Bin::Add, k, k);
    let row = m.bin(b, Bin::Add, z, k);
    let reverse = m.bin(b, Bin::Add, k, z);
    let variable = m.bin(b, Bin::Add, z, other);
    assert!(!m.fixed_user_row(row));
    m.mesh_row_bias = Some(z);
    assert!(m.fixed_user_row(z));
    assert!(m.fixed_user_row(row));
    assert!(m.fixed_user_row(reverse));
    assert!(!m.fixed_user_row(other));
    assert!(!m.fixed_user_row(variable));
}

fn group_table_slots(
    tree: &Tree,
    depth: &[usize],
    values: &mut [Placed],
    slots: std::collections::BTreeMap<(usize, u32), usize>,
) {
    let slots: Vec<_> = slots.into_iter().collect();
    for run in slots.chunk_by(|&((a, x), _), &((b, y), _)| a == b && y - x == 4) {
        for group in run.chunks(4).filter(|g| g.len() > 1) {
            let at = group.iter().map(|&(_, n)| values[n].common)
                .reduce(|a, b| common(tree, depth, a, b)).unwrap();
            for &(_, n) in group {
                values[n].common = at;
                values[n].move_to = Some(at);
            }
        }
    }
}

#[test]
fn adjacent_slots_share_a_dominator_without_crossing_lists_or_gaps() {
    let tree = Tree {
        order: vec![0, 1, 2, 3],
        children: vec![vec![1], vec![2, 3], vec![], vec![]],
        preds: vec![vec![], vec![0], vec![1], vec![1]],
        idom: vec![0, 0, 1, 1],
    };
    let mut values = [2, 3, 2, 3].map(|common| Placed {
        inst: 0, common, move_to: None, across_blocks: false,
    });
    let slots = [((0, 0), 0), ((0, 4), 1), ((0, 12), 2), ((1, 16), 3)];
    group_table_slots(&tree, &depths(&tree), &mut values, slots.into());
    assert_eq!(values.map(|v| v.move_to), [Some(1), Some(1), None, None]);
}
