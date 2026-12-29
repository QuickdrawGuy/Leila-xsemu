use super::super::bitcode::{Attr, Term, V};
use super::super::shader::{Mesh, Shader};
use super::*;

pub const BYTES: usize = 64 + 32 + 4 * 32;
pub const HALVES: usize = 6;

const CORNERS: u32 = 4;
const TRIANGLES: u32 = 2;

pub fn programs(pairs: bool) -> Option<[Vec<u8>; 2]> {
    if !pairs {
        return Some([mesh_program(), pixel_program()]);
    }
    let plain = pixel_program();
    let taken = reads(&plain).ok()?;
    let most = Pairs { most: HALVES as u32 / 2, row: free_row(&plain).ok()? };
    let made = mesh(&taken, most, How::default(), mesh_program);
    let two = packed(&made).ok().filter(|p| p.len() == HALVES / 2)?;
    let read = pixel(&two, pixel_program);
    agree(&made, &read).then_some([made, read])
}

fn values() -> [SigElement; 2] {
    let of = |index, row, cols: u8| {
        let usage = (1 << cols) - 1;
        SigElement { name: "V".into(), index, kind: 0, comp: 9, interp: 2, row: Some(row), col: 0, cols, usage, half: false }
    };
    [of(0, 1, 4), of(1, 2, 2)]
}

fn place(n: usize) -> (u32, u8) {
    (n as u32 / 4, n as u8 % 4)
}

fn mesh_program() -> Vec<u8> {
    let mut s = Shader::new(false);
    s.threads = Some([CORNERS, 1, 1]);
    s.mesh = Some(Mesh { max_vertices: CORNERS, max_primitives: TRIANGLES, topology: 2 });
    let (kind, interp) = (3, 4);
    let position = SigElement { name: "SV_Position".into(), index: 0, kind, interp, row: Some(0), cols: 4, usage: 15, ..values()[0].clone() };
    s.outputs = [vec![position], values().to_vec()].concat();
    let from = s.root_srv_handle(0);
    let (b, void, i32t, f32t) = (s.entry, s.t.void, s.t.i32, s.t.f32);
    let zero = s.m.i32(0);
    let lane = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
    let (n, m) = (s.m.i32(CORNERS), s.m.i32(TRIANGLES));
    s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, m]);
    let ints = s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
    let load = |s: &mut Shader, block: usize, first: u32, by: u32, name: &str, ret| -> V {
        let (by, first) = (s.m.i32(by), s.m.i32(first));
        let at = s.m.bin(block, Bin::Mul, lane, by);
        let at = s.m.bin(block, Bin::Add, at, first);
        let (none, all, four) = (s.m.undef(i32t), s.m.i8(15), s.m.i32(4));
        s.op(block, name, Attr::ReadOnly, ret, 139, &[from, at, none, all, four])
    };
    let floats = s.t.res_ret;
    let at = load(&mut s, b, 0, 16, "rawBufferLoad.f32", floats);
    let store = |s: &mut Shader, id: u32, col: u8, v: V| {
        let args = [s.m.i32(id), zero, s.m.i8(col), v, lane];
        s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, STORE as u32, &args);
    };
    for col in 0..4 {
        let v = s.m.extract(b, at, col);
        store(&mut s, 0, col as u8, v);
    }
    let bits = [96, 112].map(|first| load(&mut s, b, first, 32, "rawBufferLoad.i32", ints));
    for n in 0..HALVES {
        let x = s.m.extract(b, bits[n / 4], n as u32 % 4);
        let v = s.op(b, "legacyF16ToF32", Attr::ReadNone, f32t, WIDEN as u32, &[x]);
        let (id, col) = place(n);
        store(&mut s, id + 1, col, v);
    }
    let (write, end) = (s.m.new_block(), s.m.new_block());
    let has = s.m.cmp(b, super::super::bitcode::pred::IULT, lane, m);
    s.m.terminate(b, Term::CondBr(has, write, end));
    let three = load(&mut s, write, 64, 16, "rawBufferLoad.i32", ints);
    let [x, y, z] = [0, 1, 2].map(|k| s.m.extract(write, three, k));
    s.op(write, "emitIndices", Attr::NoUnwind, void, 169, &[lane, x, y, z]);
    s.m.terminate(write, Term::Br(end));
    s.m.terminate(end, Term::Ret);
    s.finish()
}

fn pixel_program() -> Vec<u8> {
    let mut s = Shader::new(true);
    s.inputs = values().to_vec();
    let target = |k| SigElement { name: "SV_Target".into(), index: k, kind: 16, interp: 0, row: Some(k), cols: 4, usage: 15, ..values()[0].clone() };
    s.outputs = vec![target(0), target(1)];
    let (b, f32t, void) = (s.entry, s.t.f32, s.t.void);
    let (zero, none) = (s.m.i32(0), s.m.undef(s.t.i32));
    for n in 0..8 {
        let x = if n < HALVES {
            let (id, col) = place(n);
            let args = [s.m.i32(id), zero, s.m.i8(col), none];
            s.op(b, "loadInput.f32", Attr::ReadNone, f32t, LOAD as u32, &args)
        } else {
            s.m.f32(1f32.to_bits())
        };
        let args = [s.m.i32(n as u32 / 4), zero, s.m.i8(n as u8 % 4), x];
        s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
    }
    s.m.terminate(b, Term::Ret);
    s.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_drawings_are_valid_and_the_second_has_pairs_alone() {
        let plain = programs(false).unwrap();
        let two = programs(true).unwrap();
        assert_eq!([&plain, &two].map(|p| declared(&p[0])), [Some((4, 10)), Some((4, 7))]);
        assert!(packed(&plain[0]).unwrap().is_empty() && !agree(&two[0], &plain[1]));
        assert!(!reads(&two[1]).unwrap().iter().any(|r| r.mode == 2), "none is left to the card");
        use super::super::super::validator::Validator;
        if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
            for mut p in [plain, two].concat() {
                v.validate(&mut p).unwrap();
            }
        }
    }
}
