#[path = "raw_sites.rs"]
pub(super) mod raw_sites;
pub use raw_sites::{RR_RAW, RrRaw, rr_raw};
pub(super) use raw_sites::with_rr_raw;
use crate::dxbc::{Container, FourCC};
use crate::identity::{self, Part};
use crate::ir::Reg;

pub(crate) struct Code {
    pub len: usize,
    pub fnv: u64,
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    pub every_host: bool,
}

pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

const FULLRES_REFLECTIONS: &[Code] = include!("by_hash/fullres_reflections.rs");
const FULLRES_REFLECTION_LDS: &[(usize, u64, u32)] = include!("by_hash/fullres_reflection_lds.rs");

fn rt_fullres_reflections() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        rt_fullres_reflections_of(std::env::var("LEILA_RT_FULLRES_REFLECTIONS").ok().as_deref())
    })
}

fn rt_fullres_reflections_of(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

pub(super) fn lds_bytes(code: &[u8], cs: &crate::native::ComputeIo) -> u32 {
    if rt_fullres_reflections() {
        let (len, fnv) = (code.len(), code_key(code));
        if let Some(&(_, _, bytes)) = FULLRES_REFLECTION_LDS.iter().find(|e| e.0 == len && e.1 == fnv) {
            return bytes;
        }
    }
    cs.lds_bytes()
}

const ALPHA_TEMPORAL_RESOLVE: u64 = 0x3499_2f2b_65a7_89a5;

const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

const S_NOP: u32 = 0xBF80_0000;

fn water_ultra_gi() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_WATER_ULTRA_GI.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_WATER_ULTRA_GI").is_ok_and(|v| v.trim() == "1")
            || std::env::var("LEILA_RR_RAW").is_ok_and(|v| raw_reflections_asked(&v))
    })
}

fn raw_reflections_asked(value: &str) -> bool {
    let value = value.trim();
    value == "1" || value.eq_ignore_ascii_case("arm")
}

#[cfg(test)]
thread_local! {
    static TEST_WATER_ULTRA_GI: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

const WATER_RULES: [(usize, u64); 2] = [(78528, 0x50dd_1599_dd20_8467), (1344, 0x837b_25ca_afc3_cdd5)];
const WATER_GENERATOR: u64 = 0x5e7c_d6d3_557a_6c35;

fn water_rule(rule: &Code) -> bool {
    WATER_RULES.iter().any(|&(len, fnv)| rule.len == len && rule.fnv == fnv)
}

const ALPHA_RESOLVE_GRID: &[Code] = include!("by_hash/alpha_resolve_grid.rs");

fn alpha_resolve_grid() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| alpha_resolve_grid_asked(std::env::var("LEILA_ALPHA_RESOLVE_GRID").ok().as_deref()))
}

fn alpha_resolve_grid_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

const ALPHA_RESOLVE_SOFT: &[Code] = include!("by_hash/alpha_resolve_soft.rs");
fn alpha_resolve_soft() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| alpha_resolve_grid_asked(std::env::var("LEILA_ALPHA_RESOLVE_SOFT").ok().as_deref()))
}
const SUN_TILE_SECOND: &[Code] = include!("by_hash/sun_tile_second.rs");
fn sun_tile_second() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on_unless_zero(std::env::var("LEILA_SUN_TILE_SECOND").ok().as_deref()))
}
fn on_unless_zero(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}
const REFLECTION_NOISE: &[Code] = include!("by_hash/reflection_noise.rs");
const DEPTH_STEPS: &[Code] = include!("by_hash/depth_steps.rs");
fn depth_steps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| alpha_resolve_grid_asked(std::env::var("LEILA_DEPTH_STEPS").ok().as_deref()))
}
fn reflection_noise() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| alpha_resolve_grid_asked(std::env::var("LEILA_REFLECTION_NOISE").ok().as_deref()))
}
const TILE_KEYS: &[Code] = include!("by_hash/tile_keys.rs");
fn tile_keys_joined() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on_unless_zero(std::env::var("LEILA_TILE_KEYS_JOINED").ok().as_deref()))
}
fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    let (len, fnv) = (code.len(), code_key(code));
    let extra: &'static [Code] = if alpha_resolve_grid() { ALPHA_RESOLVE_GRID } else { &[] };
    let water = water_ultra_gi();
    CODE.iter()
        .chain(FULLRES_REFLECTIONS.iter().filter(|_| rt_fullres_reflections()))
        .chain(extra.iter())
        .chain(ALPHA_RESOLVE_SOFT.iter().filter(|_| alpha_resolve_soft()))
        .chain(SUN_TILE_SECOND.iter().filter(|_| sun_tile_second()))
        .chain(TILE_KEYS.iter().filter(|_| tile_keys_joined()))
        .chain(DEPTH_STEPS.iter().filter(|_| depth_steps()))
        .chain(REFLECTION_NOISE.iter().filter(|_| reflection_noise()))
        .filter(|r| r.every_host || super::host_uses_wave32())
        .filter(move |r| r.len == len && r.fnv == fnv)
        .filter(move |r| water || !water_rule(r))
}

pub(crate) fn replace_code(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    for rule in rules {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    pub swizzle_exec: bool,
    pub unread: &'static [Unread],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

pub(super) fn rules(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { swizzle_exec: false, unread: &[] }) };
}

pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

pub(super) fn current_hash() -> u64 {
    HASH.get()
}

pub(super) fn nvidia_shadow_tile_pass_exclusions(hash: u64) -> u32 {
    use super::bitcode::opt::{LICM, UNIFORM};

    match hash {
        0xb53d_d5ba_ea7a_c7da => LICM | UNIFORM,
        0x1b66_5832_ef2a_0ca6 | 0x4e9b_58cc_637d_9272 | 0x6735_3810_417f_6c19
        | 0x7b2c_3c1d_b229_8f44 | 0x9991_e29f_eaa2_6e3e | 0xeae3_498e_6553_afa8
        | 0xbe6c_e5d8_49d5_1127 | 0xab54_55fc_6abb_804f
        | 0x20b7_8ee1_2ecd_b57d | 0xce79_e9eb_a7ae_0348 | 0x922e_1d0e_e1e1_9a85
        | 0xd7db_5773_1ada_919b | 0xf133_e35e_fed2_a48a
        | 0x466e_c41d_3f9d_24c0 | 0x56f3_bf2d_9388_e5a7 | 0xb4b0_4272_3270_7598
        | 0xabd7_a221_0689_8c66 | 0xfa0b_d10a_35bf_ef3c
        | 0x2620_6188_6907_2a85 | 0x0a5e_cfee_6b79_e13b | 0x12b0_005a_30bc_18a9
        | 0x208e_39fa_fbdf_639d | 0x2889_c213_28c6_9e58 | 0x4760_8b6c_1315_2cd1
        | 0x5cf0_0dc3_9042_edaf | 0x888a_f37a_584a_cf98
        | 0xbc76_c37f_9fa3_672b
        | 0x1cd9_bc63_4417_a981 => LICM,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    WaveWide,
    LanePairs,
    ConsoleBranches,
    WaveWideMade,
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

pub(super) fn idle_lds_reads(c: &Container) -> bool {
    idle_lds_reads_of(hash(c))
}

fn idle_lds_reads_of(h: u64) -> bool {
    IDLE_LDS_READS.contains(&h) || (rt_fullres_reflections() && h == ALPHA_TEMPORAL_RESOLVE)
        || (ssr_wavewide() & SSR_REST_BIT != 0 && SSR_REST.contains(&h))
}

const ALIKE: &[u64] = include!("by_hash/alike.rs");

const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

const ROUNDED_POINT_SAMPLES: &[u64] = include!("by_hash/rounded_point_samples.rs");

const WHOLE_QUAD_READS: &[u64] = include!("by_hash/whole_quad_reads.rs");

const LOCAL_WAVE_BODY: &[(u64, usize, usize)] = include!("by_hash/local_wave_body.rs");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    pub alike: bool,
    pub halves: bool,
    pub batch: bool,
    pub counted: bool,
    pub chosen_samplers: bool,
    pub own_barriers: Option<u32>,
    pub ordered_views: bool,
    pub exchanged_adds: bool,
    pub bounded_scalar_reads: bool,
    pub rounded_points: bool,
    pub whole_quad_reads: bool,
    pub local_wave_body: Option<(usize, usize)>,
    pub uint_buffer: Option<(u8, u32)>,
    pub water_fallback: bool,
}

pub(super) fn lowering(c: &Container) -> Lowering {
    #[cfg(test)]
    if let Some(l) = TEST_LOWERING.get() {
        return l;
    }
    lowering_of(hash(c))
}

#[cfg(test)]
thread_local! {
    static TEST_LOWERING: std::cell::Cell<Option<Lowering>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn set_test_lowering(l: Option<Lowering>) -> Option<Lowering> {
    TEST_LOWERING.replace(l)
}

fn classifier_uint() -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var("LEILA_CLASSIFIER_UINT").ok().as_deref().map(str::trim) {
        Some("1" | "on") => Some(true),
        Some("0" | "off") => Some(false),
        _ => None,
    });
    classifier_uint_for(asked, super::host_amd())
}

fn classifier_uint_for(asked: Option<bool>, _amd: bool) -> bool {
    asked.unwrap_or(true)
}

fn local_wave_body_of(h: u64, opt: u32) -> Option<(usize, usize)> {
    let opt = super::tuned::passes_of(h).unwrap_or(opt);
    (opt & super::bitcode::opt::LOCAL_WAVE_BODY != 0)
        .then(|| LOCAL_WAVE_BODY.iter().find(|e| e.0 == h).map(|e| (e.1, e.2)))
        .flatten()
}

fn lowering_of(h: u64) -> Lowering {
    lowering_with(h, water_unwritten())
}

fn lowering_with(h: u64, water_unwritten: bool) -> Lowering {
    lowering_impl(h, classifier_uint(), water_unwritten)
}

#[cfg(test)]
fn lowering_of_with_uint(h: u64, uint_enabled: bool) -> Lowering {
    lowering_impl(h, uint_enabled, water_unwritten())
}

fn lowering_impl(h: u64, uint_enabled: bool, water_unwritten: bool) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        bounded_scalar_reads: BOUNDED_SCALAR_READS.contains(&h),
        rounded_points: ROUNDED_POINT_SAMPLES.contains(&h),
        whole_quad_reads: WHOLE_QUAD_READS.contains(&h),
        local_wave_body: local_wave_body_of(h, super::shader_opt()),
        uint_buffer: (uint_enabled
            && matches!(h, 0x9991e29feaa26e3e | 0x67353810417f6c19 | 0x4e9b58cc637d9272))
            .then_some((4, 480)),
        water_fallback: water_unwritten && h == WATER_RESOLVE,
    }
}

const WATER_RESOLVE: u64 = 0x9a33_a94e_2820_9a2f;
const WATER_FALLBACK_LOADS: &[usize] = &[
    0x12244, 0x12294, 0x122d0, 0x12314, 0x1236c, 0x1246c, 0x124bc, 0x124f8, 0x1253c, 0x12594,
];

pub(super) fn water_fallback_load(hash: u64, offset: usize) -> bool {
    hash == WATER_RESOLVE && WATER_FALLBACK_LOADS.contains(&offset)
}

fn water_unwritten() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("LEILA_WATER_UNWRITTEN").ok().as_deref().map(|v| v.trim().to_ascii_lowercase()).as_deref(),
            Some("1" | "on" | "true" | "yes")
        )
    })
}

thread_local! {
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            bounded_scalar_reads: false,
            rounded_points: false,
            whole_quad_reads: false,
            local_wave_body: None,
            uint_buffer: None,
            water_fallback: false,
        }) };
}

pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

const GLASS_LEAVE_AT_KILL: &[u64] = include!("by_hash/glass_leave_at_kill.rs");

fn glass_leave_at_kill_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

pub(super) fn glass_leaves_at_kill(c: &Container) -> bool {
    if !super::host_amd() {
        return false;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| glass_leave_at_kill_asked(std::env::var("LEILA_GLASS_LEAVE_AT_KILL").ok().as_deref()));
    on && GLASS_LEAVE_AT_KILL.contains(&hash(c))
}

pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

pub(super) fn stripped_gone(c: &Container) -> bool {
    stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
}

pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

pub(super) fn rule(c: &Container) -> Option<Rule> {
    rule_of(hash(c))
}

fn rule_of(h: u64) -> Option<Rule> {
    rule_for_host(h, super::host_nvidia(), tiled_shadow_pairs(), ssr_wavewide(), shadow_console_branches())
}

const TILED_SHADOW_CROSS_LANE: [u64; 6] = [
    0xf133_e35e_fed2_a48a,
    0x20b7_8ee1_2ecd_b57d,
    0xce79_e9eb_a7ae_0348,
    0xfa0b_d10a_35bf_ef3c,
    0x922e_1d0e_e1e1_9a85,
    0xbe6c_e5d8_49d5_1127,
];

fn parse_tiled_shadow_pairs(value: Option<&str>) -> Option<bool> {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true") => Some(true),
        Some("0" | "off" | "false") => Some(false),
        _ => None,
    }
}

fn resolve_tiled_shadow_pairs(asked: Option<bool>, wine: bool) -> bool {
    asked.unwrap_or(!wine)
}

fn tiled_shadow_pairs() -> bool {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        parse_tiled_shadow_pairs(std::env::var("LEILA_TILED_SHADOW_PAIRS").ok().as_deref())
    });
    resolve_tiled_shadow_pairs(asked, super::host_wine())
}

const SSR_WAVEWIDE: &[u64] = include!("by_hash/ssr_wavewide.rs");
const SSR_OPAQUE: u64 = 0x7168_dd78_1ca7_efb9;
const SSR_ALPHA: u64 = 0xd2b1_69b8_2f67_ec5b;
const SSR_REST: [u64; 4] = [
    0xfd83_93c7_f4e0_e3da,
    0xedb8_e662_37fc_38e6,
    0x0494_59e0_c78e_0d50,
    0x1127_6d0c_8bbe_180a,
];
const SSR_REST_BIT: u8 = 4;

fn ssr_wavewide() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| ssr_wavewide_of(std::env::var("LEILA_SSR_WAVEWIDE").ok().as_deref()))
}

fn ssr_wavewide_of(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 7,
        Some("alpha") => 2,
        _ => 0,
    }
}

const WAVE32_LANE_PAIRS: [u64; 2] = [
    0x1f1f_bd86_759b_3da2,
    0x2561_af95_77c4_7289,
];

#[cfg(test)]
thread_local! {
    static TEST_WAVE32_LANE_PAIRS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn wave32_lane_pairs() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_WAVE32_LANE_PAIRS.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_WAVE32_LANE_PAIRS").is_ok_and(|v| v.trim() == "1")
    })
}

fn shadow_console_branches() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_RT_SHADOW_CONSOLEBRANCHES").is_ok_and(|v| v.trim() == "1"))
}

pub(super) fn shadow_console_branches_early() -> bool {
    shadow_console_branches() && matches!(current_hash(), 0x888a_f37a_584a_cf98 | 0xeb9a_057a_81d1_8c42)
}

fn rule_for_host(
    h: u64,
    nvidia: bool,
    tiled_shadow_pairs: bool,
    ssr_wavewide: u8,
    console_branches: bool,
) -> Option<Rule> {
    rule_for_host_with(
        h,
        nvidia,
        tiled_shadow_pairs,
        ssr_wavewide,
        wave32_lane_pairs(),
        console_branches,
    )
}

fn rule_for_host_with(
    h: u64,
    nvidia: bool,
    tiled_shadow_pairs: bool,
    ssr_wavewide: u8,
    wave32_pairs: bool,
    console_branches: bool,
) -> Option<Rule> {
    if h == 0x922e_1d0e_e1e1_9a85 && nvidia && tiled_shadow_pairs {
        return Some(Rule::LanePairs);
    }
    if !tiled_shadow_pairs && TILED_SHADOW_CROSS_LANE.contains(&h) {
        return None;
    }
    let bit = if h == SSR_OPAQUE {
        1
    } else if h == SSR_ALPHA {
        2
    } else if SSR_REST.contains(&h) {
        SSR_REST_BIT
    } else {
        0
    };
    if ssr_wavewide & bit != 0 && SSR_WAVEWIDE.contains(&h) {
        return Some(Rule::WaveWide);
    }
    if console_branches && matches!(h, 0x888a_f37a_584a_cf98 | 0xeb9a_057a_81d1_8c42) {
        return Some(Rule::ConsoleBranches);
    }
    if LANE_PAIRS_LDS.contains(&h) || (wave32_pairs && WAVE32_LANE_PAIRS.contains(&h)) {
        return Some(Rule::LanePairs);
    }
    if h == WATER_GENERATOR && !water_ultra_gi() {
        return None;
    }
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

const LANE_PAIRS_LDS: [u64; 2] = [0x888a_f37a_584a_cf98, 0xeb9a_057a_81d1_8c42];

pub(super) fn lane_pairs_lds(h: u64) -> bool {
    LANE_PAIRS_LDS.contains(&h)
}

static AUTO_PAIRS: std::sync::OnceLock<fn(u64, [u32; 3], u32, u32)> = std::sync::OnceLock::new();

fn auto_pair_host(nvidia: bool, wine: bool, wave_ops: bool, min: u32, max: u32) -> bool {
    nvidia && !wine && wave_ops && (min, max) == (32, 32)
}

fn auto_lane_pairs_value(value: Option<&str>) -> bool {
    matches!(
        value.map(str::trim),
        Some("1" | "on" | "true" | "yes" | "ON" | "TRUE" | "YES")
    )
}

fn auto_lane_pairs_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| auto_lane_pairs_value(std::env::var("LEILA_AUTO_LANE_PAIRS").ok().as_deref()))
}

pub fn enable_auto_lane_pairs(
    wine: bool,
    wave_ops: bool,
    min: u32,
    max: u32,
    report: fn(u64, [u32; 3], u32, u32),
) -> bool {
    auto_lane_pairs_enabled()
        && auto_pair_host(super::host_nvidia(), wine, wave_ops, min, max)
        && AUTO_PAIRS.set(report).is_ok()
}

pub(super) fn auto_pair_report() -> Option<fn(u64, [u32; 3], u32, u32)> {
    AUTO_PAIRS.get().copied()
}

pub const NO_RULES: [u8; 32] = [0; 32];

fn scoped_digest(cell: &'static std::sync::OnceLock<[u8; 32]>, part: &'static Part<[u8; 32]>) -> &'static [u8; 32] {
    cell.get_or_init(|| part.digest())
}

fn scoped_rayquery_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, &identity::RAYQUERY)
}

fn scoped_alike_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, &identity::ALIKE)
}

fn scoped_own_bits_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, &identity::OWN_BITS)
}

fn scoped_sites_plan_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, &identity::SITES_PLAN)
}

fn scoped_pairs_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, &identity::PAIRS)
}

fn scoped_intersect_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, &identity::INTERSECT)
}

fn scoped_perm_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, &identity::PERM)
}

fn scoped_counted_digest() -> &'static [u8; 32] {
    static DIGEST: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    scoped_digest(&DIGEST, &identity::COUNTED)
}

pub(super) fn tag13_gate(program: &crate::native::NativeProgram, host_wave32: bool) -> bool {
    host_wave32
        && program.wave64
        && matches!(
            program.io,
            crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() > 32
        )
}

pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let d = rules_for_base(container);
    let Ok(c) = Container::parse(container) else {
        return d;
    };
    match super::bitcode::opt::profiles::try_mask(hash(&c)) {
        Some(mask) => {
            let mut h = blake3::Hasher::new();
            h.update(&d).update(b"LEILA_SHADER_TRY").update(&mask.to_le_bytes());
            identity::TRIED.feed(&mut h);
            *h.finalize().as_bytes()
        }
        None => d,
    }
}

fn rules_for_base(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let full = *blake3::hash(c.raw).as_bytes();
    let h = u64::from_be_bytes(full[..8].try_into().expect("8 bytes"));
    let wave32 = super::host_uses_wave32();
    let nvidia = super::host_nvidia();
    let ssr = ssr_wavewide();
    if let Some(d) = DIGEST_CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|e| e.0 == full && e.1 == c.raw.len() && e.2 == wave32 && e.3 == nvidia && e.4 == ssr)
            .map(|e| e.5)
    }) {
        #[cfg(test)]
        DIGEST_CACHE_HITS.with(|hits| hits.set(hits.get() + 1));
        return d;
    }
    let program = super::translated_program(&c).ok();
    let r = rules(&c);
    let d = rules_digest(
        h,
        program.as_ref(),
        r,
        wave32,
        #[cfg(test)]
        None,
    );
    let d = super::focus::keyed(d, h, program.as_ref());
    let d = super::cube_array::keyed(d, h);
    let d = super::promote::wide_views::keyed(d, h);
    let d = super::uniform_joins::keyed(d, h);
    let d = super::branch_gradients::keyed(d, h);
    let d = super::tuned::keyed(d, h);
    let mesh = program.as_ref().is_some_and(|p| p.stage == crate::native::HwStage::Ms);
    let d = vertices_keyed(d, super::lower::mesh_vertices().filter(|_| mesh));
    if super::host_uses_wave32() == wave32 && super::host_nvidia() == nvidia && ssr_wavewide() == ssr {
        DIGEST_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= DIGEST_CACHE_MAX {
                cache.remove(0);
            }
            cache.push((full, c.raw.len(), wave32, nvidia, ssr, d));
        });
    }
    d
}

fn vertices_keyed(d: [u8; 32], most: Option<u32>) -> [u8; 32] {
    let Some(n) = most else { return d };
    let mut h = blake3::Hasher::new();
    h.update(&d);
    h.update(b"LEILA_MESH_VERTICES");
    h.update(&n.to_le_bytes());
    *h.finalize().as_bytes()
}

thread_local! {
    static DIGEST_CACHE: std::cell::RefCell<Vec<([u8; 32], usize, bool, bool, u8, [u8; 32])>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    static DIGEST_CACHE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

const DIGEST_CACHE_MAX: usize = 128;

fn rules_digest(
    h: u64,
    program: Option<&crate::native::NativeProgram>,
    r: Rules,
    host_wave32: bool,
    #[cfg(test)] tags: Option<&mut Vec<u64>>,
) -> [u8; 32] {
    rules_digest_with_scoped(
        h,
        program,
        r,
        host_wave32,
        scoped_rayquery_digest(),
        scoped_sites_plan_digest(),
        scoped_alike_digest(),
        scoped_own_bits_digest(),
        scoped_pairs_digest(),
        scoped_intersect_digest(),
        scoped_perm_digest(),
        scoped_counted_digest(),
        #[cfg(test)]
        tags,
    )
}

#[allow(clippy::too_many_arguments)]
fn rules_digest_with_scoped(
    h: u64,
    program: Option<&crate::native::NativeProgram>,
    r: Rules,
    host_wave32: bool,
    scoped_rayquery: &[u8; 32],
    scoped_sites_plan: &[u8; 32],
    scoped_alike: &[u8; 32],
    scoped_own_bits: &[u8; 32],
    scoped_pairs: &[u8; 32],
    scoped_intersect: &[u8; 32],
    scoped_perm: &[u8; 32],
    scoped_counted: &[u8; 32],
    #[cfg(test)] mut tags: Option<&mut Vec<u64>>,
) -> [u8; 32] {
    let mut f = Feed(blake3::Hasher::new());
    let mut any = false;
    macro_rules! push_tag {
        ($tag:expr) => {{
            f.u64($tag);
            #[cfg(test)]
            if let Some(log) = tags.as_deref_mut() {
                log.push($tag);
            }
        }};
    }
    for rule in program.into_iter().flat_map(|p| code_rules(&p.code)) {
        let Code { len, fnv, from, to, words, every_host } = rule;
        push_tag!(1);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*from);
        f.usize(*to);
        f.list(words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    if let Some(p) = program
        && rt_fullres_reflections()
    {
        let (len, fnv) = (p.code.len(), code_key(&p.code));
        if let Some(&(_, _, bytes)) = FULLRES_REFLECTION_LDS.iter().find(|e| e.0 == len && e.1 == fnv) {
            push_tag!(18);
            f.u32(bytes);
            any = true;
        }
    }
    if r != Rules::default() {
        let Rules { swizzle_exec, unread } = r;
        push_tag!(2);
        f.bool(swizzle_exec);
        f.list(unread, |f, u| {
            let Unread { join, from, regs } = u;
            f.usize(*join);
            f.usize(*from);
            f.list(regs, |f, &r| f.reg(r));
        });
        any = true;
    }
    if let Some(rule) = rule_of(h) {
        push_tag!(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    let l = lowering_of(h);
    if l != Lowering::default() {
        let Lowering {
            alike, halves, batch, counted, chosen_samplers, own_barriers, ordered_views, exchanged_adds,
            bounded_scalar_reads, rounded_points, whole_quad_reads, local_wave_body, uint_buffer, water_fallback,
        } = l;
        push_tag!(4);
        for on in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(on);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        if let Some((user_data, dword)) = uint_buffer {
            f.u64(8);
            f.u64(u64::from(user_data));
            f.u32(dword);
        }
        if bounded_scalar_reads {
            f.u64(9);
        }
        if rounded_points {
            f.u64(10);
        }
        if whole_quad_reads {
            f.u64(11);
        }
        if water_fallback {
            f.u64(12);
        }
        if let Some((from, to)) = local_wave_body {
            f.u64(13);
            f.usize(from);
            f.usize(to);
        }
        any = true;
    }
    if idle_lds_reads_of(h) {
        push_tag!(5);
        any = true;
    }
    if stripped_gone_of(h) {
        push_tag!(6);
        any = true;
    }
    let has_site = super::sites::feed(h, &mut f);
    if has_site {
        #[cfg(test)]
        if let Some(log) = tags.as_deref_mut() {
            log.push(7);
        }
        push_tag!(11);
        f.bytes(scoped_rayquery);
        f.bytes(scoped_sites_plan);
        any = true;
    }
    if l.alike {
        push_tag!(12);
        f.bytes(scoped_alike);
        any = true;
    }
    if program.is_some_and(|p| tag13_gate(p, host_wave32)) {
        push_tag!(13);
        f.bytes(scoped_own_bits);
        any = true;
    }
    let features = program.map_or(crate::gfx10::CodeFeatures::ALL, |p| {
        crate::gfx10::scan_features(&p.patched_code())
    });
    let one_wave_loop = program.is_some_and(super::one_console_wave) && features.backward_branch;
    if host_wave32
        && ((rule_of(h) == Some(Rule::LanePairs)
            && program.is_none_or(|p| p.stage == crate::native::HwStage::Cs && p.wave64))
            || one_wave_loop)
    {
        push_tag!(14);
        f.bytes(scoped_pairs);
        any = true;
    }
    if features.bvh {
        push_tag!(15);
        f.bytes(scoped_intersect);
        any = true;
    }
    if features.perm_or_indexed_vgpr {
        push_tag!(16);
        f.bytes(scoped_perm);
        any = true;
    }
    if features.backward_branch || has_site {
        push_tag!(17);
        f.bytes(scoped_counted);
        any = true;
    }
    any |= raw_sites::feed_rr_raw(h, &mut f);
    if any { *f.0.finalize().as_bytes() } else { NO_RULES }
}

pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
            Reg::ModeIeee => self.u64(3),
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }

    pub(super) fn bytes(&mut self, v: &[u8]) {
        self.usize(v.len());
        self.0.update(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_point_samples_reach_the_lowering() {
        assert!(!ROUNDED_POINT_SAMPLES.is_empty());
        for &h in ROUNDED_POINT_SAMPLES {
            assert!(lowering_of(h).rounded_points, "{h:016x}");
        }
        assert!(!lowering_of(0).rounded_points);
    }

    #[test]
    fn local_wave_body_names_the_three_shadow_mask_programs_only() {
        use super::super::bitcode::opt::LOCAL_WAVE_BODY as ON;
        let expected = [
            (0x0a5e_cfee_6b79_e13b, 0x10b0, 0x7048),
            (0xbc76_c37f_9fa3_672b, 0x1080, 0x7018),
            (0x12b0_005a_30bc_18a9, 0x1250, 0x6fb8),
        ];
        assert_eq!(LOCAL_WAVE_BODY.len(), expected.len());
        for (h, from, to) in expected {
            assert!(from < to && from % 4 == 0 && to % 4 == 0, "{h:016x}");
            assert_eq!(rule_of(h), Some(Rule::WaveWide), "{h:016x}");
            assert_eq!(local_wave_body_of(h, ON), Some((from, to)), "{h:016x}");
            assert_eq!(local_wave_body_of(h, 0), None, "{h:016x}");
            assert_eq!(local_wave_body_of(h, 127), None, "{h:016x}");
        }
        assert_eq!(local_wave_body_of(0x0a5e_cfee_6b79_e13c, ON), None);
        assert_eq!(local_wave_body_of(0, ON), None);
    }

    #[test]
    fn whole_quad_reads_reach_the_lowering() {
        assert!(!WHOLE_QUAD_READS.is_empty());
        for &h in WHOLE_QUAD_READS {
            assert!(lowering_of(h).whole_quad_reads, "{h:016x}");
        }
        assert!(!lowering_of(0).whole_quad_reads);
    }

    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 17] = [
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("BOUNDED_SCALAR_READS", BOUNDED_SCALAR_READS.to_vec()),
            ("ROUNDED_POINT_SAMPLES", ROUNDED_POINT_SAMPLES.to_vec()),
            ("WHOLE_QUAD_READS", WHOLE_QUAD_READS.to_vec()),
            ("LOCAL_WAVE_BODY", LOCAL_WAVE_BODY.iter().map(|e| e.0).collect()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
            ("SSR_WAVEWIDE", SSR_WAVEWIDE.to_vec()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    #[test]
    fn rules_for_memoizes_the_digest_per_container() {
        let mut container = vec![0u8; 0x20];
        container[..4].copy_from_slice(b"DXBC");
        container[0x18..0x1c].copy_from_slice(&0x20u32.to_le_bytes());
        let hits = || DIGEST_CACHE_HITS.with(|h| h.get());
        let before = hits();
        let a = rules_for(&container);
        assert_eq!(hits(), before, "first call computes");
        let b = rules_for(&container);
        assert_eq!(a, b);
        assert_eq!(hits(), before + 1, "second call reuses the memo");
        container[4] = 1;
        let c = rules_for(&container);
        assert_eq!(hits(), before + 1, "a different container misses");
        assert_eq!(rules_for(&container), c);
        assert_eq!(hits(), before + 2, "its own entry hits");
    }

    #[test]
    fn fewer_mesh_vertices_move_a_key_only_when_asked() {
        assert_eq!(vertices_keyed([7; 32], None), [7; 32]);
        assert_ne!(vertices_keyed([7; 32], Some(96)), [7; 32]);
        assert_ne!(vertices_keyed([7; 32], Some(96)), vertices_keyed([7; 32], Some(64)));
    }

    #[test]
    fn scoped_and_core_sources_are_disjoint_and_unparsed_rules_stay_empty() {
        let core = crate::sources();
        let scoped = crate::scoped_sources();
        let (scoped, focus) = scoped.split_at(8);
        assert_eq!(focus.len(), 8);
        assert!(focus.iter().all(|s| !core.contains(s)));
        let aux = crate::aux_sources();
        assert!(!core.is_empty());
        assert_eq!(scoped.len(), 8);
        assert_eq!(aux.len(), 12);
        for s in scoped {
            assert!(!core.contains(s), "scoped source leaked into core sources");
            assert!(!aux.contains(s), "scoped source overlapped aux sources");
        }
        for s in aux {
            assert!(!core.contains(s), "aux source leaked into core sources");
        }
        assert_eq!(rules_for(b"not-a-dxbc"), NO_RULES);
    }

    fn cs_program(wave64: bool, threads: [u32; 3]) -> crate::native::NativeProgram {
        crate::native::NativeProgram {
            stage: crate::native::HwStage::Cs,
            wave64,
            vgprs: 0,
            layout: Vec::new(),
            used: Vec::new(),
            io: crate::native::StageIo::Cs(crate::native::ComputeIo { rsrc2: 0, threads }),
            code: 0xBF81_0000u32.to_le_bytes().to_vec(),
        }
    }

    #[test]
    fn tag13_gate_respects_wave64_cs_threads_and_host() {
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0001;
        assert_eq!(rule_of(UNLISTED), None);
        for threads in [[64, 1, 1], [8, 8, 1], [128, 1, 1]] {
            let p = cs_program(true, threads);
            let mut tags = Vec::new();
            let d = rules_digest(UNLISTED, Some(&p), Rules::default(), true, Some(&mut tags));
            assert!(tags.contains(&13), "threads {threads:?} on wave32 host must emit tag 13");
            assert_ne!(d, NO_RULES);

            tags.clear();
            let d_off = rules_digest(UNLISTED, Some(&p), Rules::default(), false, Some(&mut tags));
            assert!(!tags.contains(&13), "wave64 host must not emit tag 13");
            assert_eq!(d_off, NO_RULES);
        }

        let small = cs_program(true, [32, 1, 1]);
        let mut tags = Vec::new();
        let d_small = rules_digest(UNLISTED, Some(&small), Rules::default(), true, Some(&mut tags));
        assert!(!tags.contains(&13));
        assert_eq!(d_small, NO_RULES);

        let w32 = cs_program(false, [64, 1, 1]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&w32), Rules::default(), true, Some(&mut tags));
        assert!(!tags.contains(&13));

        for stage in [crate::native::HwStage::Ps, crate::native::HwStage::Vs] {
            let mut gfx = cs_program(true, [64, 1, 1]);
            gfx.stage = stage;
            gfx.io = crate::native::StageIo::None;
            tags.clear();
            let _ = rules_digest(UNLISTED, Some(&gfx), Rules::default(), true, Some(&mut tags));
            assert!(!tags.contains(&13), "{stage:?} must not emit tag 13");
        }
    }

    #[test]
    fn tag13_includes_local_waves() {
        const H: u64 = 0x1aa247ed3653b616;
        assert_eq!(rule_of(H), Some(Rule::LocalWaves));
        let p = cs_program(true, [128, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(H, Some(&p), Rules::default(), true, Some(&mut tags));
        assert!(tags.contains(&3));
        assert!(tags.contains(&13), "LocalWaves fallback must keep tag 13");
    }

    #[test]
    fn tag12_iff_alike() {
        let p = cs_program(true, [32, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(ALIKE[0], Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&4));
        assert!(tags.contains(&12), "ALIKE entry must emit tag 12: {tags:?}");

        tags.clear();
        let _ = rules_digest(0xDEAD_BEEF_CAFE_0002, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&12));
    }

    #[test]
    fn tag11_iff_sites() {
        let h_site = super::super::sites::first_table_hash();
        let p = cs_program(false, [64, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(h_site, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(
            tags.contains(&7) && tags.contains(&11) && tags.contains(&17),
            "sites entry must emit tags 7, 11, and 17: {tags:?}"
        );

        tags.clear();
        let _ = rules_digest(0xDEAD_BEEF_CAFE_0003, Some(&p), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&7) && !tags.contains(&11) && !tags.contains(&17));
    }

    #[test]
    fn tags_14_to_17_gate_by_rule_and_code_features() {
        let to_bytes = |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|w| w.to_le_bytes()).collect() };
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0004;

        let h_pairs = WHOLE
            .iter()
            .find(|(_, r)| *r == Rule::LanePairs)
            .expect("LanePairs rule entry")
            .0;
        let cs64 = cs_program(true, [64, 1, 1]);
        let mut tags = Vec::new();
        let _ = rules_digest(h_pairs, Some(&cs64), Rules::default(), true, Some(&mut tags));
        assert!(tags.contains(&14), "LanePairs wave64 CS on wave32 must emit tag 14: {tags:?}");
        tags.clear();
        let _ = rules_digest(h_pairs, Some(&cs64), Rules::default(), false, Some(&mut tags));
        assert!(!tags.contains(&14), "wave64 host must not emit tag 14: {tags:?}");

        let mut p_bvh = cs_program(false, [64, 1, 1]);
        p_bvh.code = to_bytes(&[0xF000_0000 | (0x67u32 << 18) | 1, 0x0000_0000, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_bvh), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&15) && !tags.contains(&16) && !tags.contains(&17), "{tags:?}");

        let mut p_perm = cs_program(false, [64, 1, 1]);
        p_perm.code = to_bytes(&[0xD400_0000 | (0x344 << 16), 0x0402_0000, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_perm), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&16) && !tags.contains(&15) && !tags.contains(&17), "{tags:?}");

        let mut p_loop = cs_program(false, [64, 1, 1]);
        p_loop.code = to_bytes(&[0x0600_0200, 0xBF82_FFFE, 0xBF81_0000]);
        tags.clear();
        let _ = rules_digest(UNLISTED, Some(&p_loop), Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&17) && !tags.contains(&15) && !tags.contains(&16), "{tags:?}");

        tags.clear();
        let _ = rules_digest(UNLISTED, None, Rules::default(), false, Some(&mut tags));
        assert!(tags.contains(&15) && tags.contains(&16) && tags.contains(&17), "{tags:?}");
    }

    #[test]
    fn tag14_keys_a_one_wave_program_with_a_loop_on_wave32() {
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0005;
        assert_eq!(rule_of(UNLISTED), None);
        let looping = |wave64: bool, threads: [u32; 3]| {
            let mut p = cs_program(wave64, threads);
            p.code = [0xBF80_0000u32, 0xBF82_FFFE, 0xBF81_0000]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            p
        };
        let tags = |p: &crate::native::NativeProgram, host_wave32: bool| {
            let mut tags = Vec::new();
            let _ = rules_digest(UNLISTED, Some(p), Rules::default(), host_wave32, Some(&mut tags));
            tags
        };
        for threads in [[64, 1, 1], [8, 8, 1]] {
            let p = looping(true, threads);
            assert!(tags(&p, true).contains(&14), "{threads:?} on wave32: {:?}", tags(&p, true));
            assert!(!tags(&p, false).contains(&14), "{threads:?} on wave64");
        }
        assert!(!tags(&looping(true, [128, 1, 1]), true).contains(&14), "two console waves");
        assert!(!tags(&looping(false, [64, 1, 1]), true).contains(&14), "console waves of 32");
        assert!(!tags(&cs_program(true, [64, 1, 1]), true).contains(&14), "no loop");
    }

    #[test]
    fn flipping_each_scoped_digest_changes_only_matching_programs() {
        let to_bytes = |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|w| w.to_le_bytes()).collect() };
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0011;
        let h_site = super::super::sites::first_table_hash();
        let h_alike = ALIKE[0];
        let h_pairs = WHOLE.iter().find(|(_, r)| *r == Rule::LanePairs).unwrap().0;

        let p_plain = cs_program(false, [64, 1, 1]);
        let p_own_off = cs_program(true, [32, 1, 1]);
        let p_own_on = cs_program(true, [64, 1, 1]);
        let p_pairs = {
            let mut p = cs_program(true, [32, 1, 1]);
            p.code = vec![0x00, 0x00, 0x81, 0xBF];
            p
        };
        let mut p_bvh = cs_program(false, [64, 1, 1]);
        p_bvh.code = to_bytes(&[0xF000_0000 | (0x67u32 << 18) | 1, 0x0000_0000, 0xBF81_0000]);
        let mut p_perm = cs_program(false, [64, 1, 1]);
        p_perm.code = to_bytes(&[0xD400_0000 | (0x344 << 16), 0x0402_0000, 0xBF81_0000]);
        let mut p_loop = cs_program(false, [64, 1, 1]);
        p_loop.code = to_bytes(&[0x0600_0200, 0xBF82_FFFE, 0xBF81_0000]);

        let base: [[u8; 32]; 8] = std::array::from_fn(|i| [0x10 + i as u8; 32]);
        let eval = |d: &[[u8; 32]; 8]| -> Vec<[u8; 32]> {
            vec![
                rules_digest_with_scoped(h_site, Some(&p_plain), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(h_alike, Some(&p_own_off), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_own_on), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(h_pairs, Some(&p_pairs), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_bvh), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_perm), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_loop), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
                rules_digest_with_scoped(UNLISTED, Some(&p_plain), Rules::default(), true, &d[0], &d[1], &d[2], &d[3], &d[4], &d[5], &d[6], &d[7], None),
            ]
        };

        let ref_out = eval(&base);
        let expected: [&[usize]; 8] = [&[0], &[0], &[1], &[2], &[3], &[4], &[5], &[0, 6]];
        for (slot, want_changed) in expected.iter().enumerate() {
            let mut mutated = base;
            mutated[slot][0] ^= 1;
            let got = eval(&mutated);
            for (idx, (g, r)) in got.iter().zip(ref_out.iter()).enumerate() {
                assert_eq!(
                    g != r,
                    want_changed.contains(&idx),
                    "slot {slot} flip mismatched at program index {idx}"
                );
            }
        }
    }

    #[test]
    fn flipping_rayquery_alike_own_bits_changes_only_matching_programs() {
        const UNLISTED: u64 = 0xDEAD_BEEF_CAFE_0010;
        let h_site = super::super::sites::first_table_hash();
        let h_alike = ALIKE[0];
        let p_w32 = cs_program(false, [64, 1, 1]);
        let p_own_off = cs_program(true, [32, 1, 1]);
        let p_own_on = cs_program(true, [64, 1, 1]);

        let d_rq0 = [0x11u8; 32];
        let d_al0 = [0x22u8; 32];
        let d_ob0 = [0x33u8; 32];
        let flip = |mut d: [u8; 32]| {
            d[0] ^= 1;
            d
        };
        let compute = |h, p: &crate::native::NativeProgram, hw32, rq: &[u8; 32], al: &[u8; 32], ob: &[u8; 32]| {
            let k = [0x44u8; 32];
            rules_digest_with_scoped(h, Some(p), Rules::default(), hw32, rq, &k, al, ob, &k, &k, &k, &k, None)
        };
        let baseline = [
            compute(h_site, &p_w32, true, &d_rq0, &d_al0, &d_ob0),
            compute(h_alike, &p_own_off, true, &d_rq0, &d_al0, &d_ob0),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &d_al0, &d_ob0),
            compute(UNLISTED, &p_w32, true, &d_rq0, &d_al0, &d_ob0),
        ];

        let after_rq = [
            compute(h_site, &p_w32, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(h_alike, &p_own_off, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(UNLISTED, &p_own_on, true, &flip(d_rq0), &d_al0, &d_ob0),
            compute(UNLISTED, &p_w32, true, &flip(d_rq0), &d_al0, &d_ob0),
        ];
        assert_ne!(after_rq[0], baseline[0]);
        assert_eq!(after_rq[1..], baseline[1..]);

        let after_al = [
            compute(h_site, &p_w32, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(h_alike, &p_own_off, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &flip(d_al0), &d_ob0),
            compute(UNLISTED, &p_w32, true, &d_rq0, &flip(d_al0), &d_ob0),
        ];
        assert_ne!(after_al[1], baseline[1]);
        assert_eq!(after_al[0], baseline[0]);
        assert_eq!(after_al[2..], baseline[2..]);

        let after_ob = [
            compute(h_site, &p_w32, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(h_alike, &p_own_off, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(UNLISTED, &p_own_on, true, &d_rq0, &d_al0, &flip(d_ob0)),
            compute(UNLISTED, &p_w32, true, &d_rq0, &d_al0, &flip(d_ob0)),
        ];
        assert_ne!(after_ob[2], baseline[2]);
        assert_eq!(after_ob[..2], baseline[..2]);
        assert_eq!(after_ob[3], baseline[3]);

        let w64_base = compute(UNLISTED, &p_own_on, false, &d_rq0, &d_al0, &d_ob0);
        let w64_flip = compute(UNLISTED, &p_own_on, false, &d_rq0, &d_al0, &flip(d_ob0));
        assert_eq!(w64_flip, w64_base);
    }

    #[test]
    fn digest_injective_over_tables() {
        let mut all_hashes: Vec<u64> = WHOLE
            .iter()
            .map(|e| e.0)
            .chain(OWN_BARRIERS.iter().map(|e| e.0))
            .chain(IDLE_LDS_READS.iter().copied())
            .chain(ALIKE.iter().copied())
            .chain(HALF_WAVE_LDS.iter().copied())
            .chain(BATCHED_LANE_READS.iter().copied())
            .chain(COUNTED_VIEWS.iter().copied())
            .chain(CHOSEN_SAMPLERS.iter().copied())
            .chain(ORDERED_VIEWS.iter().copied())
            .chain(EXCHANGED_ADDS.iter().copied())
            .chain(ROUNDED_POINT_SAMPLES.iter().copied())
            .chain(WHOLE_QUAD_READS.iter().copied())
            .chain(STRIPPED_GONE.iter().copied())
            .chain(SSR_WAVEWIDE.iter().copied())
            .chain([0x9991e29feaa26e3e, 0x67353810417f6c19, 0x4e9b58cc637d9272])
            .chain(super::super::sites::table_hashes())
            .collect();
        all_hashes.sort_unstable();
        all_hashes.dedup();

        let site_digest = |h: u64| -> Option<[u8; 32]> {
            let mut f = Feed(blake3::Hasher::new());
            super::super::sites::feed(h, &mut f).then(|| *f.0.finalize().as_bytes())
        };
        let mut rows: Vec<(u64, [u8; 32])> = all_hashes
            .into_iter()
            .map(|h| (h, rules_digest(h, None, Rules::default(), false, None)))
            .collect();
        for i in 0..rows.len() {
            for j in (i + 1)..rows.len() {
                let (h1, d1) = rows[i];
                let (h2, d2) = rows[j];
                let eq_vals = rule_of(h1) == rule_of(h2)
                    && lowering_of(h1) == lowering_of(h2)
                    && idle_lds_reads_of(h1) == idle_lds_reads_of(h2)
                    && stripped_gone_of(h1) == stripped_gone_of(h2)
                    && site_digest(h1) == site_digest(h2);
                assert_eq!(d1 == d2, eq_vals, "digest equality mismatch for {h1:#018x} vs {h2:#018x}");
            }
        }
        rows.clear();
    }

    #[test]
    fn water_fallback_loads_name_the_water_resolve_only() {
        assert!(water_fallback_load(WATER_RESOLVE, 0x12244));
        assert!(water_fallback_load(WATER_RESOLVE, 0x12594));
        assert!(!water_fallback_load(WATER_RESOLVE, 0x112bc));
        assert!(!water_fallback_load(WATER_RESOLVE, 0x127b8));
        assert!(!water_fallback_load(0, 0x12244));
        assert!(lowering_with(WATER_RESOLVE, true).water_fallback);
        assert!(!lowering_with(WATER_RESOLVE, false).water_fallback);
        assert!(!lowering_with(0, true).water_fallback);
    }

    #[test]
    fn bounded_scalar_reads_name_the_decoration_blur_only() {
        for h in [0xfd67_a8f1_ed9d_bd52, 0x99c7_7b68_6a2d_332c] {
            let on = Lowering { bounded_scalar_reads: true, ..Lowering::default() };
            assert_eq!(lowering_of(h), on, "{h:016x}");
        }
        assert!(!lowering_of(0xfd67_a8f1_ed9d_bd53).bounded_scalar_reads);
        assert_eq!(BOUNDED_SCALAR_READS.len(), 2);
    }

    #[test]
    fn classifier_uint_gates_only_the_three_classifiers() {
        const CLASSIFIERS: [u64; 3] = [0x9991e29feaa26e3e, 0x67353810417f6c19, 0x4e9b58cc637d9272];
        for h in CLASSIFIERS {
            assert_eq!(lowering_of_with_uint(h, false).uint_buffer, None, "{h:016x} off");
            assert_eq!(lowering_of_with_uint(h, true).uint_buffer, Some((4, 480)), "{h:016x} on");
        }
        assert_eq!(lowering_of_with_uint(0x9991_e29f_eaa2_6e3f, true).uint_buffer, None);
        assert_eq!(lowering_of_with_uint(0x9991_e29f_eaa2_6e3f, false).uint_buffer, None);
        assert!(classifier_uint_for(None, true));
        assert!(classifier_uint_for(None, false));
        assert!(classifier_uint_for(Some(true), false));
        assert!(!classifier_uint_for(Some(false), true));
        assert!(!classifier_uint_for(Some(false), false));
        assert!(
            crate::SWITCHES.contains(&"LEILA_CLASSIFIER_UINT"),
            "LEILA_CLASSIFIER_UINT must be in SWITCHES so cache keys stay isolated"
        );
    }
}

#[cfg(test)]
mod tiled_shadow_tests {
    use super::{
        Rule, TILED_SHADOW_CROSS_LANE, WHOLE, parse_tiled_shadow_pairs, resolve_tiled_shadow_pairs,
        rule_for_host, stripped_gone_of,
    };

    const SHADOWS: [u64; 9] = [
        0xd7db57731ada919b,
        0xb4b0427232707598,
        0xabd7a22106898c66,
        0xf133e35efed2a48a,
        0x20b78ee12ecdb57d,
        0xce79e9eba7ae0348,
        0xfa0bd10a35bfef3c,
        0x922e1d0ee1e19a85,
        0xbe6ce5d849d51127,
    ];

    #[test]
    fn cascades_alpha_pairs_on_nvidia_only() {
        let alpha = 0x922e_1d0e_e1e1_9a85;
        assert_eq!(rule_for_host(alpha, true, true, 0, false), Some(Rule::LanePairs));
        assert_eq!(rule_for_host(alpha, false, true, 0, false), None);
        for h in SHADOWS.into_iter().filter(|&h| h != alpha) {
            assert_eq!(
                rule_for_host(h, true, true, 0, false),
                rule_for_host(h, false, true, 0, false)
            );
        }
    }

    #[test]
    fn cross_lane_tiled_shadows_take_fallback_forms_under_wine() {
        assert_eq!(parse_tiled_shadow_pairs(Some("1")), Some(true));
        assert_eq!(parse_tiled_shadow_pairs(Some(" ON ")), Some(true));
        assert_eq!(parse_tiled_shadow_pairs(Some("0")), Some(false));
        assert_eq!(parse_tiled_shadow_pairs(Some("off")), Some(false));
        assert_eq!(parse_tiled_shadow_pairs(Some("pairs")), None);
        assert_eq!(parse_tiled_shadow_pairs(None), None);
        assert!(resolve_tiled_shadow_pairs(None, false));
        assert!(!resolve_tiled_shadow_pairs(None, true));
        assert!(resolve_tiled_shadow_pairs(Some(true), true));
        assert!(!resolve_tiled_shadow_pairs(Some(false), false));

        assert_eq!(TILED_SHADOW_CROSS_LANE.len(), 6);
        for h in TILED_SHADOW_CROSS_LANE {
            assert_eq!(rule_for_host(h, true, false, 0, false), None, "{h:#018x}");
            assert_eq!(rule_for_host(h, false, false, 0, false), None, "{h:#018x}");
            let nvidia_only = h == 0x922e_1d0e_e1e1_9a85;
            assert_eq!(rule_for_host(h, true, true, 0, false), Some(Rule::LanePairs), "{h:#018x}");
            assert_eq!(
                rule_for_host(h, false, true, 0, false),
                if nvidia_only { None } else { Some(Rule::LanePairs) },
                "{h:#018x}"
            );
            assert!(stripped_gone_of(h), "{h:#018x}");
        }
        for h in [0x804b_342c_b4b9_d1e9, 0xab54_55fc_6abb_804f, 0xd7db_5773_1ada_919b] {
            assert_eq!(rule_for_host(h, true, true, 0, false), Some(Rule::LanePairs), "{h:#018x}");
            assert_eq!(rule_for_host(h, true, false, 0, false), Some(Rule::LanePairs), "{h:#018x}");
        }
        for &(h, rule) in WHOLE {
            if rule == Rule::LanePairs && !TILED_SHADOW_CROSS_LANE.contains(&h) {
                assert_eq!(rule_for_host(h, false, false, 0, false), Some(rule), "{h:#018x}");
            }
        }
    }

    #[test]
    fn wave32_lane_pairs_switch_selects_the_runaway_programs() {
        use super::{Rule, TEST_WAVE32_LANE_PAIRS, WHOLE, rule_for_host_with, rule_of, rules_digest, wave32_lane_pairs};

        let hashes = [
            (0x1f1f_bd86_759b_3da2, None),
            (0x2561_af95_77c4_7289, Some(Rule::WaveWideMade)),
        ];
        let was = TEST_WAVE32_LANE_PAIRS.replace(Some(false));
        for (h, before) in hashes {
            assert_eq!(rule_of(h), before, "{h:016x} default");
            assert_eq!(rule_for_host_with(h, true, true, 0, false, false), before, "{h:016x} off");
            assert_eq!(rule_for_host_with(h, false, true, 0, false, false), before, "{h:016x} off amd");
        }
        assert_eq!(
            rule_for_host_with(0xe4a9_f58e_3acf_cf7b, true, true, 0, false, true),
            Some(Rule::ConsoleBranches)
        );
        TEST_WAVE32_LANE_PAIRS.set(Some(true));
        for (h, _) in hashes {
            assert_eq!(rule_of(h), Some(Rule::LanePairs), "{h:016x} on");
            assert_eq!(rule_for_host_with(h, true, true, 0, true, false), Some(Rule::LanePairs));
            assert_eq!(rule_for_host_with(h, false, true, 0, true, false), Some(Rule::LanePairs));
        }
        assert_eq!(WHOLE.iter().find(|e| e.0 == 0x1f1f_bd86_759b_3da2), None);
        let p = crate::native::NativeProgram {
            stage: crate::native::HwStage::Cs,
            wave64: true,
            vgprs: 0,
            layout: Vec::new(),
            used: Vec::new(),
            io: crate::native::StageIo::Cs(crate::native::ComputeIo { rsrc2: 0, threads: [64, 1, 1] }),
            code: 0xBF81_0000u32.to_le_bytes().to_vec(),
        };
        let mut tags = Vec::new();
        let _ = rules_digest(0x2561_af95_77c4_7289, Some(&p), Default::default(), true, Some(&mut tags));
        assert!(tags.contains(&3) && tags.contains(&14), "{tags:?}");
        TEST_WAVE32_LANE_PAIRS.set(Some(false));
        tags.clear();
        let _ = rules_digest(0x2561_af95_77c4_7289, Some(&p), Default::default(), true, Some(&mut tags));
        assert!(tags.contains(&3) && !tags.contains(&14), "{tags:?}");
        TEST_WAVE32_LANE_PAIRS.set(was);
        assert!(!wave32_lane_pairs());
    }

    #[test]
    fn every_shadow_program_is_stripped_gone() {
        for h in SHADOWS {
            assert!(stripped_gone_of(h), "{h:#018x}");
        }
    }
}

#[cfg(test)]
mod glass_leave_at_kill_tests {
    use super::{GLASS_LEAVE_AT_KILL, glass_leave_at_kill_asked};

    #[test]
    fn glass_leave_at_kill_names_the_two_glass_programs_and_is_opt_in() {
        assert_eq!(GLASS_LEAVE_AT_KILL, [0xb375_6505_5f2f_7d3b, 0xc5d4_ff74_b695_d1f2]);
        assert!(glass_leave_at_kill_asked(Some("1")));
        assert!(glass_leave_at_kill_asked(Some(" 1 ")));
        for v in [None, Some(""), Some("0"), Some("on"), Some("true"), Some("2")] {
            assert!(!glass_leave_at_kill_asked(v), "{v:?}");
        }
    }
}

#[cfg(test)]
mod alpha_resolve_grid_tests {
    use super::alpha_resolve_grid_asked;

    #[test]
    fn alpha_resolve_grid_is_opt_in() {
        assert!(alpha_resolve_grid_asked(Some("1")));
        assert!(alpha_resolve_grid_asked(Some(" 1 ")));
        for v in [None, Some(""), Some("0"), Some("on"), Some("true"), Some("2"), Some("alpha")] {
            assert!(!alpha_resolve_grid_asked(v), "{v:?}");
        }
    }
}

#[cfg(test)]
mod ssr_wavewide_tests {
    use super::{Rule, SSR_WAVEWIDE, WHOLE, rule_for_host};

    #[test]
    fn repairs_are_on_unless_zero() {
        for on in [None, Some(""), Some("1")] {
            assert!(super::on_unless_zero(on), "{on:?}");
        }
        assert!(!super::on_unless_zero(Some(" 0 ")));
    }

    #[test]
    fn local_shadow_screen_space_passes_pair_lanes_with_lds() {
        for h in [0x888a_f37a_584a_cf98u64, 0xeb9a_057a_81d1_8c42] {
            assert_eq!(rule_for_host(h, true, true, 0, false), Some(Rule::LanePairs));
            assert_eq!(rule_for_host(h, false, true, 0, false), Some(Rule::LanePairs));
            assert!(super::lane_pairs_lds(h));
        }
        assert!(!super::lane_pairs_lds(0));
    }

    #[test]
    fn fullres_reflections_switch_is_literal_one() {
        assert!(!super::rt_fullres_reflections_of(None));
        assert!(!super::rt_fullres_reflections_of(Some("")));
        assert!(!super::rt_fullres_reflections_of(Some("0")));
        assert!(super::rt_fullres_reflections_of(Some("1")));
        assert!(super::rt_fullres_reflections_of(Some(" 1 ")));
        assert!(!super::rt_fullres_reflections_of(Some("true")));
    }

    #[test]
    fn ssr_pre_passes_are_wave_wide_only_when_asked() {
        assert_eq!(SSR_WAVEWIDE[..2], [super::SSR_OPAQUE, super::SSR_ALPHA]);
        assert_eq!(SSR_WAVEWIDE[2..], super::SSR_REST);
        assert_eq!(super::ssr_wavewide_of(None), 0);
        assert_eq!(super::ssr_wavewide_of(Some("0")), 0);
        assert_eq!(super::ssr_wavewide_of(Some("true")), 0);
        assert_eq!(super::ssr_wavewide_of(Some("1")), 7);
        assert_eq!(super::ssr_wavewide_of(Some(" alpha ")), 2);
        for &h in SSR_WAVEWIDE {
            assert!(WHOLE.iter().all(|e| e.0 != h), "{h:#018x} in WHOLE");
            for nvidia in [false, true] {
                assert_eq!(rule_for_host(h, nvidia, true, 7, false), Some(Rule::WaveWide));
                assert_eq!(rule_for_host(h, nvidia, true, 0, false), None);
            }
        }
        for nvidia in [false, true] {
            for h in super::SSR_REST {
                assert_eq!(rule_for_host(h, nvidia, true, 2, false), None);
            }
            assert_eq!(rule_for_host(super::SSR_ALPHA, nvidia, true, 2, false), Some(Rule::WaveWide));
            assert_eq!(rule_for_host(super::SSR_OPAQUE, nvidia, true, 2, false), None);
        }
        for &(h, rule) in WHOLE {
            if h == super::WATER_GENERATOR {
                continue;
            }
            assert_eq!(rule_for_host(h, false, true, 7, false), Some(rule));
            assert_eq!(rule_for_host(h, false, true, 2, false), Some(rule));
            assert_eq!(rule_for_host(h, false, true, 0, false), Some(rule));
        }
    }
}

#[cfg(test)]
mod shadow_console_branches_tests {
    use super::{Rule, WHOLE, rule_for_host};

    #[test]
    fn screen_space_only_traces_run_console_branches_only_when_asked() {
        let passes: [u64; 2] = [0x888a_f37a_584a_cf98, 0xeb9a_057a_81d1_8c42];
        for h in passes {
            assert!(WHOLE.iter().all(|e| e.0 != h), "{h:#018x} in WHOLE");
            for nvidia in [false, true] {
                assert_eq!(rule_for_host(h, nvidia, true, 0, true), Some(Rule::ConsoleBranches));
                assert_eq!(rule_for_host(h, nvidia, true, 0, false), Some(Rule::LanePairs));
            }
        }
        for &(h, rule) in WHOLE {
            if h == super::WATER_GENERATOR {
                continue;
            }
            assert_eq!(rule_for_host(h, false, true, 0, true), Some(rule));
            assert_eq!(rule_for_host(h, false, true, 0, false), Some(rule));
        }
    }
}

#[cfg(test)]
mod auto_lane_pairs_tests {
    use super::{auto_lane_pairs_value, auto_pair_host};

    #[test]
    fn auto_pair_host_is_native_nvidia_fixed_wave32_only() {
        assert!(auto_pair_host(true, false, true, 32, 32));
        assert!(!auto_pair_host(false, false, true, 32, 32));
        assert!(!auto_pair_host(true, true, true, 32, 32));
        assert!(!auto_pair_host(true, false, false, 32, 32));
        assert!(!auto_pair_host(true, false, true, 32, 64));
        assert!(!auto_pair_host(true, false, true, 64, 64));
    }

    #[test]
    fn auto_lane_pairs_switch_is_opt_in() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("no"), Some("2")] {
            assert!(!auto_lane_pairs_value(off), "off: {off:?}");
        }
        for on in ["1", "on", "true", "yes", " 1 ", "ON"] {
            assert!(auto_lane_pairs_value(Some(on)), "on: {on:?}");
        }
    }
}

#[cfg(test)]
mod water_ultra_gi_tests {
    use super::{
        CODE, Rule, TEST_WATER_ULTRA_GI, WATER_GENERATOR, WATER_RULES, WHOLE, raw_reflections_asked, rule_for_host,
        water_rule,
    };

    #[test]
    fn raw_reflections_ask_for_the_water_rules_by_their_own_values() {
        for on in ["1", " 1 ", "arm", "ARM"] {
            assert!(raw_reflections_asked(on), "{on:?}");
        }
        for off in ["", "0", "off", "on", "2"] {
            assert!(!raw_reflections_asked(off), "{off:?}");
        }
    }

    #[test]
    fn water_reflection_rules_are_present_and_gated() {
        for &(len, fnv) in &WATER_RULES {
            let count = CODE.iter().filter(|r| r.len == len && r.fnv == fnv).count();
            assert!(count > 0, "no code rules for len {len} fnv {fnv:#x}");
            assert_eq!(count, if len == 78528 { 6 } else { 3 });
        }
        assert_eq!(CODE.iter().filter(|r| water_rule(r)).count(), 9);
        assert!(CODE.iter().filter(|r| !water_rule(r)).all(|r| !(r.len == 78528 && r.fnv == 0x50dd_1599_dd20_8467)));
        assert_eq!(WHOLE.iter().find(|e| e.0 == WATER_GENERATOR).map(|e| e.1), Some(Rule::LocalWaves));
        let was = TEST_WATER_ULTRA_GI.replace(Some(false));
        let off: Vec<_> = WHOLE.iter().map(|&(h, _)| rule_for_host(h, false, true, 0, false)).collect();
        for nvidia in [false, true] {
            assert_eq!(rule_for_host(WATER_GENERATOR, nvidia, true, 0, false), None);
        }
        TEST_WATER_ULTRA_GI.set(Some(true));
        for nvidia in [false, true] {
            assert_eq!(rule_for_host(WATER_GENERATOR, nvidia, true, 0, false), Some(Rule::LocalWaves));
        }
        for (&(h, _), before) in WHOLE.iter().zip(off) {
            if h != WATER_GENERATOR {
                assert_eq!(rule_for_host(h, false, true, 0, false), before, "{h:#018x}");
            }
        }
        TEST_WATER_ULTRA_GI.set(was);
    }
}
