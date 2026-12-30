use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

mod ahead;
pub mod opt;
mod pairs;

#[derive(Default)]
pub(super) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    pub(super) fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes(bytes[..8].try_into().expect("8 bytes"));
            self.add(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes(bytes[..4].try_into().expect("4 bytes"));
            self.add(u64::from(w));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes(bytes[..2].try_into().expect("2 bytes"));
            self.add(u64::from(w));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add(i as u64);
    }
}

pub(super) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Ty(u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeDef {
    Void,
    Int(u32),
    Float,
    Double,
    Ptr(Ty, u32),
    Struct(Option<String>, Vec<Ty>),
    Array(u32, Ty),
    Vector(u32, Ty),
    Func(Ty, Vec<Ty>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum V {
    Global(u32),
    Func(u32),
    Const(u32),
    Inst(u32),
}

struct Global {
    name: String,
    ty: Ty,
    ptr: Ty,
    space: u32,
    init: Option<u32>,
    mutable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Const {
    Int(i64),
    Float(u32),
    Undef,
    Aggregate(Vec<u32>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bin {
    Add = 0,
    Sub = 1,
    Mul = 2,
    UDiv = 3,
    SDiv = 4,
    URem = 5,
    Shl = 7,
    LShr = 8,
    AShr = 9,
    And = 10,
    Or = 11,
    Xor = 12,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rmw {
    Xchg = 0,
    Add = 1,
    Sub = 2,
    And = 3,
    Or = 5,
    Xor = 6,
    Max = 7,
    Min = 8,
    UMax = 9,
    UMin = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cast {
    Trunc = 0,
    ZExt = 1,
    SExt = 2,
    FpToUi = 3,
    FpToSi = 4,
    UiToFp = 5,
    SiToFp = 6,
    Bitcast = 11,
}

pub(crate) mod pred {
    #[allow(dead_code)]
    pub const FALSE: u8 = 0;
    pub const OEQ: u8 = 1;
    pub const OGT: u8 = 2;
    pub const OGE: u8 = 3;
    pub const OLT: u8 = 4;
    pub const OLE: u8 = 5;
    #[allow(dead_code)]
    pub const ONE: u8 = 6;
    pub const ORD: u8 = 7;
    pub const UNO: u8 = 8;
    pub const UEQ: u8 = 9;
    pub const UGT: u8 = 10;
    pub const UGE: u8 = 11;
    pub const ULT: u8 = 12;
    pub const ULE: u8 = 13;
    pub const UNE: u8 = 14;
    #[allow(dead_code)]
    pub const TRUE: u8 = 15;
    pub const EQ: u8 = 32;
    pub const NE: u8 = 33;
    pub const IUGT: u8 = 34;
    pub const IUGE: u8 = 35;
    pub const IULT: u8 = 36;
    pub const IULE: u8 = 37;
    pub const SGT: u8 = 38;
    pub const SGE: u8 = 39;
    pub const SLT: u8 = 40;
    pub const SLE: u8 = 41;
}

#[derive(Debug, Clone)]
enum Op {
    Bin(Bin, V, V),
    Cast(Cast, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    Phi(Vec<(V, usize)>),
    Gep(Ty, V, Vec<V>),
    Load(V),
    Store(V, V),
    AtomicRmw(Rmw, V, V),
    CmpXchg(V, V, V),
}

#[derive(Debug, Clone)]
struct Inst {
    ty: Ty,
    op: Op,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Term {
    Br(usize),
    CondBr(V, usize, usize),
    Ret,
}

#[derive(Debug, Clone, Default)]
struct Block {
    phis: Vec<u32>,
    body: Vec<u32>,
    term: Option<Term>,
}

struct CountSlice {
    chain: Vec<usize>,
    between: Vec<Option<Vec<usize>>>,
    need: std::collections::HashSet<u32>,
    lanes: std::collections::HashSet<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attr {
    ReadNone = 1,
    NoUnwind = 2,
    ReadOnly = 3,
    NoDuplicate = 4,
}

struct Func {
    name: String,
    ty: Ty,
    attr: Option<Attr>,
    body: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Md(u32);

enum MdDef {
    Str(String),
    Value(Ty, V),
    Node(Vec<Option<Md>>),
}

struct I32Cache([(u32, u32); 64]);

impl Default for I32Cache {
    fn default() -> Self {
        Self([(0, 0); 64])
    }
}

#[derive(Default)]
pub(crate) struct Module {
    types: Vec<TypeDef>,
    type_ids: FxHashMap<TypeDef, u32>,
    i32_cache: I32Cache,
    ty_void: Option<Ty>,
    ty_i1: Option<Ty>,
    ty_i8: Option<Ty>,
    ty_i32: Option<Ty>,
    ty_f32: Option<Ty>,
    consts: Vec<(Ty, Const)>,
    const_ids: FxHashMap<(Ty, Const), u32>,
    globals: Vec<Global>,
    funcs: Vec<Func>,
    func_ids: FxHashMap<String, u32>,
    insts: Vec<Inst>,
    blocks: Vec<Block>,
    mds: Vec<MdDef>,
    named: Vec<(String, Vec<Md>)>,
    pub(crate) cap_heap_handle_hoist: bool,
    pub(crate) mesh_row_bias: Option<V>,
    pub(crate) sized_tables: Vec<u8>,
    pub(crate) select_trees: bool,
    pub(crate) fast_fp: bool,
    pub(crate) strict_outputs: Vec<u32>,
}

impl Module {
    fn ty(&mut self, def: TypeDef) -> Ty {
        if let Some(&t) = self.type_ids.get(&def) {
            return Ty(t);
        }
        let t = Ty(self.types.len() as u32);
        match def {
            TypeDef::Void => self.ty_void = Some(t),
            TypeDef::Int(1) => self.ty_i1 = Some(t),
            TypeDef::Int(8) => self.ty_i8 = Some(t),
            TypeDef::Int(32) => self.ty_i32 = Some(t),
            TypeDef::Float => self.ty_f32 = Some(t),
            _ => {}
        }
        self.types.push(def.clone());
        self.type_ids.insert(def, t.0);
        t
    }

    pub fn void(&mut self) -> Ty {
        if let Some(t) = self.ty_void {
            return t;
        }
        self.ty(TypeDef::Void)
    }
    pub fn int(&mut self, bits: u32) -> Ty {
        match bits {
            1 => {
                if let Some(t) = self.ty_i1 {
                    return t;
                }
            }
            8 => {
                if let Some(t) = self.ty_i8 {
                    return t;
                }
            }
            32 => {
                if let Some(t) = self.ty_i32 {
                    return t;
                }
            }
            _ => {}
        }
        self.ty(TypeDef::Int(bits))
    }
    pub fn vector(&mut self, n: u32, element: Ty) -> Ty {
        self.ty(TypeDef::Vector(n, element))
    }

    pub fn float(&mut self) -> Ty {
        if let Some(t) = self.ty_f32 {
            return t;
        }
        self.ty(TypeDef::Float)
    }
    pub fn double(&mut self) -> Ty {
        self.ty(TypeDef::Double)
    }
    pub fn ptr(&mut self, to: Ty) -> Ty {
        self.ty(TypeDef::Ptr(to, 0))
    }
    pub fn ptr_in(&mut self, to: Ty, space: u32) -> Ty {
        self.ty(TypeDef::Ptr(to, space))
    }
    pub fn array(&mut self, n: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Array(n, of))
    }
    pub fn named_struct(&mut self, name: &str, fields: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Struct(Some(name.into()), fields))
    }
    pub fn func_ty(&mut self, ret: Ty, params: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Func(ret, params))
    }

    fn is_void(&self, t: Ty) -> bool {
        self.types[t.0 as usize] == TypeDef::Void
    }

    fn constant(&mut self, ty: Ty, c: Const) -> V {
        let key = (ty, c);
        if let Some(&i) = self.const_ids.get(&key) {
            return V::Const(i);
        }
        let i = self.consts.len() as u32;
        self.consts.push(key.clone());
        self.const_ids.insert(key, i);
        V::Const(i)
    }

    pub fn int_const(&mut self, ty: Ty, v: i64) -> V {
        self.constant(ty, Const::Int(v))
    }
    pub fn i32(&mut self, v: u32) -> V {
        let slot = (v.wrapping_mul(0x9E37_79B1) >> 26) as usize;
        let (key, id) = self.i32_cache.0[slot];
        if id != 0 && key == v {
            return V::Const(id - 1);
        }
        let t = self.int(32);
        let V::Const(i) = self.int_const(t, i64::from(v as i32)) else { unreachable!() };
        self.i32_cache.0[slot] = (v, i + 1);
        V::Const(i)
    }
    pub fn i8(&mut self, v: u8) -> V {
        let t = self.int(8);
        self.int_const(t, i64::from(v as i8))
    }
    pub fn bool(&mut self, v: bool) -> V {
        let t = self.int(1);
        self.int_const(t, -i64::from(v))
    }
    pub fn f32(&mut self, bits: u32) -> V {
        let t = self.float();
        self.constant(t, Const::Float(bits))
    }
    pub fn undef(&mut self, ty: Ty) -> V {
        self.constant(ty, Const::Undef)
    }
    pub fn aggregate(&mut self, ty: Ty, fields: &[V]) -> V {
        let ids = fields
            .iter()
            .map(|f| match f {
                V::Const(i) => *i,
                _ => panic!("aggregate of a non-constant"),
            })
            .collect();
        self.constant(ty, Const::Aggregate(ids))
    }

    fn half_rounding(&self, v: V) -> Vec<u32> {
        let through = |mut v: V| loop {
            match v {
                V::Inst(i) => match self.insts[i as usize].op {
                    Op::Cast(Cast::Bitcast, x) => v = x,
                    _ => return v,
                },
                _ => return v,
            }
        };
        let float = |i: u32| matches!(self.types[self.insts[i as usize].ty.0 as usize], TypeDef::Float);
        let V::Inst(top) = through(v) else { return Vec::new() };
        let sides = match self.insts[top as usize].op {
            Op::Bin(Bin::Or, p, q) if !float(top) => vec![p, q],
            _ => vec![V::Inst(top)],
        };
        for side in sides {
            let V::Inst(sub) = through(side) else { continue };
            let Op::Bin(Bin::Sub, sum, _) = self.insts[sub as usize].op else { continue };
            let V::Inst(add) = sum else { continue };
            if float(sub) && float(add) && matches!(self.insts[add as usize].op, Op::Bin(Bin::Add, ..)) {
                return vec![sub, add];
            }
        }
        Vec::new()
    }

    pub(crate) fn strict_fp_insts(&self) -> Vec<bool> {
        let mut strict = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |v: V, strict: &mut [bool], work: &mut Vec<u32>| {
            if let V::Inst(idx) = v
                && !strict[idx as usize]
            {
                strict[idx as usize] = true;
                work.push(idx);
            }
        };
        let float = |m: &Self, ty: Ty| matches!(m.types[ty.0 as usize], TypeDef::Float);
        let mut has_stores = false;
        for blk in &self.blocks {
            for &i in &blk.body {
                let inst = &self.insts[i as usize];
                match &inst.op {
                    Op::Store(..) => has_stores = true,
                    Op::Bin(Bin::SDiv, _, _) if float(self, inst.ty) => strict[i as usize] = true,
                    Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, a, b)
                        if float(self, inst.ty) && (self.may_be_non_finite(*a, 2) || self.may_be_non_finite(*b, 2)) =>
                    {
                        strict[i as usize] = true;
                    }
                    Op::Cmp(p, a, b) if matches!(*p, pred::ORD | pred::UNO) => {
                        mark(*a, &mut strict, &mut work);
                        mark(*b, &mut strict, &mut work);
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        if (name.starts_with("dx.op.storeOutput.") || name.starts_with("dx.op.storeVertexOutput."))
                            && args.get(1).and_then(|&s| self.int_value(s)).is_some_and(|id| {
                                u32::try_from(id).is_ok_and(|id| self.strict_outputs.contains(&id))
                            })
                            && let Some(&val) = args.get(4)
                        {
                            mark(val, &mut strict, &mut work);
                        } else if name.starts_with("dx.op.isSpecialFloat.")
                            && let Some(&val) = args.get(1)
                        {
                            mark(val, &mut strict, &mut work);
                        } else if name == "dx.op.legacyF32ToF16"
                            && let Some(&val) = args.get(1)
                        {
                            for i in if super::lower::f16_round_native_on() { self.half_rounding(val) } else { Vec::new() } {
                                strict[i as usize] = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut seeded_lds = false;
        while let Some(i) = work.pop() {
            if matches!(self.insts[i as usize].op, Op::Load(..)) && has_stores && !seeded_lds {
                seeded_lds = true;
                for blk in &self.blocks {
                    for &s in &blk.body {
                        if let Op::Store(_, val) = self.insts[s as usize].op {
                            mark(val, &mut strict, &mut work);
                        }
                    }
                }
            }
            for_each_operand(&self.insts[i as usize].op, |v| mark(v, &mut strict, &mut work));
        }
        strict
    }

    pub(crate) fn never_signaling(&self, v: V, depth: u32) -> bool {
        if let Some(k) = self.float_k(v) {
            return !k.is_nan() || k.to_bits() & 0x0040_0000 != 0;
        }
        if depth == 0 {
            return false;
        }
        let V::Inst(i) = v else { return false };
        let inst = &self.insts[i as usize];
        let float = matches!(self.types[inst.ty.0 as usize], TypeDef::Float);
        match &inst.op {
            Op::Cast(Cast::Bitcast, x) => self.never_signaling(*x, depth - 1),
            Op::Cast(Cast::UiToFp | Cast::SiToFp, _) => true,
            Op::Bin(Bin::And, x, m) | Op::Bin(Bin::And, m, x) if self.i32_k(*m) == Some(0x7FFF_FFFF) => {
                self.never_signaling(*x, depth - 1)
            }
            Op::Bin(Bin::Xor, x, m) | Op::Bin(Bin::Xor, m, x) if self.i32_k(*m) == Some(0x8000_0000) => {
                self.never_signaling(*x, depth - 1)
            }
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::SDiv, ..) => float,
            Op::Select(_, t, f) => self.never_signaling(*t, depth - 1) && self.never_signaling(*f, depth - 1),
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let op = args.first().and_then(|&o| self.int_value(o));
                match name {
                    "dx.op.unary.f32" => op != Some(6),
                    "dx.op.binary.f32" => !matches!(op, Some(35 | 36)),
                    "dx.op.tertiary.f32" | "dx.op.dot2.f32" | "dx.op.dot3.f32" | "dx.op.dot4.f32" => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn read_only_handle(&self, h: V) -> bool {
        let V::Inst(i) = h else { return false };
        let Some(Inst { op: Op::Call(f, args), .. }) = self.insts.get(i as usize) else {
            return false;
        };
        if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Const(p)) = args.get(2) else { return false };
        let Const::Aggregate(fields) = &self.consts[p as usize].1 else { return false };
        let Some(&first) = fields.first() else { return false };
        matches!(self.consts[first as usize].1, Const::Int(x) if x & 0x1000 == 0)
    }

    pub(crate) fn relax_class_products(&mut self, products: &[(V, V)], class_inputs: &[V], by_variable: bool) -> usize {
        if by_variable {
            return self.relax_class_products_by_variable(products, class_inputs);
        }
        let n = self.insts.len();
        let idx = |v: V| match v {
            V::Inst(i) if (i as usize) < n => Some(i as usize),
            _ => None,
        };
        let mut seen = vec![false; n];
        let mut work: Vec<usize> = class_inputs.iter().filter_map(|&v| idx(v)).collect();
        let mut reads_memory = false;
        while let Some(i) = work.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            let op = &self.insts[i].op;
            match op {
                Op::Load(_) | Op::AtomicRmw(..) | Op::CmpXchg(..) => reads_memory = true,
                Op::Call(f, args) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    if !name.starts_with("dx.op.")
                        || name.contains("tomic")
                        || ((name.contains("ufferLoad") || name.contains("textureLoad"))
                            && !args.get(1).is_some_and(|&h| self.read_only_handle(h)))
                    {
                        reads_memory = true;
                    }
                }
                _ => {}
            }
            for_each_operand(op, |v| {
                if let Some(j) = idx(v) {
                    if !seen[j] {
                        work.push(j);
                    }
                }
            });
        }
        if reads_memory {
            let mut made = vec![false; n];
            for &(g, _) in products {
                if let Some(i) = idx(g) {
                    made[i] = true;
                }
            }
            let mut changed = true;
            let mut rounds = 0;
            while changed && rounds < 64 {
                changed = false;
                rounds += 1;
                for i in 0..n {
                    if made[i] {
                        continue;
                    }
                    let mut hit = false;
                    for_each_operand(&self.insts[i].op, |v| hit |= idx(v).is_some_and(|j| made[j]));
                    if hit {
                        made[i] = true;
                        changed = true;
                    }
                }
            }
            if rounds >= 64 && changed {
                return 0;
            }
            for (i, inst) in self.insts.iter().enumerate() {
                if !made[i] {
                    continue;
                }
                let writes = match &inst.op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                    Op::Call(f, _) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        !name.starts_with("dx.op.") || name.contains("ufferStore") || name.contains("textureStore")
                            || name.contains("tomic")
                    }
                    _ => false,
                };
                if writes {
                    return 0;
                }
            }
        }
        let mut to: FxHashMap<V, V> = FxHashMap::default();
        for &(g, m) in products {
            if idx(g).is_some_and(|i| !seen[i]) {
                to.insert(g, m);
            }
        }
        if to.is_empty() {
            return 0;
        }
        for inst in &mut self.insts {
            map_operands(&mut inst.op, |v| {
                if let Some(&m) = to.get(v) {
                    *v = m;
                }
            });
        }
        to.len()
    }

    fn pointer_variable(&self, mut p: V) -> Option<u32> {
        loop {
            match p {
                V::Global(g) => return Some(g),
                V::Inst(i) => match &self.insts.get(i as usize)?.op {
                    Op::Gep(_, base, _) => p = *base,
                    Op::Cast(Cast::Bitcast, x) => p = *x,
                    _ => return None,
                },
                _ => return None,
            }
        }
    }

    fn relax_class_products_by_variable(&mut self, products: &[(V, V)], class_inputs: &[V]) -> usize {
        let n = self.insts.len();
        let idx = |v: V| match v {
            V::Inst(i) if (i as usize) < n => Some(i as usize),
            _ => None,
        };
        #[derive(Clone, Copy, PartialEq)]
        enum Write { Variable(Option<u32>), Handle, Any }
        let writes: Vec<(usize, Write)> = self.insts.iter().enumerate().filter_map(|(i, inst)| {
            let w = match &inst.op {
                Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, ..) => Write::Variable(self.pointer_variable(*p)),
                Op::Call(f, _) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    if !name.starts_with("dx.op.") {
                        Write::Any
                    } else if name.contains("ufferStore") || name.contains("textureStore") || name.contains("tomic") {
                        Write::Handle
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
            Some((i, w))
        }).collect();
        let mut variables: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
        let (mut pointers, mut handles, mut any) = (false, false, false);
        let mut seen = vec![false; n];
        let mut work: Vec<usize> = class_inputs.iter().filter_map(|&v| idx(v)).collect();
        loop {
            while let Some(i) = work.pop() {
                if std::mem::replace(&mut seen[i], true) {
                    continue;
                }
                let op = &self.insts[i].op;
                match op {
                    Op::Load(p) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, ..) => match self.pointer_variable(*p) {
                        Some(g) => {
                            variables.insert(g);
                        }
                        None => pointers = true,
                    },
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        if !name.starts_with("dx.op.") {
                            any = true;
                        } else if name.contains("tomic")
                            || ((name.contains("ufferLoad") || name.contains("textureLoad"))
                                && !args.get(1).is_some_and(|&h| self.read_only_handle(h)))
                        {
                            handles = true;
                        }
                    }
                    _ => {}
                }
                for_each_operand(op, |v| {
                    if let Some(j) = idx(v)
                        && !seen[j]
                    {
                        work.push(j);
                    }
                });
            }
            let reads = any || pointers || handles || !variables.is_empty();
            for &(i, w) in &writes {
                if seen[i] {
                    continue;
                }
                let read_back = match w {
                    Write::Any => reads,
                    Write::Handle => any || handles,
                    Write::Variable(Some(g)) => any || pointers || variables.contains(&g),
                    Write::Variable(None) => any || pointers || !variables.is_empty(),
                };
                if read_back {
                    work.push(i);
                }
            }
            if work.is_empty() {
                break;
            }
        }
        let mut to: FxHashMap<V, V> = FxHashMap::default();
        for &(g, m) in products {
            if idx(g).is_some_and(|i| !seen[i]) {
                to.insert(g, m);
            }
        }
        if to.is_empty() {
            return 0;
        }
        for inst in &mut self.insts {
            map_operands(&mut inst.op, |v| {
                if let Some(&m) = to.get(v) {
                    *v = m;
                }
            });
        }
        to.len()
    }

    pub(crate) fn relax_class_products_by_sign(&mut self, products: &[(V, V)], class_inputs: &[V], tolerant: &[bool]) -> usize {
        const ALIKE: u8 = 1;
        const EXACT: u8 = 2;
        let n = self.insts.len();
        let idx = |v: V| match v {
            V::Inst(i) if (i as usize) < n => Some(i as usize),
            _ => None,
        };
        #[derive(Clone, Copy, PartialEq)]
        enum Write { Variable(Option<u32>), Handle, Any }
        let writes: Vec<(usize, Write)> = self.insts.iter().enumerate().filter_map(|(i, inst)| {
            let w = match &inst.op {
                Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, ..) => Write::Variable(self.pointer_variable(*p)),
                Op::Call(f, _) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    if !name.starts_with("dx.op.") {
                        Write::Any
                    } else if name.contains("ufferStore") || name.contains("textureStore") || name.contains("tomic") {
                        Write::Handle
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
            Some((i, w))
        }).collect();
        let offset = |v: V| self.float_k(v).is_some_and(|k| k.is_normal());
        let mut asked = vec![0u8; n];
        let mut work: Vec<usize> = Vec::new();
        fn raise(asked: &mut [u8], work: &mut Vec<usize>, i: Option<usize>, how: u8) {
            if let Some(i) = i
                && asked[i] < how
            {
                asked[i] = how;
                work.push(i);
            }
        }
        for (k, &v) in class_inputs.iter().enumerate() {
            let how = if tolerant.get(k).copied().unwrap_or(false) { ALIKE } else { EXACT };
            raise(&mut asked, &mut work, idx(v), how);
        }
        let mut variables: std::collections::BTreeMap<u32, u8> = std::collections::BTreeMap::new();
        let (mut pointers, mut handles, mut any) = (0u8, 0u8, 0u8);
        loop {
            while let Some(i) = work.pop() {
                let how = asked[i];
                let inst = &self.insts[i];
                let float = matches!(self.types[inst.ty.0 as usize], TypeDef::Float);
                let mut ask: Vec<(V, u8)> = Vec::new();
                match &inst.op {
                    Op::Bin(Bin::Mul, a, b) if float && a == b => ask.push((*a, ALIKE)),
                    Op::Bin(Bin::Add | Bin::Sub, a, b) if float && (offset(*a) || offset(*b)) => {
                        ask.push((*a, ALIKE));
                        ask.push((*b, ALIKE));
                    }
                    Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, a, b) if float => {
                        ask.push((*a, how));
                        ask.push((*b, how));
                    }
                    Op::Bin(Bin::And, a, b) if self.i32_k(*b) == Some(0x7FFF_FFFF) || self.i32_k(*a) == Some(0x7FFF_FFFF) => {
                        ask.push((*a, ALIKE));
                        ask.push((*b, ALIKE));
                    }
                    Op::Bin(Bin::SDiv, a, b) if float => {
                        ask.push((*a, how));
                        ask.push((*b, EXACT));
                    }
                    Op::Cmp(p, a, b) if *p < 32 => {
                        ask.push((*a, ALIKE));
                        ask.push((*b, ALIKE));
                    }
                    Op::Cast(Cast::FpToUi | Cast::FpToSi, x) => ask.push((*x, ALIKE)),
                    Op::Cast(Cast::Bitcast, x) => ask.push((*x, how)),
                    Op::Select(c, t, f) => {
                        ask.push((*c, EXACT));
                        ask.push((*t, how));
                        ask.push((*f, how));
                    }
                    Op::Phi(arms) => ask.extend(arms.iter().map(|&(a, _)| (a, how))),
                    Op::Load(p) => {
                        match self.pointer_variable(*p) {
                            Some(g) => {
                                let e = variables.entry(g).or_insert(0);
                                *e = (*e).max(how);
                            }
                            None => pointers = pointers.max(how),
                        }
                        ask.push((*p, EXACT));
                    }
                    Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, ..) => {
                        match self.pointer_variable(*p) {
                            Some(g) => {
                                variables.insert(g, EXACT);
                            }
                            None => pointers = EXACT,
                        }
                        for_each_operand(&inst.op, |v| ask.push((v, EXACT)));
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let code = args.first().and_then(|&op| self.int_value(op));
                        let arg = |k: usize| args.get(k).copied();
                        let positive = |v: Option<V>| v.and_then(|v| self.float_k(v)).is_some_and(|k| k.is_normal() && k > 0.0);
                        let negative = |v: Option<V>| v.and_then(|v| self.float_k(v)).is_some_and(|k| k.is_normal() && k < 0.0);
                        let rule = match (name, code) {
                            ("dx.op.isSpecialFloat.f32", _) => 2,
                            ("dx.op.unary.f32", Some(6 | 12 | 15 | 21 | 23)) => 2,
                            ("dx.op.binary.f32", Some(35)) if positive(arg(1)) || positive(arg(2)) => 2,
                            ("dx.op.binary.f32", Some(36)) if negative(arg(1)) || negative(arg(2)) => 2,
                            ("dx.op.tertiary.f32", Some(46 | 47)) if arg(3).is_some_and(offset) => 2,
                            ("dx.op.tertiary.f32", Some(46 | 47)) if arg(1) == arg(2) => 3,
                            ("dx.op.unary.f32", Some(7 | 13 | 14 | 16 | 17 | 22 | 24 | 26..=29)) => 1,
                            ("dx.op.binary.f32", Some(35 | 36)) => 1,
                            ("dx.op.tertiary.f32", Some(46 | 47)) => 1,
                            ("dx.op.dot2.f32" | "dx.op.dot3.f32" | "dx.op.dot4.f32", _) => 1,
                            ("dx.op.legacyF32ToF16", _) | ("dx.op.legacyF16ToF32", _) => 1,
                            _ => 0,
                        };
                        if rule == 0 {
                            if !name.starts_with("dx.op.") {
                                any = EXACT;
                            } else if name.contains("tomic")
                                || ((name.contains("ufferLoad") || name.contains("textureLoad"))
                                    && !args.get(1).is_some_and(|&h| self.read_only_handle(h)))
                            {
                                handles = EXACT;
                            }
                        }
                        if rule == 3 {
                            ask.extend(args.iter().take(3).map(|&a| (a, ALIKE)));
                            ask.extend(args.iter().skip(3).map(|&a| (a, how)));
                        } else {
                            let to = match rule {
                                0 => EXACT,
                                1 => how,
                                _ => ALIKE,
                            };
                            ask.extend(args.iter().map(|&a| (a, to)));
                        }
                    }
                    op => for_each_operand(op, |v| ask.push((v, EXACT))),
                }
                for (v, to) in ask {
                    raise(&mut asked, &mut work, idx(v), to);
                }
            }
            let most = variables.values().copied().max().unwrap_or(0);
            let reads = any.max(pointers).max(handles).max(most);
            for &(i, w) in &writes {
                let how = match w {
                    Write::Any => if reads > 0 { EXACT } else { 0 },
                    Write::Handle => if any.max(handles) > 0 { EXACT } else { 0 },
                    Write::Variable(Some(g)) => any.max(pointers).max(variables.get(&g).copied().unwrap_or(0)),
                    Write::Variable(None) => any.max(pointers).max(most),
                };
                if how == 0 || asked[i] >= how {
                    continue;
                }
                asked[i] = how;
                match &self.insts[i].op {
                    Op::Store(p, v) => {
                        raise(&mut asked, &mut work, idx(*v), how);
                        raise(&mut asked, &mut work, idx(*p), EXACT);
                    }
                    op => {
                        asked[i] = EXACT;
                        work.push(i);
                        for_each_operand(op, |v| raise(&mut asked, &mut work, idx(v), EXACT));
                    }
                }
            }
            if work.is_empty() {
                break;
            }
        }
        let mut to: FxHashMap<V, V> = FxHashMap::default();
        for &(g, m) in products {
            if idx(g).is_some_and(|i| asked[i] < EXACT) {
                to.insert(g, m);
            }
        }
        if to.is_empty() {
            return 0;
        }
        for inst in &mut self.insts {
            map_operands(&mut inst.op, |v| {
                if let Some(&m) = to.get(v) {
                    *v = m;
                }
            });
        }
        to.len()
    }

    pub(crate) fn may_be_non_finite(&self, v: V, depth: u32) -> bool {
        match v {
            V::Const(_) => self.float_k(v).is_some_and(|x| !x.is_finite()),
            V::Inst(idx) => {
                let inst = &self.insts[idx as usize];
                match &inst.op {
                    Op::Bin(Bin::SDiv, _, _) => matches!(self.types[inst.ty.0 as usize], TypeDef::Float),
                    Op::Call(f, args) => {
                        if self.funcs[*f as usize].name.as_str() != "dx.op.unary.f32" {
                            return false;
                        }
                        match args.first().and_then(|&op| self.int_value(op)) {
                            Some(21 | 23 | 25) => true,
                            Some(6) if depth > 0 => args.get(1).is_some_and(|&a| self.may_be_non_finite(a, depth - 1)),
                            _ => false,
                        }
                    }
                    Op::Bin(Bin::Sub, a, b)
                        if depth > 0
                            && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && self.float_k(*a) == Some(0.0) =>
                    {
                        self.may_be_non_finite(*b, depth - 1)
                    }
                    Op::Select(_, t, f) if depth > 0 => {
                        self.may_be_non_finite(*t, depth - 1) || self.may_be_non_finite(*f, depth - 1)
                    }
                    Op::Phi(arms) if depth > 0 => arms.iter().any(|&(a, _)| self.may_be_non_finite(a, depth - 1)),
                    Op::Cast(Cast::Bitcast, x) if depth > 0 => self.may_be_non_finite(*x, depth - 1),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    pub fn int_value(&self, v: V) -> Option<i64> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Int(x) => Some(x),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn is_integer_conversion(&self, mut v: V) -> bool {
        while let V::Inst(i) = v {
            match self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, inner) => v = inner,
                Op::Cast(Cast::UiToFp | Cast::SiToFp, _) => return true,
                _ => break,
            }
        }
        false
    }

    pub(crate) fn i32_k(&self, v: V) -> Option<u32> {
        match v {
            V::Const(i) => {
                let (ty, c) = &self.consts[i as usize];
                match (&self.types[ty.0 as usize], c) {
                    (TypeDef::Int(32), Const::Int(x)) => Some(*x as u32),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub fn float_k(&self, mut v: V) -> Option<f32> {
        loop {
            match v {
                V::Const(i) => {
                    return match self.consts[i as usize].1 {
                        Const::Float(bits) => Some(f32::from_bits(bits)),
                        Const::Int(bits)
                            if matches!(self.types[self.consts[i as usize].0.0 as usize], TypeDef::Int(32)) =>
                        {
                            Some(f32::from_bits(bits as u32))
                        }
                        _ => None,
                    };
                }
                V::Inst(i) => match self.insts[i as usize].op {
                    Op::Cast(Cast::Bitcast, inner) => v = inner,
                    _ => return None,
                },
                _ => return None,
            }
        }
    }

    #[cfg(all(test, windows))]
    pub(super) fn typed_buffer_accesses(&self) -> impl Iterator<Item = (&str, [i64; 2], Option<i64>)> {
        self.insts.iter().filter_map(move |inst| {
            let Op::Call(func, args) = &inst.op else { return None };
            let name = self.funcs[*func as usize].name.as_str();
            let store = name.starts_with("dx.op.bufferStore.");
            if !store && !name.starts_with("dx.op.bufferLoad.") {
                return None;
            }
            let V::Inst(handle) = *args.get(1)? else { return None };
            let Op::Call(annotate, props) = &self.insts[handle as usize].op else { return None };
            if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *props.get(2)? else { return None };
            let Const::Aggregate(values) = &self.consts[props as usize].1 else { return None };
            let [kind, format] = values.as_slice() else { return None };
            let props = [self.int_value(V::Const(*kind))?, self.int_value(V::Const(*format))?];
            let mask = if store { self.int_value(*args.last()?) } else { None };
            Some((name, props, mask))
        })
    }

    #[cfg(test)]
    pub(super) fn cbuffer_rows(&self, handle: V) -> Vec<(i64, Option<V>)> {
        self.insts.iter().filter_map(|inst| {
            let Op::Call(func, args) = &inst.op else { return None };
            if !self.funcs[*func as usize].name.starts_with("dx.op.cbufferLoadLegacy.") || args.get(1) != Some(&handle) {
                return None;
            }
            let row = *args.get(2)?;
            if let Some(r) = self.int_value(row) {
                return Some((r, None));
            }
            let V::Inst(i) = row else { return None };
            let Op::Bin(Bin::Add, a, b) = self.insts[i as usize].op else { return None };
            Some((self.int_value(a)?, Some(b)))
        }).collect()
    }

    pub fn replace_const(&mut self, old: V, new: V) {
        if let (V::Const(o), V::Const(n)) = (old, new) {
            if o == n || self.consts[o as usize] == self.consts[n as usize] {
                return;
            }
            let new_entry = self.consts[n as usize].clone();
            let old_entry = std::mem::replace(&mut self.consts[o as usize], new_entry);
            if self.const_ids.get(&old_entry) == Some(&o) {
                self.const_ids.remove(&old_entry);
            }
            self.i32_cache = I32Cache::default();
        }
    }

    pub(crate) fn existing_dx_op(
        &self,
        name: &str,
        ret: Ty,
        opcode_ty: Ty,
        args: &[V],
    ) -> Option<V> {
        let mut buf = [0u8; 64];
        let id = if 6 + name.len() <= buf.len() {
            buf[..6].copy_from_slice(b"dx.op.");
            buf[6..6 + name.len()].copy_from_slice(name.as_bytes());
            let key = std::str::from_utf8(&buf[..6 + name.len()]).ok()?;
            *self.func_ids.get(key)?
        } else {
            let full = format!("dx.op.{name}");
            *self.func_ids.get(&full)?
        };
        let fty = self.funcs[id as usize].ty;
        let TypeDef::Func(f_ret, ref f_params) = self.types[fty.0 as usize] else {
            return None;
        };
        if f_ret != ret || f_params.len() != 1 + args.len() || f_params[0] != opcode_ty {
            return None;
        }
        for (&p, &a) in f_params[1..].iter().zip(args) {
            if p != self.type_of(a) {
                return None;
            }
        }
        Some(V::Func(id))
    }

    pub fn function(&mut self, name: &str, ty: Ty, attr: Option<Attr>, body: bool) -> V {
        if let Some(&i) = self.func_ids.get(name) {
            return V::Func(i);
        }
        let i = self.funcs.len() as u32;
        self.funcs.push(Func {
            name: name.into(),
            ty,
            attr,
            body,
        });
        self.func_ids.insert(name.into(), i);
        V::Func(i)
    }

    pub fn global(&mut self, name: &str, ty: Ty, space: u32) -> V {
        let ptr = self.ptr_in(ty, space);
        self.globals.push(Global {
            name: name.into(),
            ty,
            ptr,
            space,
            init: None,
            mutable: false,
        });
        V::Global(self.globals.len() as u32 - 1)
    }

    pub fn constant_global(&mut self, name: &str, init: V) -> V {
        let V::Const(i) = init else {
            panic!("a global initialised with a non-constant")
        };
        let ty = self.consts[i as usize].0;
        let g = self.global(name, ty, 0);
        if let V::Global(n) = g {
            self.globals[n as usize].init = Some(i);
        }
        g
    }

    pub fn private_global(&mut self, name: &str, init: V) -> V {
        let g = self.constant_global(name, init);
        if let V::Global(n) = g {
            self.globals[n as usize].mutable = true;
        }
        g
    }

    pub fn new_block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }

    pub fn type_of(&self, v: V) -> Ty {
        match v {
            V::Global(i) => self.globals[i as usize].ptr,
            V::Const(i) => self.consts[i as usize].0,
            V::Inst(i) => self.insts[i as usize].ty,
            V::Func(i) => {
                let t = self.funcs[i as usize].ty;
                *self
                    .type_ids
                    .get(&TypeDef::Ptr(t, 0))
                    .map(|t| Ty(*t))
                    .as_ref()
                    .expect("function pointer type")
            }
        }
    }

    fn push(&mut self, block: usize, ty: Ty, op: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        self.blocks[block].body.push(i);
        V::Inst(i)
    }

    pub fn bin(&mut self, block: usize, op: Bin, a: V, b: V) -> V {
        let ty = self.type_of(a);
        self.push(block, ty, Op::Bin(op, a, b))
    }
    pub fn cast(&mut self, block: usize, op: Cast, v: V, to: Ty) -> V {
        self.push(block, to, Op::Cast(op, v))
    }
    pub fn cmp(&mut self, block: usize, pred: u8, a: V, b: V) -> V {
        let t = self.int(1);
        self.push(block, t, Op::Cmp(pred, a, b))
    }
    pub fn select(&mut self, block: usize, c: V, t: V, f: V) -> V {
        let ty = self.type_of(t);
        self.push(block, ty, Op::Select(c, t, f))
    }
    pub fn extract(&mut self, block: usize, agg: V, index: u32) -> V {
        let ty = match &self.types[self.type_of(agg).0 as usize] {
            TypeDef::Struct(_, f) => f[index as usize],
            TypeDef::Array(_, t) => *t,
            t => panic!("extractvalue from {t:?}"),
        };
        self.push(block, ty, Op::Extract(agg, index))
    }
    pub fn call(&mut self, block: usize, f: V, args: Vec<V>) -> V {
        let V::Func(i) = f else {
            panic!("call of a non-function")
        };
        let TypeDef::Func(ret, _) = self.types[self.funcs[i as usize].ty.0 as usize] else {
            unreachable!()
        };
        self.push(block, ret, Op::Call(i, args))
    }
    pub fn phi(&mut self, block: usize, ty: Ty) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty,
            op: Op::Phi(Vec::new()),
        });
        self.blocks[block].phis.push(i);
        V::Inst(i)
    }
    pub fn element(&mut self, block: usize, ptr: V, index: V) -> V {
        let TypeDef::Ptr(arr, space) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("element of a non-pointer")
        };
        let TypeDef::Array(_, elem) = self.types[arr.0 as usize] else {
            panic!("element of a non-array")
        };
        let ty = self.ptr_in(elem, space);
        let zero = self.i32(0);
        self.push(block, ty, Op::Gep(arr, ptr, vec![zero, index]))
    }
    pub fn load(&mut self, block: usize, ptr: V) -> V {
        let TypeDef::Ptr(ty, _) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("load from a non-pointer")
        };
        self.push(block, ty, Op::Load(ptr))
    }
    pub fn store(&mut self, block: usize, ptr: V, value: V) {
        let void = self.void();
        self.push(block, void, Op::Store(ptr, value));
    }
    pub fn atomic(&mut self, block: usize, op: Rmw, ptr: V, value: V) -> V {
        let ty = self.type_of(value);
        self.push(block, ty, Op::AtomicRmw(op, ptr, value))
    }
    pub fn cmpxchg(&mut self, block: usize, ptr: V, expected: V, new: V) -> V {
        let (i32t, i1) = (self.type_of(new), self.int(1));
        let pair = self.ty(TypeDef::Struct(None, vec![i32t, i1]));
        let r = self.push(block, pair, Op::CmpXchg(ptr, expected, new));
        self.extract(block, r, 0)
    }

    pub fn set_phi(&mut self, phi: V, incoming: Vec<(V, usize)>) {
        let V::Inst(i) = phi else { panic!() };
        self.insts[i as usize].op = Op::Phi(incoming);
    }
    pub fn terminate(&mut self, block: usize, t: Term) {
        self.blocks[block].term = Some(t);
    }

    pub fn term(&self, block: usize) -> Option<Term> {
        self.blocks[block].term
    }

    pub(crate) fn reroute(&mut self, block: usize, to: usize) -> Option<Term> {
        for inst in &mut self.insts {
            if let Op::Phi(inc) = &mut inst.op {
                for (_, blk) in inc {
                    if *blk == block {
                        *blk = to;
                    }
                }
            }
        }
        self.blocks[block].term.take()
    }

    pub(crate) fn barrier_count(&self) -> u32 {
        let mut count = 0u32;
        for blk in &self.blocks {
            for &id in &blk.body {
                if let Op::Call(f, _) = &self.insts[id as usize].op
                    && self.funcs[*f as usize].name == "dx.op.barrier"
                {
                    count = count.saturating_add(1);
                }
            }
        }
        count
    }

    pub fn md_str(&mut self, s: &str) -> Md {
        self.mds.push(MdDef::Str(s.into()));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_value(&mut self, v: V) -> Md {
        let ty = self.type_of(v);
        self.mds.push(MdDef::Value(ty, v));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_node(&mut self, ops: Vec<Option<Md>>) -> Md {
        self.mds.push(MdDef::Node(ops));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn named_md(&mut self, name: &str, nodes: Vec<Md>) {
        self.named.push((name.into(), nodes));
    }

    fn live(&self) -> Vec<bool> {
        if self.blocks.iter().all(|b| b.phis.is_empty()) {
            return Vec::new();
        }
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && matches!(&self.insts[i as usize].op, Op::Phi(_))
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for b in &self.blocks {
            for &i in &b.body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    mark(&mut live, &mut work, v)
                });
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        live
    }

    fn successors(&self, b: usize) -> Succs {
        successors(self.blocks[b].term)
    }

    pub fn skip_empty_edges(&mut self) {
        let n = self.blocks.len();
        let reached = {
            let mut seen = vec![false; n];
            let mut stack = Vec::new();
            if n > 0 {
                seen[0] = true;
                stack.push(0usize);
            }
            while let Some(b) = stack.pop() {
                for &s in self.successors(b).iter() {
                    if !seen[s] {
                        seen[s] = true;
                        stack.push(s);
                    }
                }
            }
            seen
        };
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for b in (0..n).filter(|&b| reached[b]) {
            for &s in self.successors(b).iter() {
                preds[s].push(b);
            }
        }
        for t in 1..n {
            if !reached[t] || !self.blocks[t].phis.is_empty() || !self.blocks[t].body.is_empty() {
                continue;
            }
            let Some(Term::Br(target)) = self.blocks[t].term else {
                continue;
            };
            let [p] = preds[t][..] else { continue };
            if target == t || p == t || self.successors(p).contains(&target) {
                continue;
            }
            let to = |x: usize| if x == t { target } else { x };
            self.blocks[p].term = match self.blocks[p].term {
                Some(Term::Br(x)) => Some(Term::Br(to(x))),
                Some(Term::CondBr(c, x, y)) => Some(Term::CondBr(c, to(x), to(y))),
                other => other,
            };
            for &id in &self.blocks[target].phis {
                if let Op::Phi(incoming) = &mut self.insts[id as usize].op {
                    for (_, from) in incoming.iter_mut() {
                        if *from == t {
                            *from = p;
                        }
                    }
                }
            }
            preds[t].clear();
            if let Some(k) = preds[target].iter().position(|&q| q == t) {
                preds[target][k] = p;
            }
            self.blocks[t].term = Some(Term::Ret);
        }
    }

    pub fn single_latches(&mut self) {
        let analysis = self.analyze();
        let split = self.split_shared_latches(&analysis.0, &analysis.2);
        if split {
            let analysis = self.analyze();
            self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
        } else {
            self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
        }
    }

    pub fn unify_pixel_discards(&mut self) -> usize {
        let Some(&discard_fn) = self.func_ids.get("dx.op.discard") else {
            return 0;
        };
        let (rpo, _, _) = self.analyze();
        let returns: Vec<usize> = rpo
            .into_iter()
            .filter(|&block| matches!(self.blocks[block].term, Some(Term::Ret)))
            .collect();
        if returns.len() < 2 {
            return 0;
        }

        struct Deferred {
            block: usize,
            always_true: bool,
            conditions: Vec<V>,
            discards: usize,
        }

        let mut plan = Vec::with_capacity(returns.len());
        let mut moved = 0usize;
        let mut active_moved = 0usize;

        for block in returns {
            let mut saw_active_discard = false;
            let mut blocked = false;
            let mut always_true = false;
            let mut conditions = Vec::new();
            let mut discards = 0usize;
            let mut active_discards = 0usize;

            for &id in &self.blocks[block].body {
                match &self.insts[id as usize].op {
                    Op::Call(function, args) if *function == discard_fn && args.len() >= 2 => {
                        discards += 1;
                        match self.int_value(args[1]) {
                            Some(0) => {}
                            Some(_) => {
                                saw_active_discard = true;
                                active_discards += 1;
                                always_true = true;
                            }
                            None => {
                                saw_active_discard = true;
                                active_discards += 1;
                                if !always_true && !conditions.contains(&args[1]) {
                                    conditions.push(args[1]);
                                }
                            }
                        }
                    }
                    op if saw_active_discard => {
                        let has_effect = match op {
                            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                            Op::Call(function, _) => {
                                let function = &self.funcs[*function as usize];
                                let name = function.name.strip_prefix("dx.op.").unwrap_or(&function.name);
                                let lane_sensitive = name.starts_with("wave")
                                    || name.starts_with("quad")
                                    || name.starts_with("isHelperLane");
                                !name.starts_with("storeOutput")
                                    && (lane_sensitive
                                        || matches!(opt::effect(function), opt::Effect::Lanes | opt::Effect::Writes))
                            }
                            _ => false,
                        };
                        if has_effect {
                            blocked = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }

            if blocked {
                continue;
            }
            moved += discards;
            active_moved += active_discards;
            plan.push(Deferred {
                block,
                always_true,
                conditions,
                discards,
            });
        }

        if active_moved == 0 || plan.len() < 2 {
            return 0;
        }

        let exit = self.new_block();
        let i1 = self.int(1);
        let killed = self.phi(exit, i1);
        let mut incoming = Vec::with_capacity(plan.len());

        for deferred in plan {
            if deferred.discards > 0 {
                self.blocks[deferred.block].body.retain(|&id| {
                    !matches!(
                        &self.insts[id as usize].op,
                        Op::Call(function, _) if *function == discard_fn
                    )
                });
            }

            let condition = if deferred.always_true {
                self.bool(true)
            } else if deferred.conditions.is_empty() {
                self.bool(false)
            } else {
                let mut combined = deferred.conditions[0];
                for &condition in &deferred.conditions[1..] {
                    combined = self.bin(deferred.block, Bin::Or, combined, condition);
                }
                combined
            };
            incoming.push((condition, deferred.block));
            self.terminate(deferred.block, Term::Br(exit));
        }

        self.set_phi(killed, incoming);
        let opcode = self.i32(82);
        self.call(exit, V::Func(discard_fn), vec![opcode, killed]);
        self.terminate(exit, Term::Ret);
        moved
    }

    fn split_shared_latches(&mut self, rpo: &[usize], idom: &[usize]) -> bool {
        let mut changed = false;
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &u in rpo {
            let Some(Term::CondBr(c, t, f)) = self.blocks[u].term else { continue };
            if t == f || !dominates(t, u) || !dominates(f, u) {
                continue;
            }
            let outer_is_t = dominates(t, f);
            let outer = if outer_is_t { t } else { f };
            let latch = self.new_block();
            self.terminate(latch, Term::Br(outer));
            for p in self.blocks[outer].phis.clone() {
                if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                    for x in inc.iter_mut().filter(|x| x.1 == u) {
                        x.1 = latch;
                    }
                }
            }
            self.blocks[u].term = Some(if outer_is_t {
                Term::CondBr(c, latch, f)
            } else {
                Term::CondBr(c, t, latch)
            });
            changed = true;
        }
        changed
    }

    fn unify_latches(&mut self, rpo: &[usize], preds: &[Vec<usize>], idom: &[usize]) {
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &h in rpo {
            let mut back: Vec<usize> = preds[h].iter().copied().filter(|&u| dominates(h, u)).collect();
            back.sort_unstable();
            back.dedup();
            if back.len() < 2 {
                continue;
            }
            let latch = self.new_block();
            self.terminate(latch, Term::Br(h));
            for p in self.blocks[h].phis.clone() {
                let ty = self.insts[p as usize].ty;
                let Op::Phi(incoming) = self.insts[p as usize].op.clone() else { continue };
                let (round, mut kept): (Vec<_>, Vec<_>) = incoming.into_iter().partition(|x| back.contains(&x.1));
                let Some(&(first, _)) = round.first() else { continue };
                let v = if round.iter().all(|x| x.0 == first) {
                    first
                } else {
                    let q = self.phi(latch, ty);
                    self.set_phi(q, round);
                    q
                };
                kept.push((v, latch));
                self.set_phi(V::Inst(p), kept);
            }
            let to = |b: usize| if b == h { latch } else { b };
            for &u in &back {
                self.blocks[u].term = match self.blocks[u].term {
                    Some(Term::Br(t)) => Some(Term::Br(to(t))),
                    Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(c, to(t), to(f))),
                    other => other,
                };
            }
        }
    }

    fn analyze(&self) -> (Vec<usize>, Vec<Vec<usize>>, Vec<usize>) {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let rpo = post;
        let mut order = vec![usize::MAX; n];
        for (i, &b) in rpo.iter().enumerate() {
            order[b] = i;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &rpo {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in rpo.iter().skip(1) {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    new = if new == usize::MAX {
                        p
                    } else {
                        let (mut x, mut y) = (p, new);
                        while x != y {
                            while order[x] > order[y] {
                                x = idom[x];
                            }
                            while order[y] > order[x] {
                                y = idom[y];
                            }
                        }
                        x
                    };
                }
                if new != idom[b] {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        (rpo, preds, idom)
    }

    fn is_limit_exit(&self, b: usize, reached: &[bool]) -> bool {
        let blk = &self.blocks[b];
        if !matches!(blk.term, Some(Term::Ret)) || !blk.phis.is_empty() || !blk.body.is_empty() {
            return false;
        }
        let mut entered = false;
        for p in (0..self.blocks.len()).filter(|&p| reached.get(p).copied().unwrap_or(false)) {
            match self.blocks[p].term {
                Some(Term::CondBr(c, t, f)) if t == b || f == b => {
                    let V::Inst(ci) = c else { return false };
                    let Op::Cmp(pred::IULT, next, k) = self.insts[ci as usize].op else { return false };
                    if t == b || self.int_value(k).is_none_or(|k| k < 128) {
                        return false;
                    }
                    let V::Inst(ni) = next else { return false };
                    let Op::Bin(Bin::Add, V::Inst(count), one) = self.insts[ni as usize].op else { return false };
                    if self.int_value(one) != Some(1) || !self.blocks[t].phis.contains(&count) {
                        return false;
                    }
                    let limit = self.int_value(k).unwrap_or(0);
                    if !self.leaves_before_limit(p, t, count, limit, reached) {
                        return false;
                    }
                    entered = true;
                }
                Some(Term::Br(t)) if t == b => return false,
                _ => {}
            }
        }
        entered
    }

    fn upper_bound(&self, v: V) -> Option<u64> {
        if let Some(c) = self.int_value(v) {
            return u64::try_from(c).ok().map(|c| c & 0xFFFF_FFFF);
        }
        let V::Inst(i) = v else { return None };
        match self.insts[i as usize].op {
            Op::Bin(Bin::LShr, _, k) => self.int_value(k).filter(|k| (0..32).contains(k)).map(|k| 0xFFFF_FFFFu64 >> k),
            Op::Bin(Bin::And, a, b) => match (self.int_value(a), self.int_value(b)) {
                (Some(m), _) | (_, Some(m)) => u64::try_from(m).ok().map(|m| m & 0xFFFF_FFFF),
                _ => None,
            },
            _ => None,
        }
    }

    fn leaves_before_limit(&self, latch: usize, header: usize, count: u32, limit: i64, reached: &[bool]) -> bool {
        let live = |b: usize| reached.get(b).copied().unwrap_or(false);
        let n_blocks = self.blocks.len();
        let preds = |to: usize| -> Vec<usize> {
            (0..n_blocks).filter(|&q| live(q) && successors(self.blocks[q].term).contains(&to)).collect()
        };
        let header_preds = preds(header);
        if header_preds.len() != 2 || !header_preds.contains(&latch) {
            return false;
        }
        let pre = header_preds[usize::from(header_preds[0] == latch)];
        let zero_from_pre = |inc: &[(V, usize)]| inc.iter().any(|&(v, from)| from == pre && self.int_value(v) == Some(0));
        let Op::Phi(ref count_inc) = self.insts[count as usize].op else { return false };
        if !zero_from_pre(count_inc) {
            return false;
        }
        let steps = |phi: u32, v: V| {
            let V::Inst(n) = v else { return false };
            matches!(self.insts[n as usize].op, Op::Bin(Bin::Add, V::Inst(x), one) if x == phi && self.int_value(one) == Some(1))
        };
        let pre_preds = preds(pre);
        let guard = match pre_preds.as_slice() {
            [g] => match self.blocks[*g].term {
                Some(Term::CondBr(V::Inst(c), _, f)) if f == pre => match self.insts[c as usize].op {
                    Op::Cmp(pred::EQ, n, z) if self.int_value(z) == Some(0) => Some(n),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let Some(n_guarded) = guard else { return false };
        if self.upper_bound(n_guarded).is_none_or(|b| b >= limit as u64) {
            return false;
        }
        for &phi in &self.blocks[header].phis {
            if phi == count {
                continue;
            }
            let Op::Phi(ref inc) = self.insts[phi as usize].op else { continue };
            if !zero_from_pre(inc) || !inc.iter().any(|&(v, from)| from == latch && steps(phi, v)) {
                continue;
            }
            for q in (0..n_blocks).filter(|&q| live(q)) {
                let Some(Term::CondBr(V::Inst(c), out, on)) = self.blocks[q].term else { continue };
                if on != latch || out == latch || out == header || preds(latch) != [q] {
                    continue;
                }
                let Op::Cmp(pred::EQ, a, b) = self.insts[c as usize].op else { continue };
                let hit = |x: V, y: V| steps(phi, x) && y == n_guarded;
                if hit(a, b) || hit(b, a) {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn fold_mesh_wave32(&mut self, passes: u32, i32t: Ty) -> bool {
        use std::collections::HashSet;

        if !(2..=4).contains(&passes) || self.blocks.is_empty() {
            return false;
        }
        if self.globals.iter().any(|g| g.init.is_none()) {
            return false;
        }
        if !self.blocks[0].phis.is_empty() {
            return false;
        }
        let old_n = self.blocks.len();
        let reached = self.reached();
        for b in (0..old_n).filter(|&b| reached[b]) {
            if successors(self.blocks[b].term).contains(&0) {
                return false;
            }
        }

        let effects = self.effects();
        let mut counts_inst: Option<u32> = None;
        let mut counts_block = 0usize;
        let mut own_counts = false;
        let mut tid_insts: HashSet<u32> = HashSet::new();
        let mut ret_count = 0usize;
        let mut reads_first_lane = false;

        for b in (0..old_n).filter(|&b| reached[b]) {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                ret_count += 1;
            }
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                match &self.insts[i as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return false,
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        let code = args.first().and_then(|&a| self.int_value(a));
                        if code == Some(80)
                            || short == "barrier"
                            || short == "discard"
                            || short.starts_with("bufferStore")
                            || short.starts_with("rawBufferStore")
                            || short.starts_with("textureStore")
                            || short.starts_with("atomic")
                        {
                            return false;
                        }
                        if short.starts_with("quad")
                            || (short.starts_with("wave") && code != Some(118))
                        {
                            return false;
                        }
                        reads_first_lane |= code == Some(118);
                        if self.class(&effects, i) == opt::Effect::Writes {
                            let allowed_mesh_write = code == Some(168)
                                || code == Some(169)
                                || short.starts_with("storeVertexOutput")
                                || short.starts_with("storePrimitiveOutput");
                            if !allowed_mesh_write {
                                return false;
                            }
                        }
                        if code == Some(93) {
                            return false;
                        }
                        if code == Some(95) {
                            let comp = args.get(1).and_then(|&a| self.int_value(a));
                            if comp != Some(0) {
                                return false;
                            }
                            tid_insts.insert(i);
                        } else if code == Some(96) {
                            tid_insts.insert(i);
                        } else if code == Some(168) {
                            if counts_inst.is_some() {
                                return false;
                            }
                            let v_const = args.get(1).is_some_and(|a| matches!(a, V::Const(_)));
                            let p_const = args.get(2).is_some_and(|a| matches!(a, V::Const(_)));
                            own_counts = !(b == 0 && v_const && p_const);
                            counts_inst = Some(i);
                            counts_block = b;
                        }
                    }
                    _ => {}
                }
            }
        }

        let Some(counts_inst) = counts_inst else {
            return false;
        };
        if ret_count == 0 || tid_insts.is_empty() {
            return false;
        }
        let limit_exits = (1..old_n).filter(|&b| reached[b] && self.is_limit_exit(b, &reached)).count();
        if reads_first_lane && ret_count - limit_exits > 1 {
            return false;
        }

        let slice = if own_counts {
            let Some(slice) = self.count_slice(counts_inst, counts_block, &tid_insts, &effects) else {
                return false;
            };
            Some(slice)
        } else {
            None
        };

        let old_body = std::mem::take(&mut self.blocks[0].body);
        let old_term = self.blocks[0].term.take();
        let old_entry = self.new_block();

        for b in (1..old_n).filter(|&b| reached[b]) {
            for &pid in &self.blocks[b].phis {
                if let Op::Phi(inc) = &mut self.insts[pid as usize].op {
                    for (_, from) in inc.iter_mut() {
                        if *from == 0 {
                            *from = old_entry;
                        }
                    }
                }
            }
        }

        if !own_counts {
            self.blocks[0].body.push(counts_inst);
        }
        let fty = self.func_ty(i32t, vec![i32t]);
        self.ptr(fty);
        let flat_fn = self.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = self.i32(96);
        let lane = self.call(0, flat_fn, vec![op96]);

        let mut hoisted: HashSet<u32> = HashSet::new();
        let mut old_entry_body: Vec<u32> = Vec::with_capacity(old_body.len());
        for inst_id in old_body {
            if inst_id == counts_inst || tid_insts.contains(&inst_id) {
                continue;
            }
            let pure = self.class(&effects, inst_id) == opt::Effect::Pure;
            let mut deps_ok = pure;
            if deps_ok {
                for_each_operand(&self.insts[inst_id as usize].op, |v| {
                    if let V::Inst(dep) = v
                        && (tid_insts.contains(&dep) || !hoisted.contains(&dep))
                    {
                        deps_ok = false;
                    }
                });
            }
            if deps_ok {
                self.blocks[0].body.push(inst_id);
                hoisted.insert(inst_id);
            } else {
                old_entry_body.push(inst_id);
            }
        }
        self.blocks[old_entry].body = old_entry_body;
        self.blocks[old_entry].term = old_term;

        let loop_header = self.new_block();
        let loop_latch = self.new_block();
        let exit_block = self.new_block();

        let mut before = 0usize;
        let mut rows = None;
        if let Some(slice) = &slice {
            let (at, v, p) = self.counts_ahead(slice, counts_inst, counts_block, old_entry, &hoisted, &tid_insts);
            before = at;
            let more = self.cmp(at, pred::IUGT, v, p);
            rows = Some(self.select(at, more, v, p));
        }
        self.terminate(before, Term::Br(loop_header));

        let iter = self.phi(loop_header, i32t);
        let five = self.i32(5);
        let base = self.bin(loop_header, Bin::Shl, iter, five);
        let flat = self.bin(loop_header, Bin::Add, lane, base);
        self.terminate(loop_header, Term::Br(old_entry));

        let one = self.i32(1);
        let next_iter = self.bin(loop_latch, Bin::Add, iter, one);
        let limit = self.i32(passes);
        let mut cont = self.cmp(loop_latch, pred::IULT, next_iter, limit);
        if let Some(rows) = rows {
            let first = self.bin(loop_latch, Bin::Shl, next_iter, five);
            let holds = self.cmp(loop_latch, pred::IULT, first, rows);
            cont = self.bin(loop_latch, Bin::And, cont, holds);
        }
        self.terminate(loop_latch, Term::CondBr(cont, loop_header, exit_block));

        self.terminate(exit_block, Term::Ret);

        let zero = self.i32(0);
        self.set_phi(iter, vec![(zero, before), (next_iter, loop_latch)]);

        for b in 1..old_n {
            if !reached[b] {
                self.blocks[b].phis.clear();
                self.blocks[b].body.clear();
                self.blocks[b].term = Some(Term::Ret);
                continue;
            }
            self.blocks[b].body.retain(|id| !tid_insts.contains(id));
        }
        for b in (1..old_n)
            .filter(|&b| reached[b])
            .chain(std::iter::once(old_entry))
        {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                self.blocks[b].term = Some(Term::Br(loop_latch));
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = self.blocks[b].term
                && let V::Inst(id) = *c
                && tid_insts.contains(&id)
            {
                *c = flat;
            }
            let ids: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for id in ids {
                map_operands(&mut self.insts[id as usize].op, |v| {
                    if let V::Inst(orig) = *v
                        && tid_insts.contains(&orig)
                    {
                        *v = flat;
                    }
                });
            }
        }
        if own_counts {
            let effects = self.effects();
            self.drop_dead_insts(&effects);
            self.join_same_tests();
            self.ahead_of_passes(before, loop_header, loop_latch);
        }
        true
    }

    fn ahead_of_passes(&mut self, before: usize, loop_header: usize, loop_latch: usize) {
        use std::collections::HashSet;
        let effects = self.effects();
        let (rpo, _, idom) = self.analyze();
        let mut always = HashSet::from([loop_latch]);
        let mut b = loop_latch;
        while b != loop_header {
            b = idom[b];
            always.insert(b);
        }
        let at = rpo.iter().position(|&b| b == loop_header).unwrap();
        let mut out: HashSet<u32> = HashSet::new();
        for &b in &rpo[..at] {
            out.extend(self.blocks[b].phis.iter().chain(&self.blocks[b].body));
        }
        for &b in &rpo[at..] {
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut keep = Vec::new();
            for i in body {
                let op = &self.insts[i as usize].op;
                let code = match op {
                    Op::Call(_, a) => a.first().and_then(|&a| self.int_value(a)),
                    _ => None,
                };
                let class = self.class(&effects, i);
                let mut same = matches!(class, opt::Effect::Pure)
                    || matches!(class, opt::Effect::Reads) && code == Some(139) && always.contains(&b);
                same &= !matches!(code, Some(218 | 96)) && !matches!(op, Op::Phi(_));
                same &= always.contains(&b) || self.defined_anywhere(i);
                for_each_operand(op, |v| {
                    if let V::Inst(x) = v {
                        same &= out.contains(&x);
                    }
                });
                if same {
                    out.insert(i);
                    self.blocks[before].body.push(i);
                } else {
                    keep.push(i);
                }
            }
            self.blocks[b].body = keep;
        }
    }

    fn join_same_tests(&mut self) {
        let reached = self.reached();
        let n = self.blocks.len();
        let mut ins = vec![0usize; n];
        for b in (0..n).filter(|&b| reached[b]) {
            for &s in successors(self.blocks[b].term).iter() {
                ins[s] += 1;
            }
        }
        for x in (0..n).filter(|&b| reached[b]) {
            let Some(Term::CondBr(c, first, mut join)) = self.blocks[x].term else { continue };
            let mut last = first;
            loop {
                let blk = &self.blocks[join];
                let Some(Term::CondBr(again, next, past)) = blk.term else { break };
                if again != c
                    || ins[join] != 2
                    || !blk.phis.is_empty()
                    || !blk.body.is_empty()
                    || last == join
                    || ins[last] != 1
                    || ins[next] != 1
                    || next == past
                    || !matches!(self.blocks[last].term, Some(Term::Br(t)) if t == join)
                {
                    break;
                }
                self.blocks[last].term = Some(Term::Br(next));
                self.blocks[x].term = Some(Term::CondBr(c, first, past));
                self.blocks[join].term = Some(Term::Ret);
                for id in self.blocks[past].phis.clone() {
                    if let Op::Phi(incoming) = &mut self.insts[id as usize].op {
                        for (_, from) in incoming.iter_mut().filter(|e| e.1 == join) {
                            *from = x;
                        }
                    }
                }
                (last, join) = (next, past);
            }
        }
    }

    fn count_slice(
        &self,
        call: u32,
        block: usize,
        tid: &std::collections::HashSet<u32>,
        effects: &[opt::Effect],
    ) -> Option<CountSlice> {
        use std::collections::HashSet;
        let (rpo, preds, idom) = self.analyze();
        let mut chain = vec![block];
        while *chain.last()? != 0 {
            let up = idom[*chain.last()?];
            if up == usize::MAX {
                return None;
            }
            chain.push(up);
        }
        chain.reverse();
        let inside = |k: usize| -> HashSet<usize> {
            let mut seen = HashSet::new();
            let mut stack: Vec<usize> = successors(self.blocks[chain[k]].term).to_vec();
            while let Some(b) = stack.pop() {
                if b != chain[k + 1] && seen.insert(b) {
                    stack.extend(successors(self.blocks[b].term).iter());
                }
            }
            seen
        };
        let sets: Vec<HashSet<usize>> = (0..chain.len() - 1).map(inside).collect();
        let mut home = vec![usize::MAX; self.insts.len()];
        for &b in &rpo {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                home[i as usize] = b;
            }
        }
        let mut need: HashSet<u32> = HashSet::new();
        let mut cloned = vec![false; sets.len()];
        let mut work: Vec<V> = Vec::new();
        for_each_operand(&self.insts[call as usize].op, |v| work.push(v));
        while let Some(v) = work.pop() {
            let V::Inst(i) = v else { continue };
            if tid.contains(&i) || !need.insert(i) {
                continue;
            }
            let op = &self.insts[i as usize].op;
            let phi = matches!(op, Op::Phi(_));
            let first_lane = matches!(op, Op::Call(_, a) if a.first().and_then(|&a| self.int_value(a)) == Some(118));
            match self.class(effects, i) {
                opt::Effect::Pure => {}
                opt::Effect::Reads if matches!(op, Op::Call(..)) => {}
                opt::Effect::Lanes if phi || first_lane => {}
                _ => return None,
            }
            for_each_operand(op, |v| work.push(v));
            let b = home[i as usize];
            let stretch = match chain.iter().position(|&c| c == b) {
                Some(0) if phi => return None,
                Some(k) if phi => Some(k - 1),
                Some(_) => None,
                None => Some(sets.iter().position(|s| s.contains(&b))?),
            };
            let Some(k) = stretch else { continue };
            if std::mem::replace(&mut cloned[k], true) {
                continue;
            }
            for &b in sets[k].iter().chain([&chain[k]]) {
                match self.blocks[b].term {
                    Some(Term::Br(_)) => {}
                    Some(Term::CondBr(c, ..)) => work.push(c),
                    _ => return None,
                }
            }
        }
        let mut order = vec![usize::MAX; self.blocks.len()];
        for (n, &b) in rpo.iter().enumerate() {
            order[b] = n;
        }
        let forward = |b: usize, set: &HashSet<usize>, top: Option<usize>| {
            preds[b].iter().all(|&p| order[p] < order[b] && (set.contains(&p) || Some(p) == top))
        };
        for (k, &c) in chain.iter().enumerate() {
            let holds = need.iter().any(|&i| home[i as usize] == c);
            if holds || cloned.get(k) == Some(&true) || k > 0 && cloned[k - 1] {
                let none = HashSet::new();
                let (set, top) = if k > 0 { (&sets[k - 1], Some(chain[k - 1])) } else { (&none, None) };
                if !forward(c, set, top) {
                    return None;
                }
            }
            if cloned.get(k) == Some(&true) && !sets[k].iter().all(|&b| forward(b, &sets[k], Some(c))) {
                return None;
            }
        }
        for (n, &b) in rpo.iter().enumerate() {
            for &p in preds[b].iter().filter(|&&p| order[p] >= n) {
                let mut body = HashSet::from([b]);
                let mut stack = vec![p];
                while let Some(x) = stack.pop() {
                    if body.insert(x) {
                        stack.extend(&preds[x]);
                    }
                }
                let taken = |x: usize| {
                    need.iter().any(|&i| home[i as usize] == x)
                        || (0..sets.len()).any(|k| cloned[k] && (sets[k].contains(&x) || chain[k] == x))
                };
                if body.contains(&block) || body.iter().any(|&x| taken(x)) {
                    return None;
                }
            }
        }
        let mut lanes: HashSet<u32> = HashSet::new();
        loop {
            let before = lanes.len();
            let hangs = |lanes: &HashSet<u32>, v: V| matches!(v, V::Inst(i) if tid.contains(&i) || lanes.contains(&i));
            let split: Vec<bool> = (0..sets.len())
                .map(|k| {
                    cloned[k]
                        && sets[k].iter().chain([&chain[k]]).any(
                            |&b| matches!(self.blocks[b].term, Some(Term::CondBr(c, ..)) if hangs(&lanes, c)),
                        )
                })
                .collect();
            for &i in &need {
                let op = &self.insts[i as usize].op;
                let mut on = false;
                for_each_operand(op, |v| on |= hangs(&lanes, v));
                if matches!(op, Op::Phi(_)) {
                    let b = home[i as usize];
                    let k = match chain.iter().position(|&c| c == b) {
                        Some(k) => k - 1,
                        None => sets.iter().position(|s| s.contains(&b))?,
                    };
                    on |= split[k];
                }
                if on {
                    lanes.insert(i);
                }
            }
            if lanes.len() == before {
                break;
            }
        }
        let between = sets
            .iter()
            .enumerate()
            .map(|(k, set)| {
                cloned[k].then(|| {
                    let mut set: Vec<usize> = set.iter().copied().collect();
                    set.sort_unstable_by_key(|&b| order[b]);
                    set
                })
            })
            .collect();
        Some(CountSlice { chain, between, need, lanes })
    }

    fn counts_ahead(
        &mut self,
        slice: &CountSlice,
        call: u32,
        block: usize,
        old_entry: usize,
        hoisted: &std::collections::HashSet<u32>,
        tid: &std::collections::HashSet<u32>,
    ) -> (usize, V, V) {
        let now = |b: usize| if b == 0 { old_entry } else { b };
        let mut made: HashMap<u32, V> = hoisted.iter().map(|&i| (i, V::Inst(i))).collect();
        let first = self.i32(0);
        made.extend(tid.iter().map(|&i| (i, first)));
        let mut stands: HashMap<usize, usize> = HashMap::new();
        let mut shared: HashMap<u32, V> = HashMap::new();
        let mut cur = 0usize;
        let copy = |m: &mut Self, from: usize, to: usize, made: &mut HashMap<u32, V>, stands: &HashMap<usize, usize>| {
            for id in m.blocks[from].phis.clone() {
                if !slice.need.contains(&id) {
                    continue;
                }
                let Op::Phi(incoming) = m.insts[id as usize].op.clone() else { unreachable!() };
                let ty = m.insts[id as usize].ty;
                let new = m.phi(to, ty);
                let incoming = incoming
                    .into_iter()
                    .map(|(v, b)| {
                        let v = if let V::Inst(i) = v { made[&i] } else { v };
                        (v, stands[&b])
                    })
                    .collect();
                m.set_phi(new, incoming);
                made.insert(id, new);
            }
            for id in m.blocks[from].body.clone() {
                if !slice.need.contains(&id) || made.contains_key(&id) {
                    continue;
                }
                let Inst { ty, mut op } = m.insts[id as usize].clone();
                map_operands(&mut op, |v| {
                    if let V::Inst(i) = *v {
                        *v = made[&i];
                    }
                });
                let new = m.push(to, ty, op);
                made.insert(id, new);
            }
        };
        for (k, &c) in slice.chain.iter().enumerate() {
            copy(self, now(c), cur, &mut made, &stands);
            stands.insert(now(c), cur);
            let Some(Some(set)) = slice.between.get(k) else { continue };
            for &b in set {
                let new = self.new_block();
                stands.insert(b, new);
            }
            let next = self.new_block();
            stands.insert(now(slice.chain[k + 1]), next);
            for &b in set {
                copy(self, b, stands[&b], &mut made, &stands);
            }
            for b in set.iter().copied().chain([c]) {
                let to = |b: usize| stands[&now(b)];
                let term = match self.blocks[now(b)].term {
                    Some(Term::Br(t)) => Term::Br(to(t)),
                    Some(Term::CondBr(c, t, f)) => {
                        let c = if let V::Inst(i) = c { made[&i] } else { c };
                        Term::CondBr(c, to(t), to(f))
                    }
                    _ => unreachable!(),
                };
                self.terminate(stands[&now(b)], term);
            }
            cur = next;
        }
        for &c in &slice.chain {
            for &i in self.blocks[now(c)].phis.iter().chain(&self.blocks[now(c)].body) {
                if slice.need.contains(&i) && !slice.lanes.contains(&i) && !hoisted.contains(&i) {
                    shared.insert(i, made[&i]);
                }
            }
        }
        let Op::Call(f, args) = self.insts[call as usize].op.clone() else { unreachable!() };
        let value = |v: V| if let V::Inst(i) = v { made[&i] } else { v };
        let (v, p) = (value(args[1]), value(args[2]));
        for (old, new) in [(args[1], v), (args[2], p)] {
            if let V::Inst(i) = old {
                shared.insert(i, new);
            }
        }
        self.insts[call as usize].op = Op::Call(f, vec![args[0], v, p]);
        self.blocks[now(block)].body.retain(|&i| i != call);
        self.blocks[cur].body.push(call);
        let swap = |v: &mut V| {
            if let V::Inst(i) = *v
                && let Some(&new) = shared.get(&i)
            {
                *v = new;
            }
        };
        let ahead: std::collections::HashSet<usize> = stands.values().copied().collect();
        for b in 0..self.blocks.len() {
            if ahead.contains(&b) {
                continue;
            }
            let ids: Vec<u32> = self.blocks[b].phis.iter().chain(&self.blocks[b].body).copied().collect();
            for id in ids {
                map_operands(&mut self.insts[id as usize].op, swap);
            }
            if let Some(Term::CondBr(c, ..)) = &mut self.blocks[b].term {
                swap(c);
            }
        }
        (cur, v, p)
    }

    #[cfg(test)]
    pub(crate) fn mesh_rows_of_lane(&self, lane: i64) -> Vec<(i64, i64)> {
        let mut vals: HashMap<u32, i64> = HashMap::new();
        let get = |vals: &HashMap<u32, i64>, v: V| match v {
            V::Inst(i) => vals.get(&i).copied().unwrap_or(0),
            _ => self.int_value(v).unwrap_or(0),
        };
        let mut out = Vec::new();
        let (mut b, mut prev) = (0usize, usize::MAX);
        for _ in 0..100_000 {
            let incoming: Vec<(u32, i64)> = self.blocks[b]
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(inc) = &self.insts[p as usize].op else { unreachable!() };
                    let v = inc.iter().find(|(_, from)| *from == prev).map(|&(v, _)| v);
                    (p, v.map_or(0, |v| get(&vals, v)))
                })
                .collect();
            vals.extend(incoming);
            for &i in &self.blocks[b].body {
                let x = match &self.insts[i as usize].op {
                    Op::Bin(op, l, r) => {
                        let (l, r) = (get(&vals, *l) as u32, get(&vals, *r) as u32);
                        i64::from(match op {
                            Bin::Add => l.wrapping_add(r),
                            Bin::Sub => l.wrapping_sub(r),
                            Bin::Mul => l.wrapping_mul(r),
                            Bin::Shl => l.wrapping_shl(r),
                            Bin::LShr => l.wrapping_shr(r),
                            Bin::And => l & r,
                            Bin::Or => l | r,
                            Bin::Xor => l ^ r,
                            _ => 0,
                        })
                    }
                    Op::Cmp(p, l, r) => {
                        let (l, r) = (get(&vals, *l) as u32, get(&vals, *r) as u32);
                        i64::from(match *p {
                            pred::EQ => l == r,
                            pred::NE => l != r,
                            pred::IUGT => l > r,
                            pred::IUGE => l >= r,
                            pred::IULT => l < r,
                            pred::IULE => l <= r,
                            pred::SGT => (l as i32) > (r as i32),
                            pred::SGE => (l as i32) >= (r as i32),
                            pred::SLT => (l as i32) < (r as i32),
                            pred::SLE => (l as i32) <= (r as i32),
                            _ => false,
                        })
                    }
                    Op::Select(c, t, f) => get(&vals, if get(&vals, *c) != 0 { *t } else { *f }),
                    Op::Cast(_, v) => get(&vals, *v),
                    Op::Call(_, args) => match args.first().and_then(|&a| self.int_value(a)) {
                        Some(95 | 96) => lane,
                        Some(code @ 169) => {
                            out.push((code, get(&vals, args[1])));
                            0
                        }
                        Some(code @ 171) => {
                            out.push((code, get(&vals, *args.last().unwrap())));
                            0
                        }
                        _ => 0,
                    },
                    _ => 0,
                };
                vals.insert(i, x);
            }
            prev = b;
            b = match self.blocks[b].term {
                Some(Term::Br(t)) => t,
                Some(Term::CondBr(c, t, f)) => {
                    if get(&vals, c) != 0 {
                        t
                    } else {
                        f
                    }
                }
                Some(Term::Ret) | None => return out,
            };
        }
        panic!("lane {lane} did not return");
    }

    #[cfg(test)]
    pub(crate) fn take_body(&mut self, b: usize) -> Vec<u32> {
        std::mem::take(&mut self.blocks[b].body)
    }

    #[cfg(test)]
    pub(crate) fn adopt_writes(&mut self, body: &[u32], b: usize, tid: V) {
        for &i in body {
            let code = match &self.insts[i as usize].op {
                Op::Call(_, a) => a.first().and_then(|&a| self.int_value(a)),
                _ => None,
            };
            if matches!(code, Some(169 | 171)) {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    if matches!(v, V::Inst(_)) {
                        *v = tid;
                    }
                });
                self.blocks[b].body.push(i);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn mesh_fold_summary(&self) -> (usize, usize, usize, usize) {
        let reached = self.reached();
        let mut counts_b0 = 0;
        let mut counts_all = 0;
        let mut flat_calls = 0;
        let mut n_reached = 0;
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            n_reached += 1;
            for &i in &blk.body {
                let code = match &self.insts[i as usize].op {
                    Op::Call(_, args) => args.first().and_then(|&a| self.int_value(a)),
                    _ => None,
                };
                match code {
                    Some(168) => {
                        counts_all += 1;
                        if b == 0 {
                            counts_b0 += 1;
                        }
                    }
                    Some(96) => flat_calls += 1,
                    _ => {}
                }
            }
        }
        (counts_b0, counts_all, flat_calls, n_reached)
    }

    pub fn write(&self) -> Vec<u8> {
        let est_words = self
            .insts
            .len()
            .saturating_mul(4)
            .saturating_add(self.consts.len().saturating_mul(2))
            .saturating_add(self.mds.len().saturating_mul(4))
            .saturating_add(256);
        let mut w = Writer::with_capacity(est_words);
        let mut r: Vec<u64> = Vec::with_capacity(16);
        w.bytes(b"BC\xC0\xDE");
        w.enter(MODULE_BLOCK, 3);
        w.record(1, &[1]);

        w.enter(PARAMATTR_GROUP_BLOCK, 3);
        for (id, kinds) in [
            (1, &[18u64, 20][..]),
            (2, &[18]),
            (3, &[18, 21]),
            (4, &[12, 18]),
        ] {
            r.clear();
            r.extend([id, 0xFFFF_FFFF]);
            for &k in kinds {
                r.extend([0, k]);
            }
            w.record(3, &r);
        }
        w.exit();
        w.enter(PARAMATTR_BLOCK, 3);
        for id in 1..=4 {
            w.record(2, &[id]);
        }
        w.exit();

        w.enter(TYPE_BLOCK, 4);
        w.record(1, &[self.types.len() as u64]);
        for t in &self.types {
            match t {
                TypeDef::Void => w.record(2, &[]),
                TypeDef::Float => w.record(3, &[]),
                TypeDef::Double => w.record(4, &[]),
                TypeDef::Int(b) => w.record(7, &[u64::from(*b)]),
                TypeDef::Ptr(p, space) => w.record(8, &[u64::from(p.0), u64::from(*space)]),
                TypeDef::Vector(n, e) => w.record(12, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Array(n, e) => w.record(11, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Struct(name, fields) => {
                    r.clear();
                    r.push(0);
                    r.extend(fields.iter().map(|f| u64::from(f.0)));
                    match name {
                        Some(n) => {
                            w.record_bytes(19, &[], n.as_bytes());
                            w.record(20, &r);
                        }
                        None => w.record(18, &r),
                    }
                }
                TypeDef::Func(ret, params) => {
                    r.clear();
                    r.extend([0, u64::from(ret.0)]);
                    r.extend(params.iter().map(|p| u64::from(p.0)));
                    w.record(21, &r);
                }
            }
        }
        w.exit();

        w.record_bytes(2, &[], b"dxil-ms-dx");
        w.record_bytes(
            3,
            &[],
            b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
        );
        let first_const = (self.globals.len() + self.funcs.len()) as u64;
        for g in &self.globals {
            let (constant, init, linkage) = match g.init {
                Some(i) => (u64::from(!g.mutable), first_const + u64::from(i) + 1, 3),
                None => (0, 0, 0),
            };
            w.record(
                7,
                &[
                    u64::from(g.ty.0),
                    u64::from(g.space) << 2 | 2 | constant,
                    init,
                    linkage,
                    3,
                    0,
                ],
            );
        }
        for f in &self.funcs {
            let attr = f.attr.map_or(0, |a| a as u64);
            w.record(
                8,
                &[
                    u64::from(f.ty.0),
                    0,
                    u64::from(!f.body),
                    0,
                    attr,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            );
        }

        let globals = self.globals.len() as u32;
        let funcs = globals + self.funcs.len() as u32;
        let const_id = |i: u32| u64::from(funcs + i);
        w.enter(CONSTANTS_BLOCK, 4);
        let mut current = None;
        for (ty, c) in &self.consts {
            if current != Some(*ty) {
                w.record(1, &[u64::from(ty.0)]);
                current = Some(*ty);
            }
            match c {
                Const::Undef => w.record(3, &[]),
                Const::Int(v) => w.record(4, &[signed(*v)]),
                Const::Float(bits) => w.record(6, &[u64::from(*bits)]),
                Const::Aggregate(ids) => {
                    r.clear();
                    r.extend(ids.iter().map(|&i| const_id(i)));
                    w.record(7, &r);
                }
            }
        }
        w.exit();

        let live = self.live();

        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; self.blocks.len()];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in post.iter().enumerate() {
            pos[b] = n as u64;
        }
        const NO_PRED: u32 = u32::MAX;
        const MANY_PREDS: u32 = u32::MAX - 1;
        let mut preds = vec![NO_PRED; self.blocks.len()];
        for &b in &post {
            for &s in succs(b).iter() {
                let slot = &mut preds[s];
                if *slot == NO_PRED {
                    *slot = b as u32;
                } else {
                    *slot = MANY_PREDS;
                }
            }
        }
        let mut fold = vec![None; self.blocks.len()];
        for &b in &post {
            let blk = &self.blocks[b];
            let p = preds[b];
            if let (Some(Term::Br(h)), true) = (blk.term, blk.phis.is_empty() && blk.body.is_empty())
                && p != NO_PRED
                && p != MANY_PREDS
            {
                let p = p as usize;
                if pos[h] < pos[b]
                    && !succs(p).contains(&h)
                    && !succs(p).iter().any(|&s| s != b && pos[s] <= pos[p])
                {
                    fold[b] = Some((p, h));
                }
            }
        }
        let layout: Vec<usize> = post.into_iter().filter(|&b| fold[b].is_none()).collect();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in layout.iter().enumerate() {
            pos[b] = n as u64;
        }
        let target = |t: usize| fold[t].map_or(pos[t], |(_, h)| pos[h]);
        let from = |b: usize| fold[b].map_or(pos[b], |(p, _)| pos[p]);

        let base = funcs + self.consts.len() as u32;
        let mut ids = vec![u32::MAX; self.insts.len()];
        let mut next = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                if !self.is_void(self.insts[i as usize].ty) {
                    ids[i as usize] = next;
                    next += 1;
                }
            }
        }
        let abs = |v: V| -> u32 {
            match v {
                V::Global(i) => i,
                V::Func(i) => globals + i,
                V::Const(i) => funcs + i,
                V::Inst(i) => {
                    let id = ids[i as usize];
                    assert_ne!(id, u32::MAX, "use of a void value");
                    id
                }
            }
        };

        w.enter(METADATA_BLOCK, 3);
        for m in &self.mds {
            match m {
                MdDef::Str(s) => w.record_bytes(1, &[], s.as_bytes()),
                MdDef::Value(ty, v) => w.record(2, &[u64::from(ty.0), u64::from(abs(*v))]),
                MdDef::Node(ops) => {
                    r.clear();
                    r.extend(ops.iter().map(|o| o.map_or(0, |m| u64::from(m.0) + 1)));
                    w.record(3, &r);
                }
            }
        }
        for (name, nodes) in &self.named {
            w.record_bytes(4, &[], name.as_bytes());
            r.clear();
            r.extend(nodes.iter().map(|m| u64::from(m.0)));
            w.record(10, &r);
        }
        w.exit();
        w.enter(METADATA_BLOCK, 3);
        for (id, kind) in [
            "dbg",
            "tbaa",
            "prof",
            "fpmath",
            "range",
            "tbaa.struct",
            "invariant.load",
            "alias.scope",
            "noalias",
            "nontemporal",
            "llvm.mem.parallel_loop_access",
            "nonnull",
            "dereferenceable",
            "dereferenceable_or_null",
        ]
        .into_iter()
        .enumerate()
        {
            w.record_bytes(6, &[id as u64], kind.as_bytes());
        }
        w.exit();

        w.enter(VALUE_SYMTAB_BLOCK, 4);
        let names = self.globals.iter().map(|g| &g.name);
        for (i, name) in names.chain(self.funcs.iter().map(|f| &f.name)).enumerate() {
            w.record_bytes(1, &[i as u64], name.as_bytes());
        }
        w.exit();

        let strict_fp = if self.fast_fp { self.strict_fp_insts() } else { Vec::new() };
        w.enter(FUNCTION_BLOCK, 4);
        w.record(1, &[layout.len() as u64]);
        let mut inst_id = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                let inst = &self.insts[i as usize];
                let rel = |v: V| {
                    let a = abs(v);
                    assert!(a < inst_id, "forward reference outside a phi");
                    u64::from(inst_id - a)
                };
                match &inst.op {
                    Op::Bin(op, a, b) => {
                        let fneg = *op == Bin::Sub && self.float_k(*a) == Some(0.0);
                        if self.fast_fp
                            && !strict_fp[i as usize]
                            && !fneg
                            && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                            && matches!(op, Bin::Add | Bin::Sub | Bin::Mul | Bin::SDiv)
                        {
                            w.record(2, &[rel(*a), rel(*b), *op as u64, 0x1f]);
                        } else {
                            w.record(2, &[rel(*a), rel(*b), *op as u64]);
                        }
                    }
                    Op::Cast(op, v) => w.record(3, &[rel(*v), u64::from(inst.ty.0), *op as u64]),
                    Op::Cmp(p, a, b) => w.record(28, &[rel(*a), rel(*b), u64::from(*p)]),
                    Op::Select(c, t, f) => w.record(29, &[rel(*t), rel(*f), rel(*c)]),
                    Op::Extract(a, idx) => w.record(26, &[rel(*a), u64::from(*idx)]),
                    Op::Call(f, args) => {
                        r.clear();
                        r.extend([0, 1 << 15, u64::from(self.funcs[*f as usize].ty.0)]);
                        r.push(rel(V::Func(*f)));
                        r.extend(args.iter().map(|&a| rel(a)));
                        w.record(34, &r);
                    }
                    Op::Phi(incoming) => {
                        r.clear();
                        r.push(u64::from(inst.ty.0));
                        for &(v, b) in incoming {
                            r.push(signed(i64::from(inst_id) - i64::from(abs(v))));
                            r.push(from(b));
                        }
                        w.record(16, &r);
                    }
                    Op::Gep(ty, p, idx) => {
                        r.clear();
                        r.extend([0, u64::from(ty.0), rel(*p)]);
                        r.extend(idx.iter().map(|&i| rel(i)));
                        w.record(43, &r);
                    }
                    Op::Load(p) => w.record(20, &[rel(*p), u64::from(inst.ty.0), 3, 0]),
                    Op::Store(p, v) => w.record(44, &[rel(*p), rel(*v), 3, 0]),
                    Op::AtomicRmw(op, p, v) => {
                        w.record(38, &[rel(*p), rel(*v), *op as u64, 0, 6, 1])
                    }
                    Op::CmpXchg(p, c, n) => {
                        w.record(46, &[rel(*p), rel(*c), rel(*n), 0, 6, 1, 6, 0]);
                    }
                }
                if !self.is_void(inst.ty) {
                    inst_id += 1;
                }
            }
            match b.term.expect("unterminated block") {
                Term::Ret => w.record(10, &[]),
                Term::Br(t) => w.record(11, &[target(t)]),
                Term::CondBr(c, t, f) => {
                    let a = abs(c);
                    assert!(a < inst_id);
                    w.record(11, &[target(t), target(f), u64::from(inst_id - a)]);
                }
            }
        }
        w.exit();
        w.exit();
        w.finish()
    }
}

const MODULE_BLOCK: u64 = 8;
const PARAMATTR_BLOCK: u64 = 9;
const PARAMATTR_GROUP_BLOCK: u64 = 10;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const VALUE_SYMTAB_BLOCK: u64 = 14;
const METADATA_BLOCK: u64 = 15;
const TYPE_BLOCK: u64 = 17;

fn for_each_operand(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(*a);
            f(*b);
            f(*c);
        }
        Op::Call(_, args) => args.iter().copied().for_each(f),
        Op::Phi(inc) => inc.iter().for_each(|x| f(x.0)),
        Op::Gep(_, p, idx) => {
            f(*p);
            idx.iter().copied().for_each(f);
        }
    }
}

fn map_operands(op: &mut Op, mut f: impl FnMut(&mut V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(a);
            f(b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(a);
            f(b);
            f(c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(f),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| f(&mut x.0)),
        Op::Gep(_, p, idx) => {
            f(p);
            idx.iter_mut().for_each(f);
        }
    }
}

struct Succs {
    to: [usize; 2],
    len: usize,
}

impl std::ops::Deref for Succs {
    type Target = [usize];
    fn deref(&self) -> &[usize] {
        &self.to[..self.len]
    }
}

fn successors(term: Option<Term>) -> Succs {
    match term {
        Some(Term::Br(t)) => Succs { to: [t, 0], len: 1 },
        Some(Term::CondBr(_, t, f)) => Succs { to: [t, f], len: 2 },
        _ => Succs { to: [0, 0], len: 0 },
    }
}

fn signed(v: i64) -> u64 {
    if v >= 0 {
        (v as u64) << 1
    } else {
        (v.unsigned_abs() << 1) | 1
    }
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    cur: u64,
    bits: u32,
    stack: Vec<(u32, usize)>,
}

impl Writer {
    fn with_capacity(words: usize) -> Self {
        Self {
            out: Vec::with_capacity(words.saturating_mul(4)),
            cur: 0,
            bits: 0,
            stack: Vec::with_capacity(4),
        }
    }

    #[inline]
    fn width(&self) -> u32 {
        self.stack.last().map_or(2, |b| b.0)
    }

    #[inline]
    fn flush_word(&mut self) {
        self.out.extend_from_slice(&(self.cur as u32).to_le_bytes());
    }

    #[inline]
    fn emit(&mut self, v: u64, width: u32) {
        debug_assert!(width <= 32 && (width == 64 || v >> width == 0));
        self.cur |= v << self.bits;
        self.bits += width;
        if self.bits >= 32 {
            self.flush_word();
            self.cur >>= 32;
            self.bits -= 32;
        }
    }

    #[inline]
    fn vbr(&mut self, mut v: u64, width: u32) {
        let hi = 1u64 << (width - 1);
        if v < hi {
            self.emit(v, width);
            return;
        }
        while v >= hi {
            self.emit((v & (hi - 1)) | hi, width);
            v >>= width - 1;
        }
        self.emit(v, width);
    }

    fn align(&mut self) {
        if self.bits > 0 {
            self.flush_word();
            self.cur = 0;
            self.bits = 0;
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.emit(u64::from(x), 8);
        }
    }

    fn enter(&mut self, id: u64, width: u32) {
        self.emit(1, self.width());
        self.vbr(id, 8);
        self.vbr(u64::from(width), 4);
        self.align();
        let start = self.out.len();
        self.out.extend_from_slice(&[0; 4]);
        self.stack.push((width, start));
    }

    fn exit(&mut self) {
        self.emit(0, self.width());
        self.align();
        let (_, start) = self.stack.pop().expect("open block");
        let len = ((self.out.len() - start - 4) / 4) as u32;
        self.out[start..start + 4].copy_from_slice(&len.to_le_bytes());
    }

    fn record(&mut self, code: u64, ops: &[u64]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr(ops.len() as u64, 6);
        for &o in ops {
            self.vbr(o, 6);
        }
    }

    fn record_bytes(&mut self, code: u64, prefix: &[u64], bytes: &[u8]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr((prefix.len() + bytes.len()) as u64, 6);
        for &o in prefix {
            self.vbr(o, 6);
        }
        for &b in bytes {
            self.vbr(u64::from(b), 6);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_record_bytes_matches_record() {
        let payloads: &[(&[u64], &[u8])] = &[
            (&[], b""),
            (&[], b"dxil-ms-dx"),
            (&[0], b"dbg"),
            (&[42, 999], b"dx.op.rawBufferLoad.i32"),
            (
                &[],
                b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
            ),
        ];
        for &(prefix, bytes) in payloads {
            let mut w_new = Writer::with_capacity(16);
            w_new.enter(MODULE_BLOCK, 3);
            w_new.record_bytes(6, prefix, bytes);
            w_new.exit();
            let got = w_new.finish();

            let mut w_ref = Writer::default();
            w_ref.enter(MODULE_BLOCK, 3);
            let mut ops = prefix.to_vec();
            ops.extend(bytes.iter().map(|&b| u64::from(b)));
            w_ref.record(6, &ops);
            w_ref.exit();
            assert_eq!(got, w_ref.finish());
        }
    }

    #[test]
    fn writer_preserves_nested_block_lengths_and_tail_padding() {
        let mut writer = Writer::default();
        writer.bytes(b"BC\xc0\xde");
        writer.enter(8, 3);
        writer.record(2, &[0, 31, 32, u64::MAX]);
        writer.enter(12, 4);
        writer.record_bytes(6, &[7], b"dx.op");
        writer.exit();
        writer.record(4, &[17, 63, 64]);
        writer.exit();
        writer.emit(5, 3);

        assert_eq!(
            writer.finish(),
            [
                0x42, 0x43, 0xc0, 0xde, 0x21, 0x0c, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00,
                0x13, 0x08, 0xe0, 0x03, 0x83, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
                0xff, 0xff, 0x27, 0x0c, 0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x63,
                0x18, 0x07, 0x39, 0xe0, 0x83, 0x1b, 0xbc, 0x03, 0x3c, 0x00, 0x00, 0x23,
                0x86, 0xe8, 0x0f, 0x40, 0x01, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00,
            ],
        );
    }

    #[test]
    fn writer_bytes_match_manual_stream() {
        let mut w = Writer::with_capacity(4);
        w.bytes(b"BC\xC0\xDE");
        w.enter(MODULE_BLOCK, 3);
        w.record(1, &[1]);
        w.exit();
        assert_eq!(
            w.finish(),
            vec![
                0x42, 0x43, 0xC0, 0xDE,
                0x21, 0x0C, 0x00, 0x00,
                0x01, 0x00, 0x00, 0x00,
                0x0B, 0x82, 0x00, 0x00,
            ]
        );
    }

    #[test]
    fn i32_cache_returns_table_constants_and_replacement_invalidates_it() {
        let mut m = Module::default();
        let t = m.int(32);
        for v in [0u32, 1, 2, 42, 0x7fff_ffc0, 123_456, 0, 42, 200, 1] {
            let cached = m.i32(v);
            let table = m.int_const(t, i64::from(v as i32));
            assert_eq!(cached, table);
        }
        for v in 0..300u32 {
            let cached = m.i32(v);
            let table = m.int_const(t, i64::from(v as i32));
            assert_eq!(cached, table);
        }
        let seven = m.i32(7);
        let nine = m.i32(9);
        m.replace_const(seven, nine);
        assert_eq!(m.int_value(seven), Some(9));
        let fresh = m.i32(7);
        assert_ne!(fresh, seven, "the old value must not reuse the replaced constant");
        assert_eq!(m.int_value(fresh), Some(7));
    }

    #[test]
    fn replace_const_does_not_reuse_old_value_in_dedup_table() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let (ten, all_ones) = (m.i32(13), m.i32(u32::MAX));
        let old = m.aggregate(props, &[ten, all_ones]);
        let sixty_four = m.i32(64);
        let new = m.aggregate(props, &[ten, sixty_four]);
        m.replace_const(old, new);
        let V::Const(old_id) = old else { unreachable!() };
        let old_fields = match &m.consts[old_id as usize].1 {
            Const::Aggregate(fields) => fields.clone(),
            c => panic!("aggregate expected, got {c:?}"),
        };
        assert_eq!(m.int_value(V::Const(old_fields[1])), Some(64));
        let (thirteen, minus_one) = (m.i32(13), m.i32(u32::MAX));
        let again = m.aggregate(props, &[thirteen, minus_one]);
        assert_ne!(again, old);
        let V::Const(id) = again else { unreachable!() };
        match &m.consts[id as usize].1 {
            Const::Aggregate(fields) => {
                assert_eq!(m.int_value(V::Const(fields[0])), Some(13));
                assert_eq!(m.int_value(V::Const(fields[1])), Some(-1));
            }
            c => panic!("aggregate expected, got {c:?}"),
        }
    }

    fn records(bytes: &[u8]) -> Vec<(Option<u64>, u64, Vec<u64>)> {
        struct Bits<'a>(&'a [u8], usize);
        impl Bits<'_> {
            fn read(&mut self, n: usize) -> u64 {
                let mut v = 0u64;
                for i in 0..n {
                    let bit = (self.0[self.1 / 8] >> (self.1 % 8)) & 1;
                    v |= u64::from(bit) << i;
                    self.1 += 1;
                }
                v
            }
            fn vbr(&mut self, width: usize) -> u64 {
                let hi = 1u64 << (width - 1);
                let mut v = 0u64;
                let mut shift = 0;
                loop {
                    let chunk = self.read(width);
                    v |= (chunk & (hi - 1)) << shift;
                    if chunk & hi == 0 {
                        return v;
                    }
                    shift += width - 1;
                }
            }
            fn align(&mut self) {
                self.1 = self.1.next_multiple_of(32);
            }
        }
        let bc = bytes.strip_prefix(b"BC\xC0\xDE").expect("bitcode magic");
        let mut b = Bits(bc, 0);
        let mut stack: Vec<(u64, u32)> = Vec::new();
        let mut out: Vec<(Option<u64>, u64, Vec<u64>)> = Vec::new();
        while b.1 < bc.len() * 8 {
            let width = stack.last().map_or(2, |s| s.1);
            match b.read(width as usize) {
                0 => {
                    b.align();
                    if stack.pop().is_none() {
                        break;
                    }
                }
                1 => {
                    let id = b.vbr(8);
                    let w = b.vbr(4) as u32;
                    b.align();
                    b.read(32);
                    stack.push((id, w));
                }
                3 => {
                    let code = b.vbr(6);
                    let n = b.vbr(6) as usize;
                    let ops: Vec<u64> = (0..n).map(|_| b.vbr(6)).collect();
                    out.push((stack.last().map(|s| s.0), code, ops));
                }
                x => panic!("unexpected bitcode abbreviation {x}"),
            }
        }
        out
    }

    #[test]
    fn empty_latch_folds_and_rewrites_phi_and_branch_blocks() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let _main = m.function("main", fty, None, true);
        let (entry, header, latch, exit, body) = (
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
        );
        let zero = m.i32(0);
        let one = m.i32(1);
        let p = m.phi(header, i32t);
        let cond = m.cmp(header, pred::IULT, p, one);
        let next = m.bin(body, Bin::Add, p, one);
        m.terminate(entry, Term::Br(header));
        m.terminate(header, Term::CondBr(cond, body, exit));
        m.terminate(body, Term::Br(latch));
        m.terminate(latch, Term::Br(header));
        m.terminate(exit, Term::Ret);
        m.set_phi(p, vec![(zero, entry), (next, latch)]);

        let recs = records(&m.write());
        let (_, _, blocks) = recs
            .iter()
            .find(|(blk, code, _)| *blk == Some(12) && *code == 1)
            .expect("FUNCTION_BLOCK DECLAREBLOCKS");
        assert_eq!(blocks[0], 4);
        for (blk, code, ops) in &recs {
            if *blk != Some(12) {
                continue;
            }
            match code {
                11 => {
                    if ops.len() == 1 {
                        assert_eq!(ops[0], 1, "entry/body branch to the header");
                    } else {
                        assert_eq!(ops.len(), 3);
                        assert_eq!((ops[0], ops[1]), (3, 2), "header branches to body 3 and exit 2");
                    }
                }
                16 => {
                    assert_eq!((ops[2], ops[4]), (0, 3));
                }
                _ => {}
            }
        }
    }

    #[test]
    fn only_phis_read_by_emitted_code_or_another_live_phi_are_written() {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let _main = m.function("main", fty, None, true);
        let (entry, header, body, exit) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let (zero, one) = (m.i32(0), m.i32(1));
        let p1 = m.phi(header, i32t);
        let p_dead = m.phi(header, i32t);
        let p2 = m.phi(body, i32t);
        let cond = m.cmp(header, pred::NE, p1, zero);
        m.terminate(entry, Term::Br(header));
        m.terminate(header, Term::CondBr(cond, body, exit));
        m.terminate(body, Term::Br(header));
        m.terminate(exit, Term::Ret);
        m.set_phi(p1, vec![(zero, entry), (p2, body)]);
        m.set_phi(p_dead, vec![(one, entry), (p2, body)]);
        m.set_phi(p2, vec![(p1, header)]);

        let recs = records(&m.write());
        let phis: Vec<&Vec<u64>> = recs
            .iter()
            .filter(|(blk, code, _)| *blk == Some(12) && *code == 16)
            .map(|(_, _, ops)| ops)
            .collect();
        assert_eq!(phis.len(), 2, "p1 and its incoming p2 are written; p_dead is not");
    }

    #[test]
    fn primitive_type_cache_preserves_insertion_order_and_single_latches() {
        let mut m = Module::default();
        let f = m.float();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let i8t = m.int(8);
        let void = m.void();
        assert_eq!(m.types, vec![TypeDef::Float, TypeDef::Int(32), TypeDef::Int(1), TypeDef::Int(8), TypeDef::Void]);
        assert_eq!(m.float(), f);
        assert_eq!(m.int(32), i32t);
        assert_eq!(m.int(1), i1t);
        assert_eq!(m.int(8), i8t);
        assert_eq!(m.void(), void);

        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let _main = m.function("main", fty, None, true);
        let entry = m.new_block();
        let outer = m.new_block();
        let inner = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        let zero = m.i32(0);
        let one = m.i32(1);
        let p_outer = m.phi(outer, i32t);
        let p_inner = m.phi(inner, i32t);
        let next = m.bin(latch, Bin::Add, p_inner, one);
        let c1 = m.cmp(latch, pred::IULT, next, one);
        let c2 = m.cmp(outer, pred::EQ, p_outer, zero);
        m.terminate(entry, Term::Br(outer));
        m.terminate(outer, Term::CondBr(c2, inner, exit));
        m.terminate(inner, Term::Br(latch));
        m.terminate(latch, Term::CondBr(c1, inner, outer));
        m.terminate(exit, Term::Ret);
        m.set_phi(p_outer, vec![(zero, entry), (next, latch)]);
        m.set_phi(p_inner, vec![(p_outer, outer), (next, latch)]);

        m.single_latches();
        let bytes = m.write();
        assert!(bytes.starts_with(b"BC\xC0\xDE"));
    }

    #[test]
    fn empty_edge_blocks_are_left_out() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let f = m.function("dx.op.synthetic", fty, Some(Attr::ReadNone), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let (b0, e1, b2, e2, j, e3, k) = (
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
            m.new_block(),
        );
        let (zero, one) = (m.i32(0), m.i32(1));
        let c = m.cmp(b0, pred::EQ, zero, one);
        m.terminate(b0, Term::CondBr(c, e1, b2));
        m.terminate(e1, Term::Br(j));
        let x = m.call(b2, f, vec![zero, one]);
        m.terminate(b2, Term::Br(e2));
        m.terminate(e2, Term::Br(j));
        let p = m.phi(j, i32t);
        m.set_phi(p, vec![(zero, e1), (x, e2)]);
        m.terminate(j, Term::CondBr(c, e3, k));
        m.terminate(e3, Term::Br(k));
        let q = m.phi(k, i32t);
        m.set_phi(q, vec![(p, e3), (one, j)]);
        let _ = m.call(k, f, vec![q, p]);
        m.terminate(k, Term::Ret);
        m.skip_empty_edges();
        assert!(matches!(m.blocks[b0].term, Some(Term::CondBr(_, t, f)) if t == j && f == b2));
        assert!(matches!(m.blocks[b2].term, Some(Term::Br(t)) if t == j));
        let V::Inst(pi) = p else { unreachable!() };
        let Op::Phi(inc) = &m.insts[pi as usize].op else { panic!() };
        assert_eq!(inc.iter().map(|&(_, b)| b).collect::<Vec<_>>(), [b0, b2]);
        assert!(matches!(m.blocks[j].term, Some(Term::CondBr(_, t, f)) if t == e3 && f == k));
        assert!(matches!(m.blocks[e3].term, Some(Term::Br(t)) if t == k));
        let _ = m.write();
    }

    #[test]
    fn a_private_global_is_a_mutable_internal_variable() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let zero = m.i32(0);
        let one = m.i32(1);
        let flag = m.private_global("loop_stuck", zero);
        let V::Global(g) = flag else { panic!("a private global") };
        assert!(m.globals[g as usize].mutable);
        assert!(m.globals[g as usize].init.is_some());
        m.store(b, flag, one);
        let load = m.load(b, flag);
        let V::Inst(li) = load else { panic!("a load") };
        assert_eq!(m.class(&[], li), opt::Effect::Reads);
        m.terminate(b, Term::Ret);
        let bytes = m.write();
        assert!(bytes.starts_with(b"BC\xC0\xDE"));
        let table = m.constant_global("table", zero);
        let V::Global(c) = table else { panic!("a constant global") };
        assert!(!m.globals[c as usize].mutable);
        let b2 = m.new_block();
        let tload = m.load(b2, table);
        let V::Inst(ti) = tload else { panic!("a load") };
        assert_eq!(m.class(&[], ti), opt::Effect::Pure);
        m.terminate(b2, Term::Ret);
    }
}

#[cfg(test)]
impl Module {
    pub(crate) fn listing(&self) -> String {
        use std::fmt::Write;
        let reached = self.reached();
        let mut num = FxHashMap::default();
        let mut out = String::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            let _ = writeln!(out, "block {b}:");
            for &i in block.phis.iter().chain(&block.body) {
                let n = num.len();
                num.insert(i, n);
                let op = self.rename(&format!("{:?}", self.insts[i as usize].op), &num);
                let _ = writeln!(out, "  %{n} = {op}");
            }
            let _ = writeln!(out, "  {}", self.rename(&format!("{:?}", block.term), &num));
        }
        out
    }

    fn const_text(&self, id: u32) -> String {
        match &self.consts[id as usize].1 {
            Const::Aggregate(all) => {
                let all: Vec<String> = all.iter().map(|&e| self.const_text(e)).collect();
                format!("{{{}}}", all.join(", "))
            }
            k => format!("{k:?}"),
        }
    }

    fn rename(&self, text: &str, num: &FxHashMap<u32, usize>) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some((at, key)) = ["Inst(", "Const(", "Func(", "Global("]
            .iter()
            .filter_map(|&k| rest.find(k).map(|at| (at, k)))
            .min()
        {
            let end = at + key.len() + rest[at + key.len()..].find(')').expect("a closing parenthesis");
            out.push_str(&rest[..at]);
            let id: u32 = rest[at + key.len()..end].parse().expect("an index");
            match key {
                "Inst(" => match num.get(&id) {
                    Some(n) => write_into(&mut out, format_args!("%{n}")),
                    None => write_into(&mut out, format_args!("%later{id}")),
                },
                "Const(" => out.push_str(&self.const_text(id)),
                "Func(" => out.push_str(&self.funcs[id as usize].name),
                _ => out.push_str(&self.globals[id as usize].name),
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        out
    }
}

#[cfg(test)]
fn write_into(out: &mut String, args: std::fmt::Arguments) {
    use std::fmt::Write;
    let _ = out.write_fmt(args);
}

#[cfg(test)]
mod pixel_discard_tests {
    use super::*;

    fn make_module_with_discard() -> (Module, V) {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        let _ = m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let i32t = m.int(32);
        let i1t = m.int(1);
        let discard_ty = m.func_ty(void, vec![i32t, i1t]);
        let _ = m.ptr(discard_ty);
        let discard = m.function("dx.op.discard", discard_ty, Some(Attr::NoUnwind), false);
        (m, discard)
    }

    fn declare_void_fn(m: &mut Module, name: &str) -> V {
        let void = m.void();
        let fty = m.func_ty(void, vec![]);
        let _ = m.ptr(fty);
        m.function(name, fty, Some(Attr::NoUnwind), false)
    }

    fn reachable_rets(m: &Module) -> Vec<usize> {
        let (rpo, _, _) = m.analyze();
        rpo.into_iter()
            .filter(|&b| matches!(m.blocks[b].term, Some(Term::Ret)))
            .collect()
    }

    #[test]
    fn unify_pixel_discards_merges_multi_ret_and_combines_conds() {
        let (mut m, discard) = make_module_with_discard();
        let store_out = declare_void_fn(&mut m, "dx.op.storeOutput.f32");
        let entry = m.new_block();
        let early = m.new_block();
        let mid = m.new_block();
        let normal = m.new_block();
        let op82 = m.i32(82);
        let zero = m.i32(0);
        let one = m.i32(1);
        let c1 = m.cmp(entry, pred::EQ, zero, one);
        let c2 = m.cmp(entry, pred::NE, zero, one);
        m.terminate(entry, Term::CondBr(c1, early, mid));

        let t = m.bool(true);
        m.call(early, discard, vec![op82, c1]);
        m.call(early, discard, vec![op82, t]);
        m.terminate(early, Term::Ret);

        let cond_ret = m.new_block();
        m.terminate(mid, Term::CondBr(c2, cond_ret, normal));
        m.call(cond_ret, discard, vec![op82, c1]);
        m.call(cond_ret, discard, vec![op82, c1]);
        m.call(cond_ret, discard, vec![op82, c2]);
        m.call(cond_ret, store_out, vec![]);
        m.terminate(cond_ret, Term::Ret);

        m.call(normal, store_out, vec![]);
        m.terminate(normal, Term::Ret);

        let stripped = m.unify_pixel_discards();
        assert_eq!(stripped, 5);
        let rets = reachable_rets(&m);
        assert_eq!(rets.len(), 1);
        let exit = rets[0];
        assert_eq!(m.blocks[exit].phis.len(), 1);
        let phi_id = m.blocks[exit].phis[0];
        match &m.insts[phi_id as usize].op {
            Op::Phi(inc) => {
                assert_eq!(inc.len(), 3);
                let early_val = inc.iter().find(|&&(_, b)| b == early).unwrap().0;
                assert_eq!(m.int_value(early_val), Some(-1));
                let normal_val = inc.iter().find(|&&(_, b)| b == normal).unwrap().0;
                assert_eq!(m.int_value(normal_val), Some(0));
                let cond_val = inc.iter().find(|&&(_, b)| b == cond_ret).unwrap().0;
                let V::Inst(or_id) = cond_val else { panic!("expected Or inst") };
                assert!(matches!(m.insts[or_id as usize].op, Op::Bin(Bin::Or, a, b) if a == c1 && b == c2));
            }
            other => panic!("expected Phi, got {other:?}"),
        }
        assert_eq!(m.blocks[exit].body.len(), 1);
        assert!(!m.write().is_empty());
    }

    #[test]
    fn unify_pixel_discards_single_ret_is_noop() {
        let (mut m, discard) = make_module_with_discard();
        let entry = m.new_block();
        let op82 = m.i32(82);
        let t = m.bool(true);
        m.call(entry, discard, vec![op82, t]);
        m.terminate(entry, Term::Ret);

        assert_eq!(m.unify_pixel_discards(), 0);
        assert_eq!(m.blocks.len(), 1);
        assert_eq!(m.blocks[entry].body.len(), 1);
    }

    #[test]
    fn unify_pixel_discards_entry_only_discard_is_noop() {
        let (mut m, discard) = make_module_with_discard();
        let entry = m.new_block();
        let b1 = m.new_block();
        let b2 = m.new_block();
        let op82 = m.i32(82);
        let z = m.i32(0);
        let c = m.cmp(entry, pred::EQ, z, z);
        m.call(entry, discard, vec![op82, c]);
        m.terminate(entry, Term::CondBr(c, b1, b2));
        m.terminate(b1, Term::Ret);
        m.terminate(b2, Term::Ret);

        assert_eq!(m.unify_pixel_discards(), 0);
        assert_eq!(m.blocks.len(), 3);
        assert_eq!(reachable_rets(&m).len(), 2);
    }

    #[test]
    fn unify_pixel_discards_skips_blocks_with_post_discard_effects() {
        let (mut m, discard) = make_module_with_discard();
        let uav_store = declare_void_fn(&mut m, "dx.op.rawBufferStore.i32");
        let wave_op = declare_void_fn(&mut m, "dx.op.waveActiveBallot");
        let entry = m.new_block();
        let b_uav = m.new_block();
        let b_mid = m.new_block();
        let b_wave = m.new_block();
        let b_clean_discard = m.new_block();
        let b_mid2 = m.new_block();
        let b_normal = m.new_block();
        let op82 = m.i32(82);
        let z = m.i32(0);
        let c = m.cmp(entry, pred::EQ, z, z);
        let t = m.bool(true);

        m.terminate(entry, Term::CondBr(c, b_uav, b_mid));
        m.call(b_uav, discard, vec![op82, t]);
        m.call(b_uav, uav_store, vec![]);
        m.terminate(b_uav, Term::Ret);

        m.terminate(b_mid, Term::CondBr(c, b_wave, b_mid2));
        m.call(b_wave, discard, vec![op82, t]);
        m.call(b_wave, wave_op, vec![]);
        m.terminate(b_wave, Term::Ret);

        m.terminate(b_mid2, Term::CondBr(c, b_clean_discard, b_normal));
        m.call(b_clean_discard, discard, vec![op82, t]);
        m.terminate(b_clean_discard, Term::Ret);
        m.terminate(b_normal, Term::Ret);

        let stripped = m.unify_pixel_discards();
        assert_eq!(stripped, 1);
        assert!(matches!(m.blocks[b_uav].term, Some(Term::Ret)));
        assert_eq!(m.blocks[b_uav].body.len(), 2);
        assert!(matches!(m.blocks[b_wave].term, Some(Term::Ret)));
        assert_eq!(m.blocks[b_wave].body.len(), 2);
        assert!(matches!(m.blocks[b_clean_discard].term, Some(Term::Br(_))));
        assert!(matches!(m.blocks[b_normal].term, Some(Term::Br(_))));
        assert_eq!(reachable_rets(&m).len(), 3);
        assert!(!m.write().is_empty());
    }

    #[test]
    fn unify_pixel_discards_handles_const_one_and_const_false_edge_cases() {
        {
            let (mut m, discard) = make_module_with_discard();
            let entry = m.new_block();
            let b1 = m.new_block();
            let b2 = m.new_block();
            let op82 = m.i32(82);
            let z = m.i32(0);
            let c = m.cmp(entry, pred::EQ, z, z);
            let f = m.bool(false);
            m.terminate(entry, Term::CondBr(c, b1, b2));
            m.call(b1, discard, vec![op82, f]);
            m.terminate(b1, Term::Ret);
            m.terminate(b2, Term::Ret);
            assert_eq!(m.unify_pixel_discards(), 0);
            assert_eq!(m.blocks.len(), 3);
        }
        {
            let (mut m, discard) = make_module_with_discard();
            let uav_store = declare_void_fn(&mut m, "dx.op.rawBufferStore.i32");
            let entry = m.new_block();
            let b1 = m.new_block();
            let b2 = m.new_block();
            let op82 = m.i32(82);
            let z = m.i32(0);
            let c = m.cmp(entry, pred::EQ, z, z);
            let f = m.bool(false);
            let i1t = m.int(1);
            let pos_one = m.int_const(i1t, 1);
            m.terminate(entry, Term::CondBr(c, b1, b2));
            m.call(b1, discard, vec![op82, f]);
            m.call(b1, uav_store, vec![]);
            m.terminate(b1, Term::Ret);
            m.call(b2, discard, vec![op82, c]);
            m.call(b2, discard, vec![op82, pos_one]);
            m.terminate(b2, Term::Ret);
            assert_eq!(m.unify_pixel_discards(), 3);
            let rets = reachable_rets(&m);
            assert_eq!(rets.len(), 1);
            let exit = rets[0];
            let phi_id = m.blocks[exit].phis[0];
            match &m.insts[phi_id as usize].op {
                Op::Phi(inc) => {
                    assert_eq!(m.int_value(inc.iter().find(|&&(_, b)| b == b1).unwrap().0), Some(0));
                    assert_eq!(m.int_value(inc.iter().find(|&&(_, b)| b == b2).unwrap().0), Some(-1));
                }
                other => panic!("expected Phi, got {other:?}"),
            }
            assert!(!m.write().is_empty());
        }
    }
}
