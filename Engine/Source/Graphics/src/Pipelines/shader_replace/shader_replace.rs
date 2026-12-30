use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use leila_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, is_rtas_slot};
use leila_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    USER_GROUP_BASE, UserData,
};
use leila_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

pub(crate) mod gi;

const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy)]
struct Binding {
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    structure: bool,
}

const KIND_STRUCTURE: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ReplacementHash(u64);

impl ReplacementHash {
    fn parse(hash: &str) -> Option<Self> {
        if hash.len() != 16 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        u64::from_str_radix(hash, 16).ok().map(Self)
    }
}

struct File {
    path: PathBuf,
    bytes: Vec<u8>,
    digest_set: bool,
    bindings: Vec<Binding>,
    native_16bit: bool,
    views: Vec<View>,
    heap: bool,
    interface: Option<Interface>,
    wide: Option<Box<File>>,
    od: Option<Box<File>>,
    counted: Option<Box<File>>,
    rays: bool,
    no_rt: Option<Box<File>>,
    rebuild: Option<Box<File>>,
    sun_alpha: Option<Box<File>>,
    gi: Option<Box<File>>,
}

static FOLDER: OnceLock<Result<HashMap<(ReplacementHash, &'static str), File>, String>> =
    OnceLock::new();

static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
static WITHOUT: AtomicU64 = AtomicU64::new(0);

static READ_IDENTITY: OnceLock<[u8; 32]> = OnceLock::new();

pub(crate) fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    if gi::enabled() {
        hash.update(gi::directory().as_bytes());
    }
    if gi::steady() {
        hash.update(gi::STEADY.as_bytes());
    }
    hash.update(&[u8::from(switched_off()), u8::from(composite_wanted())]);
    let sun = sun_alpha();
    if sun.any() {
        hash.update(b"sun-alpha");
        hash.update(&[u8::from(sun.traced), u8::from(sun.distant)]);
    }
    for swap in in_place_asked() {
        hash.update(swap.folder.as_bytes());
    }
    for set in sets_asked() {
        hash.update(set.folder.as_bytes());
    }
    match FOLDER.get() {
        None => {
            hash.update(b"unopened");
        }
        Some(Err(why)) => {
            hash.update(b"unread");
            hash.update(why.as_bytes());
        }
        Some(Ok(_)) => {
            hash.update(b"read");
            hash.update(READ_IDENTITY.get().map_or(&[0u8; 32][..], |id| &id[..]));
        }
    }
    *hash.finalize().as_bytes()
}

fn folder_identity(dir: &Path) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    let mut part = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    part(dir.as_os_str().as_encoded_bytes());
    for sub in [
        "",
        "heap-2097152",
        "gi-v1",
        "gi-raw-v1",
        "nvidia-od",
        "nvidia-od/heap-2097152",
        "no-rt",
        "no-rt/heap-2097152",
        "rt-counts",
        "rt-counts/heap-2097152",
        "rt-rebuild",
        "rt-rebuild/heap-2097152",
        "rt-rebuild/rt-counts",
        "rt-rebuild/rt-counts/heap-2097152",
    ]
    .into_iter()
    .chain(gi::steady_folders(gi::steady()).iter().copied())
    .chain(["sun-alpha", "sun-alpha/heap-2097152"].into_iter().filter(|_| sun_alpha().any()))
    .chain(in_place_asked().iter().flat_map(|swap| [swap.folder, swap.wide]))
    .chain(sets_asked().iter().flat_map(|set| set.folders.iter().copied()))
    {
        let at = if sub.is_empty() { dir.to_path_buf() } else { dir.join(sub) };
        let Ok(entries) = std::fs::read_dir(&at) else {
            part(format!("{sub}: none").as_bytes());
            continue;
        };
        let mut names: Vec<_> =
            entries.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name()).collect();
        names.sort();
        part(format!("{sub}: {}", names.len()).as_bytes());
        for name in names {
            part(name.as_encoded_bytes());
            match std::fs::read(at.join(&name)) {
                Ok(bytes) => part(&bytes),
                Err(e) => part(format!("unreadable: {:?}", e.kind()).as_bytes()),
            }
        }
    }
    *hash.finalize().as_bytes()
}

static HEAP: std::sync::Mutex<Vec<ReplacementHash>> = std::sync::Mutex::new(Vec::new());

#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

fn entry(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    let key = ReplacementHash::parse(hash)?;
    if !active_replacement(key, gates()) {
        return None;
    }
    let file = files().get(&(key, stage))?;
    if file.rays && !leila_shader::emit::host_inline_rt() {
        if let Some(no_rt) = file.no_rt.as_deref().filter(|f| !f.rays) {
            tracing::debug!(hash, stage, "shader replacement: its build without ray queries");
            return Some(no_rt);
        }
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "shader replacements with ray queries: not used, the host has no inline ray queries (the translations stay)"
            );
        });
        tracing::debug!(hash, stage, "shader replacement with ray queries: not used without inline ray queries");
        return None;
    }
    Some(sun_alpha_build(wide_heap(), file))
}

const SFI0_RAYTRACING_TIER_1_1: u64 = 0x10_0000;

fn needs_rays(c: &Container) -> bool {
    let flags = c
        .part(FourCC::SFI0)
        .and_then(|p| p.data.get(..8))
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")));
    flags.is_some_and(|f| f & SFI0_RAYTRACING_TIER_1_1 != 0)
}

const NMB_COMPOSITE: ReplacementHash = ReplacementHash(0x6318_f669_e4f1_7d65);

fn composite_wanted() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| composite_on(std::env::var("LEILA_COMPOSITE_REPLACE").ok().as_deref()))
}

fn composite_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

const AMD_FACE: ReplacementHash = ReplacementHash(0x0aa7_9340_9479_4dbf);

fn amd_face_wanted() -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var("LEILA_AMD_FACE_REPLACE").ok().as_deref().map(str::trim) {
        Some("1" | "on") => Some(true),
        Some("0" | "off") => Some(false),
        _ => None,
    });
    asked.unwrap_or_else(leila_shader::emit::host_amd)
}

fn env_on(name: &str) -> bool {
    matches!(
        std::env::var(name).ok().as_deref().map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

const FROXEL: ReplacementHash = ReplacementHash(0x6697_dff1_5287_e544);

const REPLACE_PACK: [ReplacementHash; 11] = [
    ReplacementHash(0x0908_c3a8_5098_c08c),
    ReplacementHash(0x2dc3_64df_5d32_78b8),
    ReplacementHash(0x34fb_51b8_a031_2e82),
    ReplacementHash(0x43e2_4028_d4a1_faef),
    ReplacementHash(0x43fc_2af1_f709_20f1),
    ReplacementHash(0x456f_02b5_2910_aabc),
    ReplacementHash(0x64ea_0f34_28db_6a24),
    ReplacementHash(0x6539_386a_badf_88c7),
    ReplacementHash(0xa25e_d0e3_d4d5_21ba),
    ReplacementHash(0xb131_7a69_b110_72be),
    ReplacementHash(0xf0c9_1b4d_2578_f5bf),
];

const SMALL_SET: [ReplacementHash; 6] = [
    ReplacementHash(0x0908_c3a8_5098_c08c),
    ReplacementHash(0x2dc3_64df_5d32_78b8),
    ReplacementHash(0x34fb_51b8_a031_2e82),
    ReplacementHash(0xa25e_d0e3_d4d5_21ba),
    ReplacementHash(0xb131_7a69_b110_72be),
    ReplacementHash(0xf0c9_1b4d_2578_f5bf),
];

fn rt_rebuild_wanted() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| env_on("LEILA_RT_REPLACE_REBUILD"))
}

const DISTANT_SUN: [&str; 4] = ["17829ac71aab4e8d", "a1b20bc47e3c9597", "afeea48bbb9913ad", "e8c962358d862e3f"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SunAlpha {
    traced: bool,
    distant: bool,
}

impl SunAlpha {
    fn any(self) -> bool {
        self.traced || self.distant
    }

    fn wants(self, hash: &str) -> bool {
        if DISTANT_SUN.contains(&hash) { self.distant } else { self.traced }
    }
}

fn sun_alpha() -> SunAlpha {
    static ASKED: OnceLock<SunAlpha> = OnceLock::new();
    *ASKED.get_or_init(|| SunAlpha {
        traced: leila_core::switch::on("LEILA_SUN_ALPHA_TEST"),
        distant: leila_core::switch::on("LEILA_SUN_ALPHA_FAR"),
    })
}

fn sun_alpha_build(wide_heap: bool, file: &File) -> &File {
    file.sun_alpha.as_deref().filter(|sun| pick_for_heap(wide_heap, sun).is_some()).unwrap_or(file)
}

struct InPlace {
    folder: &'static str,
    wide: &'static str,
    switch: &'static str,
    programs: [&'static str; 2],
}

const LOCAL_AVERAGE: InPlace = InPlace {
    folder: "local-average",
    wide: "local-average/heap-2097152",
    switch: "LEILA_LOCAL_SHADOW_AVERAGE",
    programs: LAMP_BLUR,
};

const LAMP_TILES: InPlace = InPlace {
    folder: "lamp-tiles",
    wide: "lamp-tiles/heap-2097152",
    switch: "LEILA_LAMP_SHADOW_TILES",
    programs: LAMP_TRACE,
};

fn in_place_asked() -> &'static [InPlace] {
    static ASKED: OnceLock<Vec<InPlace>> = OnceLock::new();
    ASKED.get_or_init(|| [LOCAL_AVERAGE, LAMP_TILES].into_iter().filter(|swap| env_on(swap.switch)).collect())
}

struct Set {
    folder: &'static str,
    folders: &'static [&'static str],
    programs: &'static [&'static str],
}

const GUARDS_OFF: Set = Set {
    folder: "light-guards-off",
    folders: &[
        "light-guards-off",
        "light-guards-off/heap-2097152",
        "light-guards-off/gi-v1",
        "light-guards-off/gi-raw-v1",
        "light-guards-off/gi-steady",
        "light-guards-off/gi-steady/gi-v1",
        "light-guards-off/gi-steady/gi-raw-v1",
    ],
    programs: &["2dc364df5d3278b8", "34fb51b8a0312e82", "6318f669e4f17d65", "7c649c422f6208e4", "940c2635dc1312f4"],
};

const REFLECTION_NOISE: Set = Set {
    folder: "reflection-noise",
    folders: &["reflection-noise", "reflection-noise/gi-v1", "reflection-noise/gi-raw-v1"],
    programs: &["f0c91b4d2578f5bf"],
};

fn sets_asked() -> &'static [&'static Set] {
    static ASKED: OnceLock<Vec<&'static Set>> = OnceLock::new();
    ASKED.get_or_init(|| {
        [
            (&GUARDS_OFF, leila_core::switch::off("LEILA_LIGHT_GUARDS")),
            (&REFLECTION_NOISE, leila_core::switch::on("LEILA_REFLECTION_NOISE")),
        ]
        .into_iter()
        .filter_map(|(set, on)| on.then_some(set))
        .collect()
    })
}

const LAMP_BLUR: [&str; 2] = ["b1eb5db361c10621", "c07823591d4c66c0"];

const LAMP_TRACE: [&str; 2] = ["07c93bfb77fecebb", "4e816e1ef600ddcf"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Gates {
    face: bool,
    froxel: bool,
    pack: bool,
    small_set: bool,
    composite: bool,
    steady: bool,
}

fn gates() -> Gates {
    static ASKED: OnceLock<Gates> = OnceLock::new();
    *ASKED.get_or_init(|| Gates {
        face: amd_face_wanted(),
        froxel: env_on("LEILA_FROXEL_REPLACE"),
        pack: env_on("LEILA_REPLACE_PACK"),
        small_set: env_on("LEILA_REPLACE_SMALL_SET"),
        composite: composite_wanted(),
        steady: gi::steady(),
    })
}

pub fn has_entry(hash: &str, stage: &str) -> bool {
    entry(hash, stage).is_some()
}

fn counters_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| cfg!(feature = "diagnostics") || leila_core::switch::on("LEILA_RT_COUNTS"))
}

fn wide_heap() -> bool {
    leila_shader::emit::view_heap_limit() == (1 << 21) - 1
}

fn pick_for_heap(wide_heap: bool, file: &File) -> Option<&File> {
    if wide_heap { file.wide.as_deref() } else { Some(file) }
}

fn pick_heap_variant(file: &File) -> Option<&File> {
    pick_for_heap(wide_heap(), file)
}

fn o3_for_heap<'a>(wide_heap: bool, base: &'a File) -> Option<&'a File> {
    let counted = base.counted.as_deref().filter(|c| !wide_heap || c.wide.is_some());
    pick_for_heap(wide_heap, counted.unwrap_or(base))
}

fn choose_o3<'a>(wide_heap: bool, rebuild: bool, base: &'a File) -> (&'a File, Option<&'a File>) {
    if rebuild {
        if let Some(rb) = base.rebuild.as_deref() {
            if let Some(f) = o3_for_heap(wide_heap, rb) {
                return (rb, Some(f));
            }
        }
    }
    (base, o3_for_heap(wide_heap, base))
}

fn file(hash: &str, stage: &str) -> Option<&'static File> {
    entry(hash, stage).and_then(pick_heap_variant)
}

pub fn open() -> Result<(), String> {
    FOLDER
        .get_or_init(|| {
            if switched_off() {
                tracing::info!(
                    "shader replacements: off (LEILA_SHADER_REPLACE=0), every shader is the translation's"
                );
                return Ok(HashMap::new());
            }
            folder().and_then(|dir| {
                let _ = READ_IDENTITY.set(folder_identity(&dir));
                let mut files = read(&dir).map(compact)?;
                if crate::rrraw::requested() {
                    files.remove(&(ReplacementHash(0xf0c9_1b4d_2578_f5bf), "compute"));
                }
                Ok(files)
            })
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

fn switched_off() -> bool {
    std::env::var("LEILA_SHADER_REPLACE").is_ok_and(|v| off_value(&v))
}

fn off_value(value: &str) -> bool {
    let value = value.trim().trim_matches('"').trim();
    ["0", "off", "none"].iter().any(|off| value.eq_ignore_ascii_case(off))
}

fn named_folder(value: &std::ffi::OsStr) -> Option<PathBuf> {
    match value.to_str() {
        Some(text) => Some(text.trim().trim_matches('"').trim())
            .filter(|t| !t.is_empty())
            .map(PathBuf::from),
        None => Some(PathBuf::from(value)),
    }
}

fn files() -> &'static HashMap<(ReplacementHash, &'static str), File> {
    FOLDER.get().and_then(|f| f.as_ref().ok()).expect("shader_replace::open succeeded at the start")
}

fn active_replacement(hash: ReplacementHash, gates: Gates) -> bool {
    if hash == AMD_FACE {
        gates.face
    } else if hash == FROXEL {
        gates.froxel
    } else if REPLACE_PACK.contains(&hash) {
        gates.pack
            || (gates.small_set && SMALL_SET.contains(&hash))
            || (gates.steady && hash == gi::TEMPORAL)
    } else if hash == NMB_COMPOSITE {
        gates.composite
    } else {
        true
    }
}

fn missing_active_wide(files: impl Iterator<Item = (ReplacementHash, bool)>, gates: Gates) -> usize {
    files.filter(|&(hash, wide)| !wide && active_replacement(hash, gates)).count()
}

pub(super) fn missing_wide_variants() -> usize {
    FOLDER
        .get()
        .and_then(|folder| folder.as_ref().ok())
        .map_or(0, |files| {
            missing_active_wide(files.iter().map(|(&(hash, _), file)| (hash, file.wide.is_some())), gates())
        })
}

fn folder() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("LEILA_SHADER_REPLACE").as_deref().and_then(named_folder) {
        return Ok(dir);
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("no replacement shaders: the executable's folder is not known ({e})"))?;
    let at = exe.parent().unwrap_or(Path::new("."));
    let looked = candidates(at);
    let taken = first_folder(&looked).ok_or_else(|| {
        let looked: Vec<String> = looked.iter().map(|d| d.display().to_string()).collect();
        format!(
            "no replacement shaders: none of these folders exists: {} (LEILA_SHADER_REPLACE=<folder> names another)",
            looked.join(", ")
        )
    })?;
    tracing::info!(folder = %taken.display(), "shader replacements: the folder taken");
    let cwd = std::env::current_dir().ok();
    let others = other_sets(&taken, &looked, cwd.as_deref());
    if !others.is_empty() {
        let others: Vec<String> = others.iter().map(|d| d.display().to_string()).collect();
        tracing::info!(
            folders = %others.join(", "),
            "shader replacements: these other sets exist and are not the one taken"
        );
    }
    Ok(taken)
}

fn candidates(at: &Path) -> Vec<PathBuf> {
    let up = at.parent().filter(|d| d.file_name().is_some_and(|n| n.eq_ignore_ascii_case("target")));
    [Some(at), up, at.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
        .map(|d| d.join("shader-replace"))
        .collect()
}

fn first_folder(looked: &[PathBuf]) -> Option<PathBuf> {
    looked.iter().find(|d| d.is_dir()).cloned()
}

fn other_sets(taken: &Path, looked: &[PathBuf], cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut others: Vec<PathBuf> =
        looked.iter().filter(|dir| dir.as_path() != taken && dir.is_dir()).cloned().collect();
    let built = cwd
        .and_then(checkout_build_output)
        .filter(|built| built != taken && !others.contains(built));
    if let Some(built) = built {
        others.push(built);
    }
    others
}

fn checkout_build_output(cwd: &Path) -> Option<PathBuf> {
    let built = cwd.join("target").join("shader-replace");
    (cwd.join("Cargo.toml").is_file() && built.is_dir()).then_some(built)
}

include!("retired_shaders.rs");

fn retired(name: &str) -> bool {
    RETIRED.iter().any(|r| name.strip_prefix(r).is_some_and(|rest| rest.starts_with('.')))
}

fn read(dir: &Path) -> Result<HashMap<(String, &'static str), File>, String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("the replacement shaders' folder {} cannot be read: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();
    let names = file_names(&paths);
    let (declarations, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "views"));
    let (interfaces, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "interface"));
    for path in paths {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()).filter(|n| retired(n)) {
            tracing::info!(file = %path.display(), "shader replacement {name} is retired; the translation is used");
            continue;
        }
        match load(&path) {
            Ok(((hash, kind), _)) if kind == "pixel"
                && leila_shader::emit::promote::user_dense_enabled()
                && !u64::from_str_radix(&hash, 16)
                    .is_ok_and(|h| leila_shader::emit::promote::LAYOUT_USER_DATA.contains(&h)) =>
            {
                refused += 1;
                tracing::warn!(
                    file = %path.display(),
                    "shader replacement refused: its program's user data is packed (LEILA_USER_DENSE); the translation is used"
                );
            }
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for path in declarations {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(hash, stage, _)| {
            let key = (hash, stage);
            if !files.contains_key(&key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    key.0, key.1
                ));
            }
            let views = views(&path);
            match views {
                Ok((views, heap)) => {
                    let file = files.get_mut(&key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
                    Ok(())
                }
                Err(why) => {
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    Err(format!("{why}; the replacement {name} beside it is not used"))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in interfaces {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".interface")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let interface = read_interface(&path)?;
                files.get_mut(&key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement interface refused: {why}");
        }
    }
    attach_variants(dir, &mut files, &mut refused);
    let sun = sun_alpha();
    if sun.any() {
        let programs = files.values().filter(|f| f.sun_alpha.is_some()).count();
        if programs == 0 {
            tracing::warn!(folder = %dir.display(), "sun shadow alpha test: asked for, but the folder has no sun-alpha builds");
        } else {
            tracing::info!(traced = sun.traced, distant = sun.distant, programs, "sun shadow alpha test: on");
        }
    }
    REFUSED.fetch_add(refused, Relaxed);
    tracing::info!(
        folder = %dir.display(),
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        with_counters = files.values().filter(|f| f.counted.is_some()).count(),
        without_ray_queries = files.values().filter(|f| f.no_rt.is_some()).count(),
        with_rebuild = files.values().filter(|f| f.rebuild.is_some()).count(),
        refused,
        "shader replacements: folder read"
    );
    if let Some(why) = nothing_usable(files.len(), &names) {
        tracing::warn!(folder = %dir.display(), "shader replacements: {why}");
    }
    Ok(files)
}

fn load_variant(path: &Path, base: &File, label: &str, refused: &mut u64) -> Option<File> {
    if !path.is_file() {
        return None;
    }
    match load(path) {
        Ok((_, mut variant)) => {
            variant.views.clone_from(&base.views);
            variant.interface.clone_from(&base.interface);
            variant.heap = base.heap;
            Some(variant)
        }
        Err(why) => {
            *refused += 1;
            tracing::warn!(file = %path.display(), "{label} shader replacement refused: {why}");
            None
        }
    }
}

fn compact(
    files: HashMap<(String, &'static str), File>,
) -> HashMap<(ReplacementHash, &'static str), File> {
    files
        .into_iter()
        .map(|((hash, stage), file)| {
            let hash =
                ReplacementHash::parse(&hash).expect("key() validated the replacement hash");
            ((hash, stage), file)
        })
        .collect()
}

fn attach_variants(dir: &Path, files: &mut HashMap<(String, &'static str), File>, refused: &mut u64) {
    attach_variants_with(
        dir,
        files,
        refused,
        counters_wanted(),
        rt_rebuild_wanted(),
        gi::steady(),
        sun_alpha(),
        in_place_asked(),
        sets_asked(),
        load_variant,
    );
}

#[allow(clippy::too_many_arguments)]
fn attach_variants_with(
    dir: &Path,
    files: &mut HashMap<(String, &'static str), File>,
    refused: &mut u64,
    counters: bool,
    rt_rebuild: bool,
    steady: bool,
    sun_alpha: SunAlpha,
    in_place: &[InPlace],
    sets: &[&Set],
    mut load_variant: impl FnMut(&Path, &File, &str, &mut u64) -> Option<File>,
) {
    for ((hash, _), file) in files.iter_mut() {
        let fname = file
            .path
            .file_name()
            .expect("loaded from the folder")
            .to_owned();
        if let Some(swap) = in_place.iter().find(|swap| swap.programs.contains(&hash.as_str())) {
            if let Some(mut own) = load_variant(&dir.join(swap.folder).join(&fname), file, swap.folder, refused)
                && let Some(wide) = load_variant(&dir.join(swap.wide).join(&fname), file, swap.wide, refused)
            {
                own.wide = Some(Box::new(wide));
                own.no_rt = without_ray_queries(dir, &fname, file, refused, &mut load_variant);
                *file = own;
                continue;
            }
            tracing::warn!(hash = hash.as_str(), "{}=1: no usable builds in {}; the plain one stays", swap.switch, swap.folder);
        }
        let mut light = dir.to_path_buf();
        if let Some(set) = sets.iter().find(|set| set.programs.contains(&hash.as_str())) {
            if let Some(own) = load_variant(&dir.join(set.folder).join(&fname), file, set.folder, refused) {
                *file = own;
                light.push(set.folder);
            } else {
                tracing::warn!(hash = hash.as_str(), "no usable build in {}; the plain one stays", set.folder);
            }
        }
        if steady {
            if let Some(long) = load_variant(&light.join(gi::STEADY).join(&fname), file, "steady GI", refused) {
                *file = long;
                light.push(gi::STEADY);
            } else if fname == "34fb51b8a0312e82.compute.dxil" {
                tracing::warn!("LEILA_GI_STEADY=1: no usable gi-steady/34fb51b8a0312e82.compute.dxil; the light history keeps its length");
            }
        }
        file.wide = load_variant(&light.join("heap-2097152").join(&fname), file, "wide", refused).map(Box::new);
        if gi::enabled() {
            file.gi = load_variant(&light.join(gi::directory()).join(&fname), file, "GI", refused).map(Box::new);
        }
        if let Some(mut od) = load_variant(&dir.join("nvidia-od").join(&fname), file, "-Od", refused) {
            od.wide = load_variant(
                &dir.join("nvidia-od").join("heap-2097152").join(&fname),
                file,
                "-Od wide",
                refused,
            )
            .map(Box::new);
            file.od = Some(Box::new(od));
        }
        if counters {
            if let Some(mut counted) =
                load_variant(&dir.join("rt-counts").join(&fname), file, "counters", refused)
            {
                counted.wide = load_variant(
                    &dir.join("rt-counts").join("heap-2097152").join(&fname),
                    file,
                    "counters wide",
                    refused,
                )
                .map(Box::new);
                file.counted = Some(Box::new(counted));
            }
        }
        if let Some(no_rt) = without_ray_queries(dir, &fname, file, refused, &mut load_variant) {
            file.no_rt = Some(no_rt);
        }
        if sun_alpha.wants(hash)
            && let Some(mut sun) = load_variant(&dir.join("sun-alpha").join(&fname), file, "sun-alpha", refused)
        {
            sun.wide = load_variant(
                &dir.join("sun-alpha").join("heap-2097152").join(&fname),
                file,
                "sun-alpha wide",
                refused,
            )
            .map(Box::new);
            file.sun_alpha = Some(Box::new(sun));
        }
        if rt_rebuild {
            if let Some(mut rebuild) = load_variant(&dir.join("rt-rebuild").join(&fname), file, "rt-rebuild", refused) {
                rebuild.wide = load_variant(
                    &dir.join("rt-rebuild").join("heap-2097152").join(&fname),
                    file,
                    "rt-rebuild wide",
                    refused,
                )
                .map(Box::new);
                if counters {
                    if let Some(mut counted) =
                        load_variant(&dir.join("rt-rebuild").join("rt-counts").join(&fname), &rebuild, "rt-rebuild counters", refused)
                    {
                        counted.wide = load_variant(
                            &dir.join("rt-rebuild").join("rt-counts").join("heap-2097152").join(&fname),
                            &rebuild,
                            "rt-rebuild counters wide",
                            refused,
                        )
                        .map(Box::new);
                        rebuild.counted = Some(Box::new(counted));
                    }
                }
                file.rebuild = Some(Box::new(rebuild));
            }
        }
    }
}

fn without_ray_queries(
    dir: &Path,
    fname: &std::ffi::OsStr,
    file: &File,
    refused: &mut u64,
    load_variant: &mut impl FnMut(&Path, &File, &str, &mut u64) -> Option<File>,
) -> Option<Box<File>> {
    let mut no_rt = load_variant(&dir.join("no-rt").join(fname), file, "no-ray-query", refused)?;
    no_rt.views.clear();
    no_rt.heap = false;
    no_rt.wide =
        load_variant(&dir.join("no-rt").join("heap-2097152").join(fname), file, "no-ray-query wide", refused).map(|mut w| {
            w.views.clear();
            w.heap = false;
            Box::new(w)
        });
    Some(Box::new(no_rt))
}

fn file_names(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().filter_map(|p| p.file_name()?.to_str().map(str::to_owned)).collect()
}

fn is_hlsl(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("hlsl"))
}

fn nothing_usable(usable: usize, names: &[String]) -> Option<String> {
    if usable > 0 {
        return None;
    }
    let sources = names.iter().filter(|n| is_hlsl(n)).count();
    Some(if sources > 0 {
        format!(
            "no usable replacement: the folder holds {sources} HLSL sources (.hlsl), not compiled .dxil files; \
             name the compiled folder the build writes (target\\shader-replace, or bin\\shader-replace in the \
             package). Without them ray traced shadows and reflections are missing"
        )
    } else {
        "no usable replacement in the folder: every program runs as translated, and ray traced shadows and \
         reflections are missing (LEILA_SHADER_REPLACE=0 is the way to run without them on purpose)"
            .to_owned()
    })
}

#[cfg(test)]
#[test]
fn a_replacement_with_ray_queries_is_known_by_its_feature_flags() {
    let container_with_features = |flags: Option<u64>| {
        let parts = u32::from(flags.is_some());
        let header = 0x20 + 4 * parts;
        let total = header + if flags.is_some() { 8 + 8 } else { 0 };
        let mut c = b"DXBC".to_vec();
        c.extend([0; 16]);
        c.extend(1u16.to_le_bytes());
        c.extend(0u16.to_le_bytes());
        c.extend(total.to_le_bytes());
        c.extend(parts.to_le_bytes());
        if let Some(flags) = flags {
            c.extend(header.to_le_bytes());
            c.extend(b"SFI0");
            c.extend(8u32.to_le_bytes());
            c.extend(flags.to_le_bytes());
        }
        c
    };
    let rays = |flags| {
        let bytes = container_with_features(flags);
        let c = Container::parse(&bytes).expect("a synthetic container");
        needs_rays(&c)
    };
    assert!(rays(Some(SFI0_RAYTRACING_TIER_1_1)));
    assert!(rays(Some(SFI0_RAYTRACING_TIER_1_1 | 0x1)));
    assert!(!rays(Some(0x1)));
    assert!(!rays(Some(0)));
    assert!(!rays(None));
}

#[cfg(test)]
#[test]
fn a_folder_of_sources_or_of_nothing_is_warned_about_and_a_usable_one_is_not() {
    let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let sources = names(&["002e93a6cc2aa355.compute.hlsl", "002e93a6cc2aa355.compute.views"]);
    assert!(nothing_usable(0, &sources).is_some_and(|w| w.contains("1 HLSL sources") && w.contains("target\\shader-replace")));
    assert!(nothing_usable(0, &names(&[])).is_some_and(|w| w.contains("no usable replacement in the folder")));
    assert_eq!(nothing_usable(85, &sources), None);
    assert!(nothing_usable(0, &names(&["002E93A6CC2AA355.COMPUTE.HLSL"])).is_some_and(|w| w.contains("1 HLSL sources")));
}

#[cfg(test)]
#[test]
fn a_folder_of_hlsl_sources_reads_as_nothing_usable_and_its_names_give_the_hint() {
    let dir = std::env::temp_dir().join(format!("leila-shader-replace-sources-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["002e93a6cc2aa355.compute.hlsl", "02737aba304c298a.compute.HLSL", "002e93a6cc2aa355.compute.views"] {
        std::fs::write(dir.join(name), b"// source, not a container").unwrap();
    }
    let files = read(&dir).expect("a readable folder");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
    paths.sort();
    let warning = nothing_usable(files.len(), &file_names(&paths));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(files.is_empty());
    assert!(warning.is_some_and(|w| w.contains("2 HLSL sources") && w.contains("target\\shader-replace")));
}

fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(hash, _)| ReplacementHash::parse(hash).is_some())
        .and_then(|(hash, stage)| STAGES.iter().find(|s| s.0 == stage).map(|s| (hash.to_owned(), s.0, s.1)))
}

fn views(path: &Path) -> Result<(Vec<View>, bool), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad =
            |what: &str| format!("line {}: {what} (a line is `<k> <root parameter> <dword>` [positions])", n + 1);
        let mut words: Vec<&str> = line.split_whitespace().collect();
        let positions = words.len() == 4 && words[3] == "positions";
        if positions {
            words.pop();
        }
        let words: Vec<u32> = words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!("structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
}

fn read_interface(path: &Path) -> Result<Interface, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut f = Interface::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(f)
}

fn load(path: &Path) -> Result<((String, &'static str), File), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let Some((hash, stage, kind)) = key(name, ".dxil") else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let mut bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    if c.size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), c.size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let rays = needs_rays(&c);
    let native_16bit = uses_native_16bit(&c);
    let digest = leila_shader::emit::container_digest(&bytes);
    let digest_set = bytes[4..20] != digest;
    if digest_set {
        bytes[4..20].copy_from_slice(&digest);
    }
    let file = File {
        path: path.to_owned(),
        bytes,
        digest_set,
        bindings,
        native_16bit,
        views: Vec::new(),
        heap: false,
        interface: None,
        wide: None,
        od: None,
        counted: None,
        rays,
        no_rt: None,
        rebuild: None,
        sun_alpha: None,
        gi: None,
    };
    Ok(((hash, stage), file))
}

pub(crate) struct LabFile {
    pub(crate) bytes: std::sync::Arc<[u8]>,
    pub(crate) code: String,
    bindings: Vec<Binding>,
    pub(crate) layout: Option<String>,
}

pub(crate) fn lab_key(name: &str) -> Option<(String, &'static str)> {
    key(name, ".dxil").map(|(hash, stage, _)| (hash, stage))
}

pub(crate) fn lab_load(path: &Path) -> Result<LabFile, String> {
    let (_, file) = load(path)?;
    if let Some(why) = device_refusal(file.native_16bit, crate::host::native_16bit_ops()) {
        return Err(why.to_owned());
    }
    let code = file.bytes[4..20].iter().map(|b| format!("{b:02x}")).collect();
    let layout = std::fs::read_to_string(path.with_extension("layout")).ok().map(|t| t.trim().to_owned());
    Ok(LabFile { bytes: file.bytes.into(), code, bindings: file.bindings, layout })
}

pub(crate) fn lab_mismatch(file: &LabFile, running: &HostShader) -> Option<String> {
    let own = Container::parse(&running.dxil).ok().and_then(|c| bindings(&c).ok()).unwrap_or_default();
    if let Some(b) = file.bindings.iter().find(|b| !lab_bound(b, &own, running)) {
        return Some(format!(
            "it binds kind {} registers {} to {} of space {}, which the running program does not; the running one has {}",
            b.kind,
            b.lower,
            b.upper,
            b.space,
            interface(running)
        ));
    }
    let id = layout_id(running);
    match &file.layout {
        Some(layout) if *layout != id => {
            Some(format!("its translation has another layout ({layout}, the running program's is {id})"))
        }
        _ => None,
    }
}

fn lab_bound(b: &Binding, own: &[Binding], running: &HostShader) -> bool {
    let inside = |o: &Binding| {
        (o.kind, o.space, o.structure) == (b.kind, b.space, b.structure) && o.lower <= b.lower && b.upper <= o.upper
    };
    own.iter().any(inside)
        || (b.upper >= b.lower && b.upper - b.lower < 256 && (b.lower..=b.upper).all(|r| declared(running, b, r)))
}

pub fn layout_id(host: &HostShader) -> String {
    let bare = HostShader {
        dxil: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        ..host.clone()
    };
    blake3::hash(format!("{bare:?}").as_bytes()).to_hex()[..16].to_owned()
}

const SFI0_NATIVE_LOW_PRECISION: u64 = 1 << 18;

fn uses_native_16bit(c: &Container) -> bool {
    c.part(FourCC::SFI0)
        .and_then(|p| p.data.get(..8))
        .is_some_and(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")) & SFI0_NATIVE_LOW_PRECISION != 0)
}

fn device_refusal(uses: bool, device: Option<bool>) -> Option<&'static str> {
    (uses && device == Some(false)).then_some(
        "it uses native 16-bit types (float16_t) and the host device has no native 16-bit shader operations",
    )
}

fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs)
        }
        3 | 6 if u8::try_from(register).is_ok_and(gi::register)
            && host.user_data.iter().any(|u| u.root == RootType::Other(gi::WORD)
                || leila_shader::emit::promote::view(u).is_some()) => {
                if b.kind == 3 { root(&host.root_srvs) } else { root(&host.root_uavs) }
            }
        4 => root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_rtas_slot) == b.structure,
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_rtas_slot(s));
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |v: &View| {
        if v.positions {
            format!("+positions(u{},u{})", crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL)
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|v| format!("t{}={}/{}{}", SLOT_RTAS + v.k, v.slot, v.dword, positions(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|b| {
        b.kind == 7 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(crate::rt::SLOT_POOL))
    })
}

fn fnv1(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b))
}

fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    let mut with = host.clone();
    for v in views {
        let root = RootType::Other(USER_RTAS + u32::from(v.k));
        if let Some(u) = host.user_data.iter().find(|u| u.root == root) {
            if (u.slot, u.dword) != (v.slot, v.dword) {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter {} \
                     dword {}",
                    v.k, v.slot, v.dword, u.slot, u.dword
                ));
            }
        } else {
            let index = with.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
            with.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        }
        let slot = SLOT_RTAS + v.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if v.positions {
            for slot in [crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NvidiaShadowPolicy {
    UseO3,
    UseOd,
    SkipByOverride,
    SkipMissingOd,
}

const STRUCTURED_O3_MAX_BYTES: usize = 80_000;

fn nvidia_shadow_policy(
    hash: &str,
    stage: &str,
    env_override: Option<&str>,
    driver_version: Option<u32>,
    is_blackwell: bool,
    has_od: bool,
    o3_bytes: usize,
) -> NvidiaShadowPolicy {
    if stage != "compute" || hash != "191ecaed66eea3b1" {
        return NvidiaShadowPolicy::UseO3;
    }
    match env_override.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "o3" | "on") => return NvidiaShadowPolicy::UseO3,
        Some("od") => {
            return if has_od {
                NvidiaShadowPolicy::UseOd
            } else {
                NvidiaShadowPolicy::UseO3
            };
        }
        Some("0" | "off" | "skip") => return NvidiaShadowPolicy::SkipByOverride,
        _ => {}
    }
    if is_blackwell && driver_version.is_some_and(|v| (61600..62100).contains(&v)) {
        if o3_bytes <= STRUCTURED_O3_MAX_BYTES {
            return NvidiaShadowPolicy::UseO3;
        }
        return if has_od {
            NvidiaShadowPolicy::UseOd
        } else {
            NvidiaShadowPolicy::SkipMissingOd
        };
    }
    if is_blackwell && has_od && driver_version.is_some_and(|v| v >= 62100) {
        return NvidiaShadowPolicy::UseOd;
    }
    NvidiaShadowPolicy::UseO3
}

fn initialized_nvidia_shadow_info<T>(
    cell: &std::sync::OnceLock<Option<T>>,
    inspect: impl FnOnce(&T) -> (Option<u32>, bool),
) -> (Option<u32>, bool) {
    match crate::host::initialized(cell) {
        Some(host) => inspect(host),
        None => (None, false),
    }
}

const LEAK_PLUG: [&str; 2] = ["e8c962358d862e3f", "afeea48bbb9913ad"];

fn leak_plug_skipped(hash: &str, stage: &str) -> bool {
    if stage != "compute" || !LEAK_PLUG.contains(&hash) {
        return false;
    }
    static LEFT_OUT: OnceLock<bool> = OnceLock::new();
    if !*LEFT_OUT.get_or_init(|| std::env::var("LEILA_LEAKPLUG_REPLACE").is_ok_and(|v| v.trim() == "0")) {
        return false;
    }
    initialized_nvidia_shadow_info(crate::host::host_cell(), |h| (h.nvidia_driver_version(), false)).0.is_some()
}

fn skips_no_hit(file: &File, no_hit: bool) -> bool {
    no_hit && (!file.views.is_empty() || file.bindings.iter().any(|b| b.structure))
}

pub fn apply(hash: &str, stage: &str, host: &mut HostShader, used: &[leila_shader::UsedResource]) -> Option<&'static Path> {
    if leak_plug_skipped(hash, stage) {
        tracing::info!(hash, "shader replacements: the leak plug's is left out on NVIDIA");
        return None;
    }
    let base = entry(hash, stage)?;
    if skips_no_hit(base, leila_shader::emit::sites::no_hit()) {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                hash,
                stage,
                "shader replacements: ray-tracing replacements are skipped with LEILA_RT_NO_HIT; their translated \
                 no-hit programs run in place of them"
            );
        }
        return None;
    }
    let (base, o3_variant) = choose_o3(wide_heap(), rt_rebuild_wanted(), base);
    let od_variant = base.od.as_deref().and_then(pick_heap_variant);
    let env = std::env::var("LEILA_NVIDIA_SHADOW_REPLACE").ok();
    let file = if stage == "compute" && hash == "191ecaed66eea3b1" {
        let (ver, blackwell) = initialized_nvidia_shadow_info(crate::host::host_cell(), |h| {
            (h.nvidia_driver_version(), h.is_nvidia_blackwell())
        });
        let o3_bytes = o3_variant.map_or(usize::MAX, |f| f.bytes.len());
        match nvidia_shadow_policy(
            hash,
            stage,
            env.as_deref(),
            ver,
            blackwell,
            od_variant.is_some(),
            o3_bytes,
        ) {
            NvidiaShadowPolicy::SkipByOverride => {
                tracing::warn!(hash, stage, "shader replacement skipped by LEILA_NVIDIA_SHADOW_REPLACE override");
                return None;
            }
            NvidiaShadowPolicy::SkipMissingOd => {
                if let Some(version) = ver {
                    tracing::warn!(
                        hash,
                        stage,
                        driver = format_args!("{}.{:02}", version / 100, version % 100),
                        "shader replacement skipped on NVIDIA Blackwell 616-620 driver (nvidia-od sidecar missing; set LEILA_NVIDIA_SHADOW_REPLACE=1 to force)"
                    );
                } else {
                    tracing::warn!(hash, stage, "shader replacement skipped (nvidia-od sidecar missing)");
                }
                return None;
            }
            NvidiaShadowPolicy::UseOd => {
                let driver = ver.map_or_else(|| "override".to_owned(), |v| format!("{}.{:02}", v / 100, v % 100));
                tracing::info!(
                    hash,
                    driver = %driver,
                    "shader replacement using -Od variant for 191ecaed66eea3b1 on NVIDIA Blackwell 616-620 driver to avoid compiler OOM while keeping shadow fixes"
                );
                od_variant?
            }
            NvidiaShadowPolicy::UseO3 => {
                if env
                    .as_deref()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("od"))
                    && od_variant.is_none()
                {
                    tracing::warn!(
                        hash,
                        stage,
                        "LEILA_NVIDIA_SHADOW_REPLACE=od requested, but nvidia-od variant is missing; falling back to default replacement"
                    );
                } else if blackwell
                    && ver.is_some_and(|v| (61600..62100).contains(&v))
                    && o3_bytes <= STRUCTURED_O3_MAX_BYTES
                {
                    let driver = ver.map_or_else(
                        || "unknown".to_owned(),
                        |v| format!("{}.{:02}", v / 100, v % 100),
                    );
                    tracing::info!(
                        hash,
                        driver = %driver,
                        o3_bytes,
                        max_bytes = STRUCTURED_O3_MAX_BYTES,
                        "shader replacement using compact structured -O3 variant directly on NVIDIA Blackwell 616-620 driver"
                    );
                }
                o3_variant?
            }
        }
    } else {
        o3_variant?
    };
    let companion = gi::select(hash, file, host, used);
    let (file, interface_host) = match &companion {
        Some((variant, layout)) => (*variant, layout),
        None => (file, &*host),
    };
    if let Some(why) = device_refusal(file.native_16bit, crate::host::native_16bit_ops()) {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: {why}; the translation is used"
        );
        return None;
    }
    let with = match with_views(interface_host, &file.views) {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    let undeclared = file.bindings.iter().find_map(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        (unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))).then_some(b)
    });
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    *host = with;
    host.dxil = file.bytes.clone();
    host.half_views.clear();
    host.half_accesses = 0;
    host.slot_views = host
        .user_data
        .iter()
        .filter(|u| u.root == RootType::Table)
        .map(|u| (u.slot, leila_shader::emit::EVERY_ENTRY))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    host.lds_meetings = [0; 2];
    REPLACED.fetch_add(1, Relaxed);
    if file.heap {
        let mut heap = HEAP.lock().unwrap_or_else(|e| e.into_inner());
        let hash = ReplacementHash::parse(hash).expect("entry validated the replacement hash");
        if !heap.contains(&hash) {
            heap.push(hash);
        }
    }
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = file.bytes.len(),
        blake3 = %&blake3::hash(&file.bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(&file.bytes)),
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(file) { "read" } else { "not read" },
        interface = %interface(host),
        "shader replaced"
    );
    Some(&file.path)
}

pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else {
        return;
    };
    if file.interface.is_some() {
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let f = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if leila_shader::spill::is_spilled(native) {
        return refuse("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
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
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return refuse(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return refuse(format!("a layout parameter of kind {n}")),
        }
    }
    let views_in_tables =
        native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    if views_in_tables || f.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = f.group_base {
        if host.user_data.iter().any(|u| u.index == index) {
            return refuse(format!("user-data dword {index} is the layout's and the group base's"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let mut s = StaticSampler::from_words(words);
        if compare {
            s.filter |= 0x80;
        }
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

pub fn heap_structures(hash: &str) -> bool {
    ReplacementHash::parse(hash).is_some_and(|hash| {
        HEAP.lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&hash)
    })
}

pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), UNTRANSLATED.load(Relaxed)]
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_lab_file_binds_only_what_the_running_program_does() {
        use super::{Binding, lab_bound, lab_key};
        let b = |kind, space, lower, upper| Binding { kind, space, lower, upper, structure: false };
        let running = super::HostShader {
            stage: super::HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: vec![3],
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        };
        let own = [b(4, 1, 8, 9)];
        assert!(lab_bound(&b(4, 1, 8, 9), &own, &running) && lab_bound(&b(4, 1, 9, 9), &own, &running));
        assert!(!lab_bound(&b(4, 1, 8, 10), &own, &running), "past what it binds");
        assert!(!lab_bound(&b(7, 1, 8, 8), &own, &running), "a store for a load");
        assert!(lab_bound(&b(2, 1, 3, 3), &own, &running), "declared, unused by the running code");
        assert!(!lab_bound(&b(2, 1, 4, 4), &own, &running));
        assert!(!lab_bound(&b(2, 1, 3, u32::MAX), &own, &running), "unbounded");

        let id = super::layout_id(&running);
        let counted = super::HostShader { dxil: vec![1], half_accesses: 4, lds_meetings: [1, 2], ..running.clone() };
        assert_eq!(super::layout_id(&counted), id);
        assert_ne!(super::layout_id(&super::HostShader { root_cbvs: vec![4], ..running }), id);

        assert_eq!(lab_key("0123456789abcdef.pixel.dxil"), Some(("0123456789abcdef".to_owned(), "pixel")));
        for name in ["0123456789abcdef.pixel.dxil.tmp", "0123456789abcdef.pixel.layout", "0123456789abcdef.hull.dxil"] {
            assert_eq!(lab_key(name), None, "{name}");
        }
    }

    use super::{NvidiaShadowPolicy, SMALL_SET, nvidia_shadow_policy};

    #[test]
    fn no_hit_mode_skips_only_replacements_that_trace_structures() {
        use super::{Binding, File, View, skips_no_hit};
        let binding = |structure: bool| Binding { kind: 4, space: 1, lower: 248, upper: 251, structure };
        let view = View { k: 0, slot: 1, dword: 0, positions: false };
        let file = |views: Vec<View>, bindings: Vec<Binding>| File {
            path: std::path::PathBuf::new(),
            bytes: Vec::new(),
            digest_set: false,
            bindings,
            native_16bit: false,
            views,
            heap: false,
            interface: None,
            wide: None,
            od: None,
            counted: None,
            rays: false,
            no_rt: None,
            rebuild: None,
            sun_alpha: None,
            gi: None,
        };
        let plain = file(Vec::new(), Vec::new());
        let buffer_only = file(Vec::new(), vec![binding(false)]);
        let views = file(vec![view], Vec::new());
        let structure_binding = file(Vec::new(), vec![binding(true)]);
        for f in [&plain, &buffer_only, &views, &structure_binding] {
            assert!(!skips_no_hit(f, false));
        }
        assert!(!skips_no_hit(&plain, true));
        assert!(!skips_no_hit(&buffer_only, true));
        assert!(skips_no_hit(&views, true));
        assert!(skips_no_hit(&structure_binding, true));
    }

    #[test]
    fn inactive_face_does_not_limit_the_wide_heap() {
        use super::{AMD_FACE, Gates, NMB_COMPOSITE, ReplacementHash, missing_active_wide};
        let off = Gates { face: false, froxel: false, pack: false, small_set: false, composite: false, steady: false };
        let on = Gates { face: true, ..off };
        let files = [(AMD_FACE, false), (ReplacementHash(1), true)];
        assert_eq!(missing_active_wide(files.into_iter(), off), 0);
        assert_eq!(missing_active_wide(files.into_iter(), on), 1);
        let files = [(AMD_FACE, true), (ReplacementHash(2), false)];
        assert_eq!(missing_active_wide(files.into_iter(), off), 1);
        assert_eq!(missing_active_wide(files.into_iter(), on), 1);
        let files = [(NMB_COMPOSITE, false), (ReplacementHash(3), true)];
        assert_eq!(missing_active_wide(files.into_iter(), off), 0);
        assert_eq!(missing_active_wide(files.into_iter(), Gates { composite: true, ..off }), 1);
    }

    #[test]
    fn the_composite_replacement_is_opt_in() {
        use super::composite_on;
        for v in [Some("1"), Some("on"), Some(" ON "), Some("true"), Some("yes")] {
            assert!(composite_on(v), "{v:?} enables the composite replacement");
        }
        for v in [None, Some(""), Some("0"), Some("off"), Some("no"), Some("2")] {
            assert!(!composite_on(v), "{v:?} leaves the translation");
        }
    }

    #[test]
    fn the_froxel_and_pack_replacements_are_opt_in_and_leave_the_wide_heap_alone_when_off() {
        use super::{FROXEL, Gates, NMB_COMPOSITE, REPLACE_PACK, ReplacementHash, active_replacement, missing_active_wide};
        let off = Gates { face: false, froxel: false, pack: false, small_set: false, composite: false, steady: false };
        assert!(!active_replacement(FROXEL, off));
        assert!(active_replacement(FROXEL, Gates { froxel: true, ..off }));
        assert!(!active_replacement(NMB_COMPOSITE, off));
        assert!(active_replacement(NMB_COMPOSITE, Gates { composite: true, ..off }));
        for hash in REPLACE_PACK {
            assert!(!active_replacement(hash, off), "{hash:?}");
            assert!(active_replacement(hash, Gates { pack: true, ..off }), "{hash:?}");
            assert_eq!(active_replacement(hash, Gates { small_set: true, ..off }), super::SMALL_SET.contains(&hash), "{hash:?}");
        }
        assert!(active_replacement(ReplacementHash(1), off));
        for hash in REPLACE_PACK {
            let steady = Gates { steady: true, ..off };
            assert_eq!(active_replacement(hash, steady), hash == super::gi::TEMPORAL, "{hash:?}");
        }
        let files = [
            (FROXEL, false),
            (REPLACE_PACK[0], false),
            (ReplacementHash(1), true),
            (ReplacementHash(2), false),
        ];
        assert_eq!(missing_active_wide(files.into_iter(), off), 1);
        assert_eq!(missing_active_wide(files.into_iter(), Gates { froxel: true, ..off }), 2);
        assert_eq!(missing_active_wide(files.into_iter(), Gates { pack: true, ..off }), 2);
    }

    #[test]
    fn the_steady_light_build_is_read_only_with_its_switch() {
        use super::{File, SunAlpha, attach_variants_with, gi};
        use std::collections::HashMap;
        use std::path::{Path, PathBuf};
        let plain = |path: PathBuf| File {
            path,
            bytes: Vec::new(),
            digest_set: false,
            bindings: Vec::new(),
            native_16bit: false,
            views: Vec::new(),
            heap: false,
            interface: None,
            wide: None,
            od: None,
            counted: None,
            rays: false,
            no_rt: None,
            rebuild: None,
            sun_alpha: None,
            gi: None,
        };
        let dir = Path::new("set");
        let name = "34fb51b8a0312e82.compute.dxil";
        for steady in [false, true] {
            let key = ("34fb51b8a0312e82".to_owned(), "compute");
            let mut files = HashMap::from([(key.clone(), plain(dir.join(name)))]);
            let mut asked = Vec::new();
            attach_variants_with(dir, &mut files, &mut 0, false, false, steady, SunAlpha { traced: false, distant: false }, &[], &[], |path, _, _, _| {
                asked.push(path.to_path_buf());
                (path == dir.join(gi::STEADY).join(name)).then(|| plain(path.to_path_buf()))
            });
            let in_folder = asked.iter().any(|path| path.starts_with(dir.join(gi::STEADY)));
            assert_eq!(in_folder, steady, "{asked:?}");
            let used = if steady { dir.join(gi::STEADY).join(name) } else { dir.join(name) };
            assert_eq!(files[&key].path, used);
            assert_eq!(asked.contains(&dir.join("heap-2097152").join(name)), !steady);
        }
    }

    #[test]
    fn a_sun_alpha_build_is_read_only_with_its_switch_and_falls_back_to_the_plain_file() {
        use super::{DISTANT_SUN, File, SunAlpha, attach_variants_with, choose_o3, sun_alpha_build};
        use std::collections::HashMap;
        use std::path::{Path, PathBuf};
        let plain = |path: &Path| File {
            path: path.to_path_buf(),
            bytes: Vec::new(),
            digest_set: false,
            bindings: Vec::new(),
            native_16bit: false,
            views: Vec::new(),
            heap: false,
            interface: None,
            wide: None,
            od: None,
            counted: None,
            rays: false,
            no_rt: None,
            rebuild: None,
            sun_alpha: None,
            gi: None,
        };
        let dir = PathBuf::from("replace");
        let traced = "9701445db7a7e2f9";
        let distant = DISTANT_SUN[0];
        let name = |hash: &str| format!("{hash}.compute.dxil");
        for (wants_traced, wants_distant) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut files: HashMap<(String, &'static str), File> = [traced, distant]
                .map(|hash| ((hash.to_owned(), "compute"), plain(&dir.join(name(hash)))))
                .into();
            let mut asked: Vec<PathBuf> = Vec::new();
            let load = |path: &Path, _: &File, _: &str, _: &mut u64| {
                let sun = path.starts_with(dir.join("sun-alpha"));
                if sun {
                    asked.push(path.to_path_buf());
                }
                (sun || path.starts_with(dir.join("rt-rebuild"))).then(|| plain(path))
            };
            let wanted = SunAlpha { traced: wants_traced, distant: wants_distant };
            attach_variants_with(&dir, &mut files, &mut 0, false, true, false, wanted, &[], &[], load);
            assert_eq!(asked.len(), 2 * (usize::from(wants_traced) + usize::from(wants_distant)));
            for (hash, on) in [(traced, wants_traced), (distant, wants_distant)] {
                let file = files.get_mut(&(hash.to_owned(), "compute")).unwrap();
                assert_eq!(file.sun_alpha.is_some(), on, "{hash}");
                assert_eq!(std::ptr::eq(sun_alpha_build(false, file), &*file), !on);
                if !on {
                    continue;
                }
                let (_, o3) = choose_o3(false, true, sun_alpha_build(false, file));
                assert_eq!(o3.unwrap().path, dir.join("sun-alpha").join(name(hash)), "before the rebuild");
                let (_, o3) = choose_o3(true, false, sun_alpha_build(true, file));
                assert_eq!(o3.unwrap().path, dir.join("sun-alpha").join("heap-2097152").join(name(hash)));
                file.sun_alpha.as_mut().unwrap().wide = None;
                assert!(std::ptr::eq(sun_alpha_build(true, file), &*file), "no wide build: the plain file");
            }
        }
    }

    #[test]
    fn a_build_in_place_is_read_only_with_its_switch_and_for_both_heaps() {
        use super::{File, LAMP_BLUR, LAMP_TILES, LAMP_TRACE, LOCAL_AVERAGE, SunAlpha, attach_variants_with, choose_o3};
        use std::collections::HashMap;
        use std::path::{Path, PathBuf};
        let plain = |path: &Path| File {
            path: path.to_path_buf(),
            bytes: Vec::new(),
            digest_set: false,
            bindings: Vec::new(),
            native_16bit: false,
            views: Vec::new(),
            heap: false,
            interface: None,
            wide: None,
            od: None,
            counted: None,
            rays: false,
            no_rt: None,
            rebuild: None,
            sun_alpha: None,
            gi: None,
        };
        let dir = PathBuf::from("replace");
        let name = |hash: &str| format!("{hash}.compute.dxil");
        for (swap, programs, other, on, has_wide) in [
            (LOCAL_AVERAGE, LAMP_BLUR, LAMP_TRACE[0], false, true),
            (LOCAL_AVERAGE, LAMP_BLUR, LAMP_TRACE[0], true, true),
            (LOCAL_AVERAGE, LAMP_BLUR, LAMP_TRACE[0], true, false),
            (LAMP_TILES, LAMP_TRACE, LAMP_BLUR[0], false, true),
            (LAMP_TILES, LAMP_TRACE, LAMP_BLUR[0], true, true),
            (LAMP_TILES, LAMP_TRACE, LAMP_BLUR[0], true, false),
        ] {
            let mean = dir.join(swap.folder);
            assert_eq!(dir.join(swap.wide), mean.join("heap-2097152"));
            let swaps = [swap];
            let mut files: HashMap<(String, &'static str), File> = [programs[0], programs[1], other]
                .map(|hash| ((hash.to_owned(), "compute"), plain(&dir.join(name(hash)))))
                .into();
            let mut asked = 0;
            let load = |path: &Path, _: &File, _: &str, _: &mut u64| {
                asked += usize::from(path.starts_with(&mean));
                let none = path.starts_with(mean.join("heap-2097152")) && !has_wide;
                (!none).then(|| plain(path))
            };
            let sun = SunAlpha { traced: false, distant: false };
            attach_variants_with(&dir, &mut files, &mut 0, false, true, false, sun, if on { &swaps } else { &[] }, &[], load);
            assert_eq!(asked, if on { 4 } else { 0 });
            for hash in [programs[0], programs[1], other] {
                let file = &files[&(hash.to_owned(), "compute")];
                let taken = on && has_wide && hash != other;
                assert_eq!(file.path, if taken { mean.join(name(hash)) } else { dir.join(name(hash)) });
                assert!(file.no_rt.as_ref().is_some_and(|f| f.path.starts_with(dir.join("no-rt")) && f.wide.is_some()), "{hash}");
                for (wide, rebuild) in [(false, false), (true, false), (false, true), (true, true)] {
                    let (_, o3) = choose_o3(wide, rebuild, file);
                    assert_eq!(o3.unwrap().path.starts_with(&mean), taken, "{hash} {wide} {rebuild}");
                }
            }
        }
    }

    #[test]
    fn a_rebuilt_replacement_is_used_only_with_its_switch_and_falls_back_to_the_plain_wide_file() {
        use super::{File, choose_o3};
        use std::path::PathBuf;
        let plain = |path: &str| File {
            path: PathBuf::from(path),
            bytes: Vec::new(),
            digest_set: false,
            bindings: Vec::new(),
            native_16bit: false,
            views: Vec::new(),
            heap: false,
            interface: None,
            wide: None,
            od: None,
            counted: None,
            rays: false,
            no_rt: None,
            rebuild: None,
            sun_alpha: None,
            gi: None,
        };
        let mut base = plain("base.dxil");
        base.wide = Some(Box::new(plain("base-wide.dxil")));
        let mut rebuild = plain("rt-rebuild/base.dxil");
        let mut rebuild_wide = plain("rt-rebuild/wide.dxil");
        rebuild_wide.counted = None;
        rebuild.wide = Some(Box::new(rebuild_wide));
        base.rebuild = Some(Box::new(rebuild));

        let (owner, o3) = choose_o3(false, false, &base);
        assert!(std::ptr::eq(owner, &base));
        assert!(o3.is_some_and(|f| f.path == PathBuf::from("base.dxil")));
        let (owner, o3) = choose_o3(false, true, &base);
        assert_eq!(owner.path, PathBuf::from("rt-rebuild/base.dxil"));
        assert_eq!(o3.unwrap().path, PathBuf::from("rt-rebuild/base.dxil"));
        let (owner, o3) = choose_o3(true, true, &base);
        assert_eq!(owner.path, PathBuf::from("rt-rebuild/base.dxil"));
        assert_eq!(o3.unwrap().path, PathBuf::from("rt-rebuild/wide.dxil"));

        base.rebuild.as_mut().unwrap().wide = None;
        let (owner, o3) = choose_o3(true, true, &base);
        assert_eq!(owner.path, PathBuf::from("base.dxil"));
        assert_eq!(o3.unwrap().path, PathBuf::from("base-wide.dxil"));
    }

    #[test]
    fn replacement_folder_is_looked_for_beside_the_exe_then_in_both_build_tree_layouts() {
        use std::path::Path;
        let repo = Path::new("repo");
        let target = repo.join("target");
        let plain = target.join("release");
        assert_eq!(
            super::candidates(&plain),
            vec![
                plain.join("shader-replace"),
                target.join("shader-replace"),
                repo.join("shader-replace"),
            ]
        );
        let explicit = target.join("x86_64-pc-windows-msvc").join("release");
        assert_eq!(super::candidates(&explicit), vec![explicit.join("shader-replace"), target.join("shader-replace")]);
    }

    #[test]
    fn a_stale_target_triple_shader_replace_does_not_win_over_the_build_output() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let repo = std::env::temp_dir().join(format!("leila-shader-replace-order-{}-{unique}", std::process::id()));
        let triple = repo.join("target").join("x86_64-pc-windows-msvc");
        let built = repo.join("target").join("shader-replace");
        std::fs::create_dir_all(triple.join("shader-replace")).unwrap();
        std::fs::create_dir_all(triple.join("release")).unwrap();
        std::fs::create_dir_all(&built).unwrap();
        let found = super::first_folder(&super::candidates(&triple.join("release")));
        std::fs::remove_dir_all(&repo).unwrap();
        assert_eq!(found, Some(built));
    }

    #[test]
    fn the_sets_that_lose_or_are_never_searched_are_named_and_the_taken_one_is_not() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("leila-shader-replace-others-{}-{unique}", std::process::id()));
        let repo = root.join("repo");
        let package_bin = root.join("Leila").join("bin");
        let packaged = package_bin.join("shader-replace");
        let sibling = root.join("Leila").join("shader-replace");
        let built = repo.join("target").join("shader-replace");
        std::fs::create_dir_all(&packaged).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::create_dir_all(&built).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
        let looked = vec![packaged.clone(), sibling.clone()];
        let from_checkout = super::other_sets(&packaged, &looked, Some(&repo));
        let from_package = super::other_sets(&packaged, &looked, Some(&package_bin));
        let candidate_copy = super::other_sets(&packaged, &looked, Some(&repo));
        let deduplicated = super::other_sets(&built, &[packaged.clone(), built.clone()], Some(&repo));
        let alone = super::other_sets(&packaged, std::slice::from_ref(&packaged), None);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(from_checkout, vec![sibling.clone(), built.clone()]);
        assert_eq!(from_package, vec![sibling.clone()]);
        assert_eq!(candidate_copy, from_checkout);
        assert_eq!(deduplicated, vec![packaged]);
        assert!(alone.is_empty());
    }

    #[test]
    fn no_set_that_exists_is_reported_as_none() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("leila-shader-replace-none-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let looked = vec![root.join("bin").join("shader-replace"), root.join("target").join("shader-replace")];
        let taken = super::first_folder(&looked);
        let others = super::other_sets(&root, &looked, Some(&root));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(taken, None);
        assert!(others.is_empty());
    }

    #[test]
    fn replacement_hash_uses_inline_u64_and_preserves_filename_format() {
        assert_eq!(
            std::mem::size_of::<super::ReplacementHash>(),
            std::mem::size_of::<u64>()
        );
        let hash = super::ReplacementHash::parse("191ecaed66eea3b1").unwrap();
        assert_eq!(hash.0, 0x191ecaed66eea3b1);

        assert!(super::ReplacementHash::parse("191ECAED66EEA3B1").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3bZ").is_none());
        let (parsed, stage, _) = super::key("191ecaed66eea3b1.compute.dxil", ".dxil").unwrap();
        assert_eq!(super::ReplacementHash::parse(&parsed), Some(hash));
        assert_eq!(stage, "compute");
        assert!(super::key("191ECAED66EEA3B1.compute.dxil", ".dxil").is_none());
    }

    #[test]
    fn nvidia_shadow_policy_scopes_oom_workaround_to_blackwell_and_selects_od() {
        const H: &str = "191ecaed66eea3b1";
        const LEGACY_O3: usize = 173_496;
        const COMPACT_O3: usize = 40_712;
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(61742), false, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(61692), false, false, LEGACY_O3), NvidiaShadowPolicy::UseO3);

        for drv in [61656, 61664, 61692, 61714] {
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, true, LEGACY_O3), NvidiaShadowPolicy::UseOd);
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, false, LEGACY_O3),
                NvidiaShadowPolicy::SkipMissingOd
            );
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, true, COMPACT_O3), NvidiaShadowPolicy::UseO3);
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, false, COMPACT_O3), NvidiaShadowPolicy::UseO3);
        }

        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(62147), true, true, COMPACT_O3), NvidiaShadowPolicy::UseOd);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(62147), true, false, COMPACT_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(62147), false, true, COMPACT_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, None, true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);

        assert_eq!(nvidia_shadow_policy(H, "compute", Some("1"), Some(61664), true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("o3"), Some(61664), true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, true, COMPACT_O3), NvidiaShadowPolicy::UseOd);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, false, COMPACT_O3), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("0"), Some(61742), false, true, COMPACT_O3), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("off"), Some(62147), true, true, COMPACT_O3), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("0"), Some(62147), true, true, COMPACT_O3), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy("07c93bfb77fecebb", "compute", Some("0"), Some(61664), true, true, LEGACY_O3), NvidiaShadowPolicy::UseO3);
    }

    #[test]
    fn only_the_leak_plug_is_ever_left_out() {
        assert!(!super::leak_plug_skipped("191ecaed66eea3b1", "compute"));
        assert!(!super::leak_plug_skipped("e8c962358d862e3f", "pixel"));
    }

    #[test]
    fn nvidia_shadow_info_skips_uninitialized_host_without_creating_device() {
        use std::sync::OnceLock;
        const H: &str = "191ecaed66eea3b1";

        let uninitialized: OnceLock<Option<(Option<u32>, bool)>> = OnceLock::new();
        let mut called = false;
        let (ver, blackwell) = super::initialized_nvidia_shadow_info(&uninitialized, |&(v, b)| {
            called = true;
            (v, b)
        });
        assert!(!called);
        assert!(uninitialized.get().is_none());
        assert_eq!((ver, blackwell), (None, false));
        const LEGACY_O3: usize = 173_496;
        const COMPACT_O3: usize = 40_712;
        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, ver, blackwell, true, LEGACY_O3),
            NvidiaShadowPolicy::UseO3
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("od"), ver, blackwell, true, COMPACT_O3),
            NvidiaShadowPolicy::UseOd
        );

        let initialized: OnceLock<Option<(Option<u32>, bool)>> = OnceLock::new();
        let _ = initialized.set(Some((Some(61714), true)));
        let (ver, blackwell) = super::initialized_nvidia_shadow_info(&initialized, |&(v, b)| (v, b));
        assert_eq!((ver, blackwell), (Some(61714), true));
        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, ver, blackwell, true, LEGACY_O3),
            NvidiaShadowPolicy::UseOd
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, ver, blackwell, true, COMPACT_O3),
            NvidiaShadowPolicy::UseO3
        );
    }

    #[test]
    fn compact_structured_o3_bypasses_blackwell_od_fallback_at_ceiling() {
        const H: &str = "191ecaed66eea3b1";
        let at_ceiling = super::STRUCTURED_O3_MAX_BYTES;
        let above_ceiling = at_ceiling + 1;

        for drv in [61600, 61664, 61714, 62099] {
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, true, at_ceiling),
                NvidiaShadowPolicy::UseO3
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, false, at_ceiling),
                NvidiaShadowPolicy::UseO3
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, true, above_ceiling),
                NvidiaShadowPolicy::UseOd
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, false, above_ceiling),
                NvidiaShadowPolicy::SkipMissingOd
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", Some("od"), Some(drv), true, true, at_ceiling),
                NvidiaShadowPolicy::UseOd
            );
            assert_eq!(
                nvidia_shadow_policy(H, "compute", Some("0"), Some(drv), true, true, at_ceiling),
                NvidiaShadowPolicy::SkipByOverride
            );
        }
    }

    fn container_with_features(flags: Option<u64>) -> Vec<u8> {
        let parts = u32::from(flags.is_some());
        let header = 0x20 + 4 * parts;
        let total = header + if flags.is_some() { 8 + 8 } else { 0 };
        let mut c = b"DXBC".to_vec();
        c.extend([0; 16]);
        c.extend(1u16.to_le_bytes());
        c.extend(0u16.to_le_bytes());
        c.extend(total.to_le_bytes());
        c.extend(parts.to_le_bytes());
        if let Some(flags) = flags {
            c.extend(header.to_le_bytes());
            c.extend(b"SFI0");
            c.extend(8u32.to_le_bytes());
            c.extend(flags.to_le_bytes());
        }
        c
    }

    #[test]
    fn replacements_with_ray_queries_are_known_by_their_feature_flags() {
        let needs = |flags| super::needs_rays(&leila_shader::Container::parse(&container_with_features(flags)).unwrap());
        assert!(needs(Some(super::SFI0_RAYTRACING_TIER_1_1)));
        assert!(needs(Some(super::SFI0_RAYTRACING_TIER_1_1 | 0x1)));
        assert!(!needs(Some(0x1)));
        assert!(!needs(Some(0)));
        assert!(!needs(None));
    }
}

#[cfg(test)]
mod native_16bit_tests {
    use super::{Container, device_refusal, uses_native_16bit};

    fn with_features(flags: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"DXBC");
        bytes.extend_from_slice(&[0; 16]);
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&52u32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&36u32.to_le_bytes());
        bytes.extend_from_slice(b"SFI0");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        bytes.extend_from_slice(&flags.to_le_bytes());
        bytes
    }

    #[test]
    fn the_native_low_precision_feature_bit_is_read_from_sfi0() {
        for flags in [0x4_0000, 0x4_0000 | 0x4000 | 0x2] {
            let bytes = with_features(flags);
            assert!(uses_native_16bit(&Container::parse(&bytes).unwrap()), "{flags:#x}");
        }
        for flags in [0, 0x4000 | 0x2, 0x10] {
            let bytes = with_features(flags);
            assert!(!uses_native_16bit(&Container::parse(&bytes).unwrap()), "{flags:#x}");
        }
        let mut none = with_features(0);
        none.truncate(32);
        none[24..28].copy_from_slice(&32u32.to_le_bytes());
        none[28..32].copy_from_slice(&0u32.to_le_bytes());
        assert!(!uses_native_16bit(&Container::parse(&none).unwrap()));
    }

    #[test]
    fn only_a_device_known_to_lack_native_16bit_ops_refuses_a_16bit_replacement() {
        assert!(device_refusal(true, Some(false)).is_some_and(|why| why.contains("16-bit")));
        assert_eq!(device_refusal(true, Some(true)), None);
        assert_eq!(device_refusal(true, None), None);
        for device in [Some(false), Some(true), None] {
            assert_eq!(device_refusal(false, device), None);
        }
    }
}

#[cfg(test)]
mod env_tests {
    use super::{named_folder, off_value};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn the_off_values_are_read_whatever_their_case_and_spaces() {
        for v in ["0", "off", "none", "OFF", "Off", " None ", "0 ", "\"off\"", " \"0\" "] {
            assert!(off_value(v), "{v:?} turns the replacements off");
        }
        for v in ["1", r"D:\shaders", "offline"] {
            assert!(!off_value(v), "{v:?} is not an off value");
        }
    }

    #[test]
    fn rt_counts_variant_is_only_read_by_a_diagnostics_build() {
        use super::{attach_variants, folder_identity, File};
        use std::collections::HashMap;
        let dir = std::env::temp_dir().join(format!("leila-shader-replace-counts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("rt-counts")).unwrap();
        std::fs::write(dir.join("rt-counts").join("0123456789abcdef.compute.dxil"), b"not a container").unwrap();
        let base = File {
            path: dir.join("0123456789abcdef.compute.dxil"),
            bytes: Vec::new(),
            digest_set: false,
            bindings: Vec::new(),
            native_16bit: false,
            views: Vec::new(),
            heap: false,
            interface: None,
            wide: None,
            od: None,
            counted: None,
            rays: false,
            no_rt: None,
            rebuild: None,
            sun_alpha: None,
            gi: None,
        };
        let mut files = HashMap::from([(("0123456789abcdef".to_owned(), "compute"), base)]);
        let mut refused = 0u64;
        attach_variants(&dir, &mut files, &mut refused);
        let file = files.get(&("0123456789abcdef".to_owned(), "compute")).unwrap();
        if super::counters_wanted() {
            assert_eq!(refused, 1);
            assert!(file.counted.is_none());
        } else {
            assert_eq!(refused, 0);
            assert!(file.counted.is_none());
        }
        let before = folder_identity(&dir);
        std::fs::write(dir.join("rt-counts").join("0123456789abcdef.compute.dxil"), b"other bytes").unwrap();
        assert_ne!(folder_identity(&dir), before, "a change under rt-counts/ changes the identity");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_named_folder_is_taken_without_the_spaces_around_it() {
        assert_eq!(named_folder(OsStr::new(r"D:\leila\shader-replace ")), Some(PathBuf::from(r"D:\leila\shader-replace")));
        assert_eq!(named_folder(OsStr::new(r"D:\leila\shader-replace")), Some(PathBuf::from(r"D:\leila\shader-replace")));
        assert_eq!(
            named_folder(OsStr::new(r#""D:\My Games\shader-replace" "#)),
            Some(PathBuf::from(r"D:\My Games\shader-replace"))
        );
        assert_eq!(named_folder(OsStr::new("  ")), None);
        assert_eq!(named_folder(OsStr::new(r#""""#)), None);
    }
}

#[cfg(test)]
mod retired_tests {
    use super::retired;

    #[test]
    fn retired_replacements_match_whole_names_only() {
        assert!(retired("6697dff15287e544.compute.dxil"));
        assert!(retired("64ea0f3428db6a24.pixel.dxil"));
        assert!(!retired("6697dff15287e544.pixel.dxil"));
        assert!(!retired("6697dff15287e544.computex.dxil"));
        assert!(!retired("2dc364df5d3278b8.compute.dxil"));
    }
}
