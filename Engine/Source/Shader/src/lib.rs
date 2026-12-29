pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod identity;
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

fn with_translation_setting<T: Copy + 'static, R>(
    key: &'static std::thread::LocalKey<std::cell::Cell<T>>,
    value: T,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore<'a, T: Copy>(&'a std::cell::Cell<T>, T);
    impl<T: Copy> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }

    key.with(|cell| {
        let _restore = Restore(cell, cell.replace(value));
        f()
    })
}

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

pub fn sources() -> &'static [&'static str] {
    &[
        "bvh.rs",
        "dxbc.rs",
        "dxil.rs",
        "emit/bitcode.rs",
        "emit/bitcode/opt.rs",
        "emit/bitcode/opt/guarded_facts.rs",
        "emit/bitcode/opt/licm.rs",
        "emit/bitcode/opt/profiles.rs",
        "emit/bitcode/opt/range.rs",
        "emit/bitcode/opt/uniform.rs",
        "emit/bitcode/opt/wave_gates.rs",
        "emit/bitcode/opt/wide.rs",
        "emit/bitcode/opt/shift_wide.rs",
        "emit/bitcode/opt/select_trees.rs",
        "emit/bitcode/opt/waterfall.rs",
        "emit/bitcode/opt/waterfall/register.rs",
        "emit/bitcode/opt/place.rs",
        "emit/bitcode/ahead.rs",
        "emit/by_hash.rs",
        "emit/container.rs",
        "emit/halves.rs",
        "emit/lean.rs",
        "emit/lower.rs",
        "emit/lower/dot.rs",
        "emit/lower/promote.rs",
        "emit/lower/root_srv.rs",
        "emit/meshexact.rs",
        "emit/made.rs",
        "emit/mod.rs",
        "emit/sampler.rs",
        "emit/shader.rs",
        "emit/sites.rs",
        "emit/threading.rs",
        "emit/wave.rs",
        "gfx10/fields.rs",
        "gfx10/mod.rs",
        "gfx10/opcodes.rs",
        "gfx10/sp3.rs",
        "io.rs",
        "ir.rs",
        "lib.rs",
        "native.rs",
        "resource.rs",
        "spill.rs",
        "structure.rs",
    ]
}

pub fn scoped_sources() -> &'static [&'static str] {
    &[
        "emit/alike.rs",
        "emit/own_bits.rs",
        "emit/rayquery.rs",
        "emit/sites/plan.rs",
        "emit/bitcode/pairs.rs",
        "emit/intersect.rs",
        "emit/lower/perm.rs",
        "emit/counted.rs",
        "emit/focus.rs",
        "emit/cube_array.rs",
        "emit/lower/promote/wide_views.rs",
        "emit/uniform_joins.rs",
        "emit/lower/branch_gradients.rs",
        "emit/tuned.rs",
        "emit/lower/rr_raw.rs",
        "emit/raw_sites.rs",
    ]
}

pub fn aux_sources() -> &'static [&'static str] {
    &[
        "emit/bitcode/opt/licm/tests.rs",
        "emit/bitcode/opt/range/tests.rs",
        "emit/bitcode/opt/uniform/tests.rs",
        "emit/bitcode/opt/wide/tests.rs",
        "emit/buffer_tests.rs",
        "emit/host.rs",
        "emit/lean/drawing.rs",
        "emit/partial_wave_tests.rs",
        "emit/rect.rs",
        "emit/validator.rs",
        "identity.rs",
        "ir/tests.rs",
    ]
}

pub const SWITCHES: &[&str] = &[
    "LEILA_ALPHA_RESOLVE_GRID",
    "LEILA_ALPHA_RESOLVE_SOFT",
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
    "LEILA_MESH_VERTICES",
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

pub const RULE_SWITCHES: &[&str] = &["LEILA_SSR_WAVEWIDE", "LEILA_SHADER_TRY", "LEILA_ALPHA_RESOLVE_SOFT", "LEILA_MESH_VERTICES"];
pub const NAME_KEYED_SWITCHES: &[&str] = &["LEILA_ALPHA_RESOLVE_GRID", "LEILA_WATER_UNWRITTEN"];
