#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    pub(crate) hash: String,
    container: Vec<u8>,
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    #[cfg(windows)]
    pub(crate) mirror: Option<crate::mirror::Part>,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    #[cfg(windows)]
    masked: bool,
    #[cfg(windows)]
    masked_twin: OnceLock<Arc<Shader>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            #[cfg(windows)]
            crate::cardmeter::name_shader(&full.to_hex()[..16], bytes);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                mirror: (stage == "pixel").then(|| crate::mirror::part(bytes)).flatten(),
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                masked: false,
                #[cfg(windows)]
                masked_twin: OnceLock::new(),
            })
        })
        .clone()
}

#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: leila_shader::emit::HostShader,
    mesh_requires_link: bool,
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<leila_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) writes: bool,
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

#[cfg(windows)]
impl Shader {
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let began = std::time::Instant::now();
                let done = translate(&self.container, self.masked);
                let ms = began.elapsed().as_millis() as u64;
                if let Some(dir) = std::env::var_os("LEILA_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                if let Ok(t) = &done
                    && t.host.root_uavs.contains(&leila_shader::emit::SLOT_PAIR_MISSES)
                {
                    crate::pairmiss::name(&self.container, &self.hash);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        ms,
                        "shader translated"
                    ),
                    Err(e) => {
                        refused::untranslated(&self.hash);
                        tracing::warn!(
                            stage = self.stage,
                            hash = %self.hash,
                            error = %e,
                            ms,
                            "shader does not translate; its pipelines' draws are dropped"
                        )
                    }
                }
                done.ok()
            })
            .as_ref()
    }
}

#[cfg(windows)]
impl Shader {
    pub(crate) fn masked(&self) -> Arc<Shader> {
        self.masked_twin
            .get_or_init(|| {
                Arc::new(Shader {
                    stage: self.stage,
                    hash: format!("{}-mask", self.hash),
                    container: self.container.clone(),
                    ambient: None,
                    mirror: self.mirror,
                    translated: OnceLock::new(),
                    masked: true,
                    masked_twin: OnceLock::new(),
                })
            })
            .clone()
    }

    pub(crate) fn programs(&self) -> Option<Vec<leila_shader::NativeProgram>> {
        use leila_shader::{Container, FourCC};
        let c = Container::parse(&self.container).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        leila_shader::native_programs(part.data).ok()
    }
}

#[cfg(windows)]
fn translate(container: &[u8], masked: bool) -> Result<Translated, String> {
    use leila_shader::{Container, FourCC, HwStage};
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => leila_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = if masked {
        crate::shader_cache::host_shader_masked(container)?
    } else {
        crate::shader_cache::host_shader(container)?
    };
    let (stores, stores_by_address) = store_kinds(&programs);
    let threads = programs.iter().find_map(|p| match &p.io {
        leila_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let writes = stores || programs.iter().any(writes);
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views);
    crate::hwrt::note_program(container, &host.ray_queries);
    let mesh_requires_link = host.stage == HwStage::Ms
        && leila_shader::emit::mesh_link_enabled()
        && leila_shader::emit::mesh_requires_link(&host.dxil).map_err(|e| e.to_string())?;
    Ok(Translated {
        mesh_requires_link,
        host,
        threads,
        used,
        tables,
        stores,
        stores_by_address,
        writes,
        picks: Default::default(),
    })
}

#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    whole: bool,
    off: usize,
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use leila_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| leila_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(leila_shader::spill::is_spilled))
}

#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("LEILA_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

#[cfg(windows)]
pub(crate) fn builder_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| std::env::var_os("LEILA_BVH_BUILDER").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
pub(crate) fn rays_found() -> bool {
    builder_runs() || crate::hwrt::active()
}

#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    if !builder_allowed() {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

#[cfg(windows)]
fn store_kinds(programs: &[leila_shader::NativeProgram]) -> (bool, bool) {
    if programs.is_empty() {
        return (true, true);
    }
    let mut out = (false, false);
    for program in programs {
        let (stores, stores_by_address) = classify_stores(program);
        out = (out.0 || stores, out.1 || stores_by_address);
        if out.0 && out.1 {
            break;
        }
    }
    out
}

#[cfg(windows)]
fn classify_stores(program: &leila_shader::NativeProgram) -> (bool, bool) {
    use leila_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true);
    };
    let mut out = (false, false);
    for instruction in code {
        let name = instruction.name();
        match instruction.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => {
                if name.is_none_or(|n| {
                    (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                }) {
                    out.0 = true;
                    if matches!(instruction.encoding, Encoding::Flat | Encoding::Global) {
                        out.1 = true;
                    }
                }
            }
            Encoding::Sop1 => {
                if name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")) {
                    out.0 = true;
                }
            }
            _ => {}
        }
        if out.0 && out.1 {
            break;
        }
    }
    out
}

#[cfg(windows)]
fn writes(program: &leila_shader::NativeProgram) -> bool {
    use leila_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        i.encoding == Encoding::Mimg && i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    shaders: Vec<Arc<Shader>>,
    bound: std::sync::atomic::AtomicBool,
    #[cfg(windows)]
    host: Arc<make::Pending>,
    #[cfg(windows)]
    masked: OnceLock<Option<Arc<make::Pending>>>,
    #[cfg(windows)]
    builder: bool,
    #[cfg(windows)]
    trace_creation: u64,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    unsafe { &*this.cast::<Pipeline>() }
}

pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
    #[cfg(windows)]
    crate::host::trail(|| {
        let shaders: Vec<String> = p.shaders.iter().map(|s| format!("{} {}", s.stage, s.hash)).collect();
        format!("first bind, frame {frame}: [{}]", shaders.join(", "))
    });
    #[cfg(windows)]
    loose_trace::first_bind(this, p.trace_creation, &p.shaders);
}

#[cfg(windows)]
pub(crate) fn is_left_out(this: This) -> bool {
    !this.is_null() && make::is_left_out(&pipeline(this).host)
}

pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

#[cfg(windows)]
pub(crate) fn host_pipeline_masked<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    let masked = p
        .masked
        .get_or_init(|| {
            let ps = p.shaders.iter().position(|s| s.stage == "pixel")?;
            let mut shaders = p.shaders.clone();
            shaders[ps] = shaders[ps].masked();
            let graphics = p.host.graphics.as_deref().map(|g| Box::new(g.clone()));
            Some(Arc::new(make::Pending::new(shaders, graphics)))
        })
        .as_ref()?;
    make::made_or_start(masked)
}

#[cfg(windows)]
pub(crate) fn shaders_any(this: This, f: impl Fn(&Shader) -> bool) -> bool {
    !this.is_null() && pipeline(this).shaders.iter().any(|s| f(s))
}

#[cfg(windows)]
pub(crate) fn presented() {
    make::presented();
}

#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

#[cfg(windows)]
pub(crate) fn made_so_far() -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    library::MADE.load(Relaxed) + library::LOADED.load(Relaxed)
}

#[cfg(windows)]
pub(crate) fn driver_busy() -> bool {
    making() > 0 || library::calls_running()
}

#[cfg(windows)]
pub(crate) fn library_counts() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [&library::MADE, &library::MAKE_US, &library::LOADED, &library::LOAD_US]
        .map(|c| c.load(Relaxed))
}

#[cfg(windows)]
pub(crate) fn take_left_out() -> u64 {
    make::take_left_out()
}

#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

#[cfg(all(windows, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "LEILA_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("LEILA_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    p.shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    #[cfg(windows)] trace: Option<loose_trace::Created>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(windows)]
    let host = make::adopt(make::Pending::new(shaders.clone(), graphics));
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    if builder {
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        masked: OnceLock::new(),
        #[cfg(windows)]
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        #[cfg(windows)]
        trace_creation: trace.as_ref().map_or(0, loose_trace::Created::seq),
    });
    #[cfg(windows)]
    let pointer = std::ptr::from_ref(&*pipeline) as usize;
    let result = object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out);
    #[cfg(windows)]
    if let Some(trace) = trace {
        trace.record(if result == crate::object::S_OK { pointer } else { 0 }, result);
    }
    result
}

pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders: Vec<_> = stages.filter_map(|(s, c)| copy(s, c)).collect();
    #[cfg(windows)]
    let trace = loose_trace::begin(loose_trace::Operation::Graphics)
        .map(|event| loose_trace::Created::new(event, desc.root as usize, &shaders));
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        #[cfg(windows)]
        trace,
        iid,
        out,
    )
}

pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    compute(desc, iid, out, false)
}

fn compute(desc: *const ComputeHead, iid: *const Iid, out: *mut This, _extended: bool) -> HRESULT {
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let shaders: Vec<_> = copy("compute", &desc.stage).into_iter().collect();
    #[cfg(windows)]
    let trace = if _extended {
        loose_trace::begin(loose_trace::Operation::ComputeX)
            .map(|event| loose_trace::Created::new(event, desc.root as usize, &shaders))
    } else {
        None
    };
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        #[cfg(windows)]
        trace,
        iid,
        out,
    )
}

pub(crate) extern "system" fn create_compute_x(
    _: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    compute(desc, iid, out, true)
}

#[allow(dead_code)]
fn fspx_container(entries: &[(u32, &[u8])]) -> Vec<u8> {
    let mut fspx = b"FSPX".to_vec();
    fspx.extend(1u32.to_le_bytes());
    fspx.extend((entries.len() as u32).to_le_bytes());
    fspx.extend(0u32.to_le_bytes());
    let mut at = 0x10 + 16 * entries.len();
    for (kind, data) in entries {
        for word in [*kind, at as u32, data.len() as u32, 0] {
            fspx.extend(word.to_le_bytes());
        }
        at += data.len();
    }
    for (_, data) in entries {
        fspx.extend_from_slice(data);
    }
    let size = fspx.len() as u32;
    fspx[12..16].copy_from_slice(&size.to_le_bytes());
    let total = 0x20 + 4 + 8 + fspx.len();
    let mut out = b"DXBC".to_vec();
    out.extend([0u8; 16]);
    out.extend(1u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((total as u32).to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out.extend(0x24u32.to_le_bytes());
    out.extend(b"ACCC");
    out.extend(size.to_le_bytes());
    out.extend(fspx);
    out
}

#[repr(C)]
pub(crate) struct DeserializedStage {
    code: *const u8,
    code_size: usize,
    metadata: *const u8,
    metadata_size: usize,
}

#[repr(C)]
pub(crate) struct DeserializeCompute {
    root: This,
    packet: *const u8,
    packet_size: usize,
    metadata: *const u8,
    metadata_size: usize,
    cs: DeserializedStage,
}

const FSPX_KINDS: [u32; 4] = [0, 1, 6, 7];

pub(crate) fn fspx_container_parts(parts: [&[u8]; 4]) -> Vec<u8> {
    const HEADER: usize = 16;
    let align = |n: usize| n.next_multiple_of(16);
    let mut blob = vec![0u8; align(HEADER + 16 * parts.len())];
    let mut entries = Vec::with_capacity(parts.len());
    for (kind, part) in FSPX_KINDS.into_iter().zip(parts) {
        entries.push((kind, blob.len(), part.len()));
        blob.extend_from_slice(part);
        blob.resize(align(blob.len()), 0);
    }
    let total = blob.len();
    blob[0..4].copy_from_slice(b"FSPX");
    blob[4..8].copy_from_slice(&1u32.to_le_bytes());
    blob[8..12].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    blob[12..16].copy_from_slice(&(total as u32).to_le_bytes());
    for (i, (kind, offset, size)) in entries.into_iter().enumerate() {
        let at = HEADER + 16 * i;
        blob[at..at + 4].copy_from_slice(&kind.to_le_bytes());
        blob[at + 4..at + 8].copy_from_slice(&(offset as u32).to_le_bytes());
        blob[at + 8..at + 12].copy_from_slice(&(size as u32).to_le_bytes());
    }
    const PART: usize = 0x24;
    let size = PART + 8 + blob.len();
    let mut container = Vec::with_capacity(size);
    container.extend_from_slice(b"DXBC");
    container.extend_from_slice(&blake3::hash(&blob).as_bytes()[..16]);
    container.extend_from_slice(&1u16.to_le_bytes());
    container.extend_from_slice(&0u16.to_le_bytes());
    container.extend_from_slice(&(size as u32).to_le_bytes());
    container.extend_from_slice(&1u32.to_le_bytes());
    container.extend_from_slice(&(PART as u32).to_le_bytes());
    container.extend_from_slice(b"ACCC");
    container.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    container.extend_from_slice(&blob);
    container
}

fn deserialize_compute_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_DESERIALIZE_COMPUTE").is_some_and(|v| v == "1"))
}

pub(crate) extern "system" fn deserialize_compute(
    this: This,
    desc: *const DeserializeCompute,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if !out.is_null() {
        unsafe { *out = std::ptr::null() };
    }
    if !deserialize_compute_on() {
        return crate::device::unknown_pipeline::<0x218>(this, desc.cast(), iid, out);
    }
    load_compute(desc, iid, out)
}

fn load_compute(desc: *const DeserializeCompute, iid: *const Iid, out: *mut This) -> HRESULT {
    if !out.is_null() {
        unsafe { *out = std::ptr::null() };
    }
    let Some(d) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let part = |at: *const u8, size: usize| -> Option<&[u8]> {
        (!at.is_null() && size > 0).then(|| unsafe { std::slice::from_raw_parts(at, size) })
    };
    let parts = [
        part(d.packet, d.packet_size),
        part(d.metadata, d.metadata_size),
        part(d.cs.code, d.cs.code_size),
        part(d.cs.metadata, d.cs.metadata_size),
    ];
    let [
        Some(packet),
        Some(metadata),
        Some(code),
        Some(code_metadata),
    ] = parts
    else {
        tracing::warn!("DeserializeComputePipelineStateX: a part is missing");
        return E_INVALIDARG;
    };
    let container = fspx_container_parts([packet, metadata, code, code_metadata]);
    if let Err(e) = leila_shader::native::fspx_program(&container[0x2c..]) {
        tracing::warn!(%e, "DeserializeComputePipelineStateX: the program does not read");
        return E_INVALIDARG;
    }
    hand_out(
        vec![shader("compute", &container)],
        #[cfg(windows)]
        None,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    #[cfg(windows)]
    let mut has_depth_stencil = false;
    #[cfg(windows)]
    let event = loose_trace::begin(loose_trace::Operation::Stream);
    #[cfg(windows)]
    let mut root = 0;
    let mut at = 0;
    while desc.size.saturating_sub(at) >= 8 {
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if at.checked_add(size).is_none_or(|end| end > desc.size) {
            tracing::warn!(
                kind,
                at,
                size,
                stream = desc.size,
                "truncated pipeline subobject; the rest is ignored"
            );
            break;
        }
        if let Some(stage) = stage {
            let code = unsafe { desc.stream.add(at + 8).cast::<Bytecode>().read_unaligned() };
            shaders.extend(copy(stage, &code));
        }
        #[cfg(windows)]
        if kind == 0 && event.is_some() && size <= desc.size - at {
            root = loose_trace::stream_root(desc.stream, at + 8);
        }
        #[cfg(windows)]
        {
            unsafe {
                graphics.read(kind, desc.stream.add(at))
            };
            has_depth_stencil |= matches!(kind, 11 | 21);
        }
        at += size;
    }
    #[cfg(windows)]
    graphics.apply_stream_defaults(has_depth_stencil);
    #[cfg(windows)]
    let trace = event.map(|event| loose_trace::Created::new(event, root, &shaders));
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        #[cfg(windows)]
        trace,
        iid,
        out,
    )
}

#[cfg(all(test, windows))]
pub(super) fn read_stream_graphics(stream: &[u8]) -> host::GraphicsState {
    let desc = StreamDesc {
        size: stream.len(),
        stream: stream.as_ptr(),
    };
    let mut out = std::ptr::null();
    assert_eq!(create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut out), object::S_OK);
    let g = unsafe { &*out.cast::<Pipeline>() }
        .host
        .graphics
        .as_deref()
        .expect("stream pipeline has graphics state")
        .clone();
    assert_eq!(release(out), 0);
    g
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

extern "system" fn information_x(
    _: This,
    kind: u32,
    _options: u64,
    out: *mut *mut std::ffi::c_void,
) -> HRESULT {
    use std::sync::atomic::{AtomicU32, Ordering};
    static ASKED: AtomicU32 = AtomicU32::new(0);
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    if kind < 32 && ASKED.fetch_or(1 << kind, Ordering::Relaxed) & (1 << kind) == 0 {
        tracing::info!(
            kind,
            "GetInformationX: the console shader's information is not known here"
        );
    }
    object::E_NOTIMPL
}

static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const ();
    f[11] = information_x as *const ();
    Table(f)
};
const _: () = assert!(object::slots(&FUNCTIONS) >= object::console_slots::PIPELINE);

#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod library;
#[cfg(windows)]
pub(crate) mod loose_trace;
#[cfg(windows)]
mod make;
#[cfg(windows)]
mod guard;
#[cfg(windows)]
pub(crate) mod samplers;
#[cfg(windows)]
pub(crate) mod refused;

#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
}

#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    library::use_pipeline_cache(std::path::absolute(&dir).unwrap_or(dir));
}

#[cfg(windows)]
pub(crate) fn cache_root() -> Option<std::path::PathBuf> {
    let dir = library::folder()?;
    dir.parent().filter(|root| root.is_absolute()).map(std::path::Path::to_path_buf)
}

#[cfg(windows)]
pub fn save_pipeline_cache() {
    refused::summary(true);
    library::finish();
}

#[cfg(test)]
mod tests {
    #[test]
    fn information_is_refused_with_a_null_blob() {
        type Info =
            extern "system" fn(super::This, u32, u64, *mut *mut std::ffi::c_void) -> super::HRESULT;
        let info: Info = unsafe { std::mem::transmute(super::FUNCTIONS.0[0x58 / 8]) };
        for kind in [0, 1] {
            let mut blob = std::ptr::dangling_mut::<std::ffi::c_void>();
            assert_eq!(
                info(std::ptr::null(), kind, 0, &mut blob),
                crate::object::E_NOTIMPL
            );
            assert!(blob.is_null());
        }
        assert_eq!(
            info(std::ptr::null(), 0, 0, std::ptr::null_mut()),
            crate::object::E_NOTIMPL
        );
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    #[cfg(windows)]
    fn program(words: &[u32]) -> leila_shader::NativeProgram {
        leila_shader::NativeProgram {
            stage: leila_shader::HwStage::Cs,
            wave64: false,
            vgprs: 0,
            layout: Vec::new(),
            used: Vec::new(),
            io: leila_shader::native::StageIo::None,
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn store_classification_keeps_both_kinds() {
        const ENDPGM: u32 = 0xBF81_0000;
        let classification = |words: &[u32]| classify_stores(&program(words));
        assert_eq!(classification(&[ENDPGM]), (false, false));
        assert_eq!(
            classification(&[0xE070_0000, 0, ENDPGM]),
            (true, false),
            "buffer_store_dword"
        );
        assert_eq!(
            classification(&[0xDC70_0000, 0, ENDPGM]),
            (true, true),
            "flat_store_dword"
        );
        assert_eq!(
            classification(&[0xDC70_8000, 0, ENDPGM]),
            (true, true),
            "global_store_dword"
        );
        assert_eq!(
            classification(&[0xDC70_4000, 0, ENDPGM]),
            (false, false),
            "scratch_store_dword"
        );

        assert_eq!(store_kinds(&[]), (true, true));
        assert_eq!(
            store_kinds(&[
                program(&[0xE070_0000, 0, ENDPGM]),
                program(&[ENDPGM]),
                program(&[0xDC70_0000, 0, ENDPGM]),
            ]),
            (true, true)
        );
        let mut undecodable = program(&[ENDPGM]);
        undecodable.code.push(0);
        assert_eq!(store_kinds(&[undecodable]), (true, true));
    }

    fn dumped_parts(file: &[u8]) -> Vec<&[u8]> {
        let (mut parts, mut at) = (Vec::new(), 128);
        while at + 16 <= file.len() {
            let size = u64::from_le_bytes(file[at + 8..at + 16].try_into().unwrap()) as usize;
            parts.push(&file[at + 16..at + 16 + size]);
            at += 16 + size;
        }
        parts
    }

    #[test]
    fn loose_parts_make_a_container_that_reads_back() {
        let code = 0xBF81_0000u32.to_le_bytes();
        let mut packet = vec![0u8; 0x1c];
        for axis in 0..3 {
            packet[0x0c + 2 * axis] = 1;
        }
        let hash = [0u8; 0x14];
        let mut meta = vec![0u8; 0x18 + 32];
        meta[0..4].copy_from_slice(&0x403u32.to_le_bytes());
        let size = meta.len() as u32 - 0x14;
        meta[4..8].copy_from_slice(&size.to_le_bytes());
        meta[8..12].copy_from_slice(&1u32.to_le_bytes());
        meta[20] = 0x40;
        meta[0x18] = 0x43;
        let container = fspx_container(&[(0, &packet), (1, &hash), (6, &code), (7, &meta)]);
        let c = leila_shader::Container::parse(&container).expect("a container");
        let part = c.part(leila_shader::FourCC::ACCC).expect("the ACCC part");
        let programs = leila_shader::native_programs(part.data).expect("reads as native programs");
        let [program] = programs.as_slice() else { panic!("{} programs", programs.len()) };
        assert_eq!(program.stage, leila_shader::HwStage::Cs);
        assert_eq!(program.code, code);
        let again = fspx_container(&[(0, &packet), (1, &hash), (6, &code), (7, &meta)]);
        assert_eq!(container, again);
        let other = fspx_container(&[(0, &packet), (1, &hash), (6, &[0u8; 4]), (7, &meta)]);
        assert_ne!(container, other);
    }

    #[test]
    #[ignore = "needs LEILA_TEST_PSO_DIR"]
    fn loose_compute_dumps_translate() {
        let Some(dir) = std::env::var_os("LEILA_TEST_PSO_DIR") else { return };
        leila_shader::emit::set_host_max_wave(32);
        let (mut seen, mut read, mut translated) = (0, 0, 0);
        let mut errors = std::collections::BTreeMap::<String, u32>::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if !entry.file_name().to_string_lossy().starts_with("0x218-") {
                continue;
            }
            let file = std::fs::read(entry.path()).unwrap();
            let parts = dumped_parts(&file);
            let [packet, hash, code, meta, ..] = parts.as_slice() else { continue };
            seen += 1;
            let container = fspx_container(&[(0, packet), (1, hash), (6, code), (7, meta)]);
            let c = leila_shader::Container::parse(&container).unwrap();
            let part = c.part(leila_shader::FourCC::ACCC).unwrap();
            match leila_shader::native_programs(part.data) {
                Ok(programs) if programs.len() == 1 => read += 1,
                other => {
                    *errors.entry(format!("read: {:?}", other.err())).or_default() += 1;
                    continue;
                }
            }
            match leila_shader::emit::translate(&container) {
                Ok(_) => translated += 1,
                Err(e) => *errors.entry(format!("translate: {e}")).or_default() += 1,
            }
        }
        eprintln!("{seen} dumps, {read} read, {translated} translated");
        for (what, n) in &errors {
            eprintln!("  {n:4} {what}");
        }
        assert!(seen > 0 && read == seen, "{seen} dumps, {read} read");
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    fn compute_parts() -> [Vec<u8>; 4] {
        let mut packet = vec![0u8; 0x1c];
        for (i, n) in [8u16, 4, 2].into_iter().enumerate() {
            packet[0x0c + 2 * i..0x0e + 2 * i].copy_from_slice(&n.to_le_bytes());
        }
        packet[0x12..0x14].copy_from_slice(&(1u16 << 4).to_le_bytes());
        packet[0x14..0x18].copy_from_slice(&3u32.to_le_bytes());
        packet[0x18..0x1c].copy_from_slice(&0x90u32.to_le_bytes());
        let metadata = vec![7u8; 20];
        let code = [0xbf81_0000u32, 0xbf81_0000]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<u8>>();
        let mut code_metadata = vec![0u8; 0x18 + 32];
        code_metadata[0..4].copy_from_slice(&0x403u32.to_le_bytes());
        code_metadata[4..8].copy_from_slice(&((0x18 + 32 - 0x14) as u32).to_le_bytes());
        code_metadata[8..12].copy_from_slice(&2u32.to_le_bytes());
        code_metadata[0x18] = 0x43;
        [packet, metadata, code, code_metadata]
    }

    #[test]
    fn serialized_compute_parts_read_as_a_shader_container() {
        let parts = compute_parts();
        let container = fspx_container_parts([&parts[0], &parts[1], &parts[2], &parts[3]]);
        let c = leila_shader::Container::parse(&container).unwrap();
        assert_eq!(c.parts.len(), 1);
        let accc = c.part(leila_shader::FourCC::ACCC).unwrap();
        let programs = leila_shader::native_programs(accc.data).unwrap();
        assert_eq!(programs.len(), 1);
        let p = &programs[0];
        assert!(!p.wave64);
        assert_eq!(p.vgprs, 32);
        assert_eq!(p.code, parts[2]);
        match &p.io {
            leila_shader::native::StageIo::Cs(cs) => {
                assert_eq!(cs.threads, [8, 4, 2]);
                assert_eq!(cs.rsrc2, 0x90);
            }
            other => panic!("not a compute program: {other:?}"),
        }
    }

    #[test]
    fn serialized_compute_pipelines_load() {
        let parts = compute_parts();
        let stage = |code: &[u8], meta: &[u8]| DeserializedStage {
            code: code.as_ptr(),
            code_size: code.len(),
            metadata: meta.as_ptr(),
            metadata_size: meta.len(),
        };
        let desc = |cs| DeserializeCompute {
            root: std::ptr::null(),
            packet: parts[0].as_ptr(),
            packet_size: parts[0].len(),
            metadata: parts[1].as_ptr(),
            metadata_size: parts[1].len(),
            cs,
        };
        let mut p = std::ptr::dangling();
        let whole = desc(stage(&parts[2], &parts[3]));
        assert_eq!(
            load_compute(&whole, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        let expected = fspx_container_parts([&parts[0], &parts[1], &parts[2], &parts[3]]);
        assert_eq!(shaders(p), [("compute", expected)]);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);

        let mut q = std::ptr::dangling();
        let no_code = desc(stage(&[], &parts[3]));
        assert_eq!(
            load_compute(&no_code, &PIPELINE_IIDS[0], &mut q),
            E_INVALIDARG
        );
        assert!(q.is_null());
        let short = desc(stage(&parts[2][..4], &parts[3]));
        let mut r = std::ptr::dangling();
        assert_eq!(
            load_compute(&short, &PIPELINE_IIDS[0], &mut r),
            E_INVALIDARG
        );
        assert!(r.is_null());
    }

    #[test]
    #[ignore = "needs the title's FidelityFX upscaler: set LEILA_FFX_DLL"]
    fn the_upscalers_serialized_pipelines_read_back() {
        let path = std::env::var_os("LEILA_FFX_DLL").expect("LEILA_FFX_DLL");
        let image = std::fs::read(path).unwrap();
        let le32 =
            |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        let mut checked = 0;
        let mut at = 0;
        while let Some(found) = image[at..].windows(4).position(|w| w == b"FSPX") {
            let start = at + found;
            at = start + 4;
            let Some(blob) = image.get(start..start + le32(&image, start + 12)) else {
                continue;
            };
            let part = |kind: usize| {
                (0..le32(blob, 8))
                    .map(|i| 16 + 16 * i)
                    .find(|&e| le32(blob, e) == kind)
                    .map(|e| {
                        let (offset, size) = (le32(blob, e + 4), le32(blob, e + 8));
                        &blob[offset..offset + size]
                    })
            };
            let (Some(packet), Some(metadata), Some(code), Some(meta)) =
                (part(0), part(1), part(6), part(7))
            else {
                continue;
            };
            let original = leila_shader::native::fspx_program(blob).unwrap();
            let container = fspx_container_parts([packet, metadata, code, meta]);
            let back = leila_shader::native::fspx_program(&container[0x2c..]).unwrap();
            assert_eq!(
                format!("{back:?}"),
                format!("{original:?}"),
                "blob at {start:#x}"
            );
            checked += 1;
        }
        assert!(checked > 0, "no FSPX blob found");
        println!("{checked} serialized pipelines read back");
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;
    use crate::object::{S_OK, slot};

    struct PipelineGuard(This);
    impl PipelineGuard {
        fn release_now(&mut self) -> u32 {
            let ptr = std::mem::replace(&mut self.0, std::ptr::null());
            if ptr.is_null() {
                0
            } else {
                slot::<extern "system" fn(This) -> u32>(ptr, 0x10)(ptr)
            }
        }
    }
    impl Drop for PipelineGuard {
        fn drop(&mut self) {
            let _ = self.release_now();
        }
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn unaligned_stream_yields_its_shaders() {
        let vs = [1u8, 2, 3, 4];
        let mut backing = [0u64; 5];
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(backing.as_mut_ptr().cast::<u8>(), size_of_val(&backing))
        };
        let stream = &mut bytes[1..25];
        assert_ne!(stream.as_ptr() as usize % 8, 0);
        stream[0..4].copy_from_slice(&1u32.to_le_bytes());
        stream[8..16].copy_from_slice(&(vs.as_ptr() as usize).to_le_bytes());
        stream[16..24].copy_from_slice(&vs.len().to_le_bytes());

        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut raw = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut raw),
            S_OK
        );
        let mut p = PipelineGuard(raw);
        assert_eq!(shaders(p.0), [("vertex", vs.to_vec())]);
        assert_eq!(p.release_now(), 0);
    }

    #[test]
    fn truncated_shader_subobject_does_not_read_past_stream() {
        let mut stream = [0u8; 16];
        stream[0..4].copy_from_slice(&1u32.to_le_bytes());
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut raw = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut raw),
            S_OK
        );
        let mut p = PipelineGuard(raw);
        assert!(shaders(p.0).is_empty());
        assert_eq!(p.release_now(), 0);
    }
}
