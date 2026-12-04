use std::collections::{HashMap, HashSet};

use crate::gfx10::{Fields, Operand};
use crate::ir::{Program, Reg, Value};
use crate::structure::{Bool, Meets, Structured};

pub(crate) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_GUARD_LIVENESS").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(crate) static LAST: std::cell::RefCell<(Vec<usize>, Vec<(usize, u16, bool)>)> =
        const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
    pub(crate) static TRACE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static TRACING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

macro_rules! trace {
    ($($t:tt)*) => {
        #[cfg(test)]
        if TRACING.get() {
            eprintln!($($t)*);
        }
    };
}

#[derive(Debug, Clone, Copy)]
enum Use {
    Inst(usize, usize, Reg),
    Phi(usize, usize, usize),
}

const BUDGET: usize = 4096;

pub(super) fn cross_lane(inst: &crate::ir::Inst) -> bool {
    let name = inst.name();
    match &inst.fields {
        Fields::Valu(v) => {
            v.dpp.is_some()
                || name.contains("lane")
                || name.starts_with("v_movrel")
                || name.starts_with("v_swap")
                || name.starts_with("v_interp")
        }
        Fields::Ds { .. } => name.contains("swizzle") || name.contains("permute") || name.contains("gws"),
        Fields::Image { .. } => {
            let sampled = name.starts_with("image_sample") || name.starts_with("image_gather");
            let explicit = name.contains("_lz") || name.contains("_l_") || name.ends_with("_l") || name.contains("_d");
            sampled && !explicit
        }
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => false,
        Fields::Buffer { .. } | Fields::Flat { .. } => false,
        _ => true,
    }
}

fn writes_whole(inst: &crate::ir::Inst, reg: u16) -> bool {
    let Fields::Valu(v) = &inst.fields else { return false };
    let name = inst.name();
    if v.dpp.is_some()
        || v.sdwa.is_some()
        || v.opsel != 0
        || name.contains("16")
        || name.contains("lane")
        || name.contains("mac")
        || name.contains("dot")
        || name.starts_with("v_movrel")
        || name.starts_with("v_swap")
        || name.starts_with("v_interp")
    {
        return false;
    }
    let Some(Operand::Vector { reg: d, dwords }) = v.dst else { return false };
    if !(d..d.saturating_add(u16::from(dwords.max(1)))).contains(&reg) {
        return false;
    }
    !v.src.iter().any(|op| match *op {
        Operand::Vector { reg: s, dwords } => (s..s.saturating_add(u16::from(dwords.max(1)))).contains(&reg),
        _ => false,
    })
}

pub(super) fn free_writes(p: &Program, st: &Structured) -> HashSet<Value> {
    if !on() {
        return HashSet::new();
    }
    free_writes_of(p, st)
}

pub(super) fn free_writes_of(p: &Program, st: &Structured) -> HashSet<Value> {
    let n = p.blocks.len();
    let mut rpo = vec![usize::MAX; n];
    for (k, b) in crate::ir::reverse_postorder(&p.blocks).into_iter().enumerate() {
        rpo[b] = k;
    }
    let mut uses: HashMap<Value, Vec<Use>> = HashMap::new();
    for (b, block) in p.blocks.iter().enumerate() {
        for (k, phi) in block.phis.iter().enumerate() {
            for (at, &a) in phi.args.iter().enumerate() {
                uses.entry(a).or_default().push(Use::Phi(b, k, at));
            }
        }
        for (i, inst) in block.insts.iter().enumerate() {
            for &(reg, v) in &inst.reads {
                uses.entry(v).or_default().push(Use::Inst(b, i, reg));
            }
        }
    }
    let mut meets = Meets::default();
    let mut free = HashSet::new();
    #[cfg(test)]
    let mut seen: Vec<(usize, u16, bool)> = Vec::new();
    for (b, block) in p.blocks.iter().enumerate() {
        if rpo[b] == usize::MAX {
            continue;
        }
        for (i, inst) in block.insts.iter().enumerate() {
            let Some(g) = st.guards.get(b).and_then(|g| g.get(i)).copied().flatten() else { continue };
            let Fields::Valu(v) = &inst.fields else { continue };
            let name = inst.name();
            if v.dpp.is_some() || name.contains("lane") || name.starts_with("v_movrel") || name.starts_with("v_swap") {
                continue;
            }
            for &(reg, w) in &inst.writes {
                if !matches!(reg, Reg::V(_)) {
                    continue;
                }
                let mut budget = BUDGET;
                #[cfg(test)]
                TRACING.set(TRACE.get() == Some(inst.machine.offset));
                trace!("keep_old: write {:#x} {reg:?} guard {g:?}", inst.machine.offset);
                let ok = unread(p, st, &uses, &rpo, w, &[(g, false)], &mut budget, &mut meets);
                if ok {
                    free.insert(w);
                }
                #[cfg(test)]
                if let Reg::V(r) = reg {
                    seen.push((inst.machine.offset, r, ok));
                }
            }
        }
    }
    #[cfg(test)]
    LAST.set((p.blocks.iter().map(|b| b.offset).collect(), seen));
    free
}

#[allow(clippy::too_many_arguments)]
fn unread(
    p: &Program,
    st: &Structured,
    uses: &HashMap<Value, Vec<Use>>,
    rpo: &[usize],
    v: Value,
    bad: &[(Bool, bool)],
    budget: &mut usize,
    meets: &mut Meets,
) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    let Some(list) = uses.get(&v) else { return true };
    trace!("keep_old:  value {v:?} bad {bad:?}: {} uses", list.len());
    for &u in list {
        trace!("keep_old:   use {u:?} at {:#x}", match u {
            Use::Inst(b, i, _) => p.blocks[b].insts[i].machine.offset,
            Use::Phi(b, ..) => p.blocks[b].offset,
        });
        match u {
            Use::Phi(b, k, at) => {
                let block = &p.blocks[b];
                let Some(&pred) = block.preds.get(at) else { return false };
                if rpo[b] == usize::MAX || rpo[pred] == usize::MAX || rpo[b] <= rpo[pred] {
                    return false;
                }
                if !unread(p, st, uses, rpo, block.phis[k].value, bad, budget, meets) {
                    return false;
                }
            }
            Use::Inst(b, i, reg) => {
                let inst = &p.blocks[b].insts[i];
                if cross_lane(inst) {
                    return false;
                }
                let guard = st.guards.get(b).and_then(|g| g.get(i)).copied().flatten();
                let Reg::V(r) = reg else {
                    return false;
                };
                let result = inst.write(reg);
                if let Some(next) = result
                    && writes_whole(inst, r)
                {
                    let Some(g) = guard else { continue };
                    let mut more = bad.to_vec();
                    more.push((g, false));
                    if !unread(p, st, uses, rpo, next, &more, budget, meets) {
                        return false;
                    }
                    continue;
                }
                let mut runs = bad.to_vec();
                runs.push((st.reach[b], true));
                if let Some(g) = guard {
                    runs.push((g, true));
                }
                if st.bools.meet_seen(&runs, meets) {
                    trace!("keep_old:   a bad lane reads it: refused");
                    return false;
                }
                trace!("keep_old:   reader in lanes {:?} / {guard:?}: no bad lane", st.reach[b]);
                if let Some(next) = result
                    && guard.is_some()
                    && !unread(p, st, uses, rpo, next, bad, budget, meets)
                {
                    return false;
                }
            }
        }
    }
    true
}
