use super::bitcode::{Attr, Md, Module, Ty, V};
use super::container::{self, Binding, Psv, SigElement};

const PASCAL_REUSE_HASH: u64 = 0x4e29_6b18_85c3_7b29;

fn nvidia_no_reuse_switch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_NVIDIA_NO_REUSE_4E296B18")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn nvidia_reuse_excluded(nvidia: bool, hash: u64, enabled: bool) -> bool {
    nvidia && enabled && hash == PASCAL_REUSE_HASH
}

pub(super) fn pixel_table(hash: u64) -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    matches!(hash, 0xb375_6505_5f2f_7d3b | 0x64ea_0f34_28db_6a24 | 0x6318_f669_e4f1_7d65)
        && *ENABLED.get_or_init(|| std::env::var("LEILA_PIXEL_TABLE").as_deref() == Ok("1"))
}

fn stage_passes(mut passes: u32, pixel: bool, nvidia: bool, hash: u64) -> u32 {
    use super::bitcode::opt::{LICM, REUSE, UNIFORM};

    if nvidia_reuse_excluded(nvidia, hash, nvidia_no_reuse_switch()) {
        passes &= !REUSE;
    }
    passes = super::bitcode::opt::profiles::apply(hash, passes);
    if hash != 0
        && let Some(mask) = super::bitcode::opt::profiles::try_mask(hash)
    {
        passes = mask;
    }
    if pixel {
        if pixel_table(hash) {
            use super::bitcode::opt::{PLACE, REVERSE_WIDE, SHIFT_WIDE, TABLE_WIDE, WIDE};
            passes |= PLACE | WIDE | TABLE_WIDE | SHIFT_WIDE | REVERSE_WIDE;
        }
        passes &= !UNIFORM;
    }
    if nvidia && passes & (LICM | UNIFORM) != 0 {
        passes &= !super::by_hash::nvidia_shadow_tile_pass_exclusions(hash);
    }
    passes
}

#[test]
fn nvidia_compute_reuse_workaround_is_gated() {
    let hash = PASCAL_REUSE_HASH;
    assert!(nvidia_reuse_excluded(true, hash, true));
    assert!(!nvidia_reuse_excluded(true, hash, false), "off unless the switch asks");
    assert!(!nvidia_reuse_excluded(false, hash, true), "NVIDIA hosts only");
    assert!(!nvidia_reuse_excluded(true, 0x1234_5678_9abc_def0, true), "one hash only");
}

#[test]
fn pixel_helpers_keep_first_lane_reads() {
    use super::bitcode::opt::{MODULE, UNIFORM};
    assert_eq!(stage_passes(MODULE, true, true, 0), MODULE & !UNIFORM);
    assert_eq!(stage_passes(MODULE, false, true, 0), MODULE);
}

#[test]
fn preserve_nvidia_shadow_tile_codegen() {
    use super::bitcode::opt::{LICM, RANGE, UNIFORM};

    let passes = LICM | RANGE | UNIFORM;
    let classify = 0x2620_6188_6907_2a85;
    let shade = 0x1cd9_bc63_4417_a981;
    let packed_denoise = 0x0ea6_fac3_8d09_6770;
    let rt_checkerboard = 0xb53d_d5ba_ea7a_c7da;
    assert_eq!(stage_passes(passes, false, true, rt_checkerboard), RANGE);
    assert_eq!(stage_passes(passes, false, false, rt_checkerboard), passes);
    assert_eq!(stage_passes(passes, false, true, classify), RANGE | UNIFORM);
    assert_eq!(stage_passes(passes, true, true, shade), RANGE);
    assert_eq!(stage_passes(passes, false, false, classify), passes);
    assert_eq!(stage_passes(passes, false, true, packed_denoise), passes);
    assert_eq!(stage_passes(RANGE, false, true, classify), RANGE);
    for h in [0xbe6c_e5d8_49d5_1127, 0xab54_55fc_6abb_804f] {
        assert_eq!(stage_passes(passes, false, true, h), RANGE | UNIFORM, "{h:#018x}");
        assert_eq!(stage_passes(passes, false, false, h), passes, "{h:#018x}");
        assert_eq!(stage_passes(passes, true, true, h), RANGE, "{h:#018x}");
    }
}

pub(super) fn effective_module_passes(passes: u32) -> u32 {
    if super::lower::host_uses_wave32() {
        passes
    } else {
        passes & !super::bitcode::opt::MASKED_SELECT
    }
}

thread_local! {
    static LAST_BARRIERS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(super) fn last_barriers() -> u32 {
    LAST_BARRIERS.get()
}

#[cfg(test)]
thread_local! {
    pub(crate) static HEAP_HANDLES: std::cell::RefCell<Vec<(bool, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    pub(crate) static TEST_OPT_MASK: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    pub(crate) static LISTING: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub const USER_DATA_SPACE: u32 = 0;
pub const SAMPLER_SPACE: u32 = 0;
pub const ROOT_CBV_SPACE: u32 = 1;

pub const SLOT_STRIDES: u8 = 255;
pub const SLOT_STRIDES_COUNT: u32 = 1 << 21;
pub const VIEW_STRIDE_BITS: u32 = (1 << 30) - 1;
pub const VIEW_INTEGER: u32 = 1 << 31;
pub const VIEW_SIGNED: u32 = 1 << 30;

pub const SLOT_SHIFTS: u8 = 253;

pub const SHIFT_STRUCTURE: u32 = 0x80;

pub const SLOT_TABLES: u8 = 252;

pub const CONSTANTS_IN_HEAP: u32 = 1 << 31;

pub const BYTES_IN_HEAP: u32 = CONSTANTS_IN_HEAP;

pub const CONSTANTS_REACH: u64 = 0x7fff_0000;

pub fn heap_view_slot() -> u32 {
    view_title_limit() + 1
}

pub const LOOP_REPORT_ENTRIES: u32 = 1 << 16;

pub fn loop_report_slot() -> u32 {
    heap_view_slot() + 1
}

pub fn loop_report_entry(hash: u64, offset: u32) -> (u32, [u32; 4]) {
    let (hi, lo) = ((hash >> 32) as u32, hash as u32);
    let entry = (lo ^ offset.wrapping_mul(0x9e37_79b1)) & (LOOP_REPORT_ENTRIES - 1);
    (entry, [hi, lo, offset, hi ^ lo ^ offset ^ LOOP_REPORT_MARK])
}

const LOOP_REPORT_MARK: u32 = 0x4c4f_4f50;

pub fn loop_report_read(d: [u32; 4]) -> Option<(u64, u32)> {
    (d[3] == d[0] ^ d[1] ^ d[2] ^ LOOP_REPORT_MARK).then(|| (u64::from(d[0]) << 32 | u64::from(d[1]), d[2]))
}

pub const SLOT_MEMORY: u8 = 254;
pub const SLOT_FAULTS: u8 = 253;
pub const MEMORY_PAGES: u32 = 1 << 21;
pub const MEMORY_FAULTS: u32 = 4096;
pub const USER_MEMORY_BASE: u32 = 0x100;
pub const USER_VIEW_ADDRESS: u32 = 0x101;
pub const USER_VIEW_BIAS: u32 = 0x103;
pub const USER_GROUP_BASE: u32 = 0x104;
pub const USER_QUAD_MASK: u32 = 0x109;
pub const USER_ZERO: u32 = 0x10a;

pub(crate) mod flags {
    pub const RAW_BUFFERS: u64 = 1 << 4;
    pub const DOUBLES: u64 = 1 << 2;
    pub const EARLY_DEPTH: u64 = 1 << 3;
    pub const STENCIL_REF: u64 = 1 << 11;
    pub const TYPED_UAV_LOADS: u64 = 1 << 13;
    pub const UAVS_64: u64 = 1 << 15;
    pub const WAVE_OPS: u64 = 1 << 19;
    pub const BARYCENTRICS: u64 = 1 << 22;
    pub const INT64: u64 = 1 << 20;
    pub const ATOMIC_TYPED64: u64 = 1 << 27;
    pub const ATOMIC_HEAP64: u64 = 1 << 32;
    pub const RAYTRACING_TIER_1_1: u64 = 1 << 25;
    pub const ROVS: u64 = 1 << 18;
    pub const RESOURCE_HEAP: u64 = 1 << 30;
    pub const SAMPLER_HEAP: u64 = 1 << 31;
}

pub(crate) struct Types {
    pub void: Ty,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub handle: Ty,
    pub props: Ty,
    pub bind: Ty,
    pub cbuf_ret: Ty,
    pub res_ret: Ty,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Mesh {
    pub max_vertices: u32,
    pub max_primitives: u32,
    pub topology: u8,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub max_vertices: u32,
}

static VIEW_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn set_view_heap_limit(null_slot: u32) {
    VIEW_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

pub fn view_heap_limit() -> u32 {
    VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

static TITLE_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn set_view_title_limit(null_slot: u32) {
    TITLE_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

pub fn view_title_limit() -> u32 {
    TITLE_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Shader {
    pub m: Module,
    pub t: Types,
    pub pixel: bool,
    pub quad_mask: bool,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    pub prims: Vec<SigElement>,
    pub mesh: Option<Mesh>,
    pub geometry: Option<Geometry>,
    pub user_data: u32,
    pub samplers: u32,
    table_samplers: Vec<(u8, bool, V)>,
    pub cmp_samplers: u64,
    pub root_cbvs: Vec<(u8, V)>,
    pub root_srvs: Vec<(u8, V)>,
    pub root_uavs: Vec<(u8, V)>,
    pub flags: u64,
    pub paired: bool,
    pub ordered_views: bool,
    pub coherent_views: bool,
    pub threads: Option<[u32; 3]>,
    pub wave_size: Option<u32>,
    pub lds_dwords: u32,
    lds: Option<V>,
    main: V,
    pub entry: usize,
}

impl Shader {
    pub fn flat_group(&self) -> bool {
        match (self.threads, self.wave_size, self.mesh) {
            (Some(t), Some(wave), None) => {
                wave != 0 && t[0] % wave != 0 && t.iter().product::<u32>() % wave == 0
            }
            _ => false,
        }
    }

    pub fn host_threads(&self) -> Option<[u32; 3]> {
        let t = self.threads?;
        Some(if self.flat_group() { [t.iter().product(), 1, 1] } else { t })
    }

    pub fn new(pixel: bool) -> Self {
        let mut m = Module::default();
        let void = m.void();
        let i1 = m.int(1);
        let i8 = m.int(8);
        let i32 = m.int(32);
        let f32 = m.float();
        let i8p = m.ptr(i8);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32, i32]);
        let bind = m.named_struct("dx.types.ResBind", vec![i32, i32, i32, i8]);
        let cbuf_ret = m.named_struct("dx.types.CBufRet.i32", vec![i32, i32, i32, i32]);
        let res_ret = m.named_struct("dx.types.ResRet.f32", vec![f32, f32, f32, f32, i32]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let main = m.function("main", main_ty, None, true);
        let entry = m.new_block();
        Shader {
            m,
            t: Types {
                void,
                i1,
                i32,
                f32,
                handle,
                props,
                bind,
                cbuf_ret,
                res_ret,
            },
            pixel,
            quad_mask: false,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh: None,
            geometry: None,
            user_data: 0,
            samplers: 0,
            table_samplers: Vec::new(),
            cmp_samplers: 0,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            flags: 0,
            paired: false,
            ordered_views: false,
            coherent_views: false,
            threads: None,
            wave_size: None,
            lds_dwords: 0,
            lds: None,
            main,
            entry,
        }
    }

    pub fn pair_lanes(&mut self, mode: u32) -> Result<(), &'static str> {
        let threads = self.threads.map(|t| t.iter().product::<u32>());
        let no_memory = self.lds_dwords == 0 && self.lds.is_none();
        let group = match (threads, self.wave_size, self.mesh) {
            (Some(g), Some(64), None) if g % 64 == 0 && (no_memory || g == 64) => g,
            _ => {
                return Err(
                    "lane pairs: not a compute program of whole 64-lane waves, with group memory only in one wave",
                );
            }
        };
        let counter = if group > 64 {
            self.lds_dwords = 1;
            Some((self.lds(), 0, mode))
        } else {
            None
        };
        self.m.pair_lanes(counter)?;
        self.paired = true;
        self.threads = Some([group / 2, 1, 1]);
        self.wave_size = Some(32);
        self.flags |= flags::WAVE_OPS;
        Ok(())
    }

    pub fn lds(&mut self) -> V {
        if let Some(g) = self.lds {
            return g;
        }
        let arr = self.m.array(self.lds_dwords, self.t.i32);
        let g = self.m.global("lds", arr, 3);
        self.lds = Some(g);
        g
    }

    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        #[cfg(test)]
        record(|| name.to_owned());
        let mut bounded_stack = [V::Const(0); 16];
        let bounded_heap: Vec<V>;
        let args = match opcode {
            139 | 140 | 68 | 69 | 79 | 78 => {
                let at = if opcode == 78 { 2 } else { 1 };
                let most = if matches!(opcode, 68 | 69) { 0x07ff_ffff } else { 0x7fff_ffc0 };
                let i32t = self.t.i32;
                if args.len() > at && self.m.type_of(args[at]) == i32t {
                    let last = self.m.i32(most);
                    let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[args[at], last]);
                    if args.len() <= bounded_stack.len() {
                        bounded_stack[..args.len()].copy_from_slice(args);
                        bounded_stack[at] = v;
                        &bounded_stack[..args.len()]
                    } else {
                        let mut all = args.to_vec();
                        all[at] = v;
                        bounded_heap = all;
                        &bounded_heap[..]
                    }
                } else {
                    args
                }
            }
            _ => args,
        };
        let f = if let Some(f) = self.m.existing_dx_op(name, ret, self.t.i32, args) {
            f
        } else {
            let mut params = Vec::with_capacity(1 + args.len());
            params.push(self.t.i32);
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            self.m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false)
        };
        let mut all = Vec::with_capacity(1 + args.len());
        all.push(self.m.i32(opcode));
        all.extend_from_slice(args);
        self.m.call(block, f, all)
    }

    pub fn user_data_handle(&mut self) -> V {
        let bind = [
            self.m.i32(0),
            self.m.i32(0),
            self.m.i32(USER_DATA_SPACE),
            self.m.i8(2),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let block = self.entry;
        let (i, f) = (self.m.i32(0), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        self.annotate(block, h, 13, u32::MAX)
    }

    pub fn root_cbv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_cbvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.root_cbvs.push((slot, h));
        h
    }

    pub fn fixed_texture(&mut self, slot: u8, uav: bool) -> V {
        let roots = if uav { &self.root_uavs } else { &self.root_srvs };
        if let Some(&(_, h)) = roots.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(u8::from(uav))];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let h = self.op(self.entry, "createHandleFromBinding", Attr::ReadNone,
            self.t.handle, 217, &[bind, r, f]);
        let (shape, component) = super::promote::texture_props(slot, uav)
            .unwrap_or((if uav { 0x1002 } else { 2 }, 0x409));
        let h = self.annotate(self.entry, h, shape, component);
        if uav {
            self.root_uavs.push((slot, h));
        } else {
            self.root_srvs.push((slot, h));
        }
        h
    }

    fn texture_variable(&mut self, writable: bool, shape: u32, component: u32) -> V {
        let resource = match shape {
            1 => "Texture1D",
            4 => "Texture3D",
            5 => "TextureCube",
            6 => "Texture1DArray",
            7 => "Texture2DArray",
            9 => "TextureCubeArray",
            10 => "Buffer",
            _ => "Texture2D",
        };
        let (name, scalar) = if component & 0xff == 5 { ("unsigned int", self.t.i32) } else { ("float", self.t.f32) };
        let prefix = if writable { "RW" } else { "" };
        let (name, field) = if component >> 8 == 1 {
            (format!("class.{prefix}{resource}<{name}>"), scalar)
        } else {
            (format!("class.{prefix}{resource}<vector<{name}, 4> >"), self.m.vector(4, scalar))
        };
        let ty = self.m.named_struct(&name, vec![field]);
        let ptr = self.m.ptr(ty);
        self.m.undef(ptr)
    }

    pub fn root_srv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_srvs.push((slot, h));
        h
    }

    pub fn rtas_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 16, 0);
        self.flags |= flags::RAW_BUFFERS | flags::RAYTRACING_TIER_1_1;
        self.root_srvs.push((slot, h));
        h
    }

    pub fn root_uav_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_uavs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_uavs.push((slot, h));
        h
    }

    pub fn fixed_sampler(&mut self, slot: u8, cmp: bool) -> V {
        if let Some(&(_, _, h)) = self.table_samplers.iter().find(|r| r.0 == slot) {
            return h;
        }
        let h = self.sampler_binding(self.entry, u32::from(slot), cmp);
        self.table_samplers.push((slot, cmp, h));
        h
    }

    pub fn sampler_handle(&mut self, block: usize, n: u32) -> V {
        self.sampler_binding(block, n, self.cmp_samplers >> n & 1 != 0)
    }

    fn sampler_binding(&mut self, block: usize, n: u32, comparison: bool) -> V {
        let bind = [
            self.m.i32(n),
            self.m.i32(n),
            self.m.i32(SAMPLER_SPACE),
            self.m.i8(3),
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let (i, f) = (self.m.i32(n), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        let cmp = if comparison {
            0x8000
        } else {
            0
        };
        self.annotate(block, h, 14 | cmp, 0)
    }

    pub fn annotate(&mut self, block: usize, h: V, props0: u32, props1: u32) -> V {
        #[cfg(test)]
        record(|| format!("handle {props0:#x} {props1:#x}"));
        let p = [self.m.i32(props0), self.m.i32(props1)];
        let p = self.m.aggregate(self.t.props, &p);
        self.op(
            block,
            "annotateHandle",
            Attr::ReadNone,
            self.t.handle,
            216,
            &[h, p],
        )
    }

    pub fn heap_handle(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
    ) -> V {
        let nonuniform = nonuniform
            || (!matches!(index, V::Const(_)) && super::lower::heap_nonuniform_here());
        let index = if (self.pixel || super::lower::heap_first_lane_all())
            && !super::lower::in_lane_pairs()
            && !nonuniform
            && !matches!(index, V::Const(_))
            && super::lower::heap_first_lane()
        {
            self.flags |= flags::WAVE_OPS;
            let i32t = self.t.i32;
            self.op(block, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[index])
        } else {
            index
        };
        let limit = VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
        let index = if !sampler && limit != 0 {
            let null = self.m.i32(limit);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, null]);
            v
        } else if sampler {
            let last = self.m.i32(2047);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
            v
        } else {
            index
        };
        self.flags |= if sampler {
            flags::SAMPLER_HEAP
        } else {
            flags::RESOURCE_HEAP
        };
        #[cfg(test)]
        HEAP_HANDLES.with(|h| h.borrow_mut().push((sampler, nonuniform)));
        let (s, n) = (self.m.bool(sampler), self.m.bool(nonuniform));
        let h = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[index, s, n],
        );
        let props0 = if self.ordered_views && props.0 & 0x1000 != 0 {
            self.flags |= flags::ROVS;
            props.0 | 0x2000
        } else {
            props.0
        };
        let props0 = coherent_props(props0, self.coherent_views);
        self.annotate(block, h, props0, props.1)
    }

    pub fn report_loop(&mut self, block: usize, hash: u64, offset: u32) {
        let (entry, d) = loop_report_entry(hash, offset);
        let slot = self.m.i32(loop_report_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let h = self.op(block, "createHandleFromHeap", Attr::ReadNone, self.t.handle, 218, &[slot, s, n]);
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        let at = self.m.i32(entry * 16);
        let undef = self.m.undef(self.t.i32);
        let [d0, d1, d2, d3] = d.map(|x| self.m.i32(x));
        let (all, align) = (self.m.i8(15), self.m.i32(4));
        let void = self.t.void;
        self.op(block, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[h, at, undef, d0, d1, d2, d3, all, align]);
    }

    pub fn kill_by_quad_mask(&mut self, block: usize, position: usize, mask: V) {
        use super::bitcode::{Bin, Cast, pred};
        self.inputs[position].usage |= 0b11;
        let one = self.m.i32(1);
        let parity = |s: &mut Self, col: u8| {
            let args = [s.m.i32(position as u32), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
            let f = s.op(block, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
            let i = s.m.cast(block, Cast::FpToUi, f, s.t.i32);
            s.m.bin(block, Bin::And, i, one)
        };
        let x = parity(self, 0);
        let y = parity(self, 1);
        let y = self.m.bin(block, Bin::Shl, y, one);
        let bit = self.m.bin(block, Bin::Or, x, y);
        let shifted = self.m.bin(block, Bin::LShr, mask, bit);
        let keep = self.m.bin(block, Bin::And, shifted, one);
        let zero = self.m.i32(0);
        let kill = self.m.cmp(block, pred::EQ, keep, zero);
        self.op(block, "discard", Attr::NoUnwind, self.t.void, 82, &[kill]);
    }

    pub(crate) fn try_fold_mesh_wave32(&mut self) -> bool {
        if !super::host_waves_always_32() {
            return false;
        }
        let Some(mesh) = self.mesh else {
            return false;
        };
        if mesh.topology != 2 || self.lds_dwords != 0 || self.lds.is_some() {
            return false;
        }
        if self.wave_size.is_some_and(|w| w != 32) {
            return false;
        }
        let Some([threads, 1, 1]) = self.threads else {
            return false;
        };
        if threads <= 32 || threads % 32 != 0 || threads > 128 {
            return false;
        }
        let passes = threads / 32;
        let ahead = super::lean::reads_ahead() && self.m.mesh_reads_ahead(passes, self.t.i32);
        if ahead || self.m.fold_mesh_wave32(passes, self.t.i32) {
            self.m.drop_unused_functions();
            self.threads = Some([32, 1, 1]);
            #[cfg(test)]
            MESH_FOLDS.set(MESH_FOLDS.get() + 1);
            true
        } else {
            false
        }
    }

    fn clean_up(&mut self) {
        #[cfg(test)]
        let base_passes = TEST_OPT_MASK.get().unwrap_or_else(super::shader_opt);
        #[cfg(not(test))]
        let base_passes = super::shader_opt();
        let passes = effective_module_passes(stage_passes(
            base_passes & super::bitcode::opt::MODULE,
            self.pixel,
            super::host_nvidia(),
            super::by_hash::current_hash(),
        ));
        if passes == 0 {
            return;
        }
        self.m.cap_heap_handle_hoist = super::hoist_cap() && self.pixel;
        self.m.select_trees = super::select_trees();
        self.m.optimise(passes);
        static TABLE_BOUNDS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if (self.pixel && pixel_table(super::by_hash::current_hash())
            || self.threads.is_some() && self.mesh.is_none() && self.geometry.is_none()
            && *TABLE_BOUNDS.get_or_init(|| std::env::var("LEILA_SHADER_TABLE_BOUNDS").as_deref() == Ok("1")))
            && self.m.trim_table_bounds()
        {
            self.m.drop_unused_functions();
        }
        if passes & (super::bitcode::opt::WATERFALL | super::bitcode::opt::REGISTER_WATERFALL) != 0
            && self.mesh.is_some()
            && super::host_waves_always_32()
            && self.wave_size.is_none_or(|w| w == 32)
            && self.m.collapse_waterfalls(passes) != 0
        {
            self.m.drop_unused_functions();
        }
        static NATIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let compute = !self.pixel
            && self.threads.is_some()
            && self.mesh.is_none()
            && self.geometry.is_none()
            && !self.paired;
        let wave_gated = compute
            && passes & super::bitcode::opt::WAVE_GATES != 0
            && self.m.guard_material_work();
        if compute && passes & super::bitcode::opt::WAVE_GATES == 0
            && *NATIVE.get_or_init(|| std::env::var("LEILA_SHADER_NATIVE_GATES").as_deref() == Ok("1"))
        {
            self.m.guard_private_work(true);
        }
        let used = self.m.usage();
        if wave_gated && used.wave_ops {
            self.flags |= flags::WAVE_OPS;
        }
        self.keep_flags_of(&used);
        if recover_early_depth(
            self.pixel,
            self.quad_mask,
            super::lower::early_depth_recover(),
            &self.outputs,
            &used,
        ) {
            self.flags |= flags::EARLY_DEPTH;
        }
    }

    fn keep_flags_of(&mut self, used: &super::bitcode::opt::Usage) {
        for (flag, used) in [
            (flags::WAVE_OPS, used.wave_ops),
            (flags::INT64, used.int64),
            (flags::TYPED_UAV_LOADS, used.typed_uav_loads),
            (flags::RESOURCE_HEAP, used.heap_views),
            (flags::SAMPLER_HEAP, used.heap_samplers),
            (flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64, used.atomic64),
        ] {
            if !used {
                self.flags &= !flag;
            }
        }
    }

    pub(super) fn drop_dead(&mut self) {
        self.m.drop_dead();
        let used = self.m.usage();
        self.keep_flags_of(&used);
    }

    pub(super) fn name_strict_outputs(&mut self) {
        if !self.m.fast_fp {
            return;
        }
        let exact = self.outputs.iter().enumerate().filter(|(_, el)| matches!(el.kind, 3 | 4 | 5 | 17 | 18 | 19));
        self.m.strict_outputs = exact.map(|(id, _)| id as u32).collect();
    }

    pub fn finish(mut self) -> Vec<u8> {
        let ud_size = (self.user_data * 4).next_multiple_of(16);
        self.fix_user_data_size(ud_size);
        if super::lower::fast_fp_on() {
            self.m.fast_fp = true;
            self.name_strict_outputs();
        }
        self.clean_up();
        super::lean::cut_outputs(&mut self);
        super::lean::cut_inputs(&mut self);
        if self.root_uavs.len() > 8 {
            self.flags |= flags::UAVS_64;
        }
        self.try_fold_mesh_wave32();
        if self.pixel
            && self.threads.is_none()
            && self.mesh.is_none()
            && self.geometry.is_none()
            && super::lower::defer_pixel_discards()
        {
            self.m.unify_pixel_discards();
        }
        LAST_BARRIERS.set(self.m.barrier_count());
        #[cfg(test)]
        LISTING.with(|l| l.replace(self.m.listing()));
        let mut resources = None;
        let mut bindings = Vec::new();
        let i32c = |s: &mut Self, v: u32| {
            let c = s.m.i32(v);
            s.m.md_value(c)
        };
        if self.user_data > 0
            || self.samplers > 0 || !self.table_samplers.is_empty()
            || !self.root_cbvs.is_empty()
            || !self.root_srvs.is_empty()
            || !self.root_uavs.is_empty()
        {
            let empty = self.m.md_str("");
            let mut cbvs = None;
            let mut cbv_list = Vec::new();
            if self.user_data > 0 {
                let arr = self.m.array(self.user_data.next_multiple_of(4), self.t.i32);
                let ty = self.m.named_struct("UserData", vec![arr]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let ops = vec![
                    Some(i32c(&mut self, 0)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, USER_DATA_SPACE)),
                    Some(i32c(&mut self, 0)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, ud_size)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: USER_DATA_SPACE,
                    register: 0,
                    dxil_kind: 13,
                });
            }
            let blob = self.m.array(16384, self.t.i32);
            let ty = self.m.named_struct("RootCbv", vec![blob]);
            let p = self.m.ptr(ty);
            let u = self.m.undef(p);
            for (slot, _) in self.root_cbvs.clone() {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, ROOT_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: ROOT_CBV_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            if !cbv_list.is_empty() {
                cbvs = Some(self.m.md_node(cbv_list));
            }
            let mut srvs = None;
            if !self.root_srvs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_srvs.clone().into_iter().enumerate() {
                    let rtas = super::sites::is_rtas_slot(slot);
                    let resource = super::promote::texture_props(slot, false);
                    let typed = super::promote::typed(slot) || resource.is_some();
                    let (u, shape, extra) = if typed {
                        let (shape, component) = resource.unwrap_or((2, 0x409));
                        let shape = shape & 0xff;
                        let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, component & 0xff))];
                        (self.texture_variable(false, shape, component), shape, Some(self.m.md_node(extra)))
                    } else if rtas {
                        let ty = self.m.named_struct("struct.RaytracingAccelerationStructure", vec![self.t.i32]);
                        let p = self.m.ptr(ty);
                        let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, 4))];
                        (self.m.undef(p), 16, Some(self.m.md_node(extra)))
                    } else {
                        (u, 11, None)
                    };
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, shape)),
                        Some(i32c(&mut self, 0)),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: if typed { 3 } else { 4 },
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: shape,
                    });
                }
                srvs = Some(self.m.md_node(list));
            }
            let mut uavs = None;
            if !self.root_uavs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let no = self.m.bool(false);
                let no = self.m.md_value(no);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_uavs.clone().into_iter().enumerate() {
                    let resource = super::promote::texture_props(slot, true);
                    let typed = super::promote::typed(slot) || resource.is_some();
                    let (u, shape, extra) = if typed {
                        let (shape, component) = resource.unwrap_or((2, 0x409));
                        let shape = shape & 0xff;
                        let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, component & 0xff))];
                        (self.texture_variable(true, shape, component), shape, Some(self.m.md_node(extra)))
                    } else {
                        (u, 11, None)
                    };
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, shape)),
                        Some(no),
                        Some(no),
                        Some(no),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: if typed { 6 } else { 7 },
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: shape,
                    });
                }
                uavs = Some(self.m.md_node(list));
            }
            let mut samplers = None;
            if self.samplers > 0 || !self.table_samplers.is_empty() {
                let ty = self.m.named_struct("struct.SamplerState", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                let mut slots: Vec<_> = (0..self.samplers)
                    .map(|n| (n, (self.cmp_samplers >> n & 1) as u32)).collect();
                slots.extend(self.table_samplers.iter().map(|&(n, cmp, _)| (u32::from(n), u32::from(cmp))));
                for (id, (n, kind)) in slots.into_iter().enumerate() {
                    let ops = vec![
                        Some(i32c(&mut self, id as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, SAMPLER_SPACE)),
                        Some(i32c(&mut self, n)),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, kind)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: SAMPLER_SPACE,
                        register: n,
                        dxil_kind: 14,
                    });
                }
                samplers = Some(self.m.md_node(list));
            }
            resources = Some(self.m.md_node(vec![srvs, uavs, cbvs, samplers]));
            bindings.sort_by_key(|b| match b.kind {
                2 => 0,
                1 => 1,
                6 | 7 => 3,
                _ => 2,
            });
        }
        if let Some(r) = resources {
            self.m.named_md("dx.resources", vec![r]);
        }

        let graphics = self.threads.is_none() || self.mesh.is_some();
        if graphics {
            let scalars = |els: &[SigElement]| {
                els.iter()
                    .filter_map(|e| e.row.map(|r| r * 4 + u32::from(e.col + e.cols)))
                    .max()
                    .unwrap_or(0)
            };
            let (ni, no) = (scalars(&self.inputs), scalars(&self.outputs));
            let mut view = vec![ni, no];
            if self.mesh.is_some() {
                view.push(scalars(&self.prims));
            }
            for _ in 0..ni {
                for k in 0..no.div_ceil(32) {
                    let bits = (no - 32 * k).min(32);
                    view.push(if bits == 32 {
                        u32::MAX
                    } else {
                        (1 << bits) - 1
                    });
                }
            }
            if self.geometry.is_some() {
                view.extend([0, 0, 0]);
            }
            let arr = self.m.array(view.len() as u32, self.t.i32);
            let elems: Vec<V> = view.iter().map(|&v| self.m.i32(v)).collect();
            let arr = self.m.aggregate(arr, &elems);
            let arr = self.m.md_value(arr);
            let view_node = self.m.md_node(vec![Some(arr)]);
            self.m.named_md("dx.viewIdState", vec![view_node]);
        }

        let sigs = if graphics {
            let ins = self.signature_md(self.inputs.clone());
            let outs = self.signature_md(self.outputs.clone());
            let prims = self.signature_md(self.prims.clone());
            Some(self.m.md_node(vec![ins, outs, prims]))
        } else {
            None
        };
        if self.pixel && self.outputs.iter().any(|o| o.kind == 20) {
            self.flags |= flags::STENCIL_REF;
        }
        let mut props = Vec::new();
        if self.flags != 0 {
            props.push(i32c(&mut self, 0));
            let i64t = self.m.int(64);
            let f = self.m.int_const(i64t, self.flags as i64);
            props.push(self.m.md_value(f));
        }
        if let Some(g) = self.geometry {
            props.push(i32c(&mut self, 1));
            let state = [3, g.max_vertices, 1, 5, 1].map(|n| Some(i32c(&mut self, n)));
            props.push(self.m.md_node(state.to_vec()));
        }
        if let Some(threads) = self.host_threads() {
            let t = threads.map(|n| Some(i32c(&mut self, n)));
            let t = self.m.md_node(t.to_vec());
            match self.mesh {
                Some(mesh) => {
                    props.push(i32c(&mut self, 9));
                    let state = [
                        mesh.max_vertices,
                        mesh.max_primitives,
                        mesh.topology.into(),
                        0,
                    ]
                    .map(|n| Some(i32c(&mut self, n)));
                    let mut node = vec![Some(t)];
                    node.extend(state);
                    props.push(self.m.md_node(node));
                }
                None => {
                    props.push(i32c(&mut self, 4));
                    props.push(t);
                }
            }
        }
        let pinned = self
            .wave_size
            .filter(|&n| !(super::lower::unpinned_on() && super::lower::pin_droppable(n)));
        if let Some(n) = pinned {
            props.push(i32c(&mut self, 11));
            let n = Some(i32c(&mut self, n));
            props.push(self.m.md_node(vec![n]));
        }
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.m.md_str("main");
        let entry = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, resources, props]);

        let ident = self.m.md_str("leila");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let one = i32c(&mut self, 1);
        let six = i32c(&mut self, 6);
        let version = self.m.md_node(vec![Some(one), Some(six)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        let (name, kind) = match (self.threads, self.pixel) {
            _ if self.mesh.is_some() => ("ms", 13u32),
            _ if self.geometry.is_some() => ("gs", 2),
            (Some(_), _) => ("cs", 5u32),
            (None, true) => ("ps", 0),
            (None, false) => ("vs", 1),
        };
        let name = self.m.md_str(name);
        let sm = self.m.md_node(vec![Some(name), Some(six), Some(six)]);
        self.m.named_md("dx.shaderModel", vec![sm]);
        self.m.named_md("dx.entryPoints", vec![entry]);

        if super::join_edges() {
            self.m.skip_empty_edges();
        }
        self.m.single_latches();
        let bitcode = self.m.write();
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((kind << 16 | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend(&bitcode);

        let mut features = 0u64;
        if self.flags & flags::DOUBLES != 0 {
            features |= 0x1;
        }
        if self.flags & flags::STENCIL_REF != 0 {
            features |= 0x200;
        }
        if self.flags & flags::UAVS_64 != 0 {
            features |= 0x8;
        }
        if self.flags & flags::TYPED_UAV_LOADS != 0 {
            features |= 0x800;
        }
        if self.flags & flags::ROVS != 0 {
            features |= 0x1000;
        }
        if self.flags & flags::WAVE_OPS != 0 {
            features |= 0x4000;
        }
        if self.flags & flags::INT64 != 0 {
            features |= 0x8000;
        }
        if self.flags & flags::BARYCENTRICS != 0 {
            features |= 0x2_0000;
        }
        if self.flags & flags::RESOURCE_HEAP != 0 {
            features |= 0x200_0000;
        }
        if self.flags & flags::SAMPLER_HEAP != 0 {
            features |= 0x400_0000;
        }
        if self.flags & flags::ATOMIC_TYPED64 != 0 {
            features |= 0x40_0000;
        }
        if self.flags & flags::ATOMIC_HEAP64 != 0 {
            features |= 0x1000_0000;
        }
        if self.flags & flags::RAYTRACING_TIER_1_1 != 0 {
            features |= 0x10_0000;
        }
        let sfi0 = features.to_le_bytes();
        let isg1 = container::signature(&self.inputs, true);
        let osg1 = container::signature(&self.outputs, false);
        let flag = if self.pixel {
            self.outputs.iter().any(|o| (17..=19).contains(&o.kind))
        } else {
            self.outputs.iter().any(|o| o.kind == 3)
        };
        let psv0 = container::psv(&Psv {
            stage: kind as u8,
            flag: flag && self.threads.is_none(),
            inputs: &self.inputs,
            outputs: &self.outputs,
            prims: &self.prims,
            mesh: self.mesh.map(|m| (m, self.lds_dwords * 4)),
            geometry: self.geometry.map(|g| g.max_vertices),
            bindings: &bindings,
            threads: self.host_threads().unwrap_or_default(),
            wave_size: self.wave_size,
        });
        let hash = [0u8; 20];
        let psg1 = container::signature(&self.prims, false);
        let mut parts: Vec<(&[u8; 4], &[u8])> =
            vec![(b"SFI0", &sfi0), (b"ISG1", &isg1), (b"OSG1", &osg1)];
        if self.mesh.is_some() {
            parts.push((b"PSG1", &psg1));
        }
        parts.extend([(b"PSV0", &psv0[..]), (b"HASH", &hash), (b"DXIL", &dxil)]);
        container::build(&parts)
    }

    fn fix_user_data_size(&mut self, size: u32) {
        let old = [self.m.i32(13), self.m.i32(u32::MAX)];
        let old = self.m.aggregate(self.t.props, &old);
        let new = [self.m.i32(13), self.m.i32(size)];
        let new = self.m.aggregate(self.t.props, &new);
        self.m.replace_const(old, new);
    }

    fn signature_md(&mut self, elements: Vec<SigElement>) -> Option<Md> {
        if elements.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        for (id, e) in elements.iter().enumerate() {
            let c32 = |s: &mut Self, v: u32| {
                let c = s.m.i32(v);
                Some(s.m.md_value(c))
            };
            let c8 = |s: &mut Self, v: u8| {
                let c = s.m.i8(v);
                Some(s.m.md_value(c))
            };
            let idx = c32(self, e.index);
            let indices = Some(self.m.md_node(vec![idx]));
            let usage = if e.usage != 0 {
                let (tag, mask) = (c32(self, 3), c32(self, u32::from(e.usage)));
                Some(self.m.md_node(vec![tag, mask]))
            } else {
                None
            };
            let ops = vec![
                c32(self, id as u32),
                Some(self.m.md_str(&e.name)),
                c8(self, e.comp),
                c8(self, e.kind),
                indices,
                c8(self, e.interp),
                c32(self, 1),
                c8(self, e.cols),
                c32(self, e.row.unwrap_or(u32::MAX)),
                c8(self, if e.row.is_some() { e.col } else { u8::MAX }),
                usage,
            ];
            list.push(Some(self.m.md_node(ops)));
        }
        Some(self.m.md_node(list))
    }
}

fn recover_early_depth(
    pixel: bool,
    quad_mask: bool,
    recover: bool,
    outputs: &[SigElement],
    used: &super::bitcode::opt::Usage,
) -> bool {
    pixel
        && !quad_mask
        && recover
        && !used.discard
        && !used.uav_writes
        && !used.rovs
        && !outputs.iter().any(|o| matches!(o.kind, 14 | 17 | 18 | 19 | 20))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Bin, Term};

    #[test]
    fn bundle_ninth_bound_uav_requires_extended_slots() {
        for n in [8, 9] {
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            for slot in 0..n {
                s.root_uav_handle(slot);
            }
            s.m.terminate(s.entry, Term::Ret);
            let bytes = s.finish();
            let at = bytes.windows(4).position(|w| w == b"SFI0").unwrap();
            assert_eq!(bytes[at + 8] & 8 != 0, n > 8);
        }
    }

    #[test]
    fn heap_handle_first_lane_pixel_only() {
        let wave = |pixel: bool, on: bool, nonuniform: bool, constant: bool| {
            let mut s = Shader::new(pixel);
            let entry = s.entry;
            let zero = s.m.i32(0);
            let index = if constant {
                s.m.i32(42)
            } else {
                let i32t = s.t.i32;
                s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero])
            };
            crate::emit::lower::TEST_HEAP_FIRST_LANE.set(Some(on));
            s.heap_handle(entry, index, false, nonuniform, (11, 0));
            crate::emit::lower::TEST_HEAP_FIRST_LANE.set(None);
            s.flags & flags::WAVE_OPS != 0
        };
        assert!(wave(true, true, false, false));
        assert!(!wave(true, false, false, false));
        assert!(!wave(true, true, true, false));
        assert!(!wave(true, true, false, true));
        assert!(!wave(false, true, false, false));
    }

    #[test]
    fn heap_handle_first_lane_all_covers_other_stages_but_not_lane_pairs() {
        let wave = |pixel: bool, all: bool, pairs: bool| {
            let mut s = Shader::new(pixel);
            let entry = s.entry;
            let zero = s.m.i32(0);
            let i32t = s.t.i32;
            let index = s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
            crate::emit::lower::TEST_HEAP_FIRST_LANE.set(Some(true));
            crate::emit::lower::TEST_HEAP_FIRST_LANE_ALL.set(Some(all));
            let mut run = || {
                s.heap_handle(entry, index, false, false, (11, 0));
                s.flags & flags::WAVE_OPS != 0
            };
            let r = if pairs {
                crate::emit::lower::with_lane_pairs(&mut run)
            } else {
                run()
            };
            crate::emit::lower::TEST_HEAP_FIRST_LANE.set(None);
            crate::emit::lower::TEST_HEAP_FIRST_LANE_ALL.set(None);
            r
        };
        assert!(wave(true, false, false));
        assert!(!wave(false, false, false), "pixel-only by default");
        assert!(wave(false, true, false), "=all covers other stages");
        assert!(wave(true, true, false));
        assert!(!wave(false, true, true), "not in lane-paired compute");
    }

    #[test]
    fn heap_nonuniform_programs_mark_non_constant_indices_only() {
        let recorded = |pixel: bool, listed: bool, constant: bool| {
            let mut s = Shader::new(pixel);
            let entry = s.entry;
            let zero = s.m.i32(0);
            let index = if constant {
                s.m.i32(42)
            } else {
                let i32t = s.t.i32;
                s.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero])
            };
            HEAP_HANDLES.with(|h| h.borrow_mut().clear());
            crate::emit::lower::TEST_HEAP_NONUNIFORM.set(Some(listed));
            s.heap_handle(entry, index, false, false, (11, 0));
            crate::emit::lower::TEST_HEAP_NONUNIFORM.set(None);
            HEAP_HANDLES.with(|h| h.borrow().last().copied()).unwrap().1
        };
        assert!(recorded(false, true, false));
        assert!(recorded(true, true, false));
        assert!(!recorded(false, false, false));
        assert!(!recorded(false, true, true));
    }

    fn slow_op(
        s: &mut Shader,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        let mut params = vec![s.t.i32];
        params.extend(args.iter().map(|&a| s.m.type_of(a)));
        let fty = s.m.func_ty(ret, params);
        s.m.ptr(fty);
        let f = s.m.function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![s.m.i32(opcode)];
        all.extend(args);
        s.m.call(block, f, all)
    }

    fn build_shader(use_fast: bool) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let h_srv = s.root_srv_handle(0);
        let h_uav = s.root_uav_handle(1);
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let undef = s.m.undef(s.t.i32);
        let four = s.m.i32(4);
        let mask = s.m.i8(15);
        let i32t = s.t.i32;
        let res_ret = s.t.res_ret;
        let voidt = s.t.void;
        let mut acc = zero;
        for step in 0..16u32 {
            let off = s.m.i32(step * 4);
            let loaded = if use_fast {
                s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h_srv, off, undef, mask, four])
            } else {
                let last = s.m.i32(0x7fff_ffc0);
                let clamped = slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[off, last]);
                slow_op(&mut s, b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h_srv, clamped, undef, mask, four])
            };
            let v0 = s.m.extract(b, loaded, 0);
            let sum = if use_fast {
                s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[v0, acc])
            } else {
                slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[v0, acc])
            };
            acc = s.m.bin(b, Bin::Add, sum, one);
        }
        let store_off = s.m.i32(64);
        if use_fast {
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h_uav, store_off, undef, acc, acc, acc, acc, mask, four]);
        } else {
            let last = s.m.i32(0x7fff_ffc0);
            let clamped = slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[store_off, last]);
            slow_op(&mut s, b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h_uav, clamped, undef, acc, acc, acc, acc, mask, four]);
        }
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    #[test]
    fn shader_op_fast_path_matches_slow_path_bit_exact() {
        assert_eq!(build_shader(true), build_shader(false));
    }

    fn output_of_kind(kind: u8) -> SigElement {
        SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        }
    }

    #[test]
    fn early_depth_recovery_only_for_side_effect_free_pixel_shaders() {
        use crate::emit::bitcode::opt::Usage;
        let clean = Usage::default();
        let outputs = [output_of_kind(16)];
        assert!(recover_early_depth(true, false, true, &outputs, &clean));
        assert!(!recover_early_depth(true, false, false, &outputs, &clean), "switch off");
        assert!(!recover_early_depth(false, false, true, &outputs, &clean), "not pixel");
        assert!(!recover_early_depth(true, true, true, &outputs, &clean), "quad mask");
        for (name, used) in [
            ("discard", Usage { discard: true, ..clean }),
            ("uav_writes", Usage { uav_writes: true, ..clean }),
            ("rovs", Usage { rovs: true, ..clean }),
        ] {
            assert!(!recover_early_depth(true, false, true, &outputs, &used), "{name}");
        }
        for kind in [14u8, 17, 18, 19, 20] {
            let outs = [output_of_kind(kind)];
            assert!(!recover_early_depth(true, false, true, &outs, &clean), "output kind {kind}");
        }
    }

    #[test]
    fn usage_reports_discard_uav_writes_and_rovs() {
        let mut s = Shader::new(true);
        let b = s.entry;
        s.m.terminate(b, Term::Ret);
        let clean = s.m.usage();
        assert!(!clean.discard && !clean.uav_writes && !clean.rovs);

        let mut s = Shader::new(true);
        let b = s.entry;
        let voidt = s.t.void;
        slow_op(&mut s, b, "discard", Attr::NoUnwind, voidt, 82, &[]);
        s.m.terminate(b, Term::Ret);
        assert!(s.m.usage().discard);

        let mut s = Shader::new(true);
        let b = s.entry;
        let voidt = s.t.void;
        slow_op(&mut s, b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[]);
        s.m.terminate(b, Term::Ret);
        assert!(s.m.usage().uav_writes);

        let mut s = Shader::new(true);
        let b = s.entry;
        let i64t = s.m.int(64);
        slow_op(&mut s, b, "atomicBinOp.i64", Attr::NoUnwind, i64t, 78, &[]);
        s.m.terminate(b, Term::Ret);
        let used = s.m.usage();
        assert!(used.atomic64 && used.uav_writes);

        let mut s = Shader::new(true);
        let b = s.entry;
        let h = s.root_uav_handle(0);
        s.annotate(b, h, 11 | 0x1000 | 0x2000, 0);
        s.m.terminate(b, Term::Ret);
        assert!(s.m.usage().rovs);

        let mut s = Shader::new(true);
        let b = s.entry;
        s.root_uav_handle(0);
        s.m.terminate(b, Term::Ret);
        assert!(!s.m.usage().rovs, "a plain UAV handle is not a ROV");
    }

    #[test]
    fn finish_applies_early_depth_recovery_only_when_eligible() {
        let bytes = |recover: bool, discard: bool| {
            crate::emit::lower::TEST_EARLY_DEPTH_RECOVER.set(Some(recover));
            let mut s = Shader::new(true);
            let b = s.entry;
            if discard {
                let zero = s.m.i32(0);
                let one = s.m.i32(1);
                let cond = s.m.cmp(b, crate::emit::bitcode::pred::EQ, zero, one);
                s.op(b, "discard", Attr::NoUnwind, s.t.void, 82, &[cond]);
            }
            s.m.terminate(b, Term::Ret);
            let out = s.finish();
            crate::emit::lower::TEST_EARLY_DEPTH_RECOVER.set(None);
            out
        };
        assert_ne!(bytes(true, false), bytes(false, false), "eligible pixel shader gets EARLY_DEPTH");
        assert_eq!(bytes(true, true), bytes(false, true), "discarding pixel shader keeps its flags");
    }
}

#[cfg(test)]
thread_local! {
    static RECORDED: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn record(what: impl FnOnce() -> String) {
    RECORDED.with(|r| {
        if let Some(all) = r.borrow_mut().as_mut() {
            all.push(what());
        }
    });
}

#[cfg(test)]
pub(crate) fn recording<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    RECORDED.with(|r| *r.borrow_mut() = Some(Vec::new()));
    let out = f();
    let all = RECORDED.with(|r| r.borrow_mut().take()).unwrap_or_default();
    (out, all)
}

#[cfg(test)]
thread_local! {
    pub(crate) static MESH_FOLDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod mesh_fold_tests {
    use super::*;
    use super::super::bitcode::Term;

    #[test]
    fn a_mesh_whose_lanes_never_meet_folds_to_one_wave_of_32() {
        use super::super::lower::TEST_HOST_WAVE32;
        struct ResetWave(Option<bool>);
        impl Drop for ResetWave {
            fn drop(&mut self) {
                TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _guard = ResetWave(TEST_HOST_WAVE32.replace(Some(true)));

        let make_mesh = |out_rows: u32, with_lds: bool, with_barrier: bool, with_quad: bool, with_uav_store: bool| {
            let mut s = Shader::new(false);
            s.threads = Some([128, 1, 1]);
            s.mesh = Some(Mesh {
                max_vertices: 128,
                max_primitives: 128,
                topology: 2,
            });
            for row in 0..out_rows {
                s.outputs.push(SigElement {
                    name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                    index: if row == 0 { 0 } else { row - 1 },
                    kind: if row == 0 { 3 } else { 0 },
                    comp: 9,
                    interp: 0,
                    row: Some(row),
                    col: 0,
                    cols: 4,
                    usage: 0xF,
                    half: false,
                });
            }
            if with_lds {
                s.lds_dwords = 16;
                let _ = s.lds();
            }
            let b = s.entry;
            let void = s.t.void;
            let i32t = s.t.i32;
            let c128 = s.m.i32(128);
            s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[c128, c128]);
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if with_barrier {
                let m9 = s.m.i32(9);
                s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[m9]);
            }
            if with_quad {
                let lane0 = s.m.i32(0);
                let _ = s.op(b, "quadReadLaneAt.i32", Attr::NoUnwind, i32t, 122, &[tid, lane0]);
            }
            if with_uav_store {
                let uav = s.root_uav_handle(0);
                let zero = s.m.i32(0);
                let undef = s.m.undef(i32t);
                let mask = s.m.i8(1);
                let align = s.m.i32(4);
                s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, tid, undef, undef, undef, mask, align]);
            }
            let z = s.m.i32(0);
            let zero_f = s.m.f32(0);
            for col in 0..4u8 {
                let col = s.m.i8(col);
                let args = [z, z, col, zero_f, tid];
                s.op(b, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
            }
            s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[tid, z, z, z]);
            s.m.terminate(b, Term::Ret);
            s
        };
        let rows_written = |s: &Shader| {
            let mut vertices = Vec::new();
            let mut primitives = Vec::new();
            for lane in 0..32 {
                for (code, row) in s.m.mesh_rows_of_lane(lane) {
                    if code == 171 {
                        vertices.push(row);
                    } else {
                        primitives.push(row);
                    }
                }
            }
            vertices.sort_unstable();
            vertices.dedup();
            primitives.sort_unstable();
            (vertices, primitives)
        };
        let validate = |dxil: Vec<u8>, what: &str| {
            use super::super::validator::Validator;
            if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
                let mut copy = dxil;
                v.validate(&mut copy)
                    .unwrap_or_else(|e| panic!("{what}: DXIL validation failed: {e:?}"));
            }
        };

        TEST_HOST_WAVE32.set(Some(false));
        let mut s_wave64 = make_mesh(1, false, false, false, false);
        assert!(!s_wave64.try_fold_mesh_wave32());
        assert_eq!(s_wave64.threads, Some([128, 1, 1]));
        TEST_HOST_WAVE32.set(Some(true));

        for min in [8u32, 16] {
            struct ResetMin(Option<u32>);
            impl Drop for ResetMin {
                fn drop(&mut self) {
                    super::super::lower::TEST_HOST_MIN_WAVE.set(self.0);
                }
            }
            let _min = ResetMin(super::super::lower::TEST_HOST_MIN_WAVE.replace(Some(min)));
            let mut s = make_mesh(1, false, false, false, false);
            assert!(!s.try_fold_mesh_wave32(), "min wave {min}: must not fold");
            assert_eq!(s.threads, Some([128, 1, 1]));
        }

        for rows in [1, 9, 16] {
            let mut s = make_mesh(rows, false, false, false, false);
            assert!(s.try_fold_mesh_wave32(), "{rows} rows");
            assert_eq!(s.threads, Some([32, 1, 1]));
            let (counts_b0, counts_all, flat_calls, reached) = s.m.mesh_fold_summary();
            assert_eq!((counts_b0, counts_all), (1, 1), "setMeshOutputCounts once, in block 0");
            assert_eq!(flat_calls, 1, "flattenedThreadIdInGroup once, in block 0");
            assert!(reached >= 4, "entry, loop header, body, latch, exit");
            let (vertices, primitives) = rows_written(&s);
            let all: Vec<i64> = (0..128).collect();
            assert_eq!(vertices, all, "{rows} rows: each pass writes its own 32 vertices");
            assert_eq!(primitives, all, "{rows} rows: each primitive exactly once");
            let dxil = s.finish();
            assert!(!dxil.is_empty());
            validate(dxil, "folded");
        }

        let unfolded = make_mesh(1, false, false, false, false);
        let five = vec![(171, 5), (171, 5), (171, 5), (171, 5), (169, 5)];
        assert_eq!(unfolded.m.mesh_rows_of_lane(5), five);
        validate(unfolded.finish(), "unfolded");

        let early_return = |read_first: bool| {
            let mut s = make_mesh(1, false, false, false, false);
            let i32t = s.t.i32;
            let entry = s.entry;
            let tid = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if read_first {
                let _ = s.op(entry, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[tid]);
            }
            assert!(matches!(s.m.term(entry), Some(Term::Ret)), "the fixture ends in Ret");
            let rest = s.m.new_block();
            let early = s.m.new_block();
            let k64 = s.m.i32(64);
            let low = s.m.cmp(entry, super::super::bitcode::pred::IULT, tid, k64);
            s.m.terminate(entry, Term::CondBr(low, early, rest));
            s.m.terminate(early, Term::Ret);
            s.m.terminate(rest, Term::Ret);
            s
        };
        let mut refused = early_return(true);
        assert!(!refused.try_fold_mesh_wave32(), "early return + waveReadLaneFirst: no fold");
        assert_eq!(refused.threads, Some([128, 1, 1]));
        let mut folds = early_return(false);
        assert!(folds.try_fold_mesh_wave32(), "an early return alone still folds");

        use super::super::bitcode::{Bin, pred};
        #[derive(Clone, Copy, PartialEq)]
        enum Shape { Bounded, NoGuard, Unbounded, FirstLaneFixed }
        let limited_loop = |shape: Shape| {
            let mut s = make_mesh(1, false, false, false, false);
            let i32t = s.t.i32;
            let entry = s.entry;
            let tid = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            let first = s.op(entry, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[tid]);
            let k24 = s.m.i32(24);
            let n = match shape {
                Shape::Unbounded => tid,
                _ => s.m.bin(entry, Bin::LShr, tid, k24),
            };
            let (pre, header, check, latch, abort, done, skip) = (
                s.m.new_block(), s.m.new_block(), s.m.new_block(), s.m.new_block(),
                s.m.new_block(), s.m.new_block(), s.m.new_block(),
            );
            let zero = s.m.i32(0);
            if shape == Shape::NoGuard {
                s.m.terminate(entry, Term::Br(pre));
            } else {
                let none = s.m.cmp(entry, pred::EQ, n, zero);
                s.m.terminate(entry, Term::CondBr(none, skip, pre));
            }
            s.m.terminate(skip, Term::Br(done));
            s.m.terminate(pre, Term::Br(header));
            let count = s.m.phi(header, i32t);
            let i = s.m.phi(header, i32t);
            let one = s.m.i32(1);
            let i_next = s.m.bin(header, Bin::Add, i, one);
            s.m.terminate(header, Term::Br(check));
            let leave = if shape == Shape::FirstLaneFixed {
                s.m.cmp(check, pred::EQ, tid, first)
            } else {
                s.m.cmp(check, pred::EQ, i_next, n)
            };
            s.m.terminate(check, Term::CondBr(leave, done, latch));
            let next = s.m.bin(latch, Bin::Add, count, one);
            let k = s.m.i32(256);
            let more = s.m.cmp(latch, pred::IULT, next, k);
            s.m.terminate(latch, Term::CondBr(more, header, abort));
            s.m.set_phi(count, vec![(zero, pre), (next, latch)]);
            s.m.set_phi(i, vec![(zero, pre), (i_next, latch)]);
            s.m.terminate(abort, Term::Ret);
            s.m.terminate(done, Term::Ret);
            s
        };
        let mut bounded = limited_loop(Shape::Bounded);
        assert!(bounded.try_fold_mesh_wave32(), "a loop that ends before its limit folds");
        assert_eq!(bounded.threads, Some([32, 1, 1]));
        for (label, shape) in [
            ("no guard against 0", Shape::NoGuard),
            ("count with no bound", Shape::Unbounded),
            ("first-lane value fixed before the loop", Shape::FirstLaneFixed),
        ] {
            let mut s = limited_loop(shape);
            assert!(!s.try_fold_mesh_wave32(), "{label}: the limit may be reached, no fold");
            assert_eq!(s.threads, Some([128, 1, 1]), "{label}");
        }

        let own_counts = |guarded: bool, looped: bool| {
            let mut s = make_mesh(1, false, false, false, false);
            let (void, i32t) = (s.t.void, s.t.i32);
            let entry = s.entry;
            let old = s.m.take_body(entry);
            let (far, near, call, write, done) =
                (s.m.new_block(), s.m.new_block(), s.m.new_block(), s.m.new_block(), s.m.new_block());
            let (zero, one, k7, k40, k20) = (s.m.i32(0), s.m.i32(1), s.m.i32(7), s.m.i32(40), s.m.i32(20));
            let tid = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            let high = s.m.bin(entry, Bin::LShr, tid, k7);
            let none = s.m.cmp(entry, pred::EQ, high, zero);
            s.m.terminate(entry, Term::CondBr(none, near, far));
            let v_near = s.m.bin(near, Bin::Add, high, k40);
            let p_near = s.m.bin(near, Bin::Add, high, k20);
            s.m.terminate(near, Term::Br(call));
            s.m.terminate(far, Term::Br(call));
            let v = s.m.phi(call, i32t);
            let p = s.m.phi(call, i32t);
            s.m.set_phi(v, vec![(v_near, near), (one, far)]);
            s.m.set_phi(p, vec![(p_near, near), (one, far)]);
            s.op(call, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[v, p]);
            let mine = if guarded { s.m.cmp(call, pred::IULT, tid, v) } else { s.m.cmp(call, pred::IULE, high, tid) };
            s.m.terminate(call, Term::CondBr(mine, write, done));
            s.m.adopt_writes(&old, write, tid);
            let out = if looped { s.m.cmp(write, pred::EQ, tid, one) } else { none };
            let end = s.m.new_block();
            s.m.terminate(write, if looped { Term::CondBr(out, call, done) } else { Term::Br(done) });
            s.m.terminate(done, Term::Br(end));
            s.m.terminate(end, Term::Ret);
            if looped {
                s.m.set_phi(v, vec![(v_near, near), (one, far), (v, write)]);
                s.m.set_phi(p, vec![(p_near, near), (one, far), (p, write)]);
            }
            s
        };
        let mut s = own_counts(true, false);
        assert!(s.try_fold_mesh_wave32(), "own counts fold");
        assert_eq!(s.threads, Some([32, 1, 1]));
        assert_eq!(s.m.mesh_fold_summary().1, 1, "one count call");
        let (vertices, primitives) = rows_written(&s);
        assert_eq!(vertices, (0..40).collect::<Vec<i64>>());
        assert_eq!(primitives, (0..40).collect::<Vec<i64>>(), "(this fixture tests the vertex count alone)");
        validate(s.finish(), "own counts, folded");
        let mut s = own_counts(false, false);
        assert!(s.try_fold_mesh_wave32());
        assert_eq!(rows_written(&s).0, (0..64).collect::<Vec<i64>>(), "two passes of the four run");
        let mut s = own_counts(true, true);
        assert!(!s.try_fold_mesh_wave32(), "counts in a loop: no fold");
        assert_eq!(s.threads, Some([128, 1, 1]));

        {
            let mut s = make_mesh(1, false, false, false, false);
            let (entry, i32t, k31) = (s.entry, s.t.i32, s.m.i32(31));
            let x = s.op(entry, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            let bounded = s.m.bin(entry, Bin::And, x, k31);
            for (kind, by, moves) in [
                (Bin::UDiv, x, false),
                (Bin::SDiv, x, false),
                (Bin::URem, x, false),
                (Bin::LShr, x, false),
                (Bin::Shl, bounded, true),
                (Bin::Shl, k31, true),
                (Bin::Add, x, true),
            ] {
                let V::Inst(i) = s.m.bin(entry, kind, x, by) else { panic!("{kind:?} made no instruction") };
                assert_eq!(s.m.defined_anywhere(i), moves, "{kind:?}");
            }
        }

        let mut bad_rayquery = make_mesh(1, false, false, false, false);
        {
            let b = bad_rayquery.entry;
            let i32t = bad_rayquery.t.i32;
            let zero = bad_rayquery.m.i32(0);
            let _ = bad_rayquery.op(b, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[zero]);
        }
        let mut bad_wave64 = make_mesh(1, false, false, false, false);
        bad_wave64.wave_size = Some(64);

        for (label, mut bad) in [
            ("lds", make_mesh(1, true, false, false, false)),
            ("barrier", make_mesh(1, false, true, false, false)),
            ("quad", make_mesh(1, false, false, true, false)),
            ("uav_store", make_mesh(1, false, false, false, true)),
            ("allocateRayQuery", bad_rayquery),
            ("wave_size_64", bad_wave64),
        ] {
            assert!(!bad.try_fold_mesh_wave32(), "{label} mesh must NEVER fold to LS=32");
            assert_eq!(bad.threads, Some([128, 1, 1]), "{label} must preserve threads=[128,1,1]");
        }
    }
}

fn coherent_props(props: u32, coherent: bool) -> u32 {
    if coherent && props & 0x1000 != 0 { props | 0x4000 } else { props }
}

#[test]
fn coherence_preserves_view_kind_and_excludes_srvs() {
    for props in [0x100a, 0x100b, 0x900a, 0x500a, 0x300a] {
        assert_eq!(coherent_props(props, true), props | 0x4000);
        assert_eq!(coherent_props(props, false), props);
    }
    for props in [10, 11, 14, 0x800a] {
        assert_eq!(coherent_props(props, true), props);
    }
}

#[test]
#[ignore = "needs LEILA_TEST_CATALOG and the host's vendor to itself"]
fn amd_animation_graph_catalog() {
    use super::{set_host_amd, set_host_max_wave, set_host_nvidia, translate};
    let data = std::fs::read(std::env::var_os("LEILA_TEST_CATALOG").unwrap()).unwrap();
    assert_eq!(&data[..8], b"VICPSHD1");
    let mut rest = &data[8..];
    while rest.len() >= 4 {
        let len = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let (bytes, next) = rest[4..].split_at(len);
        rest = next;
        if !blake3::hash(bytes).to_hex().starts_with("0aa7934094794dbf") {
            continue;
        }
        let coherent_uav = |s: &String| {
            s.strip_prefix("handle 0x")
                .and_then(|r| r.split(' ').next())
                .and_then(|p| u32::from_str_radix(p, 16).ok())
                .is_some_and(|p| p & 0x5000 == 0x5000)
        };
        set_host_max_wave(64);
        set_host_nvidia(false);
        set_host_amd(false);
        let (plain, ops) = recording(|| translate(bytes));
        let mut plain = plain.unwrap();
        assert!(!ops.iter().any(coherent_uav));
        set_host_amd(true);
        let (amd, ops) = recording(|| translate(bytes));
        let mut amd = amd.unwrap();
        let coherent = ops.iter().filter(|s| coherent_uav(s)).count();
        assert!(coherent > 0, "no coherent UAV in the animation graph");
        let (a, b) = (std::mem::take(&mut plain.dxil), std::mem::take(&mut amd.dxil));
        assert_ne!(a, b);
        assert!(plain == amd, "the animation graph's interface changed");
        set_host_amd(false);
        set_host_max_wave(32);
        set_host_nvidia(true);
        let (nv, ops) = recording(|| translate(bytes));
        assert!(!ops.iter().any(coherent_uav));
        set_host_nvidia(false);
        eprintln!("animation graph: {coherent} coherent UAV handles, {} -> {} bytes", a.len(), b.len());
        drop(nv.unwrap());
        return;
    }
    panic!("the animation graph is not in the catalog");
}

#[cfg(test)]
mod wave_gate_tests {
    use super::*;
    use crate::emit::bitcode::opt::{DEAD, WAVE_GATES};
    use crate::emit::bitcode::{Cast, Term, pred};

    fn gate_shader(pixel: bool, paired: bool) -> Shader {
        let mut s = Shader::new(pixel);
        if !pixel {
            s.threads = Some([64, 1, 1]);
        }
        s.paired = paired;
        let b = s.entry;
        let ptr_x = s.m.global("gx", s.t.f32, 3);
        let ptr_o = s.m.global("go", s.t.f32, 3);
        let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, tid, zero_i);
        let x = s.m.load(b, ptr_x);
        let one = s.m.f32(1.0f32.to_bits());
        let mut acc = x;
        for _ in 0..18 {
            acc = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, one]);
        }
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(b, cond, acc, zero_f);
        s.m.store(b, ptr_o, sel);
        s.m.terminate(b, Term::Ret);
        s
    }

    #[test]
    fn clean_up_wave_gates_compute_only_and_sets_wave_ops() {
        struct Reset(Option<u32>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_OPT_MASK.set(self.0);
            }
        }
        let _guard = Reset(TEST_OPT_MASK.replace(Some(WAVE_GATES | DEAD)));

        let mut compute = gate_shader(false, false);
        compute.clean_up();
        assert!(compute.m.usage().wave_ops, "compute program gets the wave vote");
        assert_ne!(compute.flags & flags::WAVE_OPS, 0, "WAVE_OPS flag follows the new vote");

        let mut pixel = gate_shader(true, false);
        pixel.clean_up();
        assert!(!pixel.m.usage().wave_ops, "pixel stage is never gated");
        assert_eq!(pixel.flags & flags::WAVE_OPS, 0);

        let mut paired = gate_shader(false, true);
        paired.clean_up();
        assert!(!paired.m.usage().wave_ops, "paired lanes are never gated");
        assert_eq!(paired.flags & flags::WAVE_OPS, 0);
    }

    #[test]
    fn wave_gated_compute_shader_finishes_and_validates() {
        struct Reset(Option<u32>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_OPT_MASK.set(self.0);
            }
        }
        let _guard = Reset(TEST_OPT_MASK.replace(Some(DEAD | 2)));
        let build = |gate: bool| {
            TEST_OPT_MASK.set(Some(if gate { WAVE_GATES | DEAD | 2 } else { DEAD | 2 }));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            s.lds_dwords = 4;
            let b = s.entry;
            let lds = s.lds();
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, s.t.i32, 96, &[]);
            let zero_i = s.m.i32(0);
            let one_i = s.m.i32(1);
            let p0 = s.m.element(b, lds, zero_i);
            let p1 = s.m.element(b, lds, one_i);
            let raw_x = s.m.load(b, p0);
            let x = s.m.cast(b, Cast::Bitcast, raw_x, s.t.f32);
            let cond = s.m.cmp(b, pred::NE, tid, zero_i);
            let one_f = s.m.f32(1.0f32.to_bits());
            let mut acc = x;
            for _ in 0..18 {
                acc = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, one_f]);
            }
            let zero_f = s.m.f32(0.0f32.to_bits());
            let sel = s.m.select(b, cond, acc, zero_f);
            let out_bits = s.m.cast(b, Cast::Bitcast, sel, s.t.i32);
            s.m.store(b, p1, out_bits);
            s.m.terminate(b, Term::Ret);
            s.finish()
        };

        let mut dxil = build(true);
        let plain = build(false);
        assert_ne!(dxil, plain, "the wave gate must change the finished module");
        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut dxil).expect("DXIL validation of wave-gated compute shader");
        }
    }
}
