pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

pub(crate) const SCOPED_ALIKE: &str = include_str!("emit/alike.rs");
pub(crate) const SCOPED_OWN_BITS: &str = include_str!("emit/own_bits.rs");
pub(crate) const SCOPED_RAYQUERY: &str = include_str!("emit/rayquery.rs");
pub(crate) const SCOPED_SITES_PLAN: &str = include_str!("emit/sites/plan.rs");
pub(crate) const SCOPED_PAIRS: &str = include_str!("emit/bitcode/pairs.rs");
pub(crate) const SCOPED_INTERSECT: &str = include_str!("emit/intersect.rs");
pub(crate) const SCOPED_PERM: &str = include_str!("emit/lower/perm.rs");
pub(crate) const SCOPED_COUNTED: &str = include_str!("emit/counted.rs");
pub(crate) const SCOPED_FOCUS: &str = include_str!("emit/focus.rs");
pub(crate) const SCOPED_CUBE_ARRAY: &str = include_str!("emit/cube_array.rs");
pub(crate) const SCOPED_WIDE_VIEWS: &str = include_str!("emit/lower/promote/wide_views.rs");
pub(crate) const SCOPED_UNIFORM_JOINS: &str = include_str!("emit/uniform_joins.rs");
pub(crate) const SCOPED_BRANCH_GRADIENTS: &str = include_str!("emit/lower/branch_gradients.rs");

pub fn sources() -> &'static [&'static str] {
    &[
        include_str!("bvh.rs"),
        include_str!("dxbc.rs"),
        include_str!("dxil.rs"),
        include_str!("emit/bitcode.rs"),
        include_str!("emit/bitcode/opt.rs"),
        include_str!("emit/bitcode/opt/guarded_facts.rs"),
        include_str!("emit/bitcode/opt/licm.rs"),
        include_str!("emit/bitcode/opt/profiles.rs"),
        include_str!("emit/bitcode/opt/range.rs"),
        include_str!("emit/bitcode/opt/uniform.rs"),
        include_str!("emit/bitcode/opt/wave_gates.rs"),
        include_str!("emit/bitcode/opt/wide.rs"),
        include_str!("emit/bitcode/opt/shift_wide.rs"),
        include_str!("emit/bitcode/opt/select_trees.rs"),
        include_str!("emit/bitcode/opt/waterfall.rs"),
        include_str!("emit/bitcode/opt/waterfall/register.rs"),
        include_str!("emit/bitcode/opt/place.rs"),
        include_str!("emit/by_hash.rs"),
        include_str!("emit/container.rs"),
        include_str!("emit/halves.rs"),
        include_str!("emit/lower.rs"),
        include_str!("emit/lower/dot.rs"),
        include_str!("emit/lower/promote.rs"),
        include_str!("emit/lower/root_srv.rs"),
        include_str!("emit/meshexact.rs"),
        include_str!("emit/made.rs"),
        include_str!("emit/mod.rs"),
        include_str!("emit/sampler.rs"),
        include_str!("emit/shader.rs"),
        include_str!("emit/sites.rs"),
        include_str!("emit/threading.rs"),
        include_str!("emit/wave.rs"),
        include_str!("gfx10/fields.rs"),
        include_str!("gfx10/mod.rs"),
        include_str!("gfx10/opcodes.rs"),
        include_str!("gfx10/sp3.rs"),
        include_str!("io.rs"),
        include_str!("ir.rs"),
        include_str!("lib.rs"),
        include_str!("native.rs"),
        include_str!("resource.rs"),
        include_str!("spill.rs"),
        include_str!("structure.rs"),
    ]
}

pub fn scoped_sources() -> &'static [&'static str] {
    &[
        SCOPED_ALIKE,
        SCOPED_OWN_BITS,
        SCOPED_RAYQUERY,
        SCOPED_SITES_PLAN,
        SCOPED_PAIRS,
        SCOPED_INTERSECT,
        SCOPED_PERM,
        SCOPED_COUNTED,
        SCOPED_FOCUS,
        SCOPED_CUBE_ARRAY,
        SCOPED_WIDE_VIEWS,
        SCOPED_UNIFORM_JOINS,
        SCOPED_BRANCH_GRADIENTS,
    ]
}

pub fn aux_sources() -> &'static [&'static str] {
    &[
        include_str!("emit/bitcode/opt/licm/tests.rs"),
        include_str!("emit/bitcode/opt/range/tests.rs"),
        include_str!("emit/bitcode/opt/uniform/tests.rs"),
        include_str!("emit/bitcode/opt/wide/tests.rs"),
        include_str!("emit/buffer_tests.rs"),
        include_str!("emit/host.rs"),
        include_str!("emit/partial_wave_tests.rs"),
        include_str!("emit/rect.rs"),
        include_str!("emit/validator.rs"),
        include_str!("ir/tests.rs"),
    ]
}

pub const SWITCHES: &[&str] = &[
    "LEILA_ALPHA_RESOLVE_GRID",
    "LEILA_AUTO_LANE_PAIRS",
    "LEILA_BARRIER_UAV_FENCE",
    "LEILA_BRANCH_PLAIN",
    "LEILA_BVH_FENCES",
    "LEILA_CLASSIFIER_UINT",
    "LEILA_COHERENT_VIEWS",
    "LEILA_DEFER_DISCARDS",
    "LEILA_EARLY_DEPTH_RECOVER",
    "LEILA_FAST_FP",
    "LEILA_FINITE_MUL",
    "LEILA_CLASS_CONE",
    "LEILA_CLASS_VARS",
    "LEILA_CLASS_SIGN",
    "LEILA_F16_ROUND_NATIVE",
    "LEILA_DOM_WIDE",
    "LEILA_SELECT_TREES",
    "LEILA_DIRECT_BASE",
    "LEILA_DIRECT_CBV",
    "LEILA_DIRECT_WIDE",
    "LEILA_USER_DENSE",
    "LEILA_MED3_CLAMP",
    "LEILA_MUL_HI_NATIVE",
    "LEILA_GLASS_LEAVE_AT_KILL",
    "LEILA_GLOBAL_UAV_FENCE",
    "LEILA_HEAP_FIRST_LANE",
    "LEILA_HEAP_NONUNIFORM",
    "LEILA_HOIST_CAP",
    "LEILA_INTEL_LDS_FENCE",
    "LEILA_INTEL_PERM_UBFE",
    "LEILA_INT_IMAGE_STORE",
    "LEILA_JOIN_EDGES",
    "LEILA_KILLS_GO_ON",
    "LEILA_LDS_MEET_ALL",
    "LEILA_LOOP_EXIT",
    "LEILA_LOOP_REPORT",
    "LEILA_MESH_EDGE_FLAGS",
    "LEILA_MESH_EXACT",
    "LEILA_MESH_THREAD_BOUNDS",
    "LEILA_MESH_WAVE32",
    "LEILA_NVIDIA_AMD_PATHS",
    "LEILA_NVIDIA_NO_REUSE_4E296B18",
    "LEILA_NO_LIVE_QUADS",
    "LEILA_NO_LIVE_QUADS_LEARN",
    "LEILA_QUAD_LIVE",
    "LEILA_RDNA_FLOAT",
    "LEILA_RQ_AFTER_HIT",
    "LEILA_RT_FULLRES_REFLECTIONS",
    "LEILA_RT_NO_HIT",
    "LEILA_RT_SHADOW_CONSOLEBRANCHES",
    "LEILA_RT_WALKS_MISS",
    "LEILA_SHADER_LOOP_LIMIT",
    "LEILA_SHADER_OPT",
    "LEILA_GI_RAW",
    "LEILA_PIXEL_TABLE",
    "LEILA_BIND_DIRECT",
    "LEILA_BIND_BUNDLE",
    "LEILA_BUNDLE_PIXEL_ONLY",
    "LEILA_PROMOTE_TABLES",
    "LEILA_PROMOTE_RAW",
    "LEILA_PROMOTE_CBV",
    "LEILA_PROMOTE_TYPED",
    "LEILA_PROMOTE_SAMPLERS",
    "LEILA_SHADER_FORWARD",
    "LEILA_SHADER_SCHEDULE",
    "LEILA_SHADER_TABLE_BOUNDS",
    "LEILA_SHADER_NATIVE_GATES",
    "LEILA_SHADER_PROFILES",
    "LEILA_SHADER_TRY",
    "LEILA_SHIFT_CLAMP",
    "LEILA_SPLIT_JOIN",
    "LEILA_SSR_WAVEWIDE",
    "LEILA_TILED_SHADOW_PAIRS",
    "LEILA_WATER_ULTRA_GI",
    "LEILA_WATER_UNWRITTEN",
    "LEILA_WAVE32_LANE_PAIRS",
    "LEILA_WAVE_MADE",
    "LEILA_WHOLE_QUAD_READS",
];

pub const RULE_SWITCHES: &[&str] = &["LEILA_SSR_WAVEWIDE", "LEILA_SHADER_TRY"];
