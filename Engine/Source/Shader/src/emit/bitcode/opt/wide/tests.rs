use std::collections::HashMap;

use super::super::super::{Attr, Bin, Module, Op, Term, Ty, V};
use super::super::{DEAD, DEFAULT, WIDE};
const CLAMP: u64 = 0x7fff_ffc0;

struct Kit {
    m: Module,
    b: usize,
    i32t: Ty,
    ret: Ty,
    srv: V,
    uav: V,
}

fn kit() -> Kit {
    let mut m = Module::default();
    let i32t = m.int(32);
    let void = m.void();
    let ret = m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);
    let b = m.new_block();
    let mut k = Kit { m, b, i32t, ret, srv: V::Const(0), uav: V::Const(0) };
    let (z, nu) = (k.m.i32(0), k.m.bool(false));
    let h = k.op("createHandleFromHeap", Attr::ReadNone, i32t, 218, &[z, nu, nu]);
    let (srv, uav) = (k.props(11), k.props(11 | 0x1000));
    k.srv = k.op("annotateHandle", Attr::ReadNone, i32t, 216, &[h, srv]);
    k.uav = k.op("annotateHandle", Attr::ReadNone, i32t, 216, &[h, uav]);
    k
}

impl Kit {
    fn op(&mut self, name: &str, attr: Attr, ret: Ty, opcode: u32, args: &[V]) -> V {
        let mut params = vec![self.i32t];
        params.extend(args.iter().map(|&a| self.m.type_of(a)));
        let fty = self.m.func_ty(ret, params);
        self.m.ptr(fty);
        let f = self.m.function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![self.m.i32(opcode)];
        all.extend_from_slice(args);
        self.m.call(self.b, f, all)
    }

    fn props(&mut self, word: u32) -> V {
        let ty = self.m.named_struct("dx.types.ResourceProperties", vec![self.i32t; 2]);
        let p = [self.m.i32(word), self.m.i32(0)];
        self.m.aggregate(ty, &p)
    }

    fn input(&mut self, n: u32) -> V {
        let n = self.m.i32(n);
        let i32t = self.i32t;
        self.op("cbufferLoadLegacy.i32", Attr::ReadOnly, i32t, 59, &[n, n])
    }

    fn read(&mut self, handle: V, at: V, dwords: u8) -> V {
        let i32t = self.i32t;
        let limit = self.m.i32(CLAMP as u32);
        let at = self.op("binary.i32", Attr::ReadNone, i32t, 40, &[at, limit]);
        self.raw(handle, at, dwords)
    }

    fn raw(&mut self, handle: V, at: V, dwords: u8) -> V {
        let i32t = self.i32t;
        let (u, mask, four) = (self.m.undef(i32t), self.m.i8((1 << dwords) - 1), self.m.i32(4));
        let ret = self.ret;
        self.op("rawBufferLoad.i32", Attr::ReadOnly, ret, 139, &[handle, at, u, mask, four])
    }

    fn store(&mut self, v: V) {
        let z = self.m.i32(0);
        let i32t = self.i32t;
        let void = self.m.void();
        let _ = i32t;
        self.op("bufferStore.i32", Attr::NoUnwind, void, 69, &[z, v]);
    }

    fn keep(&mut self, r: V, dwords: u32) {
        for k in 0..dwords {
            let x = self.m.extract(self.b, r, k);
            self.store(x);
        }
    }

    fn add(&mut self, a: V, k: u32) -> V {
        let k = self.m.i32(k);
        self.m.bin(self.b, Bin::Add, a, k)
    }

    fn bounded_base(&mut self, row: u32) -> V {
        let x = self.input(row);
        let (m, s) = (self.m.i32(0xffff), self.m.i32(4));
        let x = self.m.bin(self.b, Bin::And, x, m);
        self.m.bin(self.b, Bin::Shl, x, s)
    }

    fn done(mut self, passes: u32) -> Module {
        self.m.terminate(self.b, Term::Ret);
        self.m.optimise(passes);
        self.m.write();
        self.m
    }
}

fn reads(m: &Module) -> Vec<u64> {
    m.blocks[0]
        .body
        .iter()
        .filter_map(|&i| match &m.insts[i as usize].op {
            Op::Call(f, args) if m.funcs[*f as usize].name.starts_with("dx.op.rawBufferLoad") => {
                Some(m.int_k(args[4]).expect("a constant mask").1)
            }
            _ => None,
        })
        .collect()
}

fn run(m: &Module, rows: &[u32], size: u64) -> Vec<u32> {
    let mut vals: HashMap<u32, u32> = HashMap::new();
    let mut loaded: HashMap<u32, [u32; 5]> = HashMap::new();
    let mut stored = Vec::new();
    let get = |vals: &HashMap<u32, u32>, v: V| match v {
        V::Inst(i) => vals[&i],
        V::Const(_) => m.int_k(v).map_or(0, |k| k.1 as u32),
        _ => 0,
    };
    for &i in &m.blocks[0].body {
        let r = match &m.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                let (a, b) = (get(&vals, *a), get(&vals, *b));
                match op {
                    Bin::Add => a.wrapping_add(b),
                    Bin::And => a & b,
                    Bin::Or => a | b,
                    Bin::Shl => a << b,
                    _ => panic!("an operation the tests do not make"),
                }
            }
            Op::Extract(V::Inst(r), k) => loaded[r][*k as usize],
            Op::Call(f, args) => match m.funcs[*f as usize].name.as_str() {
                "dx.op.cbufferLoadLegacy.i32" => rows[get(&vals, args[1]) as usize],
                "dx.op.binary.i32" => get(&vals, args[1]).min(get(&vals, args[2])),
                "dx.op.rawBufferLoad.i32" => {
                    let (at, mask) = (get(&vals, args[2]), get(&vals, args[4]));
                    let mut out = [0u32; 5];
                    for (k, o) in out.iter_mut().take(4).enumerate() {
                        let a = u64::from(at) + 4 * k as u64;
                        if mask >> k & 1 != 0 && a + 4 <= size {
                            *o = a as u32 ^ 0x5a5a_0000;
                        }
                    }
                    loaded.insert(i, out);
                    0
                }
                "dx.op.bufferStore.i32" => {
                    stored.push(get(&vals, args[2]));
                    0
                }
                _ => 0,
            },
            _ => 0,
        };
        vals.insert(i, r);
    }
    stored
}

fn same(rows: &[[u32; 2]], build: impl Fn(&mut Kit)) -> (Module, Module) {
    let mut a = kit();
    build(&mut a);
    let mut b = kit();
    build(&mut b);
    let (narrow, wide) = (a.done(DEFAULT), b.done(DEFAULT | WIDE));
    for r in rows {
        for size in [0x1_0000, CLAMP, CLAMP + 64] {
            assert_eq!(run(&narrow, r, size), run(&wide, r, size), "rows {r:#x?} size {size:#x}");
        }
    }
    (narrow, wide)
}

fn edges() -> Vec<[u32; 2]> {
    let xs = [0, 1, 4, 0xfff, 0x1000, 0xffff, 0x7fff_ffbc, 0x7fff_ffc0, 0x7fff_fffc, 0x8000_0000, 0xffff_fff0, 0xffff_fffc, 0xffff_ffff];
    xs.iter().flat_map(|&a| xs.iter().map(move |&b| [a, b])).collect()
}

#[test]
fn adjacent_reads_of_a_bounded_address_join_into_one() {
    let (narrow, wide) = same(&edges(), |k| {
        let base = k.bounded_base(0);
        let a4 = k.add(base, 4);
        let (r0, r1) = (k.read(k.srv, base, 1), k.read(k.srv, a4, 1));
        let a8 = k.add(base, 8);
        let r2 = k.read(k.srv, a8, 2);
        k.keep(r0, 1);
        k.keep(r1, 1);
        k.keep(r2, 2);
    });
    assert_eq!(reads(&narrow), [1, 1, 3]);
    assert_eq!(reads(&wide), [15], "four dwords in one read");
}

#[test]
fn a_hole_of_one_dword_is_read_and_not_used() {
    let (_, wide) = same(&edges(), |k| {
        let base = k.bounded_base(0);
        let a12 = k.add(base, 12);
        let (r0, r3) = (k.read(k.srv, base, 1), k.read(k.srv, a12, 1));
        k.keep(r0, 1);
        k.keep(r3, 1);
    });
    assert_eq!(reads(&wide), [1, 1], "a hole of two dwords is too wide");
    let (_, wide) = same(&edges(), |k| {
        let base = k.bounded_base(0);
        let a8 = k.add(base, 8);
        let (r0, r2) = (k.read(k.srv, base, 1), k.read(k.srv, a8, 1));
        k.keep(r0, 1);
        k.keep(r2, 1);
    });
    assert_eq!(reads(&wide), [7]);
}

#[test]
fn reads_join_only_where_the_address_cannot_wrap() {
    let (_, wide) = same(&edges(), |k| {
        let base = k.input(0);
        let a4 = k.add(base, 4);
        let (r0, r1) = (k.read(k.srv, base, 1), k.read(k.srv, a4, 1));
        k.keep(r0, 1);
        k.keep(r1, 1);
    });
    assert_eq!(reads(&wide), [1, 1]);
}

#[test]
fn writes_views_that_may_be_written_and_the_status_keep_reads_apart() {
    let (_, wide) = same(&edges(), |k| {
        let base = k.bounded_base(0);
        let a4 = k.add(base, 4);
        let r0 = k.read(k.srv, base, 1);
        let x = k.input(1);
        k.store(x);
        let r1 = k.read(k.srv, a4, 1);
        k.keep(r0, 1);
        k.keep(r1, 1);
    });
    assert_eq!(reads(&wide), [1, 1], "a store between");
    let (_, wide) = same(&edges(), |k| {
        let base = k.bounded_base(0);
        let a4 = k.add(base, 4);
        let (r0, r1) = (k.read(k.uav, base, 1), k.read(k.uav, a4, 1));
        k.keep(r0, 1);
        k.keep(r1, 1);
    });
    assert_eq!(reads(&wide), [1, 1], "a UAV");
    let (_, wide) = same(&edges(), |k| {
        let base = k.bounded_base(0);
        let a4 = k.add(base, 4);
        let (r0, r1) = (k.read(k.srv, base, 1), k.read(k.srv, a4, 1));
        k.keep(r0, 1);
        let status = k.m.extract(k.b, r1, 4);
        k.store(status);
    });
    assert_eq!(reads(&wide), [1, 1], "the status of one read");
}

#[test]
fn a_later_read_of_the_lower_address_moves_up_with_its_address() {
    let (_, wide) = same(&edges(), |k| {
        let base = k.bounded_base(0);
        let a4 = k.add(base, 4);
        let r1 = k.read(k.srv, a4, 1);
        let r0 = k.read(k.srv, base, 1);
        k.keep(r1, 1);
        k.keep(r0, 1);
    });
    assert_eq!(reads(&wide), [3]);
    let _ = DEAD;
}

#[test]
fn active_clamps_keep_reads_apart_even_on_large_views() {
    let (narrow, wide) = same(&edges(), |k| {
        let x = k.input(0);
        let m = k.m.i32(0x7fff_fff0);
        let base = k.m.bin(k.b, Bin::And, x, m);
        let a4 = k.add(base, 4);
        let a8 = k.add(base, 8);
        let (r0, r1, r2) = (k.read(k.srv, base, 1), k.read(k.srv, a4, 1), k.read(k.srv, a8, 1));
        k.keep(r0, 1);
        k.keep(r1, 1);
        k.keep(r2, 1);
    });
    assert_eq!(reads(&narrow), [1, 1, 1]);
    assert_eq!(reads(&wide), [1, 1, 1]);
}

#[test]
fn raw_annotation_alone_does_not_prove_a_bounded_descriptor() {
    for root in [false, true] {
        let mut k = kit();
        let (z, nu) = (k.m.i32(0), k.m.bool(false));
        let h = if root {
            k.op("createHandleFromBinding", Attr::ReadNone, k.i32t, 217, &[z, z, nu])
        } else {
            k.input(0)
        };
        let props = k.props(11);
        let srv = k.op("annotateHandle", Attr::ReadNone, k.i32t, 216, &[h, props]);
        let four = k.m.i32(4);
        let (a, b) = (k.raw(srv, z, 1), k.raw(srv, four, 1));
        k.keep(a, 1);
        k.keep(b, 1);
        assert_eq!(reads(&k.done(WIDE)), [1, 1]);
    }
}

#[test]
fn last_dword_does_not_wrap_the_footprint_or_gap() {
    for (width, expected) in [(1, vec![3]), (2, vec![1, 3])] {
        let mut k = kit();
        let (lo, hi) = (k.m.i32(0xffff_fff8), k.m.i32(0xffff_fffc));
        let (a, b) = (k.raw(k.srv, lo, 1), k.raw(k.srv, hi, width));
        k.keep(a, 1);
        k.keep(b, width.into());
        assert_eq!(reads(&k.done(WIDE)), expected);
    }
}

#[test]
fn table_reads_join_only_adjacent_list_entries() {
    use super::super::TABLE_WIDE;
    use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_TABLES};

    let masks = |slot: u8, delta, passes| {
        let mut k = kit();
        let ty = k.i32t;
        let reg = k.m.i32(u32::from(slot));
        let space = k.m.i32(ROOT_CBV_SPACE);
        let class = k.m.i8(0);
        let byte = k.m.int(8);
        let bind = k.m.named_struct("dx.types.ResBind", vec![ty, ty, ty, byte]);
        let desc = k.m.aggregate(bind, &[reg, reg, space, class]);
        let nu = k.m.bool(false);
        let h = k.op("createHandleFromBinding", Attr::ReadNone, ty, 217, &[desc, reg, nu]);
        let props = k.props(11);
        let srv = k.op("annotateHandle", Attr::ReadNone, ty, 216, &[h, props]);
        let base = k.bounded_base(0);
        let next = k.add(base, delta);
        let a = k.read(srv, base, 1);
        let b = k.read(srv, next, 1);
        k.keep(a, 1);
        k.keep(b, 1);
        reads(&k.done(DEFAULT | WIDE | passes))
    };
    assert_eq!(masks(SLOT_TABLES, 4, TABLE_WIDE), [3]);
    assert_eq!(masks(SLOT_TABLES, 4, 0), [1, 1]);
    assert_eq!(masks(SLOT_TABLES, 8, TABLE_WIDE), [1, 1]);
    assert_eq!(masks(SLOT_SHIFTS, 4, TABLE_WIDE), [1, 1]);
}

#[test]
fn late_lower_address_preserves_clamped_lanes() {
    use super::super::{REVERSE_WIDE, SHIFT_WIDE};
    let build = |passes| {
        let mut k = kit();
        let x = k.input(0);
        let y = k.input(1);
        let limit = k.m.i32(0x7fff_0000);
        let ty = k.i32t;
        let x = k.op("binary.i32", Attr::ReadNone, ty, 40, &[x, limit]);
        let y = k.op("binary.i32", Attr::ReadNone, ty, 40, &[y, limit]);
        let base = k.m.bin(k.b, Bin::Add, x, y);
        let hi = k.add(base, 12);
        let a = k.read(k.srv, hi, 1);
        let lo = k.add(base, 4);
        let b = k.read(k.srv, lo, 2);
        k.keep(a, 1);
        k.keep(b, 2);
        k.done(DEFAULT | SHIFT_WIDE | passes)
    };
    let narrow = build(0);
    let wide = build(REVERSE_WIDE);
    assert_eq!(reads(&narrow), [1, 3]);
    assert_eq!(reads(&wide), [7]);
    for row in edges() {
        for size in [8, 12, 16, 0x10000, CLAMP] {
            assert_eq!(run(&wide, &row, size), run(&narrow, &row, size));
        }
    }
}

#[test]
fn only_host_shifts_lose_the_reach_clamp() {
    use crate::emit::bitcode::pred;
    use crate::emit::shader::{CONSTANTS_REACH, ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_TABLES, USER_DATA_SPACE};
    let binding = |k: &mut Kit, slot: u8, space, class| {
        let ty = k.i32t;
        let reg = k.m.i32(u32::from(slot));
        let space = k.m.i32(space);
        let class = k.m.i8(class);
        let byte = k.m.int(8);
        let bind = k.m.named_struct("dx.types.ResBind", vec![ty, ty, ty, byte]);
        let desc = k.m.aggregate(bind, &[reg, reg, space, class]);
        let nu = k.m.bool(false);
        k.op("createHandleFromBinding", Attr::ReadNone, ty, 217, &[desc, reg, nu])
    };
    let trim = |slot: u8, ceiling, tag_shift: Option<u32>| {
        let mut k = kit();
        let ty = k.i32t;
        let h = binding(&mut k, slot, ROOT_CBV_SPACE, 0);
        let cb = binding(&mut k, 0, USER_DATA_SPACE, 2);
        let zero = k.m.i32(0);
        let ret = k.ret;
        let row = k.op("cbufferLoadLegacy.i32", Attr::ReadOnly, ret, 59, &[cb, zero]);
        let addr = k.m.extract(k.b, row, 0);
        let five = k.m.i32(5);
        let two = k.m.i32(2);
        let index = k.m.bin(k.b, Bin::LShr, addr, five);
        let at = k.m.bin(k.b, Bin::Shl, index, two);
        let load = k.raw(h, at, 1);
        let word = k.m.extract(k.b, load, 0);
        let value = if let Some(bits) = tag_shift {
            let neg = k.m.cmp(k.b, pred::SLT, word, zero);
            let bits = k.m.i32(bits);
            let offset = k.m.bin(k.b, Bin::Shl, word, bits);
            k.m.select(k.b, neg, offset, zero)
        } else {
            word
        };
        let limit = k.m.i32(ceiling);
        let v = k.op("binary.i32", Attr::ReadNone, ty, 40, &[value, limit]);
        k.store(v);
        k.m.trim_table_bounds()
    };
    let reach = CONSTANTS_REACH as u32;
    assert!(trim(SLOT_SHIFTS, reach, None));
    assert!(trim(SLOT_TABLES, reach, Some(4)));
    assert!(!trim(SLOT_TABLES, reach, Some(5)));
    assert!(!trim(SLOT_TABLES, reach, None));
    assert!(!trim(SLOT_SHIFTS, 12, None));
}

#[test]
fn forward_a_covered_lane_only_before_a_write() {
    for write in [false, true] {
        let mut k = kit();
        let base = k.m.i32(16);
        let at = k.m.i32(24);
        let a = k.raw(k.srv, base, 4);
        if write {
            k.store(base);
        }
        let b = k.raw(k.srv, at, 1);
        k.keep(a, 4);
        k.keep(b, 1);
        let effects = k.m.effects();
        assert_eq!(k.m.forward_lanes(&effects, false), !write);
        let m = k.done(DEAD);
        assert_eq!(reads(&m), if write { vec![15, 1] } else { vec![15] });
    }
}
