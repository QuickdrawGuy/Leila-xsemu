pub mod drawing;

use super::bitcode::{Attr, Bin, V};
use super::container::SigElement;
use super::shader::Shader;
use crate::{Container, FourCC, ShaderError};
use std::cell::RefCell;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub name: String,
    pub index: u32,
    pub row: u32,
    pub col: u8,
    pub cols: u8,
    pub mode: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    pub row: u32,
    pub col: u8,
    pub of: [(u32, u8); 2],
}

impl Packed {
    fn name(&self) -> String {
        let [(r0, c0), (r1, c1)] = self.of;
        format!("HALVES_{r0}_{c0}_{r1}_{c1}_")
    }

    fn of_element(e: &SigElement) -> Option<Packed> {
        let mut n = e.name.strip_prefix("HALVES_")?.strip_suffix('_')?.split('_');
        let mut half = || Some((n.next()?.parse().ok()?, n.next()?.parse().ok()?));
        Some(Packed { row: e.row?, col: e.col, of: [half()?, half()?] })
    }

    fn element(&self) -> SigElement {
        let (kind, comp, interp) = (0, 5, 1);
        SigElement { name: self.name(), index: 0, kind, comp, interp, row: Some(self.row), col: self.col, cols: 1, usage: 1, half: false }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pairs {
    pub most: u32,
    pub row: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct How {
    pub ahead: bool,
    pub counts: bool,
}

enum Lean {
    Pixel(Vec<Packed>),
    Mesh(Vec<Read>, Pairs, How),
}

thread_local! {
    static LEAN: RefCell<Option<Lean>> = const { RefCell::new(None) };
}

fn with<R>(lean: Lean, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Lean>);
    impl Drop for Restore {
        fn drop(&mut self) {
            LEAN.replace(self.0.take());
        }
    }
    let _restore = Restore(LEAN.replace(Some(lean)));
    f()
}

pub fn pixel<R>(packed: &[Packed], f: impl FnOnce() -> R) -> R {
    with(Lean::Pixel(packed.to_vec()), f)
}

pub fn mesh<R>(reads: &[Read], pairs: Pairs, how: How, f: impl FnOnce() -> R) -> R {
    with(Lean::Mesh(reads.to_vec(), pairs, how), f)
}

pub(super) fn reads_ahead() -> bool {
    LEAN.with_borrow(|lean| matches!(lean, Some(Lean::Mesh(_, _, How { ahead: true, .. }))))
}

pub(super) fn own_counts() -> bool {
    LEAN.with_borrow(|lean| matches!(lean, Some(Lean::Mesh(_, _, How { counts: true, .. }))))
}

pub fn reads(dxil: &[u8]) -> Result<Vec<Read>, ShaderError> {
    let modes = match Container::parse(dxil)?.part(FourCC::PSV0) {
        Some(psv) => super::psv_interps(psv.data, true).unwrap_or_default(),
        None => Default::default(),
    };
    Ok(elements(dxil, FourCC::ISG1)?
        .into_iter()
        .filter(|e| e.kind == 0)
        .filter_map(|e| {
            let row = e.row?;
            let mode = modes.get(&(true, row, e.col, 0)).copied().unwrap_or(0);
            Some(Read { row, name: e.name, index: e.index, col: e.col, cols: e.cols, mode })
        })
        .collect())
}

pub fn free_row(dxil: &[u8]) -> Result<u32, ShaderError> {
    Ok(elements(dxil, FourCC::ISG1)?.iter().filter_map(|e| e.row).max().map_or(0, |r| r + 1))
}

pub fn packed(dxil: &[u8]) -> Result<Vec<Packed>, ShaderError> {
    Ok(elements(dxil, FourCC::OSG1)?.iter().filter_map(Packed::of_element).collect())
}

pub fn agree(mesh: &[u8], pixel: &[u8]) -> bool {
    let (Ok(out), Ok(taken)) = (elements(mesh, FourCC::OSG1), elements(pixel, FourCC::ISG1)) else { return false };
    taken.iter().filter(|e| e.kind == 0).all(|e| {
        out.iter().any(|o| {
            o.kind == 0
                && (o.index, o.row, o.comp) == (e.index, e.row, e.comp)
                && o.name.eq_ignore_ascii_case(&e.name)
                && o.col <= e.col
                && e.col + e.cols <= o.col + o.cols
        })
    })
}

#[derive(Debug, Clone, Copy)]
pub enum Form<'a> {
    Pixel(&'a [Packed]),
    Mesh(&'a [Read], Pairs, How),
}

impl Form<'_> {
    pub fn run<R>(self, f: impl FnOnce() -> R) -> R {
        match self {
            Form::Pixel(packed) => pixel(packed, f),
            Form::Mesh(reads, pairs, how) => mesh(reads, pairs, how, f),
        }
    }

    pub fn key(self) -> Vec<u8> {
        match self {
            Form::Pixel(packed) => pixel_key(packed),
            Form::Mesh(reads, pairs, how) => {
                let mut key = mesh_key(reads, pairs);
                for (is, what) in [(how.ahead, "reads ahead 1"), (how.counts, "own counts 1")] {
                    if is {
                        key.extend(what.as_bytes());
                    }
                }
                key
            }
        }
    }
}

fn mesh_key(reads: &[Read], pairs: Pairs) -> Vec<u8> {
    let mut out = [pairs.most.to_le_bytes(), pairs.row.to_le_bytes()].concat();
    for r in reads {
        out.extend((r.name.len() as u32).to_le_bytes());
        out.extend(r.name.as_bytes());
        out.extend(r.index.to_le_bytes());
        out.extend(r.row.to_le_bytes());
        out.extend([r.col, r.cols, r.mode]);
    }
    out
}

fn pixel_key(packed: &[Packed]) -> Vec<u8> {
    packed.iter().flat_map(|p| [&p.row.to_le_bytes()[..], &[p.col], p.name().as_bytes(), &[0]].concat()).collect()
}

pub fn would_declare(dxil: &[u8], reads: &[Read]) -> Option<u32> {
    let kept = elements(dxil, FourCC::OSG1).ok()?.into_iter().map(|e| match (e.kind, e.row) {
        (_, None) => 0,
        (0, row) => {
            let same = |r: &&Read| r.index == e.index && r.name.eq_ignore_ascii_case(&e.name) && Some(r.row) == row;
            let r = reads.iter().find(same);
            r.map_or(0, |r| u32::from((r.col + r.cols).min(e.col + e.cols).saturating_sub(r.col.max(e.col))))
        }
        _ => u32::from(e.cols),
    });
    Some(kept.sum())
}

pub const PROBE_MOST: u32 = 64;

pub fn probe(values: u32, reads: u32, ahead: bool) -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([128, 1, 1]);
    s.mesh = Some(super::shader::Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
    let of = |name: &str, kind, interp, row, cols: u32| {
        let usage = (1u8 << cols) - 1;
        SigElement { name: name.into(), index: 0, kind, comp: 9, interp, row: Some(row), col: 0, cols: cols as u8, usage, half: false }
    };
    s.outputs.push(of("SV_Position", 3, 4, 0, 4));
    let mut left = values.clamp(4, PROBE_MOST) - 4;
    for row in 1.. {
        if left == 0 {
            break;
        }
        s.outputs.push(SigElement { index: row, ..of("V", 0, 2, row, left.min(4)) });
        left -= left.min(4);
    }
    let handle = s.root_srv_handle(0);
    let (b, void, i32t, f32t) = (s.entry, s.t.void, s.t.i32, s.t.f32);
    let zero = s.m.i32(0);
    let lane = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
    let group = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
    let all = s.m.i32(128);
    s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[all, all]);
    let (times, mask) = (s.m.i32(68), s.m.i32(0xffc));
    let ret = s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
    let mut x = s.m.bin(b, Bin::Add, lane, group);
    x = s.m.bin(b, Bin::Mul, x, times);
    for _ in 0..reads {
        let at = s.m.bin(b, Bin::And, x, mask);
        let (none, one, four) = (s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
        let got = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &[handle, at, none, one, four]);
        let got = s.m.extract(b, got, 0);
        x = s.m.bin(b, Bin::Add, got, lane);
    }
    let value = s.m.cast(b, super::bitcode::Cast::UiToFp, x, f32t);
    let (two, one) = (s.m.f32(2f32.to_bits()), s.m.f32(1f32.to_bits()));
    let mut nth = 0;
    for (id, e) in s.outputs.clone().iter().enumerate() {
        for col in 0..e.cols {
            nth += 1;
            let scale = s.m.f32((nth as f32).to_bits());
            let v = match (id, col) {
                (0, 0) => two,
                (0, _) => one,
                _ => s.m.bin(b, Bin::Mul, value, scale),
            };
            let args = [s.m.i32(id as u32), zero, s.m.i8(col), v, lane];
            s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, STORE as u32, &args);
        }
    }
    let (first, second) = (s.m.i32(1), s.m.i32(2));
    s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[lane, zero, first, second]);
    s.m.terminate(b, super::bitcode::Term::Ret);
    let taken = |e: &SigElement| {
        let (name, mode) = (e.name.clone(), e.interp as u8);
        Some(Read { name, index: e.index, row: e.row?, col: e.col, cols: e.cols, mode })
    };
    let all: Vec<Read> = s.outputs.iter().filter_map(taken).collect();
    mesh(&all, Pairs::default(), How { ahead, counts: false }, || s.finish())
}

pub fn declared(dxil: &[u8]) -> Option<(u32, u32)> {
    let c = Container::parse(dxil).ok()?;
    let psv = c.part(FourCC::PSV0)?.data;
    let vertices = u16::from_le_bytes(psv.get(16..18)?.try_into().ok()?);
    let values = elements(dxil, FourCC::OSG1).ok()?.iter().filter(|e| e.row.is_some()).map(|e| u32::from(e.cols)).sum();
    Some((vertices.into(), values))
}

fn elements(dxil: &[u8], part: FourCC) -> Result<Vec<SigElement>, ShaderError> {
    match Container::parse(dxil)?.part(part) {
        Some(part) => super::signature(part.data),
        None => Ok(Vec::new()),
    }
}

pub(super) type Kept = Option<(u32, u8, u8)>;

fn cut(elements: &mut Vec<SigElement>, keep: impl Fn(usize, &SigElement) -> Option<(u8, u8)>) -> Vec<Kept> {
    let mut map = Vec::with_capacity(elements.len());
    let mut out = Vec::with_capacity(elements.len());
    for (id, e) in elements.iter().enumerate() {
        let Some((from, to)) = keep(id, e).filter(|&(from, to)| from < to && to <= e.cols) else {
            map.push(None);
            continue;
        };
        map.push(Some((out.len() as u32, from, to)));
        let mut e = e.clone();
        e.col += from;
        e.cols = to - from;
        e.usage = (e.usage >> from) & ((1 << e.cols) - 1);
        out.push(e);
    }
    *elements = out;
    map
}

pub(super) fn cut_outputs(s: &mut Shader) {
    if s.mesh.is_none() {
        return;
    }
    LEAN.with_borrow(|lean| {
        let Some(Lean::Mesh(reads, pairs, _)) = lean else { return };
        let read = |e: &SigElement| {
            reads.iter().find(|r| r.index == e.index && r.name.eq_ignore_ascii_case(&e.name) && Some(r.row) == e.row)
        };
        let map = cut(&mut s.outputs, |_, e| {
            if e.kind != 0 || e.row.is_none() {
                return Some((0, e.cols));
            }
            let r = read(e)?;
            let to = (r.col + r.cols).min(e.col + e.cols);
            Some((r.col.max(e.col) - e.col, to.saturating_sub(e.col)))
        });
        s.m.renumber_values(&[STORE], &map);
        if pairs.most > 0 {
            let may = s.outputs.iter().map(|e| e.kind == 0 && e.comp == 9 && read(e).is_some_and(|r| r.mode == 2)).collect();
            pack(s, may, *pairs);
        }
        s.drop_dead();
        s.name_strict_outputs();
    });
}

const STORE: i64 = 171;
const LOAD: i64 = 4;
const CORNER: i64 = 137;
const WIDEN: i64 = 131;

fn pack(s: &mut Shader, may: Vec<bool>, pairs: Pairs) {
    let mut halves = std::collections::HashMap::new();
    let mut groups = std::collections::HashMap::<(usize, V), usize>::new();
    let mut unknown = false;
    for b in 0..s.m.block_count() {
        for i in s.m.take_block(b) {
            s.m.keep(b, i);
            let Some(&[_, id, _, col, value, vertex]) = s.m.call_of(V::Inst(i), STORE) else { continue };
            let (Some(id), Some(col)) = (s.m.int_value(id), s.m.int_value(col)) else {
                unknown = true;
                continue;
            };
            let bits = s.m.call_of(value, WIDEN).map(|a| a[1]);
            let found = bits.filter(|_| !halves.contains_key(&(id as usize, col as u8))).map(|bits| (b, vertex, bits));
            if found.is_some() {
                *groups.entry((b, vertex)).or_default() += 1;
            }
            halves.insert((id as usize, col as u8), found);
        }
    }
    if unknown {
        return;
    }
    let Some((&(block, vertex), _)) = groups.iter().max_by_key(|&(&(b, _), &n)| (n, std::cmp::Reverse(b))) else { return };
    let half = |id: usize, col: u8| halves.get(&(id, col)).copied().flatten().filter(|h| (h.0, h.1) == (block, vertex)).map(|h| h.2);
    let mut all = Vec::new();
    for (id, e) in s.outputs.iter().enumerate().filter(|&(id, _)| may[id]) {
        all.extend((0..e.cols).rev().map_while(|col| Some((id, col, half(id, col)?))));
    }
    all.truncate((pairs.most as usize).min(all.len() / 2) * 2);
    let first = s.outputs.iter().filter_map(|e| e.row).max().map_or(0, |r| r + 1).max(pairs.row);
    if all.is_empty() || first as usize + all.len().div_ceil(8) > 32 {
        return;
    }
    let mut stays: Vec<u8> = s.outputs.iter().map(|e| e.cols).collect();
    for &(id, ..) in &all {
        stays[id] -= 1;
    }
    let whole = s.outputs.clone();
    let place = |id: usize, col: u8| (whole[id].row.unwrap_or_default(), whole[id].col + col);
    let map = cut(&mut s.outputs, |id, _| (stays[id] > 0).then_some((0, stays[id])));
    s.m.renumber_values(&[STORE], &map);
    for (n, two) in all.chunks_exact(2).enumerate() {
        let [lo, hi] = [two[0], two[1]];
        let p = Packed { row: first + n as u32 / 4, col: (n % 4) as u8, of: [place(lo.0, lo.1), place(hi.0, hi.1)] };
        let (low, by) = (s.m.i32(0xffff), s.m.i32(16));
        let x = s.m.bin(block, Bin::And, lo.2, low);
        let y = s.m.bin(block, Bin::Shl, hi.2, by);
        let bits = s.m.bin(block, Bin::Or, x, y);
        let args = [s.m.i32(s.outputs.len() as u32), s.m.i32(0), s.m.i8(0), bits, vertex];
        s.op(block, "storeVertexOutput.i32", Attr::NoUnwind, s.t.void, STORE as u32, &args);
        s.outputs.push(p.element());
    }
}

fn unpack(s: &mut Shader, packed: &[Packed]) {
    let mut of = std::collections::HashMap::new();
    for (n, p) in packed.iter().enumerate() {
        for (high, &(row, col)) in p.of.iter().enumerate() {
            let at = |e: &SigElement| e.kind == 0 && e.row == Some(row) && e.col <= col && col < e.col + e.cols;
            let Some(id) = s.inputs.iter().position(at) else { continue };
            if s.inputs[id].comp != 9 || s.inputs[id].interp != 2 {
                return;
            }
            of.insert((id as i64, i64::from(col - s.inputs[id].col)), (n, high == 1));
        }
        if s.inputs.iter().any(|e| e.row == Some(p.row)) {
            return;
        }
    }
    let Some(others) = s.m.value_columns(&[87, 88, 89, CORNER], s.inputs.len()) else { return };
    if of.keys().any(|&(id, col)| others[id as usize] >> col & 1 != 0) {
        return;
    }
    let weights = |e: &SigElement| e.kind == 28;
    let bary = match s.inputs.iter().position(|e| weights(e) && e.interp == 2 && e.row.is_none() && e.cols == 3) {
        Some(id) => id,
        None => {
            let index = s.inputs.iter().filter(|e| weights(e)).count() as u32;
            if index >= 2 {
                return;
            }
            let (kind, comp, interp) = (28, 9, 2);
            let name = "SV_Barycentrics".into();
            s.inputs.push(SigElement { name, index, kind, comp, interp, row: None, col: 0, cols: 3, usage: 0, half: false });
            s.inputs.len() - 1
        }
    };
    s.inputs[bary].usage |= 0b110;
    s.flags |= super::shader::flags::BARYCENTRICS;
    let base = s.inputs.len();
    s.inputs.extend(packed.iter().map(Packed::element));
    let (f32t, i32t) = (s.t.f32, s.t.i32);
    let mut swaps = Vec::new();
    for b in 0..s.m.block_count() {
        let body = s.m.take_block(b);
        let mut shares = None;
        let mut corners = std::collections::HashMap::new();
        for i in body {
            let which = s.m.call_of(V::Inst(i), LOAD).and_then(|a| Some((s.m.int_value(a[1])?, s.m.int_value(a[3])?)));
            let Some(&(n, high)) = which.and_then(|w| of.get(&w)) else {
                s.m.keep(b, i);
                continue;
            };
            let zero = s.m.i32(0);
            let none = s.m.undef(i32t);
            let [y, z] = *shares.get_or_insert_with(|| {
                [1, 2].map(|k| {
                    let args = [s.m.i32(bary as u32), zero, s.m.i8(k), none];
                    s.op(b, "loadInput.f32", Attr::ReadNone, f32t, LOAD as u32, &args)
                })
            });
            let at = *corners.entry(n).or_insert_with(|| {
                [0, 1, 2].map(|k| {
                    let args = [s.m.i32((base + n) as u32), zero, s.m.i8(0), s.m.i8(k)];
                    s.op(b, "attributeAtVertex.i32", Attr::ReadNone, i32t, CORNER as u32, &args)
                })
            });
            let [f0, f1, f2] = at.map(|bits| {
                let bits = if high {
                    let by = s.m.i32(16);
                    s.m.bin(b, Bin::LShr, bits, by)
                } else {
                    let low = s.m.i32(0xffff);
                    s.m.bin(b, Bin::And, bits, low)
                };
                s.op(b, "legacyF16ToF32", Attr::ReadNone, f32t, WIDEN as u32, &[bits])
            });
            let d1 = s.m.bin(b, Bin::Sub, f1, f0);
            let d2 = s.m.bin(b, Bin::Sub, f2, f0);
            let sum = s.op(b, "tertiary.f32", Attr::ReadNone, f32t, 46, &[y, d1, f0]);
            let sum = s.op(b, "tertiary.f32", Attr::ReadNone, f32t, 46, &[z, d2, sum]);
            swaps.push((i, sum));
        }
    }
    s.m.read_instead(&swaps);
    s.m.drop_unused_functions();
}

pub(super) fn cut_inputs(s: &mut Shader) {
    if !s.pixel {
        return;
    }
    let Some(packed) = LEAN.with_borrow(|lean| if let Some(Lean::Pixel(p)) = lean { Some(p.clone()) } else { None }) else {
        return;
    };
    if !packed.is_empty() {
        unpack(s, &packed);
    }
    const READS: [i64; 5] = [LOAD, 87, 88, 89, CORNER];
    let Some(live) = s.m.value_columns(&READS, s.inputs.len()) else { return };
    for (e, &live) in s.inputs.iter_mut().zip(&live) {
        if e.kind == 0 && e.row.is_some() {
            e.usage = live;
        }
    }
    let map = cut(&mut s.inputs, |id, e| {
        if e.kind != 0 || e.row.is_none() {
            return Some((0, e.cols));
        }
        let live = live[id];
        (live != 0).then(|| (live.trailing_zeros() as u8, 8 - live.leading_zeros() as u8))
    });
    s.m.renumber_values(&READS, &map);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(name: &str, kind: u8, row: u32, cols: u8, usage: u8) -> SigElement {
        SigElement { name: name.into(), index: 0, kind, comp: 9, interp: 2, row: Some(row), col: 0, cols, usage, half: false }
    }

    #[test]
    fn a_cut_keeps_registers_and_moves_columns() {
        let mut all = vec![element("SV_Position", 3, 0, 4, 15), element("A", 0, 1, 4, 6), element("B", 0, 2, 2, 0), element("C", 0, 3, 3, 7)];
        let map = cut(&mut all, |_, e| match &*e.name {
            "A" => Some((1, 3)),
            "B" => None,
            _ => Some((0, e.cols)),
        });
        assert_eq!(map, [Some((0, 0, 4)), Some((1, 1, 3)), None, Some((2, 0, 3))]);
        assert_eq!((all[1].row, all[1].col, all[1].cols, all[1].usage), (Some(1), 1, 2, 3));
        assert_eq!((all[2].row, all.len()), (Some(3), 3));
    }

    #[test]
    fn the_key_tells_columns_apart() {
        let key = |col, cols, pairs| mesh_key(&[Read { name: "A".into(), index: 0, row: 1, col, cols, mode: 2 }], Pairs { most: pairs, row: 0 });
        assert_ne!(key(0, 2, 0), key(1, 2, 0));
        assert_ne!(key(0, 2, 0), key(0, 3, 0));
        assert_ne!(key(0, 2, 0), key(0, 2, 1));
        assert!(pixel_key(&[]).is_empty());
    }

    #[test]
    fn the_setting_ends_with_the_call() {
        pixel(&[], || {
            mesh(&[], Pairs::default(), How::default(), || assert!(LEAN.with_borrow(|l| matches!(l, Some(Lean::Mesh(..))))));
            assert!(LEAN.with_borrow(|l| matches!(l, Some(Lean::Pixel(_)))));
        });
        assert!(LEAN.with_borrow(|l| l.is_none()));
    }

    fn pair() -> (Vec<u8>, Vec<u8>) {
        use super::super::bitcode::{Attr, Term};
        use super::super::shader::Mesh;
        let values = [element("SV_Position", 3, 0, 4, 15), element("A", 0, 1, 3, 7), element("B", 0, 2, 2, 3)];
        let mut m = Shader::new(false);
        m.threads = Some([128, 1, 1]);
        m.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
        m.outputs = values.to_vec();
        let (b, void, i32t) = (m.entry, m.t.void, m.t.i32);
        let (n, z) = (m.m.i32(128), m.m.i32(0));
        m.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, n]);
        let lane = m.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        for (id, e) in values.iter().enumerate() {
            for col in 0..e.cols {
                let args = [m.m.i32(id as u32), z, m.m.i8(col), m.m.f32((id as f32 + 1.0).to_bits()), lane];
                m.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
            }
        }
        m.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[lane, z, z, z]);
        m.m.terminate(b, Term::Ret);
        let mut p = Shader::new(true);
        p.inputs = values[1..].to_vec();
        p.outputs = vec![SigElement { kind: 16, interp: 0, ..element("SV_Target", 16, 0, 4, 15) }];
        let (b, f32t, void) = (p.entry, p.t.f32, p.t.void);
        let (z, none) = (p.m.i32(0), p.m.undef(p.t.i32));
        let one = p.m.i8(1);
        let x = p.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[z, z, one, none]);
        for col in 0..4 {
            let args = [z, z, p.m.i8(col), x];
            p.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
        }
        p.m.terminate(b, Term::Ret);
        (m.finish(), p.finish())
    }

    #[test]
    fn a_pair_agrees_on_what_is_read_and_both_are_valid() {
        let (whole_mesh, whole_pixel) = pair();
        assert_eq!(declared(&whole_mesh), Some((128, 9)));
        assert_eq!(reads(&whole_pixel).unwrap().len(), 2);
        let mut lean_pixel = pixel(&[], pair).1;
        let taken = reads(&lean_pixel).unwrap();
        assert_eq!(taken, [Read { name: "A".into(), index: 0, row: 1, col: 1, cols: 1, mode: 2 }]);
        let mut lean_mesh = mesh(&taken, Pairs::default(), How::default(), pair).0;
        assert_eq!(declared(&lean_mesh), Some((128, 5)));
        let handed = elements(&lean_mesh, FourCC::OSG1).unwrap();
        assert_eq!((handed[1].row, handed[1].col, handed[1].cols), (Some(1), 1, 1));
        use super::super::validator::Validator;
        if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
            v.validate(&mut lean_mesh).expect("the mesh program");
            v.validate(&mut lean_pixel).expect("the pixel program");
        }
        assert_eq!(pair(), (whole_mesh, whole_pixel), "nothing of it stays for the next translation");
    }

    fn halves() -> (Vec<u8>, Vec<u8>) {
        use super::super::bitcode::Term;
        use super::super::shader::Mesh;
        let values = [element("SV_Position", 3, 0, 4, 15), element("A", 0, 1, 4, 15), element("B", 0, 2, 2, 3)];
        let mut m = Shader::new(false);
        m.threads = Some([3, 1, 1]);
        m.mesh = Some(Mesh { max_vertices: 3, max_primitives: 1, topology: 2 });
        m.outputs = values.to_vec();
        let (b, void, i32t, f32t) = (m.entry, m.t.void, m.t.i32, m.t.f32);
        let (n, one, two, z) = (m.m.i32(3), m.m.i32(1), m.m.i32(2), m.m.i32(0));
        m.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, one]);
        let lane = m.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let is = |m: &mut Shader, k: V, yes: f32, no: f32| {
            let c = m.m.cmp(b, super::super::bitcode::pred::EQ, lane, k);
            let (y, n) = (m.m.f32(yes.to_bits()), m.m.f32(no.to_bits()));
            m.m.select(b, c, y, n)
        };
        let place = [is(&mut m, one, 9.0, -1.0), is(&mut m, two, 9.0, -1.0), m.m.f32(0.5f32.to_bits()), is(&mut m, two, 3.0, 1.0)];
        for (id, e) in values.iter().enumerate() {
            for col in 0..e.cols {
                let v = match (id, col) {
                    (0, _) => place[col as usize],
                    (1, 0) => is(&mut m, one, 7.25, 0.125),
                    _ => {
                        let (by, base) = (m.m.i32(0x111 * (u32::from(col) + 1)), m.m.i32(0xabcd_3400 + 64 * id as u32));
                        let x = m.m.bin(b, Bin::Mul, lane, by);
                        let x = m.m.bin(b, Bin::Add, x, base);
                        m.op(b, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[x])
                    }
                };
                let args = [m.m.i32(id as u32), z, m.m.i8(col), v, lane];
                m.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
            }
        }
        let (write, end) = (m.m.new_block(), m.m.new_block());
        let c = m.m.cmp(b, super::super::bitcode::pred::EQ, lane, z);
        m.m.terminate(b, Term::CondBr(c, write, end));
        m.op(write, "emitIndices", Attr::NoUnwind, void, 169, &[z, z, one, two]);
        m.m.terminate(write, Term::Br(end));
        m.m.terminate(end, Term::Ret);
        let mut p = Shader::new(true);
        p.inputs = values[1..].to_vec();
        p.outputs = (0..2).map(|k| SigElement { index: k, kind: 16, interp: 0, ..element("SV_Target", 16, k, 4, 15) }).collect();
        let (b, f32t, void) = (p.entry, p.t.f32, p.t.void);
        let (z, none) = (p.m.i32(0), p.m.undef(p.t.i32));
        for (n, (id, col)) in [(0, 0), (0, 1), (0, 2), (0, 3), (1, 0), (1, 1), (0, 1), (1, 1)].into_iter().enumerate() {
            let args = [p.m.i32(id), z, p.m.i8(col), none];
            let x = p.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &args);
            let args = [p.m.i32(n as u32 / 4), z, p.m.i8(n as u8 % 4), x];
            p.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
        }
        p.m.terminate(b, Term::Ret);
        (m.finish(), p.finish())
    }

    fn valid(programs: &mut [&mut Vec<u8>]) {
        use super::super::validator::Validator;
        if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
            for (n, p) in programs.iter_mut().enumerate() {
                v.validate(p).unwrap_or_else(|e| panic!("program {n}: {e:?}"));
            }
        }
    }

    #[test]
    fn pairs_are_as_many_as_asked_for_and_the_two_agree() {
        let read = reads(&pixel(&[], halves).1).unwrap();
        for (pairs, values, left) in [(0, 10, 2), (1, 9, 2), (2, 8, 2), (9, 8, 2)] {
            let mut m = mesh(&read, Pairs { most: pairs, row: 0 }, How::default(), halves).0;
            let two = packed(&m).unwrap();
            assert_eq!((declared(&m), two.len() as u32), (Some((3, values)), 10 - values));
            let mut p = pixel(&two, halves).1;
            assert!(agree(&m, &p), "{pairs} pairs");
            assert_eq!(agree(&m, &pixel(&[], halves).1), two.is_empty(), "the whole one reads what is gone");
            let kept = reads(&p).unwrap().into_iter().filter(|r| r.mode == 2).count();
            assert!(kept <= left);
            valid(&mut [&mut m, &mut p]);
        }
        let all = packed(&mesh(&read, Pairs { most: 9, row: 3 }, How::default(), halves).0).unwrap();
        assert_eq!(all[0].of, [(1, 3), (1, 2)], "from an element's end");
        assert_eq!(all[1].of, [(1, 1), (2, 1)]);
        assert_eq!(all[0].row, 3, "in a register of its own");
        let on = packed(&mesh(&read, Pairs { most: 1, row: 7 }, How::default(), halves).0).unwrap();
        assert_eq!(on[0].row, 7, "behind the pixel program's own");
        assert_eq!(free_row(&halves().1).unwrap(), 3);
        assert_eq!(would_declare(&halves().0, &read[..1]), Some(8));
    }

    #[test]
    fn what_stays_is_the_plain_programs_code() {
        let (whole, _) = pair();
        let same = mesh(&reads(&pair().1).unwrap(), Pairs::default(), How::default(), pair).0;
        assert_eq!(same, whole, "nothing to take out: the same program");
    }

    #[test]
    fn the_probe_is_valid_and_declares_what_it_says() {
        for values in [4, 5, 24, 47, 64] {
            let mut p = probe(values, 8, false);
            assert_eq!(declared(&p), Some((128, values)));
            valid(&mut [&mut p]);
        }
    }

    #[test]
    fn the_probe_reads_ahead_where_waves_are_of_32_lanes() {
        use super::super::lower::TEST_HOST_WAVE32;
        struct Reset(Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _reset = Reset(TEST_HOST_WAVE32.replace(Some(true)));
        let (mut after, mut ahead) = (probe(24, 8, false), probe(24, 8, true));
        assert_ne!(after, ahead);
        assert_eq!([&after, &ahead].map(|p| declared(p)), [Some((128, 24)); 2]);
        valid(&mut [&mut after, &mut ahead]);
        TEST_HOST_WAVE32.set(Some(false));
        assert_eq!(probe(24, 8, false), probe(24, 8, true), "waves of 64 stay as they are");
    }
}
