use std::collections::{BTreeMap, HashMap, HashSet};

use super::UserData;
use super::bitcode::{Attr, Bin, Cast, FxHashMap, Rmw, Term, V, pred};
use super::container::SigElement;
use super::shader::{Shader, flags};
use crate::ShaderError;
use crate::gfx10::{Dpp, Fields, MODE_IEEE, NULL, Operand, mode_bits};
use crate::io::{Barycentric, Export, Input, Interp, Io, Target};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, Value};
use crate::native::{HwStage, NativeProgram, ResourceType, RootType, StageIo, Usage, UsedResource};
use crate::resource::{Address, CODE, MEMORY, Resources, Role, Site, Source};
use crate::structure::{Atom, Bool, LaneExit, Reordered, Structured};

mod rr_raw;
#[path = "intersect.rs"]
pub(super) mod intersect;
#[path = "rayquery.rs"]
pub(super) mod rayquery;
#[path = "halves.rs"]
mod halves;
#[path = "lower/perm.rs"]
mod perm;
#[path = "lower/dot.rs"]
mod dot;
#[path = "meshexact.rs"]
pub(super) mod meshexact;
pub mod promote;
pub mod root_srv;
pub(super) mod branch_gradients;

type Why = &'static str;

#[derive(Debug, Clone, Copy)]
enum Eval {
    Mode(u8),
    Weights {
        p0: bool,
        i: Option<V>,
        j: Option<V>,
    },
}

#[derive(Debug, Clone, Copy)]
enum Val {
    I32(V),
    Bit(V),
    Missing(Why),
}

pub(crate) struct Lowered {
    pub dxil: Vec<u8>,
    #[cfg(all(test, windows))]
    pub(super) typed_buffer_accesses: Vec<(String, [i64; 2], Option<i64>)>,
    #[cfg(test)]
    pub(super) user_rows: Vec<(i64, Option<V>)>,
    #[cfg(test)]
    pub(super) slot_word_composites_emitted: u32,
    #[cfg(test)]
    pub(super) slot_word_loads_emitted: u32,
    #[cfg(test)]
    pub(super) mesh_maxima: Option<(u32, u32)>,
    pub cmp_samplers: u64,
    pub root_cbvs: Vec<u8>,
    pub root_srvs: Vec<u8>,
    pub root_uavs: Vec<u8>,
    pub half_views: Vec<(u8, u32)>,
    pub half_accesses: u32,
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    pub slot_views: Vec<(u8, u32)>,
    pub lds_meetings: [u32; 2],
    #[cfg(test)]
    pub(super) lds_fences: u32,
    pub user_data: Vec<UserData>,
    pub samplers: Vec<[u32; 4]>,
    pub wave_size: Option<u32>,
}

pub(crate) struct Parts<'a> {
    pub native: &'a NativeProgram,
    pub p: &'a Program,
    pub st: &'a Structured,
    pub io: &'a Io,
    pub res: &'a Resources,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    pub prims: Vec<SigElement>,
    pub mesh_stride: u32,
}

enum Stop {
    Retry(Vec<(Value, Why)>),
    Ask(Vec<usize>, Vec<usize>, Vec<usize>),
    Fail(ShaderError),
}

pub(crate) fn global_uav_fence() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("LEILA_GLOBAL_UAV_FENCE").ok().as_deref().map(str::trim),
            Some("1" | "on")
        )
    })
}

fn writes_uav(fields: &Fields, name: &str) -> bool {
    writes_uav_with(fields, name, global_uav_fence())
}

fn writes_uav_with(fields: &Fields, name: &str, flat_globals: bool) -> bool {
    let uav = matches!(fields, Fields::Image { .. } | Fields::Buffer { .. })
        || (flat_globals
            && matches!(fields, Fields::Flat { lds: false, .. })
            && name.starts_with("global_"));
    uav && (name.contains("store") || name.contains("atomic"))
}

const fn barrier_mode(writes_uavs: bool) -> u32 {
    if writes_uavs { 1 | 2 | 8 } else { 1 | 8 }
}

pub(crate) fn lower(parts: &Parts) -> Result<Lowered, ShaderError> {
    let _zone = leila_tracy::zone!("shader: lower");
    let fixed = Fixed::new(parts);
    let exact = lower_with_ieee(parts, &fixed, &fixed.ieee);
    if parts.native.stage != HwStage::Cs
        && fixed.ieee.runtime_med3
        && matches!(&exact, Err(ShaderError::Unsupported { .. }))
    {
        let ieee = IeeeUses::find(
            parts.p, &fixed.float_modes, &fixed.phi_at, &fixed.readers, false,
        );
        take_needs();
        if let Ok(shader) = lower_with_ieee(parts, &fixed, &ieee) {
            return Ok(shader);
        }
    }
    exact
}

fn lower_with_ieee(parts: &Parts, fixed: &Fixed, ieee: &IeeeUses) -> Result<Lowered, ShaderError> {
    let mut bad = HashMap::new();
    let (mut ask, mut together, mut wavewise) = (HashSet::new(), HashSet::new(), HashSet::new());
    loop {
        LIVE_QUADS.set([0; 2]);
        match Lower::new(parts, fixed, ieee, &bad, &ask, &together, &wavewise).run() {
            Ok(l) => return Ok(l),
            Err(Stop::Retry(more)) => {
                let before = bad.len();
                for (v, why) in more {
                    bad.entry(v).or_insert(why);
                }
                if bad.len() == before {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a phi that does not settle",
                    });
                }
            }
            Err(Stop::Ask(sites, held, own)) => {
                let before = ask.len() + together.len() + wavewise.len();
                ask.extend(sites);
                together.extend(held);
                wavewise.extend(own);
                if ask.len() + together.len() + wavewise.len() == before {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "branches left out that do not settle",
                    });
                }
            }
            Err(Stop::Fail(e)) => return Err(e),
        }
    }
}

const TWO_PI: f32 = std::f32::consts::TAU;
const FIRST_BLOCK: usize = 0;
const GS_ALLOC_REQ: u16 = 9;

pub(crate) fn norm_quotient_consts(w: u32) -> (u32, u32) {
    debug_assert!((2..=16).contains(&w));
    let d = (1u64 << w) - 1;
    let inv = 1.0_f64 / (d as f64);
    let hi_bits = (inv as f32).to_bits() & !((1u32 << w) - 1);
    let hi_f = f32::from_bits(hi_bits);
    let lo_f = (inv - f64::from(hi_f)) as f32;
    (hi_bits, lo_f.to_bits())
}

fn inline_f16(c: u8) -> u32 {
    [
        0x3800, 0xB800, 0x3C00, 0xBC00, 0x4000, 0xC000, 0x4400, 0xC400, 0x3118,
    ][usize::from(c - 240)]
}

fn inline64(c: u8) -> Option<u64> {
    const FLOATS: [u64; 9] = [
        0x3FE0_0000_0000_0000,
        0xBFE0_0000_0000_0000,
        0x3FF0_0000_0000_0000,
        0xBFF0_0000_0000_0000,
        0x4000_0000_0000_0000,
        0xC000_0000_0000_0000,
        0x4010_0000_0000_0000,
        0xC010_0000_0000_0000,
        0x3FC4_5F30_6DC9_C882,
    ];
    match c {
        128..=208 => crate::resource::inline(c).map(|x| i64::from(x as i32) as u64),
        240..=248 => Some(FLOATS[usize::from(c - 240)]),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Numeric {
    Unorm,
    Snorm,
    Uscaled,
    Sscaled,
    Uint,
    Sint,
    Float,
}

fn buffer_format(format: u8) -> Option<(&'static [u32], Numeric)> {
    use Numeric::*;
    const NORM: &[Numeric] = &[Unorm, Snorm, Uscaled, Sscaled, Uint, Sint];
    const ALL: &[Numeric] = &[Unorm, Snorm, Uscaled, Sscaled, Uint, Sint, Float];
    const WIDE: &[Numeric] = &[Uint, Sint, Float];
    const FAMILIES: [(&[u32], &[Numeric]); 14] = [
        (&[8], NORM),
        (&[16], ALL),
        (&[8, 8], NORM),
        (&[32], WIDE),
        (&[16, 16], ALL),
        (&[11, 11, 10], ALL),
        (&[10, 11, 11], ALL),
        (&[2, 10, 10, 10], NORM),
        (&[10, 10, 10, 2], NORM),
        (&[8, 8, 8, 8], NORM),
        (&[32, 32], WIDE),
        (&[16, 16, 16, 16], ALL),
        (&[32, 32, 32], WIDE),
        (&[32, 32, 32, 32], WIDE),
    ];
    let mut n = usize::from(format.checked_sub(1)?);
    for (bits, numerics) in FAMILIES {
        if n < numerics.len() {
            return Some((bits, numerics[n]));
        }
        n -= numerics.len();
    }
    None
}

fn half_shift(width: u32) -> u32 {
    debug_assert!(matches!(width, 10 | 11 | 16), "{width}-bit float");
    if width == 16 { 0 } else { 15 - width }
}

pub(super) struct Readers {
    pub(super) phis: FxHashMap<Value, Vec<Value>>,
    pub(super) insts: FxHashMap<Value, Vec<Site>>,
    taken: HashMap<Site, HashSet<Site>>,
    pub(super) loaded_uses: HashMap<Site, Vec<(Site, u8)>>,
    pub(super) sampler_loads: HashSet<Site>,
}

impl Readers {
    fn has_read(&self, value: Value) -> bool {
        self.insts.contains_key(&value) || self.phis.contains_key(&value)
    }

    fn of(p: &Program, res: &Resources) -> Self {
        let mut r = Readers {
            phis: FxHashMap::default(),
            insts: FxHashMap::default(),
            taken: HashMap::new(),
            loaded_uses: HashMap::new(),
            sampler_loads: HashSet::new(),
        };
        for (b, block) in p.blocks.iter().enumerate() {
            for phi in &block.phis {
                for &a in &phi.args {
                    r.phis.entry(a).or_default().push(phi.value);
                }
            }
            for (i, at) in block.insts.iter().enumerate() {
                for &(_, v) in &at.reads {
                    r.insts.entry(v).or_default().push((b, i));
                }
            }
        }
        for d in &res.descriptors {
            let mut mine: Vec<Site> = Vec::new();
            for leaf in d.source.leaves() {
                if let Source::Loaded { load, .. } | Source::Fetched { load, .. } = leaf {
                    r.taken.entry(*load).or_default().insert(d.site);
                }
                if let Source::Loaded { load, first } = *leaf {
                    match d.role {
                        Role::Resource if !mine.contains(&load) => {
                            mine.push(load);
                            r.loaded_uses.entry(load).or_default().push((d.site, first));
                        }
                        Role::Sampler => {
                            r.sampler_loads.insert(load);
                        }
                        _ => {}
                    }
                }
            }
        }
        r
    }

    #[cfg(test)]
    pub(super) fn from_program(p: &Program) -> Self {
        let mut r = Readers {
            phis: FxHashMap::default(),
            insts: FxHashMap::default(),
            taken: HashMap::new(),
            loaded_uses: HashMap::new(),
            sampler_loads: HashSet::new(),
        };
        for (b, block) in p.blocks.iter().enumerate() {
            for phi in &block.phis {
                for &a in &phi.args {
                    r.phis.entry(a).or_default().push(phi.value);
                }
            }
            for (i, at) in block.insts.iter().enumerate() {
                for &(_, v) in &at.reads {
                    r.insts.entry(v).or_default().push((b, i));
                }
            }
        }
        r
    }
}

struct Fixed<'a> {
    phi_at: FxHashMap<Value, (usize, usize)>,
    readers: Readers,
    params: FxHashMap<Value, (usize, u32)>,
    descriptors: HashMap<(Site, bool), &'a Source>,
    scalar: HashMap<Site, Address>,
    exports: HashMap<Site, &'a Export>,
    color_outputs: [Option<usize>; 8],
    interps: HashMap<Site, &'a Interp>,
    def_block: FxHashMap<Value, usize>,
    float_modes: Vec<FloatMode>,
    ieee: IeeeUses,
    whole_blocks: std::cell::OnceCell<Option<Vec<bool>>>,
    alike: std::cell::OnceCell<Option<super::alike::Alike>>,
    every: Option<Vec<bool>>,
    left: Vec<crate::ir::Left>,
    half_outputs: HashMap<u8, (bool, Option<u8>)>,
    writes_uavs: bool,
}

fn color_outputs(stage: &StageIo, outputs: &[SigElement], exports: &[Export]) -> [Option<usize>; 8] {
    let mut direct = [None; 8];
    let StageIo::Ps { cb_shader_mask, .. } = stage else {
        return direct;
    };
    for (id, output) in outputs.iter().enumerate() {
        if output.kind == 16 && let Some(row @ 0..=7) = output.row {
            direct[row as usize].get_or_insert(id);
        }
    }
    let mut compact = [None; 8];
    let mut count = 0;
    for (row, id) in direct.iter().enumerate() {
        if (cb_shader_mask >> (4 * row)) & 0xf != 0 {
            let Some(id) = *id else { return direct };
            compact[count] = Some(id);
            count += 1;
        }
    }
    let mut slots = 0u16;
    for export in exports {
        if let Target::Color(n @ 0..=7) = export.target {
            slots |= 1 << n;
        }
    }
    if slots == (1 << count) - 1 { compact } else { direct }
}

impl<'a> Fixed<'a> {
    fn new(x: &'a Parts<'a>) -> Self {
        let p = x.p;
        let mut phi_at = FxHashMap::default();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, phi) in block.phis.iter().enumerate() {
                phi_at.insert(phi.value, (b, i));
            }
        }
        let whole_blocks = std::cell::OnceCell::new();
        let alike = std::cell::OnceCell::new();
        let left = crate::ir::left(p);
        let readers = Readers::of(p, x.res);
        let mut has_ieee_write = false;
        let mut defs = FxHashMap::default();
        for (b, block) in p.blocks.iter().enumerate() {
            for &(reg, value) in block.insts.iter().flat_map(|inst| &inst.writes) {
                has_ieee_write |= reg == Reg::ModeIeee;
                defs.insert(value, b);
            }
            defs.extend(block.phis.iter().map(|phi| (phi.value, b)));
        }
        let float_modes = float_modes(p);
        let ieee = if has_ieee_write {
            IeeeUses::find(p, &float_modes, &phi_at, &readers, true)
        } else {
            IeeeUses::default()
        };
        Fixed {
            phi_at,
            readers,
            params: x.res.params.iter().map(|&(v, p, d)| (v, (p, d))).collect(),
            descriptors: x
                .res
                .descriptors
                .iter()
                .map(|d| ((d.site, d.role == Role::Sampler), &d.source))
                .collect(),
            scalar: x.res.scalar.iter().copied().collect(),
            exports: x.io.exports.iter().map(|e| (e.site, e)).collect(),
            color_outputs: color_outputs(&x.native.io, &x.outputs, &x.io.exports),
            interps: {
                let mut m: HashMap<Site, &Interp> =
                    x.io.interps.iter().map(|(s, i)| (*s, i)).collect();
                for (_, i) in &x.io.interps {
                    if let Interp::Interpolated { first, .. } = i {
                        for s in first {
                            m.entry(*s).or_insert(i);
                        }
                    }
                }
                m
            },
            def_block: defs,
            float_modes,
            ieee,
            every: if left.is_empty() {
                None
            } else {
                whole_blocks.get_or_init(|| all_lane_blocks(x.st)).clone()
            },
            whole_blocks,
            alike,
            left: if crate::ir::gone_on() { left } else { Vec::new() },
            half_outputs: half_outputs(&x.native.io, &x.outputs),
            writes_uavs: p.blocks.iter().flat_map(|b| &b.insts).any(|i| writes_uav(&i.fields, i.name())),
        }
    }

    fn whole_blocks(&self, st: &Structured) -> Option<&[bool]> {
        self.whole_blocks.get_or_init(|| all_lane_blocks(st)).as_deref()
    }

    fn alike(&self, x: &Parts) -> Option<&super::alike::Alike> {
        self.alike
            .get_or_init(|| super::alike::find(x.p, x.st, &x.res.waterfall.reads))
            .as_ref()
    }
}

const MAX_KNOWN: usize = 4;

struct Walked<C> {
    sets: HashSet<
        (Value, [Option<C>; MAX_KNOWN]),
        std::hash::BuildHasherDefault<super::bitcode::FxHasher>,
    >,
}

impl<C> Default for Walked<C> {
    fn default() -> Self {
        Walked { sets: HashSet::default() }
    }
}

impl<C: Copy + Ord + std::hash::Hash> Walked<C> {
    fn first(&mut self, v: Value, known: &[C]) -> bool {
        debug_assert!(known.len() <= MAX_KNOWN);
        let mut set = [None; MAX_KNOWN];
        let mut n = 0;
        for &c in known {
            if !set[..n].contains(&Some(c)) {
                set[n] = Some(c);
                n += 1;
            }
        }
        set[..n].sort_unstable();
        let seen = (0u32..1 << n).rev().any(|pick| {
            let mut sub = [None; MAX_KNOWN];
            let mut m = 0;
            for (j, &c) in set[..n].iter().enumerate() {
                if pick >> j & 1 != 0 {
                    sub[m] = c;
                    m += 1;
                }
            }
            self.sets.contains(&(v, sub))
        });
        if !seen {
            self.sets.insert((v, set));
        }
        !seen
    }
}

pub(super) fn computed_with_readers(p: &Program, readers: &Readers, v: Value, depth: u32) -> bool {
    let Some(sites) = readers.insts.get(&v) else {
        return false;
    };
    let mut prev = None;
    for &(b, idx) in sites {
        if prev == Some((b, idx)) {
            continue;
        }
        prev = Some((b, idx));
        let i = &p.blocks[b].insts[idx];
        let name = i.name();
        let moves = matches!(
            name,
            "s_mov_b32"
                | "s_mov_b64"
                | "v_mov_b32"
                | "v_readfirstlane_b32"
                | "v_readlane_b32"
                | "v_writelane_b32"
                | "v_cndmask_b32"
        );
        let hit = match &i.fields {
            Fields::Sop { .. } | Fields::Valu(_) if moves => {
                depth > 0 && i.writes.iter().any(|w| computed_with_readers(p, readers, w.1, depth - 1))
            }
            Fields::Sop { .. } | Fields::Valu(_) => {
                !(name.starts_with("v_cmp") || name.starts_with("s_cmp"))
            }
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum SlotWordKey {
    Loaded(Site, u8),
    Select(Value, Vec<SlotWordKey>),
    Lanes(Value, Vec<SlotWordKey>),
    Phi(usize, Vec<SlotWordKey>),
    LanePhi(usize, Vec<Option<SlotWordKey>>),
    BackRef(usize),
}

enum PendingSlotWordArgs {
    Phi(Vec<Source>),
    LanePhi(Vec<Option<Source>>),
}

enum PendingSlotWordArgsRef<'b> {
    Phi(&'b [Source]),
    LanePhi(&'b [Option<Source>]),
}

impl PendingSlotWordArgs {
    fn as_ref(&self) -> PendingSlotWordArgsRef<'_> {
        match self {
            Self::Phi(args) => PendingSlotWordArgsRef::Phi(args),
            Self::LanePhi(args) => PendingSlotWordArgsRef::LanePhi(args),
        }
    }
}

struct PendingSlotWord {
    phi: V,
    block: usize,
    args: PendingSlotWordArgs,
}

struct Lower<'a> {
    raw: rr_raw::Sites,
    capture: Option<Vec<V>>,
    s: Shader,
    has_class_check: bool,
    class_products: Vec<(V, V)>,
    class_inputs: Vec<V>,
    class_tolerant: Vec<bool>,
    x: &'a Parts<'a>,
    bad: &'a HashMap<Value, Why>,
    lane_fail: FxHashMap<Value, Why>,
    vals: FxHashMap<Value, Val>,
    floats: FxHashMap<Value, V>,
    block: Vec<Option<usize>>,
    cur: usize,
    bools: HashMap<(usize, bool, Bool), V>,
    reordered: Reordered,
    lane_bits: FxHashMap<Value, V>,
    phi_at: &'a FxHashMap<Value, (usize, usize)>,
    readers: &'a Readers,
    stale: HashSet<Value>,
    mask_phis: FxHashMap<Value, V>,
    pending_masks: Vec<(V, usize, usize)>,
    data_phis: Vec<(V, usize, usize)>,
    read_phis: HashSet<Value>,
    params: &'a FxHashMap<Value, (usize, u32)>,
    user_data: Option<V>,
    user_reads: BTreeMap<u32, UserData>,
    half_views: std::collections::BTreeSet<(u8, u32)>,
    half_accesses: u32,
    constant_reads: BTreeMap<(u8, u32), (u32, u32)>,
    slot_entries: std::collections::BTreeSet<(u8, u32)>,
    halves_only: std::collections::BTreeSet<(u8, u32)>,
    samplers: Vec<[u32; 4]>,
    descriptors: &'a HashMap<(Site, bool), &'a Source>,
    scalar: &'a HashMap<Site, Address>,
    exports: &'a HashMap<Site, &'a Export>,
    color_outputs: &'a [Option<usize>; 8],
    interps: &'a HashMap<Site, &'a Interp>,
    handles: HashMap<(usize, Site, u8, bool, (u32, u32)), V>,
    strides: HashMap<(usize, Site, u8), V>,
    composite_strides: HashMap<(usize, SlotWordKey), V>,
    pending_slot_words: Vec<PendingSlotWord>,
    pending_descriptor_phis: Vec<(V, usize, Vec<Source>, bool, u32)>,
    #[cfg(test)]
    slot_word_composites_emitted: u32,
    #[cfg(test)]
    slot_word_loads_emitted: u32,
    shifts: HashMap<(usize, Site, u8), V>,
    direct_bases: BTreeMap<u32, V>,
    shift_bases: HashMap<(usize, V, V), V>,
    constants: HashMap<(usize, Site, u8), (V, V)>,
    edges: HashMap<(usize, usize), usize>,
    exported: Vec<bool>,
    rpo: Vec<usize>,
    tail: Vec<Option<usize>>,
    writes_uavs: bool,
    uav_fences: Option<HashSet<Site>>,
    src0: Option<V>,
    console_lanes: bool,
    flat: Option<V>,
    mesh_plan: Option<meshexact::Plan>,
    mesh_counts: Option<(V, V)>,
    no_barrier: HashSet<usize>,
    split_lds: bool,
    lds_meet: Option<(Vec<bool>, Vec<Meetings>)>,
    lds_left: LdsLeft,
    lds_counts: [u32; 2],
    #[cfg(test)]
    lds_fences: u32,
    exchange: Option<(u32, bool, Vec<bool>)>,
    local: bool,
    local_ok: bool,
    local_any: bool,
    uniform: HashSet<Value>,
    whole_blocks: &'a std::cell::OnceCell<Option<Vec<bool>>>,
    joined_alike_memo: std::cell::RefCell<HashMap<*const Source, bool>>,
    value_writers: std::cell::OnceCell<HashMap<Value, (usize, usize)>>,
    packed_word_memo: std::cell::RefCell<HashMap<(usize, usize), Option<[Value; 4]>>>,
    float_image_uses: std::cell::OnceCell<Vec<((usize, usize), bool, Vec<Option<(usize, Option<u32>)>>)>>,
    split_join_needed: std::cell::Cell<bool>,
    alike: Option<&'a super::alike::Alike>,
    batch_slots: Option<(u32, u32)>,
    lane_batch: HashMap<(usize, usize), V>,
    own_bits: super::own_bits::OwnBits,
    clane: Option<V>,
    pair: Option<V>,
    halves: Option<u32>,
    wave_base: Option<V>,
    half_outputs: &'a HashMap<u8, (bool, Option<u8>)>,
    mask_data: MaskData,
    mask_ok: bool,
    ballots: FxHashMap<Value, (V, V)>,
    balloting: HashSet<Value>,
    def_block: &'a FxHashMap<Value, usize>,
    cur_ir: usize,
    cur_site: (usize, usize),
    made_of: Made,
    made: FxHashMap<Value, V>,
    made_phis: Vec<(V, usize, usize)>,
    unguarded: bool,
    cur_inst: usize,
    scalars: super::made::Made,
    free: FxHashMap<Value, V>,
    free_on: bool,
    free_phis: Vec<(V, usize, usize)>,
    free_bits: HashSet<Value>,
    sections: HashMap<usize, HashMap<usize, super::wave::Section>>,
    section_out: HashSet<Value>,
    code_table: Option<(V, u32, u32)>,
    counters: HashMap<usize, (V, Vec<(V, usize)>)>,
    latch_next: HashMap<usize, V>,
    stuck: Option<V>,
    abort: Option<usize>,
    rules: super::by_hash::Rules,
    meets: Vec<usize>,
    left: &'a [crate::ir::Left],
    inner: Vec<Option<usize>>,
    ways: Vec<Option<crate::ir::Way>>,
    gone: HashMap<usize, Gone>,
    ask: &'a HashSet<usize>,
    together: &'a HashSet<usize>,
    wavewise: &'a HashSet<usize>,
    gone_slot: Option<u32>,
    gone_own: Option<V>,
    every: &'a Option<Vec<bool>>,
    quad_live: HashMap<Value, V>,
    quad_live_on: HashSet<Value>,
    quad_whole: Option<Option<Vec<bool>>>,
    quad_pos: Option<V>,
    quad_every: Option<Option<Vec<bool>>>,
    span: Option<Span>,
    live_guards: HashMap<(usize, V), V>,
    float_modes: &'a [FloatMode],
    float_mode: FloatMode,
    ieee: &'a IeeeUses,
    ray_queries: HashMap<u32, rayquery::OpenQuery>,
    user_zero: Option<V>,
    user_zero_loading: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum IeeeMode {
    #[default]
    Unknown,
    Fixed(bool),
    Runtime,
}

impl IeeeMode {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::Fixed(a), Self::Fixed(b)) if a == b => Self::Fixed(a),
            _ => Self::Runtime,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FloatMode {
    round16: Option<u8>,
    ieee: IeeeMode,
}

impl FloatMode {
    const INITIAL: Self = Self {
        round16: Some(0),
        ieee: IeeeMode::Unknown,
    };

    fn after(mut self, inst: &Inst) -> Self {
        match (inst.name(), &inst.fields) {
            ("s_round_mode", Fields::Sopp { imm }) => self.round16 = Some((imm >> 2 & 3) as u8),
            (
                "s_setreg_imm32_b32" | "s_setreg_b32",
                Fields::Sop { src, imm: Some(h), .. },
            ) => {
                let Some(bits) = mode_bits(*h) else { return self };
                let literal = match src.first() {
                    Some(&Operand::Literal(x)) => Some(x),
                    _ => None,
                };
                if bits.start < 4 && bits.end > 2 {
                    self.round16 = if bits.start <= 2 && bits.end >= 4 {
                        literal.map(|x| (x >> (2 - bits.start) & 3) as u8)
                    } else {
                        None
                    };
                }
                if bits.contains(&MODE_IEEE) {
                    self.ieee = literal
                        .map_or(IeeeMode::Runtime, |x| IeeeMode::Fixed(x >> (MODE_IEEE - bits.start) & 1 != 0));
                }
            }
            _ => {}
        }
        self
    }

    fn join(self, other: Self) -> Self {
        Self {
            round16: if self.round16 == other.round16 { self.round16 } else { None },
            ieee: self.ieee.join(other.ieee),
        }
    }
}

fn float_modes(p: &Program) -> Vec<FloatMode> {
    let mut entry = vec![None; p.blocks.len()];
    entry[0] = Some(FloatMode::INITIAL);
    let order = crate::ir::reverse_postorder(&p.blocks);
    loop {
        let mut changed = false;
        for &b in &order {
            let Some(mut m) = entry[b] else { continue };
            for inst in &p.blocks[b].insts {
                m = m.after(inst);
            }
            for s in p.blocks[b].exit.successors() {
                let new = Some(entry[s].map_or(m, |old| old.join(m)));
                if entry[s] != new {
                    entry[s] = new;
                    changed = true;
                }
            }
        }
        if !changed {
            return entry.into_iter().map(Option::unwrap_or_default).collect();
        }
    }
}

#[derive(Default)]
struct IeeeUses {
    runtime: HashSet<Value>,
    reads: HashSet<Site>,
    runtime_med3: bool,
}

impl IeeeUses {
    fn find(
        p: &Program,
        entry: &[FloatMode],
        phi_at: &FxHashMap<Value, (usize, usize)>,
        readers: &Readers,
        enable_runtime_med3: bool,
    ) -> Self {
        let mut result = Self::default();
        let mut pending = Vec::new();
        for (b, (block, mut mode)) in p.blocks.iter().zip(entry.iter().copied()).enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                if let Some(value) = inst.read(Reg::ModeIeee)
                    && inst.writes.iter().any(|&(_, v)| readers.has_read(v))
                {
                    let readback = inst.name() == "s_getreg_b32";
                    match mode.ieee {
                        IeeeMode::Runtime if readback || enable_runtime_med3 => {
                            pending.push(value);
                            result.reads.insert((b, i));
                            result.runtime_med3 |= !readback;
                        }
                        IeeeMode::Fixed(_) if readback => {
                            result.reads.insert((b, i));
                        }
                        _ => {}
                    }
                }
                mode = mode.after(inst);
            }
        }
        while let Some(value) = pending.pop() {
            if result.runtime.insert(value)
                && let Some(&(b, i)) = phi_at.get(&value)
            {
                pending.extend(&p.blocks[b].phis[i].args);
            }
        }
        result
    }
}

pub(super) fn ieee_lane_branches(st: &Structured) -> impl Iterator<Item = usize> + '_ {
    st.exits.iter().enumerate().filter_map(|(b, exit)| {
        let LaneExit::Branch { when, .. } = *exit else { return None };
        is_lane_branch(st, b, when).then_some(b)
    })
}

pub(super) const IEEE_WAVE: Why = "MODE.IEEE without full guest-wave control flow";

#[derive(Debug, Clone, Copy)]
struct Gone {
    gone: V,
    live: V,
    leaves: V,
    stays: V,
    ended: bool,
}

struct Span {
    head: usize,
    join: usize,
    written: Vec<(Value, V)>,
}

pub(super) const LOOP_LIMIT: u32 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MaskData {
    Console,
    Host,
    None,
}

pub(super) const LANE_MASK: Why = "a lane mask read as data";
pub(super) const MASK_ELSEWHERE: Why = "a lane mask holding lanes elsewhere read as data";

pub(super) fn all_lane_blocks(st: &Structured) -> Option<Vec<bool>> {
    let n = st.exits.len();
    let mut all = vec![true; n];
    for (_, region) in lane_regions(st)? {
        for b in (0..n).filter(|&b| region[b]) {
            all[b] = false;
        }
    }
    Some(all)
}

pub(super) fn lane_regions(st: &Structured) -> Option<Vec<(usize, Vec<bool>)>> {
    branch_regions(st, false)
}

fn is_lane_branch(st: &Structured, b: usize, when: Bool) -> bool {
    !st.wide.contains(&b) && st.bools.support(when).iter().any(|a| !matches!(a, Atom::Uniform(_)))
}

pub(super) fn branch_regions(st: &Structured, every: bool) -> Option<Vec<(usize, Vec<bool>)>> {
    let n = st.exits.len();
    let mut succ: Vec<([usize; 2], u8)> = vec![([0, 0], 0); n];
    let mut branches: Vec<usize> = Vec::new();
    for (b, e) in st.exits.iter().enumerate() {
        match *e {
            LaneExit::Jump(t) => succ[b] = ([t, 0], 1),
            LaneExit::Branch { taken, not_taken, when } => {
                succ[b] = ([taken, not_taken], 2);
                if every || is_lane_branch(st, b, when) {
                    branches.push(b);
                }
            }
            LaneExit::End => {}
            LaneExit::Indirect => return None,
        }
    }
    if branches.is_empty() {
        return Some(Vec::new());
    }
    let words = n.div_ceil(64);
    let mut pdom = vec![u64::MAX; n * words];
    for b in 0..n {
        if succ[b].1 == 0 {
            let row = &mut pdom[b * words..(b + 1) * words];
            row.fill(0);
            row[b / 64] = 1u64 << (b % 64);
        }
    }
    let mut scratch = vec![0u64; words];
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..n).rev() {
            let (ts, cnt) = succ[b];
            if cnt == 0 {
                continue;
            }
            let t0 = ts[0] * words;
            scratch.copy_from_slice(&pdom[t0..t0 + words]);
            if cnt == 2 {
                let t1 = ts[1] * words;
                for w in 0..words {
                    scratch[w] &= pdom[t1 + w];
                }
            }
            scratch[b / 64] |= 1u64 << (b % 64);
            let row = &mut pdom[b * words..(b + 1) * words];
            if row != scratch.as_slice() {
                row.copy_from_slice(&scratch);
                changed = true;
            }
        }
    }
    let own = CONSOLE_BRANCHES.get();
    let mut regions = Vec::with_capacity(branches.len());
    let mut stack: Vec<usize> = Vec::new();
    for d in branches {
        let e = st.exits[d];
        let mut seen = vec![false; n];
        stack.clear();
        let (ds, dcnt) = succ[d];
        stack.extend_from_slice(&ds[..dcnt as usize]);
        let d_row = d * words;
        while let Some(b) = stack.pop() {
            if seen[b] || !(own && b == d) && (pdom[d_row + b / 64] >> (b % 64)) & 1 == 1 {
                continue;
            }
            seen[b] = true;
            let (bs, bcnt) = succ[b];
            stack.extend_from_slice(&bs[..bcnt as usize]);
        }
        if own && seen[d] {
            seen[d] = true;
            let reach = |from: usize, inside: Option<&[bool]>, back: bool| {
                let mut r = vec![false; n];
                let mut stack = vec![from];
                while let Some(b) = stack.pop() {
                    if std::mem::replace(&mut r[b], true) || inside.is_some_and(|i| !i[b]) {
                        continue;
                    }
                    if back {
                        stack.extend((0..n).filter(|&q| {
                            let (qs, qcnt) = succ[q];
                            qs[..qcnt as usize].contains(&b)
                        }));
                    } else {
                        let (bs, bcnt) = succ[b];
                        stack.extend_from_slice(&bs[..bcnt as usize]);
                    }
                }
                r
            };
            let LaneExit::Branch { taken, not_taken, .. } = e else { unreachable!() };
            let sides = match st.wave_any.get(d).copied().flatten() {
                Some(true) => vec![taken],
                Some(false) => vec![not_taken],
                None => vec![taken, not_taken],
            };
            let before = reach(d, None, true);
            for side in sides {
                if seen[side] && reach(side, Some(&seen), false)[d] {
                    continue;
                }
                let after = reach(side, None, false);
                for b in 0..n {
                    seen[b] |= after[b] && before[b];
                }
            }
        }
        regions.push((d, seen));
    }
    Some(regions)
}

pub(super) fn own_loop_tests(st: &Structured) -> Option<Vec<bool>> {
    let n = st.exits.len();
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let mut tests = vec![false; n];
    for (d, region) in lane_regions(st)? {
        let next: Vec<usize> = (0..n).filter(|&b| b == d || region[b]).flat_map(succ).collect();
        let again = region[d] || next.contains(&d);
        let rejoin = next.iter().any(|&b| b != d && !region[b]);
        tests[d] = again && rejoin;
    }
    Some(tests)
}

pub(super) fn own_loop_blocks(st: &Structured) -> Option<Vec<bool>> {
    let tests = own_loop_tests(st)?;
    let mut blocks = tests.clone();
    for (d, region) in lane_regions(st)? {
        if tests[d] {
            for (b, &inside) in region.iter().enumerate() {
                blocks[b] |= inside;
            }
        }
    }
    Some(blocks)
}

pub(super) fn quad_blocks(st: &Structured) -> Option<Vec<bool>> {
    let n = st.exits.len();
    let by_quad = |d: usize, when: Bool| {
        st.wide.contains(&d)
            || st.bools.support(when).iter().all(|a| matches!(a, Atom::Uniform(_) | Atom::Quad(_) | Atom::QuadLive(_)))
    };
    let kill = |when: Bool| st.bools.support(when).iter().any(|a| matches!(a, Atom::QuadLive(_)));
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (b, e) in st.exits.iter().enumerate() {
        match *e {
            LaneExit::Jump(t) => succ[b].push(t),
            LaneExit::Branch { when, taken, not_taken } if by_quad(b, when) && kill(when) => {
                let leaves = |t: usize| matches!(st.exits[t], LaneExit::End);
                match (leaves(taken), leaves(not_taken)) {
                    (true, false) => succ[b].push(not_taken),
                    (false, true) => succ[b].push(taken),
                    _ => succ[b].extend([taken, not_taken]),
                }
            }
            LaneExit::Branch { taken, not_taken, .. } => succ[b].extend([taken, not_taken]),
            LaneExit::End => {}
            LaneExit::Indirect => return None,
        }
    }
    let words = n.div_ceil(64);
    let full = vec![u64::MAX; words];
    let mut pdom: Vec<Vec<u64>> = (0..n)
        .map(|b| {
            let mut v = if succ[b].is_empty() { vec![0; words] } else { full.clone() };
            v[b / 64] |= 1 << (b % 64);
            v
        })
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..n).rev().filter(|&b| !succ[b].is_empty()) {
            let mut v = full.clone();
            for &t in &succ[b] {
                for w in 0..words {
                    v[w] &= pdom[t][w];
                }
            }
            v[b / 64] |= 1 << (b % 64);
            if v != pdom[b] {
                pdom[b] = v;
                changed = true;
            }
        }
    }
    let mut whole = vec![true; n];
    for (d, e) in st.exits.iter().enumerate() {
        let LaneExit::Branch { when, .. } = *e else { continue };
        if by_quad(d, when) {
            continue;
        }
        let mut seen = vec![false; n];
        let mut stack = succ[d].clone();
        while let Some(b) = stack.pop() {
            if seen[b] || pdom[d][b / 64] >> (b % 64) & 1 == 1 {
                continue;
            }
            seen[b] = true;
            stack.extend(succ[b].iter().copied());
        }
        for b in (0..n).filter(|&b| seen[b]) {
            whole[b] = false;
        }
    }
    Some(whole)
}

pub(super) fn scalar_escapes(p: &Program, st: &Structured) -> Option<Vec<(usize, usize)>> {
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let scalar = |r: Reg, v: Value| match r {
        Reg::S(c) => c != EXEC && c != EXEC + 1 && !is_mask(v),
        Reg::Scc => !st.scc_some.contains_key(&v),
        _ => false,
    };
    let mut def: HashMap<Value, usize> = HashMap::new();
    for (b, block) in p.blocks.iter().enumerate() {
        for phi in &block.phis {
            if scalar(phi.reg, phi.value) {
                def.insert(phi.value, b);
            }
        }
        for inst in &block.insts {
            for &(r, w) in &inst.writes {
                if scalar(r, w) {
                    def.insert(w, b);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (_, region) in lane_regions(st)? {
        let inside = |b: usize| region.get(b).copied().unwrap_or(false);
        for (b, block) in p.blocks.iter().enumerate() {
            if inside(b) {
                continue;
            }
            for phi in &block.phis {
                for &q in &block.preds {
                    if inside(q) && scalar(phi.reg, phi.value) {
                        out.push((p.blocks[q].offset, p.blocks[b].offset));
                    }
                }
            }
            for inst in &block.insts {
                for &(_, v) in &inst.reads {
                    if let Some(&d) = def.get(&v)
                        && inside(d)
                    {
                        out.push((p.blocks[d].offset, p.blocks[b].offset));
                    }
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    Some(out)
}

pub(super) fn branches_around(st: &Structured, needs: &[usize]) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for (d, region) in lane_regions(st)? {
        if needs.iter().any(|&b| region.get(b).copied().unwrap_or(false)) {
            st.wave_any.get(d).copied().flatten()?;
            out.push(d);
        }
    }
    Some(out)
}

pub(super) fn branches_around_of(
    p: &Program,
    st: &Structured,
    res: &crate::resource::Resources,
    needs: &[usize],
) -> Option<Vec<usize>> {
    if super::by_hash::current_lowering().alike {
        return super::alike::find(p, st, &res.waterfall.reads)?.branches_around(p, st, needs);
    }
    branches_around(st, needs)
}

pub(super) fn needs_every_lane(what: &str) -> bool {
    what.ends_with("where not every lane runs") || what == MASK_ELSEWHERE
}

thread_local! {
    static SPLIT_JOINS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn with_split_joins<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SPLIT_JOINS.set(self.0);
        }
    }
    let _restore = Restore(SPLIT_JOINS.replace(true));
    f()
}

pub(super) fn take_needs() -> Vec<usize> {
    NEEDS.take()
}

thread_local! {
    static LIVE_QUADS: std::cell::Cell<[u32; 2]> = const { std::cell::Cell::new([0; 2]) };
}

pub(super) fn take_live_quads() -> [u32; 2] {
    LIVE_QUADS.take()
}

thread_local! {
    static LOOP_BARRIERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn take_loop_barriers() -> bool {
    LOOP_BARRIERS.take()
}

fn need(block: usize) {
    NEEDS.with_borrow_mut(|n| {
        if !n.contains(&block) {
            n.push(block);
        }
    });
}

pub(super) fn lane_uniform(p: &Program, st: &Structured, all: &[bool]) -> HashSet<Value> {
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let mut same: HashSet<Value> = HashSet::new();
    for b in crate::ir::reverse_postorder(&p.blocks) {
        let block = &p.blocks[b];
        let whole = block.preds.iter().all(|&q| all.get(q).copied().unwrap_or(false));
        for phi in &block.phis {
            if matches!(phi.reg, Reg::V(_)) && whole && phi.args.iter().all(|a| same.contains(a)) {
                same.insert(phi.value);
            }
        }
        for (i, inst) in block.insts.iter().enumerate() {
            let name = inst.name();
            let ops: Vec<Operand> = match &inst.fields {
                Fields::Valu(v)
                    if v.dpp.is_none()
                        && v.sdwa.is_none()
                        && !name.starts_with("v_mbcnt")
                        && !name.starts_with("v_cmpx")
                        && !name.starts_with("v_div_fmas")
                        && !name.contains("lane") =>
                {
                    let reads_dst = matches!(
                        name,
                        "v_fmac_f32" | "v_mac_f32" | "v_fmac_f16" | "v_mac_f16" | "v_swap_b32" | "v_swap_b16"
                    ) || name.starts_with("v_dot");
                    let mut ops = v.src.to_vec();
                    if reads_dst && let Some(dst) = v.dst {
                        ops.push(dst);
                    }
                    ops
                }
                _ => continue,
            };
            if st.guards[b][i].is_some() {
                continue;
            }
            let alike = ops.iter().all(|op| match *op {
                    Operand::Vector { reg, .. } => {
                        let read: Vec<Value> = inst
                            .reads
                            .iter()
                            .filter(|r| matches!(r.0, Reg::V(x) if x >= reg))
                            .map(|r| r.1)
                            .collect();
                        !read.is_empty() && read.iter().all(|x| same.contains(x))
                    }
                    Operand::Scalar { code, dwords } if code != NULL => {
                        (code..code.saturating_add(dwords)).all(|c| {
                            inst.read(Reg::S(c)).is_none_or(|x| !is_mask(x) || same.contains(&x))
                        })
                    }
                    Operand::Const(251..=254) | Operand::Attr { .. } => false,
                    _ => true,
                });
            if alike {
                same.extend(inst.writes.iter().filter(|w| w.0 != Reg::Scc).map(|w| w.1));
            }
        }
    }
    same
}

#[derive(Default)]
struct Made {
    makes: HashSet<Value>,
    evals: HashSet<(usize, usize)>,
    reads: HashSet<(usize, usize)>,
}

fn scalar_made(p: &Program, st: &Structured, all: &[bool], per_lane: &[Value]) -> Made {
    const PLAIN: &[&str] = &[
        "v_mov_b32", "v_add_f32", "v_sub_f32", "v_subrev_f32", "v_mul_f32", "v_mul_legacy_f32",
        "v_rcp_f32", "v_rcp_iflag_f32", "v_rsq_f32", "v_sqrt_f32", "v_max_f32", "v_min_f32",
        "v_fma_f32", "v_mad_f32", "v_mad_legacy_f32", "v_cvt_f32_u32", "v_cvt_f32_i32",
        "v_cvt_u32_f32", "v_cvt_i32_f32", "v_add_nc_u32", "v_sub_nc_u32", "v_subrev_nc_u32",
        "v_mul_lo_u32", "v_mul_hi_u32", "v_lshlrev_b32", "v_lshrrev_b32", "v_ashrrev_i32",
        "v_and_b32", "v_or_b32", "v_xor_b32", "v_not_b32", "v_lshl_add_u32", "v_add3_u32",
        "v_min_u32", "v_max_u32", "v_floor_f32", "v_trunc_f32", "v_rndne_f32", "v_ceil_f32",
        "v_cvt_f32_f16", "v_cvt_f32_ubyte0", "v_cvt_f32_ubyte1", "v_cvt_f32_ubyte2",
        "v_cvt_f32_ubyte3", "v_fma_mix_f32",
    ];
    let n = p.blocks.len();
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let scalar = |r: Reg| matches!(r, Reg::Scc) || matches!(r, Reg::S(c) if c != EXEC && c != EXEC + 1);
    let mut tainted: HashSet<Value> = per_lane.iter().copied().collect();
    let mut def: HashMap<Value, usize> = HashMap::new();
    for (b, block) in p.blocks.iter().enumerate() {
        def.extend(block.phis.iter().map(|phi| (phi.value, b)));
        def.extend(block.insts.iter().flat_map(|i| i.writes.iter().map(move |w| (w.1, b))));
    }
    let mut changed = !tainted.is_empty();
    while changed {
        changed = false;
        for block in &p.blocks {
            for phi in &block.phis {
                if scalar(phi.reg) && phi.args.iter().any(|a| tainted.contains(a)) {
                    changed |= tainted.insert(phi.value);
                }
            }
            for inst in &block.insts {
                if inst.reads.iter().any(|r| scalar(r.0) && tainted.contains(&r.1)) {
                    for w in inst.writes.iter().filter(|w| scalar(w.0)) {
                        changed |= tainted.insert(w.1);
                    }
                }
            }
        }
    }
    let onward = |from: usize, walls: &[(usize, usize)]| -> Vec<bool> {
        let mut seen = vec![false; n];
        let mut stack = p.blocks[from].exit.successors().to_vec();
        while let Some(x) = stack.pop() {
            if !std::mem::replace(&mut seen[x], true) && !walls.iter().any(|w| w.0 == x) {
                stack.extend(p.blocks[x].exit.successors());
            }
        }
        seen
    };
    let covers = |sites: &[(usize, usize)], at: (usize, usize)| -> bool {
        let here = st.guards[at.0][at.1];
        sites.iter().all(|&(b, i)| {
            let there = st.guards[b][i];
            let Some(g) = there else {
                return true;
            };
            if there != here
                && !here.is_some_and(|h| st.bools.implies(h, g))
                && !st.bools.implies(st.reach[at.0], g)
            {
                return false;
            }
            if b == at.0 && i < at.1 {
                return true;
            }
            let after = onward(b, sites);
            st.bools.support(g).iter().all(|a| {
                a.values().all(|v| {
                    def.get(&v).is_none_or(|&d| {
                        !after[d] || !(d == at.0 || !sites.iter().any(|w| w.0 == d) && onward(d, sites)[at.0])
                    })
                })
            })
        })
    };
    let sections: Vec<_> = (0..n).map(|b| super::wave::sections(p, b)).collect();
    let mut sites: HashMap<Value, Vec<(usize, usize)>> = HashMap::new();
    let mut out = Made::default();
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &order {
            let block = &p.blocks[b];
            for phi in &block.phis {
                if !matches!(phi.reg, Reg::V(_))
                    || sites.contains_key(&phi.value)
                    || !block.preds.iter().all(|&q| all.get(q).copied().unwrap_or(false))
                    || !phi.args.iter().all(|a| sites.contains_key(a))
                {
                    continue;
                }
                let mut from: Vec<(usize, usize)> = phi.args.iter().flat_map(|a| sites[a].clone()).collect();
                from.sort_unstable();
                from.dedup();
                sites.insert(phi.value, from);
                out.makes.insert(phi.value);
                changed = true;
            }
            for (i, inst) in block.insts.iter().enumerate() {
                let name = inst.name();
                if sections[b].iter().any(|(s, sec)| i > *s && i < sec.end) {
                    continue;
                }
                let made_at = |reg: u8, sites: &HashMap<Value, Vec<(usize, usize)>>, covers: &dyn Fn(&[(usize, usize)], (usize, usize)) -> bool| {
                    inst.read(Reg::V(reg)).is_some_and(|y| sites.get(&y).is_some_and(|s| covers(s, (b, i))))
                };
                if name == "v_readfirstlane_b32" {
                    if let Fields::Valu(v) = &inst.fields
                        && let Some(&Operand::Vector { reg, .. }) = v.src.first()
                        && made_at(reg, &sites, &covers)
                    {
                        changed |= out.reads.insert((b, i));
                    }
                    continue;
                }
                if out.evals.contains(&(b, i)) {
                    continue;
                }
                if inst.reads.iter().any(|&(r, x)| scalar(r) && (tainted.contains(&x) || is_mask(x)))
                    || inst.writes.iter().any(|w| !matches!(w.0, Reg::V(_)))
                    || inst.writes.is_empty()
                {
                    continue;
                }
                let ok = match &inst.fields {
                    Fields::Valu(v) => {
                        PLAIN.contains(&name)
                            && v.dpp.is_none()
                            && v.sdwa.is_none()
                            && inst.writes.len() == 1
                            && matches!(v.dst, Some(Operand::Vector { dwords: 1, .. }))
                            && v.src.iter().all(|op| match *op {
                                Operand::Vector { reg, dwords } => dwords == 1 && made_at(reg, &sites, &covers),
                                Operand::Scalar { .. } | Operand::Const(_) | Operand::Literal(_) => true,
                                _ => false,
                            })
                    }
                    Fields::Buffer { addr, soffset, offen, idxen, lds, tfe, .. } => {
                        name.starts_with("buffer_load_")
                            && !lds
                            && !tfe
                            && matches!(soffset, Operand::Scalar { .. } | Operand::Const(_))
                            && match *addr {
                                Operand::Vector { reg, dwords } if *offen || *idxen => {
                                    (0..dwords).all(|k| made_at(reg + k, &sites, &covers))
                                }
                                _ => true,
                            }
                    }
                    Fields::Image { addr, .. } => {
                        matches!(name, "image_load" | "image_load_mip")
                            && addr.iter().all(|op| match *op {
                                Operand::Vector { reg, dwords } => (0..dwords).all(|k| made_at(reg + k, &sites, &covers)),
                                _ => false,
                            })
                    }
                    _ => false,
                };
                if ok {
                    for w in &inst.writes {
                        sites.insert(w.1, vec![(b, i)]);
                        out.makes.insert(w.1);
                    }
                    out.evals.insert((b, i));
                    changed = true;
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wave {
    Plain,
    First,
    Total(super::wave::Op),
    Prefix,
    Base,
    Mixed,
}

pub(super) fn wave_local(p: &Program, st: &Structured) -> Result<(), (usize, &'static str)> {
    use super::wave::{Op, Shape};
    const FIRST: Why = "a wave's first-lane number used as data";
    const TOTAL: Why = "a count or sum over the wave used as data";
    const PREFIX: Why = "a count or sum over the lanes below used without a reserved base";
    const MIXED: Why = "a value that depends on the wave on some paths only";
    const EFFECT: Why = "a write by the wave's first lane other than its reservation";
    let lds_counter = super::by_hash::current_lowering().own_barriers.is_some();
    fn of(kind: &HashMap<Value, Wave>, v: Option<Value>) -> Wave {
        v.and_then(|v| kind.get(&v).copied()).unwrap_or(Wave::Plain)
    }
    fn put(kind: &mut HashMap<Value, Wave>, v: Value, k: Wave) {
        if k == Wave::Plain {
            kind.remove(&v);
        } else {
            kind.insert(v, k);
        }
    }
    let wild = |k: Wave| !matches!(k, Wave::Plain | Wave::Base);
    let why = |k: Wave| match k {
        Wave::First => FIRST,
        Wave::Total(_) => TOTAL,
        Wave::Prefix => PREFIX,
        _ => MIXED,
    };
    let first_mask = |firsts: &HashSet<Value>, m: Option<Value>| {
        m.and_then(|m| st.masks.get(&m)).is_some_and(|&b| {
            st.bools
                .support(b)
                .iter()
                .any(|a| matches!(a, Atom::Lane(v) if firsts.contains(v)))
        })
    };
    let step = |inst: &Inst, kind: &HashMap<Value, Wave>, firsts: &mut HashSet<Value>| -> Result<(Wave, bool), Why> {
        let name = inst.name();
        let val = |op: &Operand| match *op {
            Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
            Operand::Scalar { code, .. } if code != NULL => inst.read(Reg::S(code)),
            _ => None,
        };
        let ops: Vec<Operand> = match &inst.fields {
            Fields::Valu(v) => v.src.to_vec(),
            Fields::Sop { dst, src, .. } => {
                let mut o = src.to_vec();
                if matches!(name, "s_addk_i32" | "s_mulk_i32") {
                    o.extend(dst.iter().copied());
                }
                o
            }
            Fields::Buffer { data, .. } if name.contains("_atomic_") || name.contains("_store_") => {
                data.iter().copied().collect()
            }
            Fields::Ds { data, .. } if name == "ds_add_rtn_u32" && lds_counter => data.to_vec(),
            _ => Vec::new(),
        };
        let kinds: Vec<Wave> = ops.iter().map(|o| of(kind, val(o))).collect();
        let named: Vec<Value> = ops.iter().filter_map(&val).collect();
        for &(r, v) in &inst.reads {
            let kept = matches!(r, Reg::V(_)) && inst.writes.iter().any(|w| w.0 == r);
            if matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1) || kept || named.contains(&v) {
                continue;
            }
            let k = of(kind, Some(v));
            if wild(k) {
                return Err(why(k));
            }
        }
        let w = kinds.iter().copied().find(|&k| wild(k)).unwrap_or(Wave::Mixed);
        let sum = |k: Wave| k == Wave::Total(Op::AddU);
        let is_mask = |o: &Operand| {
            val(o).is_some_and(|v| st.masks.contains_key(&v) || st.highs.contains_key(&v))
        };
        let mut reserved = false;
        let out = match (name, &kinds[..]) {
            ("s_ff1_i32_b64" | "s_ff1_i32_b32", _) if ops.first().is_some_and(is_mask) => Wave::First,
            ("s_bcnt1_i32_b64" | "s_bcnt1_i32_b32", _) if ops.first().is_some_and(is_mask) => {
                Wave::Total(Op::AddU)
            }
            ("v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32", [_, b]) => {
                match (matches!(ops[0], Operand::Scalar { .. }), *b) {
                    (_, Wave::Prefix) | (true, Wave::Plain | Wave::Base) => Wave::Prefix,
                    (false, Wave::Plain | Wave::Base) => Wave::Plain,
                    (_, k) => return Err(why(k)),
                }
            }
            _ if !kinds.iter().any(|&k| wild(k)) => {
                let derives = matches!(inst.fields, Fields::Valu(_) | Fields::Sop { .. });
                if derives && kinds.contains(&Wave::Base) { Wave::Base } else { Wave::Plain }
            }
            ("v_mov_b32" | "s_mov_b32", [k]) => *k,
            ("v_cmp_eq_i32" | "v_cmp_eq_u32" | "v_cmpx_eq_i32" | "v_cmpx_eq_u32", [a, b]) => {
                let lane = match (*a, *b) {
                    (Wave::First, k) if !wild(k) => &ops[1],
                    (k, Wave::First) if !wild(k) => &ops[0],
                    _ => return Err(why(w)),
                };
                if !matches!(lane, Operand::Vector { .. }) {
                    return Err(FIRST);
                }
                let mask = match &inst.fields {
                    _ if name.starts_with("v_cmpx") => inst.write(Reg::S(EXEC)),
                    Fields::Valu(v) => match v.dst {
                        Some(Operand::Scalar { code, .. }) => inst.write(Reg::S(code)),
                        _ => None,
                    },
                    _ => None,
                };
                firsts.extend(mask);
                Wave::Plain
            }
            ("v_add_nc_u32" | "s_add_i32", [a, b]) => match (*a, *b) {
                (Wave::Prefix, Wave::Base) | (Wave::Base, Wave::Prefix) => Wave::Base,
                (Wave::Prefix, Wave::Plain | Wave::Prefix) | (Wave::Plain, Wave::Prefix) => Wave::Prefix,
                (x, y) if sum(x) && sum(y) => x,
                _ => return Err(why(w)),
            },
            ("v_sub_nc_u32" | "s_sub_i32", [a, b]) => match (*a, *b) {
                (Wave::Base, Wave::Prefix) => Wave::Base,
                (Wave::Prefix, Wave::Plain) => Wave::Prefix,
                (Wave::Plain, y) if sum(y) && matches!(ops[0], Operand::Const(128)) => y,
                _ => return Err(why(w)),
            },
            ("s_mul_i32" | "v_mul_lo_u32" | "v_mul_u32_u24", [a, b]) => match (*a, *b) {
                (x, Wave::Plain) | (Wave::Plain, x) if sum(x) || x == Wave::Prefix => x,
                _ => return Err(why(w)),
            },
            ("s_lshl_b32", [x, Wave::Plain]) | ("v_lshlrev_b32", [Wave::Plain, x])
                if sum(*x) || *x == Wave::Prefix =>
            {
                *x
            }
            ("v_lshl_add_u32", [Wave::Prefix, Wave::Plain, c]) if !wild(*c) => {
                if *c == Wave::Base { Wave::Base } else { Wave::Prefix }
            }
            ("v_mad_u32_u24", [Wave::Prefix, Wave::Plain, c] | [Wave::Plain, Wave::Prefix, c]) if !wild(*c) => {
                if *c == Wave::Base { Wave::Base } else { Wave::Prefix }
            }
            ("ds_add_rtn_u32", [Wave::Total(Op::AddU)]) if lds_counter => {
                if !first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err(TOTAL);
                }
                reserved = true;
                Wave::Base
            }
            (_, [Wave::Total(op)]) if name.contains("_atomic_") => {
                let want = match op {
                    Op::AddU => "buffer_atomic_add",
                    Op::MinU => "buffer_atomic_umin",
                    Op::MaxU => "buffer_atomic_umax",
                    Op::MinI => "buffer_atomic_smin",
                    Op::MaxI => "buffer_atomic_smax",
                    Op::Or => "buffer_atomic_or",
                    Op::And => "buffer_atomic_and",
                    Op::Xor => "buffer_atomic_xor",
                    _ => "",
                };
                if name != want || !first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err(TOTAL);
                }
                reserved = true;
                Wave::Base
            }
            _ => return Err(why(w)),
        };
        Ok((out, reserved))
    };
    let sections: Vec<_> = (0..p.blocks.len()).map(|b| super::wave::sections(p, b)).collect();
    let order = crate::ir::reverse_postorder(&p.blocks);
    let pass = |kind: &mut HashMap<Value, Wave>, firsts: &mut HashSet<Value>, check: bool| -> Result<(), (usize, Why)> {
        let mut own: HashMap<Value, (usize, Bool)> = HashMap::new();
        for &b in &order {
            let block = &p.blocks[b];
            for phi in &block.phis {
                let mut k = Wave::Plain;
                for (n, &a) in phi.args.iter().enumerate() {
                    let x = of(kind, Some(a));
                    k = match (k, x) {
                        _ if n == 0 => x,
                        (k, x) if k == x => k,
                        (Wave::Plain, m @ (Wave::Base | Wave::Prefix))
                        | (m @ (Wave::Base | Wave::Prefix), Wave::Plain) => m,
                        _ => Wave::Mixed,
                    };
                }
                put(kind, phi.value, k);
            }
            for (i, inst) in block.insts.iter().enumerate() {
                if let Some((_, sec)) = sections[b].iter().find(|(s, sec)| i > **s && i < sec.end) {
                    for &(_, w) in &inst.writes {
                        let k = match sec.shapes.get(&w) {
                            None => Wave::Mixed,
                            Some(&Shape::K(_)) => Wave::Plain,
                            Some(&Shape::Value(v)) => of(kind, Some(v)),
                            Some(&Shape::Masked(src, _, _)) => of(kind, Some(src)),
                            Some(&Shape::Active(op, src, mask, _)) => match of(kind, Some(src)) {
                                Wave::Plain | Wave::Base => Wave::Total(op),
                                Wave::Total(o) if o == op && first_mask(firsts, Some(mask)) => Wave::Total(op),
                                _ => Wave::Mixed,
                            },
                            Some(&Shape::Prefix(Op::AddU, src, mask, _, _)) => match of(kind, Some(src)) {
                                Wave::Plain | Wave::Base => Wave::Prefix,
                                Wave::Total(Op::AddU) if first_mask(firsts, Some(mask)) => Wave::Prefix,
                                _ => Wave::Mixed,
                            },
                            Some(_) => Wave::Mixed,
                        };
                        put(kind, w, k);
                    }
                    continue;
                }
                let name = inst.name();
                if name.starts_with("s_cbranch") {
                    continue;
                }
                let held: Vec<Value> = match st.guards[b][i] {
                    Some(g) => inst
                        .reads
                        .iter()
                        .map(|r| r.1)
                        .filter(|v| {
                            own.get(v) == Some(&(b, g)) && kind.get(v) == Some(&Wave::Mixed)
                        })
                        .collect(),
                    None => Vec::new(),
                };
                for v in &held {
                    kind.remove(v);
                }
                let stepped = step(inst, kind, firsts);
                for &v in &held {
                    kind.insert(v, Wave::Mixed);
                }
                let (k, reserved) = match stepped {
                    Ok(r) => r,
                    Err(why) if check => return Err((inst.machine.offset, why)),
                    Err(_) => (Wave::Mixed, false),
                };
                let effect = matches!(inst.fields, Fields::Exp { .. })
                    || matches!(inst.fields, Fields::Flat { .. }) && !name.starts_with("global_load_")
                    || name.contains("store")
                    || name.contains("atomic")
                    || matches!(inst.fields, Fields::Ds { .. })
                        && !(name.starts_with("ds_read")
                            || name.starts_with("ds_swizzle")
                            || name.contains("permute"));
                if check && effect && !reserved && first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err((inst.machine.offset, EFFECT));
                }
                let guard = st.guards[b][i];
                for &(r, w) in &inst.writes {
                    let mut kw = match r {
                        Reg::Scc if !name.starts_with("s_bcnt1") => {
                            if wild(k) { Wave::Mixed } else { Wave::Plain }
                        }
                        _ => k,
                    };
                    if let Some(g) = guard
                        && matches!(r, Reg::V(_))
                        && kw == Wave::Plain
                    {
                        let old = inst.read(r);
                        let was = of(kind, old);
                        if matches!(was, Wave::First | Wave::Total(_) | Wave::Prefix)
                            || was == Wave::Mixed && old.is_some_and(|o| own.contains_key(&o))
                        {
                            kw = Wave::Mixed;
                            own.insert(w, (b, g));
                        }
                    }
                    put(kind, w, kw);
                }
            }
            if check
                && let Some(last) = block.insts.last()
                && last.name().starts_with("s_cbranch_scc")
                && let Some(scc) = last.read(Reg::Scc)
                && wild(of(kind, Some(scc)))
            {
                let own = matches!(st.exits[b], LaneExit::Branch { when, .. }
                    if !st.bools.support(when).iter().any(|a| matches!(a, Atom::Uniform(v) if *v == scc)));
                if !own {
                    return Err((last.machine.offset, TOTAL));
                }
            }
        }
        Ok(())
    };
    let mut kind: HashMap<Value, Wave> = HashMap::new();
    let mut firsts: HashSet<Value> = HashSet::new();
    let mut settled = false;
    for _ in 0..16 {
        let before = (kind.clone(), firsts.len());
        pass(&mut kind, &mut firsts, false)?;
        if (&before.0, before.1) == (&kind, firsts.len()) {
            settled = true;
            break;
        }
    }
    if !settled {
        return Err((0, MIXED));
    }
    pass(&mut kind, &mut firsts, true)
}

const MEETING_MODE: u32 = 1 | 8;

fn lds_meetings(
    p: &crate::ir::Program,
    st: &Structured,
    all: &[bool],
    lane: Option<Value>,
) -> Option<Vec<Meetings>> {
    let n = st.exits.len();
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let mut region: Vec<usize> = (0..n).collect();
    fn find(region: &mut [usize], mut b: usize) -> usize {
        while region[b] != b {
            region[b] = region[region[b]];
            b = region[b];
        }
        b
    }
    for b in 0..n {
        for t in succ(b) {
            if !all[b] && !all[t] {
                let (x, y) = (find(&mut region, b), find(&mut region, t));
                region[x] = y;
            }
        }
    }
    let mut reads = vec![false; n];
    let mut writes = vec![false; n];
    for (b, block) in p.blocks.iter().enumerate().take(n) {
        if all[b] {
            continue;
        }
        let r = find(&mut region, b);
        for i in &block.insts {
            let name = i.name();
            if !matches!(i.fields, Fields::Ds { .. }) || name.starts_with("ds_swizzle") || name.contains("permute") {
                continue;
            }
            if name.starts_with("ds_read") {
                reads[r] = true;
            } else {
                writes[r] = true;
            }
        }
    }
    let halves = lane.map(|v| half_atoms(p, v));
    let mut memo: HashMap<(Bool, Atom), bool> = HashMap::new();
    for r in (0..n).filter(|&r| reads[r] && writes[r]) {
        let blocks: Vec<usize> = (0..n).filter(|&b| !all[b] && find(&mut region, b) == r).collect();
        let one_half = match (&blocks[..], &halves) {
            (&[b], Some((lower, upper))) => {
                let skipped = match (&p.blocks[b].preds[..], st.exits[b]) {
                    (&[d], LaneExit::Jump(j)) => all[d] && all[j] && succ(d).contains(&j),
                    _ => false,
                };
                let only = |atoms: &[Atom], memo: &mut HashMap<(Bool, Atom), bool>| {
                    atoms.iter().any(|&a| holds_only_with(st, st.reach[b], a, memo))
                };
                skipped && (only(lower, &mut memo) || only(upper, &mut memo))
            }
            _ => false,
        };
        if !one_half {
            return None;
        }
    }
    let mut meet = vec![Meetings::default(); n];
    for b in 0..n {
        for t in succ(b) {
            if all[b] && !all[t] {
                let r = find(&mut region, t);
                meet[b].exit |= reads[r] || writes[r];
                meet[b].exit_writes |= writes[r];
            } else if !all[b] && all[t] {
                let r = find(&mut region, b);
                meet[t].start |= reads[r] || writes[r];
            }
        }
    }
    Some(meet)
}

#[derive(Clone, Copy, Default)]
struct Meetings {
    start: bool,
    exit: bool,
    exit_writes: bool,
}

#[derive(Default)]
struct LdsLeft {
    reads: HashSet<(usize, usize)>,
    start: Vec<bool>,
    exit: Vec<bool>,
}

#[derive(PartialEq)]
enum LdsUse {
    Read,
    Write,
    Barrier,
    None,
}

fn lds_use(inst: &Inst) -> LdsUse {
    let name = inst.name();
    match &inst.fields {
        Fields::Ds { .. } if name.starts_with("ds_swizzle") || name.contains("permute") => LdsUse::None,
        Fields::Ds { .. } if name.starts_with("ds_read") => LdsUse::Read,
        Fields::Ds { .. } => LdsUse::Write,
        Fields::Buffer { lds: true, .. } | Fields::Flat { lds: true, .. } => LdsUse::Write,
        Fields::Sopp { .. } if name == "s_barrier" => LdsUse::Barrier,
        _ => LdsUse::None,
    }
}

fn lds_left_out(p: &Program, st: &Structured, all: &[bool], meet: Option<&[Meetings]>) -> LdsLeft {
    let n = p.blocks.len().min(st.exits.len()).min(all.len());
    let none = Meetings::default();
    let meet_at = |b: usize| meet.map_or(none, |m| m.get(b).copied().unwrap_or(none));
    let own = |b: usize| meet.is_none() || all[b];
    let inside: Vec<HashSet<usize>> = (0..n)
        .map(|b| {
            super::wave::sections(p, b).iter().flat_map(|(&start, sec)| start + 1..sec.end).collect()
        })
        .collect();
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let walk = |b: usize, mut dirty: bool, mut left: Option<&mut LdsLeft>| -> bool {
        let m = meet_at(b);
        if m.start {
            if !dirty && let Some(l) = left.as_deref_mut() {
                l.start[b] = true;
            }
            dirty = false;
        }
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            let lowered = !inside[b].contains(&i);
            match lds_use(inst) {
                LdsUse::Write => dirty = true,
                LdsUse::Read if lowered && own(b) => {
                    if !dirty && let Some(l) = left.as_deref_mut() {
                        l.reads.insert((b, i));
                    }
                    dirty = false;
                }
                LdsUse::Barrier if lowered && all[b] => dirty = false,
                _ => {}
            }
        }
        if m.exit {
            if !dirty && !m.exit_writes && let Some(l) = left.as_deref_mut() {
                l.exit[b] = true;
            }
            dirty = false;
        }
        dirty
    };
    let mut dirty_in = vec![false; n];
    loop {
        let mut changed = false;
        for b in 0..n {
            if !walk(b, dirty_in[b], None) {
                continue;
            }
            for t in succ(b) {
                if t < n && !dirty_in[t] {
                    dirty_in[t] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut left = LdsLeft { reads: HashSet::new(), start: vec![false; n], exit: vec![false; n] };
    for b in 0..n {
        walk(b, dirty_in[b], Some(&mut left));
    }
    left
}

fn half_lane(p: &Program, native: &crate::native::NativeProgram) -> Option<Value> {
    let StageIo::Cs(cs) = &native.io else { return None };
    if !super::by_hash::current_lowering().halves || !native.wave64 || cs.threads != [64, 1, 1] {
        return None;
    }
    p.inputs.iter().find(|i| i.0 == Reg::V(0)).map(|i| i.1)
}

fn half_atoms(p: &Program, lane: Value) -> (Vec<Atom>, Vec<Atom>) {
    let (mut lower, mut upper) = (Vec::new(), Vec::new());
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        let Fields::Valu(v) = &inst.fields else { continue };
        let name = inst.name();
        let Some(rest) = name.strip_prefix("v_cmpx_").or_else(|| name.strip_prefix("v_cmp_")) else { continue };
        let Some(test) = rest.strip_suffix("_u32").or_else(|| rest.strip_suffix("_i32")) else { continue };
        if v.dpp.is_some() || v.sdwa.is_some() {
            continue;
        }
        let k = |o: &Operand| match *o {
            Operand::Const(c) => crate::resource::inline(c).filter(|&k| k < 64),
            Operand::Literal(x) if x < 64 => Some(x),
            _ => None,
        };
        let is_lane = |o: &Operand| matches!(*o, Operand::Vector { reg, .. } if inst.read(Reg::V(reg)) == Some(lane));
        let (test, k) = match &v.src[..] {
            [a, b] if is_lane(b) => match (k(a), test) {
                (Some(k), "gt") => ("lt", k),
                (Some(k), "lt") => ("gt", k),
                (Some(k), "ge") => ("le", k),
                (Some(k), "le") => ("ge", k),
                (Some(k), "eq") => ("eq", k),
                _ => continue,
            },
            [a, b] if is_lane(a) => match k(b) {
                Some(k) => (test, k),
                None => continue,
            },
            _ => continue,
        };
        let low = match test {
            "lt" if k <= 32 => true,
            "le" if k <= 31 => true,
            "eq" => k <= 31,
            "gt" if k >= 31 => false,
            "ge" if k >= 32 => false,
            _ => continue,
        };
        let atoms = inst.writes.iter().filter(|w| matches!(w.0, Reg::S(_))).map(|w| Atom::Lane(w.1));
        if low { lower.extend(atoms) } else { upper.extend(atoms) }
    }
    (lower, upper)
}

fn holds_only_with(st: &Structured, b: Bool, a: Atom, memo: &mut HashMap<(Bool, Atom), bool>) -> bool {
    if b == Bool::FALSE {
        return true;
    }
    if let Some(&r) = memo.get(&(b, a)) {
        return r;
    }
    let r = match st.bools.node(b) {
        None => false,
        Some((x, lo, _)) if x == a => lo == Bool::FALSE,
        Some((_, lo, hi)) => holds_only_with(st, lo, a, memo) && holds_only_with(st, hi, a, memo),
    };
    memo.insert((b, a), r);
    r
}

fn lane_constant_masks(st: &Structured) -> bool {
    let whens = st.exits.iter().filter_map(|e| match *e {
        LaneExit::Branch { when, .. } => Some(when),
        _ => None,
    });
    let mut work: Vec<Bool> = st.guards.iter().flatten().flatten().copied().chain(whens).collect();
    let (mut seen, mut joins) = (HashSet::new(), HashSet::new());
    while let Some(g) = work.pop() {
        if !seen.insert(g) {
            continue;
        }
        for a in st.bools.support(g) {
            match a {
                Atom::Opaque(..) | Atom::Constant(_) => return true,
                Atom::Phi(id) if joins.insert(id) => {
                    if let Some(edges) = st.phi_masks.get(&id) {
                        work.extend(edges.iter().copied());
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn mesh_thread_bounds() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_MESH_THREAD_BOUNDS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_MESH_THREAD_BOUNDS").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
        })
    })
}

pub(crate) fn mesh_vertices() -> Option<u32> {
    #[cfg(test)]
    if let Some(n) = TEST_MESH_VERTICES.get() {
        return Some(n);
    }
    static MOST: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| vertices_asked(&std::env::var("LEILA_MESH_VERTICES").unwrap_or_default()))
}

fn vertices_asked(v: &str) -> Option<u32> {
    v.trim().parse().ok().filter(|n| (32..128).contains(n))
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_MESH_VERTICES: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_MESH_THREAD_BOUNDS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

fn tighten_mesh(
    mut mesh: super::shader::Mesh,
    threads: u32,
    tight: bool,
    fits: impl Fn(super::shader::Mesh) -> bool,
) -> (super::shader::Mesh, bool) {
    let over = !fits(mesh);
    if tight || over {
        mesh.max_vertices = mesh.max_vertices.min(threads);
        mesh.max_primitives = mesh.max_primitives.min(threads);
    }
    (mesh, tight || over)
}

static HOST_MAX_WAVE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
thread_local! {
    static TEST_HOST_FLOAT_BITS: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_host_float_bits(bits: Option<u32>) -> Option<u32> {
    TEST_HOST_FLOAT_BITS.replace(bits)
}

pub(crate) fn resolve_host_float_bits(raw_bits: u32, is_nvidia: bool) -> u32 {
    if is_nvidia { raw_bits & 0b1111 } else { 0 }
}

pub fn host_float_bits() -> u32 {
    #[cfg(test)]
    if let Some(bits) = TEST_HOST_FLOAT_BITS.get() {
        return bits & 0b1111;
    }
    static ASKED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let bits = *ASKED.get_or_init(|| {
        std::env::var("LEILA_HOST_FLOAT").ok().and_then(|v| {
            let s = v.trim();
            if s == "0" || s.eq_ignore_ascii_case("off") {
                Some(0)
            } else if s == "1" || s.eq_ignore_ascii_case("on") {
                Some(0b111)
            } else {
                s.parse::<u32>().ok().map(|b| b & 0b1111)
            }
        }).unwrap_or(0)
    });
    resolve_host_float_bits(bits, host_nvidia())
}

pub(crate) const RDNA_FLOAT_MAX_MIN: u32 = 1;
pub(crate) const RDNA_FLOAT_LEGACY: u32 = 2;
pub(crate) const RDNA_FLOAT_MED3: u32 = 4;
pub(crate) const RDNA_FLOAT_FRACT: u32 = 8;
pub(crate) const RDNA_FLOAT_ALL: u32 = 15;

#[cfg(test)]
thread_local! {
    static TEST_RDNA_FLOAT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_rdna_float(bits: Option<u32>) -> Option<u32> {
    TEST_RDNA_FLOAT.replace(bits)
}

fn rdna_float_for_host(is_amd: bool, bits: u32) -> u32 {
    if is_amd { bits & RDNA_FLOAT_ALL } else { 0 }
}

fn parse_rdna_float(value: Option<&str>) -> u32 {
    let Some(s) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    if s == "0" || s.eq_ignore_ascii_case("off") {
        return 0;
    }
    if s == "1" || s.eq_ignore_ascii_case("on") {
        return RDNA_FLOAT_ALL;
    }
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => s.parse::<u32>().ok(),
    };
    parsed.map_or(0, |n| n & RDNA_FLOAT_ALL)
}

pub(crate) fn host_rdna_float() -> u32 {
    #[cfg(test)]
    if let Some(bits) = TEST_RDNA_FLOAT.get() {
        return bits & RDNA_FLOAT_ALL;
    }
    static ASKED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let bits = *ASKED.get_or_init(|| parse_rdna_float(std::env::var("LEILA_RDNA_FLOAT").ok().as_deref()));
    rdna_float_for_host(host_amd(), bits)
}

fn whole_quad_reads() -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let forced = *ASKED.get_or_init(|| match std::env::var("LEILA_WHOLE_QUAD_READS").ok().as_deref().map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    });
    forced.unwrap_or_else(|| super::by_hash::current_lowering().whole_quad_reads)
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_HOST_WAVE32: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn int_image_store() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_INT_IMAGE_STORE.with(|c| c.get()) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("LEILA_INT_IMAGE_STORE").ok().as_deref().map(str::trim),
            Some("1" | "on" | "true" | "yes")
        )
    })
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_INT_IMAGE_STORE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

static HOST_NVIDIA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    pub(super) static TEST_USER_ZERO: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(super) static TEST_HOST_NVIDIA: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn set_host_nvidia(nvidia: bool) {
    HOST_NVIDIA.store(nvidia, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_nvidia() -> bool {
    HOST_NVIDIA.load(std::sync::atomic::Ordering::Relaxed)
}

static HOST_INTEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_HOST_INTEL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn set_host_intel(intel: bool) {
    HOST_INTEL.store(intel, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_intel() -> bool {
    #[cfg(test)]
    if let Some(intel) = TEST_HOST_INTEL.get() {
        return intel;
    }
    HOST_INTEL.load(std::sync::atomic::Ordering::Relaxed)
}

pub const INTEL_PERM_UBFE: u8 = 1;
pub const INTEL_LDS_FENCE: u8 = 2;

fn intel_switch_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_INTEL_FORMS: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

pub fn intel_forms() -> u8 {
    #[cfg(test)]
    if let Some(forms) = TEST_INTEL_FORMS.get() {
        return forms;
    }
    static ASKED: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        let mut bits = 0;
        if intel_switch_on(std::env::var("LEILA_INTEL_PERM_UBFE").ok().as_deref()) {
            bits |= INTEL_PERM_UBFE;
        }
        let lds_fence_off = matches!(
            std::env::var("LEILA_INTEL_LDS_FENCE").ok().map(|v| v.trim().to_ascii_lowercase()).as_deref(),
            Some("0" | "off" | "false" | "no")
        );
        if !lds_fence_off {
            bits |= INTEL_LDS_FENCE;
        }
        bits
    });
    if host_intel() { asked } else { 0 }
}

pub fn intel_perm_ubfe() -> bool {
    intel_forms() & INTEL_PERM_UBFE != 0
}

pub fn intel_lds_fence() -> bool {
    intel_forms() & INTEL_LDS_FENCE != 0
}

static HOST_AMD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_host_amd(amd: bool) {
    HOST_AMD.store(amd, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_amd() -> bool {
    HOST_AMD.load(std::sync::atomic::Ordering::Relaxed)
}

static HOST_WINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_host_wine(wine: bool) {
    HOST_WINE.store(wine, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_wine() -> bool {
    HOST_WINE.load(std::sync::atomic::Ordering::Relaxed)
}

fn parse_nvidia_amd_paths(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

pub fn nvidia_amd_paths() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_nvidia_amd_paths(std::env::var("LEILA_NVIDIA_AMD_PATHS").ok().as_deref()))
}

fn amd_path_default(asked: Option<bool>, amd: bool, bundle: bool) -> bool {
    asked.unwrap_or(amd || bundle)
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_BVH_FENCES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn bvh_fences_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_BVH_FENCES.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LEILA_BVH_FENCES").ok();
        parse_bvh_fences(raw.as_deref())
    })
}

fn parse_bvh_fences(raw: Option<&str>) -> bool {
    matches!(raw.map(str::trim), Some("1" | "on" | "true"))
}

fn bvh_fence_before(name: &str, native: &crate::native::NativeProgram) -> bool {
    (name.starts_with("buffer_atomic") || name.starts_with("global_atomic"))
        && crate::spill::is_spilled(native)
        && bvh_fences_enabled()
}

static HOST_RDNA2: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_host_rdna2(on: bool) {
    HOST_RDNA2.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_rdna2() -> bool {
    HOST_RDNA2.load(std::sync::atomic::Ordering::Relaxed)
}

static HOST_NO_BARYCENTRICS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    pub(super) static TEST_HOST_BARYCENTRICS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn set_host_barycentrics(on: bool) {
    let on = match std::env::var("LEILA_HOST_BARYCENTRICS").ok().as_deref().map(str::trim) {
        Some("0" | "off" | "false" | "no") => false,
        Some("1" | "on" | "true" | "yes") => true,
        _ => on,
    };
    HOST_NO_BARYCENTRICS.store(!on, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_barycentrics() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HOST_BARYCENTRICS.get() {
        return on;
    }
    !HOST_NO_BARYCENTRICS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_HEAP_FIRST_LANE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(super) static TEST_HEAP_FIRST_LANE_ALL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn amd_host_switch(asked: Option<&str>, amd: bool) -> bool {
    match asked.map(str::trim) {
        Some("1" | "on") => true,
        Some("0" | "off") => false,
        _ => amd,
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_QUAD_LIVE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn quad_live_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_QUAD_LIVE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_quad_live(std::env::var("LEILA_QUAD_LIVE").ok().as_deref()))
}

fn parse_quad_live(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        Some("0" | "off") => false,
        _ => true,
    }
}

pub(crate) fn heap_first_lane() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HEAP_FIRST_LANE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ON.get_or_init(|| match std::env::var("LEILA_HEAP_FIRST_LANE").ok().as_deref().map(str::trim) {
        Some("1" | "on" | "all") => Some(true),
        Some("0" | "off") => Some(false),
        _ => None,
    });
    asked.unwrap_or_else(host_amd)
}

pub(super) fn heap_first_lane_all() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HEAP_FIRST_LANE_ALL.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_HEAP_FIRST_LANE")
            .ok()
            .is_some_and(|v| v.trim() == "all")
    })
}

pub(super) fn in_lane_pairs() -> bool {
    LANE_PAIRS.get()
}

const RDNA2_HEAP_NONUNIFORM: &[u64] = &[0x3e28_ebd6_128b_d351];

fn parse_heap_nonuniform(value: Option<&str>, host: Vec<u64>, forced: &[u64]) -> Vec<u64> {
    let value = value.unwrap_or_default().trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "default" => host,
        "off" | "0" | "none" | "false" | "no" => Vec::new(),
        "on" | "1" | "true" | "yes" => forced.to_vec(),
        list => {
            let mut programs = Vec::new();
            let mut understood = false;
            for token in list.split(',').map(str::trim) {
                if token == "default" {
                    programs.extend(host.iter().copied());
                    understood = true;
                    continue;
                }
                let digits = token.strip_prefix("0x").unwrap_or(token);
                if digits.len() == 16
                    && let Ok(h) = u64::from_str_radix(digits, 16)
                {
                    programs.push(h);
                    understood = true;
                }
            }
            if understood { programs } else { host }
        }
    }
}

pub fn heap_nonuniform_programs() -> Vec<u64> {
    static RAW: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let value = RAW.get_or_init(|| std::env::var("LEILA_HEAP_NONUNIFORM").ok());
    let host: Vec<u64> = if host_amd() && host_rdna2() { RDNA2_HEAP_NONUNIFORM.to_vec() } else { Vec::new() };
    parse_heap_nonuniform(value.as_deref(), host, RDNA2_HEAP_NONUNIFORM)
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_HEAP_NONUNIFORM: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(super) static TEST_DEFER_DISCARDS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(super) static TEST_SPLIT_JOIN_WIDENING: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(super) fn heap_nonuniform_here() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HEAP_NONUNIFORM.get() {
        return on;
    }
    let hash = super::by_hash::current_hash();
    if hash == 0 {
        return false;
    }
    static PROGRAMS: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    PROGRAMS.get_or_init(heap_nonuniform_programs).contains(&hash)
}

pub(crate) fn defer_pixel_discards() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_DEFER_DISCARDS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ON.get_or_init(|| match std::env::var("LEILA_DEFER_DISCARDS").ok().as_deref().map(str::trim) {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    });
    asked.unwrap_or_else(host_amd)
}

#[cfg(test)]
mod heap_nonuniform_tests {
    use super::parse_heap_nonuniform as parse;
    const A: u64 = 0x3e28_ebd6_128b_d351;
    const B: u64 = 0x3e7c_51f5_a390_d0f0;

    #[test]
    fn default_and_off() {
        assert_eq!(parse(None, vec![A], &[A]), vec![A]);
        assert_eq!(parse(Some(""), vec![A], &[A]), vec![A]);
        assert_eq!(parse(Some(" Default "), vec![A], &[A]), vec![A]);
        assert_eq!(parse(Some("default"), vec![], &[A]), Vec::<u64>::new());
        for off in ["off", "0", "NONE", "false", "no"] {
            assert!(parse(Some(off), vec![A], &[A]).is_empty(), "{off}");
        }
        for on in ["on", "1", "TRUE", "yes"] {
            assert_eq!(parse(Some(on), vec![], &[A]), vec![A], "{on}");
        }
    }

    #[test]
    fn lists_and_junk() {
        assert_eq!(parse(Some("3e28ebd6128bd351,3e7c51f5a390d0f0"), vec![A], &[A]), vec![A, B]);
        assert_eq!(parse(Some("0x3E7C51F5A390D0F0"), vec![A], &[A]), vec![B]);
        assert_eq!(parse(Some("default, 3e7c51f5a390d0f0"), vec![A], &[A]), vec![A, B]);
        assert_eq!(parse(Some("compute"), vec![A], &[A]), vec![A]);
        assert_eq!(parse(Some("all"), vec![A], &[A]), vec![A]);
        assert_eq!(parse(Some("3e28ebd6"), vec![A], &[A]), vec![A]);
    }
}
#[cfg(test)]
thread_local! {
    pub(super) static TEST_RQ_AFTER_HIT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn rq_reads_after_hit() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_RQ_AFTER_HIT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ON.get_or_init(|| match std::env::var("LEILA_RQ_AFTER_HIT").ok().as_deref().map(str::trim) {
        Some("1" | "on") => Some(true),
        Some("0" | "off") => Some(false),
        _ => None,
    });
    amd_path_default(asked, host_amd() || host_intel(), nvidia_amd_paths())
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_BRANCH_PLAIN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn split_join_widening_value(asked: Option<bool>, host_amd: bool) -> bool {
    asked.unwrap_or(!host_amd)
}

pub(crate) fn split_join_widening() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_SPLIT_JOIN_WIDENING.get() {
        return on;
    }
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var("LEILA_SPLIT_JOIN").ok().as_deref().map(str::trim) {
        Some("1" | "on") => Some(true),
        Some("0" | "off") => Some(false),
        _ => None,
    });
    split_join_widening_value(asked, host_amd())
}

#[cfg(test)]
mod split_join_widening_tests {
    use super::split_join_widening_value;

    #[test]
    fn split_join_widening_is_off_on_amd_by_default_and_the_switch_wins() {
        assert!(split_join_widening_value(None, false));
        assert!(!split_join_widening_value(None, true));
        assert!(split_join_widening_value(Some(true), true));
        assert!(split_join_widening_value(Some(true), false));
        assert!(!split_join_widening_value(Some(false), false));
        assert!(!split_join_widening_value(Some(false), true));
    }
}

pub(crate) fn branch_on_plain_conditions() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_BRANCH_PLAIN.get() {
        return on;
    }
    static ON: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ON.get_or_init(|| match std::env::var("LEILA_BRANCH_PLAIN").ok().as_deref().map(str::trim) {
        Some("1" | "on") => Some(true),
        Some("0" | "off") => Some(false),
        _ => None,
    });
    amd_path_default(asked, host_amd(), nvidia_amd_paths())
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_COHERENT_VIEWS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn coherent_views() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_COHERENT_VIEWS.get() {
        return on;
    }
    static ASKED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let asked = ASKED.get_or_init(|| std::env::var("LEILA_COHERENT_VIEWS").ok());
    amd_host_switch(asked.as_deref(), host_amd())
}

pub(crate) fn masked_matrix_sum_allowed(hash: u64, amd: bool) -> bool {
    amd && matches!(hash, 0xb22a16a178976e1b | 0xa26a38d61f256901)
}

fn barrier_uav_fence_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_BARRIER_UAV_FENCE").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
        })
    })
}

fn touches_device_memory(inst: &Inst) -> bool {
    matches!(inst.fields, Fields::Image { .. } | Fields::Buffer { .. } | Fields::Smem { .. } | Fields::Flat { .. })
}

fn uav_fences_needed(p: &Program, emitted: impl Fn(usize, usize) -> bool) -> HashSet<(usize, usize)> {
    let is_barrier = |b: usize, i: usize, inst: &Inst| {
        matches!(inst.fields, Fields::Sopp { .. }) && inst.name() == "s_barrier" && emitted(b, i)
    };
    let walk = |b: usize, mut dirty: bool, mut at: Option<&mut HashSet<(usize, usize)>>| {
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            if touches_device_memory(inst) {
                dirty = true;
            } else if is_barrier(b, i, inst) {
                if dirty {
                    if let Some(set) = at.as_deref_mut() {
                        set.insert((b, i));
                    }
                }
                dirty = false;
            }
        }
        dirty
    };
    let n = p.blocks.len();
    let mut dirty_in = vec![false; n];
    let mut changed = true;
    while changed {
        changed = false;
        for b in 0..n {
            if walk(b, dirty_in[b], None) {
                for s in p.blocks[b].exit.successors() {
                    if s < n && !dirty_in[s] {
                        dirty_in[s] = true;
                        changed = true;
                    }
                }
            }
        }
    }
    let mut out = HashSet::new();
    for b in 0..n {
        walk(b, dirty_in[b], Some(&mut out));
    }
    out
}

fn barrier_fences_uav(writes_uavs: bool, fences: Option<&HashSet<Site>>, site: Site) -> bool {
    writes_uavs && fences.is_none_or(|fences| fences.contains(&site))
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_MESH_WAVE32: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(super) fn mesh_wave32_gate(asked: bool, amd: bool) -> bool {
    asked && amd
}

fn mesh_wave32_enabled(amd: bool) -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_MESH_WAVE32.get() {
        return on;
    }
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        std::env::var("LEILA_MESH_WAVE32").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
        })
    });
    mesh_wave32_gate(asked, amd)
}

fn mesh_wave_size(enabled: bool, console_wave64: bool) -> Option<u32> {
    (enabled && !console_wave64).then_some(32)
}

fn user_zero_wanted(stage: HwStage) -> bool {
    #[cfg(test)]
    if let Some(wanted) = TEST_USER_ZERO.get() {
        return wanted;
    }
    #[cfg(test)]
    if let Some(nvidia) = TEST_HOST_NVIDIA.get() {
        return user_zero_for(nvidia, stage);
    }
    user_zero_for(host_nvidia(), stage)
}

fn user_zero_for(nvidia: bool, stage: HwStage) -> bool {
    nvidia && stage != HwStage::Cs
}

pub fn set_host_max_wave(lanes: u32) {
    HOST_MAX_WAVE.store(lanes, std::sync::atomic::Ordering::Relaxed);
}

static HOST_MIN_WAVE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
thread_local! {
    pub(super) static TEST_HOST_MIN_WAVE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

pub fn set_host_min_wave(lanes: u32) {
    HOST_MIN_WAVE.store(lanes, std::sync::atomic::Ordering::Relaxed);
}

pub fn pin_droppable(n: u32) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    waves_fixed_at(HOST_MIN_WAVE.load(Relaxed), HOST_MAX_WAVE.load(Relaxed), n)
}

fn waves_fixed_at(min: u32, max: u32, n: u32) -> bool {
    n != 0 && min == n && max == n
}

thread_local! {
    static UNPINNED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn with_unpinned<R>(f: impl FnOnce() -> R) -> R {
    let was = UNPINNED.replace(true);
    let r = f();
    UNPINNED.set(was);
    r
}

pub(super) fn unpinned_on() -> bool {
    UNPINNED.get()
}

#[cfg(test)]
mod conservative_tests {
    use super::waves_fixed_at;

    #[test]
    fn a_pin_is_droppable_only_where_every_host_wave_has_that_size() {
        assert!(waves_fixed_at(32, 32, 32));
        assert!(waves_fixed_at(64, 64, 64));
        assert!(!waves_fixed_at(32, 64, 32));
        assert!(!waves_fixed_at(0, 32, 32));
        assert!(!waves_fixed_at(32, 32, 64));
        assert!(!waves_fixed_at(32, 32, 0));
    }
}

static HOST_INLINE_RT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[cfg(test)]
thread_local! {
    pub(super) static TEST_HOST_INLINE_RT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn set_host_inline_rt(on: bool) {
    HOST_INLINE_RT.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_inline_rt() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HOST_INLINE_RT.get() {
        return on;
    }
    HOST_INLINE_RT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn host_min_wave() -> u32 {
    #[cfg(test)]
    if let Some(lanes) = TEST_HOST_MIN_WAVE.get() {
        return lanes;
    }
    HOST_MIN_WAVE.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn host_waves_always_32() -> bool {
    host_max_wave() == 32 && matches!(host_min_wave(), 0 | 32)
}

static HOST_RAY_QUERIES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_host_ray_queries(available: bool) {
    HOST_RAY_QUERIES.store(available, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_ray_queries() -> bool {
    HOST_RAY_QUERIES.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
#[test]
fn host_inline_rt_is_on_without_a_host_and_the_test_override_is_thread_local() {
    assert!(host_inline_rt(), "translations without a host stay as they were");
    TEST_HOST_INLINE_RT.set(Some(false));
    assert!(!host_inline_rt());
    TEST_HOST_INLINE_RT.set(Some(true));
    assert!(host_inline_rt());
    TEST_HOST_INLINE_RT.set(None);
    assert!(host_inline_rt());
}

thread_local! {
    static NEEDS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    static CONSOLE_BRANCHES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCAL_WAVES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static IDLE_LDS_READS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCAL_ANY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static MADE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn with_made<R>(f: impl FnOnce() -> R) -> R {
    let was = MADE.replace(true);
    let r = f();
    MADE.set(was);
    r
}

pub(super) fn made_on() -> bool {
    MADE.get()
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_WAVE_MADE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn wave_made() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_WAVE_MADE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("LEILA_WAVE_MADE").ok().as_deref().map(str::trim),
            Some("1" | "on")
        )
    })
}

pub(super) fn with_console_branches<R>(f: impl FnOnce() -> R) -> R {
    let was = CONSOLE_BRANCHES.replace(true);
    let r = f();
    CONSOLE_BRANCHES.set(was);
    r
}

pub(super) fn with_local_waves_any<R>(f: impl FnOnce() -> R) -> R {
    let was = LOCAL_ANY.replace(true);
    let r = with_local_waves(f);
    LOCAL_ANY.set(was);
    r
}

pub(super) fn with_idle_lds_reads<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let was = IDLE_LDS_READS.replace(on);
    let r = f();
    IDLE_LDS_READS.set(was);
    r
}

pub(super) fn with_local_waves<R>(f: impl FnOnce() -> R) -> R {
    let was = LOCAL_WAVES.replace(true);
    let r = f();
    LOCAL_WAVES.set(was);
    r
}

pub(super) const ONLY_DATA: &str = "a descriptor read only as data";

thread_local! {
    static MEASURED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn with_measured_descriptors<R>(f: impl FnOnce() -> R) -> R {
    let was = MEASURED.replace(true);
    let r = f();
    MEASURED.set(was);
    r
}

thread_local! {
    static LANE_PAIRS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static QUAD_MASK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static KILLS_GO_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn with_kills_going_on<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            KILLS_GO_ON.set(self.0);
        }
    }
    let _restore = Restore(KILLS_GO_ON.replace(true));
    f()
}

pub(super) fn with_quad_mask<R>(f: impl FnOnce() -> R) -> R {
    let was = QUAD_MASK.replace(true);
    let r = f();
    QUAD_MASK.set(was);
    r
}

pub(super) fn with_lane_pairs<R>(f: impl FnOnce() -> R) -> R {
    let was = LANE_PAIRS.replace(true);
    let r = f();
    LANE_PAIRS.set(was);
    r
}

fn implicit_derivatives(name: &str) -> bool {
    matches!(name, "image_sample" | "image_sample_o" | "image_sample_cl" | "image_sample_b" | "image_sample_b_cl")
}

fn quad_swizzle(offset: u32) -> bool {
    offset & 0x8000 != 0 || offset & 0x1C == 0x1C && offset & 0x380 == 0 && offset >> 10 & 0x1F < 4
}

pub(super) fn lane_reads(p: &Program, stage: HwStage, wave64: bool) -> [usize; 3] {
    let mut n = [0; 3];
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        let name = inst.name();
        match (stage, &inst.fields) {
            (HwStage::Ps, Fields::Ds { offset0, offset1, .. }) if name == "ds_swizzle_b32" => {
                n[0] += usize::from(quad_swizzle(u32::from(*offset0) | u32::from(*offset1) << 8));
            }
            (HwStage::Ps, Fields::Valu(v)) => {
                n[0] += usize::from(matches!(v.dpp, Some(Dpp::Row { ctrl: 0..=0xFF, .. })));
            }
            (HwStage::Cs, _) if implicit_derivatives(name) => n[1] += 1,
            (HwStage::Cs, _) if wave64 && name == "ds_bpermute_b32" => n[2] += 1,
            _ => {}
        }
    }
    n
}

#[cfg(test)]
thread_local! {
    static TEST_LDS_MEET_ALL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_lds_meet_all(on: Option<bool>) -> Option<bool> {
    TEST_LDS_MEET_ALL.replace(on)
}

fn parse_lds_meet_all(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let s = v.trim();
        s == "1" || s.eq_ignore_ascii_case("on")
    })
}

pub(crate) fn lds_meet_all_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LDS_MEET_ALL.get() {
        return on;
    }
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| parse_lds_meet_all(std::env::var("LEILA_LDS_MEET_ALL").ok().as_deref()))
}

thread_local! {
    static FORCED_WAVE32: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn host_max_wave_is_32() -> bool {
    #[cfg(test)]
    if let Some(wave32) = TEST_HOST_WAVE32.get() {
        return wave32;
    }
    HOST_MAX_WAVE.load(std::sync::atomic::Ordering::Relaxed) == 32
}

pub fn host_uses_wave32() -> bool {
    if LANE_PAIRS.get() {
        return false;
    }
    FORCED_WAVE32.get() || host_max_wave() == 32
}

pub(super) fn host_runs_wave64() -> bool {
    host_max_wave() == 64
}

pub(super) fn with_forced_wave32<R>(f: impl FnOnce() -> R) -> R {
    let was = FORCED_WAVE32.replace(true);
    let r = f();
    FORCED_WAVE32.set(was);
    r
}

pub(crate) fn host_max_wave() -> u32 {
    #[cfg(test)]
    if let Some(wave32) = TEST_HOST_WAVE32.get() {
        return if wave32 { 32 } else { 64 };
    }
    HOST_MAX_WAVE.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn reads_mask_as_data(st: &Structured, i: &Inst) -> bool {
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let ops: Vec<&Operand> = match &i.fields {
        Fields::Sop { .. }
            if i.writes
                .iter()
                .any(|&(r, w)| matches!(r, Reg::S(_)) && is_mask(w)) =>
        {
            return false;
        }
        Fields::Sop { src, .. } => src.iter().collect(),
        Fields::Valu(v)
            if !matches!(i.name(), "v_cndmask_b32") && !i.name().contains("_co_ci_") =>
        {
            v.src.iter().collect()
        }
        _ => return false,
    };
    ops.into_iter().any(|op| match *op {
        Operand::Scalar { code, .. } if code != NULL => i.read(Reg::S(code)).is_some_and(is_mask),
        _ => false,
    })
}

type PackedLayout = Vec<(u8, Vec<(u8, u8, u8, u8)>)>;

fn packed_layout(elements: &[SigElement], packs: &[(u8, Option<u8>)]) -> PackedLayout {
    let of_row = |r: u8| {
        let mut of: Vec<&SigElement> = elements
            .iter()
            .filter(|e| e.row == Some(u32::from(r)))
            .collect();
        of.sort_by_key(|e| e.col);
        of
    };
    let mut packs = packs.to_vec();
    packs.sort_unstable();
    packs.dedup_by_key(|p| p.0);
    let mut layout: Vec<(u8, u8, Vec<(u8, u8, u8, u8)>)> = Vec::new();
    let mut behind = Vec::new();
    for &(a, b) in &packs {
        let mut placed = Vec::new();
        let mut at = 0u8;
        if !of_row(a).is_empty() {
            for r in [Some(a), b].into_iter().flatten() {
                let of = of_row(r);
                let Some((lead, more)) = of.split_first() else {
                    continue;
                };
                placed.push((at, r, lead.col, lead.cols));
                at += lead.cols.div_ceil(2);
                behind.extend(more.iter().map(|e| (r, e.col, e.cols)));
            }
        }
        layout.push((a, at, placed));
    }
    behind.sort_unstable();
    for (r, col, cols) in behind {
        let need = cols.div_ceil(2);
        if let Some(p) = layout.iter_mut().find(|p| p.1 + need <= 4) {
            p.2.push((p.1, r, col, cols));
            p.1 += need;
        }
    }
    layout.into_iter().map(|(a, _, of)| (a, of)).collect()
}

fn packed_half(
    elements: &[SigElement],
    packs: &[(u8, Option<u8>)],
    a: u8,
    h: u8,
) -> Option<(u8, u8)> {
    let layout = packed_layout(elements, packs);
    let (_, of) = layout.iter().find(|p| p.0 == a)?;
    of.iter().find_map(|&(dword, row, col, cols)| {
        let k = h.checked_sub(2 * dword)?;
        (k < cols).then_some((row, col + k))
    })
}

fn input_packs(io: &StageIo, inputs: &[SigElement]) -> Vec<(u8, Option<u8>)> {
    let StageIo::Ps {
        inputs: entries, ..
    } = io
    else {
        return Vec::new();
    };
    let partners = half_input_partners(io, inputs);
    entries
        .iter()
        .filter(|i| i.fp16 && i.pack2)
        .map(|i| {
            let b = if i.row2 != i.row {
                Some(i.row2)
            } else {
                partners.get(&i.row).copied()
            };
            (i.row, b)
        })
        .collect()
}

fn half_outputs(io: &StageIo, outputs: &[SigElement]) -> HashMap<u8, (bool, Option<u8>)> {
    let entries = match io {
        StageIo::Vs { outputs, .. } => outputs,
        StageIo::Ms(ms) => &ms.outputs,
        _ => return HashMap::new(),
    };
    let per_vertex = || entries.iter().filter(|o| o.param & 0x80 == 0);
    let mut free: Vec<u8> = outputs
        .iter()
        .filter(|e| e.half && e.kind == 0)
        .filter_map(|e| u8::try_from(e.row?).ok())
        .filter(|&r| !per_vertex().any(|o| o.row == r))
        .collect();
    free.sort_unstable();
    free.dedup();
    let mut halves: Vec<_> = per_vertex().filter(|o| o.fp16).collect();
    halves.sort_by_key(|o| o.row);
    halves
        .into_iter()
        .map(|o| {
            let b = o
                .pack2
                .then(|| free.iter().position(|&r| r > o.row))
                .flatten();
            (o.row, (o.pack2, b.map(|i| free.remove(i))))
        })
        .collect()
}

fn half_input_partners(io: &StageIo, inputs: &[SigElement]) -> HashMap<u8, u8> {
    let StageIo::Ps {
        inputs: entries, ..
    } = io
    else {
        return HashMap::new();
    };
    let packed = || entries.iter().filter(|i| i.fp16 && i.pack2);
    let mut free: Vec<u8> = inputs
        .iter()
        .filter(|e| e.half && e.kind == 0)
        .filter_map(|e| u8::try_from(e.row?).ok())
        .filter(|&r| !entries.iter().any(|i| i.row == r))
        .filter(|&r| !packed().any(|i| i.row2 != i.row && i.row2 == r))
        .collect();
    free.sort_unstable();
    free.dedup();
    let mut missing: Vec<_> = packed().filter(|i| i.row2 == i.row).collect();
    missing.sort_by_key(|i| i.row);
    let mut partners = HashMap::new();
    for i in missing {
        if let Some(k) = free.iter().position(|&r| r > i.row) {
            partners.insert(i.row, free.remove(k));
        }
    }
    partners
}

fn unsupported(offset: usize, what: Why) -> Stop {
    Stop::Fail(ShaderError::Unsupported { offset, what })
}

pub(super) fn early_depth(io: &StageIo, outputs: &[SigElement]) -> bool {
    const DEPTH_BEFORE_SHADER: u32 = 1 << 12;
    const EXPORTS: u32 = 0b111 | 1 << 8;
    let StageIo::Ps { db_shader_control, .. } = io else {
        return false;
    };
    db_shader_control & DEPTH_BEFORE_SHADER != 0
        && db_shader_control & EXPORTS == 0
        && !outputs.iter().any(|o| matches!(o.kind, 14 | 17 | 18 | 19 | 20))
}

fn live_zeroed_retries(
    zeroed: &[(Value, usize, Why)],
    live: &HashSet<(Value, usize)>,
) -> Vec<(Value, Why)> {
    let mut retries = Vec::new();
    let mut seen = HashSet::new();
    for &(value, edge, why) in zeroed {
        if live.contains(&(value, edge)) && seen.insert(value) {
            retries.push((value, why));
        }
    }
    retries
}

pub(super) fn partial_wave_tail_enabled() -> bool {
    #[cfg(test)]
    let mask = super::shader::TEST_OPT_MASK.get();
    #[cfg(not(test))]
    let mask: Option<u32> = None;
    mask.unwrap_or_else(super::shader_opt) & super::bitcode::opt::PARTIAL_WAVE_TAIL != 0
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_EARLY_DEPTH_RECOVER: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn early_depth_recover() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_EARLY_DEPTH_RECOVER.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_EARLY_DEPTH_RECOVER")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

impl<'a> Lower<'a> {
    fn new(
        x: &'a Parts<'a>,
        fixed: &'a Fixed<'a>,
        ieee: &'a IeeeUses,
        bad: &'a HashMap<Value, Why>,
        ask: &'a HashSet<usize>,
        together: &'a HashSet<usize>,
        wavewise: &'a HashSet<usize>,
    ) -> Self {
        let p = x.p;
        let mut s = Shader::new(x.native.stage == HwStage::Ps);
        s.inputs = x.inputs.clone();
        s.outputs = x.outputs.clone();
        let quad_mask = s.pixel && QUAD_MASK.get();
        s.quad_mask = quad_mask;
        if quad_mask && !s.inputs.iter().any(|e| e.kind == 3) {
            let row = s.inputs.iter().filter_map(|e| e.row).map(|r| r + 1).max().unwrap_or(0);
            s.inputs.push(SigElement {
                name: "SV_Position".into(),
                index: 0,
                kind: 3,
                comp: 9,
                interp: 4,
                row: Some(row),
                col: 0,
                cols: 4,
                usage: 0,
                half: false,
            });
        }
        if !quad_mask && early_depth(&x.native.io, &x.outputs) {
            s.flags |= flags::EARLY_DEPTH;
        }
        s.ordered_views = super::by_hash::current_lowering().ordered_views;
        let insts = || p.blocks.iter().flat_map(|b| &b.insts);
        s.coherent_views = matches!(x.native.stage, HwStage::Cs)
            && fixed.writes_uavs
            && coherent_views()
            && insts().any(|i| i.name() == "s_barrier")
            && insts().any(|i| {
                matches!(i.fields, Fields::Image { .. } | Fields::Buffer { .. }) && i.name().contains("load")
            });
        let mut console_lanes = false;
        let mut split_lds = false;
        let mut lds_meet: Option<(Vec<bool>, Vec<Meetings>)> = None;
        let mut lds_left = LdsLeft::default();
        let mut exchange: Option<(u32, bool, Vec<bool>)> = None;
        let mut halves: Option<u32> = None;
        let mut alike: Option<&'a super::alike::Alike> = None;
        let mut batch_slots: Option<(u32, u32)> = None;
        let mut gone_slot: Option<u32> = None;
        if let StageIo::Cs(cs) = x.native.io {
            s.threads = Some(cs.threads);
            s.lds_dwords = super::by_hash::lds_bytes(&x.native.code, &cs) / 4;
            let own_barriers = super::by_hash::current_lowering().own_barriers;
            if let Some(own) = own_barriers {
                s.lds_dwords = s.lds_dwords.min(own);
            }
            let own_barriers = own_barriers.is_some() && LOCAL_WAVES.get();
            console_lanes = insts().any(|i| {
                let n = i.name();
                implicit_derivatives(n)
                    || n.starts_with("ds_swizzle")
                    || n.contains("permute")
                    || n.starts_with("v_permlane")
                    || n.starts_with("v_mbcnt")
                    || matches!(n, "v_readlane_b32" | "v_writelane_b32")
                    || matches!(&i.fields, Fields::Valu(v) if v.dpp.is_some())
                    || reads_mask_as_data(x.st, i)
            }) || lane_constant_masks(x.st)
                || !x.st.wide.is_empty();
            let mut wave = if x.native.wave64 { 64 } else { 32 };
            let group = cs.threads.iter().product::<u32>();
            let one_wave = group <= wave;
            if wave == 64 && host_uses_wave32() && (console_lanes || one_wave && s.lds_dwords > 0) {
                let crosses = insts().any(|i| {
                    let n = i.name();
                    n.starts_with("v_mbcnt")
                        || matches!(n, "v_readlane_b32" | "v_writelane_b32")
                        || n.starts_with("ds_permute")
                        || reads_mask_as_data(x.st, i)
                }) || lane_constant_masks(x.st)
                    || !x.st.wide.is_empty();
                if !crosses && (s.lds_dwords == 0 || group <= 32) {
                    wave = 32;
                } else {
                    let lds = |i: &Inst| {
                        matches!(i.fields, Fields::Ds { .. })
                            && !(i.name().starts_with("ds_swizzle") || i.name().contains("permute"))
                    };
                    if super::by_hash::current_lowering().alike {
                        alike = fixed.alike(x);
                    }
                    let every = match &alike {
                        Some(a) => Some(a.all.clone()),
                        None => fixed.whole_blocks(x.st).map(<[bool]>::to_vec),
                    };
                    if let Some(all) = every {
                        let within = |blocks: &[bool]| {
                            p.blocks.iter().enumerate().all(|(b, blk)| {
                                blk.insts.iter().all(|inst| {
                                    !lds(inst) || blocks.get(b).copied().unwrap_or(false)
                                })
                            })
                        };
                        let split = s.lds_dwords > 0 && group > 32;
                        let mut lds_ok = !split || within(&all);
                        let tests = own_loop_tests(x.st).unwrap_or_default();
                        let once: Vec<bool> = all
                            .iter()
                            .enumerate()
                            .map(|(b, &a)| a && !tests.get(b).copied().unwrap_or(false))
                            .collect();
                        if split && !own_barriers && !within(&once) {
                            let lane = half_lane(p, x.native);
                            if let Some(meet) = lds_meetings(p, x.st, &once, lane) {
                                lds_meet = Some((once, meet));
                                lds_ok = true;
                            } else if !lds_ok
                                && let Some(meet) = lds_meetings(p, x.st, &all, lane)
                            {
                                lds_meet = Some((all.clone(), meet));
                                lds_ok = true;
                            }
                        }
                        if !lds_ok && !own_barriers {
                            for (b, blk) in p.blocks.iter().enumerate() {
                                if !all.get(b).copied().unwrap_or(false) && blk.insts.iter().any(lds) {
                                    need(b);
                                }
                            }
                        }
                        if lds_ok || own_barriers {
                            wave = 32;
                            split_lds = s.lds_dwords > 0 && group > 32 && !own_barriers;
                            if split_lds && !lds_meet_all_enabled() {
                                let (blocks, meet) = match &lds_meet {
                                    Some((blocks, meet)) => (&blocks[..], Some(&meet[..])),
                                    None => (&all[..], None),
                                };
                                lds_left = lds_left_out(p, x.st, blocks, meet);
                            }
                            if crosses {
                                exchange = Some((s.lds_dwords, group <= 32, all));
                                if !own_barriers {
                                    s.lds_dwords += 2 * group.div_ceil(64);
                                }
                                if super::by_hash::current_lowering().batch && group > 32 {
                                    let most = p
                                        .blocks
                                        .iter()
                                        .map(|blk| blk.insts.iter().filter(|i| i.name() == "v_readlane_b32").count())
                                        .max()
                                        .unwrap_or(0) as u32;
                                    if most > 1 {
                                        batch_slots = Some((s.lds_dwords, most));
                                        s.lds_dwords += most * group.div_ceil(64);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if wave == 32 && x.native.wave64 {
                halves = Some(s.lds_dwords);
                s.lds_dwords += 1;
            }
            if group > 32 && !fixed.left.is_empty() {
                gone_slot = Some(s.lds_dwords);
                s.lds_dwords += group.div_ceil(32);
            }
            if console_lanes || one_wave && s.lds_dwords > 0 {
                s.wave_size = Some(wave);
            }
        }
        let mut no_barrier = HashSet::new();
        let mut mesh_plan = None;
        if let StageIo::Ms(ms) = &x.native.io {
            if let Some(wave) = mesh_wave_size(mesh_wave32_enabled(host_amd()), x.native.wave64) {
                s.wave_size = Some(wave);
            }
            if meshexact::mesh_exact_on() {
                let blocks: HashSet<usize> = x.io.exports.iter().map(|e| e.site.0).collect();
                mesh_plan = meshexact::plan(p, &blocks, GS_ALLOC_REQ).ok();
            }
            s.prims = x.prims.clone();
            s.threads = Some([ms.threads, 1, 1]);
            s.lds_dwords = ms.lds_bytes.div_ceil(4);
            s.mesh = Some(super::shader::Mesh {
                max_vertices: ms.max_vertices,
                max_primitives: ms.max_primitives,
                topology: ms.topology,
            });
            let order = crate::ir::reverse_postorder(&p.blocks);
            let mut index = vec![usize::MAX; p.blocks.len()];
            for (n, &b) in order.iter().enumerate() {
                index[b] = n;
            }
            let idom = crate::ir::idoms(&p.blocks, &order, &index);
            let alloc: Vec<usize> = (0..p.blocks.len())
                .filter(|&b| {
                    p.blocks[b].insts.iter().any(|i| {
                        i.name() == "s_sendmsg"
                            && matches!(i.fields, Fields::Sopp { imm } if imm & 0xF == GS_ALLOC_REQ)
                    })
                })
                .collect();
            for &b in &order {
                let mut d = b;
                let dominated = loop {
                    if alloc.contains(&d) {
                        break true;
                    }
                    if idom[d] == d || idom[d] == usize::MAX {
                        break false;
                    }
                    d = idom[d];
                };
                if ms.lds_bytes == 0 || dominated {
                    no_barrier.insert(b);
                }
            }
        }
        let own_bits: super::own_bits::OwnBits = match &exchange {
            Some((_, false, _)) if !LOCAL_WAVES.get() => {
                super::own_bits::find(p, x.st)
            }
            _ => Default::default(),
        };
        let made_of = match &exchange {
            Some((_, false, all)) if CONSOLE_BRANCHES.get() && !LOCAL_WAVES.get() => {
                let mut per_lane = x.res.waterfall.reads.clone();
                per_lane.extend(own_bits.totals.iter().chain(&own_bits.alike).copied());
                scalar_made(p, x.st, all, &per_lane)
            }
            _ => Made::default(),
        };
        let scalars = match &exchange {
            Some((_, false, all)) if !LOCAL_WAVES.get() && (MADE.get() || wave_made()) => {
                super::made::find(p, x.st, all)
            }
            _ => Default::default(),
        };
        if halves.is_some() {
            debug_assert_eq!(s.entry, FIRST_BLOCK);
            let entry = s.m.new_block();
            s.m.terminate(FIRST_BLOCK, Term::Br(entry));
            s.entry = entry;
        }
        let uav_fences = (fixed.writes_uavs && barrier_uav_fence_on())
            .then(|| uav_fences_needed(p, |b, _| !no_barrier.contains(&b)));
        let has_class_check = p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
            matches!(i.name(), "v_cmp_class_f32" | "v_cmp_class_f16" | "v_cmpx_class_f32" | "v_cmpx_class_f16")
        });
        let cur = s.entry;
        promote::dense_begin(x.native.stage);
        Lower {
            raw: rr_raw::Sites::current(),
            capture: None,
            has_class_check,
            class_products: Vec::new(),
            class_inputs: Vec::new(),
            class_tolerant: Vec::new(),
            s,
            x,
            bad,
            lane_fail: FxHashMap::default(),
            vals: FxHashMap::default(),
            floats: FxHashMap::default(),
            block: vec![None; p.blocks.len()],
            cur,
            bools: HashMap::new(),
            reordered: Reordered::new(&x.st.bools),
            lane_bits: FxHashMap::default(),
            phi_at: &fixed.phi_at,
            readers: &fixed.readers,
            mask_phis: FxHashMap::default(),
            pending_masks: Vec::new(),
            data_phis: Vec::new(),
            read_phis: HashSet::new(),
            stale: HashSet::new(),
            params: &fixed.params,
            user_data: None,
            user_reads: BTreeMap::new(),
            half_views: Default::default(),
            half_accesses: 0,
            constant_reads: BTreeMap::new(),
            slot_entries: Default::default(),
            halves_only: Default::default(),
            samplers: Vec::new(),
            descriptors: &fixed.descriptors,
            scalar: &fixed.scalar,
            exports: &fixed.exports,
            color_outputs: &fixed.color_outputs,
            interps: &fixed.interps,
            handles: HashMap::new(),
            strides: HashMap::new(),
            composite_strides: HashMap::new(),
            pending_slot_words: Vec::new(),
            pending_descriptor_phis: Vec::new(),
            #[cfg(test)]
            slot_word_composites_emitted: 0,
            #[cfg(test)]
            slot_word_loads_emitted: 0,
            shifts: HashMap::new(),
            direct_bases: BTreeMap::new(),
            shift_bases: HashMap::new(),
            constants: HashMap::new(),
            edges: HashMap::new(),
            exported: vec![false; p.blocks.len()],
            rpo: vec![usize::MAX; p.blocks.len()],
            tail: vec![None; p.blocks.len()],
            writes_uavs: fixed.writes_uavs,
            uav_fences,
            src0: None,
            console_lanes,
            split_lds,
            lds_meet,
            lds_left,
            lds_counts: [0; 2],
            #[cfg(test)]
            lds_fences: 0,
            local: exchange.is_some() && LOCAL_WAVES.get(),
            local_ok: false,
            local_any: LOCAL_ANY.get(),
            uniform: match &exchange {
                Some((_, false, all)) if !LOCAL_WAVES.get() => lane_uniform(p, x.st, all),
                _ => HashSet::new(),
            },
            whole_blocks: &fixed.whole_blocks,
            joined_alike_memo: std::cell::RefCell::new(HashMap::new()),
            value_writers: std::cell::OnceCell::new(),
            packed_word_memo: std::cell::RefCell::new(HashMap::new()),
            float_image_uses: std::cell::OnceCell::new(),
            split_join_needed: std::cell::Cell::new(false),
            alike: if exchange.as_ref().is_some_and(|e| !e.1) && !LOCAL_WAVES.get() { alike } else { None },
            batch_slots: if LOCAL_WAVES.get() { None } else { batch_slots },
            lane_batch: HashMap::new(),
            own_bits,
            exchange,
            clane: None,
            pair: None,
            halves,
            wave_base: None,
            flat: None,
            mesh_plan,
            mesh_counts: None,
            no_barrier,
            half_outputs: &fixed.half_outputs,
            mask_data: match x.native.stage {
                HwStage::Cs => MaskData::Console,
                HwStage::Ps | HwStage::Vs => MaskData::Host,
                _ => MaskData::None,
            },
            mask_ok: false,
            ballots: FxHashMap::default(),
            balloting: HashSet::new(),
            def_block: &fixed.def_block,
            cur_ir: 0,
            cur_site: (0, 0),
            made_of,
            made: FxHashMap::default(),
            made_phis: Vec::new(),
            unguarded: false,
            cur_inst: 0,
            scalars,
            free: FxHashMap::default(),
            free_on: false,
            free_phis: Vec::new(),
            free_bits: HashSet::new(),
            sections: HashMap::new(),
            section_out: HashSet::new(),
            code_table: None,
            counters: HashMap::new(),
            latch_next: HashMap::new(),
            stuck: None,
            abort: None,
            rules: super::by_hash::current(),
            meets: Vec::new(),
            every: &fixed.every,
            quad_live: HashMap::new(),
            quad_live_on: HashSet::new(),
            quad_whole: None,
            quad_pos: None,
            quad_every: None,
            left: &fixed.left,
            inner: vec![None; p.blocks.len()],
            ways: Vec::new(),
            gone: HashMap::new(),
            ask,
            together,
            wavewise,
            gone_slot,
            gone_own: None,
            span: None,
            live_guards: HashMap::new(),
            float_modes: &fixed.float_modes,
            float_mode: FloatMode::INITIAL,
            ieee,
            ray_queries: HashMap::new(),
            user_zero: None,
            user_zero_loading: false,
        }
    }

    fn code_dword(&mut self, byte: V) -> Result<V, Why> {
        let (g, base, len) = match self.code_table {
            Some(t) => t,
            None => {
                let first = self
                    .x
                    .res
                    .scalar
                    .iter()
                    .map(|s| s.1)
                    .chain(self.x.res.descriptors.iter().flat_map(|d| {
                        d.source.leaves().into_iter().filter_map(|l| match l {
                            Source::Built { address, .. } => Some(*address),
                            _ => None,
                        })
                    }))
                    .filter(|a| a.param == CODE)
                    .map(|a| a.offset & !3)
                    .min()
                    .ok_or("a code table")?;
                let code_end = self
                    .x
                    .p
                    .blocks
                    .iter()
                    .flat_map(|b| b.insts.iter())
                    .map(|i| i.machine.offset + 4 * i.machine.words.len())
                    .max()
                    .unwrap_or(0) as u32;
                let first = if (code_end as usize) < self.x.native.code.len() {
                    first.max(code_end & !3)
                } else {
                    first
                };
                let code = &self.x.native.code;
                let words: Vec<u32> = code
                    .get(first as usize..)
                    .ok_or("a code table past the code")?
                    .chunks(4)
                    .map(|c| {
                        let mut w = [0u8; 4];
                        w[..c.len()].copy_from_slice(c);
                        u32::from_le_bytes(w)
                    })
                    .collect();
                if words.is_empty() {
                    return Err("a code table past the code");
                }
                let elems: Vec<V> = words.iter().map(|&w| self.s.m.i32(w)).collect();
                let arr = self.s.m.array(words.len() as u32, self.s.t.i32);
                let init = self.s.m.aggregate(arr, &elems);
                let g = self.s.m.constant_global("code", init);
                let t = (g, first, words.len() as u32);
                self.code_table = Some(t);
                t
            }
        };
        let c = self.cur;
        let k = self.s.m.i32(base);
        let rel = self.s.m.bin(c, Bin::Sub, byte, k);
        let two = self.s.m.i32(2);
        let index = self.s.m.bin(c, Bin::LShr, rel, two);
        let last = self.s.m.i32(len - 1);
        let over = self.s.m.cmp(c, pred::IUGT, index, last);
        let index = self.s.m.select(c, over, last, index);
        let at = self.s.m.element(c, g, index);
        Ok(self.s.m.load(c, at))
    }

    fn flat(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Flat { dst, .. } = &inst.fields else {
            unreachable!()
        };
        let name = inst.name();
        if self.scalar.get(&(b, i)).is_some_and(|a| a.param == MEMORY) {
            return self.memory_flat(inst, b, i);
        }
        let rest = name
            .strip_prefix("global_load_")
            .ok_or("a global memory write")?;
        let (n, sub) = match rest {
            "dword" => (1, None),
            "dwordx2" => (2, None),
            "dwordx3" => (3, None),
            "dwordx4" => (4, None),
            "ubyte" => (1, Some((8, false))),
            "sbyte" => (1, Some((8, true))),
            "ushort" => (1, Some((16, false))),
            "sshort" => (1, Some((16, true))),
            _ => return Err(name),
        };
        let a = *self
            .scalar
            .get(&(b, i))
            .ok_or("an untracked global address")?;
        let guard = self.guard(b, i)?;
        let Some(Operand::Vector { reg, .. }) = *dst else {
            return Err("a global load result");
        };
        let c = self.cur;
        let mut off = self.s.m.i32(a.offset);
        if let Some(d) = a.dynamic {
            let d = self.i32_of(d)?;
            off = self.s.m.bin(c, Bin::Add, off, d);
        }
        let h = if a.param == CODE {
            None
        } else {
            let src = Source::Built {
                address: a,
                bits: 0,
                words: [0, 0],
            };
            if let Some(bias) = self.root_bias(a.param) {
                off = self.s.m.bin(c, Bin::Add, off, bias);
            }
            Some(self.handle((b, i), &src, false, (11, 0))?)
        };
        let dword = |l: &mut Self, byte: V| -> Result<V, Why> {
            match h {
                None => l.code_dword(byte),
                Some(h) => {
                    let c = l.cur;
                    let (u, mask, al) = (l.s.m.undef(l.s.t.i32), l.s.m.i8(1), l.s.m.i32(4));
                    let r = l.s.op(
                        c,
                        "rawBufferLoad.f32",
                        Attr::ReadOnly,
                        l.s.t.res_ret,
                        139,
                        &[h, byte, u, mask, al],
                    );
                    let x = l.s.m.extract(c, r, 0);
                    Ok(l.as_int(x))
                }
            }
        };
        for k in 0..n {
            let x = match sub {
                None => {
                    let four = self.s.m.i32(4 * k);
                    let at = self.s.m.bin(c, Bin::Add, off, four);
                    dword(self, at)?
                }
                Some((width, signed)) => {
                    let (not3, three) = (self.s.m.i32(!3), self.s.m.i32(3));
                    let at = self.s.m.bin(c, Bin::And, off, not3);
                    let w = dword(self, at)?;
                    let byte = self.s.m.bin(c, Bin::And, off, three);
                    let sh = self.s.m.bin(c, Bin::Shl, byte, three);
                    let x = self.s.m.bin(c, Bin::LShr, w, sh);
                    let left = self.s.m.i32(32 - width);
                    let x = self.s.m.bin(c, Bin::Shl, x, left);
                    self.s
                        .m
                        .bin(c, if signed { Bin::AShr } else { Bin::LShr }, x, left)
                }
            };
            self.write(inst, Reg::V(reg + k as u8), x, guard);
        }
        Ok(())
    }

    fn find_sections(&mut self) {
        let p = self.x.p;
        let mut inside: HashMap<Value, (usize, usize, usize)> = HashMap::new();
        for b in 0..p.blocks.len() {
            let mut found = super::wave::sections(p, b);
            if !self.ieee.reads.is_empty() {
                found.retain(|&start, section| {
                    !(start + 1..section.end).any(|i| {
                        self.ieee.reads.contains(&(b, i))
                            || p.blocks[b].insts[i].write(Reg::ModeIeee).is_some_and(|v| self.ieee.runtime.contains(&v))
                    })
                });
            }
            for (&start, sec) in &found {
                for i in start + 1..sec.end {
                    for &(_, w) in &p.blocks[b].insts[i].writes {
                        inside.insert(w, (b, start, sec.end));
                    }
                }
            }
            if !found.is_empty() {
                self.sections.insert(b, found);
            }
        }
        if inside.is_empty() {
            return;
        }
        for (b, block) in p.blocks.iter().enumerate() {
            for phi in &block.phis {
                self.section_out
                    .extend(phi.args.iter().filter(|a| inside.contains_key(a)));
            }
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, r) in &inst.reads {
                    if let Some(&(sb, start, end)) = inside.get(&r)
                        && !(sb == b && i > start && i < end)
                    {
                        self.section_out.insert(r);
                    }
                }
            }
        }
    }

    fn section_inst(&mut self, b: usize, i: usize, start: usize) {
        const UNKNOWN: Why = "a whole-wave section step the simulation does not follow";
        let inst = &self.x.p.blocks[b].insts[i];
        for &(_, w) in &inst.writes {
            let val = if self.section_out.contains(&w) {
                let shape = self.sections[&b][&start].shapes.get(&w).copied();
                let own = self.own_bits.totals.contains(&w);
                match shape.ok_or(UNKNOWN).and_then(|sh| self.shape(sh, own)) {
                    Ok(x) => Val::I32(x),
                    Err(why) => Val::Missing(why),
                }
            } else {
                Val::Missing(UNKNOWN)
            };
            self.vals.insert(w, val);
        }
    }

    fn shape(&mut self, shape: super::wave::Shape, own: bool) -> Result<V, Why> {
        use super::wave::{Op, Shape};
        let (op, src, mask, ident, prefix) = match shape {
            Shape::K(k) => return Ok(self.s.m.i32(k)),
            Shape::Value(v) => return self.i32_of(v),
            Shape::Active(op, src, mask, ident) => (op, src, mask, ident, None),
            Shape::ActiveF64(lo, hi, mask, high) => {
                return self.active_f64_sum(lo, hi, mask, high);
            }
            Shape::Masked(src, mask, ident) => {
                let c = self.cur;
                let &m = self
                    .x
                    .st
                    .masks
                    .get(&mask)
                    .ok_or("a wave reduction's untracked mask")?;
                let on = self.boolean(m, c)?;
                let x = self.i32_of(src)?;
                let id = self.s.m.i32(ident);
                return Ok(self.s.m.select(c, on, x, id));
            }
            Shape::Prefix(op, src, mask, ident, inclusive) => {
                (op, src, mask, ident, Some(inclusive))
            }
        };
        if self.mask_data == MaskData::None
            && (prefix.is_some()
                || !matches!(
                    op,
                    Op::MinU | Op::MaxU | Op::MinI | Op::MaxI | Op::MinF | Op::MaxF
                ))
        {
            return Err("a wave reduction in a mesh shader");
        }
        let c = self.cur;
        let &m = self
            .x
            .st
            .masks
            .get(&mask)
            .ok_or("a wave reduction's untracked mask")?;
        let on = self.boolean(m, c)?;
        let x = self.i32_of(src)?;
        let id = self.s.m.i32(ident);
        let x = self.s.m.select(c, on, x, id);
        self.s.flags |= flags::WAVE_OPS;
        if op == Op::AddH {
            return match prefix {
                Some(_) => Err("a wave prefix of an operation other than a sum"),
                None => self.half_sum(x),
            };
        }
        let float = matches!(op, Op::AddF | Op::MinF | Op::MaxF);
        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
        let arg = if float { self.as_float(x) } else { x };
        let ty = if float { f32t } else { i32t };
        let sfx = if float { "f32" } else { "i32" };
        let r = match (op, prefix) {
            (Op::AddU | Op::AddF, Some(inclusive)) => {
                let (k0, k1) = (self.s.m.i8(0), self.s.m.i8(1));
                let r = self.s.op(
                    c,
                    &format!("wavePrefixOp.{sfx}"),
                    Attr::NoUnwind,
                    ty,
                    121,
                    &[arg, k0, k1],
                );
                if inclusive {
                    self.s.m.bin(c, Bin::Add, r, arg)
                } else {
                    r
                }
            }
            (_, Some(_)) => return Err("a wave prefix of an operation other than a sum"),
            (Op::Or | Op::And | Op::Xor, None) => {
                let k = self.s.m.i8(match op {
                    Op::And => 0,
                    Op::Or => 1,
                    _ => 2,
                });
                self.s
                    .op(c, "waveActiveBit.i32", Attr::NoUnwind, i32t, 120, &[arg, k])
            }
            (_, None) => {
                let (code, unsigned) = match op {
                    Op::AddU => (0, 1),
                    Op::AddF => (0, 0),
                    Op::MinU => (2, 1),
                    Op::MaxU => (3, 1),
                    Op::MinI | Op::MinF => (2, 0),
                    _ => (3, 0),
                };
                let (k, u) = (self.s.m.i8(code), self.s.m.i8(unsigned));
                self.s.op(
                    c,
                    &format!("waveActiveOp.{sfx}"),
                    Attr::NoUnwind,
                    ty,
                    119,
                    &[arg, k, u],
                )
            }
        };
        let r = if self.local || self.exchange.as_ref().is_some_and(|e| e.1) {
            r
        } else if own && prefix.is_none() && op == Op::Or && !self.all_lanes(self.cur_ir) {
            r
        } else if self.exchange.is_some() {
            if !self.all_lanes(self.cur_ir) {
                need(self.cur_ir);
                return Err("a wave reduction where not every lane runs");
            }
            let bits = |l: &mut Self, v: V| if float { l.as_int(v) } else { v };
            let back = |l: &mut Self, v: V| if float { l.as_float(v) } else { v };
            match prefix {
                Some(_) => {
                    let (k0, ku) = (self.s.m.i8(0), self.s.m.i8(u8::from(!float)));
                    let total = self.s.op(c, &format!("waveActiveOp.{sfx}"), Attr::NoUnwind, ty, 119, &[arg, k0, ku]);
                    let tb = bits(self, total);
                    let c = self.cur;
                    let (lo, _) = self.exchange_halves(c, tb);
                    let lo = back(self, lo);
                    let cl = self.console_lane();
                    let k32 = self.s.m.i32(32);
                    let upper = self.s.m.cmp(c, pred::IUGE, cl, k32);
                    let zero = if float { self.s.m.f32(0) } else { self.s.m.i32(0) };
                    let add = self.s.m.select(c, upper, lo, zero);
                    self.s.m.bin(c, Bin::Add, r, add)
                }
                None => {
                    let rb = bits(self, r);
                    let c = self.cur;
                    let (lo, hi) = self.exchange_halves(c, rb);
                    let (lo, hi) = (back(self, lo), back(self, hi));
                    match op {
                        Op::AddU | Op::AddF => self.s.m.bin(c, Bin::Add, lo, hi),
                        Op::Or => self.s.m.bin(c, Bin::Or, lo, hi),
                        Op::And => self.s.m.bin(c, Bin::And, lo, hi),
                        Op::Xor => self.s.m.bin(c, Bin::Xor, lo, hi),
                        _ => {
                            let code = match op {
                                Op::MaxF => 35,
                                Op::MinF => 36,
                                Op::MinU => 40,
                                Op::MaxU => 39,
                                Op::MinI => 38,
                                _ => 37,
                            };
                            self.s.op(c, &format!("binary.{sfx}"), Attr::ReadNone, ty, code, &[lo, hi])
                        }
                    }
                }
            }
        } else {
            r
        };
        Ok(if float { self.as_int(r) } else { r })
    }

    fn active_f64_sum(
        &mut self,
        lo: Value,
        hi: Value,
        mask: Value,
        high: bool,
    ) -> Result<V, Why> {
        if self.mask_data == MaskData::None {
            return Err("a wave reduction in a mesh shader");
        }
        let c = self.cur;
        let &m = self
            .x
            .st
            .masks
            .get(&mask)
            .ok_or("a wave reduction's untracked mask")?;
        let on = self.boolean(m, c)?;
        let lo = self.i32_of(lo)?;
        let hi = self.i32_of(hi)?;
        let z = self.s.m.i32(0);
        let lo = self.s.m.select(c, on, lo, z);
        let hi = self.s.m.select(c, on, hi, z);
        self.s.flags |= flags::WAVE_OPS | flags::DOUBLES;
        let f64t = self.s.m.double();
        let i32t = self.s.t.i32;
        let split_ty = self
            .s
            .m
            .named_struct("dx.types.splitdouble", vec![i32t, i32t]);
        let arg = self
            .s
            .op(c, "makeDouble.f64", Attr::ReadNone, f64t, 101, &[lo, hi]);
        let (k0, k0b) = (self.s.m.i8(0), self.s.m.i8(0));
        let sum = self
            .s
            .op(c, "waveActiveOp.f64", Attr::NoUnwind, f64t, 119, &[arg, k0, k0b]);
        let split = self
            .s
            .op(c, "splitDouble.f64", Attr::ReadNone, split_ty, 102, &[sum]);
        let mut r_lo = self.s.m.extract(c, split, 0);
        let mut r_hi = self.s.m.extract(c, split, 1);
        if self.exchange.is_some() {
            if !self.all_lanes(self.cur_ir) {
                need(self.cur_ir);
                return Err("a wave reduction where not every lane runs");
            }
            let (lo0, lo1) = self.exchange_halves(self.cur, r_lo);
            let (hi0, hi1) = self.exchange_halves(self.cur, r_hi);
            let c = self.cur;
            let d0 = self
                .s
                .op(c, "makeDouble.f64", Attr::ReadNone, f64t, 101, &[lo0, hi0]);
            let d1 = self
                .s
                .op(c, "makeDouble.f64", Attr::ReadNone, f64t, 101, &[lo1, hi1]);
            let total = self.s.m.bin(c, Bin::Add, d0, d1);
            let split = self
                .s
                .op(c, "splitDouble.f64", Attr::ReadNone, split_ty, 102, &[total]);
            r_lo = self.s.m.extract(c, split, 0);
            r_hi = self.s.m.extract(c, split, 1);
        }
        Ok(if high { r_hi } else { r_lo })
    }

    fn add_halves(&mut self, a: V, b: V) -> V {
        let c = self.cur;
        let f32t = self.s.t.f32;
        let low = self.s.m.i32(0xFFFF);
        let wide = |l: &mut Self, x: V| {
            let h = l.s.m.bin(c, Bin::And, x, low);
            l.s.op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[h])
        };
        let (fa, fb) = (wide(self, a), wide(self, b));
        let f = self.s.m.bin(c, Bin::Add, fa, fb);
        self.f16_narrow(f)
    }

    fn half_sum(&mut self, x: V) -> Result<V, Why> {
        const WHERE: Why = "a wave sum of 16-bit floats where not every lane runs";
        let threads = self.s.threads.ok_or("a wave sum of 16-bit floats outside compute")?;
        if threads.iter().product::<u32>() % 64 != 0 {
            return Err("a wave sum of 16-bit floats in a wave that is not full");
        }
        if self.local {
            return Err("a wave sum of 16-bit floats in a half-wave");
        }
        let halves = match (&self.exchange, self.s.wave_size) {
            (Some((_, false, _)), _) => true,
            (None, Some(64)) if self.x.p.wave64 => false,
            _ => return Err("a wave sum of 16-bit floats on these waves"),
        };
        let every = if halves {
            self.all_lanes(self.cur_ir)
        } else {
            all_lane_blocks(self.x.st).is_some_and(|all| all.get(self.cur_ir).copied().unwrap_or(false))
        };
        let allow_partial = masked_matrix_sum_allowed(super::by_hash::current_hash(), host_amd());
        #[cfg(test)]
        let allow_partial = allow_partial || super::partial_wave_tests::SYNTHETIC.get();
        if !every && (halves || !allow_partial) {
            if halves { need(self.cur_ir); }
            return Err(WHERE);
        }
        let c = self.cur;
        let i32t = self.s.t.i32;
        let lane = self
            .s
            .op(c, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let (high, low, zero) = (
            self.s.m.i32(0xFFFF_0000),
            self.s.m.i32(0xFFFF),
            self.s.m.i32(0),
        );
        let here = (!every).then(|| {
            self.s.flags |= flags::WAVE_OPS;
            let four = self.s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
            let yes = self.s.m.bool(true);
            let r = self
                .s
                .op(c, "waveActiveBallot", Attr::NoUnwind, four, 116, &[yes]);
            (self.s.m.extract(c, r, 0), self.s.m.extract(c, r, 1))
        });
        let first_of = |l: &mut Self, v: V, base: V, n: u32| {
            let Some((lo, hi)) = here else {
                return l.read_lane(v, base);
            };
            let (k31, k32) = (l.s.m.i32(31), l.s.m.i32(32));
            let lower = l.s.m.cmp(c, pred::IULT, base, k32);
            let word = l.s.m.select(c, lower, lo, hi);
            let shift = l.s.m.bin(c, Bin::And, base, k31);
            let word = l.s.m.bin(c, Bin::LShr, word, shift);
            let run = l.s.m.i32(u32::MAX >> (32 - n));
            let word = l.s.m.bin(c, Bin::And, word, run);
            let any = l.s.m.cmp(c, pred::NE, word, zero);
            let nth =
                l.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[word]);
            let from = l.s.m.bin(c, Bin::Add, base, nth);
            let from = l.s.m.select(c, any, from, lane);
            let got = l.read_lane(v, from);
            l.s.m.select(c, any, got, zero)
        };
        let mut sum = x;
        for step in 0..if halves { 5 } else { 6 } {
            let bit = self.s.m.i32(1 << step);
            let mut partner = self.s.m.bin(c, Bin::Xor, lane, bit);
            if !every {
                let run = self.s.m.i32(!((1 << step) - 1));
                partner = self.s.m.bin(c, Bin::And, partner, run);
            }
            let theirs = first_of(self, sum, partner, 1 << step);
            sum = self.add_halves(sum, theirs);
        }
        let first = first_of(self, x, zero, 1);
        let first = self.s.m.bin(c, Bin::And, first, high);
        let sum = self.s.m.bin(c, Bin::And, sum, low);
        let mine = self.s.m.bin(c, Bin::Or, first, sum);
        if !halves {
            return Ok(mine);
        }
        let (lo, hi) = self.exchange_halves(c, mine);
        let c = self.cur;
        let total = self.add_halves(lo, hi);
        let total = self.s.m.bin(c, Bin::And, total, low);
        let first = self.s.m.bin(c, Bin::And, lo, high);
        Ok(self.s.m.bin(c, Bin::Or, first, total))
    }

    fn run(mut self) -> Result<Lowered, Stop> {
        #[cfg(test)]
        super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        let p = self.x.p;
        if !self.ieee.reads.is_empty()
            && (self.local || ieee_lane_branches(self.x.st).next().is_some()
                || p.blocks.iter().any(|block| {
                    matches!(block.exit, Exit::Jump(_))
                        && block.insts.last().is_some_and(|inst| inst.name() == "s_cbranch_execz")
                }))
        {
            return Err(unsupported(0, IEEE_WAVE));
        }
        self.halves_only = self.places_read_as_halves();
        let order = crate::ir::reverse_postorder(&p.blocks);
        for (n, &b) in order.iter().enumerate() {
            self.rpo[b] = n;
        }
        for (n, &b) in order.iter().enumerate() {
            self.block[b] = Some(if n == 0 {
                self.s.entry
            } else {
                self.s.m.new_block()
            });
        }
        let mut counted = None;
        for &b in &order {
            let back = |q: usize| self.block[q].is_some() && self.rpo[b] <= self.rpo[q];
            let header = p.blocks[b].preds.iter().any(|&q| back(q))
                && counted.get_or_insert_with(|| super::counted::Counted::new(p)).passes(b, back).is_none();
            if header {
                let blk = self.block[b].expect("reachable");
                let phi = self.s.m.phi(blk, self.s.t.i32);
                self.counters.insert(b, (phi, Vec::new()));
            }
        }
        if !self.left.is_empty() {
            for (k, site) in self.left.iter().enumerate() {
                for b in (0..p.blocks.len()).filter(|&b| site.region[b]) {
                    let later = |o: usize| self.rpo[self.left[o].block] < self.rpo[site.block];
                    if self.rpo[site.block] != usize::MAX && self.inner[b].is_none_or(later) {
                        self.inner[b] = Some(k);
                    }
                }
            }
            self.ways = crate::ir::ways(p);
        }
        self.cur = self.s.entry;
        self.find_sections();
        self.inputs()?;
        if self.s.pixel && QUAD_MASK.get() {
            let position = self.s.inputs.iter().position(|e| e.kind == 3).expect("declared in `Lower::new`");
            let mask = self.host_word(RootType::Other(super::shader::USER_QUAD_MASK), 0, 0);
            let entry = self.s.entry;
            self.s.kill_by_quad_mask(entry, position, mask);
        }
        if let Some(mesh) = self.s.mesh {
            self.mesh_prologue(mesh).map_err(|w| unsupported(0, w))?;
            self.block[order[0]] = Some(self.cur);
        }
        for &b in &order {
            self.cur = self.block[b].expect("reachable");
            self.cur_ir = b;
            let preds: Vec<usize> = p.blocks[b]
                .preds
                .iter()
                .copied()
                .filter(|&q| self.block[q].is_some())
                .collect();
            self.exported[b] = !preds.is_empty() && preds.iter().all(|&q| self.exported_out(q));
            for (i, phi) in p.blocks[b].phis.iter().enumerate() {
                let val = match phi.reg {
                    Reg::S(c) if c == EXEC || c == EXEC + 1 => Val::Missing("a lane mask"),
                    _ if self.bad.contains_key(&phi.value) => Val::Missing(self.bad[&phi.value]),
                    Reg::ModeIeee if !self.ieee.runtime.contains(&phi.value) => continue,
                    Reg::Scc => {
                        let v = self.s.m.phi(self.cur, self.s.t.i1);
                        self.data_phis.push((v, b, i));
                        Val::Bit(v)
                    }
                    _ => {
                        let v = self.s.m.phi(self.cur, self.s.t.i32);
                        self.data_phis.push((v, b, i));
                        Val::I32(v)
                    }
                };
                if self.made_of.makes.contains(&phi.value) {
                    let m = self.s.m.phi(self.cur, self.s.t.i32);
                    self.made_phis.push((m, b, i));
                    self.made.insert(phi.value, m);
                }
                self.vals.insert(phi.value, val);
                if self.scalars.needed.contains(&phi.value) && !self.bad.contains_key(&phi.value) {
                    let v = self.s.m.phi(self.cur, self.s.t.i32);
                    self.free_phis.push((v, b, i));
                    self.free.insert(phi.value, v);
                }
            }
            if self.lds_meet.as_ref().is_some_and(|(_, meet)| meet[b].start) {
                let left = self.lds_left.start.get(b).copied().unwrap_or(false);
                self.lds_counts[usize::from(left)] += 1;
                if !left {
                    self.lds_meeting();
                }
            }
            let mut i = 0;
            self.float_mode = self.float_modes[b];
            while i < p.blocks[b].insts.len() {
                self.inst(b, i)?;
                self.float_mode = self.float_mode.after(&p.blocks[b].insts[i]);
                if let Some(end) = self.sections.get(&b).and_then(|s| s.get(&i)).map(|s| s.end) {
                    self.close_span();
                    for j in i + 1..end {
                        self.section_inst(b, j, i);
                        self.float_mode = self.float_mode.after(&p.blocks[b].insts[j]);
                    }
                    i = end;
                    continue;
                }
                i += 1;
            }
            self.close_span();
            if self.mesh_plan.is_some_and(|plan| plan.block == b) {
                self.mesh_counts_at().map_err(|w| unsupported(0, w))?;
            }
            self.mask_ok = self.mask_data == MaskData::Console;
            if self.lds_meet.as_ref().is_some_and(|(_, meet)| meet[b].exit) {
                let left = self.lds_left.exit.get(b).copied().unwrap_or(false);
                self.lds_counts[usize::from(left)] += 1;
                if !left {
                    self.lds_meeting();
                }
            }
            self.tail[b] = Some(self.cur);
            self.exit(b)?;
        }
        if self.split_join_needed.get() {
            return Err(unsupported(0, LANE_MASK));
        }
        self.fill_phis()?;
        self.settle_left()?;
        if !(self.pending_masks.is_empty()
            && self.made_phis.is_empty()
            && self.data_phis.is_empty()
            && self.free_phis.is_empty()
            && self.pending_slot_words.is_empty()
            && self.pending_descriptor_phis.is_empty())
        {
            return Err(unsupported(0, "a join made after the joins were filled"));
        }
        self.raw.verify()?;
        if LANE_PAIRS.get() {
            self.s.pair_lanes(MEETING_MODE).map_err(|w| unsupported(0, w))?;
        }
        if self.halves.is_some()
            && !self.meets.is_empty()
            && let Some(loops) = own_loop_blocks(self.x.st)
            && self.meets.iter().any(|&b| loops.get(b) == Some(&true))
        {
            LOOP_BARRIERS.set(true);
        }
        if !self.class_products.is_empty() {
            let products = std::mem::take(&mut self.class_products);
            if class_sign_on() {
                self.s.m.relax_class_products_by_sign(&products, &self.class_inputs, &self.class_tolerant);
            } else {
                self.s.m.relax_class_products(&products, &self.class_inputs, class_vars_on());
            }
        }
        let user_data = self.user_reads.values().map(|u| UserData { index: promote::dense(u.index), ..*u }).collect();
        self.s.samplers = self.samplers.len() as u32;
        let root_cbvs = self.s.root_cbvs.iter().map(|r| r.0).collect();
        let root_srvs = self.s.root_srvs.iter().map(|r| r.0).collect();
        let root_uavs = self.s.root_uavs.iter().map(|r| r.0).collect();
        let cmp_samplers = self.s.cmp_samplers;
        let wave_size = self.s.wave_size;
        #[cfg(all(test, windows))]
        let typed_buffer_accesses = self.s.m.typed_buffer_accesses()
            .map(|(name, props, mask)| (name.to_owned(), props, mask))
            .collect();
        #[cfg(test)]
        let user_rows = self.user_data.map_or_else(Vec::new, |h| self.s.m.cbuffer_rows(h));
        #[cfg(test)]
        let mesh_maxima = self.s.mesh.map(|m| (m.max_vertices, m.max_primitives));
        let dxil = {
            let _zone = leila_tracy::zone!("shader: write DXIL");
            self.s.finish()
        };
        Ok(Lowered {
            #[cfg(all(test, windows))]
            typed_buffer_accesses,
            #[cfg(test)]
            user_rows,
            #[cfg(test)]
            slot_word_composites_emitted: self.slot_word_composites_emitted,
            #[cfg(test)]
            slot_word_loads_emitted: self.slot_word_loads_emitted,
            #[cfg(test)]
            mesh_maxima,
            wave_size,
            cmp_samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
            half_views: std::mem::take(&mut self.half_views).into_iter().collect(),
            half_accesses: self.half_accesses,
            lds_meetings: self.lds_counts,
            #[cfg(test)]
            lds_fences: self.lds_fences,
            constant_reads: self.constant_reads.iter().map(|(&(slot, dword), &(end, computed))| (slot, dword, end, computed)).collect(),
            slot_views: std::mem::take(&mut self.slot_entries).into_iter().collect(),
            dxil,
            user_data,
            samplers: self.samplers,
        })
    }

    fn exported_out(&self, b: usize) -> bool {
        self.exported[b] || self.has_done_export(b)
    }

    fn has_done_export(&self, b: usize) -> bool {
        (0..self.x.p.blocks[b].insts.len())
            .any(|i| self.exports.get(&(b, i)).is_some_and(|e| e.done))
    }

    fn inputs(&mut self) -> Result<(), Stop> {
        let io_inputs: HashMap<Value, Input> = self.x.io.inputs.iter().copied().collect();
        for &(reg, v) in &self.x.p.inputs {
            let val = match reg {
                Reg::S(_) if self.params.contains_key(&v) => continue,
                Reg::V(_) if matches!(io_inputs.get(&v), Some(Input::Barycentric { .. })) => {
                    continue;
                }
                Reg::S(n) => match io_inputs.get(&v) {
                    Some(&input) => self.input(input),
                    None if n <= 105 && self.x.io.initialized_sgprs.is_some_and(|k| n >= k) => {
                        Val::I32(self.s.m.i32(0))
                    }
                    None if n >= crate::ir::PARKED => Val::I32(self.s.m.i32(0)),
                    None => Val::Missing("a hardware SGPR input"),
                },
                Reg::Scc => Val::Missing("SCC on entry"),
                Reg::V(_) => match io_inputs.get(&v) {
                    Some(&input) => self.input(input),
                    None => Val::I32(self.s.m.i32(0)),
                },
                Reg::ModeIeee => Val::Missing("initial HW_REG_MODE.IEEE"),
            };
            self.vals.insert(v, val);
        }
        Ok(())
    }

    fn input(&mut self, input: Input) -> Val {
        let (kind, col) = match input {
            Input::VertexId => (1, 0),
            Input::InstanceId => (2, 0),
            Input::Position(c) => (3, c),
            Input::Attribute { row, channel } => {
                return match self.find_input(row, channel) {
                    Some((id, col)) => self.load_input(id, col),
                    None => Val::Missing("a vertex input the signature lacks"),
                };
            }
            Input::Barycentric { kind, index } => return self.barycentric(kind, index),
            Input::PrimitiveId => return Val::Missing("the primitive id"),
            Input::FrontFace => (13, 0),
            Input::ThreadIdInGroup(c) => return self.thread_id(c),
            Input::GroupId(c) => {
                let id = self.compute_id("groupId.i32", 94, c);
                if !self.one_dimensional() {
                    return id;
                }
                let Val::I32(id) = id else { unreachable!() };
                let base = self.host_word(RootType::Other(super::shader::USER_GROUP_BASE), 0, 0);
                return Val::I32(self.s.m.bin(self.s.entry, Bin::Add, id, base));
            }
            Input::GroupInfo => return Val::Missing("the thread-group info SGPR"),
            Input::MeshGroup => {
                let Val::I32(g) = self.compute_id("groupId.i32", 94, 0) else {
                    unreachable!()
                };
                let n = self.s.m.i32(self.x.mesh_stride);
                return Val::I32(self.s.m.bin(self.s.entry, Bin::Mul, g, n));
            }
            Input::MergedWaveInfo => {
                let f = self.mesh_thread();
                let shift = self.s.m.i32(self.wave().trailing_zeros());
                let w = self.s.m.bin(self.s.entry, Bin::LShr, f, shift);
                let k24 = self.s.m.i32(24);
                return Val::I32(self.s.m.bin(self.s.entry, Bin::Shl, w, k24));
            }
            _ => return Val::Missing("a pixel system input"),
        };
        let free = self
            .s
            .inputs
            .iter()
            .filter_map(|e| e.row)
            .map(|r| r + 1)
            .max()
            .unwrap_or(0);
        let id = match self.s.inputs.iter().position(|e| e.kind == kind) {
            Some(id) => {
                if kind != 3 {
                    self.s.inputs[id].row.get_or_insert(free);
                }
                id
            }
            None if kind >= 3 => return Val::Missing("a pixel system input the signature lacks"),
            None => {
                let row = self
                    .s
                    .inputs
                    .iter()
                    .filter_map(|e| e.row)
                    .map(|r| r + 1)
                    .max()
                    .unwrap_or(0);
                self.s.inputs.push(SigElement {
                    name: ["", "SV_VertexID", "SV_InstanceID"][kind as usize].into(),
                    index: 0,
                    kind,
                    comp: 5,
                    interp: 0,
                    row: Some(row),
                    col: 0,
                    cols: 1,
                    usage: 0,
                    half: false,
                });
                self.s.inputs.len() - 1
            }
        };
        self.load_input(id, col)
    }

    fn one_dimensional(&self) -> bool {
        const MOST: u32 = 20;
        let reads = |c| self.x.io.inputs.iter().any(|i| i.1 == Input::GroupId(c));
        let words = self.x.native.layout.iter().map(|e| u32::from(e.user_data) + e.sgprs).max().unwrap_or(0);
        matches!(self.x.native.io, StageIo::Cs(_)) && reads(0) && !reads(1) && !reads(2) && words <= MOST && !crate::spill::is_spilled(self.x.native)
    }

    fn compute_id(&mut self, name: &str, opcode: u32, c: u8) -> Val {
        let (entry, c) = (self.s.entry, self.s.m.i32(u32::from(c)));
        Val::I32(
            self.s
                .op(entry, name, Attr::ReadNone, self.s.t.i32, opcode, &[c]),
        )
    }

    fn find_input(&self, row: u8, channel: u8) -> Option<(usize, u8)> {
        self.s.inputs.iter().enumerate().find_map(|(id, e)| {
            let r = e.row?;
            (r == u32::from(row) && channel >= e.col && channel < e.col + e.cols)
                .then(|| (id, channel - e.col))
        })
    }

    fn load_input(&mut self, id: usize, col: u8) -> Val {
        if self.s.inputs[id].half {
            return Val::Missing("a 16-bit input");
        }
        self.load_any_input(id, col)
    }

    fn load_any_input(&mut self, id: usize, col: u8) -> Val {
        let e = &mut self.s.inputs[id];
        e.usage |= 1 << col;
        let (int, bit) = (e.comp != 9, e.comp == 1);
        let ty = if bit {
            self.s.t.i1
        } else if int {
            self.s.t.i32
        } else {
            self.s.t.f32
        };
        let suffix = if bit {
            ".i1"
        } else if int {
            ".i32"
        } else {
            ".f32"
        };
        let entry = self.s.entry;
        let args = [
            self.s.m.i32(id as u32),
            self.s.m.i32(0),
            self.s.m.i8(col),
            self.s.m.undef(self.s.t.i32),
        ];
        let v = self.s.op(
            entry,
            &format!("loadInput{suffix}"),
            Attr::ReadNone,
            ty,
            4,
            &args,
        );
        if bit {
            let z = self.s.m.cast(entry, Cast::ZExt, v, self.s.t.i32);
            Val::I32(z)
        } else if int {
            Val::I32(v)
        } else {
            Val::I32(self.s.m.cast(entry, Cast::Bitcast, v, self.s.t.i32))
        }
    }

    fn get(&mut self, v: Value) -> Result<Val, Why> {
        if self.phi_at.contains_key(&v) {
            self.read_phis.insert(v);
        }
        if self.free_on
            && let Some(&f) = self.free.get(&v)
        {
            return Ok(Val::I32(f));
        }
        let is_mask = self.x.st.masks.contains_key(&v) || self.x.st.highs.contains_key(&v);
        match self.vals.get(&v) {
            Some(&Val::Missing(_)) | None if self.mask_ok && is_mask => {
                return self.mask_dword(v).map(Val::I32);
            }
            Some(&Val::Missing(w)) => return Err(w),
            Some(&val) => return Ok(val),
            None => {}
        }
        if let Some(&(param, dword)) = self.params.get(&v) {
            let val = self.user(param, dword);
            self.vals.insert(v, val);
            return Ok(val);
        }
        if let Some(loaded) = self.lazy_barycentric(v) {
            loaded?;
            return Ok(self.vals[&v]);
        }
        Err("a value defined after its use")
    }

    fn lazy_barycentric(&mut self, v: Value) -> Option<Result<(), Why>> {
        let (kind, index) = self.x.io.inputs.iter().find_map(|&(w, i)| match i {
            Input::Barycentric { kind, index } if w == v => Some((kind, index)),
            _ => None,
        })?;
        let val = self.barycentric(kind, index);
        self.vals.insert(v, val);
        Some(match val {
            Val::Missing(w) => Err(w),
            _ => Ok(()),
        })
    }

    fn barycentric(&mut self, kind: Barycentric, index: u8) -> Val {
        if !host_barycentrics() && index <= 1 {
            return Val::I32(self.s.m.i32((1f32 / 3f32).to_bits()));
        }
        let Some(mode) = interp_mode(kind) else {
            return Val::Missing("pull-model barycentrics");
        };
        if index > 1 {
            return Val::Missing("pull-model barycentrics");
        }
        let bary = |e: &SigElement| e.kind == 28;
        let id = match self
            .s
            .inputs
            .iter()
            .position(|e| bary(e) && (e.interp == mode || e.usage == 0))
        {
            Some(id) => id,
            None => {
                let index = self.s.inputs.iter().filter(|e| bary(e)).count() as u32;
                if index >= 2 {
                    return Val::Missing("barycentrics of a third interpolation mode");
                }
                self.s.inputs.push(SigElement {
                    name: "SV_Barycentrics".into(),
                    index,
                    kind: 28,
                    comp: 9,
                    interp: mode,
                    row: None,
                    col: 0,
                    cols: 3,
                    usage: 0,
                    half: false,
                });
                self.s.inputs.len() - 1
            }
        };
        let e = &mut self.s.inputs[id];
        if e.col != 0 || e.cols < 3 {
            return Val::Missing("a console barycentrics element without i and j");
        }
        e.row = None;
        e.interp = mode;
        self.s.flags |= flags::BARYCENTRICS;
        self.load_any_input(id, index + 1)
    }

    fn i32_of(&mut self, v: Value) -> Result<V, Why> {
        match self.get(v)? {
            Val::I32(x) => Ok(x),
            Val::Bit(x) => Ok(self.s.m.cast(self.cur, Cast::ZExt, x, self.s.t.i32)),
            Val::Missing(w) => Err(w),
        }
    }

    fn user(&mut self, param: usize, dword: u32) -> Val {
        let rp = self.x.native.layout[param];
        match rp.root {
            RootType::ResourceHeap | RootType::SamplerHeap => return Val::I32(self.s.m.i32(0)),
            RootType::Constants | RootType::Table => {}
            _ => return Val::Missing("a root descriptor"),
        }
        let index = u32::from(rp.user_data) + dword - self.user_first();
        self.user_reads.insert(
            index,
            UserData {
                index,
                slot: rp.slot,
                root: rp.root,
                dword,
            },
        );
        Val::I32(self.user_at(index))
    }

    fn user_first(&self) -> u32 {
        if crate::spill::is_spilled(self.x.native) {
            16
        } else {
            0
        }
    }

    fn host_word(&mut self, root: RootType, slot: u8, dword: u32) -> V {
        let known = self
            .user_reads
            .values()
            .find(|u| u.root == root && u.slot == slot && u.dword == dword)
            .map(|u| u.index);
        let index = match known {
            Some(index) => index,
            None => {
                let first = self.user_first();
                let layout = &self.x.native.layout;
                let mut index = layout
                    .iter()
                    .map(|e| u32::from(e.user_data) + e.sgprs)
                    .max()
                    .unwrap_or(0)
                    .saturating_sub(first);
                while self.user_reads.contains_key(&index) {
                    index += 1;
                }
                self.user_reads.insert(
                    index,
                    UserData {
                        index,
                        slot,
                        root,
                        dword,
                    },
                );
                index
            }
        };
        self.user_at(index)
    }

    fn sized_table(&mut self, reg: u8) {
        if promote::direct_wide_enabled() && !self.s.m.sized_tables.contains(&reg) {
            self.s.m.sized_tables.push(reg);
        }
    }

    fn user_at(&mut self, index: u32) -> V {
        let index = promote::dense(index);
        self.s.user_data = self.s.user_data.max(index + 1);
        let h = match self.user_data {
            Some(h) => h,
            None => {
                let h = self.s.user_data_handle();
                self.user_data = Some(h);
                h
            }
        };
        let entry = self.s.entry;
        let row = self.s.m.i32(index / 4);
        let row = if self.user_zero_loading || !user_zero_wanted(self.x.native.stage) {
            row
        } else {
            let zero = match self.user_zero {
                Some(z) => z,
                None => {
                    self.user_zero_loading = true;
                    let z = self.host_word(RootType::Other(super::shader::USER_ZERO), 0, 0);
                    self.user_zero_loading = false;
                    self.user_zero = Some(z);
                    if self.x.native.stage == HwStage::Ms
                        && super::shader_opt() & super::bitcode::opt::MESH_ROWS != 0
                        || self.pixel_table()
                    {
                        self.s.m.mesh_row_bias = Some(z);
                    }
                    z
                }
            };
            self.s.m.bin(entry, Bin::Add, row, zero)
        };
        let r = self.s.op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            self.s.t.cbuf_ret,
            59,
            &[h, row],
        );
        self.s.m.extract(entry, r, index % 4)
    }

    fn computed_with(&self, v: Value, depth: u32) -> bool {
        computed_with_readers(self.x.p, self.readers, v, depth)
    }

    fn view_address(&mut self, site: Site) -> Option<(V, V)> {
        use super::shader::USER_VIEW_ADDRESS;
        let a = self.scalar.get(&site).copied()?;
        let rp = *self.x.native.layout.get(a.param)?;
        if rp.root != RootType::Table || a.dynamic.is_some() || a.offset % 32 != 0 {
            return None;
        }
        let dword = a.offset / 4;
        let used = self
            .x
            .native
            .used
            .iter()
            .filter(|u| {
                u.root == RootType::Table
                    && u.user_data == rp.user_data
                    && u.table_offset_dwords <= dword
            })
            .max_by_key(|u| u.table_offset_dwords)?;
        if used.dwords != 4 || !matches!(used.kind, ResourceType::Srv | ResourceType::Uav) {
            return None;
        }
        let lo = self.host_word(RootType::Other(USER_VIEW_ADDRESS), rp.slot, dword);
        let hi = self.host_word(RootType::Other(USER_VIEW_ADDRESS + 1), rp.slot, dword);
        Some((lo, hi))
    }

    fn counted_view(&self, site: Site, count: u32) -> Option<&'a UsedResource> {
        if !super::by_hash::current_lowering().counted || count != 4 {
            return None;
        }
        let a = self.scalar.get(&site)?;
        if a.dynamic.is_some() || a.offset % 4 != 0 {
            return None;
        }
        let src = Source::Loaded {
            load: site,
            first: 0,
        };
        self.used_kind(&src).filter(|u| {
            u.kind == ResourceType::Srv
                && u.dwords == 4
                && u.stride > 0
                && u.table_offset_dwords == a.offset / 4
        })
    }

    fn address_plus(&mut self, lo: V, hi: V, off: i32) -> (V, V) {
        if off == 0 {
            return (lo, hi);
        }
        let c = self.cur;
        let i32t = self.s.t.i32;
        let k = self.s.m.i32(off as u32);
        let sum = self.s.m.bin(c, Bin::Add, lo, k);
        let wrapped = self
            .s
            .m
            .cmp(c, if off > 0 { pred::IULT } else { pred::IUGT }, sum, lo);
        let one = self.s.m.cast(c, Cast::ZExt, wrapped, i32t);
        let hi = self.s.m.bin(c, if off > 0 { Bin::Add } else { Bin::Sub }, hi, one);
        (sum, hi)
    }

    const MEMORY_PAGE_BYTES: u32 = 1 << 16;

    fn memory(&mut self, lo: V, hi: V, guard: Option<V>) -> (V, V) {
        use super::shader::{MEMORY_FAULTS, MEMORY_PAGES, SLOT_FAULTS, SLOT_MEMORY, USER_MEMORY_BASE};
        let c = self.cur;
        let (i32t, res) = (self.s.t.i32, self.s.t.res_ret);
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let (k16, k8) = (k(self, 16), k(self, 0xFF));
        let low = self.s.m.bin(c, Bin::LShr, lo, k16);
        let high = self.s.m.bin(c, Bin::And, hi, k8);
        let high = self.s.m.bin(c, Bin::Shl, high, k16);
        let page = self.s.m.bin(c, Bin::Or, low, high);
        let last = k(self, MEMORY_PAGES - 1);
        let page = self
            .s
            .op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[page, last]);
        let k3 = k(self, 3);
        let at = self.s.m.bin(c, Bin::Shl, page, k3);
        let directory = self.s.root_srv_handle(SLOT_MEMORY);
        let (iu, both, align) = (self.s.m.undef(i32t), self.s.m.i8(3), k(self, 4));
        let entry = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res,
            139,
            &[directory, at, iu, both, align],
        );
        let (copy, start) = (self.s.m.extract(c, entry, 0), self.s.m.extract(c, entry, 1));
        let (copy, start) = (self.as_int(copy), self.as_int(start));
        let zero = k(self, 0);
        let mut missing = self.s.m.cmp(c, pred::EQ, copy, zero);
        if let Some(g) = guard {
            missing = self.s.m.bin(c, Bin::And, missing, g);
        }
        let faults = self.s.root_uav_handle(SLOT_FAULTS);
        let void = self.s.t.void;
        let mask = self.s.m.i8(1);
        let at = self.begin_guarded(Some(missing));
        let fc = self.cur;
        let places = k(self, MEMORY_FAULTS - 1);
        let place = self.s.m.bin(fc, Bin::URem, page, places);
        let one = k(self, 1);
        let place = self.s.m.bin(fc, Bin::Add, place, one);
        let k2 = k(self, 2);
        let place = self.s.m.bin(fc, Bin::Shl, place, k2);
        self.s.op(
            fc,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[faults, place, iu, page, iu, iu, iu, mask, align],
        );
        self.end_guarded(at, &[]);
        let c = self.cur;
        let base = self.host_word(RootType::Other(USER_MEMORY_BASE), 0, 0);
        let slot = self.s.m.bin(c, Bin::Add, base, copy);
        let h = self.s.heap_handle(c, slot, false, true, (11 | 0x1000, 0));
        let k64k = k(self, Self::MEMORY_PAGE_BYTES - 1);
        let within = self.s.m.bin(c, Bin::And, lo, k64k);
        let byte = self.s.m.bin(c, Bin::Add, start, within);
        (h, byte)
    }

    fn memory_group(
        &mut self,
        lo: V,
        hi: V,
        guard: Option<V>,
        count: u8,
        mut access: impl FnMut(&mut Self, V, V, std::ops::Range<u8>) -> Vec<V>,
    ) -> Vec<V> {
        let (handle, byte) = self.memory(lo, hi, guard);
        if count == 1 {
            return access(self, handle, byte, 0..count);
        }

        let c = self.cur;
        let page_mask = self.s.m.i32(Self::MEMORY_PAGE_BYTES - 1);
        let within = self.s.m.bin(c, Bin::And, lo, page_mask);
        let fast = self.s.m.new_block();
        let split = self.s.m.new_block();
        let join = self.s.m.new_block();
        let last_start = self.s.m.i32(Self::MEMORY_PAGE_BYTES - 4 * u32::from(count));
        let fits = self.s.m.cmp(c, pred::IULE, within, last_start);
        self.s.m.terminate(c, Term::CondBr(fits, fast, split));

        self.cur = fast;
        let words = access(self, handle, byte, 0..count);
        let mut paths = vec![(self.cur, words)];
        self.s.m.terminate(self.cur, Term::Br(join));

        self.cur = split;
        let (last_lo, next_hi) = self.address_plus(lo, hi, 4 * i32::from(count - 1));
        let page_start = self.s.m.i32(!(Self::MEMORY_PAGE_BYTES - 1));
        let next_lo = self.s.m.bin(self.cur, Bin::And, last_lo, page_start);
        let (next_handle, next_byte) = self.memory(next_lo, next_hi, guard);

        for first in (1..count).rev() {
            let next_case = if first > 1 {
                let c = self.cur;
                let last_start = self.s.m.i32(Self::MEMORY_PAGE_BYTES - 4 * u32::from(first));
                let fits = self.s.m.cmp(c, pred::IULE, within, last_start);
                let here = self.s.m.new_block();
                let next_case = self.s.m.new_block();
                self.s.m.terminate(c, Term::CondBr(fits, here, next_case));
                self.cur = here;
                Some(next_case)
            } else {
                None
            };
            let mut words = access(self, handle, byte, 0..first);
            words.extend(access(self, next_handle, next_byte, first..count));
            paths.push((self.cur, words));
            self.s.m.terminate(self.cur, Term::Br(join));
            if let Some(next_case) = next_case {
                self.cur = next_case;
            }
        }

        self.cur = join;
        (0..paths[0].1.len())
            .map(|k| {
                let result = self.s.m.phi(join, self.s.t.i32);
                self.s.m.set_phi(
                    result,
                    paths.iter().map(|(block, words)| (words[k], *block)).collect(),
                );
                result
            })
            .collect()
    }

    fn memory_load(&mut self, lo: V, hi: V, guard: Option<V>, count: u8) -> Vec<V> {
        let iu = self.s.m.undef(self.s.t.i32);
        let align = self.s.m.i32(4);
        self.memory_group(lo, hi, guard, count, |l, handle, byte, words| {
            let count = words.end - words.start;
            let mask = l.s.m.i8((1u8 << count) - 1);
            let c = l.cur;
            let r = l.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                l.s.t.res_ret,
                139,
                &[handle, byte, iu, mask, align],
            );
            (0..count)
                .map(|k| {
                    let x = l.s.m.extract(c, r, u32::from(k));
                    l.as_int(x)
                })
                .collect()
        })
    }

    fn memory_flat(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Flat {
            dst,
            addr,
            data,
            saddr,
            offset,
            lds,
            cache,
        } = &inst.fields
        else {
            unreachable!()
        };
        if *lds || !matches!(saddr, None | Some(Operand::Scalar { code: NULL, .. })) {
            return Err("a global address with a scalar base");
        }
        let Some(Operand::Vector { reg: areg, .. }) = *addr else {
            return Err("a global address not in VGPRs");
        };
        let word = |l: &mut Self, k: u8| -> Result<V, Why> {
            let v = inst.read(Reg::V(areg + k)).ok_or("a global address")?;
            l.i32_of(v)
        };
        let (lo, hi) = (word(self, 0)?, word(self, 1)?);
        let (lo, hi) = self.address_plus(lo, hi, i32::from(*offset));
        let guard = self.guard(b, i)?;
        let (i32t, res, void) = (self.s.t.i32, self.s.t.res_ret, self.s.t.void);
        let iu = self.s.m.undef(i32t);
        let align = self.s.m.i32(4);
        let name = inst.name();
        let count = |rest: &str| match rest {
            "dword" => Ok(1u8),
            "dwordx2" => Ok(2),
            "dwordx3" => Ok(3),
            "dwordx4" => Ok(4),
            _ => Err(name),
        };
        if let Some(rest) = name.strip_prefix("global_load_") {
            let n = count(rest)?;
            let Some(Operand::Vector { reg, .. }) = *dst else {
                return Err("a global load result");
            };
            let words = self.memory_load(lo, hi, guard, n);
            for (k, x) in (0..n).zip(words) {
                self.write(inst, Reg::V(reg + k), x, guard);
            }
            return Ok(());
        }
        if let Some(rest) = name.strip_prefix("global_store_") {
            let n = count(rest)?;
            let d = data.as_ref().ok_or("global store data")?;
            let vals = self.vgprs(inst, d, n)?;
            let at = self.begin_guarded(guard);
            self.memory_group(lo, hi, None, n, |l, handle, byte, words| {
                let mask = l.s.m.i8((1u8 << (words.end - words.start)) - 1);
                let mut args = vec![handle, byte, iu];
                args.extend(&vals[usize::from(words.start)..usize::from(words.end)]);
                args.resize(3 + 4, iu);
                args.extend([mask, align]);
                l.s.op(l.cur, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
                Vec::new()
            });
            self.end_guarded(at, &[]);
            return Ok(());
        }
        let Some(op) = name.strip_prefix("global_atomic_") else {
            return Err(name);
        };
        let d = data.as_ref().ok_or("global atomic data")?;
        let v = self.vgprs(inst, d, 1)?[0];
        let back = match (*dst, cache.glc) {
            (Some(Operand::Vector { reg, .. }), true) => Some(reg),
            _ => None,
        };
        let old = match back.and_then(|reg| inst.read(Reg::V(reg))) {
            Some(x) => self.i32_of(x)?,
            None => self.s.m.i32(0),
        };
        let (h, byte) = self.memory(lo, hi, guard);
        let c = self.cur;
        let simple = match op {
            "add" => Some((0, v)),
            "sub" => {
                let zero = self.s.m.i32(0);
                Some((0, self.s.m.bin(c, Bin::Sub, zero, v)))
            }
            "and" => Some((1, v)),
            "or" => Some((2, v)),
            "xor" => Some((3, v)),
            "smin" => Some((4, v)),
            "smax" => Some((5, v)),
            "umin" => Some((6, v)),
            "umax" => Some((7, v)),
            "swap" => Some((8, v)),
            "fmin" | "fmax" => None,
            _ => return Err(name),
        };
        let at = self.begin_guarded(guard);
        let was = match simple {
            Some((code, x)) => {
                let code = self.s.m.i32(code);
                self.s.op(
                    self.cur,
                    "atomicBinOp.i32",
                    Attr::NoUnwind,
                    i32t,
                    78,
                    &[h, code, byte, iu, iu, x],
                )
            }
            None => {
                let head = self.cur;
                let mask = self.s.m.i8(1);
                let first = self.s.op(
                    head,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    res,
                    139,
                    &[h, byte, iu, mask, align],
                );
                let first = self.s.m.extract(head, first, 0);
                let first = self.as_int(first);
                let (pass, done) = (self.s.m.new_block(), self.s.m.new_block());
                self.s.m.terminate(head, Term::Br(pass));
                self.cur = pass;
                let seen = self.s.m.phi(pass, i32t);
                let n = self.s.m.phi(pass, i32t);
                let (f32t, fv) = (self.s.t.f32, self.as_float(v));
                let fseen = self.as_float(seen);
                let pick = if op == "fmin" { 36 } else { 35 };
                let wanted = self
                    .s
                    .op(pass, "binary.f32", Attr::ReadNone, f32t, pick, &[fseen, fv]);
                let wanted = self.as_int(wanted);
                let found = self.s.op(
                    pass,
                    "atomicCompareExchange.i32",
                    Attr::NoUnwind,
                    i32t,
                    79,
                    &[h, byte, iu, iu, seen, wanted],
                );
                let one = self.s.m.i32(1);
                let n1 = self.s.m.bin(pass, Bin::Add, n, one);
                let lost = self.s.m.cmp(pass, pred::NE, found, seen);
                let limit = self.s.m.i32(1 << 16);
                let more = self.s.m.cmp(pass, pred::IULT, n1, limit);
                let again = self.s.m.bin(pass, Bin::And, lost, more);
                self.s.m.terminate(pass, Term::CondBr(again, pass, done));
                let zero = self.s.m.i32(0);
                self.s.m.set_phi(seen, vec![(first, head), (found, pass)]);
                self.s.m.set_phi(n, vec![(zero, head), (n1, pass)]);
                self.cur = done;
                found
            }
        };
        let was = self.end_guarded(at, &[(was, old)])[0];
        if let Some(reg) = back {
            self.write(inst, Reg::V(reg), was, None);
        }
        Ok(())
    }

    fn memory_smem(&mut self, inst: &Inst) -> Result<(), Why> {
        let Fields::Smem {
            data: Some(Operand::Scalar { code, .. }),
            base: Operand::Scalar { code: base, .. },
            offset,
            soffset,
            ..
        } = inst.fields
        else {
            return Err("a scalar load from memory");
        };
        let count = match inst.name().strip_prefix("s_load_dword") {
            Some("") => 1u8,
            Some("x2") => 2,
            Some("x4") => 4,
            Some("x8") => 8,
            Some("x16") => 16,
            _ => return Err("a scalar memory access by address"),
        };
        let word = |l: &mut Self, k: u8| -> Result<V, Why> {
            let v = inst.read(Reg::S(base + k)).ok_or("an address not in SGPRs")?;
            l.i32_of(v)
        };
        let (mut lo, mut hi) = (word(self, 0)?, word(self, 1)?);
        let c = self.cur;
        let i32t = self.s.t.i32;
        if !matches!(soffset, Operand::Scalar { code: NULL, .. }) {
            let so = self.operand(inst, &soffset)?;
            let sum = self.s.m.bin(c, Bin::Add, lo, so);
            let carry = self.s.m.cmp(c, pred::IULT, sum, lo);
            let carry = self.s.m.cast(c, Cast::ZExt, carry, i32t);
            hi = self.s.m.bin(c, Bin::Add, hi, carry);
            lo = sum;
        }
        for first in (0..count).step_by(4) {
            let n = (count - first).min(4);
            let (lo, hi) = self.address_plus(lo, hi, offset + 4 * i32::from(first));
            let words = self.memory_load(lo, hi, None, n);
            for (k, x) in (0..n).zip(words) {
                self.write(inst, Reg::S(code + first + k), x, None);
            }
        }
        Ok(())
    }

    fn mask_dword(&mut self, v: Value) -> Result<V, Why> {
        let (lo, high) = match self.x.st.highs.get(&v) {
            Some(&lo) => (lo, true),
            None => (v, false),
        };
        let &m = self.x.st.masks.get(&lo).ok_or(LANE_MASK)?;
        let made = self.def_block.get(&lo).copied();
        let local_body = made.is_some_and(|b| self.in_local_wave_body(b));
        let whole = self.exchange.is_some() && !self.local && !local_body && made.is_none_or(|b| self.all_lanes(b));
        if !self.x.st.active.contains(&lo) && !whole && !local_body {
            if self.exchange.is_some() && !self.local {
                need(made.unwrap_or(0));
            }
            return Err(MASK_ELSEWHERE);
        }
        let (x, y) = match self.ballots.get(&lo) {
            Some(&xy) => xy,
            None => {
                let at = match self.def_block.get(&lo) {
                    None => self.s.entry,
                    Some(&b) if b == self.cur_ir => self.cur,
                    Some(&b) => self.tail[b].ok_or("a lane mask written after its use")?,
                };
                if !self.balloting.insert(lo) {
                    return Err("a lane mask whose lanes depend on its own value");
                }
                let bit = self.boolean(m, at);
                self.balloting.remove(&lo);
                let bit = bit?;
                let i32t = self.s.t.i32;
                let four = self.s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
                let r = self
                    .s
                    .op(at, "waveActiveBallot", Attr::NoUnwind, four, 116, &[bit]);
                self.s.flags |= flags::WAVE_OPS;
                let mut xy = (self.s.m.extract(at, r, 0), self.s.m.extract(at, r, 1));
                if self.exchange.is_some() {
                    if local_body {
                        let cl = self.console_lane();
                        let (k32, z) = (self.s.m.i32(32), self.s.m.i32(0));
                        let upper = self.s.m.cmp(at, pred::IUGE, cl, k32);
                        xy = (
                            self.s.m.select(at, upper, z, xy.0),
                            self.s.m.select(at, upper, xy.0, z),
                        );
                    } else {
                        let b = self.def_block.get(&lo).copied();
                        if self.local {
                            if !self.local_ok && !self.local_any {
                                return Err("a lane mask read as data in a half-wave");
                            }
                        } else if !self.exchange.as_ref().is_some_and(|e| e.1) && !b.is_none_or(|b| self.all_lanes(b)) {
                            need(b.unwrap_or(0));
                            return Err("a lane mask exchanged where not every lane runs");
                        }
                        xy = self.exchange_halves(at, xy.0);
                    }
                }
                self.ballots.insert(lo, xy);
                xy
            }
        };
        Ok(if high { y } else { x })
    }

    fn in_local_wave_body(&self, b: usize) -> bool {
        self.exchange.is_some()
            && !self.local
            && super::by_hash::current_lowering()
                .local_wave_body
                .is_some_and(|(from, to)| (from..to).contains(&self.x.p.blocks[b].offset))
    }

    fn operand(&mut self, inst: &Inst, op: &Operand) -> Result<V, Why> {
        match *op {
            Operand::Scalar { code: NULL, .. } => Ok(self.s.m.i32(0)),
            Operand::Scalar { code, .. } => {
                let v = inst.read(Reg::S(code)).ok_or("an unread operand")?;
                self.i32_of(v)
            }
            Operand::Vector { reg, .. } => {
                let v = inst.read(Reg::V(reg)).ok_or("an unread operand")?;
                self.i32_of(v)
            }
            Operand::Const(c) => crate::resource::inline(c)
                .map(|x| self.s.m.i32(x))
                .ok_or("a special operand (vccz, execz, scc, lds_direct)"),
            Operand::Literal(x) => Ok(self.s.m.i32(x)),
            Operand::Attr { .. } => Err("an attribute operand"),
        }
    }

    fn f16_operand(&mut self, inst: &Inst, op: &Operand) -> Result<V, Why> {
        match *op {
            Operand::Const(c @ 240..=248) => Ok(self.s.m.i32(inline_f16(c))),
            _ => self.operand(inst, op),
        }
    }

    fn as_float(&mut self, x: V) -> V {
        self.s.m.cast(self.cur, Cast::Bitcast, x, self.s.t.f32)
    }

    fn as_int(&mut self, f: V) -> V {
        self.s.m.cast(self.cur, Cast::Bitcast, f, self.s.t.i32)
    }

    fn modified_src_bits(&mut self, inst: &Inst, k: usize) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let op = v.src.get(k).ok_or("a missing operand")?;
        let mut x = self.src_bits(inst, k, op)?;
        let c = self.cur;
        if v.abs >> k & 1 != 0 {
            let m = self.s.m.i32(0x7FFF_FFFF);
            x = self.s.m.bin(c, Bin::And, x, m);
        }
        if v.neg >> k & 1 != 0 {
            let m = self.s.m.i32(0x8000_0000);
            x = self.s.m.bin(c, Bin::Xor, x, m);
        }
        Ok(x)
    }

    fn sdwa_src(inst: &Inst, k: usize) -> Option<(u8, bool)> {
        let Fields::Valu(v) = &inst.fields else {
            return None;
        };
        let s = v.sdwa?;
        let sel = *s.src_sel.get(k)?;
        let sext = s.sext >> k & 1 != 0;
        (sel < 6).then_some((sel, sext))
    }

    fn select_bits(&mut self, x: V, sel: u8, sext: bool) -> V {
        let c = self.cur;
        let (width, at) = if sel < 4 {
            (8, 8 * sel)
        } else {
            (16, 16 * (sel - 4))
        };
        let left = self.s.m.i32(u32::from(32 - width - at));
        let t = self.s.m.bin(c, Bin::Shl, x, left);
        let right = self.s.m.i32(32 - u32::from(width));
        let op = if sext { Bin::AShr } else { Bin::LShr };
        self.s.m.bin(c, op, t, right)
    }

    fn fsrc(&mut self, inst: &Inst, k: usize) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let op = *v.src.get(k).ok_or("a missing operand")?;
        let selected = Self::sdwa_src(inst, k);
        let mut f = match op {
            _ if selected.is_some() => {
                let (sel, sext) = selected.expect("checked");
                let x = self.operand(inst, &op)?;
                let x = self.select_bits(x, sel, sext);
                self.as_float(x)
            }
            _ if k == 0 && self.src0.is_some() => {
                let x = self.src0.expect("checked");
                self.as_float(x)
            }
            Operand::Vector { reg, .. } | Operand::Scalar { code: reg, .. }
                if !matches!(op, Operand::Scalar { code: NULL, .. }) =>
            {
                let r = if matches!(op, Operand::Vector { .. }) {
                    Reg::V(reg)
                } else {
                    Reg::S(reg)
                };
                let val = inst.read(r).ok_or("an unread operand")?;
                match self.floats.get(&val) {
                    Some(&f) => f,
                    None => {
                        let x = self.i32_of(val)?;
                        self.as_float(x)
                    }
                }
            }
            _ => {
                let x = self.operand(inst, &op)?;
                self.as_float(x)
            }
        };
        if v.abs >> k & 1 != 0 {
            f = self.unary(6, f);
        }
        if v.neg >> k & 1 != 0 {
            let z = self.s.m.f32(0x8000_0000);
            f = self.s.m.bin(self.cur, Bin::Sub, z, f);
        }
        Ok(f)
    }

    fn same_fsrc(&self, inst: &Inst, j: usize, k: usize) -> bool {
        let Fields::Valu(v) = &inst.fields else {
            return false;
        };
        let replaced = |i: usize| i == 0 && self.src0.is_some();
        let modifiers = |i: usize| (v.abs >> i & 1, v.neg >> i & 1);
        v.src.get(j).is_some()
            && v.src.get(j) == v.src.get(k)
            && !replaced(j)
            && !replaced(k)
            && Self::sdwa_src(inst, j) == Self::sdwa_src(inst, k)
            && modifiers(j) == modifiers(k)
    }

    fn src(&mut self, inst: &Inst, k: usize) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let op = v.src.get(k).ok_or("a missing operand")?;
        if v.abs >> k & 1 != 0 || v.neg >> k & 1 != 0 {
            return Err("integer operand modifiers");
        }
        self.src_bits(inst, k, op)
    }

    fn src_bits(&mut self, inst: &Inst, k: usize, op: &Operand) -> Result<V, Why> {
        match self.src0 {
            Some(x) if k == 0 => Ok(x),
            _ => {
                let x = self.operand(inst, op)?;
                Ok(match Self::sdwa_src(inst, k) {
                    Some((sel, sext)) => self.select_bits(x, sel, sext),
                    None => x,
                })
            }
        }
    }

    fn unary(&mut self, op: u32, f: V) -> V {
        self.s.op(
            self.cur,
            "unary.f32",
            Attr::ReadNone,
            self.s.t.f32,
            op,
            &[f],
        )
    }

    fn binary(&mut self, op: u32, a: V, b: V) -> V {
        self.s.op(
            self.cur,
            "binary.f32",
            Attr::ReadNone,
            self.s.t.f32,
            op,
            &[a, b],
        )
    }

    fn max_min(&mut self, max: bool, a: V, b: V) -> V {
        let c = self.cur;
        let r = self.binary(if max { 35 } else { 36 }, a, b);
        if host_float_bits() & 1 != 0 {
            return r;
        }
        if host_rdna_float() & RDNA_FLOAT_MAX_MIN != 0 {
            return r;
        }
        let (ia, ib) = (self.as_int(a), self.as_int(b));
        let either = self.s.m.bin(c, Bin::Or, ia, ib);
        let magnitude = self.s.m.i32(0x7FFF_FFFF);
        let either = self.s.m.bin(c, Bin::And, either, magnitude);
        let zero = self.s.m.i32(0);
        let zeros = self.s.m.cmp(c, pred::EQ, either, zero);
        let op = if max { Bin::And } else { Bin::Or };
        let sign = self.s.m.bin(c, op, ia, ib);
        let signed = self.as_float(sign);
        self.s.m.select(c, zeros, signed, r)
    }

    fn fmad(&mut self, a: V, b: V, c: V) -> V {
        self.s.op(
            self.cur,
            "tertiary.f32",
            Attr::ReadNone,
            self.s.t.f32,
            46,
            &[a, b, c],
        )
    }

    fn rcp_quantized(&self, inst: &Inst) -> bool {
        let p = self.x.p;
        let r = &self.readers;
        let mut best: HashMap<Value, u32> = HashMap::new();
        let mut work: Vec<(Value, u32)> =
            inst.writes.iter().filter(|w| matches!(w.0, Reg::V(_))).map(|w| (w.1, 0)).collect();
        while let Some((val, depth)) = work.pop() {
            if best.get(&val).is_some_and(|&d| d <= depth) {
                continue;
            }
            best.insert(val, depth);
            for &phi in r.phis.get(&val).into_iter().flatten() {
                work.push((phi, depth));
            }
            for &(b, i) in r.insts.get(&val).into_iter().flatten() {
                let u = &p.blocks[b].insts[i];
                let operands = crate::ir::operand_reads(p, u);
                let regs: Vec<Reg> = u
                    .reads
                    .iter()
                    .filter(|rd| rd.1 == val && operands.contains(&rd.0))
                    .map(|rd| rd.0)
                    .collect();
                if regs.is_empty() {
                    continue;
                }
                if RCP_QUANTIZERS.contains(&u.name()) {
                    return true;
                }
                let next = if is_type_neutral_passthrough(u, &regs) {
                    depth
                } else if RCP_CARRIERS.contains(&u.name()) && depth < RCP_QUANT_DEPTH {
                    depth + 1
                } else {
                    continue;
                };
                for &(wr, w) in &u.writes {
                    if matches!(wr, Reg::V(_) | Reg::S(_)) {
                        work.push((w, next));
                    }
                }
            }
        }
        false
    }

    fn rcp_rounded(&mut self, a: V, r: V) -> V {
        let c = self.cur;
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let ab = self.as_int(a);
        let r0 = self.as_int(r);
        let (frac, hidden) = (k(self, 0x7F_FFFF), k(self, 0x80_0000));
        let (zero, one, k23, k255) = (k(self, 0), k(self, 1), k(self, 23), k(self, 255));
        let ma = self.s.m.bin(c, Bin::And, ab, frac);
        let ma = self.s.m.bin(c, Bin::Or, ma, hidden);
        let e = self.s.m.bin(c, Bin::LShr, ab, k23);
        let e = self.s.m.bin(c, Bin::And, e, k255);
        let e1 = self.s.m.bin(c, Bin::Sub, e, one);
        let top = k(self, RCP_EXP_MAX - 1);
        let normal = self.s.m.cmp(c, pred::IULE, e1, top);
        let mr = self.s.m.bin(c, Bin::And, r0, frac);
        let mr = self.s.m.bin(c, Bin::Or, mr, hidden);
        let d = self.s.m.bin(c, Bin::Mul, ma, mr);
        let (abs, exp) = (k(self, 0x7FFF_FFFF), k(self, 0x7F80_0000));
        let inv = self.s.m.bin(c, Bin::And, r0, abs);
        let inv = self.as_float(inv);
        let scale = self.s.m.bin(c, Bin::And, ab, exp);
        let scale = self.as_float(scale);
        let inv = self.s.m.bin(c, Bin::Mul, inv, scale);
        let ulp = self.s.m.f32(0x3400_0000);
        let inv = self.s.m.bin(c, Bin::Mul, inv, ulp);
        let df = self.s.m.cast(c, Cast::SiToFp, d, self.s.t.f32);
        let off = self.s.m.bin(c, Bin::Mul, df, inv);
        let off = self.unary(26, off);
        let off = self.s.m.cast(c, Cast::FpToSi, off, self.s.t.i32);
        let rb = self.s.m.bin(c, Bin::Sub, r0, off);
        let mr = self.s.m.bin(c, Bin::And, rb, frac);
        let mr = self.s.m.bin(c, Bin::Or, mr, hidden);
        let d = self.s.m.bin(c, Bin::Mul, ma, mr);
        let d2 = self.s.m.bin(c, Bin::Shl, d, one);
        let nma = self.s.m.bin(c, Bin::Sub, zero, ma);
        let high = self.s.m.cmp(c, pred::SGT, d2, ma);
        let down = self.s.m.select(c, high, one, zero);
        let rb = self.s.m.bin(c, Bin::Sub, rb, down);
        let low = self.s.m.cmp(c, pred::SLT, d2, nma);
        let up = self.s.m.select(c, low, one, zero);
        let rb = self.s.m.bin(c, Bin::Add, rb, up);
        let rb = self.s.m.select(c, normal, rb, r0);
        self.as_float(rb)
    }

    fn f16_narrow(&mut self, f: V) -> V {
        let rtz = self.float_mode.round16 == Some(3);
        self.f16_bits(f, rtz)
    }

    fn f16_bits(&mut self, f: V, rtz: bool) -> V {
        if rtz && host_float_bits() & 8 != 0 {
            return self.f16_bits_rtz_native(f);
        }
        if !rtz && f16_round_native_on() && fast_fp_on() {
            return self.f16_bits_rne_native(f);
        }
        let c = self.cur;
        let x = self.as_int(f);
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let (k13, k16) = (k(self, 13), k(self, 16));
        let t = self.s.m.bin(c, Bin::LShr, x, k16);
        let m = k(self, 0x8000);
        let sign = self.s.m.bin(c, Bin::And, t, m);
        let m = k(self, 0x7FFF_FFFF);
        let a = self.s.m.bin(c, Bin::And, x, m);
        let infinity = k(self, 0x7F80_0000);
        let r = if rtz { self.f16_magnitude_rtz(a) } else { self.f16_magnitude_rne(a) };
        let is_nan = self.s.m.cmp(c, pred::IUGT, a, infinity);
        let payload = self.s.m.bin(c, Bin::LShr, a, k13);
        let (low10, quiet) = (k(self, 0x3FF), k(self, 0x7E00));
        let payload = self.s.m.bin(c, Bin::And, payload, low10);
        let nan = self.s.m.bin(c, Bin::Or, payload, quiet);
        let r = self.s.m.select(c, is_nan, nan, r);
        self.s.m.bin(c, Bin::Or, r, sign)
    }

    fn f16_bits_rne_native(&mut self, f: V) -> V {
        let c = self.cur;
        let i32t = self.s.t.i32;
        let x = self.as_int(f);
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let m = k(self, 0x7FFF_FFFF);
        let a = self.s.m.bin(c, Bin::And, x, m);
        let exp_mask = k(self, 0x7F80_0000);
        let exp = self.s.m.bin(c, Bin::And, a, exp_mask);
        let min_normal = k(self, 0x3880_0000);
        let exp = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 39, &[exp, min_normal]);
        let top = k(self, 65536.0f32.to_bits());
        let exp = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[exp, top]);
        let adjustment = k(self, 13 << 23);
        let bias = self.s.m.bin(c, Bin::Add, exp, adjustment);
        let boundary = k(self, 65520.0f32.to_bits());
        let over = self.s.m.cmp(c, pred::IUGE, a, boundary);
        let infinity = k(self, 0x7F80_0000);
        let added = self.s.m.select(c, over, infinity, bias);
        let added = self.as_float(added);
        let bias = self.as_float(bias);
        let magnitude = self.as_float(a);
        let sum = self.s.m.bin(c, Bin::Add, magnitude, added);
        let rounded = self.s.m.bin(c, Bin::Sub, sum, bias);
        let rounded = self.as_int(rounded);
        let m = k(self, 0x8000_0000);
        let sign = self.s.m.bin(c, Bin::And, x, m);
        let signed = self.s.m.bin(c, Bin::Or, rounded, sign);
        let signed = self.as_float(signed);
        self.s.op(c, "legacyF32ToF16", Attr::ReadNone, i32t, 130, &[signed])
    }

    fn f16_bits_rtz_native(&mut self, f: V) -> V {
        let c = self.cur;
        let i32t = self.s.t.i32;
        let r = self.s.op(c, "legacyF32ToF16", Attr::ReadNone, i32t, 130, &[f]);
        if f16_round_native_on() && fast_fp_on() {
            return r;
        }
        let x = self.as_int(f);
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let (k13, k16) = (k(self, 13), k(self, 16));
        let t = self.s.m.bin(c, Bin::LShr, x, k16);
        let m = k(self, 0x8000);
        let sign = self.s.m.bin(c, Bin::And, t, m);
        let m = k(self, 0x7FFF_FFFF);
        let a = self.s.m.bin(c, Bin::And, x, m);
        let infinity = k(self, 0x7F80_0000);
        let is_nan = self.s.m.cmp(c, pred::IUGT, a, infinity);
        let payload = self.s.m.bin(c, Bin::LShr, a, k13);
        let (low10, quiet) = (k(self, 0x3FF), k(self, 0x7E00));
        let payload = self.s.m.bin(c, Bin::And, payload, low10);
        let nan = self.s.m.bin(c, Bin::Or, payload, quiet);
        let nan = self.s.m.bin(c, Bin::Or, nan, sign);
        self.s.m.select(c, is_nan, nan, r)
    }

    fn f16_magnitude_rtz(&mut self, a: V) -> V {
        let c = self.cur;
        let f = self.as_float(a);
        let scale = self.s.m.f32(16777216.0f32.to_bits());
        let scaled = self.s.m.bin(c, Bin::Mul, f, scale);
        let den = self.s.m.cast(c, Cast::FpToUi, scaled, self.s.t.i32);
        let bias = self.s.m.i32(0x3800_0000);
        let rebased = self.s.m.bin(c, Bin::Sub, a, bias);
        let shift = self.s.m.i32(13);
        let normal = self.s.m.bin(c, Bin::LShr, rebased, shift);
        let largest = self.s.m.i32(0x7BFF);
        let normal = self.s.op(c, "binary.i32", Attr::ReadNone, self.s.t.i32, 40, &[normal, largest]);
        let infinity = self.s.m.i32(0x7F80_0000);
        let inf = self.s.m.i32(0x7C00);
        let is_inf = self.s.m.cmp(c, pred::EQ, a, infinity);
        let normal = self.s.m.select(c, is_inf, inf, normal);
        let min_normal = self.s.m.i32(0x3880_0000);
        let small = self.s.m.cmp(c, pred::IULT, a, min_normal);
        self.s.m.select(c, small, den, normal)
    }

    fn f16_magnitude_rne(&mut self, a: V) -> V {
        let c = self.cur;
        let i32t = self.s.t.i32;
        let cap = self.s.m.i32(65536.0f32.to_bits());
        let capped = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[a, cap]);
        let exp_mask = self.s.m.i32(0x7F80_0000);
        let exp = self.s.m.bin(c, Bin::And, capped, exp_mask);
        let min_normal = self.s.m.i32(0x3880_0000);
        let exp = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 39, &[exp, min_normal]);
        let adjustment = self.s.m.i32(13 << 23);
        let bias = self.s.m.bin(c, Bin::Add, exp, adjustment);
        let bias = self.as_float(bias);
        let f = self.as_float(capped);
        let sum = self.s.m.bin(c, Bin::Add, f, bias);
        let sum = self.as_int(sum);
        let base = self.s.m.i32(0.5f32.to_bits());
        let rebased = self.s.m.bin(c, Bin::Sub, sum, base);
        let shift = self.s.m.i32(13);
        let exponent = self.s.m.bin(c, Bin::LShr, rebased, shift);
        let mask = self.s.m.i32(0xFFF);
        let significand = self.s.m.bin(c, Bin::And, sum, mask);
        self.s.m.bin(c, Bin::Add, exponent, significand)
    }

    fn bfe_op(&mut self, a: V, off: V, width: V, signed: bool) -> V {
        let op = if signed { 51 } else { 52 };
        self.s
            .op(self.cur, "tertiary.i32", Attr::ReadNone, self.s.t.i32, op, &[width, off, a])
    }

    fn is_nan_f32(&mut self, f: V) -> V {
        let c = self.cur;
        let bits = self.as_int(f);
        let mask = self.s.m.i32(0x7FFF_FFFF);
        let abs = self.s.m.bin(c, Bin::And, bits, mask);
        let inf = self.s.m.i32(0x7F80_0000);
        self.s.m.cmp(c, pred::IUGT, abs, inf)
    }

    fn integer_median_bounds(&mut self, signed: bool, operands: [V; 3]) -> Option<V> {
        let (min, max, floor, ceiling) = if signed {
            (38, 37, i64::from(i32::MIN), i64::from(i32::MAX))
        } else {
            (40, 39, 0, i64::from(u32::MAX))
        };
        let ordered = |k: i64| if signed { i64::from(k as i32) } else { i64::from(k as u32) };
        let mut inputs = operands.map(|v| (v, self.s.m.int_value(v).map(ordered)));
        inputs.sort_by_key(|(_, constant)| constant.is_none());
        let [(_, first), (b, second), (d, third)] = inputs;
        let first = first?;
        let Some(second) = second else {
            let op = if first == floor {
                min
            } else if first == ceiling {
                max
            } else {
                return None;
            };
            return Some(self.s.op(self.cur, "binary.i32", Attr::ReadNone, self.s.t.i32, op, &[b, d]));
        };
        let (lo, hi) = (first.min(second), first.max(second));
        if let Some(v) = third {
            return Some(self.s.m.i32(v.clamp(lo, hi) as u32));
        }
        if lo == hi {
            return Some(self.s.m.i32(lo as u32));
        }
        let mut value = d;
        if lo > floor {
            let lo = self.s.m.i32(lo as u32);
            value = self.s.op(self.cur, "binary.i32", Attr::ReadNone, self.s.t.i32, max, &[value, lo]);
        }
        if hi < ceiling {
            let hi = self.s.m.i32(hi as u32);
            value = self.s.op(self.cur, "binary.i32", Attr::ReadNone, self.s.t.i32, min, &[value, hi]);
        }
        Some(value)
    }

    fn median_with_pair_min(&mut self, a: V, b: V, third: V, lo: V) -> V {
        let hi = self.binary(35, a, b);
        let t = self.binary(36, hi, third);
        self.binary(35, lo, t)
    }

    fn med3(&mut self, a: V, b: V, third: V) -> V {
        let c = self.cur;
        if host_rdna_float() & RDNA_FLOAT_MED3 != 0 {
            let k = [a, b, third].map(|x| self.s.m.float_k(x));
            let ordered = match k {
                [None, Some(x), Some(y)] => Some((a, b, third, x, y)),
                [Some(x), None, Some(y)] => Some((b, a, third, x, y)),
                [Some(x), Some(y), None] => Some((third, a, b, x, y)),
                _ => None,
            };
            if let Some((v, p, q, x, y)) = ordered
                && !x.is_nan()
                && !y.is_nan()
                && x != y
            {
                let (low, high) = if x < y { (p, q) } else { (q, p) };
                let t = self.binary(35, v, low);
                return self.binary(36, t, high);
            }
        }
        if host_float_bits() & 4 != 0 {
            let k = [a, b, third].map(|x| self.s.m.float_k(x));
            let ordered = match k {
                [None, Some(x), Some(y)] => Some((a, b, third, x, y)),
                [Some(x), None, Some(y)] => Some((b, a, third, x, y)),
                [Some(x), Some(y), None] => Some((third, a, b, x, y)),
                _ => None,
            };
            if let Some((v, k1, k2, x, y)) = ordered
                && !x.is_nan()
                && !y.is_nan()
            {
                let (lo, hi) = if x.total_cmp(&y).is_le() { (k1, k2) } else { (k2, k1) };
                let raised = self.binary(35, v, lo);
                return self.binary(36, raised, hi);
            }
        }
        let lo = self.binary(36, a, b);
        let median = self.median_with_pair_min(a, b, third, lo);
        let least = self.binary(36, lo, third);
        let nan_a = self.is_nan_f32(a);
        let nan_b = self.is_nan_f32(b);
        let nan_3 = self.is_nan_f32(third);
        let nan_ab = self.s.m.bin(c, Bin::Or, nan_a, nan_b);
        let nan = self.s.m.bin(c, Bin::Or, nan_ab, nan_3);
        self.s.m.select(c, nan, least, median)
    }

    fn med3_ieee_words(&mut self, inst: &Inst) -> Result<[V; 3], Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let c = self.cur;
        let abs_mask = self.s.m.i32(0x7FFF_FFFF);
        let sign = self.s.m.i32(0x8000_0000);
        let src = |l: &mut Self, k| -> Result<V, Why> {
            let op = v.src.get(k).ok_or("a missing operand")?;
            let mut bits = l.src_bits(inst, k, op)?;
            if v.abs >> k & 1 != 0 {
                bits = l.s.m.bin(c, Bin::And, bits, abs_mask);
            }
            if v.neg >> k & 1 != 0 {
                bits = l.s.m.bin(c, Bin::Xor, bits, sign);
            }
            Ok(bits)
        };
        Ok([src(self, 0)?, src(self, 1)?, src(self, 2)?])
    }

    fn med3_ieee(&mut self, words: [V; 3]) -> V {
        let c = self.cur;
        let abs_mask = self.s.m.i32(0x7FFF_FFFF);
        if med3_clamp_on() && host_float_bits() & 4 != 0 {
            let k = words.map(|w| self.s.m.float_k(w));
            let ordered = match k {
                [None, Some(x), Some(y)] => Some((0, 1, 2, x, y)),
                [Some(x), None, Some(y)] => Some((1, 0, 2, x, y)),
                [Some(x), Some(y), None] => Some((2, 0, 1, x, y)),
                _ => None,
            };
            if let Some((v, p, q, x, y)) = ordered
                && !x.is_nan()
                && !y.is_nan()
                && x != y
                && self.s.m.never_signaling(words[v], 6)
            {
                let (low, high) = if x < y { (words[p], words[q]) } else { (words[q], words[p]) };
                let (value, low, high) = (self.as_float(words[v]), self.as_float(low), self.as_float(high));
                let raised = self.binary(35, value, low);
                return self.binary(36, raised, high);
            }
        }
        let [a, b, third] = words.map(|bits| self.as_float(bits));
        let lo = self.binary(36, a, b);

        let inf = self.s.m.i32(0x7F80_0000);
        let abs = words.map(|bits| self.s.m.bin(c, Bin::And, bits, abs_mask));
        let nans = abs.map(|bits| self.s.m.cmp(c, pred::IUGT, bits, inf));
        let [nan_a, nan_b, nan_c] = nans;
        let nan_ab = self.s.m.bin(c, Bin::Or, nan_a, nan_b);
        let any_nan = self.s.m.bin(c, Bin::Or, nan_ab, nan_c);
        let numeric = self.s.m.new_block();
        let unordered = self.s.m.new_block();
        let join = self.s.m.new_block();
        self.s.m.terminate(c, Term::CondBr(any_nan, unordered, numeric));

        self.cur = numeric;
        let median = self.median_with_pair_min(a, b, third, lo);
        let median = self.as_int(median);
        self.s.m.terminate(numeric, Term::Br(join));

        self.cur = unordered;
        let c = unordered;
        let qnan_min = self.s.m.i32(0x7FC0_0000);
        let quiet_bit = self.s.m.i32(0x0040_0000);
        let [snan_a, snan_b, snan_c] = [0, 1, 2].map(|i| {
            let abs = abs[i];
            let below_quiet = self.s.m.cmp(c, pred::IULT, abs, qnan_min);
            self.s.m.bin(c, Bin::And, nans[i], below_quiet)
        });

        let snan_pair = self.s.m.bin(c, Bin::Or, snan_a, snan_b);
        let both_nan = self.s.m.bin(c, Bin::And, nan_a, nan_b);
        let first_is_nan = self.s.m.bin(c, Bin::Or, snan_pair, both_nan);
        let first_nan = self.s.m.select(c, snan_b, words[1], words[0]);
        let first_nan = self.s.m.select(c, snan_a, words[0], first_nan);
        let first_nan = self.s.m.bin(c, Bin::Or, first_nan, quiet_bit);
        let lo_bits = self.as_int(lo);
        let first = self.s.m.select(c, first_is_nan, first_nan, lo_bits);
        let first = self.as_float(first);

        let least = self.binary(36, first, third);
        let least = self.as_int(least);
        let both_nan = self.s.m.bin(c, Bin::And, first_is_nan, nan_c);
        let least = self.s.m.select(c, both_nan, first_nan, least);
        let quiet_third = self.s.m.bin(c, Bin::Or, words[2], quiet_bit);
        let least = self.s.m.select(c, snan_c, quiet_third, least);
        self.s.m.terminate(unordered, Term::Br(join));

        self.cur = join;
        let result = self.s.m.phi(join, self.s.t.i32);
        self.s.m.set_phi(result, vec![(median, numeric), (least, unordered)]);
        self.as_float(result)
    }

    fn ieee_mode_value(&mut self, inst: &Inst) -> Result<V, Why> {
        match self.float_mode.ieee {
            IeeeMode::Fixed(on) => Ok(self.s.m.i32(u32::from(on))),
            IeeeMode::Runtime => self.i32_of(inst.read(Reg::ModeIeee).ok_or("an untracked MODE.IEEE")?),
            IeeeMode::Unknown => Err("initial HW_REG_MODE.IEEE"),
        }
    }

    fn med3_runtime_ieee(&mut self, inst: &Inst, omod: u8) -> Result<V, Why> {
        let mode = self.ieee_mode_value(inst)?;
        let words = self.med3_ieee_words(inst)?;
        let (a, b, third) = (self.fsrc(inst, 0)?, self.fsrc(inst, 1)?, self.fsrc(inst, 2)?);
        let zero = self.s.m.i32(0);
        let enabled = self.s.m.cmp(self.cur, pred::NE, mode, zero);
        let on = self.s.m.new_block();
        let off = self.s.m.new_block();
        let join = self.s.m.new_block();
        self.s.m.terminate(self.cur, Term::CondBr(enabled, on, off));

        self.cur = off;
        let value = self.med3(a, b, third);
        let value = self.float_scale(value, omod);
        let off_bits = self.as_int(value);
        self.s.m.terminate(off, Term::Br(join));

        self.cur = on;
        let value = self.med3_ieee(words);
        let on_bits = self.as_int(value);
        let on_tail = self.cur;
        self.s.m.terminate(on_tail, Term::Br(join));

        self.cur = join;
        let result = self.s.m.phi(join, self.s.t.i32);
        self.s.m.set_phi(result, vec![(on_bits, on_tail), (off_bits, off)]);
        Ok(self.as_float(result))
    }

    fn fract(&mut self, a: V, threshold: f32, below_one: f32) -> V {
        let c = self.cur;
        let r = self.unary(22, a);
        if host_rdna_float() & RDNA_FLOAT_FRACT != 0 && below_one == f32::from_bits(0x3F7F_FFFF) {
            return r;
        }
        let limit = self.s.m.f32(threshold.to_bits());
        let k = self.s.m.f32(below_one.to_bits());
        let over = self.s.m.cmp(c, pred::OGE, r, limit);
        self.s.m.select(c, over, k, r)
    }

    fn trig_turns(&mut self, x: V, cosine: bool) -> V {
        let c = self.cur;
        let zero = self.s.m.f32(0);
        let whole = self.unary(26, x);
        let part = self.s.m.bin(c, Bin::Sub, x, whole);
        let is_zero = self.s.m.cmp(c, pred::OEQ, x, zero);
        let part = self.s.m.select(c, is_zero, x, part);
        let k = self.s.m.f32(TWO_PI.to_bits());
        let angle = self.s.m.bin(c, Bin::Mul, part, k);
        let r = self.unary(if cosine { 12 } else { 13 }, angle);
        let at = if cosine { 0.25f32 } else { 0.5 };
        let at = self.s.m.f32(at.to_bits());
        let size = self.unary(6, part);
        let exact = self.s.m.cmp(c, pred::OEQ, size, at);
        self.s.m.select(c, exact, zero, r)
    }

    fn mul_hi(&mut self, a: V, b: V, signed: bool) -> V {
        let c = self.cur;
        if mul_hi_native_on() {
            let i32t = self.s.t.i32;
            let two = self.s.m.named_struct("dx.types.twoi32", vec![i32t, i32t]);
            let op = if signed { 41 } else { 42 };
            let r = self.s.op(c, "binaryWithTwoOuts.i32", Attr::ReadNone, two, op, &[a, b]);
            return self.s.m.extract(c, r, 0);
        }
        let i64t = self.s.m.int(64);
        let ext = if signed { Cast::SExt } else { Cast::ZExt };
        let a = self.s.m.cast(c, ext, a, i64t);
        let b = self.s.m.cast(c, ext, b, i64t);
        let m = self.s.m.bin(c, Bin::Mul, a, b);
        let k32 = self.s.m.int_const(i64t, 32);
        let hi = self.s.m.bin(c, Bin::LShr, m, k32);
        self.s.flags |= flags::INT64;
        self.s.m.cast(c, Cast::Trunc, hi, self.s.t.i32)
    }

    fn legacy_mul(&mut self, inst: &Inst, a: V, b: V) -> V {
        let c = self.cur;
        if self.same_fsrc(inst, 0, 1) {
            return self.s.m.bin(c, Bin::Mul, a, a);
        }
        let m = self.s.m.bin(c, Bin::Mul, a, b);
        if finite_mul_on()
            && !self.has_class_check
            && !self.s.m.may_be_non_finite(a, 3)
            && !self.s.m.may_be_non_finite(b, 3)
        {
            return m;
        }
        let cone_finite = class_cone_on() && finite_mul_on();
        if cone_finite && !self.has_class_check {
            let fa = !self.s.m.may_be_non_finite(a, 3);
            let fb = !self.s.m.may_be_non_finite(b, 3);
            if fa != fb {
                let f = if fa { a } else { b };
                if self.s.m.float_k(f).is_some_and(|k| k.is_finite() && k != 0.0) {
                    return m;
                }
                let zero = self.s.m.f32(0);
                let z = self.s.m.cmp(c, pred::OEQ, f, zero);
                return self.s.m.select(c, z, zero, m);
            }
        }
        let cone = cone_finite
            && self.has_class_check
            && !self.s.m.may_be_non_finite(a, 3)
            && !self.s.m.may_be_non_finite(b, 3);
        let cone_one = (cone_finite && self.has_class_check && !cone)
            .then(|| (!self.s.m.may_be_non_finite(a, 3), !self.s.m.may_be_non_finite(b, 3)))
            .and_then(|(fa, fb)| (fa != fb).then_some(if fa { a } else { b }));
        if fast_fp_on()
            && (self.s.m.float_k(a).is_some_and(|k| k.is_normal())
                || self.s.m.float_k(b).is_some_and(|k| k.is_normal()))
        {
            return m;
        }
        let positive_normal = |v| self.s.m.float_k(v).is_some_and(|k| k > 0.0 && k.is_normal());
        if (positive_normal(a) && self.s.m.is_integer_conversion(b))
            || (positive_normal(b) && self.s.m.is_integer_conversion(a))
        {
            return m;
        }
        let zero = self.s.m.f32(0);
        if host_float_bits() & 2 != 0 || host_rdna_float() & RDNA_FLOAT_LEGACY != 0 {
            let nonzero_normal = |x: V| self.s.m.float_k(x).is_some_and(|k| k.is_normal());
            let asked = if nonzero_normal(a) {
                Some(b)
            } else if nonzero_normal(b) {
                Some(a)
            } else {
                None
            };
            if let Some(asked) = asked {
                let z = self.s.m.cmp(c, pred::OEQ, asked, zero);
                let g = self.s.m.select(c, z, zero, m);
                if cone {
                    self.class_products.push((g, m));
                }
                return g;
            }
        }
        let az = self.s.m.cmp(c, pred::OEQ, a, zero);
        let bz = self.s.m.cmp(c, pred::OEQ, b, zero);
        let z = self.s.m.bin(c, Bin::Or, az, bz);
        let g = self.s.m.select(c, z, zero, m);
        if cone {
            self.class_products.push((g, m));
        } else if let Some(f) = cone_one {
            let one = if self.s.m.float_k(f).is_some_and(|k| k.is_finite() && k != 0.0) {
                m
            } else {
                let fz = self.s.m.cmp(c, pred::OEQ, f, zero);
                self.s.m.select(c, fz, zero, m)
            };
            self.class_products.push((g, one));
        }
        g
    }

    fn boolean(&mut self, b: Bool, at: usize) -> Result<V, Why> {
        let st = self.x.st;
        match self.reordered.import(&st.bools, b) {
            Some(r) => self.lowered(r, true, at),
            None => self.lowered(b, false, at),
        }
    }

    fn lowered(&mut self, b: Bool, reordered: bool, at: usize) -> Result<V, Why> {
        if b == Bool::TRUE || b == Bool::FALSE {
            return Ok(self.s.m.bool(b == Bool::TRUE));
        }
        if let Some(&v) = self.bools.get(&(at, reordered, b)) {
            return Ok(v);
        }
        let node = if reordered {
            self.reordered.node(b)
        } else {
            self.x.st.bools.node(b)
        };
        let (atom, lo, hi) = node.expect("not a constant");
        let a = self.atom(atom, at)?;
        let m = &mut self.s.m;
        let v = match (lo, hi) {
            (Bool::FALSE, Bool::TRUE) => a,
            (Bool::TRUE, Bool::FALSE) => {
                let t = m.bool(true);
                m.bin(at, Bin::Xor, a, t)
            }
            (Bool::FALSE, h) => {
                let h = self.lowered(h, reordered, at)?;
                self.s.m.bin(at, Bin::And, a, h)
            }
            (l, Bool::TRUE) => {
                let l = self.lowered(l, reordered, at)?;
                self.s.m.bin(at, Bin::Or, a, l)
            }
            (l, h) => {
                let l = self.lowered(l, reordered, at)?;
                let h = self.lowered(h, reordered, at)?;
                self.s.m.select(at, a, h, l)
            }
        };
        self.bools.insert((at, reordered, b), v);
        Ok(v)
    }

    fn atom(&mut self, atom: Atom, at: usize) -> Result<V, Why> {
        match atom {
            Atom::Lane(v) => self.lane_bits.get(&v).copied().ok_or_else(|| {
                self.lane_fail
                    .get(&v)
                    .copied()
                    .unwrap_or("a lane mask from a carry")
            }),
            Atom::Uniform(v) => match self.get(v)? {
                Val::Bit(x) => Ok(x),
                Val::I32(x) => {
                    let z = self.s.m.i32(0);
                    Ok(self.s.m.cmp(at, pred::NE, x, z))
                }
                Val::Missing(w) => Err(w),
            },
            Atom::Phi(id) => {
                if let Some(&v) = self.mask_phis.get(&id) {
                    return Ok(v);
                }
                let &(b, i) = self
                    .phi_at
                    .get(&id)
                    .ok_or("a lane-mask join without a phi")?;
                let blk = self.block[b].ok_or("an unreachable join")?;
                let v = self.s.m.phi(blk, self.s.t.i1);
                self.mask_phis.insert(id, v);
                self.pending_masks.push((v, b, i));
                Ok(v)
            }
            Atom::Quad(_) => Ok(self.s.m.bool(true)),
            Atom::QuadLive(v) => self.quad_live(v),
            Atom::Opaque(lo, hi) if self.console_lanes => {
                let word = |l: &mut Self, v: Value| match l.get(v)? {
                    Val::I32(x) => Ok(x),
                    _ => Err("an opaque lane mask"),
                };
                let lo = word(self, lo)?;
                let hi = if self.x.native.wave64 { Some(word(self, hi)?) } else { None };
                Ok(self.lane_bit(at, lo, hi))
            }
            Atom::Constant(k) if self.console_lanes => {
                let lo = self.s.m.i32(k as u32);
                let hi = self.s.m.i32((k >> 32) as u32);
                Ok(self.lane_bit(at, lo, Some(hi)))
            }
            Atom::Opaque(..) => Err("an opaque lane mask"),
            Atom::Constant(_) => Err("a constant lane mask"),
        }
    }

    fn wave_base(&mut self) -> Option<V> {
        let slot = self.halves?;
        if let Some(v) = self.wave_base {
            return Some(v);
        }
        let (head, entry, i32t) = (FIRST_BLOCK, self.s.entry, self.s.t.i32);
        debug_assert_ne!(head, entry, "Lower::new keeps a first block of its own with halves");
        let store_bb = self.s.m.new_block();
        let sync_bb = self.s.m.new_block();
        let atomic_bb = self.s.m.new_block();
        let join_bb = self.s.m.new_block();
        let _ = self.s.m.reroute(head, join_bb);

        let lds = self.s.lds();
        let k = self.s.m.i32(slot);
        let zero = self.s.m.i32(0);

        let tid = self.s.op(head, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let is_tid0 = self.s.m.cmp(head, pred::EQ, tid, zero);
        self.s.m.terminate(head, Term::CondBr(is_tid0, store_bb, sync_bb));

        let ptr = self.s.m.element(store_bb, lds, k);
        self.s.m.store(store_bb, ptr, zero);
        self.s.m.terminate(store_bb, Term::Br(sync_bb));

        self.meets.push(self.ir_block(entry));
        let mode = self.s.m.i32(MEETING_MODE);
        let void = self.s.t.void;
        self.s.op(sync_bb, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
        let lane = self.s.op(sync_bb, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let first = self.s.m.cmp(sync_bb, pred::EQ, lane, zero);
        let group = self.s.threads.map_or(0, |t| t.iter().product::<u32>());
        let partial = if group % 32 != 0 && partial_wave_tail_enabled() {
            let k32 = self.s.m.i32(32);
            let four = self.s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
            let yes = self.s.m.bool(true);
            let bits = self.s.op(sync_bb, "waveActiveBallot", Attr::NoUnwind, four, 116, &[yes]);
            let lo = self.s.m.extract(sync_bb, bits, 0);
            let count = self.s.op(sync_bb, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[lo]);
            Some(self.s.m.cmp(sync_bb, pred::IULT, count, k32))
        } else {
            None
        };
        self.s.m.terminate(sync_bb, Term::CondBr(first, atomic_bb, join_bb));

        let k32 = self.s.m.i32(32);
        let add = partial.map_or(k32, |small| self.s.m.select(atomic_bb, small, zero, k32));
        let ptr = self.s.m.element(atomic_bb, lds, k);
        let old = self.s.m.atomic(atomic_bb, Rmw::Add, ptr, add);
        self.s.m.terminate(atomic_bb, Term::Br(join_bb));

        let phi = self.s.m.phi(join_bb, i32t);
        self.s.m.set_phi(phi, vec![(old, atomic_bb), (zero, sync_bb)]);
        let base = self.s.op(join_bb, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[phi]);
        let base = match partial {
            Some(small) => {
                let tail = self.s.m.i32(group / 32 * 32);
                self.s.m.select(join_bb, small, tail, base)
            }
            None => base,
        };
        self.s.m.terminate(join_bb, Term::Br(entry));

        self.s.flags |= flags::WAVE_OPS;
        self.wave_base = Some(base);
        Some(base)
    }

    fn console_thread(&mut self) -> V {
        let (e, i32t) = (self.s.entry, self.s.t.i32);
        let lane = self.s.op(e, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        if let Some(base) = self.wave_base() {
            return self.s.m.bin(e, Bin::Add, base, lane);
        }
        let flat = self.s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let first = self.s.op(e, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[flat]);
        let wave = self.s.wave_size.unwrap_or(32);
        let mask = self.s.m.i32(!(wave - 1));
        let base = self.s.m.bin(e, Bin::And, first, mask);
        self.s.m.bin(e, Bin::Add, base, lane)
    }

    fn console_lane(&mut self) -> V {
        if self.exchange.is_none() {
            return self.lane_index();
        }
        if let Some(v) = self.clane {
            return v;
        }
        let (e, i32t) = (self.s.entry, self.s.t.i32);
        let f = self.console_thread();
        let _ = i32t;
        let k63 = self.s.m.i32(63);
        let cl = self.s.m.bin(e, Bin::And, f, k63);
        self.s.flags |= flags::WAVE_OPS;
        self.clane = Some(cl);
        cl
    }

    fn group_sync(&mut self, block: usize) {
        self.meets.push(self.ir_block(block));
        let mode = self.s.m.i32(MEETING_MODE);
        let void = self.s.t.void;
        self.s.op(block, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    }

    fn ir_block(&self, block: usize) -> usize {
        if block == self.cur {
            return self.cur_ir;
        }
        (0..self.tail.len())
            .find(|&b| self.tail[b] == Some(block) || self.block[b] == Some(block))
            .unwrap_or(self.cur_ir)
    }

    fn exchange_halves(&mut self, at: usize, mine: V) -> (V, V) {
        let Some((slot, small, _)) = self.exchange.as_ref().map(|(a, b, _)| (*a, *b, ())) else {
            let z = self.s.m.i32(0);
            return (mine, z);
        };
        if small {
            let z = self.s.m.i32(0);
            return (mine, z);
        }
        if self.local {
            let cl = self.console_lane();
            let (k32, z) = (self.s.m.i32(32), self.s.m.i32(0));
            let upper = self.s.m.cmp(at, pred::IUGE, cl, k32);
            let lo = self.s.m.select(at, upper, z, mine);
            let hi = self.s.m.select(at, upper, mine, z);
            return (lo, hi);
        }
        let pair = self.exchange_pair(slot);
        let cl = self.console_lane();
        let five = self.s.m.i32(5);
        let half = self.s.m.bin(at, Bin::LShr, cl, five);
        let index = self.s.m.bin(at, Bin::Add, pair, half);
        let lds = self.s.lds();
        let ptr = self.s.m.element(at, lds, index);
        self.s.m.store(at, ptr, mine);
        self.group_sync(at);
        let one = self.s.m.i32(1);
        let k1 = self.s.m.bin(at, Bin::Add, pair, one);
        let p0 = self.s.m.element(at, lds, pair);
        let p1 = self.s.m.element(at, lds, k1);
        let lo = self.s.m.load(at, p0);
        let hi = self.s.m.load(at, p1);
        self.group_sync(at);
        (lo, hi)
    }

    fn exchange_pair(&mut self, slot: u32) -> V {
        if let Some(v) = self.pair {
            return v;
        }
        let e = self.s.entry;
        let thread = self.console_thread();
        let six = self.s.m.i32(6);
        let wave = self.s.m.bin(e, Bin::LShr, thread, six);
        let one = self.s.m.i32(1);
        let twice = self.s.m.bin(e, Bin::Shl, wave, one);
        let base = self.s.m.i32(slot);
        let v = self.s.m.bin(e, Bin::Add, base, twice);
        self.pair = Some(v);
        v
    }

    fn scc_some(&mut self, scc: Value) -> Result<V, Why> {
        let &m = self.x.st.scc_some.get(&scc).ok_or(LANE_MASK)?;
        if !self.console_lanes || self.local || self.exchange.is_none() && self.halves.is_some() {
            return Err(LANE_MASK);
        }
        let made = self.def_block.get(&scc).copied();
        let at = match made {
            None => self.s.entry,
            Some(b) if b == self.cur_ir => self.cur,
            Some(b) => self.tail[b].ok_or("a lane mask written after its use")?,
        };
        let bit = self.boolean(m, at)?;
        let (i1t, i32t) = (self.s.t.i1, self.s.t.i32);
        let some = self.s.op(at, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[bit]);
        self.s.flags |= flags::WAVE_OPS;
        if !self.exchange.as_ref().is_some_and(|e| !e.1)
            || made.is_some_and(|b| self.in_local_wave_body(b))
        {
            return Ok(some);
        }
        if !made.is_none_or(|b| self.all_lanes(b)) {
            need(made.unwrap_or(0));
            return Err("a lane mask exchanged where not every lane runs");
        }
        let some = self.s.m.cast(at, Cast::ZExt, some, i32t);
        let (lo, hi) = self.exchange_halves(at, some);
        let both = self.s.m.bin(at, Bin::Or, lo, hi);
        let z = self.s.m.i32(0);
        Ok(self.s.m.cmp(at, pred::NE, both, z))
    }

    fn wave_wide(&mut self, b: usize, when: Bool) -> Result<V, Why> {
        const WHY: Why = "a wave-wide branch where not every lane runs";
        let any = self.x.st.wave_any.get(b).copied().flatten().ok_or("a wave-wide branch on a scalar condition")?;
        if self.exchange.is_none() && self.halves.is_none() && self.console_lanes && self.mask_data == MaskData::Console {
            let c = self.cur;
            let mine = self.boolean(when, c)?;
            let i1t = self.s.t.i1;
            self.s.flags |= flags::WAVE_OPS;
            let (name, code) = if any { ("waveAnyTrue", 113) } else { ("waveAllTrue", 114) };
            return Ok(self.s.op(c, name, Attr::NoUnwind, i1t, code, &[mine]));
        }
        if self.local || !self.exchange.as_ref().is_some_and(|e| !e.1) {
            return Err(WHY);
        }
        if !self.all_lanes(b) {
            need(b);
            return Err(WHY);
        }
        let c = self.cur;
        let mine = self.boolean(when, c)?;
        let set = if any {
            mine
        } else {
            let t = self.s.m.bool(true);
            self.s.m.bin(c, Bin::Xor, mine, t)
        };
        let (i1t, i32t) = (self.s.t.i1, self.s.t.i32);
        let some = self.s.op(c, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[set]);
        self.s.flags |= flags::WAVE_OPS;
        let some = self.s.m.cast(c, Cast::ZExt, some, i32t);
        let (lo, hi) = self.exchange_halves(c, some);
        let c = self.cur;
        let both = self.s.m.bin(c, Bin::Or, lo, hi);
        let z = self.s.m.i32(0);
        Ok(self.s.m.cmp(c, if any { pred::NE } else { pred::EQ }, both, z))
    }

    fn all_lanes(&self, b: usize) -> bool {
        self.exchange.as_ref().is_none_or(|(_, _, all)| all.get(b).copied().unwrap_or(false))
    }

    fn lane_bit(&mut self, at: usize, lo: V, hi: Option<V>) -> V {
        self.s.flags |= flags::WAVE_OPS;
        let lane = if self.exchange.is_some() {
            self.console_lane()
        } else if self.halves.is_some() {
            let f = self.console_thread();
            let k63 = self.s.m.i32(63);
            self.s.m.bin(self.s.entry, Bin::And, f, k63)
        } else {
            self.s.op(at, "waveGetLaneIndex", Attr::ReadOnly, self.s.t.i32, 111, &[])
        };
        let (k31, k32, one, z) = (
            self.s.m.i32(31),
            self.s.m.i32(32),
            self.s.m.i32(1),
            self.s.m.i32(0),
        );
        let word = match hi {
            Some(hi) => {
                let low = self.s.m.cmp(at, pred::IULT, lane, k32);
                self.s.m.select(at, low, lo, hi)
            }
            None => lo,
        };
        let sh = self.s.m.bin(at, Bin::And, lane, k31);
        let t = self.s.m.bin(at, Bin::LShr, word, sh);
        let t = self.s.m.bin(at, Bin::And, t, one);
        self.s.m.cmp(at, pred::NE, t, z)
    }

    fn guard(&mut self, b: usize, i: usize) -> Result<Option<V>, Why> {
        if self.unguarded {
            return Ok(None);
        }
        let g = match self.x.st.guards[b][i] {
            None => None,
            Some(g) => Some(self.boolean(g, self.cur)?),
        };
        let Some(Gone { stays, .. }) = self.gone(b)? else {
            return Ok(g);
        };
        let Some(g) = g else { return Ok(Some(stays)) };
        if let Some(&both) = self.live_guards.get(&(self.cur, g)) {
            return Ok(Some(both));
        }
        let both = self.s.m.bin(self.cur, Bin::And, g, stays);
        self.live_guards.insert((self.cur, g), both);
        Ok(Some(both))
    }

    fn gone(&mut self, b: usize) -> Result<Option<Gone>, Why> {
        let Some(k) = self.inner.get(b).copied().flatten() else {
            return Ok(None);
        };
        self.gone_site(k)
    }

    fn gone_site(&mut self, k: usize) -> Result<Option<Gone>, Why> {
        if let Some(&r) = self.gone.get(&k) {
            return Ok(Some(r));
        }
        let site = self.left[k].block;
        let around = self.gone(site)?;
        let at = self.tail[site].ok_or("a branch left out that is lowered after its region")?;
        let &left = self.x.st.left.get(&site).ok_or("a branch left out without its lane mask")?;
        let mut leaves = self.boolean(left, at)?;
        if let Some(around) = around {
            leaves = self.s.m.bin(at, Bin::Or, leaves, around.leaves);
        }
        let t = self.s.m.bool(true);
        let stays = self.s.m.bin(at, Bin::Xor, leaves, t);
        let i1t = self.s.t.i1;
        let mut some = self.s.op(at, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[stays]);
        self.s.flags |= flags::WAVE_OPS;
        let whole = self.every.as_ref().is_some_and(|e| e[site]);
        let ends = self.left[k].ends
            && whole
            && !self.s.pixel
            && matches!(self.s.m.term(at), Some(Term::Br(_)));
        if self.ask.contains(&site)
            && let Some(slot) = self.gone_slot
        {
            if !whole {
                need(site);
                return Err("a branch left out before a meeting where not every lane runs");
            }
            let group = self.s.threads.map_or(0, |t| t.iter().product::<u32>());
            let console = group > 64 && group.is_multiple_of(64) && (ends || self.wavewise.contains(&site));
            let own = match self.gone_own {
                Some(v) => v,
                None => {
                    let e = self.s.entry;
                    let thread = self.console_thread();
                    let five = self.s.m.i32(5);
                    let wave = self.s.m.bin(e, Bin::LShr, thread, five);
                    let base = self.s.m.i32(slot);
                    let v = self.s.m.bin(e, Bin::Add, base, wave);
                    self.gone_own = Some(v);
                    v
                }
            };
            let i32t = self.s.t.i32;
            let lds = self.s.lds();
            let mine = self.s.m.cast(at, Cast::ZExt, some, i32t);
            let ptr = self.s.m.element(at, lds, own);
            self.s.m.store(at, ptr, mine);
            self.group_sync(at);
            let mut all = self.s.m.i32(0);
            if console {
                let base = self.s.m.i32(slot);
                let wave = self.s.m.bin(at, Bin::Sub, own, base);
                let one = self.s.m.i32(1);
                let other = self.s.m.bin(at, Bin::Xor, wave, one);
                let other = self.s.m.bin(at, Bin::Add, base, other);
                for k in [own, other] {
                    let ptr = self.s.m.element(at, lds, k);
                    let x = self.s.m.load(at, ptr);
                    all = self.s.m.bin(at, Bin::Or, all, x);
                }
            } else {
                for w in 0..group.div_ceil(32) {
                    let k = self.s.m.i32(slot + w);
                    let ptr = self.s.m.element(at, lds, k);
                    let x = self.s.m.load(at, ptr);
                    all = self.s.m.bin(at, Bin::Or, all, x);
                }
            }
            self.group_sync(at);
            let z = self.s.m.i32(0);
            some = self.s.m.cmp(at, pred::NE, all, z);
        }
        let mut gone = self.s.m.bin(at, Bin::Xor, some, t);
        if let Some(around) = around
            && !around.ended
        {
            gone = self.s.m.bin(at, Bin::Or, gone, around.gone);
        }
        let live = self.s.m.bin(at, Bin::Xor, gone, t);
        if ends && let Some(Term::Br(next)) = self.s.m.term(at) {
            let end = self.s.m.new_block();
            self.s.m.terminate(end, Term::Ret);
            self.s.m.terminate(at, Term::CondBr(gone, end, next));
            let f = self.s.m.bool(false);
            let r = Gone { gone: f, live: t, leaves, stays, ended: true };
            self.gone.insert(k, r);
            return Ok(Some(r));
        }
        let r = Gone { gone, live, leaves, stays, ended: false };
        self.gone.insert(k, r);
        Ok(Some(r))
    }

    fn open_span(&mut self, live: V) {
        if self.span.is_some() {
            return;
        }
        let (then, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(self.cur, Term::CondBr(live, then, join));
        self.span = Some(Span { head: self.cur, join, written: Vec::new() });
        self.cur = then;
    }

    fn close_span(&mut self) {
        let Some(span) = self.span.take() else { return };
        let tail = self.cur;
        self.s.m.terminate(tail, Term::Br(span.join));
        self.cur = span.join;
        for (v, other) in span.written {
            let inside = match self.vals.get(&v) {
                Some(&Val::I32(x)) | Some(&Val::Bit(x)) => x,
                _ => continue,
            };
            let ty = self.s.m.type_of(inside);
            let phi = self.s.m.phi(span.join, ty);
            self.s.m.set_phi(phi, vec![(inside, tail), (other, span.head)]);
            let val = match self.vals[&v] {
                Val::Bit(_) => Val::Bit(phi),
                _ => Val::I32(phi),
            };
            self.vals.insert(v, val);
            self.floats.remove(&v);
        }
    }

    fn spanned(
        &mut self,
        inst: &Inst,
        live: V,
        lower: impl FnOnce(&mut Self) -> Result<(), Why>,
    ) -> Result<(), Why> {
        self.open_span(live);
        let mut others = Vec::new();
        for &(reg, new) in &inst.writes {
            let old = match reg {
                Reg::V(_) => inst.read(reg),
                _ => None,
            };
            let span = self.span.as_ref().expect("open");
            let kept = old.and_then(|old| {
                span.written.iter().find(|w| w.0 == old).map(|w| w.1).or(match self.vals.get(&old) {
                    Some(&Val::I32(x)) => Some(x),
                    _ => None,
                })
            });
            others.push((new, reg, kept));
        }
        let meets = self.meets.len();
        let r = lower(self);
        if self.meets.len() != meets {
            return Err("a meeting inside a load that a wave with no lane left skips");
        }
        for (new, reg, kept) in others {
            let other = match (self.vals.get(&new), reg) {
                (Some(Val::Bit(_)), _) => self.s.m.bool(false),
                (Some(Val::I32(_)), _) => kept.unwrap_or_else(|| self.s.m.i32(0)),
                _ => continue,
            };
            if let Some(span) = self.span.as_mut() {
                span.written.push((new, other));
            }
        }
        r
    }

    fn settle_left(&mut self) -> Result<(), Stop> {
        if self.left.is_empty() {
            return Ok(());
        }
        let p = self.x.p;
        let offset = |b: usize| p.blocks[b].insts.last().map_or(p.blocks[b].offset, |i| i.machine.offset);
        for site in self.left {
            let woken = self.x.st.revived.iter().any(|&(x, i)| {
                site.region[x]
                    && !self.sections.get(&x).is_some_and(|s| s.iter().any(|(start, sec)| i >= *start && i < sec.end))
            });
            if woken || self.x.st.leaks.contains(&site.block) {
                return Err(unsupported(offset(site.block), "a branch left out whose region wakes lanes it had masked"));
            }
        }
        let mut more: Vec<usize> = Vec::new();
        loop {
            let before = more.len();
            for (k, site) in self.left.iter().enumerate() {
                if !self.gone.contains_key(&k) || self.ask.contains(&site.block) || more.contains(&site.block) {
                    continue;
                }
                let meets = self.meets.iter().chain(&more).any(|&m| site.region[m]);
                if meets {
                    more.push(site.block);
                }
            }
            if more.len() == before {
                break;
            }
        }
        let held: Vec<usize> = (0..self.left.len())
            .filter(|&k| self.gone.contains_key(&k) && self.alone(k) && !self.steady(k, &more))
            .map(|k| self.left[k].block)
            .collect();
        if !more.is_empty() || !held.is_empty() {
            return Err(Stop::Ask(more, held, Vec::new()));
        }
        let group = self.s.threads.map_or(0, |t| t.iter().product::<u32>());
        let own: Vec<usize> = (0..self.left.len())
            .filter(|&k| {
                let site = self.left[k].block;
                group > 64
                    && group.is_multiple_of(64)
                    && self.gone.contains_key(&k)
                    && self.ask.contains(&site)
                    && !self.wavewise.contains(&site)
                    && self.steady(k, &[])
            })
            .map(|k| self.left[k].block)
            .collect();
        if own.is_empty() { Ok(()) } else { Err(Stop::Ask(Vec::new(), Vec::new(), own)) }
    }

    fn alone(&self, k: usize) -> bool {
        !self.console_lanes && !self.together.contains(&self.left[k].block)
    }

    fn steady(&self, k: usize, more: &[usize]) -> bool {
        let p = self.x.p;
        let n = p.blocks.len();
        let site = &self.left[k];
        let Exit::Jump(first) = p.blocks[site.block].exit else {
            return false;
        };
        let meets: Vec<usize> = self.meets.iter().chain(more).copied().filter(|&m| site.region[m]).collect();
        meets.iter().all(|&m| {
            let mut seen = vec![false; n];
            let mut stack = p.blocks[m].exit.successors().to_vec();
            while let Some(x) = stack.pop() {
                if x == m {
                    return false;
                }
                if seen[x] || !site.region[x] {
                    continue;
                }
                seen[x] = true;
                stack.extend(p.blocks[x].exit.successors());
            }
            let mut seen = vec![false; n];
            let mut stack = vec![first];
            while let Some(x) = stack.pop() {
                if x == m || seen[x] {
                    continue;
                }
                if !site.region[x] || p.blocks[x].exit.successors().is_empty() {
                    return false;
                }
                seen[x] = true;
                stack.extend(p.blocks[x].exit.successors());
            }
            true
        })
    }

    fn set(&mut self, v: Option<Value>, val: Val) {
        if let Some(v) = v {
            self.vals.insert(v, val);
        }
    }

    fn write(&mut self, inst: &Inst, reg: Reg, x: V, guard: Option<V>) {
        let x = match (Self::sdwa_dst(inst), reg) {
            (Some((sel, unused)), Reg::V(_)) => self.place_bits(inst, reg, x, sel, unused),
            _ => x,
        };
        self.write_placed(inst, reg, x, guard);
    }

    fn write_placed(&mut self, inst: &Inst, reg: Reg, x: V, guard: Option<V>) {
        if let Some(values) = &mut self.capture {
            values.push(x);
            return;
        }
        let Some(new) = inst.write(reg) else { return };
        let free = std::mem::replace(&mut self.free_on, false);
        if free && matches!(reg, Reg::V(_)) {
            self.free.insert(new, x);
        }
        let x = match (guard, reg) {
            (Some(g), Reg::V(_)) => {
                let old = self.kept(inst, reg, false);
                self.s.m.select(self.cur, g, x, old)
            }
            _ => x,
        };
        self.free_on = free;
        self.vals.insert(new, Val::I32(x));
    }

    fn kept(&mut self, inst: &Inst, reg: Reg, float: bool) -> V {
        let o = inst.read(reg);
        let read = o.is_some_and(|o| self.read_phis.contains(&o));
        let old = match o.map(|o| if float { self.float_of(o) } else { self.i32_of(o) }) {
            Some(Ok(o)) => o,
            _ if float => self.s.m.f32(0),
            _ => self.s.m.i32(0),
        };
        if let Some(o) = o.filter(|_| !read) {
            self.read_phis.remove(&o);
        }
        old
    }

    fn sdwa_dst(inst: &Inst) -> Option<(u8, u8)> {
        let Fields::Valu(v) = &inst.fields else {
            return None;
        };
        let s = v.sdwa?;
        (s.dst_sel < 6).then_some((s.dst_sel, s.dst_unused))
    }

    fn place_bits(&mut self, inst: &Inst, reg: Reg, x: V, sel: u8, unused: u8) -> V {
        let c = self.cur;
        let (width, at) = if sel < 4 {
            (8u32, 8 * u32::from(sel))
        } else {
            (16, 16 * u32::from(sel - 4))
        };
        let left = self.s.m.i32(32 - width);
        let t = self.s.m.bin(c, Bin::Shl, x, left);
        let right = self.s.m.i32(32 - width - at);
        if unused == 1 {
            return self.s.m.bin(c, Bin::AShr, t, right);
        }
        let field = self.s.m.bin(c, Bin::LShr, t, right);
        if unused != 2 {
            return field;
        }
        let old = match inst.read(reg).map(|o| self.i32_of(o)) {
            Some(Ok(o)) => o,
            _ => self.s.m.i32(0),
        };
        let keep = self.s.m.i32(!((((1u64 << width) - 1) as u32) << at));
        let old = self.s.m.bin(c, Bin::And, old, keep);
        self.s.m.bin(c, Bin::Or, old, field)
    }

    fn float_scale(&mut self, f: V, omod: u8) -> V {
        if omod == 0 {
            return f;
        }
        let factor = [1.0f32, 2.0, 4.0, 0.5][usize::from(omod)];
        let c = self.s.m.f32(factor.to_bits());
        self.s.m.bin(self.cur, Bin::Mul, f, c)
    }

    fn write_f(&mut self, inst: &Inst, f: V, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let mut f = f;
        if v.omod != 0
            && !(inst.name() == "v_med3_f32"
                && (self.float_mode.ieee == IeeeMode::Fixed(true) || self.ieee.reads.contains(&self.cur_site)))
        {
            f = self.float_scale(f, v.omod);
        }
        if v.clamp {
            f = self.unary(7, f);
        }
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return Err("a float result outside a VGPR");
        };
        let reg = Reg::V(reg);
        match (guard, Self::sdwa_dst(inst), inst.write(reg)) {
            (None, None, Some(new)) => {
                let x = self.as_int(f);
                self.write(inst, reg, x, None);
                self.floats.insert(new, f);
            }
            (Some(g), None, Some(new)) => {
                let free = std::mem::replace(&mut self.free_on, false);
                if free {
                    let x = self.as_int(f);
                    self.free.insert(new, x);
                }
                let old = self.kept(inst, reg, true);
                let picked = self.s.m.select(self.cur, g, f, old);
                let x = self.as_int(picked);
                self.free_on = free;
                self.vals.insert(new, Val::I32(x));
                self.floats.insert(new, picked);
            }
            _ => {
                let x = self.as_int(f);
                self.write(inst, reg, x, guard);
            }
        }
        Ok(())
    }

    fn write_i(&mut self, inst: &Inst, x: V, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        if v.clamp || v.omod != 0 {
            return Err("integer output modifiers");
        }
        match v.dst {
            Some(Operand::Vector { reg, .. }) => self.write(inst, Reg::V(reg), x, guard),
            Some(Operand::Scalar { code, .. }) => self.write(inst, Reg::S(code), x, None),
            _ => return Err("a result without a register"),
        }
        Ok(())
    }

    fn begin_guarded(&mut self, guard: Option<V>) -> Option<(usize, usize)> {
        let g = guard?;
        let (then, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(self.cur, Term::CondBr(g, then, join));
        let head = self.cur;
        self.cur = then;
        Some((head, join))
    }

    fn end_guarded(&mut self, at: Option<(usize, usize)>, values: &[(V, V)]) -> Vec<V> {
        let Some((head, join)) = at else {
            return values.iter().map(|v| v.0).collect();
        };
        let then = self.cur;
        self.s.m.terminate(then, Term::Br(join));
        self.cur = join;
        values
            .iter()
            .map(|&(inside, outside)| {
                let ty = self.s.m.type_of(inside);
                let phi = self.s.m.phi(join, ty);
                self.s.m.set_phi(phi, vec![(inside, then), (outside, head)]);
                phi
            })
            .collect()
    }

    fn cross_lane(&mut self, quad: bool) -> Result<(), Why> {
        if self.s.mesh.is_some() {
            return Err("a cross-lane operation in a mesh shader");
        }
        if self.s.threads.is_none() && !(quad && self.s.pixel) {
            return Err("a cross-lane operation outside compute");
        }
        debug_assert!(self.s.threads.is_none() || self.console_lanes);
        self.s.flags |= flags::WAVE_OPS;
        Ok(())
    }

    fn thread_id(&mut self, c: u8) -> Val {
        if !self.console_lanes && !self.s.flat_group() {
            return self.compute_id("threadIdInGroup.i32", 95, c);
        }
        let [x, y, _] = self.s.threads.expect("compute");
        let e = self.s.entry;
        let i32t = self.s.t.i32;
        if !self.console_lanes {
            let f = self.s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            let (xk, yk, xy) = (self.s.m.i32(x), self.s.m.i32(y), self.s.m.i32(x * y));
            return Val::I32(match c {
                0 => self.s.m.bin(e, Bin::URem, f, xk),
                1 => {
                    let t = self.s.m.bin(e, Bin::UDiv, f, xk);
                    self.s.m.bin(e, Bin::URem, t, yk)
                }
                _ => self.s.m.bin(e, Bin::UDiv, f, xy),
            });
        }
        if self.halves.is_some() {
            let f = self.console_thread();
            self.s.flags |= flags::WAVE_OPS;
            let (xk, yk, xy) = (self.s.m.i32(x), self.s.m.i32(y), self.s.m.i32(x * y));
            return Val::I32(match c {
                0 => self.s.m.bin(e, Bin::URem, f, xk),
                1 => {
                    let t = self.s.m.bin(e, Bin::UDiv, f, xk);
                    self.s.m.bin(e, Bin::URem, t, yk)
                }
                _ => self.s.m.bin(e, Bin::UDiv, f, xy),
            });
        }
        let flat = self.s.op(
            e,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let first = self.s.op(
            e,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[flat],
        );
        let wave = self.s.wave_size.expect("set with console lanes");
        let mask = self.s.m.i32(!(wave - 1));
        let base = self.s.m.bin(e, Bin::And, first, mask);
        let lane = self.lane_index();
        let f = self.s.m.bin(e, Bin::Add, base, lane);
        self.s.flags |= flags::WAVE_OPS;
        let (xk, yk, xy) = (self.s.m.i32(x), self.s.m.i32(y), self.s.m.i32(x * y));
        Val::I32(match c {
            0 => self.s.m.bin(e, Bin::URem, f, xk),
            1 => {
                let t = self.s.m.bin(e, Bin::UDiv, f, xk);
                self.s.m.bin(e, Bin::URem, t, yk)
            }
            _ => self.s.m.bin(e, Bin::UDiv, f, xy),
        })
    }

    fn mesh_prologue(&mut self, mut mesh: super::shader::Mesh) -> Result<(), Why> {
        let threads = self.s.threads.expect("mesh")[0];
        if mesh.topology != 2 {
            return Err("a mesh shader not drawing triangles");
        }
        if threads > 128 || mesh.max_vertices > 256 || mesh.max_primitives > 256 {
            return Err("a mesh shader beyond the host's limits");
        }
        use super::container::{MESH_OUTPUT_LIMIT, mesh_output_bytes};
        let (outputs, prims) = (&self.s.outputs, &self.s.prims);
        let fits = |m: super::shader::Mesh| {
            mesh_output_bytes(outputs, prims, m.max_vertices, m.max_primitives) <= MESH_OUTPUT_LIMIT
        };
        let tight = mesh_thread_bounds() && threads != 0 && self.s.threads == Some([threads, 1, 1]);
        if let Some(most) = mesh_vertices()
            && most < mesh.max_vertices
        {
            mesh.max_vertices = most;
            self.s.mesh = Some(mesh);
        }
        let (clamped, changed) = tighten_mesh(mesh, threads, tight, fits);
        if changed {
            mesh = clamped;
            self.s.mesh = Some(mesh);
        }
        if self.mesh_exact_live() {
            return Ok(());
        }
        let e = self.s.entry;
        let void = self.s.t.void;
        let (v, p) = (
            self.s.m.i32(mesh.max_vertices),
            self.s.m.i32(mesh.max_primitives),
        );
        self.s
            .op(e, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[v, p]);
        let flat = self.mesh_thread();
        let z = self.s.m.i32(0);
        let passes = mesh.max_primitives.div_ceil(threads.max(1));
        for pass in 0..passes {
            let index = if pass == 0 {
                flat
            } else {
                let past = self.s.m.i32(pass * threads);
                self.s.m.bin(self.cur, Bin::Add, flat, past)
            };
            let guard = ((pass + 1) * threads > mesh.max_primitives)
                .then(|| self.s.m.cmp(self.cur, pred::IULT, index, p));
            let at = self.begin_guarded(guard);
            self.s.op(
                self.cur,
                "emitIndices",
                Attr::NoUnwind,
                void,
                169,
                &[index, z, z, z],
            );
            self.end_guarded(at, &[]);
        }
        Ok(())
    }

    fn mesh_thread(&mut self) -> V {
        if let Some(f) = self.flat {
            return f;
        }
        let e = self.s.entry;
        let f = self.s.op(
            e,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            self.s.t.i32,
            96,
            &[],
        );
        self.flat = Some(f);
        f
    }

    fn wave(&self) -> u32 {
        if self.x.native.wave64 { 64 } else { 32 }
    }

    fn lane_index(&mut self) -> V {
        if self.s.mesh.is_some() {
            let f = self.mesh_thread();
            let m = self.s.m.i32(self.wave() - 1);
            return self.s.m.bin(self.s.entry, Bin::And, f, m);
        }
        self.s.op(
            self.cur,
            "waveGetLaneIndex",
            Attr::ReadOnly,
            self.s.t.i32,
            111,
            &[],
        )
    }

    fn quad_pick(&mut self, x: V, src: V) -> V {
        self.s.flags |= flags::WAVE_OPS;
        let c = self.cur;
        let three = self.s.m.i32(3);
        let q = self.s.m.bin(c, Bin::And, src, three);
        let mut r = x;
        for n in 0..4 {
            let kn = self.s.m.i32(n);
            let read = self.s.op(
                c,
                "quadReadLaneAt.i32",
                Attr::NoUnwind,
                self.s.t.i32,
                122,
                &[x, kn],
            );
            let is = self.s.m.cmp(c, pred::EQ, q, kn);
            r = self.s.m.select(c, is, read, r);
        }
        r
    }

    fn quad_read(&mut self, x: V, pick: [u32; 4], v: Option<Value>) -> V {
        self.s.flags |= flags::WAVE_OPS;
        let (c, x) = match v {
            Some(v) if whole_quad_reads() => self.quad_whole_at(v, x),
            _ => (self.cur, x),
        };
        let i32t = self.s.t.i32;
        if pick.iter().all(|&q| q == pick[0]) {
            let k = self.s.m.i32(pick[0]);
            return self.s.op(c, "quadReadLaneAt.i32", Attr::NoUnwind, i32t, 122, &[x, k]);
        }
        let by: [u32; 4] = std::array::from_fn(|p| pick[p] ^ p as u32);
        let mut across = [None; 4];
        across[0] = Some(x);
        for &d in &by {
            if across[d as usize].is_none() {
                let op = self.s.m.i8(d as u8 - 1);
                across[d as usize] = Some(self.s.op(c, "quadOp.i32", Attr::NoUnwind, i32t, 123, &[x, op]));
            }
        }
        let read = |d: u32| across[d as usize].expect("made above");
        if by.iter().all(|&d| d == by[0]) {
            return read(by[0]);
        }
        let pos = self.quad_position();
        let mut r = read(by[0]);
        for p in 1..4u32 {
            if by[p as usize] != by[0] {
                let kp = self.s.m.i32(p);
                let is = self.s.m.cmp(c, pred::EQ, pos, kp);
                r = self.s.m.select(c, is, read(by[p as usize]), r);
            }
        }
        r
    }

    fn quad_whole_at(&mut self, v: Value, x: V) -> (usize, V) {
        let whole = self.quad_whole.get_or_insert_with(|| quad_blocks(self.x.st));
        let together = |b: usize| whole.as_ref().is_some_and(|w| w.get(b).copied().unwrap_or(false));
        if together(self.cur_ir) {
            return (self.cur, x);
        }
        let at = match self.def_block.get(&v) {
            None => self.s.entry,
            Some(&d) if together(d) => match self.tail[d] {
                Some(t) => t,
                None => return (self.cur, x),
            },
            Some(_) => return (self.cur, x),
        };
        match self.vals.get(&v) {
            Some(&Val::I32(y)) => (at, y),
            Some(&Val::Bit(b)) => {
                let i32t = self.s.t.i32;
                (at, self.s.m.cast(at, Cast::ZExt, b, i32t))
            }
            _ => (self.cur, x),
        }
    }

    fn quad_lanes(&mut self, v: Value, x: V) -> [V; 3] {
        self.s.flags |= flags::WAVE_OPS;
        let every = self.quad_every.get_or_insert_with(|| all_lane_blocks(self.x.st)).clone();
        let runs = |b: usize| every.as_ref().is_some_and(|e| e.get(b).copied().unwrap_or(false));
        let mut at = if runs(self.cur_ir) {
            self.cur
        } else {
            match self.def_block.get(&v) {
                None => self.s.entry,
                Some(&d) if runs(d) => self.tail[d].unwrap_or(self.cur),
                Some(_) => self.cur,
            }
        };
        let i32t = self.s.t.i32;
        let x = if at == self.cur {
            x
        } else {
            match self.vals.get(&v) {
                Some(&Val::I32(y)) => y,
                Some(&Val::Bit(b)) => self.s.m.cast(at, Cast::ZExt, b, i32t),
                _ => {
                    at = self.cur;
                    x
                }
            }
        };
        let lane = self.s.op(at, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let not3 = self.s.m.i32(!3);
        let first = self.s.m.bin(at, Bin::And, lane, not3);
        let mut r = [x; 3];
        for (k, slot) in r.iter_mut().enumerate() {
            let src = if k == 0 {
                first
            } else {
                let kk = self.s.m.i32(k as u32);
                self.s.m.bin(at, Bin::Or, first, kk)
            };
            *slot = self.s.op(at, "waveReadLaneAt.i32", Attr::NoUnwind, i32t, 117, &[x, src]);
        }
        r
    }

    fn quad_position(&mut self) -> V {
        if let Some(p) = self.quad_pos {
            return p;
        }
        let e = self.s.entry;
        let i32t = self.s.t.i32;
        let lane = self.s.op(e, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let mut pos = self.s.m.i32(0);
        for n in 1..4 {
            let kn = self.s.m.i32(n);
            let theirs = self.s.op(e, "quadReadLaneAt.i32", Attr::NoUnwind, i32t, 122, &[lane, kn]);
            let is = self.s.m.cmp(e, pred::EQ, theirs, lane);
            pos = self.s.m.select(e, is, kn, pos);
        }
        self.quad_pos = Some(pos);
        pos
    }

    fn quad_live(&mut self, v: Value) -> Result<V, Why> {
        if let Some(&q) = self.quad_live.get(&v) {
            return Ok(q);
        }
        let t = self.s.m.bool(true);
        let at = self.def_block.get(&v).copied();
        if !self.s.pixel || at != Some(self.cur_ir) || !quad_live_on() {
            return Ok(t);
        }
        if KILLS_GO_ON.get() {
            if self.quad_live_on.insert(v) {
                LIVE_QUADS.with(|n| n.set([n.get()[0], n.get()[1] + 1]));
            }
            return Ok(t);
        }
        let whole = self.quad_whole.get_or_insert_with(|| quad_blocks(self.x.st));
        let live = self.x.st.masks.get(&v).copied();
        let (true, Some(live)) = (whole.as_ref().is_some_and(|w| w[self.cur_ir]), live) else {
            if self.quad_live_on.insert(v) {
                LIVE_QUADS.with(|n| n.set([n.get()[0], n.get()[1] + 1]));
            }
            return Ok(t);
        };
        let c = self.cur;
        let own = self.boolean(live, c)?;
        self.s.flags |= flags::WAVE_OPS;
        let helper = self.s.op(c, "isHelperLane.i1", Attr::ReadOnly, self.s.t.i1, 221, &[]);
        let not_helper = self.s.m.bin(c, Bin::Xor, helper, t);
        let own = self.s.m.bin(c, Bin::And, own, not_helper);
        let own = self.s.m.cast(c, Cast::ZExt, own, self.s.t.i32);
        let mut any = own;
        for n in 0..4 {
            let kn = self.s.m.i32(n);
            let read = self.s.op(c, "quadReadLaneAt.i32", Attr::NoUnwind, self.s.t.i32, 122, &[own, kn]);
            any = self.s.m.bin(c, Bin::Or, any, read);
        }
        let z = self.s.m.i32(0);
        let q = self.s.m.cmp(c, pred::NE, any, z);
        LIVE_QUADS.with(|n| n.set([n.get()[0] + 1, n.get()[1]]));
        self.quad_live.insert(v, q);
        Ok(q)
    }

    fn helper_reads_own(&mut self, own: V, first: V) -> V {
        if !self.s.pixel {
            return first;
        }
        let c = self.cur;
        let helper = self.s.op(c, "isHelperLane.i1", Attr::ReadOnly, self.s.t.i1, 221, &[]);
        self.s.m.select(c, helper, own, first)
    }

    fn first_lane(&mut self, x: V, guard: Option<V>) -> (V, V) {
        let c = self.cur;
        let i32t = self.s.t.i32;
        self.s.flags |= flags::WAVE_OPS;
        let first = self.s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[x]);
        let Some(g) = guard else {
            return (first, self.s.m.bool(true));
        };
        let four = self.s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let r = self.s.op(c, "waveActiveBallot", Attr::NoUnwind, four, 116, &[g]);
        let (lo, hi) = (self.s.m.extract(c, r, 0), self.s.m.extract(c, r, 1));
        let (z, k32) = (self.s.m.i32(0), self.s.m.i32(32));
        let flo = self.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[lo]);
        let fhi = self.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[hi]);
        let fhi = self.s.m.bin(c, Bin::Add, fhi, k32);
        let in_lo = self.s.m.cmp(c, pred::NE, lo, z);
        let in_hi = self.s.m.cmp(c, pred::NE, hi, z);
        let any = self.s.m.bin(c, Bin::Or, in_lo, in_hi);
        let lane = self.s.m.select(c, in_lo, flo, fhi);
        let me = if LANE_PAIRS.get() { z } else { self.s.op(c, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]) };
        let lane = self.s.m.select(c, any, lane, me);
        let at = self.read_lane(x, lane);
        (self.s.m.select(c, any, at, first), any)
    }

    fn read_lane(&mut self, x: V, lane: V) -> V {
        self.s.op(
            self.cur,
            "waveReadLaneAt.i32",
            Attr::NoUnwind,
            self.s.t.i32,
            117,
            &[x, lane],
        )
    }

    fn lane_reads(&mut self, inst: &Inst, x: V, lane: V) -> V {
        let b = self.cur_ir;
        if let Some(&r) = self.lane_batch.get(&(b, inst.machine.offset)) {
            return r;
        }
        let (first, per) = self.batch_slots.expect("checked by the caller");
        let insts = &self.x.p.blocks[b].insts;
        let at = insts.iter().position(|q| std::ptr::eq(q, inst)).unwrap_or(insts.len());
        let mut batch: Vec<(usize, V)> = vec![(inst.machine.offset, x)];
        let src0 = self.src0.take();
        for (j, q) in insts.iter().enumerate().skip(at + 1) {
            if batch.len() as u32 == per {
                break;
            }
            let in_section = self.sections.get(&b).is_some_and(|m| m.iter().any(|(&s, sec)| j >= s && j <= sec.end));
            if q.name() != "v_readlane_b32" || in_section {
                continue;
            }
            if let (Ok(xq), Ok(lq)) = (self.src(q, 0), self.src(q, 1))
                && lq == lane
            {
                batch.push((q.machine.offset, xq));
            }
        }
        self.src0 = src0;
        let e = self.s.entry;
        let thread = self.console_thread();
        let six = self.s.m.i32(6);
        let wave = self.s.m.bin(e, Bin::LShr, thread, six);
        let n = self.s.m.i32(per);
        let skip = self.s.m.bin(e, Bin::Mul, wave, n);
        let k0 = self.s.m.i32(first);
        let base = self.s.m.bin(e, Bin::Add, k0, skip);
        let cl = self.console_lane();
        let is = self.s.m.cmp(self.cur, pred::EQ, cl, lane);
        let lds = self.s.lds();
        let guarded = self.begin_guarded(Some(is));
        for (k, &(_, v)) in batch.iter().enumerate() {
            let kk = self.s.m.i32(k as u32);
            let index = self.s.m.bin(self.cur, Bin::Add, base, kk);
            let ptr = self.s.m.element(self.cur, lds, index);
            self.s.m.store(self.cur, ptr, v);
        }
        self.end_guarded(guarded, &[]);
        let c = self.cur;
        self.group_sync(c);
        let mut mine = x;
        for (k, &(offset, _)) in batch.iter().enumerate() {
            let kk = self.s.m.i32(k as u32);
            let index = self.s.m.bin(c, Bin::Add, base, kk);
            let ptr = self.s.m.element(c, lds, index);
            let r = self.s.m.load(c, ptr);
            self.lane_batch.insert((b, offset), r);
            if k == 0 {
                mine = r;
            }
        }
        self.group_sync(c);
        mine
    }

    fn value_writers(&self) -> &HashMap<Value, (usize, usize)> {
        self.value_writers.get_or_init(|| {
            let total: usize = self.x.p.blocks.iter().map(|b| b.insts.len()).sum();
            let mut map = HashMap::with_capacity(total);
            for (bi, block) in self.x.p.blocks.iter().enumerate() {
                for (ii, inst) in block.insts.iter().enumerate() {
                    for &(_, v) in &inst.writes {
                        map.entry(v).or_insert((bi, ii));
                    }
                }
            }
            map
        })
    }

    fn packed_word_channels(
        &self,
        site: (usize, usize),
        inst: &Inst,
        reg: u8,
    ) -> Option<[Value; 4]> {
        if let Some(&cached) = self.packed_word_memo.borrow().get(&site) {
            return cached;
        }
        let writers = self.value_writers();
        let writer = |v: Value| {
            writers
                .get(&v)
                .map(|&(b, i)| &self.x.p.blocks[b].insts[i])
        };
        let is_plain_valu = |f: &crate::gfx10::Valu| {
            f.neg == 0
                && f.abs == 0
                && f.neg_hi == 0
                && f.opsel == 0
                && f.opsel_hi == 0
                && !f.clamp
                && f.omod == 0
                && f.sdwa.is_none()
                && f.dpp.is_none()
        };
        let source = |mut v: Value| {
            for _ in 0..8 {
                let Some(w) = writer(v) else { return v };
                let Fields::Valu(f) = &w.fields else { return v };
                if !is_plain_valu(f) {
                    return v;
                }
                match (w.name(), f.src.first()) {
                    ("v_mov_b32", Some(&Operand::Vector { reg, .. })) => match w.read(Reg::V(reg)) {
                        Some(from) => v = from,
                        None => return v,
                    },
                    _ => return v,
                }
            }
            v
        };
        let ans = (|| {
            let channels = [
                inst.read(Reg::V(reg))?,
                inst.read(Reg::V(reg.checked_add(1)?))?,
                inst.read(Reg::V(reg.checked_add(2)?))?,
                inst.read(Reg::V(reg.checked_add(3)?))?,
            ];
            let first = source(channels[0]);
            for &ch in &channels[1..] {
                if source(ch) != first {
                    return None;
                }
            }
            const ASSEMBLY: [&str; 7] = [
                "v_or_b32",
                "v_or3_b32",
                "v_lshl_or_b32",
                "v_and_or_b32",
                "v_bfi_b32",
                "v_perm_b32",
                "v_alignbit_b32",
            ];
            let def = writer(first)?;
            let Fields::Valu(df) = &def.fields else {
                return None;
            };
            (ASSEMBLY.contains(&def.name()) && is_plain_valu(df)).then_some(channels)
        })();
        self.packed_word_memo.borrow_mut().insert(site, ans);
        ans
    }

    fn descriptor_leaf_info(&self, s: &Source) -> Option<(usize, Option<u32>)> {
        match s {
            Source::Loaded { load, first } | Source::Fetched { load, first } => self
                .scalar
                .get(load)
                .map(|a| (a.param, a.dynamic.is_none().then_some(a.offset + 4 * u32::from(*first)))),
            _ => None,
        }
    }

    fn has_other_float_image_use(&self, src: &Source, current: (usize, usize)) -> bool {
        let leaf_may_alias = |a: Option<(usize, Option<u32>)>, b: Option<(usize, Option<u32>)>, is_uav: bool| match (a, b) {
            (Some((pa, Some(oa))), Some((pb, Some(ob)))) if pa == pb => oa == ob,
            (Some((pa, _)), Some((pb, _))) if pa == pb => true,
            (Some(_), Some(_)) => is_uav,
            _ => true,
        };
        let src_leaves = src.leaves();
        let float_uses = self.float_image_uses.get_or_init(|| {
            let mut out = Vec::new();
            for d in &self.x.res.descriptors {
                if d.role != Role::Resource {
                    continue;
                }
                let i = &self.x.p.blocks[d.site.0].insts[d.site.1];
                let (is_float, is_uav) = match &i.fields {
                    Fields::Image { data, dmask, d16, .. } => {
                        let name = i.name();
                        if name.starts_with("image_sample") || name.starts_with("image_gather") {
                            (true, false)
                        } else if name.starts_with("image_load") {
                            let uav = self.used_kind(&d.source).is_some_and(|u| u.kind == ResourceType::Uav);
                            (*d16 || !self.image_load_read_as_int(i), uav)
                        } else if name.starts_with("image_store") {
                            let float_store = if *d16 || *dmask != 0xF {
                                true
                            } else if let Operand::Vector { reg, .. } = *data {
                                self.packed_word_channels(d.site, i, reg).is_none()
                            } else {
                                true
                            };
                            (float_store, true)
                        } else {
                            let uav = self.used_kind(&d.source).is_some_and(|u| u.kind == ResourceType::Uav);
                            (*d16, uav)
                        }
                    }
                    _ => (false, false),
                };
                if !is_float {
                    continue;
                }
                let infos: Vec<_> = d
                    .source
                    .leaves()
                    .into_iter()
                    .map(|leaf| self.descriptor_leaf_info(leaf))
                    .collect();
                out.push((d.site, is_uav, infos));
            }
            out
        });
        let src_infos: Vec<_> = src_leaves
            .into_iter()
            .map(|leaf| self.descriptor_leaf_info(leaf))
            .collect();
        float_uses.iter().any(|(site, is_uav, d_infos)| {
            *site != current
                && src_infos
                    .iter()
                    .any(|&a| d_infos.iter().any(|&b| leaf_may_alias(a, b, *is_uav)))
        })
    }

    fn packed_word(&self, inst: &Inst, site: (usize, usize), src: &Source, reg: u8) -> Option<[Value; 4]> {
        let channels = self.packed_word_channels(site, inst, reg)?;
        if self.has_other_float_image_use(src, site) {
            return None;
        }
        Some(channels)
    }

    fn float_of(&mut self, v: Value) -> Result<V, Why> {
        if let Some(&f) = self.floats.get(&v) {
            return Ok(f);
        }
        let x = self.i32_of(v)?;
        Ok(self.as_float(x))
    }

    fn vgprs(&mut self, inst: &Inst, op: &Operand, n: u8) -> Result<Vec<V>, Why> {
        let Operand::Vector { reg, .. } = *op else {
            return Err("a vector operand");
        };
        (0..n)
            .map(|k| {
                let v = inst.read(Reg::V(reg + k)).ok_or("an unread operand")?;
                self.i32_of(v)
            })
            .collect()
    }

    fn first_thread_init(
        &mut self,
        b: usize,
        i: usize,
        addr: Option<&Operand>,
        data: &[Operand],
        elements: &[(u32, u32)],
    ) -> Option<(V, Vec<(u32, u32)>)> {
        let StageIo::Cs(cs) = self.x.native.io else { return None };
        let p = self.x.p;
        let insts = &p.blocks[b].insts;
        let j = (0..i).rev().find(|&j| insts[j].write(Reg::S(EXEC)).is_some())?;
        let Fields::Valu(cmp) = &insts[j].fields else { return None };
        if insts[j].name() != "v_cmpx_eq_u32" {
            return None;
        }
        let place = match cmp.src.as_slice() {
            [Operand::Const(128), Operand::Vector { reg, .. }] | [Operand::Vector { reg, .. }, Operand::Const(128)] => {
                insts[j].read(Reg::V(*reg))?
            }
            _ => return None,
        };
        let input = |v: Value| {
            p.inputs.iter().find(|i| i.1 == v).and_then(|i| match i.0 {
                Reg::V(c @ 0..=2) => u8::try_from(c).ok(),
                _ => None,
            })
        };
        let mut parts: Vec<u8> = Vec::new();
        let mut open = vec![place];
        while let Some(v) = open.pop() {
            if let Some(c) = input(v) {
                parts.push(c);
                continue;
            }
            let made = p.blocks.iter().flat_map(|blk| &blk.insts).find(|k| k.writes.iter().any(|w| w.1 == v))?;
            let Fields::Valu(or) = &made.fields else { return None };
            if made.name() != "v_or_b32" || or.sdwa.is_some() || or.dpp.is_some() {
                return None;
            }
            for op in &or.src {
                let Operand::Vector { reg, .. } = op else { return None };
                open.push(made.read(Reg::V(*reg))?);
            }
            if parts.len() + open.len() > 3 {
                return None;
            }
        }
        if (0..3u8).any(|c| cs.threads[usize::from(c)] > 1 && !parts.contains(&c)) {
            return None;
        }
        let constant = |op: &Operand| -> Option<u32> {
            let Operand::Vector { reg, .. } = *op else { return None };
            let k = (j + 1..i).rev().find(|&k| insts[k].write(Reg::V(reg)).is_some())?;
            let Fields::Valu(mov) = &insts[k].fields else { return None };
            if insts[k].name() != "v_mov_b32" || mov.sdwa.is_some() || mov.dpp.is_some() {
                return None;
            }
            match mov.src.as_slice() {
                [Operand::Const(c)] => crate::resource::inline(*c),
                [Operand::Literal(x)] => Some(*x),
                _ => None,
            }
        };
        let at = constant(addr?)?;
        let mut out = Vec::new();
        for (e, &(off, w)) in elements.iter().enumerate() {
            if w != 1 {
                return None;
            }
            let bytes = at.checked_add(off)?;
            if bytes % 4 != 0 || bytes / 4 >= super::by_hash::lds_bytes(&self.x.native.code, &cs) / 4 {
                return None;
            }
            out.push((bytes, constant(data.get(e)?)?));
        }
        let flat = if self.console_lanes {
            self.s.flags |= flags::WAVE_OPS;
            self.console_thread()
        } else {
            let (e, i32t) = (self.s.entry, self.s.t.i32);
            self.s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[])
        };
        let (c, zero) = (self.cur, self.s.m.i32(0));
        Some((self.s.m.cmp(c, pred::EQ, flat, zero), out))
    }

    fn ds(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Ds {
            dst,
            addr,
            data,
            offset0,
            offset1,
            gds,
        } = &inst.fields
        else {
            unreachable!()
        };
        if *gds {
            return Err("GDS");
        }
        let name = inst.name();
        let guard = self.guard(b, i)?;
        let c = self.cur;
        let offset = u32::from(*offset0) | u32::from(*offset1) << 8;
        let dst_reg = match dst {
            Some(Operand::Vector { reg, .. }) => Some(*reg),
            _ => None,
        };
        if name == "ds_swizzle_b32" {
            let quad = quad_swizzle(offset);
            let mesh_quad = self.s.mesh.is_some() && quad;
            if !mesh_quad {
                self.cross_lane(quad)?;
            }
            let x = self.vgprs(inst, addr.as_ref().ok_or("a swizzle source")?, 1)?[0];
            let x = match guard {
                Some(g) if self.rules.swizzle_exec => {
                    let z = self.s.m.i32(0);
                    self.s.m.select(c, g, x, z)
                }
                _ => x,
            };
            if self.s.pixel && quad {
                let pick: [u32; 4] = std::array::from_fn(|p| {
                    let p = p as u32;
                    if offset & 0x8000 != 0 {
                        offset >> (2 * p) & 3
                    } else {
                        let (and, or, xor) = (offset & 3, offset >> 5 & 3, offset >> 10 & 3);
                        ((p & and) | or) ^ xor
                    }
                });
                let r = self.quad_read(x, pick, None);
                let reg = dst_reg.ok_or("a swizzle result")?;
                self.write(inst, Reg::V(reg), r, guard);
                return Ok(());
            }
            let lane = self.lane_index();
            let k = |l: &mut Self, v: u32| l.s.m.i32(v);
            let src = if offset & 0x8000 != 0 {
                let (three, one) = (k(self, 3), k(self, 1));
                let sel = self.s.m.bin(c, Bin::And, lane, three);
                let sh = self.s.m.bin(c, Bin::Shl, sel, one);
                let pattern = k(self, offset & 0xFF);
                let pick = self.s.m.bin(c, Bin::LShr, pattern, sh);
                let pick = self.s.m.bin(c, Bin::And, pick, three);
                let not3 = k(self, !3);
                let base = self.s.m.bin(c, Bin::And, lane, not3);
                self.s.m.bin(c, Bin::Or, base, pick)
            } else {
                let and = k(self, offset & 0x1F | !0x1F);
                let or = k(self, offset >> 5 & 0x1F);
                let xor = k(self, offset >> 10 & 0x1F);
                let t = self.s.m.bin(c, Bin::And, lane, and);
                let t = self.s.m.bin(c, Bin::Or, t, or);
                self.s.m.bin(c, Bin::Xor, t, xor)
            };
            let r = if mesh_quad {
                self.quad_pick(x, src)
            } else {
                self.read_lane(x, src)
            };
            let reg = dst_reg.ok_or("a swizzle result")?;
            self.write(inst, Reg::V(reg), r, guard);
            return Ok(());
        }
        if name == "ds_bpermute_b32" {
            self.cross_lane(false)?;
            let at = self.vgprs(inst, addr.as_ref().ok_or("a permute address")?, 1)?[0];
            let x = self.vgprs(inst, data.first().ok_or("a permute source")?, 1)?[0];
            let o = self.s.m.i32(offset);
            let at = self.s.m.bin(c, Bin::Add, at, o);
            let two = self.s.m.i32(2);
            let src = self.s.m.bin(c, Bin::LShr, at, two);
            let k31 = self.s.m.i32(31);
            let mut src = self.s.m.bin(c, Bin::And, src, k31);
            if self.wave() == 64 {
                let lane = self.lane_index();
                let k32 = self.s.m.i32(32);
                let half = self.s.m.bin(c, Bin::And, lane, k32);
                src = self.s.m.bin(c, Bin::Or, src, half);
            }
            let x = match guard {
                Some(g) => {
                    let z = self.s.m.i32(0);
                    self.s.m.select(c, g, x, z)
                }
                None => x,
            };
            let r = self.read_lane(x, src);
            let reg = dst_reg.ok_or("a permute result")?;
            self.write(inst, Reg::V(reg), r, guard);
            return Ok(());
        }
        if self.s.lds_dwords == 0 {
            return Err("LDS the program does not allocate");
        }
        let a = self.vgprs(inst, addr.as_ref().ok_or("an LDS address")?, 1)?[0];
        let idle = match guard {
            Some(g) if IDLE_LDS_READS.get() && name.starts_with("ds_read") => Some(g),
            _ => None,
        };
        let dword = |l: &mut Self, bytes: u32| -> V {
            let c = l.cur;
            let o = l.s.m.i32(bytes);
            let at = l.s.m.bin(c, Bin::Add, a, o);
            let two = l.s.m.i32(2);
            let mut index = l.s.m.bin(c, Bin::LShr, at, two);
            if let Some(g) = idle {
                let z = l.s.m.i32(0);
                index = l.s.m.select(c, g, index, z);
            }
            let lds = l.s.lds();
            l.s.m.element(c, lds, index)
        };
        let width = |n: &str| match n.rsplit('_').next() {
            Some("b64") => 2,
            Some("b96") => 3,
            Some("b128") => 4,
            _ => 1,
        };
        let pair = |n: &str| -> Vec<(u32, u32)> {
            let w = width(n);
            let scale = 4 * w * if n.contains("st64") { 64 } else { 1 };
            vec![
                (u32::from(*offset0) * scale, w),
                (u32::from(*offset1) * scale, w),
            ]
        };
        let base = name.trim_end_matches("_hi").trim_end_matches("_d16");
        let sub = match base {
            "ds_read_u8" | "ds_read_i8" | "ds_write_b8" => Some(8u32),
            "ds_read_u16" | "ds_read_i16" | "ds_write_b16" => Some(16),
            _ => None,
        };
        let sub = sub.filter(|_| {
            base == name
                || name.ends_with("_d16") && base.starts_with("ds_read")
                || name.ends_with("_d16_hi")
        });
        if let Some(bits) = sub {
            let p = dword(self, offset);
            let o = self.s.m.i32(offset);
            let at = self.s.m.bin(c, Bin::Add, a, o);
            let three = self.s.m.i32(3);
            let byte = self.s.m.bin(c, Bin::And, at, three);
            let sh = self.s.m.bin(c, Bin::Shl, byte, three);
            let mask = self.s.m.i32((1u32 << bits) - 1);
            if name.starts_with("ds_read") {
                let reg = dst_reg.ok_or("an LDS read result")?;
                let w = self.s.m.load(c, p);
                let x = self.s.m.bin(c, Bin::LShr, w, sh);
                let x = if base.contains("_i") {
                    let k = self.s.m.i32(32 - bits);
                    let x = self.s.m.bin(c, Bin::Shl, x, k);
                    self.s.m.bin(c, Bin::AShr, x, k)
                } else {
                    self.s.m.bin(c, Bin::And, x, mask)
                };
                let x = if base == name {
                    x
                } else {
                    let old = match inst.read(Reg::V(reg)) {
                        Some(v) => self.i32_of(v)?,
                        None => self.s.m.i32(0),
                    };
                    let half = self.s.m.i32(0xFFFF);
                    let x = self.s.m.bin(c, Bin::And, x, half);
                    let (x, keep) = if name.ends_with("_hi") {
                        let k16 = self.s.m.i32(16);
                        (self.s.m.bin(c, Bin::Shl, x, k16), half)
                    } else {
                        (x, self.s.m.i32(0xFFFF_0000))
                    };
                    let old = self.s.m.bin(c, Bin::And, old, keep);
                    self.s.m.bin(c, Bin::Or, old, x)
                };
                self.write(inst, Reg::V(reg), x, guard);
            } else {
                let mut x = self.vgprs(inst, data.first().ok_or("an LDS write")?, 1)?[0];
                if name != base {
                    let k16 = self.s.m.i32(16);
                    x = self.s.m.bin(c, Bin::LShr, x, k16);
                }
                let x = self.s.m.bin(c, Bin::And, x, mask);
                let x = self.s.m.bin(c, Bin::Shl, x, sh);
                let m = self.s.m.bin(c, Bin::Shl, mask, sh);
                let ones = self.s.m.i32(u32::MAX);
                let keep = self.s.m.bin(c, Bin::Xor, m, ones);
                use super::bitcode::Rmw;
                let at = self.begin_guarded(guard);
                self.s.m.atomic(self.cur, Rmw::And, p, keep);
                self.s.m.atomic(self.cur, Rmw::Or, p, x);
                self.end_guarded(at, &[]);
            }
            return Ok(());
        }
        if let Some(rest) = name.strip_prefix("ds_read") {
            if LANE_PAIRS.get() && super::by_hash::lane_pairs_lds(super::by_hash::current_hash()) {
                self.group_sync(self.cur);
            }
            let elements = if rest.starts_with('2') {
                pair(name)
            } else if matches!(rest, "_b32" | "_b64" | "_b96" | "_b128") {
                vec![(offset, width(name))]
            } else {
                return Err("an LDS read of bytes or halves");
            };
            let reg = dst_reg.ok_or("an LDS read result")?;
            let mut n = 0;
            for (off, w) in elements {
                for k in 0..w {
                    let p = dword(self, off + 4 * k);
                    let x = self.s.m.load(self.cur, p);
                    self.write(inst, Reg::V(reg + n), x, guard);
                    n += 1;
                }
            }
            return Ok(());
        }
        if let Some(rest) = name.strip_prefix("ds_write") {
            let elements = if rest.starts_with('2') {
                pair(name)
            } else if matches!(rest, "_b32" | "_b64" | "_b96" | "_b128") {
                vec![(offset, width(name))]
            } else {
                return Err("an LDS write of bytes or halves");
            };
            if let Some((first, constants)) = self.first_thread_init(b, i, addr.as_ref(), data, &elements) {
                let at = self.begin_guarded(Some(first));
                for (bytes, x) in constants {
                    let (index, x) = (self.s.m.i32(bytes / 4), self.s.m.i32(x));
                    let lds = self.s.lds();
                    let ptr = self.s.m.element(self.cur, lds, index);
                    self.s.m.store(self.cur, ptr, x);
                }
                self.end_guarded(at, &[]);
                return Ok(());
            }
            let mut stores = Vec::new();
            for (e, (off, w)) in elements.into_iter().enumerate() {
                let vals = self.vgprs(inst, data.get(e).ok_or("an LDS write")?, w as u8)?;
                for (k, x) in vals.into_iter().enumerate() {
                    stores.push((off + 4 * k as u32, x));
                }
            }
            let at = self.begin_guarded(guard);
            for (off, x) in stores {
                let p = dword(self, off);
                self.s.m.store(self.cur, p, x);
            }
            self.end_guarded(at, &[]);
            return Ok(());
        }
        let op = name
            .strip_prefix("ds_")
            .map(|n| n.replace("_rtn", ""))
            .ok_or("an LDS operation")?;
        use super::bitcode::Rmw;
        let rmw = match op.as_str() {
            "add_u32" => Some(Rmw::Add),
            "sub_u32" => Some(Rmw::Sub),
            "and_b32" => Some(Rmw::And),
            "or_b32" => Some(Rmw::Or),
            "xor_b32" => Some(Rmw::Xor),
            "min_i32" => Some(Rmw::Min),
            "max_i32" => Some(Rmw::Max),
            "min_u32" => Some(Rmw::UMin),
            "max_u32" => Some(Rmw::UMax),
            "wrxchg_b32" => Some(Rmw::Xchg),
            "cmpst_b32" | "max_f32" | "min_f32" => None,
            _ => return Err("an LDS operation"),
        };
        let v0 = self.vgprs(inst, data.first().ok_or("an LDS atomic")?, 1)?[0];
        let v1 = match data.get(1) {
            Some(d) => Some(self.vgprs(inst, d, 1)?[0]),
            None => None,
        };
        let old_reg = dst_reg.and_then(|r| inst.read(Reg::V(r)).map(|v| (r, v)));
        let outside = match old_reg {
            Some((_, v)) => self.i32_of(v).unwrap_or(self.s.m.i32(0)),
            None => self.s.m.i32(0),
        };
        let p = dword(self, offset);
        if let Some(max) = match op.as_str() {
            "max_f32" => Some(true),
            "min_f32" => Some(false),
            _ => None,
        } {
            let at = self.begin_guarded(guard);
            let r = self.lds_float_min_max(p, v0, max);
            let r = self.end_guarded(at, &[(r, outside)])[0];
            if let Some(reg) = dst_reg {
                self.write(inst, Reg::V(reg), r, None);
            }
            return Ok(());
        }
        let at = self.begin_guarded(guard);
        let r = match rmw {
            Some(Rmw::Add) if super::by_hash::current_lowering().exchanged_adds => self.lds_exchanged_add(p, v0),
            Some(op) => self.s.m.atomic(self.cur, op, p, v0),
            None => self
                .s
                .m
                .cmpxchg(self.cur, p, v0, v1.ok_or("an LDS compare")?),
        };
        let r = self.end_guarded(at, &[(r, outside)])[0];
        if let Some(reg) = dst_reg {
            self.write(inst, Reg::V(reg), r, None);
        }
        Ok(())
    }

    fn lds_exchanged_add(&mut self, p: V, data: V) -> V {
        let pre = self.cur;
        let init = self.s.m.load(pre, p);
        let (lp, exit) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(pre, Term::Br(lp));
        let i32t = self.s.t.i32;
        let old = self.s.m.phi(lp, i32t);
        let new = self.s.m.bin(lp, Bin::Add, old, data);
        let prev = self.s.m.cmpxchg(lp, p, old, new);
        let done = self.s.m.cmp(lp, pred::EQ, prev, old);
        self.s.m.set_phi(old, vec![(init, pre), (prev, lp)]);
        self.s.m.terminate(lp, Term::CondBr(done, exit, lp));
        self.cur = exit;
        old
    }

    fn lds_float_min_max(&mut self, p: V, data: V, max: bool) -> V {
        let pre = self.cur;
        let init = self.s.m.load(pre, p);
        let (lp, exit) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(pre, Term::Br(lp));
        let i32t = self.s.t.i32;
        let old = self.s.m.phi(lp, i32t);
        self.cur = lp;
        let new = self.lds_float_pick(old, data, max);
        let prev = self.s.m.cmpxchg(lp, p, old, new);
        let done = self.s.m.cmp(lp, pred::EQ, prev, old);
        self.s.m.set_phi(old, vec![(init, pre), (prev, lp)]);
        self.s.m.terminate(lp, Term::CondBr(done, exit, lp));
        self.cur = exit;
        old
    }

    fn lds_float_pick(&mut self, mem: V, data: V, max: bool) -> V {
        let c = self.cur;
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let (abs_mask, inf, quiet, zero) = (
            k(self, 0x7FFF_FFFF),
            k(self, 0x7F80_0000),
            k(self, 0x40_0000),
            k(self, 0),
        );
        let nan = |l: &mut Self, x: V| {
            let m = l.s.m.bin(c, Bin::And, x, abs_mask);
            l.s.m.cmp(c, pred::IUGT, m, inf)
        };
        let snan = |l: &mut Self, x: V| {
            let n = nan(l, x);
            let q = l.s.m.bin(c, Bin::And, x, quiet);
            let sig = l.s.m.cmp(c, pred::EQ, q, zero);
            l.s.m.bin(c, Bin::And, n, sig)
        };
        let key = |l: &mut Self, x: V| {
            let k31 = l.s.m.i32(31);
            let sign = l.s.m.bin(c, Bin::AShr, x, k31);
            let flip = l.s.m.bin(c, Bin::And, sign, abs_mask);
            l.s.m.bin(c, Bin::Xor, x, flip)
        };
        let (dk, mk) = (key(self, data), key(self, mem));
        let take = self
            .s
            .m
            .cmp(c, if max { pred::SGT } else { pred::SLT }, dk, mk);
        let r = self.s.m.select(c, take, data, mem);
        let (dn, mn) = (nan(self, data), nan(self, mem));
        let r = self.s.m.select(c, mn, data, r);
        let both = self.s.m.bin(c, Bin::And, dn, mn);
        let only_data = {
            let t = self.s.m.bool(true);
            let not_both = self.s.m.bin(c, Bin::Xor, both, t);
            self.s.m.bin(c, Bin::And, dn, not_both)
        };
        let r = self.s.m.select(c, only_data, mem, r);
        let qm = self.s.m.bin(c, Bin::Or, mem, quiet);
        let sm = snan(self, mem);
        let r = self.s.m.select(c, sm, qm, r);
        let qd = self.s.m.bin(c, Bin::Or, data, quiet);
        let sd = snan(self, data);
        self.s.m.select(c, sd, qd, r)
    }

    fn inst(&mut self, b: usize, i: usize) -> Result<(), Stop> {
        let inst: &'a Inst = &self.x.p.blocks[b].insts[i];
        let offset = inst.machine.offset;
        self.cur_inst = i;
        let name = inst.name();
        self.cur_site = (b, i);
        self.local_ok = name.starts_with("s_bcnt1_i32_")
            || name.starts_with("s_ff1_i32_")
            || name.starts_with("v_mbcnt_");
        self.mask_ok = match self.mask_data {
            MaskData::Console => true,
            MaskData::Host => {
                name.starts_with("s_bcnt1_i32_")
                    || name.starts_with("s_ff1_i32_")
                    || name.starts_with("v_mbcnt_")
                    || matches!(
                        name,
                        "s_cmp_eq_u32" | "s_cmp_lg_u32" | "s_cmp_eq_u64" | "s_cmp_lg_u64"
                    )
            }
            MaskData::None => self.uniform_test(inst),
        };
        let effect = matches!(inst.fields, Fields::Exp { .. })
            || matches!(inst.fields, Fields::Flat { .. }) && !name.starts_with("global_load_")
            || name.contains("store")
            || name.contains("atomic")
            || name == "s_barrier"
            || matches!(inst.fields, Fields::Ds { .. })
                && !(name.starts_with("ds_read")
                    || name.starts_with("ds_swizzle")
                    || name.contains("permute"));
        let load = !self.left.is_empty()
            && !effect
            && match &inst.fields {
                Fields::Smem { .. } | Fields::Buffer { .. } | Fields::Image { .. } => true,
                Fields::Flat { .. } => name.starts_with("global_load_"),
                Fields::Ds { .. } => name.starts_with("ds_read"),
                _ => false,
            };
        let live = if load {
            self.gone(b).map_err(|why| unsupported(offset, why))?.filter(|g| !g.ended).map(|g| g.live)
        } else {
            None
        };
        let mut lds_barrier = self.split_lds
            && matches!(inst.fields, Fields::Ds { .. })
            && !(name.starts_with("ds_swizzle") || name.contains("permute"))
            && self.lds_meet.as_ref().is_none_or(|(all, _)| all[b]);
        if lds_barrier {
            let left = self.lds_left.reads.contains(&(b, i));
            self.lds_counts[usize::from(left)] += 1;
            lds_barrier = !left;
        }
        let lds_wave_fence = !self.split_lds
            && self.x.native.stage == HwStage::Cs
            && self.s.threads.is_some()
            && self.s.lds_dwords > 0
            && matches!(inst.fields, Fields::Ds { .. })
            && !(name.starts_with("ds_swizzle") || name.contains("permute"))
            && intel_lds_fence();
        if live.is_none() || lds_barrier || lds_wave_fence {
            self.close_span();
        }
        if lds_barrier {
            self.meets.push(b);
            let mode = self.s.m.i32(MEETING_MODE);
            let void = self.s.t.void;
            self.s.op(self.cur, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
        } else if lds_wave_fence {
            let (fence, void) = (self.s.m.i32(8), self.s.t.void);
            self.s.op(self.cur, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
            #[cfg(test)]
            {
                self.lds_fences += 1;
            }
        }
        if let Some(live) = live {
            if bvh_fence_before(name, self.x.native) {
                self.memory_fence();
            }
            let r = match &inst.fields {
                Fields::Image { .. } if name.starts_with("image_bvh") => {
                    self.spanned(inst, live, |l| l.bvh(inst, b, i)).map_err(|why| unsupported(offset, why))?;
                    return Ok(());
                }
                Fields::Smem { .. } => self.spanned(inst, live, |l| l.smem(inst, (b, i))),
                Fields::Image { .. } => self.spanned(inst, live, |l| l.image(inst, b, i)),
                Fields::Buffer { .. } => self.spanned(inst, live, |l| l.buffer(inst, b, i)),
                Fields::Ds { .. } => self.spanned(inst, live, |l| l.ds(inst, b, i)),
                _ => self.spanned(inst, live, |l| l.flat(inst, b, i)),
            };
            if let Err(why) = r {
                for &(_, v) in &inst.writes {
                    self.vals.insert(v, Val::Missing(why));
                    self.floats.remove(&v);
                }
            }
            return Ok(());
        }
        if let Some(s) = super::sites::Synthetic::of(&inst.machine) {
            return self.synthetic(inst, b, i, s).map_err(|why| unsupported(offset, why));
        }
        if bvh_fence_before(name, self.x.native) {
            self.memory_fence();
        }
        let r = match &inst.fields {
            _ if self.made_of.evals.contains(&(b, i)) => self.make(inst, b, i),
            Fields::Sop { .. } => self.sop(inst),
            Fields::Sopp { .. } if name == "s_barrier" && self.no_barrier.contains(&b) => Ok(()),
            Fields::Sopp { .. } if name == "s_barrier" => {
                let mode = barrier_mode(barrier_fences_uav(
                    self.writes_uavs,
                    self.uav_fences.as_ref(),
                    (b, i),
                ));
                self.meets.push(b);
                let mode = self.s.m.i32(mode);
                let void = self.s.t.void;
                self.s
                    .op(self.cur, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
                Ok(())
            }
            Fields::Sopp { .. } => Ok(()),
            Fields::Smem { .. } => self.smem(inst, (b, i)),
            Fields::Valu(_) if name.starts_with("v_interp_") => self.interp(inst, (b, i)),
            Fields::Valu(_) => self.valu(inst, b, i),
            Fields::Vintrp { .. } => self.interp(inst, (b, i)),
            Fields::Image { .. } if name.starts_with("image_bvh") => {
                return self
                    .bvh(inst, b, i)
                    .map_err(|why| unsupported(offset, why));
            }
            Fields::Image { .. } => self.image(inst, b, i),
            Fields::Buffer { .. } => self.buffer(inst, b, i),
            Fields::Exp { .. } => self.export(b, i),
            Fields::Ds { .. } => self.ds(inst, b, i),
            Fields::Flat { .. } if name.starts_with("global_") => self.flat(inst, b, i),
            Fields::Flat { .. } => Err("flat memory"),
        };
        match r {
            Ok(()) => Ok(()),
            Err(why) if effect => Err(unsupported(offset, why)),
            Err(why) => {
                for &(_, v) in &inst.writes {
                    self.vals.insert(v, Val::Missing(why));
                    self.floats.remove(&v);
                }
                Ok(())
            }
        }
    }

    fn make(&mut self, inst: &'a Inst, b: usize, i: usize) -> Result<(), Why> {
        let guard = self.guard(b, i)?;
        let operands: Vec<u8> = match &inst.fields {
            Fields::Valu(v) => v
                .src
                .iter()
                .filter_map(|op| match *op {
                    Operand::Vector { reg, .. } => Some(reg),
                    _ => None,
                })
                .collect(),
            Fields::Buffer { addr: Operand::Vector { reg, dwords }, offen, idxen, .. } if *offen || *idxen => {
                (*reg..*reg + *dwords).collect()
            }
            Fields::Image { addr, .. } => addr
                .iter()
                .flat_map(|op| match *op {
                    Operand::Vector { reg, dwords } => reg..reg + dwords,
                    _ => 0..0,
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut own = Vec::new();
        for reg in operands {
            if let Some(y) = inst.read(Reg::V(reg))
                && let Some(&m) = self.made.get(&y)
                && !own.iter().any(|o: &(Value, Option<Val>, Option<V>)| o.0 == y)
            {
                own.push((y, self.vals.insert(y, Val::I32(m)), self.floats.remove(&y)));
            }
        }
        self.unguarded = true;
        let r = match &inst.fields {
            Fields::Valu(_) => self.valu(inst, b, i),
            Fields::Image { .. } => self.image(inst, b, i),
            _ => self.buffer(inst, b, i),
        };
        self.unguarded = false;
        for (y, val, float) in own {
            match val {
                Some(val) => self.vals.insert(y, val),
                None => self.vals.remove(&y),
            };
            match float {
                Some(float) => self.floats.insert(y, float),
                None => self.floats.remove(&y),
            };
        }
        r?;
        for &(reg, w) in &inst.writes {
            let Some(&Val::I32(x)) = self.vals.get(&w) else {
                return Err("a value made of scalars without a number");
            };
            self.made.insert(w, x);
            if let Some(g) = guard {
                let o = inst.read(reg);
                let read = o.is_some_and(|o| self.read_phis.contains(&o));
                let old = match o.map(|o| self.i32_of(o)) {
                    Some(Ok(o)) => o,
                    _ => self.s.m.i32(0),
                };
                if let Some(o) = o.filter(|_| !read) {
                    self.read_phis.remove(&o);
                }
                let v = self.s.m.select(self.cur, g, x, old);
                self.vals.insert(w, Val::I32(v));
                self.floats.remove(&w);
            }
        }
        Ok(())
    }

    fn lds_meeting(&mut self) {
        self.meets.push(self.cur_ir);
        let mode = self.s.m.i32(MEETING_MODE);
        let void = self.s.t.void;
        self.s.op(self.cur, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    }

    fn memory_fence(&mut self) {
        let mode = self.s.m.i32(2);
        let void = self.s.t.void;
        self.s.op(self.cur, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    }

    fn dead(&self, v: Value, seen: &mut Vec<Value>) -> bool {
        if self.stale.contains(&v) {
            return true;
        }
        let st = self.x.st;
        if self.mask_data != MaskData::Console
            && (st.masks.contains_key(&v) || st.highs.contains_key(&v))
        {
            return true;
        }
        let Some(&(b, i)) = self.phi_at.get(&v) else {
            return false;
        };
        if seen.contains(&v) {
            return true;
        }
        seen.push(v);
        self.x.p.blocks[b].phis[i]
            .args
            .iter()
            .all(|&a| self.dead(a, seen))
    }

    fn uniform_test(&self, inst: &Inst) -> bool {
        let p = self.x.p;
        let writer = |v: Value| -> Option<&'a Inst> {
            let b = *self.def_block.get(&v)?;
            p.blocks[b]
                .insts
                .iter()
                .find(|i| i.writes.iter().any(|w| w.1 == v))
        };
        let scalar = |i: &Inst, op: &Operand| match *op {
            Operand::Scalar { code, .. } if code != NULL && code != EXEC => i.read(Reg::S(code)),
            _ => None,
        };
        if !inst.name().starts_with("s_bcnt1_i32_") {
            return false;
        }
        let Fields::Sop { src, .. } = &inst.fields else {
            return false;
        };
        let Some(xor) = src.first().and_then(|o| scalar(inst, o)).and_then(writer) else {
            return false;
        };
        let Fields::Sop { src, .. } = &xor.fields else {
            return false;
        };
        if !matches!(xor.name(), "s_xor_b64" | "s_xor_b32")
            || !src
                .iter()
                .any(|o| matches!(o, Operand::Scalar { code: EXEC, .. }))
        {
            return false;
        }
        let Some(cmp) = src.iter().find_map(|o| scalar(xor, o)).and_then(writer) else {
            return false;
        };
        let Fields::Valu(f) = &cmp.fields else {
            return false;
        };
        if !matches!(cmp.name(), "v_cmp_eq_u32" | "v_cmp_eq_i32") || f.sdwa.is_some() || f.dpp.is_some() {
            return false;
        }
        let lanes = f.src.iter().find_map(|o| match *o {
            Operand::Vector { reg, .. } => cmp.read(Reg::V(reg)),
            _ => None,
        });
        let first = f.src.iter().find_map(|o| scalar(cmp, o)).and_then(writer);
        lanes.is_some()
            && first.is_some_and(|fl| {
                fl.name() == "v_readfirstlane_b32"
                    && matches!(&fl.fields, Fields::Valu(g)
                        if matches!(g.src.first(), Some(&Operand::Vector { reg, .. })
                            if fl.read(Reg::V(reg)) == lanes))
            })
    }

    fn is_mask(&self, v: Option<Value>) -> bool {
        v.is_some_and(|v| self.x.st.masks.contains_key(&v))
    }

    fn sop(&mut self, inst: &Inst) -> Result<(), Why> {
        let Fields::Sop { dst, src, imm } = &inst.fields else {
            unreachable!()
        };
        let name = inst.name();
        let scc = inst.write(Reg::Scc);
        let dst_code = match dst {
            Some(Operand::Scalar { code, .. }) => Some(*code),
            _ => None,
        };
        let lo = dst_code.and_then(|c| inst.write(Reg::S(c)));
        if inst.write(Reg::S(EXEC)).is_some() || self.is_mask(lo) {
            return Err(LANE_MASK);
        }
        if matches!(name, "s_setreg_imm32_b32" | "s_setreg_b32") {
            let Some(mode) = inst.write(Reg::ModeIeee) else { return Ok(()) };
            if !self.ieee.runtime.contains(&mode) {
                return Ok(());
            }
            let bits = imm.and_then(mode_bits).ok_or("a MODE operand")?;
            let shift = MODE_IEEE - bits.start;
            let src = src.first().ok_or("a missing MODE operand")?;
            let bit = if let Operand::Literal(value) = src {
                self.s.m.i32(value >> shift & 1)
            } else {
                let value = self.operand(inst, src)?;
                let shifted = if shift == 0 {
                    value
                } else {
                    let shift = self.s.m.i32(u32::from(shift));
                    self.s.m.bin(self.cur, Bin::LShr, value, shift)
                };
                let one = self.s.m.i32(1);
                self.s.m.bin(self.cur, Bin::And, shifted, one)
            };
            self.set(Some(mode), Val::I32(bit));
            return Ok(());
        }
        if name == "s_getreg_b32" && inst.read(Reg::ModeIeee).is_some() {
            if lo.is_none_or(|value| !self.readers.has_read(value)) {
                return Ok(());
            }
            let mode = self.ieee_mode_value(inst)?;
            self.set(lo, Val::I32(mode));
            return Ok(());
        }
        if matches!(name, "s_swappc_b64" | "s_version") || name.starts_with("s_waitcnt")
        {
            return Err("a register the emitter does not model");
        }
        if name == "s_getpc_b64" {
            let z = self.s.m.i32(0);
            let at = self.s.m.i32(inst.machine.offset as u32 + 4);
            let hi = dst_code.and_then(|c| inst.write(Reg::S(c + 1)));
            self.set(lo, Val::I32(at));
            self.set(hi, Val::I32(z));
            return Ok(());
        }
        let c = self.cur;
        let src32 = |l: &mut Self, k: usize| -> Result<V, Why> {
            if k == 0 && matches!(name, "s_addk_i32" | "s_mulk_i32") {
                let d = dst.as_ref().ok_or("a missing operand")?;
                return l.operand(inst, d);
            }
            let op = src.get(k).ok_or("a missing operand")?;
            l.operand(inst, op)
        };
        let sext16 = |l: &mut Self| l.s.m.i32(i32::from(imm.unwrap_or(0) as i16) as u32);
        let half = |l: &mut Self, k: usize, h: u8| -> Result<V, Why> {
            match src.get(k) {
                Some(&Operand::Scalar { code, .. }) if code != NULL => {
                    let v = inst.read(Reg::S(code + h)).ok_or("an unread operand")?;
                    l.i32_of(v)
                }
                Some(&Operand::Const(k)) if inline64(k).is_some() => {
                    let x = inline64(k).expect("checked");
                    Ok(l.s.m.i32((x >> (32 * u32::from(h))) as u32))
                }
                Some(op) if h == 0 => l.operand(inst, op),
                _ => Ok(l.s.m.i32(0)),
            }
        };
        if let Some(op) = name.strip_prefix("s_bitcmp") {
            let (bit, k31) = (src32(self, 1)?, self.s.m.i32(31));
            let idx = self.s.m.bin(c, Bin::And, bit, k31);
            let word = if op.ends_with("_b64") {
                let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                let k32 = self.s.m.i32(32);
                let upper = self.s.m.bin(c, Bin::And, bit, k32);
                let z = self.s.m.i32(0);
                let upper = self.s.m.cmp(c, pred::NE, upper, z);
                self.s.m.select(c, upper, b, a)
            } else {
                src32(self, 0)?
            };
            let shifted = self.s.m.bin(c, Bin::LShr, word, idx);
            let one = self.s.m.i32(1);
            let tested = self.s.m.bin(c, Bin::And, shifted, one);
            let want = self.s.m.i32(u32::from(op.starts_with('1')));
            let r = self.s.m.cmp(c, pred::EQ, tested, want);
            self.set(scc, Val::Bit(r));
            return Ok(());
        }
        if let Some(op) = name.strip_prefix("s_cmp_").filter(|o| o.ends_with("_u64")) {
            let mut r = None;
            for h in 0..2 {
                let (a, b) = (half(self, 0, h)?, half(self, 1, h)?);
                let e = self.s.m.cmp(c, pred::EQ, a, b);
                r = Some(match r {
                    Some(x) => self.s.m.bin(c, Bin::And, x, e),
                    None => e,
                });
            }
            let mut r = r.expect("two dwords");
            if op.starts_with("lg") {
                let t = self.s.m.bool(true);
                r = self.s.m.bin(c, Bin::Xor, r, t);
            }
            self.set(scc, Val::Bit(r));
            return Ok(());
        }
        if let Some(op) = name.strip_prefix("s_cmp_").or(name.strip_prefix("s_cmpk_")) {
            let (a, b) = if name.starts_with("s_cmpk_") {
                let b = if op.ends_with("_i32") {
                    sext16(self)
                } else {
                    self.s.m.i32(u32::from(imm.unwrap_or(0)))
                };
                (src32(self, 0)?, b)
            } else {
                if op.ends_with("64") {
                    return Err("a 64-bit scalar compare");
                }
                (src32(self, 0)?, src32(self, 1)?)
            };
            let signed = op.ends_with("_i32");
            let p = match &op[..2] {
                "eq" => pred::EQ,
                "lg" => pred::NE,
                "gt" if signed => pred::SGT,
                "ge" if signed => pred::SGE,
                "lt" if signed => pred::SLT,
                "le" if signed => pred::SLE,
                "gt" => pred::IUGT,
                "ge" => pred::IUGE,
                "lt" => pred::IULT,
                "le" => pred::IULE,
                _ => return Err("a scalar compare"),
            };
            let r = self.s.m.cmp(c, p, a, b);
            self.set(scc, Val::Bit(r));
            return Ok(());
        }
        let wide = name.ends_with("_b64") || name.ends_with("_u64") || name.ends_with("_i64");
        if wide {
            let hi = dst_code.and_then(|c| inst.write(Reg::S(c + 1)));
            let nonzero = |l: &mut Self, a: V, b: V| {
                let o = l.s.m.bin(c, Bin::Or, a, b);
                let z = l.s.m.i32(0);
                l.s.m.cmp(c, pred::NE, o, z)
            };
            return match name {
                "s_bcnt0_i32_b64" | "s_bcnt1_i32_b64" => {
                    let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    let i32t = self.s.t.i32;
                    let na = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[a]);
                    let nb = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[b]);
                    let ones = self.s.m.bin(c, Bin::Add, na, nb);
                    let r = if name == "s_bcnt0_i32_b64" {
                        let width = self.s.m.i32(64);
                        self.s.m.bin(c, Bin::Sub, width, ones)
                    } else {
                        ones
                    };
                    self.set(lo, Val::I32(r));
                    let z = self.s.m.i32(0);
                    let s = self.s.m.cmp(c, pred::NE, r, z);
                    self.set(scc, Val::Bit(s));
                    Ok(())
                }
                "s_ff1_i32_b64" => {
                    let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    let i32t = self.s.t.i32;
                    let fa = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[a]);
                    let fb = self
                        .s
                        .op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[b]);
                    let (z, k32) = (self.s.m.i32(0), self.s.m.i32(32));
                    let fb32 = self.s.m.bin(c, Bin::Add, fb, k32);
                    let none = self.s.m.cmp(c, pred::EQ, b, z);
                    let fb = self.s.m.select(c, none, fb, fb32);
                    let low = self.s.m.cmp(c, pred::NE, a, z);
                    let r = self.s.m.select(c, low, fa, fb);
                    self.set(lo, Val::I32(r));
                    Ok(())
                }
                "s_and_b64" | "s_or_b64" | "s_xor_b64" | "s_andn2_b64" | "s_orn2_b64"
                | "s_nand_b64" | "s_nor_b64" | "s_xnor_b64" | "s_not_b64" => {
                    let ones = self.s.m.i32(u32::MAX);
                    let mut r = Vec::new();
                    for h in 0..2u8 {
                        let a = half(self, 0, h)?;
                        let x = if name == "s_not_b64" {
                            self.s.m.bin(c, Bin::Xor, a, ones)
                        } else {
                            let mut b = half(self, 1, h)?;
                            if name.contains("n2") {
                                b = self.s.m.bin(c, Bin::Xor, b, ones);
                            }
                            let op = match &name[2..5] {
                                "and" | "nan" => Bin::And,
                                "or_" | "orn" | "nor" => Bin::Or,
                                _ => Bin::Xor,
                            };
                            let x = self.s.m.bin(c, op, a, b);
                            if matches!(name, "s_nand_b64" | "s_nor_b64" | "s_xnor_b64") {
                                self.s.m.bin(c, Bin::Xor, x, ones)
                            } else {
                                x
                            }
                        };
                        r.push(x);
                    }
                    self.set(lo, Val::I32(r[0]));
                    self.set(hi, Val::I32(r[1]));
                    let s = nonzero(self, r[0], r[1]);
                    self.set(scc, Val::Bit(s));
                    Ok(())
                }
                "s_lshl_b64" | "s_lshr_b64" | "s_ashr_i64" => {
                    let (a, b) = (half(self, 0, 0)?, half(self, 0, 1)?);
                    let n = src32(self, 1)?;
                    let i64t = self.s.m.int(64);
                    self.s.flags |= flags::INT64;
                    let a = self.s.m.cast(c, Cast::ZExt, a, i64t);
                    let b = self.s.m.cast(c, Cast::ZExt, b, i64t);
                    let k32 = self.s.m.int_const(i64t, 32);
                    let b = self.s.m.bin(c, Bin::Shl, b, k32);
                    let x = self.s.m.bin(c, Bin::Or, a, b);
                    let k63 = self.s.m.i32(63);
                    let n = self.s.m.bin(c, Bin::And, n, k63);
                    let n = self.s.m.cast(c, Cast::ZExt, n, i64t);
                    let op = match name {
                        "s_lshl_b64" => Bin::Shl,
                        "s_lshr_b64" => Bin::LShr,
                        _ => Bin::AShr,
                    };
                    let r = self.s.m.bin(c, op, x, n);
                    let rl = self.s.m.cast(c, Cast::Trunc, r, self.s.t.i32);
                    let rh = self.s.m.bin(c, Bin::LShr, r, k32);
                    let rh = self.s.m.cast(c, Cast::Trunc, rh, self.s.t.i32);
                    self.set(lo, Val::I32(rl));
                    self.set(hi, Val::I32(rh));
                    let s = nonzero(self, rl, rh);
                    self.set(scc, Val::Bit(s));
                    Ok(())
                }
                "s_mov_b64" => {
                    for (h, v) in [(0, lo), (1, hi)] {
                        let val = match half(self, 0, h) {
                            Ok(a) => Val::I32(a),
                            Err(why) => Val::Missing(why),
                        };
                        self.set(v, val);
                    }
                    Ok(())
                }
                "s_cselect_b64" => {
                    let cond = self.scc_in(inst)?;
                    for (h, v) in [(0, lo), (1, hi)] {
                        let (a, b) = (half(self, 0, h)?, half(self, 1, h)?);
                        let r = self.s.m.select(c, cond, a, b);
                        self.set(v, Val::I32(r));
                    }
                    Ok(())
                }
                _ => Err(name),
            };
        }
        let m = &mut self.s.m;
        let _ = m;
        let (r, carry): (V, Option<V>) = match name {
            "s_mov_b32" => (src32(self, 0)?, None),
            "s_movk_i32" => (sext16(self), None),
            "s_cselect_b32" => {
                let cond = self.scc_in(inst)?;
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                (self.s.m.select(c, cond, a, b), None)
            }
            "s_sext_i32_i8" | "s_sext_i32_i16" => {
                let a = src32(self, 0)?;
                let sel = if name == "s_sext_i32_i8" { 0 } else { 4 };
                (self.select_bits(a, sel, true), None)
            }
            "s_brev_b32" => {
                let a = src32(self, 0)?;
                let r = self
                    .s
                    .op(c, "unary.i32", Attr::ReadNone, self.s.t.i32, 30, &[a]);
                (r, None)
            }
            "s_not_b32" => {
                let a = src32(self, 0)?;
                let ones = self.s.m.i32(u32::MAX);
                (self.s.m.bin(c, Bin::Xor, a, ones), None)
            }
            "s_add_u32" | "s_add_i32" | "s_addk_i32" => {
                let a = src32(self, 0)?;
                let b = if name == "s_addk_i32" {
                    sext16(self)
                } else {
                    src32(self, 1)?
                };
                let r = self.s.m.bin(c, Bin::Add, a, b);
                let carry = if name == "s_add_u32" {
                    self.s.m.cmp(c, pred::IULT, r, a)
                } else {
                    let x = self.s.m.bin(c, Bin::Xor, a, r);
                    let y = self.s.m.bin(c, Bin::Xor, b, r);
                    self.sign_set(c, x, y)
                };
                (r, Some(carry))
            }
            "s_sub_u32" | "s_sub_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let r = self.s.m.bin(c, Bin::Sub, a, b);
                let carry = if name == "s_sub_u32" {
                    self.s.m.cmp(c, pred::IULT, a, b)
                } else {
                    let x = self.s.m.bin(c, Bin::Xor, a, b);
                    let y = self.s.m.bin(c, Bin::Xor, a, r);
                    self.sign_set(c, x, y)
                };
                (r, Some(carry))
            }
            "s_addc_u32" | "s_subb_u32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let cin = self.scc_in(inst)?;
                let (r, carry) = self.add_sub_carry(c, name == "s_addc_u32", a, b, Some(cin));
                (r, Some(carry))
            }
            "s_mul_i32" | "s_mulk_i32" => {
                let a = src32(self, 0)?;
                let b = if name == "s_mulk_i32" {
                    sext16(self)
                } else {
                    src32(self, 1)?
                };
                (self.s.m.bin(c, Bin::Mul, a, b), None)
            }
            "s_mul_hi_u32" | "s_mul_hi_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                (self.mul_hi(a, b, name.ends_with("i32")), None)
            }
            "s_flbit_i32_b32" | "s_flbit_i32" => {
                let a = src32(self, 0)?;
                let op = if name == "s_flbit_i32_b32" { 33 } else { 34 };
                let r = self
                    .s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, op, &[a]);
                (r, None)
            }
            "s_bcnt0_i32_b32" => {
                let a = src32(self, 0)?;
                let ones = self
                    .s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, 31, &[a]);
                let width = self.s.m.i32(32);
                (self.s.m.bin(c, Bin::Sub, width, ones), None)
            }
            "s_ff1_i32_b32" | "s_bcnt1_i32_b32" => {
                let a = src32(self, 0)?;
                let op = if name == "s_ff1_i32_b32" { 32 } else { 31 };
                let r = self
                    .s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, op, &[a]);
                (r, None)
            }
            "s_bfe_u32" | "s_bfe_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let signed = name == "s_bfe_i32";
                let r = if let Some(bk) = self.s.m.int_value(b) {
                    let bk = bk as u32;
                    let off_k = bk & 31;
                    let w_k = (bk >> 16) & 0x7F;
                    if w_k >= 32 {
                        let sh = self.s.m.i32(off_k);
                        self.s
                            .m
                            .bin(c, if signed { Bin::AShr } else { Bin::LShr }, a, sh)
                    } else {
                        let (wk, ok) = (self.s.m.i32(w_k), self.s.m.i32(off_k));
                        self.bfe_op(a, ok, wk, signed)
                    }
                } else {
                    let (k16, k127, k31, k32) = (
                        self.s.m.i32(16),
                        self.s.m.i32(0x7F),
                        self.s.m.i32(31),
                        self.s.m.i32(32),
                    );
                    let w = self.s.m.bin(c, Bin::LShr, b, k16);
                    let w = self.s.m.bin(c, Bin::And, w, k127);
                    let full = self.s.m.cmp(c, pred::IUGE, w, k32);
                    let off = self.s.m.bin(c, Bin::And, b, k31);
                    let all = self
                        .s
                        .m
                        .bin(c, if signed { Bin::AShr } else { Bin::LShr }, a, off);
                    let part = self.bfe_op(a, b, w, signed);
                    self.s.m.select(c, full, all, part)
                };
                (r, None)
            }
            "s_and_b32" | "s_or_b32" | "s_xor_b32" | "s_andn2_b32" | "s_orn2_b32"
            | "s_nand_b32" | "s_nor_b32" | "s_xnor_b32" => {
                let (a, mut b) = (src32(self, 0)?, src32(self, 1)?);
                let ones = self.s.m.i32(u32::MAX);
                if name.contains("n2") {
                    b = self.s.m.bin(c, Bin::Xor, b, ones);
                }
                let op = match &name[2..5] {
                    "and" | "nan" => Bin::And,
                    "or_" | "orn" | "nor" => Bin::Or,
                    _ => Bin::Xor,
                };
                let mut r = self.s.m.bin(c, op, a, b);
                if matches!(name, "s_nand_b32" | "s_nor_b32" | "s_xnor_b32") {
                    r = self.s.m.bin(c, Bin::Xor, r, ones);
                }
                (r, None)
            }
            "s_lshl_b32" | "s_lshr_b32" | "s_ashr_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let k31 = self.s.m.i32(31);
                let b = self.s.m.bin(c, Bin::And, b, k31);
                let op = match name {
                    "s_lshl_b32" => Bin::Shl,
                    "s_lshr_b32" => Bin::LShr,
                    _ => Bin::AShr,
                };
                (self.s.m.bin(c, op, a, b), None)
            }
            "s_lshl1_add_u32" | "s_lshl2_add_u32" | "s_lshl3_add_u32" | "s_lshl4_add_u32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let shift = u32::from(name.as_bytes()[6] - b'0');
                let k = self.s.m.i32(shift);
                let t = self.s.m.bin(c, Bin::Shl, a, k);
                let r = self.s.m.bin(c, Bin::Add, t, b);
                let hi_shift = self.s.m.i32(32 - shift);
                let hi = self.s.m.bin(c, Bin::LShr, a, hi_shift);
                let z = self.s.m.i32(0);
                let shift_ov = self.s.m.cmp(c, pred::NE, hi, z);
                let add_ov = self.s.m.cmp(c, pred::IULT, r, t);
                let carry = self.s.m.bin(c, Bin::Or, shift_ov, add_ov);
                (r, Some(carry))
            }
            "s_min_u32" | "s_max_u32" | "s_min_i32" | "s_max_i32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let p = match name {
                    "s_min_u32" => pred::IULT,
                    "s_max_u32" => pred::IUGT,
                    "s_min_i32" => pred::SLT,
                    _ => pred::SGT,
                };
                let t = self.s.m.cmp(c, p, a, b);
                (self.s.m.select(c, t, a, b), Some(t))
            }
            "s_abs_i32" => {
                let a = src32(self, 0)?;
                let z = self.s.m.i32(0);
                let neg = self.s.m.cmp(c, pred::SLT, a, z);
                let n = self.s.m.bin(c, Bin::Sub, z, a);
                (self.s.m.select(c, neg, n, a), None)
            }
            "s_bitset0_b32" | "s_bitset1_b32" => {
                let old = self.operand(inst, dst.as_ref().ok_or("a missing operand")?)?;
                let a = src32(self, 0)?;
                let (k31, one) = (self.s.m.i32(31), self.s.m.i32(1));
                let a = self.s.m.bin(c, Bin::And, a, k31);
                let bit = self.s.m.bin(c, Bin::Shl, one, a);
                if name == "s_bitset1_b32" {
                    (self.s.m.bin(c, Bin::Or, old, bit), None)
                } else {
                    let ones = self.s.m.i32(u32::MAX);
                    let nb = self.s.m.bin(c, Bin::Xor, bit, ones);
                    (self.s.m.bin(c, Bin::And, old, nb), None)
                }
            }
            "s_bfm_b32" => {
                let (a, b) = (src32(self, 0)?, src32(self, 1)?);
                let k31 = self.s.m.i32(31);
                let one = self.s.m.i32(1);
                let a = self.s.m.bin(c, Bin::And, a, k31);
                let b = self.s.m.bin(c, Bin::And, b, k31);
                let m = self.s.m.bin(c, Bin::Shl, one, a);
                let m = self.s.m.bin(c, Bin::Sub, m, one);
                (self.s.m.bin(c, Bin::Shl, m, b), None)
            }
            _ => return Err(name),
        };
        self.set(lo, Val::I32(r));
        if let Some(scc) = scc {
            let val = match carry {
                Some(k) => Val::Bit(k),
                None if matches!(
                    name,
                    "s_mov_b32"
                        | "s_movk_i32"
                        | "s_cselect_b32"
                        | "s_brev_b32"
                        | "s_mul_i32"
                        | "s_mulk_i32"
                ) =>
                {
                    return Ok(());
                }
                None => {
                    let z = self.s.m.i32(0);
                    Val::Bit(self.s.m.cmp(c, pred::NE, r, z))
                }
            };
            self.vals.insert(scc, val);
        }
        Ok(())
    }

    fn sign_set(&mut self, c: usize, x: V, y: V) -> V {
        let t = self.s.m.bin(c, Bin::And, x, y);
        let z = self.s.m.i32(0);
        self.s.m.cmp(c, pred::SLT, t, z)
    }

    fn add_sub_carry(&mut self, c: usize, add: bool, a: V, b: V, cin: Option<V>) -> (V, V) {
        let op = if add { Bin::Add } else { Bin::Sub };
        let mut r = self.s.m.bin(c, op, a, b);
        let mut carry = if add {
            self.s.m.cmp(c, pred::IULT, r, a)
        } else {
            self.s.m.cmp(c, pred::IULT, a, b)
        };
        if let Some(cin) = cin {
            let one = self.s.m.cast(c, Cast::ZExt, cin, self.s.t.i32);
            let t = r;
            r = self.s.m.bin(c, op, t, one);
            let edge = self.s.m.i32(if add { u32::MAX } else { 0 });
            let at_edge = self.s.m.cmp(c, pred::EQ, t, edge);
            let more = self.s.m.bin(c, Bin::And, cin, at_edge);
            carry = self.s.m.bin(c, Bin::Or, carry, more);
        }
        (r, carry)
    }

    fn scc_in(&mut self, inst: &Inst) -> Result<V, Why> {
        let v = inst.read(Reg::Scc).ok_or("an unread SCC")?;
        match self.get(v)? {
            Val::Bit(x) => Ok(x),
            _ => Err("SCC without a value"),
        }
    }

    fn smem(&mut self, inst: &Inst, site: Site) -> Result<(), Why> {
        let Fields::Smem {
            data,
            offset,
            soffset,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        let name = inst.name();
        if let Some(a) = self.scalar.get(&site).copied().filter(|a| a.param == CODE) {
            return self.code_smem(inst, a);
        }
        if self.scalar.get(&site).is_some_and(|a| a.param == MEMORY) {
            return self.memory_smem(inst);
        }
        let Some(rest) = name.strip_prefix("s_buffer_load_dword") else {
            return self.descriptor_data(inst, site);
        };
        let count = match rest {
            "" => 1,
            "x2" => 2,
            "x4" => 4,
            "x8" => 8,
            "x16" => 16,
            _ => return Err("a scalar buffer load"),
        };
        let Some(Operand::Scalar { code, .. }) = *data else {
            return Err("a scalar buffer load");
        };
        let src = self
            .descriptors
            .get(&(site, false))
            .copied()
            .ok_or("an untracked descriptor")?;
        let kind = self.used_kind(src);
        let c = self.cur;
        let (base, extra) = self.built_offset(src)?;
        let offset = &((*offset as u32).wrapping_add(base) as i32);
        let mut addr = self.s.m.i32(*offset as u32);
        if let Some(x) = extra {
            addr = self.s.m.bin(c, Bin::Add, addr, x);
        }
        if !matches!(soffset, Operand::Scalar { code: NULL, .. }) {
            let so = self.operand(inst, soffset)?;
            addr = self.s.m.bin(c, Bin::Add, addr, so);
        }
        if matches!(src, Source::Built { address, .. } if address.param == CODE) {
            for k in 0..count {
                let off = self.s.m.i32(4 * k);
                let a = self.s.m.bin(c, Bin::Add, addr, off);
                let x = self.code_dword(a)?;
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        let picked = match kind {
            None => self.slot_stride(src)?,
            Some(_) => None,
        };
        if let Some(stride) = picked {
            let zero = self.s.m.i32(0);
            let is_buffer = self.s.m.cmp(self.cur, pred::NE, stride, zero);
            let at = self.begin_guarded(Some(is_buffer));
            let h = self.handle(site, src, false, (11, 0))?;
            let shift = self.view_shift(src)?;
            let mut raw = Vec::new();
            for k in 0..count {
                let b = self.cur;
                let off = self.s.m.i32(4 * k);
                let a = self.s.m.bin(b, Bin::Add, addr, off);
                let a = match shift {
                    Some(shift) => self.shifted(a, shift),
                    None => a,
                };
                let mask = self.s.m.i8(1);
                let (u, al) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
                let r = self.s.op(
                    b,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    self.s.t.res_ret,
                    139,
                    &[h, a, u, mask, al],
                );
                let x = self.s.m.extract(b, r, 0);
                let x = self.as_int(x);
                raw.push((x, zero));
            }
            let raw = self.end_guarded(at, &raw);
            let other = self.s.m.cmp(self.cur, pred::EQ, stride, zero);
            let at = self.begin_guarded(Some(other));
            let h = self.handle(site, src, false, (13, 0x1_0000))?;
            let mut both = Vec::new();
            for (k, &r) in raw.iter().enumerate() {
                let b = self.cur;
                let off = self.s.m.i32(4 * k as u32);
                let a = self.s.m.bin(b, Bin::Add, addr, off);
                let x = self.cbuffer_dword(h, a);
                both.push((x, r));
            }
            let both = self.end_guarded(at, &both);
            for (k, x) in both.into_iter().enumerate() {
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        if matches!(kind, Some(u) if u.kind == ResourceType::Srv) {
            if super::by_hash::current_lowering().bounded_scalar_reads
                && !matches!(addr, V::Const(_))
            {
                self.note_slot(src);
            }
            let h = self.handle(site, src, false, (11, 0))?;
            let shift = self.view_shift(src)?;
            for k in 0..count {
                let off = self.s.m.i32(4 * k);
                let a = self.s.m.bin(c, Bin::Add, addr, off);
                let a = match shift {
                    Some(shift) => self.shifted(a, shift),
                    None => a,
                };
                let mask = self.s.m.i8(1);
                let (u, al) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
                let r = self.s.op(
                    c,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    self.s.t.res_ret,
                    139,
                    &[h, a, u, mask, al],
                );
                let x = self.s.m.extract(c, r, 0);
                let x = self.as_int(x);
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        let constant = match addr {
            V::Const(_)
                if matches!(soffset, Operand::Scalar { code: NULL, .. }) && extra.is_none() =>
            {
                Some(*offset as u32)
            }
            _ => None,
        };
        if let Some(base) = constant
            && matches!(kind, Some(u) if u.kind == ResourceType::Cbv)
            && let Some((h, bias)) = self.promoted_cbv(src, base, count)
        {
            let mut row = None;
            for k in 0..count {
                let byte = base + 4 * k;
                if k == 0 || byte.is_multiple_of(16) {
                    row = Some(self.cbv_row(h, bias, byte >> 4));
                }
                let x = self.s.m.extract(c, row.unwrap(), (byte >> 2) & 3);
                let x = self.as_int(x);
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        if let Some(base) = constant
            && matches!(kind, Some(u) if u.kind == ResourceType::Cbv)
            && self.root_constant_load(inst, src, code, base, count)?
        {
            return Ok(());
        }
        if let Some((h, at)) = self.table_constants(src)? {
            self.note_constants(src, constant.map(|base| base.saturating_add(4 * count)));
            let mut rows: HashMap<u32, V> = HashMap::new();
            for k in 0..count {
                let x = match constant {
                    Some(base) => {
                        let byte = base + 4 * k;
                        let row = match rows.get(&(byte >> 4)) {
                            Some(&r) => r,
                            None => {
                                let r = self.constants_row(h, at, byte >> 4);
                                rows.insert(byte >> 4, r);
                                r
                            }
                        };
                        let x = self.s.m.extract(c, row, (byte >> 2) & 3);
                        self.as_int(x)
                    }
                    None => {
                        let off = self.s.m.i32(4 * k);
                        let a = self.s.m.bin(c, Bin::Add, addr, off);
                        self.constants_dword(h, at, a)
                    }
                };
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        let h = self.handle(site, src, false, (13, 0x1_0000))?;
        let mut rows: HashMap<u32, V> = HashMap::new();
        for k in 0..count {
            let x = match constant {
                Some(base) => {
                    let byte = base + 4 * k;
                    let row = match rows.get(&(byte >> 4)) {
                        Some(&r) => r,
                        None => {
                            let ri = self.s.m.i32(byte >> 4);
                            let r = self.s.op(
                                c,
                                "cbufferLoadLegacy.i32",
                                Attr::ReadOnly,
                                self.s.t.cbuf_ret,
                                59,
                                &[h, ri],
                            );
                            rows.insert(byte >> 4, r);
                            r
                        }
                    };
                    self.s.m.extract(c, row, (byte >> 2) & 3)
                }
                None => {
                    let off = self.s.m.i32(4 * k);
                    let a = self.s.m.bin(c, Bin::Add, addr, off);
                    self.cbuffer_dword(h, a)
                }
            };
            self.write(inst, Reg::S(code + k as u8), x, None);
        }
        Ok(())
    }

    fn descriptor_data(&mut self, inst: &Inst, site: Site) -> Result<(), Why> {
        const OTHER: Why = "a descriptor's address or format read as data";
        let Fields::Smem {
            data: Some(Operand::Scalar { code, .. }),
            ..
        } = inst.fields
        else {
            return Err("a scalar memory read as data");
        };
        let count = match inst.name().strip_prefix("s_load_dword") {
            Some("") => 1u32,
            Some("x2") => 2,
            Some("x4") => 4,
            Some("x8") => 8,
            Some("x16") => 16,
            _ => return Err("a scalar memory read as data"),
        };
        let x = self.x;
        let loaded_uses = &self.readers.loaded_uses;
        let uses = |of: Site| loaded_uses.get(&of).into_iter().flatten().copied();
        let by_scalar_load = |u: &(Site, u8)| {
            matches!(x.p.blocks[u.0.0].insts[u.0.1].fields, Fields::Smem { .. })
        };
        let use_of = |of: Site| uses(of).find(|u| !by_scalar_load(u)).or_else(|| uses(of).next());
        let address = self.scalar.get(&site).copied();
        let twin = || {
            let a = address?;
            let same = |s: Site| x.p.blocks[s.0].insts[s.1].name() == inst.name();
            x.res
                .scalar
                .iter()
                .filter(|(s, b)| *s != site && *b == a && same(*s))
                .find_map(|(s, _)| use_of(*s))
        };
        let use_at = use_of(site).or_else(twin);
        let (first, src, props, image, uav, used) = if let Some((at, first)) = use_at {
            let src = Source::Loaded { load: site, first };
            let used = self.used_kind(&src);
            let ui: &Inst = &self.x.p.blocks[at.0].insts[at.1];
            let un = ui.name();
            let uav = un.contains("store")
                || un.contains("atomic")
                || used.is_some_and(|u| u.kind == ResourceType::Uav);
            let u = if uav { 0x1000 } else { 0 };
            let (props, image) = match &ui.fields {
                Fields::Image { .. } if un.starts_with("image_bvh") => ((11, 0), None),
                Fields::Image { dim, .. } => {
                    let kind = match dim {
                        0 => 1,
                        1 => 2,
                        2 => 4,
                        4 => 6,
                        5 if super::cube_array::here(un, ui.machine.offset) => 9,
                        5 => 7,
                        _ => return Err("an image dimension (cube or MSAA)"),
                    };
                    ((kind | u, 0x409), Some(kind))
                }
                Fields::Buffer { .. } => {
                    let props = if un.starts_with("buffer_load_format")
                        || un.starts_with("buffer_store_format")
                    {
                        let halves = self.half_place(&src, ui).is_some();
                        (10 | u, if halves { 0x405 } else { 0x409 })
                    } else {
                        (11 | u, 0)
                    };
                    if used.is_some_and(|u| u.kind == ResourceType::Cbv) {
                        self.stale.extend(inst.writes.iter().map(|w| w.1));
                        return Err("a constant buffer's descriptor read as data");
                    }
                    (props, None)
                }
                Fields::Smem { .. } if used.is_some_and(|u| u.kind == ResourceType::Srv) => {
                    ((11, 0), None)
                }
                Fields::Smem { .. } => {
                    self.stale.extend(inst.writes.iter().map(|w| w.1));
                    return Err("a constant buffer's descriptor read as data");
                }
                _ => return Err("a scalar memory read as data"),
            };
            (first, src, props, image, uav, used)
        } else if let Some(used) = self.counted_view(site, count) {
            let src = Source::Loaded {
                load: site,
                first: 0,
            };
            (0, src, (11, 0), None, false, Some(used))
        } else {
            if self.x.res.lane_copied.contains(&site)
                && let Some(a) = self.scalar.get(&site).copied()
            {
                for k in 0..count {
                    let x = self.s.m.i32(a.offset / 4 + k);
                    self.write(inst, Reg::S(code + k as u8), x, None);
                }
                return Ok(());
            }
            let sampler = self.readers.sampler_loads.contains(&site);
            if sampler {
                self.stale.extend(inst.writes.iter().map(|w| w.1));
                return Err("a sampler's descriptor read as data");
            }
            if count <= 4
                && let Some((lo, hi)) = self.view_address(site)
            {
                for k in 0..count {
                    let reg = Reg::S(code + k as u8);
                    match k {
                        0 => self.write(inst, reg, lo, None),
                        1 => self.write(inst, reg, hi, None),
                        _ => {
                            if let Some(v) = inst.write(reg) {
                                self.vals.insert(v, Val::Missing(OTHER));
                                self.stale.insert(v);
                            }
                        }
                    }
                }
                return Ok(());
            }
            let src = Source::Loaded {
                load: site,
                first: 0,
            };
            let used = self.used_kind(&src);
            if !MEASURED.get() || count != 8 || used.is_some_and(|u| u.kind != ResourceType::Srv)
            {
                return Err(ONLY_DATA);
            }
            (0, src, (2, 0x409), Some(2), false, used)
        };
        if !self.read_as_numbers(site, inst) {
            for w in &inst.writes {
                self.vals.insert(w.1, Val::Missing(OTHER));
                self.stale.insert(w.1);
            }
            return Ok(());
        }
        self.note_slot(&src);
        let h = self.size_view_handle(site, first, &src, props, image.is_none())?;
        let c = self.cur;
        let i32t = self.s.t.i32;
        let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
        let mip = if image.is_some() && !uav {
            self.s.m.i32(0)
        } else {
            self.s.m.undef(i32t)
        };
        let d = self
            .s
            .op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, mip]);
        let field = |l: &mut Self, k: u32| l.s.m.extract(c, d, k);
        let words: Vec<(u32, V)> = match image {
            Some(kind) => {
                let one = self.s.m.i32(1);
                let w = field(self, 0);
                let (height, depth) = match kind {
                    1 => (one, one),
                    2 => (field(self, 1), one),
                    6 => (one, field(self, 1)),
                    _ => (field(self, 1), field(self, 2)),
                };
                let levels = if uav { one } else { field(self, 3) };
                let less = |l: &mut Self, x: V| l.s.m.bin(c, Bin::Sub, x, one);
                let (w, height, depth, levels) = (
                    less(self, w),
                    less(self, height),
                    less(self, depth),
                    less(self, levels),
                );
                let k = |l: &mut Self, v: u32| l.s.m.i32(v);
                let (k30, k2, k14, k16, mask) = (
                    k(self, 30),
                    k(self, 2),
                    k(self, 14),
                    k(self, 16),
                    k(self, 0x3FFF),
                );
                let d1 = self.s.m.bin(c, Bin::Shl, w, k30);
                let hi = self.s.m.bin(c, Bin::LShr, w, k2);
                let hi = self.s.m.bin(c, Bin::And, hi, mask);
                let ht = self.s.m.bin(c, Bin::Shl, height, k14);
                let d2 = self.s.m.bin(c, Bin::Or, hi, ht);
                let ty = [0, 8, 9, 0, 10, 0, 12, 13][kind as usize];
                let base = k(self, 0xFAC | ty << 28);
                let last = self.s.m.bin(c, Bin::Shl, levels, k16);
                let d3 = self.s.m.bin(c, Bin::Or, base, last);
                vec![(1, d1), (2, d2), (3, d3), (4, depth)]
            }
            None => {
                let mut n = field(self, 0);
                if props.0 & 0xFF == 11
                    && let Some(shift) = self.view_shift(&src)?
                {
                    let i32t = self.s.t.i32;
                    let most = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 39, &[n, shift]);
                    n = self.s.m.bin(c, Bin::Sub, most, shift);
                }
                let stride = used.map_or(0, |u| u.stride);
                let n = if props.0 & 0xFF == 11 && stride > 1 {
                    let k = self.s.m.i32(stride);
                    self.s.m.bin(c, Bin::UDiv, n, k)
                } else {
                    n
                };
                let mut words = vec![(2, n)];
                let computed = (0..2u8).any(|k| {
                    inst.write(Reg::S(code + first + k))
                        .is_some_and(|v| self.computed_with(v, 6))
                });
                if first == 0
                    && computed
                    && let Some((lo, hi)) = self.view_address(site)
                {
                    words.extend([(0, lo), (1, hi)]);
                }
                words
            }
        };
        for k in 0..count {
            let rel = k.wrapping_sub(u32::from(first));
            match words.iter().find(|w| w.0 == rel) {
                Some(&(_, x)) => self.write(inst, Reg::S(code + k as u8), x, None),
                None => {
                    if let Some(v) = inst.write(Reg::S(code + k as u8)) {
                        self.vals.insert(v, Val::Missing(OTHER));
                        self.stale.insert(v);
                    }
                }
            }
        }
        Ok(())
    }

    fn code_smem(&mut self, inst: &Inst, a: Address) -> Result<(), Why> {
        let Fields::Smem {
            data: Some(Operand::Scalar { code, .. }),
            ..
        } = inst.fields
        else {
            return Err("a scalar load");
        };
        let count = match inst.name().strip_prefix("s_load_dword") {
            Some("") => 1u32,
            Some("x2") => 2,
            Some("x4") => 4,
            Some("x8") => 8,
            Some("x16") => 16,
            _ => return Err("a scalar load from the code"),
        };
        let c = self.cur;
        let mut addr = self.s.m.i32(a.offset);
        if let Some(value) = a.dynamic {
            let mut d = self.i32_of(value)?;
            let per_lane = self.def_block.get(&value).is_some_and(|&b| {
                let writes = |i: &Inst| i.writes.iter().any(|w| w.1 == value && matches!(w.0, Reg::V(_)));
                self.x.p.blocks[b].insts.iter().any(writes)
            });
            if per_lane {
                self.s.flags |= flags::WAVE_OPS;
                let i32t = self.s.t.i32;
                d = self.s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[d]);
            }
            addr = self.s.m.bin(c, Bin::Add, addr, d);
        }
        for k in 0..count {
            let off = self.s.m.i32(4 * k);
            let at = self.s.m.bin(c, Bin::Add, addr, off);
            let x = self.code_dword(at)?;
            self.write(inst, Reg::S(code + k as u8), x, None);
        }
        Ok(())
    }

    fn cbuffer_dword(&mut self, h: V, a: V) -> V {
        let c = self.cur;
        let four = self.s.m.i32(4);
        let ri = self.s.m.bin(c, Bin::LShr, a, four);
        let r = self.s.op(
            c,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            self.s.t.cbuf_ret,
            59,
            &[h, ri],
        );
        let two = self.s.m.i32(2);
        let three = self.s.m.i32(3);
        let comp = self.s.m.bin(c, Bin::LShr, a, two);
        let comp = self.s.m.bin(c, Bin::And, comp, three);
        let mut x = self.s.m.extract(c, r, 0);
        for j in 1..4 {
            let e = self.s.m.extract(c, r, j);
            let jc = self.s.m.i32(j);
            let is = self.s.m.cmp(c, pred::EQ, comp, jc);
            x = self.s.m.select(c, is, e, x);
        }
        x
    }

    fn format_load(&mut self, h: V, off: V, format: u8, channels: u32) -> Result<Vec<V>, Why> {
        let (bits, numeric) = buffer_format(format).ok_or("a buffer format")?;
        let c = self.cur;
        let total: u32 = bits.iter().sum();
        let (u, align) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let load = |l: &mut Self, at: V, n: u32| -> Vec<V> {
            let mask = l.s.m.i8((1u8 << n) - 1);
            let r = l.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                l.s.t.res_ret,
                139,
                &[h, at, u, mask, align],
            );
            (0..n)
                .map(|k| {
                    let x = l.s.m.extract(c, r, k);
                    l.as_int(x)
                })
                .collect()
        };
        let words = if total < 32 {
            let (not3, three) = (self.s.m.i32(!3), self.s.m.i32(3));
            let at = self.s.m.bin(c, Bin::And, off, not3);
            let w = load(self, at, 1)[0];
            let byte = self.s.m.bin(c, Bin::And, off, three);
            let sh = self.s.m.bin(c, Bin::Shl, byte, three);
            vec![self.s.m.bin(c, Bin::LShr, w, sh)]
        } else {
            load(self, off, total / 32)
        };
        let float = |l: &mut Self, f: V| l.as_int(f);
        let mut out = Vec::new();
        let mut at = 0;
        for &w in bits {
            let word = words[(at / 32) as usize];
            let field = if w == 32 {
                word
            } else {
                let sh = self.s.m.i32(at % 32);
                let t = self.s.m.bin(c, Bin::LShr, word, sh);
                let m = self.s.m.i32((1 << w) - 1);
                self.s.m.bin(c, Bin::And, t, m)
            };
            at += w;
            let signed = |l: &mut Self| {
                if w == 32 {
                    return field;
                }
                let k = l.s.m.i32(32 - w);
                let t = l.s.m.bin(c, Bin::Shl, field, k);
                l.s.m.bin(c, Bin::AShr, t, k)
            };
            let f32t = self.s.t.f32;
            let x = match numeric {
                Numeric::Unorm => {
                    let top = (1u64 << w) - 1;
                    let f = self.s.m.cast(c, Cast::UiToFp, field, f32t);
                    let q = if w <= 16 {
                        self.norm_quotient_f32(f, w)
                    } else {
                        let max = self.s.m.f32((top as f32).to_bits());
                        self.s.m.bin(c, Bin::SDiv, f, max)
                    };
                    let (high, one) = (self.s.m.i32(top as u32), self.s.m.f32(1.0f32.to_bits()));
                    let at_top = self.s.m.cmp(c, pred::EQ, field, high);
                    let q = self.s.m.select(c, at_top, one, q);
                    float(self, q)
                }
                Numeric::Snorm => {
                    let s = signed(self);
                    let top = (1u32 << (w - 1)) - 1;
                    let f = self.s.m.cast(c, Cast::SiToFp, s, f32t);
                    let q = if w <= 17 {
                        self.norm_quotient_f32(f, w - 1)
                    } else {
                        let max = self.s.m.f32((top as f32).to_bits());
                        self.s.m.bin(c, Bin::SDiv, f, max)
                    };
                    let (high, one) = (self.s.m.i32(top), self.s.m.f32(1.0f32.to_bits()));
                    let at_top = self.s.m.cmp(c, pred::SGE, s, high);
                    let q = self.s.m.select(c, at_top, one, q);
                    let low = self.s.m.i32(top.wrapping_neg());
                    let minus_one = self.s.m.f32((-1.0f32).to_bits());
                    let at_bottom = self.s.m.cmp(c, pred::SLE, s, low);
                    let q = self.s.m.select(c, at_bottom, minus_one, q);
                    float(self, q)
                }
                Numeric::Uscaled => {
                    let f = self.s.m.cast(c, Cast::UiToFp, field, f32t);
                    float(self, f)
                }
                Numeric::Sscaled => {
                    let s = signed(self);
                    let f = self.s.m.cast(c, Cast::SiToFp, s, f32t);
                    float(self, f)
                }
                Numeric::Uint => field,
                Numeric::Sint => signed(self),
                Numeric::Float if w == 32 => field,
                Numeric::Float => {
                    let h = match half_shift(w) {
                        0 => field,
                        k => {
                            let sh = self.s.m.i32(k);
                            self.s.m.bin(c, Bin::Shl, field, sh)
                        }
                    };
                    let f = self
                        .s
                        .op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[h]);
                    float(self, f)
                }
            };
            out.push(x);
        }
        let one = match numeric {
            Numeric::Uint | Numeric::Sint => 1,
            _ => 1.0f32.to_bits(),
        };
        for k in out.len() as u32..channels {
            out.push(self.s.m.i32(if k == 3 { one } else { 0 }));
        }
        out.truncate(channels as usize);
        Ok(out)
    }

    fn norm_quotient_f32(&mut self, fa: V, w: u32) -> V {
        if w <= 1 {
            return fa;
        }
        let c = self.cur;
        let (hi_bits, lo_bits) = norm_quotient_consts(w);
        let hi = self.s.m.f32(hi_bits);
        let lo = self.s.m.f32(lo_bits);
        let corr = self.s.m.bin(c, Bin::Mul, fa, lo);
        self.fmad(fa, hi, corr)
    }

    fn built_offset(&mut self, src: &Source) -> Result<(u32, Option<V>), Why> {
        match src {
            Source::Built { address, .. } => {
                let mut x = match address.dynamic {
                    Some(v) => Some(self.i32_of(v)?),
                    None => None,
                };
                if let Some(bias) = self.root_bias(address.param) {
                    x = Some(match x {
                        Some(d) => self.s.m.bin(self.cur, Bin::Add, d, bias),
                        None => bias,
                    });
                }
                Ok((address.offset, x))
            }
            _ => Ok((0, None)),
        }
    }

    fn root_bias(&mut self, param: usize) -> Option<V> {
        use super::shader::USER_VIEW_BIAS;
        let rp = *self.x.native.layout.get(param)?;
        if rp.root != RootType::Descriptor {
            return None;
        }
        let kind = self
            .x
            .native
            .used
            .iter()
            .find(|u| u.user_data == rp.user_data)
            .map(|u| u.kind);
        let biased = match kind {
            Some(ResourceType::Uav) => true,
            Some(ResourceType::Srv) => crate::spill::is_spilled(self.x.native),
            _ => false,
        };
        biased.then(|| self.host_word(RootType::Other(USER_VIEW_BIAS), rp.slot, 0))
    }

    fn used_kind(&self, src: &Source) -> Option<&'a UsedResource> {
        if let Source::Phi { args, .. } | Source::Select { args, .. } | Source::Lanes { args, .. } =
            src
        {
            return self.used_kind(args.first()?);
        }
        if let Source::LanePhi { args, .. } = src {
            return args.iter().flatten().find_map(|a| self.used_kind(a));
        }
        if let Source::Built { address, .. } = src {
            let rp = self.x.native.layout.get(address.param)?;
            return self
                .x
                .native
                .used
                .iter()
                .find(|u| u.root == RootType::Descriptor && u.user_data == rp.user_data);
        }
        let (Source::Loaded { load, first } | Source::Fetched { load, first }) = src else {
            return None;
        };
        let a = self.scalar.get(load)?;
        let rp = self.x.native.layout.get(a.param)?;
        if rp.root != RootType::Table {
            return None;
        }
        let dword = (a.offset / 4) + u32::from(*first);
        self.x
            .native
            .used
            .iter()
            .filter(|u| {
                u.root == RootType::Table
                    && u.user_data == rp.user_data
                    && u.table_offset_dwords <= dword
            })
            .max_by_key(|u| u.table_offset_dwords)
    }

    fn size_view_handle(
        &mut self,
        site: Site,
        first: u8,
        src: &Source,
        props: (u32, u32),
        buffer: bool,
    ) -> Result<V, Why> {
        if !buffer || self.x.res.waterfall.loads.contains(&site) {
            return self.handle(site, src, false, props);
        }
        let index = self.heap_index(site, first, false)?;
        let index = self.listed(src, index, false, props);
        Ok(self.s.heap_handle(self.cur, index, false, true, props))
    }

    fn handle(
        &mut self,
        site: Site,
        src: &Source,
        sampler: bool,
        props: (u32, u32),
    ) -> Result<V, Why> {
        match src {
            Source::Loaded { load, first } => {
                let bundle = self.bundled(src, sampler, props);
                let key = (self.cur, *load, *first, sampler, props);
                if let Some(&h) = self.handles.get(&key) {
                    return Ok(h);
                }
                let index = self.heap_index(*load, *first, sampler)?;
                let index = self.listed(src, index, sampler, props);
                let per_lane = self.x.res.waterfall.loads.contains(load);
                let h = if let Some(slot) = bundle {
                    if sampler {
                        self.s.fixed_sampler(slot, props.0 & 0x8000 != 0)
                    } else if props == (0x100b, 0) {
                        self.s.root_uav_handle(slot)
                    } else if props == (11, 0) {
                        self.sized_table(slot);
                        self.s.root_srv_handle(slot)
                    } else {
                        self.s.fixed_texture(slot, props.0 & 0x1000 != 0)
                    }
                } else if sampler && let Some(slot) = self.promoted_sampler(*load, *first, props) {
                    self.s.fixed_sampler(slot, props.0 & 0x8000 != 0)
                } else if !sampler && props == (11, 0)
                    && let Some(slot) = self.promoted_raw(src, 2)
                {
                    self.s.root_srv_handle(slot)
                } else if !sampler && let Some(slot) = self.promoted_texture(src, props) {
                    self.s.fixed_texture(slot, props.0 & 0x1000 != 0)
                } else {
                    self.s.heap_handle(self.cur, index, sampler, per_lane, props)
                };
                self.handles.insert(key, h);
                Ok(h)
            }
            Source::Constant(words) if sampler => {
                let words: [u32; 4] = words
                    .get(..4)
                    .and_then(|w| w.try_into().ok())
                    .ok_or("a sampler constant")?;
                let cmp = props.0 & 0x8000 != 0;
                let cmps = self.s.cmp_samplers;
                let found = (0..self.samplers.len())
                    .position(|n| self.samplers[n] == words && (cmps >> n & 1 != 0) == cmp);
                let n = match found {
                    Some(n) => n,
                    None => {
                        let n = self.samplers.len();
                        if n >= 64 {
                            return Err("more than 64 immediate samplers");
                        }
                        self.samplers.push(words);
                        if cmp {
                            self.s.cmp_samplers |= 1 << n;
                        }
                        n
                    }
                };
                Ok(self.s.sampler_handle(self.cur, n as u32))
            }
            Source::Constant(_) => Err("a constant resource descriptor"),
            Source::Built { address, .. } => {
                let rp = *self
                    .x
                    .native
                    .layout
                    .get(address.param)
                    .ok_or("a descriptor built around a table in the code")?;
                let kind = self
                    .x
                    .native
                    .used
                    .iter()
                    .find(|u| u.user_data == rp.user_data)
                    .map(|u| u.kind);
                match (rp.root, kind, props.0) {
                    (RootType::Descriptor, Some(ResourceType::Cbv) | None, 13) => {
                        Ok(self.s.root_cbv_handle(rp.slot))
                    }
                    (RootType::Descriptor, Some(ResourceType::Srv), 11) => {
                        Ok(self.s.root_srv_handle(rp.slot))
                    }
                    (RootType::Descriptor, Some(ResourceType::Uav), 11 | 0x100b) => {
                        Ok(self.s.root_uav_handle(rp.slot))
                    }
                    (RootType::Descriptor, Some(ResourceType::Srv), 0x100b) => {
                        Err("a write through a root SRV")
                    }
                    _ => Err("a typed root view"),
                }
            }
            Source::Phi { block, args } => {
                let _ = site;
                let per_lane = self.split_join(src)?;
                let phi = self.descriptor_phi(*block, args, sampler, 8)?;
                let phi = self.listed(src, phi, sampler, props);
                Ok(self.s.heap_handle(self.cur, phi, sampler, per_lane, props))
            }
            Source::Select { scc, args } => {
                let per_lane = self.split_join(src)?;
                let index = self.select_index(*scc, args, sampler)?;
                let index = self.listed(src, index, sampler, props);
                Ok(self.s.heap_handle(self.cur, index, sampler, per_lane, props))
            }
            Source::Fetched { .. } | Source::Lanes { .. } | Source::LanePhi { .. } => {
                let index = self.lane_heap_index(src, sampler)?;
                let index = self.listed(src, index, sampler, props);
                Ok(self.s.heap_handle(self.cur, index, sampler, true, props))
            }
        }
    }

    fn whole_blocks(&self) -> Option<&[bool]> {
        self.whole_blocks.get_or_init(|| all_lane_blocks(self.x.st)).as_deref()
    }

    fn split_join(&self, src: &Source) -> Result<bool, Why> {
        if self.joined_alike(src) {
            return Ok(false);
        }
        let wave = if self.x.native.wave64 { 64 } else { 32 };
        let whole = self.whole_blocks();
        let widenable = matches!(self.x.native.io, StageIo::Cs(cs) if cs.threads.iter().product::<u32>() <= wave)
            && !(self.x.native.wave64 && host_uses_wave32())
            && !LANE_PAIRS.get()
            && !LOCAL_WAVES.get()
            && split_join_widening()
            && whole.is_some();
        if !widenable || SPLIT_JOINS.get() {
            return Ok(true);
        }
        let mut preds = Vec::new();
        let mut visited: HashSet<*const Source> = HashSet::new();
        fn split_preds_dag(
            p: &Program,
            whole: Option<&[bool]>,
            src: &Source,
            visited: &mut HashSet<*const Source>,
            out: &mut Vec<usize>,
        ) {
            if !visited.insert(src as *const Source) {
                return;
            }
            match src {
                Source::Phi { block, args } => {
                    for &q in &p.blocks[*block].preds {
                        if !whole.is_some_and(|w| w.get(q).copied().unwrap_or(false)) {
                            out.push(q);
                        }
                    }
                    args.iter().for_each(|a| split_preds_dag(p, whole, a, visited, out));
                }
                Source::Select { args, .. } => args.iter().for_each(|a| split_preds_dag(p, whole, a, visited, out)),
                _ => {}
            }
        }
        split_preds_dag(self.x.p, whole, src, &mut visited, &mut preds);
        preds.into_iter().for_each(need);
        self.split_join_needed.set(true);
        Ok(true)
    }

    fn joined_alike(&self, src: &Source) -> bool {
        let key = src as *const Source;
        if let Some(&cached) = self.joined_alike_memo.borrow().get(&key) {
            return cached;
        }
        if super::uniform_joins::proven(self.x.native, self.x.p, self.x.st, src) { self.joined_alike_memo.borrow_mut().insert(key, true); return true; }
        let ans = match src {
            Source::Phi { block, args } => {
                let wb = self.whole_blocks();
                let whole = |q: &usize| wb.is_some_and(|w| w.get(*q).copied().unwrap_or(false));
                self.x.p.blocks[*block].preds.iter().all(whole) && args.iter().all(|a| self.joined_alike(a))
            }
            Source::Select { args, .. } => args.iter().all(|a| self.joined_alike(a)),
            Source::Fetched { .. } | Source::Lanes { .. } | Source::LanePhi { .. } => false,
            Source::Loaded { .. } | Source::Built { .. } | Source::Constant(_) => true,
        };
        self.joined_alike_memo.borrow_mut().insert(key, ans);
        ans
    }

    fn listed(&mut self, src: &Source, index: V, sampler: bool, props: (u32, u32)) -> V {
        if sampler {
            return index;
        }
        if props != (11, 0) {
            self.note_slot(src);
            return index;
        }
        if self.through_tables(src, false) { self.in_heap(index).1 } else { index }
    }

    fn read_as_numbers(&self, site: Site, inst: &Inst) -> bool {
        let p = self.x.p;
        let r = &self.readers;
        let mut values: HashSet<Value> = inst.writes.iter().map(|w| w.1).collect();
        let mut work: Vec<Value> = values.iter().copied().collect();
        while let Some(v) = work.pop() {
            for &phi in r.phis.get(&v).into_iter().flatten() {
                if values.insert(phi) {
                    work.push(phi);
                }
            }
        }
        let none = HashSet::new();
        let takes = r.taken.get(&site).unwrap_or(&none);
        values.iter().flat_map(|v| r.insts.get(v).into_iter().flatten()).any(|&(b, i)| {
            let at = &p.blocks[b].insts[i];
            !takes.contains(&(b, i)) && {
                let operands = crate::ir::operand_reads(p, at);
                at.reads.iter().any(|r| values.contains(&r.1) && operands.contains(&r.0))
            }
        })
    }

    fn note_slot(&mut self, src: &Source) {
        for leaf in src.leaves() {
            let (Source::Loaded { load, first } | Source::Fetched { load, first }) = leaf else {
                continue;
            };
            let Some(a) = self.scalar.get(load) else {
                continue;
            };
            let Some(rp) = self.x.native.layout.get(a.param) else {
                continue;
            };
            if rp.root != RootType::Table {
                continue;
            }
            let fixed = matches!(leaf, Source::Loaded { .. })
                && a.dynamic.is_none()
                && !self.x.res.waterfall.loads.contains(load);
            let entry = if fixed { (a.offset / 4 + u32::from(*first)) / 8 } else { super::EVERY_ENTRY };
            self.slot_entries.insert((rp.slot, entry));
        }
    }

    fn in_heap(&mut self, entry: V) -> (V, V, V) {
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let in_heap = self.s.m.cmp(c, pred::SLT, entry, zero);
        let heap_view = self.s.m.i32(super::shader::heap_view_slot());
        let slot = self.s.m.select(c, in_heap, heap_view, entry);
        let four = self.s.m.i32(4);
        let offset = self.s.m.bin(c, Bin::Shl, entry, four);
        (in_heap, slot, offset)
    }

    fn through_tables(&self, src: &Source, all: bool) -> bool {
        let mut leaves = Vec::new();
        fn walk<'s>(src: &'s Source, leaves: &mut Vec<&'s Source>) {
            match src {
                Source::Phi { args, .. } | Source::Select { args, .. } | Source::Lanes { args, .. } => {
                    args.iter().for_each(|a| walk(a, leaves));
                }
                Source::LanePhi { args, .. } => args.iter().flatten().for_each(|a| walk(a, leaves)),
                _ => leaves.push(src),
            }
        }
        walk(src, &mut leaves);
        let tabled = |leaf: &&Source| match leaf {
            Source::Loaded { load, .. } | Source::Fetched { load, .. } => self
                .scalar
                .get(load)
                .and_then(|a| self.x.native.layout.get(a.param))
                .is_some_and(|p| p.root == RootType::Table),
            _ => false,
        };
        if all {
            !leaves.is_empty() && leaves.iter().all(tabled)
        } else {
            leaves.iter().any(tabled)
        }
    }

    fn table_constants(&mut self, src: &Source) -> Result<Option<(V, V)>, Why> {
        if !self.through_tables(src, false) {
            return Ok(None);
        }
        if !self.through_tables(src, true) {
            return Err("a constant view chosen between a table's and another descriptor");
        }
        let (entry, per_lane) = match src {
            Source::Loaded { load, first } => {
                let key = (self.cur, *load, *first);
                if let Some(&found) = self.constants.get(&key) {
                    return Ok(Some(found));
                }
                let entry = self.heap_index(*load, *first, false)?;
                (entry, self.x.res.waterfall.loads.contains(load))
            }
            Source::Phi { block, args } => {
                let per_lane = self.split_join(src)?;
                (self.descriptor_phi(*block, args, false, 8)?, per_lane)
            }
            Source::Select { scc, args } => {
                let per_lane = self.split_join(src)?;
                (self.select_index(*scc, args, false)?, per_lane)
            }
            Source::Fetched { .. } | Source::Lanes { .. } | Source::LanePhi { .. } => {
                (self.lane_heap_index(src, false)?, true)
            }
            Source::Built { .. } | Source::Constant(_) => return Ok(None),
        };
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let (in_heap, slot, offset) = self.in_heap(entry);
        let at = match self.direct_base(src, false) {
            Some(at) => at,
            None => self.s.m.select(c, in_heap, offset, zero),
        };
        let bundle = self.bundled(src, false, (11, 0));
        if let Some(reg) = bundle {
            self.sized_table(reg);
        }
        let h = match bundle.or_else(|| self.promoted_raw(src, 4)) {
            Some(reg) => self.s.root_srv_handle(reg),
            None => self.s.heap_handle(c, slot, false, per_lane, (11, 0)),
        };
        if let Source::Loaded { load, first } = src {
            self.constants.insert((c, *load, *first), (h, at));
        }
        Ok(Some((h, at)))
    }

    fn constants_row(&mut self, h: V, at: V, row: u32) -> V {
        let c = self.cur;
        let at = if (super::shader_opt() & super::bitcode::opt::ROW_BASE != 0
            && matches!(self.x.native.stage, HwStage::Ms | HwStage::Cs)
            || self.pixel_table())
            && bounded_constant_row(row)
        {
            let end = self.s.m.i32(super::shader::CONSTANTS_REACH as u32);
            self.s.op(c, "binary.i32", Attr::ReadNone, self.s.t.i32, 40, &[at, end])
        } else {
            at
        };
        let k = self.s.m.i32(row << 4);
        let byte = self.s.m.bin(c, Bin::Add, at, k);
        let iu = self.s.m.undef(self.s.t.i32);
        let mask = self.s.m.i8(15);
        let align = self.s.m.i32(4);
        self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[h, byte, iu, mask, align],
        )
    }

    fn constants_dword(&mut self, h: V, at: V, a: V) -> V {
        let c = self.cur;
        let whole = self.s.m.i32(!3);
        let a = self.s.m.bin(c, Bin::And, a, whole);
        let byte = self.s.m.bin(c, Bin::Add, at, a);
        let iu = self.s.m.undef(self.s.t.i32);
        let mask = self.s.m.i8(1);
        let align = self.s.m.i32(4);
        let r = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[h, byte, iu, mask, align],
        );
        let x = self.s.m.extract(c, r, 0);
        self.as_int(x)
    }

    fn note_constants(&mut self, src: &Source, end: Option<u32>) {
        let Some(place) = self.table_place(src) else {
            return;
        };
        let e = self.constant_reads.entry(place).or_insert((0, 0));
        match end {
            Some(end) => e.0 = e.0.max(end),
            None => e.1 += 1,
        }
    }

    fn select_index(&mut self, scc: Value, args: &[Source], sampler: bool) -> Result<V, Why> {
        let [
            Source::Loaded { load: a, first: fa },
            Source::Loaded { load: b, first: fb },
        ] = args[..]
        else {
            return Err("a descriptor chosen by a condition");
        };
        let cond = match self.get(scc)? {
            Val::Bit(x) => x,
            _ => return Err("SCC without a value"),
        };
        let set = self.heap_index(a, fa, sampler)?;
        let clear = self.heap_index(b, fb, sampler)?;
        Ok(self.s.m.select(self.cur, cond, set, clear))
    }

    fn descriptor_phi_valid(&self, block: usize, args: &[Source], depth: u32) -> bool {
        if self.block[block].is_none() {
            return false;
        }
        let mut any_pred = false;
        for (&q, arg) in self.x.p.blocks[block].preds.iter().zip(args) {
            if self.block[q].is_none() {
                continue;
            }
            let ok = match arg {
                Source::Loaded { .. } => true,
                Source::Phi { block: inner, args: inner_args } if depth > 0 => {
                    self.descriptor_phi_valid(*inner, inner_args, depth - 1)
                }
                _ => false,
            };
            if !ok {
                return false;
            }
            any_pred = true;
        }
        any_pred
    }

    fn fill_descriptor_phi(
        &mut self,
        phi: V,
        block: usize,
        args: &[Source],
        sampler: bool,
        depth: u32,
    ) -> Result<(), Why> {
        const WHY: Why = "a descriptor chosen by control flow";
        let p = self.x.p;
        let mut incoming = Vec::new();
        for (&q, arg) in p.blocks[block].preds.iter().zip(args) {
            if self.block[q].is_none() {
                continue;
            }
            let tail = self.tail[q].ok_or(WHY)?;
            let at = self.edges.get(&(q, block)).copied().unwrap_or(tail);
            let index = match arg {
                Source::Loaded { load, first } => {
                    let here = std::mem::replace(&mut self.cur, at);
                    let index = self.heap_index(*load, *first, sampler);
                    self.cur = here;
                    index?
                }
                Source::Phi { block: inner, args: inner_args } if depth > 0 => {
                    self.descriptor_phi(*inner, inner_args, sampler, depth - 1)?
                }
                _ => return Err(WHY),
            };
            incoming.push((index, at));
        }
        self.s.m.set_phi(phi, incoming);
        Ok(())
    }

    fn descriptor_phi(
        &mut self,
        block: usize,
        args: &[Source],
        sampler: bool,
        depth: u32,
    ) -> Result<V, Why> {
        const WHY: Why = "a descriptor chosen by control flow";
        let join = self.block[block].ok_or(WHY)?;
        let p = self.x.p;
        let pending = p.blocks[block]
            .preds
            .iter()
            .any(|&q| self.block[q].is_some() && self.tail[q].is_none());
        if pending {
            if !self.descriptor_phi_valid(block, args, depth) {
                return Err(WHY);
            }
            let phi = self.s.m.phi(join, self.s.t.i32);
            self.pending_descriptor_phis
                .push((phi, block, args.to_vec(), sampler, depth));
            return Ok(phi);
        }
        let phi = self.s.m.phi(join, self.s.t.i32);
        self.fill_descriptor_phi(phi, block, args, sampler, depth)?;
        Ok(phi)
    }

    fn chosen_samplers(
        &mut self,
        site: Site,
        src: &Source,
        props: (u32, u32),
    ) -> Result<Option<(Vec<V>, V)>, Why> {
        const WHY: Why = "a descriptor chosen by control flow";
        let Source::Phi { block, args } = src else {
            return Ok(None);
        };
        if !super::by_hash::current_lowering().chosen_samplers
            || !args.iter().all(|a| matches!(a, Source::Constant(w) if w.len() >= 4))
        {
            return Ok(None);
        }
        let p = self.x.p;
        let mut kinds: Vec<&Source> = Vec::new();
        let mut handles = Vec::new();
        let mut incoming = Vec::new();
        for (&q, arg) in p.blocks[*block].preds.iter().zip(args) {
            if self.block[q].is_none() {
                continue;
            }
            let tail = self.tail[q].ok_or(WHY)?;
            let at = self.edges.get(&(q, *block)).copied().unwrap_or(tail);
            let n = match kinds.iter().position(|k| *k == arg) {
                Some(n) => n,
                None => {
                    handles.push(self.handle(site, arg, true, props)?);
                    kinds.push(arg);
                    kinds.len() - 1
                }
            };
            incoming.push((self.s.m.i32(n as u32), at));
        }
        if handles.is_empty() {
            return Err(WHY);
        }
        let join = self.block[*block].ok_or(WHY)?;
        let phi = self.s.m.phi(join, self.s.t.i32);
        self.s.m.set_phi(phi, incoming);
        Ok(Some((handles, phi)))
    }

    fn slot_stride(&mut self, src: &Source) -> Result<Option<V>, Why> {
        let word = self.slot_word(src)?;
        Ok(word.map(|word| {
            let bits = self.s.m.i32(super::shader::VIEW_STRIDE_BITS);
            self.s.m.bin(self.cur, Bin::And, word, bits)
        }))
    }

    fn integer_view(&mut self, src: &Source) -> Result<Option<(V, V)>, Why> {
        let Some(word) = self.slot_word(src)? else {
            return Ok(None);
        };
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let [int, signed] = [super::shader::VIEW_INTEGER, super::shader::VIEW_SIGNED].map(|bit| {
            let bit = self.s.m.i32(bit);
            let x = self.s.m.bin(c, Bin::And, word, bit);
            self.s.m.cmp(c, pred::NE, x, zero)
        });
        Ok(Some((int, signed)))
    }

    fn is_heap_load(&self, load: Site) -> bool {
        self.scalar
            .get(&load)
            .and_then(|a| self.x.native.layout.get(a.param))
            .is_some_and(|p| p.root == RootType::ResourceHeap)
    }

    fn slot_word_key(
        &self,
        src: &Source,
        visited: &mut HashSet<*const Source>,
    ) -> Option<SlotWordKey> {
        match src {
            Source::Loaded { load, first } => {
                self.is_heap_load(*load).then_some(SlotWordKey::Loaded(*load, *first))
            }
            Source::Select { scc, args } if args.len() == 2 => {
                let a = self.slot_word_key(&args[0], visited)?;
                let b = self.slot_word_key(&args[1], visited)?;
                Some(SlotWordKey::Select(*scc, vec![a, b]))
            }
            Source::Lanes { mask, args } if args.len() == 2 => {
                let a = self.slot_word_key(&args[0], visited)?;
                let b = self.slot_word_key(&args[1], visited)?;
                Some(SlotWordKey::Lanes(*mask, vec![a, b]))
            }
            Source::LanePhi { block, args } => {
                self.block[*block]?;
                if !visited.insert(src as *const Source) {
                    return Some(SlotWordKey::BackRef(*block));
                }
                let mut any_some = false;
                let mut keys = Vec::new();
                for (&q, opt) in self.x.p.blocks[*block].preds.iter().zip(args) {
                    if self.block[q].is_none() {
                        continue;
                    }
                    match opt {
                        Some(a) => {
                            let Some(k) = self.slot_word_key(a, visited) else {
                                visited.remove(&(src as *const Source));
                                return None;
                            };
                            keys.push(Some(k));
                            any_some = true;
                        }
                        None => keys.push(None),
                    }
                }
                visited.remove(&(src as *const Source));
                any_some.then_some(SlotWordKey::LanePhi(*block, keys))
            }
            Source::Phi { block, args } => {
                self.block[*block]?;
                if !visited.insert(src as *const Source) {
                    return Some(SlotWordKey::BackRef(*block));
                }
                let mut keys = Vec::new();
                for (&q, a) in self.x.p.blocks[*block].preds.iter().zip(args) {
                    if self.block[q].is_none() {
                        continue;
                    }
                    let Some(k) = self.slot_word_key(a, visited) else {
                        visited.remove(&(src as *const Source));
                        return None;
                    };
                    keys.push(k);
                }
                visited.remove(&(src as *const Source));
                (!keys.is_empty()).then_some(SlotWordKey::Phi(*block, keys))
            }
            _ => None,
        }
    }

    fn load_clamped_slot_word(&mut self, slot: V) -> V {
        let c = self.cur;
        let last = self.s.m.i32(super::shader::SLOT_STRIDES_COUNT - 1);
        let i32t = self.s.t.i32;
        let slot = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[slot, last]);
        let two = self.s.m.i32(2);
        let byte = self.s.m.bin(c, Bin::Shl, slot, two);
        let h = self.s.root_srv_handle(super::shader::SLOT_STRIDES);
        let iu = self.s.m.undef(self.s.t.i32);
        let mask = self.s.m.i8(1);
        let align = self.s.m.i32(4);
        let r = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[h, byte, iu, mask, align],
        );
        #[cfg(test)]
        {
            self.slot_word_loads_emitted += 1;
        }
        let f = self.s.m.extract(c, r, 0);
        self.as_int(f)
    }

    fn fill_slot_word_phi(
        &mut self,
        phi: V,
        block: usize,
        args: PendingSlotWordArgsRef<'_>,
    ) -> Result<(), Why> {
        let p = self.x.p;
        let mut incoming = Vec::new();
        match args {
            PendingSlotWordArgsRef::Phi(args) => {
                for (&q, arg) in p.blocks[block].preds.iter().zip(args) {
                    if self.block[q].is_none() {
                        continue;
                    }
                    let tail = self.tail[q].ok_or("a descriptor joined from a later block")?;
                    let at = self.edges.get(&(q, block)).copied().unwrap_or(tail);
                    let here = std::mem::replace(&mut self.cur, at);
                    let res = self.slot_word(arg);
                    self.cur = here;
                    let word = res?.ok_or("a composite slot_word without a heap leaf")?;
                    incoming.push((word, at));
                }
            }
            PendingSlotWordArgsRef::LanePhi(args) => {
                for (&q, arg) in p.blocks[block].preds.iter().zip(args) {
                    if self.block[q].is_none() {
                        continue;
                    }
                    let tail = self.tail[q].ok_or("a descriptor joined from a later block")?;
                    let at = self.edges.get(&(q, block)).copied().unwrap_or(tail);
                    let word = match arg {
                        Some(arg) => {
                            let here = std::mem::replace(&mut self.cur, at);
                            let res = self.slot_word(arg);
                            self.cur = here;
                            res?.ok_or("a composite slot_word without a heap leaf")?
                        }
                        None => self.s.m.i32(0),
                    };
                    incoming.push((word, at));
                }
            }
        }
        self.s.m.set_phi(phi, incoming);
        Ok(())
    }

    fn slot_word(&mut self, src: &Source) -> Result<Option<V>, Why> {
        match src {
            Source::Loaded { load, first } => {
                if !self.is_heap_load(*load) {
                    return Ok(None);
                }
                let key = (self.cur, *load, *first);
                if let Some(&v) = self.strides.get(&key) {
                    return Ok(Some(v));
                }
                let slot = self.heap_index(*load, *first, false)?;
                let v = self.load_clamped_slot_word(slot);
                self.strides.insert(key, v);
                Ok(Some(v))
            }
            Source::Lanes { mask, args } | Source::Select { scc: mask, args }
                if args.len() == 2 =>
            {
                let Some(key) = self.slot_word_key(src, &mut HashSet::new()) else {
                    return Ok(None);
                };
                let cache_key = (self.cur, key);
                if let Some(&v) = self.composite_strides.get(&cache_key) {
                    return Ok(Some(v));
                }
                let cond = if matches!(src, Source::Lanes { .. }) {
                    let &m = self
                        .x
                        .st
                        .masks
                        .get(mask)
                        .ok_or("a descriptor chosen per lane by an untracked mask")?;
                    self.boolean(m, self.cur)?
                } else {
                    match self.get(*mask)? {
                        Val::Bit(x) => x,
                        _ => return Err("SCC without a value"),
                    }
                };
                let (Some(set), Some(clear)) =
                    (self.slot_word(&args[0])?, self.slot_word(&args[1])?)
                else {
                    return Ok(None);
                };
                let v = self.s.m.select(self.cur, cond, set, clear);
                #[cfg(test)]
                {
                    self.slot_word_composites_emitted += 1;
                }
                self.composite_strides.insert(cache_key, v);
                Ok(Some(v))
            }
            Source::LanePhi { block, args } => {
                self.slot_word_phi(src, *block, PendingSlotWordArgsRef::LanePhi(args))
            }
            Source::Phi { block, args } => {
                self.slot_word_phi(src, *block, PendingSlotWordArgsRef::Phi(args))
            }
            _ => Ok(None),
        }
    }

    fn slot_word_phi(
        &mut self,
        src: &Source,
        block: usize,
        args: PendingSlotWordArgsRef<'_>,
    ) -> Result<Option<V>, Why> {
        let Some(key) = self.slot_word_key(src, &mut HashSet::new()) else {
            return Ok(None);
        };
        let join = self.block[block].expect("checked by slot_word_key");
        let cache_key = (join, key);
        if let Some(&v) = self.composite_strides.get(&cache_key) {
            return Ok(Some(v));
        }
        let phi = self.s.m.phi(join, self.s.t.i32);
        #[cfg(test)]
        {
            self.slot_word_composites_emitted += 1;
        }
        self.composite_strides.insert(cache_key, phi);
        let pending = self.x.p.blocks[block]
            .preds
            .iter()
            .any(|&q| self.block[q].is_some() && self.tail[q].is_none());
        if pending {
            let owned = match args {
                PendingSlotWordArgsRef::Phi(a) => PendingSlotWordArgs::Phi(a.to_vec()),
                PendingSlotWordArgsRef::LanePhi(a) => PendingSlotWordArgs::LanePhi(a.to_vec()),
            };
            self.pending_slot_words.push(PendingSlotWord { phi, block, args: owned });
        } else {
            self.fill_slot_word_phi(phi, block, args)?;
        }
        Ok(Some(phi))
    }

    fn view_shift(&mut self, src: &Source) -> Result<Option<V>, Why> {
        let index = match src {
            Source::Built { .. } | Source::Constant(_) => return Ok(None),
            Source::Loaded { load, first } => {
                let key = (self.cur, *load, *first);
                if let Some(&v) = self.shifts.get(&key) {
                    return Ok(Some(v));
                }
                let index = self.heap_index(*load, *first, false)?;
                let v = self.listed_shift(src, index);
                self.shifts.insert(key, v);
                return Ok(Some(v));
            }
            Source::Phi { block, args } => self.descriptor_phi(*block, args, false, 8)?,
            Source::Select { scc, args } => self.select_index(*scc, args, false)?,
            Source::Fetched { .. } | Source::Lanes { .. } | Source::LanePhi { .. } => {
                self.lane_heap_index(src, false)?
            }
        };
        Ok(Some(self.listed_shift(src, index)))
    }

    fn listed_shift(&mut self, src: &Source, index: V) -> V {
        if !self.through_tables(src, false) {
            return self.shift_at(index);
        }
        if let Some(base) = self.direct_base(src, true) {
            return base;
        }
        let (in_heap, _, offset) = self.in_heap(index);
        let shift = self.shift_at(index);
        self.s.m.select(self.cur, in_heap, offset, shift)
    }

    fn shift_at(&mut self, index: V) -> V {
        let c = self.cur;
        let last = self.s.m.i32(super::shader::SLOT_STRIDES_COUNT - 1);
        let i32t = self.s.t.i32;
        let slot = self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
        let two = self.s.m.i32(2);
        let byte = self.s.m.bin(c, Bin::Shl, slot, two);
        let h = self.s.root_srv_handle(super::shader::SLOT_SHIFTS);
        let iu = self.s.m.undef(self.s.t.i32);
        let mask = self.s.m.i8(1);
        let align = self.s.m.i32(4);
        let r = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[h, byte, iu, mask, align],
        );
        let f = self.s.m.extract(c, r, 0);
        self.as_int(f)
    }

    fn shifted(&mut self, off: V, shift: V) -> V {
        let c = self.cur;
        if shift_clamp_on() {
            let (base, k) = self.s.m.base_and_constant(off);
            if k < SHIFT_CLAMP_MOST_K {
                let i32t = self.s.t.i32;
                let most = self.s.m.i32(SHIFT_CLAMP_BASE);
                let mut clamp = |me: &mut Self, v: V| match me.shift_bases.get(&(c, v, most)) {
                    Some(&t) => t,
                    None => {
                        let t = me.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[v, most]);
                        me.shift_bases.insert((c, v, most), t);
                        t
                    }
                };
                let s = clamp(self, shift);
                let t = match base {
                    Some(b) => match self.shift_bases.get(&(c, b, shift)) {
                        Some(&t) => t,
                        None => {
                            let m = clamp(self, b);
                            let t = self.s.m.bin(c, Bin::Add, m, s);
                            self.shift_bases.insert((c, b, shift), t);
                            t
                        }
                    },
                    None => s,
                };
                if k == 0 {
                    return t;
                }
                let k = self.s.m.i32(k);
                return self.s.m.bin(c, Bin::Add, t, k);
            }
        }
        let biased = self.s.m.bin(c, Bin::Add, off, shift);
        let wrapped = self.s.m.cmp(c, pred::IULT, biased, shift);
        self.s.m.select(c, wrapped, off, biased)
    }

    fn lane_heap_index(&mut self, src: &Source, sampler: bool) -> Result<V, Why> {
        match src {
            Source::Loaded { load, first } => self.heap_index(*load, *first, sampler),
            Source::Fetched { load, first } => self.fetched_index(*load, *first, sampler),
            Source::Lanes { mask, args } | Source::Select { scc: mask, args } => {
                let [a, b] = &args[..] else {
                    return Err("a descriptor chosen per lane");
                };
                let cond = if matches!(src, Source::Lanes { .. }) {
                    let &m = self
                        .x
                        .st
                        .masks
                        .get(mask)
                        .ok_or("a descriptor chosen per lane by an untracked mask")?;
                    self.boolean(m, self.cur)?
                } else {
                    match self.get(*mask)? {
                        Val::Bit(x) => x,
                        _ => return Err("SCC without a value"),
                    }
                };
                let set = self.lane_heap_index(a, sampler)?;
                let clear = self.lane_heap_index(b, sampler)?;
                Ok(self.s.m.select(self.cur, cond, set, clear))
            }
            Source::LanePhi { block, args } => {
                let join =
                    self.block[*block].ok_or("a per-lane descriptor chosen by control flow")?;
                let mut incoming = Vec::new();
                for (&q, arg) in self.x.p.blocks[*block].preds.iter().zip(args) {
                    if self.block[q].is_none() {
                        continue;
                    }
                    let tail =
                        self.tail[q].ok_or("a per-lane descriptor joined from a later block")?;
                    let at = self.edges.get(&(q, *block)).copied().unwrap_or(tail);
                    let index = match arg {
                        Some(arg) => {
                            let here = std::mem::replace(&mut self.cur, at);
                            let index = self.lane_heap_index(arg, sampler);
                            self.cur = here;
                            index?
                        }
                        None => self.s.m.i32(0),
                    };
                    incoming.push((index, at));
                }
                let phi = self.s.m.phi(join, self.s.t.i32);
                self.s.m.set_phi(phi, incoming);
                Ok(phi)
            }
            _ => Err("a per-lane descriptor from neither a heap load nor a choice of them"),
        }
    }

    fn fetched_index(&mut self, load: Site, first: u8, sampler: bool) -> Result<V, Why> {
        const WHY: Why = "a per-lane descriptor load";
        let a = *self
            .scalar
            .get(&load)
            .ok_or("an untracked descriptor load")?;
        let root = match self.x.native.layout.get(a.param).map(|p| p.root) {
            Some(root @ (RootType::Table | RootType::ResourceHeap | RootType::SamplerHeap)) => root,
            _ => return Err("a descriptor outside the heaps"),
        };
        let li: &Inst = &self.x.p.blocks[load.0].insts[load.1];
        let Fields::Flat {
            addr: Some(Operand::Vector { reg, .. }),
            saddr,
            offset,
            ..
        } = li.fields
        else {
            return Err(WHY);
        };
        let c = self.cur;
        let mut at = self.i32_of(li.read(Reg::V(reg)).ok_or(WHY)?)?;
        if let Some(Operand::Scalar { code, .. }) = saddr
            && code != NULL
        {
            let base = self.i32_of(li.read(Reg::S(code)).ok_or(WHY)?)?;
            at = self.s.m.bin(c, Bin::Add, base, at);
        }
        let k = self
            .s
            .m
            .i32((offset as i32 as u32).wrapping_add(4 * u32::from(first)));
        at = self.s.m.bin(c, Bin::Add, at, k);
        Ok(self.heap_slot(root, at, sampler))
    }

    fn heap_index(&mut self, load: Site, first: u8, sampler: bool) -> Result<V, Why> {
        let a = *self
            .scalar
            .get(&load)
            .ok_or("an untracked descriptor load")?;
        let root = match self.x.native.layout.get(a.param).map(|p| p.root) {
            Some(root @ (RootType::Table | RootType::ResourceHeap | RootType::SamplerHeap)) => root,
            _ => return Err("a descriptor outside the heaps"),
        };
        let li: &Inst = &self.x.p.blocks[load.0].insts[load.1];
        let Fields::Smem {
            base,
            offset,
            soffset,
            ..
        } = &li.fields
        else {
            return Err("a descriptor load");
        };
        let Operand::Scalar { code, .. } = *base else {
            return Err("a descriptor load");
        };
        let c = self.cur;
        let base = li.read(Reg::S(code)).ok_or("a descriptor load")?;
        let mut addr = self.i32_of(base)?;
        let delta = (*offset as u32).wrapping_add(4 * u32::from(first));
        if let Some(word) = self.promoted_word(load, first, sampler) {
            return Ok(word);
        }
        let pixel = self.pixel_table();
        if root == RootType::Table
            && !sampler
            && (pixel || matches!(self.x.native.stage, HwStage::Ms | HwStage::Cs)
                && super::shader_opt() & super::bitcode::opt::TABLE_WIDE != 0)
            && (self.params.get(&base) == Some(&(a.param, 0)) || pixel && a.offset == *offset as u32)
            && a.dynamic.is_none()
            && matches!(soffset, Operand::Scalar { code: NULL, .. })
            && (0..0x100000).contains(&(*offset as i32))
            && delta.is_multiple_of(32)
        {
            let five = self.s.m.i32(5);
            let two = self.s.m.i32(2);
            let index = self.s.m.bin(c, Bin::LShr, addr, five);
            let start = self.s.m.bin(c, Bin::Shl, index, two);
            let k = self.s.m.i32(delta / 8);
            let byte = self.s.m.bin(c, Bin::Add, start, k);
            return Ok(self.table_entry(byte));
        }
        let k = self.s.m.i32(delta);
        addr = self.s.m.bin(c, Bin::Add, addr, k);
        if !matches!(soffset, Operand::Scalar { code: NULL, .. }) {
            let so = self.operand(li, soffset)?;
            addr = self.s.m.bin(c, Bin::Add, addr, so);
        }
        Ok(self.heap_slot(root, addr, sampler))
    }

    fn pixel_table(&self) -> bool {
        self.x.native.stage == HwStage::Ps && super::shader::pixel_table(super::by_hash::current_hash())
    }

    fn table_entry(&mut self, byte: V) -> V {
        let c = self.cur;
        let i32t = self.s.t.i32;
        let h = self.s.root_srv_handle(super::shader::SLOT_TABLES);
        let iu = self.s.m.undef(i32t);
        let mask = self.s.m.i8(1);
        let align = self.s.m.i32(4);
        let r = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            139,
            &[h, byte, iu, mask, align],
        );
        let f = self.s.m.extract(c, r, 0);
        self.as_int(f)
    }

    fn heap_slot(&mut self, root: RootType, addr: V, sampler: bool) -> V {
        let c = self.cur;
        let shift = self.s.m.i32(if sampler { 4 } else { 5 });
        let index = self.s.m.bin(c, Bin::LShr, addr, shift);
        if sampler {
            return index;
        }
        let i32t = self.s.t.i32;
        match root {
            RootType::Table => {
                let two = self.s.m.i32(2);
                let byte = self.s.m.bin(c, Bin::Shl, index, two);
                self.table_entry(byte)
            }
            RootType::ResourceHeap => match super::shader::view_title_limit() {
                0 => index,
                limit => {
                    let end = self.s.m.i32(limit);
                    self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[index, end])
                }
            },
            _ => index,
        }
    }

    fn valu(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let name = inst.name();
        if self.x.res.waterfall.compares.contains(&(b, i)) {
            self.lane(inst, Some(true));
            return Ok(());
        }
        if let Some(rest) = name.strip_prefix("v_cmp_").or(name.strip_prefix("v_cmpx_")) {
            let free = self.scalars.compares.contains(&(b, i))
                && super::made::operands(self.x.p, inst)
                    .into_iter()
                    .filter(|r| matches!(r, Reg::V(_)))
                    .all(|r| inst.read(r).is_some_and(|x| self.free.contains_key(&x)));
            self.free_on = free;
            let r = if v.dpp.is_some() {
                Err("a compare with DPP")
            } else {
                self.compare(inst, rest)
            };
            self.free_on = false;
            if free
                && r.is_ok()
                && let Some(Operand::Scalar { code, .. }) = v.dst
                && let Some(lo) = inst.write(Reg::S(code))
            {
                self.free_bits.insert(lo);
            }
            if let Err(why) = r {
                for &(_, w) in &inst.writes {
                    self.lane_fail.insert(w, why);
                }
            }
            return r;
        }
        let mut guard = self.guard(b, i)?;
        if let Some(d) = v.dpp {
            let (x, enable) = self.dpp(inst, d)?;
            guard = match (guard, enable) {
                (Some(g), Some(e)) => Some(self.s.m.bin(self.cur, Bin::And, g, e)),
                (g, e) => g.or(e),
            };
            self.src0 = Some(x);
        }
        self.free_on = match inst.writes.as_slice() {
            &[(Reg::V(_), w)] if self.scalars.needed.contains(&w) => super::made::operands(self.x.p, inst)
                .into_iter()
                .filter(|r| matches!(r, Reg::V(_)))
                .all(|r| inst.read(r).is_some_and(|x| self.free.contains_key(&x))),
            _ => false,
        };
        let r = self.valu_op(inst, guard);
        self.free_on = false;
        self.src0 = None;
        r
    }

    fn dpp(&mut self, inst: &Inst, dpp: Dpp) -> Result<(V, Option<V>), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let Some(&Operand::Vector { reg, .. }) = v.src.first() else {
            return Err("a DPP operand");
        };
        let value = inst.read(Reg::V(reg)).ok_or("a DPP operand")?;
        let x = self.i32_of(value)?;
        let fetched = matches!(dpp, Dpp::Row { fi: true, .. } | Dpp::Lanes { fi: true, .. }).then_some(value);
        let quad = matches!(dpp, Dpp::Row { ctrl: 0..=0xFF, .. });
        let mesh_quad = self.s.mesh.is_some() && quad;
        if !mesh_quad {
            self.cross_lane(quad)?;
        }
        let pixel_quad: Option<[u32; 4]> = match dpp {
            Dpp::Row { ctrl: ctrl @ 0..=0xFF, .. } if self.s.pixel => {
                Some(std::array::from_fn(|p| u32::from(ctrl) >> (2 * p) & 3))
            }
            _ => None,
        };
        if let (Some(pick), Dpp::Row { row_mask: 0xF, bank_mask: 0xF, .. }) = (pixel_quad, dpp) {
            return Ok((self.quad_read(x, pick, fetched), None));
        }
        let c = self.cur;
        let lane = self.lane_index();
        let k = |l: &mut Self, n: u32| l.s.m.i32(n);
        let (sixteen_mask, low) = (k(self, !15), k(self, 15));
        let row = self.s.m.bin(c, Bin::And, lane, sixteen_mask);
        let pos = self.s.m.bin(c, Bin::And, lane, low);
        let (src, inside, masks, zero) = match dpp {
            Dpp::Lanes { sel, .. } => {
                let (seven, not7, three) = (k(self, 7), k(self, !7), k(self, 3));
                let p = self.s.m.bin(c, Bin::And, lane, seven);
                let sh = self.s.m.bin(c, Bin::Mul, p, three);
                let sel = k(self, sel);
                let pick = self.s.m.bin(c, Bin::LShr, sel, sh);
                let pick = self.s.m.bin(c, Bin::And, pick, seven);
                let base = self.s.m.bin(c, Bin::And, lane, not7);
                (self.s.m.bin(c, Bin::Or, base, pick), None, None, false)
            }
            Dpp::Row {
                ctrl,
                row_mask,
                bank_mask,
                bound_ctrl,
                ..
            } => {
                let n = u32::from(ctrl & 15);
                let (src, inside) = match ctrl {
                    0..=0xFF => {
                        let (three, one, not3) = (k(self, 3), k(self, 1), k(self, !3));
                        let p = self.s.m.bin(c, Bin::And, lane, three);
                        let sh = self.s.m.bin(c, Bin::Shl, p, one);
                        let perm = k(self, u32::from(ctrl));
                        let pick = self.s.m.bin(c, Bin::LShr, perm, sh);
                        let pick = self.s.m.bin(c, Bin::And, pick, three);
                        let base = self.s.m.bin(c, Bin::And, lane, not3);
                        (self.s.m.bin(c, Bin::Or, base, pick), None)
                    }
                    0x101..=0x10F | 0x111..=0x11F => {
                        let nn = k(self, n);
                        let left = ctrl < 0x110;
                        let (op, p) = if left {
                            (Bin::Add, pred::IULT)
                        } else {
                            (Bin::Sub, pred::IUGE)
                        };
                        let s = self.s.m.bin(c, op, lane, nn);
                        let bound = if left { k(self, 16 - n) } else { nn };
                        (s, Some(self.s.m.cmp(c, p, pos, bound)))
                    }
                    0x121..=0x12F => {
                        let nn = k(self, n);
                        let t = self.s.m.bin(c, Bin::Sub, pos, nn);
                        let t = self.s.m.bin(c, Bin::And, t, low);
                        (self.s.m.bin(c, Bin::Or, row, t), None)
                    }
                    0x140 | 0x141 => {
                        let m = k(self, if ctrl == 0x140 { 15 } else { 7 });
                        let t = self.s.m.bin(c, Bin::Xor, lane, m);
                        (t, None)
                    }
                    0x150..=0x15F => {
                        let nn = k(self, n);
                        (self.s.m.bin(c, Bin::Or, row, nn), None)
                    }
                    0x160..=0x16F => {
                        let nn = k(self, n);
                        (self.s.m.bin(c, Bin::Xor, lane, nn), None)
                    }
                    _ => return Err("a DPP lane pattern"),
                };
                let masks = (row_mask != 0xF || bank_mask != 0xF).then_some((row_mask, bank_mask));
                (src, inside, masks, bound_ctrl)
            }
        };
        let mut r = if let Some(pick) = pixel_quad {
            self.quad_read(x, pick, fetched)
        } else if mesh_quad {
            self.quad_pick(x, src)
        } else {
            self.read_lane(x, src)
        };
        let mut enable = None;
        if let Some(inside) = inside {
            if zero {
                let z = k(self, 0);
                r = self.s.m.select(c, inside, r, z);
            } else {
                enable = Some(inside);
            }
        }
        if let Some((rows, banks)) = masks {
            let clane = self.console_lane();
            let (four, two, three) = (k(self, 4), k(self, 2), k(self, 3));
            let ri = self.s.m.bin(c, Bin::LShr, clane, four);
            let ri = self.s.m.bin(c, Bin::And, ri, three);
            let bi = self.s.m.bin(c, Bin::LShr, clane, two);
            let bi = self.s.m.bin(c, Bin::And, bi, three);
            let (rm, bm) = (k(self, u32::from(rows)), k(self, u32::from(banks)));
            let rb = self.s.m.bin(c, Bin::LShr, rm, ri);
            let bb = self.s.m.bin(c, Bin::LShr, bm, bi);
            let both = self.s.m.bin(c, Bin::And, rb, bb);
            let (one, z) = (k(self, 1), k(self, 0));
            let both = self.s.m.bin(c, Bin::And, both, one);
            let on = self.s.m.cmp(c, pred::NE, both, z);
            enable = Some(match enable {
                Some(e) => self.s.m.bin(c, Bin::And, e, on),
                None => on,
            });
        }
        Ok((r, enable))
    }

    fn valu_op(&mut self, inst: &Inst, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let name = inst.name();
        let c = self.cur;
        let f = |l: &mut Self, k| l.fsrc(inst, k);
        let s = |l: &mut Self, k| l.src(inst, k);
        let float = |l: &mut Self, r: V| l.write_f(inst, r, guard);
        let int = |l: &mut Self, r: V| l.write_i(inst, r, guard);
        if let Some(r) = self.valu16(inst, name, guard) {
            return r;
        }
        if let Some(op) = name.strip_prefix("v_pk_") {
            return self.packed16(inst, op, guard);
        }
        match name {
            "v_mad_u64_u32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                let x = self.src64(inst, 2)?;
                let i64t = self.s.m.int(64);
                self.s.flags |= flags::INT64;
                let a = self.s.m.cast(c, Cast::ZExt, a, i64t);
                let b = self.s.m.cast(c, Cast::ZExt, b, i64t);
                let product = self.s.m.bin(c, Bin::Mul, a, b);
                let r = self.s.m.bin(c, Bin::Add, product, x);
                let carry = self.s.m.cmp(c, pred::IULT, r, x);
                let Some(Operand::Vector { reg, .. }) = v.dst else {
                    return Err("a 64-bit result");
                };
                let (lo, hi) = self.split64(r);
                self.write(inst, Reg::V(reg), lo, guard);
                self.write(inst, Reg::V(reg + 1), hi, guard);
                if let Some(Operand::Scalar { code, .. }) = v.carry
                    && let Some(w) = inst.write(Reg::S(code))
                {
                    self.lane_bits.insert(w, carry);
                }
                for &(_, w) in &inst.writes {
                    self.vals
                        .entry(w)
                        .or_insert(Val::Missing("a lane mask read as data"));
                }
                Ok(())
            }
            "v_lshlrev_b64" | "v_lshrrev_b64" | "v_ashrrev_i64" => {
                let n = s(self, 0)?;
                let x = self.src64(inst, 1)?;
                let i64t = self.s.m.int(64);
                let k63 = self.s.m.i32(63);
                let n = self.s.m.bin(c, Bin::And, n, k63);
                let n = self.s.m.cast(c, Cast::ZExt, n, i64t);
                let op = match name {
                    "v_lshlrev_b64" => Bin::Shl,
                    "v_lshrrev_b64" => Bin::LShr,
                    _ => Bin::AShr,
                };
                let r = self.s.m.bin(c, op, x, n);
                let Some(Operand::Vector { reg, .. }) = v.dst else {
                    return Err("a 64-bit result");
                };
                let (lo, hi) = self.split64(r);
                self.write(inst, Reg::V(reg), lo, guard);
                self.write(inst, Reg::V(reg + 1), hi, guard);
                Ok(())
            }
            "v_cubeid_f32" | "v_cubesc_f32" | "v_cubetc_f32" | "v_cubema_f32" => {
                let (x, y, z) = (f(self, 0)?, f(self, 1)?, f(self, 2)?);
                let (ax, ay, az) = (self.unary(6, x), self.unary(6, y), self.unary(6, z));
                let zx = self.s.m.cmp(c, pred::OGE, az, ax);
                let zy = self.s.m.cmp(c, pred::OGE, az, ay);
                let zmaj = self.s.m.bin(c, Bin::And, zx, zy);
                let ymaj = self.s.m.cmp(c, pred::OGE, ay, ax);
                let zero = self.s.m.f32(0);
                let neg = |l: &mut Self, v: V| l.s.m.cmp(c, pred::OLT, v, zero);
                let minus = |l: &mut Self, v: V| {
                    let z = l.s.m.f32(0x8000_0000);
                    l.s.m.bin(c, Bin::Sub, z, v)
                };
                let pick = |l: &mut Self, zv: V, yv: V, xv: V| {
                    let t = l.s.m.select(c, ymaj, yv, xv);
                    l.s.m.select(c, zmaj, zv, t)
                };
                let r = match name {
                    "v_cubeid_f32" => {
                        let k = |l: &mut Self, v: f32| l.s.m.f32(v.to_bits());
                        let (nz, ny, nx) = (neg(self, z), neg(self, y), neg(self, x));
                        let (f5, f4, f3, f2, f1, f0) = (
                            k(self, 5.0),
                            k(self, 4.0),
                            k(self, 3.0),
                            k(self, 2.0),
                            k(self, 1.0),
                            k(self, 0.0),
                        );
                        let zf = self.s.m.select(c, nz, f5, f4);
                        let yf = self.s.m.select(c, ny, f3, f2);
                        let xf = self.s.m.select(c, nx, f1, f0);
                        pick(self, zf, yf, xf)
                    }
                    "v_cubesc_f32" => {
                        let (nz, nx) = (neg(self, z), neg(self, x));
                        let (mx, mz) = (minus(self, x), minus(self, z));
                        let zf = self.s.m.select(c, nz, mx, x);
                        let xf = self.s.m.select(c, nx, z, mz);
                        pick(self, zf, x, xf)
                    }
                    "v_cubetc_f32" => {
                        let ny = neg(self, y);
                        let (my, mz) = (minus(self, y), minus(self, z));
                        let yf = self.s.m.select(c, ny, mz, z);
                        pick(self, my, yf, my)
                    }
                    _ => {
                        let t = pick(self, z, y, x);
                        let two = self.s.m.f32(2.0f32.to_bits());
                        self.s.m.bin(c, Bin::Mul, t, two)
                    }
                };
                float(self, r)
            }
            "v_movrels_b32" | "v_movreld_b32" | "v_movrelsd_b32" => {
                let m0 = self.i32_of(inst.read(Reg::S(crate::ir::M0)).ok_or("M0")?)?;
                let (
                    Some(&Operand::Vector { reg: sreg, .. }),
                    Some(Operand::Vector { reg: dreg, .. }),
                ) = (v.src.first(), v.dst)
                else {
                    return Err("an M0-relative move");
                };
                let indexed_src = name != "v_movreld_b32";
                let value = if indexed_src {
                    let mut regs = Vec::new();
                    for k in 0..=255u8.saturating_sub(sreg) {
                        let Some(x) = inst.read(Reg::V(sreg + k)) else {
                            break;
                        };
                        regs.push(self.i32_of(x)?);
                    }
                    self.indexed_read(c, m0, regs)
                } else {
                    s(self, 0)?
                };
                if name == "v_movrels_b32" {
                    return int(self, value);
                }
                for k in 0..=255u8.saturating_sub(dreg) {
                    let Some(_) = inst.write(Reg::V(dreg + k)) else {
                        break;
                    };
                    let old = match inst.read(Reg::V(dreg + k)) {
                        Some(o) => self.i32_of(o)?,
                        None => self.s.m.i32(0),
                    };
                    let kk = self.s.m.i32(u32::from(k));
                    let is = self.s.m.cmp(c, pred::EQ, m0, kk);
                    let x = self.s.m.select(c, is, value, old);
                    self.write_placed(inst, Reg::V(dreg + k), x, guard);
                }
                Ok(())
            }
            "v_swap_b32" => {
                let (
                    Some(&Operand::Vector { reg: sreg, .. }),
                    Some(Operand::Vector { reg: dreg, .. }),
                ) = (v.src.first(), v.dst)
                else {
                    return Err("v_swap_b32");
                };
                let a = self.i32_of(inst.read(Reg::V(dreg)).ok_or("v_swap_b32")?)?;
                let b = self.i32_of(inst.read(Reg::V(sreg)).ok_or("v_swap_b32")?)?;
                self.write_placed(inst, Reg::V(dreg), b, guard);
                if dreg != sreg {
                    self.write_placed(inst, Reg::V(sreg), a, guard);
                }
                Ok(())
            }
            "v_ffbh_u32" | "v_ffbh_i32" => {
                let a = s(self, 0)?;
                let op = if name == "v_ffbh_u32" { 33 } else { 34 };
                let r = self
                    .s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, op, &[a]);
                int(self, r)
            }
            "v_mov_b32" => {
                let a = self.modified_src_bits(inst, 0)?;
                if v.clamp || v.omod != 0 {
                    let a = self.as_float(a);
                    return float(self, a);
                }
                int(self, a)
            }
            "v_add_f32" | "v_sub_f32" | "v_subrev_f32" | "v_mul_f32" | "v_mul_legacy_f32"
            | "v_max_f32" | "v_min_f32" => {
                let (a, bb) = (f(self, 0)?, f(self, 1)?);
                let r = match name {
                    "v_add_f32" => self.s.m.bin(c, Bin::Add, a, bb),
                    "v_sub_f32" => self.s.m.bin(c, Bin::Sub, a, bb),
                    "v_subrev_f32" => self.s.m.bin(c, Bin::Sub, bb, a),
                    "v_mul_f32" => self.s.m.bin(c, Bin::Mul, a, bb),
                    "v_mul_legacy_f32" => self.legacy_mul(inst, a, bb),
                    "v_max_f32" => self.max_min(true, a, bb),
                    _ => self.max_min(false, a, bb),
                };
                float(self, r)
            }
            "v_fma_f32" | "v_fmaak_f32" | "v_fmamk_f32" => {
                let (a, bb, cc) = (f(self, 0)?, f(self, 1)?, f(self, 2)?);
                let r = self.fmad(a, bb, cc);
                float(self, r)
            }
            "v_div_scale_f32" => {
                let (a, den, num) = (f(self, 0)?, f(self, 1)?, f(self, 2)?);
                let (ai, ni, di) = (self.as_int(a), self.as_int(num), self.as_int(den));
                let (k23, k255, kabs) = (
                    self.s.m.i32(23),
                    self.s.m.i32(0xFF),
                    self.s.m.i32(0x7FFF_FFFF),
                );
                let (zero, k23_exp, k232_exp, k96) = (
                    self.s.m.i32(0),
                    self.s.m.i32(23),
                    self.s.m.i32(232),
                    self.s.m.i32(96),
                );
                let exp_of = |l: &mut Self, x: V| {
                    let s = l.s.m.bin(c, Bin::LShr, x, k23);
                    l.s.m.bin(c, Bin::And, s, k255)
                };
                let (e1, e2) = (exp_of(self, ni), exp_of(self, di));
                let n_abs = self.s.m.bin(c, Bin::And, ni, kabs);
                let d_abs = self.s.m.bin(c, Bin::And, di, kabs);
                let z1 = self.s.m.cmp(c, pred::EQ, n_abs, zero);
                let z2 = self.s.m.cmp(c, pred::EQ, d_abs, zero);
                let any_zero = self.s.m.bin(c, Bin::Or, z1, z2);
                let special = {
                    let s1 = self.s.m.cmp(c, pred::EQ, e1, k255);
                    let s2 = self.s.m.cmp(c, pred::EQ, e2, k255);
                    let a12 = self.s.m.bin(c, Bin::Or, s1, s2);
                    self.s.m.bin(c, Bin::Or, a12, any_zero)
                };
                let is_den = self.s.m.cmp(c, pred::EQ, ai, di);
                let diff = self.s.m.bin(c, Bin::Sub, e2, e1);
                let den_tiny = self.s.m.cmp(c, pred::IULE, e2, k23_exp);
                let den_huge = self.s.m.cmp(c, pred::IUGE, e2, k232_exp);
                let num_tiny_exp = self.s.m.cmp(c, pred::IULE, e1, k23_exp);
                let num_huge = self.s.m.cmp(c, pred::IUGE, e1, k232_exp);
                let num_gap = self.s.m.cmp(c, pred::SGE, diff, k96);
                let not_den_huge = {
                    let t = self.s.m.bool(true);
                    self.s.m.bin(c, Bin::Xor, den_huge, t)
                };
                let num_gap = self.s.m.bin(c, Bin::And, num_gap, not_den_huge);
                let num_tiny = self.s.m.bin(c, Bin::Or, num_tiny_exp, num_gap);
                let up_raw = self.s.m.select(c, is_den, den_tiny, num_tiny);
                let dn_raw = self.s.m.select(c, is_den, den_huge, num_huge);
                let not_special = {
                    let t = self.s.m.bool(true);
                    self.s.m.bin(c, Bin::Xor, special, t)
                };
                let up = self.s.m.bin(c, Bin::And, up_raw, not_special);
                let dn = self.s.m.bin(c, Bin::And, dn_raw, not_special);
                let uncancelled = {
                    let x_tiny = self.s.m.bin(c, Bin::Xor, den_tiny, num_tiny);
                    let x_huge = self.s.m.bin(c, Bin::Xor, den_huge, num_huge);
                    self.s.m.bin(c, Bin::Or, x_tiny, x_huge)
                };
                let flag_raw = self.s.m.select(c, is_den, uncancelled, up_raw);
                let flag = self.s.m.bin(c, Bin::And, flag_raw, not_special);
                let k_up = self.s.m.f32(0x5F80_0000);
                let k_dn = self.s.m.f32(0x1F80_0000);
                let a_up = self.s.m.bin(c, Bin::Mul, a, k_up);
                let a_dn = self.s.m.bin(c, Bin::Mul, a, k_dn);
                let r = self.s.m.select(c, dn, a_dn, a);
                let r = self.s.m.select(c, up, a_up, r);
                let qnan = self.s.m.f32(0x7FC0_0000);
                let r = self.s.m.select(c, any_zero, qnan, r);
                float(self, r)?;
                if let Some(Operand::Scalar { code, .. }) = v.carry
                    && let Some(w) = inst.write(Reg::S(code))
                {
                    self.lane_bits.insert(w, flag);
                }
                for &(_, w) in &inst.writes {
                    self.vals
                        .entry(w)
                        .or_insert(Val::Missing("a lane mask read as data"));
                }
                Ok(())
            }
            "v_div_fmas_f32" => {
                let (a, bb, cc) = (f(self, 0)?, f(self, 1)?, f(self, 2)?);
                let m = inst
                    .read(Reg::S(crate::ir::VCC))
                    .and_then(|v| self.x.st.masks.get(&v).copied())
                    .ok_or("v_div_fmas_f32 without VCC")?;
                let vcc = self.boolean(m, c)?;
                let tmp = self.fmad(a, bb, cc);
                let ci = self.as_int(cc);
                let (k23, k255, k128) = (self.s.m.i32(23), self.s.m.i32(0xFF), self.s.m.i32(128));
                let sh = self.s.m.bin(c, Bin::LShr, ci, k23);
                let exp = self.s.m.bin(c, Bin::And, sh, k255);
                let exp_ge = self.s.m.cmp(c, pred::IUGE, exp, k128);
                let (k_up, k_dn) = (self.s.m.f32(0x5F80_0000), self.s.m.f32(0x1F80_0000));
                let scale = self.s.m.select(c, exp_ge, k_up, k_dn);
                let scaled = self.s.m.bin(c, Bin::Mul, tmp, scale);
                let r = self.s.m.select(c, vcc, scaled, tmp);
                float(self, r)
            }
            "v_div_fixup_f32" => {
                let (q, den, num) = (f(self, 0)?, f(self, 1)?, f(self, 2)?);
                let (qi, di, ni) = (self.as_int(q), self.as_int(den), self.as_int(num));
                let (ksign, kabs, kinf) = (
                    self.s.m.i32(0x8000_0000),
                    self.s.m.i32(0x7FFF_FFFF),
                    self.s.m.i32(0x7F80_0000),
                );
                let (kqnan_bit, kneg_qnan, zero) = (
                    self.s.m.i32(0x0040_0000),
                    self.s.m.i32(0xFFC0_0000),
                    self.s.m.i32(0),
                );
                let sign = {
                    let x = self.s.m.bin(c, Bin::Xor, ni, di);
                    self.s.m.bin(c, Bin::And, x, ksign)
                };
                let q_abs = self.s.m.bin(c, Bin::And, qi, kabs);
                let d_abs = self.s.m.bin(c, Bin::And, di, kabs);
                let n_abs = self.s.m.bin(c, Bin::And, ni, kabs);
                let q_nan = self.s.m.cmp(c, pred::IUGT, q_abs, kinf);
                let d_nan = self.s.m.cmp(c, pred::IUGT, d_abs, kinf);
                let n_nan = self.s.m.cmp(c, pred::IUGT, n_abs, kinf);
                let d_inf = self.s.m.cmp(c, pred::EQ, d_abs, kinf);
                let n_inf = self.s.m.cmp(c, pred::EQ, n_abs, kinf);
                let d_zero = self.s.m.cmp(c, pred::EQ, d_abs, zero);
                let n_zero = self.s.m.cmp(c, pred::EQ, n_abs, zero);
                let both_inf = self.s.m.bin(c, Bin::And, n_inf, d_inf);
                let both_zero = self.s.m.bin(c, Bin::And, n_zero, d_zero);
                let invalid = self.s.m.bin(c, Bin::Or, both_inf, both_zero);
                let make_inf = self.s.m.bin(c, Bin::Or, n_inf, d_zero);
                let make_zero = self.s.m.bin(c, Bin::Or, d_inf, n_zero);
                let signed_q = self.s.m.bin(c, Bin::Or, sign, q_abs);
                let signed_inf = self.s.m.bin(c, Bin::Or, sign, kinf);
                let n_qnan = self.s.m.bin(c, Bin::Or, ni, kqnan_bit);
                let d_qnan = self.s.m.bin(c, Bin::Or, di, kqnan_bit);
                let r = self.s.m.select(c, q_nan, signed_inf, signed_q);
                let r = self.s.m.select(c, make_zero, sign, r);
                let r = self.s.m.select(c, make_inf, signed_inf, r);
                let r = self.s.m.select(c, invalid, kneg_qnan, r);
                let r = self.s.m.select(c, d_nan, d_qnan, r);
                let r = self.s.m.select(c, n_nan, n_qnan, r);
                let rf = self.as_float(r);
                float(self, rf)
            }
            "v_fmac_f32" | "v_mac_f32" | "v_mac_legacy_f32" => {
                let (a, bb) = (f(self, 0)?, f(self, 1)?);
                let Some(Operand::Vector { reg, .. }) = v.dst else {
                    return Err("an accumulator");
                };
                let acc = inst.read(Reg::V(reg)).ok_or("an accumulator")?;
                let mut acc = match self.floats.get(&acc) {
                    Some(&x) => x,
                    None => {
                        let x = self.i32_of(acc)?;
                        self.as_float(x)
                    }
                };
                if super::shader_opt() & super::bitcode::opt::VOP3_ACC != 0 {
                    if v.abs >> 2 & 1 != 0 {
                        acc = self.unary(6, acc);
                    }
                    if v.neg >> 2 & 1 != 0 {
                        let z = self.s.m.f32(0x8000_0000);
                        acc = self.s.m.bin(c, Bin::Sub, z, acc);
                    }
                }
                let r = match name {
                    "v_fmac_f32" => self.fmad(a, bb, acc),
                    "v_mac_f32" => {
                        let m = self.s.m.bin(c, Bin::Mul, a, bb);
                        self.s.m.bin(c, Bin::Add, m, acc)
                    }
                    _ => {
                        let m = self.legacy_mul(inst, a, bb);
                        self.s.m.bin(c, Bin::Add, m, acc)
                    }
                };
                float(self, r)
            }
            "v_mad_f32" | "v_madak_f32" | "v_madmk_f32" | "v_mad_legacy_f32" => {
                let (a, bb, cc) = (f(self, 0)?, f(self, 1)?, f(self, 2)?);
                let m = if name == "v_mad_legacy_f32" {
                    self.legacy_mul(inst, a, bb)
                } else {
                    self.s.m.bin(c, Bin::Mul, a, bb)
                };
                let r = self.s.m.bin(c, Bin::Add, m, cc);
                float(self, r)
            }
            "v_med3_f32" if self.float_mode.ieee == IeeeMode::Fixed(true) => {
                let words = self.med3_ieee_words(inst)?;
                let r = self.med3_ieee(words);
                float(self, r)
            }
            "v_med3_f32" if self.ieee.reads.contains(&self.cur_site) => {
                let r = self.med3_runtime_ieee(inst, v.omod)?;
                float(self, r)
            }
            "v_max3_f32" | "v_min3_f32" | "v_med3_f32" => {
                let (a, bb, cc) = (f(self, 0)?, f(self, 1)?, f(self, 2)?);
                let r = match name {
                    "v_max3_f32" => {
                        let t = self.max_min(true, a, bb);
                        self.max_min(true, t, cc)
                    }
                    "v_min3_f32" => {
                        let t = self.max_min(false, a, bb);
                        self.max_min(false, t, cc)
                    }
                    _ => self.med3(a, bb, cc),
                };
                float(self, r)
            }
            "v_rcp_f32" | "v_rcp_iflag_f32" => {
                let a = f(self, 0)?;
                let one = self.s.m.f32(1.0f32.to_bits());
                let r = self.s.m.bin(c, Bin::SDiv, one, a);
                let r = if inst.name() == "v_rcp_f32"
                    && self.rcp_quantized(inst)
                {
                    self.rcp_rounded(a, r)
                } else {
                    r
                };
                float(self, r)
            }
            "v_rsq_f32" | "v_sqrt_f32" | "v_log_f32" | "v_exp_f32" | "v_fract_f32"
            | "v_trunc_f32" | "v_floor_f32" | "v_ceil_f32" | "v_rndne_f32" | "v_sin_f32"
            | "v_cos_f32" => {
                let a = f(self, 0)?;
                let op = match name {
                    "v_rsq_f32" => 25,
                    "v_sqrt_f32" => 24,
                    "v_log_f32" => 23,
                    "v_exp_f32" => 21,
                    "v_fract_f32" => 22,
                    "v_trunc_f32" => 29,
                    "v_floor_f32" => 27,
                    "v_ceil_f32" => 28,
                    "v_rndne_f32" => 26,
                    "v_sin_f32" => 13,
                    _ => 12,
                };
                let r = match op {
                    12 | 13 => self.trig_turns(a, op == 12),
                    22 => self.fract(a, 1.0, f32::from_bits(0x3F7F_FFFF)),
                    _ => self.unary(op, a),
                };
                float(self, r)
            }
            "v_cvt_i32_f32" | "v_cvt_u32_f32" | "v_cvt_flr_i32_f32" | "v_cvt_rpi_i32_f32" => {
                let mut a = f(self, 0)?;
                if name == "v_cvt_rpi_i32_f32" {
                    let down = self.unary(27, a);
                    let frac = self.s.m.bin(c, Bin::Sub, a, down);
                    let h = self.s.m.f32(0.5f32.to_bits());
                    let up = self.s.m.cmp(c, pred::OGE, frac, h);
                    let one = self.s.m.f32(1.0f32.to_bits());
                    let next = self.s.m.bin(c, Bin::Add, down, one);
                    a = self.s.m.select(c, up, next, down);
                } else if name == "v_cvt_flr_i32_f32" {
                    a = self.unary(27, a);
                }
                let op = if name == "v_cvt_u32_f32" {
                    Cast::FpToUi
                } else {
                    Cast::FpToSi
                };
                let r = self.s.m.cast(c, op, a, self.s.t.i32);
                int(self, r)
            }
            "v_permlane16_b32" | "v_permlanex16_b32" => {
                self.cross_lane(false)?;
                let x = s(self, 0)?;
                let (s1, s2) = (s(self, 1)?, s(self, 2)?);
                let i32t = self.s.t.i32;
                let lane = self.s.op(c, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
                let [k15, k8, k7, k2, k16, not31, not15] =
                    [15, 8, 7, 2, 16, !31, !15].map(|x| self.s.m.i32(x));
                let low = self.s.m.bin(c, Bin::And, lane, k15);
                let hi_word = self.s.m.cmp(c, pred::IUGE, low, k8);
                let word = self.s.m.select(c, hi_word, s2, s1);
                let n = self.s.m.bin(c, Bin::And, low, k7);
                let sh = self.s.m.bin(c, Bin::Shl, n, k2);
                let pick = self.s.m.bin(c, Bin::LShr, word, sh);
                let pick = self.s.m.bin(c, Bin::And, pick, k15);
                let row = if name == "v_permlanex16_b32" {
                    let half = self.s.m.bin(c, Bin::And, lane, not31);
                    let other = self.s.m.bin(c, Bin::And, lane, k16);
                    let other = self.s.m.bin(c, Bin::Xor, other, k16);
                    self.s.m.bin(c, Bin::Or, half, other)
                } else {
                    self.s.m.bin(c, Bin::And, lane, not15)
                };
                let from = self.s.m.bin(c, Bin::Or, row, pick);
                let r = self.read_lane(x, from);
                int(self, r)
            }
            "v_cvt_f32_f64" => {
                let (lo, hi) = self.f64_pair(inst, 0)?;
                let bits = self.f64_to_f32_bits(lo, hi);
                let r = self.as_float(bits);
                float(self, r)
            }
            "v_cvt_f32_i32" | "v_cvt_f32_u32" | "v_cvt_f32_ubyte0" | "v_cvt_f32_ubyte1"
            | "v_cvt_f32_ubyte2" | "v_cvt_f32_ubyte3" => {
                let mut a = s(self, 0)?;
                if let Some(n) = name.strip_prefix("v_cvt_f32_ubyte") {
                    let sh = self.s.m.i32(8 * u32::from(n.as_bytes()[0] - b'0'));
                    let ff = self.s.m.i32(0xff);
                    a = self.s.m.bin(c, Bin::LShr, a, sh);
                    a = self.s.m.bin(c, Bin::And, a, ff);
                }
                let op = if name == "v_cvt_f32_i32" {
                    Cast::SiToFp
                } else {
                    Cast::UiToFp
                };
                let r = self.s.m.cast(c, op, a, self.s.t.f32);
                let r = self.raw_ray(inst, r)?;
                float(self, r)
            }
            "v_fma_mix_f32" | "v_fma_mixlo_f16" | "v_fma_mixhi_f16" => {
                let mut xs = Vec::new();
                for i in 0..3 {
                    let op = v.src.get(i).ok_or("a missing operand")?;
                    let mut x = if v.opsel_hi >> i & 1 != 0 {
                        let x = self.f16_operand(inst, op)?;
                        let h = if v.opsel >> i & 1 != 0 {
                            let k16 = self.s.m.i32(16);
                            self.s.m.bin(c, Bin::LShr, x, k16)
                        } else {
                            x
                        };
                        self.s
                            .op(c, "legacyF16ToF32", Attr::ReadNone, self.s.t.f32, 131, &[h])
                    } else {
                        let x = self.operand(inst, op)?;
                        self.as_float(x)
                    };
                    if v.neg_hi >> i & 1 != 0 {
                        x = self.unary(6, x);
                    }
                    if v.neg >> i & 1 != 0 {
                        let z = self.s.m.f32(0x8000_0000);
                        x = self.s.m.bin(c, Bin::Sub, z, x);
                    }
                    xs.push(x);
                }
                let mut r = self.fmad(xs[0], xs[1], xs[2]);
                if name == "v_fma_mix_f32" {
                    return float(self, r);
                }
                if v.clamp {
                    r = self.unary(7, r);
                }
                let Some(Operand::Vector { reg, .. }) = v.dst else {
                    return Err("a mixed-precision result");
                };
                let old = match inst.read(Reg::V(reg)).map(|o| self.i32_of(o)) {
                    Some(Ok(o)) => o,
                    _ => self.s.m.i32(0),
                };
                let h = self.f16_narrow(r);
                let (keep, h) = if name == "v_fma_mixhi_f16" {
                    let k16 = self.s.m.i32(16);
                    (0xFFFF, self.s.m.bin(c, Bin::Shl, h, k16))
                } else {
                    (0xFFFF_0000, h)
                };
                let keep = self.s.m.i32(keep);
                let old = self.s.m.bin(c, Bin::And, old, keep);
                let x = self.s.m.bin(c, Bin::Or, old, h);
                self.write(inst, Reg::V(reg), x, guard);
                Ok(())
            }
            "v_cvt_pkrtz_f16_f32" => {
                let (a, bb) = (f(self, 0)?, f(self, 1)?);
                let lo = self.f16_bits(a, true);
                let hi = self.f16_bits(bb, true);
                let sh = self.s.m.i32(16);
                let hi = self.s.m.bin(c, Bin::Shl, hi, sh);
                let r = self.s.m.bin(c, Bin::Or, lo, hi);
                int(self, r)
            }
            "v_cvt_f16_f32" if v.opsel == 0 => {
                let a = f(self, 0)?;
                let r = self.f16_narrow(a);
                let Some(Operand::Vector { reg, .. }) = v.dst else {
                    return Err("a 16-bit result outside a VGPR");
                };
                let r = self.low_half(inst, reg, r);
                int(self, r)
            }
            "v_pack_b32_f16" => {
                let mut halves = Vec::new();
                for k in 0..2 {
                    let op = v.src.get(k).ok_or("a missing operand")?;
                    let mut x = self.f16_operand(inst, op)?;
                    if v.opsel >> k & 1 != 0 {
                        let k16 = self.s.m.i32(16);
                        x = self.s.m.bin(c, Bin::LShr, x, k16);
                    }
                    let mask = if v.abs >> k & 1 != 0 { 0x7FFF } else { 0xFFFF };
                    let mask = self.s.m.i32(mask);
                    x = self.s.m.bin(c, Bin::And, x, mask);
                    if v.neg >> k & 1 != 0 {
                        let sign = self.s.m.i32(0x8000);
                        x = self.s.m.bin(c, Bin::Xor, x, sign);
                    }
                    halves.push(x);
                }
                let k16 = self.s.m.i32(16);
                let hi = self.s.m.bin(c, Bin::Shl, halves[1], k16);
                let r = self.s.m.bin(c, Bin::Or, halves[0], hi);
                int(self, r)
            }
            "v_cvt_f32_f16" if v.opsel == 0 => {
                let a = s(self, 0)?;
                let r = self
                    .s
                    .op(c, "legacyF16ToF32", Attr::ReadNone, self.s.t.f32, 131, &[a]);
                float(self, r)
            }
            "v_cndmask_b32" => {
                let mask = match v.src.get(2) {
                    Some(&Operand::Scalar { code, .. }) => inst.read(Reg::S(code)),
                    _ => None,
                };
                const UNTRACKED: Why = "a select on an untracked mask";
                let answer = match mask {
                    Some(m) if self.free_on && self.free_bits.contains(&m) => self.lane_bits.get(&m).copied(),
                    _ => None,
                };
                if answer.is_none() {
                    self.free_on = false;
                }
                let cond = match mask.and_then(|m| self.x.st.masks.get(&m).copied()) {
                    _ if answer.is_some() => answer.expect("checked"),
                    Some(m) => self.boolean(m, c)?,
                    None if self.mask_data == MaskData::Console => {
                        if self.local {
                            return Err("a constant lane mask in a half-wave");
                        }
                        let m = mask.ok_or(UNTRACKED)?;
                        let lo = self.i32_of(m).map_err(|_| UNTRACKED)?;
                        let high = match v.src.get(2) {
                            Some(&Operand::Scalar { code, .. }) if self.x.native.wave64 => {
                                Some(inst.read(Reg::S(code + 1)).ok_or(UNTRACKED)?)
                            }
                            _ => None,
                        };
                        let hi = match high {
                            Some(h) => Some(self.i32_of(h).map_err(|_| UNTRACKED)?),
                            None => None,
                        };
                        self.cross_lane(false)?;
                        self.lane_bit(c, lo, hi)
                    }
                    None => return Err(UNTRACKED),
                };
                let (a, bb) = (self.modified_src_bits(inst, 0)?, self.modified_src_bits(inst, 1)?);
                let r = self.s.m.select(c, cond, bb, a);
                let r = self.raw_tag(inst, r)?;
                int(self, r)
            }
            "v_add_co_u32" | "v_sub_co_u32" | "v_subrev_co_u32" | "v_add_co_ci_u32"
            | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32" => {
                let (mut a, mut bb) = (s(self, 0)?, s(self, 1)?);
                if name.contains("subrev") {
                    std::mem::swap(&mut a, &mut bb);
                }
                let cin = if name.ends_with("_ci_u32") {
                    let m = match v.src.get(2) {
                        Some(&Operand::Scalar { code, .. }) => inst.read(Reg::S(code)),
                        _ => None,
                    };
                    let m = m
                        .and_then(|m| self.x.st.masks.get(&m).copied())
                        .ok_or("a carry-in from an untracked mask")?;
                    Some(self.boolean(m, c)?)
                } else {
                    None
                };
                let (r, carry) = self.add_sub_carry(c, name.starts_with("v_add"), a, bb, cin);
                int(self, r)?;
                if let Some(Operand::Scalar { code, .. }) = v.carry
                    && let Some(w) = inst.write(Reg::S(code))
                {
                    self.lane_bits.insert(w, carry);
                }
                for &(_, w) in &inst.writes {
                    self.vals
                        .entry(w)
                        .or_insert(Val::Missing("a lane mask read as data"));
                }
                Ok(())
            }
            "v_readlane_b32" => {
                let (a, lane) = (s(self, 0)?, s(self, 1)?);
                if self.mask_data == MaskData::Host && !matches!(lane, V::Const(_)) {
                    self.s.flags |= flags::WAVE_OPS;
                } else {
                    self.cross_lane(false)?;
                }
                if let Some(slot) = self.exchange.as_ref().map(|e| e.0) {
                    if (self.local && self.local_any) || self.in_local_wave_body(self.cur_ir) {
                        let k31 = self.s.m.i32(31);
                        let here = self.s.m.bin(self.cur, Bin::And, lane, k31);
                        let r = self.read_lane(a, here);
                        return int(self, r);
                    }
                    if self.local {
                        return Err("a lane read in a half-wave");
                    }
                    if self.exchange.as_ref().is_some_and(|e| e.1) {
                        let r = self.read_lane(a, lane);
                        return int(self, r);
                    }
                    if !self.all_lanes(self.cur_ir) {
                        need(self.cur_ir);
                        return Err("a lane read where not every lane runs");
                    }
                    if self.batch_slots.is_some() {
                        let r = self.lane_reads(inst, a, lane);
                        return int(self, r);
                    }
                    let cl = self.console_lane();
                    let is = self.s.m.cmp(self.cur, pred::EQ, cl, lane);
                    let k = self.exchange_pair(slot);
                    let at = self.begin_guarded(Some(is));
                    let lds = self.s.lds();
                    let ptr = self.s.m.element(self.cur, lds, k);
                    self.s.m.store(self.cur, ptr, a);
                    self.end_guarded(at, &[]);
                    let c2 = self.cur;
                    self.group_sync(c2);
                    let ptr = self.s.m.element(c2, lds, k);
                    let r = self.s.m.load(c2, ptr);
                    self.group_sync(c2);
                    return int(self, r);
                }
                let r = self.read_lane(a, lane);
                int(self, r)
            }
            "v_writelane_b32" => {
                let (a, lane) = (s(self, 0)?, s(self, 1)?);
                let Some(Operand::Vector { reg, .. }) = v.dst else {
                    return Err("a lane write");
                };
                let old = match inst.read(Reg::V(reg)) {
                    Some(o) => self.i32_of(o)?,
                    None => self.s.m.i32(0),
                };
                self.cross_lane(false)?;
                if self.local && !self.local_any {
                    return Err("a lane write in a half-wave");
                }
                let mut me = self.console_lane();
                if self.in_local_wave_body(self.cur_ir) {
                    let k31 = self.s.m.i32(31);
                    me = self.s.m.bin(c, Bin::And, me, k31);
                }
                let is = self.s.m.cmp(c, pred::EQ, me, lane);
                let r = self.s.m.select(c, is, a, old);
                int(self, r)
            }
            "v_readfirstlane_b32"
                if inst
                    .writes
                    .first()
                    .is_some_and(|w| self.x.res.waterfall.reads.contains(&w.1)) =>
            {
                let a = s(self, 0)?;
                int(self, a)
            }
            "v_readfirstlane_b32"
                if matches!(v.src.first(), Some(&Operand::Vector { reg, .. })
                    if inst.read(Reg::V(reg)).is_some_and(|x| self.own_bits.alike.contains(&x))) =>
            {
                let a = s(self, 0)?;
                int(self, a)
            }
            "v_readfirstlane_b32"
                if self.made_of.reads.contains(&self.cur_site)
                    && matches!(v.src.first(), Some(&Operand::Vector { reg, .. })
                        if inst.read(Reg::V(reg)).is_some_and(|x| self.made.contains_key(&x))) =>
            {
                let Some(&Operand::Vector { reg, .. }) = v.src.first() else { unreachable!() };
                let m = inst.read(Reg::V(reg)).and_then(|x| self.made.get(&x).copied()).expect("checked");
                int(self, m)
            }
            "v_readfirstlane_b32"
                if self.scalars.reads.contains(&(self.cur_ir, self.cur_inst))
                    && matches!(v.src.first(), Some(&Operand::Vector { reg, .. })
                        if inst.read(Reg::V(reg)).is_some_and(|x| self.free.contains_key(&x))) =>
            {
                let Some(&Operand::Vector { reg, .. }) = v.src.first() else {
                    unreachable!()
                };
                let made = inst.read(Reg::V(reg)).and_then(|x| self.free.get(&x).copied()).expect("checked");
                int(self, made)
            }
            "v_readfirstlane_b32" => {
                let a = s(self, 0)?;
                let alike = match v.src.first() {
                    Some(&Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)).is_some_and(|x| match &self.alike {
                        Some(al) => al.holds(x, self.cur_ir),
                        None => self.uniform.contains(&x),
                    }),
                    _ => true,
                };
                if alike && self.alike.is_some() {
                    return int(self, a);
                }
                let (mine, any) = self.first_lane(a, guard);
                let halves = self.exchange.as_ref().is_some_and(|e| !e.1)
                    && !self.local
                    && !self.in_local_wave_body(self.cur_ir);
                let r = if halves && !alike {
                    if !self.all_lanes(self.cur_ir) {
                        return int(self, mine);
                    }
                    let c = self.cur;
                    if guard.is_none() && super::shader_opt() & super::bitcode::opt::FIRST != 0 {
                        let (lo, _) = self.exchange_halves(c, mine);
                        lo
                    } else {
                        let i32t = self.s.t.i32;
                        let has = self.s.m.cast(c, Cast::ZExt, any, i32t);
                        let (lo_has, hi_has) = self.exchange_halves(c, has);
                        let (lo, hi) = self.exchange_halves(c, mine);
                        let z = self.s.m.i32(0);
                        let lo_none = self.s.m.cmp(c, pred::EQ, lo_has, z);
                        let in_hi = self.s.m.cmp(c, pred::NE, hi_has, z);
                        let use_hi = self.s.m.bin(c, Bin::And, in_hi, lo_none);
                        self.s.m.select(c, use_hi, hi, lo)
                    }
                } else {
                    mine
                };
                let r = self.helper_reads_own(a, r);
                int(self, r)
            }
            _ => {
                let r = self.integer(inst, name)?;
                let r = self.raw_cycle(inst, r)?;
                int(self, r)
            }
        }
    }

    fn src64(&mut self, inst: &Inst, k: usize) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        if v.abs >> k & 1 != 0 || v.neg >> k & 1 != 0 || v.sdwa.is_some() || v.dpp.is_some() {
            return Err("64-bit operand modifiers");
        }
        let c = self.cur;
        let i64t = self.s.m.int(64);
        self.s.flags |= flags::INT64;
        let op = *v.src.get(k).ok_or("a missing operand")?;
        let pair = |l: &mut Self, r: Reg, r1: Reg| -> Result<V, Why> {
            let lo = l.i32_of(inst.read(r).ok_or("an unread operand")?)?;
            let hi = l.i32_of(inst.read(r1).ok_or("an unread operand")?)?;
            Ok(l.join64(lo, hi))
        };
        match op {
            Operand::Vector { reg, .. } => pair(self, Reg::V(reg), Reg::V(reg + 1)),
            Operand::Scalar { code, .. } if code != NULL => {
                pair(self, Reg::S(code), Reg::S(code + 1))
            }
            Operand::Const(k) if inline64(k).is_some() => {
                let x = inline64(k).expect("checked");
                Ok(self.s.m.int_const(i64t, x as i64))
            }
            _ => {
                let x = self.operand(inst, &op)?;
                Ok(self.s.m.cast(c, Cast::ZExt, x, i64t))
            }
        }
    }

    fn f64_pair(&mut self, inst: &Inst, k: usize) -> Result<(V, V), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        if v.sdwa.is_some() || v.dpp.is_some() {
            return Err("64-bit operand modifiers");
        }
        let op = *v.src.get(k).ok_or("a missing operand")?;
        let pair = |l: &mut Self, r: Reg, r1: Reg| -> Result<(V, V), Why> {
            let lo = l.i32_of(inst.read(r).ok_or("an unread operand")?)?;
            let hi = l.i32_of(inst.read(r1).ok_or("an unread operand")?)?;
            Ok((lo, hi))
        };
        let (lo, mut hi) = match op {
            Operand::Vector { reg, .. } => pair(self, Reg::V(reg), Reg::V(reg + 1))?,
            Operand::Scalar { code, .. } if code != NULL => {
                pair(self, Reg::S(code), Reg::S(code + 1))?
            }
            Operand::Const(128) => (self.s.m.i32(0), self.s.m.i32(0)),
            Operand::Const(c @ 240..=248) => {
                let bits = inline64(c).expect("an inline float");
                (self.s.m.i32(bits as u32), self.s.m.i32((bits >> 32) as u32))
            }
            Operand::Literal(x) => (self.s.m.i32(0), self.s.m.i32(x)),
            _ => return Err("a 64-bit float operand"),
        };
        let c = self.cur;
        if v.abs >> k & 1 != 0 {
            let mask = self.s.m.i32(0x7FFF_FFFF);
            hi = self.s.m.bin(c, Bin::And, hi, mask);
        }
        if v.neg >> k & 1 != 0 {
            let sign = self.s.m.i32(0x8000_0000);
            hi = self.s.m.bin(c, Bin::Xor, hi, sign);
        }
        Ok((lo, hi))
    }

    fn f64_to_f32_bits(&mut self, lo: V, hi: V) -> V {
        let c = self.cur;
        let k0 = self.s.m.i32(0);
        let k1 = self.s.m.i32(1);
        let sign_mask = self.s.m.i32(0x8000_0000);
        let sign = self.s.m.bin(c, Bin::And, hi, sign_mask);

        let k20 = self.s.m.i32(20);
        let k7ff = self.s.m.i32(0x7FF);
        let exp64 = self.s.m.bin(c, Bin::LShr, hi, k20);
        let exp64 = self.s.m.bin(c, Bin::And, exp64, k7ff);

        let frac_mask = self.s.m.i32(0x000F_FFFF);
        let frac_hi = self.s.m.bin(c, Bin::And, hi, frac_mask);
        let frac_any = self.s.m.bin(c, Bin::Or, frac_hi, lo);
        let frac_nz = self.s.m.cmp(c, pred::NE, frac_any, k0);

        let k3 = self.s.m.i32(3);
        let k29 = self.s.m.i32(29);
        let m23_hi = self.s.m.bin(c, Bin::Shl, frac_hi, k3);
        let m23_lo = self.s.m.bin(c, Bin::LShr, lo, k29);
        let m23 = self.s.m.bin(c, Bin::Or, m23_hi, m23_lo);

        let rem_mask = self.s.m.i32(0x1FFF_FFFF);
        let rem = self.s.m.bin(c, Bin::And, lo, rem_mask);
        let half_rem = self.s.m.i32(0x1000_0000);
        let gt_half = self.s.m.cmp(c, pred::IUGT, rem, half_rem);
        let eq_half = self.s.m.cmp(c, pred::EQ, rem, half_rem);
        let m23_odd_bit = self.s.m.bin(c, Bin::And, m23, k1);
        let m23_odd = self.s.m.cmp(c, pred::NE, m23_odd_bit, k0);
        let tie_up = self.s.m.bin(c, Bin::And, eq_half, m23_odd);
        let norm_round = self.s.m.bin(c, Bin::Or, gt_half, tie_up);
        let norm_inc = self.s.m.select(c, norm_round, k1, k0);

        let k896 = self.s.m.i32(896);
        let k23 = self.s.m.i32(23);
        let exp32 = self.s.m.bin(c, Bin::Sub, exp64, k896);
        let exp32_sh = self.s.m.bin(c, Bin::Shl, exp32, k23);
        let norm_body = self.s.m.bin(c, Bin::Add, exp32_sh, m23);
        let norm_body = self.s.m.bin(c, Bin::Add, norm_body, norm_inc);
        let norm_res = self.s.m.bin(c, Bin::Or, sign, norm_body);

        let k897 = self.s.m.i32(897);
        let k32 = self.s.m.i32(32);
        let k31 = self.s.m.i32(31);
        let imp = self.s.m.i32(0x0080_0000);
        let sig24 = self.s.m.bin(c, Bin::Or, imp, m23);
        let raw_shift = self.s.m.bin(c, Bin::Sub, k897, exp64);
        let lt1 = self.s.m.cmp(c, pred::IULT, raw_shift, k1);
        let shift = self.s.m.select(c, lt1, k1, raw_shift);
        let gt23 = self.s.m.cmp(c, pred::IUGT, shift, k23);
        let shift = self.s.m.select(c, gt23, k23, shift);
        let sub_m = self.s.m.bin(c, Bin::LShr, sig24, shift);
        let inv_shift = self.s.m.bin(c, Bin::Sub, k32, shift);
        let lost = self.s.m.bin(c, Bin::Shl, sig24, inv_shift);
        let round_bit = self.s.m.bin(c, Bin::LShr, lost, k31);
        let round_on = self.s.m.cmp(c, pred::NE, round_bit, k0);
        let low31 = self.s.m.i32(0x7FFF_FFFF);
        let lost_lo = self.s.m.bin(c, Bin::And, lost, low31);
        let sticky = self.s.m.bin(c, Bin::Or, lost_lo, rem);
        let sticky_on = self.s.m.cmp(c, pred::NE, sticky, k0);
        let sub_odd_bit = self.s.m.bin(c, Bin::And, sub_m, k1);
        let sub_odd = self.s.m.cmp(c, pred::NE, sub_odd_bit, k0);
        let sub_tie = self.s.m.bin(c, Bin::Or, sticky_on, sub_odd);
        let sub_round = self.s.m.bin(c, Bin::And, round_on, sub_tie);
        let sub_inc = self.s.m.select(c, sub_round, k1, k0);
        let sub_body = self.s.m.bin(c, Bin::Add, sub_m, sub_inc);
        let sub_res = self.s.m.bin(c, Bin::Or, sign, sub_body);

        let k873 = self.s.m.i32(873);
        let eq873 = self.s.m.cmp(c, pred::EQ, exp64, k873);
        let round_min = self.s.m.bin(c, Bin::And, eq873, frac_nz);
        let min_bit = self.s.m.select(c, round_min, k1, k0);
        let under_res = self.s.m.bin(c, Bin::Or, sign, min_bit);

        let is_exp_all = self.s.m.cmp(c, pred::EQ, exp64, k7ff);
        let is_nan = self.s.m.bin(c, Bin::And, is_exp_all, frac_nz);
        let inf_bits = self.s.m.i32(0x7F80_0000);
        let qnan_bits = self.s.m.i32(0x7FC0_0000);
        let nan_body = self.s.m.bin(c, Bin::Or, qnan_bits, m23);
        let over_body = self.s.m.select(c, is_nan, nan_body, inf_bits);
        let over_res = self.s.m.bin(c, Bin::Or, sign, over_body);

        let k874 = self.s.m.i32(874);
        let k1151 = self.s.m.i32(1151);
        let is_under = self.s.m.cmp(c, pred::IULT, exp64, k874);
        let is_sub = self.s.m.cmp(c, pred::IULT, exp64, k897);
        let is_over = self.s.m.cmp(c, pred::IUGE, exp64, k1151);
        let r = self.s.m.select(c, is_over, over_res, norm_res);
        let r = self.s.m.select(c, is_sub, sub_res, r);
        self.s.m.select(c, is_under, under_res, r)
    }

    fn join64(&mut self, lo: V, hi: V) -> V {
        let c = self.cur;
        let ty = self.s.m.int(64);
        let lo = self.s.m.cast(c, Cast::ZExt, lo, ty);
        let hi = self.s.m.cast(c, Cast::ZExt, hi, ty);
        let shift = self.s.m.int_const(ty, 32);
        let hi = self.s.m.bin(c, Bin::Shl, hi, shift);
        self.s.m.bin(c, Bin::Or, lo, hi)
    }

    fn split64(&mut self, x: V) -> (V, V) {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let k32 = self.s.m.int_const(i64t, 32);
        let lo = self.s.m.cast(c, Cast::Trunc, x, self.s.t.i32);
        let hi = self.s.m.bin(c, Bin::LShr, x, k32);
        let hi = self.s.m.cast(c, Cast::Trunc, hi, self.s.t.i32);
        (lo, hi)
    }

    fn half_src(&mut self, inst: &Inst, k: usize) -> Result<V, Why> {
        self.half_of(inst, k, false)
    }

    fn half_int_src(&mut self, inst: &Inst, k: usize) -> Result<V, Why> {
        self.half_of(inst, k, true)
    }

    fn half_of(&mut self, inst: &Inst, k: usize, int: bool) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let op = *v.src.get(k).ok_or("a missing operand")?;
        let mut high = v.opsel >> k & 1 != 0;
        if let Some(sd) = v.sdwa {
            match sd.src_sel.get(k).copied().unwrap_or(6) {
                4 => {}
                5 => high = true,
                6 => {}
                _ => return Err("a byte select on a 16-bit operation"),
            }
        }
        let x = match self.src0 {
            Some(x) if k == 0 => x,
            _ if int => self.operand(inst, &op)?,
            _ => self.f16_operand(inst, &op)?,
        };
        let c = self.cur;
        let x = if high {
            let k16 = self.s.m.i32(16);
            self.s.m.bin(c, Bin::LShr, x, k16)
        } else {
            x
        };
        let m = self.s.m.i32(0xFFFF);
        Ok(self.s.m.bin(c, Bin::And, x, m))
    }

    fn half_fsrc(&mut self, inst: &Inst, k: usize) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let h = self.half_src(inst, k)?;
        let f32t = self.s.t.f32;
        let mut f = self
            .s
            .op(self.cur, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[h]);
        if v.abs >> k & 1 != 0 {
            f = self.unary(6, f);
        }
        if v.neg >> k & 1 != 0 {
            let z = self.s.m.f32(0x8000_0000);
            f = self.s.m.bin(self.cur, Bin::Sub, z, f);
        }
        Ok(f)
    }

    fn write_half(&mut self, inst: &Inst, x: V, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return Err("a 16-bit result outside a VGPR");
        };
        let mut high = v.opsel >> 3 & 1 != 0;
        let mut keep = true;
        if let Some(sd) = v.sdwa {
            match (sd.dst_sel, sd.dst_unused) {
                (4, 2) => {}
                (5, 2) => high = true,
                (4 | 6, _) => keep = false,
                (5, _) => (high, keep) = (true, false),
                _ => return Err("an SDWA destination of a 16-bit operation"),
            }
        }
        let c = self.cur;
        let old = match inst.read(Reg::V(reg)).map(|o| self.i32_of(o)) {
            Some(Ok(o)) if keep => o,
            _ => self.s.m.i32(0),
        };
        let (k16, low) = (self.s.m.i32(16), self.s.m.i32(0xFFFF));
        let x = self.s.m.bin(c, Bin::And, x, low);
        let r = if high {
            let o = self.s.m.bin(c, Bin::And, old, low);
            let x = self.s.m.bin(c, Bin::Shl, x, k16);
            self.s.m.bin(c, Bin::Or, o, x)
        } else {
            let keep = self.s.m.i32(0xFFFF_0000);
            let o = self.s.m.bin(c, Bin::And, old, keep);
            self.s.m.bin(c, Bin::Or, o, x)
        };
        self.write_placed(inst, Reg::V(reg), r, guard);
        Ok(())
    }

    fn valu16(&mut self, inst: &Inst, name: &str, guard: Option<V>) -> Option<Result<(), Why>> {
        const FLOAT2: &[&str] = &[
            "v_add_f16",
            "v_sub_f16",
            "v_subrev_f16",
            "v_mul_f16",
            "v_max_f16",
            "v_min_f16",
        ];
        const FLOAT3: &[&str] = &[
            "v_fma_f16",
            "v_mad_f16",
            "v_fmac_f16",
            "v_mac_f16",
            "v_max3_f16",
            "v_min3_f16",
            "v_med3_f16",
        ];
        const FLOAT1: &[&str] = &[
            "v_rcp_f16",
            "v_sqrt_f16",
            "v_rsq_f16",
            "v_log_f16",
            "v_exp_f16",
            "v_fract_f16",
            "v_trunc_f16",
            "v_floor_f16",
            "v_ceil_f16",
            "v_rndne_f16",
            "v_sin_f16",
            "v_cos_f16",
            "v_cvt_f16_u16",
            "v_cvt_f16_i16",
        ];
        const INT: &[&str] = &[
            "v_add_nc_u16",
            "v_sub_nc_u16",
            "v_subrev_nc_u16",
            "v_mul_lo_u16",
            "v_lshlrev_b16",
            "v_lshrrev_b16",
            "v_ashrrev_i16",
            "v_max_u16",
            "v_max_i16",
            "v_min_u16",
            "v_min_i16",
            "v_cvt_u16_f16",
            "v_cvt_i16_f16",
            "v_cvt_norm_i16_f16",
            "v_cvt_norm_u16_f16",
        ];
        let all = [FLOAT1, FLOAT2, FLOAT3, INT];
        if !all.iter().any(|l| l.contains(&name))
            && !matches!(name, "v_cvt_f16_f32" | "v_cvt_f32_f16")
        {
            return None;
        }
        Some(self.valu16_op(inst, name, guard, FLOAT1, FLOAT2, FLOAT3))
    }

    #[allow(clippy::too_many_arguments)]
    fn valu16_op(
        &mut self,
        inst: &Inst,
        name: &str,
        guard: Option<V>,
        float1: &[&str],
        float2: &[&str],
        float3: &[&str],
    ) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let c = self.cur;
        let i32t = self.s.t.i32;
        let f32t = self.s.t.f32;
        if name == "v_cvt_f32_f16" {
            let f = self.half_fsrc(inst, 0)?;
            return self.write_f(inst, f, guard);
        }
        let float_result = |l: &mut Self, mut f: V| -> Result<(), Why> {
            match v.omod {
                0 => {}
                k => {
                    let factor = [1.0f32, 2.0, 4.0, 0.5][usize::from(k)];
                    let k = l.s.m.f32(factor.to_bits());
                    f = l.s.m.bin(l.cur, Bin::Mul, f, k);
                }
            }
            if v.clamp {
                f = l.unary(7, f);
            }
            let h = l.f16_narrow(f);
            l.write_half(inst, h, guard)
        };
        if name == "v_cvt_f16_f32" {
            let f = self.fsrc(inst, 0)?;
            return float_result(self, f);
        }
        if float2.contains(&name) {
            let (a, b) = (self.half_fsrc(inst, 0)?, self.half_fsrc(inst, 1)?);
            let r = match name {
                "v_add_f16" => self.s.m.bin(c, Bin::Add, a, b),
                "v_sub_f16" => self.s.m.bin(c, Bin::Sub, a, b),
                "v_subrev_f16" => self.s.m.bin(c, Bin::Sub, b, a),
                "v_mul_f16" => self.s.m.bin(c, Bin::Mul, a, b),
                "v_max_f16" => self.max_min(true, a, b),
                _ => self.max_min(false, a, b),
            };
            return float_result(self, r);
        }
        if float3.contains(&name) {
            let (a, b) = (self.half_fsrc(inst, 0)?, self.half_fsrc(inst, 1)?);
            let acc = if matches!(name, "v_fmac_f16" | "v_mac_f16") {
                let Some(Operand::Vector { reg, .. }) = v.dst else {
                    return Err("an accumulator");
                };
                let x = self.i32_of(inst.read(Reg::V(reg)).ok_or("an accumulator")?)?;
                let x = if v.opsel >> 3 & 1 != 0 {
                    let k16 = self.s.m.i32(16);
                    self.s.m.bin(c, Bin::LShr, x, k16)
                } else {
                    x
                };
                let m = self.s.m.i32(0xFFFF);
                let x = self.s.m.bin(c, Bin::And, x, m);
                let mut acc = self
                    .s
                    .op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[x]);
                if super::shader_opt() & super::bitcode::opt::VOP3_ACC != 0 {
                    if v.abs >> 2 & 1 != 0 {
                        acc = self.unary(6, acc);
                    }
                    if v.neg >> 2 & 1 != 0 {
                        let z = self.s.m.f32(0x8000_0000);
                        acc = self.s.m.bin(c, Bin::Sub, z, acc);
                    }
                }
                acc
            } else {
                self.half_fsrc(inst, 2)?
            };
            let r = match name {
                "v_fma_f16" | "v_fmac_f16" | "v_mad_f16" | "v_mac_f16" => self.fmad(a, b, acc),
                "v_max3_f16" => {
                    let t = self.max_min(true, a, b);
                    self.max_min(true, t, acc)
                }
                "v_min3_f16" => {
                    let t = self.max_min(false, a, b);
                    self.max_min(false, t, acc)
                }
                _ => self.med3(a, b, acc),
            };
            return float_result(self, r);
        }
        if float1.contains(&name) {
            let r = match name {
                "v_cvt_f16_u16" | "v_cvt_f16_i16" => {
                    let mut x = self.half_int_src(inst, 0)?;
                    let op = if name == "v_cvt_f16_i16" {
                        let k16 = self.s.m.i32(16);
                        let t = self.s.m.bin(c, Bin::Shl, x, k16);
                        x = self.s.m.bin(c, Bin::AShr, t, k16);
                        Cast::SiToFp
                    } else {
                        Cast::UiToFp
                    };
                    self.s.m.cast(c, op, x, f32t)
                }
                "v_rcp_f16" => {
                    let a = self.half_fsrc(inst, 0)?;
                    let one = self.s.m.f32(1.0f32.to_bits());
                    self.s.m.bin(c, Bin::SDiv, one, a)
                }
                _ => {
                    let a = self.half_fsrc(inst, 0)?;
                    let op = match name {
                        "v_sqrt_f16" => 24,
                        "v_rsq_f16" => 25,
                        "v_log_f16" => 23,
                        "v_exp_f16" => 21,
                        "v_fract_f16" => 22,
                        "v_trunc_f16" => 29,
                        "v_floor_f16" => 27,
                        "v_ceil_f16" => 28,
                        "v_rndne_f16" => 26,
                        "v_sin_f16" => 13,
                        _ => 12,
                    };
                    match op {
                        12 | 13 => self.trig_turns(a, op == 12),
                        22 => self.fract(a, 1.0 - 1.0 / 4096.0, 1.0 - 1.0 / 2048.0),
                        _ => self.unary(op, a),
                    }
                }
            };
            return float_result(self, r);
        }
        if matches!(name, "v_cvt_u16_f16" | "v_cvt_i16_f16") {
            if v.clamp || v.omod != 0 {
                return Err("modifiers on a 16-bit integer operation");
            }
            let a = self.half_fsrc(inst, 0)?;
            let (lo, hi) = if name == "v_cvt_u16_f16" {
                (0.0f32, 65535.0f32)
            } else {
                (-32768.0, 32767.0)
            };
            let (lo, hi) = (self.s.m.f32(lo.to_bits()), self.s.m.f32(hi.to_bits()));
            let t = self.binary(35, a, lo);
            let t = self.binary(36, t, hi);
            let r = self.s.m.cast(c, Cast::FpToSi, t, i32t);
            let nan = self.s.m.cmp(c, pred::UNO, a, a);
            let z = self.s.m.i32(0);
            let r = self.s.m.select(c, nan, z, r);
            return self.write_half(inst, r, guard);
        }
        if matches!(name, "v_cvt_norm_i16_f16" | "v_cvt_norm_u16_f16") {
            if v.clamp || v.omod != 0 {
                return Err("modifiers on a 16-bit integer operation");
            }
            let r = self.cvt_norm16(inst, name == "v_cvt_norm_i16_f16")?;
            return self.write_half(inst, r, guard);
        }
        if v.clamp || v.omod != 0 || v.abs != 0 || v.neg != 0 {
            return Err("modifiers on a 16-bit integer operation");
        }
        let r = {
            let (mut a, mut b) = (self.half_int_src(inst, 0)?, self.half_int_src(inst, 1)?);
            let k16 = self.s.m.i32(16);
            let sext = |l: &mut Self, x: V| {
                let t = l.s.m.bin(c, Bin::Shl, x, k16);
                l.s.m.bin(c, Bin::AShr, t, k16)
            };
            if name.ends_with("_i16") {
                a = sext(self, a);
                b = sext(self, b);
            }
            let k15 = self.s.m.i32(15);
            match name {
                "v_add_nc_u16" => self.s.m.bin(c, Bin::Add, a, b),
                "v_sub_nc_u16" => self.s.m.bin(c, Bin::Sub, a, b),
                "v_subrev_nc_u16" => self.s.m.bin(c, Bin::Sub, b, a),
                "v_mul_lo_u16" => self.s.m.bin(c, Bin::Mul, a, b),
                "v_lshlrev_b16" | "v_lshrrev_b16" | "v_ashrrev_i16" => {
                    let sh = self.s.m.bin(c, Bin::And, a, k15);
                    let x = if name == "v_ashrrev_i16" {
                        sext(self, b)
                    } else {
                        b
                    };
                    let op = match name {
                        "v_lshlrev_b16" => Bin::Shl,
                        "v_lshrrev_b16" => Bin::LShr,
                        _ => Bin::AShr,
                    };
                    self.s.m.bin(c, op, x, sh)
                }
                _ => {
                    let p = match name {
                        "v_max_u16" => pred::IUGT,
                        "v_min_u16" => pred::IULT,
                        "v_max_i16" => pred::SGT,
                        _ => pred::SLT,
                    };
                    let t = self.s.m.cmp(c, p, a, b);
                    self.s.m.select(c, t, a, b)
                }
            }
        };
        self.write_half(inst, r, guard)
    }

    fn cvt_norm16(&mut self, inst: &Inst, signed: bool) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let c = self.cur;
        let k = |l: &mut Self, x: u32| l.s.m.i32(x);
        let mut h = self.half_src(inst, 0)?;
        if v.abs & 1 != 0 {
            let m = k(self, 0x7FFF);
            h = self.s.m.bin(c, Bin::And, h, m);
        }
        if v.neg & 1 != 0 {
            let m = k(self, 0x8000);
            h = self.s.m.bin(c, Bin::Xor, h, m);
        }
        let scale = if signed { 0x7FFF } else { 0xFFFF };
        let (k0, k1, k10) = (k(self, 0), k(self, 1), k(self, 10));
        let mag_mask = k(self, 0x7FFF);
        let mag = self.s.m.bin(c, Bin::And, h, mag_mask);
        let k15 = k(self, 15);
        let neg = self.s.m.bin(c, Bin::LShr, h, k15);
        let neg = self.s.m.cmp(c, pred::NE, neg, k0);
        let exp = self.s.m.bin(c, Bin::LShr, mag, k10);
        let man_mask = k(self, 0x3FF);
        let man = self.s.m.bin(c, Bin::And, mag, man_mask);
        let implicit = k(self, 0x400);
        let normal = self.s.m.bin(c, Bin::Or, man, implicit);
        let sub = self.s.m.cmp(c, pred::EQ, exp, k0);
        let m = self.s.m.select(c, sub, man, normal);
        let k25 = k(self, 25);
        let s_norm = self.s.m.bin(c, Bin::Sub, k25, exp);
        let k24 = k(self, 24);
        let sh = self.s.m.select(c, sub, k24, s_norm);
        let ks = k(self, scale);
        let p = self.s.m.bin(c, Bin::Mul, m, ks);
        let q = self.s.m.bin(c, Bin::LShr, p, sh);
        let one_s = self.s.m.bin(c, Bin::Shl, k1, sh);
        let low_mask = self.s.m.bin(c, Bin::Sub, one_s, k1);
        let rem = self.s.m.bin(c, Bin::And, p, low_mask);
        let half = self.s.m.bin(c, Bin::LShr, one_s, k1);
        let above = self.s.m.cmp(c, pred::IUGT, rem, half);
        let tie = self.s.m.cmp(c, pred::EQ, rem, half);
        let odd = self.s.m.bin(c, Bin::And, q, k1);
        let odd = self.s.m.cmp(c, pred::NE, odd, k0);
        let tie_up = self.s.m.bin(c, Bin::And, tie, odd);
        let up = self.s.m.bin(c, Bin::Or, above, tie_up);
        let r = self.s.m.select(c, up, k1, k0);
        let r = self.s.m.bin(c, Bin::Add, q, r);
        let one_h = k(self, 0x3C00);
        let big = self.s.m.cmp(c, pred::IUGE, mag, one_h);
        let r = self.s.m.select(c, big, ks, r);
        let inf = k(self, 0x7C00);
        let nan = self.s.m.cmp(c, pred::IUGT, mag, inf);
        let r = self.s.m.select(c, nan, k0, r);
        let r = if signed {
            let n = self.s.m.bin(c, Bin::Sub, k0, r);
            self.s.m.select(c, neg, n, r)
        } else {
            self.s.m.select(c, neg, k0, r)
        };
        let m16 = k(self, 0xFFFF);
        Ok(self.s.m.bin(c, Bin::And, r, m16))
    }

    fn packed_src(&mut self, inst: &Inst, k: usize, high: bool, float: bool) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let op = *v.src.get(k).ok_or("a missing operand")?;
        let sel = if high { v.opsel_hi } else { v.opsel } >> k & 1 != 0;
        let x = if float {
            self.f16_operand(inst, &op)?
        } else {
            self.operand(inst, &op)?
        };
        let c = self.cur;
        if sel {
            let k16 = self.s.m.i32(16);
            Ok(self.s.m.bin(c, Bin::LShr, x, k16))
        } else {
            let m = self.s.m.i32(0xFFFF);
            Ok(self.s.m.bin(c, Bin::And, x, m))
        }
    }

    fn packed16(&mut self, inst: &Inst, op: &str, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let float = op.ends_with("_f16");
        let n = match op {
            "fma_f16" | "mad_u16" | "mad_i16" => 3,
            "add_f16" | "mul_f16" | "min_f16" | "max_f16" | "add_u16" | "sub_u16" | "add_i16"
            | "sub_i16" | "mul_lo_u16" | "lshlrev_b16" | "lshrrev_b16" | "ashrrev_i16"
            | "max_u16" | "min_u16" | "max_i16" | "min_i16" => 2,
            _ => return Err("a packed 16-bit operation"),
        };
        if v.omod != 0 || !float && (v.clamp || v.neg != 0 || v.neg_hi != 0) {
            return Err("modifiers on a packed integer operation");
        }
        let c = self.cur;
        let f32t = self.s.t.f32;
        let mut halves = Vec::new();
        for high in [false, true] {
            let mut xs = Vec::new();
            for k in 0..n {
                let h = self.packed_src(inst, k, high, float)?;
                if float {
                    let mut f = self
                        .s
                        .op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[h]);
                    let neg = if high { v.neg_hi } else { v.neg };
                    if neg >> k & 1 != 0 {
                        let z = self.s.m.f32(0x8000_0000);
                        f = self.s.m.bin(c, Bin::Sub, z, f);
                    }
                    xs.push(f);
                } else {
                    xs.push(h);
                }
            }
            let r = if float {
                let mut f = match op {
                    "add_f16" => self.s.m.bin(c, Bin::Add, xs[0], xs[1]),
                    "mul_f16" => self.s.m.bin(c, Bin::Mul, xs[0], xs[1]),
                    "min_f16" => self.max_min(false, xs[0], xs[1]),
                    "max_f16" => self.max_min(true, xs[0], xs[1]),
                    _ => self.fmad(xs[0], xs[1], xs[2]),
                };
                if v.clamp {
                    f = self.unary(7, f);
                }
                self.f16_narrow(f)
            } else {
                let k16 = self.s.m.i32(16);
                let sext = |l: &mut Self, x: V| {
                    let t = l.s.m.bin(c, Bin::Shl, x, k16);
                    l.s.m.bin(c, Bin::AShr, t, k16)
                };
                if op.ends_with("_i16") {
                    for x in &mut xs {
                        *x = sext(self, *x);
                    }
                }
                let k15 = self.s.m.i32(15);
                match op {
                    "add_u16" | "add_i16" => self.s.m.bin(c, Bin::Add, xs[0], xs[1]),
                    "sub_u16" | "sub_i16" => self.s.m.bin(c, Bin::Sub, xs[0], xs[1]),
                    "mul_lo_u16" => self.s.m.bin(c, Bin::Mul, xs[0], xs[1]),
                    "mad_u16" | "mad_i16" => {
                        let m = self.s.m.bin(c, Bin::Mul, xs[0], xs[1]);
                        self.s.m.bin(c, Bin::Add, m, xs[2])
                    }
                    "lshlrev_b16" | "lshrrev_b16" | "ashrrev_i16" => {
                        let sh = self.s.m.bin(c, Bin::And, xs[0], k15);
                        let o = match op {
                            "lshlrev_b16" => Bin::Shl,
                            "lshrrev_b16" => Bin::LShr,
                            _ => Bin::AShr,
                        };
                        let x = if op == "ashrrev_i16" {
                            sext(self, xs[1])
                        } else {
                            xs[1]
                        };
                        self.s.m.bin(c, o, x, sh)
                    }
                    _ => {
                        let p = match op {
                            "max_u16" => pred::IUGT,
                            "min_u16" => pred::IULT,
                            "max_i16" => pred::SGT,
                            _ => pred::SLT,
                        };
                        let t = self.s.m.cmp(c, p, xs[0], xs[1]);
                        self.s.m.select(c, t, xs[0], xs[1])
                    }
                }
            };
            halves.push(if float || high {
                r
            } else {
                let m = self.s.m.i32(0xFFFF);
                self.s.m.bin(c, Bin::And, r, m)
            });
        }
        let k16 = self.s.m.i32(16);
        let hi = self.s.m.bin(c, Bin::Shl, halves[1], k16);
        let r = self.s.m.bin(c, Bin::Or, halves[0], hi);
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return Err("a packed result outside a VGPR");
        };
        self.write(inst, Reg::V(reg), r, guard);
        Ok(())
    }

    fn trunc24(&mut self, a: V, signed: bool) -> V {
        if let Some(k) = self.s.m.i32_k(a) {
            let v = if signed {
                (((k << 8) as i32) >> 8) as u32
            } else {
                k & 0x00FF_FFFF
            };
            return self.s.m.i32(v);
        }
        let c = self.cur;
        if signed {
            let sh = self.s.m.i32(8);
            let t = self.s.m.bin(c, Bin::Shl, a, sh);
            self.s.m.bin(c, Bin::AShr, t, sh)
        } else {
            let mask = self.s.m.i32(0x00FF_FFFF);
            self.s.m.bin(c, Bin::And, a, mask)
        }
    }

    fn cmp_class_const(&mut self, x: V, f16: bool, raw_mask: u32) -> Option<V> {
        let c = self.cur;
        let m = raw_mask & 0x3FF;
        let (sign_bit, abs_mask, inf, min_norm, quiet_bit) = if f16 {
            (0x8000u32, 0x7FFFu32, 0x7C00u32, 0x0400u32, 0x0200u32)
        } else {
            (0x8000_0000u32, 0x7FFF_FFFFu32, 0x7F80_0000u32, 0x0080_0000u32, 0x0040_0000u32)
        };
        let abs = |l: &mut Self| {
            let km = l.s.m.i32(abs_mask);
            l.s.m.bin(c, Bin::And, x, km)
        };
        match m {
            0x000 => return Some(self.s.m.bool(false)),
            0x3FF => return Some(self.s.m.bool(true)),
            0x3FC => {
                let a = abs(self);
                let ki = self.s.m.i32(inf);
                return Some(self.s.m.cmp(c, pred::IULE, a, ki));
            }
            0x1F8 => {
                let a = abs(self);
                let ki = self.s.m.i32(inf);
                return Some(self.s.m.cmp(c, pred::IULT, a, ki));
            }
            0x1FB => {
                let a = abs(self);
                let ki = self.s.m.i32(inf);
                return Some(self.s.m.cmp(c, pred::NE, a, ki));
            }
            0x39F => {
                let a = abs(self);
                let kz = self.s.m.i32(0);
                return Some(self.s.m.cmp(c, pred::NE, a, kz));
            }
            _ => {}
        }
        let emit_pos = |l: &mut Self, mask: u32| -> Option<V> {
            let range = |l: &mut Self, v: V, lo: u32, len: u32, inclusive: bool| {
                let shifted = if lo == 0 {
                    v
                } else {
                    let klo = l.s.m.i32(lo);
                    l.s.m.bin(c, Bin::Sub, v, klo)
                };
                let klen = l.s.m.i32(len);
                l.s.m
                    .cmp(c, if inclusive { pred::IULE } else { pred::IULT }, shifted, klen)
            };
            Some(match mask {
                0x003 => {
                    let a = abs(l);
                    let ki = l.s.m.i32(inf);
                    l.s.m.cmp(c, pred::IUGT, a, ki)
                }
                0x002 => {
                    let a = abs(l);
                    let kq = l.s.m.i32(inf | quiet_bit);
                    l.s.m.cmp(c, pred::IUGE, a, kq)
                }
                0x001 => {
                    let a = abs(l);
                    range(l, a, inf + 1, quiet_bit - 1, false)
                }
                0x204 => {
                    let a = abs(l);
                    let ki = l.s.m.i32(inf);
                    l.s.m.cmp(c, pred::EQ, a, ki)
                }
                0x207 => {
                    let a = abs(l);
                    let ki = l.s.m.i32(inf);
                    l.s.m.cmp(c, pred::IUGE, a, ki)
                }
                0x060 => {
                    let a = abs(l);
                    let kz = l.s.m.i32(0);
                    l.s.m.cmp(c, pred::EQ, a, kz)
                }
                0x040 => {
                    let kz = l.s.m.i32(0);
                    l.s.m.cmp(c, pred::EQ, x, kz)
                }
                0x020 => {
                    let ks = l.s.m.i32(sign_bit);
                    l.s.m.cmp(c, pred::EQ, x, ks)
                }
                0x200 => {
                    let ki = l.s.m.i32(inf);
                    l.s.m.cmp(c, pred::EQ, x, ki)
                }
                0x004 => {
                    let ki = l.s.m.i32(sign_bit | inf);
                    l.s.m.cmp(c, pred::EQ, x, ki)
                }
                0x108 => {
                    let a = abs(l);
                    range(l, a, min_norm, inf - min_norm, false)
                }
                0x090 => {
                    let a = abs(l);
                    range(l, a, 1, min_norm - 1, false)
                }
                0x0F0 => {
                    let a = abs(l);
                    let km = l.s.m.i32(min_norm);
                    l.s.m.cmp(c, pred::IULT, a, km)
                }
                0x30C => {
                    let a = abs(l);
                    range(l, a, min_norm, inf - min_norm, true)
                }
                0x1C0 => range(l, x, 0, inf, false),
                0x3C0 => range(l, x, 0, inf, true),
                0x180 => range(l, x, 1, inf - 1, false),
                0x380 => range(l, x, 1, inf, false),
                0x100 => range(l, x, min_norm, inf - min_norm, false),
                0x080 => range(l, x, 1, min_norm - 1, false),
                0x0C0 => range(l, x, 0, min_norm, false),
                0x038 => range(l, x, sign_bit, inf, false),
                0x03C => range(l, x, sign_bit, inf, true),
                0x018 => range(l, x, sign_bit + 1, inf - 1, false),
                0x01C => range(l, x, sign_bit + 1, inf, false),
                0x008 => range(l, x, sign_bit | min_norm, inf - min_norm, false),
                0x010 => range(l, x, sign_bit + 1, min_norm - 1, false),
                0x030 => range(l, x, sign_bit, min_norm, false),
                _ => return None,
            })
        };
        if let Some(r) = emit_pos(self, m) {
            return Some(r);
        }
        if let Some(inv) = emit_pos(self, 0x3FF ^ m) {
            let yes = self.s.m.bool(true);
            return Some(self.s.m.bin(c, Bin::Xor, inv, yes));
        }
        None
    }

    fn integer(&mut self, inst: &Inst, name: &'static str) -> Result<V, Why> {
        let c = self.cur;
        let s = |l: &mut Self, k| l.src(inst, k);
        let k = |l: &mut Self, x: u32| l.s.m.i32(x);
        let m31 = |l: &mut Self, x: V| {
            let k31 = l.s.m.i32(31);
            l.s.m.bin(c, Bin::And, x, k31)
        };
        Ok(match name {
            "v_and_b32" | "v_or_b32" | "v_xor_b32" | "v_add_nc_u32" | "v_sub_nc_u32"
            | "v_subrev_nc_u32" | "v_mul_lo_u32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                let (op, a, b) = match name {
                    "v_and_b32" => (Bin::And, a, b),
                    "v_or_b32" => (Bin::Or, a, b),
                    "v_xor_b32" => (Bin::Xor, a, b),
                    "v_add_nc_u32" => (Bin::Add, a, b),
                    "v_sub_nc_u32" => (Bin::Sub, a, b),
                    "v_subrev_nc_u32" => (Bin::Sub, b, a),
                    _ => (Bin::Mul, a, b),
                };
                self.s.m.bin(c, op, a, b)
            }
            "v_xnor_b32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                let x = self.s.m.bin(c, Bin::Xor, a, b);
                let ones = k(self, u32::MAX);
                self.s.m.bin(c, Bin::Xor, x, ones)
            }
            "v_not_b32" => {
                let a = s(self, 0)?;
                let ones = k(self, u32::MAX);
                self.s.m.bin(c, Bin::Xor, a, ones)
            }
            "v_lshlrev_b32" | "v_lshrrev_b32" | "v_ashrrev_i32" => {
                let (sh, a) = (s(self, 0)?, s(self, 1)?);
                let sh = m31(self, sh);
                let op = match name {
                    "v_lshlrev_b32" => Bin::Shl,
                    "v_lshrrev_b32" => Bin::LShr,
                    _ => Bin::AShr,
                };
                self.s.m.bin(c, op, a, sh)
            }
            "v_lshl_add_u32" | "v_lshl_or_b32" | "v_add_lshl_u32" | "v_and_or_b32"
            | "v_or3_b32" | "v_xad_u32" | "v_add3_u32" | "v_xor3_b32" => {
                let (a, b, d) = (s(self, 0)?, s(self, 1)?, s(self, 2)?);
                match name {
                    "v_lshl_add_u32" | "v_lshl_or_b32" => {
                        let b = m31(self, b);
                        let t = self.s.m.bin(c, Bin::Shl, a, b);
                        let op = if name == "v_lshl_add_u32" {
                            Bin::Add
                        } else {
                            Bin::Or
                        };
                        self.s.m.bin(c, op, t, d)
                    }
                    "v_add_lshl_u32" => {
                        let t = self.s.m.bin(c, Bin::Add, a, b);
                        let d = m31(self, d);
                        self.s.m.bin(c, Bin::Shl, t, d)
                    }
                    _ => {
                        let (o1, o2) = match name {
                            "v_and_or_b32" => (Bin::And, Bin::Or),
                            "v_or3_b32" => (Bin::Or, Bin::Or),
                            "v_xad_u32" => (Bin::Xor, Bin::Add),
                            "v_add3_u32" => (Bin::Add, Bin::Add),
                            _ => (Bin::Xor, Bin::Xor),
                        };
                        let t = self.s.m.bin(c, o1, a, b);
                        self.s.m.bin(c, o2, t, d)
                    }
                }
            }
            "v_mul_u32_u24" | "v_mul_i32_i24" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                let signed = name == "v_mul_i32_i24";
                let a = self.trunc24(a, signed);
                let b = self.trunc24(b, signed);
                self.s.m.bin(c, Bin::Mul, a, b)
            }
            "v_bfe_u32" | "v_bfe_i32" => {
                let (a, off, w) = (s(self, 0)?, s(self, 1)?, s(self, 2)?);
                self.bfe_op(a, off, w, name == "v_bfe_i32")
            }
            "v_bfi_b32" => {
                let (m, a, b) = (s(self, 0)?, s(self, 1)?, s(self, 2)?);
                let ones = k(self, u32::MAX);
                let nm = self.s.m.bin(c, Bin::Xor, m, ones);
                let x = self.s.m.bin(c, Bin::And, m, a);
                let y = self.s.m.bin(c, Bin::And, nm, b);
                self.s.m.bin(c, Bin::Or, x, y)
            }
            "v_max_i32" | "v_min_i32" | "v_max_u32" | "v_min_u32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                let p = match name {
                    "v_max_i32" => pred::SGT,
                    "v_min_i32" => pred::SLT,
                    "v_max_u32" => pred::IUGT,
                    _ => pred::IULT,
                };
                let t = self.s.m.cmp(c, p, a, b);
                self.s.m.select(c, t, a, b)
            }
            "v_mul_hi_u32" | "v_mul_hi_i32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                self.mul_hi(a, b, name == "v_mul_hi_i32")
            }
            "v_alignbit_b32" | "v_alignbyte_b32" => {
                let (a, b, sh) = (s(self, 0)?, s(self, 1)?, s(self, 2)?);
                let sh = if name == "v_alignbyte_b32" {
                    let three = k(self, 3);
                    let t = self.s.m.bin(c, Bin::And, sh, three);
                    let k3 = k(self, 3);
                    self.s.m.bin(c, Bin::Shl, t, k3)
                } else {
                    m31(self, sh)
                };
                let k32 = k(self, 32);
                let lo = self.s.m.bin(c, Bin::LShr, b, sh);
                let left = self.s.m.bin(c, Bin::Sub, k32, sh);
                let left = m31(self, left);
                let hi = self.s.m.bin(c, Bin::Shl, a, left);
                let zero = k(self, 0);
                let none = self.s.m.cmp(c, pred::EQ, sh, zero);
                let hi = self.s.m.select(c, none, zero, hi);
                self.s.m.bin(c, Bin::Or, lo, hi)
            }
            "v_bfrev_b32" => {
                let a = s(self, 0)?;
                self.s
                    .op(c, "unary.i32", Attr::ReadNone, self.s.t.i32, 30, &[a])
            }
            "v_bcnt_u32_b32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                let n = self
                    .s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, 31, &[a]);
                self.s.m.bin(c, Bin::Add, n, b)
            }
            "v_mad_u32_u24" | "v_mad_i32_i24" => {
                let (a, b, d) = (s(self, 0)?, s(self, 1)?, s(self, 2)?);
                let signed = name == "v_mad_i32_i24";
                let a = self.trunc24(a, signed);
                let b = self.trunc24(b, signed);
                let m = self.s.m.bin(c, Bin::Mul, a, b);
                self.s.m.bin(c, Bin::Add, m, d)
            }
            "v_min3_i32" | "v_max3_i32" | "v_min3_u32" | "v_max3_u32" | "v_med3_i32"
            | "v_med3_u32" => {
                let (a, b, d) = (s(self, 0)?, s(self, 1)?, s(self, 2)?);
                let signed = name.ends_with("i32");
                let (lt, gt) = if signed {
                    (pred::SLT, pred::SGT)
                } else {
                    (pred::IULT, pred::IUGT)
                };
                let pick = |l: &mut Self, p, x, y| {
                    let t = l.s.m.cmp(c, p, x, y);
                    l.s.m.select(c, t, x, y)
                };
                match &name[2..6] {
                    "min3" => {
                        let t = pick(self, lt, a, b);
                        pick(self, lt, t, d)
                    }
                    "max3" => {
                        let t = pick(self, gt, a, b);
                        pick(self, gt, t, d)
                    }
                    _ => self.integer_median_bounds(signed, [a, b, d]).unwrap_or_else(|| {
                        let lo = pick(self, lt, a, b);
                        let hi = pick(self, gt, a, b);
                        let t = pick(self, lt, hi, d);
                        pick(self, gt, lo, t)
                    }),
                }
            }
            "v_perm_b32" => {
                let Fields::Valu(v) = &inst.fields else {
                    unreachable!()
                };
                let sel = match v.src.get(2) {
                    Some(&Operand::Literal(x)) => Some(x),
                    Some(&Operand::Const(k)) => Some(crate::resource::inline(k).ok_or(name)?),
                    _ => None,
                };
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                let sel = match sel {
                    Some(x) => Ok(x),
                    None => {
                        let sv = s(self, 2)?;
                        match self.s.m.int_k(sv) {
                            Some((32, x)) => Ok(x as u32),
                            _ => Err(sv),
                        }
                    }
                };
                match sel {
                    Ok(x) => self.perm_constant(a, b, x),
                    Err(sv) => self.perm_dynamic(a, b, sv),
                }
            }
            "v_bfm_b32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                let one = k(self, 1);
                let (a, b) = (m31(self, a), m31(self, b));
                let m = self.s.m.bin(c, Bin::Shl, one, a);
                let m = self.s.m.bin(c, Bin::Sub, m, one);
                self.s.m.bin(c, Bin::Shl, m, b)
            }
            "v_cvt_pk_u8_f32" => {
                let f = self.fsrc(inst, 0)?;
                let (b, d) = (s(self, 1)?, s(self, 2)?);
                let f = self.unary(26, f);
                let (zero, max) = (self.s.m.f32(0), self.s.m.f32(255.0f32.to_bits()));
                let f = self.binary(35, f, zero);
                let f = self.binary(36, f, max);
                let x = self.s.m.cast(c, Cast::FpToUi, f, self.s.t.i32);
                let (three, k3) = (k(self, 3), k(self, 3));
                let sh = self.s.m.bin(c, Bin::And, b, three);
                let sh = self.s.m.bin(c, Bin::Shl, sh, k3);
                let x = self.s.m.bin(c, Bin::Shl, x, sh);
                let ff = k(self, 0xFF);
                let hole = self.s.m.bin(c, Bin::Shl, ff, sh);
                let ones = k(self, u32::MAX);
                let hole = self.s.m.bin(c, Bin::Xor, hole, ones);
                let d = self.s.m.bin(c, Bin::And, d, hole);
                self.s.m.bin(c, Bin::Or, d, x)
            }
            "v_ffbl_b32" => {
                let a = s(self, 0)?;
                self.s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, 32, &[a])
            }
            "v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32" => {
                let (a, b) = (s(self, 0)?, s(self, 1)?);
                if self.s.mesh.is_some()
                    && matches!(&inst.fields, Fields::Valu(v) if matches!(v.src.first(), Some(&Operand::Const(193))))
                {
                    let lane = self.console_lane();
                    if !self.x.native.wave64 {
                        return Ok(if name == "v_mbcnt_lo_u32_b32" {
                            self.s.m.bin(c, Bin::Add, lane, b)
                        } else {
                            b
                        });
                    }
                    let k32 = k(self, 32);
                    let low = self.s.m.cmp(c, pred::IULT, lane, k32);
                    let count = if name == "v_mbcnt_lo_u32_b32" {
                        self.s.m.select(c, low, lane, k32)
                    } else {
                        let zero = k(self, 0);
                        let high = self.s.m.bin(c, Bin::Sub, lane, k32);
                        self.s.m.select(c, low, zero, high)
                    };
                    return Ok(self.s.m.bin(c, Bin::Add, count, b));
                }
                let mut every_lane = false;
                if self.mask_data == MaskData::Host {
                    let Fields::Valu(v) = &inst.fields else {
                        unreachable!()
                    };
                    let host = match v.src.first() {
                        Some(&Operand::Const(193)) => {
                            every_lane = true;
                            true
                        }
                        Some(&Operand::Scalar { code, .. }) => {
                            inst.read(Reg::S(code)).is_some_and(|m| {
                                self.x.st.masks.contains_key(&m) || self.x.st.highs.contains_key(&m)
                            })
                        }
                        _ => false,
                    };
                    if !host {
                        return Err("v_mbcnt of a mask that is no ballot (console lane layout)");
                    }
                    self.s.flags |= flags::WAVE_OPS;
                } else if self.s.mesh.is_none() {
                    self.cross_lane(false)?;
                }
                let mut lane = self.console_lane();
                if every_lane && !self.x.native.wave64 {
                    lane = m31(self, lane);
                }
                let below = if name == "v_mbcnt_lo_u32_b32" {
                    lane
                } else {
                    let (k32, z) = (k(self, 32), k(self, 0));
                    let t = self.s.m.bin(c, Bin::Sub, lane, k32);
                    let low = self.s.m.cmp(c, pred::IULT, lane, k32);
                    self.s.m.select(c, low, z, t)
                };
                let (one, k32, ones) = (k(self, 1), k(self, 32), k(self, u32::MAX));
                let sh = m31(self, below);
                let m = self.s.m.bin(c, Bin::Shl, one, sh);
                let m = self.s.m.bin(c, Bin::Sub, m, one);
                let full = self.s.m.cmp(c, pred::IUGE, below, k32);
                let m = self.s.m.select(c, full, ones, m);
                let x = self.s.m.bin(c, Bin::And, a, m);
                let n = self
                    .s
                    .op(c, "unaryBits.i32", Attr::ReadNone, self.s.t.i32, 31, &[x]);
                self.s.m.bin(c, Bin::Add, n, b)
            }
            "v_dot4_i32_i8" | "v_dot4c_i32_i8" => self.dot4_i8(inst)?,
            _ => return Err(name),
        })
    }

    fn compare(&mut self, inst: &Inst, rest: &str) -> Result<(), Why> {
        let (op, ty) = rest.rsplit_once('_').ok_or("a compare")?;
        let c = self.cur;
        let r = match ty {
            "f32" | "f16" if op == "class" => {
                let f16 = ty == "f16";
                let x = if f16 {
                    let Fields::Valu(v) = &inst.fields else {
                        unreachable!()
                    };
                    let mut h = self.half_src(inst, 0)?;
                    self.class_inputs.push(h);
                    if v.abs & 1 != 0 {
                        let m = self.s.m.i32(0x7FFF);
                        h = self.s.m.bin(c, Bin::And, h, m);
                    }
                    if v.neg & 1 != 0 {
                        let s = self.s.m.i32(0x8000);
                        h = self.s.m.bin(c, Bin::Xor, h, s);
                    }
                    h
                } else {
                    let x = self.fsrc(inst, 0)?;
                    self.class_inputs.push(x);
                    self.as_int(x)
                };
                let mask = self.src(inst, 1)?;
                let tolerant = self.s.m.i32_k(mask).is_some_and(|mk| matches!(mk & 0x63, 0 | 0x63));
                self.class_tolerant.push(tolerant);
                if class_sign_on() && self.s.m.i32_k(mask).is_none() {
                    self.class_inputs.push(mask);
                    self.class_tolerant.push(false);
                }
                if let Some(mk) = self.s.m.i32_k(mask)
                    && let Some(fast) = self.cmp_class_const(x, f16, mk)
                {
                    fast
                } else {
                    let k = |l: &mut Self, v: u32| l.s.m.i32(v);
                    let (exp_sh, sign_sh, exp_mask, mant_mask, quiet_bit) = if f16 {
                        (10, 15, 0x1F, 0x03FF, 0x0200)
                    } else {
                        (23, 31, 0xFF, 0x7F_FFFF, 0x40_0000)
                    };
                    let (k_exp, k_sign, k_emax, mant, quiet) = (
                        k(self, exp_sh),
                        k(self, sign_sh),
                        k(self, exp_mask),
                        k(self, mant_mask),
                        k(self, quiet_bit),
                    );
                    let e = self.s.m.bin(c, Bin::LShr, x, k_exp);
                    let e = self.s.m.bin(c, Bin::And, e, k_emax);
                    let m = self.s.m.bin(c, Bin::And, x, mant);
                    let neg = self.s.m.bin(c, Bin::LShr, x, k_sign);
                    let zero = k(self, 0);
                    let (e0, emax) = (
                        self.s.m.cmp(c, pred::EQ, e, zero),
                        self.s.m.cmp(c, pred::EQ, e, k_emax),
                    );
                    let m0 = self.s.m.cmp(c, pred::EQ, m, zero);
                    let q = self.s.m.bin(c, Bin::And, x, quiet);
                    let q = self.s.m.cmp(c, pred::NE, q, zero);
                    let (normal, inf, zero_c, denorm) =
                        (k(self, 8), k(self, 9), k(self, 6), k(self, 7));
                    let t = self.s.m.select(c, m0, zero_c, denorm);
                    let t = self.s.m.select(c, e0, t, normal);
                    let t = self.s.m.select(c, emax, inf, t);
                    let eleven = k(self, 11);
                    let mirrored = self.s.m.bin(c, Bin::Sub, eleven, t);
                    let is_neg = self.s.m.cmp(c, pred::NE, neg, zero);
                    let t = self.s.m.select(c, is_neg, mirrored, t);
                    let (one, snan) = (k(self, 1), k(self, 0));
                    let nan_class = self.s.m.select(c, q, one, snan);
                    let yes = self.s.m.bool(true);
                    let nan = self.s.m.bin(c, Bin::Xor, m0, yes);
                    let nan = self.s.m.bin(c, Bin::And, nan, emax);
                    let t = self.s.m.select(c, nan, nan_class, t);
                    let bit = self.s.m.bin(c, Bin::LShr, mask, t);
                    let bit = self.s.m.bin(c, Bin::And, bit, one);
                    self.s.m.cmp(c, pred::NE, bit, zero)
                }
            }
            "f32" | "f16" => {
                if op == "f" || op == "tru" {
                    self.lane(inst, Some(op == "tru"));
                    return Ok(());
                }
                let (a, b) = if ty == "f16" {
                    (self.half_fsrc(inst, 0)?, self.half_fsrc(inst, 1)?)
                } else {
                    (self.fsrc(inst, 0)?, self.fsrc(inst, 1)?)
                };
                if op == "lg" {
                    let lt = self.s.m.cmp(c, pred::OLT, a, b);
                    let gt = self.s.m.cmp(c, pred::OGT, a, b);
                    self.s.m.bin(c, Bin::Or, lt, gt)
                } else {
                    let p = match op {
                        "lt" => pred::OLT,
                        "eq" => pred::OEQ,
                        "le" => pred::OLE,
                        "gt" => pred::OGT,
                        "ge" => pred::OGE,
                        "o" => pred::ORD,
                        "u" => pred::UNO,
                        "nge" => pred::ULT,
                        "nlg" => pred::UEQ,
                        "ngt" => pred::ULE,
                        "nle" => pred::UGT,
                        "neq" => pred::UNE,
                        "nlt" => pred::UGE,
                        _ => return Err(inst.name()),
                    };
                    self.s.m.cmp(c, p, a, b)
                }
            }
            "u64" | "i64" => {
                let (a, b) = (self.src64(inst, 0)?, self.src64(inst, 1)?);
                let signed = ty == "i64";
                let p = match op {
                    "eq" => pred::EQ,
                    "ne" | "lg" => pred::NE,
                    "lt" if signed => pred::SLT,
                    "le" if signed => pred::SLE,
                    "gt" if signed => pred::SGT,
                    "ge" if signed => pred::SGE,
                    "lt" => pred::IULT,
                    "le" => pred::IULE,
                    "gt" => pred::IUGT,
                    "ge" => pred::IUGE,
                    _ => return Err("a 64-bit compare"),
                };
                self.s.m.cmp(c, p, a, b)
            }
            "u32" | "i32" | "u16" | "i16" => {
                let (a, b) = if ty.ends_with("16") {
                    let (mut a, mut b) = (self.half_int_src(inst, 0)?, self.half_int_src(inst, 1)?);
                    if ty == "i16" {
                        let k16 = self.s.m.i32(16);
                        for x in [&mut a, &mut b] {
                            let t = self.s.m.bin(c, Bin::Shl, *x, k16);
                            *x = self.s.m.bin(c, Bin::AShr, t, k16);
                        }
                    }
                    (a, b)
                } else {
                    (self.src(inst, 0)?, self.src(inst, 1)?)
                };
                let signed = ty == "i32" || ty == "i16";
                let p = match op {
                    "eq" => pred::EQ,
                    "ne" | "lg" => pred::NE,
                    "lt" if signed => pred::SLT,
                    "le" if signed => pred::SLE,
                    "gt" if signed => pred::SGT,
                    "ge" if signed => pred::SGE,
                    "lt" => pred::IULT,
                    "le" => pred::IULE,
                    "gt" => pred::IUGT,
                    "ge" => pred::IUGE,
                    "f" | "t" => {
                        self.lane(inst, Some(op == "t"));
                        return Ok(());
                    }
                    _ => return Err("an integer compare"),
                };
                self.s.m.cmp(c, p, a, b)
            }
            _ => return Err(inst.name()),
        };
        let r = self.raw_compare(inst, r)?;
        self.lane_bits_for(inst, r);
        Ok(())
    }

    fn lane(&mut self, inst: &Inst, value: Option<bool>) {
        let b = self.s.m.bool(value == Some(true));
        self.lane_bits_for(inst, b);
    }

    fn lane_bits_for(&mut self, inst: &Inst, r: V) {
        let Fields::Valu(v) = &inst.fields else {
            return;
        };
        let code = if inst.name().starts_with("v_cmpx") {
            Some(EXEC)
        } else {
            match v.dst {
                Some(Operand::Scalar { code, .. }) => Some(code),
                _ => None,
            }
        };
        if let Some(lo) = code.and_then(|c| inst.write(Reg::S(c))) {
            self.lane_bits.insert(lo, r);
        }
        for &(_, w) in &inst.writes {
            self.vals
                .entry(w)
                .or_insert(Val::Missing("a lane mask read as data"));
        }
    }

    fn interp(&mut self, inst: &Inst, site: Site) -> Result<(), Why> {
        let Some(&interp) = self.interps.get(&site) else {
            return Err("the first half of an interpolation");
        };
        let name = inst.name();
        let (dst, src) = match &inst.fields {
            Fields::Vintrp { dst, src, .. } => (*dst, Some(*src)),
            Fields::Valu(v) => {
                if v.abs != 0 || v.neg != 0 {
                    return Err("interpolation operand modifiers");
                }
                (v.dst.ok_or("an interpolation")?, v.src.get(1).copied())
            }
            _ => unreachable!(),
        };
        let Operand::Vector { reg, .. } = dst else {
            return Err("an interpolation");
        };
        let float = |l: &mut Self, op: Option<Operand>| -> Result<V, Why> {
            let x = l.operand(inst, &op.ok_or("an interpolation operand")?)?;
            Ok(l.as_float(x))
        };
        let mut add = None;
        let (attribute, eval) = match *interp {
            Interp::Interpolated {
                attribute,
                barycentric,
                ..
            } => {
                let mode = interp_mode(barycentric).ok_or("pull-model interpolation")?;
                let eval = if self.per_vertex(attribute.row) && host_barycentrics() {
                    let mut ij = [None; 2];
                    for (index, w) in ij.iter_mut().enumerate() {
                        let x = match self.barycentric(barycentric, index as u8) {
                            Val::I32(x) => x,
                            Val::Missing(w) => return Err(w),
                            Val::Bit(_) => unreachable!(),
                        };
                        *w = Some(self.as_float(x));
                    }
                    Eval::Weights {
                        p0: true,
                        i: ij[0],
                        j: ij[1],
                    }
                } else {
                    Eval::Mode(mode)
                };
                (attribute, eval)
            }
            Interp::Vertex {
                attribute,
                vertex: 2,
            } => (attribute, Eval::Mode(1)),
            Interp::Vertex { attribute, vertex } if self.interpolated(attribute.row) => {
                let one = Some(self.s.m.f32(1f32.to_bits()));
                let (i, j) = if vertex == 0 {
                    (one, None)
                } else {
                    (None, one)
                };
                (attribute, Eval::Weights { p0: false, i, j })
            }
            Interp::Vertex { .. } => return Err("a non-provoking vertex value"),
            Interp::Weighted { attribute } if name.starts_with("v_interp_p1") => {
                let i = Some(float(self, src)?);
                (
                    attribute,
                    Eval::Weights {
                        p0: true,
                        i,
                        j: None,
                    },
                )
            }
            Interp::Weighted { attribute } => {
                let old = match &inst.fields {
                    Fields::Valu(v) => v.src.get(2).copied(),
                    _ => Some(dst),
                };
                add = Some(float(self, old)?);
                let j = Some(float(self, src)?);
                (
                    attribute,
                    Eval::Weights {
                        p0: false,
                        i: None,
                        j,
                    },
                )
            }
        };
        let packing = match &self.x.native.io {
            StageIo::Ps { inputs, .. } => inputs
                .iter()
                .find(|i| i.row == attribute.row && i.fp16)
                .map(|i| {
                    let packs = if i.pack2 {
                        input_packs(&self.x.native.io, &self.s.inputs)
                    } else {
                        Vec::new()
                    };
                    (i.pack2, packs)
                }),
            _ => None,
        };
        let f16 = name.ends_with("_f16");
        let total = |l: &mut Self, row: u8, ch: u8| -> Result<V, Why> {
            let x = l.eval_channel(row, ch, eval)?;
            let x = l.as_float(x);
            Ok(match add {
                Some(a) => l.s.m.bin(l.cur, Bin::Add, a, x),
                None => x,
            })
        };
        let x = match packing {
            None if f16 || attribute.high => return Err("a 16-bit read of a 32-bit input"),
            None => {
                let x = total(self, attribute.row, attribute.channel)?;
                self.as_int(x)
            }
            Some((pack2, packs)) => {
                let half = |l: &mut Self, h: u8| -> Result<Option<V>, Why> {
                    let src = if pack2 {
                        packed_half(&l.s.inputs, &packs, attribute.row, h)
                    } else {
                        h.is_multiple_of(2).then_some((attribute.row, h / 2))
                    };
                    match src {
                        Some((row, ch)) => total(l, row, ch).map(Some),
                        None => Ok(None),
                    }
                };
                let to_f16 = |l: &mut Self, f: V| l.f16_narrow(f);
                let h = 2 * attribute.channel + u8::from(attribute.high);
                let c = self.cur;
                if name == "v_interp_p1ll_f16" {
                    let f = half(self, h)?.ok_or("a packed input half no element holds")?;
                    self.as_int(f)
                } else if f16 {
                    let mut f = half(self, h)?.ok_or("a packed input half no element holds")?;
                    let Fields::Valu(v) = &inst.fields else {
                        unreachable!()
                    };
                    if v.omod != 0 {
                        let factor = [1.0f32, 2.0, 4.0, 0.5][usize::from(v.omod)];
                        let k = self.s.m.f32(factor.to_bits());
                        f = self.s.m.bin(c, Bin::Mul, f, k);
                    }
                    if v.clamp {
                        f = self.unary(7, f);
                    }
                    let lo = to_f16(self, f);
                    if v.opsel >> 3 & 1 == 0 {
                        self.low_half(inst, reg, lo)
                    } else {
                        return self.write_half(inst, lo, None);
                    }
                } else if matches!(eval, Eval::Mode(1)) {
                    let h = 2 * attribute.channel;
                    let z = self.s.m.i32(0);
                    let lo = match half(self, h)? {
                        Some(f) => to_f16(self, f),
                        None => z,
                    };
                    let hi = match half(self, h + 1)? {
                        Some(f) => to_f16(self, f),
                        None => z,
                    };
                    let k16 = self.s.m.i32(16);
                    let hi = self.s.m.bin(c, Bin::Shl, hi, k16);
                    self.s.m.bin(c, Bin::Or, lo, hi)
                } else {
                    return Err("32-bit interpolation of a 16-bit input");
                }
            }
        };
        self.write(inst, Reg::V(reg), x, None);
        Ok(())
    }

    fn per_vertex(&self, row: u8) -> bool {
        self.x.io.interps.iter().any(|(_, i)| match *i {
            Interp::Weighted { attribute } => attribute.row == row,
            Interp::Vertex { attribute, vertex } => {
                attribute.row == row && vertex != 2 && self.interpolated(row)
            }
            Interp::Interpolated { .. } => false,
        })
    }

    fn interpolated(&self, row: u8) -> bool {
        self.x.io.interps.iter().any(|(_, i)| match *i {
            Interp::Interpolated { attribute, .. } | Interp::Weighted { attribute } => {
                attribute.row == row
            }
            Interp::Vertex { .. } => false,
        })
    }

    fn eval_channel(&mut self, row: u8, ch: u8, eval: Eval) -> Result<V, Why> {
        let eval = if host_barycentrics() {
            eval
        } else {
            match eval {
                Eval::Weights { p0: true, .. } => Eval::Mode(2),
                Eval::Weights { p0: false, .. } => return Ok(self.s.m.i32(0)),
                Eval::Mode(1) if self.per_vertex(row) => Eval::Mode(2),
                other => other,
            }
        };
        let (id, col) = self
            .find_input(row, ch)
            .ok_or("an input the signature lacks")?;
        let mode = match eval {
            Eval::Mode(mode) => mode,
            Eval::Weights { .. } => 1,
        };
        let e = &mut self.s.inputs[id];
        if e.interp != mode && e.usage != 0 {
            return Err("one input interpolated two ways");
        }
        e.interp = mode;
        let Eval::Weights { p0, i, j } = eval else {
            return match self.load_any_input(id, col) {
                Val::I32(x) => Ok(x),
                _ => Err("an input"),
            };
        };
        let v0 = self.vertex_input(id, col, 0);
        let c = self.cur;
        let mut acc = p0.then_some(v0);
        for (k, w) in [(1, i), (2, j)] {
            let Some(w) = w else { continue };
            let vk = self.vertex_input(id, col, k);
            let d = self.s.m.bin(c, Bin::Sub, vk, v0);
            acc = Some(match acc {
                Some(a) => self.fmad(w, d, a),
                None => self.s.m.bin(c, Bin::Mul, w, d),
            });
        }
        let acc = acc.ok_or("an interpolation")?;
        Ok(self.as_int(acc))
    }

    fn vertex_input(&mut self, id: usize, col: u8, k: u8) -> V {
        let e = &mut self.s.inputs[id];
        e.usage |= 1 << col;
        let int = e.comp != 9;
        let (ty, suffix) = if int {
            (self.s.t.i32, ".i32")
        } else {
            (self.s.t.f32, ".f32")
        };
        self.s.flags |= flags::BARYCENTRICS;
        let entry = self.s.entry;
        let args = [
            self.s.m.i32(id as u32),
            self.s.m.i32(0),
            self.s.m.i8(col),
            self.s.m.i8(k),
        ];
        let v = self.s.op(
            entry,
            &format!("attributeAtVertex{suffix}"),
            Attr::ReadNone,
            ty,
            137,
            &args,
        );
        if int {
            self.s.m.cast(entry, Cast::Bitcast, v, self.s.t.f32)
        } else {
            v
        }
    }

    fn low_half(&mut self, inst: &Inst, reg: u8, x: V) -> V {
        let c = self.cur;
        let old = match inst.read(Reg::V(reg)).map(|o| self.i32_of(o)) {
            Some(Ok(o)) => o,
            _ => self.s.m.i32(0),
        };
        let (high, low) = (self.s.m.i32(0xFFFF_0000), self.s.m.i32(0xFFFF));
        let old = self.s.m.bin(c, Bin::And, old, high);
        let x = self.s.m.bin(c, Bin::And, x, low);
        self.s.m.bin(c, Bin::Or, old, x)
    }

    fn image(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Image {
            data,
            addr,
            dmask,
            dim,
            unorm,
            a16,
            d16,
            tfe,
            lwe,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        if *tfe || *lwe {
            return Err("an image access with tfe or lwe");
        }
        let name = inst.name();
        let dmask = if *dmask == 0 { &1 } else { dmask };
        let site = (b, i);
        let guard = self.guard(b, i)?;
        let c = self.cur;
        let (kind, coords) = match dim {
            0 => (1, 1),
            1 => (2, 2),
            2 => (4, 3),
            3 if name.starts_with("image_sample")
                || name.starts_with("image_gather")
                || name == "image_get_resinfo" =>
            {
                (5, 3)
            }
            4 => (6, 2),
            5 if super::cube_array::here(name, inst.machine.offset) => (9, 3),
            5 => (7, 3),
            _ => return Err("an image dimension (cube loads or MSAA)"),
        };
        let mut regs = Vec::new();
        for a in addr {
            if let Operand::Vector { reg, dwords } = *a {
                regs.extend((0..dwords).map(|k| reg + k));
            }
        }
        let addr_u32 = |l: &mut Self, reg_idx: usize| -> Result<V, Why> {
            let r = *regs.get(reg_idx).ok_or("an image address")?;
            let v = inst.read(Reg::V(r)).ok_or("an image address")?;
            l.i32_of(v)
        };
        let addr_packed = |l: &mut Self, base_reg: usize, k: usize| -> Result<V, Why> {
            let x = addr_u32(l, base_reg + if *a16 { k / 2 } else { k })?;
            if !*a16 {
                return Ok(x);
            }
            let c = l.cur;
            let (sh, mask) = (l.s.m.i32(16 * (k as u32 % 2)), l.s.m.i32(0xFFFF));
            let x = l.s.m.bin(c, Bin::LShr, x, sh);
            Ok(l.s.m.bin(c, Bin::And, x, mask))
        };
        let addr_val = |l: &mut Self, k: usize| -> Result<V, Why> { addr_packed(l, 0, k) };
        let src = self
            .descriptors
            .get(&(site, false))
            .copied()
            .ok_or("an untracked image")?;
        let store = name.starts_with("image_store");
        let uav = store
            || self
                .used_kind(src)
                .is_some_and(|u| u.kind == ResourceType::Uav);
        let props = (kind | if uav { 0x1000 } else { 0 }, 0x409);
        if let Some(op) = name.strip_prefix("image_atomic_") {
            let code = match op {
                "add" | "sub" => 0,
                "and" => 1,
                "or" => 2,
                "xor" => 3,
                "smin" => 4,
                "smax" => 5,
                "umin" => 6,
                "umax" => 7,
                "swap" => 8,
                "cmpswap" => u32::MAX,
                _ => return Err(name),
            };
            let Fields::Image { cache, .. } = &inst.fields else {
                unreachable!()
            };
            if *d16 || *a16 {
                return Err("a 16-bit image atomic");
            }
            let compare = code == u32::MAX;
            let wide = match (compare, *dmask) {
                (false, 1) | (true, 3) => false,
                (false, 3) | (true, 15) => true,
                _ => return Err("an image atomic data mask"),
            };
            let iu = self.s.m.undef(self.s.t.i32);
            let mut cs = vec![iu; 3];
            for (k, slot) in cs.iter_mut().enumerate().take(coords) {
                *slot = addr_val(self, k)?;
            }
            let Operand::Vector { reg, .. } = *data else {
                return Err("image atomic data");
            };
            let width = if wide { 2 } else { 1 };
            let vals = self.vgprs(inst, data, if compare { 2 * width } else { width })?;
            let (ty, component) = if wide {
                self.s.flags |= flags::INT64 | flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64;
                (self.s.m.int(64), 0x107)
            } else {
                (self.s.t.i32, 0x105)
            };
            let original = if wide {
                self.join64(vals[0], vals[1])
            } else {
                vals[0]
            };
            let value = if op == "sub" {
                let zero = self.s.m.int_const(ty, 0);
                self.s.m.bin(c, Bin::Sub, zero, original)
            } else {
                original
            };
            let h = self.handle(site, src, false, (kind | 0x1000, component))?;
            let mut args = vec![h];
            let (intrinsic, opcode) = if compare {
                let comparand = if wide {
                    self.join64(vals[2], vals[3])
                } else {
                    vals[1]
                };
                args.extend(cs);
                args.extend([comparand, value]);
                let intrinsic = if wide {
                    "atomicCompareExchange.i64"
                } else {
                    "atomicCompareExchange.i32"
                };
                (intrinsic, 79)
            } else {
                args.push(self.s.m.i32(code));
                args.extend(cs);
                args.push(value);
                (
                    if wide {
                        "atomicBinOp.i64"
                    } else {
                        "atomicBinOp.i32"
                    },
                    78,
                )
            };
            let at = self.begin_guarded(guard);
            let r = self
                .s
                .op(self.cur, intrinsic, Attr::NoUnwind, ty, opcode, &args);
            if cache.glc {
                let old = self.end_guarded(at, &[(r, original)])[0];
                if wide {
                    let (lo, hi) = self.split64(old);
                    self.write(inst, Reg::V(reg), lo, None);
                    self.write(inst, Reg::V(reg + 1), hi, None);
                } else {
                    self.write(inst, Reg::V(reg), old, None);
                }
            } else {
                self.end_guarded(at, &[]);
            }
            return Ok(());
        }
        if store {
            if name != "image_store" {
                return Err("an image store to a mip level");
            }
            if *dmask != 0xF {
                return Err("an image store of some channels");
            }
            let iu = self.s.m.undef(self.s.t.i32);
            let mut cs = vec![iu; 3];
            for (k, slot) in cs.iter_mut().enumerate().take(coords) {
                *slot = addr_val(self, k)?;
            }
            let Operand::Vector { reg, .. } = *data else {
                return Err("image store data");
            };
            if int_image_store() && !*d16 && let Some(channels) = self.packed_word(inst, site, src, reg) {
                let xs = [
                    self.i32_of(channels[0])?,
                    self.i32_of(channels[1])?,
                    self.i32_of(channels[2])?,
                    self.i32_of(channels[3])?,
                ];
                let h = self.handle(site, src, false, (props.0, 0x405))?;
                let at = self.begin_guarded(guard);
                let mut args = vec![h];
                args.extend(cs);
                args.extend(xs);
                args.push(self.s.m.i8(0xF));
                let void = self.s.t.void;
                self.s.op(self.cur, "textureStore.i32", Attr::NoUnwind, void, 67, &args);
                self.end_guarded(at, &[]);
                return Ok(());
            }
            let mut vals = Vec::new();
            for k in 0..4u8 {
                let r = if *d16 { k / 2 } else { k };
                let v = inst.read(Reg::V(reg + r)).ok_or("image store data")?;
                vals.push(if *d16 {
                    let mut x = self.i32_of(v)?;
                    if k % 2 == 1 {
                        let k16 = self.s.m.i32(16);
                        x = self.s.m.bin(self.cur, Bin::LShr, x, k16);
                    }
                    let f32t = self.s.t.f32;
                    self.s
                        .op(self.cur, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[x])
                } else {
                    self.float_of(v)?
                });
            }
            let h = self.handle(site, src, false, props)?;
            let at = self.begin_guarded(guard);
            let mut args = vec![h];
            args.extend(cs);
            args.extend(vals);
            args.push(self.s.m.i8(0xF));
            let void = self.s.t.void;
            self.s.op(
                self.cur,
                "textureStore.f32",
                Attr::NoUnwind,
                void,
                67,
                &args,
            );
            self.end_guarded(at, &[]);
            return Ok(());
        }
        let has_cl = name.ends_with("_cl");
        let (op, sample) = match name {
            "image_sample" | "image_sample_o" | "image_sample_cl" => (60, true),
            "image_sample_lz" | "image_sample_l" | "image_sample_lz_o" => (62, true),
            "image_sample_b" | "image_sample_b_cl" => (61, true),
            "image_sample_c_lz" => (65, true),
            "image_sample_d" | "image_sample_d_cl" => (63, true),
            "image_get_lod" if self.s.pixel => (81, true),
            "image_sample_c" if self.s.pixel => (64, true),
            "image_sample_c_cl" if self.s.pixel => (64, true),
            "image_gather4" | "image_gather4_lz" | "image_gather4_lz_o" | "image_gather4_l" | "image_gather4_l_o" => (73, true),
            "image_load" | "image_load_mip" => (66, false),
            "image_get_resinfo" => (72, false),
            _ => return Err(name),
        };
        if op == 72 {
            let h = self.handle(site, src, false, props)?;
            let mip = if uav {
                self.s.m.undef(self.s.t.i32)
            } else {
                addr_val(self, 0)?
            };
            let i32t = self.s.t.i32;
            let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
            let d = self
                .s
                .op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, mip]);
            let one = self.s.m.i32(1);
            let present = match kind {
                1 => [true, false, false, true],
                2 | 5 | 6 => [true, true, false, true],
                _ => [true, true, true, true],
            };
            let Operand::Vector { reg, .. } = *data else {
                return Err("an image result");
            };
            for (k, ch) in (0..4u32).filter(|ch| dmask >> ch & 1 != 0).enumerate() {
                let x = if ch == 3 && uav || !present[ch as usize] {
                    one
                } else {
                    self.s.m.extract(c, d, ch)
                };
                self.write(inst, Reg::V(reg + k as u8), x, guard);
            }
            return Ok(());
        }
        if uav && op != 66 {
            return Err("sampling a UAV");
        }
        let int_load = !sample && !*d16 && self.image_load_read_as_int(inst);
        let load_props = if int_load {
            (kind | if uav { 0x1000 } else { 0 }, 0x405)
        } else {
            props
        };
        let h = self.handle(site, src, false, load_props)?;
        let fu = self.s.m.undef(self.s.t.f32);
        let iu = self.s.m.undef(self.s.t.i32);
        let mut gathered: Option<[V; 4]> = None;
        let mut valid_ray: Option<V> = None;
        let mut chosen = None;
        let rs = if sample {
            let ss = self
                .descriptors
                .get(&(site, true))
                .copied()
                .ok_or("an untracked sampler")?;
            let cmp = matches!(op, 64 | 65);
            if cmp && (*a16 || dmask.count_ones() != 1) {
                return Err("a comparison sample of 16-bit coordinates or several channels");
            }
            let sprops = (14 | if cmp { 0x8000 } else { 0 }, 0);
            let shs = match self.chosen_samplers(site, ss, sprops)? {
                Some((handles, edge)) => {
                    chosen = Some(edge);
                    handles
                }
                None => vec![self.handle(site, ss, true, sprops)?],
            };
            let sh = shs[0];
            let offset_word = name.ends_with("_o");
            let first = usize::from(offset_word)
                + usize::from(name.starts_with("image_sample_b"))
                + usize::from(cmp);
            let spatial = coords - usize::from(kind == 6 || kind == 7);
            let grads = if kind == 5 { 2 } else { spatial };
            let deriv_regs = if op == 63 {
                if *a16 {
                    grads.div_ceil(2)
                } else {
                    grads
                }
            } else {
                0
            };
            let coord_base = first + 2 * deriv_regs;
            let to_float = |l: &mut Self, x: V| {
                if *a16 {
                    let f = l.s.t.f32;
                    l.s.op(l.cur, "legacyF16ToF32", Attr::ReadNone, f, 131, &[x])
                } else {
                    l.as_float(x)
                }
            };
            if kind == 5 && (*unorm || op == 81) {
                return Err("a cube sample with texel coordinates or a level query");
            }
            let read_coords = if op == 81 { spatial } else { coords };
            let make_coords = |l: &mut Self, raw: &[V]| -> Vec<V> {
                let mut cs = vec![fu; 4];
                for (k, slot) in cs.iter_mut().enumerate().take(read_coords) {
                    let mut x = raw[if *a16 { k / 2 } else { k }];
                    if *a16 {
                        let c = l.cur;
                        let (sh, mask) = (l.s.m.i32(16 * (k as u32 % 2)), l.s.m.i32(0xFFFF));
                        let t = l.s.m.bin(c, Bin::LShr, x, sh);
                        x = l.s.m.bin(c, Bin::And, t, mask);
                    }
                    *slot = to_float(l, x);
                }
                if kind == 9 {
                    let (i32t, f32t) = (l.s.t.i32, l.s.t.f32);
                    let (face, slice) = super::cube_array::split(&mut l.s.m, l.cur, cs[2], i32t, f32t);
                    let dir = l.cube_direction(cs[0], cs[1], face);
                    cs[..3].copy_from_slice(&dir);
                    cs[3] = slice;
                }
                if kind == 5 {
                    let dir = l.cube_direction(cs[0], cs[1], cs[2]);
                    cs[..3].copy_from_slice(&dir);
                }
                if *unorm {
                    let i32t = l.s.t.i32;
                    let dims = l.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                    let z = l.s.m.i32(0);
                    let d = l.s.op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, z]);
                    for (k, slot) in cs.iter_mut().enumerate().take(spatial) {
                        let n = l.s.m.extract(c, d, k as u32);
                        let n = l.s.m.cast(c, Cast::UiToFp, n, l.s.t.f32);
                        *slot = l.s.m.bin(c, Bin::SDiv, *slot, n);
                    }
                }
                cs
            };
            let coord_regs = if *a16 {
                read_coords.div_ceil(2)
            } else {
                read_coords
            };
            let raw = (0..coord_regs)
                .map(|j| addr_u32(self, coord_base + j))
                .collect::<Result<Vec<_>, _>>()?;
            let mut cs = make_coords(self, &raw);
            if op == 81 && shs.len() > 1 {
                return Err("a level query with a sampler chosen by control flow");
            }
            if op == 81 {
                let Operand::Vector { reg, .. } = *data else {
                    return Err("an image result");
                };
                for slot in cs.iter_mut().skip(spatial) {
                    *slot = fu;
                }
                let f32t = self.s.t.f32;
                for (k, ch) in (0..2u32).filter(|ch| dmask >> ch & 1 != 0).enumerate() {
                    let clamped = self.s.m.bool(ch == 0);
                    let lod = self.s.op(
                        c,
                        "calculateLOD.f32",
                        Attr::ReadOnly,
                        f32t,
                        81,
                        &[h, sh, cs[0], cs[1], cs[2], clamped],
                    );
                    let x = self.as_int(lod);
                    self.write(inst, Reg::V(reg + k as u8), x, guard);
                }
                return Ok(());
            }
            let offsets = if kind == 5 {
                0
            } else {
                (coords - usize::from(kind == 6 || kind == 7)).min(3)
            };
            let offsets = if kind == 9 { 0 } else { offsets };
            let zero = self.s.m.i32(0);
            let mut os = vec![iu; 3];
            for o in os.iter_mut().take(offsets) {
                *o = zero;
            }
            if offset_word && offsets > 0 {
                let w = addr_u32(self, 0)?;
                let folded = self.s.m.int_value(w).and_then(|w| {
                    let w = w as u32;
                    let fields: Vec<i32> = (0..offsets)
                        .map(|k| {
                            let x = (w >> (8 * k) & 0x3F) as i32;
                            if x >= 32 { x - 64 } else { x }
                        })
                        .collect();
                    fields.iter().all(|&f| (-8..=7).contains(&f)).then_some(fields)
                });
                if let Some(fields) = folded {
                    for (o, f) in os.iter_mut().zip(fields) {
                        *o = self.s.m.i32(f as u32);
                    }
                } else {
                    for (k, at) in [(0, 26), (1, 18), (2, 10)].into_iter().take(offsets) {
                        let left = self.s.m.i32(at);
                        let t = self.s.m.bin(c, Bin::Shl, w, left);
                        let k26 = self.s.m.i32(26);
                        os[k] = self.s.m.bin(c, Bin::AShr, t, k26);
                    }
                }
            }
            if op == 62
                && super::by_hash::current_lowering().rounded_points
                && !*unorm
                && kind != 5
                && let Source::Constant(w) = ss
                && let [w0, w1, w2, w3, ..] = w[..]
                && point_rounds(w0, w2)
            {
                let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
                let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                let zero = self.s.m.i32(0);
                let sampler = super::StaticSampler::from_words([w0, w1, w2, w3]);
                let named_level = name == "image_sample_l";
                let mip = if sampler.max_lod == 0.0 && sampler.min_lod == 0.0
                    || !named_level && sampler.mip_lod_bias <= 0.0 && sampler.min_lod == 0.0
                {
                    zero
                } else {
                    let bias = self.s.m.f32(sampler.mip_lod_bias.to_bits());
                    let biased = if named_level {
                        let lod = addr_packed(self, coord_base, coords)?;
                        let lod = to_float(self, lod);
                        self.s.m.bin(c, Bin::Add, lod, bias)
                    } else {
                        bias
                    };
                    let hi = self.s.m.f32(sampler.max_lod.to_bits());
                    let lo = self.s.m.f32(sampler.min_lod.to_bits());
                    let lod = self.binary(36, biased, hi);
                    let lod = self.binary(35, lod, lo);
                    let half = self.s.m.f32(0.5f32.to_bits());
                    let lod = self.s.m.bin(c, Bin::Add, lod, half);
                    let mip = self.s.m.cast(c, Cast::FpToUi, lod, i32t);
                    let base = self.s.op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, zero]);
                    let levels = self.s.m.extract(c, base, 3);
                    let one = self.s.m.i32(1);
                    let last = self.s.m.bin(c, Bin::Sub, levels, one);
                    self.s.op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[mip, last])
                };
                let d = self.s.op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, mip]);
                let step = self.s.m.f32((1.0f32 / 512.0).to_bits());
                for (k, slot) in cs.iter_mut().enumerate().take(spatial) {
                    let n = self.s.m.extract(c, d, k as u32);
                    let n = self.s.m.cast(c, Cast::UiToFp, n, f32t);
                    let by = self.s.m.bin(c, Bin::SDiv, step, n);
                    *slot = self.s.m.bin(c, Bin::Add, *slot, by);
                }
            }
            let mut args = vec![h, sh];
            args.extend(&cs);
            let clamp = if has_cl {
                let x = addr_packed(self, coord_base, coords)?;
                to_float(self, x)
            } else {
                fu
            };
            let read_bias = |l: &mut Self| -> Result<V, Why> {
                let bias = addr_u32(l, usize::from(offset_word))?;
                Ok(if *a16 {
                    let low = l.s.m.i32(0xFFFF);
                    let bias = l.s.m.bin(c, Bin::And, bias, low);
                    to_float(l, bias)
                } else {
                    l.as_float(bias)
                })
            };
            let call: Option<(&'static str, u32)> = match op {
                60 | 61 if self.s.threads.is_some() && self.s.mesh.is_none() => {
                    self.cross_lane(false)?;
                    let bias = if op == 61 { Some(read_bias(self)?) } else { None };
                    let mut lanes: [Vec<V>; 3] = Default::default();
                    for (j, &x) in raw.iter().enumerate() {
                        let r = *regs.get(coord_base + j).ok_or("an image address")?;
                        let v = inst.read(Reg::V(r)).ok_or("an image address")?;
                        let q = self.quad_lanes(v, x);
                        for (l, x) in lanes.iter_mut().zip(q) {
                            l.push(x);
                        }
                    }
                    let [c0, c1, c2] = lanes.map(|raw| make_coords(self, &raw));
                    let scale = bias.map(|b| self.unary(21, b));
                    let mut g = vec![fu; 6];
                    for k in 0..if kind == 5 { 3 } else { spatial } {
                        let mut dx = self.s.m.bin(c, Bin::Sub, c1[k], c0[k]);
                        let mut dy = self.s.m.bin(c, Bin::Sub, c2[k], c0[k]);
                        if let Some(s) = scale {
                            dx = self.s.m.bin(c, Bin::Mul, dx, s);
                            dy = self.s.m.bin(c, Bin::Mul, dy, s);
                        }
                        g[k] = dx;
                        g[3 + k] = dy;
                    }
                    args.extend(&os);
                    args.extend(g);
                    args.push(clamp);
                    Some(("sampleGrad.f32", 63))
                }
                60 if !self.s.pixel => {
                    args.extend(&os);
                    args.push(self.s.m.f32(0));
                    Some(("sampleLevel.f32", 62))
                }
                60 => {
                    args.extend(&os);
                    let coord = regs.get(coord_base..coord_base + spatial).filter(|_| matches!(kind, 2 | 7) && !*a16 && !*unorm);
                    if let Some(g) = self.branch_gradients(inst, coord)? { args.extend(g); args.push(clamp); Some(("sampleGrad.f32", 63)) } else {
                    args.push(clamp);
                    Some(("sample.f32", 60))
                    }
                }
                61 => {
                    let bias = read_bias(self)?;
                    args.extend(&os);
                    if self.s.pixel {
                        args.extend([bias, clamp]);
                        Some(("sampleBias.f32", 61))
                    } else {
                        args.push(bias);
                        Some(("sampleLevel.f32", 62))
                    }
                }
                63 if kind == 5 => {
                    let mut len = [fu; 2];
                    for (axis, slot) in len.iter_mut().enumerate() {
                        let mut sum = self.s.m.f32(0);
                        for k in 0..2 {
                            let x = addr_packed(self, first + axis * deriv_regs, k)?;
                            let x = to_float(self, x);
                            let sq = self.s.m.bin(c, Bin::Mul, x, x);
                            sum = self.s.m.bin(c, Bin::Add, sum, sq);
                        }
                        *slot = self.unary(24, sum);
                    }
                    let longer = self.binary(35, len[0], len[1]);
                    let i32t = self.s.t.i32;
                    let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                    let z = self.s.m.i32(0);
                    let d = self
                        .s
                        .op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, z]);
                    let width = self.s.m.extract(c, d, 0);
                    let width = self.s.m.cast(c, Cast::UiToFp, width, self.s.t.f32);
                    let texels = self.s.m.bin(c, Bin::Mul, longer, width);
                    let lod = self.unary(23, texels);
                    let lod = if has_cl {
                        self.binary(35, lod, clamp)
                    } else {
                        lod
                    };
                    args.extend(&os);
                    args.push(lod);
                    Some(("sampleLevel.f32", 62))
                }
                63 => {
                    let mut g = vec![fu; 6];
                    for k in 0..spatial {
                        let x = addr_packed(self, first, k)?;
                        g[k] = to_float(self, x);
                        let y = addr_packed(self, first + deriv_regs, k)?;
                        g[3 + k] = to_float(self, y);
                    }
                    args.extend(&os);
                    args.extend(g);
                    args.push(clamp);
                    Some(("sampleGrad.f32", 63))
                }
                64 | 65 => {
                    let reference = addr_u32(self, first - 1)?;
                    let reference = self.as_float(reference);
                    args.extend(&os);
                    args.push(reference);
                    let name = if op == 64 {
                        args.push(clamp);
                        "sampleCmp.f32"
                    } else {
                        "sampleCmpLevelZero.f32"
                    };
                    Some((name, op))
                }
                62 => {
                    let lod = if name == "image_sample_l" {
                        let x = addr_packed(self, coord_base, coords)?;
                        to_float(self, x)
                    } else {
                        self.s.m.f32(0)
                    };
                    args.extend(&os);
                    args.push(lod);
                    Some(("sampleLevel.f32", 62))
                }
                _ => {
                    if name == "image_gather4" {
                        return Err("a gather with implicit level");
                    }
                    if dmask.count_ones() != 1 {
                        return Err("a gather of several channels");
                    }
                    if matches!(name, "image_gather4_l" | "image_gather4_l_o")
                        && coords == 2
                        && spatial == 2
                    {
                        let lod = addr_packed(self, coord_base, coords)?;
                        let lod = to_float(self, lod);
                        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
                        let zero = self.s.m.f32(0);
                        let lod = self.binary(35, lod, zero);
                        let lod = self.unary(26, lod);
                        let mip = self.s.m.cast(c, Cast::FpToUi, lod, i32t);
                        let dims = self.s.m.named_struct("dx.types.Dimensions", vec![i32t; 4]);
                        let d = self
                            .s
                            .op(c, "getDimensions", Attr::ReadOnly, dims, 72, &[h, mip]);
                        let half = self.s.m.f32(0.5f32.to_bits());
                        let one = self.s.m.f32(1.0f32.to_bits());
                        let (mut lo, mut hi) = ([iu; 2], [iu; 2]);
                        for k in 0..2 {
                            let n = self.s.m.extract(c, d, k as u32);
                            let n = self.s.m.cast(c, Cast::UiToFp, n, f32t);
                            let last = self.s.m.bin(c, Bin::Sub, n, one);
                            let t = self.s.m.bin(c, Bin::Mul, cs[k], n);
                            let t = self.s.m.bin(c, Bin::Sub, t, half);
                            let first = self.unary(27, t);
                            let by = self.s.m.cast(c, Cast::SiToFp, os[k], f32t);
                            let first = self.s.m.bin(c, Bin::Add, first, by);
                            let next = self.s.m.bin(c, Bin::Add, first, one);
                            for (slot, x) in [(&mut lo[k], first), (&mut hi[k], next)] {
                                let x = self.binary(35, x, zero);
                                let x = self.binary(36, x, last);
                                *slot = self.s.m.cast(c, Cast::FpToSi, x, i32t);
                            }
                        }
                        let ch = dmask.trailing_zeros();
                        let mut g = [fu; 4];
                        let texels = [(lo[0], hi[1]), (hi[0], hi[1]), (hi[0], lo[1]), (lo[0], lo[1])];
                        for (slot, (x, y)) in g.iter_mut().zip(texels) {
                            let r = self.s.op(
                                c,
                                "textureLoad.f32",
                                Attr::ReadOnly,
                                self.s.t.res_ret,
                                66,
                                &[h, mip, x, y, iu, iu, iu, iu],
                            );
                            *slot = self.s.m.extract(c, r, ch);
                        }
                        gathered = Some(g);
                        None
                    } else {
                        args.extend(&os[..2]);
                        args.push(self.s.m.i32(dmask.trailing_zeros()));
                        Some(("textureGather.f32", 73))
                    }
                }
            };
            match call {
                Some((op_name, opcode)) => {
                    let mut rs = Vec::new();
                    for &sh in &shs {
                        args[1] = sh;
                        rs.push(self.s.op(c, op_name, Attr::ReadOnly, self.s.t.res_ret, opcode, &args));
                    }
                    rs
                }
                None => Vec::new(),
            }
        } else {
            let mut cs = vec![iu; 3];
            for (k, slot) in cs.iter_mut().enumerate().take(coords) {
                *slot = addr_val(self, k)?;
            }
            let mip = if name == "image_load_mip" {
                addr_val(self, coords)?
            } else if uav {
                self.s.flags |= flags::TYPED_UAV_LOADS;
                iu
            } else {
                self.s.m.i32(0)
            };
            let mut args = vec![h, mip];
            args.extend(&cs);
            args.extend([iu, iu, iu]);
            if !int_load
                && super::by_hash::current_lowering().water_fallback
                && super::by_hash::water_fallback_load(super::by_hash::current_hash(), inst.machine.offset)
            {
                valid_ray = Some(self.water_ray_valid(src, &mut args)?);
            }
            if int_load {
                let i32t = self.s.t.i32;
                let ret = self.s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
                vec![self.s.op(c, "textureLoad.i32", Attr::ReadOnly, ret, 66, &args)]
            } else {
                vec![self.s.op(
                    c,
                    "textureLoad.f32",
                    Attr::ReadOnly,
                    self.s.t.res_ret,
                    66,
                    &args,
                )]
            }
        };
        let Operand::Vector { reg, .. } = *data else {
            return Err("an image result");
        };
        let channels: Vec<u32> = if op == 73 {
            vec![0, 1, 2, 3]
        } else {
            (0..4).filter(|ch| dmask >> ch & 1 != 0).collect()
        };
        let mut xs = Vec::new();
        for ch in channels {
            let x = match gathered {
                Some(g) => g[ch as usize],
                None => {
                    let (&last, rest) = rs.split_last().ok_or("an image access without a result")?;
                    let mut x = self.s.m.extract(c, last, ch);
                    if let Some(edge) = chosen {
                        for (k, &r) in rest.iter().enumerate().rev() {
                            let y = self.s.m.extract(c, r, ch);
                            let k = self.s.m.i32(k as u32);
                            let is = self.s.m.cmp(c, pred::EQ, edge, k);
                            x = self.s.m.select(c, is, y, x);
                        }
                    }
                    x
                }
            };
            let x = if let Some(valid) = valid_ray {
                let black = self.s.m.f32(0);
                self.s.m.select(c, valid, x, black)
            } else {
                x
            };
            xs.push(if *d16 {
                self.f16_bits(x, false)
            } else if int_load {
                x
            } else {
                self.as_int(x)
            });
        }
        if *d16 {
            let k16 = self.s.m.i32(16);
            xs = xs
                .chunks(2)
                .map(|p| match *p {
                    [lo, hi] => {
                        let hi = self.s.m.bin(c, Bin::Shl, hi, k16);
                        self.s.m.bin(c, Bin::Or, lo, hi)
                    }
                    _ => p[0],
                })
                .collect();
        }
        for (k, x) in xs.into_iter().enumerate() {
            self.write(inst, Reg::V(reg + k as u8), x, guard);
        }
        Ok(())
    }

    fn water_ray_valid(&mut self, radiance: &Source, args: &mut [V]) -> Result<V, Why> {
        let Source::Loaded { load, .. } = radiance else {
            return Err("water radiance descriptor");
        };
        if self.table_place(radiance) != Some((1, 13 * 8)) {
            return Err("water radiance table entry");
        }
        let Some(a) = self.scalar.get(load) else {
            return Err("water radiance load");
        };
        let param = a.param;
        let Val::I32(base) = self.user(param, 0) else {
            return Err("water reflection table");
        };
        let c = self.cur;
        let offset = self.s.m.i32(6 * 32);
        let address = self.s.m.bin(c, Bin::Add, base, offset);
        let index = self.heap_slot(RootType::Table, address, false);
        let handle = self.s.heap_handle(c, index, false, false, (2, 0x405));
        args[0] = handle;
        let ret = self.s.m.named_struct("dx.types.ResRet.i32", vec![self.s.t.i32; 5]);
        let result = self.s.op(c, "textureLoad.i32", Attr::ReadOnly, ret, 66, args);
        let id = self.s.m.extract(c, result, 0);
        let no_ray = self.s.m.i32(u32::MAX);
        Ok(self.s.m.cmp(c, pred::NE, id, no_ray))
    }

    fn image_load_read_as_int(&self, inst: &Inst) -> bool {
        let Fields::Image {
            data: Operand::Vector { reg, .. },
            dmask,
            d16,
            ..
        } = &inst.fields
        else {
            return false;
        };
        if *d16 || !matches!(inst.name(), "image_load" | "image_load_mip") {
            return false;
        }
        let count = dmask.count_ones() as u8;
        if count == 0 {
            return false;
        }
        let p = self.x.p;
        let r = &self.readers;
        let mut seen = HashSet::new();
        let mut work = Vec::new();
        for k in 0..count {
            if let Some(v) = inst.write(Reg::V(reg + k))
                && seen.insert(v)
            {
                work.push(v);
            }
        }
        if work.is_empty() {
            return false;
        }
        let mut saw_int = false;
        while let Some(val) = work.pop() {
            for &phi in r.phis.get(&val).into_iter().flatten() {
                if seen.insert(phi) {
                    work.push(phi);
                }
            }
            for &(b, i) in r.insts.get(&val).into_iter().flatten() {
                let u = &p.blocks[b].insts[i];
                let operands = crate::ir::operand_reads(p, u);
                let regs: Vec<Reg> = u
                    .reads
                    .iter()
                    .filter(|rd| rd.1 == val && operands.contains(&rd.0))
                    .map(|rd| rd.0)
                    .collect();
                if regs.is_empty() {
                    continue;
                }
                if is_type_neutral_passthrough(u, &regs) {
                    for &(wr, w) in &u.writes {
                        if matches!(wr, Reg::V(_) | Reg::S(_)) && seen.insert(w) {
                            work.push(w);
                        }
                    }
                    continue;
                }
                if is_int_only_consumer(u, &regs) {
                    saw_int = true;
                    continue;
                }
                return false;
            }
        }
        saw_int
    }

    fn cube_direction(&mut self, s: V, t: V, face: V) -> [V; 3] {
        let c = self.cur;
        let k = |l: &mut Self, v: f32| l.s.m.f32(v.to_bits());
        let (two, three) = (k(self, 2.0), k(self, 3.0));
        let u = self.s.m.bin(c, Bin::Mul, s, two);
        let u = self.s.m.bin(c, Bin::Sub, u, three);
        let v = self.s.m.bin(c, Bin::Mul, t, two);
        let v = self.s.m.bin(c, Bin::Sub, v, three);
        let z = self.s.m.f32(0x8000_0000);
        let (nu, nv) = (
            self.s.m.bin(c, Bin::Sub, z, u),
            self.s.m.bin(c, Bin::Sub, z, v),
        );
        let (one, mone) = (k(self, 1.0), k(self, -1.0));
        let f = self.s.m.cast(c, Cast::FpToUi, face, self.s.t.i32);
        let table = [
            [one, mone, u, u, u, nu],
            [nv, nv, one, mone, nv, nv],
            [nu, u, v, nv, one, mone],
        ];
        table.map(|row| {
            let mut r = row[0];
            for (n, &x) in row.iter().enumerate().skip(1) {
                let kn = self.s.m.i32(n as u32);
                let is = self.s.m.cmp(c, pred::EQ, f, kn);
                r = self.s.m.select(c, is, x, r);
            }
            r
        })
    }

    fn buffer_atomic(&mut self, op: u32, h: V, coords: [V; 3], vals: &[V]) -> V {
        let i32t = self.s.t.i32;
        if op == u32::MAX {
            let mut args = vec![h];
            args.extend(coords);
            args.extend([vals[1], vals[0]]);
            self.s.op(self.cur, "atomicCompareExchange.i32", Attr::NoUnwind, i32t, 79, &args)
        } else {
            let mut args = vec![h, self.s.m.i32(op)];
            args.extend(coords);
            args.push(vals[0]);
            self.s.op(self.cur, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &args)
        }
    }

    fn buffer(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Buffer {
            data,
            addr,
            soffset,
            offset,
            offen,
            idxen,
            format,
            lds,
            tfe,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        let name = inst.name();
        if name == "buffer_gl0_inv" || name == "buffer_gl1_inv" {
            return Ok(());
        }
        if *lds || *tfe {
            return Err("a buffer access to LDS or with tfe");
        }
        if format.is_some() && !name.starts_with("tbuffer_load_format_") {
            return Err(name);
        }
        let site = (b, i);
        let guard = self.guard(b, i)?;
        let c = self.cur;
        let store = name.starts_with("buffer_store_");
        let atomic = match name.strip_prefix("buffer_atomic_") {
            None => None,
            Some("add") => Some(0),
            Some("and") => Some(1),
            Some("or") => Some(2),
            Some("xor") => Some(3),
            Some("smin") => Some(4),
            Some("smax") => Some(5),
            Some("umin") => Some(6),
            Some("umax") => Some(7),
            Some("swap") => Some(8),
            Some("cmpswap") => Some(u32::MAX),
            Some(_) => return Err(name),
        };
        let narrow = match name {
            "buffer_load_ubyte" | "buffer_store_byte" => Some((8, false)),
            "buffer_load_sbyte" => Some((8, true)),
            "buffer_load_ushort" | "buffer_store_short" => Some((16, false)),
            "buffer_load_sshort" => Some((16, true)),
            _ => None,
        };
        let d16 = (name.starts_with("buffer_") || name.starts_with("tbuffer_")) && name.contains("_format_d16_");
        let plain = name.replace("_format_d16_", "_format_");
        let (typed, count) = match plain
            .strip_prefix("buffer_load_")
            .or(plain.strip_prefix("buffer_store_"))
            .or(plain.strip_prefix("tbuffer_load_"))
        {
            _ if atomic.is_some() || narrow.is_some() => (false, 1),
            Some("dword") => (false, 1),
            Some("dwordx2") => (false, 2),
            Some("dwordx3") => (false, 3),
            Some("dwordx4") => (false, 4),
            Some("format_x") => (true, 1),
            Some("format_xy") => (true, 2),
            Some("format_xyz") => (true, 3),
            Some("format_xyzw") => (true, 4),
            _ => return Err(name),
        };
        let Operand::Vector { reg: areg, .. } = *addr else {
            return Err("a buffer address");
        };
        let vaddr = |l: &mut Self, k: u8| -> Result<V, Why> {
            let v = inst.read(Reg::V(areg + k)).ok_or("a buffer address")?;
            l.i32_of(v)
        };
        let index = if *idxen { Some(vaddr(self, 0)?) } else { None };
        let mut off = self.s.m.i32(u32::from(*offset));
        if *offen {
            let o = vaddr(self, u8::from(*idxen))?;
            off = self.s.m.bin(c, Bin::Add, off, o);
        }
        if !matches!(
            soffset,
            Operand::Scalar { code: NULL, .. } | Operand::Const(128)
        ) {
            let so = self.operand(inst, soffset)?;
            off = self.s.m.bin(c, Bin::Add, off, so);
        }
        let src = self
            .descriptors
            .get(&(site, false))
            .copied()
            .ok_or("an untracked buffer")?;
        let used = self.used_kind(src);
        let scalar_uint = typed && !d16 && used.is_some_and(|u| {
            u.kind == ResourceType::Uav
                && super::by_hash::current_lowering().uint_buffer == Some((u.user_data, u.table_offset_dwords))
                && self.table_place(src).is_some_and(|(_, dword)| dword == u.table_offset_dwords)
        });
        let half = if typed { self.half_place(src, inst) } else { None };
        let halves = half.is_some();
        let (base, extra) = self.built_offset(src)?;
        if base != 0 {
            let b = self.s.m.i32(base);
            off = self.s.m.bin(c, Bin::Add, off, b);
        }
        if let Some(x) = extra {
            off = self.s.m.bin(c, Bin::Add, off, x);
        }
        let mut index = index;
        let heap_stride = self.slot_stride(src)?;
        if let Some(stride) = heap_stride
            && let Some(element) = index
            && !typed
            && used.is_none()
        {
            let at = self.s.m.bin(c, Bin::Mul, element, stride);
            off = self.s.m.bin(c, Bin::Add, at, off);
            index = None;
        }
        if let (Some(element), Some(u)) = (index, used)
            && !typed
            && u.kind != ResourceType::Cbv
            && u.stride >= 4
            && u.stride.is_multiple_of(4)
        {
            let k = self.s.m.i32(u.stride);
            let at = self.s.m.bin(c, Bin::Mul, element, k);
            off = self.s.m.bin(c, Bin::Add, at, off);
            index = None;
        }
        if used.is_some_and(|u| u.kind == ResourceType::Cbv) && !typed {
            let byte = match index {
                Some(i) => {
                    let sixteen = self.s.m.i32(16);
                    let rows = self.s.m.bin(c, Bin::Mul, i, sixteen);
                    self.s.m.bin(c, Bin::Add, rows, off)
                }
                None => off,
            };
            let Some(Operand::Vector { reg, .. }) = *data else {
                return Err("a buffer result");
            };
            let placed = self.table_constants(src)?;
            if placed.is_some() {
                self.note_constants(src, None);
            }
            let h = match placed {
                Some((h, _)) => h,
                None => self.handle(site, src, false, (13, 0x1_0000))?,
            };
            for k in 0..count {
                let four = self.s.m.i32(4 * k);
                let a = self.s.m.bin(c, Bin::Add, byte, four);
                let x = match placed {
                    Some((_, at)) => self.constants_dword(h, at, a),
                    None => self.cbuffer_dword(h, a),
                };
                self.write(inst, Reg::V(reg + k as u8), x, guard);
            }
            return Ok(());
        }
        let uav = store || atomic.is_some() || used.is_some_and(|u| u.kind == ResourceType::Uav);
        let u = if uav { 0x1000 } else { 0 };
        let iu = self.s.m.undef(self.s.t.i32);
        if !typed
            && let Some(element) = index
            && used.is_some_and(|u| u.stride == 1)
        {
            off = self.s.m.bin(c, Bin::Add, element, off);
            index = None;
        }
        if (!typed || format.is_some())
            && index.is_none()
            && let Some(shift) = self.view_shift(src)?
        {
            off = self.shifted(off, shift);
        }
        if let Some((bits, signed)) = narrow {
            let byte = match index {
                None => off,
                Some(_) => return Err("a byte or 16-bit buffer access by index"),
            };
            let h = self.handle(site, src, false, (11 | u, 0))?;
            let k3 = self.s.m.i32(3);
            let within = self.s.m.bin(c, Bin::And, byte, k3);
            let aligned = self.s.m.bin(c, Bin::Sub, byte, within);
            let shift = self.s.m.bin(c, Bin::Shl, within, k3);
            let four = self.s.m.i32(4);
            let next = self.s.m.bin(c, Bin::Add, aligned, four);
            let ones = self.s.m.i32(if bits == 8 { 0xff } else { 0xffff });
            let zero = self.s.m.i32(0);
            let k8 = self.s.m.i32(8);
            let straddles = self.s.m.cmp(c, pred::EQ, within, k3);
            if !store {
                let mask = self.s.m.i8(1);
                let align = self.s.m.i32(4);
                let dword = |l: &mut Self, at: V| {
                    let r = l.s.op(
                        c,
                        "rawBufferLoad.f32",
                        Attr::ReadOnly,
                        l.s.t.res_ret,
                        139,
                        &[h, at, iu, mask, align],
                    );
                    let f = l.s.m.extract(c, r, 0);
                    l.as_int(f)
                };
                let low = dword(self, aligned);
                let mut x = self.s.m.bin(c, Bin::LShr, low, shift);
                if bits == 16 {
                    let high = dword(self, next);
                    let high = self.s.m.bin(c, Bin::Shl, high, k8);
                    let high = self.s.m.select(c, straddles, high, zero);
                    x = self.s.m.bin(c, Bin::Or, x, high);
                }
                x = self.s.m.bin(c, Bin::And, x, ones);
                if signed {
                    let up = self.s.m.i32(32 - bits);
                    x = self.s.m.bin(c, Bin::Shl, x, up);
                    x = self.s.m.bin(c, Bin::AShr, x, up);
                }
                let Some(Operand::Vector { reg, .. }) = *data else {
                    return Err("a buffer result");
                };
                self.write(inst, Reg::V(reg), x, guard);
                return Ok(());
            }
            let d = data.as_ref().ok_or("buffer store data")?;
            let v = self.vgprs(inst, d, 1)?[0];
            let v = self.s.m.bin(c, Bin::And, v, ones);
            let all = self.s.m.i32(u32::MAX);
            let clear = self.s.m.bin(c, Bin::Shl, ones, shift);
            let keep = self.s.m.bin(c, Bin::Xor, clear, all);
            let set = self.s.m.bin(c, Bin::Shl, v, shift);
            let keep_next = self.s.m.i32(0xffff_ff00);
            let set_next = self.s.m.bin(c, Bin::LShr, v, k8);
            let (and, or) = (self.s.m.i32(1), self.s.m.i32(2));
            let i32t = self.s.t.i32;
            let at = self.begin_guarded(guard);
            for (op, x) in [(and, keep), (or, set)] {
                let args = [h, op, aligned, iu, iu, x];
                self.s
                    .op(self.cur, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &args);
            }
            if bits == 16 {
                let second = self.begin_guarded(Some(straddles));
                for (op, x) in [(and, keep_next), (or, set_next)] {
                    let args = [h, op, next, iu, iu, x];
                    self.s
                        .op(self.cur, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &args);
                }
                self.end_guarded(second, &[]);
            }
            self.end_guarded(at, &[]);
            return Ok(());
        }
        if let Some(op) = atomic {
            let d = data.as_ref().ok_or("buffer atomic data")?;
            let vals = self.vgprs(inst, d, if op == u32::MAX { 2 } else { 1 })?;
            let (h, coords) = match index {
                Some(_) => return Err("a structured buffer of unknown stride"),
                None => (self.handle(site, src, false, (11 | u, 0))?, [off, iu, iu]),
            };
            let Operand::Vector { reg, .. } = *d else {
                return Err("buffer atomic data");
            };
            let returns = matches!(inst.fields, Fields::Buffer { cache, .. } if cache.glc);
            let old = match inst.read(Reg::V(reg)) {
                Some(v) if returns => self.i32_of(v)?,
                _ => self.s.m.i32(0),
            };
            let typed_view = match (heap_stride, self.integer_view(src)?) {
                (Some(stride), Some((int, signed))) => {
                    let four = self.s.m.i32(4);
                    let by_four = self.s.m.cmp(c, pred::EQ, stride, four);
                    let typed = self.s.m.bin(c, Bin::And, int, by_four);
                    let two = self.s.m.i32(2);
                    Some((typed, signed, self.s.m.bin(c, Bin::LShr, off, two)))
                }
                _ => None,
            };
            let at = self.begin_guarded(guard);
            let r = match typed_view {
                None => self.buffer_atomic(op, h, coords, &vals),
                Some((typed, signed, element)) => {
                    let [on_typed, on_uint, on_sint, on_raw, join] = [(); 5].map(|()| self.s.m.new_block());
                    self.s.m.terminate(self.cur, Term::CondBr(typed, on_typed, on_raw));
                    self.s.m.terminate(on_typed, Term::CondBr(signed, on_sint, on_uint));
                    let mut ends = Vec::new();
                    for (block, component) in [(on_uint, 0x105), (on_sint, 0x104)] {
                        self.cur = block;
                        let th = self.handle(site, src, false, (10 | 0x1000, component))?;
                        let r = self.buffer_atomic(op, th, [element, iu, iu], &vals);
                        ends.push((r, self.cur));
                        self.s.m.terminate(self.cur, Term::Br(join));
                    }
                    self.cur = on_raw;
                    let r = self.buffer_atomic(op, h, coords, &vals);
                    ends.push((r, self.cur));
                    self.s.m.terminate(self.cur, Term::Br(join));
                    self.cur = join;
                    let i32t = self.s.t.i32;
                    let phi = self.s.m.phi(join, i32t);
                    self.s.m.set_phi(phi, ends);
                    phi
                }
            };
            let r = self.end_guarded(at, &[(r, old)])[0];
            if returns {
                self.write(inst, Reg::V(reg), r, None);
            }
            return Ok(());
        }
        if store {
            let regs = if d16 { count.div_ceil(2) } else { count };
            let mut vals =
                self.vgprs(inst, data.as_ref().ok_or("buffer store data")?, regs as u8)?;
            if d16 {
                let integer = if typed && !halves { self.integer_view(src)? } else { None };
                let mut wide = Vec::new();
                for k in 0..count {
                    let mut x = vals[(k / 2) as usize];
                    if k % 2 == 1 {
                        let k16 = self.s.m.i32(16);
                        x = self.s.m.bin(c, Bin::LShr, x, k16);
                    }
                    if halves {
                        let low = self.s.m.i32(0xffff);
                        wide.push(self.s.m.bin(c, Bin::And, x, low));
                        continue;
                    }
                    let f32t = self.s.t.f32;
                    let f = self
                        .s
                        .op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[x]);
                    let mut w = self.as_int(f);
                    if let Some((int, signed)) = integer {
                        let (k16, low) = (self.s.m.i32(16), self.s.m.i32(0xFFFF));
                        let zero_ext = self.s.m.bin(c, Bin::And, x, low);
                        let up = self.s.m.bin(c, Bin::Shl, x, k16);
                        let sign_ext = self.s.m.bin(c, Bin::AShr, up, k16);
                        let n = self.s.m.select(c, signed, sign_ext, zero_ext);
                        w = self.s.m.select(c, int, n, w);
                    }
                    wide.push(w);
                }
                vals = wide;
            }
            let mut args = Vec::new();
            let (op, name) = if typed {
                if count != 4 || *offen || *offset != 0 {
                    return Err("a typed buffer store of some channels or at an offset");
                }
                if scalar_uint {
                    args.push(self.handle(site, src, false, (10 | u, 0x105))?);
                    args.extend([index.unwrap_or(self.s.m.i32(0)), iu]);
                    args.extend(vals);
                    (69, "bufferStore.i32")
                } else if let Some(place) = half {
                    self.half_views.insert(place);
                    self.half_accesses += 1;
                    args.push(self.handle(site, src, false, (10 | u, 0x405))?);
                    args.extend([index.unwrap_or(self.s.m.i32(0)), iu]);
                    args.extend(vals);
                    (69, "bufferStore.i32")
                } else {
                    args.push(self.handle(site, src, false, (10 | u, 0x409))?);
                    args.extend([index.unwrap_or(self.s.m.i32(0)), iu]);
                    for x in vals {
                        args.push(self.as_float(x));
                    }
                    (69, "bufferStore.f32")
                }
            } else {
                match index {
                    Some(_) => return Err("a structured buffer of unknown stride"),
                    None => {
                        args.push(self.handle(site, src, false, (11 | u, 0))?);
                        args.extend([off, iu]);
                    }
                }
                args.extend(&vals);
                args.resize(3 + 4, iu);
                (140, "rawBufferStore.i32")
            };
            args.push(self.s.m.i8(if typed { 0xF } else { (1u8 << count) - 1 }));
            if !typed {
                args.push(self.s.m.i32(4));
            }
            let at = self.begin_guarded(guard);
            let void = self.s.t.void;
            self.s.op(self.cur, name, Attr::NoUnwind, void, op, &args);
            self.end_guarded(at, &[]);
            return Ok(());
        }
        if let Some(f) = *format {
            if index.is_some() {
                return Err("a typed-format load by index");
            }
            let h = self.handle(site, src, false, (11 | u, 0))?;
            let Some(Operand::Vector { reg, .. }) = *data else {
                return Err("a buffer result");
            };
            let vals = self.format_load(h, off, f, count)?;
            if d16 {
                let (_, numeric) = buffer_format(f).ok_or("a buffer format")?;
                let is_int = matches!(numeric, Numeric::Uint | Numeric::Sint);
                let k16 = self.s.m.i32(16);
                let low_mask = self.s.m.i32(0xffff);
                for k in 0..count.div_ceil(2) {
                    let mut x = None;
                    for ch in (2 * k..(2 * k + 2).min(count)).rev() {
                        let val = vals[ch as usize];
                        let half = if is_int {
                            self.s.m.bin(c, Bin::And, val, low_mask)
                        } else {
                            let fv = self.as_float(val);
                            self.f16_bits(fv, false)
                        };
                        x = Some(match x {
                            Some(hi) => {
                                let hi = self.s.m.bin(c, Bin::Shl, hi, k16);
                                self.s.m.bin(c, Bin::Or, half, hi)
                            }
                            None => half,
                        });
                    }
                    self.write(inst, Reg::V(reg + k as u8), x.expect("a channel"), guard);
                }
            } else {
                for (k, x) in vals.into_iter().enumerate() {
                    self.write(inst, Reg::V(reg + k as u8), x, guard);
                }
            }
            return Ok(());
        }
        let r = if typed {
            if *offen || matches!(off, V::Inst(_)) || *offset != 0 {
                return Err("a typed buffer load at an offset");
            }
            if uav {
                self.s.flags |= flags::TYPED_UAV_LOADS;
            }
            let index = index.unwrap_or(self.s.m.i32(0));
            if scalar_uint || halves {
                if let Some(place) = half {
                    self.half_views.insert(place);
                    self.half_accesses += 1;
                }
                let kind = if scalar_uint { 0x105 } else { 0x405 };
                let h = self.handle(site, src, false, (10 | u, kind))?;
                let i32t = self.s.t.i32;
                let ret = self.s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
                self.s.op(c, "bufferLoad.i32", Attr::ReadOnly, ret, 68, &[h, index, iu])
            } else {
                let h = self.handle(site, src, false, (10 | u, 0x409))?;
                self.s.op(
                    c,
                    "bufferLoad.f32",
                    Attr::ReadOnly,
                    self.s.t.res_ret,
                    68,
                    &[h, index, iu],
                )
            }
        } else {
            let mask = self.s.m.i8((1u8 << count) - 1);
            let align = self.s.m.i32(4);
            match index {
                Some(_) => return Err("a structured buffer of unknown stride"),
                None => {
                    let h = self.handle(site, src, false, (11 | u, 0))?;
                    self.s.op(
                        c,
                        "rawBufferLoad.f32",
                        Attr::ReadOnly,
                        self.s.t.res_ret,
                        139,
                        &[h, off, iu, mask, align],
                    )
                }
            }
        };
        let Some(Operand::Vector { reg, .. }) = *data else {
            return Err("a buffer result");
        };
        if d16 {
            let integer = if typed && !halves { self.integer_view(src)? } else { None };
            let k16 = self.s.m.i32(16);
            for k in 0..count.div_ceil(2) {
                let mut x = None;
                for ch in (2 * k..(2 * k + 2).min(count)).rev() {
                    let f = self.s.m.extract(c, r, ch);
                    let h = if halves {
                        let low = self.s.m.i32(0xffff);
                        self.s.m.bin(c, Bin::And, f, low)
                    } else {
                        let h = self.f16_bits(f, false);
                        match integer {
                            Some((int, _)) => {
                                let bits = self.as_int(f);
                                let low = self.s.m.i32(0xffff);
                                let low = self.s.m.bin(c, Bin::And, bits, low);
                                self.s.m.select(c, int, low, h)
                            }
                            None => h,
                        }
                    };
                    x = Some(match x {
                        Some(hi) => {
                            let hi = self.s.m.bin(c, Bin::Shl, hi, k16);
                            self.s.m.bin(c, Bin::Or, h, hi)
                        }
                        None => h,
                    });
                }
                self.write(inst, Reg::V(reg + k as u8), x.expect("a channel"), guard);
            }
            return Ok(());
        }
        for k in 0..count {
            let x = self.s.m.extract(c, r, k);
            let x = if scalar_uint || halves { x } else { self.as_int(x) };
            self.write(inst, Reg::V(reg + k as u8), x, guard);
        }
        Ok(())
    }

    fn export(&mut self, b: usize, i: usize) -> Result<(), Why> {
        let e = *self
            .exports
            .get(&(b, i))
            .ok_or("an export I/O raising did not see")?;
        if e.compressed {
            return Err("a compressed export");
        }
        let guard = self.guard(b, i)?;
        let mesh = self.s.mesh.is_some();
        let c = self.cur;
        if let Some(g) = guard
            && !mesh
        {
            let before_done = || {
                (i + 1..self.x.p.blocks[b].insts.len()).any(|k| {
                    self.exports.get(&(b, k)).is_some_and(|d| d.done)
                        && self.x.st.guards[b][k] == self.x.st.guards[b][i]
                })
            };
            if !(self.s.pixel && (e.done || before_done())) {
                return Err("a conditional export");
            }
            let t = self.s.m.bool(true);
            let kill = self.s.m.bin(c, Bin::Xor, g, t);
            self.s
                .op(c, "discard", Attr::NoUnwind, self.s.t.void, 82, &[kill]);
        }
        if mesh && e.target == Target::Primitive {
            return self.emit_indices(e, guard);
        }
        let param_row = |usage: Usage, row: u8| match usage {
            Usage::Other(0) if mesh => self.unnamed_row(),
            _ => Some(row),
        };
        let mut stores = Vec::new();
        let primitive = matches!(e.target, Target::PrimitiveParam { .. });
        let outputs = if primitive {
            &self.s.prims
        } else {
            &self.s.outputs
        };
        let by_kind = |kind: u8| outputs.iter().position(|o| o.kind == kind);
        let halves = match e.target {
            Target::Param { usage, row } => {
                param_row(usage, row).and_then(|r| self.half_outputs.get(&r).map(|&h| (r, h)))
            }
            _ => None,
        };
        if let Some((row, (pack2, _))) = halves {
            let packs: Vec<(u8, Option<u8>)> = self
                .half_outputs
                .iter()
                .filter(|(_, h)| h.0)
                .map(|(&r, h)| (r, h.1))
                .collect();
            for ch in 0..4u8 {
                let Some(value) = e.values[usize::from(ch)] else {
                    continue;
                };
                for high in [false, true] {
                    let h = 2 * ch + u8::from(high);
                    let src = if pack2 {
                        packed_half(outputs, &packs, row, h)
                    } else {
                        (!high).then_some((row, ch))
                    };
                    let found = src.and_then(|(r, c)| {
                        outputs.iter().position(|o| {
                            o.row == Some(u32::from(r)) && c >= o.col && c < o.col + o.cols
                        })
                    });
                    if let Some(id) = found {
                        let col = src.expect("found").1 - outputs[id].col;
                        stores.push((id, col, value, Some(high)));
                    }
                }
            }
        }
        for ch in 0..4u8 {
            let Some(value) = e.values[usize::from(ch)] else {
                continue;
            };
            if halves.is_some() {
                break;
            }
            let found = match e.target {
                Target::Color(n) => self.color_outputs.get(usize::from(n))
                    .and_then(|&id| id.map(|id| (id, ch))),
                Target::Position(0) => by_kind(3).map(|id| (id, ch)),
                Target::Depth => match ch {
                    0 => by_kind(17)
                        .or(by_kind(18))
                        .or(by_kind(19))
                        .map(|id| (id, 0)),
                    1 => by_kind(20).map(|id| (id, 0)),
                    2 => by_kind(14).map(|id| (id, 0)),
                    _ => None,
                },
                Target::Param { usage, row } | Target::PrimitiveParam { usage, row } => {
                    let row = param_row(usage, row);
                    outputs
                        .iter()
                        .position(|o| {
                            row.is_some_and(|r| o.row == Some(u32::from(r)))
                                && ch >= o.col
                                && ch < o.col + o.cols
                        })
                        .map(|id| (id, ch - outputs[id].col))
                }
                Target::Null | Target::Unread => None,
                Target::Position(n @ 1..=2) => {
                    if outputs.iter().any(|o| matches!(o.kind, 4 | 5)) {
                        return Err("render-target or viewport index exports");
                    }
                    let mut dists: Vec<usize> = (0..outputs.len())
                        .filter(|&i| matches!(outputs[i].kind, 6 | 7))
                        .collect();
                    dists.sort_by_key(|&i| (outputs[i].kind, outputs[i].index));
                    let flat: Vec<(usize, u8)> = dists
                        .iter()
                        .flat_map(|&i| (0..outputs[i].cols).map(move |c| (i, c)))
                        .collect();
                    let k = usize::from(n - 1) * 4 + usize::from(ch);
                    flat.get(k).copied()
                }
                Target::Position(_) => return Err("clip, cull or point-size exports"),
                Target::Primitive => return Err("a primitive export"),
            };
            if let Some((id, col)) = found {
                stores.push((id, col, value, None));
            }
        }
        fn elements<'l>(l: &'l mut Lower, primitive: bool) -> &'l mut Vec<SigElement> {
            if primitive {
                &mut l.s.prims
            } else {
                &mut l.s.outputs
            }
        }
        if stores
            .iter()
            .any(|s| s.3.is_none() && elements(self, primitive)[s.0].half)
        {
            return Err("a 16-bit output the stage data does not mark");
        }
        let at = if mesh {
            let flat = self.mesh_thread();
            let limit = if let Some(m) = self.s.mesh {
                if primitive {
                    m.max_primitives
                } else {
                    m.max_vertices
                }
            } else {
                0
            };
            let threads = self.s.threads.map(|t| t[0]).unwrap_or(u32::MAX);
            let mesh_guard = if limit > 0 && threads > limit {
                let lim = self.s.m.i32(limit);
                let in_bounds = self.s.m.cmp(self.cur, pred::IULT, flat, lim);
                match guard {
                    Some(g) => Some(self.s.m.bin(self.cur, Bin::And, g, in_bounds)),
                    None => Some(in_bounds),
                }
            } else {
                guard
            };
            let mesh_guard = self.mesh_count_guard(flat, primitive, mesh_guard);
            self.begin_guarded(mesh_guard)
        } else {
            None
        };
        let (name, opcode) = match (mesh, primitive) {
            (false, _) => ("storeOutput", 5),
            (true, false) => ("storeVertexOutput", 171),
            (true, true) => ("storePrimitiveOutput", 172),
        };
        for (id, col, value, half) in stores {
            let mut x = self.i32_of(value)?;
            if let Some(high) = half {
                let c = self.cur;
                if high {
                    let k16 = self.s.m.i32(16);
                    x = self.s.m.bin(c, Bin::LShr, x, k16);
                }
                let f32t = self.s.t.f32;
                let f = self
                    .s
                    .op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[x]);
                x = self.as_int(f);
            }
            let el = &mut elements(self, primitive)[id];
            el.usage |= 1 << col;
            let (suffix, x) = match el.comp {
                9 if half.is_some() => (".f32", self.as_float(x)),
                9 => {
                    let f = match self.floats.get(&value) {
                        Some(&f) => f,
                        None => self.as_float(x),
                    };
                    (".f32", f)
                }
                _ => (".i32", x),
            };
            let mut args = vec![
                self.s.m.i32(id as u32),
                self.s.m.i32(0),
                self.s.m.i8(col),
                x,
            ];
            if mesh {
                args.push(self.mesh_thread());
            }
            let void = self.s.t.void;
            self.s.op(
                self.cur,
                &format!("{name}{suffix}"),
                Attr::NoUnwind,
                void,
                opcode,
                &args,
            );
        }
        self.end_guarded(at, &[]);
        Ok(())
    }

    fn emit_indices(&mut self, e: &Export, guard: Option<V>) -> Result<(), Why> {
        let v = e.values[0].ok_or("a primitive export without its indices")?;
        let x = self.i32_of(v)?;
        let flat = self.mesh_thread();
        let guard = if let Some(mesh) = self.s.mesh {
            let threads = self.s.threads.map(|t| t[0]).unwrap_or(u32::MAX);
            if threads > mesh.max_primitives {
                let p = self.s.m.i32(mesh.max_primitives);
                let in_bounds = self.s.m.cmp(self.cur, pred::IULT, flat, p);
                match guard {
                    Some(g) => Some(self.s.m.bin(self.cur, Bin::And, g, in_bounds)),
                    None => Some(in_bounds),
                }
            } else {
                guard
            }
        } else {
            guard
        };
        let guard = self.mesh_count_guard(flat, true, guard);
        let at = self.begin_guarded(guard);
        let c = self.cur;
        let z = self.s.m.i32(0);
        let mut culled = self.s.m.cmp(c, pred::SLT, x, z);
        let written = self.s.mesh.map(|m| {
            m.max_vertices
                .min(self.s.threads.map_or(u32::MAX, |t| t[0]))
        });
        let mut indices = [z; 3];
        for (k, slot) in indices.iter_mut().enumerate() {
            let (shift, mask) = (self.s.m.i32(10 * k as u32), self.s.m.i32(super::corner_index_mask()));
            let i = self.s.m.bin(c, Bin::LShr, x, shift);
            let i = self.s.m.bin(c, Bin::And, i, mask);
            if let Some(n) = written {
                let n = self.s.m.i32(n);
                let past = self.s.m.cmp(c, pred::IUGE, i, n);
                culled = self.s.m.bin(c, Bin::Or, culled, past);
            }
            *slot = i;
        }
        let culled = self.mesh_count_cull(culled, indices);
        let mut args = vec![flat];
        for i in indices {
            args.push(self.s.m.select(c, culled, z, i));
        }
        let void = self.s.t.void;
        self.s
            .op(c, "emitIndices", Attr::NoUnwind, void, 169, &args);
        self.end_guarded(at, &[]);
        Ok(())
    }

    fn unnamed_row(&self) -> Option<u8> {
        let StageIo::Ms(ms) = &self.x.native.io else {
            return None;
        };
        let named = |r: u32| {
            ms.outputs
                .iter()
                .any(|o| o.param & 0x80 == 0 && o.usage != Usage::Other(0) && u32::from(o.row) == r)
        };
        let free: std::collections::BTreeSet<u32> = self
            .s
            .outputs
            .iter()
            .filter(|o| o.kind == 0)
            .filter_map(|o| o.row)
            .filter(|&r| !named(r))
            .collect();
        match free.into_iter().collect::<Vec<_>>()[..] {
            [r] => u8::try_from(r).ok(),
            _ => None,
        }
    }

    fn exit(&mut self, b: usize) -> Result<(), Stop> {
        let offset = self.x.p.blocks[b]
            .insts
            .last()
            .map_or(self.x.p.blocks[b].offset, |i| i.machine.offset);
        let term = match self.x.st.exits[b] {
            LaneExit::Jump(t) if self.latch_next.contains_key(&b) => {
                let next = self.latch_next[&b];
                let c = self.cur;
                self.counters.get_mut(&t).expect("header").1.push((next, c));
                Term::Br(self.block[t].expect("reachable"))
            }
            LaneExit::Jump(t) if self.counters.contains_key(&t) && self.rpo[t] <= self.rpo[b] => {
                let ok = self.count_iteration(t, pred::IULT);
                let abort = self.abort_block();
                Term::CondBr(ok, self.block[t].expect("reachable"), abort)
            }
            LaneExit::Jump(t) => {
                self.enter_loop(b, t, self.cur);
                Term::Br(self.block[t].expect("reachable"))
            }
            LaneExit::Branch {
                when,
                taken,
                not_taken,
            } => {
                let (cond, taken, not_taken) = match self.x.st.bools.node(when) {
                    _ if self.x.st.wide.contains(&b) => {
                        let c = self.wave_wide(b, when).map_err(|w| unsupported(offset, w))?;
                        (c, taken, not_taken)
                    }
                    Some((atom, Bool::TRUE, Bool::FALSE)) => {
                        let a = self
                            .atom(atom, self.cur)
                            .map_err(|w| unsupported(offset, w))?;
                        (a, not_taken, taken)
                    }
                    _ => {
                        let c = self
                            .boolean(when, self.cur)
                            .map_err(|w| unsupported(offset, w))?;
                        (c, taken, not_taken)
                    }
                };
                let way = self.ways.get(b).copied().flatten();
                let site = way.and_then(|w| {
                    (0..self.left.len())
                        .filter(|&k| self.left[k].region[b] && self.left[k].region[w.header])
                        .filter(|&k| self.rpo[self.left[k].block] != usize::MAX)
                        .max_by_key(|&k| self.rpo[self.left[k].block])
                });
                let g = match site {
                    Some(k) => self.gone_site(k).map_err(|w| unsupported(offset, w))?,
                    None => None,
                };
                let g = g.filter(|g| !g.ended || site.is_some_and(|k| self.alone(k)));
                let cond = match (way, site, g) {
                    (Some(way), Some(k), Some(g)) => {
                        let alone = self.alone(k);
                        if way.against && !(alone && self.left[k].ends) {
                            return Err(unsupported(offset, "a loop a lane outside its masks cannot leave by them"));
                        }
                        let out = if alone { g.leaves } else { g.gone };
                        if let Some((Atom::Uniform(scc), lo, hi)) = self.x.st.bools.node(when)
                            && matches!((lo, hi), (Bool::FALSE, Bool::TRUE) | (Bool::TRUE, Bool::FALSE))
                            && self.def_block.get(&scc) == Some(&b)
                            && !self.phi_at.contains_key(&scc)
                            && let Some(&Val::Bit(x)) = self.vals.get(&scc)
                        {
                            let set = (hi == Bool::TRUE) == (way.to == match self.x.st.exits[b] {
                                LaneExit::Branch { taken, .. } => taken,
                                _ => way.to,
                            });
                            let forced = self.s.m.bool(set);
                            let v = self.s.m.select(self.cur, out, forced, x);
                            self.vals.insert(scc, Val::Bit(v));
                        }
                        if way.to == taken {
                            self.s.m.bin(self.cur, Bin::Or, cond, out)
                        } else {
                            let t = self.s.m.bool(true);
                            let stay = self.s.m.bin(self.cur, Bin::Xor, out, t);
                            self.s.m.bin(self.cur, Bin::And, cond, stay)
                        }
                    }
                    _ => cond,
                };
                let back =
                    |l: &Self, to: usize| l.counters.contains_key(&to) && l.rpo[to] <= l.rpo[b];
                let cond = if let Some(h) = self.folded_latch(b, taken, not_taken) {
                    let (over, next) = self.count_ahead(h, pred::IUGE);
                    let no = self.s.m.bool(false);
                    if super::loop_report() {
                        let stop = self.s.m.select(self.cur, cond, over, no);
                        self.report_limit(h, stop);
                    }
                    let halt = self.halt_folded(over);
                    let stopped = self.s.m.select(self.cur, cond, halt, no);
                    self.mark_stuck(stopped);
                    self.latch_next.insert(taken, next);
                    self.s.m.select(self.cur, halt, no, cond)
                } else if let Some(h) = self.folded_latch(b, not_taken, taken) {
                    let (over, next) = self.count_ahead(h, pred::IUGE);
                    let no = self.s.m.bool(false);
                    if super::loop_report() {
                        let stopped = self.s.m.select(self.cur, cond, no, over);
                        self.report_limit(h, stopped);
                    }
                    let halt = self.halt_folded(over);
                    let stopped = self.s.m.select(self.cur, cond, no, halt);
                    self.mark_stuck(stopped);
                    self.latch_next.insert(not_taken, next);
                    self.s.m.bin(self.cur, Bin::Or, cond, halt)
                } else if back(self, taken) {
                    let ok = self.count_iteration(taken, pred::IULT);
                    self.s.m.bin(self.cur, Bin::And, cond, ok)
                } else if back(self, not_taken) {
                    let stop = self.count_iteration(not_taken, pred::IUGE);
                    self.s.m.bin(self.cur, Bin::Or, cond, stop)
                } else {
                    cond
                };
                let (t, f) = (self.edge(b, taken), self.edge(b, not_taken));
                for (to, via) in [(taken, t), (not_taken, f)] {
                    if !back(self, to) {
                        let from = if Some(via) == self.block[to] {
                            self.cur
                        } else {
                            via
                        };
                        self.enter_loop(b, to, from);
                    }
                }
                Term::CondBr(cond, t, f)
            }
            LaneExit::End => {
                if self.s.pixel && !self.exported[b] && !self.has_done_export(b) {
                    let t = self.s.m.bool(true);
                    self.s
                        .op(self.cur, "discard", Attr::NoUnwind, self.s.t.void, 82, &[t]);
                }
                Term::Ret
            }
            LaneExit::Indirect => return Err(unsupported(offset, "an indirect jump")),
        };
        let _ = Exit::End;
        if super::loop_report() {
            self.tail[b] = Some(self.cur);
        }
        self.s.m.terminate(self.cur, term);
        Ok(())
    }

    fn enter_loop(&mut self, _from: usize, to: usize, via: usize) {
        if let Some((_, incoming)) = self.counters.get_mut(&to) {
            let z = self.s.m.i32(0);
            incoming.push((z, via));
        }
    }

    fn count_iteration(&mut self, to: usize, p: u8) -> V {
        let (over, next) = self.count_ahead(to, p);
        if super::loop_report() {
            let stop = if p == pred::IUGE { over } else { self.over_limit(next) };
            self.report_limit(to, stop);
        }
        self.counters
            .get_mut(&to)
            .expect("header")
            .1
            .push((next, self.cur));
        over
    }

    fn folded_latch(&self, from: usize, latch: usize, other: usize) -> Option<usize> {
        if !super::loop_exit() || latch == from || self.rpo[other] <= self.rpo[from] {
            return None;
        }
        let LaneExit::Jump(h) = self.x.st.exits[latch] else { return None };
        if !self.counters.contains_key(&h) || self.rpo[h] > self.rpo[latch] || h == latch {
            return None;
        }
        let preds = |n: usize| self.x.p.blocks[n].preds.iter().copied().filter(|&q| self.block[q].is_some());
        if preds(latch).any(|q| q != from) {
            return None;
        }
        let mut inside: HashSet<usize> = [h, latch].into_iter().collect();
        let mut work = vec![latch];
        while let Some(n) = work.pop() {
            for q in preds(n) {
                if inside.insert(q) {
                    work.push(q);
                }
            }
        }
        (!inside.contains(&other)).then_some(h)
    }

    fn halt_folded(&mut self, over: V) -> V {
        let flag = self.stuck_flag();
        let f = self.s.m.load(self.cur, flag);
        let zero = self.s.m.i32(0);
        let was = self.s.m.cmp(self.cur, pred::NE, f, zero);
        self.s.m.bin(self.cur, Bin::Or, over, was)
    }

    fn mark_stuck(&mut self, stopped: V) {
        let flag = self.stuck_flag();
        let f = self.s.m.load(self.cur, flag);
        let one = self.s.m.i32(1);
        let v = self.s.m.select(self.cur, stopped, one, f);
        self.s.m.store(self.cur, flag, v);
    }

    fn stuck_flag(&mut self) -> V {
        if let Some(g) = self.stuck {
            return g;
        }
        let zero = self.s.m.i32(0);
        let g = self.s.m.private_global("loop_stuck", zero);
        self.stuck = Some(g);
        g
    }

    fn report_limit(&mut self, to: usize, stop: V) {
        let at = self.begin_guarded(Some(stop));
        let offset = self.x.p.blocks[to].offset as u32;
        self.s.report_loop(self.cur, super::by_hash::current_hash(), offset);
        self.end_guarded(at, &[]);
    }

    fn over_limit(&mut self, next: V) -> V {
        let limit = self.iteration_limit();
        self.s.m.cmp(self.cur, pred::IUGE, next, limit)
    }

    fn count_ahead(&mut self, to: usize, p: u8) -> (V, V) {
        let c = self.cur;
        let (phi, _) = self.counters[&to];
        let one = self.s.m.i32(1);
        let next = self.s.m.bin(c, Bin::Add, phi, one);
        let limit = self.iteration_limit();
        let over = self.s.m.cmp(c, p, next, limit);
        (over, next)
    }

    fn iteration_limit(&mut self) -> V {
        let limit = match super::loop_limit() {
            LOOP_LIMIT if self.s.pixel => 1 << 7,
            LOOP_LIMIT if self.s.mesh.is_some() || self.s.threads.is_none() => 1 << 8,
            LOOP_LIMIT => 1 << 12,
            named => named,
        };
        self.s.m.i32(limit)
    }

    fn abort_block(&mut self) -> usize {
        if let Some(a) = self.abort {
            return a;
        }
        let a = self.s.m.new_block();
        if self.s.pixel {
            let t = self.s.m.bool(true);
            self.s
                .op(a, "discard", Attr::NoUnwind, self.s.t.void, 82, &[t]);
        }
        self.s.m.terminate(a, Term::Ret);
        self.abort = Some(a);
        a
    }

    fn edge(&mut self, from: usize, to: usize) -> usize {
        let target = self.block[to].expect("reachable");
        let preds = self.x.p.blocks[to]
            .preds
            .iter()
            .filter(|&&q| self.block[q].is_some())
            .count();
        if preds < 2 || self.rpo[to] <= self.rpo[from] {
            return target;
        }
        let e = self.s.m.new_block();
        self.s.m.terminate(e, Term::Br(target));
        self.edges.insert((from, to), e);
        e
    }

    fn live_edges(&self) -> HashSet<(Value, usize)> {
        let (p, st) = (self.x.p, self.x.st);
        let mut work: Vec<(Value, Vec<(Bool, bool)>)> =
            self.read_phis.iter().map(|&v| (v, Vec::new())).collect();
        let mut live = HashSet::new();
        let mut walked = Walked::default();
        while let Some((v, known)) = work.pop() {
            let Some(&(b, i)) = self.phi_at.get(&v) else {
                continue;
            };
            if !walked.first(v, &known) {
                continue;
            }
            for (n, &q) in p.blocks[b].preds.iter().enumerate() {
                if self.tail[q].is_none() {
                    continue;
                }
                let (join, from) = (p.blocks[b].offset, p.blocks[q].offset);
                let reg = p.blocks[b].phis[i].reg;
                if self
                    .rules
                    .unread
                    .iter()
                    .any(|u| u.join == join && u.from == from && u.regs.contains(&reg))
                {
                    continue;
                }
                let mut k = Vec::new();
                let way = self.ways.get(q).copied().flatten().is_some_and(|w| w.to == b);
                if let LaneExit::Branch {
                    when,
                    taken,
                    not_taken,
                } = st.exits[q]
                    && taken != not_taken
                    && self.rpo[taken] > self.rpo[q]
                    && self.rpo[not_taken] > self.rpo[q]
                    && !st.wide.contains(&q)
                    && !way
                    && !self.latch_next.contains_key(&taken)
                    && !self.latch_next.contains_key(&not_taken)
                {
                    k.clone_from(&known);
                    k.push((when, taken == b));
                    k.drain(..k.len().saturating_sub(MAX_KNOWN));
                    if !st.bools.meet(&k) {
                        continue;
                    }
                } else if self.rpo[q] < self.rpo[b] {
                    k.clone_from(&known);
                }
                live.insert((v, n));
                let arg = p.blocks[b].phis[i].args[n];
                if self.phi_at.contains_key(&arg) {
                    work.push((arg, k));
                }
            }
        }
        live
    }

    fn fill_phis(&mut self) -> Result<(), Stop> {
        let mut zeroed = Vec::new();
        let mut marked = None;
        loop {
            self.fill_round(&mut zeroed, &mut marked)?;
            if self.pending_masks.is_empty()
                && self.made_phis.is_empty()
                && self.data_phis.is_empty()
                && self.free_phis.is_empty()
                && self.pending_slot_words.is_empty()
                && self.pending_descriptor_phis.is_empty()
            {
                break;
            }
        }
        if marked.is_some_and(|n| n != self.read_phis.len()) {
            let live = self.live_edges();
            let retries = live_zeroed_retries(&zeroed, &live);
            if !retries.is_empty() {
                return Err(Stop::Retry(retries));
            }
        }
        for (phi, incoming) in std::mem::take(&mut self.counters).into_values() {
            self.s.m.set_phi(phi, incoming);
        }
        Ok(())
    }

    fn fill_round(
        &mut self,
        zeroed: &mut Vec<(Value, usize, Why)>,
        marked: &mut Option<usize>,
    ) -> Result<(), Stop> {
        let p = self.x.p;
        let st = self.x.st;
        while let Some((v, b, i)) = self.pending_masks.pop() {
            let phi = &p.blocks[b].phis[i];
            let offset = p.blocks[b].offset;
            let args = st
                .phi_masks
                .get(&phi.value)
                .ok_or_else(|| unsupported(offset, "a lane-mask join of an untracked mask"))?;
            let mut incoming = Vec::new();
            for (n, &q) in p.blocks[b].preds.iter().enumerate() {
                let Some(qb) = self.tail[q] else { continue };
                let qb = self.edges.get(&(q, b)).copied().unwrap_or(qb);
                let mut x = self.boolean(args[n], qb).map_err(|w| unsupported(offset, w))?;
                if matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1)
                    && let Some(k) = self.inner[q]
                    && !self.left[k].region[b]
                    && let Some(g) = self.gone(q).map_err(|w| unsupported(offset, w))?
                {
                    x = self.s.m.bin(qb, Bin::And, x, g.stays);
                }
                incoming.push((x, qb));
            }
            self.s.m.set_phi(v, incoming);
        }
        for (m, b, i) in std::mem::take(&mut self.made_phis) {
            let phi = &p.blocks[b].phis[i];
            let mut incoming = Vec::new();
            for (n, &q) in p.blocks[b].preds.iter().enumerate() {
                let Some(qb) = self.tail[q] else { continue };
                let qb = self.edges.get(&(q, b)).copied().unwrap_or(qb);
                let x = self.made.get(&phi.args[n]).copied().ok_or_else(|| {
                    unsupported(p.blocks[b].offset, "a join of values made of scalars without a number")
                })?;
                incoming.push((x, qb));
            }
            self.s.m.set_phi(m, incoming);
        }
        for p_sw in std::mem::take(&mut self.pending_slot_words) {
            self.fill_slot_word_phi(p_sw.phi, p_sw.block, p_sw.args.as_ref())
                .map_err(|w| unsupported(p.blocks[p_sw.block].offset, w))?;
        }
        for (phi, block, args, sampler, depth) in std::mem::take(&mut self.pending_descriptor_phis) {
            self.fill_descriptor_phi(phi, block, &args, sampler, depth)
                .map_err(|w| unsupported(p.blocks[block].offset, w))?;
        }
        let live = self.live_edges();
        marked.get_or_insert(self.read_phis.len());
        let mut retries: Vec<(Value, Why)> = Vec::new();
        for (v, b, i) in std::mem::take(&mut self.data_phis) {
            let phi = &p.blocks[b].phis[i];
            let bit = phi.reg == Reg::Scc;
            let st = self.x.st;
            let numbers = !bit
                && !st.masks.contains_key(&phi.value)
                && !st.highs.contains_key(&phi.value)
                && phi
                    .args
                    .iter()
                    .any(|a| matches!(self.vals.get(a), Some(Val::I32(_))));
            let mut incoming = Vec::new();
            let mut retry: Option<Why> = None;
            for (n, &q) in p.blocks[b].preds.iter().enumerate() {
                let Some(qb) = self.tail[q] else { continue };
                let qb = self.edges.get(&(q, b)).copied().unwrap_or(qb);
                let arg = phi.args[n];
                let read = live.contains(&(phi.value, n));
                if read && !self.vals.contains_key(&arg) {
                    let _ = self.lazy_barycentric(arg);
                    if !self.vals.contains_key(&arg)
                        && let Some(&(param, dword)) = self.params.get(&arg)
                    {
                        let val = self.user(param, dword);
                        self.vals.insert(arg, val);
                    }
                }
                let x = match (self.vals.get(&arg).copied(), bit) {
                    (Some(Val::I32(x)), false) | (Some(Val::Bit(x)), true) => x,
                    (Some(Val::Missing(_)) | None, false)
                        if numbers && self.dead(arg, &mut Vec::new()) =>
                    {
                        self.s.m.i32(0)
                    }
                    (Some(Val::Missing(_)) | None, false)
                        if read
                            && self.mask_data == MaskData::Console
                            && (st.masks.contains_key(&arg) || st.highs.contains_key(&arg)) =>
                    {
                        match self.mask_dword(arg) {
                            Ok(x) => x,
                            Err(why) => {
                                retry = Some(why);
                                break;
                            }
                        }
                    }
                    (Some(Val::Missing(_)) | None, true)
                        if read
                            && self.mask_data == MaskData::Console
                            && st.scc_some.contains_key(&arg) =>
                    {
                        let per_lane = !st.wide.contains(&q)
                            && matches!(st.exits[q], LaneExit::Branch { when, .. }
                                if !st.bools.support(when).iter().all(|a| matches!(a, Atom::Uniform(_))));
                        if per_lane {
                            for &other in p.blocks[b].preds.iter().filter(|&&o| o != q) {
                                need(other);
                            }
                            retry = Some(LANE_MASK);
                            break;
                        }
                        match self.scc_some(arg) {
                            Ok(x) => x,
                            Err(why) => {
                                retry = Some(why);
                                break;
                            }
                        }
                    }
                    (Some(Val::Bit(_)), false) if read => {
                        retry = Some("an SCC joined with SGPR values");
                        break;
                    }
                    (Some(Val::Missing(why)), _) if read => {
                        retry = Some(why);
                        break;
                    }
                    _ if read => {
                        retry = Some("a join of mismatched values");
                        break;
                    }
                    (val, _) => {
                        zeroed.push((
                            phi.value,
                            n,
                            match (val, bit) {
                                (Some(Val::Missing(why)), _) => why,
                                (Some(Val::Bit(_)), false) => "an SCC joined with SGPR values",
                                _ => "a join of mismatched values",
                            },
                        ));
                        if bit {
                            self.s.m.bool(false)
                        } else {
                            self.s.m.i32(0)
                        }
                    }
                };
                incoming.push((x, qb));
            }
            if let Some(why) = retry {
                retries.push((phi.value, why));
                continue;
            }
            if retries.is_empty() {
                self.s.m.set_phi(v, incoming);
            }
        }
        if !retries.is_empty() {
            return Err(Stop::Retry(retries));
        }
        for (v, b, i) in std::mem::take(&mut self.free_phis) {
            let phi = &p.blocks[b].phis[i];
            let mut incoming = Vec::new();
            for (n, &q) in p.blocks[b].preds.iter().enumerate() {
                let Some(qb) = self.tail[q] else { continue };
                let qb = self.edges.get(&(q, b)).copied().unwrap_or(qb);
                let Some(&x) = self.free.get(&phi.args[n]) else {
                    return Err(unsupported(p.blocks[b].offset, "a join of values made of scalars that did not lower"));
                };
                incoming.push((x, qb));
            }
            self.s.m.set_phi(v, incoming);
        }
        Ok(())
    }
}

fn interp_mode(kind: Barycentric) -> Option<u8> {
    Some(match kind {
        Barycentric::PerspectiveCenter => 2,
        Barycentric::PerspectiveCentroid => 3,
        Barycentric::PerspectiveSample => 6,
        Barycentric::LinearCenter => 4,
        Barycentric::LinearCentroid => 5,
        Barycentric::LinearSample => 7,
        Barycentric::PerspectivePullModel => return None,
    })
}

fn operand_has_reg(op: Operand, r: Reg) -> bool {
    match (op, r) {
        (Operand::Vector { reg, dwords }, Reg::V(v)) => {
            v >= reg && v < reg.saturating_add(dwords)
        }
        (Operand::Scalar { code, dwords }, Reg::S(s)) => {
            s >= code && s < code.saturating_add(dwords)
        }
        _ => false,
    }
}

fn is_type_neutral_passthrough(u: &Inst, regs: &[Reg]) -> bool {
    let name = u.name();
    match &u.fields {
        Fields::Valu(v) => {
            if v.abs != 0 || v.neg != 0 || v.neg_hi != 0 || v.clamp || v.omod != 0 {
                return false;
            }
            if matches!(
                name,
                "v_readlane_b32" | "v_permlane16_b32" | "v_permlanex16_b32"
            ) {
                return v.src.first().is_some_and(|&s0| {
                    regs.iter().all(|&r| operand_has_reg(s0, r))
                }) && !v.src.iter().skip(1).any(|&s| {
                    regs.iter().any(|&r| operand_has_reg(s, r))
                });
            }
            matches!(
                name,
                "v_mov_b32"
                    | "v_cndmask_b32"
                    | "v_readfirstlane_b32"
                    | "v_and_b32"
                    | "v_or_b32"
                    | "v_xor_b32"
                    | "v_not_b32"
                    | "v_or3_b32"
                    | "v_xor3_b32"
                    | "v_and_or_b32"
                    | "v_bfi_b32"
            )
        }
        Fields::Sop { .. } => matches!(
            name,
            "s_mov_b32"
                | "s_cmov_b32"
                | "s_cselect_b32"
                | "s_and_b32"
                | "s_andn2_b32"
                | "s_or_b32"
                | "s_orn2_b32"
                | "s_xor_b32"
                | "s_xnor_b32"
                | "s_nand_b32"
                | "s_nor_b32"
                | "s_not_b32"
        ),
        Fields::Ds { addr, data, .. } => {
            matches!(name, "ds_swizzle_b32" | "ds_bpermute_b32")
                && regs.iter().all(|&r| {
                    data.iter().any(|&d| operand_has_reg(d, r))
                        && !addr.is_some_and(|a| operand_has_reg(a, r))
                })
        }
        _ => false,
    }
}

fn is_int_only_consumer(u: &Inst, regs: &[Reg]) -> bool {
    let name = u.name();
    match &u.fields {
        Fields::Valu(v) => {
            if v.abs != 0 || v.neg != 0 || v.neg_hi != 0 || v.clamp || v.omod != 0 {
                return false;
            }
            if matches!(
                name,
                "v_readlane_b32" | "v_permlane16_b32" | "v_permlanex16_b32"
            ) {
                return v.src.iter().skip(1).any(|&s| {
                    regs.iter().all(|&r| operand_has_reg(s, r))
                }) && !v.src.first().is_some_and(|&s0| {
                    regs.iter().any(|&r| operand_has_reg(s0, r))
                });
            }
            const INT_SUFFIXES: &[&str] = &[
                "_u32", "_i32", "_u16", "_i16", "_u24", "_i24", "_u8", "_i8", "_u64", "_i64",
                "_ubyte0", "_ubyte1", "_ubyte2", "_ubyte3",
            ];
            if INT_SUFFIXES.iter().any(|s| name.ends_with(s)) {
                return true;
            }
            matches!(
                name,
                "v_lshlrev_b32"
                    | "v_lshlrev_b16"
                    | "v_lshlrev_b64"
                    | "v_lshrrev_b32"
                    | "v_lshrrev_b16"
                    | "v_lshrrev_b64"
                    | "v_lshl_or_b32"
                    | "v_bfm_b32"
                    | "v_bfrev_b32"
                    | "v_ffbl_b32"
                    | "v_bcnt_u32_b32"
                    | "v_alignbit_b32"
                    | "v_alignbyte_b32"
                    | "v_perm_b32"
            )
        }
        Fields::Sop { .. } => {
            const SOP_INT_SUFFIXES: &[&str] = &["_u32", "_i32", "_u64", "_i64"];
            if SOP_INT_SUFFIXES.iter().any(|s| name.ends_with(s)) {
                return true;
            }
            matches!(
                name,
                "s_lshl_b32"
                    | "s_lshr_b32"
                    | "s_lshl_b64"
                    | "s_lshr_b64"
                    | "s_bitcmp0_b32"
                    | "s_bitcmp1_b32"
                    | "s_bitset0_b32"
                    | "s_bitset1_b32"
                    | "s_ff0_i32_b32"
                    | "s_ff1_i32_b32"
                    | "s_bcnt0_i32_b32"
                    | "s_bcnt1_i32_b32"
                    | "s_flbit_i32_b32"
            )
        }
        Fields::Image {
            addr,
            data,
            rsrc,
            sampler,
            ..
        } => {
            (matches!(name, "image_load" | "image_load_mip" | "image_store")
                || name.starts_with("image_atomic_"))
                && regs.iter().all(|&r| {
                    addr.iter().any(|&a| operand_has_reg(a, r))
                        && !operand_has_reg(*data, r)
                        && !operand_has_reg(*rsrc, r)
                        && !sampler.is_some_and(|s| operand_has_reg(s, r))
                })
        }
        Fields::Buffer {
            addr,
            soffset,
            data,
            rsrc,
            ..
        } => regs.iter().all(|&r| {
            (operand_has_reg(*addr, r) || operand_has_reg(*soffset, r))
                && !data.is_some_and(|d| operand_has_reg(d, r))
                && !operand_has_reg(*rsrc, r)
        }),
        Fields::Ds { addr, data, .. } => regs.iter().all(|&r| {
            addr.is_some_and(|a| operand_has_reg(a, r))
                && !data.iter().any(|&d| operand_has_reg(d, r))
        }),
        Fields::Smem {
            soffset,
            base,
            data,
            ..
        } => regs.iter().all(|&r| {
            operand_has_reg(*soffset, r)
                && !operand_has_reg(*base, r)
                && !data.is_some_and(|d| operand_has_reg(d, r))
        }),
        Fields::Flat {
            addr,
            saddr,
            data,
            ..
        } => regs.iter().all(|&r| {
            (addr.is_some_and(|a| operand_has_reg(a, r))
                || saddr.is_some_and(|s| operand_has_reg(s, r)))
                && !data.is_some_and(|d| operand_has_reg(d, r))
        }),
        _ => false,
    }
}

const RCP_EXP_MAX: u32 = 251;

const RCP_QUANTIZERS: &[&str] = &[
    "v_ceil_f32",
    "v_floor_f32",
    "v_trunc_f32",
    "v_rndne_f32",
    "v_fract_f32",
    "v_cvt_u32_f32",
    "v_cvt_i32_f32",
    "v_cvt_flr_i32_f32",
    "v_cvt_rpi_i32_f32",
];

const RCP_QUANT_DEPTH: u32 = 1;

const RCP_CARRIERS: &[&str] = &[
    "v_mul_f32",
    "v_mul_legacy_f32",
    "v_mac_f32",
    "v_mac_legacy_f32",
    "v_fmac_f32",
    "v_fmac_legacy_f32",
    "v_mad_f32",
    "v_madak_f32",
    "v_madmk_f32",
    "v_mad_legacy_f32",
    "v_fma_f32",
    "v_fmaak_f32",
    "v_fmamk_f32",
    "v_fma_legacy_f32",
    "v_add_f32",
    "v_sub_f32",
    "v_subrev_f32",
    "v_min_f32",
    "v_max_f32",
];

fn point_rounds(word0: u32, word2: u32) -> bool {
    word0 & (1 << 27) == 0 && word2 >> 20 & 0xF == 0 && word2 >> 26 & 3 <= 1
}

#[cfg(test)]
fn rcp_rounded_bits(a: u32, r: u32) -> u32 {
    let e = a >> 23 & 0xFF;
    if !(1..=RCP_EXP_MAX).contains(&e) {
        return r;
    }
    let ma = a & 0x7F_FFFF | 0x80_0000;
    let d = ma.wrapping_mul(r & 0x7F_FFFF | 0x80_0000) as i32;
    let inv = f32::from_bits(r & 0x7FFF_FFFF)
        * f32::from_bits(a & 0x7F80_0000)
        * f32::from_bits(0x3400_0000);
    let off = (d as f32 * inv).round_ties_even() as i32;
    let rb = r.wrapping_sub(off as u32);
    let d2 = (ma.wrapping_mul(rb & 0x7F_FFFF | 0x80_0000) << 1) as i32;
    let t = ma as i32;
    rb.wrapping_sub(u32::from(d2 > t)).wrapping_add(u32::from(d2 < -t))
}

#[cfg(test)]
mod rcp_tests {
    use super::rcp_rounded_bits;

    fn rounded(a: f32) -> u32 {
        ((1.0 / f64::from(a)) as f32).to_bits()
    }

    #[test]
    fn a_quotient_a_few_ulps_off_is_moved_to_the_rounded_reciprocal() {
        let mut values = vec![984.0f32, 992.0, 1000.0, 1.0, 2.0, 0.5, 3.0, 0.1, -7.3];
        values.extend([1.0f32.next_up(), 2.0f32.next_down(), 2.0f32.next_up()]);
        values.extend([f32::MIN_POSITIVE, f32::MIN_POSITIVE * 1.5, 2.0f32.powi(124) * 1.7]);
        let mut x = 0x1234_5678u32;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let e = 1 + x % 251;
            values.push(f32::from_bits(x & 0x807F_FFFF | e << 23));
        }
        for a in values {
            let want = rounded(a);
            let exact = 1.0 / f64::from(a);
            let ulp = f64::from_bits(exact.abs().to_bits() >> 52 << 52) / f64::from(1 << 23);
            for off in -6i32..=6 {
                let r = want.wrapping_add_signed(off);
                let err = (f64::from(f32::from_bits(r)) - exact).abs();
                if r & 0x7F80_0000 != 0 && err <= 2.5 * ulp {
                    assert_eq!(rcp_rounded_bits(a.to_bits(), r), want, "1/{a:e}, {off} off");
                }
            }
        }
        assert_eq!(rcp_rounded_bits(984.0f32.to_bits(), 0x3A85_3409), 0x3A85_3408);
        assert_eq!(rcp_rounded_bits(2.0f32.to_bits(), 0x3EFF_FFFB), 0x3F00_0000);
    }

    #[test]
    fn zero_denormals_infinities_and_nans_keep_the_quotient() {
        for a in [0.0f32, -0.0, 1e-40, f32::INFINITY, f32::NAN, 2.0f32.powi(125), f32::MAX] {
            let r = (1.0 / a).to_bits();
            assert_eq!(rcp_rounded_bits(a.to_bits(), r), r, "1/{a:e}");
        }
        let a = 1.5 * 2.0f32.powi(125);
        let r = rounded(a) + 1;
        assert_eq!(rcp_rounded_bits(a.to_bits(), r), r, "1/{a:e}, one off");
    }
}

#[cfg(test)]
mod phi_retry_tests {
    use super::*;
    use crate::{io, ir, native::ComputeIo, resource, structure};

    fn check_batch(lane_first: bool) {
        let words = [
            0x7C00_0000u32 | 0xC2 << 17 | 128,
            0xBE94_3C6A,
            0xBF88_0001,
            0xBE81_0380,
            0xBF81_0000,
        ];
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![],
            used: vec![],
            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [32, 1, 1] }),
            code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
        };
        let mut p = ir::build(&native.code, false, native.vgprs).unwrap();
        let mut st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &[], native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        assert_eq!(p.blocks[2].preds, [0, 1]);
        let mask = Value(100);
        st.scc_some.insert(mask, Bool::TRUE);
        let data = ir::Phi { reg: Reg::S(1), value: Value(101), args: vec![Value(102), Value(103)] };
        let lane = ir::Phi { reg: Reg::Scc, value: Value(104), args: vec![mask, Value(105)] };
        p.blocks[2].phis = if lane_first { vec![lane, data] } else { vec![data, lane] };
        let parts = Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: vec![],
            outputs: vec![],
            prims: vec![],
            mesh_stride: 0,
        };
        let fixed = Fixed::new(&parts);
        let bad = HashMap::new();
        let empty = HashSet::new();
        let mut l = Lower::new(&parts, &fixed, &fixed.ieee, &bad, &empty, &empty, &empty);
        l.vals.insert(Value(102), Val::Missing("missing data"));
        for tail in &mut l.tail {
            *tail = Some(l.s.m.new_block());
        }
        for (i, phi) in p.blocks[2].phis.iter().enumerate() {
            let ty = if phi.reg == Reg::Scc { l.s.t.i1 } else { l.s.t.i32 };
            let v = l.s.m.phi(l.tail[2].unwrap(), ty);
            l.data_phis.push((v, 2, i));
            l.read_phis.insert(phi.value);
        }
        take_needs();
        let result = l.fill_phis();
        let needs = take_needs();
        let Err(Stop::Retry(batch)) = result else { panic!("expected retry") };
        assert_eq!(needs, [1]);
        let mut expected = [(Value(101), "missing data"), (Value(104), LANE_MASK)];
        if lane_first {
            expected.reverse();
        }
        assert_eq!(batch, expected);
    }

    #[test]
    fn late_liveness_batches_retries_once_per_phi_and_keeps_first_live_reason() {
        let first = Value(200);
        let second = Value(201);
        let dead = Value(202);
        let zeroed = [
            (first, 0, "first live edge"),
            (first, 1, "second live edge"),
            (second, 0, "dead edge"),
            (second, 1, "first live edge for second phi"),
            (dead, 0, "not live"),
        ];
        let live = HashSet::from([(first, 0), (first, 1), (second, 1)]);
        assert_eq!(
            live_zeroed_retries(&zeroed, &live),
            vec![
                (first, "first live edge"),
                (second, "first live edge for second phi"),
            ],
        );
    }

    #[test]
    fn lane_after_data_still_names_the_other_predecessor() {
        check_batch(false);
    }

    #[test]
    fn lane_before_data_does_not_end_the_batch() {
        check_batch(true);
    }
}

#[cfg(test)]
mod color_output_tests {
    use super::*;

    fn routes(rows: &[u32], cb_shader_mask: u32, slots: &[u8]) -> [Option<usize>; 8] {
        let stage = StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control: 0,
            cb_shader_mask,
            patches: vec![],
        };
        let output = |kind, row: Option<u32>| SigElement {
            name: String::new(), index: row.unwrap_or(0), kind, comp: 9, interp: 0,
            row, col: 0, cols: 4, usage: 0, half: false,
        };
        let outputs: Vec<_> = std::iter::once(output(17, None))
            .chain(rows.iter().map(|&row| output(16, Some(row))))
            .collect();
        let exports: Vec<_> = slots.iter().copied().map(Target::Color)
            .chain([Target::Depth, Target::Null])
            .map(|target| Export {
                site: (0, 0), target, values: [None; 4], compressed: false, done: false,
            })
            .collect();
        color_outputs(&stage, &outputs, &exports)
    }

    #[test]
    fn compact_and_direct_exports_for_every_target_mask() {
        for mask in 0u16..256 {
            let rows: Vec<u32> = (0..8).rev().filter(|r| mask & (1 << r) != 0).collect();
            let channels = rows.iter().fold(0, |m, r| m | (0x5 << (4 * r)));
            let count = rows.len();
            let dense: Vec<_> = (0..count as u8).rev().collect();
            let direct: Vec<_> = rows.iter().map(|&row| row as u8).collect();
            let compact_routes = routes(&rows, channels, &dense);
            let direct_routes = routes(&rows, channels, &direct);
            for (n, &row) in rows.iter().rev().enumerate() {
                assert_eq!(compact_routes[n], Some(count - n), "compact {mask:#x}");
                assert_eq!(direct_routes[row as usize], Some(count - n), "direct {mask:#x}");
            }
        }
    }

    #[test]
    fn ambiguous_exports_keep_direct_rows() {
        let rows = [0, 2, 4];
        for (mask, slots) in [(0xf0f0f, &[0, 2][..]), (0xf000f0f, &[0, 1, 2])] {
            let map = routes(&rows, mask, slots);
            assert_eq!(map, [Some(1), None, Some(2), None, Some(3), None, None, None]);
        }
        assert_eq!(&routes(&[0, 1], 0xf, &[0, 1])[..2], &[Some(1), Some(2)]);
    }

    #[test]
    fn repeated_exports_and_declared_but_disabled_rows() {
        let map = routes(&[0, 1, 2, 3, 4], 0xf0f0f, &[2, 0, 1, 2]);
        assert_eq!(&map[..3], &[Some(1), Some(3), Some(5)]);
    }
}

#[cfg(test)]
pub(in crate::emit) mod int_image_load_tests {
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25,
        ]
    }

    const fn s_load_dwordx8(dst: u8, base: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x03 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25,
        ]
    }

    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    const fn vop2(op: u8, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
        (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
        [
            0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
            (src2 as u32 & 0x1FF) << 18 | (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
        ]
    }

    const fn s_cmp_eq_u32(src0: u8, src1: u8) -> u32 {
        0xBF00_0000 | 0x06 << 16 | (src1 as u32) << 8 | src0 as u32
    }

    const fn s_cbranch_scc0(rel_dwords: i16) -> u32 {
        0xBF80_0000 | 0x04 << 16 | (rel_dwords as u16) as u32
    }

    const fn image_load_2d(vdata: u8, vaddr: u8, srsrc: u8, dmask: u8) -> [u32; 2] {
        [
            0x3C << 26 | (dmask as u32 & 0xF) << 8 | 1 << 3,
            ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    const fn image_load_mip_2d(vdata: u8, vaddr: u8, srsrc: u8, dmask: u8) -> [u32; 2] {
        [
            0x3C << 26 | 1 << 18 | (dmask as u32 & 0xF) << 8 | 1 << 3,
            ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    fn emit_image_load_cs_with(load: [u32; 2], body: &[u32]) -> Vec<u8> {
        lower_image_load_cs_with(load, body).dxil
    }

    fn lower_image_load_cs_with(load: [u32; 2], body: &[u32]) -> super::Lowered {
        lower_image_cs_with(&[], load, body)
    }

    fn lower_image_cs_with(prelude: &[u32], image: [u32; 2], body: &[u32]) -> super::Lowered {
        let mut words = vec![s_mov_b32(5, 0x80), s_mov_b32(7, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(&s_load_dwordx8(16, 6));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, i as u16));
        }
        words.extend_from_slice(prelude);
        words.extend_from_slice(&image);
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 6,
                    slot: 2,
                },
            ],
            used: vec![
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 8,
                    user_data: 6,
                    slot: 2,
                },
            ],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 7 << 1,
                threads: [1, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower")
    }

    #[test]
    fn only_rounding_point_samplers_move_both_coordinates() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let divisions = |listed: bool, word0, word2| {
            let lowering = Lowering { rounded_points: listed, ..Lowering::default() };
            let _lowering = enter_lowering(lowering);
            let mut sampler = Vec::new();
            for (reg, word) in [(24, word0), (25, 0), (26, word2), (27, 0)] {
                sampler.extend([s_mov_b32(reg, 0xFF), word]);
            }
            let sample = [0x3C << 26 | 0x27 << 18 | 1 << 8 | 1 << 3, 6 << 21 | 4 << 16 | 5 << 8 | 1];
            let lowered = lower_image_cs_with(&sampler, sample, &[vop1(0x001, 0, 256 + 5)]);
            let mut count = 0;
            dxil_records(&lowered.dxil, |block, code, operands| {
                if block == Some(12) && code == 2 && operands.get(2) == Some(&4) {
                    count += 1;
                }
            });
            count
        };
        let clamp = 2 | 2 << 3 | 2 << 6;
        assert_eq!(divisions(true, clamp, 0), 2);
        assert_eq!(divisions(false, clamp, 0), 0, "program not listed");
        assert_eq!(divisions(true, clamp | 1 << 27, 0), 0, "truncating sampler");
        assert_eq!(divisions(true, clamp, 1 << 20), 0, "linear magnification");
        assert_eq!(divisions(true, clamp, 1 << 22), 0, "linear minification");
        assert_eq!(divisions(true, clamp, 2 << 26), 0, "linear mip filter");
    }

    fn lower_with_user_zero(wanted: bool) -> (Vec<super::UserData>, Vec<u8>) {
        super::TEST_USER_ZERO.set(Some(wanted));
        let lowered = lower_image_load_cs_with(image_load_2d(5, 1, 16, 1), &[vop1(0x006, 0, 256 + 5)]);
        super::TEST_USER_ZERO.set(None);
        (lowered.user_data, lowered.dxil)
    }

    #[test]
    fn user_data_rows_add_the_host_zero() {
        let zero = RootType::Other(crate::emit::USER_ZERO);
        let (user_data, _) = lower_with_user_zero(true);
        assert_eq!(user_data.iter().filter(|u| u.root == zero).count(), 1, "{user_data:?}");
        assert!(user_data.iter().any(|u| u.root != zero), "{user_data:?}");
        let (user_data, dxil) = lower_with_user_zero(false);
        assert!(user_data.iter().all(|u| u.root != zero), "{user_data:?}");
        assert_eq!(dxil, emit_image_load_cs_with(image_load_2d(5, 1, 16, 1), &[vop1(0x006, 0, 256 + 5)]));
    }

    fn lower_user_data_ps(nvidia: bool) -> super::Lowered {
        let mut words: Vec<u32> = (0..4u8).map(|i| vop1(0x001, 4 + i, i as u16)).collect();
        words.extend_from_slice(&[0xF800_180F, 0x0706_0504, S_ENDPGM]);
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: Vec::new(),
                input_addr: 0,
                db_shader_control: 0,
                cb_shader_mask: 0xf,
                patches: Vec::new(),
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        let target = super::SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        };
        super::TEST_HOST_NVIDIA.set(Some(nvidia));
        let lowered = super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: vec![target],
            prims: Vec::new(),
            mesh_stride: 0,
        });
        super::TEST_HOST_NVIDIA.set(None);
        lowered.expect("lower")
    }

    fn divergent_quad_read_listing(whole: bool) -> String {
        use super::super::by_hash::{Lowering, enter_lowering};
        let words = [
            vop1(0x001, 4, 0),
            0xD765_0005, 0x0001_00C1,
            0x360A_0A81,
            vop1(0x001, 6, 128),
            0xBE82_037E,
            0x7DAA_0A80,
            0xBF88_0002,
            0x7E0C_02FA, 0xFF0C_B104,
            0xBEFE_0302,
            0xF800_180F, 0x0606_0606,
            S_ENDPGM,
        ];
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 7,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: Vec::new(),
                input_addr: 0,
                db_shader_control: 0,
                cb_shader_mask: 0xf,
                patches: Vec::new(),
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        let target = super::SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        };
        let _lowering = enter_lowering(Lowering { whole_quad_reads: whole, ..Lowering::default() });
        super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: vec![target],
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        super::super::shader::LISTING.with(|l| l.take())
    }

    #[test]
    fn divergent_fetched_quad_reads_are_made_where_the_quad_is_together() {
        const QUAD_OP: &str = "[Int(123), ";
        let entry = |l: &str| l.split("block ").nth(1).expect("an entry block").to_owned();
        let on = divergent_quad_read_listing(true);
        assert!(entry(&on).contains(QUAD_OP), "{on}");
        let off = divergent_quad_read_listing(false);
        assert!(off.contains(QUAD_OP) && !entry(&off).contains(QUAD_OP), "{off}");
    }

    fn user_reads(l: &super::Lowered) -> Vec<(i64, bool)> {
        let added: std::collections::BTreeSet<_> = l.user_rows.iter().filter_map(|&(_, z)| z).collect();
        assert!(added.len() <= 1, "one zero, added to each row: {:?}", l.user_rows);
        let zero_loads = l.user_rows.iter().filter(|&&(_, z)| z.is_none()).count();
        let mut reads: Vec<_> = l.user_rows.iter().map(|&(row, z)| (row, z.is_some())).collect();
        if !added.is_empty() {
            assert!(zero_loads >= 1, "{:?}", l.user_rows);
            assert_eq!(zero_loads, 1, "a read left at its constant row: {:?}", l.user_rows);
            reads.retain(|&(_, adds)| adds);
        }
        reads
    }

    #[test]
    fn each_user_data_row_adds_the_host_zero() {
        let load = |wanted| {
            super::TEST_USER_ZERO.set(Some(wanted));
            let lowered = lower_image_load_cs_with(image_load_2d(5, 1, 16, 1), &[vop1(0x006, 0, 256 + 5)]);
            super::TEST_USER_ZERO.set(None);
            lowered
        };
        let (on, off) = (load(true), load(false));
        let (on, off) = (user_reads(&on), user_reads(&off));
        let rows = |r: &[(i64, bool)]| r.iter().map(|&(row, _)| row).collect::<Vec<_>>();
        assert!(rows(&on).iter().collect::<std::collections::BTreeSet<_>>().len() >= 2, "reads on more than one row: {on:?}");
        assert!(on.iter().all(|&(_, adds)| adds), "{on:?}");
        assert_eq!(rows(&on), rows(&off));
        assert!(off.iter().all(|&(_, adds)| !adds), "{off:?}");
    }

    #[test]
    fn an_nvidia_pixel_program_adds_the_host_zero_to_each_row() {
        let zero = RootType::Other(crate::emit::USER_ZERO);
        let (nv, other) = (lower_user_data_ps(true), lower_user_data_ps(false));
        assert_eq!(nv.user_data.iter().filter(|u| u.root == zero).count(), 1, "{:?}", nv.user_data);
        assert_eq!(user_reads(&nv), [(0, true); 4], "{:?}", nv.user_rows);
        assert!(other.user_data.iter().all(|u| u.root != zero), "{:?}", other.user_data);
        assert_eq!(user_reads(&other), [(0, false); 4], "{:?}", other.user_rows);
        super::TEST_HOST_NVIDIA.set(Some(true));
        let cs = lower_image_load_cs_with(image_load_2d(5, 1, 16, 1), &[vop1(0x006, 0, 256 + 5)]);
        super::TEST_HOST_NVIDIA.set(None);
        assert!(cs.user_data.iter().all(|u| u.root != zero), "{:?}", cs.user_data);
        assert!(cs.user_rows.iter().all(|&(_, z)| z.is_none()), "{:?}", cs.user_rows);
    }

    #[test]
    fn user_zero_is_for_nvidia_graphics_stages_only() {
        for (nvidia, stage, wanted) in [
            (true, HwStage::Ps, true),
            (true, HwStage::Ms, true),
            (true, HwStage::Vs, true),
            (true, HwStage::Cs, false),
            (false, HwStage::Ps, false),
            (false, HwStage::Ms, false),
            (false, HwStage::Cs, false),
        ] {
            assert_eq!(super::user_zero_for(nvidia, stage), wanted, "nvidia {nvidia}, {stage:?}");
        }
    }

    fn emit_image_load_cs(body: &[u32]) -> Vec<u8> {
        emit_image_load_cs_with(image_load_2d(5, 1, 16, 1), body)
    }

    const fn hwreg(id: u32, offset: u32, width: u32) -> u32 {
        id | offset << 6 | (width - 1) << 11
    }

    const fn set_mode(offset: u32, width: u32, value: u32) -> [u32; 2] {
        [0xBA80_0000 | hwreg(1, offset, width), value]
    }

    fn med3_modes(words: &[u32]) -> Vec<super::FloatMode> {
        let code: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let program = ir::build(&code, false, 8).unwrap();
        let entry = super::float_modes(&program);
        let mut result = Vec::new();
        for (b, block) in program.blocks.iter().enumerate() {
            let mut mode = entry[b];
            for inst in &block.insts {
                if inst.name() == "v_med3_f32" {
                    result.push(mode);
                }
                mode = mode.after(inst);
            }
        }
        result
    }

    #[test]
    fn ieee_mode_and_half_rounding_follow_explicit_cfg_writes_independently() {
        use super::{FloatMode, IeeeMode};

        let med = vop3(0x157, 0, 257, 258, 259);
        let mut linear = med.to_vec();
        for writes in [
            set_mode(9, 1, 1),
            set_mode(2, 1, 1),
            [0xBFA4_000C, 0xBF80_0007],
            set_mode(4, 5, 0),
            set_mode(8, 2, 0),
            set_mode(2, 8, 0x83),
            [0xB980_0000 | hwreg(1, 9, 1), 0xBF80_0007],
        ] {
            linear.extend_from_slice(&writes);
            linear.extend_from_slice(&med);
        }
        linear.push(S_ENDPGM);
        let state = |round16, ieee| FloatMode { round16, ieee };
        let enabled = state(Some(0), IeeeMode::Fixed(true));
        let both = state(Some(3), IeeeMode::Fixed(true));
        assert_eq!(
            med3_modes(&linear),
            [FloatMode::INITIAL, enabled, state(None, IeeeMode::Fixed(true)), both, both,
                state(Some(3), IeeeMode::Fixed(false)), both, state(Some(3), IeeeMode::Runtime)]
        );

        let join = |right: [u32; 2]| {
            let left = set_mode(2, 8, 0x83);
            let words = [s_cmp_eq_u32(0, 0x80), s_cbranch_scc0(3), left[0], left[1],
                0xBF82_0002, right[0], right[1], med[0], med[1], S_ENDPGM];
            med3_modes(&words)
        };
        assert_eq!(join(set_mode(2, 8, 0x83)), [both]);
        assert_eq!(join(set_mode(2, 8, 0x03)), [state(Some(3), IeeeMode::Runtime)]);
        assert_eq!(join(set_mode(2, 8, 0x80)), [state(None, IeeeMode::Fixed(true))]);
        assert_eq!(join([0xB980_0000 | hwreg(1, 2, 8), 0xBF80_0007]), [state(None, IeeeMode::Runtime)]);
        assert_eq!(join([0xBF80_0007; 2]), [FloatMode::default()]);
    }

    #[test]
    fn ieee_mode_survives_a_live_exec_skip() {
        use crate::ir::Reg::ModeIeee;

        let mode = hwreg(1, 9, 1);
        let code = [
            0xBA80_0000 | mode, 0,
            0x7D88_0000,
            0xBE8C_246A,
            0xBF88_0002,
            0xB983_0000 | mode,
            0xBF80_0007,
            0xBEFE_040C,
            vop3(0x157, 0, 257, 258, 259)[0],
            vop3(0x157, 0, 257, 258, 259)[1],
            0xB906_0000 | mode,
            S_ENDPGM,
        ];
        let bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        let program = ir::build(&bytes, true, 8).unwrap();
        let join = program.blocks.last().unwrap();
        let mode = join.phis.iter().find(|phi| phi.reg == ModeIeee).unwrap();
        assert_eq!(mode.args.len(), 2);
        for name in ["v_med3_f32", "s_getreg_b32"] {
            let read = join.insts.iter().find(|inst| inst.name() == name).unwrap();
            assert_eq!(read.read(ModeIeee), Some(mode.value));
        }
        assert!(ir::without_skips(&program, true).is_none());
    }

    #[test]
    fn explicit_ieee_med3_keeps_operand_order_with_constant_bounds() {
        let emit = |prefix: &[u32], operands: [u32; 2]| {
            let mut body = prefix.to_vec();
            body.extend_from_slice(&operands);
            emit_image_load_cs(&body)
        };
        let previous = super::set_test_host_float_bits(Some(4));
        for operands in [vop3(0x157, 0, 257, 258, 259), vop3(0x157, 0, 243, 242, 257)] {
            let untouched = emit(&[], operands);
            assert_eq!(untouched, emit(&set_mode(9, 1, 0), operands));
            let enabled = emit(&set_mode(9, 1, 1), operands);
            assert_ne!(untouched, enabled);
            assert_eq!(enabled, emit(&set_mode(8, 2, 2), operands));
        }
        let dynamic = vop3(0x157, 0, 257, 258, 259);
        let scaled = [dynamic[0], dynamic[1] | 1 << 27];
        let clamped = [dynamic[0] | 1 << 15, dynamic[1]];
        let clamped_scaled = [clamped[0], scaled[1]];
        let enabled = set_mode(9, 1, 1);
        assert_ne!(emit(&[], dynamic), emit(&[], scaled));
        assert_eq!(emit(&enabled, dynamic), emit(&enabled, scaled));
        assert_ne!(emit(&enabled, dynamic), emit(&enabled, clamped));
        assert_eq!(emit(&enabled, clamped), emit(&enabled, clamped_scaled));
        super::set_test_host_float_bits(previous);
    }

    pub(super) fn dxil_records(dxil: &[u8], mut record: impl FnMut(Option<u64>, u64, &[u64])) {
        let start = dxil
            .windows(4)
            .position(|w| w == b"BC\xc0\xde")
            .expect("BC magic in DXIL");
        let bc = &dxil[start + 4..];
        struct Bits<'a> {
            data: &'a [u8],
            pos: usize,
        }
        impl Bits<'_> {
            fn read(&mut self, n: usize) -> u64 {
                let mut v = 0u64;
                for i in 0..n {
                    let byte = self.data[self.pos / 8];
                    let bit = (byte >> (self.pos % 8)) & 1;
                    v |= u64::from(bit) << i;
                    self.pos += 1;
                }
                v
            }
            fn vbr(&mut self, width: usize) -> u64 {
                let mask = (1u64 << (width - 1)) - 1;
                let mut v = 0u64;
                let mut shift = 0;
                loop {
                    let chunk = self.read(width);
                    v |= (chunk & mask) << shift;
                    if chunk >> (width - 1) == 0 {
                        return v;
                    }
                    shift += width - 1;
                }
            }
            fn align32(&mut self) {
                let rem = self.pos % 32;
                if rem != 0 {
                    self.pos += 32 - rem;
                }
            }
        }
        let mut b = Bits { data: bc, pos: 0 };
        let mut stack: Vec<(u64, usize)> = Vec::new();
        while b.pos + 2 <= bc.len() * 8 {
            let width = stack.last().map_or(2, |s| s.1);
            let abbrev = b.read(width);
            match abbrev {
                0 => {
                    b.align32();
                    if stack.pop().is_none() {
                        break;
                    }
                }
                1 => {
                    let id = b.vbr(8);
                    let new_width = b.vbr(4) as usize;
                    b.align32();
                    let _len_words = b.read(32);
                    stack.push((id, new_width));
                }
                3 => {
                    let code = b.vbr(6);
                    let n = b.vbr(6) as usize;
                    let mut ops = Vec::with_capacity(n);
                    for _ in 0..n {
                        ops.push(b.vbr(6));
                    }
                    record(stack.last().map(|s| s.0), code, &ops);
                }
                _ => break,
            }
        }
    }

    fn binops(dxil: &[u8]) -> usize {
        let mut n = 0;
        dxil_records(dxil, |blk, code, _| n += usize::from(blk == Some(12) && code == 2));
        n
    }

    #[test]
    fn a_reciprocal_is_corrected_only_where_a_rounding_reads_it_soon() {
        const V: u16 = 256;
        let rcp = |op| vop1(op, 6, V + 1);
        let mul = vop2(0x08, 6, 2, V + 6);
        let ceil = vop1(0x22, 0, V + 6);
        let mov = vop1(0x01, 0, V + 6);
        let ceiled = binops(&emit_image_load_cs(&[rcp(0x2A), mul, ceil]));
        let plain = binops(&emit_image_load_cs(&[rcp(0x2A), mul, mov]));
        let far = binops(&emit_image_load_cs(&[rcp(0x2A), mul, mul, ceil]));
        let iflag = binops(&emit_image_load_cs(&[rcp(0x2B), mul, ceil]));
        let mk = vop2(0x21, 6, 2, V + 6);
        let madak = binops(&emit_image_load_cs(&[rcp(0x2A), mk, 0x3F00_0000, ceil]));
        let madak_plain = binops(&emit_image_load_cs(&[rcp(0x2A), mk, 0x3F00_0000, mov]));
        let cmp = 0x7C00_0000 | 0x04 << 17 | 2 << 9 | (V + 1) as u32;
        let sel = vop2(0x01, 6, 7, V + 6);
        let selected = binops(&emit_image_load_cs(&[cmp, rcp(0x2A), sel, mul, sel, ceil]));
        let sel_plain = binops(&emit_image_load_cs(&[cmp, rcp(0x2A), sel, mul, sel, mov]));
        const CORRECTION: usize = 21;
        assert_eq!(ceiled - plain, CORRECTION, "ceil(x * rcp(y)): {ceiled} vs {plain} binops");
        assert_eq!(selected - sel_plain, CORRECTION, "rcp, select, mul, select, ceil");
        assert!(far <= plain + 2, "two multiplies before the ceil: {far} vs {plain}");
        assert!(iflag <= plain + 2, "v_rcp_iflag_f32: {iflag} vs {plain}");
        let k = madak - madak_plain;
        assert_eq!(k, CORRECTION, "ceil(x * rcp(y) + k): {madak} vs {madak_plain}");
    }

    pub(in crate::emit) fn dxil_names(dxil: &[u8]) -> Vec<String> {
        let mut names = Vec::new();
        dxil_records(dxil, |blk, code, ops| {
            if blk == Some(14) && code == 1 && ops.len() > 1 {
                let s: String = ops[1..].iter().map(|&c| c as u8 as char).collect();
                names.push(s);
            } else if blk == Some(17) && code == 19 && !ops.is_empty() {
                let s: String = ops.iter().map(|&c| c as u8 as char).collect();
                names.push(s);
            }
        });
        names
    }

    fn dxil_ands(dxil: &[u8]) -> usize {
        let mut ands = 0;
        dxil_records(dxil, |blk, code, ops| {
            if blk == Some(12) && code == 2 && ops.get(2) == Some(&10) {
                ands += 1;
            }
        });
        ands
    }

    fn emit_lane_number_ps(wave64: bool, lo: bool, hi: bool) -> Vec<u8> {
        let mut words = Vec::new();
        if lo {
            words.extend_from_slice(&vop3(0x365, 4, 193, 128, 128));
        }
        if hi {
            words.extend_from_slice(&vop3(0x366, 4, 193, if lo { 256 + 4 } else { 128 }, 128));
        }
        words.extend_from_slice(&[vop1(0x006, 4, 256 + 4), 0xF800_180F, 0x0404_0404, S_ENDPGM]);
        pixel_test(&words, wave64, Vec::new(), |parts| super::lower(parts).expect("lower").dxil)
    }

    fn pixel_test<T>(
        words: &[u32],
        wave64: bool,
        layout: Vec<RootParam>,
        emit: impl FnOnce(&super::Parts) -> T,
    ) -> T {
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64,
            vgprs: 8,
            layout,
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: Vec::new(),
                input_addr: 0,
                db_shader_control: 0,
                cb_shader_mask: 0xf,
                patches: Vec::new(),
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        let target = super::SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        };
        emit(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: vec![target],
            prims: Vec::new(),
            mesh_stride: 0,
        })
    }

    #[test]
    fn ieee_mode_in_one_pixel_branch_requires_wave_control() {
        use super::{Fixed, IeeeMode};

        const WAIT: u32 = 0xBF80_0007;
        let [set_ieee, _] = set_mode(9, 1, 0);
        let ieee_off = [set_ieee, 0, WAIT];
        for wave64 in [false, true] {
            let lower = |prefix: &[u32], arm: [u32; 3], read_mode: bool, expected: IeeeMode| {
                let mut words = prefix.to_vec();
                for i in 0..3 {
                    words.push(vop1(0x001, i + 1, u16::from(i)));
                }
                words.extend(vop3(0x365, 4, 193, 128, 128));
                let (save, restore) = if wave64 {
                    (0xBE8C_246A, 0xBEFE_040C)
                } else {
                    (0xBE8C_3C6A, 0xBEFE_030C)
                };
                words.extend([0x7D82_088F, save, 0xBF88_0003]);
                words.extend(arm);
                words.push(restore);
                words.extend(vop3(0x157, 4, 257, 258, 259));
                if read_mode {
                    words.extend([0xB906_0241, vop1(0x001, 5, 6)]);
                }
                let export = if read_mode { 0x0504_0504 } else { 0x0404_0404 };
                words.extend([0xF800_180F, export, S_ENDPGM]);
                let layout = vec![RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 3,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                }];
                pixel_test(&words, wave64, layout, |parts| {
                    let fixed = Fixed::new(parts);
                    let join = parts.p.blocks.iter().position(|block| {
                        block.insts.iter().any(|inst| inst.name() == "v_med3_f32")
                    }).expect("join containing MED3");
                    assert_eq!(fixed.float_modes[join].ieee, expected, "guest wave64={wave64}");
                    if expected == IeeeMode::Runtime {
                        assert!(matches!(
                            super::lower_with_ieee(parts, &fixed, &fixed.ieee),
                            Err(crate::ShaderError::Unsupported { what: super::IEEE_WAVE, .. })
                        ));
                    }
                    super::lower(parts).map(|lowered| lowered.dxil)
                })
            };

            let write_on = [set_ieee, 1, WAIT];
            let fallback = lower(&ieee_off, write_on, false, IeeeMode::Runtime)
                .expect("the arithmetic-only pixel shader can fall back");
            let control = lower(&ieee_off, [WAIT; 3], false, IeeeMode::Fixed(false))
                .expect("the IEEE-clear control can be translated");
            assert!(fallback == control, "arithmetic fallback changed for guest wave64={wave64}");
            let exact = lower(&ieee_off, write_on, true, IeeeMode::Runtime);
            assert!(
                matches!(exact, Err(crate::ShaderError::Unsupported {
                    what: super::IEEE_WAVE, ..
                })),
                "guest wave64={wave64}: {exact:?}",
            );
            let unknown = lower(&[], write_on, true, IeeeMode::Unknown);
            assert!(matches!(unknown, Err(crate::ShaderError::Unsupported {
                what: "initial HW_REG_MODE.IEEE", ..
            })), "guest wave64={wave64}: {unknown:?}");
        }
    }

    #[test]
    fn ieee_mode_requires_an_explicit_write_before_exact_readback() {
        for wave64 in [false, true] {
            let lower = |prefix: &[u32]| {
                let mut words = prefix.to_vec();
                words.extend([0xB906_0241, vop1(0x001, 4, 6), 0xF800_180F, 0x0404_0404, S_ENDPGM]);
                pixel_test(&words, wave64, Vec::new(), |parts| {
                    super::lower(parts).map(|lowered| lowered.dxil)
                })
            };
            for prefix in [&[][..], &[0xBA80_0201, 1, 0xBF80_0007][..]] {
                let actual = lower(prefix);
                assert!(
                    matches!(actual, Err(crate::ShaderError::Unsupported {
                        what: "initial HW_REG_MODE.IEEE", ..
                    })),
                    "guest wave64={wave64}: {actual:?}",
                );
            }
            lower(&[0xBA80_0241, 1, 0xBF80_0007]).expect("an exact read after the IEEE write");
        }
    }

    #[test]
    fn a_folded_mesh_keeps_no_unused_thread_id_declaration() {
        use super::super::bitcode::{Attr, Term};
        use super::super::shader::{MESH_FOLDS, Mesh, Shader};
        struct ResetWave(Option<bool>);
        impl Drop for ResetWave {
            fn drop(&mut self) {
                super::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _guard = ResetWave(super::TEST_HOST_WAVE32.replace(Some(true)));
        let mut s = Shader::new(false);
        s.threads = Some([128, 1, 1]);
        s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
        s.outputs.push(super::SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xF,
            half: false,
        });
        let (b, void, i32t) = (s.entry, s.t.void, s.t.i32);
        let (c128, z, zero_f) = (s.m.i32(128), s.m.i32(0), s.m.f32(0));
        s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[c128, c128]);
        let tid = s.op(b, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[z]);
        for col in 0..4u8 {
            let col = s.m.i8(col);
            s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[z, z, col, zero_f, tid]);
        }
        s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[tid, z, z, z]);
        s.m.terminate(b, Term::Ret);
        let folds = MESH_FOLDS.get();
        let mut dxil = s.finish();
        assert_eq!(MESH_FOLDS.get(), folds + 1, "the mesh folds");
        let names = dxil_names(&dxil);
        assert!(names.iter().any(|n| n == "dx.op.flattenedThreadIdInGroup.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.threadIdInGroup.i32"), "{names:?}");
        if let Ok(mut v) = super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()) {
            v.validate(&mut dxil).expect("DXIL validation failed");
        }
    }

    #[test]
    fn fewer_mesh_vertices_are_read() {
        assert_eq!(super::vertices_asked("96"), Some(96));
        for none in ["", "0", "31", "128", "on"] {
            assert_eq!(super::vertices_asked(none), None);
        }
        assert_eq!(super::mesh_vertices(), None);
        let was = super::TEST_MESH_VERTICES.replace(Some(64));
        assert_eq!(super::mesh_vertices(), Some(64));
        super::TEST_MESH_VERTICES.set(was);
    }

    #[test]
    fn mesh_thread_bounds_clamps_maxima_to_the_group_size() {
        use super::super::shader::Mesh;
        let m = Mesh { max_vertices: 256, max_primitives: 128, topology: 2 };
        let fits = |_: Mesh| true;
        let (same, changed) = super::tighten_mesh(m, 64, false, fits);
        assert!(!changed);
        assert_eq!((same.max_vertices, same.max_primitives), (256, 128));
        let (clamped, changed) = super::tighten_mesh(m, 64, true, fits);
        assert!(changed);
        assert_eq!((clamped.max_vertices, clamped.max_primitives), (64, 64));
        let small = Mesh { max_vertices: 32, max_primitives: 16, topology: 2 };
        let (same, changed) = super::tighten_mesh(small, 64, true, fits);
        assert!(changed, "the lowered mesh is recorded for the container");
        assert_eq!((same.max_vertices, same.max_primitives), (32, 16));
        let (over, changed) = super::tighten_mesh(m, 64, false, |_| false);
        assert!(changed);
        assert_eq!((over.max_vertices, over.max_primitives), (64, 64));
        let was = super::TEST_MESH_THREAD_BOUNDS.replace(Some(true));
        assert!(super::mesh_thread_bounds());
        super::TEST_MESH_THREAD_BOUNDS.set(Some(false));
        assert!(!super::mesh_thread_bounds());
        super::TEST_MESH_THREAD_BOUNDS.set(was);
    }

    fn emit_barycentric_ps(with_sv_barycentrics: bool) -> Vec<u8> {
        let words = [
            vop1(0x001, 2, 256),
            0xF800_180F,
            0x0202_0202,
            S_ENDPGM,
        ];
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: Vec::new(),
                input_addr: 1 << 1,
                db_shader_control: 0,
                cb_shader_mask: 0xf,
                patches: Vec::new(),
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        let element = |name: &str, kind, interp, usage| super::SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp,
            row: Some(0),
            col: 0,
            cols: 4,
            usage,
            half: false,
        };
        let was = super::TEST_HOST_BARYCENTRICS.replace(Some(with_sv_barycentrics));
        let lowered = super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: vec![element("TEXCOORD", 0, 2, 1)],
            outputs: vec![element("SV_Target", 16, 0, 15)],
            prims: Vec::new(),
            mesh_stride: 0,
        });
        super::TEST_HOST_BARYCENTRICS.set(was);
        lowered.expect("lower").dxil
    }

    #[test]
    fn a_host_without_sv_barycentrics_reads_the_triangle_middle() {
        let with = emit_barycentric_ps(true);
        let without = emit_barycentric_ps(false);
        let names = |d: &[u8]| dxil_names(d);
        assert!(names(&with).iter().any(|n| n == "dx.op.loadInput.f32"), "{:?}", names(&with));
        assert!(!names(&without).iter().any(|n| n == "dx.op.loadInput.f32"), "{:?}", names(&without));
        let middle = (1.0f32 / 3.0f32).to_bits();
        assert!(dxil_int_constants(&without).contains(&middle), "{:x?}", dxil_int_constants(&without));
        assert!(!dxil_int_constants(&with).contains(&middle), "{:x?}", dxil_int_constants(&with));
    }

    #[test]
    fn an_unsplit_compute_wave_fences_its_lds_accesses_when_asked() {
        let words = [
            0x7E02_0280,
            0x36 << 26 | 0x0D << 18,
            1 << 8 | 1,
            0x36 << 26 | 0x36 << 18,
            2 << 24 | 1,
            S_ENDPGM,
        ];
        let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 16,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 1 << 15 | 2 << 1,
                threads: [4, 8, 1],
            }),
            code,
        };
        let p = ir::build(&native.code, false, 16).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let stage_io = io::raise(&p, &native).unwrap();
        let run = |on: bool| {
            let wave = super::TEST_HOST_WAVE32.replace(Some(true));
            let forms = super::TEST_INTEL_FORMS
                .replace(Some(if on { super::INTEL_LDS_FENCE } else { 0 }));
            let lowered = super::lower(&super::Parts {
                native: &native,
                p: &p,
                st: &st,
                io: &stage_io,
                res: &res,
                inputs: vec![],
                outputs: vec![],
                prims: vec![],
                mesh_stride: 0,
            });
            super::TEST_INTEL_FORMS.set(forms);
            super::TEST_HOST_WAVE32.set(wave);
            lowered.expect("a 32-lane LDS program lowers")
        };
        assert_eq!(run(true).lds_fences, 2, "the write and the read each take a fence");
        assert_eq!(run(false).lds_fences, 0, "no fence when the form is off");
    }

    #[test]
    fn wave32_pixel_lane_number_stays_in_the_console_wave() {
        let ands = |wave64, lo, hi| dxil_ands(&emit_lane_number_ps(wave64, lo, hi));
        let (wave32, wave64) = (ands(false, true, false), ands(true, true, false));
        assert_eq!(wave32, wave64 + 1, "`and`s, low half: wave32 {wave32}, wave64 {wave64}");
        let (wave32, wave64) = (ands(false, false, true), ands(true, false, true));
        assert_eq!(wave32, 0, "`and`s, high half: wave32 {wave32}, wave64 {wave64}");
        let names = |wave64| dxil_names(&emit_lane_number_ps(wave64, false, true));
        assert!(!names(false).iter().any(|n| n.contains("waveGetLaneIndex")), "wave32 high half reads no lane");
        assert!(names(true).iter().any(|n| n.contains("waveGetLaneIndex")), "wave64 high half reads the lane");
        let (wave32, wave64) = (ands(false, true, true), ands(true, true, true));
        assert_eq!(wave32, wave64 + 1, "`and`s, the pair: wave32 {wave32}, wave64 {wave64}");
    }

    fn emit_interp_f16_ps(opsel: u8, clamp: bool, omod: u8) -> Vec<u8> {
        let mut words = vec![vop1(0x001, 3, 256 + 1)];
        words.extend_from_slice(&vop3(0x342, 2, 0, 256, 0));
        let mut p2 = vop3(0x35a, 3, 0, 256 + 1, 256 + 2);
        p2[0] |= u32::from(clamp) << 15 | u32::from(opsel & 0xF) << 11;
        p2[1] |= u32::from(omod & 3) << 27;
        words.extend_from_slice(&p2);
        words.extend_from_slice(&[0xF800_180F, 0x0303_0303, S_ENDPGM]);
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: vec![crate::native::PsInput {
                    usage: crate::native::Usage::Generic,
                    row: 0,
                    mask: 1,
                    attr: 0,
                    flat: false,
                    fp16: true,
                    pack2: false,
                    row2: 0,
                }],
                input_addr: 1 << 1,
                db_shader_control: 0,
                cb_shader_mask: 0xf,
                patches: Vec::new(),
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        let element = |name: &str, kind, interp, usage| super::SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp,
            row: Some(0),
            col: 0,
            cols: 4,
            usage,
            half: false,
        };
        let lowered = super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: vec![element("TEXCOORD", 0, 2, 1)],
            outputs: vec![element("SV_Target", 16, 0, 15)],
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        lowered.dxil
    }

    fn dxil_int_constants(dxil: &[u8]) -> Vec<u32> {
        let mut ks = Vec::new();
        dxil_records(dxil, |blk, code, ops| {
            if blk == Some(11) && code == 4 && !ops.is_empty() {
                let v = ops[0] >> 1;
                ks.push(if ops[0] & 1 != 0 { v.wrapping_neg() } else { v } as u32);
            }
        });
        ks
    }

    fn dxil_binops(dxil: &[u8], op: u64) -> usize {
        let mut n = 0;
        dxil_records(dxil, |blk, code, ops| n += usize::from(blk == Some(12) && code == 2 && ops.get(2) == Some(&op)));
        n
    }

    fn dxil_calls(dxil: &[u8]) -> usize {
        let mut n = 0;
        dxil_records(dxil, |blk, code, _| n += usize::from(blk == Some(12) && code == 34));
        n
    }

    fn stored_constants(body: &[u32]) -> Vec<u32> {
        dxil_int_constants(&emit_image_load_cs(body))
    }

    #[test]
    fn a_64_bit_operand_reads_an_inline_float_as_a_double() {
        const fn s_mov_b64(sdst: u8, src0: u8) -> u32 {
            0xBE80_0000 | (sdst as u32) << 16 | 0x04 << 8 | src0 as u32
        }
        const ONE: u8 = 242;
        let high = stored_constants(&[s_mov_b64(12, ONE), vop1(0x001, 0, 13)]);
        assert!(high.contains(&0x3FF0_0000), "s13 of 1.0: {high:x?}");
        assert!(!high.contains(&0x3F80_0000), "s13 of 1.0: {high:x?}");
        let low = stored_constants(&[s_mov_b64(12, ONE), vop1(0x001, 0, 12)]);
        assert!(!low.contains(&0x3F80_0000), "s12 of 1.0: {low:x?}");
        let [lo, hi] = vop3(0x2FF, 6, 128, u16::from(ONE), 0);
        let vector = stored_constants(&[lo, hi, vop1(0x001, 0, 256 + 7)]);
        assert!(vector.contains(&0x3FF0_0000), "v7 of 1.0: {vector:x?}");
        let minus = stored_constants(&[s_mov_b64(12, 193), vop1(0x001, 0, 13)]);
        assert!(minus.contains(&u32::MAX), "s13 of -1: {minus:x?}");
    }

    #[test]
    fn inline_doubles_are_the_hardware_bits() {
        let doubles = [0.5f64, -0.5, 1.0, -1.0, 2.0, -2.0, 4.0, -4.0];
        for (c, d) in (240u8..).zip(doubles) {
            assert_eq!(super::inline64(c), Some(d.to_bits()), "inline {c}");
        }
        assert_eq!(super::inline64(248), Some(0x3FC4_5F30_6DC9_C882));
        let nearest = (1.0 / std::f64::consts::TAU).to_bits();
        assert_eq!(super::inline64(248).map(|b| b + 1), Some(nearest));
        assert_eq!(super::inline64(128), Some(0));
        assert_eq!(super::inline64(192), Some(64));
        assert_eq!(super::inline64(208), Some(u64::MAX - 15));
        assert_eq!(super::inline64(255), None);
    }

    #[test]
    fn interp_p2_f16_op_sel_writes_the_high_half_and_keeps_the_low() {
        let (low, high) = (emit_interp_f16_ps(0, false, 0), emit_interp_f16_ps(8, false, 0));
        assert_ne!(low, high, "op_sel[3] changes nothing");
        let (kl, kh) = (dxil_int_constants(&low), dxil_int_constants(&high));
        assert!(kl.contains(&0xFFFF_0000), "low: {kl:x?}");
        assert!(!kh.contains(&0xFFFF_0000), "high: {kh:x?}");
        assert!(kh.contains(&0xFFFF) && kh.contains(&16), "high: {kh:x?}");
        let shl = |d: &[u8]| dxil_binops(d, 7);
        assert_eq!(shl(&high), shl(&low) + 1, "`shl`s: high {}, low {}", shl(&high), shl(&low));
    }

    #[test]
    fn a_16_bit_integer_operand_reads_an_inline_float_as_its_f32_bits() {
        const V_ADD_NC_U16: u16 = 0x303;
        const ONE: u16 = 242;
        let low = dxil_int_constants(&emit_image_load_cs(&vop3(V_ADD_NC_U16, 0, ONE, 128, 0)));
        assert!(!low.contains(&0x3C00), "low half of 1.0: {low:x?}");
        let [lo, hi] = vop3(V_ADD_NC_U16, 0, ONE, 128, 0);
        let high = dxil_int_constants(&emit_image_load_cs(&[lo | 1 << 11, hi]));
        assert!(high.contains(&0x3F80), "high half of 1.0: {high:x?}");
    }

    #[test]
    fn a_cvt_of_a_16_bit_integer_reads_an_inline_float_as_its_f32_bits() {
        const V_CVT_F16_U16: u16 = 0x050;
        const V_CVT_F16_I16: u16 = 0x051;
        const ONE: u16 = 242;
        for op in [V_CVT_F16_U16, V_CVT_F16_I16] {
            let ks = dxil_int_constants(&emit_image_load_cs(&[vop1(op, 0, ONE)]));
            assert!(ks.contains(&0x3F80_0000), "op {op:#x}: {ks:x?}");
            assert!(!ks.contains(&0x3C00), "op {op:#x}: {ks:x?}");
        }
    }

    #[test]
    fn interp_p2_f16_clamp_and_omod_apply_before_the_rounding() {
        let plain = emit_interp_f16_ps(0, false, 0);
        let clamped = emit_interp_f16_ps(0, true, 0);
        assert!(!dxil_names(&plain).iter().any(|n| n == "dx.op.unary.f32"));
        assert!(dxil_names(&clamped).iter().any(|n| n == "dx.op.unary.f32"));
        assert_eq!(dxil_calls(&clamped), dxil_calls(&plain) + 1);
        let doubled = emit_interp_f16_ps(0, false, 1);
        assert_eq!(dxil_binops(&doubled, 2), dxil_binops(&plain, 2) + 1);
        let both = emit_interp_f16_ps(8, true, 0);
        assert_eq!(dxil_calls(&both), dxil_calls(&plain) + 1);
        assert!(!dxil_int_constants(&both).contains(&0xFFFF_0000));
    }

    #[test]
    fn int_image_load_emits_texture_load_i32() {
        let names = dxil_names(&emit_image_load_cs(&[vop1(0x006, 0, 256 + 5)]));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
        assert!(names.iter().any(|n| n == "dx.types.ResRet.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
    }

    #[test]
    fn int_image_load_signed_cvt_emits_texture_load_i32() {
        let names = dxil_names(&emit_image_load_cs(&[vop1(0x005, 0, 256 + 5)]));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
    }

    #[test]
    fn int_image_load_mip_emits_texture_load_i32() {
        let names = dxil_names(&emit_image_load_cs_with(
            image_load_mip_2d(5, 1, 16, 1),
            &[vop1(0x006, 0, 256 + 5)],
        ));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
    }

    #[test]
    fn int_image_load_sparse_dmask_emits_texture_load_i32() {
        let names = dxil_names(&emit_image_load_cs_with(
            image_load_2d(5, 1, 16, 0xA),
            &[vop2(0x25, 0, 6, 256 + 5)],
        ));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
    }

    #[test]
    fn int_image_load_through_bitwise_mask_emits_texture_load_i32() {
        let names = dxil_names(&emit_image_load_cs(&[
            vop2(0x1b, 6, 5, 255),
            0xff,
            vop1(0x006, 0, 256 + 6),
        ]));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
    }

    #[test]
    fn int_image_load_through_permlanex16_wave_or_emits_texture_load_i32() {
        let mut body = vec![vop2(0x1c, 6, 3, 256 + 5)];
        body.extend_from_slice(&vop3(0x378, 7, 256 + 6, 128, 128));
        body.push(vop2(0x1c, 6, 6, 256 + 7));
        body.extend_from_slice(&vop3(0x360, 2, 256 + 6, 128, 0));
        body.push(s_cmp_eq_u32(2, 128));
        body.push(vop1(0x006, 0, 2));
        let names = dxil_names(&emit_image_load_cs(&body));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
    }

    #[test]
    fn int_image_load_through_branch_phi_emits_texture_load_i32() {
        let names = dxil_names(&emit_image_load_cs(&[
            s_cmp_eq_u32(0, 128),
            s_cbranch_scc0(1),
            vop1(0x001, 5, 256 + 3),
            vop1(0x006, 0, 256 + 5),
        ]));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
    }

    #[test]
    fn float_image_load_stays_texture_load_f32() {
        let names = dxil_names(&emit_image_load_cs(&[vop2(0x03, 0, 3, 256 + 5)]));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
    }

    #[test]
    fn float_abs_bit_hack_stays_texture_load_f32() {
        let names = dxil_names(&emit_image_load_cs(&[
            vop2(0x1b, 6, 5, 255),
            0x7fff_ffff,
            vop2(0x03, 0, 3, 256 + 6),
        ]));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
    }

    #[test]
    fn float_bfi_and_or_sign_ops_stay_texture_load_f32() {
        let mut bfi_body = Vec::new();
        bfi_body.extend_from_slice(&vop3(0x14a, 6, 255, 256 + 5, 256 + 3));
        bfi_body.push(0x7fff_ffff);
        bfi_body.push(vop2(0x03, 0, 4, 256 + 6));
        let names = dxil_names(&emit_image_load_cs(&bfi_body));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");

        let mut and_or_body = Vec::new();
        and_or_body.extend_from_slice(&vop3(0x371, 6, 256 + 5, 255, 256 + 3));
        and_or_body.push(0x7fff_ffff);
        and_or_body.push(vop2(0x03, 0, 4, 256 + 6));
        let names = dxil_names(&emit_image_load_cs(&and_or_body));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
    }

    #[test]
    fn mixed_shift_and_float_stays_texture_load_f32() {
        let names = dxil_names(&emit_image_load_cs(&[
            vop2(0x16, 6, 5, 128 + 16),
            vop2(0x03, 0, 6, 256 + 5),
        ]));
        assert!(names.iter().any(|n| n == "dx.op.textureLoad.f32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureLoad.i32"), "{names:?}");
    }

    #[test]
    fn v_mov_b32_abs_neg_uses_bitwise_mask_without_float_unary_abs() {
        let w0 = (0x35u32 << 26) | (0x181u32 << 16) | (1u32 << 8) | 0u32;
        let w1 = (1u32 << 29) | (256 + 5);
        let names = dxil_names(&emit_image_load_cs(&[w0, w1]));
        assert!(
            !names.iter().any(|n| n == "dx.op.unary.f32"),
            "bitwise abs/neg on v_mov_b32 must not emit float Fabs: {names:?}"
        );
    }

    #[test]
    fn v_cvt_rpi_i32_f32_lowers_cleanly_with_floor_and_frac_compare() {
        let names = dxil_names(&emit_image_load_cs(&[vop1(0x0c, 0, 256 + 5)]));
        assert!(
            names.iter().any(|n| n == "dx.op.unary.f32"),
            "v_cvt_rpi_i32_f32 should emit floor (dx.op.unary.f32): {names:?}"
        );
    }

    #[test]
    fn lane_uniform_rejects_v_fmac_with_per_lane_accumulator() {
        let mov_uniform = vop1(0x001, 1, 242);
        let fmac = vop2(0x2b, 0, 1, 242);
        let bytes: Vec<u8> = [mov_uniform, fmac, S_ENDPGM]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let program = crate::ir::build(&bytes, true, 8).expect("ir");
        let st = crate::structure::structure(&program).expect("structure");
        let all = vec![true; program.blocks.len()];
        let uniform = super::lane_uniform(&program, &st, &all);
        let mov_val = program.blocks[0].insts[0].writes[0].1;
        let fmac_val = program.blocks[0].insts[1].writes[0].1;
        assert!(uniform.contains(&mov_val), "v_mov_b32 of constant should be uniform");
        assert!(
            !uniform.contains(&fmac_val),
            "v_fmac_f32 reading per-lane accumulator v0 must not be marked uniform"
        );
    }

    #[test]
    fn memory_fault_ring_urem_is_hoisted_into_cold_missing_page_branch() {
        let global_load: [u32; 2] = [0x37 << 26 | 0x0C << 18 | 2 << 14, 0x7D << 16 | 1];
        let mut dxil = emit_image_load_cs(&global_load);
        #[cfg(windows)]
        if let Some(path) = crate::emit::validator::Validator::default_path()
            && let Ok(mut val) = crate::emit::validator::Validator::load(Some(&path))
        {
            assert!(val.validate(&mut dxil).is_ok(), "hoisted memory() DXIL must validate");
        }

        let mut blocks: Vec<(usize, Option<Vec<u64>>)> = vec![(0, None)];
        dxil_records(&dxil, |blk, code, ops| {
            if blk != Some(12) {
                return;
            }
            if code == 2 && ops.get(2) == Some(&5) {
                blocks.last_mut().unwrap().0 += 1;
            } else if code == 10 || code == 11 {
                if code == 11 {
                    blocks.last_mut().unwrap().1 = Some(ops.to_vec());
                }
                blocks.push((0, None));
            }
        });
        if blocks.last().is_some_and(|&(u, ref br)| u == 0 && br.is_none()) {
            blocks.pop();
        }

        assert_eq!(blocks[0].0, 0, "hot entry block must contain zero URem: {blocks:?}");
        let cond_br = blocks[0]
            .1
            .as_deref()
            .expect("entry block must end with conditional branch to cold fault block");
        assert_eq!(cond_br.len(), 3, "expected conditional branch [then, else, cond]: {cond_br:?}");
        let (cold_bb, hot_merge_bb) = (cond_br[0] as usize, cond_br[1] as usize);
        assert_eq!(
            blocks[cold_bb].0, 1,
            "cold missing-page block {cold_bb} must contain the fault-ring URem: {blocks:?}"
        );
        assert_eq!(
            blocks[hot_merge_bb].0, 0,
            "hot non-faulting continuation block {hot_merge_bb} must contain zero URem: {blocks:?}"
        );
        let total_urems: usize = blocks.iter().map(|b| b.0).sum();
        assert_eq!(total_urems, 1, "expected exactly 1 URem total across the shader: {blocks:?}");
    }

    #[test]
    fn cmp_class_const_lowering_shrinks_and_validates() {
        let v_cndmask = vop2(0x01, 0, 128, 1);
        let mut const_body = Vec::new();
        const_body.extend_from_slice(&vop3(0x088, 106, 256 + 1, 0xFF, 0));
        const_body.push(0x1F8);
        const_body.push(v_cndmask);

        let mut dyn_body = Vec::new();
        dyn_body.extend_from_slice(&vop3(0x088, 106, 256 + 1, 256 + 2, 0));
        dyn_body.push(v_cndmask);

        let mut dx_const = emit_image_load_cs(&const_body);
        let dx_dyn = emit_image_load_cs(&dyn_body);
        assert!(
            binops(&dx_const) + 5 < binops(&dx_dyn),
            "constant v_cmp_class_f32 should emit far fewer binops: const={} dyn={}",
            binops(&dx_const),
            binops(&dx_dyn)
        );
        #[cfg(windows)]
        if let Some(path) = crate::emit::validator::Validator::default_path()
            && let Ok(mut val) = crate::emit::validator::Validator::load(Some(&path))
        {
            assert!(val.validate(&mut dx_const).is_ok(), "fast cmp_class DXIL must validate");
        }
    }

    #[test]
    fn trunc24_narrows_unsigned_with_single_and_and_folds_constants() {
        let u24_dyn = [vop2(0x0B, 0, 2, 256 + 1)];
        let u24_lit = [vop2(0x0B, 0, 1, 0xFF), 0xFF80_1234];
        let i24_lit = [vop2(0x09, 0, 1, 0xFF), 0x0080_0000];
        let mad_u24 = vop3(0x143, 0, 256 + 1, 256 + 2, 256 + 3);
        let mad_i24 = vop3(0x142, 0, 256 + 1, 256 + 2, 256 + 3);

        let dx_u24_dyn = emit_image_load_cs(&u24_dyn);
        let dx_u24_lit = emit_image_load_cs(&u24_lit);
        let dx_i24_lit = emit_image_load_cs(&i24_lit);
        let dx_mad_u24 = emit_image_load_cs(&mad_u24);
        let dx_mad_i24 = emit_image_load_cs(&mad_i24);

        let count_op = |dxil: &[u8], op: u64| {
            let mut n = 0;
            dxil_records(dxil, |blk, code, ops| {
                n += usize::from(blk == Some(12) && code == 2 && ops.get(2) == Some(&op));
            });
            n
        };
        let int_consts = |dxil: &[u8]| {
            let mut ks = Vec::new();
            dxil_records(dxil, |blk, code, ops| {
                if blk == Some(11) && code == 4 && !ops.is_empty() {
                    let v = ops[0] >> 1;
                    ks.push(if ops[0] & 1 != 0 { v.wrapping_neg() } else { v } as u32);
                }
            });
            ks
        };

        assert!(int_consts(&dx_u24_dyn).contains(&0x00FF_FFFF));
        assert!(int_consts(&dx_mad_u24).contains(&0x00FF_FFFF));
        assert!(
            binops(&dx_u24_lit) < binops(&dx_u24_dyn),
            "literal u24 operand should fold with fewer binops: lit={} dyn={}",
            binops(&dx_u24_lit),
            binops(&dx_u24_dyn)
        );
        assert!(int_consts(&dx_u24_lit).contains(&0x0080_1234));
        assert!(int_consts(&dx_i24_lit).contains(&0xFF80_0000));
        assert!(count_op(&dx_mad_i24, 9) >= 2);

        #[cfg(windows)]
        if let Some(path) = crate::emit::validator::Validator::default_path()
            && let Ok(mut val) = crate::emit::validator::Validator::load(Some(&path))
        {
            for mut dx in [dx_u24_dyn, dx_u24_lit, dx_i24_lit, dx_mad_u24, dx_mad_i24] {
                assert!(val.validate(&mut dx).is_ok(), "24-bit narrowed DXIL must validate");
            }
        }
    }

    const fn image_store_2d(vdata: u8, vaddr: u8, srsrc: u8, dmask: u8) -> [u32; 2] {
        [
            0x3C << 26 | 1 << 3 | (dmask as u32 & 0xF) << 8 | 0x08 << 18,
            ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    fn with_int_image_store<T>(on: bool, f: impl FnOnce() -> T) -> T {
        let old = super::TEST_INT_IMAGE_STORE.with(|c| c.replace(Some(on)));
        let out = f();
        super::TEST_INT_IMAGE_STORE.with(|c| c.set(old));
        out
    }

    fn constant_layout() -> Vec<RootParam> {
        vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 4,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }]
    }

    fn table_param(user_data: u8, slot: u8) -> RootParam {
        RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data,
            slot,
        }
    }

    fn used(kind: ResourceType, user_data: u8, slot: u8) -> UsedResource {
        UsedResource {
            kind,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data,
            slot,
        }
    }

    fn lower_store_cs(words: Vec<u32>, layout: Vec<RootParam>, used: Vec<UsedResource>, vgprs: u16, rsrc2: u32) -> Vec<u8> {
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs,
            layout,
            used,
            io: StageIo::Cs(ComputeIo { rsrc2, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower")
        .dxil
    }

    fn emit_image_store_cs(setup: &[u32]) -> Vec<u8> {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx8(16, 4));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, i as u16));
        }
        words.extend_from_slice(setup);
        words.extend_from_slice(&image_store_2d(4, 1, 16, 0xF));
        words.push(S_ENDPGM);
        let mut layout = constant_layout();
        layout.push(table_param(4, 1));
        lower_store_cs(words, layout, vec![used(ResourceType::Uav, 4, 1)], 8, 5 << 1)
    }

    fn emit_multi_image_store_cs(stores: usize, add_float_veto: bool) -> Vec<u8> {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx8(16, 4));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, i as u16));
        }
        for _ in 0..stores {
            words.push(vop2(0x1c, 4, 2, 256 + 1));
            words.push(vop1(0x001, 5, 256 + 4));
            words.push(vop1(0x001, 6, 256 + 4));
            words.push(vop1(0x001, 7, 256 + 4));
            words.extend_from_slice(&image_store_2d(4, 1, 16, 0xF));
        }
        if add_float_veto {
            words.push(vop2(0x03, 4, 2, 256 + 1));
            words.push(vop1(0x001, 5, 256 + 4));
            words.push(vop1(0x001, 6, 256 + 4));
            words.push(vop1(0x001, 7, 256 + 4));
            words.extend_from_slice(&image_store_2d(4, 1, 16, 0xF));
        }
        words.push(S_ENDPGM);
        let mut layout = constant_layout();
        layout.push(table_param(4, 1));
        lower_store_cs(words, layout, vec![used(ResourceType::Uav, 4, 1)], 8, 5 << 1)
    }

    fn emit_two_param_image_cs(second_is_float_uav_store: bool) -> Vec<u8> {
        let mut words = vec![s_mov_b32(5, 0x80), s_mov_b32(7, 0x80)];
        words.extend_from_slice(&s_load_dwordx8(16, 4));
        words.extend_from_slice(&s_load_dwordx8(24, 6));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, i as u16));
        }
        words.push(vop2(0x1c, 4, 2, 256 + 1));
        words.push(vop1(0x001, 5, 256 + 4));
        words.push(vop1(0x001, 6, 256 + 4));
        words.push(vop1(0x001, 7, 256 + 4));
        words.extend_from_slice(&image_store_2d(4, 1, 16, 0xF));
        if second_is_float_uav_store {
            words.push(vop2(0x03, 4, 2, 256 + 1));
            words.push(vop1(0x001, 5, 256 + 4));
            words.push(vop1(0x001, 6, 256 + 4));
            words.push(vop1(0x001, 7, 256 + 4));
            words.extend_from_slice(&image_store_2d(4, 1, 24, 0xF));
        } else {
            words.push(0x3C << 26 | 1 << 3 | 0xF << 8);
            words.push(((24u32 >> 2) & 0x1F) << 16 | 8 << 8 | 1);
            words.push(vop2(0x03, 8, 8, 256 + 9));
        }
        words.push(S_ENDPGM);
        let mut layout = constant_layout();
        layout.push(table_param(4, 1));
        layout.push(table_param(6, 2));
        let second = if second_is_float_uav_store { ResourceType::Uav } else { ResourceType::Srv };
        lower_store_cs(words, layout, vec![used(ResourceType::Uav, 4, 1), used(second, 6, 2)], 12, 7 << 1)
    }

    #[test]
    fn packed_word_image_store_emits_texture_store_i32_only_when_enabled() {
        let setup = [
            vop2(0x1c, 4, 2, 256 + 1),
            vop1(0x001, 5, 256 + 4),
            vop1(0x001, 6, 256 + 4),
            vop1(0x001, 7, 256 + 4),
        ];
        let on = with_int_image_store(true, || dxil_names(&emit_image_store_cs(&setup)));
        assert!(on.iter().any(|n| n == "dx.op.textureStore.i32"), "{on:?}");
        assert!(!on.iter().any(|n| n == "dx.op.textureStore.f32"), "{on:?}");
        let off = with_int_image_store(false, || dxil_names(&emit_image_store_cs(&setup)));
        assert!(off.iter().any(|n| n == "dx.op.textureStore.f32"), "{off:?}");
        assert!(!off.iter().any(|n| n == "dx.op.textureStore.i32"), "{off:?}");
    }

    #[test]
    fn regular_float_image_store_stays_texture_store_f32() {
        let setup = [
            vop2(0x03, 4, 2, 256 + 1),
            vop1(0x001, 5, 256 + 4),
            vop1(0x001, 6, 256 + 4),
            vop1(0x001, 7, 256 + 4),
        ];
        let names = with_int_image_store(true, || dxil_names(&emit_image_store_cs(&setup)));
        assert!(names.iter().any(|n| n == "dx.op.textureStore.f32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureStore.i32"), "{names:?}");
    }

    #[test]
    fn multi_store_packed_word_scales_and_honors_float_veto() {
        let names = with_int_image_store(true, || dxil_names(&emit_multi_image_store_cs(128, false)));
        assert!(names.iter().any(|n| n == "dx.op.textureStore.i32"), "{names:?}");
        assert!(!names.iter().any(|n| n == "dx.op.textureStore.f32"), "{names:?}");
        let vetoed = with_int_image_store(true, || dxil_names(&emit_multi_image_store_cs(64, true)));
        assert!(vetoed.iter().any(|n| n == "dx.op.textureStore.f32"), "{vetoed:?}");
        assert!(!vetoed.iter().any(|n| n == "dx.op.textureStore.i32"), "{vetoed:?}");
    }

    #[test]
    fn cross_parameter_float_uav_store_vetoes_but_cross_parameter_srv_does_not() {
        let vetoed = with_int_image_store(true, || dxil_names(&emit_two_param_image_cs(true)));
        assert!(vetoed.iter().any(|n| n == "dx.op.textureStore.f32"), "{vetoed:?}");
        assert!(!vetoed.iter().any(|n| n == "dx.op.textureStore.i32"), "{vetoed:?}");
        let preserved = with_int_image_store(true, || dxil_names(&emit_two_param_image_cs(false)));
        assert!(preserved.iter().any(|n| n == "dx.op.textureStore.i32"), "{preserved:?}");
        assert!(!preserved.iter().any(|n| n == "dx.op.textureStore.f32"), "{preserved:?}");
    }
}

#[cfg(test)]
mod walked_tests {
    use super::{MAX_KNOWN, Walked};
    use crate::ir::Value;
    use std::collections::HashMap;

    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn walked_is_the_subset_test_of_every_list_kept() {
        let mut state = 0x2545_F491_4F6C_DD1D;
        let mut walked = Walked::default();
        let mut lists: HashMap<Value, Vec<Vec<(u32, bool)>>> = HashMap::new();
        let (mut new, mut old) = (0, 0);
        for _ in 0..20_000 {
            let v = Value(next(&mut state) as u32 % 64);
            let r = next(&mut state) as usize;
            let len = if r.is_multiple_of(64) { 0 } else { 1 + r % MAX_KNOWN };
            let known: Vec<(u32, bool)> = (0..len)
                .map(|_| {
                    let r = next(&mut state);
                    (r as u32 % 8, r >> 32 & 1 != 0)
                })
                .collect();
            let done = lists.entry(v).or_default();
            let expected = !done.iter().any(|d| d.iter().all(|c| known.contains(c)));
            if expected {
                done.push(known.clone());
                new += 1;
            } else {
                old += 1;
            }
            assert_eq!(walked.first(v, &known), expected, "{v:?} {known:?}");
        }
        assert!(new > 100 && old > 100, "{new} new, {old} old");
    }

    #[test]
    fn walked_takes_a_set() {
        let mut walked = Walked::default();
        assert!(walked.first(Value(1), &[(3, true), (1, false)]));
        assert!(!walked.first(Value(1), &[(1, false), (3, true), (1, false)]));
        assert!(!walked.first(Value(1), &[(1, false), (2, true), (3, true)]));
        assert!(walked.first(Value(2), &[(1, false), (3, true)]));
        assert!(walked.first(Value(1), &[(3, true)]));
        assert!(!walked.first(Value(1), &[(3, true), (0, true)]));
        assert!(walked.first(Value(1), &[]));
        assert!(!walked.first(Value(1), &[(0, false)]));
    }
}

#[cfg(test)]
mod norm_quotient_tests {
    use super::norm_quotient_consts;

    #[test]
    fn norm_quotient_exact_product_split_is_bit_exact_for_all_widths_2_to_16() {
        let mut checked = 0usize;
        for w in 2..=16u32 {
            let d = (1u64 << w) - 1;
            let (hi_bits, lo_bits) = norm_quotient_consts(w);
            let hi = f32::from_bits(hi_bits);
            let lo = f32::from_bits(lo_bits);
            for a in 0..=d {
                let fa = a as f32;
                let exact = ((a as f64) / (d as f64)) as f32;
                let fused = fa.mul_add(hi, fa * lo);
                let unfused = (fa * hi) + (fa * lo);
                assert_eq!(
                    fused.to_bits(),
                    exact.to_bits(),
                    "w={w} a={a} fused mismatch: got {:#010x}, want {:#010x}",
                    fused.to_bits(),
                    exact.to_bits()
                );
                assert_eq!(
                    unfused.to_bits(),
                    exact.to_bits(),
                    "w={w} a={a} unfused mismatch: got {:#010x}, want {:#010x}",
                    unfused.to_bits(),
                    exact.to_bits()
                );
                if a > 0 {
                    let nfa = -(a as f32);
                    let nexact = -exact;
                    assert_eq!(nfa.mul_add(hi, nfa * lo).to_bits(), nexact.to_bits());
                    assert_eq!(((nfa * hi) + (nfa * lo)).to_bits(), nexact.to_bits());
                }
                checked += 1;
            }
        }
        assert_eq!(checked, 131_068);
    }
}

#[cfg(test)]
mod rdna_float_tests {
    use super::{
        RDNA_FLOAT_ALL, RDNA_FLOAT_FRACT, RDNA_FLOAT_LEGACY, RDNA_FLOAT_MAX_MIN, RDNA_FLOAT_MED3, parse_rdna_float,
        rdna_float_for_host, set_test_rdna_float,
    };
    use crate::native::{ComputeIo, HwStage, NativeProgram, RootParam, RootType, StageIo};
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    const fn vop2(op: u8, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
        (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    const fn vop3_med3(vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
        [
            0x35 << 26 | 0x157 << 16 | vdst as u32,
            (src2 as u32) << 18 | (src1 as u32) << 9 | (src0 as u32),
        ]
    }

    fn listing_with(bits: u32, body: &[u32]) -> String {
        let mut words = vec![
            vop1(0x001, 1, 0),
            vop1(0x001, 2, 1),
        ];
        words.extend_from_slice(body);
        words.extend([
            vop1(0x001, 0, 2),
            vop1(0x001, 1, 3),
            vop1(0x001, 4, 256 + 3),
            0xDC00_8000 | 0x1C << 18,
            125 << 16 | 4 << 8,
            S_ENDPGM,
        ]);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 4 << 1, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        struct Reset(Option<u32>);
        impl Drop for Reset {
            fn drop(&mut self) {
                set_test_rdna_float(self.0);
            }
        }
        let _reset = Reset(set_test_rdna_float(Some(bits)));
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        super::super::shader::LISTING.with(|l| l.take())
    }

    fn select_count(listing: &str) -> usize {
        listing.matches("Select(").count()
    }

    #[test]
    fn rdna_float_switch_values_and_amd_gate() {
        assert_eq!(parse_rdna_float(None), 0);
        assert_eq!(parse_rdna_float(Some("")), 0);
        assert_eq!(parse_rdna_float(Some(" 0 ")), 0);
        assert_eq!(parse_rdna_float(Some("off")), 0);
        assert_eq!(parse_rdna_float(Some("1")), RDNA_FLOAT_ALL);
        assert_eq!(parse_rdna_float(Some("ON")), RDNA_FLOAT_ALL);
        assert_eq!(parse_rdna_float(Some("5")), 5);
        assert_eq!(parse_rdna_float(Some("0x9")), 9);
        assert_eq!(parse_rdna_float(Some("0Xf")), RDNA_FLOAT_ALL);
        assert_eq!(parse_rdna_float(Some("255")), RDNA_FLOAT_ALL);
        assert_eq!(parse_rdna_float(Some("bogus")), 0);
        assert_eq!(rdna_float_for_host(false, RDNA_FLOAT_ALL), 0);
        assert_eq!(rdna_float_for_host(true, RDNA_FLOAT_ALL), RDNA_FLOAT_ALL);
        assert_eq!(rdna_float_for_host(true, 0x1f), RDNA_FLOAT_ALL);
    }

    #[test]
    fn rdna_float_bits_each_change_only_their_own_form() {
        let max = [vop2(0x10, 3, 2, 256 + 1)];
        let fract = [vop1(0x020, 3, 256 + 1)];
        let med3 = vop3_med3(3, 256 + 1, 128, 242);
        let legacy = [vop2(0x07, 3, 2, 244)];

        let base = listing_with(0, &max);
        let on = listing_with(RDNA_FLOAT_MAX_MIN, &max);
        assert_ne!(base, on);
        assert!(on.len() < base.len(), "max/min form must be shorter: {} vs {}", on.len(), base.len());
        assert_eq!(listing_with(RDNA_FLOAT_MED3 | RDNA_FLOAT_FRACT | RDNA_FLOAT_LEGACY, &max), base);

        let base = listing_with(0, &fract);
        let on = listing_with(RDNA_FLOAT_FRACT, &fract);
        assert_ne!(base, on);
        assert_eq!(select_count(&on), 0);
        assert!(select_count(&base) > 0);
        assert!(on.len() < base.len());
        assert_eq!(listing_with(RDNA_FLOAT_MAX_MIN | RDNA_FLOAT_MED3 | RDNA_FLOAT_LEGACY, &fract), base);

        let base = listing_with(0, &med3);
        let on = listing_with(RDNA_FLOAT_MED3, &med3);
        assert_ne!(base, on);
        assert!(on.len() < base.len());
        assert_eq!(listing_with(RDNA_FLOAT_MAX_MIN | RDNA_FLOAT_FRACT | RDNA_FLOAT_LEGACY, &med3), base);
        let dyn_med3 = vop3_med3(3, 256 + 1, 256 + 2, 128);
        assert_eq!(listing_with(0, &dyn_med3), listing_with(RDNA_FLOAT_MED3, &dyn_med3));

        let base = listing_with(0, &legacy);
        let on = listing_with(RDNA_FLOAT_LEGACY, &legacy);
        if base != on {
            assert!(on.len() <= base.len());
        }
        assert_eq!(listing_with(RDNA_FLOAT_MAX_MIN | RDNA_FLOAT_MED3 | RDNA_FLOAT_FRACT, &legacy), base);
    }
}

#[cfg(test)]
mod scalar_scc_tests {
    use crate::native::{ComputeIo, HwStage, NativeProgram, RootParam, RootType, StageIo};
    use crate::{io, ir, resource, structure};

    const S_ADD_I32: u32 = 0x02;
    const S_SUB_I32: u32 = 0x03;
    const S_ADDK_I32: u32 = 0x0f;
    const S_MOV_B32: u32 = 0xBE80_0300;
    const LITERAL: u32 = 255;
    const ONE: u32 = 129;
    const ZERO: u32 = 128;

    const fn sop2(opcode: u32, dst: u32, src0: u32, src1: u32) -> u32 {
        0x8000_0000 | opcode << 23 | dst << 16 | src1 << 8 | src0
    }

    fn listing(make: &[u32]) -> String {
        let mut words = make.to_vec();
        words.extend([0x7E00_0202, 0x7E02_0203, 0x7E04_0205]);
        words.extend([0xDC00_8000 | 0x1C << 18, 125 << 16 | 2 << 8]);
        words.push(0xBF81_0000);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 3,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 4 << 1, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        super::super::shader::LISTING.with(|l| l.take())
    }

    fn picked(op: u32, a: i32, b: i32) -> String {
        listing(&[
            S_MOV_B32 | 6 << 16 | LITERAL,
            a as u32,
            S_MOV_B32 | 7 << 16 | LITERAL,
            b as u32,
            sop2(op, 4, 6, 7),
            sop2(0x0a, 5, ONE, ZERO),
        ])
    }

    fn picked_addk(a: i32, k: u16) -> String {
        listing(&[
            S_MOV_B32 | 4 << 16 | LITERAL,
            a as u32,
            0xB000_0000 | S_ADDK_I32 << 23 | 4 << 16 | u32::from(k),
            sop2(0x0a, 5, ONE, ZERO),
        ])
    }

    #[test]
    fn emitted_scc_is_the_signed_overflow() {
        let one = listing(&[S_MOV_B32 | 5 << 16 | ONE]);
        let zero = listing(&[S_MOV_B32 | 5 << 16 | ZERO]);
        assert_ne!(one, zero);
        let cases = [
            (S_ADD_I32, i32::MAX, 1, true),
            (S_ADD_I32, i32::MIN, -1, true),
            (S_ADD_I32, i32::MAX, i32::MAX, true),
            (S_ADD_I32, i32::MIN, i32::MIN, true),
            (S_ADD_I32, i32::MAX, 0, false),
            (S_ADD_I32, i32::MIN, i32::MAX, false),
            (S_ADD_I32, i32::MIN, 1, false),
            (S_ADD_I32, 1, 2, false),
            (S_ADD_I32, -1, 1, false),
            (S_SUB_I32, i32::MIN, 1, true),
            (S_SUB_I32, i32::MAX, -1, true),
            (S_SUB_I32, 0, i32::MIN, true),
            (S_SUB_I32, i32::MAX, i32::MIN, true),
            (S_SUB_I32, i32::MIN, 0, false),
            (S_SUB_I32, i32::MAX, 1, false),
            (S_SUB_I32, -1, i32::MIN, false),
            (S_SUB_I32, i32::MIN, i32::MIN, false),
            (S_SUB_I32, 5, 3, false),
        ];
        for (op, a, b, overflow) in cases {
            let name = if op == S_ADD_I32 { "s_add_i32" } else { "s_sub_i32" };
            let want = if overflow { &one } else { &zero };
            let got = picked(op, a, b);
            assert!(
                got == *want,
                "{name} {a}, {b}: SCC should be {}\n--- got\n{got}--- want\n{want}",
                u8::from(overflow)
            );
        }
        let addk = [
            (i32::MAX, 0x7fff, true),
            (i32::MIN, 0x8000, true),
            (i32::MIN + 0x7fff, 0x8000, true),
            (i32::MAX, 0x8000, false),
            (i32::MIN, 0x7fff, false),
            (i32::MAX - 0x7fff, 0x7fff, false),
            (0, 0x8000, false),
        ];
        for (a, k, overflow) in addk {
            let want = if overflow { &one } else { &zero };
            let got = picked_addk(a, k);
            assert!(
                got == *want,
                "s_addk_i32 {a}, {k:#x}: SCC should be {}
--- got
{got}--- want
{want}",
                u8::from(overflow)
            );
        }
    }
}

#[cfg(test)]
#[path = "../../tests/support/dxc.rs"]
mod test_dxc;

#[cfg(test)]
mod cube_least_level_tests {
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{io, ir, resource, structure};

    fn sample_dxil(sample: [u32; 2], level_source: u32, wave64: bool) -> Vec<u8> {
        let root = |user_data, slot| RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data,
            slot,
        };
        let range = |kind, table_offset_dwords, dwords, user_data, slot| UsedResource {
            kind,
            root: RootType::Table,
            table_offset_dwords,
            lower_bound: 0,
            stride: 0,
            dwords,
            user_data,
            slot,
        };
        let select_level = 0x7E18_0300 | level_source;
        let words = [
            0xBE84_0300u32,
            0xBE85_0380,
            0xBE86_0301,
            0xBE87_0380,
            0xF40C_0202,
            0xFA00_0000,
            0xF408_0403,
            0xFA00_0000,
            0xF408_0502,
            0xFA00_0040,
            0x7E0A_0280,
            0x7E0C_0280,
            0x7E0E_0280,
            0x7E10_0280,
            0x7E12_02FF,
            1.5f32.to_bits(),
            0x7E14_02FF,
            1.5f32.to_bits(),
            0x7E16_02FF,
            2.0f32.to_bits(),
            0x7E1A_02FF,
            1.0f32.to_bits(),
            0x7E1C_02FF,
            4.0f32.to_bits(),
            select_level,
            sample[0],
            sample[1],
            0xE070_0000,
            0x8005_0400,
            0xBF81_0000,
        ];
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 16,
            layout: vec![root(0, 0), root(1, 1)],
            used: vec![
                range(ResourceType::Srv, 0, 8, 0, 0),
                range(ResourceType::Sampler, 0, 4, 1, 1),
                range(ResourceType::Uav, 16, 4, 0, 0),
            ],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1,
                threads: [1, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res =
            resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        #[allow(unused_mut)]
        let mut l = super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        #[cfg(windows)]
        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut l.dxil).expect("DXIL validation failed");
        }
        l.dxil
    }

    const SAMPLE_D: u32 = 0xF088_0118;
    const SAMPLE_D_CL: u32 = 0xF08C_0118;
    const A32: u32 = 0x0082_0405;

    #[test]
    fn a_cube_sample_with_gradients_applies_its_least_level() {
        for wave64 in [false, true] {
            let sample = |opcode, source| sample_dxil([opcode, A32], source, wave64);
            assert!(
                sample(SAMPLE_D, 13) == sample(SAMPLE_D, 14),
                "plain sample, wave64={wave64}"
            );
            assert!(
                sample(SAMPLE_D_CL, 13) != sample(SAMPLE_D_CL, 14),
                "ignored clamp, wave64={wave64}"
            );
        }
    }

    #[test]
    #[ignore = "requires dxc on PATH to disassemble emitted DXIL"]
    fn cube_sample_level_uses_the_maximum_of_log_lod_and_the_selected_clamp() {
        fn result_of<'a>(dump: &'a str, call: &str) -> Option<&'a str> {
            dump.lines()
                .filter_map(|line| line.trim().split_once(" = "))
                .find_map(|(result, instruction)| instruction.contains(call).then_some(result))
        }

        for wave64 in [false, true] {
            for (source, clamp) in [(13, "1.000000e+00"), (14, "4.000000e+00")] {
                for opcode in [SAMPLE_D, SAMPLE_D_CL] {
                    let bytes = sample_dxil([opcode, A32], source, wave64);
                    let dump = super::test_dxc::disassemble(&bytes);
                    let log = result_of(&dump, "@dx.op.unary.f32(i32 23,").expect("log2 LOD");
                    let lod = if opcode == SAMPLE_D_CL {
                        let fmax =
                            |x, y| format!("@dx.op.binary.f32(i32 35, float {x}, float {y})");
                        result_of(&dump, &fmax(log, clamp))
                            .or_else(|| result_of(&dump, &fmax(clamp, log)))
                            .expect("FMax of the log2 LOD and selected least level")
                    } else {
                        log
                    };
                    assert!(
                        dump.lines().any(|line| {
                            line.contains("@dx.op.sampleLevel.f32(i32 62,")
                                && line.contains(&format!(", float {lod})"))
                        }),
                        "expected SampleLevel to consume {lod}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod cmp_class_tests {
    fn ref_cmp_class(x: u32, f16: bool, mask: u32) -> bool {
        let (exp_sh, sign_sh, exp_mask, mant_mask, quiet_bit) = if f16 {
            (10, 15, 0x1F, 0x03FF, 0x0200)
        } else {
            (23, 31, 0xFF, 0x7F_FFFF, 0x40_0000)
        };
        let e = (x >> exp_sh) & exp_mask;
        let m = x & mant_mask;
        let neg = (x >> sign_sh) & 1 != 0;
        let class = if e == exp_mask && m != 0 {
            if x & quiet_bit != 0 { 1 } else { 0 }
        } else {
            let pos = if e == exp_mask {
                9
            } else if e == 0 {
                if m == 0 { 6 } else { 7 }
            } else {
                8
            };
            if neg { 11 - pos } else { pos }
        };
        ((mask >> class) & 1) != 0
    }

    fn fast_cmp_class_model(x: u32, f16: bool, raw_mask: u32) -> Option<bool> {
        let m = raw_mask & 0x3FF;
        let (sign_bit, abs_mask, inf, min_norm, quiet_bit) = if f16 {
            (0x8000u32, 0x7FFFu32, 0x7C00u32, 0x0400u32, 0x0200u32)
        } else {
            (0x8000_0000u32, 0x7FFF_FFFFu32, 0x7F80_0000u32, 0x0080_0000u32, 0x0040_0000u32)
        };
        let a = x & abs_mask;
        match m {
            0x000 => return Some(false),
            0x3FF => return Some(true),
            0x3FC => return Some(a <= inf),
            0x1F8 => return Some(a < inf),
            0x1FB => return Some(a != inf),
            0x39F => return Some(a != 0),
            _ => {}
        }
        let pos = |mask: u32| -> Option<bool> {
            Some(match mask {
                0x003 => a > inf,
                0x002 => a >= (inf | quiet_bit),
                0x001 => a.wrapping_sub(inf + 1) < quiet_bit - 1,
                0x204 => a == inf,
                0x207 => a >= inf,
                0x060 => a == 0,
                0x040 => x == 0,
                0x020 => x == sign_bit,
                0x200 => x == inf,
                0x004 => x == (sign_bit | inf),
                0x108 => a.wrapping_sub(min_norm) < inf - min_norm,
                0x090 => a.wrapping_sub(1) < min_norm - 1,
                0x0F0 => a < min_norm,
                0x30C => a.wrapping_sub(min_norm) <= inf - min_norm,
                0x1C0 => x < inf,
                0x3C0 => x <= inf,
                0x180 => x.wrapping_sub(1) < inf - 1,
                0x380 => x.wrapping_sub(1) < inf,
                0x100 => x.wrapping_sub(min_norm) < inf - min_norm,
                0x080 => x.wrapping_sub(1) < min_norm - 1,
                0x0C0 => x < min_norm,
                0x038 => x.wrapping_sub(sign_bit) < inf,
                0x03C => x.wrapping_sub(sign_bit) <= inf,
                0x018 => x.wrapping_sub(sign_bit + 1) < inf - 1,
                0x01C => x.wrapping_sub(sign_bit + 1) < inf,
                0x008 => x.wrapping_sub(sign_bit | min_norm) < inf - min_norm,
                0x010 => x.wrapping_sub(sign_bit + 1) < min_norm - 1,
                0x030 => x.wrapping_sub(sign_bit) < min_norm,
                _ => return None,
            })
        };
        pos(m).or_else(|| pos(0x3FF ^ m).map(|r| !r))
    }

    #[test]
    fn cmp_class_const_fast_paths_match_reference_exhaustively() {
        let mut fast_masks = 0usize;
        for m in 0..=0x3FFu32 {
            if fast_cmp_class_model(0, true, m).is_none() {
                continue;
            }
            fast_masks += 1;
            for bits in 0..=0xFFFFu32 {
                assert_eq!(
                    fast_cmp_class_model(bits, true, m),
                    Some(ref_cmp_class(bits, true, m)),
                    "f16 mismatch for mask={m:#05x} bits={bits:#06x}"
                );
            }
            let f32_cases = [
                0x0000_0000, 0x0000_0001, 0x0040_0000, 0x007F_FFFF,
                0x0080_0000, 0x3F80_0000, 0x7F7F_FFFF, 0x7F80_0000,
                0x7F80_0001, 0x7FBF_FFFF, 0x7FC0_0000, 0x7FFF_FFFF,
                0x8000_0000, 0x8000_0001, 0x8040_0000, 0x807F_FFFF,
                0x8080_0000, 0xBF80_0000, 0xFF7F_FFFF, 0xFF80_0000,
                0xFF80_0001, 0xFFBF_FFFF, 0xFFC0_0000, 0xFFFF_FFFF,
            ];
            for bits in f32_cases {
                assert_eq!(
                    fast_cmp_class_model(bits, false, m),
                    Some(ref_cmp_class(bits, false, m)),
                    "f32 mismatch for mask={m:#05x} bits={bits:#010x}"
                );
            }
        }
        assert!(fast_masks >= 56, "expected >= 56 fast masks, got {fast_masks}");
    }
}

#[cfg(test)]
mod wave_base_tests {
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25,
        ]
    }

    const fn s_cmp_eq_u32(src0: u8, src1: u8) -> u32 {
        0xBF00_0000 | 0x06 << 16 | (src1 as u32) << 8 | src0 as u32
    }

    const fn s_cbranch_scc0(rel_dwords: i16) -> u32 {
        0xBF80_0000 | 0x04 << 16 | (rel_dwords as u16) as u32
    }

    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
        [
            0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
            (src2 as u32 & 0x1FF) << 18 | (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
        ]
    }

    const fn ds_swizzle_b32(vdst: u8, vaddr: u8, offset: u16) -> [u32; 2] {
        [
            0x36 << 26 | 0x35 << 18 | offset as u32,
            (vdst as u32) << 24 | vaddr as u32,
        ]
    }

    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    fn lower_wave64_cs_with_rsrc2(
        body: &[u32],
        threads: [u32; 3],
        rsrc2: u32,
        host_wave32: bool,
    ) -> Vec<u8> {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2, threads }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        let was = super::TEST_HOST_WAVE32.replace(Some(host_wave32));
        let lowered = super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        super::TEST_HOST_WAVE32.set(was);
        let dxil = lowered.dxil;
        if let Ok(mut v) = super::super::validator::Validator::load(
            super::super::validator::Validator::default_path().as_deref(),
        ) {
            let mut copy = dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        dxil
    }

    fn lower_wave64_cs(body: &[u32], threads: [u32; 3], host_wave32: bool) -> Vec<u8> {
        lower_wave64_cs_with_rsrc2(body, threads, 5 << 1, host_wave32)
    }

    #[derive(Default, Debug)]
    struct BitcodeStats {
        blocks: usize,
        total_insts: usize,
        atomics: Vec<usize>,
        stores: Vec<usize>,
        selects: Vec<usize>,
        phis: Vec<(usize, Vec<usize>)>,
        cond_brs: Vec<(usize, usize, usize)>,
        brs: Vec<(usize, usize)>,
        wave_read_first: Vec<usize>,
        barriers: Vec<usize>,
        flat_tids: Vec<usize>,
    }

    fn inspect_bitcode(dxil: &[u8]) -> BitcodeStats {
        let mut stats = BitcodeStats::default();
        let mut globals = 0usize;
        let mut types_ret_void: Vec<bool> = Vec::new();
        let mut func_ret_void: Vec<bool> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        let mut consts = 0usize;
        let mut cur_bb = 0usize;
        let mut inst_id = 0usize;
        let mut base_initialized = false;

        super::int_image_load_tests::dxil_records(dxil, |blk, code, ops| match blk {
            Some(8) => match code {
                7 => globals += 1,
                8 => {
                    let fty = ops[0] as usize;
                    func_ret_void.push(types_ret_void.get(fty).copied().unwrap_or(false));
                }
                _ => {}
            },
            Some(17) => match code {
                2 => types_ret_void.push(true),
                3 | 4 | 7 | 8 | 11 | 18 | 20 => types_ret_void.push(false),
                21 => {
                    let ret_ty = ops.get(1).copied().unwrap_or(0) as usize;
                    types_ret_void.push(types_ret_void.get(ret_ty).copied().unwrap_or(false));
                }
                _ => {}
            },
            Some(11) => {
                if matches!(code, 3 | 4 | 6 | 7) {
                    consts += 1;
                }
            }
            Some(14) => {
                if code == 1 && ops.len() > 1 {
                    let s: String = ops[1..].iter().map(|&c| c as u8 as char).collect();
                    names.push(s);
                }
            }
            Some(12) => {
                if !base_initialized {
                    inst_id = globals + func_ret_void.len() + consts;
                    base_initialized = true;
                }
                match code {
                    1 => stats.blocks = ops[0] as usize,
                    10 => {
                        stats.total_insts += 1;
                        cur_bb += 1;
                    }
                    11 => {
                        stats.total_insts += 1;
                        if ops.len() == 1 {
                            stats.brs.push((cur_bb, ops[0] as usize));
                        } else if ops.len() >= 3 {
                            stats.cond_brs.push((cur_bb, ops[0] as usize, ops[1] as usize));
                        }
                        cur_bb += 1;
                    }
                    16 => {
                        stats.total_insts += 1;
                        let incoming: Vec<usize> =
                            ops[1..].chunks_exact(2).map(|pair| pair[1] as usize).collect();
                        stats.phis.push((cur_bb, incoming));
                        inst_id += 1;
                    }
                    29 => {
                        stats.total_insts += 1;
                        stats.selects.push(cur_bb);
                        inst_id += 1;
                    }
                    34 => {
                        stats.total_insts += 1;
                        let rel = ops[3] as usize;
                        let abs_fn = inst_id - rel;
                        let fn_idx = abs_fn - globals;
                        let name = names.get(abs_fn).map(String::as_str).unwrap_or("");
                        match name {
                            "dx.op.waveReadLaneFirst.i32" => stats.wave_read_first.push(cur_bb),
                            "dx.op.barrier" => stats.barriers.push(cur_bb),
                            "dx.op.flattenedThreadIdInGroup.i32" => stats.flat_tids.push(cur_bb),
                            _ => {}
                        }
                        if !func_ret_void.get(fn_idx).copied().unwrap_or(false) {
                            inst_id += 1;
                        }
                    }
                    38 => {
                        stats.total_insts += 1;
                        stats.atomics.push(cur_bb);
                        inst_id += 1;
                    }
                    44 => {
                        stats.total_insts += 1;
                        stats.stores.push(cur_bb);
                    }
                    _ => {
                        stats.total_insts += 1;
                        inst_id += 1;
                    }
                }
            }
            _ => {}
        });
        stats
    }

    fn assert_wave_base_prologue(stats: &BitcodeStats) {
        assert_eq!(stats.flat_tids, vec![0], "{stats:?}");
        let &(_, store, sync) = stats.cond_brs.iter().find(|b| b.0 == 0).expect("block 0 branches on tid");
        assert_eq!(stats.stores, vec![store], "{stats:?}");
        assert!(stats.brs.contains(&(store, sync)), "{stats:?}");
        assert_eq!(stats.barriers, vec![sync], "{stats:?}");
        let &(_, atomic, join) = stats.cond_brs.iter().find(|b| b.0 == sync).expect("sync branches on lane");
        assert_eq!(stats.atomics, vec![atomic], "{stats:?}");
        assert!(stats.brs.contains(&(atomic, join)), "{stats:?}");
        assert!(stats.phis.iter().any(|(bb, inc)| *bb == join && inc == &[atomic, sync]), "{stats:?}");
        assert_eq!(stats.wave_read_first, vec![join], "{stats:?}");
        let prologue = [0, store, sync, atomic];
        assert!(
            !stats.selects.iter().any(|bb| prologue.contains(bb)),
            "wave_base must not emit select: {stats:?}"
        );
    }

    #[test]
    fn wave32_wave_base_guards_zero_store_and_atomicrmw_to_single_lane() {
        let swizzle_body = ds_swizzle_b32(0, 0, 0x041F);
        let dxil_1d = lower_wave64_cs(&swizzle_body, [128, 1, 1], true);
        let stats_1d = inspect_bitcode(&dxil_1d);
        assert_wave_base_prologue(&stats_1d);

        let dxil_2d = lower_wave64_cs_with_rsrc2(&swizzle_body, [8, 8, 1], 5 << 1 | 1 << 11, true);
        let stats_2d = inspect_bitcode(&dxil_2d);
        assert_wave_base_prologue(&stats_2d);
    }

    #[test]
    fn wave32_wave_base_late_trigger_and_guarded_entry_phi_retarget_cleanly() {
        let mut late_body = vec![s_cmp_eq_u32(0, 128), s_cbranch_scc0(2)];
        late_body.extend_from_slice(&vop3(0x365, 0, 193, 128, 128));
        let dxil_late = lower_wave64_cs(&late_body, [128, 1, 1], true);
        let stats_late = inspect_bitcode(&dxil_late);
        assert_wave_base_prologue(&stats_late);

        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let mut guarded_late_body = vec![
            vop1(0x001, 0, 1),
            vop1(0x001, 1, 2),
            0x7C00_0000 | 0xC2 << 17 | 1 << 9 | 128,
            0xBE80_0000 | 12 << 16 | 0x24 << 8 | VCC_LO,
            0x38 << 26 | 0x32 << 18 | 1 << 14,
            0x80 << 24 | (8 >> 2) << 16,
            0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | 12 << 8 | EXEC_LO,
            s_cmp_eq_u32(0, 128),
            s_cbranch_scc0(2),
        ];
        guarded_late_body.extend_from_slice(&vop3(0x365, 0, 193, 128, 128));
        let dxil_guarded = lower_wave64_cs(&guarded_late_body, [128, 1, 1], true);
        let stats_guarded = inspect_bitcode(&dxil_guarded);
        assert_wave_base_prologue(&stats_guarded);
    }

    #[test]
    fn wave32_wave_base_started_by_a_lane_op_in_the_first_block() {
        let mut body = vop3(0x365, 0, 193, 128, 128).to_vec();
        body.extend_from_slice(&vop3(0x366, 0, 193, 256, 128));
        let dxil = lower_wave64_cs(&body, [128, 1, 1], true);
        let stats = inspect_bitcode(&dxil);
        assert_wave_base_prologue(&stats);
    }

    #[test]
    fn wave64_host_dxil_is_byte_exact_unchanged_by_wave_base_change() {
        let swizzle_body = ds_swizzle_b32(0, 0, 0x041F);
        let w64_entry = lower_wave64_cs(&swizzle_body, [128, 1, 1], false);
        let stats_entry = inspect_bitcode(&w64_entry);
        assert!(stats_entry.atomics.is_empty() && stats_entry.stores.is_empty());

        let mut late_body = vec![s_cmp_eq_u32(0, 128), s_cbranch_scc0(2)];
        late_body.extend_from_slice(&vop3(0x365, 0, 193, 128, 128));
        let w64_late = lower_wave64_cs(&late_body, [128, 1, 1], false);
        let got = [&w64_entry, &w64_late].map(|d| (d.len(), blake3::hash(d).to_hex().to_string()));
        let want = [
            (2776, "386f52b4d2182be13bf289cbbe366e025ae632b2bfeb91b4de1d15400cd17c7e"),
            (2756, "760be04fdc34ed63408734aa2dc65030c8077ba7c4c26a627e4b5a399d49ccf8"),
        ];
        assert_eq!(got, want.map(|(n, h)| (n, h.to_string())));
        let stats_late = inspect_bitcode(&w64_late);
        assert!(stats_late.atomics.is_empty() && stats_late.stores.is_empty());
    }

    #[test]
    fn partial_wave_tail_keeps_whole_groups_unchanged_and_handles_partial_waves() {
        let previous = crate::emit::shader::TEST_OPT_MASK.replace(Some(
            super::super::bitcode::opt::DEFAULT | super::super::bitcode::opt::PARTIAL_WAVE_TAIL,
        ));
        let swizzle_body = ds_swizzle_b32(0, 0, 0x041F);
        let whole = lower_wave64_cs(&swizzle_body, [64, 1, 1], true);
        let stats = inspect_bitcode(&whole);
        assert_wave_base_prologue(&stats);
        assert!(!super::int_image_load_tests::dxil_names(&whole)
            .iter()
            .any(|n| n.starts_with("dx.op.waveActiveBallot")));
        for threads in [[33, 1, 1], [36, 1, 1], [6, 6, 1], [48, 1, 1]] {
            let dxil = lower_wave64_cs(&swizzle_body, threads, true);
            let stats = inspect_bitcode(&dxil);
            assert!(!stats.selects.is_empty(), "{threads:?}: expected partial-wave selects");
            let names = super::int_image_load_tests::dxil_names(&dxil);
            assert!(names.iter().any(|n| n.starts_with("dx.op.waveActiveBallot")), "{threads:?}");
            assert!(names.iter().any(|n| n.starts_with("dx.op.unaryBits")), "{threads:?}");
        }
        crate::emit::shader::TEST_OPT_MASK.set(previous);
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(super) fn dxil_masked_select_shape(dxil: &[u8]) -> (usize, bool, bool) {
    use std::collections::{HashMap, HashSet};
    let mut ty_count = 0u64;
    let mut void_ty: Option<u64> = None;
    let mut func_ret_is_void: HashMap<u64, bool> = HashMap::new();
    let mut const_base = 0u64;
    let mut next_const_id = 0u64;
    let mut in_consts = false;
    let mut wave_sum_fn_id: Option<u64> = None;
    let mut wave_first_fn_id: Option<u64> = None;
    let mut in_func = false;
    let mut inst_id = 0u64;
    let mut select_ids = HashSet::new();
    let mut wave_sum_uses_select = false;
    let mut wave_first_uses_select = false;

    int_image_load_tests::dxil_records(dxil, |blk, code, ops| match blk {
        Some(17) => match code {
            1 | 19 => {}
            2 => {
                void_ty = Some(ty_count);
                ty_count += 1;
            }
            21 => {
                func_ret_is_void.insert(ty_count, void_ty == ops.get(1).copied());
                ty_count += 1;
            }
            _ => ty_count += 1,
        },
        Some(8) if matches!(code, 7 | 8) => const_base += 1,
        Some(11) => {
            if !in_consts {
                in_consts = true;
                next_const_id = const_base;
            }
            if code != 1 {
                next_const_id += 1;
            }
        }
        Some(14) if code == 1 && ops.len() > 1 => {
            let name: String = ops[1..].iter().map(|&c| c as u8 as char).collect();
            if name == "dx.op.waveActiveOp.i32" {
                wave_sum_fn_id = Some(ops[0]);
            } else if name == "dx.op.waveReadLaneFirst.i32" {
                wave_first_fn_id = Some(ops[0]);
            }
        }
        Some(12) => {
            if !in_func {
                in_func = true;
                inst_id = if in_consts { next_const_id } else { const_base };
            }
            match code {
                1 | 10 | 11 | 15 | 44 => {}
                29 => {
                    select_ids.insert(inst_id);
                    inst_id += 1;
                }
                34 if ops.len() >= 4 => {
                    let callee = inst_id.checked_sub(ops[3]);
                    if ops.len() >= 6
                        && let Some(arg_id) = inst_id.checked_sub(ops[5])
                        && select_ids.contains(&arg_id)
                    {
                        if callee.is_some() && callee == wave_sum_fn_id {
                            wave_sum_uses_select = true;
                        } else if callee.is_some() && callee == wave_first_fn_id {
                            wave_first_uses_select = true;
                        }
                    }
                    if !func_ret_is_void.get(&ops[2]).copied().unwrap_or(false) {
                        inst_id += 1;
                    }
                }
                _ => inst_id += 1,
            }
        }
        _ => {}
    });

    (select_ids.len(), wave_sum_uses_select, wave_first_uses_select)
}

#[cfg(test)]
mod lds_meet_all_tests {
    use super::{lds_meet_all_enabled, parse_lds_meet_all, set_test_lds_meet_all};

    struct ResetMeetAll(Option<bool>);
    impl Drop for ResetMeetAll {
        fn drop(&mut self) {
            set_test_lds_meet_all(self.0);
        }
    }

    #[test]
    fn parses_setting_words() {
        assert!(parse_lds_meet_all(Some("1")));
        assert!(parse_lds_meet_all(Some(" on ")));
        assert!(parse_lds_meet_all(Some("ON")));
        assert!(!parse_lds_meet_all(Some("0")));
        assert!(!parse_lds_meet_all(Some("")));
        assert!(!parse_lds_meet_all(None));
    }

    #[test]
    fn test_seam_overrides_enabled() {
        let prev = set_test_lds_meet_all(Some(true));
        let _guard = ResetMeetAll(prev);
        assert!(lds_meet_all_enabled());
        set_test_lds_meet_all(Some(false));
        assert!(!lds_meet_all_enabled());
    }

    #[test]
    fn in_switches_so_cache_key_covers_it() {
        assert!(crate::SWITCHES.contains(&"LEILA_LDS_MEET_ALL"));
    }
}

#[cfg(test)]
mod amd_path_tests {
    use super::{amd_path_default, parse_nvidia_amd_paths};

    #[test]
    fn nvidia_amd_paths_words_and_default_rule() {
        for on in ["1", "on", "ON", " true ", "Yes"] {
            assert!(parse_nvidia_amd_paths(Some(on)), "{on:?}");
        }
        for off in ["", "0", "off", "false", "no", "2", "auto", "amd"] {
            assert!(!parse_nvidia_amd_paths(Some(off)), "{off:?}");
        }
        assert!(!parse_nvidia_amd_paths(None));
        assert!(!amd_path_default(None, false, false));
        assert!(amd_path_default(None, true, false));
        assert!(amd_path_default(None, false, true));
        assert!(amd_path_default(None, true, true));
        assert!(!amd_path_default(Some(false), false, true), "an explicit 0 wins over the bundle");
        assert!(!amd_path_default(Some(false), true, true), "an explicit 0 wins on an AMD host too");
        assert!(amd_path_default(Some(true), false, false));
        assert!(
            crate::SWITCHES.contains(&"LEILA_NVIDIA_AMD_PATHS"),
            "the bundle changes translation and must key the shader cache"
        );
    }
}

#[cfg(test)]
mod global_uav_fence_tests {
    use super::{barrier_mode, writes_uav_with};
    use crate::gfx10::{Cache, Fields, Operand};

    fn flat(lds: bool) -> Fields {
        Fields::Flat {
            dst: None,
            addr: None,
            data: None,
            saddr: None,
            offset: 0,
            lds,
            cache: Cache::default(),
        }
    }

    fn buffer(lds: bool) -> Fields {
        Fields::Buffer {
            data: None,
            addr: Operand::Const(0),
            rsrc: Operand::Const(0),
            soffset: Operand::Const(0),
            offset: 0,
            offen: false,
            idxen: false,
            format: None,
            lds,
            tfe: false,
            cache: Cache::default(),
        }
    }

    #[test]
    fn flat_global_writes_need_the_uav_fence_only_when_asked() {
        let cases: [(Fields, &str, bool, bool); 9] = [
            (flat(false), "global_store_dword", true, false),
            (flat(false), "global_store_dwordx4", true, false),
            (flat(false), "global_atomic_add", true, false),
            (flat(false), "global_load_dword", false, false),
            (flat(true), "global_store_dword", false, false),
            (flat(false), "scratch_store_dword", false, false),
            (buffer(true), "buffer_store_dword", true, true),
            (buffer(false), "buffer_store_dword", true, true),
            (buffer(false), "buffer_load_dword", false, false),
        ];
        for (fields, name, on, off) in cases {
            assert_eq!(writes_uav_with(&fields, name, true), on, "{name} with the switch on");
            assert_eq!(writes_uav_with(&fields, name, false), off, "{name} with the switch off");
        }
    }

    #[test]
    fn barrier_modes_match_the_dxil_flags() {
        assert_eq!(barrier_mode(false), 9);
        assert_eq!(barrier_mode(true), 11);
    }
}

#[cfg(test)]
mod barrier_uav_fence_tests {
    use super::{barrier_fences_uav, touches_device_memory, uav_fences_needed};
    use crate::ir::{self, Program};
    use crate::resource::Site;

    const S_BARRIER: u32 = 0xBF8A_0000;
    const S_ENDPGM: u32 = 0xBF81_0000;
    const STORE: [u32; 2] = [0xE070_0000, 0x8000_0000];
    const LOAD: [u32; 2] = [0xE030_0000, 0x8000_0000];

    fn build(words: &[u32]) -> Program {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        ir::build(&bytes, false, 4).expect("ir::build")
    }

    fn barriers(p: &Program) -> Vec<Site> {
        let mut out = Vec::new();
        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                if inst.name() == "s_barrier" {
                    out.push((b, i));
                }
            }
        }
        out
    }

    #[test]
    fn only_device_memory_instructions_dirty_the_fence() {
        let p = build(&[S_BARRIER, S_ENDPGM]);
        assert!(!touches_device_memory(&p.blocks[0].insts[0]));
        let p = build(&[STORE[0], STORE[1], S_BARRIER, S_ENDPGM]);
        assert!(touches_device_memory(&p.blocks[0].insts[0]));
    }

    #[test]
    fn uav_fence_only_after_a_device_memory_access() {
        let mut w = vec![S_BARRIER];
        w.extend(STORE);
        w.extend([S_BARRIER, S_BARRIER, S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        let set = uav_fences_needed(&p, |_, _| true);
        assert_eq!(at.len(), 3);
        assert!(!set.contains(&at[0]), "no access before the first barrier");
        assert!(set.contains(&at[1]), "store reaches the second barrier");
        assert!(!set.contains(&at[2]), "the second barrier cleared it");
    }

    #[test]
    fn a_read_another_thread_overwrites_keeps_its_fence() {
        let mut w = LOAD.to_vec();
        w.push(S_BARRIER);
        w.extend(STORE);
        w.extend([S_BARRIER, S_BARRIER, S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        let set = uav_fences_needed(&p, |_, _| true);
        assert_eq!(at.len(), 3);
        assert!(set.contains(&at[0]), "WAR: the read before the write");
        assert!(set.contains(&at[1]));
        assert!(!set.contains(&at[2]), "nothing in between");
    }

    #[test]
    fn a_loop_carries_the_write_back_to_its_barrier() {
        let mut w = vec![0xBE80_0380, S_BARRIER];
        w.extend(STORE);
        w.extend([0xBF85_0000 | (-4i16 as u16 as u32), S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        assert!(uav_fences_needed(&p, |_, _| true).contains(&at[0]), "the back edge must fence");
    }

    #[test]
    fn a_barrier_left_out_clears_nothing() {
        let mut w = STORE.to_vec();
        w.extend([S_BARRIER, S_BARRIER, S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        let first = at[0];
        let set = uav_fences_needed(&p, |b, i| (b, i) != first);
        assert!(!set.contains(&first), "a left-out barrier needs no fence");
        assert!(set.contains(&at[1]), "the next emitted barrier still fences");
    }

    #[test]
    fn switch_off_or_no_writes_keeps_the_old_rule() {
        let site = (0, 0);
        assert!(barrier_fences_uav(true, None, site), "no narrowing keeps every barrier");
        let mut set = std::collections::HashSet::new();
        set.insert(site);
        assert!(barrier_fences_uav(true, Some(&set), site));
        assert!(!barrier_fences_uav(true, Some(&set), (1, 2)));
        assert!(!barrier_fences_uav(false, Some(&set), site), "no UAV writes: mode 9 as before");
    }
}

#[cfg(test)]
mod bvh_fence_tests {
    use super::{bvh_fence_before, parse_bvh_fences, TEST_BVH_FENCES};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, RootParam, RootType, StageIo,
    };

    fn native(spilled: bool) -> NativeProgram {
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 0,
            layout: if spilled {
                vec![RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 16,
                    slot: 0,
                }]
            } else {
                Vec::new()
            },
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 2 << 1, threads: [1, 1, 1] }),
            code: Vec::new(),
        }
    }

    #[test]
    fn bvh_fences_are_parsed_only_from_affirmative_values() {
        for on in ["1", "on", "true", " true "] {
            assert!(parse_bvh_fences(Some(on)), "{on:?}");
        }
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("yes")] {
            assert!(!parse_bvh_fences(off), "{off:?}");
        }
    }

    #[test]
    fn bvh_fences_guard_spilled_atomics_only_when_enabled() {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_BVH_FENCES.set(self.0);
            }
        }
        let spilled = native(true);
        let plain = native(false);
        assert!(crate::spill::is_spilled(&spilled));
        assert!(!crate::spill::is_spilled(&plain));
        let _restore = Restore(TEST_BVH_FENCES.replace(Some(false)));
        assert!(!bvh_fence_before("buffer_atomic_add", &spilled));
        assert!(!bvh_fence_before("global_atomic_add", &spilled));
        TEST_BVH_FENCES.set(Some(true));
        assert!(bvh_fence_before("buffer_atomic_add", &spilled));
        assert!(bvh_fence_before("global_atomic_cmpswap", &spilled));
        assert!(!bvh_fence_before("buffer_store_dword", &spilled));
        assert!(!bvh_fence_before("buffer_atomic_add", &plain));
    }
}

#[cfg(test)]
mod quad_live_tests {
    use super::{parse_quad_live, TEST_QUAD_LIVE, quad_live_on};

    #[test]
    fn quad_live_switch_defaults_on_and_can_be_turned_off() {
        assert!(parse_quad_live(None));
        assert!(parse_quad_live(Some("")));
        assert!(parse_quad_live(Some("1")));
        assert!(parse_quad_live(Some("on")));
        assert!(!parse_quad_live(Some("0")));
        assert!(!parse_quad_live(Some(" off ")));
        assert!(crate::SWITCHES.contains(&"LEILA_QUAD_LIVE"));
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_QUAD_LIVE.set(self.0);
            }
        }
        let _restore = Restore(TEST_QUAD_LIVE.replace(Some(false)));
        assert!(!quad_live_on());
        TEST_QUAD_LIVE.set(Some(true));
        assert!(quad_live_on());
    }
}

#[cfg(test)]
mod intel_form_tests {
    use super::{INTEL_LDS_FENCE, Parts, TEST_INTEL_FORMS, lower};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }
    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
    }
    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }
    const fn buffer_store_dword(vdata: u8, srsrc: u8) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18,
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }
    const fn ds_read_b32(vdst: u8, vaddr: u8, offset: u16) -> [u32; 2] {
        [0xD8D8_0000 | offset as u32, (vdst as u32) << 24 | vaddr as u32]
    }

    fn ops_of(body: &[u32], threads: [u32; 3], rsrc2: u32) -> Vec<String> {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 8));
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2, threads }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let stage_io = io::raise(&p, &native).expect("io::raise");
        let (_, ops) = crate::emit::shader::recording(|| {
            lower(&Parts {
                native: &native,
                p: &p,
                st: &st,
                io: &stage_io,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
            .expect("lower")
        });
        ops
    }

    #[test]
    fn intel_lds_fence_adds_a_barrier_before_unsplit_lds() {
        let rsrc2 = 5 << 1 | 1 << 15;
        let mut body = vec![vop1(0x001, 1, 128)];
        body.extend_from_slice(&ds_read_b32(0, 1, 0));
        let was = TEST_INTEL_FORMS.replace(Some(0));
        let off = ops_of(&body, [32, 1, 1], rsrc2).iter().filter(|o| *o == "barrier").count();
        TEST_INTEL_FORMS.set(Some(INTEL_LDS_FENCE));
        let on = ops_of(&body, [32, 1, 1], rsrc2).iter().filter(|o| *o == "barrier").count();
        let mut swizzle = vec![vop1(0x001, 1, 128)];
        swizzle.extend_from_slice(&[0x36 << 26 | 0x35 << 18 | 0x041F, 1]);
        let sw = ops_of(&swizzle, [32, 1, 1], rsrc2).iter().filter(|o| *o == "barrier").count();
        let split = ops_of(&body, [64, 1, 1], rsrc2).iter().filter(|o| *o == "barrier").count();
        TEST_INTEL_FORMS.set(was);
        assert_eq!(off, 0, "without the switch no fence is emitted");
        assert_eq!(on, 1, "with the switch one TGSM fence precedes the LDS access");
        assert_eq!(sw, 0, "a swizzle is not a memory access");
        assert!(split >= 1, "a wave-split program keeps its group barriers");
    }
}

#[cfg(test)]
mod mesh_bounds_tests {
    use crate::native::{HwStage, MeshIo, NativeProgram, StageIo};
    use crate::{io, ir, resource, structure};

    fn lower_mesh(
        threads: u32,
        max_vertices: u32,
        max_primitives: u32,
        bounds: bool,
    ) -> super::Lowered {
        let mut words = vec![0xD765_0000, 193 | 128 << 9];
        let exp = |target: u32, en: u32| [0xF800_0000 | 1 << 11 | target << 4 | en, 0];
        words.extend(exp(12, 0xF));
        words.extend(exp(20, 0x1));
        words.push(0xBF81_0000);
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ms(MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads,
                max_vertices,
                max_primitives,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let was = super::TEST_MESH_THREAD_BOUNDS.replace(Some(bounds));
        let lowered = super::lower(&super::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        super::TEST_MESH_THREAD_BOUNDS.set(was);
        lowered
    }

    #[test]
    fn mesh_output_maxima_clamp_to_the_thread_count_when_enabled() {
        let off = lower_mesh(32, 64, 64, false);
        let on = lower_mesh(32, 64, 64, true);
        assert_eq!(off.mesh_maxima, Some((64, 64)));
        assert_eq!(on.mesh_maxima, Some((32, 32)));
        assert!(
            on.dxil.len() < off.dxil.len(),
            "clamped mesh declares and emits less: {} vs {}",
            on.dxil.len(),
            off.dxil.len()
        );
        let same_off = lower_mesh(64, 64, 32, false);
        let same_on = lower_mesh(64, 64, 32, true);
        assert_eq!(same_on.mesh_maxima, Some((64, 32)));
        assert_eq!(same_off.dxil, same_on.dxil);
        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            let mut copy = on.dxil;
            v.validate(&mut copy).expect("clamped mesh DXIL must validate");
        }
    }
}

#[cfg(test)]
mod alike_cache_tests {
    use super::*;
    use crate::native::{ComputeIo, HwStage, NativeProgram, StageIo};
    use crate::{io, ir, resource, structure};

    fn single_block_cs() -> (NativeProgram, ir::Program, structure::Structured, io::Io, resource::Resources) {
        let words = [0xBF80_0000u32, 0xBF81_0000u32];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [64, 1, 1] }),
            code,
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let raised_io = io::raise(&p, &native).expect("io::raise");
        (native, p, st, raised_io, res)
    }

    #[test]
    fn lane_analysis_is_reused_within_one_program_form_and_fresh_for_the_next() {
        let (native, p, st, raised_io, res) = single_block_cs();
        let x = Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &raised_io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        };
        let fixed = Fixed::new(&x);
        let first = fixed.alike(&x).expect("lane analysis");
        let retry = fixed.alike(&x).expect("cached lane analysis");
        assert!(std::ptr::eq(first, retry), "a retry reuses the cached analysis");
        let next = Fixed::new(&x);
        let fresh = next.alike(&x).expect("fresh lane analysis");
        assert!(!std::ptr::eq(first, fresh), "a new program form gets its own analysis");
    }
}

pub(crate) fn fast_fp_on() -> bool {
    if super::focus::strict() { return false; }
    if super::tuned::off(super::tuned::FAST_FP) { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_FAST_FP")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn shift_clamp_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_SHIFT_CLAMP")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

const SHIFT_CLAMP_BASE: u32 = 0x7fff_0000;

const SHIFT_CLAMP_MOST_K: u32 = 0x8000;

fn class_cone_on() -> bool {
    if super::tuned::off(super::tuned::CLASS_CONE) { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_CLASS_CONE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn class_vars_on() -> bool {
    if super::tuned::off(super::tuned::CLASS_VARS) { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_CLASS_VARS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

pub(crate) fn f16_round_native_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_F16_ROUND_NATIVE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn class_sign_on() -> bool {
    if super::tuned::off(super::tuned::CLASS_SIGN) { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_CLASS_SIGN")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn med3_clamp_on() -> bool {
    if super::tuned::off(super::tuned::MED3_CLAMP) { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_MED3_CLAMP")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn mul_hi_native_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_MUL_HI_NATIVE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn finite_mul_on() -> bool {
    if super::focus::strict() { return false; }
    if super::tuned::off(super::tuned::FINITE_MUL) { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_FINITE_MUL")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn bounded_constant_row(row: u32) -> bool {
    super::shader::CONSTANTS_REACH + u64::from(row) * 16 <= 0x7fff_ffc0
}

#[test]
fn constant_row_limit_keeps_the_raw_guard() {
    assert!(bounded_constant_row(4092));
    assert!(!bounded_constant_row(4093));
    assert!(!bounded_constant_row(u32::MAX));
    for base in [0, 16, super::shader::CONSTANTS_REACH as u32 - 16, super::shader::CONSTANTS_REACH as u32] {
        for row in 0..=4092 {
            let byte = base + row * 16;
            assert_eq!(byte.min(0x7fff_ffc0), byte);
        }
    }
}
