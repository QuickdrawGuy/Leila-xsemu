use std::collections::HashMap;

use crate::gfx10::{Fields, Operand};
use crate::ir::{Program, Reg};
use crate::structure::{Bool, Meets, Structured};

pub(crate) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LDS_BATCH").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(crate) static LAST: std::cell::RefCell<Vec<(usize, u8)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn one_half(p: &Program, st: &Structured, threads: [u32; 3]) -> HashMap<(usize, usize), u8> {
    let mut out = HashMap::new();
    if !on() || !p.wave64 || !threads[0].is_multiple_of(64) {
        return out;
    }
    let Some(&(_, v0)) = p.inputs.iter().find(|(r, _)| *r == Reg::V(0)) else {
        return out;
    };
    let mut tests: Vec<(Bool, u8)> = Vec::new();
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        let Fields::Valu(v) = &inst.fields else { continue };
        if !matches!(inst.name(), "v_cmp_eq_u32" | "v_cmp_eq_i32") || v.dpp.is_some() || v.sdwa.is_some() || v.neg != 0 || v.abs != 0 {
            continue;
        }
        let constant = |op: &Operand| match *op {
            Operand::Const(c) => crate::resource::inline(c),
            Operand::Literal(x) => Some(x),
            _ => None,
        };
        let thread = |op: &Operand| matches!(*op, Operand::Vector { reg: 0, .. }) && inst.read(Reg::V(0)) == Some(v0);
        let k = match v.src.as_slice() {
            [a, b, ..] if thread(b) => constant(a),
            [a, b, ..] if thread(a) => constant(b),
            _ => None,
        };
        let Some(k) = k else { continue };
        let Some(Operand::Scalar { code, .. }) = v.dst else { continue };
        let Some(low) = inst.write(Reg::S(code)) else { continue };
        let Some(&bit) = st.masks.get(&low) else { continue };
        tests.push((bit, (k % 64 / 32) as u8));
    }
    if tests.is_empty() {
        return out;
    }
    let mut meets = Meets::default();
    for (b, block) in p.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            let name = inst.name();
            if !matches!(inst.fields, Fields::Ds { gds: false, .. }) || name.starts_with("ds_swizzle") || name.contains("permute") {
                continue;
            }
            let mut runs = vec![(st.reach[b], true)];
            if let Some(g) = st.guards.get(b).and_then(|g| g.get(i)).copied().flatten() {
                runs.push((g, true));
            }
            for &(bit, half) in &tests {
                let mut not = runs.clone();
                not.push((bit, false));
                if !st.bools.meet_seen(&not, &mut meets) {
                    out.insert((b, i), half);
                    break;
                }
            }
        }
    }
    #[cfg(test)]
    LAST.set(out.iter().map(|(&(b, i), &h)| (p.blocks[b].insts[i].machine.offset, h)).collect());
    out
}
