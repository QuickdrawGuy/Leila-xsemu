use super::Effect;
use super::super::{
    Attr, Bin, FxHashMap, Inst, Module, Op, Term, TypeDef, V, for_each_operand, successors,
};

const WAVE_SKIP_MIN_COST: u32 = 24;
const WAVE_SKIP_MIN_PURE_INSTS: usize = 18;
const MAX_GROUP_SELECTS: usize = 16;
const MAX_SCAN_BACK: usize = 192;
const MAX_GATES_PER_SHADER: usize = 16;
const MAX_BLOCKS_FOR_GATING: usize = 2048;

struct Gate {
    condition: V,
    take_true: bool,
    start: usize,
    end: usize,
    moved: Vec<u32>,
}

#[derive(Clone, Copy)]
struct ConeStats {
    cost: u32,
    tex_ops: u32,
    mem_ops: u32,
    insts: usize,
}

fn dx_is(short: &str, want: &str) -> bool {
    short == want || short.strip_prefix(want).is_some_and(|rest| rest.starts_with('.'))
}

impl Module {
    pub(crate) fn guard_material_work(&mut self) -> bool {
        self.guard_private_work(false)
    }

    fn defined_coord(&self, v: V, depth: u8) -> bool {
        if depth == 0 {
            return false;
        }
        let ok = |x| self.defined_coord(x, depth - 1);
        match self.op_of(v) {
            None => self.int_k(v).is_some(),
            Some(Op::Call(f, _)) => matches!(self.funcs[*f as usize].name.as_str(),
                "dx.op.threadId.i32" | "dx.op.threadIdInGroup.i32" | "dx.op.flattenedThreadIdInGroup.i32"
                | "dx.op.groupId.i32" | "dx.op.waveGetLaneIndex"),
            Some(&Op::Bin(Bin::And | Bin::Or | Bin::Xor | Bin::Add | Bin::Sub | Bin::Mul, a, b))
            | Some(&Op::Cmp(_, a, b)) => ok(a) && ok(b),
            Some(&Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, a, b)) =>
                self.int_k(b).is_some_and(|(width, n)| n < u64::from(width)) && ok(a),
            _ => false,
        }
    }

    pub(crate) fn guard_private_work(&mut self, native: bool) -> bool {
        if self.blocks.is_empty() || self.blocks.len() > MAX_BLOCKS_FOR_GATING {
            return false;
        }
        let effects = self.effects();
        let mut uses = vec![0usize; self.insts.len()];
        for block in &self.blocks {
            for &id in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(i) = v {
                        uses[i as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                uses[i as usize] += 1;
            }
        }

        let mut changed = false;
        let mut remaining = MAX_GATES_PER_SHADER;
        let orig_blocks = self.blocks.len();
        for b in 0..orig_blocks {
            if remaining == 0 {
                break;
            }
            if self.blocks[b].term.is_none() {
                continue;
            }
            let body = &self.blocks[b].body;
            let mut best: Option<(u32, Gate)> = None;
            let mut start = 0;
            while start < body.len() {
                let Op::Select(cond @ V::Inst(_), _, _) = self.insts[body[start] as usize].op else {
                    start += 1;
                    continue;
                };
                let mut end = start + 1;
                while end < body.len()
                    && end - start < MAX_GROUP_SELECTS
                    && matches!(self.insts[body[end] as usize].op, Op::Select(c, ..) if c == cond)
                {
                    end += 1;
                }
                let types_ok = body[start..end].iter().all(|&id| {
                    matches!(
                        self.types[self.insts[id as usize].ty.0 as usize],
                        TypeDef::Int(32) | TypeDef::Int(1) | TypeDef::Float
                    )
                });
                if types_ok && (!native
                    || matches!(self.blocks[b].term, Some(Term::CondBr(c, ..)) if c == cond)
                    || self.defined_coord(cond, 10))
                {
                    for take_true in [true, false] {
                        if let Some((moved, stats)) =
                            self.private_material_arm(body, start, end, take_true, &uses, &effects)
                        {
                            if native && moved.iter().any(|&i| {
                                matches!(&self.insts[i as usize].op, Op::Call(f, _)
                                    if self.funcs[*f as usize].name.starts_with("dx.op.textureGather"))
                            }) {
                                continue;
                            }
                            if best.as_ref().is_none_or(|(c, _)| stats.cost > *c) {
                                best = Some((
                                    stats.cost,
                                    Gate { condition: cond, take_true, start, end, moved },
                                ));
                            }
                        }
                    }
                }
                start = end;
            }
            if let Some((_, gate)) = best {
                self.split_material_arm(b, gate, native);
                remaining -= 1;
                changed = true;
            }
        }
        changed
    }

    fn safe_speculative_op(&self, id: u32, effects: &[Effect]) -> Option<(u32, bool, bool)> {
        if matches!(self.class(effects, id), Effect::Writes | Effect::Lanes) {
            return None;
        }
        match &self.insts[id as usize].op {
            Op::Bin(Bin::SDiv | Bin::UDiv | Bin::URem, ..) => Some((2, false, false)),
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..) => {
                Some((1, false, false))
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                if dx_is(short, "textureLoad")
                    || dx_is(short, "sampleLevel")
                    || dx_is(short, "sampleCmpLevelZero")
                    || dx_is(short, "textureGather")
                    || dx_is(short, "textureGatherCmp")
                {
                    return Some((10, true, true));
                }
                if dx_is(short, "rawBufferLoad") || dx_is(short, "bufferLoad") {
                    return Some((4, false, true));
                }
                if dx_is(short, "cbufferLoadLegacy") || dx_is(short, "cbufferLoad") {
                    return Some((2, false, true));
                }
                if matches!(
                    short,
                    "createHandleFromBinding"
                        | "createHandleFromHeap"
                        | "annotateHandle"
                        | "getDimensions"
                ) {
                    return Some((1, false, false));
                }
                if dx_is(short, "dot2") || dx_is(short, "dot3") || dx_is(short, "dot4")
                    || short == "tertiary.f32"
                {
                    return Some((2, false, false));
                }
                if short == "unary.f32" {
                    let code = args.first().and_then(|&v| self.int_k(v)).map(|(_, k)| k);
                    if matches!(code, Some(83..=86)) {
                        return None;
                    }
                    let cost = if matches!(code, Some(12..=25)) { 2 } else { 1 };
                    return Some((cost, false, false));
                }
                if dx_is(short, "binary.f32")
                    || short == "unary.i32"
                    || short == "binary.i32"
                    || short == "tertiary.i32"
                    || short == "unaryBits.i32"
                    || dx_is(short, "isSpecialFloat")
                    || dx_is(short, "legacyF16ToF32")
                    || dx_is(short, "legacyF32ToF16")
                    || dx_is(short, "makeDouble")
                    || dx_is(short, "splitDouble")
                {
                    return Some((1, false, false));
                }
                None
            }
            _ => None,
        }
    }

    fn private_material_arm(
        &self,
        body: &[u32],
        start: usize,
        end: usize,
        take_true: bool,
        uses: &[usize],
        effects: &[Effect],
    ) -> Option<(Vec<u32>, ConeStats)> {
        let mut needed: FxHashMap<u32, usize> = FxHashMap::default();
        for &id in &body[start..end] {
            let Op::Select(_, t, f) = self.insts[id as usize].op else {
                return None;
            };
            if [t, f]
                .iter()
                .any(|v| matches!(v, V::Inst(i) if body[start..end].contains(i)))
            {
                return None;
            }
            let chosen = if take_true { t } else { f };
            if let V::Inst(src) = chosen {
                *needed.entry(src).or_default() += 1;
            }
        }
        if needed.is_empty() {
            return None;
        }
        let mut moved = Vec::new();
        let mut cost = 0u32;
        let mut tex_ops = 0u32;
        let mut mem_ops = 0u32;
        for &id in body[..start].iter().rev().take(MAX_SCAN_BACK) {
            let Some((op_cost, is_tex, is_mem)) = self.safe_speculative_op(id, effects) else {
                break;
            };
            if needed.get(&id) != Some(&uses[id as usize]) {
                continue;
            }
            moved.push(id);
            cost = cost.saturating_add(op_cost);
            tex_ops += u32::from(is_tex);
            mem_ops += u32::from(is_mem);
            for_each_operand(&self.insts[id as usize].op, |v| {
                if let V::Inst(src) = v {
                    *needed.entry(src).or_default() += 1;
                }
            });
        }
        let stats = ConeStats {
            cost,
            tex_ops,
            mem_ops,
            insts: moved.len(),
        };
        let worthwhile = stats.cost >= WAVE_SKIP_MIN_COST
            && (stats.tex_ops >= 1 || stats.mem_ops >= 3 || stats.insts >= WAVE_SKIP_MIN_PURE_INSTS);
        if !worthwhile {
            return None;
        }
        moved.reverse();
        Some((moved, stats))
    }

    fn split_material_arm(&mut self, b: usize, gate: Gate, native: bool) {
        let arm = self.new_block();
        let join = self.new_block();
        let mut body = std::mem::take(&mut self.blocks[b].body);
        self.blocks[join].body = body.split_off(gate.end);
        let selects = body.split_off(gate.start);
        let mut moving = gate.moved.iter().copied().peekable();
        body.retain(|id| moving.next_if_eq(id).is_none());
        self.blocks[b].body = body;
        self.blocks[arm].body = gate.moved;

        let term = self.blocks[b].term.take();
        for &succ in successors(term).iter() {
            for &phi in &self.blocks[succ].phis {
                if let Op::Phi(ref mut incoming) = self.insts[phi as usize].op {
                    for (_, pred) in incoming {
                        if *pred == b {
                            *pred = join;
                        }
                    }
                }
            }
        }
        self.blocks[join].term = term;
        self.blocks[arm].term = Some(Term::Br(join));

        if native {
            let (yes, no) = if gate.take_true { (arm, join) } else { (join, arm) };
            self.blocks[b].term = Some(Term::CondBr(gate.condition, yes, no));
            for &id in &selects {
                let Op::Select(_, t, f) = self.insts[id as usize].op else { unreachable!() };
                let (chosen, bypass) = if gate.take_true { (t, f) } else { (f, t) };
                self.insts[id as usize].op = Op::Phi(vec![(chosen, arm), (bypass, b)]);
            }
            self.blocks[join].phis = selects;
            return;
        }

        let i1_ty = self.int(1);
        let i32_ty = self.int(32);
        let vote_pred = if gate.take_true {
            gate.condition
        } else {
            let true_v = self.bool(true);
            let not_id = self.insts.len() as u32;
            self.insts.push(Inst {
                ty: i1_ty,
                op: Op::Bin(Bin::Xor, gate.condition, true_v),
            });
            self.blocks[b].body.push(not_id);
            V::Inst(not_id)
        };
        let sig = self.func_ty(i1_ty, vec![i32_ty, i1_ty]);
        self.ptr(sig);
        let V::Func(f_any) = self.function("dx.op.waveAnyTrue", sig, Some(Attr::NoUnwind), false)
        else {
            unreachable!()
        };
        let op_any = self.i32(113);
        let any_id = self.insts.len() as u32;
        self.insts.push(Inst {
            ty: i1_ty,
            op: Op::Call(f_any, vec![op_any, vote_pred]),
        });
        self.blocks[b].body.push(any_id);
        self.blocks[b].term = Some(Term::CondBr(V::Inst(any_id), arm, join));

        for &id in &selects {
            let ty = self.insts[id as usize].ty;
            let Op::Select(cond, t, f) = self.insts[id as usize].op else {
                unreachable!()
            };
            let bypass = if gate.take_true { f } else { t };
            let arm_sel_id = self.insts.len() as u32;
            self.insts.push(Inst {
                ty,
                op: Op::Select(cond, t, f),
            });
            self.blocks[arm].body.push(arm_sel_id);
            self.insts[id as usize].op = Op::Phi(vec![(V::Inst(arm_sel_id), arm), (bypass, b)]);
        }
        self.blocks[join].phis = selects;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::pred;

    fn has_call(m: &Module, block: usize, want: &str) -> usize {
        m.blocks[block]
            .body
            .iter()
            .filter(|&&id| {
                matches!(&m.insts[id as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == want)
            })
            .count()
    }

    #[test]
    fn wave_fast_skip_emits_wave_any_true_and_preserves_mixed_lane_select() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let ptr_c = s.m.global("gc", s.t.i32, 3);
        let ptr_x = s.m.global("gx", s.t.f32, 3);
        let ptr_o0 = s.m.global("go0", s.t.f32, 3);
        let ptr_o1 = s.m.global("go1", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let c_val = s.m.load(b, ptr_c);
        let x = s.m.load(b, ptr_x);
        let sum_lane = s.m.bin(b, Bin::Add, c_val, lane);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, sum_lane, zero_i);
        let one = s.m.f32(1.0f32.to_bits());
        let mut acc = x;
        for _ in 0..16 {
            acc = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, one]);
        }
        let r0 = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 24, &[acc]);
        let r1 = s.m.bin(b, Bin::Mul, acc, one);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel0 = s.m.select(b, cond, r0, zero_f);
        let sel1 = s.m.select(b, cond, r1, zero_f);
        s.m.store(b, ptr_o0, sel0);
        s.m.store(b, ptr_o1, sel1);
        s.m.terminate(b, Term::Ret);

        let before_blocks = s.m.blocks.len();
        assert!(s.m.guard_material_work());
        assert_eq!(s.m.blocks.len(), before_blocks + 2, "expected arm + join blocks");
        assert_eq!(has_call(&s.m, b, "dx.op.waveAnyTrue"), 1, "per-lane gate must emit dx.op.waveAnyTrue");
        let arm = before_blocks;
        let arm_selects = s.m.blocks[arm]
            .body
            .iter()
            .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(c, _, _) if c == cond))
            .count();
        assert_eq!(arm_selects, 2, "arm must preserve per-lane selects for mixed waves");
        let join = before_blocks + 1;
        assert_eq!(s.m.blocks[join].phis.len(), 2);
    }

    #[test]
    fn native_false_arm_branches_directly_and_rejects_undefined_predicates() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let out = s.m.global("out", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let zero = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, lane, zero);
        let width = s.m.i32(32);
        let bad = s.m.bin(b, Bin::Shl, lane, width);
        assert!(!s.m.defined_coord(bad, 10));
        let x = s.m.load(b, out);
        let mut acc = x;
        for _ in 0..24 {
            acc = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, x]);
        }
        let sel = s.m.select(b, cond, x, acc);
        s.m.store(b, out, sel);
        s.m.terminate(b, Term::Ret);
        let arm = s.m.blocks.len();
        let join = arm + 1;
        assert!(s.m.guard_private_work(true));
        assert!(matches!(s.m.blocks[b].term, Some(Term::CondBr(c, t, f)) if (c,t,f) == (cond,join,arm)));
        assert_eq!(has_call(&s.m, b, "dx.op.waveAnyTrue"), 0);
        let V::Inst(i) = sel else { unreachable!() };
        assert!(matches!(&s.m.insts[i as usize].op, Op::Phi(v) if v == &[(acc, arm), (x, b)]));
    }

    #[test]
    fn inverted_polarity_wave_fast_skip_emits_xor_and_wave_any_true() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let ptr_x = s.m.global("ix", s.t.f32, 3);
        let ptr_o = s.m.global("io", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::EQ, lane, zero_i);
        let x = s.m.load(b, ptr_x);
        let one = s.m.f32(1.0f32.to_bits());
        let mut acc = x;
        for _ in 0..18 {
            acc = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, one]);
        }
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(b, cond, zero_f, acc);
        s.m.store(b, ptr_o, sel);
        s.m.terminate(b, Term::Ret);

        let before = s.m.blocks.len();
        assert!(s.m.guard_material_work());
        assert_eq!(s.m.blocks.len(), before + 2);
        let has_not = s.m.blocks[b]
            .body
            .iter()
            .any(|&id| matches!(s.m.insts[id as usize].op, Op::Bin(Bin::Xor, c, _) if c == cond));
        assert!(has_not, "false-arm wave skip must negate cond before waveAnyTrue");
        assert_eq!(has_call(&s.m, b, "dx.op.waveAnyTrue"), 1);
    }

    #[test]
    fn loop_lighting_gate_retargets_self_loop_phis_cleanly() {
        let mut s = crate::emit::shader::Shader::new(false);
        let entry = s.entry;
        let loop_b = s.m.new_block();
        let exit_b = s.m.new_block();
        let ptr_x = s.m.global("lx", s.t.f32, 3);
        let ptr_o = s.m.global("lo", s.t.f32, 3);
        let x = s.m.load(entry, ptr_x);
        let zero_i = s.m.i32(0);
        let one_i = s.m.i32(1);
        let four_i = s.m.i32(4);
        s.m.terminate(entry, Term::Br(loop_b));

        let iv_id = s.m.insts.len() as u32;
        s.m.insts.push(Inst { ty: s.t.i32, op: Op::Phi(vec![(zero_i, entry)]) });
        s.m.blocks[loop_b].phis.push(iv_id);
        let iv = V::Inst(iv_id);
        let lane = s.op(loop_b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let cond = s.m.cmp(loop_b, pred::NE, lane, iv);
        let one_f = s.m.f32(1.0f32.to_bits());
        let mut acc = x;
        for _ in 0..18 {
            acc = s.op(loop_b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, one_f]);
        }
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(loop_b, cond, acc, zero_f);
        s.m.store(loop_b, ptr_o, sel);
        let next_iv = s.m.bin(loop_b, Bin::Add, iv, one_i);
        let keep = s.m.cmp(loop_b, pred::IULT, next_iv, four_i);
        if let Op::Phi(ref mut inc) = s.m.insts[iv_id as usize].op {
            inc.push((next_iv, loop_b));
        }
        s.m.terminate(loop_b, Term::CondBr(keep, loop_b, exit_b));
        s.m.terminate(exit_b, Term::Ret);

        let before = s.m.blocks.len();
        assert!(s.m.guard_material_work());
        assert_eq!(s.m.blocks.len(), before + 2, "loop block must split");
        let join = before + 1;
        let Op::Phi(ref inc) = s.m.insts[iv_id as usize].op else { unreachable!() };
        assert!(inc.contains(&(zero_i, entry)));
        assert!(inc.contains(&(next_iv, join)));
        assert!(!inc.iter().any(|&(_, p)| p == loop_b));
    }

    #[test]
    fn side_effect_fence_blocks_moving_across_store() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let ptr_x = s.m.global("fx", s.t.f32, 3);
        let ptr_side = s.m.global("fside", s.t.f32, 3);
        let ptr_o = s.m.global("fo", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, lane, zero_i);
        let x = s.m.load(b, ptr_x);
        let one = s.m.f32(1.0f32.to_bits());
        let mut acc = x;
        for _ in 0..18 {
            acc = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, one]);
        }
        s.m.store(b, ptr_side, one);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(b, cond, acc, zero_f);
        s.m.store(b, ptr_o, sel);
        s.m.terminate(b, Term::Ret);

        let before = s.m.blocks.len();
        assert!(!s.m.guard_material_work());
        assert_eq!(s.m.blocks.len(), before, "store fence must block speculative motion");
    }

    #[test]
    fn derivative_opcode_blocks_hoisting_into_gate() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let ptr_x = s.m.global("dx", s.t.f32, 3);
        let ptr_o = s.m.global("do", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, lane, zero_i);
        let x = s.m.load(b, ptr_x);
        let one = s.m.f32(1.0f32.to_bits());
        let mut acc = x;
        for _ in 0..18 {
            acc = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, one]);
        }
        let ddx = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 83, &[acc]);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(b, cond, ddx, zero_f);
        s.m.store(b, ptr_o, sel);
        s.m.terminate(b, Term::Ret);

        let before = s.m.blocks.len();
        assert!(!s.m.guard_material_work());
        assert_eq!(s.m.blocks.len(), before, "derivative opcodes 83..=86 must never move into a gate");
    }
}
