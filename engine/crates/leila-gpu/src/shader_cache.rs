use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

use leila_pipeline::{Cache, CacheKey, Converter};
use leila_shader::emit::{HostShader, StaticSampler, UserData};
use leila_shader::resource::RootIndexedView;
use leila_shader::{HwStage, RootType};

pub(crate) const FORMAT: u32 = 1;

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

pub fn use_shader_cache(dir: PathBuf) {
    #[cfg(windows)]
    crate::pipeline::samplers::use_folder(dir.with_file_name("pipelines"));
    match Cache::open(dir) {
        Ok(cache) => {
            let days = std::env::var("LEILA_SHADER_CACHE_DAYS").ok().and_then(|v| v.parse::<u64>().ok());
            if let Some(days) = days.filter(|&d| d > 0) {
                let cache = cache.clone();
                let max_age = std::time::Duration::from_secs(days * 24 * 60 * 60);
                let _ = std::thread::Builder::new()
                    .name("shader cache prune".into())
                    .spawn(move || {
                        cache.prune(max_age);
                    });
            }
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "no shader cache"),
    }
}

pub fn translator_id() -> String {
    format!("{} {FORMAT}", env!("LEILA_TRANSLATOR"))
}

pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

const KEYED: [&str; 57] = [
    "LEILA_EXACT64",
    "LEILA_HWRT_MIN_T",
    "LEILA_VIEW_START_REMAINDER",
    "LEILA_SIZE_FROM_TABLE",
    "LEILA_WAVE_WIDE",
    "LEILA_WATER_VOLUME_PORTALS",
    "LEILA_WAVE_DEEP_SKIPS",
    "LEILA_WAVE_OWN_BITS",
    "LEILA_WAVE_LOCAL",
    "LEILA_LDS_WRITE_ONLY_OK",
    "LEILA_LDS_LAST_RESORT",
    "LEILA_LDS_ISOLATED_ADD",
    "LEILA_WAVE_WIDE_FALLBACK",
    "LEILA_WAVE_WIDE_FALLBACK_SKIP",
    "LEILA_F16_NEAREST",
    "LEILA_FILTER_3D",
    "LEILA_HELPER_OWN",
    "LEILA_FIRSTLANE_OWN",
    "LEILA_FIRST_HALF",
    "LEILA_STRICT_JOINS",
    "LEILA_UNIFORM_LOADS",
    "LEILA_MESH_OUTPUT_STRICT",
    "LEILA_BVH_FENCES",
    "LEILA_BVH_BOUNDS",
    "LEILA_BVH_MISS",
    "LEILA_SHADOW_RAYS_LIT",
    "LEILA_NAN_SCRUB",
    "LEILA_MEMORY_NEAR",
    "LEILA_MESH_LINK",
    "LEILA_QUAD_DIVERGENT",
    "LEILA_THREAD_TICKET",
    "LEILA_LDS_LOOP_ATOMICS",
    "LEILA_LDS_BOUNDS",
    "LEILA_LDS_BOUNDS_EXEMPT",
    "LEILA_LDS_MESH_FREE",
    "LEILA_RAW_HIGH",
    "LEILA_LOOPS_WAVE",
    "LEILA_LDS_FIRST_INIT",
    "LEILA_LDS_INIT_HOIST",
    "LEILA_HDR_CLAMP",
    "LEILA_SAMPLED_MARKS",
    "LEILA_DEFRAG",
    "LEILA_SAFE_SINGLE_WAVE",
    "LEILA_CODE_TABLE_AFTER",
    "LEILA_WAVE_FOLDED",
    "LEILA_WAVE_FOLDED_ONLY",
    "LEILA_WAVE_FOLDED_SKIP",
    "LEILA_WAVE_FOLDED_FIRST",
    "LEILA_WAVE_PAIR",
    "LEILA_WAVE_PAIR_NOT",
    "LEILA_MINMAX_NONZERO",
    "LEILA_MED3_CLAMP",
    "LEILA_VMEM_ALIGN4",
    "LEILA_LEGACY_MUL_FORMS",
    "LEILA_GUARD_LIVENESS",
    "LEILA_LDS_BATCH",
    "LEILA_PAIR_FIRST",
];

fn build() -> [u8; 32] {
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        let limit = leila_shader::emit::loop_limit();
        if limit != leila_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "LEILA_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut bytes = env!("LEILA_TRANSLATOR").as_bytes().to_vec();
        bytes.extend_from_slice(&FORMAT.to_le_bytes());
        bytes.extend_from_slice(&limit.to_le_bytes());
        bytes.push(leila_shader::emit::group_sync());
        for name in KEYED {
            bytes.extend_from_slice(name.as_bytes());
            append_setting_value(&mut bytes, std::env::var_os(name).as_deref());
        }
        if std::env::var_os("LEILA_BVH_MISS").is_some_and(|v| v == "1") || leila_shader::emit::hw_rt() {
            bytes.extend_from_slice(if leila_shader::emit::bvh_miss() { b"rays miss every node\0".as_slice() } else { b"rays walk: the builder runs\0" });
        }
        if leila_shader::emit::early_depth() {
            tracing::info!(
                "LEILA_EARLY_DEPTH=1: pixel programs whose console code tests depth before them get the host's early depth-stencil test"
            );
            bytes.extend_from_slice(b"LEILA_EARLY_DEPTH=1");
            bytes.push(0);
        }
        if std::env::var_os("LEILA_NAN_SCRUB").is_some_and(|v| v == "1") {
            bytes.extend_from_slice(b"LEILA_NAN_SCRUB=1");
            bytes.push(0);
        }
        if leila_shader::emit::sampled_marks_on() {
            bytes.extend_from_slice(b"LEILA_SAMPLED_MARKS=1");
            bytes.push(0);
        }
        bytes.extend_from_slice(&leila_shader::emit::shader_opt().to_le_bytes());
        if leila_shader::emit::bvh_no_hit() {
            bytes.extend_from_slice(b"LEILA_BVH_NO_HIT=1\0");
        }
        if leila_shader::emit::constants_raw() {
            bytes.extend_from_slice(b"LEILA_PORT_CBV=1");
        }
        if leila_shader::emit::hw_rt() {
            bytes.extend_from_slice(b"LEILA_HW_RT=1\0");
            if !leila_shader::emit::hw_rt_lift() {
                bytes.extend_from_slice(b"LEILA_HW_RT_LIFT=0\0");
            }
        }
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    if let Some(knee) = leila_shader::emit::particle_knee() {
        hash.update(b"LEILA_PARTICLE_KNEE");
        hash.update(&knee.to_bits().to_le_bytes());
    }
    for value in leila_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    *hash.finalize().as_bytes()
}

fn append_setting_value(bytes: &mut Vec<u8>, value: Option<&std::ffi::OsStr>) {
    bytes.push(b'=');
    bytes.push(u8::from(value.is_some()));
    if let Some(value) = value {
        bytes.extend_from_slice(value.as_encoded_bytes());
    }
    bytes.push(0);
}

pub(crate) fn translation() -> [u8; 32] {
    build()
}

pub fn precompile(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    let misses = MISSES.load(Ordering::Relaxed);
    host_shader(container)?;
    Ok(MISSES.load(Ordering::Relaxed) == misses)
}

const TITLE_THREADS: usize = 14;

struct Turns {
    limit: usize,
    busy: Mutex<usize>,
    free: Condvar,
}

struct Turn<'a>(&'a Turns);

impl Turns {
    fn new(limit: usize) -> Self {
        Self { limit: limit.max(1), busy: Mutex::new(0), free: Condvar::new() }
    }

    fn take(&self) -> Turn<'_> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        while *busy >= self.limit {
            busy = self.free.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        *busy += 1;
        Turn(self)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.busy.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.0.free.notify_one();
    }
}

fn worker_turn() -> Option<Turn<'static>> {
    static TURNS: OnceLock<Option<Turns>> = OnceLock::new();
    if !std::thread::current().name().is_some_and(|n| n.starts_with("leila-pipelines-")) {
        return None;
    }
    let turns = TURNS.get_or_init(|| {
        let asked = std::env::var("LEILA_TRANSLATE_JOBS").ok()?;
        let processors = std::thread::available_parallelism().map_or(2, |n| n.get());
        let limit = match asked.trim() {
            "auto" => processors.saturating_sub(TITLE_THREADS),
            n => n.parse().ok()?,
        };
        tracing::info!(limit = limit.max(1), "translations at once on the pipeline workers");
        Some(Turns::new(limit))
    });
    turns.as_ref().map(Turns::take)
}

pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    shader_variant(container, None)
}

pub(crate) enum MeshLink<'a> {
    Pixel { masked: bool },
    Mesh(Option<&'a [u8]>),
}

pub(crate) fn linked_shader(container: &[u8], link: MeshLink<'_>) -> Result<HostShader, String> {
    shader_variant(container, Some(link))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn host_shader_masked(container: &[u8]) -> Result<HostShader, String> {
    shader_variant_as(container, None, true)
}

fn shader_variant(container: &[u8], link: Option<MeshLink<'_>>) -> Result<HostShader, String> {
    shader_variant_as(container, link, false)
}

fn variant_masked(link: Option<&MeshLink<'_>>, masked: bool) -> bool {
    masked || matches!(link, Some(MeshLink::Pixel { masked: true }))
}

fn variant_key(
    base: [u8; 32],
    link: Option<&MeshLink<'_>>,
    masked: bool,
) -> [u8; 32] {
    let masked = variant_masked(link, masked);
    let mut key = base;
    if let Some(link) = link {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&key);
        match link {
            MeshLink::Pixel { .. } => {
                hasher.update(b"linked pixel");
            }
            MeshLink::Mesh(pixel) => {
                hasher.update(b"linked mesh");
                if let Some(pixel) = pixel {
                    hasher.update(pixel);
                }
            }
        }
        key = *hasher.finalize().as_bytes();
    }
    if masked {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&key);
        hasher.update(b"pixel-mask");
        key = *hasher.finalize().as_bytes();
    }
    key
}

fn shader_variant_as(container: &[u8], link: Option<MeshLink<'_>>, masked: bool) -> Result<HostShader, String> {
    let masked = variant_masked(link.as_ref(), masked);
    use leila_shader::emit;
    let translate = |c: &[u8]| {
        let _turn = worker_turn();
        let hash = blake3::hash(c).to_hex();
        let run = || match &link {
            None => emit::translate(c),
            Some(MeshLink::Pixel { .. }) => emit::link_pixel(c),
            Some(MeshLink::Mesh(pixel)) => emit::link_mesh(c, *pixel),
        };
        emit::with_program(&hash[..16], || {
            let out = if masked { emit::with_pixel_mask(run) } else { run() };
            #[cfg(feature = "diagnostics")]
            if emit::lds_clamped() > 0 {
                tracing::info!(
                    shader = %&hash[..16],
                    accesses = emit::lds_clamped(),
                    mesh = emit::lds_clamped_mesh(),
                    "LDS bounds kept"
                );
            }
            out
        })
        .map_err(|e| e.to_string())
    };
    let key = variant_key(build(), link.as_ref(), masked);
    let shader = match CACHE.get() {
        Some(cache) => cached(cache, &key, container, translate),
        None => translate(container),
    }?;
    #[cfg(windows)]
    crate::pipeline::samplers::know(&shader.static_samplers);
    Ok(shader)
}

struct Translate<F> {
    translate: F,
    produced: Mutex<Option<HostShader>>,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        let encoded = encode(&shader);
        *self.produced.lock().unwrap_or_else(|e| e.into_inner()) = Some(shader);
        Ok(encoded)
    }
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], container].concat();
    let mut converter = Translate {
        translate,
        produced: Mutex::new(None),
    };
    let key = CacheKey::new(&converter, &input);
    let path = cache.path_for(&key);
    if let Some(shader) = std::fs::read(&path).ok().and_then(|bytes| decode(&bytes)) {
        if !leila_shader::emit::sampled_marks_on() && shader.root_uavs.contains(&leila_shader::emit::SLOT_SAMPLED) {
            tracing::debug!(
                entry = %entry_name(&path),
                "shader cache entry carries SLOT_SAMPLED while LEILA_SAMPLED_MARKS=0; translating again"
            );
            let _ = std::fs::remove_file(&path);
        } else {
            HITS.fetch_add(1, Ordering::Relaxed);
            Cache::mark_used(&path);
            tracing::debug!(entry = %entry_name(&path), "shader from the cache");
            return Ok(shader);
        }
    }

    let published = cache.convert_and_store(&key, &converter, &input);
    if let Some(shader) = converter.produced.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
        MISSES.fetch_add(1, Ordering::Relaxed);
        match published {
            Ok(()) => tracing::debug!(entry = %entry_name(&path), "shader translated and cached"),
            Err(error) => tracing::debug!(entry = %entry_name(&path), %error, "shader translated, cache write failed"),
        }
        return Ok(shader);
    }
    Err(format!("{:#}", published.expect_err("successful conversion retains its shader")))
}

fn entry_name(path: &std::path::Path) -> String {
    let parent = path.parent().and_then(|p| p.file_name()).unwrap_or_default();
    format!("<path>/{}/{}", parent.to_string_lossy(), path.file_name().unwrap_or_default().to_string_lossy())
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

fn encoded_len(s: &HostShader) -> usize {
    40 + s.dxil.len()
        + 16 * s.user_data.len()
        + 16 * s.samplers.len()
        + 40 * s.static_samplers.len()
        + s.root_cbvs.len()
        + s.root_srvs.len()
        + s.root_uavs.len()
        + 20 * s.root_indexed_views.len()
        + ray_queries_len(&s.ray_queries)
}

fn ray_queries_len(q: &leila_shader::emit::RayQueries) -> usize {
    if *q == leila_shader::emit::RayQueries::default() {
        return 0;
    }
    16 + 12 * q.tlas_srvs.len() + q.why.as_ref().map_or(0, String::len)
}

fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = Vec::with_capacity(encoded_len(s));
    out.extend_from_slice(MAGIC);
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    let q = &s.ray_queries;
    if ray_queries_len(q) > 0 {
        word(&mut out, q.tlas_srvs.len() as u32);
        for &(tlas, table, dword) in &q.tlas_srvs {
            word(&mut out, u32::from(tlas));
            word(&mut out, u32::from(table));
            word(&mut out, dword);
        }
        word(&mut out, u32::from(q.found[0]) | u32::from(q.found[1]) << 16);
        word(&mut out, u32::from(q.lifted[0]) | u32::from(q.lifted[1]) << 16);
        let why = q.why.as_deref().unwrap_or("");
        word(&mut out, why.len() as u32);
        out.extend(why.as_bytes());
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn count(&mut self, stride: usize) -> Option<usize> {
            let n = self.word()? as usize;
            (n <= self.0.len() / stride).then_some(n)
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.count(16)?;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.count(16)?;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.count(40)?;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.count(20)?;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let mut ray_queries = leila_shader::emit::RayQueries::default();
    if !r.0.is_empty() {
        let n = r.count(12)?;
        for _ in 0..n {
            ray_queries.tlas_srvs.push((
                u8::try_from(r.word()?).ok()?,
                u8::try_from(r.word()?).ok()?,
                r.word()?,
            ));
        }
        let (found, lifted) = (r.word()?, r.word()?);
        ray_queries.found = [found as u16, (found >> 16) as u16];
        ray_queries.lifted = [lifted as u16, (lifted >> 16) as u16];
        let why = r.list()?;
        if !why.is_empty() {
            ray_queries.why = Some(String::from_utf8(why).ok()?);
        }
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        ray_queries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shader() -> HostShader {
        HostShader {
            ray_queries: Default::default(),
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
        }
    }

    #[test]
    fn a_program_with_ray_queries_comes_back_with_them_and_one_without_as_before() {
        let plain = shader();
        assert_eq!(encode(&plain).len(), encoded_len(&plain));
        let mut lifted = shader();
        lifted.ray_queries = leila_shader::emit::RayQueries {
            tlas_srvs: vec![(leila_shader::emit::SLOT_TLAS_BASE, 1, 16)],
            found: [3, 1],
            lifted: [2, 0],
            why: Some("bvh32: orphan inner/unpaired bvh32".to_owned()),
        };
        let bytes = encode(&lifted);
        assert_eq!(bytes.len(), encoded_len(&lifted));
        let back = decode(&bytes).expect("decoded");
        assert_eq!(back.ray_queries, lifted.ray_queries);
        assert_eq!(decode(&encode(&plain)).expect("decoded").ray_queries, Default::default());
        assert!(decode(&bytes[..bytes.len() - 1]).is_none(), "a cut record is no entry");
    }

    #[test]
    fn unset_and_empty_settings_do_not_reuse_a_cached_translation() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let runs = AtomicU64::new(0);
        let mut outputs = Vec::new();
        for setting in [Some(""), None, Some("skip-one"), None, Some("")] {
            let mut input = b"setting".to_vec();
            append_setting_value(&mut input, setting.map(std::ffi::OsStr::new));
            let build = blake3::hash(&input);
            let result = cached(&cache, build.as_bytes(), b"synthetic", |_| {
                runs.fetch_add(1, Ordering::Relaxed);
                let mut value = shader();
                value.dxil.push(match setting { None => 0, Some("") => 1, _ => 2 });
                Ok(value)
            }).unwrap();
            outputs.push(*result.dxil.last().unwrap());
        }
        assert_eq!(outputs, [1, 0, 2, 0, 1]);
        assert_eq!(runs.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn nv06_linked_pixel_mask_cache_identity() {
        let base = [7u8; 32];

        let linked = MeshLink::Pixel { masked: false };
        let linked_masked = MeshLink::Pixel { masked: true };
        let depth_only = MeshLink::Mesh(None);
        let paired_a = MeshLink::Mesh(Some(b"synthetic pixel A"));
        let paired_b = MeshLink::Mesh(Some(b"synthetic pixel B"));

        assert!(!variant_masked(None, false));
        assert!(variant_masked(None, true));
        assert!(!variant_masked(Some(&linked), false));
        assert!(variant_masked(Some(&linked_masked), false));
        assert!(!variant_masked(Some(&depth_only), false));

        let keys = [
            variant_key(base, None, false),
            variant_key(base, None, true),
            variant_key(base, Some(&linked), false),
            variant_key(base, Some(&linked_masked), false),
            variant_key(base, Some(&depth_only), false),
            variant_key(base, Some(&paired_a), false),
            variant_key(base, Some(&paired_b), false),
        ];

        let distinct: std::collections::HashSet<_> =
            keys.iter().collect();

        assert_eq!(distinct.len(), keys.len());
        assert_eq!(keys[0], base);

        let mut hash = blake3::Hasher::new();
        hash.update(&base);
        hash.update(b"linked pixel");
        assert_eq!(keys[2], *hash.finalize().as_bytes());

        let mut hash = blake3::Hasher::new();
        hash.update(&keys[2]);
        hash.update(b"pixel-mask");
        assert_eq!(keys[3], *hash.finalize().as_bytes());

        assert_eq!(
            keys[3],
            variant_key(base, Some(&linked_masked), true)
        );
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        assert_eq!(cached(&cache, &[8; 32], container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH1 broken").unwrap();
        }
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail).is_err());
    }

    #[test]
    fn turns_hold_the_limit() {
        use std::sync::atomic::AtomicU32;
        let turns = &Turns::new(3);
        let (now, most) = (&AtomicU32::new(0), &AtomicU32::new(0));
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(move || {
                    for _ in 0..20 {
                        let _turn = turns.take();
                        most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                        std::thread::yield_now();
                        now.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            }
        });
        assert!((1..=3).contains(&most.load(Ordering::SeqCst)));
        assert_eq!(*turns.busy.lock().unwrap(), 0);
        assert_eq!(Turns::new(0).limit, 1);
    }

    #[test]
    fn unreplaceable_cache_entry_still_yields_the_translation() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7; 32];
        let container = b"synthetic shader";
        assert_eq!(cached(&cache, &build, container, |_| Ok(shader())), Ok(shader()));
        let entries = || walk(dir.path()).into_iter().filter(|p| p.parent() != Some(dir.path())).collect::<Vec<_>>();
        let path = entries().pop().expect("published cache entry");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let runs = AtomicU64::new(0);
        assert_eq!(cached(&cache, &build, container, |_| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        }), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert!(path.is_dir());
        assert!(entries().is_empty());
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn encoded_size_matches_large_and_empty_records() {
        let mut large = shader();
        large.dxil = vec![0x5a; 1 << 20];
        large.user_data = (0..513).map(|_| shader().user_data.remove(0)).collect();
        large.samplers = vec![[1, 2, 3, 4]; 257];
        large.root_indexed_views = (0..513).map(|_| shader().root_indexed_views.remove(0)).collect();
        let encoded = encode(&large);
        assert_eq!(encoded.len(), encoded_len(&large));
        assert_eq!(decode(&encoded), Some(large));

        let mut empty = shader();
        empty.dxil.clear();
        empty.user_data.clear();
        empty.samplers.clear();
        empty.static_samplers.clear();
        empty.root_cbvs.clear();
        empty.root_srvs.clear();
        empty.root_uavs.clear();
        empty.root_indexed_views.clear();
        assert_eq!(encoded_len(&empty), 40);
        assert_eq!(decode(&encode(&empty)), Some(empty));
    }

    #[test]
    fn impossible_record_counts_and_all_truncated_prefixes_are_rejected() {
        let s = shader();
        let bytes = encode(&s);
        let user = 12 + s.dxil.len();
        let samplers = user + 4 + 16 * s.user_data.len();
        let static_samplers = samplers + 4 + 16 * s.samplers.len();
        let indexed = static_samplers + 4 + 40 * s.static_samplers.len()
            + 12 + s.root_cbvs.len() + s.root_srvs.len() + s.root_uavs.len();
        for offset in [user, samplers, static_samplers, indexed] {
            let mut corrupt = bytes.clone();
            corrupt[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(decode(&corrupt), None, "count at {offset}");
        }
        for end in 0..bytes.len() {
            assert_eq!(decode(&bytes[..end]), None, "truncation at {end}");
        }
        assert_eq!(decode(&bytes), Some(s));
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader());
        assert_eq!(decode(&bytes), Some(shader()));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
    }

    #[test]
    fn bvh_no_hit_changes_the_shader_cache_key() {
        const CHILD: &str = "LEILA_CACHE_BVH_NO_HIT_KEY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            println!("\nbvh-cache-key={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let key = |no_hit: Option<&str>, builder: Option<&str>| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "bvh_no_hit_changes_the_shader_cache_key",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env_remove("LEILA_BVH_NO_HIT")
            .env_remove("LEILA_BVH_BUILDER");
            if let Some(v) = no_hit {
                cmd.env("LEILA_BVH_NO_HIT", v);
            }
            if let Some(v) = builder {
                cmd.env("LEILA_BVH_BUILDER", v);
            }
            let output = cmd.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .find_map(|line| line.split_once("bvh-cache-key=").map(|(_, k)| k.to_owned()))
                .expect("child printed its cache key")
        };
        let default_key = key(None, None);
        let disabled = key(Some("0"), None);
        let builder_on = key(None, Some("1"));
        let builder_overrides_no_hit = key(Some("1"), Some("1"));
        let opt_in_on = key(Some("1"), None);
        let opt_in_builder_off = key(Some("1"), Some("0"));
        assert_eq!(default_key, disabled, "default is off and matches LEILA_BVH_NO_HIT=0");
        assert_eq!(default_key, builder_on, "default shares key with LEILA_BVH_BUILDER=1");
        assert_eq!(
            default_key, builder_overrides_no_hit,
            "LEILA_BVH_BUILDER=1 disables LEILA_BVH_NO_HIT=1"
        );
        assert_eq!(opt_in_on, opt_in_builder_off, "opt-in no-hit shares one key");
        assert_ne!(default_key, opt_in_on, "LEILA_BVH_NO_HIT=1 must use a distinct key");
    }

    #[test]
    fn every_switch_of_the_translator_is_in_the_key() {
        const ELSEWHERE: &[&str] = &[
            "LEILA_SHADER_LOOP_LIMIT",
            "LEILA_GROUP_SYNC",
            "LEILA_EARLY_DEPTH",
            "LEILA_SHADER_OPT",
            "LEILA_BVH_NO_HIT",
            "LEILA_BVH_BUILDER",
            "LEILA_RDNA_FLOAT",
            "LEILA_PORT_CBV",
            "LEILA_PARTICLE_KNEE",
            "LEILA_HW_RT",
            "LEILA_HW_RT_LIFT",
        ];
        const NOT_TRANSLATION: &[&str] = &[
            "LEILA_WAVE_WHY",
            "LEILA_HW_RT_WHY",
            "LEILA_KNOWN_SHADERS",
            "LEILA_FOLD_DUMP",
            "LEILA_DESC_WHY",
            "LEILA_EMIT_DUMP",
            "LEILA_SHADER_CENSUS",
            "LEILA_ADAPTER",
            "LEILA_WARP",
            "LEILA_D3D12_DEBUG",
            "LEILA_DXIL",
            "LEILA_PC_DXC",
            "LEILA_CONSOLE_DXC",
            "LEILA_DIFF_ONLY",
            "LEILA_PROBE",
            "LEILA_REF_VS",
            "LEILA_REF_PS",
            "LEILA_SHADER_SOURCE_HASH",
            "LEILA_SHADER_SWITCHES",
            "LEILA_REQUIRE_HW_GPU",
            "LEILA_EXACT64_SHADERS",
            "LEILA_HWRT_SHADER",
        ];
        let read: Vec<&str> = leila_shader::emit::SWITCHES.split(',').filter(|s| !s.is_empty()).collect();
        assert!(read.contains(&"LEILA_WAVE_WIDE"), "the translator's switches are listed: {read:?}");
        let unkeyed: Vec<&str> = read
            .iter()
            .copied()
            .filter(|s| !KEYED.contains(s) && !ELSEWHERE.contains(s) && !NOT_TRANSLATION.contains(s))
            .collect();
        assert!(unkeyed.is_empty(), "switches the translator reads that the shader cache's key leaves out: {unkeyed:?}");
        for name in KEYED.iter().chain(ELSEWHERE).chain(NOT_TRANSLATION) {
            assert!(read.contains(name), "{name} is not read by the translator any more");
        }
    }

    fn key_with(test: &str, clear: &[&str], vars: &[(&str, &str)]) -> String {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([test, "--nocapture", "--test-threads=1"]).env(KEY_CHILD, "1");
        for name in clear {
            cmd.env_remove(name);
        }
        for (name, value) in vars {
            cmd.env(name, value);
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.split_once("cache-key-of-child=").map(|(_, k)| k.to_owned()))
            .expect("child printed its cache key")
    }

    const KEY_CHILD: &str = "LEILA_CACHE_KEY_CHILD";

    #[test]
    fn view_start_remainder_changes_the_shader_cache_key() {
        const ME: &str = "view_start_remainder_changes_the_shader_cache_key";
        const SWITCH: &str = "LEILA_VIEW_START_REMAINDER";
        if std::env::var_os(KEY_CHILD).is_some() {
            println!("\ncache-key-of-child={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let default = key_with(ME, &[SWITCH], &[]);
        let disabled = key_with(ME, &[SWITCH], &[(SWITCH, "0")]);
        assert_ne!(default, disabled);
    }

    #[test]
    fn the_builder_beside_bvh_miss_changes_the_shader_cache_key() {
        const ME: &str = "the_builder_beside_bvh_miss_changes_the_shader_cache_key";
        if std::env::var_os(KEY_CHILD).is_some() {
            println!("\ncache-key-of-child={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let clear = ["LEILA_BVH_MISS", "LEILA_BVH_BUILDER", "LEILA_BVH_NO_HIT"];
        let miss = key_with(ME, &clear, &[("LEILA_BVH_MISS", "1")]);
        let miss_and_builder = key_with(ME, &clear, &[("LEILA_BVH_MISS", "1"), ("LEILA_BVH_BUILDER", "1")]);
        let miss_builder_off = key_with(ME, &clear, &[("LEILA_BVH_MISS", "1"), ("LEILA_BVH_BUILDER", "0")]);
        let neither = key_with(ME, &clear, &[]);
        let builder_alone = key_with(ME, &clear, &[("LEILA_BVH_BUILDER", "1")]);
        assert_ne!(miss, miss_and_builder, "rays that miss every node and rays that walk are two translations");
        assert_eq!(miss, miss_builder_off, "a builder that is off changes nothing");
        assert_ne!(miss, neither);
        assert_eq!(neither, builder_alone, "without the switch the builder changes no translation");
    }
}
