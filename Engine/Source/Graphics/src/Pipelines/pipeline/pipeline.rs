#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, OnceLock, RwLock};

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

#[derive(Clone)]
pub(crate) enum ShaderContainer {
    Owned(Vec<u8>),
    Shared(crate::pipeline::catalog::SharedSlice),
}

impl Default for ShaderContainer {
    fn default() -> Self {
        ShaderContainer::Owned(Vec::new())
    }
}

impl ShaderContainer {
    fn new(bytes: &[u8]) -> ShaderContainer {
        ShaderContainer::Owned(bytes.to_vec())
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            ShaderContainer::Owned(bytes) => bytes,
            ShaderContainer::Shared(slice) => slice,
        }
    }
}

impl std::ops::Deref for ShaderContainer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsRef<[u8]> for ShaderContainer {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl From<Vec<u8>> for ShaderContainer {
    fn from(bytes: Vec<u8>) -> Self {
        ShaderContainer::Owned(bytes)
    }
}

impl PartialEq<Vec<u8>> for ShaderContainer {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl std::fmt::Debug for ShaderContainer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.as_slice())
    }
}

type VariantSlot = OnceLock<Option<Box<Translated>>>;

pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    pub(crate) hash: String,
    container: ShaderContainer,
    pub(crate) shadow: bool,
    builder_spilled: OnceLock<bool>,
    translated: OnceLock<Option<Translated>>,
    lists: OnceLock<Option<Box<Translated>>>,
    quad: VariantSlot,
    unreplaced: VariantSlot,
    unreplaced_quad: VariantSlot,
    pub(crate) cull: bool,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

static SHADERS: RwLock<Option<HashMap<[u8; 32], Arc<Shader>>>> = RwLock::new(None);

static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
    ]
}

fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    shader_hashed(stage, bytes, blake3::hash(bytes))
}

fn shader_hashed(stage: &'static str, bytes: &[u8], full: blake3::Hash) -> Arc<Shader> {
    shader_container(stage, bytes, full, ShaderContainer::new(bytes))
}

pub(crate) fn shader_from_catalog(
    stage: &'static str,
    bytes: &[u8],
    full: blake3::Hash,
    catalog: &crate::pipeline::catalog::Shared,
) -> Arc<Shader> {
    let container = catalog
        .slice(bytes)
        .map(ShaderContainer::Shared)
        .unwrap_or_else(|| ShaderContainer::new(bytes));
    shader_container(stage, bytes, full, container)
}

fn shader_container(stage: &'static str, bytes: &[u8], full: blake3::Hash, container: ShaderContainer) -> Arc<Shader> {
    let key = *full.as_bytes();
    if let Some(found) = SHADERS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|shaders| shaders.get(&key))
    {
        return found.clone();
    }
    let made = Arc::new(Shader {
        stage,
        hash: full.to_hex()[..16].to_owned(),
        container,
        shadow: make::shadow_wait() && shadow_container(bytes),
        builder_spilled: OnceLock::new(),
        translated: OnceLock::new(),
        lists: OnceLock::new(),
        quad: OnceLock::new(),
        unreplaced: OnceLock::new(),
        unreplaced_quad: OnceLock::new(),
        cull: crate::cullfirst::of_container(stage, bytes),
    });
    let mut shaders = SHADERS.write().unwrap_or_else(|e| e.into_inner());
    match shaders.get_or_insert_with(HashMap::new).entry(key) {
        std::collections::hash_map::Entry::Occupied(known) => known.get().clone(),
        std::collections::hash_map::Entry::Vacant(slot) => {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            slot.insert(made).clone()
        }
    }
}

pub(crate) struct Translated {
    pub(crate) host: leila_shader::emit::HostShader,
    pub(crate) used: Vec<leila_shader::UsedResource>,
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) stores_images: bool,
    pub(crate) threads: Option<[u32; 3]>,
    depth_first: bool,
    pub(crate) replaced: bool,
    plan: OnceLock<Arc<host::Plan>>,
}

impl Translated {
    pub(crate) fn plan(&self) -> Arc<host::Plan> {
        Arc::clone(self.plan.get_or_init(|| Arc::new(host::Plan::of(self))))
    }
}

pub(crate) fn shadow_container(container: &[u8]) -> bool {
    const END: &[u8] = b"_Wrapped";
    let mut from = 0;
    while let Some(at) = container[from..].windows(END.len()).position(|w| w == END) {
        let end = from + at + END.len();
        let start = container[..end]
            .iter()
            .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
            .map_or(0, |i| i + 1);
        let name = &container[start..end];
        let stage_prefixed = [&b"CS_"[..], &b"VS_"[..], &b"PS_"[..], &b"MS_"[..]]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        if stage_prefixed && name.windows(6).any(|w| w == b"Shadow") {
            return true;
        }
        from = end;
    }
    false
}

#[cfg(test)]
mod shadow_name_tests {
    use super::shadow_container;

    #[test]
    fn shadow_containers_are_named_by_their_title_name() {
        assert!(shadow_container(b"....CS_ShadowRenderTiledCascades_191ecaed66eea3b1_Wrapped...."));
        assert!(shadow_container(b"MS_VS_CascadeShadows_draw_0123456789abcdef_Wrapped"));
        assert!(shadow_container(b"PS_ShadowMask_0123_Wrapped"));
        assert!(shadow_container(b"CS_GenerateShadowMasks_0123_Wrapped"));
        assert!(!shadow_container(b"PS_TL_PS_PBR_MATERIAL_STANDARD_0123_Wrapped"));
        assert!(!shadow_container(b"Shadow_Wrapped"));
        assert!(!shadow_container(b"no container name here"));
    }
}

impl Shader {
    pub(crate) fn title_name(&self) -> Option<&str> {
        make::entry_name(&self.container)
    }

    pub(crate) fn is_builder_spilled(&self) -> bool {
        if self.stage != "compute" {
            return false;
        }
        *self.builder_spilled.get_or_init(|| {
            use leila_shader::{Container, FourCC};
            let Ok(c) = Container::parse(&self.container) else {
                return false;
            };
            c.part(FourCC::DXIL)
                .and_then(|part| leila_shader::native_programs(part.data).ok())
                .is_some_and(|programs| programs.iter().any(leila_shader::spill::is_spilled))
        })
    }

    pub(crate) fn container(&self) -> &[u8] {
        &self.container
    }

    pub(crate) fn native_programs(&self) -> Vec<leila_shader::NativeProgram> {
        use leila_shader::{Container, FourCC};
        Container::parse(&self.container)
            .ok()
            .and_then(|c| c.part(FourCC::DXIL).and_then(|part| leila_shader::native_programs(part.data).ok()))
            .unwrap_or_default()
    }

    pub(crate) fn translated(&self) -> Option<&Translated> {
        timed(
            &self.translated,
            || {
                let spill_cell = (self.stage == "compute").then_some(&self.builder_spilled);
                let zone = leila_tracy::zone!("shader translation", "{} {}", self.stage, self.hash);
                let direct = (crate::root_srv::enabled() || leila_shader::emit::promote::enabled()) && !crate::shader_replace::has_entry(&self.hash, self.stage);
                let mut done = translate(&self.container, false, direct, spill_cell);
                drop(zone);
                let mut without = false;
                if let Err(e) = &done
                    && let Some(t) = untranslated(&self.container, &self.hash, self.stage, spill_cell)
                {
                    tracing::debug!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its replacement is used without a translation"
                    );
                    done = Ok(t);
                    without = true;
                }
                if let Some(dir) = std::env::var_os("LEILA_SHADER_SAVE")
                    && std::env::var("LEILA_SHADER_SAVE_ONLY")
                        .map_or(true, |only| only.split(',').any(|h| h.trim().eq_ignore_ascii_case(&self.hash)))
                {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                match &mut done {
                    Ok(t) => {
                        let applied = crate::shader_replace::apply(&self.hash, self.stage, &mut t.host, &t.used);
                        t.replaced = applied.is_some();
                        if water_direct::apply(&self.hash, self.stage, direct, t.replaced, &mut t.host) {
                            t.replaced = true;
                        }
                        if without && applied.is_none() {
                            done = Err("it does not translate, and its replacement was refused".to_owned());
                        }
                    }
                    Err(_) => crate::shader_replace::untranslated(&self.hash, self.stage),
                }
                if let Ok(t) = &done {
                    crate::halves::translated(&self.hash, self.stage, &t.host);
                    #[cfg(feature = "diagnostics")]
                    if let [made, left] = t.host.lds_meetings
                        && made + left > 0
                    {
                        use std::sync::atomic::Ordering::Relaxed;
                        LDS_MEETINGS[0].fetch_add(1, Relaxed);
                        LDS_MEETINGS[1].fetch_add(u64::from(made), Relaxed);
                        LDS_MEETINGS[2].fetch_add(u64::from(left), Relaxed);
                        tracing::debug!(
                            hash = %self.hash,
                            made,
                            left,
                            "console waves in two host waves: LDS meetings made, and left out where no LDS write lies \
                             since they met"
                        );
                    }
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::trace!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader: translated"
                    ),
                    Err(e) if known::harmless(self.stage, &self.hash, e) => {
                        tracing::debug!(
                            stage = self.stage,
                            hash = %self.hash,
                            error = %e,
                            "shader: does not translate, its pipelines' draws are dropped (known, harmless, see #81)"
                        );
                        known::met();
                    }
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its pipelines' draws are dropped"
                    ),
                }
                if let Some(e) = leila_shader::emit::live_quads_fell_back() {
                    tracing::debug!(
                        hash = %self.hash,
                        error = %e,
                        "killed lanes: leave at the kill in this program, which does not translate with them going on \
                         with their quad"
                    );
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() && self.stage == "pixel" {
                    let kills = leila_shader::emit::live_quad_kills(&self.container);
                    if kills > 0 {
                        use std::sync::atomic::Ordering::Relaxed;
                        LIVE_QUADS[0].fetch_add(1, Relaxed);
                        LIVE_QUADS[1].fetch_add(kills as u64, Relaxed);
                        tracing::trace!(hash = %self.hash, kills, "killed lanes go on with their quad");
                    }
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() {
                    use std::sync::atomic::Ordering::Relaxed;
                    for (k, n) in leila_shader::emit::lane_reads(&self.container).into_iter().enumerate() {
                        if n > 0 {
                            LANE_READS[2 * k].fetch_add(1, Relaxed);
                            LANE_READS[2 * k + 1].fetch_add(n as u64, Relaxed);
                        }
                    }
                }
                done.ok()
            },
        )
    }

    pub(crate) fn translate_unreplaced(&self, quad: bool) -> Option<&Translated> {
        let cell = if quad { &self.unreplaced_quad } else { &self.unreplaced };
        timed_variant(cell, || {
            let zone = leila_tracy::zone!("shader translation (PSO fallback)", "{} {}", self.stage, self.hash);
            let done = translate(&self.container, quad, false, None);
            drop(zone);
            match done {
                Ok(t) => {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    Some(t)
                }
                Err(error) => {
                    tracing::warn!(stage = self.stage, hash = %self.hash, %error, "shader fallback translation: does not translate");
                    None
                }
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        stage: &'static str,
        hash: &str,
        translated: Translated,
        unreplaced: Option<Translated>,
    ) -> Arc<Self> {
        let cell = OnceLock::new();
        let _ = cell.set(Some(translated));
        let fallback = OnceLock::new();
        if let Some(unreplaced) = unreplaced {
            let _ = fallback.set(Some(Box::new(unreplaced)));
        }
        Arc::new(Shader {
            stage,
            hash: hash.to_owned(),
            container: Default::default(),
            shadow: false,
            builder_spilled: OnceLock::new(),
            translated: cell,
            lists: OnceLock::new(),
            quad: OnceLock::new(),
            unreplaced: fallback,
            unreplaced_quad: OnceLock::new(),
            cull: false,
        })
    }

    fn stage_translation(&self, quad: bool, lists: bool) -> Option<&Translated> {
        if quad {
            return self.quad_translated();
        }
        let t = self.translated()?;
        if !lists || (!leila_shader::emit::promote::used(&t.host)
            && !t.host.root_srvs.iter().any(|&s| leila_shader::emit::root_srv::index(s).is_some())) {
            return Some(t);
        }
        self.lists.get_or_init(|| {
            let original = translate(&self.container, false, false, None).ok()?;
            KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[3].fetch_add(original.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Some(Box::new(original))
        }).as_deref()
    }

    pub(crate) fn quad_translated(&self) -> Option<&Translated> {
        timed_variant(
            &self.quad,
            || {
                if self.stage != "pixel" || self.translated()?.replaced {
                    if self.stage == "pixel" {
                        tracing::warn!(
                            hash = %self.hash,
                            "quad mask variant: none for a replaced pixel program, its draws with a quad sample \
                             mask are drawn whole"
                        );
                    }
                    return None;
                }
                let zone = leila_tracy::zone!("shader translation (quad mask variant)", "{}", self.hash);
                let done = translate(&self.container, true, false, None);
                drop(zone);
                match done {
                    Ok(t) => {
                        let first = t.depth_first;
                        let stores = t.stores || t.stores_images;
                        tracing::trace!(
                            hash = %self.hash,
                            depth_tested_first_on_the_console = first,
                            stores,
                            "quad mask variant: translated"
                        );
                        #[cfg(feature = "diagnostics")]
                        crate::draw::quad_variant_translated(first, stores);
                        Some(t)
                    }
                    Err(e) => {
                        tracing::warn!(
                            hash = %self.hash,
                            error = %e,
                            "quad mask variant: does not translate, draws with a quad sample mask are drawn whole"
                        );
                        None
                    }
                }
            },
        )
    }
}

pub(crate) static TRANSLATION_NS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn timed_variant(
    slot: &VariantSlot,
    init: impl FnOnce() -> Option<Translated>,
) -> Option<&Translated> {
    timed(slot, || init().map(Box::new)).map(Box::as_ref)
}

fn timed<T>(cell: &OnceLock<Option<T>>, init: impl FnOnce() -> Option<T>) -> Option<&T> {
    if let Some(t) = cell.get() {
        return t.as_ref();
    }
    let began = std::time::Instant::now();
    let mut made_here = false;
    let t = cell.get_or_init(|| {
        made_here = true;
        init()
    });
    let ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    TRANSLATION_NS[usize::from(!made_here)].fetch_add(ns, std::sync::atomic::Ordering::Relaxed);
    t.as_ref()
}

#[cfg(test)]
#[test]
fn optional_shader_variants_are_boxed() {
    use std::mem::size_of;
    assert!(3 * size_of::<VariantSlot>() < size_of::<OnceLock<Option<Translated>>>());
    let slot = VariantSlot::new();
    assert!(timed_variant(&slot, || None).is_none());
    assert!(slot.get().is_some_and(|v| v.is_none()));
    let failed = slot.get().unwrap().is_none();
    assert!(failed, "a failed translation is remembered once");
}

fn quad_mask_source(first: &Shader, fallback: bool) -> Option<&Translated> {
    if fallback {
        first.translate_unreplaced(false)
    } else {
        first.translated()
    }
}

pub(crate) fn quad_mask_stage(first: &Shader, fallback: bool) -> Option<Arc<Shader>> {
    let source = quad_mask_source(first, fallback)?;
    let host = match leila_shader::emit::quad_mask_ps(&source.host.dxil) {
        Ok(host) => host,
        Err(e) => {
            tracing::warn!(first = %first.hash, error = %e, "quad mask variant: no pixel stage made");
            return None;
        }
    };
    let translated = OnceLock::new();
    let _ = translated.set(Some(Translated {
        host,
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        threads: None,
        depth_first: false,
        replaced: false,
        plan: OnceLock::new(),
    }));
    Some(Arc::new(Shader {
        stage: "pixel",
        hash: format!("{}-quad-mask{}", first.hash, if fallback { "-fallback" } else { "" }),
        container: Default::default(),
        shadow: first.shadow,
        builder_spilled: OnceLock::new(),
        translated,
        lists: OnceLock::new(),
        quad: OnceLock::new(),
        unreplaced: OnceLock::new(),
        unreplaced_quad: OnceLock::new(),
        cull: first.cull,
    }))
}

fn cache_builder_spilled(cell: Option<&OnceLock<bool>>, programs: &[leila_shader::NativeProgram]) {
    if let Some(cell) = cell {
        cell.get_or_init(|| programs.iter().any(leila_shader::spill::is_spilled));
    }
}

fn untranslated(
    container: &[u8],
    hash: &str,
    stage: &str,
    builder_spilled: Option<&OnceLock<bool>>,
) -> Option<Translated> {
    use leila_shader::{Container, FourCC};
    let c = Container::parse(container).ok()?;
    let programs = leila_shader::native_programs(c.part(FourCC::DXIL)?.data).ok()?;
    cache_builder_spilled(builder_spilled, &programs);
    use leila_shader::HwStage;
    let native = programs.iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))?;
    let host = crate::shader_replace::without_translation(hash, stage, native)?;
    Some(translated_from_meta(host, crate::shader_cache::native_meta(&programs)))
}

fn translate(
    container: &[u8],
    quad_masked: bool,
    direct: bool,
    builder_spilled: Option<&OnceLock<bool>>,
) -> Result<Translated, String> {
    crate::descriptor::host::probe_view_limit();
    let made = if quad_masked {
        crate::shader_cache::host_shader_quad_masked(container)
    } else if direct {
        crate::shader_cache::host_shader_roots(container)
            .or_else(|_| crate::shader_cache::host_shader(container))
    } else {
        crate::shader_cache::host_shader(container)
    };
    let (host, meta) = match made {
        Err(e) if cache_failed(&e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    error = %e,
                    "shader cache: a translation could not be kept on disk; it is used without the cache, and made \
                     again by the next run (said once)"
                );
            });
            translate_uncached(container, quad_masked, direct)?
        }
        made => made?,
    };
    if let Some(cell) = builder_spilled {
        cell.get_or_init(|| meta.builder_spilled);
    }
    Ok(translated_from_meta(host, meta))
}

fn cache_failed(error: &str) -> bool {
    !error.starts_with("converter ")
}

fn translate_uncached(
    container: &[u8],
    quad_masked: bool,
    direct: bool,
) -> Result<(leila_shader::emit::HostShader, crate::shader_cache::NativeMeta), String> {
    use leila_shader::{Container, FourCC, emit};
    let host = if quad_masked {
        emit::translate_quad_masked(container)
    } else if direct {
        if emit::promote::enabled() {
            emit::promote::planned(|| emit::translate(container))
        } else {
            emit::root_srv::translate(container)
        }
        .or_else(|_| emit::translate(container))
    } else {
        emit::translate(container)
    }
    .map_err(|e| e.to_string())?;
    let programs = Container::parse(container)
        .ok()
        .and_then(|c| c.part(FourCC::DXIL).and_then(|part| leila_shader::native_programs(part.data).ok()))
        .unwrap_or_default();
    Ok((host, crate::shader_cache::native_meta(&programs)))
}

#[cfg(test)]
#[test]
fn a_cache_that_cannot_be_written_is_told_from_a_failed_translation() {
    struct Fixed(Result<Vec<u8>, &'static str>);
    impl leila_pipeline::Converter for Fixed {
        fn id(&self) -> &'static str {
            "shader.dxil"
        }
        fn version(&self) -> u32 {
            2
        }
        fn convert(&self, _: &[u8]) -> anyhow::Result<Vec<u8>> {
            self.0.clone().map_err(anyhow::Error::msg)
        }
    }
    let dir = std::env::temp_dir().join(format!("leila-cache-failed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cache = leila_pipeline::Cache::open(&dir).unwrap();
    let error = |converter: &Fixed| format!("{:#}", cache.get_or_convert_parts(converter, &[], b"in").unwrap_err());
    assert!(!cache_failed(&error(&Fixed(Err("a wave sum is not supported")))));
    let made = Fixed(Ok(b"out".to_vec()));
    let path = cache.path_for(&leila_pipeline::CacheKey::from_parts(&made, &[b"in"]));
    let mut at = path.parent().unwrap();
    while at.parent().is_some_and(|up| !up.exists()) {
        at = at.parent().unwrap();
    }
    std::fs::write(at, b"").unwrap();
    assert!(cache_failed(&error(&made)));
    std::fs::remove_dir_all(&dir).unwrap();
}

fn translated_from_meta(host: leila_shader::emit::HostShader, meta: crate::shader_cache::NativeMeta) -> Translated {
    Translated {
        host,
        used: meta.used,
        stores: meta.stores,
        stores_by_address: meta.stores_by_address,
        stores_images: meta.stores_images,
        threads: meta.threads,
        depth_first: meta.depth_first,
        replaced: false,
        plan: OnceLock::new(),
    }
}

fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    let [shader] = shaders else { return false };
    shader.is_builder_spilled()
}

pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

pub(crate) fn store_flags(program: &leila_shader::NativeProgram) -> (bool, bool, bool) {
    use leila_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true, true);
    };
    let is_mem_store = |name: Option<&str>| {
        name.is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    };
    let (mut stores, mut by_address, mut images) = (false, false, false);
    for i in &code {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf | Encoding::Mtbuf => {
                if is_mem_store(name) {
                    stores = true;
                }
            }
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                if is_mem_store(name) {
                    stores = true;
                    by_address = true;
                }
            }
            Encoding::Mimg => {
                if name.is_none_or(|n| n.contains("store") || n.contains("atomic")) {
                    images = true;
                }
            }
            Encoding::Sop1 => {
                if name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")) {
                    stores = true;
                    by_address = true;
                }
            }
            _ => {}
        }
        if stores && by_address && images {
            break;
        }
    }
    (stores, by_address, images)
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    shaders: Vec<Arc<Shader>>,
    bound: std::sync::atomic::AtomicBool,
    host: Arc<make::Pending>,
    quad: OnceLock<Arc<make::Pending>>,
    builder: bool,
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
        tracing::trace!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "pipeline: first bind");
    }
}

pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

pub(crate) fn peek_host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::peek(&pipeline(this).host)
}

pub(crate) fn quad_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    make::ready(p.quad.get_or_init(|| make::shared(make::Pending::quad_of(&p.host))))
}

pub(crate) fn making() -> u64 {
    make::waiting()
}

pub(crate) fn host_counts() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [blobs::MADE.load(Relaxed), blobs::LOADED.load(Relaxed), make::making_now(), make::waiting()]
}

#[cfg(feature = "diagnostics")]
static DROPS: std::sync::Mutex<Option<HashMap<String, u64>>> = std::sync::Mutex::new(None);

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
                    "LEILA_SKIP_PIPELINES: expects 16-digit shader hashes, this one is ignored"
                );
                None
            }
        })
        .collect()
}

const RR_SHADOW_DENOISERS: [&str; 8] = [
    "04e36794ef6fdf63",
    "a7ea75e2653e54d1",
    "1963cfb471a3cf19",
    "0ea6fac38d096770",
    "b1eb5db361c10621",
    "c07823591d4c66c0",
    "c256ba4a5ae07ebe",
    "58eaf4a171102e0a",
];

fn rr_shadow_denoiser(hash: &str) -> bool {
    RR_SHADOW_DENOISERS.contains(&hash)
}

fn skipped_shader(shaders: &[Arc<Shader>]) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("LEILA_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if crate::cullfirst::on() && shaders.iter().any(|shader| shader.cull) {
        return None;
    }
    if !hashes.is_empty()
        && let Some(shader) = shaders.iter().find(|shader| hashes.contains(&shader.hash))
    {
        return Some(shader.hash.as_str());
    }
    if crate::rr::raw_shadows()
        && crate::rr::running()
        && let Some(shader) = shaders.iter().find(|shader| rr_shadow_denoiser(&shader.hash))
    {
        return Some(shader.hash.as_str());
    }
    None
}

pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(&pipeline(this).shaders).is_some()
}

const TOLD_DEAD: usize = 32;
const TOLD_MAKING: usize = 8;

struct Told([Vec<usize>; 2]);

impl Told {
    fn full(&self, dead: bool) -> bool {
        self.0[usize::from(dead)].len() >= if dead { TOLD_DEAD } else { TOLD_MAKING }
    }

    fn first(&mut self, this: usize, dead: bool) -> bool {
        let new = !self.full(dead) && !self.0[usize::from(dead)].contains(&this);
        if new {
            self.0[usize::from(dead)].push(this);
        }
        new
    }
}

#[cfg(test)]
#[test]
fn a_dropped_pipeline_is_named_once_and_the_lines_are_capped() {
    let mut told = Told([Vec::new(), Vec::new()]);
    assert!(told.first(1, false) && !told.first(1, false));
    assert!(told.first(1, true) && !told.first(1, true));
    assert_eq!((2..1000).filter(|&p| told.first(p, true)).count(), TOLD_DEAD - 1);
    assert!(told.full(true) && !told.full(false));
    assert_eq!((2..1000).filter(|&p| told.first(p, false)).count(), TOLD_MAKING - 1);
}

pub(crate) fn tell_dropped(what: &str, this: This) {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
    static FULL: AtomicU8 = AtomicU8::new(0);
    static TOLD: std::sync::Mutex<Told> = std::sync::Mutex::new(Told([Vec::new(), Vec::new()]));
    let full = FULL.load(Relaxed);
    if this.is_null() || full == 3 || is_builder(this) {
        return;
    }
    let host = &pipeline(this).host;
    let Some(dead) = make::unmade(host) else { return };
    if full & (1 << u8::from(dead)) != 0 {
        return;
    }
    {
        let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
        let first = told.first(this as usize, dead);
        if told.full(dead) {
            FULL.fetch_or(1 << u8::from(dead), Relaxed);
        }
        if !first {
            return;
        }
    }
    let shaders = make::programs(host);
    if dead {
        tracing::warn!(shaders, "{what}: dropped, its pipeline could not be made: missing from the picture for the run");
    } else {
        tracing::info!(shaders, "{what}: dropped while its pipeline is being made");
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(&p.shaders)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| {
                let why = make::missing(&p.host);
                if why.as_deref() == Some("being made") {
                    make::note_dropped(&p.host);
                }
                why
            })
    };
    if let Some(why) = why {
        note_why_of(this, why);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn note_why(why: String) {
    note_why_of(std::ptr::null_mut(), why);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn note_why_of(this: This, why: String) {
    crate::capture::op(0, || {
        let mut line = format!("DROPPED {why}");
        if !this.is_null() {
            let p = pipeline(this);
            for shader in &p.shaders {
                line.push_str(" | ");
                line.push_str(&shader.hash);
                if p.builder {
                    line.push_str(" (the structure builder's)");
                }
            }
        }
        line
    });
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

#[cfg(feature = "diagnostics")]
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
    graphics: Option<Arc<host::GraphicsState>>,
    mut record: created::Record,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline: created");
    let host = make::Pending::new(shaders.clone(), graphics);
    let builder = of_builder(&shaders);
    let host = if builder || shaders.is_empty() {
        Arc::new(host)
    } else {
        for s in &shaders {
            record.shader(s);
        }
        created::note(host.key(), &record, &shaders);
        make::created(host)
    };
    let quad = OnceLock::new();
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host,
        quad,
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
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
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(shaders, None, created::Record::new(false), iid, out)
}

pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        None,
        created::Record::new(false),
        iid,
        out,
    )
}

pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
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

fn subobject_data_size(kind: u32, padded_size: usize) -> usize {
    let data_size = match kind {
        8 => std::mem::size_of::<windows::Win32::Graphics::Direct3D12::D3D12_BLEND_DESC>(),
        17 => std::mem::size_of::<windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC>(),
        _ => return padded_size,
    };
    4 + data_size
}

fn subobject_end(at: usize, padded_size: usize, data_size: usize, total: usize) -> Option<usize> {
    let data_end = at.checked_add(data_size)?;
    let padded_end = at.checked_add(padded_size)?;
    if padded_end <= total {
        Some(padded_end)
    } else {
        (data_end == total).then_some(data_end)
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
    let mut graphics = host::GraphicsState::default();
    let mut record = created::Record::new(true);
    let mut at = 0;
    while desc
        .size
        .checked_sub(at)
        .is_some_and(|remaining| remaining >= 8)
    {
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject: of unknown size, the rest of the description is ignored"
            );
            break;
        };
        let data_size = subobject_data_size(kind, size);
        let Some(end) = subobject_end(at, size, data_size, desc.size) else {
            tracing::warn!(
                kind,
                at,
                size,
                data_size,
                total = desc.size,
                "pipeline subobject: truncated, the description is rejected"
            );
            return E_INVALIDARG;
        };
        if let Some(stage) = stage {
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        unsafe {
            if graphics.read(kind, desc.stream.add(at)) {
                record.subobject(kind, desc.stream.add(at), data_size);
            }
        }
        at = end;
    }
    hand_out(shaders, Some(Arc::new(graphics)), record, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const ();
    Table(f)
};

mod blobs;
mod catalog;
mod compiler_guard;
pub(crate) use blobs::{WindowsIdentity, set_windows_identity};
mod created;
pub(crate) mod host;
mod known;
mod make;
pub(crate) use make::set_glass_safe;
mod manifest;
pub(crate) mod readpack;
pub(crate) mod samplers;
mod water_direct;

pub(crate) fn save_lists_soon() {
    blobs::save_soon();
}

pub(crate) fn removal_note() -> String {
    blobs::removal_note()
}

pub fn running_note() -> String {
    blobs::running_note()
}

pub fn stacks_at_stall(dump: fn()) {
    crate::stall::stacks_with(dump);
}

pub use make::configure_graphics_pipeline_residency;

pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    blobs::use_pipeline_cache(dir);
}

pub fn feed_watchdog_at(at: usize) {
    make::feed_watchdog_at(at);
}

pub fn holding_input() -> bool {
    make::holding_input()
}

pub(crate) fn play_wait_log_on() -> bool {
    make::play_wait_log_on()
}

pub(crate) fn take_play_waits() -> [u64; 3] {
    make::take_play_waits()
}

pub fn wait_until_all_made() {
    make::wait_until_all_made();
}

pub fn render_phases_hooked() {
    make::render_phases_hooked();
}

pub(crate) fn prepare_host() {
    blobs::prepare_host();
}

pub fn preload_list(each: &mut dyn FnMut(u64, u64)) -> Option<(usize, u64)> {
    make::preload_list(each)
}

pub fn save_pipeline_cache() {
    let most = blobs::end_wait_default();
    save_pipeline_cache_within(most);
}

pub fn save_pipeline_cache_within(blob_drain: std::time::Duration) {
    let waited = SAVE.run(blob_drain + LISTS_ALLOW, || {
        let began = std::time::Instant::now();
        blobs::save_created();
        let left = blobs::end_within(blob_drain);
        let ms = began.elapsed().as_millis() as u64;
        if left == 0 {
            tracing::info!(ms, "pipelines: compiled pipelines and the creations list kept for the next run");
        } else {
            tracing::warn!(
                ms,
                left,
                "pipelines: the creations list kept for the next run; compiled pipelines still queued when the save's \
                 time ran out are not, and are compiled again"
            );
        }
    });
    if waited == Gate::StillSaving {
        tracing::warn!("pipelines: another exit path's save is still running; this one did not wait for it");
    }
}

const LISTS_ALLOW: std::time::Duration = std::time::Duration::from_secs(3);

static SAVE: SaveGate = SaveGate::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gate {
    Ran,
    Done,
    StillSaving,
}

struct SaveGate(std::sync::atomic::AtomicU8);

impl SaveGate {
    const IDLE: u8 = 0;
    const SAVING: u8 = 1;
    const DONE: u8 = 2;

    const fn new() -> Self {
        Self(std::sync::atomic::AtomicU8::new(Self::IDLE))
    }

    fn run(&self, wait: std::time::Duration, save: impl FnOnce()) -> Gate {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
        if self.0.compare_exchange(Self::IDLE, Self::SAVING, AcqRel, Acquire).is_ok() {
            save();
            self.0.store(Self::DONE, Release);
            return Gate::Ran;
        }
        let began = std::time::Instant::now();
        while self.0.load(Acquire) == Self::SAVING {
            if began.elapsed() >= wait {
                return Gate::StillSaving;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Gate::Done
    }
}

#[cfg(test)]
mod save_gate_tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use super::{Gate, SaveGate};

    #[test]
    fn two_calls_save_once() {
        let gate = SaveGate::new();
        let saves = AtomicU32::new(0);
        let save = || {
            saves.fetch_add(1, Ordering::SeqCst);
        };
        assert_eq!(gate.run(Duration::ZERO, save), Gate::Ran);
        assert_eq!(gate.run(Duration::ZERO, save), Gate::Done);
        assert_eq!(saves.load(Ordering::SeqCst), 1);
    }

    fn running(gate: &Arc<SaveGate>) -> (Arc<Barrier>, std::thread::JoinHandle<Gate>) {
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (g, s, r) = (gate.clone(), started.clone(), release.clone());
        let saver = std::thread::spawn(move || {
            g.run(Duration::ZERO, || {
                s.wait();
                r.wait();
            })
        });
        started.wait();
        (release, saver)
    }

    #[test]
    fn a_caller_finding_a_save_running_stops_waiting_at_its_limit() {
        let gate = Arc::new(SaveGate::new());
        let (release, saver) = running(&gate);
        assert_eq!(gate.run(Duration::from_millis(20), || panic!("a second save")), Gate::StillSaving);
        release.wait();
        assert_eq!(saver.join().unwrap(), Gate::Ran);
    }

    #[test]
    fn a_caller_finding_a_save_running_waits_for_it_to_finish() {
        let gate = Arc::new(SaveGate::new());
        let (release, saver) = running(&gate);
        let waiter = {
            let g = gate.clone();
            std::thread::spawn(move || g.run(Duration::from_secs(10), || panic!("a second save")))
        };
        std::thread::sleep(Duration::from_millis(20));
        release.wait();
        assert_eq!(saver.join().unwrap(), Gate::Ran);
        assert_eq!(waiter.join().unwrap(), Gate::Done);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn blobs_report() {
    blobs::report();
}

#[cfg(feature = "diagnostics")]
static LIVE_QUADS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(feature = "diagnostics")]
static LDS_MEETINGS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
pub(crate) fn lds_meetings_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "compute programs whose console waves are two host waves meeting around their LDS accesses: {} \
         translated since the start, {} meetings made in them and {} left out where no LDS write lies since \
         they met (each named in a line \"console waves in two host waves\")",
        LDS_MEETINGS[0].load(Relaxed),
        LDS_MEETINGS[1].load(Relaxed),
        LDS_MEETINGS[2].load(Relaxed)
    );
}

#[cfg(feature = "diagnostics")]
static LANE_READS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

#[cfg(feature = "diagnostics")]
pub(crate) fn lane_reads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    let n = |k: usize| LANE_READS[k].load(Relaxed);
    tracing::debug!(
        "cross-lane reads as the console's, translated since the start: pixel programs reading within their \
         quads through quad operations (helper lanes included) {} ({} reads); compute programs sampling by \
         gradients from their quads {} ({} samples); compute programs permuting within each half of a wave of \
         64 {} ({} permutes)",
        n(0),
        n(1),
        n(2),
        n(3),
        n(4),
        n(5)
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn live_quads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "pixel programs whose killed lanes go on with their quad (structure::live_quad_sources): {} \
         translated since the start, {} kills in them (each named in a line \"killed lanes go on \
         with their quad\")",
        LIVE_QUADS[0].load(Relaxed),
        LIVE_QUADS[1].load(Relaxed)
    );
}

#[cfg(test)]
mod stream_tests {
    use super::{subobject_data_size, subobject_end};

    #[test]
    fn stream_subobject_bounds_allow_only_missing_final_padding() {
        assert_eq!(subobject_data_size(8, 336), 332);
        assert_eq!(subobject_data_size(17, 16), 12);
        assert_eq!(subobject_end(0, 336, 332, 336), Some(336));
        assert_eq!(subobject_end(0, 336, 332, 332), Some(332));
        assert_eq!(subobject_end(0, 16, 12, 12), Some(12));

        assert_eq!(subobject_data_size(10, 48), 48);
        assert_eq!(subobject_data_size(9, 8), 8);
        assert_eq!(subobject_end(0, 48, 48, 48), Some(48));
        assert_eq!(subobject_end(0, 8, 8, 8), Some(8));
        assert_eq!(subobject_end(8, 8, 8, 16), Some(16));

        assert_eq!(subobject_end(0, 336, 332, 333), None);
        assert_eq!(subobject_end(0, 336, 332, 335), None);
        assert_eq!(subobject_end(0, 336, 332, 331), None);
        assert_eq!(subobject_end(0, 16, 12, 13), None);
        assert_eq!(subobject_end(0, 16, 12, 15), None);

        assert_eq!(subobject_end(usize::MAX, 8, 4, usize::MAX), None);
        assert_eq!(subobject_end(usize::MAX - 3, 8, 4, usize::MAX), None);
    }

    #[test]
    fn store_flags_classifies_instructions_in_single_pass() {
        let program = |words: &[u32]| leila_shader::NativeProgram {
            stage: leila_shader::HwStage::Cs,
            wave64: true,
            vgprs: 0,
            layout: Vec::new(),
            used: Vec::new(),
            io: leila_shader::native::StageIo::default(),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let endpgm = 0xBF81_0000_u32;
        assert_eq!(super::store_flags(&program(&[endpgm])), (false, false, false));

        let smem_scratch = [(0x3Du32 << 26) | (0x15 << 18), 0, endpgm];
        assert_eq!(super::store_flags(&program(&smem_scratch)), (false, false, false));
        let scratch_store = [(0x37u32 << 26) | (0x1c << 18) | (1 << 14), 0, endpgm];
        assert_eq!(super::store_flags(&program(&scratch_store)), (false, false, false));

        let mubuf_store = [(0x38u32 << 26) | (0x1c << 18), 0, endpgm];
        assert_eq!(super::store_flags(&program(&mubuf_store)), (true, false, false));
        let mtbuf_store = [(0x3Au32 << 26) | (0x07 << 16), 0, endpgm];
        assert_eq!(super::store_flags(&program(&mtbuf_store)), (true, false, false));

        let global_store = [(0x37u32 << 26) | (0x17 << 18) | (2 << 14), 0, endpgm];
        assert_eq!(super::store_flags(&program(&global_store)), (true, true, false));
        let flat_store = [(0x37u32 << 26) | (0x1c << 18), 0, endpgm];
        assert_eq!(super::store_flags(&program(&flat_store)), (true, true, false));

        let image_store = [(0x3Cu32 << 26) | (0x08 << 18), 0, endpgm];
        assert_eq!(super::store_flags(&program(&image_store)), (false, false, true));

        let indirect_jump = [(0x17Du32 << 23) | (0x20 << 8), endpgm];
        assert_eq!(super::store_flags(&program(&indirect_jump)), (true, true, false));
        let swappc_jump = [(0x17Du32 << 23) | (0x21 << 8), endpgm];
        assert_eq!(super::store_flags(&program(&swappc_jump)), (true, true, false));

        let unknown_mubuf = [(0x38u32 << 26) | (0x7F << 18), 0, endpgm];
        assert_eq!(super::store_flags(&program(&unknown_mubuf)), (true, false, false));
        let unknown_mimg = [(0x3Cu32 << 26) | (0x7F << 18), 0, endpgm];
        assert_eq!(super::store_flags(&program(&unknown_mimg)), (false, false, true));

        assert_eq!(super::store_flags(&program(&[])), (true, true, true));
        let mut bad = program(&[]);
        bad.code = vec![0xFF, 0xFF];
        assert_eq!(super::store_flags(&bad), (true, true, true));
    }

    struct BenchAlloc;

    static ALLOC_TRACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static ALLOC_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static ALLOC_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    unsafe impl std::alloc::GlobalAlloc for BenchAlloc {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            if ALLOC_TRACK.load(std::sync::atomic::Ordering::Relaxed) {
                ALLOC_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ALLOC_BYTES.fetch_add(layout.size() as u64, std::sync::atomic::Ordering::Relaxed);
            }
            unsafe { std::alloc::System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            unsafe { std::alloc::System.dealloc(ptr, layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
            if ALLOC_TRACK.load(std::sync::atomic::Ordering::Relaxed) {
                ALLOC_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ALLOC_BYTES.fetch_add(layout.size() as u64, std::sync::atomic::Ordering::Relaxed);
            }
            unsafe { std::alloc::System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(
            &self,
            ptr: *mut u8,
            layout: std::alloc::Layout,
            new_size: usize,
        ) -> *mut u8 {
            if ALLOC_TRACK.load(std::sync::atomic::Ordering::Relaxed) {
                ALLOC_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ALLOC_BYTES.fetch_add(new_size as u64, std::sync::atomic::Ordering::Relaxed);
            }
            unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
        }
    }

    #[global_allocator]
    static BENCH_ALLOC: BenchAlloc = BenchAlloc;

    fn synthetic_compute_container(spilled: bool, code_words: &[u32]) -> Vec<u8> {
        let write_word = |bytes: &mut [u8], at: usize, value: u32| {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        };
        let write_qword = |bytes: &mut [u8], at: usize, value: u64| {
            bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
        };
        const COMPUTE_RECORD: usize = 0x68;
        const STAGE_DATA: usize = COMPUTE_RECORD + 0x54;
        const ROOT_LAYOUT: usize = STAGE_DATA + 0x34;
        const CODE: usize = ROOT_LAYOUT + 20;
        let code_bytes: Vec<u8> = code_words.iter().flat_map(|w| w.to_le_bytes()).collect();

        let mut payload = vec![0u8; CODE];
        write_qword(&mut payload, 0, 6);
        for slot in [0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x48] {
            write_qword(&mut payload, slot, 0xDEAD_BEEF_DEAD_BEEF);
        }
        write_qword(&mut payload, 0x60, COMPUTE_RECORD as u64);
        write_qword(&mut payload, COMPUTE_RECORD, CODE as u64);
        write_qword(&mut payload, COMPUTE_RECORD + 8, code_bytes.len() as u64);
        write_word(&mut payload, COMPUTE_RECORD + 0x14, 1 << 5);
        write_qword(&mut payload, COMPUTE_RECORD + 0x28, ROOT_LAYOUT as u64);
        write_word(&mut payload, COMPUTE_RECORD + 0x38, 1);
        write_word(&mut payload, COMPUTE_RECORD + 0x50, 8);
        let user_sgprs = if spilled { 2 } else { 16 };
        write_word(&mut payload, STAGE_DATA + 0x24, user_sgprs << 1);
        write_word(&mut payload, STAGE_DATA + 0x28, 64);
        write_word(&mut payload, STAGE_DATA + 0x2c, 1);
        write_word(&mut payload, STAGE_DATA + 0x30, 1);
        write_word(&mut payload, ROOT_LAYOUT, 1);
        write_word(&mut payload, ROOT_LAYOUT + 8, 2);
        payload[ROOT_LAYOUT + 16] = if spilled { 16 } else { 0 };
        payload.extend_from_slice(&code_bytes);

        let mut fssm = b"FSSM".to_vec();
        fssm.extend(0x101_u32.to_le_bytes());
        fssm.extend((payload.len() as u64).to_le_bytes());
        fssm.extend(payload);
        let mut compressed = vec![0u8; zlib_rs::compress_bound(fssm.len())];
        let (packed, status) = zlib_rs::compress_slice(&mut compressed, &fssm, Default::default());
        assert_eq!(status, zlib_rs::ReturnCode::Ok);

        const DXIL_PART: usize = 36;
        const PART_DATA: usize = DXIL_PART + 8;
        const XDAT: usize = PART_DATA + 24;
        const NATIVE_BLOB: usize = XDAT + 24;

        let mut container = vec![0u8; NATIVE_BLOB];
        container[..4].copy_from_slice(b"DXBC");
        write_word(&mut container, 20, 1);
        write_word(&mut container, 28, 1);
        write_word(&mut container, 32, DXIL_PART as u32);
        container[DXIL_PART..DXIL_PART + 4].copy_from_slice(b"DXIL");
        write_word(&mut container, PART_DATA, 0x50066);
        container[PART_DATA + 8..PART_DATA + 12].copy_from_slice(b"DXIL");
        write_word(&mut container, PART_DATA + 12, 0x106);
        container[XDAT..XDAT + 4].copy_from_slice(b"XDAT");
        write_word(&mut container, XDAT + 4, 1);
        write_word(&mut container, XDAT + 8, 0x24);
        write_word(&mut container, XDAT + 12, 0x0d);
        write_word(&mut container, XDAT + 16, (NATIVE_BLOB - PART_DATA) as u32);
        write_word(&mut container, XDAT + 20, (24 + packed.len()) as u32);
        container.extend(b"XBCH");
        container.extend(3_u32.to_le_bytes());
        container.extend((packed.len() as u64).to_le_bytes());
        container.extend((fssm.len() as u64).to_le_bytes());
        container.extend_from_slice(packed);

        let size = container.len().next_multiple_of(4);
        container.resize(size, 0);
        write_word(&mut container, 24, size as u32);
        write_word(&mut container, DXIL_PART + 4, (size - PART_DATA) as u32);
        write_word(&mut container, PART_DATA + 4, ((size - PART_DATA) / 4) as u32);
        container
    }

    #[test]
    fn is_builder_spilled_caches_and_reuses_parsed_result() {
        let make_shader = |stage: &'static str, container: Vec<u8>| {
            let cull = crate::cullfirst::of_container(stage, &container);
            super::Shader {
                stage,
                hash: "0000000000000000".to_owned(),
                container: container.into(),
                shadow: false,
                builder_spilled: std::sync::OnceLock::new(),
                translated: std::sync::OnceLock::new(),
                lists: std::sync::OnceLock::new(),
                quad: std::sync::OnceLock::new(),
                unreplaced: std::sync::OnceLock::new(),
                unreplaced_quad: std::sync::OnceLock::new(),
                cull,
            }
        };

        let endpgm = [0xBF81_0000_u32];
        let spilled_bytes = synthetic_compute_container(true, &endpgm);
        let spilled = make_shader("compute", spilled_bytes.clone());
        assert!(spilled.is_builder_spilled());
        assert_eq!(spilled.builder_spilled.get(), Some(&true));
        super::cache_builder_spilled(Some(&spilled.builder_spilled), &[]);
        assert!(spilled.is_builder_spilled());

        let plain = make_shader("compute", synthetic_compute_container(false, &endpgm));
        assert!(!plain.is_builder_spilled());
        assert_eq!(plain.builder_spilled.get(), Some(&false));

        let pixel = make_shader("pixel", spilled_bytes.clone());
        assert!(!pixel.is_builder_spilled());
        assert_eq!(pixel.builder_spilled.get(), None);

        let prewarmed = make_shader("compute", Vec::new());
        let parsed = leila_shader::Container::parse(&spilled_bytes).unwrap();
        let programs =
            leila_shader::native_programs(parsed.part(leila_shader::FourCC::DXIL).unwrap().data)
                .unwrap();
        super::cache_builder_spilled(Some(&prewarmed.builder_spilled), &programs);
        assert!(prewarmed.is_builder_spilled());
    }

    #[test]
    #[ignore = "isolated release A/B benchmark; run alone with --release --ignored --nocapture"]
    fn benchmark_store_flags_and_builder_spilled_ab() {
        use std::hint::black_box;
        use std::sync::Arc;
        use std::sync::atomic::Ordering::{Relaxed, SeqCst};
        use std::time::Instant;

        fn legacy_stores(program: &leila_shader::NativeProgram) -> bool {
            use leila_shader::gfx10::{Encoding, decode};
            let Ok(code) = decode(&program.code) else {
                return true;
            };
            code.iter().any(|i| {
                let name = i.name();
                match i.encoding {
                    Encoding::Mubuf
                    | Encoding::Mtbuf
                    | Encoding::Smem
                    | Encoding::Flat
                    | Encoding::Global => name.is_none_or(|n| {
                        (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                    }),
                    Encoding::Sop1 => {
                        name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64"))
                    }
                    _ => false,
                }
            })
        }

        fn legacy_stores_images(program: &leila_shader::NativeProgram) -> bool {
            use leila_shader::gfx10::{Encoding, decode};
            let Ok(code) = decode(&program.code) else {
                return true;
            };
            code.iter().any(|i| {
                matches!(i.encoding, Encoding::Mimg)
                    && i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"))
            })
        }

        fn legacy_stores_by_address(program: &leila_shader::NativeProgram) -> bool {
            use leila_shader::gfx10::{Encoding, decode};
            let Ok(code) = decode(&program.code) else {
                return true;
            };
            code.iter().any(|i| {
                let name = i.name();
                match i.encoding {
                    Encoding::Smem | Encoding::Flat | Encoding::Global => name.is_none_or(|n| {
                        (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                    }),
                    Encoding::Sop1 => {
                        name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64"))
                    }
                    _ => false,
                }
            })
        }

        fn legacy_of_builder(shaders: &[Arc<super::Shader>]) -> bool {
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

        struct AllocGuard;
        impl Drop for AllocGuard {
            fn drop(&mut self) {
                std::sync::atomic::compiler_fence(SeqCst);
                ALLOC_TRACK.store(false, SeqCst);
            }
        }

        fn measure_allocs<R>(f: impl FnOnce() -> R) -> (R, u64, u64, u64) {
            ALLOC_COUNT.store(0, SeqCst);
            ALLOC_BYTES.store(0, SeqCst);
            std::sync::atomic::compiler_fence(SeqCst);
            let started = Instant::now();
            ALLOC_TRACK.store(true, SeqCst);
            let _guard = AllocGuard;
            let result = f();
            std::sync::atomic::compiler_fence(SeqCst);
            ALLOC_TRACK.store(false, SeqCst);
            let elapsed_ns = started.elapsed().as_nanos() as u64;
            drop(_guard);
            (
                result,
                elapsed_ns,
                ALLOC_COUNT.load(Relaxed),
                ALLOC_BYTES.load(Relaxed),
            )
        }

        const CORPUS_LEN: usize = 5_000;
        const ROUNDS: usize = 10;
        const ENDPGM: u32 = 0xBF81_0000;
        let program_of = |words: &[u32]| leila_shader::NativeProgram {
            stage: leila_shader::HwStage::Cs,
            wave64: true,
            vgprs: 0,
            layout: Vec::new(),
            used: Vec::new(),
            io: leila_shader::native::StageIo::default(),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };

        let corpus: Vec<leila_shader::NativeProgram> = (0..CORPUS_LEN)
            .map(|idx| {
                if idx % 25 == 24 {
                    let mut p = program_of(&[]);
                    p.code = if idx % 50 == 24 {
                        vec![]
                    } else {
                        vec![0xFF, 0xFF]
                    };
                    return p;
                }
                let pad_len = 12 + (idx % 28);
                let mut words = Vec::with_capacity(pad_len + 8);
                for k in 0..pad_len {
                    let dst = (k % 32) as u32;
                    let src1 = ((k + 1) % 32) as u32;
                    let src0 = 256 + ((k + 2) % 32) as u32;
                    let w = match k % 3 {
                        0 => (0x03 << 25) | (dst << 17) | (src1 << 9) | src0,
                        1 => (0x07 << 25) | (dst << 17) | (src1 << 9) | src0,
                        _ => (0x3F << 25) | (dst << 17) | (0x06 << 9) | src0,
                    };
                    words.push(w);
                }
                match idx % 10 {
                    0 | 1 => {}
                    2 => words.extend_from_slice(&[(0x3Du32 << 26) | (0x15 << 18), 0]),
                    3 => words.extend_from_slice(&[(0x38u32 << 26) | (0x1C << 18), 0]),
                    4 => words.extend_from_slice(&[(0x3Au32 << 26) | (0x07 << 16), 0]),
                    5 => words.extend_from_slice(&[(0x37u32 << 26) | (0x17 << 18) | (2 << 14), 0]),
                    6 => words.extend_from_slice(&[(0x3Cu32 << 26) | (0x08 << 18), 0]),
                    7 => words.push((0x17Du32 << 23) | (0x20 << 8)),
                    8 => {
                        words.extend_from_slice(&[(0x38u32 << 26) | (0x1C << 18), 0]);
                        words.extend_from_slice(&[(0x3Cu32 << 26) | (0x08 << 18), 0]);
                    }
                    _ => {
                        words.extend_from_slice(&[(0x37u32 << 26) | (0x1C << 18), 0]);
                        words.extend_from_slice(&[(0x3Cu32 << 26) | (0x08 << 18), 0]);
                    }
                }
                words.push(ENDPGM);
                program_of(&words)
            })
            .collect();

        let mut classes = [0usize; 8];
        for p in &corpus {
            let legacy = (
                legacy_stores(p),
                legacy_stores_by_address(p),
                legacy_stores_images(p),
            );
            let single = super::store_flags(p);
            assert_eq!(single, legacy, "store_flags mismatch against legacy 3-pass");
            let mask = usize::from(single.0)
                | (usize::from(single.1) << 1)
                | (usize::from(single.2) << 2);
            classes[mask] += 1;
        }
        println!("store_flags_parity matched={CORPUS_LEN}/{CORPUS_LEN} classes={classes:?}");

        for p in &corpus[..64] {
            black_box((
                legacy_stores(p),
                legacy_stores_by_address(p),
                legacy_stores_images(p),
            ));
            black_box(super::store_flags(p));
        }

        let (mut legacy_ns, mut legacy_allocs, mut legacy_bytes) = (0u64, 0u64, 0u64);
        let (mut head_ns, mut head_allocs, mut head_bytes) = (0u64, 0u64, 0u64);
        for round in 0..ROUNDS {
            let run_legacy = || {
                measure_allocs(|| {
                    let mut acc = 0usize;
                    for p in &corpus {
                        let flags = (
                            legacy_stores(p),
                            legacy_stores_by_address(p),
                            legacy_stores_images(p),
                        );
                        acc += usize::from(flags.0) + usize::from(flags.1) + usize::from(flags.2);
                    }
                    black_box(acc)
                })
            };
            let run_head = || {
                measure_allocs(|| {
                    let mut acc = 0usize;
                    for p in &corpus {
                        let flags = super::store_flags(p);
                        acc += usize::from(flags.0) + usize::from(flags.1) + usize::from(flags.2);
                    }
                    black_box(acc)
                })
            };
            let ((_, l_ns, l_a, l_b), (_, h_ns, h_a, h_b)) = if round % 2 == 0 {
                (run_legacy(), run_head())
            } else {
                let h = run_head();
                let l = run_legacy();
                (l, h)
            };
            legacy_ns += l_ns;
            legacy_allocs += l_a;
            legacy_bytes += l_b;
            head_ns += h_ns;
            head_allocs += h_a;
            head_bytes += h_b;
        }
        let evals = (CORPUS_LEN * ROUNDS) as f64;
        println!(
            "store_flags_ab rounds={ROUNDS} corpus={CORPUS_LEN} evals={} \
             legacy_ms={:.3} legacy_ns_per_prog={:.1} legacy_allocs={legacy_allocs} legacy_bytes={legacy_bytes} \
             head_ms={:.3} head_ns_per_prog={:.1} head_allocs={head_allocs} head_bytes={head_bytes} \
             speedup={:.2}x alloc_ratio={:.2}x",
            CORPUS_LEN * ROUNDS,
            legacy_ns as f64 / 1e6,
            legacy_ns as f64 / evals,
            head_ns as f64 / 1e6,
            head_ns as f64 / evals,
            legacy_ns as f64 / head_ns as f64,
            legacy_allocs as f64 / head_allocs as f64,
        );

        const UNIQUE_SHADERS: usize = 500;
        const REUSE_FACTOR: usize = CORPUS_LEN / UNIQUE_SHADERS;
        let container_bytes: Vec<Vec<u8>> = (0..UNIQUE_SHADERS)
            .map(|i| {
                let code: Vec<u32> = (0..(8 + (i % 16)))
                    .map(|k| (0x03 << 25) | (((k % 16) as u32) << 17) | 256)
                    .chain(std::iter::once(ENDPGM))
                    .collect();
                synthetic_compute_container(i % 2 == 0, &code)
            })
            .collect();
        let build_pipelines = || -> Vec<[Arc<super::Shader>; 1]> {
            let unique: Vec<Arc<super::Shader>> = container_bytes
                .iter()
                .enumerate()
                .map(|(i, bytes)| {
                    Arc::new(super::Shader {
                        stage: "compute",
                        hash: format!("{i:016x}"),
                        container: bytes.clone().into(),
                        shadow: false,
                        builder_spilled: std::sync::OnceLock::new(),
                        translated: std::sync::OnceLock::new(),
                        lists: std::sync::OnceLock::new(),
                        quad: std::sync::OnceLock::new(),
                        unreplaced: std::sync::OnceLock::new(),
                        unreplaced_quad: std::sync::OnceLock::new(),
                        cull: false,
                    })
                })
                .collect();
            let mut pipelines = Vec::with_capacity(CORPUS_LEN);
            for _ in 0..REUSE_FACTOR {
                for s in &unique {
                    pipelines.push([Arc::clone(s)]);
                }
            }
            pipelines
        };

        let legacy_sets: Vec<Vec<[Arc<super::Shader>; 1]>> =
            (0..ROUNDS).map(|_| build_pipelines()).collect();
        let head_sets: Vec<Vec<[Arc<super::Shader>; 1]>> =
            (0..ROUNDS).map(|_| build_pipelines()).collect();

        let warmup = build_pipelines();
        for p in &warmup[..32] {
            black_box(legacy_of_builder(p));
            black_box(super::of_builder(p));
        }

        let (mut leg_b_ns, mut leg_b_a, mut leg_b_bytes) = (0u64, 0u64, 0u64);
        let (mut head_b_ns, mut head_b_a, mut head_b_bytes) = (0u64, 0u64, 0u64);
        let (mut leg_hits, mut head_hits) = (0usize, 0usize);
        for round in 0..ROUNDS {
            let leg_p = &legacy_sets[round];
            let head_p = &head_sets[round];
            let run_leg = || {
                measure_allocs(|| {
                    let mut spilled = 0usize;
                    for p in leg_p {
                        spilled += usize::from(legacy_of_builder(p));
                    }
                    spilled
                })
            };
            let run_head = || {
                measure_allocs(|| {
                    let mut spilled = 0usize;
                    for p in head_p {
                        spilled += usize::from(super::of_builder(p));
                    }
                    spilled
                })
            };
            let ((lc, l_ns, l_a, l_b), (hc, h_ns, h_a, h_b)) = if round % 2 == 0 {
                (run_leg(), run_head())
            } else {
                let h = run_head();
                let l = run_leg();
                (l, h)
            };
            assert_eq!(lc, hc);
            leg_hits += lc;
            head_hits += hc;
            leg_b_ns += l_ns;
            leg_b_a += l_a;
            leg_b_bytes += l_b;
            head_b_ns += h_ns;
            head_b_a += h_a;
            head_b_bytes += h_b;
        }
        assert_eq!(leg_hits, head_hits);
        let builder_calls = (CORPUS_LEN * ROUNDS) as f64;
        println!(
            "of_builder_reuse_ab rounds={ROUNDS} calls_per_round={CORPUS_LEN} unique={UNIQUE_SHADERS} \
             reuse={REUSE_FACTOR}x total_calls={} \
             legacy_xbch_parses={} legacy_ms={:.3} legacy_ns_per_call={:.1} legacy_allocs={leg_b_a} legacy_bytes={leg_b_bytes} \
             head_cold_parses={} head_cache_hits={} head_ms={:.3} head_ns_per_call={:.1} head_allocs={head_b_a} head_bytes={head_b_bytes} \
             speedup={:.2}x alloc_ratio={:.2}x byte_ratio={:.2}x",
            CORPUS_LEN * ROUNDS,
            CORPUS_LEN * ROUNDS,
            leg_b_ns as f64 / 1e6,
            leg_b_ns as f64 / builder_calls,
            UNIQUE_SHADERS * ROUNDS,
            (CORPUS_LEN - UNIQUE_SHADERS) * ROUNDS,
            head_b_ns as f64 / 1e6,
            head_b_ns as f64 / builder_calls,
            leg_b_ns as f64 / head_b_ns as f64,
            leg_b_a as f64 / head_b_a as f64,
            leg_b_bytes as f64 / head_b_bytes as f64,
        );

        let warm_pipes = &head_sets[0];
        let (mut warm_leg_ns, mut warm_leg_a, mut warm_leg_bytes) = (0u64, 0u64, 0u64);
        let (mut warm_head_ns, mut warm_head_a, mut warm_head_bytes) = (0u64, 0u64, 0u64);
        for round in 0..ROUNDS {
            let run_leg = || {
                measure_allocs(|| {
                    let mut spilled = 0usize;
                    for p in warm_pipes {
                        spilled += usize::from(legacy_of_builder(p));
                    }
                    black_box(spilled)
                })
            };
            let run_head = || {
                measure_allocs(|| {
                    let mut spilled = 0usize;
                    for p in warm_pipes {
                        spilled += usize::from(super::of_builder(p));
                    }
                    black_box(spilled)
                })
            };
            let ((_, l_ns, l_a, l_b), (_, h_ns, h_a, h_b)) = if round % 2 == 0 {
                (run_leg(), run_head())
            } else {
                let h = run_head();
                let l = run_leg();
                (l, h)
            };
            warm_leg_ns += l_ns;
            warm_leg_a += l_a;
            warm_leg_bytes += l_b;
            warm_head_ns += h_ns;
            warm_head_a += h_a;
            warm_head_bytes += h_b;
        }
        println!(
            "of_builder_warm_hit_ab rounds={ROUNDS} total_calls={} \
             legacy_ms={:.3} legacy_ns_per_call={:.1} legacy_allocs={warm_leg_a} legacy_bytes={warm_leg_bytes} \
             head_ms={:.3} head_ns_per_call={:.2} head_allocs={warm_head_a} head_bytes={warm_head_bytes} \
             speedup={:.1}x",
            CORPUS_LEN * ROUNDS,
            warm_leg_ns as f64 / 1e6,
            warm_leg_ns as f64 / builder_calls,
            warm_head_ns as f64 / 1e6,
            warm_head_ns as f64 / builder_calls,
            warm_leg_ns as f64 / warm_head_ns.max(1) as f64,
        );
    }
}

#[cfg(test)]
mod shader_table_tests {
    use super::shader_hashed;
    use std::sync::Arc;

    #[test]
    fn a_catalog_shader_keeps_the_mapping_and_its_bytes() {
        let path = std::env::temp_dir().join(format!("leila-shader-catalog-{}.bin", std::process::id()));
        let bytes: Vec<u8> = b"catalog shared shader container bytes".iter().copied().cycle().take(2048).collect();
        std::fs::write(&path, &bytes).unwrap();
        let catalog = crate::pipeline::catalog::Catalog::open_with(&path, true, |b| b.len() as u64).unwrap();
        let shared = catalog.shared();
        let made = super::shader_from_catalog("pixel", catalog.bytes(), blake3::hash(&bytes), &shared);
        drop(catalog);
        assert!(matches!(made.container, super::ShaderContainer::Shared(_)), "a catalog container is a shared slice");
        assert_eq!(made.container.as_slice(), &bytes[..]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn one_container_is_one_shader_across_threads() {
        let bytes: Vec<u8> = b"shader table test container".iter().copied().cycle().take(4096).collect();
        let full = blake3::hash(&bytes);
        let made: Vec<Arc<super::Shader>> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8).map(|_| s.spawn(|| shader_hashed("pixel", &bytes, full))).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(made.iter().all(|m| Arc::ptr_eq(m, &made[0])));
        assert_eq!(made[0].container, bytes);
        assert_eq!(made[0].hash, full.to_hex()[..16]);
        assert!(Arc::ptr_eq(&made[0], &shader_hashed("pixel", &bytes, full)));
    }
}

#[cfg(test)]
mod rr_shadow_skip_tests {
    use super::{RR_SHADOW_DENOISERS, rr_shadow_denoiser};

    #[test]
    fn rr_raw_shadows_names_the_in_place_shadow_denoisers_only() {
        assert_eq!(RR_SHADOW_DENOISERS.len(), 8);
        for hash in RR_SHADOW_DENOISERS {
            assert!(rr_shadow_denoiser(hash), "{hash}");
        }
        assert!(rr_shadow_denoiser("0ea6fac38d096770"), "DenoiseShadowMaskLDSPacked");
        assert!(rr_shadow_denoiser("c256ba4a5ae07ebe"), "DenoiseSpatialSeparableX");
        assert!(!rr_shadow_denoiser("71883e40620a567a"), "reflection temporal resolve");
        assert!(!rr_shadow_denoiser("63381c3250b287fa"), "reflection spatial filter");
        assert!(!rr_shadow_denoiser(""));
        let mut unique = RR_SHADOW_DENOISERS.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), RR_SHADOW_DENOISERS.len(), "duplicate hashes");
    }
}
