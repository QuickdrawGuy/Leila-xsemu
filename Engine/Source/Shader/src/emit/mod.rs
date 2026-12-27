mod alike;
mod bitcode;
#[cfg(test)]
mod buffer_tests;
#[cfg(test)]
mod partial_wave_tests;
pub(crate) mod by_hash;
pub use by_hash::{code_key, enable_auto_lane_pairs, rules_for};
pub use by_hash::{RR_RAW, RrRaw, rr_raw};
pub mod sites;
mod container;
mod counted;
pub mod focus;
pub mod cube_array;
mod uniform_joins;
mod tuned;
#[cfg(any(feature = "host", all(test, windows)))]
pub mod host;
pub mod lean;
mod lower;
pub use lower::promote;
use lower::branch_gradients;
pub use lower::root_srv;
mod made;
mod own_bits;
mod rect;
mod sampler;
mod shader;
mod threading;
pub mod validator;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use sampler::StaticSampler;
pub use lower::{
    INTEL_LDS_FENCE, INTEL_PERM_UBFE, heap_nonuniform_programs, host_amd, host_barycentrics, host_float_bits,
    host_inline_rt, host_intel, host_nvidia, host_ray_queries, host_rdna2, host_uses_wave32, host_waves_always_32,
    host_wine, intel_forms, intel_lds_fence, intel_perm_ubfe, nvidia_amd_paths, set_host_amd, set_host_barycentrics,
    set_host_inline_rt, set_host_intel, set_host_max_wave, set_host_min_wave, set_host_nvidia, set_host_ray_queries,
    set_host_rdna2, set_host_wine,
};
pub use lower::pin_droppable;
pub use rect::rect_list_gs;
pub use shader::{
    BYTES_IN_HEAP, CONSTANTS_IN_HEAP, CONSTANTS_REACH, MEMORY_FAULTS, MEMORY_PAGES, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEMORY, SHIFT_STRUCTURE, SLOT_SHIFTS, SLOT_STRIDES,
    SLOT_STRIDES_COUNT, SLOT_TABLES, USER_DATA_SPACE, USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_ZERO,
    USER_VIEW_ADDRESS, USER_VIEW_BIAS, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS, heap_view_slot, set_view_heap_limit, set_view_title_limit, view_heap_limit, view_title_limit,
};
pub use shader::{LOOP_REPORT_ENTRIES, loop_report_read, loop_report_slot};

pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

pub fn loop_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(std::env::var("LEILA_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

pub fn loop_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("LEILA_LOOP_REPORT").is_some_and(|v| v != "0")
    })
}

fn on_off_word(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    }
}

pub fn loop_exit() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LOOP_EXIT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on_off_word(std::env::var("LEILA_LOOP_EXIT").ok().as_deref()).unwrap_or(false))
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_LOOP_EXIT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn join_edges() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on_off_word(std::env::var("LEILA_JOIN_EDGES").ok().as_deref()).unwrap_or(false))
}

pub fn shader_opt() -> u32 {
    #[cfg(test)]
    if let Some(mask) = shader::TEST_OPT_MASK.get() {
        return mask;
    }
    if let Some(passes) = tuned::passes() { return passes; }
    static PASSES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PASSES.get_or_init(|| parse_shader_opt(std::env::var("LEILA_SHADER_OPT").ok().as_deref()))
}

fn parse_shader_opt(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    parsed.map_or(bitcode::opt::DEFAULT, |n| n & bitcode::opt::ALL)
}

fn parse_hoist_cap(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("1") || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true") => {
            Some(true)
        }
        Some(s) if s.eq_ignore_ascii_case("0") || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false") => {
            Some(false)
        }
        _ => None,
    }
}

fn hoist_cap_for(asked: Option<bool>, is_amd: bool) -> bool {
    asked.unwrap_or(false) && is_amd
}

pub fn select_trees() -> bool {
    if tuned::off(tuned::SELECT_TREES) { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_SELECT_TREES")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

pub fn hoist_cap() -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| parse_hoist_cap(std::env::var("LEILA_HOIST_CAP").ok().as_deref()));
    hoist_cap_for(asked, lower::host_amd())
}

fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    match parsed {
        Some(n) if n > 0 => n,
        _ => lower::LOOP_LIMIT,
    }
}

pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    pub dxil: Vec<u8>,
    pub user_data: Vec<UserData>,
    pub samplers: Vec<[u32; 4]>,
    pub static_samplers: Vec<StaticSampler>,
    pub root_cbvs: Vec<u8>,
    pub root_srvs: Vec<u8>,
    pub root_uavs: Vec<u8>,
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    pub half_views: Vec<(u8, u32)>,
    pub half_accesses: u32,
    pub lds_meetings: [u32; 2],
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    pub slot_views: Vec<(u8, u32)>,
}

pub const EVERY_ENTRY: u32 = u32::MAX;

impl HostShader {
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .filter(|u| promote::bundle(u).is_none() && promote::direct(u).is_none())
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    pub index: u32,
    pub slot: u8,
    pub root: RootType,
    pub dword: u32,
}

pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    let first = translate_for_host(container);
    if matches!(first, Err(ShaderError::Unsupported { .. }))
        && lower::host_runs_wave64()
        && !host_uses_wave32()
    {
        if let Ok(shader) = lower::with_forced_wave32(|| translate_for_host(container)) {
            return Ok(shader);
        }
    }
    first
}

pub fn with_raw_reflections<R>(raw: RrRaw, f: impl FnOnce() -> R) -> R {
    by_hash::with_rr_raw(raw, f)
}

pub fn translate_rr_raw(container: &[u8], raw: RrRaw) -> Result<HostShader, ShaderError> {
    with_raw_reflections(raw, || translate(container))
}

fn translate_for_host(container: &[u8]) -> Result<HostShader, ShaderError> {
    let _zone = leila_tracy::zone!("shader: translate");
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    if host_inline_rt() && lower::intersect::inline_ray_queries()
        && let Some(q) = sites::substituted(&c, &native, &p)
    {
        match translate_built(&c, &native, &q) {
            Ok(shader) => return Ok(shader),
            Err(e) => sites::note(by_hash::hash(&c), &format!("translated with its walks: {e}")),
        }
    }
    translate_built(&c, &native, &p)
}

pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_quad_mask(|| translate(container))
}

pub fn translate_conservative(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_unpinned(|| translate(container))
}

pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(first)?;
    let outputs = match c.part(FourCC::OSG1) {
        Some(part) => signature(part.data)?,
        None => Vec::new(),
    };
    let mut position = outputs
        .into_iter()
        .find(|e| e.kind == 3)
        .ok_or(ShaderError::Malformed("a first stage that writes no position"))?;
    position.interp = 4;
    position.usage = 0;
    let mut s = shader::Shader::new(true);
    s.inputs = vec![position];
    let b = s.entry;
    let h = s.user_data_handle();
    s.user_data = 1;
    let row = s.m.i32(0);
    let r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
    let mask = s.m.extract(b, r, 0);
    s.kill_by_quad_mask(b, 0, mask);
    s.m.terminate(b, bitcode::Term::Ret);
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil: s.finish(),
        user_data: vec![UserData { index: 0, slot: 0, root: RootType::Other(USER_QUAD_MASK), dword: 0 }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        lds_meetings: [0; 2],
    })
}

fn translated_program(c: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })
}

pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted() && Container::parse(container).is_ok_and(|c| sites::has_bodies(by_hash::hash(&c)))
}

fn no_live_quads_learn_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_NO_LIVE_QUADS_LEARN").is_ok_and(|v| v.trim() == "1"))
}

pub fn learn_no_live_quads_enabled() -> bool {
    no_live_quads_learn_enabled()
}

static LEARNED_NO_LIVE_QUADS: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();

pub fn set_learned_no_live_quads(mut programs: Vec<u64>) {
    programs.sort_unstable();
    programs.dedup();
    let _ = LEARNED_NO_LIVE_QUADS.set(programs);
}

fn learned(hash: u64) -> bool {
    LEARNED_NO_LIVE_QUADS.get().is_some_and(|l| l.binary_search(&hash).is_ok())
}

pub fn learned_takes(container: &[u8]) -> bool {
    no_live_quads_learn_enabled()
        && host_amd()
        && Container::parse(container).is_ok_and(|c| learned(by_hash::hash(&c)))
}

pub fn learned_no_live_quads_digest() -> [u8; 32] {
    let enabled = no_live_quads_learn_enabled();
    let mut hash = blake3::Hasher::new();
    hash.update(&[u8::from(enabled)]);
    if enabled
        && let Some(list) = LEARNED_NO_LIVE_QUADS.get()
    {
        hash.update(&(list.len() as u64).to_le_bytes());
        for &h in list {
            hash.update(&h.to_le_bytes());
        }
    }
    *hash.finalize().as_bytes()
}

const DEFAULT_NO_LIVE_QUADS: [u64; 3] = [0x43fc_2af1_f709_20f1, 0x59b1_ba49_4f18_c894, 0xc10e_7d95_d826_6d2a];

#[derive(Debug, Clone, PartialEq, Eq)]
enum NoLiveQuads {
    Off,
    ByHost,
    DefaultList,
    All,
    Named(Vec<u64>),
}

fn names_all(word: &str) -> bool {
    let w = word.trim().to_ascii_lowercase();
    matches!(w.as_str(), "1" | "on" | "all" | "true" | "yes")
}

fn names_none(word: &str) -> bool {
    let w = word.trim().to_ascii_lowercase();
    matches!(w.as_str(), "0" | "off" | "none" | "false" | "no")
}

fn default_no_live_quads_list() -> String {
    DEFAULT_NO_LIVE_QUADS.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(",")
}

fn read_program_set(value: Option<&str>) -> (NoLiveQuads, Vec<String>) {
    let v = value.map(str::trim).unwrap_or_default();
    if v.is_empty() || names_none(v) {
        return (NoLiveQuads::Off, Vec::new());
    }
    let lower = v.to_ascii_lowercase();
    match lower.as_str() {
        "auto" | "amd" => return (NoLiveQuads::ByHost, Vec::new()),
        "default" => return (NoLiveQuads::DefaultList, Vec::new()),
        _ => {}
    }
    if names_all(v) {
        return (NoLiveQuads::All, Vec::new());
    }
    let hash = |h: &str| {
        let digits = h.strip_prefix("0x").or_else(|| h.strip_prefix("0X")).unwrap_or(h);
        (digits.len() == 16).then(|| u64::from_str_radix(digits, 16).ok()).flatten()
    };
    let (mut named, mut unread, mut all) = (Vec::new(), Vec::new(), false);
    for entry in v.split(',').map(str::trim).filter(|h| !h.is_empty()) {
        if names_all(entry) {
            all = true;
        } else if let Some(h) = hash(entry) {
            named.push(h);
        } else {
            unread.push(entry.to_owned());
        }
    }
    let asked = if all {
        NoLiveQuads::All
    } else if named.is_empty() || !unread.is_empty() {
        NoLiveQuads::Off
    } else {
        named.sort_unstable();
        named.dedup();
        NoLiveQuads::Named(named)
    };
    (asked, unread)
}

impl NoLiveQuads {
    fn takes(&self, amd_windows: bool, hash: u64) -> bool {
        match self {
            NoLiveQuads::Off => false,
            NoLiveQuads::ByHost => amd_windows,
            NoLiveQuads::DefaultList => {
                amd_windows && DEFAULT_NO_LIVE_QUADS.binary_search(&hash).is_ok()
            }
            NoLiveQuads::All => true,
            NoLiveQuads::Named(named) => named.binary_search(&hash).is_ok(),
        }
    }

    fn key_unhosted(&self) -> Option<String> {
        match self {
            NoLiveQuads::Off => None,
            NoLiveQuads::ByHost => Some("all".to_owned()),
            NoLiveQuads::DefaultList => Some(default_no_live_quads_list()),
            NoLiveQuads::All => Some("all".to_owned()),
            NoLiveQuads::Named(named) => {
                Some(named.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(","))
            }
        }
    }

    fn key(&self, amd_windows: bool) -> Option<String> {
        match self {
            NoLiveQuads::ByHost | NoLiveQuads::DefaultList if !amd_windows => None,
            _ => self.key_unhosted(),
        }
    }
}

fn no_live_quads_read() -> &'static (NoLiveQuads, Vec<String>) {
    static ASKED: std::sync::OnceLock<(NoLiveQuads, Vec<String>)> = std::sync::OnceLock::new();
    ASKED.get_or_init(|| read_program_set(std::env::var("LEILA_NO_LIVE_QUADS").ok().as_deref()))
}

fn no_live_quads() -> &'static NoLiveQuads {
    &no_live_quads_read().0
}

fn kills_go_on_read() -> &'static (NoLiveQuads, Vec<String>) {
    static ASKED: std::sync::OnceLock<(NoLiveQuads, Vec<String>)> = std::sync::OnceLock::new();
    ASKED.get_or_init(|| read_program_set(std::env::var("LEILA_KILLS_GO_ON").ok().as_deref()))
}

fn kills_go_on() -> &'static NoLiveQuads {
    &kills_go_on_read().0
}

pub fn no_live_quads_unread() -> &'static [String] {
    &no_live_quads_read().1
}

pub fn kills_go_on_unread() -> &'static [String] {
    &kills_go_on_read().1
}

fn live_quads_host_for(is_amd: bool, on_wine: bool) -> bool {
    is_amd && !on_wine
}

fn live_quads_host() -> bool {
    live_quads_host_for(lower::host_amd(), lower::host_wine())
}

pub fn no_live_quads_key() -> Option<String> {
    no_live_quads().key(live_quads_host())
}

pub fn no_live_quads_elsewhere() -> Option<String> {
    let host = live_quads_host();
    (no_live_quads().key(host).is_none()).then(|| no_live_quads().key_unhosted()).flatten()
}

pub fn kills_go_on_key() -> Option<String> {
    live_quads_host().then(|| kills_go_on().key_unhosted()).flatten()
}

pub fn kills_go_on_elsewhere() -> Option<String> {
    (!live_quads_host()).then(|| kills_go_on().key_unhosted()).flatten()
}

pub fn translate_leaving_at_kills(container: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    FELL_BACK.with(|f| f.set(None));
    structure::without_live_quads(|| translate_structured(&c, &native, &p))
}

pub fn translate_going_on_past_kills(container: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(container)?;
    let native = translated_program(&c)?;
    let p = crate::spill::build(&native)?;
    FELL_BACK.with(|f| f.set(None));
    lower::with_kills_going_on(|| translate_structured(&c, &native, &p))
}

fn translate_built(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    if by_hash::glass_leaves_at_kill(c) {
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    if !structure::live_quad_sources(p).is_empty() {
        let hash = by_hash::hash(c);
        if no_live_quads_learn_enabled() && host_amd() && learned(hash) {
            return structure::without_live_quads(|| translate_structured(c, native, p));
        }
        if no_live_quads().takes(live_quads_host(), hash) {
            if live_quads_host() && kills_go_on().takes(true, hash) {
                return match lower::with_kills_going_on(|| translate_structured(c, native, p)) {
                    Err(e) => {
                        FELL_BACK.with(|f| f.set(Some(e)));
                        structure::without_live_quads(|| translate_structured(c, native, p))
                    }
                    r => r,
                };
            }
            return structure::without_live_quads(|| translate_structured(c, native, p));
        }
    }
    match translate_structured(c, native, p) {
        Err(e) if !structure::live_quad_sources(p).is_empty() => {
            FELL_BACK.with(|f| f.set(Some(e)));
            structure::without_live_quads(|| translate_structured(c, native, p))
        }
        r => r,
    }
}

thread_local! {
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Ok(native) = translated_program(&c) else { return 0 };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = crate::spill::build(&native) else { return 0 };
    let sources = structure::live_quad_sources(&p);
    let read: std::collections::HashSet<_> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name().starts_with("s_cbranch_scc"))
        .filter_map(|i| i.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.write(ir::Reg::Scc).is_some_and(|s| read.contains(&s)))
        .filter(|i| i.writes.iter().any(|&(r, v)| matches!(r, ir::Reg::S(_)) && sources.contains(&v)))
        .count()
}

pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else { return [0; 3] };
    let Ok(native) = translated_program(&c) else { return [0; 3] };
    let Ok(p) = crate::spill::build(&native) else { return [0; 3] };
    lower::lane_reads(&p, native.stage, native.wave64)
}

fn cached<T: Copy>(cell: &std::cell::Cell<Option<T>>, f: impl FnOnce() -> T) -> T {
    if let Some(v) = cell.get() {
        return v;
    }
    let v = f();
    cell.set(Some(v));
    v
}

fn translate_structured(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    let st = structure::structure(p);
    let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(p, native)?;
    let st = st?;
    emit(c, native, p, &st, &io, &res)
}

thread_local! {
    static HALF_WAVE_RESULTS: std::cell::Cell<Option<(usize, &'static str)>> = const { std::cell::Cell::new(None) };
}
pub fn half_wave_results() -> Option<(usize, &'static str)> {
    HALF_WAVE_RESULTS.take()
}
fn note_half_wave(p: &ir::Program, st: &structure::Structured) {
    let first = lower::wave_local(p, st).err().unwrap_or((0, "a mask or lane read of the whole wave"));
    HALF_WAVE_RESULTS.set(Some(first));
}
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let _zone = leila_tracy::zone!("shader: emit");
    ir::with_gone(by_hash::stripped_gone(c), || {
        match emit_forms(c, native, p, st, io, res) {
            Err(ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {
                lower::with_measured_descriptors(|| emit_forms(c, native, p, st, io, res))
            }
            r => r,
        }
    })
}

fn emit_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    lower::take_loop_barriers();
    let _rules = by_hash::enter(by_hash::rules(c));
    let _hash = by_hash::enter_hash(by_hash::hash(c));
    let _lowering = by_hash::enter_lowering(by_hash::lowering(c));
    let _focus = focus::enter(by_hash::hash(c), native);
    let mark = LOOP_BARRIER_FORMS.with_borrow(Vec::len);
    let chosen = forms(c, native, p, st, io, res);
    let kept = matches!(&chosen, Ok(shader)
        if LOOP_BARRIER_FORMS.with_borrow(|forms| forms[mark..].contains(&shader.dxil)));
    let hash = by_hash::hash(c);
    let paired = (kept && one_console_wave(native)).then(|| lane_pairs(c, native, p));
    LOOP_BARRIER_FORMS.with_borrow_mut(|forms| forms.truncate(mark));
    paired_or_refused(chosen, paired, hash, lower::host_max_wave_is_32())
}

fn paired_or_refused(
    chosen: Result<HostShader, ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    hash: u64,
    host_wave32: bool,
) -> Result<HostShader, ShaderError> {
    let why = match paired {
        None => return chosen,
        Some(Ok((shader, wave))) if wave != Some(64) => return Ok(shader),
        Some(_) if !host_wave32 => return chosen,
        Some(Ok(_)) => "the paired form asks for 64-lane waves".to_owned(),
        Some(Err(ShaderError::Unsupported { what, .. })) => what.to_owned(),
        Some(Err(e)) => e.to_string(),
    };
    Err(ShaderError::Unsupported {
        offset: 0,
        what: kept_text(format!(
            "program {hash:016x}: a group barrier in a loop each lane leaves on its own, in a group of one \
             console wave run as two 32-lane host waves; lane pairs refused: {why}"
        )),
    })
}

fn kept_text(text: String) -> &'static str {
    static KEPT: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&known) = kept.get(text.as_str()) {
        return known;
    }
    let new: &'static str = Box::leak(text.into_boxed_str());
    kept.insert(new);
    new
}

pub(super) fn one_console_wave(native: &NativeProgram) -> bool {
    native.wave64
        && matches!(native.io,
            crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64)
}

thread_local! {
    static LOOP_BARRIER_FORMS: std::cell::RefCell<Vec<Vec<u8>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    lower::take_needs();
    lower::take_live_quads();
    HALF_WAVE_RESULTS.set(None);
    let _rules = by_hash::enter(by_hash::rules(c));
    let hash = by_hash::hash(c);
    let _hash = by_hash::enter_hash(hash);
    let _lowering = by_hash::enter_lowering(by_hash::lowering(c));
    let mut shader = regular_forms(c, native, p, st, io, res)?;
    let stock_barriers = shader::last_barriers();
    if let Some(report) = by_hash::auto_pair_report()
        && stock_barriers > 0
        && by_hash::rule(c).is_none()
        && !ir::stall_guard_off()
        && let Some((threads, paired_barriers)) =
            try_auto_lane_pairs(&mut shader, native, p, stock_barriers, || lane_pairs(c, native, p))
    {
        HALF_WAVE_RESULTS.set(None);
        report(hash, threads, stock_barriers, paired_barriers);
    }
    Ok(shader)
}

fn regular_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    if by_hash::rule(c) == Some(by_hash::Rule::LocalWaves)
        && native.stage == HwStage::Cs
        && native.wave64
        && host_uses_wave32()
        && lower::wave_local(p, st).is_ok()
    {
        let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
        if matches!(&local, Ok((_, wave)) if *wave != Some(64)) {
            return local.map(|(shader, _)| shader);
        }
    }
    let original = emit_program(c, native, p, st, io, res);
    if native.stage == HwStage::Cs
        && matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::IEEE_WAVE)
    {
        let wide: Vec<_> = lower::ieee_lane_branches(st).collect();
        if !wide.is_empty() && wide.iter().all(|&b| st.wave_any[b].is_some()) {
            let (shader, wave) = widen_with(c, native, p, false, wide, Some((st, io, res)))?;
            if !(native.wave64 && host_uses_wave32() && wave == Some(64)) {
                return Ok(shader);
            }
        }
        return original.map(|(shader, _)| shader);
    }
    if !host_uses_wave32()
        && lower::host_runs_wave64()
        && native.stage == HwStage::Cs
        && native.wave64
        && matches!(&original, Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what))
    {
        for form in [ir::without_early_outs(p), ir::without_skips(p, false), ir::without_skips(p, true)] {
            let Some(p) = form else { continue };
            let Ok(st) = structure::structure(&p) else { continue };
            let Ok(io) = io::raise(&p, native) else { continue };
            let Ok(res) = resource::track(&p, &native.layout, native.stage, Some(&st)) else { continue };
            let again = emit_program(c, native, &p, &st, &io, &res);
            if again.is_ok() {
                return again.map(|(shader, _)| shader);
            }
        }
    }
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    let mut paired_err: Option<(usize, &'static str)> = None;
    if stuck && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        let done = |r: &Result<(HostShader, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        if by_hash::shadow_console_branches_early() {
            let again = lower::with_console_branches(|| widen(c, native, p, true, None));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        if by_hash::rule(c) == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(c, native, p);
            if done(&paired) {
                return paired.map(|(shader, _)| shader);
            }
            if shader_opt() & bitcode::opt::PAIR_RETRY != 0 {
                paired_err = lane_pair_data_refusal(&paired);
            }
        }
        type Form = (ir::Program, structure::Structured, io::Io, resource::Resources);
        let form = |p: Option<ir::Program>| {
            p.and_then(|p| {
                let st = structure::structure(&p).ok()?;
                let io = io::raise(&p, native).ok()?;
                let res = resource::track(&p, &native.layout, native.stage, Some(&st)).ok()?;
                Some((p, st, io, res))
            })
        };
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWide) {
            let again = widen(c, native, p, false, Some((st, io, res)));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWideMade) {
            let again = lower::with_made(|| widen(c, native, p, false, Some((st, io, res))));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        let mut forms: [Option<Form>; 2] = [form(ir::without_early_outs(p)), None];
        for k in 0..forms.len() {
            if k == 1 {
                forms[1] = form(ir::without_skips(p, false));
            }
            if let Some((p, st, io, res)) = &forms[k] {
                let again = emit_program(c, native, p, st, io, res);
                if done(&again) {
                    return again.map(|(shader, _)| shader);
                }
            }
        }
        let idioms: [std::cell::Cell<Option<bool>>; 3] =
            std::array::from_fn(|_| std::cell::Cell::new(None));
        let idiom = |slot: usize, p: &ir::Program, st: &structure::Structured| -> bool {
            cached(&idioms[slot], || lower::wave_local(p, st).is_ok())
        };
        let mut deep = None;
        for exact in [true, false] {
            if !exact {
                let deep = deep.get_or_insert_with(|| form(ir::without_skips(p, true)));
                if let Some((p, st, io, res)) = &*deep {
                    let again = emit_program(c, native, p, st, io, res);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
                if by_hash::rule(c) == Some(by_hash::Rule::ConsoleBranches) {
                    let again = lower::with_console_branches(|| widen(c, native, p, true, None));
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
            }
            if exact_only {
                continue;
            }
            if idiom(0, p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                if done(&local) {
                    if !exact {
                        note_half_wave(p, st);
                    }
                    return local.map(|(shader, _)| shader);
                }
            }
            for (k, f) in forms.iter().enumerate() {
                if let Some((p, st, io, res)) = f
                    && idiom(k + 1, p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        if !exact {
                            note_half_wave(p, st);
                        }
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
        }
        if !exact_only {
            for f in &forms {
                if let Some((p, st, io, res)) = f {
                    let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        note_half_wave(p, st);
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
            let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
            if done(&local) {
                note_half_wave(p, st);
                return local.map(|(shader, _)| shader);
            }
        }
        let deep = deep.get_or_insert_with(|| form(ir::without_skips(p, true)));
        let bases = [
            deep.as_ref().map(|f| &f.0),
            forms[1].as_ref().map(|f| &f.0),
            forms[0].as_ref().map(|f| &f.0),
            Some(p),
        ];
        if let Some(base) = bases.into_iter().flatten().next() {
            let first = std::ptr::eq(base, p).then_some((st, io, res));
            let again = widen(c, native, base, false, first);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        if matches!(&original, Ok((_, Some(64)))) {
            if ir::stall_guard_off() {
                ir::note_still_wide();
            } else {
                let (again, wide) =
                    ir::without_stall_guard(|| emit_forms(c, native, p, st, io, res));
                if again.is_ok() && !wide {
                    return again;
                }
            }
        }
    }
    let original = match original {
        Err(ShaderError::Unsupported { what, .. })
            if native.stage == HwStage::Cs && what == lower::LANE_MASK =>
        {
            let initial_needs = lower::take_needs();
            let initial_wide = if initial_needs.is_empty() {
                Vec::new()
            } else {
                lower::branches_around_of(p, st, res, &initial_needs).unwrap_or_default()
            };
            let again = widen_with(c, native, p, false, initial_wide, Some((st, io, res)));
            match again {
                Ok(_) => again,
                Err(_) => lower::with_split_joins(|| emit_program(c, native, p, st, io, res)),
            }
        }
        other => other,
    };
    let original = original.map(|(shader, _)| shader);
    let threaded = (move || -> Result<HostShader, ShaderError> {
        if !matches!(original, Err(ShaderError::Unsupported { .. })) {
            return original;
        }
        let edges = threading::constant_edges(p, st);
        if edges.is_empty() {
            return original;
        }
        let p = ir::thread_edges(p, &edges)?;
        let st = structure::structure(&p)?;
        let io = io::raise(&p, native)?;
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
        match emit_program(c, native, &p, &st, &io, &res) {
            Err(ShaderError::Unsupported { what, .. }) if what == lower::LANE_MASK => {
                lower::with_split_joins(|| emit_program(c, native, &p, &st, &io, &res))
            }
            r => r,
        }
        .map(|(shader, _)| shader)
    })();
    settled(threaded, paired_err)
}

#[cfg(test)]
thread_local! {
    pub(super) static WIDENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

const BARRIER_IN_WIDE_WHAT: &str =
    "a group barrier in a wave-wide branch in a thread group of several console waves";

const BARRIER_IN_WIDE: ShaderError = ShaderError::Unsupported {
    offset: 0,
    what: BARRIER_IN_WIDE_WHAT,
};

fn barrier_in_wide(
    p: &ir::Program,
    st: &structure::Structured,
    wide: &std::collections::HashSet<usize>,
) -> bool {
    let barrier = |blk: &ir::Block| blk.insts.iter().any(|i| i.name() == "s_barrier");
    if wide.is_empty() || !p.blocks.iter().any(barrier) {
        return false;
    }
    let Some(regions) = lower::branch_regions(st, true) else {
        return true;
    };
    let can_reach = |starts: &[usize], target: usize| -> bool {
        let mut seen = vec![false; st.exits.len()];
        let mut stack = Vec::new();
        for &from in starts {
            match st.exits.get(from) {
                Some(&structure::LaneExit::Jump(t)) => stack.push(t),
                Some(&structure::LaneExit::Branch { taken, not_taken, .. }) => {
                    stack.push(taken);
                    stack.push(not_taken);
                }
                Some(&structure::LaneExit::Indirect) => return true,
                _ => {}
            }
        }
        while let Some(u) = stack.pop() {
            if u == target {
                return true;
            }
            if u >= seen.len() {
                return true;
            }
            if seen[u] {
                continue;
            }
            seen[u] = true;
            match st.exits[u] {
                structure::LaneExit::Jump(t) => stack.push(t),
                structure::LaneExit::Branch { taken, not_taken, .. } => {
                    stack.push(taken);
                    stack.push(not_taken);
                }
                structure::LaneExit::Indirect => return true,
                _ => {}
            }
        }
        false
    };
    regions.into_iter().filter(|(b, _)| wide.contains(b)).any(|(d, region)| {
        region
            .iter()
            .enumerate()
            .any(|(blk, &inside)| inside && p.blocks.get(blk).is_some_and(barrier))
            || (p.blocks.get(d).is_some_and(barrier)
                && (region.get(d).copied().unwrap_or(true) || {
                    let starts: Vec<usize> = (0..st.exits.len())
                        .filter(|&b| b == d || region.get(b).copied().unwrap_or(true))
                        .collect();
                    can_reach(&starts, d)
                }))
    })
}

fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
    first: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    widen_with(c, native, p, per_lane_resources, Vec::new(), first)
}

fn widen_with(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
    initial_wide: Vec<usize>,
    first: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    #[cfg(test)]
    WIDENED.set(0);
    match native.io {
        crate::native::StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => {}
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => {}
        _ => return Err(NOT),
    }
    let several_waves = match native.io {
        crate::native::StageIo::Cs(cs) => {
            cs.threads.iter().product::<u32>() > if native.wave64 { 64 } else { 32 }
        }
        _ => false,
    };
    let mut wide: std::collections::HashSet<usize> = initial_wide.into_iter().collect();
    let per_lane = if per_lane_resources {
        let st = structure::structure(p)?;
        Some(resource::track(p, &native.layout, native.stage, Some(&st))?)
    } else {
        None
    };
    let mut first = first.filter(|_| !per_lane_resources && wide.is_empty());
    let mut raised: Option<io::Io> = None;
    loop {
        let (made_st, tracked);
        let (st, io, res) = match first.take() {
            Some(f) => f,
            None => {
                made_st = structure::structure_wide(p, &wide)?;
                if raised.is_none() {
                    raised = Some(io::raise(p, native)?);
                }
                let made_io = raised.as_ref().expect("raised above");
                let res = match &per_lane {
                    Some(res) => res,
                    None => {
                        tracked = resource::track(p, &native.layout, native.stage, Some(&made_st))?;
                        &tracked
                    }
                };
                (&made_st, made_io, res)
            }
        };
        if several_waves && barrier_in_wide(p, st, &wide) {
            #[cfg(test)]
            WIDENED.set(0);
            return Err(BARRIER_IN_WIDE);
        }
        lower::take_needs();
        let r = emit_program(c, native, p, st, io, res);
        let needs = lower::take_needs();
        let stuck = matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK && !needs.is_empty())
            || matches!(&r, Ok((_, Some(64)))) && !needs.is_empty();
        if !stuck {
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(p, st);
                if escapes.is_none_or(|e| !e.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            #[cfg(test)]
            WIDENED.set(wide.len());
            return r;
        }
        let more: Vec<usize> = lower::branches_around_of(p, st, res, &needs)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            #[cfg(test)]
            WIDENED.set(wide.len());
            return r;
        }
        wide.extend(more);
    }
}

fn corner_index_mask() -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("LEILA_MESH_EDGE_FLAGS").is_some_and(|v| v == "1")) {
        0x1FF
    } else {
        0x3FF
    }
}

#[cfg(test)]
mod hoist_cap_tests {
    use super::{hoist_cap_for, parse_hoist_cap};

    #[test]
    fn hoist_cap_is_off_by_default_and_amd_only() {
        assert_eq!(parse_hoist_cap(None), None);
        assert_eq!(parse_hoist_cap(Some("")), None);
        assert_eq!(parse_hoist_cap(Some("yes")), None);
        assert_eq!(parse_hoist_cap(Some(" 1 ")), Some(true));
        assert_eq!(parse_hoist_cap(Some("ON")), Some(true));
        assert_eq!(parse_hoist_cap(Some("true")), Some(true));
        assert_eq!(parse_hoist_cap(Some("0")), Some(false));
        assert_eq!(parse_hoist_cap(Some("off")), Some(false));
        assert_eq!(parse_hoist_cap(Some("false")), Some(false));
        assert!(!hoist_cap_for(None, true));
        assert!(!hoist_cap_for(Some(false), true));
        assert!(!hoist_cap_for(Some(true), false));
        assert!(hoist_cap_for(Some(true), true));
    }
}

#[cfg(test)]
mod widen_tests {
    use super::{HostShader, ShaderError};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo,
        UsedResource,
    };
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_BARRIER: u32 = 0xBF8A_0000;
    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;

    const fn s_mov_b32(sdst: u32, src0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x03 << 8 | src0
    }

    const fn s_load_dwordx4(dst: u32, base: u32) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | dst << 6 | (base >> 1), 125 << 25]
    }

    fn scc_after_skip(wave64: bool, barrier: bool) -> Vec<u32> {
        let (saveexec, and, or) = if wave64 {
            (0x24, 0x0F, 0x11)
        } else {
            (0x3C, 0x0E, 0x10)
        };
        let mut body = vec![
            0x7C00_0000 | 0xC2 << 17 | 128,
            0xBE80_0000 | 20 << 16 | saveexec << 8 | VCC_LO,
            0xBF80_0000 | 8 << 16 | (1 + u32::from(barrier)),
            0x8000_0000 | and << 23 | 22 << 16 | EXEC_LO << 8 | VCC_LO,
        ];
        if barrier {
            body.push(S_BARRIER);
        }
        body.extend([
            0x8000_0000 | 0x0A << 23 | 23 << 16 | 128 << 8 | 129,
            0x8000_0000 | or << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            0x7E00_0000 | 0x001 << 9 | 23,
        ]);
        body
    }

    fn scc_in_loop(wave64: bool, barrier_in_header: bool) -> Vec<u32> {
        let mov = if wave64 { 0x04 } else { 0x03 };
        let and = if wave64 { 0x0F } else { 0x0E };
        let inner = scc_after_skip(wave64, false);
        let mut body = vec![
            0xBE80_0000 | 24 << 16 | mov << 8 | EXEC_LO,
        ];
        let header = body.len();
        if barrier_in_header {
            body.push(S_BARRIER);
        }
        body.push(0xBF88_0000 | (inner.len() as u32 + 3));
        body.extend(inner);
        body.extend([
            0x7C00_0000 | 0xC2 << 17 | 129,
            0x8000_0000 | and << 23 | EXEC_LO << 16 | EXEC_LO << 8 | VCC_LO,
        ]);
        let backedge = header as i32 - (body.len() as i32 + 1);
        body.push(0xBF82_0000 | u32::from(backedge as u16));
        body.push(0xBE80_0000 | EXEC_LO << 16 | mov << 8 | 24);
        if !barrier_in_header {
            body.push(S_BARRIER);
        }
        body
    }

    struct Built {
        native: NativeProgram,
        p: ir::Program,
        st: structure::Structured,
        res: resource::Resources,
        io: io::Io,
    }

    fn empty_container() -> crate::dxbc::Container<'static> {
        crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        }
    }

    fn build_fixture(body: &[u32], threads: u32, wave64: bool) -> Built {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        words.extend([0x38 << 26 | 0x1C << 18, 0x80 << 24 | (8 >> 2) << 16]);
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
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
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1,
                threads: [threads, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        Built { native, p, st, res, io }
    }

    fn validate_dxil(dxil: &[u8]) {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        static VALIDATED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let default = super::validator::Validator::default_path();
        match super::validator::Validator::load(default.as_deref()) {
            Ok(mut v) => {
                let mut copy = dxil.to_vec();
                v.validate(&mut copy).expect("DXIL validation failed");
                let count = VALIDATED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                LOGGED.call_once(|| {
                    eprintln!("widen_tests: dxil.dll validator loaded and active (check #{count})");
                });
            }
            Err(err) => {
                assert!(
                    !(cfg!(windows) && default.is_some()),
                    "dxil.dll exists at {default:?} but Validator::load failed: {err}",
                );
            }
        }
    }

    fn with_host_wave32<T>(host_wave32: bool, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                super::lower::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _restore = Restore(super::lower::TEST_HOST_WAVE32.replace(Some(host_wave32)));
        f()
    }

    #[test]
    fn forced_wave32_switches_a_wave64_host_to_the_32_lane_forms_then_restores() {
        with_host_wave32(false, || {
            assert!(super::lower::host_runs_wave64());
            assert!(!super::host_uses_wave32());
            let inside = super::lower::with_forced_wave32(|| {
                (super::host_uses_wave32(), super::lower::host_runs_wave64())
            });
            assert_eq!(inside, (true, true));
            assert!(!super::host_uses_wave32());
        });
        with_host_wave32(true, || {
            assert!(!super::lower::host_runs_wave64());
            assert!(super::host_uses_wave32());
            assert!(super::lower::with_forced_wave32(|| super::host_uses_wave32()));
            assert!(super::host_uses_wave32());
        });
    }

    fn emitted(body: &[u32], threads: u32, wave64: bool) -> Result<HostShader, ShaderError> {
        let b = build_fixture(body, threads, wave64);
        let c = empty_container();
        super::WIDENED.set(0);
        let shader = super::emit(&c, &b.native, &b.p, &b.st, &b.io, &b.res)?;
        validate_dxil(&shader.dxil);
        Ok(shader)
    }

    fn widened(body: &[u32], threads: u32, wave64: bool) -> Result<HostShader, ShaderError> {
        let b = build_fixture(body, threads, wave64);
        let c = empty_container();
        super::WIDENED.set(0);
        let (shader, _) =
            super::widen(&c, &b.native, &b.p, false, Some((&b.st, &b.io, &b.res)))?;
        validate_dxil(&shader.dxil);
        Ok(shader)
    }

    fn initial_wide(c: &crate::dxbc::Container<'_>, b: &Built) -> Vec<usize> {
        super::lower::take_needs();
        let initial = super::emit_program(c, &b.native, &b.p, &b.st, &b.io, &b.res);
        assert!(
            matches!(
                &initial,
                Err(ShaderError::Unsupported { what, .. }) if *what == super::lower::LANE_MASK
            ),
            "expected LANE_MASK before seeded widen, got {:?}",
            initial.map(|_| "translated"),
        );
        let initial_needs = super::lower::take_needs();
        assert!(!initial_needs.is_empty(), "LANE_MASK produced no initial_needs");
        let initial_wide =
            super::lower::branches_around_of(&b.p, &b.st, &b.res, &initial_needs)
                .unwrap_or_default();
        assert!(!initial_wide.is_empty(), "no branches around initial_needs");
        initial_wide
    }

    fn widened_seeded(body: &[u32], threads: u32, wave64: bool) -> Result<HostShader, ShaderError> {
        let b = build_fixture(body, threads, wave64);
        let c = empty_container();
        let initial_wide = initial_wide(&c, &b);
        super::WIDENED.set(0);
        let (shader, _) = super::widen_with(
            &c,
            &b.native,
            &b.p,
            false,
            initial_wide,
            Some((&b.st, &b.io, &b.res)),
        )?;
        validate_dxil(&shader.dxil);
        Ok(shader)
    }

    type Translate = fn(&[u32], u32, bool) -> Result<HostShader, ShaderError>;

    const ENTRY_POINTS: [(&str, Translate); 3] =
        [("emit", emitted), ("widen", widened), ("widen_with", widened_seeded)];

    #[test]
    fn the_test_program_joins_an_scc_of_a_mask_operation() {
        let body = scc_after_skip(false, false);
        let p = {
            let mut words = vec![s_mov_b32(5, 0x80)];
            words.extend_from_slice(&s_load_dwordx4(8, 4));
            words.extend_from_slice(&body);
            words.push(S_ENDPGM);
            words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()
        };
        let p = ir::build(&p, false, 8).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        assert!(!st.scc_some.is_empty(), "no SCC of a mask operation in the test program");
    }

    #[test]
    fn an_scc_join_in_a_group_of_one_wave_is_taken_wave_wide() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (threads, wave64) in [(32, false), (64, true)] {
                    for barrier in [false, true] {
                        let body = scc_after_skip(wave64, barrier);
                        for (entry, translate) in ENTRY_POINTS {
                            let result = translate(&body, threads, wave64);
                            assert_eq!(
                                super::WIDENED.get(),
                                1,
                                "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}, barrier {barrier}",
                            );
                            assert!(
                                result.is_ok(),
                                "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}, barrier {barrier}: {:?}",
                                result.err(),
                            );
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn an_scc_join_in_a_group_of_several_waves_without_a_barrier_is_taken_wave_wide() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (threads, wave64) in [(64, false), (128, false), (128, true)] {
                    if super::host_uses_wave32() && wave64 {
                        continue;
                    }
                    let body = scc_after_skip(wave64, false);
                    for (entry, translate) in ENTRY_POINTS {
                        let result = translate(&body, threads, wave64);
                        assert_eq!(
                            super::WIDENED.get(),
                            1,
                            "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}",
                        );
                        assert!(
                            result.is_ok(),
                            "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}: {:?}",
                            result.err(),
                        );
                    }
                }
            });
        }
    }

    #[test]
    fn an_scc_join_before_a_group_barrier_in_several_waves_is_taken_wave_wide() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (threads, wave64) in [(64, false), (128, false), (128, true)] {
                    if super::host_uses_wave32() && wave64 {
                        continue;
                    }
                    let mut body = scc_after_skip(wave64, false);
                    body.push(S_BARRIER);
                    for (entry, translate) in ENTRY_POINTS {
                        let result = translate(&body, threads, wave64);
                        assert_eq!(
                            super::WIDENED.get(),
                            1,
                            "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}",
                        );
                        assert!(
                            result.is_ok(),
                            "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}: {:?}",
                            result.err(),
                        );
                    }
                }
            });
        }
    }

    #[test]
    fn an_scc_join_around_a_group_barrier_in_several_waves_is_refused_not_widened() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (threads, wave64) in [(64, false), (128, false), (128, true)] {
                    let body = scc_after_skip(wave64, true);
                    let r = emitted(&body, threads, wave64);
                    match r {
                        Err(ShaderError::Unsupported { .. }) => {}
                        other => panic!(
                            "host_wave32 {host_wave32}, emit, {threads} threads, wave64 {wave64}: {:?}",
                            other.map(|_| "translated"),
                        ),
                    }
                    assert_eq!(
                        super::WIDENED.get(),
                        0,
                        "host_wave32 {host_wave32}, emit widened {threads} threads, wave64 {wave64}",
                    );

                    if !super::host_uses_wave32() || !wave64 {
                        for (entry, translate) in ENTRY_POINTS.into_iter().skip(1) {
                            let result = translate(&body, threads, wave64);
                            assert_eq!(
                                super::WIDENED.get(),
                                0,
                                "host_wave32 {host_wave32}, {entry} widened {threads} threads, wave64 {wave64}",
                            );
                            match result {
                                Err(ShaderError::Unsupported { offset: 0, what })
                                    if what == super::BARRIER_IN_WIDE_WHAT => {}
                                other => panic!(
                                    "host_wave32 {host_wave32}, {entry}, {threads} threads, wave64 {wave64}: expected BARRIER_IN_WIDE, got {:?}",
                                    other.map(|_| "translated"),
                                ),
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn cached_asks_once_and_keeps_the_answer() {
        let slot = std::cell::Cell::new(None);
        let calls = std::cell::Cell::new(0u32);
        for _ in 0..3 {
            let v = super::cached(&slot, || {
                calls.set(calls.get() + 1);
                true
            });
            assert!(v);
        }
        assert_eq!(calls.get(), 1);
        let known: std::cell::Cell<Option<bool>> = std::cell::Cell::new(Some(false));
        assert!(!super::cached(&known, || panic!("must not run")));
    }

    #[test]
    fn a_group_barrier_in_a_widened_loop_header_is_refused_in_several_waves() {
        for host_wave32 in [false, true] {
            with_host_wave32(host_wave32, || {
                for (wave_threads, wave64) in [(32, false), (64, true)] {
                    if host_wave32 && wave64 {
                        continue;
                    }
                    let body = scc_in_loop(wave64, true);
                    let threads = wave_threads * 2;
                    let b = build_fixture(&body, threads, wave64);
                    let header = b
                        .p
                        .blocks
                        .iter()
                        .position(|block| block.insts.iter().any(|inst| inst.name() == "s_barrier"))
                        .expect("loop header barrier");
                    let wide: std::collections::HashSet<_> =
                        initial_wide(&empty_container(), &b).into_iter().collect();
                    assert!(wide.contains(&header), "the loop header must be widened");
                    assert!(
                        super::barrier_in_wide(&b.p, &b.st, &wide),
                        "the backedge makes the header barrier conditional",
                    );

                    for (entry, translate) in ENTRY_POINTS {
                        let result = translate(&body, threads, wave64);
                        assert_eq!(super::WIDENED.get(), 0, "{entry} widened a loop header barrier");
                        assert!(
                            matches!(
                                &result,
                                Err(ShaderError::Unsupported { offset, what })
                                    if entry == "emit"
                                        || (*offset == 0 && *what == super::BARRIER_IN_WIDE_WHAT)
                            ),
                            "{entry}: expected barrier refusal, got {:?}",
                            result.map(|_| "translated"),
                        );
                    }

                    let after_loop = scc_in_loop(wave64, false);
                    for (body, threads) in [(&body, wave_threads), (&after_loop, threads)] {
                        for (entry, translate) in ENTRY_POINTS {
                            let result = translate(body, threads, wave64);
                            assert!(super::WIDENED.get() >= 1, "{entry} never widened the loop");
                            assert!(
                                result.is_ok(),
                                "{entry}, host_wave32 {host_wave32}, {threads} threads, wave64 {wave64}: {:?}",
                                result.err(),
                            );
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn barrier_in_wide_fails_closed_on_indirect_exit_and_out_of_range_wide_index() {
        let body = scc_in_loop(false, true);
        let mut b = build_fixture(&body, 64, false);
        let mut wide = std::collections::HashSet::new();
        wide.insert(b.p.blocks.len() + 99);
        assert!(!super::barrier_in_wide(&b.p, &b.st, &wide));

        if let Some(exit) = b.st.exits.first_mut() {
            *exit = structure::LaneExit::Indirect;
        }
        wide.clear();
        wide.insert(0);
        assert!(super::barrier_in_wide(&b.p, &b.st, &wide));
    }

    #[test]
    fn barrier_in_wide_catches_backedge_through_post_dominator() {
        let body = scc_in_loop(false, true);
        let base = build_fixture(&body, 64, false);
        let barrier_block = base
            .p
            .blocks
            .iter()
            .find(|blk| blk.insts.iter().any(|i| i.name() == "s_barrier"))
            .expect("barrier block")
            .clone();
        let plain_block = base
            .p
            .blocks
            .iter()
            .find(|blk| !blk.insts.iter().any(|i| i.name() == "s_barrier"))
            .expect("plain block")
            .clone();

        let p = ir::Program {
            blocks: vec![barrier_block, plain_block.clone(), plain_block.clone(), plain_block],
            wave64: false,
            vgprs: base.p.vgprs,
            inputs: base.p.inputs.clone(),
        };
        let when = base
            .st
            .exits
            .iter()
            .find_map(|e| match e {
                structure::LaneExit::Branch { when, .. } => Some(when.clone()),
                _ => None,
            })
            .expect("branch condition");
        let mut st = base.st.clone();
        st.exits = vec![
            structure::LaneExit::Branch { when: when.clone(), taken: 1, not_taken: 2 },
            structure::LaneExit::Jump(2),
            structure::LaneExit::Branch { when, taken: 0, not_taken: 3 },
            structure::LaneExit::End,
        ];
        let regions = super::lower::branch_regions(&st, true).expect("structured regions");
        let (_, region0) = regions.iter().find(|(b, _)| *b == 0).expect("region for d=0");
        assert!(!region0[2], "post-dominator q=2 must be outside d=0's region");

        let wide: std::collections::HashSet<usize> = [0].into_iter().collect();
        assert!(
            super::barrier_in_wide(&p, &st, &wide),
            "backedge through post-dominator q=2 back to barrier header d=0 must be refused",
        );

        st.exits[2] = structure::LaneExit::Jump(3);
        assert!(
            !super::barrier_in_wide(&p, &st, &wide),
            "acyclic post-dominator q=2 -> exit must not refuse widening",
        );
    }

    #[test]
    fn local_wave_body_skips_widening_inside_range_and_preserves_epilogue_exchange() {
        let body = [
            0x7C00_0000 | 0xC2 << 17 | 128,
            0xBE80_0000 | 20 << 16 | 0x24 << 8 | VCC_LO,
            0xBF80_0000 | 8 << 16 | 3,
            0x8000_0000 | 0x0F << 23 | 22 << 16 | EXEC_LO << 8 | VCC_LO,
            0xBE80_0000 | 24 << 16 | 0x10 << 8 | 22,
            0x7E00_0000 | 0x001 << 9 | 24,
            0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
        ];
        let run = |range: Option<(usize, usize)>| -> Result<HostShader, ShaderError> {
            let b = build_fixture(&body, 64, true);
            let c = empty_container();
            let _lowering = super::by_hash::enter_lowering(super::by_hash::Lowering {
                local_wave_body: range,
                ..super::by_hash::Lowering::default()
            });
            super::WIDENED.set(0);
            let (shader, _) = super::widen(&c, &b.native, &b.p, false, Some((&b.st, &b.io, &b.res)))?;
            validate_dxil(&shader.dxil);
            Ok(shader)
        };
        with_host_wave32(true, || {
            let baseline = run(None).expect("baseline");
            assert_eq!(super::WIDENED.get(), 1);

            let local_all = run(Some((0x18, 0x24))).expect("local");
            assert_eq!(super::WIDENED.get(), 0);
            assert_eq!(local_all.lds_meetings, [0, 0]);
            assert_ne!(local_all.dxil, baseline.dxil);

            let epilogue_wide = run(Some((0x00, 0x18))).expect("epilogue");
            assert_eq!(super::WIDENED.get(), 1);
            assert_eq!(epilogue_wide.dxil, baseline.dxil);

            with_host_wave32(false, || {
                let w64_base = run(None).expect("w64 base");
                let w64_local = run(Some((0x18, 0x24))).expect("w64 local");
                assert_eq!(w64_base.dxil, w64_local.dxil);
            });
        });
    }
}

fn try_auto_lane_pairs(
    stock: &mut HostShader,
    native: &NativeProgram,
    p: &ir::Program,
    stock_barriers: u32,
    pair: impl FnOnce() -> Result<(HostShader, Option<u32>), ShaderError>,
) -> Option<([u32; 3], u32)> {
    let crate::native::StageIo::Cs(cs) = &native.io else { return None };
    let group: u32 = cs.threads.iter().product();
    if native.stage != HwStage::Cs
        || !native.wave64
        || group < 64
        || group % 64 != 0
        || cs.lds_bytes() != 0
        || p.blocks.iter().flat_map(|b| &b.insts).any(|i| i.name() == "s_barrier")
    {
        return None;
    }
    let Ok((paired, Some(32))) = pair() else { return None };
    let paired_barriers = shader::last_barriers();
    if paired_barriers >= stock_barriers {
        return None;
    }
    if paired.stage != stock.stage
        || paired.user_data != stock.user_data
        || paired.samplers != stock.samplers
        || paired.static_samplers != stock.static_samplers
        || paired.root_cbvs != stock.root_cbvs
        || paired.root_srvs != stock.root_srvs
        || paired.root_uavs != stock.root_uavs
        || paired.root_indexed_views != stock.root_indexed_views
        || paired.half_views != stock.half_views
        || paired.slot_views != stock.slot_views
        || paired.constant_reads != stock.constant_reads
    {
        return None;
    }
    *stock = paired;
    Some((cs.threads, paired_barriers))
}

fn lane_pair_data_refusal(paired: &Result<(HostShader, Option<u32>), ShaderError>) -> Option<(usize, &'static str)> {
    match paired {
        Err(ShaderError::Unsupported { offset, what }) if *what == lower::ONLY_DATA => Some((*offset, *what)),
        _ => None,
    }
}

fn settled(
    r: Result<HostShader, ShaderError>,
    paired_err: Option<(usize, &'static str)>,
) -> Result<HostShader, ShaderError> {
    match (r, paired_err) {
        (Err(ShaderError::Unsupported { .. }), Some((offset, what))) => Err(ShaderError::Unsupported { offset, what }),
        (r, _) => r,
    }
}

fn lane_pairs(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<(HostShader, Option<u32>), ShaderError> {
    let per_lane = structure::structure(p)?;
    let wide: std::collections::HashSet<usize> =
        (0..p.blocks.len()).filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some()).collect();
    let st = structure::structure_wide(p, &wide)?;
    let io = io::raise(p, native)?;
    let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
    lower::take_needs();
    lower::take_loop_barriers();
    let r = lower::with_lane_pairs(|| emit_program(c, native, p, &st, &io, &res));
    lower::take_needs();
    lower::take_loop_barriers();
    r
}

fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    let psv_modes = c
        .part(FourCC::PSV0)
        .and_then(|p| psv_interps(p.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|m| {
            let key = match e.row {
                Some(r) => (true, r, e.col, 0),
                None => (false, 0, 0, e.kind),
            };
            m.get(&key).copied().filter(|&mode| mode != 0)
        });
        e.interp = from_psv.unwrap_or(match (e.kind, e.comp) {
            (3, _) => 4,
            (13, _) => 1,
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    let parts = lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let lowered =
        lower::with_idle_lds_reads(by_hash::idle_lds_reads(c), || lower::lower(&parts));
    let loop_barriers = lower::take_loop_barriers();
    let l = lowered?;
    if loop_barriers {
        LOOP_BARRIER_FORMS.with_borrow_mut(|forms| forms.push(l.dxil.clone()));
    }
    let wave_size = l.wave_size;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: l
            .samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| {
                let mut s = StaticSampler::from_words(w);
                if l.cmp_samplers >> n & 1 != 0 {
                    s.filter |= 0x80;
                }
                s
            })
            .collect(),
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        root_indexed_views: res.root_indexed_views.clone(),
        half_views: l.half_views,
        half_accesses: l.half_accesses,
        lds_meetings: l.lds_meetings,
        constant_reads: l.constant_reads,
        slot_views: l.slot_views,
    };
    Ok((shader, wave_size))
}

fn psv_interps(
    d: &[u8],
    inputs: bool,
) -> Option<std::collections::HashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let info_sz = u32_at(d, 0).ok()? as usize;
    if info_sz < 36 || 4 + info_sz > d.len() {
        return None;
    }
    let in_el = usize::from(*d.get(4 + 28)?);
    let out_el = usize::from(*d.get(4 + 29)?);
    let mut pos = 4 + info_sz;
    let res_cnt = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if res_cnt > 0 {
        let res_sz = u32_at(d, pos).ok()? as usize;
        pos = pos.checked_add(4)?.checked_add(res_cnt.checked_mul(res_sz)?)?;
    }
    let str_len = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(str_len)?;
    let idx_cnt = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(idx_cnt.checked_mul(4)?)?;
    if pos >= d.len() {
        return Some(std::collections::HashMap::new());
    }
    let el_sz = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if el_sz < 14 {
        return None;
    }
    let (start, count) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let end = start.checked_add(count)?;
    if pos.checked_add(end.checked_mul(el_sz)?)? > d.len() {
        return None;
    }
    let mut out = std::collections::HashMap::with_capacity(count);
    for k in start..end {
        let e = &d[pos + k * el_sz..pos + (k + 1) * el_sz];
        let alloc = e[10] >> 6 & 1 != 0;
        let key = if alloc {
            (true, u32::from(e[9]), (e[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, e[11])
        };
        out.insert(key, e[13]);
    }
    Some(out)
}

fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    if count > crate::native::MAX_SEMANTICS as usize {
        return Err(ShaderError::Malformed(
            "implausible signature element count",
        ));
    }
    let base = u32_at(part, 4)? as usize;
    let entries_len = count
        .checked_mul(32)
        .ok_or(ShaderError::Malformed("signature element range overflow"))?;
    let end = base
        .checked_add(entries_len)
        .filter(|&end| end <= part.len())
        .ok_or(ShaderError::Malformed("signature elements out of bounds"))?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
        debug_assert!(at + 32 <= end);
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28,
            25 => 30,
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod lane_pair_retry_tests {
    use super::{HostShader, ShaderError, lane_pair_data_refusal, lower, parse_shader_opt, settled};
    use crate::emit::bitcode::opt::{DEFAULT, PAIR_RETRY};
    use crate::native::HwStage;

    fn host_shader() -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    }

    #[test]
    fn lane_pair_capture_keeps_only_data_at_its_place() {
        let data_refused = Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        });
        assert_eq!(
            lane_pair_data_refusal(&data_refused),
            Some((0x2F, lower::ONLY_DATA)),
            "the data refusal is kept, at the place it was refused at",
        );
        let other_refused = Err(ShaderError::Unsupported {
            offset: 0x18,
            what: lower::MASK_ELSEWHERE,
        });
        assert_eq!(
            lane_pair_data_refusal(&other_refused),
            None,
            "a refusal naming anything else is not kept",
        );
        let done = Ok((host_shader(), Some(32)));
        assert_eq!(lane_pair_data_refusal(&done), None, "a success refuses nothing");
    }

    fn own_refusal() -> Result<HostShader, ShaderError> {
        Err(ShaderError::Unsupported {
            offset: 0x18,
            what: lower::MASK_ELSEWHERE,
        })
    }

    #[test]
    fn settled_prefers_the_lane_pair_data_refusal() {
        let paired = Some((0x2F, lower::ONLY_DATA));
        assert_eq!(
            settled(own_refusal(), paired),
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            }),
            "the lane-pair data refusal stands, at its own place",
        );
        assert_eq!(
            settled(own_refusal(), None),
            own_refusal(),
            "with nothing to prefer, the final form's refusal stands",
        );
        assert_eq!(settled(Ok(host_shader()), paired), Ok(host_shader()), "a success stands");
        assert_eq!(
            settled(
                Err(ShaderError::Isa {
                    offset: 0x4,
                    reason: "bad isa",
                }),
                paired,
            ),
            Err(ShaderError::Isa {
                offset: 0x4,
                reason: "bad isa",
            }),
            "a refusal that is not `Unsupported` stands",
        );
    }

    #[test]
    fn pair_retry_is_an_opt_in_bit_outside_the_module_passes() {
        assert_eq!(PAIR_RETRY, 32768);
        assert_eq!(DEFAULT & PAIR_RETRY, 0);
        assert_eq!(parse_shader_opt(None) & PAIR_RETRY, 0);
        assert_eq!(parse_shader_opt(Some("127")) & PAIR_RETRY, 0);
        assert_eq!(parse_shader_opt(Some("32895")), DEFAULT | PAIR_RETRY);
        assert_eq!(parse_shader_opt(Some("0x8000")) & PAIR_RETRY, PAIR_RETRY);
        assert_eq!(crate::emit::bitcode::opt::MODULE & PAIR_RETRY, 0);
    }
}

#[cfg(test)]
mod learned_no_live_quads_tests {
    use super::{learned, set_learned_no_live_quads};

    #[test]
    fn learned_list_is_sorted_and_deduplicated() {
        set_learned_no_live_quads(vec![3, 1, 3, 2]);
        assert!(!learned(0));
        assert!(learned(1) && learned(2) && learned(3));
        assert!(!learned(4));
        assert!(!learned(u64::MAX));
    }
}

#[cfg(test)]
mod signature_tests {
    use super::signature;
    use crate::ShaderError;

    #[test]
    fn rejects_implausible_signature_count_before_allocating() {
        let mut part = [0u8; 8];
        part[0..4].copy_from_slice(&(crate::native::MAX_SEMANTICS + 1).to_le_bytes());
        part[4..8].copy_from_slice(&8u32.to_le_bytes());

        assert!(matches!(
            signature(&part),
            Err(ShaderError::Malformed("implausible signature element count"))
        ));
    }

    #[test]
    fn rejects_signature_entries_outside_the_part() {
        let mut part = [0u8; 8];
        part[0..4].copy_from_slice(&1u32.to_le_bytes());
        part[4..8].copy_from_slice(&8u32.to_le_bytes());

        assert!(matches!(
            signature(&part),
            Err(ShaderError::Malformed("signature elements out of bounds"))
        ));
    }

    #[test]
    fn parses_a_well_formed_signature_element() {
        let mut part = [0u8; 49];
        part[0..4].copy_from_slice(&1u32.to_le_bytes());
        part[4..8].copy_from_slice(&8u32.to_le_bytes());
        part[12..16].copy_from_slice(&40u32.to_le_bytes());
        part[16..20].copy_from_slice(&0u32.to_le_bytes());
        part[20..24].copy_from_slice(&0u32.to_le_bytes());
        part[24..28].copy_from_slice(&1u32.to_le_bytes());
        part[32] = 1;
        part[40..49].copy_from_slice(b"TEXCOORD\0");

        let parsed = signature(&part).expect("valid signature");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "TEXCOORD");
        assert_eq!(parsed[0].cols, 1);
    }
}

#[cfg(test)]
mod no_live_quads_tests {
    use super::{DEFAULT_NO_LIVE_QUADS, NoLiveQuads, live_quads_host_for, on_off_word, read_program_set};

    const A: u64 = 0xc10e_7d95_d826_6d2a;
    const B: u64 = 0x43fc_2af1_f709_20f1;

    #[test]
    fn on_off_words_read_as_asked() {
        for on in ["1", "on", "ON", "true", " YES "] {
            assert_eq!(on_off_word(Some(on)), Some(true), "{on:?}");
        }
        for off in ["0", "off", " False ", "no"] {
            assert_eq!(on_off_word(Some(off)), Some(false), "{off:?}");
        }
        for other in [None, Some(""), Some("  "), Some("all"), Some("junk")] {
            assert_eq!(on_off_word(other), None, "{other:?}");
        }
    }

    #[test]
    fn unset_is_off_and_auto_takes_every_program_on_an_amd_host_only() {
        assert!(DEFAULT_NO_LIVE_QUADS.windows(2).all(|w| w[0] < w[1]), "the default list is searched: keep it in order");
        for unset in [None, Some(""), Some("  "), Some("0"), Some("off"), Some("none"), Some(" OFF ")] {
            let (asked, _) = read_program_set(unset);
            assert_eq!(asked, NoLiveQuads::Off, "{unset:?}");
            for amd in [false, true] {
                assert!(!asked.takes(amd, A) && !asked.takes(amd, B) && !asked.takes(amd, A + 1));
            }
        }
        for auto in ["auto", "amd", " AUTO "] {
            let (asked, _) = read_program_set(Some(auto));
            assert_eq!(asked, NoLiveQuads::ByHost, "{auto:?}");
            assert!(asked.takes(true, A) && asked.takes(true, A + 1));
            assert!(!asked.takes(false, A));
        }
    }

    #[test]
    fn program_sets_read_all_hashes_lists_and_unread_entries() {
        for none in [None, Some(""), Some("  "), Some("0"), Some("off"), Some("none"), Some("false"), Some("no")] {
            let (asked, unread) = read_program_set(none);
            assert_eq!(asked, NoLiveQuads::Off, "{none:?}");
            assert!(unread.is_empty(), "{none:?}");
            assert!(!asked.takes(true, A));
            assert_eq!(asked.key_unhosted(), None);
        }
        for all in ["1", "on", "all", " ALL ", "true", "yes", "all,c10e7d95d8266d2a"] {
            let (asked, _) = read_program_set(Some(all));
            assert_eq!(asked, NoLiveQuads::All, "{all:?}");
            assert!(asked.takes(true, A) && asked.takes(true, B), "{all:?}");
            assert!(asked.takes(false, A), "explicit all applies on any host: {all:?}");
            assert_eq!(asked.key_unhosted().as_deref(), Some("all"));
            assert_eq!(asked.key(true).as_deref(), Some("all"));
            assert_eq!(asked.key(false).as_deref(), Some("all"));
        }
        let (asked, unread) = read_program_set(Some(" C10E7D95D8266D2A , 0x43fc2af1f70920f1,c10e7d95d8266d2a,"));
        assert_eq!(asked, NoLiveQuads::Named(vec![B, A]));
        assert!(unread.is_empty());
        assert!(asked.takes(true, A) && asked.takes(true, B) && !asked.takes(true, A + 1));
        assert!(asked.takes(false, A) && asked.takes(false, B));
        assert_eq!(
            asked.key(true).as_deref(),
            Some("43fc2af1f70920f1,c10e7d95d8266d2a")
        );
        assert_eq!(
            asked.key(false).as_deref(),
            Some("43fc2af1f70920f1,c10e7d95d8266d2a")
        );
        for (value, entry) in [
            ("maybe", "maybe"),
            ("c10e7d95", "c10e7d95"),
            ("c10e7d95d8266d2a,xyz", "xyz"),
            ("0,c10e7d95d8266d2a", "0"),
        ] {
            let (asked, unread) = read_program_set(Some(value));
            assert_eq!(asked, NoLiveQuads::Off, "{value:?}");
            assert_eq!(unread, [entry], "{value:?}");
        }
        let (asked, unread) = read_program_set(Some("all,Junk"));
        assert_eq!(asked, NoLiveQuads::All);
        assert_eq!(unread, ["Junk"]);
    }

    #[test]
    fn kill_forms_are_gated_to_amd_on_native_windows() {
        assert!(live_quads_host_for(true, false));
        assert!(!live_quads_host_for(true, true));
        assert!(!live_quads_host_for(false, false));
        assert!(!live_quads_host_for(false, true));
    }

    const fn s_mov_b32(sdst: u32, src0: u32) -> u32 {
        0xBE80_0300 | sdst << 16 | src0
    }
    const fn s_and_b32(sdst: u32, src0: u32, src1: u32) -> u32 {
        0x8000_0000 | 0x0E << 23 | sdst << 16 | src1 << 8 | src0
    }
    const fn sopp(op: u32, offset: i16) -> u32 {
        0xBF80_0000 | op << 16 | offset as u16 as u32
    }
    const fn vop1_mov(vdst: u32, src0: u32) -> u32 {
        0x7E00_0200 | vdst << 17 | src0
    }
    const fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
        op << 25 | vdst << 17 | (vsrc1 & 0xFF) << 9 | src0
    }
    const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
        0x7C00_0000 | op << 17 | (vsrc1 & 0xFF) << 9 | src0
    }
    const V: u32 = 256;
    const fn inline(n: u32) -> u32 {
        128 + n
    }

    fn loop_exit_program() -> Vec<u32> {
        let mut w = vec![s_mov_b32(21, 5), s_mov_b32(5, inline(0))];
        w.extend([0x3D << 26 | 0x02 << 18 | 8 << 6 | 4 >> 1, 125 << 25]);
        w.extend([
            vop1_mov(1, inline(0)),
            vop1_mov(3, inline(0)),
            vop2(0x1B, 2, inline(3), V),
            vop2(0x1C, 2, 21, V + 2),
            s_mov_b32(20, 126),
            vop2(0x25, 1, inline(1), V + 1),
            vopc(0xC2, inline(0), V + 2),
            s_and_b32(126, 126, 106),
            sopp(0x08, 1),
            sopp(0x02, -5),
            s_mov_b32(126, 20),
            vop2(0x25, 3, inline(1), V + 3),
            vopc(0xC4, inline(8), V + 3),
            s_and_b32(126, 126, 106),
            sopp(0x08, 1),
            sopp(0x02, -5),
            s_mov_b32(126, 20),
            vop2(0x1A, 4, inline(16), V + 1),
            vop2(0x1C, 4, V + 4, V + 3),
            vop1_mov(5, 21),
            vop2(0x1A, 5, inline(6), V + 5),
            vop2(0x25, 5, V + 5, V),
            vop2(0x1A, 5, inline(2), V + 5),
        ]);
        w.extend([
            0xE000_0000 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 4 << 8 | 5,
        ]);
        w.push(sopp(0x01, 0));
        w
    }

    fn lower_words(words: Vec<u32>) -> Result<Vec<u8>, crate::ShaderError> {
        use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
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
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1 | 1 << 7, threads: [64, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = crate::ir::build(&native.code, native.wave64, native.vgprs)?;
        let st = crate::structure::structure(&p)?;
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st))?;
        let io = crate::io::raise(&p, &native)?;
        let l = super::lower::lower(&super::lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })?;
        Ok(l.dxil)
    }

    #[test]
    fn loop_exit_changes_the_translation_of_a_counted_loop() {
        super::TEST_LOOP_EXIT.set(Some(false));
        let off = lower_words(loop_exit_program()).expect("loop exit off");
        super::TEST_LOOP_EXIT.set(Some(true));
        let on = lower_words(loop_exit_program()).expect("loop exit on");
        super::TEST_LOOP_EXIT.set(None);
        assert_ne!(off, on, "LEILA_LOOP_EXIT changes the lowered module");
    }

    #[test]
    fn default_takes_the_default_list_on_an_amd_host_only() {
        for d in ["default", " DEFAULT "] {
            let (asked, _) = read_program_set(Some(d));
            assert_eq!(asked, NoLiveQuads::DefaultList, "{d:?}");
            for program in DEFAULT_NO_LIVE_QUADS {
                assert!(asked.takes(true, program));
                assert!(!asked.takes(false, program));
            }
            assert!(!asked.takes(true, A + 1));
        }
    }

    #[test]
    fn all_takes_every_program_whatever_the_host_and_off_takes_none() {
        for all in ["1", "on", "all", "All", "true", "yes"] {
            let (asked, _) = read_program_set(Some(all));
            assert_eq!(asked, NoLiveQuads::All, "{all:?}");
            assert!(asked.takes(true, A) && asked.takes(false, A) && asked.takes(false, A + 1));
        }
        for off in ["0", "off", "none", " OFF ", "false", "no"] {
            let (asked, _) = read_program_set(Some(off));
            assert_eq!(asked, NoLiveQuads::Off, "{off:?}");
            assert!(!asked.takes(true, A) && !asked.takes(false, A));
        }
    }

    #[test]
    fn a_list_takes_the_programs_it_names_only_on_any_host() {
        let (asked, _) = read_program_set(Some(" C10E7D95D8266D2A , 43fc2af1f70920f1,c10e7d95d8266d2a,"));
        assert_eq!(asked, NoLiveQuads::Named(vec![B, A]));
        for amd in [false, true] {
            assert!(asked.takes(amd, A) && asked.takes(amd, B));
            assert!(!asked.takes(amd, A + 1));
        }
    }

    #[test]
    fn a_value_that_is_no_list_of_hashes_is_off() {
        for bad in ["junk", "maybe", "c10e7d95", "c10e7d95d8266d2a,xyz", "c10e7d95d8266d2a;43fc2af1f70920f1", ","] {
            let (asked, _) = read_program_set(Some(bad));
            assert_eq!(asked, NoLiveQuads::Off, "{bad:?}");
        }
    }

    #[test]
    fn the_cache_key_differs_exactly_where_the_translations_do() {
        let key = |value: Option<&str>, amd: bool| read_program_set(value).0.key(amd);
        assert_eq!(key(None, false), None);
        assert_eq!(key(None, true), None);
        assert_eq!(key(Some("0"), true), None);
        assert_eq!(key(Some("auto"), false), None);
        assert_eq!(key(Some("auto"), true).as_deref(), Some("all"));
        assert_eq!(key(Some("ALL"), false), key(Some("auto"), true));
        assert_eq!(key(Some("1"), true), key(Some("auto"), true));
        assert_eq!(key(Some("default"), false), None);
        let defaults = key(Some("default"), true);
        assert_eq!(defaults.as_deref(), Some("43fc2af1f70920f1,59b1ba494f18c894,c10e7d95d8266d2a"));
        assert_eq!(
            key(Some("43fc2af1f70920f1,59b1ba494f18c894,c10e7d95d8266d2a"), true),
            defaults
        );
        assert_ne!(defaults, key(Some("all"), true));
        let list = key(Some("c10e7d95d8266d2a,43fc2af1f70920f1"), true);
        assert_eq!(list.as_deref(), Some("43fc2af1f70920f1,c10e7d95d8266d2a"));
        assert_eq!(key(Some(" 43FC2AF1F70920F1 ,c10e7d95d8266d2a, 43fc2af1f70920f1"), false), list);
        assert_ne!(list, key(Some("all"), true));
        assert_ne!(key(Some("c10e7d95d8266d2a"), true), list);
        for value in [None, Some("0"), Some("auto"), Some("default"), Some("all"), Some("c10e7d95d8266d2a"), Some("junk")] {
            for amd in [false, true] {
                let asked = read_program_set(value).0;
                let takes_some = asked.takes(amd, A) || asked.takes(amd, B);
                assert_eq!(asked.key(amd).is_some(), takes_some, "{value:?} amd={amd}");
            }
        }
    }
}
