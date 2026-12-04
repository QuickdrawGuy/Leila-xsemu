mod bitcode;
#[cfg(test)]
mod card_cost_tests;
#[cfg(test)]
mod census_tests;
#[cfg(test)]
mod folded_join_tests;
#[cfg(test)]
mod keep_old_tests;
mod container;
pub(crate) mod cost;
#[cfg(all(test, windows))]
mod crosslane_tests;
#[cfg(all(test, windows))]
mod ds_permute_tests;
#[cfg(all(test, windows))]
mod cube_lod_tests;
#[cfg(all(test, windows))]
mod diff_tests;
#[cfg(all(test, windows))]
mod filter3d_tests;
#[cfg(all(test, windows))]
mod intersect_tests;
#[cfg(all(windows, any(test, feature = "host")))]
pub mod host;
mod lds;
#[cfg(test)]
mod lds_loop_tests;
mod lower;
mod own_bits;
#[cfg(all(test, windows))]
mod permlane_tests;
mod rect;
#[cfg(all(test, windows))]
mod sample_offsets_tests;
mod sampler;
mod shader;
mod threading;
#[cfg(windows)]
pub mod validator;
#[cfg(all(test, windows))]
mod probe_tests;
#[cfg(all(test, windows))]
mod rayquery_tests;
#[cfg(all(test, windows))]
mod size_tests;
#[cfg(all(test, windows))]
mod valu_tests;
#[cfg(all(test, windows))]
mod water_tiles_tests;
#[cfg(all(test, windows))]
mod waterfall_tests;
#[cfg(all(test, windows))]
mod wave64_tests;
#[cfg(all(test, windows))]
mod folded_tests;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use bitcode::census;
pub use sampler::StaticSampler;
pub use lower::{host_settings, lds_clamped, lds_clamped_mesh, sampled_marks_on, set_host_max_wave, set_host_rdna, with_pixel_mask, with_program};
pub use rect::rect_list_gs;
pub use shader::{
    MEMORY_FAULTS, MEMORY_PAGES, MEMORY_READ_ONLY, PAIR_MISS_ENTRIES, ROOT_CBV_SPACE, SAMPLED_MARKS, SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEET, SLOT_MEMORY, SLOT_PAIR_MISSES, SLOT_SAMPLED, SLOT_STRIDES, SLOT_TLAS_BASE, SLOT_TLAS_MAX,
    VIEW_START_MASK, VIEW_START_OUTSIDE, VIEW_START_SHIFT, view_start_remainder,
    SLOT_STRIDES_COUNT, SLOT_TABLE_STRIDES, SLOT_VIEW_ADDRESSES, VIEW_SIZES_WORD, size_from_table, USER_DATA_SPACE, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS, USER_DISPATCH_THREADS_X, USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_ADDRESS, USER_VIEW_BIAS, USER_PIXEL_MASK,
    constants_raw, program_key, raw_views, set_raw_views, set_view_heap_limit, view_heap_limit,
};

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

pub fn particle_knee() -> Option<f32> {
    static KNEE: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *KNEE.get_or_init(|| {
        std::env::var("LEILA_PARTICLE_KNEE").ok()?.parse::<f32>().ok()
            .filter(|value| (0.0001..=1.0).contains(value))
    })
}

pub fn helper_own() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_HELPER_OWN").is_none_or(|v| v != "0"))
}

pub(crate) const DEPTH_BEFORE_SHADER: u32 = 1 << 12;
const DEPTH_STENCIL_COVERAGE_EXPORT: u32 = 0b111 | (1 << 8);

#[cfg(test)]
thread_local! {
    static EARLY_DEPTH_FOR_TESTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn early_depth() -> bool {
    #[cfg(test)]
    if let Some(on) = EARLY_DEPTH_FOR_TESTS.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_EARLY_DEPTH").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EarlyDepth {
    NotAsked,
    Given,
    Off,
    Exports,
}

pub(crate) fn early_depth_of(db_shader_control: u32, outputs: &[container::SigElement], on: bool) -> EarlyDepth {
    if db_shader_control & DEPTH_BEFORE_SHADER == 0 {
        EarlyDepth::NotAsked
    } else if db_shader_control & DEPTH_STENCIL_COVERAGE_EXPORT != 0
        || outputs.iter().any(|o| matches!(o.kind, 14 | 17..=20))
    {
        EarlyDepth::Exports
    } else if on {
        EarlyDepth::Given
    } else {
        EarlyDepth::Off
    }
}

static EARLY_DEPTH_COUNTS: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub fn early_depth_counts() -> [u64; 3] {
    EARLY_DEPTH_COUNTS.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn group_sync() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LEILA_GROUP_SYNC").ok().as_deref().map(str::trim) {
        Some("0") => 0,
        Some("1") => 1,
        _ => 2,
    })
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_HW_RT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn hw_rt() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HW_RT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_HW_RT").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_HW_RT_LIFT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn hw_rt_lift() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_HW_RT_LIFT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("LEILA_HW_RT_LIFT").is_some_and(|v| v == "0"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RayQueries {
    pub tlas_srvs: Vec<(u8, u8, u32)>,
    pub found: [u16; 2],
    pub lifted: [u16; 2],
    pub why: Option<String>,
}

impl RayQueries {
    pub fn found(&self) -> u32 {
        u32::from(self.found[0]) + u32::from(self.found[1])
    }

    pub fn lifted(&self) -> u32 {
        u32::from(self.lifted[0]) + u32::from(self.lifted[1])
    }
}

pub fn builder_fences() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_BVH_FENCES").is_none_or(|v| v != "0"))
}

pub fn memory_near() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_MEMORY_NEAR").is_none_or(|v| v != "0"))
}

pub fn builder_bounds() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_BVH_BOUNDS").is_none_or(|v| v != "0"))
}

pub fn bvh_no_hit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        bvh_no_hit_for(
            std::env::var_os("LEILA_BVH_NO_HIT").as_deref(),
            std::env::var_os("LEILA_BVH_BUILDER").as_deref(),
        )
    })
}

pub fn bvh_miss() -> bool {
    lower::intersect::bvh_miss()
}

pub fn switches() -> impl Iterator<Item = &'static str> {
    env!("LEILA_SHADER_SWITCHES").split(',').filter(|n| !n.is_empty())
}

pub(crate) fn bvh_no_hit_for(
    no_hit_env: Option<&std::ffi::OsStr>,
    builder_env: Option<&std::ffi::OsStr>,
) -> bool {
    no_hit_env.is_some_and(|v| v == "1") && builder_env.is_none_or(|v| v != "1")
}

pub fn shader_opt() -> u32 {
    #[cfg(test)]
    if let Some(passes) = TEST_SHADER_OPT.with(std::cell::Cell::get) {
        return passes & bitcode::opt::ALL;
    }
    static PASSES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PASSES.get_or_init(|| parse_shader_opt(std::env::var("LEILA_SHADER_OPT").ok().as_deref()))
}

#[cfg(test)]
thread_local! {
    static TEST_SHADER_OPT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_shader_opt<R>(passes: u32, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<u32>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_SHADER_OPT.with(|c| c.set(self.0));
        }
    }
    let prev = TEST_SHADER_OPT.with(|c| c.replace(Some(passes)));
    let _guard = Reset(prev);
    f()
}

pub fn rdna_float() -> u32 {
    static BITS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BITS.get_or_init(|| {
        let value = std::env::var("LEILA_RDNA_FLOAT").ok();
        parse_set(value.as_deref(), rdna::ALL, rdna::ALL)
    })
}

pub mod rdna {
    pub const MAX_MIN: u32 = 1;
    pub const LEGACY: u32 = 2;
    pub const MED3: u32 = 4;
    pub const FRACT: u32 = 8;
    pub const ALL: u32 = 15;
}

fn parse_set(value: Option<&str>, unset: u32, all: u32) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    parsed.map_or(unset, |n| n & all)
}

pub const SWITCHES: &str = env!("LEILA_SHADER_SWITCHES");

pub fn translation_fingerprint() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(env!("LEILA_SHADER_SOURCE_HASH").as_bytes());
    out.push(u8::from(cfg!(feature = "diagnostics")));
    out.push(u8::from(cfg!(debug_assertions)));
    for name in SWITCHES.split(',').filter(|n| !n.is_empty()) {
        out.extend_from_slice(name.as_bytes());
        out.push(b'=');
        if let Some(value) = std::env::var_os(name) {
            out.extend_from_slice(value.as_encoded_bytes());
        }
        out.push(0);
    }
    out.extend_from_slice(&lower::host_max_wave().to_le_bytes());
    out.extend_from_slice(&lower::host_rdna().to_le_bytes());
    out.extend_from_slice(&shader::view_heap_limit().to_le_bytes());
    out.extend_from_slice(&shader::raw_views().to_le_bytes());
    out.extend_from_slice(&loop_limit().to_le_bytes());
    out.push(group_sync());
    out.extend_from_slice(&shader_opt().to_le_bytes());
    out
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
    pub ray_queries: RayQueries,
}

impl HostShader {
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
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
    lower::pair::PROGRAM_KEY.set(program_key(container));
    lower::pair::keep_out(container);
    lower::intersect::note_program(container);
    match translate_plain(container) {
        Err(ShaderError::Unsupported { what, .. }) if what == lower::FIRST_HALF => {
            lower::with_first_half_pairs(|| translate_plain(container))
        }
        other => other,
    }
}

mod mesh_link;
pub use mesh_link::{link_mesh, link_pixel, mesh_link_enabled, mesh_requires_link};
mod water_tile_append;

fn translate_plain(container: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(container)?;
    let dxil = c
        .part(FourCC::DXIL)
        .or(c.part(FourCC::ACCC))
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    let mut native = crate::native_programs(dxil.data)?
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
        })?;
    if lower::host_max_wave() == 32 && c.digest == water_tile_append::CONTAINER_ID {
        water_tile_append::rewrite(&mut native)?;
    }
    let p = crate::spill::build(&native)?;
    let st = structure::structure(&p);
    let res = resource::track(&p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(&p, &native)?;
    let st = st?;
    emit(&c, &native, &p, &st, &io, &res)
}

pub fn defrag_meet_sites() -> u32 {
    lower::meet_sites()
}

pub fn defrag_lds_sites() -> (u32, u32) {
    lower::meet_lds_sites()
}

pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let first = emit_with_loop_retry(c, native, p, st, io, res);
    if matches!(&first, Err(ShaderError::Unsupported { what, .. }) if *what == NO_WAVE32_LOWERING)
        && native.stage == HwStage::Cs
        && native.wave64
        && lower::host_max_wave() == 32
        && matches!(native.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64)
        && known_write_only_kernel(c.digest)
        && std::env::var_os("LEILA_LDS_WRITE_ONLY_OK").is_none()
        && let Ok(shader) = lds::with_known_write_only_retry(|| emit_with_loop_retry(c, native, p, st, io, res))
    {
        if std::env::var_os("LEILA_WAVE_WHY").is_some() {
            eprintln!("WAVE64-RETRY known write-only LDS kernel: wave Some(32)");
        }
        return Ok(shader);
    }
    first
}

const NO_WAVE32_LOWERING: &str = "no wave32 lowering for this wave64 program";

fn known_write_only_kernel(digest: [u8; 16]) -> bool {
    matches!(
        digest,
              [0x2c, 0xf2, 0x1c, 0x78, 0xc9, 0x05, 0xae, 0xb6, 0xee, 0x3a, 0xe5, 0x6d, 0xed, 0x94, 0xa6, 0xf5]
            | [0x49, 0x98, 0xaa, 0xd0, 0x74, 0x54, 0x01, 0x59, 0x85, 0x96, 0x0a, 0x4e, 0x1f, 0x56, 0x67, 0x85]
            | [0xc0, 0xf4, 0xa2, 0x3c, 0xaa, 0xa3, 0xe2, 0x34, 0xdc, 0xac, 0x7c, 0x40, 0x4c, 0x57, 0x48, 0x57]
            | [0xfa, 0xf2, 0xf5, 0x39, 0xe1, 0x4d, 0x98, 0x63, 0x1b, 0x0b, 0xd8, 0x4a, 0x99, 0xbd, 0x3b, 0x83]
            | [0x6a, 0xc0, 0x3a, 0x0d, 0xa9, 0xb6, 0x80, 0x0d, 0xac, 0x87, 0x42, 0x32, 0x9d, 0x4f, 0x84, 0x82]
            | [0xd3, 0x2c, 0xbc, 0xbf, 0xff, 0x6a, 0x0c, 0x04, 0x80, 0xb5, 0x06, 0xd8, 0xf7, 0xd6, 0x58, 0xf9]
    )
}

fn emit_with_loop_retry(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let first = emit_once(c, native, p, st, io, res);
    if !matches!(first, Err(ShaderError::Unsupported { .. })) || !loops_wave(native) {
        return first;
    }
    LOOPS_OFF.with(|off| off.set(true));
    let again = emit_once(c, native, p, st, io, res);
    LOOPS_OFF.with(|off| off.set(false));
    match again {
        Ok(shader) => {
            if std::env::var_os("LEILA_WAVE_WHY").is_some() {
                eprintln!("WAVE-LOOPS left out: the program translates without them");
            }
            Ok(shader)
        }
        Err(_) => first,
    }
}

thread_local! {
    static LOOPS_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn emit_once(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let strict = emit_strict(c, native, p, st, io, res);
    let refused = |r: &Result<HostShader, ShaderError>| {
        matches!(r, Err(ShaderError::Unsupported { what, .. }) if *what == "no wave32 lowering for this wave64 program")
            && lower::host_max_wave() == 32
    };
    let strict = if refused(&strict) && wide_fallback_on() && !lower::wide_fallback_skipped() && std::env::var_os("LEILA_WAVE_WIDE").is_none() {
        let wide = with_wide_fallback(|| emit_strict(c, native, p, st, io, res));
        if wide.is_ok() { wide } else { strict }
    } else {
        strict
    };
    if refused(&strict) && lower::last_resort_wanted() {
        return match lds::with_last_resort(|| emit_strict(c, native, p, st, io, res)) {
            Ok(shader) => Ok(shader),
            Err(_) => strict,
        };
    }
    strict
}

thread_local! {
    static WIDE_FALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn with_wide_fallback<T>(f: impl FnOnce() -> T) -> T {
    let before = WIDE_FALLBACK.replace(true);
    let out = f();
    WIDE_FALLBACK.set(before);
    out
}

fn wide_fallback_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WAVE_WIDE_FALLBACK").is_none_or(|v| v != "0"))
}

fn emit_strict(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    lower::take_needs();
    let original = emit_program(c, native, p, st, io, res);
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    if stuck && native.stage == HwStage::Cs && native.wave64 && lower::host_max_wave() == 32 {
        let why = std::env::var_os("LEILA_WAVE_WHY").is_some();
        if why {
            eprintln!("WAVE64-SHADER digest={:02x?}", c.digest);
        }
        let report = |what: &str, r: &Result<(HostShader, Option<u32>), ShaderError>| {
            if why {
                match r {
                    Ok((_, wave)) => eprintln!("WAVE64-RETRY {what}: wave {wave:?}"),
                    Err(e) => eprintln!("WAVE64-RETRY {what}: {e}"),
                }
            }
        };
        let done = |r: &Result<(HostShader, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        let try_fold = || {
            let r = folded(c, native, why);
            if why {
                match &r {
                    Ok(_) => eprintln!("WAVE64-RETRY folded: wave Some(32)"),
                    Err(e) => eprintln!("WAVE64-RETRY folded: {e}"),
                }
            }
            r
        };
        let local_on = std::env::var_os("LEILA_WAVE_LOCAL").is_none_or(|v| v != "0");
        let strict = std::env::var_os("LEILA_WAVE_LOCAL").is_some_and(|v| v == "idiom");
        let idiom = |p: &ir::Program, st: &structure::Structured| match lower::wave_local(p, st) {
            Ok(()) => true,
            Err((offset, what)) => {
                if why {
                    eprintln!("WAVE64-RETRY local waves: not the allocation idiom at {offset:#x}: {what}");
                }
                false
            }
        };
        let skipped =
            lower::wide_fallback_skipped() && std::env::var_os("LEILA_WAVE_WIDE").is_none_or(|v| v != "1");
        let form = |label: &str, p: Option<ir::Program>| {
            let Some(p) = p else {
                if why {
                    eprintln!("WAVE64-FORM {label}: ir returned None");
                }
                return None;
            };
            let st = match structure::structure(&p) {
                Ok(st) => st,
                Err(e) => {
                    if why {
                        eprintln!("WAVE64-FORM {label}: structure failed: {e}");
                    }
                    return None;
                }
            };
            let io = match io::raise(&p, native) {
                Ok(io) => io,
                Err(e) => {
                    if why {
                        eprintln!("WAVE64-FORM {label}: io::raise failed: {e}");
                    }
                    return None;
                }
            };
            let res = match resource::track(&p, &native.layout, native.stage, Some(&st)) {
                Ok(res) => res,
                Err(e) => {
                    if why {
                        eprintln!("WAVE64-FORM {label}: resource::track failed: {e}");
                    }
                    return None;
                }
            };
            Some((p, st, io, res))
        };
        let forms = [
            ("without early-outs", form("without early-outs", ir::without_early_outs(p))),
            ("without skips", form("without skips", ir::without_skips(p, false))),
        ];
        for (name, f) in &forms {
            if let Some((p, st, io, res)) = f {
                let again = emit_program(c, native, p, st, io, res);
                report(name, &again);
                if done(&again) {
                    return again.map(|(shader, _)| shader);
                }
            }
        }
        let wide_option = std::env::var_os("LEILA_WAVE_WIDE");
        let threads = match &native.io {
            crate::native::StageIo::Cs(cs) => cs.threads.iter().product::<u32>(),
            _ => 0,
        };
        let scene_kernel = wide_by_default(&c.digest, threads);
        let water_portals = std::env::var_os("LEILA_WATER_VOLUME_PORTALS").is_some_and(|v| v == "1")
            && c.digest == [0x4f, 0xa5, 0x83, 0x20, 0xd7, 0x61, 0xbf, 0x55, 0x81, 0x20, 0xf9, 0x2c, 0x19, 0xd3, 0x84, 0xaa]
            && threads == 64;
        let wide_on = WIDE_FALLBACK.get() || wide_option.as_ref().map_or(scene_kernel || water_portals, |v| v == "1");
        let defrag_off = std::env::var_os("LEILA_DEFRAG").is_some_and(|v| v == "0");
        let defrag = !defrag_off
            && c.digest
                == [
                    0x50, 0xcf, 0x28, 0x32, 0x8b, 0x58, 0x05, 0x3d, 0xa8, 0x9a, 0x8d, 0xa0, 0x1a,
                    0xa1, 0x23, 0xc6,
                ];
        let driver_loop = wide_option.is_none()
            && c.part(FourCC::DXIL).is_none()
            && c.part(FourCC::ACCC).is_some()
            && matches!(&original, Err(ShaderError::Unsupported { what, .. })
                if *what == lower::DIVERGENT_MASK_EXCHANGE);
        let safe_single_wave = wide_option.is_none()
            && std::env::var_os("LEILA_SAFE_SINGLE_WAVE").is_none_or(|v| v != "0")
            && !wide_on
            && !driver_loop
            && !lower::wide_fallback_skipped()
            && matches!(native.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64);
        for exact in [true, false] {
            if !exact && skipped && lower::exact64() {
                let r = lower::with_exact_lds(|| folded(c, native, why));
                if why {
                    match &r {
                        Ok(_) => eprintln!("WAVE64-RETRY folded exactly (LEILA_EXACT64): wave Some(32)"),
                        Err(e) => eprintln!("WAVE64-RETRY folded exactly (LEILA_EXACT64): {e}"),
                    }
                }
                if let Ok(shader) = r {
                    return Ok(shader);
                }
            }
            if !exact && skipped {
                break;
            }
            if !exact && !skipped && !wide_on && pair_first(c) && lower::pair::pair_allowed() {
                let several = matches!(native.io, crate::native::StageIo::Cs(cs)
                    if cs.threads.iter().product::<u32>() > 64 && cs.threads.iter().product::<u32>() % 64 == 0);
                let deep_on = std::env::var_os("LEILA_WAVE_DEEP_SKIPS").is_none_or(|v| v != "0");
                let deep = if several && deep_on { form("without skips, scalars followed", ir::without_skips(p, true)) } else { None };
                let bases = [
                    deep.as_ref().map(|f| &f.0),
                    forms[1].1.as_ref().map(|f| &f.0),
                    forms[0].1.as_ref().map(|f| &f.0),
                    Some(p),
                ];
                if several && let Some(base) = bases.into_iter().flatten().next() {
                    let again = widen(c, native, base, why, WidenMode::All, true);
                    report("wave-wide branches, halves meeting on their own (LEILA_PAIR_FIRST)", &again);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
            }
            if !exact {
                if !crate::fold::enabled() && crate::fold::last_resort() && fold_named(c) {
                    let r = folded(c, native, why);
                    if why {
                        match &r {
                            Ok(_) => eprintln!("WAVE64-RETRY folded (before wave-wide): wave Some(32)"),
                            Err(e) => eprintln!("WAVE64-RETRY folded (before wave-wide): {e}"),
                        }
                    }
                    if let Ok(shader) = r {
                        return Ok(shader);
                    }
                }
                let deep_on = std::env::var_os("LEILA_WAVE_DEEP_SKIPS").is_none_or(|v| v != "0");
                let deep = if deep_on { form("without skips, scalars followed", ir::without_skips(p, true)) } else { None };
                if let Some((p, st, io, res)) = &deep {
                    let again = emit_program(c, native, p, st, io, res);
                    report("without skips, scalars followed", &again);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
                if crate::fold::enabled()
                    && fold_named(c)
                    && (crate::fold::fits_host_regs(native.vgprs) || fold_first(c))
                    && let Ok(shader) = try_fold()
                {
                    return Ok(shader);
                }
                if wide_on || driver_loop || defrag || safe_single_wave {
                    let bases = [
                        deep.as_ref().map(|f| &f.0),
                        forms[1].1.as_ref().map(|f| &f.0),
                        forms[0].1.as_ref().map(|f| &f.0),
                        Some(p),
                    ];
                    if let Some(base) = bases.into_iter().flatten().next() {
                        let mode = if wide_on || defrag {
                            WidenMode::All
                        } else if driver_loop {
                            WidenMode::DriverLoop
                        } else {
                            WidenMode::SafeSingleWave
                        };
                        let again = if defrag {
                            lower::with_half_meets(|| widen(c, native, base, why, mode, wide_on))
                        } else {
                            widen(c, native, base, why, mode, wide_on)
                        };
                        report("wave-wide branches", &again);
                        if done(&again) {
                            return again.map(|(shader, _)| shader);
                        }
                    }
                }
                if strict {
                    break;
                }
            }
            if !local_on || exact_only {
                continue;
            }
            for (name, f) in &forms {
                if let Some((p, st, io, res)) = f
                    && idiom(p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    report(&format!("local waves ({}), {name}", if exact { "idiom" } else { "APPROXIMATE" }), &local);
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
            if idiom(p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                report(if exact { "local waves (idiom)" } else { "local waves (APPROXIMATE)" }, &local);
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
        }
        if local_on && !exact_only && !skipped {
            if !strict {
                for (name, f) in &forms {
                    if let Some((p, st, io, res)) = f {
                        let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                        report(&format!("local waves (APPROXIMATE, any mask), {name}"), &local);
                        if done(&local) {
                            return local.map(|(shader, _)| shader);
                        }
                    }
                }
                let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                report("local waves (APPROXIMATE, any mask)", &local);
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
        }
        let several = matches!(native.io, crate::native::StageIo::Cs(cs)
            if cs.threads.iter().product::<u32>() > 64 && cs.threads.iter().product::<u32>() % 64 == 0);
        let wide_off = wide_option.as_ref().is_some_and(|v| v == "0");
        if several && !wide_on && !wide_off && !skipped && lower::pair::pair_allowed() {
            let deep_on = std::env::var_os("LEILA_WAVE_DEEP_SKIPS").is_none_or(|v| v != "0");
            let deep = if deep_on { form("without skips, scalars followed", ir::without_skips(p, true)) } else { None };
            let bases = [
                deep.as_ref().map(|f| &f.0),
                forms[1].1.as_ref().map(|f| &f.0),
                forms[0].1.as_ref().map(|f| &f.0),
                Some(p),
            ];
            if let Some(base) = bases.into_iter().flatten().next() {
                let again = widen(c, native, base, why, WidenMode::All, true);
                report("wave-wide branches, halves meeting on their own", &again);
                if done(&again) {
                    return again.map(|(shader, _)| shader);
                }
            }
        }
        if crate::fold::enabled() && !skipped && fold_named(c) && !crate::fold::fits_host_regs(native.vgprs)
            && let Ok(shader) = try_fold()
        {
            return Ok(shader);
        }
        if !crate::fold::enabled() && crate::fold::last_resort() && !skipped && fold_named(c) {
            let r = folded(c, native, why);
            if why {
                match &r {
                    Ok(_) => eprintln!("WAVE64-RETRY folded (last resort): wave Some(32)"),
                    Err(e) => eprintln!("WAVE64-RETRY folded (last resort): {e}"),
                }
            }
            if let Ok(shader) = r {
                return Ok(shader);
            }
        }
    }
    let original = match original {
        Err(ShaderError::Unsupported { what, .. })
            if native.stage == HwStage::Cs
                && what == lower::LANE_MASK
                && std::env::var_os("LEILA_WAVE_WIDE").is_none_or(|v| v != "0")
                && (!lower::wide_fallback_skipped() || std::env::var_os("LEILA_WAVE_WIDE").is_some_and(|v| v == "1")) =>
        {
            let again = widen(c, native, p, std::env::var_os("LEILA_WAVE_WHY").is_some(), WidenMode::All, false);
            match again {
                Ok(_) => again,
                Err(_) => emit_program(c, native, p, st, io, res),
            }
        }
        other => other,
    };
    let supported = |(shader, wave): (HostShader, Option<u32>)| {
        if too_wide(wave) {
            Err(ShaderError::Unsupported {
                offset: 0,
                what: NO_WAVE32_LOWERING,
            })
        } else {
            Ok(shader)
        }
    };
    let original = original.and_then(supported);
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
    emit_program(c, native, &p, &st, &io, &res).and_then(supported)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WidenMode {
    All,
    SafeSingleWave,
    DriverLoop,
}

fn safe_single_wave_widen(
    p: &ir::Program,
    st: &structure::Structured,
    rpo: &[usize],
    needs: &[usize],
    more: &[usize],
    why: bool,
) -> bool {
    let n = p.blocks.len();
    for &b in more {
        if matches!(
            p.blocks[b].exit,
            ir::Exit::Branch { taken, not_taken } if rpo[taken] <= rpo[b] || rpo[not_taken] <= rpo[b]
        ) {
            if why {
                eprintln!("WAVE64-WIDE stopped: back-edge branch B{b} in safe single-wave mode");
            }
            return false;
        }
    }

    let mut succ = vec![Vec::new(); n];
    let mut pred = vec![Vec::new(); n];
    let mut back_edges = Vec::new();
    for (b, blk) in p.blocks.iter().enumerate() {
        if rpo[b] == usize::MAX {
            continue;
        }
        match blk.exit {
            ir::Exit::Jump(t) => {
                succ[b].push(t);
                pred[t].push(b);
                if rpo[t] <= rpo[b] {
                    back_edges.push((b, t));
                }
            }
            ir::Exit::Branch { taken, not_taken } => {
                succ[b].push(taken);
                succ[b].push(not_taken);
                pred[taken].push(b);
                pred[not_taken].push(b);
                if rpo[taken] <= rpo[b] {
                    back_edges.push((b, taken));
                }
                if rpo[not_taken] <= rpo[b] {
                    back_edges.push((b, not_taken));
                }
            }
            ir::Exit::End | ir::Exit::Indirect => {}
        }
    }

    if back_edges.is_empty() {
        return true;
    }

    let is_strictly_uniform = |u: usize| -> bool {
        match st.exits[u] {
            structure::LaneExit::Jump(_) => true,
            structure::LaneExit::Branch { when, .. } => {
                st.wave_any[u].is_none()
                    && st
                        .bools
                        .support(when)
                        .iter()
                        .all(|a| matches!(a, structure::Atom::Uniform(_)))
            }
            structure::LaneExit::End | structure::LaneExit::Indirect => false,
        }
    };

    let mut in_loop = vec![false; n];
    let mut stack = Vec::new();
    for &(latch, header) in &back_edges {
        in_loop.fill(false);
        in_loop[header] = true;
        stack.clear();
        if !in_loop[latch] {
            in_loop[latch] = true;
            stack.push(latch);
        }
        while let Some(v) = stack.pop() {
            for &pr in &pred[v] {
                if !in_loop[pr] {
                    in_loop[pr] = true;
                    stack.push(pr);
                }
            }
        }
        let touches = needs.iter().chain(more.iter()).any(|&b| in_loop[b]);
        if !touches {
            continue;
        }
        for u in 0..n {
            if !in_loop[u] {
                continue;
            }
            if u != header && pred[u].iter().any(|&pr| !in_loop[pr]) {
                if why {
                    eprintln!("WAVE64-WIDE stopped: irreducible loop H=B{header} entry at B{u}");
                }
                return false;
            }
            if matches!(st.exits[u], structure::LaneExit::End | structure::LaneExit::Indirect) {
                if why {
                    eprintln!("WAVE64-WIDE stopped: end/indirect inside loop H=B{header} at B{u}");
                }
                return false;
            }
            let exits_or_back = succ[u].iter().any(|&t| !in_loop[t] || rpo[t] <= rpo[u]);
            if exits_or_back && !is_strictly_uniform(u) {
                if why {
                    let nm = p.blocks[u].insts.last().map_or("?", |i| i.name());
                    eprintln!(
                        "WAVE64-WIDE stopped: non-uniform loop control at B{u}({nm}) in loop H=B{header}..B{latch}"
                    );
                }
                return false;
            }
        }
    }
    true
}

fn wide_by_default(digest: &[u8; 16], threads: u32) -> bool {
    const GROUPS_OF_64: [[u8; 16]; 17] = [
        [0x58, 0x1d, 0xab, 0x2c, 0xd8, 0xbc, 0xf2, 0x2e, 0x5c, 0x96, 0x4b, 0x98, 0xe9, 0x03, 0x48, 0xd1],
        [0x24, 0x31, 0xbb, 0xe7, 0xdc, 0x15, 0x4a, 0xd7, 0x59, 0xd2, 0x0b, 0xc9, 0x54, 0x82, 0x9c, 0x1c],
        [0x24, 0x12, 0x6c, 0x14, 0xdc, 0x76, 0x19, 0xb0, 0x82, 0xef, 0x57, 0x12, 0x96, 0x03, 0x88, 0x90],
        [0x70, 0x99, 0xa5, 0x7f, 0xde, 0xd1, 0x42, 0x61, 0x3b, 0x44, 0xf4, 0x10, 0x46, 0x3d, 0x6b, 0xe6],
        [0xf1, 0xf1, 0x61, 0xe4, 0x7e, 0xef, 0xa3, 0x64, 0x69, 0x18, 0x39, 0xfd, 0x72, 0x06, 0xcc, 0xf6],
        [0xb3, 0x0a, 0x8c, 0x4e, 0xe5, 0x8b, 0x40, 0x88, 0x85, 0x61, 0xd5, 0x2b, 0x15, 0xa8, 0x0a, 0xe2],
        [0x27, 0x7f, 0x65, 0x9e, 0x06, 0xf0, 0x2b, 0xa2, 0x68, 0x5a, 0xff, 0x1d, 0x0d, 0xf0, 0x3f, 0x5e],
        [0x4f, 0xa5, 0x83, 0x20, 0xd7, 0x61, 0xbf, 0x55, 0x81, 0x20, 0xf9, 0x2c, 0x19, 0xd3, 0x84, 0xaa],
        [0xe4, 0x91, 0x94, 0x2b, 0xdc, 0xb5, 0x01, 0x47, 0x3a, 0x9a, 0x4a, 0x00, 0xa0, 0xbd, 0x59, 0x33],
        [0xd3, 0x2c, 0xbc, 0xbf, 0xff, 0x6a, 0x0c, 0x04, 0x80, 0xb5, 0x06, 0xd8, 0xf7, 0xd6, 0x58, 0xf9],
        [0xc0, 0xf4, 0xa2, 0x3c, 0xaa, 0xa3, 0xe2, 0x34, 0xdc, 0xac, 0x7c, 0x40, 0x4c, 0x57, 0x48, 0x57],
        [0x6a, 0xc0, 0x3a, 0x0d, 0xa9, 0xb6, 0x80, 0x0d, 0xac, 0x87, 0x42, 0x32, 0x9d, 0x4f, 0x84, 0x82],
        [0xcc, 0x6a, 0x32, 0x5b, 0xc3, 0x17, 0xec, 0x87, 0x16, 0xde, 0xe7, 0x3f, 0x03, 0xd0, 0x2d, 0xf8],
        [0xa2, 0xa8, 0x3b, 0x0c, 0x51, 0x01, 0xd1, 0xfe, 0x9e, 0xd2, 0x14, 0xd3, 0x3f, 0xb6, 0x76, 0xff],
        [0xeb, 0x1c, 0x06, 0x2c, 0xf6, 0xb4, 0x91, 0xb7, 0xf4, 0xaf, 0xa6, 0x5b, 0xd8, 0x1f, 0x0e, 0x48],
        [0xba, 0x30, 0x55, 0x38, 0xe2, 0x8d, 0x41, 0x4c, 0xaf, 0x39, 0xa5, 0x1a, 0x4b, 0xc2, 0xf3, 0x08],
        [0xd6, 0x35, 0x3b, 0xf6, 0xdf, 0x15, 0xff, 0x8e, 0xc4, 0xaa, 0xae, 0xc1, 0x0d, 0xbf, 0x39, 0x74],
    ];
    const GROUPS_OF_128: [[u8; 16]; 1] =
        [[0x50, 0xcf, 0x28, 0x32, 0x8b, 0x58, 0x05, 0x3d, 0xa8, 0x9a, 0x8d, 0xa0, 0x1a, 0xa1, 0x23, 0xc6]];
    const GROUPS_OF_512: [[u8; 16]; 1] =
        [[0xcf, 0xde, 0x86, 0x1e, 0x43, 0xde, 0x13, 0x88, 0xac, 0x25, 0xea, 0x24, 0xdf, 0xce, 0xdc, 0xd8]];
    match threads {
        64 => GROUPS_OF_64.contains(digest),
        128 => GROUPS_OF_128.contains(digest),
        512 => GROUPS_OF_512.contains(digest),
        _ => false,
    }
}

fn shares_lanes(i: &ir::Inst) -> bool {
    let n = i.name();
    n == "s_barrier"
        || matches!(i.fields, crate::gfx10::Fields::Ds { .. }) && !(n.starts_with("ds_swizzle") || n.contains("permute"))
}

pub(crate) fn wave_wide_branches(p: &ir::Program, st: &structure::Structured) -> std::collections::HashSet<usize> {
    if !p.blocks.iter().flat_map(|b| &b.insts).any(shares_lanes) {
        return std::collections::HashSet::new();
    }
    (0..p.blocks.len()).filter(|&b| st.wave_any.get(b).copied().flatten().is_some()).collect()
}

fn widens_exec(native: &NativeProgram) -> bool {
    use crate::gfx10::{Fields, Operand};
    let code = native.patched_code();
    let Ok(list) = crate::gfx10::decode(&code) else { return false };
    list.iter().any(|i| {
        let Some(name) = i.name() else { return false };
        let Fields::Sop { dst, src, .. } = i.fields(true) else { return false };
        src.iter().any(|s| matches!(s, Operand::Const(193)))
            && (name.contains("saveexec") || matches!(dst, Some(Operand::Scalar { code: 126, .. })))
    })
}

const UNFOLDED_BY_DEFAULT: &[&str] = &["lightAtlas"];

const FOLDED_FIRST_BY_DEFAULT: &[&str] = &["TransmissionVolumetrics"];

const PAIR_FIRST_BY_DEFAULT: &[&str] = &["CS_ShadowRenderTiled"];

fn pair_first(c: &Container) -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_PAIR_FIRST.get() {
        return on && container_holds(c, &pair_first_texts(Some(vec!["1".into()])));
    }
    static FIRST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let first = FIRST.get_or_init(|| pair_first_texts(env_texts("LEILA_PAIR_FIRST")));
    container_holds(c, first)
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_PAIR_FIRST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn pair_first_texts(set: Option<Vec<String>>) -> Vec<String> {
    match set {
        Some(t) if t == ["1"] => PAIR_FIRST_BY_DEFAULT.iter().map(|t| t.to_string()).collect(),
        Some(t) if t == ["0"] => Vec::new(),
        Some(t) => t,
        None => Vec::new(),
    }
}

fn env_texts(name: &str) -> Option<Vec<String>> {
    std::env::var(name)
        .ok()
        .map(|v| v.split(',').map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect())
}

fn container_holds(c: &Container, texts: &[String]) -> bool {
    texts.iter().any(|t| {
        let t = t.as_bytes();
        c.parts.iter().any(|p| p.data.windows(t.len()).any(|w| w == t))
    })
}

fn fold_named(c: &Container) -> bool {
    type Texts = std::sync::OnceLock<Option<Vec<String>>>;
    static ONLY: Texts = std::sync::OnceLock::new();
    static SKIP: Texts = std::sync::OnceLock::new();
    let only = ONLY.get_or_init(|| env_texts("LEILA_WAVE_FOLDED_ONLY"));
    let skip = SKIP.get_or_init(|| {
        env_texts("LEILA_WAVE_FOLDED_SKIP").or_else(|| Some(UNFOLDED_BY_DEFAULT.iter().map(|t| t.to_string()).collect()))
    });
    only.as_ref().is_none_or(|l| container_holds(c, l)) && !skip.as_ref().is_some_and(|l| container_holds(c, l))
}

fn fold_first(c: &Container) -> bool {
    static FIRST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let first = FIRST.get_or_init(|| {
        env_texts("LEILA_WAVE_FOLDED_FIRST")
            .unwrap_or_else(|| FOLDED_FIRST_BY_DEFAULT.iter().map(|t| t.to_string()).collect())
    });
    fold_first_in(c, first)
}

fn fold_first_in(c: &Container, first: &[String]) -> bool {
    container_holds(c, first)
}

fn folded(c: &Container, native: &NativeProgram, why: bool) -> Result<HostShader, ShaderError> {
    let (f, info) = crate::fold::fold(native).map_err(|(offset, what)| ShaderError::Unsupported { offset, what })?;
    if why {
        eprintln!(
            "WAVE64-FOLD {} console VGPRs, {} host threads per group, {} bytes of code",
            info.console_vgprs,
            info.host_threads,
            f.code.len()
        );
    }
    if why && let Some(dir) = std::env::var_os("LEILA_FOLD_DUMP") {
        let mut text = String::new();
        for i in crate::gfx10::decode(&f.code).unwrap_or_default() {
            let words: Vec<String> = i.words.iter().map(|w| format!("{w:08X}")).collect();
            text.push_str(&format!("{:06x}: {:<28} {}
", i.offset, words.join(" "), i.text(false)));
        }
        let name = c.digest.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>();
        let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{name}.fold.txt")), text);
    }
    let p = crate::spill::build(&f)?;
    let exec_branches: std::collections::HashSet<usize> = p
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            matches!(b.exit, ir::Exit::Branch { .. })
                && b.insts.last().is_some_and(|i| matches!(i.name(), "s_cbranch_execz" | "s_cbranch_execnz"))
        })
        .map(|(i, _)| i)
        .collect();
    let wide_exec = |what: &str| {
        if why {
            eprintln!("WAVE64-FOLD {what}: {} EXEC branches taken wave-wide", exec_branches.len());
        }
        match structure::structure_wide(&p, &exec_branches) {
            Ok(st) => {
                let more = wave_wide_branches(&p, &st);
                if more.is_subset(&exec_branches) {
                    Ok(st)
                } else {
                    let all: std::collections::HashSet<usize> = exec_branches.union(&more).copied().collect();
                    if why {
                        eprintln!("WAVE64-FOLD LDS or barriers: {} lane-mask branches taken wave-wide", all.len());
                    }
                    structure::structure_wide(&p, &all)
                }
            }
            e => e,
        }
    };
    let st = if widens_exec(native) {
        wide_exec("EXEC set to every lane again")
    } else {
        match structure::structure(&p) {
            Err(ShaderError::Isa { reason: "lane conditions too large", .. }) => wide_exec("lane conditions too large"),
            Ok(st) => {
                let wide = wave_wide_branches(&p, &st);
                if wide.is_empty() {
                    Ok(st)
                } else {
                    if why {
                        eprintln!("WAVE64-FOLD LDS or barriers: {} lane-mask branches taken wave-wide", wide.len());
                    }
                    structure::structure_wide(&p, &wide)
                }
            }
            Err(e) => Err(e),
        }
    };
    let res = resource::track(&p, &f.layout, f.stage, st.as_ref().ok())?;
    let io = io::raise(&p, &f)?;
    let st = st?;
    lower::with_folded(|| emit(c, &f, &p, &st, &io, &res))
}

fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    why: bool,
    mode: WidenMode,
    groups: bool,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        crate::native::StageIo::Cs(_) if !(native.wave64 && lower::host_max_wave() == 32) => {}
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => {}
        crate::native::StageIo::Cs(cs)
            if groups && lower::pair::pair_allowed() && cs.threads.iter().product::<u32>() % 64 == 0
                || lower::half_meets() && cs.threads.iter().product::<u32>() == 128 => {}
        crate::native::StageIo::Cs(cs) => {
            if why {
                eprintln!("WAVE64-WIDE not tried: thread groups of {:?}", cs.threads);
            }
            return Err(NOT);
        }
        _ => return Err(NOT),
    }
    let pairs = native.wave64
        && lower::host_max_wave() == 32
        && !lower::half_meets()
        && matches!(native.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() > 64);
    let rpo = (mode == WidenMode::SafeSingleWave).then(|| {
        let order = ir::reverse_postorder(&p.blocks);
        let mut idx = vec![usize::MAX; p.blocks.len()];
        for (i, &b) in order.iter().enumerate() {
            idx[b] = i;
        }
        idx
    });
    let mut wide: std::collections::HashSet<usize> = std::collections::HashSet::new();
    loop {
        let st = structure::structure_wide(p, &wide)?;
        let io = io::raise(p, native)?;
        let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
        lower::take_needs();
        let r = if pairs {
            lower::with_pair_meetings(|| emit_program(c, native, p, &st, &io, &res))
        } else {
            emit_program(c, native, p, &st, &io, &res)
        };
        let needs = lower::take_needs();
        let stuck = matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK && !needs.is_empty())
            || matches!(&r, Ok((_, Some(64)))) && !needs.is_empty();
        if !stuck {
            if why {
                let order = ir::reverse_postorder(&p.blocks);
                let mut rpo = vec![0usize; p.blocks.len()];
                for (i, &b) in order.iter().enumerate() {
                    rpo[b] = i;
                }
                let mut sorted: Vec<usize> = wide.iter().copied().collect();
                sorted.sort_unstable();
                let desc: Vec<String> = sorted
                    .iter()
                    .map(|&b| {
                        let back = matches!(p.blocks[b].exit, ir::Exit::Branch { taken, not_taken } if rpo[taken] <= rpo[b] || rpo[not_taken] <= rpo[b]);
                        let nm = p.blocks[b].insts.last().map_or("?", |i| i.name());
                        format!("B{b}({nm}{})", if back { ",BACK" } else { "" })
                    })
                    .collect();
                eprintln!("WAVE64-WIDE {} branches taken wave-wide: [{}]", wide.len(), desc.join(", "));
            }
            return r;
        }
        let around = || lower::branches_around(&st, &needs);
        let more: Vec<usize> = if pairs { lower::with_pair_meetings(around) } else { around() }
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            if why {
                eprintln!("WAVE64-WIDE stopped with {} branches wave-wide: a branch around it cannot be", wide.len());
            }
            return r;
        }
        if let Some(rpo) = &rpo
            && !safe_single_wave_widen(p, &st, rpo, &needs, &more, why)
        {
            return r;
        }
        if mode == WidenMode::DriverLoop {
            let [latch] = more.as_slice() else {
                return r;
            };
            let block = &p.blocks[*latch];
            let [.., update, branch] = block.insts.as_slice() else {
                return r;
            };
            if !wide.is_empty()
                || update.name() != "s_andn2_wrexec_b64"
                || branch.name() != "s_cbranch_scc1"
                || !matches!(
                    block.exit,
                    ir::Exit::Branch { taken, not_taken } if taken <= *latch && not_taken > *latch
                )
            {
                return r;
            }
        }
        wide.extend(more);
    }
}

fn too_wide(wave: Option<u32>) -> bool {
    wave == Some(64) && lower::host_max_wave() == 32
}

fn loops_wave(native: &NativeProgram) -> bool {
    if native.stage != HwStage::Cs || LOOPS_OFF.with(std::cell::Cell::get) {
        return false;
    }
    match std::env::var("LEILA_LOOPS_WAVE").ok().as_deref().map(str::trim) {
        Some("0") => false,
        Some("2") => true,
        _ => native.wave64 && lower::host_max_wave() == 32,
    }
}

fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let first = emit_program_plain(c, native, p, st, io, res);
    let Ok((_, Some(wave))) = &first else {
        return first;
    };
    if !loops_wave(native) || !st.host_wide.is_empty() {
        return first;
    }
    let loops = lower::loop_branches(p, st);
    if loops.is_empty() {
        return first;
    }
    let needs = lower::take_needs();
    let again = structure::structure_wide_host(p, &st.wide, &loops).and_then(|st| {
        let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
        emit_program_plain(c, native, p, &st, io, &res)
    });
    let why = std::env::var_os("LEILA_WAVE_WHY").is_some();
    match again {
        Ok((shader, Some(w))) if w <= *wave && !too_wide(Some(w)) => {
            if why {
                eprintln!("WAVE-LOOPS {} loop branches taken by each host wave together", loops.len());
            }
            lower::take_needs();
            Ok((shader, Some(w)))
        }
        other => {
            if why {
                let what = match &other {
                    Ok((_, w)) => format!("wave {w:?}"),
                    Err(e) => e.to_string(),
                };
                eprintln!("WAVE-LOOPS not taken ({} loop branches): {what}", loops.len());
            }
            lower::set_needs(needs);
            first
        }
    }
}

fn emit_program_plain(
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
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        e.interp = match (e.kind, e.comp) {
            (3, _) => 4,
            (13, _) => 1,
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        };
    }
    if matches!(native.stage, HwStage::Vs | HwStage::Ms)
        && let Some(psv) = c.part(FourCC::PSV0)
    {
        vertex_output_interpolation(psv.data, &mut outputs)?;
    }
    if pixel && let Some(psv) = c.part(FourCC::PSV0) {
        signature_interpolation(psv.data, &mut inputs, true)?;
    }
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            e.interp = 5;
        }
    }
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => mesh_stride(c, ms, native.wave64),
        _ => 0,
    };
    let early = match &native.io {
        crate::native::StageIo::Ps { db_shader_control, .. } => {
            early_depth_of(*db_shader_control, &outputs, early_depth())
        }
        _ => EarlyDepth::NotAsked,
    };
    let l = lower::lower_container(&lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    }, c.digest)?;
    let counted = match early {
        EarlyDepth::NotAsked => None,
        EarlyDepth::Given => Some(0),
        EarlyDepth::Off => Some(1),
        EarlyDepth::Exports => Some(2),
    };
    if let Some(n) = counted {
        EARLY_DEPTH_COUNTS[n].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
        ray_queries: RayQueries { tlas_srvs: l.tlas_srvs, ..l.ray_queries },
    };
    Ok((shader, wave_size))
}

fn mesh_stride(c: &Container, ms: &crate::native::MeshIo, wave64: bool) -> u32 {
    let lanes = ms.threads.next_multiple_of(if wave64 { 64 } else { 32 });
    let threads = c
        .part(FourCC::PSV0)
        .map(|p| p.data)
        .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
        .and_then(|d| {
            let x = crate::dxbc::u32_at(d, 4 + 36).ok()?;
            let y = crate::dxbc::u32_at(d, 4 + 40).ok()?;
            let z = crate::dxbc::u32_at(d, 4 + 44).ok()?;
            x.checked_mul(y)?.checked_mul(z).filter(|&n| n > 0)
        })
        .unwrap_or(lanes);
    threads.max(ms.max_vertices).max(ms.max_primitives)
}

fn vertex_output_interpolation(
    data: &[u8],
    outputs: &mut [container::SigElement],
) -> Result<(), ShaderError> {
    signature_interpolation(data, outputs, false)
}

fn signature_interpolation(
    mut data: &[u8],
    elements: &mut [container::SigElement],
    input: bool,
) -> Result<(), ShaderError> {
    const TRUNCATED: ShaderError =
        ShaderError::Malformed("truncated vertex pipeline validation data");
    fn take<'a>(data: &mut &'a [u8], len: usize) -> Result<&'a [u8], ShaderError> {
        let (head, tail) = data.split_at_checked(len).ok_or(TRUNCATED)?;
        *data = tail;
        Ok(head)
    }
    fn size(data: &mut &[u8]) -> Result<usize, ShaderError> {
        Ok(u32::from_le_bytes(take(data, 4)?.try_into().unwrap()) as usize)
    }
    let info_size = size(&mut data)?;
    let info = take(&mut data, info_size)?;
    if info.len() < 36 {
        return Ok(());
    }
    let (stage, skip, wanted) = match input {
        true => (info[24] == 0, 0, usize::from(info[28])),
        false => (matches!(info[24], 1 | 13), usize::from(info[28]), usize::from(info[29])),
    };
    if !stage || wanted == 0 {
        return Ok(());
    }
    let resources = size(&mut data)?;
    if resources != 0 {
        let stride = size(&mut data)?;
        take(&mut data, resources.checked_mul(stride).ok_or(TRUNCATED)?)?;
    }
    let strings = size(&mut data)?;
    take(&mut data, strings)?;
    let indices = size(&mut data)?;
    take(&mut data, indices.checked_mul(4).ok_or(TRUNCATED)?)?;
    let stride = size(&mut data)?;
    if stride < 16 {
        return Err(TRUNCATED);
    }
    let count = usize::from(info[28]) + usize::from(info[29]);
    let records = take(&mut data, count.checked_mul(stride).ok_or(TRUNCATED)?)?;
    for record in records.chunks_exact(stride).skip(skip).take(wanted) {
        let packed = record[10];
        if packed & 0x40 == 0 {
            continue;
        }
        if record[13] > 7 {
            return Err(ShaderError::Malformed("invalid signature interpolation"));
        }
        let first = u32::from(record[9]);
        let rows = first..first + u32::from(record[8]);
        for output in elements.iter_mut().filter(|e| {
            e.row.is_some_and(|r| rows.contains(&r))
                && e.col == ((packed >> 4) & 3)
                && e.cols == (packed & 15)
                && e.kind == record[11]
                && (!input || e.kind == 0)
        }) {
            output.interp = record[13];
        }
    }
    Ok(())
}

fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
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
mod tests {
    use super::bitcode::Attr;
    use super::lower::LOOP_LIMIT;
    use super::parse_loop_limit;

    #[test]
    fn refused_programs_fold_with_ordered_lds() {
        let dir = std::env::var_os("LEILA_EXACT64_SHADERS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("target/bench/shaders"));
        for hash in ["71883e40620a567a", "7168dd781ca7efb9", "34992f2b65a789a5"] {
            let Ok(bytes) = std::fs::read(dir.join(format!("{hash}.compute.cdxil"))) else {
                eprintln!("no {hash}; skipped");
                continue;
            };
            let c = crate::dxbc::Container::parse(&bytes).expect("container");
            let part = c.part(crate::dxbc::FourCC::DXIL).or(c.part(crate::dxbc::FourCC::ACCC)).expect("part");
            let native = crate::native_programs(part.data)
                .expect("programs")
                .into_iter()
                .find(|p| p.stage == crate::native::HwStage::Cs)
                .expect("compute");
            let plain = super::with_program(hash, || super::folded(&c, &native, false)).expect("folded");
            let exact = super::with_program(hash, || super::lower::with_exact_lds(|| super::folded(&c, &native, false)))
                .unwrap_or_else(|e| panic!("{hash} folded exactly: {e}"));
            eprintln!("{hash}: {} bytes of DXIL plain, {} exact", plain.dxil.len(), exact.dxil.len());
            assert_ne!(plain.dxil, exact.dxil, "{hash}: no barrier added");
        }
    }

    #[test]
    fn the_waters_tiled_light_is_folded_first() {
        use crate::dxbc::{Container, FourCC, Part};
        let first: Vec<String> = super::FOLDED_FIRST_BY_DEFAULT.iter().map(|t| t.to_string()).collect();
        let holding = |data: &'static [u8]| Container {
            digest: [0; 16],
            version: (0, 0),
            parts: vec![Part { fourcc: FourCC(*b"STAT"), offset: 0, data }],
        };
        assert!(super::fold_first_in(&holding(b"water_shading:CS_TransmissionVolumetrics_Tiled_LocalLights"), &first));
        assert!(!super::fold_first_in(&holding(b"ptfx_CS_lightAtlas_Sprite"), &first));
        assert!(!super::fold_first_in(&holding(b"water_shading:CS_TransmissionVolumetrics_Tiled"), &[]));
    }

    #[cfg(windows)]
    pub(super) fn dump_dxil(container: &[u8]) -> Option<String> {
        let dxc = match std::env::var_os("LEILA_PC_DXC") {
            Some(p) => std::path::PathBuf::from(p),
            None => super::validator::Validator::default_path()?.with_file_name("dxc.exe"),
        };
        if !dxc.exists() {
            return None;
        }
        let file = std::env::temp_dir().join(format!(
            "leila-dump-{}-{:?}.dxil", std::process::id(), std::thread::current().id()
        ));
        std::fs::write(&file, container).ok()?;
        let out = std::process::Command::new(dxc)
            .arg("-dumpbin")
            .arg(&file)
            .output()
            .ok()?;
        let _ = std::fs::remove_file(&file);
        assert!(
            out.status.success(),
            "dxc -dumpbin failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[cfg(windows)]
    #[test]
    fn interpolated_f16_writes_the_op_sel_half_with_modifiers() {
        let p2 = |dst_high: bool, omod: u32, clamp: bool| {
            let vgpr = |n: u32| 256 + n;
            let mut w0 = 0x35u32 << 26 | 0x35au32 << 16 | 3;
            if dst_high {
                w0 |= 1 << 14;
            }
            if clamp {
                w0 |= 1 << 15;
            }
            let w1 = vgpr(1) << 9 | vgpr(2) << 18;
            [w0, w1 | omod << 27]
        };
        let dump = |dst_high: bool, omod: u32, clamp: bool| {
            let [w0, w1] = p2(dst_high, omod, clamp);
            let words = [
                0x7E06_0301u32,
                0xC808_0000,
                w0,
                w1,
                0xF800_180F,
                0x0303_0303,
                0xBF81_0000,
            ];
            let native = super::NativeProgram {
                stage: super::HwStage::Ps,
                wave64: false,
                vgprs: 4,
                layout: vec![],
                used: vec![],
                io: crate::native::StageIo::Ps {
                    inputs: vec![crate::native::PsInput {
                        usage: crate::native::Usage::Generic,
                        row: 0,
                        mask: 0b1111,
                        attr: 0,
                        flat: false,
                        fp16: true,
                        pack2: false,
                        row2: 0,
                    }],
                    input_addr: 2,
                    db_shader_control: 0,
                    patches: vec![],
                },
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let el = |name: &str, kind, usage, half| SigElement {
                name: name.into(),
                index: 0,
                kind,
                comp: 9,
                interp: 0,
                row: Some(0),
                col: 0,
                cols: 4,
                usage,
                half,
            };
            let isg1 = super::container::signature(&[el("TEXCOORD", 0, 0, true)], true);
            let osg1 = super::container::signature(&[el("SV_Target", 16, 15, false)], false);
            let bytes =
                crate::dxbc::build(&[(super::FourCC::ISG1, &isg1), (super::FourCC::OSG1, &osg1)]);
            let c = super::Container::parse(&bytes).unwrap();
            let p = crate::ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
            let st = crate::structure::structure(&p).unwrap();
            let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = crate::io::raise(&p, &native).unwrap();
            super::emit(&c, &native, &p, &st, &io, &res).unwrap().dxil
        };
        let (Some(low), Some(high)) = (
            dump_dxil(&dump(false, 0, false)),
            dump_dxil(&dump(true, 1, true)),
        ) else {
            eprintln!("no dxc.exe; DXIL check skipped");
            return;
        };
        assert!(low.contains("-65536"), "low write keeps the high half");
        assert!(high.contains("shl i32"), "op_sel[3] writes the high half");
        assert!(high.contains("2.000000e+00"), "omod multiplies by two");
        assert!(
            high.contains("dx.op.unary.f32(i32 7"),
            "clamp saturates the result"
        );
        assert!(!low.contains("dx.op.unary.f32(i32 7"));
    }

    #[test]
    fn the_clean_up_switch_parses_or_runs_every_pass() {
        let (all, usual) = (super::bitcode::opt::ALL, super::bitcode::opt::DEFAULT);
        assert_eq!(all, 511, "every pass including WIDE");
        assert_eq!(usual, 447, "every pass except WIDE");
        assert_eq!(parse_shader_opt(None), usual);
        assert_eq!(parse_shader_opt(Some("0")), 0);
        assert_eq!(parse_shader_opt(Some(" 1 ")), 1);
        assert_eq!(parse_shader_opt(Some("0x1")), 1);
        assert_eq!(parse_shader_opt(Some("447")), usual);
        assert_eq!(parse_shader_opt(Some("511")), all);
        assert_eq!(parse_shader_opt(Some("0xffffffff")), all);
        assert_eq!(parse_shader_opt(Some("on")), usual);
    }

    #[test]
    fn the_loop_limit_switch_parses_or_falls_back() {
        assert_eq!(parse_loop_limit(None), LOOP_LIMIT);
        assert_eq!(parse_loop_limit(Some("4096")), 4096);
        assert_eq!(parse_loop_limit(Some(" 0x1000 ")), 4096);
        assert_eq!(parse_loop_limit(Some("1")), 1);
        for bad in ["", "0", "-5", "lots", "0x", "4294967296"] {
            assert_eq!(parse_loop_limit(Some(bad)), LOOP_LIMIT, "{bad:?}");
        }
    }
    use super::container::SigElement;
    use super::shader::Shader;
    use super::*;
    use crate::native::{ComputeIo, StageIo};

    #[test]
    fn a_stencil_export_declares_the_stencil_ref_feature() {
        let words = [
            0x7E00_02F2u32,
            0x7E02_0285,
            0xF800_1883,
            0x0000_0100,
            0xBF81_0000,
        ];
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 2,
            layout: vec![],
            used: vec![],
            io: StageIo::Ps {
                inputs: vec![],
                input_addr: 0,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let el = |name: &str, kind, comp| SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp,
            interp: 0,
            row: None,
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        };
        let osg1 =
            container::signature(&[el("SV_Depth", 17, 9), el("SV_StencilRef", 20, 5)], false);
        let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1)]);
        let c = Container::parse(&bytes).unwrap();
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let out = emit(&c, &native, &p, &st, &io, &res).unwrap();
        #[cfg(windows)]
        if let Ok(mut v) = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut out.dxil.clone()).unwrap();
        }
        let host = Container::parse(&out.dxil).unwrap();
        let sfi0 = host.part(FourCC::SFI0).unwrap().data;
        let features = u64::from_le_bytes(sfi0.try_into().unwrap());
        assert_ne!(features & 0x200, 0, "SFI0 {features:#x}: no StencilRef");
    }

    #[test]
    fn early_depth_is_given_where_the_console_tests_before_the_program() {
        let el = |kind| SigElement {
            name: "X".into(),
            index: 0,
            kind,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        };
        let target = [el(16)];
        let glass = 0x1450;
        assert_eq!(early_depth_of(glass, &target, true), EarlyDepth::Given);
        assert_eq!(early_depth_of(glass, &target, false), EarlyDepth::Off);
        assert_eq!(early_depth_of(0x50, &target, true), EarlyDepth::NotAsked);
        assert_eq!(early_depth_of(0, &target, true), EarlyDepth::NotAsked);
        for flag in [1, 2, 4, 1 << 8] {
            assert_eq!(early_depth_of(glass | flag, &target, true), EarlyDepth::Exports);
        }
        for kind in [14, 17, 18, 19, 20] {
            assert_eq!(early_depth_of(glass, &[el(16), el(kind)], true), EarlyDepth::Exports);
        }
    }

    #[test]
    fn the_consoles_early_depth_test_is_declared_with_the_switch() {
        let translate = |db_shader_control: u32, on: bool| {
            EARLY_DEPTH_FOR_TESTS.with(|c| c.set(Some(on)));
            let words = [
                0x7E00_02F2u32,
                0xF800_180F,
                0x0000_0000,
                0xBF81_0000,
            ];
            let native = NativeProgram {
                stage: HwStage::Ps,
                wave64: false,
                vgprs: 1,
                layout: vec![],
                used: vec![],
                io: StageIo::Ps {
                    inputs: vec![],
                    input_addr: 0,
                    db_shader_control,
                    patches: vec![],
                },
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let target = SigElement {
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
            let osg1 = container::signature(&[target], false);
            let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1)]);
            let c = Container::parse(&bytes).unwrap();
            let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
            let st = structure::structure(&p).unwrap();
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = io::raise(&p, &native).unwrap();
            let outputs = signature(c.part(FourCC::OSG1).unwrap().data).unwrap();
            let lowered = lower::lower(&lower::Parts {
                native: &native,
                p: &p,
                st: &st,
                io: &io,
                res: &res,
                inputs: vec![],
                outputs,
                prims: vec![],
                mesh_stride: 0,
            })
            .unwrap();
            let before = early_depth_counts();
            let out = emit(&c, &native, &p, &st, &io, &res).unwrap();
            let after = early_depth_counts();
            EARLY_DEPTH_FOR_TESTS.with(|c| c.set(None));
            (lowered.early_depth, out.dxil, before, after)
        };
        let (given, dxil, before, after) = translate(0x1450, true);
        assert!(given, "asked for and switched on: declared");
        assert!(after[0] > before[0], "counted as given");
        let (off, _, before, after) = translate(0x1450, false);
        assert!(!off, "switched off: the late test, as before");
        assert!(after[1] > before[1], "counted as left late");
        let (late, _, _, _) = translate(0, true);
        assert!(!late, "the console tests after the program: the late test");
        let (mask_on, mask_dxil, _, _) = translate(0x1150, true);
        let (mask_off, off_dxil, _, _) = translate(0x1150, false);
        assert!(!mask_on && !mask_off, "a coverage export must never force the early test");
        assert_eq!(mask_dxil, off_dxil, "coverage-export translation changed with the switch");
        #[cfg(windows)]
        match super::validator::Validator::load(super::validator::Validator::default_path().as_deref()) {
            Ok(mut v) => {
                v.validate(&mut dxil.clone()).expect("DXIL validation for the early glass shader");
                v.validate(&mut mask_dxil.clone()).expect("DXIL validation for the mask-export case");
            }
            Err(error) if std::env::var_os("LEILA_DXIL").is_some() => {
                panic!("explicitly requested DXIL validator failed to load: {error}");
            }
            Err(_) => {}
        }
        let _ = dxil;
    }

    #[test]
    fn an_ordered_section_uses_rasterizer_ordered_views() {
        let section = [
            0xBE82_0300u32,
            0xBE83_0380,
            0xF40C_0201,
            0xFA00_0000,
            0x9390_FF01,
            0x0002_001C,
            0x9391_FF01,
            0x000A_0000,
            0x8F10_8110,
            0x9392_FF01,
            0x000A_0010,
            0xBE91_0711,
            0x9013_9F01,
            0x8810_8110,
            0x8112_1112,
            0xBF06_8013,
            0xB990_1019,
            0x8514_807E,
            0x8115_11EF,
            0xBF08_1215,
            0x8516_807E,
            0x8814_1614,
            0x876A_147E,
            0xBF87_0004,
            0xBF8E_FFFF,
            0x8115_11EF,
            0xBF0A_1512,
            0xBF84_FFFC,
            0x7E00_0280,
            0x7E02_0280,
            0xF000_3F88,
            0x0002_0200,
            0x0604_04F2,
            0xF020_3F08,
            0x0002_0200,
            0xBEFC_0380,
            0xBF90_0007,
        ];
        let end = [
            0xF800_180Fu32,
            0x0202_0202,
            0xBF81_0000,
        ];
        let after = [0xF020_3F08u32, 0x0002_0200];
        let lower = |words: Vec<u32>| {
            let native = NativeProgram {
                stage: HwStage::Ps,
                wave64: false,
                vgprs: 8,
                layout: vec![crate::native::RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                }],
                used: vec![crate::native::UsedResource {
                    kind: crate::native::ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 4,
                    dwords: 8,
                    user_data: 0,
                    slot: 0,
                }],
                io: StageIo::Ps {
                    inputs: vec![],
                    input_addr: 0,
                    db_shader_control: 0,
                    patches: vec![],
                },
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let target = SigElement {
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
            let osg1 = container::signature(&[target], false);
            let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1)]);
            let c = Container::parse(&bytes).unwrap();
            let p = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
            let st = structure::structure(&p)?;
            let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
            let io = io::raise(&p, &native)?;
            let out = emit(&c, &native, &p, &st, &io, &res)?;
            #[cfg(windows)]
            if let Ok(mut v) = super::validator::Validator::load(
                super::validator::Validator::default_path().as_deref(),
            ) {
                v.validate(&mut out.dxil.clone()).unwrap();
            }
            let host = Container::parse(&out.dxil).unwrap();
            let sfi0 = host.part(FourCC::SFI0).unwrap().data;
            Ok::<u64, ShaderError>(u64::from_le_bytes(sfi0.try_into().unwrap()))
        };
        let features = lower([&section[..], &end].concat()).unwrap();
        assert_ne!(features & 0x1000, 0, "SFI0 {features:#x}: no ROVs");
        lower([&section[..], &after, &end].concat()).unwrap();
        let plain = [&section[..4], &section[28..35], &end].concat();
        let features = lower(plain).unwrap();
        assert_eq!(features & 0x1000, 0, "SFI0 {features:#x}: ROVs");
        let mut unmarked = [&section[..], &end].concat();
        unmarked.remove(16);
        assert!(lower(unmarked).is_err());
    }

    #[test]
    fn immediate_sampler_slots_distinguish_comparison_uses() {
        let words = [
            0xBE81_0380u32,
            0xF40C_0000,
            0xFA00_0000,
            0xBE88_0380,
            0xBE89_0380,
            0xBE8A_0380,
            0xBE8B_0380,
            0x7E00_02F0,
            0x7E02_02F0,
            0x7E04_02F0,
            0xBF8C_0070,
            0xF080_0108,
            0x0040_0301,
            0xF0A0_0108,
            0x0040_0400,
            0xF0BC_0108,
            0x0040_0500,
            0xF080_0108,
            0x0040_0601,
            0xBF8C_3F70,
            0xF800_180F,
            0x0605_0403,
            0xBF81_0000,
        ];
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 7,
            layout: vec![crate::native::RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![crate::native::UsedResource {
                kind: crate::native::ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Ps {
                inputs: vec![],
                input_addr: 0,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let output = SigElement {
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
        let osg1 = container::signature(&[output], false);
        let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1)]);
        let c = Container::parse(&bytes).unwrap();
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let out = emit(&c, &native, &p, &st, &io, &res).unwrap();

        let sampler = StaticSampler::from_words([0; 4]);
        let comparison = StaticSampler {
            filter: sampler.filter | 0x80,
            ..sampler
        };
        assert_eq!(out.samplers, [[0; 4]; 2]);
        assert_eq!(out.static_samplers, [sampler, comparison]);
        #[cfg(windows)]
        if let Some(path) = super::validator::Validator::default_path() {
            let mut v = super::validator::Validator::load(Some(&path)).unwrap();
            v.validate(&mut out.dxil.clone()).unwrap();
        }
    }

    #[test]
    fn calculate_lod_on_array_textures_validates() {
        for dim in [4u32, 5] {
            let words = [
                0xBE81_0380u32,
                0xF40C_0000,
                0xFA00_0000,
                0xBE88_0380,
                0xBE89_0380,
                0xBE8A_0380,
                0xBE8B_0380,
                0x7E00_02F0,
                0x7E02_02F0,
                0x7E04_02F0,
                0xBF8C_0070,
                0xF180_0300 | (dim << 3),
                0x0040_0300,
                0xBF8C_3F70,
                0xF800_180F,
                0x0403_0403,
                0xBF81_0000,
            ];
            let native = NativeProgram {
                stage: HwStage::Ps,
                wave64: false,
                vgprs: 5,
                layout: vec![crate::native::RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                }],
                used: vec![crate::native::UsedResource {
                    kind: crate::native::ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 8,
                    user_data: 0,
                    slot: 0,
                }],
                io: StageIo::Ps {
                    inputs: vec![],
                    input_addr: 0,
                    db_shader_control: 0,
                    patches: vec![],
                },
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let output = SigElement {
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
            let osg1 = container::signature(&[output], false);
            let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1)]);
            let c = Container::parse(&bytes).unwrap();
            let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
            let st = structure::structure(&p).unwrap();
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = io::raise(&p, &native).unwrap();
            let out = emit(&c, &native, &p, &st, &io, &res).unwrap();
            #[cfg(windows)]
            if let Some(path) = super::validator::Validator::default_path() {
                let mut v = super::validator::Validator::load(Some(&path)).unwrap();
                v.validate(&mut out.dxil.clone())
                    .unwrap_or_else(|e| panic!("dim={dim}: {e}"));
            }
        }
    }

    #[test]
    fn an_exec_high_write_does_not_overflow_the_stack() {
        let words = [0xBEFF_0380u32, 0x7E02_0300, 0xBF81_0000];
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 2,
            layout: vec![],
            used: vec![],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 0,
                threads: [64, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let container = crate::dxbc::build(&[]);
        let c = Container::parse(&container).unwrap();
        if let Err(e) = emit(&c, &native, &p, &st, &io, &res) {
            assert!(e.to_string().contains("its own value"), "{e}");
        }
    }

    fn stores_v1(body: &[u32]) -> Result<(), ShaderError> {
        use crate::native::RootParam;
        use crate::{ResourceType, RootType, UsedResource};
        let mut words = vec![0xBE81_0380, 0xF408_0200, 0xFA00_0000];
        words.extend_from_slice(body);
        words.extend_from_slice(&[0x3406_0082, 0xE070_1000, 0x8002_0103, 0xBF81_0000]);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 4,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2,
                threads: [64, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, None).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let st = structure::structure(&p).unwrap();
        let container = crate::dxbc::build(&[]);
        let c = Container::parse(&container).unwrap();
        emit(&c, &native, &p, &st, &io, &res).map(|_| ())
    }

    #[test]
    fn a_mask_whose_high_dword_is_rewritten_is_refused() {
        let select = [0x7D84_0080, 0x7E04_028B, 0x0202_0480];
        let carry = [0x7D84_0080, 0x7E04_028B, 0x5002_0480];
        let mov = [0x7E02_0287];
        for body in [&select[..], &carry, &mov] {
            stores_v1(body).unwrap();
        }
        let select_hi = [0x7D84_0080, 0xBEEB_0380, 0x7E04_028B, 0x0202_0480];
        let carry_hi = [0x7D84_0080, 0xBEEB_0380, 0x7E04_028B, 0x5002_0480];
        let exec_hi = [0xBEFF_0380, 0x7E02_0287];
        let exec_hi_saved = [0xBE82_047E, 0xBEFF_0380, 0x7E02_0287];
        for body in [&select_hi[..], &carry_hi, &exec_hi, &exec_hi_saved] {
            assert!(stores_v1(body).is_err(), "{body:x?}");
        }
    }

    #[test]
    fn a_backward_permute_reads_the_lane_its_address_names() {
        stores_v1(&[0x7E04_028B, 0xDACC_0000, 0x0100_0200]).unwrap();
    }

    #[test]
    fn a_carry_in_from_a_divergent_join_is_refused() {
        let body = [
            0x7E04_028B,
            0x7D84_0080,
            0xBE82_376A,
            0xBF88_0001,
            0x7D84_0081,
            0x88FE_027E,
            0x5002_0480,
        ];
        let e = stores_v1(&body).unwrap_err().to_string();
        assert!(e.contains("a carry-in from an untracked mask"), "{e}");
    }

    #[cfg(windows)]
    fn constant_color() -> Vec<u8> {
        let mut s = Shader::new(true);
        s.outputs.push(SigElement {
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
        });
        let b = s.entry;
        for (c, v) in [1.0f32, 0.5, 0.25, 1.0].into_iter().enumerate() {
            let args = [
                s.m.i32(0),
                s.m.i32(0),
                s.m.i8(c as u8),
                s.m.f32(v.to_bits()),
            ];
            s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
        }
        s.m.terminate(b, super::bitcode::Term::Ret);
        s.finish()
    }

    #[test]
    #[cfg(windows)]
    fn stub_pipeline_is_created() {
        let host = match super::host::Host::new(false) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 device ({e}); skipped");
                return;
            }
        };
        let ps = super::HostShader {
            ray_queries: Default::default(),
            stage: crate::HwStage::Ps,
            dxil: constant_color(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
        };
        let file = |var: &str, stage| {
            std::env::var(var).ok().map(|p| super::HostShader {
                ray_queries: Default::default(),
                stage,
                dxil: std::fs::read(p).unwrap(),
                user_data: Vec::new(),
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                root_indexed_views: Vec::new(),
            })
        };
        let ps = file("LEILA_REF_PS", crate::HwStage::Ps).unwrap_or(ps);
        let vs = file("LEILA_REF_VS", crate::HwStage::Vs)
            .unwrap_or_else(|| super::host::stub_vs(&ps).unwrap());
        if let Ok(mut v) = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut vs.dxil.clone()).unwrap();
        }
        host.pipeline(&vs, &ps).unwrap();
        let mut wrong = ps.dxil[4..20].to_vec();
        wrong[0] ^= 1;
        for digest in [&[0u8; 16][..], &wrong] {
            let mut other = ps.clone();
            other.dxil[4..20].copy_from_slice(digest);
            assert!(
                host.pipeline(&vs, &other).is_err(),
                "digest {digest:02x?} accepted"
            );
        }
    }

    #[test]
    #[cfg(windows)]
    fn constant_color_validates() {
        let mut c = constant_color();
        let path = super::validator::Validator::default_path();
        let Ok(mut v) = super::validator::Validator::load(path.as_deref()) else {
            eprintln!("no dxil.dll; skipped");
            return;
        };
        let ours = c[4..20].to_vec();
        v.validate(&mut c).unwrap();
        assert_eq!(c[4..20], ours[..], "our hash differs from the validator's");
    }

    fn emit_native(words: &[u32], input_addr: u32) -> NativeProgram {
        NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 4,
            layout: vec![],
            used: vec![],
            io: StageIo::Ps {
                inputs: vec![],
                input_addr,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    #[test]
    #[cfg(windows)]
    fn quad_neighbours_at_a_triangles_edge_are_read() {
        use super::host::{Draw, Host, Root};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_SHADER_VISIBILITY_MESH, D3D12_SHADER_VISIBILITY_PIXEL,
        };
        let _one = super::valu_tests::ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let swizzle = |dst: u32, src: u32, pattern: u32| {
            [
                0xD800_0000 | 0x35 << 18 | 0x8000 | pattern,
                dst << 24 | src,
            ]
        };
        let mut words = vec![0xBEFC_0380u32];
        words.extend(swizzle(4, 2, 0xB1));
        words.extend(swizzle(5, 3, 0x4E));
        words.extend(swizzle(6, 2, 0xA0));
        words.extend([
            0x0808_0504,
            0x080A_0705,
            0x080C_0506,
            0xF800_180F,
            0x0302_0504,
            0xBF81_0000,
        ]);
        let _ = 6;
        let mut native = emit_native(&words, 1 << 1 | 1 << 8 | 1 << 9);
        native.vgprs = 8;
        let out = SigElement {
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
        let position = SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 3,
            half: false,
        };
        let isg1 = container::signature(&[position], true);
        let osg1 = container::signature(&[out], false);
        let bytes = crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)]);
        let c = Container::parse(&bytes).unwrap();
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let ps = emit(&c, &native, &p, &st, &io, &res).unwrap();
        if let Some(path) = super::validator::Validator::default_path() {
            let mut v = super::validator::Validator::load(Some(&path)).unwrap();
            v.validate(&mut ps.dxil.clone()).unwrap();
        }
        let ms = triangle_mesh_to(TRIANGLE, 1.3).unwrap();
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let Ok(host) = Host::new(warp) else {
                continue;
            };
            let Ok(root) = host.root_signature_for(&[
                (&ms, D3D12_SHADER_VISIBILITY_MESH),
                (&ps, D3D12_SHADER_VISIBILITY_PIXEL),
            ]) else {
                continue;
            };
            let Ok(pso) = host.mesh_pipeline_with(&root, &ms.dxil, &ps.dxil) else {
                eprintln!("no mesh pipeline on {label}; skipped");
                continue;
            };
            let texels = host
                .draw(
                    &root,
                    &pso,
                    &Draw {
                        roots: vec![(0, Root::Constants(vec![0])), (1, Root::Constants(vec![0]))],
                        textures: &[],
                        samplers: &[],
                        vertices: &[],
                        stride: 0,
                        size: (16, 16),
                        mesh_groups: 1,
                    },
                )
                .unwrap_or_else(|e| panic!("{label}: draw: {e}"));
            let lit: Vec<(usize, &[f32; 4])> = texels.iter().enumerate().filter(|t| t.1[2] != 0.0).collect();
            assert!((20..240).contains(&lit.len()), "{label}: {} texels lit", lit.len());
            let bad: Vec<_> = lit
                .iter()
                .filter(|(n, t)| {
                    let x = if n % 2 == 0 { 1.0 } else { -1.0 };
                    let y = if n / 16 % 2 == 0 { 1.0 } else { -1.0 };
                    (t[0], t[1]) != (x, y)
                })
                .collect();
            assert!(bad.is_empty(), "{label}: {} of {} texels: {:?}", bad.len(), lit.len(), bad[0]);
        }
    }

    #[test]
    #[cfg(windows)]
    fn a_pixel_mask_draws_only_its_pixels_of_each_quad() {
        use super::host::{Draw, Host, Root};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_SHADER_VISIBILITY_MESH, D3D12_SHADER_VISIBILITY_PIXEL,
        };
        let _one = super::valu_tests::ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let out = SigElement {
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
        let position = SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 3,
            half: false,
        };
        let words = [
            0x7E00_02F2u32,
            0x7E02_02F2,
            0x7E04_02F2,
            0x7E06_02F2,
            0xF800_180F,
            0x0302_0100,
            0xBF81_0000,
        ];
        let translate = |inputs: &[SigElement], input_addr: u32, masked: bool| {
            let native = emit_native(&words, input_addr);
            let isg1 = container::signature(inputs, true);
            let osg1 = container::signature(std::slice::from_ref(&out), false);
            let bytes = crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)]);
            let c = Container::parse(&bytes).unwrap();
            let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
            let st = structure::structure(&p).unwrap();
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = io::raise(&p, &native).unwrap();
            let run = || emit(&c, &native, &p, &st, &io, &res);
            let ps = if masked { with_pixel_mask(run) } else { run() }.unwrap();
            if let Some(path) = super::validator::Validator::default_path() {
                let mut v = super::validator::Validator::load(Some(&path)).unwrap();
                v.validate(&mut ps.dxil.clone()).unwrap();
            }
            ps
        };
        let ms = triangle_mesh(TRIANGLE).unwrap();
        let mut ran = false;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let Ok(host) = Host::new(warp) else {
                continue;
            };
            for (signature, inputs, input_addr) in [
                ("with SV_Position", vec![position.clone()], 1 << 1 | 1 << 8 | 1 << 9),
                ("without SV_Position", vec![], 1 << 1),
            ] {
                let mut lit_by_mask = Vec::new();
                for (mask, masked) in [(0xf, false), (0b0110, true), (0b1001, true), (0b0001, true), (0b1110, true), (0, true)] {
                    let ps = translate(&inputs, input_addr, masked);
                    let word = ps
                        .user_data
                        .iter()
                        .find(|u| u.root == RootType::Other(USER_PIXEL_MASK));
                    assert_eq!(word.is_some(), masked, "{label} {signature}: the mask's dword");
                    let mut data = vec![0; ps.user_data_dwords().max(1) as usize];
                    if let Some(u) = word {
                        data[u.index as usize] = mask;
                    }
                    let Ok(root) = host.root_signature_for(&[
                        (&ms, D3D12_SHADER_VISIBILITY_MESH),
                        (&ps, D3D12_SHADER_VISIBILITY_PIXEL),
                    ]) else {
                        continue;
                    };
                    let pso = match host.mesh_pipeline_with(&root, &ms.dxil, &ps.dxil) {
                        Ok(pso) => pso,
                        Err(e) => panic!("{label} {signature} mask {mask:#06b}: pipeline: {e}"),
                    };
                    let texels = host
                        .draw(
                            &root,
                            &pso,
                            &Draw {
                                roots: vec![(0, Root::Constants(vec![0])), (1, Root::Constants(data))],
                                textures: &[],
                                samplers: &[],
                                vertices: &[],
                                stride: 0,
                                size: (16, 16),
                                mesh_groups: 1,
                            },
                        )
                        .unwrap_or_else(|e| panic!("{label}: draw: {e}"));
                    let lit: Vec<bool> = texels.iter().map(|t| t[0] != 0.0).collect();
                    for (n, &on) in lit.iter().enumerate() {
                        let (x, y) = (n % 16, n / 16);
                        let want = mask >> ((x & 1) | (y & 1) << 1) & 1 == 1;
                        assert_eq!(on, want, "{label} {signature} mask {mask:#06b}: pixel ({x}, {y})");
                    }
                    lit_by_mask.push((mask, lit));
                    ran = true;
                }
                for pair in [[0b0110, 0b1001], [0b0001, 0b1110]] {
                    let [a, b] = pair.map(|m| &lit_by_mask.iter().find(|l| l.0 == m).unwrap().1);
                    assert!(a.iter().zip(b).all(|(a, b)| a != b), "{label} {signature}: {pair:?}");
                }
            }
        }
        if !ran {
            eprintln!("no device with mesh shaders; skipped");
        }
    }

    const TRIANGLE: u32 = 1 << 10 | 2 << 20;
    const EDGE_FLAGS: u32 = 1 << 9 | 1 << 19 | 1 << 29;
    const CULL: u32 = 1 << 31;

    fn triangle_mesh(prim: u32) -> Result<HostShader, ShaderError> {
        triangle_mesh_to(prim, 4.0)
    }

    fn triangle_mesh_to(prim: u32, reach: f32) -> Result<HostShader, ShaderError> {
        let [x, y] = [reach.to_bits(), (reach / 2.0).to_bits()];
        let words = [
            0xD765_0001u32,
            0x0001_00C1,
            0x3604_0281,
            0x3606_0282,
            0x7E04_0D02,
            0x7E06_0D03,
            0x1008_04FF,
            x,
            0x0608_08F3,
            0x100A_06FF,
            y,
            0x060A_0AF3,
            0x7E0C_02F0,
            0x7E0E_02F2,
            0x7E12_02FF,
            prim,
            0xF800_0941,
            0x0000_0009,
            0xF800_08CF,
            0x0706_0504,
            0xBF81_0000,
        ];
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 10,
            layout: vec![],
            used: vec![],
            io: StageIo::Ms(crate::native::MeshIo {
                outputs: vec![],
                clip_cntl: 0,
                threads: 32,
                max_vertices: 32,
                max_primitives: 32,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let position = SigElement {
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
        };
        let osg1 = container::signature(&[position], false);
        let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1)]);
        let c = Container::parse(&bytes)?;
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
        let st = structure::structure(&p)?;
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
        let io = io::raise(&p, &native)?;
        emit(&c, &native, &p, &st, &io, &res)
    }

    #[test]
    fn mesh_stride_multiplies_psv_thread_dimensions_and_applies_output_maxima() {
        let psv = |info_size: u32, threads: Option<[u32; 3]>| {
            let mut out = vec![0u8; 4 + info_size as usize];
            out[0..4].copy_from_slice(&info_size.to_le_bytes());
            if let Some(dims) = threads {
                for (k, n) in dims.into_iter().enumerate() {
                    out[4 + 36 + 4 * k..4 + 40 + 4 * k].copy_from_slice(&n.to_le_bytes());
                }
            }
            out
        };
        let stride = |psv0: Option<&[u8]>, threads, max_vertices, max_primitives, wave64| {
            let parts: Vec<(FourCC, &[u8])> = psv0.map(|d| (FourCC::PSV0, d)).into_iter().collect();
            let bytes = crate::dxbc::build(&parts);
            let c = Container::parse(&bytes).unwrap();
            let ms = crate::native::MeshIo {
                outputs: vec![],
                clip_cntl: 0,
                threads,
                max_vertices,
                max_primitives,
                topology: 2,
                lds_bytes: 0,
            };
            super::mesh_stride(&c, &ms, wave64)
        };

        assert_eq!(stride(Some(&psv(48, Some([24, 1, 1]))), 32, 16, 16, false), 24);
        assert_eq!(stride(Some(&psv(48, Some([8, 8, 1]))), 64, 32, 32, false), 64);
        assert_eq!(stride(Some(&psv(52, Some([4, 4, 4]))), 64, 16, 16, false), 64);
        assert_eq!(stride(Some(&psv(48, Some([1, 1, 128]))), 128, 3, 1, false), 128);
        assert_eq!(stride(Some(&psv(48, Some([8, 4, 1]))), 32, 64, 128, false), 128);
        assert_eq!(stride(None, 24, 16, 16, false), 32);
        assert_eq!(stride(None, 24, 16, 16, true), 64);
        assert_eq!(stride(None, 64, 128, 256, false), 256);
        assert_eq!(stride(Some(&psv(36, None)), 64, 128, 32, false), 128);
        assert_eq!(stride(Some(&psv(48, Some([0, 0, 0]))), 64, 16, 16, false), 64);
        assert_eq!(stride(Some(&psv(48, Some([0, 0, 0]))), 64, 128, 32, false), 128);
        assert_eq!(
            stride(Some(&psv(48, Some([u32::MAX, 2, 1]))), 64, 128, 32, false),
            128
        );
    }

    #[cfg(windows)]
    fn group_one_stride64_mesh(
        ms: crate::native::MeshIo,
        psv0: Option<&[u8]>,
    ) -> Result<HostShader, ShaderError> {
        let body = [
            0x7E04_0505u32,
            0x9002_8602,
            0xBF06_8102,
            0x8500_FF80,
            CULL,
            0x8800_FF00,
            TRIANGLE,
            0xD765_0001,
            0x0001_00C1,
            0x3604_0281,
            0x3606_0282,
            0x7E04_0D02,
            0x7E06_0D03,
            0x1008_04F6,
            0x0608_08F3,
            0x100A_06F4,
            0x060A_0AF3,
            0x7E0C_02F0,
            0x7E0E_02F2,
            0x7E12_0200,
            0xF800_0941,
            0x0000_0009,
            0xF800_08CF,
            0x0706_0504,
        ];
        let mut words = Vec::new();
        if ms.threads > 32 {
            words.extend([
                0x9001_9803,
                0xBF06_8001,
                0xBF84_0000 | body.len() as u32,
            ]);
        }
        words.extend(body);
        words.push(0xBF81_0000);
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 10,
            layout: vec![],
            used: vec![],
            io: StageIo::Ms(ms),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let position = SigElement {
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
        };
        let osg1 = container::signature(&[position], false);
        let mut parts: Vec<(FourCC, &[u8])> = vec![(FourCC::OSG1, &osg1)];
        if let Some(psv) = psv0 {
            parts.push((FourCC::PSV0, psv));
        }
        let bytes = crate::dxbc::build(&parts);
        let c = Container::parse(&bytes)?;
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
        let st = structure::structure(&p)?;
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
        let io = io::raise(&p, &native)?;
        emit(&c, &native, &p, &st, &io, &res)
    }

    #[test]
    #[cfg(windows)]
    fn mesh_group_stride_handles_multidim_psv_and_output_maxima_fallback() {
        use super::host::{Draw, Host, Root};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_FEATURE_D3D12_OPTIONS7, D3D12_FEATURE_DATA_D3D12_OPTIONS7,
            D3D12_MESH_SHADER_TIER_NOT_SUPPORTED, D3D12_SHADER_VISIBILITY_MESH,
        };
        let psv_v2 = |threads: [u32; 3]| {
            let mut out = vec![0u8; 4 + 48];
            out[0..4].copy_from_slice(&48u32.to_le_bytes());
            for (k, n) in threads.into_iter().enumerate() {
                out[4 + 36 + 4 * k..4 + 40 + 4 * k].copy_from_slice(&n.to_le_bytes());
            }
            out
        };
        let psv_2d = psv_v2([8, 8, 1]);
        let psv_3d = psv_v2([4, 4, 4]);
        let cases: [(&str, crate::native::MeshIo, Option<&[u8]>); 3] = [
            (
                "2D [numthreads(8,8,1)]",
                crate::native::MeshIo {
                    outputs: vec![],
                    clip_cntl: 0,
                    threads: 64,
                    max_vertices: 32,
                    max_primitives: 32,
                    topology: 2,
                    lds_bytes: 0,
                },
                Some(&psv_2d),
            ),
            (
                "3D [numthreads(4,4,4)]",
                crate::native::MeshIo {
                    outputs: vec![],
                    clip_cntl: 0,
                    threads: 64,
                    max_vertices: 32,
                    max_primitives: 32,
                    topology: 2,
                    lds_bytes: 0,
                },
                Some(&psv_3d),
            ),
            (
                "no PSV0 with max_vertices=64 > threads=32",
                crate::native::MeshIo {
                    outputs: vec![],
                    clip_cntl: 0,
                    threads: 32,
                    max_vertices: 64,
                    max_primitives: 32,
                    topology: 2,
                    lds_bytes: 0,
                },
                None,
            ),
        ];

        let _one = super::valu_tests::ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut validator = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        )
        .ok();
        let shaders: Vec<(&str, HostShader)> = cases
            .into_iter()
            .map(|(name, ms, psv)| {
                let shader =
                    group_one_stride64_mesh(ms, psv).unwrap_or_else(|e| panic!("{name}: {e}"));
                if let Some(v) = validator.as_mut() {
                    v.validate(&mut shader.dxil.clone())
                        .unwrap_or_else(|e| panic!("{name}: validate: {e}"));
                }
                (name, shader)
            })
            .collect();

        let ps = constant_color();
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let Ok(host) = Host::new(warp) else {
                continue;
            };
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            let queried = unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS7,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
            };
            if queried.is_err() || options.MeshShaderTier == D3D12_MESH_SHADER_TIER_NOT_SUPPORTED {
                continue;
            }
            for (name, ms) in &shaders {
                let root = host
                    .root_signature_for(&[(ms, D3D12_SHADER_VISIBILITY_MESH)])
                    .unwrap();
                let pso = host
                    .mesh_pipeline_with(&root, &ms.dxil, &ps)
                    .unwrap_or_else(|e| panic!("{label} ({name}): mesh pipeline: {e}"));
                let texels = host
                    .draw(
                        &root,
                        &pso,
                        &Draw {
                            roots: vec![(0, Root::Constants(vec![0]))],
                            textures: &[],
                            samplers: &[],
                            vertices: &[],
                            stride: 0,
                            size: (16, 16),
                            mesh_groups: 2,
                        },
                    )
                    .unwrap_or_else(|e| panic!("{label} ({name}): draw: {e}"));
                let lit = texels.iter().filter(|t| t[3] != 0.0).count();
                assert!(
                    texels.iter().all(|t| *t == [1.0, 0.5, 0.25, 1.0]),
                    "{label} ({name}): expected group 1 to light all 256 texels, got {lit}"
                );
            }
            eprintln!("{label}: mesh group stride cases drew");
        }
        for (name, shader) in &shaders {
            if let Some(ir) = dump_dxil(&shader.dxil) {
                assert!(
                    ir.lines().any(|l| {
                        let t = l.trim_end();
                        (l.contains("mul i32") && t.ends_with(", 64"))
                            || (l.contains("shl i32") && t.ends_with(", 6"))
                    }),
                    "{name}: expected stride-64 scaling (`mul i32 ..., 64` or `shl i32 ..., 6`) in DXIL:\n{ir}"
                );
            }
        }
    }

    #[test]
    fn primitive_export_indices_drop_the_edge_flags() {
        #[cfg(windows)]
        let mut validator = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        )
        .ok();
        for prim in [
            TRIANGLE,
            TRIANGLE | EDGE_FLAGS,
            TRIANGLE | EDGE_FLAGS | CULL,
        ] {
            let ms = triangle_mesh(prim).unwrap_or_else(|e| panic!("{prim:#x}: {e}"));
            #[cfg(windows)]
            if let Some(v) = validator.as_mut() {
                v.validate(&mut ms.dxil.clone())
                    .unwrap_or_else(|e| panic!("{prim:#x}: {e}"));
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn edge_flagged_triangles_draw_as_unflagged_ones() {
        use super::host::{Draw, Host, Root};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_FEATURE_D3D12_OPTIONS7, D3D12_FEATURE_DATA_D3D12_OPTIONS7,
            D3D12_MESH_SHADER_TIER_NOT_SUPPORTED, D3D12_SHADER_VISIBILITY_MESH,
        };
        let _one = super::valu_tests::ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let ps = constant_color();
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let Ok(host) = Host::new(warp) else {
                eprintln!("no SM 6.6 {label} device; skipped");
                continue;
            };
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            let queried = unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS7,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
            };
            if queried.is_err() || options.MeshShaderTier == D3D12_MESH_SHADER_TIER_NOT_SUPPORTED {
                eprintln!("no mesh shaders on the {label} device; skipped");
                continue;
            }
            for (prim, culled) in [
                (TRIANGLE, false),
                (TRIANGLE | EDGE_FLAGS, false),
                (TRIANGLE | EDGE_FLAGS | CULL, true),
            ] {
                let ms = triangle_mesh(prim).unwrap();
                let root = host
                    .root_signature_for(&[(&ms, D3D12_SHADER_VISIBILITY_MESH)])
                    .unwrap();
                let pso = host
                    .mesh_pipeline_with(&root, &ms.dxil, &ps)
                    .unwrap_or_else(|e| panic!("{label}: mesh pipeline: {e}"));
                let texels = host
                    .draw(
                        &root,
                        &pso,
                        &Draw {
                            roots: vec![(0, Root::Constants(vec![0]))],
                            textures: &[],
                            samplers: &[],
                            vertices: &[],
                            stride: 0,
                            size: (16, 16),
                            mesh_groups: 1,
                        },
                    )
                    .unwrap_or_else(|e| panic!("{label}: draw: {e}"));
                let lit = texels.iter().filter(|t| t[3] != 0.0).count();
                if culled {
                    assert_eq!(lit, 0, "{label}, {prim:#x}: a culled triangle lit texels");
                    continue;
                }
                assert!(
                    texels.iter().all(|t| *t == [1.0, 0.5, 0.25, 1.0]),
                    "{label}, {prim:#x}: {lit} of 256 texels lit"
                );
            }
            eprintln!("{label}: edge-flagged triangles drew");
            ran += 1;
        }
        if ran == 0 {
            eprintln!("no device with mesh shaders; skipped");
        }
    }

    #[test]
    fn sample_interpolated_inputs_set_psv_sample_frequency() {
        let words = [
            0xC808_0000u32,
            0xC809_0001,
            0xF800_180F,
            0x0202_0202,
            0xBF81_0000,
        ];
        let psv_of = |input_addr: u32| {
            let native = super::NativeProgram {
                stage: super::HwStage::Ps,
                wave64: false,
                vgprs: 4,
                layout: vec![],
                used: vec![],
                io: crate::native::StageIo::Ps {
                    inputs: vec![crate::native::PsInput {
                        usage: crate::native::Usage::Generic,
                        row: 0,
                        mask: 0b1111,
                        attr: 0,
                        flat: false,
                        fp16: false,
                        pack2: false,
                        row2: 0,
                    }],
                    input_addr,
                    db_shader_control: 0,
                    patches: vec![],
                },
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let el = |name: &str, kind, usage| SigElement {
                name: name.into(),
                index: 0,
                kind,
                comp: 9,
                interp: 0,
                row: Some(0),
                col: 0,
                cols: 4,
                usage,
                half: false,
            };
            let isg1 = super::container::signature(&[el("TEXCOORD", 0, 0)], true);
            let osg1 = super::container::signature(&[el("SV_Target", 16, 15)], false);
            let bytes =
                crate::dxbc::build(&[(super::FourCC::ISG1, &isg1), (super::FourCC::OSG1, &osg1)]);
            let c = super::Container::parse(&bytes).unwrap();
            let p = crate::ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
            let st = crate::structure::structure(&p).unwrap();
            let res =
                crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = crate::io::raise(&p, &native).unwrap();
            let out = super::emit(&c, &native, &p, &st, &io, &res).unwrap();
            #[cfg(windows)]
            if let Ok(mut v) = super::validator::Validator::load(
                super::validator::Validator::default_path().as_deref(),
            ) {
                v.validate(&mut out.dxil.clone()).unwrap();
            }
            let host = super::Container::parse(&out.dxil).unwrap();
            host.part(super::FourCC::PSV0).unwrap().data.to_vec()
        };
        let center = psv_of(1 << 1);
        assert_eq!(center[4 + 1], 0, "center interpolation is per pixel");
        let sample = psv_of(1 << 0);
        assert_eq!(sample[4 + 1], 1, "PSInfo.SampleFrequency");
    }

    #[test]
    fn reading_a_channel_below_an_input_element_does_not_underflow() {
        let words = [0xC80E_0202u32, 0xBF81_0000];
        let native = super::NativeProgram {
            stage: super::HwStage::Ps,
            wave64: false,
            vgprs: 4,
            layout: vec![],
            used: vec![],
            io: crate::native::StageIo::Ps {
                inputs: vec![crate::native::PsInput {
                    usage: crate::native::Usage::Generic,
                    row: 0,
                    mask: 0b1000,
                    attr: 0,
                    flat: false,
                    fp16: false,
                    pack2: false,
                    row2: 0,
                }],
                input_addr: 0,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let w_only = SigElement {
            name: "TEXCOORD".into(),
            index: 0,
            kind: 0,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 3,
            cols: 1,
            usage: 0,
            half: false,
        };
        let isg1 = super::container::signature(&[w_only], true);
        let bytes = crate::dxbc::build(&[(super::FourCC::ISG1, &isg1)]);
        let c = super::Container::parse(&bytes).unwrap();
        let p = crate::ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
        let st = crate::structure::structure(&p).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = crate::io::raise(&p, &native).unwrap();
        let _ = super::emit(&c, &native, &p, &st, &io, &res);
    }

    #[test]
    #[cfg(windows)]
    fn scalar_buffer_loads_read_the_same_dwords_one_call_or_four() {
        const LOADS: [(u32, u32); 3] = [(16, 8), (24, 4), (32, 16)];
        let mut words: Vec<u32> = vec![
            0xBE85_0380,
            0xF408_0202,
            0xFA00_0000,
            0xF408_0302,
            0xFA00_0020,
            0xF42C_0404,
            0x0000_0000,
            0xF428_0604,
            0xFA00_0008,
            0xF430_0804,
            0x0200_0004,
        ];
        let mut out_dword = 0u32;
        for (first, n) in LOADS {
            for k in 0..n {
                words.push(0x7E00_0000 | 1 << 17 | 0x001 << 9 | (first + k));
                words.push(0x38 << 26 | 0x1C << 18 | (4 * out_dword));
                words.push(0x80 << 24 | (12 >> 2) << 16 | 1 << 8);
                out_dword += 1;
            }
        }
        words.push(0xBF81_0000);
        let table = |kind, at| crate::UsedResource {
            kind,
            root: crate::RootType::Table,
            table_offset_dwords: at,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let native = super::NativeProgram {
            stage: super::HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![
                crate::RootParam {
                    root: crate::RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                crate::RootParam {
                    root: crate::RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![table(crate::ResourceType::Srv, 0), table(crate::ResourceType::Uav, 8)],
            io: crate::native::StageIo::Cs(crate::native::ComputeIo {
                rsrc2: 5 << 1,
                threads: [1, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = crate::ir::build(&native.code, native.wave64, native.vgprs).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, None).unwrap();
        let io = crate::io::raise(&p, &native).unwrap();
        let st = crate::structure::structure(&p).unwrap();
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
        })
        .unwrap();
        let wide = shader_opt() & super::bitcode::opt::WIDE != 0;
        let mut dxil = l.dxil;
        if let Ok(mut v) = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut dxil).unwrap();
        }
        let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(host) = super::host::Host::new(true) else {
            eprintln!("no software adapter; the dispatch is skipped");
            return;
        };
        let cs = super::HostShader {
            ray_queries: Default::default(),
            stage: super::HwStage::Cs,
            dxil,
            user_data: l.user_data,
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: l.root_cbvs,
            root_srvs: l.root_srvs,
            root_uavs: l.root_uavs,
            root_indexed_views: Vec::new(),
        };
        let (root, pso) = host.compute_pipeline(&cs).unwrap();
        let data: Vec<u32> = (0..12u32).map(|i| 0x1111_1111u32.wrapping_mul(i + 1) ^ 0x8000_0000).collect();
        let dword = |byte: u64| -> u32 {
            if byte.is_multiple_of(4) && byte + 4 <= 4 * data.len() as u64 { data[(byte / 4) as usize] } else { 0 }
        };
        for (s0, s1) in [(0u32, 0u32), (16, 0), (24, 4), (40, 28), (48, 44), (8, 12)] {
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &super::host::Dispatch {
                        roots: vec![(0, super::host::Root::Constants(vec![s0, s1, 0, 0, 0]))],
                        views: &[
                            super::host::View::Buffer {
                                data: &data,
                                stride: super::host::Stride::Raw,
                            },
                            super::host::View::RawUav(32),
                        ],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap();
            let starts = [u64::from(s0), 8, u64::from(s1) + 4];
            let mut want = Vec::new();
            for (&(_, n), start) in LOADS.iter().zip(starts) {
                want.extend((0..u64::from(n)).map(|k| dword(start + 4 * k)));
            }
            eprintln!("offsets {s0} and {s1}, four dwords a call: {wide}: {:x?}", &out[0][..28]);
            assert_eq!(out[0][..28], want[..], "offsets {s0} and {s1}, four dwords a call: {wide}");
        }
    }

    fn div_fixup_corner_fixture() -> super::lower::Lowered {
        let words: &[u32] = &[
            0xBE85_0380,
            0xF408_0202, 0xFA00_0000,
            0xF408_0302, 0xFA00_0020,
            0x340E_0084,
            0xE038_1000, 0x8002_0107,
            0xD55F_0001, 0x040E_0501,
            0x340E_0082,
            0xE070_1000, 0x8003_0107,
            0xBF81_0000,
        ];
        let native = super::NativeProgram {
            stage: super::HwStage::Cs,
            wave64: false,
            vgprs: 9,
            layout: vec![
                crate::RootParam {
                    root: crate::RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                crate::RootParam {
                    root: crate::RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![
                crate::UsedResource {
                    kind: crate::ResourceType::Srv,
                    root: crate::RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 4,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                crate::UsedResource {
                    kind: crate::ResourceType::Uav,
                    root: crate::RootType::Table,
                    table_offset_dwords: 8,
                    lower_bound: 0,
                    stride: 4,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
            ],
            io: crate::native::StageIo::Cs(crate::native::ComputeIo {
                rsrc2: 5 << 1,
                threads: [12, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = crate::ir::build(&native.code, native.wave64, native.vgprs).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, None).unwrap();
        let io = crate::io::raise(&p, &native).unwrap();
        let st = crate::structure::structure(&p).unwrap();
        super::lower::lower(&super::lower::Parts {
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
        .unwrap()
    }

    #[test]
    fn div_fixup_corner_program_lowers_without_gpu() {
        let l = div_fixup_corner_fixture();
        assert!(!l.dxil.is_empty());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires an explicitly available D3D12 adapter"]
    fn div_fixup_corner_program_executes_on_gpu() {
        let l = div_fixup_corner_fixture();
        let dxil = l.dxil;
        let host = super::host::Host::new(false).expect("D3D12 adapter required for this test");
        let cs = super::HostShader {
            ray_queries: Default::default(),
            stage: super::HwStage::Cs,
            dxil,
            user_data: l.user_data,
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: l.root_cbvs,
            root_srvs: l.root_srvs,
            root_uavs: l.root_uavs,
            root_indexed_views: Vec::new(),
        };
        let (root, pso) = host.compute_pipeline(&cs).unwrap();
        let cases: [(u32, u32, u32, u32); 12] = [
            (0x7fc00000, 0x3f800000, 0x00000000, 0x00000000),
            (0x7fc00000, 0xbf800000, 0x00000000, 0x80000000),
            (0x7fc00000, 0xbf800000, 0x80000000, 0x00000000),
            (0x7fc00000, 0x7f800000, 0x3f800000, 0x00000000),
            (0x7fc00000, 0xff800000, 0x40400000, 0x80000000),
            (0x7fc00000, 0x00000000, 0x3f800000, 0x7f800000),
            (0x7fc00000, 0x3f800000, 0x7f800000, 0x7f800000),
            (0x7fc00000, 0x3f800000, 0x3f800000, 0x7f800000),
            (0x7fc00000, 0x00000000, 0x00000000, 0xffc00000),
            (0x7fc00000, 0x7f800000, 0x7f800000, 0xffc00000),
            (0x40000000, 0x3f800000, 0x7fa00000, 0x7fe00000),
            (0x40000000, 0xffa00000, 0x3f800000, 0xffe00000),
        ];
        let inputs: Vec<u32> = cases.iter().flat_map(|&(q, d, n, _)| [q, d, n, 0]).collect();
        let out = host.dispatch(&root, &pso, &super::host::Dispatch {
            roots: vec![(0, super::host::Root::Constants(vec![0, 0, 0, 0, 0]))],
            views: &[
                super::host::View::Buffer { data: &inputs, stride: super::host::Stride::Raw },
                super::host::View::RawUav(64),
            ],
            samplers: &[], groups: [1, 1, 1],
        }).unwrap();
        for (i, case) in cases.iter().enumerate() {
            assert_eq!(out[0][i], case.3, "q={:#010x} den={:#010x} num={:#010x}", case.0, case.1, case.2);
        }
    }

    #[test]
    #[cfg(windows)]
    fn table_constant_buffers_read_as_raw_bytes_through_their_twins() {
        let mut words: Vec<u32> = vec![
            0xBE85_0380,
            0xF408_0202,
            0xFA00_0000,
            0xF408_0302,
            0xFA00_0020,
            0xF428_0404,
            0xFA00_0010,
            0xF420_0504,
            0x0000_0000,
        ];
        for (out, s) in (16..21u32).enumerate() {
            words.push(0x7E00_0000 | 1 << 17 | 0x001 << 9 | s);
            words.push(0x38 << 26 | 0x1C << 18 | (4 * out as u32));
            words.push(0x80 << 24 | (12 >> 2) << 16 | 1 << 8);
        }
        words.push(0xBF81_0000);
        let table = |kind, at| crate::UsedResource {
            kind,
            root: crate::RootType::Table,
            table_offset_dwords: at,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let native = super::NativeProgram {
            stage: super::HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![
                crate::RootParam {
                    root: crate::RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                crate::RootParam {
                    root: crate::RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![table(crate::ResourceType::Cbv, 0), table(crate::ResourceType::Uav, 8)],
            io: crate::native::StageIo::Cs(crate::native::ComputeIo {
                rsrc2: 5 << 1,
                threads: [1, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        const TWINS: u32 = 2;
        let lowered = |raw: bool| {
            super::shader::CONSTANTS_RAW_HERE.set(Some(raw));
            super::shader::RAW_VIEWS_HERE.set(Some(if raw { TWINS } else { 0 }));
            let p = crate::ir::build(&native.code, native.wave64, native.vgprs).unwrap();
            let res = crate::resource::track(&p, &native.layout, native.stage, None).unwrap();
            let io = crate::io::raise(&p, &native).unwrap();
            let st = crate::structure::structure(&p).unwrap();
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
            })
            .unwrap();
            super::shader::CONSTANTS_RAW_HERE.set(None);
            super::shader::RAW_VIEWS_HERE.set(None);
            l
        };
        let (before, after) = (lowered(false), lowered(true));
        assert_ne!(before.dxil, after.dxil, "the switch changes the translation");
        let data: Vec<u32> = (0..16u32).map(|i| 0x0101_0101u32.wrapping_mul(i + 3) ^ 0x4000_0000).collect();
        let other: Vec<u32> = vec![0xdead_beef; 64];
        let s0 = 8u32;
        let want: Vec<u32> = vec![data[4], data[5], data[6], data[7], data[(s0 / 4) as usize]];
        let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        for (raw, l) in [(false, before), (true, after)] {
            let mut dxil = l.dxil;
            if let Ok(mut v) = super::validator::Validator::load(
                super::validator::Validator::default_path().as_deref(),
            ) {
                v.validate(&mut dxil).unwrap();
            }
            let Ok(host) = super::host::Host::new(true) else {
                eprintln!("no software adapter; the dispatch is skipped");
                return;
            };
            let cs = super::HostShader {
                ray_queries: Default::default(),
                stage: super::HwStage::Cs,
                dxil,
                user_data: l.user_data,
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: l.root_cbvs,
                root_srvs: l.root_srvs,
                root_uavs: l.root_uavs,
                root_indexed_views: Vec::new(),
            };
            let (root, pso) = host.compute_pipeline(&cs).unwrap();
            let views: Vec<super::host::View> = if raw {
                vec![
                    super::host::View::Cbv(&other),
                    super::host::View::RawUav(8),
                    super::host::View::Buffer {
                        data: &data,
                        stride: super::host::Stride::Raw,
                    },
                    super::host::View::RawUav(8),
                ]
            } else {
                vec![super::host::View::Cbv(&data), super::host::View::RawUav(8)]
            };
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &super::host::Dispatch {
                        roots: vec![(0, super::host::Root::Constants(vec![s0, 0, 0, 0, 0]))],
                        views: &views,
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap();
            let got = out.iter().find(|o| o[..5].iter().any(|&w| w != 0)).map(|o| o[..5].to_vec());
            assert_eq!(got.as_deref(), Some(&want[..]), "switch {raw}: {out:x?}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn root_constant_buffers_become_root_srvs_when_constants_raw_is_on() {
        let mut words: Vec<u32> = vec![
            0xBE84_0300,
            0xBE85_0301,
            0xBE86_03C1,
            0xBE87_03FF,
            0x1101_4FAC,
            0xF428_0402,
            0xFA00_0010,
            0xBE88_0302,
            0xBE89_0380,
            0xF408_0304,
            0xFA00_0000,
        ];
        for (out, s) in (16..20u32).enumerate() {
            words.push(0x7E00_0000 | 1 << 17 | 0x001 << 9 | s);
            words.push(0x38 << 26 | 0x1C << 18 | (4 * out as u32));
            words.push(0x80 << 24 | (12 >> 2) << 16 | 1 << 8);
        }
        words.push(0xBF81_0000);
        let native = super::NativeProgram {
            stage: super::HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![
                crate::RootParam {
                    root: crate::RootType::Descriptor,
                    table_offset_dwords: 0,
                    sgprs: 2,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                crate::RootParam {
                    root: crate::RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 2,
                    slot: 1,
                },
            ],
            used: vec![
                crate::UsedResource {
                    kind: crate::ResourceType::Cbv,
                    root: crate::RootType::Descriptor,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 2,
                    user_data: 0,
                    slot: 0,
                },
                crate::UsedResource {
                    kind: crate::ResourceType::Uav,
                    root: crate::RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 4,
                    dwords: 4,
                    user_data: 2,
                    slot: 1,
                },
            ],
            io: crate::native::StageIo::Cs(crate::native::ComputeIo {
                rsrc2: 3 << 1,
                threads: [1, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let lowered = |raw: bool| {
            super::shader::CONSTANTS_RAW_HERE.set(Some(raw));
            let p = crate::ir::build(&native.code, native.wave64, native.vgprs).unwrap();
            let res = crate::resource::track(&p, &native.layout, native.stage, None).unwrap();
            let io = crate::io::raise(&p, &native).unwrap();
            let st = crate::structure::structure(&p).unwrap();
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
            })
            .unwrap();
            super::shader::CONSTANTS_RAW_HERE.set(None);
            l
        };
        let (before, after) = (lowered(false), lowered(true));
        assert_eq!(before.root_cbvs, vec![0]);
        let title_srvs = |slots: &[u8]| -> Vec<u8> {
            slots.iter().copied().filter(|&slot| slot != super::SLOT_TABLE_STRIDES).collect()
        };
        assert!(title_srvs(&before.root_srvs).is_empty());
        assert!(after.root_cbvs.is_empty());
        assert_eq!(title_srvs(&after.root_srvs), vec![0]);

        let data: Vec<u32> = (0..16u32).map(|i| 0x0202_0202u32.wrapping_mul(i + 5) ^ 0x3000_0000).collect();
        let want: Vec<u32> = data[4..8].to_vec();
        let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        for (raw, l) in [(false, before), (true, after)] {
            let mut dxil = l.dxil;
            if let Ok(mut v) = super::validator::Validator::load(
                super::validator::Validator::default_path().as_deref(),
            ) {
                v.validate(&mut dxil).unwrap();
            }
            let Ok(host) = super::host::Host::new(true) else {
                eprintln!("no software adapter; the dispatch is skipped");
                return;
            };
            let cs = super::HostShader {
                ray_queries: Default::default(),
                stage: super::HwStage::Cs,
                dxil,
                user_data: l.user_data,
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: l.root_cbvs,
                root_srvs: l.root_srvs,
                root_uavs: l.root_uavs,
                root_indexed_views: Vec::new(),
            };
            let (root, pso) = host.compute_pipeline(&cs).unwrap();
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &super::host::Dispatch {
                        roots: vec![(
                            1,
                            super::host::Root::View {
                                srv: raw,
                                data: data.clone(),
                            },
                        )],
                        views: &[super::host::View::RawUav(4)],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap();
            assert_eq!(out[0][..4], want[..], "switch {raw}: {out:x?}");
        }
    }

    #[test]
    fn valu_div_f32_sequence_executes_on_gpu() {
        let words: &[u32] = &[
            0xBE85_0380,
            0xF408_0202,
            0xFA00_0000,
            0xF408_0302,
            0xFA00_0020,
            0x340E_0083,
            0xE034_1000,
            0x8002_0107,
            0xD56D_6A03,
            0x0406_0502,
            0xD56D_1008,
            0x0406_0501,
            0x7E08_5503,
            0xD54B_0005,
            0x23CA_0903,
            0xD54B_0004,
            0x0412_0905,
            0x100A_0908,
            0xD54B_0006,
            0x2422_0B03,
            0xD56F_0004,
            0x0416_0906,
            0xD55F_0001,
            0x0406_0504,
            0x340E_0082,
            0xE070_1000,
            0x8003_0107,
            0xBF81_0000,
        ];
        let native = super::NativeProgram {
            stage: super::HwStage::Cs,
            wave64: false,
            vgprs: 9,
            layout: vec![
                crate::RootParam {
                    root: crate::RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                crate::RootParam {
                    root: crate::RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![
                crate::UsedResource {
                    kind: crate::ResourceType::Srv,
                    root: crate::RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 4,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                crate::UsedResource {
                    kind: crate::ResourceType::Uav,
                    root: crate::RootType::Table,
                    table_offset_dwords: 8,
                    lower_bound: 0,
                    stride: 4,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
            ],
            io: crate::native::StageIo::Cs(crate::native::ComputeIo {
                rsrc2: 5 << 1,
                threads: [7, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = crate::ir::build(&native.code, native.wave64, native.vgprs).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, None).unwrap();
        let io = crate::io::raise(&p, &native).unwrap();
        let st = crate::structure::structure(&p).unwrap();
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
        })
        .unwrap();
        let mut dxil = l.dxil;
        #[cfg(windows)]
        if let Ok(mut v) = super::validator::Validator::load(
            super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut dxil).unwrap();
        }
        #[cfg(windows)]
        if let Ok(host) = super::host::Host::new(false) {
            let cs = super::HostShader {
                ray_queries: Default::default(),
                stage: super::HwStage::Cs,
                dxil,
                user_data: l.user_data,
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: l.root_cbvs,
                root_srvs: l.root_srvs,
                root_uavs: l.root_uavs,
                root_indexed_views: Vec::new(),
            };
            let (root, pso) = host.compute_pipeline(&cs).unwrap();
            let inputs: Vec<u32> = [
                7.0f32, 3.0, -1.0, 1e-40, 1.0, 1e35, 1e-35, 1e-36, 0.0, 0.0, -1.0, 0.0, -1e35, 1e35,
            ]
            .into_iter()
            .map(f32::to_bits)
            .collect();
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &super::host::Dispatch {
                        roots: vec![(0, super::host::Root::Constants(vec![0, 0, 0, 0, 0]))],
                        views: &[
                            super::host::View::Buffer {
                                data: &inputs,
                                stride: super::host::Stride::Raw,
                            },
                            super::host::View::RawUav(64),
                        ],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap();
            let got: Vec<f32> = out[0][..7].iter().copied().map(f32::from_bits).collect();
            assert!((got[0] - (7.0f32 / 3.0)).abs() < 1e-6, "got {:?}", got);
            assert_eq!(out[0][1], (-1.0f32 / 1e-40).to_bits());
            assert!(
                (got[2] - 1e-35).abs() <= 1e-40,
                "lane 2 got {:?} ({:#x})",
                got[2],
                out[0][2]
            );
            assert!(
                (got[3] - 10.0).abs() < 1e-5,
                "lane 3 got {:?} ({:#x})",
                got[3],
                out[0][3]
            );
            assert_eq!(out[0][4], 0xFFC0_0000);
            assert_eq!(out[0][5], (-1.0f32 / 0.0).to_bits());
            assert!(
                (got[6] - (-1.0)).abs() < 1e-6,
                "lane 6 got {:?} ({:#x})",
                got[6],
                out[0][6]
            );
        }
    }

    #[test]
    fn the_code_table_starts_after_the_instructions() {
        use super::lower::code_table_start;
        use crate::{ir, resource};
        let mut words = vec![0xBF80_0000, 0xBF81_0000];
        words.extend(0..1000u32);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = ir::build(&code, false, 256).unwrap();
        let at = |offset: u32, dynamic: bool| resource::Address {
            param: resource::CODE,
            offset,
            dynamic: dynamic.then_some(ir::Value(0)),
            dynamic2: None,
        };
        let (computed, fixed_after, fixed_inside) = (at(0, true), at(12, false), at(4, false));
        assert_eq!(code_table_start(&p, &[&computed], 0), 8);
        assert_eq!(code_table_start(&p, &[&computed, &fixed_after], 0), 8);
        assert_eq!(code_table_start(&p, &[&computed, &fixed_inside], 0), 0);
        assert_eq!(code_table_start(&p, &[&fixed_after], 12), 12);
    }
}

#[cfg(test)]
mod atomic_tests {
    use super::*;
    use crate::native::{ComputeIo, RootParam, StageIo};

    #[test]
    fn heap_texture_atomic_widths() {
        for (opcode, mask, wide) in [
            (16u32, 3, false),
            (16, 15, true),
            (17, 1, false),
            (17, 3, true),
        ] {
            let words = [
                0xBE81_0380,
                0xF40C_0200,
                0xFA00_0000,
                0x7E00_0280,
                0x7E02_0280,
                0x7E04_0281,
                0x7E06_0282,
                0x7E08_0283,
                0x7E0A_0284,
                0xF000_2008 | opcode << 18 | mask << 8,
                0x0002_0200,
                0xF044_0008 | (if wide { 3 } else { 1 }) << 8,
                0x0002_0200,
                0xBF81_0000,
            ];
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 6,
                layout: vec![RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                }],
                used: vec![],
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2,
                    threads: [32, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = ir::build(&native.code, false, native.vgprs).unwrap();
            let bytes = crate::dxbc::build(&[]);
            let shader = emit(
                &Container::parse(&bytes).unwrap(),
                &native,
                &p,
                &structure::structure(&p).unwrap(),
                &io::raise(&p, &native).unwrap(),
                &resource::track(&p, &native.layout, native.stage, None).unwrap(),
            )
            .unwrap();
            let container = Container::parse(&shader.dxil).unwrap();
            let features = u64::from_le_bytes(
                container
                    .part(FourCC::SFI0)
                    .unwrap()
                    .data
                    .try_into()
                    .unwrap(),
            );
            let required = 0x1040_8000;
            assert_eq!(features & required, if wide { required } else { 0 });
            #[cfg(windows)]
            if let Ok(mut v) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                v.validate(&mut shader.dxil.clone()).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod barycentric_tests {
    use super::container::SigElement;
    use super::*;
    use crate::native::{PsInput, StageIo, Usage};

    const PERSP_CENTER: u32 = 1 << 1;
    const LINEAR_CENTER: u32 = 1 << 5;

    fn exp_mrt0(r: u32) -> [u32; 2] {
        [0xF800_180F, r * 0x0101_0101]
    }

    fn v_add_f32(dst: u32, a: u32, b: u32) -> u32 {
        3 << 25 | dst << 17 | b << 9 | (256 + a)
    }

    fn element(name: &str, kind: u8, row: u32) -> SigElement {
        SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp: 0,
            row: Some(row),
            col: 0,
            cols: 4,
            usage: 0,
            half: false,
        }
    }

    fn pixel(words: &[u32], input_addr: u32) -> Result<HostShader, ShaderError> {
        pixel_with_inputs(words, input_addr, &[element("TEXCOORD", 0, 0)])
    }

    fn pixel_with_inputs(words: &[u32], input_addr: u32, inputs: &[container::SigElement]) -> Result<HostShader, ShaderError> {
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 8,
            layout: vec![],
            used: vec![],
            io: StageIo::Ps {
                inputs: vec![PsInput {
                    usage: Usage::Generic,
                    row: 0,
                    mask: 0b1111,
                    attr: 0,
                    flat: false,
                    fp16: false,
                    pack2: false,
                    row2: 0,
                }],
                input_addr,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let mut target = element("SV_Target", 16, 0);
        target.usage = 15;
        let isg1 = container::signature(inputs, true);
        let osg1 = container::signature(&[target], false);
        let bytes = crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)]);
        let c = Container::parse(&bytes).unwrap();
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
        let res = resource::track(&p, &native.layout, native.stage, None)?;
        let io = io::raise(&p, &native)?;
        let st = structure::structure(&p)?;
        emit(&c, &native, &p, &st, &io, &res)
    }

    #[test]
    fn an_unused_packed_input_matches_its_provoking_vertex_sibling() {
        let [e0, e1] = exp_mrt0(3);
        let words = [0xC80E_0202, e0, e1, 0xBF81_0000];
        let xy = container::SigElement { cols: 2, ..element("TEXCOORD", 0, 0) };
        let zw = container::SigElement { col: 2, cols: 2, ..element("NORMAL", 0, 0) };
        let shader = pixel_with_inputs(&words, PERSP_CENTER, &[xy, zw]).unwrap();
        let c = Container::parse(&shader.dxil).unwrap();
        let psv = c.part(FourCC::PSV0).unwrap().data;
        for columns in [0x42, 0x62] {
            let record = [1, 0, columns, 0, 3, 1];
            assert!(psv.windows(record.len()).any(|w| w == record));
        }
        let inputs = c.part(FourCC::ISG1).unwrap().data;
        assert_eq!((inputs[8 + 25], inputs[8 + 32 + 25]), (0, 4));
        validate(&shader);
    }

    #[test]
    fn a_pixel_first_lane_loop_serves_helper_lanes() {
        let shader = pixel(
            &[
                0xD765_0000, 0x0001_00C1,
                0x7E02_0280,
                0xBE97_037E,
                0x7E18_0500,
                0x7D84_000C,
                0xBE95_3C6A,
                0xBF80_0000,
                0x7E02_02FF, 0x3F80_0000,
                0x897E_157E,
                0xBF89_FFF8,
                0xBEFE_0317,
                0xF800_180F, 0x0101_0101,
                0xBF81_0000,
            ],
            0,
        )
        .unwrap();
        validate(&shader);
    }

    fn parts(shader: &HostShader) -> (u64, Vec<SigElement>) {
        let c = Container::parse(&shader.dxil).unwrap();
        let sfi0 = c.part(FourCC::SFI0).unwrap().data.try_into().unwrap();
        (
            u64::from_le_bytes(sfi0),
            signature(c.part(FourCC::ISG1).unwrap().data).unwrap(),
        )
    }

    fn validate(shader: &HostShader) {
        #[cfg(windows)]
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            v.validate(&mut shader.dxil.clone()).unwrap();
        }
        let _ = shader;
    }

    #[test]
    fn barycentrics_read_as_values_are_sv_barycentrics() {
        let [e0, e1] = exp_mrt0(2);
        let words = [v_add_f32(2, 0, 1), e0, e1, 0xBF81_0000];
        let shader = pixel(&words, PERSP_CENTER).unwrap();
        let (features, inputs) = parts(&shader);
        assert_ne!(features & 0x2_0000, 0, "no Barycentrics feature");
        let bary: Vec<_> = inputs.iter().filter(|e| e.kind == 28).collect();
        assert_eq!(bary.len(), 1, "{inputs:?}");
        assert_eq!((bary[0].index, bary[0].col, bary[0].cols), (0, 0, 3));
        assert_eq!(bary[0].row, None);
        let isg1 = Container::parse(&shader.dxil).unwrap();
        let isg1 = isg1.part(FourCC::ISG1).unwrap().data;
        let rw: Vec<u8> = (0..2).map(|k| isg1[8 + 32 * k + 25]).collect();
        assert!(rw.contains(&0b110), "{rw:?}");
        validate(&shader);
    }

    #[test]
    fn two_barycentric_modes_get_two_elements() {
        let [e0, e1] = exp_mrt0(4);
        let words = [v_add_f32(4, 0, 3), e0, e1, 0xBF81_0000];
        let shader = pixel(&words, PERSP_CENTER | LINEAR_CENTER).unwrap();
        let (_, inputs) = parts(&shader);
        let mut indices: Vec<u32> = inputs
            .iter()
            .filter(|e| e.kind == 28)
            .map(|e| e.index)
            .collect();
        indices.sort();
        assert_eq!(indices, [0, 1], "{inputs:?}");
        validate(&shader);
    }

    #[test]
    fn interpolation_alone_declares_no_barycentrics() {
        let [e0, e1] = exp_mrt0(2);
        let words = [
            0xC808_0000,
            0xC809_0001,
            e0,
            e1,
            0xBF81_0000,
        ];
        let shader = pixel(&words, PERSP_CENTER).unwrap();
        let (features, inputs) = parts(&shader);
        assert_eq!(features & 0x2_0000, 0);
        assert!(inputs.iter().all(|e| e.kind != 28), "{inputs:?}");
        validate(&shader);
    }

    #[test]
    fn a_standalone_first_half_reads_the_vertices() {
        let shader = first_half_pixel(false);
        let (_, inputs) = parts(&shader);
        assert_eq!(inputs.iter().filter(|e| e.kind == 28).count(), 1);
        assert_eq!(texcoord_mode(&shader), 1);
        validate(&shader);
    }

    #[test]
    fn a_first_half_read_beside_its_pair_keeps_its_partial_value() {
        let shader = first_half_pixel(true);
        assert_eq!(texcoord_mode(&shader), 1);
        validate(&shader);
    }

    fn first_half_pixel(paired: bool) -> HostShader {
        let [e0, e1] = exp_mrt0(2);
        let mut words = vec![0xC808_0000];
        if paired {
            words.extend([
                0x7E06_0302,
                0xC809_0001,
                v_add_f32(2, 2, 3),
            ]);
        }
        words.extend([e0, e1, 0xBF81_0000]);
        pixel(&words, PERSP_CENTER).unwrap()
    }

    #[test]
    #[cfg(windows)]
    fn first_half_values_render_on_hardware_and_warp() {
        use super::bitcode::{Attr, Term};
        use super::host::{Draw, Host};
        use super::shader::Shader;
        let _one = super::valu_tests::ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut s = Shader::new(false);
        s.inputs = vec![element("POSITION", 0, 0), element("TEXCOORD", 0, 1)];
        for e in &mut s.inputs {
            e.usage = 15;
        }
        s.outputs = vec![element("TEXCOORD", 0, 0), element("SV_Position", 3, 1)];
        for (i, e) in s.outputs.iter_mut().enumerate() {
            e.usage = 15;
            e.interp = if i == 1 { 4 } else { 2 };
        }
        for row in 0..2 {
            for col in 0..4 {
                let args = [s.m.i32(row), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
                let v = s.op(s.entry, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
                let args = [s.m.i32(1 - row), s.m.i32(0), s.m.i8(col), v];
                s.op(
                    s.entry,
                    "storeOutput.f32",
                    Attr::NoUnwind,
                    s.t.void,
                    5,
                    &args,
                );
            }
        }
        s.m.terminate(s.entry, Term::Ret);
        let vs = HostShader {
            ray_queries: Default::default(),
            stage: HwStage::Vs,
            dxil: s.finish(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
        };
        validate(&vs);
        let vertices = [
            -1.0, 1.0, 0.5, 1.0, 2.0, 0.0, 0.0, 0.0, -1.0, -3.0, 0.5, 1.0, 6.0, 0.0, 0.0, 0.0, 3.0,
            1.0, 0.5, 1.0, 10.0, 0.0, 0.0, 0.0,
        ];
        let mut ran = 0;
        for (backend, warp) in [("hardware", false), ("WARP", true)] {
            let Ok(host) = Host::new(warp) else { continue };
            let mut options =
                windows::Win32::Graphics::Direct3D12::D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
            unsafe {
                host.device
                    .CheckFeatureSupport(
                        windows::Win32::Graphics::Direct3D12::D3D12_FEATURE_D3D12_OPTIONS3,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .unwrap();
            }
            if !options.BarycentricsSupported.as_bool() {
                eprintln!("no barycentrics on {backend}; skipped");
                continue;
            }
            for paired in [false, true] {
                let ps = first_half_pixel(paired);
                validate(&ps);
                let (root, pso) = host.pipeline(&vs, &ps).expect("interpolation pipeline");
                let out = host
                    .draw(
                        &root,
                        &pso,
                        &Draw {
                            roots: Vec::new(),
                            textures: &[],
                            samplers: &[],
                            vertices: &vertices,
                            stride: 32,
                            size: (8, 8),
                            mesh_groups: 0,
                        },
                    )
                    .expect("draw partial interpolation");
                for (n, texel) in out.iter().enumerate() {
                    let i = (n / 8) as f32 / 16.0 + 0.5 / 16.0;
                    let j = (n % 8) as f32 / 16.0 + 0.5 / 16.0;
                    let partial = 2.0 + i * 4.0;
                    let want = if paired {
                        partial + 2.0 + i * 4.0 + j * 8.0
                    } else {
                        partial
                    };
                    for &got in texel {
                        assert!(
                            (got - want).abs() < 1e-5,
                            "{backend} paired={paired} pixel={n}: got {got}, want {want}"
                        );
                    }
                }
            }
            ran += 1;
            eprintln!("partial interpolation renders correctly on {backend}");
        }
        if ran == 0 {
            eprintln!("no SM 6.6 host with barycentrics; GPU checks skipped");
        }
    }

    #[test]
    fn interpolation_and_a_barycentric_value_together() {
        let [e0, e1] = exp_mrt0(3);
        let words = [
            0xC808_0000,
            0xC809_0001,
            v_add_f32(3, 2, 1),
            e0,
            e1,
            0xBF81_0000,
        ];
        let shader = pixel(&words, PERSP_CENTER).unwrap();
        let (features, inputs) = parts(&shader);
        assert_ne!(features & 0x2_0000, 0);
        assert_eq!(inputs.iter().filter(|e| e.kind == 28).count(), 1);
        validate(&shader);
    }
    fn texcoord_mode(shader: &HostShader) -> u8 {
        let c = Container::parse(&shader.dxil).unwrap();
        let psv = c.part(FourCC::PSV0).unwrap().data;
        let row = [1, 0, 0x44, 0, 3];
        let at = psv.windows(5).position(|w| w == row).unwrap();
        psv[at + 5]
    }

    const S_ENDPGM: u32 = 0xBF81_0000;

    #[test]
    fn computed_barycentrics_read_the_vertices() {
        let [e0, e1] = exp_mrt0(2);
        let words = [
            0x1006_00F0,
            0xC808_0003,
            0xC809_0001,
            e0,
            e1,
            S_ENDPGM,
        ];
        let shader = pixel(&words, PERSP_CENTER).unwrap();
        let (features, inputs) = parts(&shader);
        assert_ne!(features & 0x2_0000, 0, "no Barycentrics feature");
        assert_eq!(inputs.iter().filter(|e| e.kind == 28).count(), 1);
        assert_eq!(texcoord_mode(&shader), 1);
        validate(&shader);
    }

    #[test]
    fn constant_weights_need_no_barycentrics() {
        let [e0, e1] = exp_mrt0(2);
        let words = [
            0x7E06_02F0,
            0xC808_0003,
            0xC809_0003,
            e0,
            e1,
            S_ENDPGM,
        ];
        let shader = pixel(&words, PERSP_CENTER).unwrap();
        let (features, inputs) = parts(&shader);
        assert_ne!(features & 0x2_0000, 0, "no Barycentrics feature");
        assert!(inputs.iter().all(|e| e.kind != 28), "{inputs:?}");
        assert_eq!(texcoord_mode(&shader), 1);
        validate(&shader);
    }

    #[test]
    fn computed_and_loaded_barycentrics_on_one_attribute() {
        let [e0, e1] = exp_mrt0(2);
        let words = [
            0xC810_0100,
            0xC811_0101,
            0x1006_02F0,
            0xC808_0000,
            0xC809_0003,
            v_add_f32(2, 2, 4),
            e0,
            e1,
            S_ENDPGM,
        ];
        let shader = pixel(&words, PERSP_CENTER).unwrap();
        let (_, inputs) = parts(&shader);
        assert_eq!(inputs.iter().filter(|e| e.kind == 28).count(), 1);
        assert_eq!(texcoord_mode(&shader), 1);
        validate(&shader);
    }

    #[test]
    fn p10_of_an_interpolated_attribute() {
        let [e0, e1] = exp_mrt0(2);
        let words = [
            0xC808_0000,
            0xC809_0001,
            0xC812_0000,
            v_add_f32(2, 2, 4),
            e0,
            e1,
            S_ENDPGM,
        ];
        let shader = pixel(&words, PERSP_CENTER).unwrap();
        assert_eq!(texcoord_mode(&shader), 1);
        validate(&shader);
        let [e0, e1] = exp_mrt0(4);
        let words = [0xC812_0000, e0, e1, S_ENDPGM];
        assert!(pixel(&words, PERSP_CENTER).is_err());
    }

    fn emit_pixel_input(
        words: &[u32],
        input: PsInput,
        input_addr: u32,
        half: bool,
    ) -> Result<HostShader, ShaderError> {
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 8,
            layout: vec![],
            used: vec![],
            io: StageIo::Ps {
                inputs: vec![input],
                input_addr,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let mut tex = element("TEXCOORD", 0, 0);
        tex.half = half;
        let mut target = element("SV_Target", 16, 0);
        target.usage = 15;
        let isg1 = container::signature(&[tex], true);
        let osg1 = container::signature(&[target], false);
        let bytes = crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)]);
        let c = Container::parse(&bytes).unwrap();
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
        let res = resource::track(&p, &native.layout, native.stage, None)?;
        let io = io::raise(&p, &native)?;
        let st = structure::structure(&p)?;
        emit(&c, &native, &p, &st, &io, &res)
    }

    fn texcoord_input(fp16: bool, pack2: bool) -> PsInput {
        PsInput {
            usage: Usage::Generic,
            row: 0,
            mask: 0b1111,
            attr: 0,
            flat: false,
            fp16,
            pack2,
            row2: 0,
        }
    }

    #[test]
    fn mixed_input_interpolation_center_and_centroid() {
        for input_addr in [1 << 1 | 1 << 2, 1 << 5 | 1 << 6] {
            for [first, second] in [[0, 2], [2, 0]] {
                for channel in [0, 1] {
                    let words = [
                        0xC810_0000 | first,
                        0xC811_0000 | (first + 1),
                        0xC814_0000 | (channel << 8) | second,
                        0xC815_0000 | (channel << 8) | (second + 1),
                        0xF800_180F,
                        0x0504_0504,
                        S_ENDPGM,
                    ];
                    let out = emit_pixel_input(&words, texcoord_input(false, false), input_addr, false)
                        .unwrap();
                    validate(&out);
                    let host = Container::parse(&out.dxil).unwrap();
                    let sig = host.part(FourCC::ISG1).unwrap().data;
                    assert_eq!(sig[8 + 25], 1 | 1 << channel, "input read mask");
                    #[cfg(windows)]
                    if let Some(text) = super::tests::dump_dxil(&out.dxil) {
                        assert!(text.contains("dx.op.loadInput.f32(i32 4"), "{text}");
                        assert!(text.contains("dx.op.evalCentroid.f32(i32 89"), "{text}");
                    }
                }
            }
        }
    }

    #[test]
    fn mixed_input_interpolation_center_and_centroid_f16() {
        for (pack2, attr) in [(false, 1 << 6), (true, 1 << 8)] {
            let words = [
                0xD742_0006,
                0x0002_0400 | attr,
                0xD75A_0004,
                0x041A_0600 | attr,
                0xD742_0007,
                0x0002_0000,
                0xD75A_0005,
                0x041E_0200,
                0x7E08_1704,
                0x7E0A_1705,
                0xF800_180F,
                0x0504_0504,
                S_ENDPGM,
            ];
            let out = emit_pixel_input(&words, texcoord_input(true, pack2), 1 << 1 | 1 << 2, true)
                .unwrap_or_else(|err| panic!("pack2={pack2}: {err}"));
            validate(&out);
            let host = Container::parse(&out.dxil).unwrap();
            let sig = host.part(FourCC::ISG1).unwrap().data;
            assert_eq!(sig[8 + 25], 0b0011, "input read mask with pack2={pack2}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn centroid_only_interpolation_uses_load_input() {
        let words = [
            0xC808_0000,
            0xC809_0001,
            0xF800_180F,
            0x0202_0202,
            S_ENDPGM,
        ];
        for input_addr in [1 << 2, 1 << 6] {
            let out = emit_pixel_input(&words, texcoord_input(false, false), input_addr, false)
                .unwrap();
            validate(&out);
            if let Some(text) = super::tests::dump_dxil(&out.dxil) {
                assert!(text.contains("dx.op.loadInput.f32(i32 4"), "{text}");
                assert!(!text.contains("dx.op.evalCentroid.f32"), "{text}");
                assert!(text.to_ascii_lowercase().contains("centroid"), "{text}");
            }
        }
    }

    #[test]
    fn mixed_input_interpolation_incompatible_modes_fail() {
        for (input_addr, center, other) in [
            (1 << 0 | 1 << 1, 2, &[0xC814_0000, 0xC815_0001][..]),
            (1 << 1 | 1 << 6, 0, &[0xC814_0002, 0xC815_0003][..]),
            (1 << 1, 0, &[0xC816_0002][..]),
        ] {
            let mut words = vec![0xC810_0000 | center, 0xC811_0000 | (center + 1)];
            words.extend(other);
            words.extend([0xF800_180F, 0x0504_0504, S_ENDPGM]);
            let err = emit_pixel_input(&words, texcoord_input(false, false), input_addr, false)
                .unwrap_err();
            assert!(
                err.to_string().contains("one input interpolated two ways"),
                "{err}"
            );
        }
    }
}
