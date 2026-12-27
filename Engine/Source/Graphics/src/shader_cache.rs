use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use leila_pipeline::{Cache, Converter};
use leila_shader::emit::{HostShader, StaticSampler, UserData};
use leila_shader::resource::RootIndexedView;
use leila_shader::{Container, FourCC, HwStage, NativeProgram, ResourceType, RootType, UsedResource};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

const LEARNED_FILE: &str = "no-live-quads-learned.txt";
static LEARNED_PATH: OnceLock<PathBuf> = OnceLock::new();

fn parse_learned(text: &str) -> Vec<u64> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            (l.len() == 16).then(|| u64::from_str_radix(l, 16).ok()).flatten()
        })
        .collect()
}

pub fn use_shader_cache(dir: PathBuf) {
    let learned_path = dir.join(LEARNED_FILE);
    let learned = parse_learned(&std::fs::read_to_string(&learned_path).unwrap_or_default());
    if leila_shader::emit::learn_no_live_quads_enabled() && !learned.is_empty() {
        tracing::info!(
            programs = %learned.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(","),
            "shader translation: pixel programs an earlier run removed the device at leave at the kill (AMD, {LEARNED_FILE})"
        );
    }
    leila_shader::emit::set_learned_no_live_quads(learned);
    let _ = LEARNED_PATH.set(learned_path);
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

pub fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

pub fn probe_host() {
    crate::descriptor::host::probe_view_limit();
}

fn build_hashes_switch(name: &str) -> bool {
    !leila_shader::RULE_SWITCHES.contains(&name)
}

fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = leila_shader::emit::loop_limit();
        if limit != leila_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "LEILA_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        leila_shader::identity::build_key(&settings(limit, &|_| false))
    })
}

fn older_builds() -> &'static [[u8; 32]] {
    static BUILDS: OnceLock<Vec<[u8; 32]>> = OnceLock::new();
    BUILDS.get_or_init(|| {
        let limit = leila_shader::emit::loop_limit();
        let set: Vec<&str> = leila_shader::NAME_KEYED_SWITCHES
            .iter()
            .copied()
            .filter(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
            .collect();
        (1..1usize << set.len())
            .map(|some| {
                let valued = |name: &str| set.iter().position(|s| *s == name).is_some_and(|i| some >> i & 1 == 1);
                leila_shader::identity::build_key(&settings(limit, &valued))
            })
            .collect()
    })
}

fn settings(limit: u32, valued: &dyn Fn(&str) -> bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut add = |bytes: &[u8]| out.extend_from_slice(bytes);
    add(&limit.to_le_bytes());
    crate::descriptor::host::probe_view_limit();
    add(&leila_shader::emit::view_heap_limit().to_le_bytes());
    add(&leila_shader::emit::view_title_limit().to_le_bytes());
    add(&[u8::from(leila_shader::emit::host_uses_wave32())]);
    add(&leila_shader::emit::host_float_bits().to_le_bytes());
    add(&[u8::from(leila_shader::emit::host_nvidia())]);
    add(&[u8::from(leila_shader::emit::host_amd())]);
    add(&[u8::from(leila_shader::emit::host_wine())]);
    if !leila_shader::emit::host_inline_rt() {
        add(b"no host inline ray queries");
    }
    add(&[u8::from(leila_shader::emit::host_intel())]);
    add(&[u8::from(leila_shader::emit::host_rdna2())]);
    if !leila_shader::emit::host_barycentrics() {
        add(b"NO_BARYCENTRICS\0");
    }
    if leila_shader::emit::host_intel() {
        add(b"INTEL_FORMS\0");
    }
    add(&[u8::from(leila_shader::emit::host_ray_queries())]);
    hash_switches(&mut add, |name| std::env::var_os(name), valued);
    add(&leila_shader::emit::shader_opt().to_le_bytes());
    out
}

pub(crate) fn learn_from_removal(programs: &[u64]) {
    if programs.is_empty()
        || !leila_shader::emit::learn_no_live_quads_enabled()
        || !leila_shader::emit::host_amd()
    {
        return;
    }
    let Some(path) = LEARNED_PATH.get() else { return };
    let known = parse_learned(&std::fs::read_to_string(path).unwrap_or_default());
    let mut new: Vec<u64> = Vec::new();
    for &h in programs {
        if !known.contains(&h) && !new.contains(&h) {
            new.push(h);
        }
    }
    if new.is_empty() {
        return;
    }
    let text: String = new.iter().map(|h| format!("{h:016x}\n")).collect();
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()));
    let names = new.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(",");
    match written {
        Ok(()) => tracing::error!(
            programs = %names,
            "device removal: the pixel programs of the stopped commands are noted; the next start translates them in the safer form ({LEARNED_FILE})"
        ),
        Err(e) => tracing::warn!(programs = %names, "device removal: the pixel programs could not be noted: {e}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMeta {
    pub(crate) used: Vec<UsedResource>,
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) stores_images: bool,
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) depth_first: bool,
    pub(crate) builder_spilled: bool,
}

pub(crate) fn native_meta(programs: &[NativeProgram]) -> NativeMeta {
    let (mut stores, mut stores_by_address, mut stores_images) = if programs.is_empty() {
        (true, true, true)
    } else {
        (false, false, false)
    };
    for p in programs {
        if stores && stores_by_address && stores_images {
            break;
        }
        let (s, a, i) = crate::pipeline::store_flags(p);
        stores |= s;
        stores_by_address |= a;
        stores_images |= i;
    }
    let threads = programs.iter().find_map(|p| match p.io {
        leila_shader::native::StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let depth_first = programs.iter().any(|p| {
        matches!(
            (p.stage, &p.io),
            (HwStage::Ps, leila_shader::native::StageIo::Ps { db_shader_control, .. })
                if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0
        )
    });
    let used = programs
        .iter()
        .find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))
        .map(|p| p.used.clone())
        .unwrap_or_default();
    let builder_spilled = programs.iter().any(leila_shader::spill::is_spilled);
    NativeMeta {
        used,
        stores,
        stores_by_address,
        stores_images,
        threads,
        depth_first,
        builder_spilled,
    }
}

fn meta_for(container: &[u8]) -> NativeMeta {
    let programs = Container::parse(container)
        .ok()
        .and_then(|c| match c.part(FourCC::DXIL) {
            Some(part) => Some(leila_shader::native_programs(part.data).ok()?),
            None => Some(Vec::new()),
        })
        .unwrap_or_default();
    native_meta(&programs)
}

pub fn host_shader(container: &[u8]) -> Result<(HostShader, NativeMeta), String> {
    translation(container, "shader.dxil", |c, meta| {
        let shader = leila_shader::emit::translate(c).map_err(|e| e.to_string())?;
        Ok((shader, meta))
    })
}

pub(crate) fn host_shader_roots(container: &[u8]) -> Result<(HostShader, NativeMeta), String> {
    if leila_shader::emit::promote::enabled() {
        return translation(container, "shader-promote.dxil", |c, meta| {
            let shader = leila_shader::emit::promote::planned(|| leila_shader::emit::translate(c))
                .map_err(|e| e.to_string())?;
            Ok((shader, meta))
        });
    }
    translation(container, "shader-root-srv.dxil", |c, meta| {
        let shader = leila_shader::emit::root_srv::translate(c).map_err(|e| e.to_string())?;
        Ok((shader, meta))
    })
}

#[test]
fn root_view_metadata_survives_the_shader_cache() {
    use leila_shader::emit::root_srv;
    let mut shader = leila_shader::emit::host::stub_ps();
    shader.root_srvs = vec![root_srv::FIRST, leila_shader::emit::SLOT_TABLES];
    shader.user_data = vec![UserData { index: 4, root: RootType::Other(0x110), slot: 2, dword: 8 }];
    shader.constant_reads = vec![(2, 8, 260, 0)];
    let meta = NativeMeta {
        used: vec![
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 1,
                lower_bound: 2,
                stride: 16,
                dwords: 4,
                user_data: 3,
                slot: 5,
            },
            UsedResource {
                kind: ResourceType::Other(9),
                root: RootType::Other(7),
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 9,
            },
        ],
        stores: true,
        stores_by_address: false,
        stores_images: true,
        threads: Some([64, 1, 1]),
        depth_first: true,
        builder_spilled: true,
    };
    let (restored, restored_meta) = decode_entry(&encode_entry(&shader, &meta)).unwrap();
    assert_eq!(shader, restored);
    assert_eq!(meta, restored_meta);
    assert_eq!(root_srv::size_index(&restored.user_data[0]), Some(0));
    assert_eq!(crate::root_srv::reads(&restored).len(), 1);
}
#[cfg(test)]
mod learned_file_tests {
    use super::parse_learned;

    #[test]
    fn learned_file_takes_sixteen_hex_digits_a_line() {
        assert_eq!(
            parse_learned("0123456789abcdef\n\nnothex\n1234\n FEDCBA9876543210 \n"),
            vec![0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210]
        );
        assert!(parse_learned("").is_empty());
        assert!(parse_learned("0123456789abcde\n").is_empty());
    }
}

pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<(HostShader, NativeMeta), String> {
    translation(container, "shader-quad-mask.dxil", |c, meta| {
        let shader = leila_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string())?;
        Ok((shader, meta))
    })
}

pub(crate) fn host_shader_conservative(container: &[u8]) -> Result<HostShader, String> {
    translation(container, "shader-conservative.dxil", |c, meta| {
        let shader = leila_shader::emit::translate_conservative(c).map_err(|e| e.to_string())?;
        Ok((shader, meta))
    })
    .map(|(shader, _meta)| shader)
}

pub(crate) fn host_shader_lean(
    container: &[u8],
    direct: bool,
    form: leila_shader::emit::lean::Form<'_>,
) -> Result<(HostShader, NativeMeta), String> {
    use leila_shader::emit::{lean::Form, promote, root_srv, translate};
    let promoted = direct && promote::enabled();
    let mut more = vec![2, u8::from(direct), u8::from(promoted)];
    more.extend(form.key());
    let id = if matches!(form, Form::Mesh(..)) { "shader-lean-mesh.dxil" } else { "shader-lean-pixel.dxil" };
    translation_of(container, id, &more, |c, meta| {
        let plain = || translate(c);
        let made = || match (direct, promoted) {
            (true, true) => promote::planned(plain).or_else(|_| translate(c)),
            (true, false) => root_srv::translate(c).or_else(|_| translate(c)),
            _ => translate(c),
        };
        Ok((form.run(made).map_err(|e| e.to_string())?, meta))
    })
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8], NativeMeta) -> Result<(HostShader, NativeMeta), String> + Send + Sync,
) -> Result<(HostShader, NativeMeta), String> {
    translation_of(container, id, &[], translate)
}

fn translation_of(
    container: &[u8],
    id: &'static str,
    more: &[u8],
    translate: impl Fn(&[u8], NativeMeta) -> Result<(HostShader, NativeMeta), String> + Send + Sync,
) -> Result<(HostShader, NativeMeta), String> {
    match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build(),
            older_builds(),
            leila_shader::emit::host_uses_wave32(),
            leila_shader::emit::differs_by_diagnostics(container),
            &with_more(leila_shader::emit::rules_for(container), more),
            container,
            translate,
        ),
        None => {
            let meta = meta_for(container);
            translate(container, meta)
        }
    }
}

fn with_more(rules: [u8; 32], more: &[u8]) -> [u8; 32] {
    if more.is_empty() {
        return rules;
    }
    let mut h = blake3::Hasher::new();
    h.update(&rules);
    h.update(more);
    *h.finalize().as_bytes()
}

#[test]
fn a_key_moves_only_with_more() {
    assert_eq!(with_more([7; 32], &[]), [7; 32]);
    assert_ne!(with_more([7; 32], &[1]), [7; 32]);
    assert_ne!(with_more([7; 32], &[1]), with_more([7; 32], &[1, 0]));
}

struct Translate<F, O> {
    id: &'static str,
    translate: F,
    older: O,
    ran: AtomicBool,
}

impl<F, O> Converter for Translate<F, O>
where
    F: Fn(&[u8], NativeMeta) -> Result<(HostShader, NativeMeta), String> + Send + Sync,
    O: Fn(&dyn Converter, &[u8]) -> Option<Vec<u8>> + Send + Sync,
{
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        2
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        if let Some(entry) = (self.older)(self, input) {
            return Ok(entry);
        }
        self.ran.store(true, Ordering::Relaxed);
        let meta = meta_for(input);
        let (shader, meta) = (self.translate)(input, meta).map_err(anyhow::Error::msg)?;
        let _zone = leila_tracy::zone!("shader cache: encode");
        Ok(encode_entry(&shader, &meta))
    }
}

fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    older: &[[u8; 32]],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8], NativeMeta) -> Result<(HostShader, NativeMeta), String> + Send + Sync,
) -> Result<(HostShader, NativeMeta), String> {
    let wave = [u8::from(wave32)];
    let diag = [u8::from(diagnostics)];
    let learned = [u8::from(leila_shader::emit::learned_takes(container))];
    let prefix: [&[u8]; 5] = [build, &wave, &diag, rules, &learned];
    let converter = Translate {
        id,
        translate,
        older: |converter: &dyn Converter, input: &[u8]| {
            older.iter().find_map(|build| {
                let parts: [&[u8]; 6] = [build, &wave, &diag, rules, &learned, input];
                let at = cache.path_for(&leila_pipeline::CacheKey::from_parts(converter, &parts));
                std::fs::read(at).ok().filter(|bytes| decode_entry(bytes).is_some())
            })
        },
        ran: AtomicBool::new(false),
    };
    let packed_at = cache.path_for(&leila_pipeline::CacheKey::from_parts(
        &converter,
        &[build, &wave, &diag, rules, &learned, container],
    ));
    if let Some(entry) = crate::pipeline::readpack::get(&packed_at).and_then(|b| decode_entry(&b)) {
        HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(entry);
    }
    for _ in 0..2 {
        let path = cache
            .get_or_convert_parts(&converter, &prefix, container)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = leila_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| {
                let entry = decode_entry(&b)?;
                crate::pipeline::readpack::note(&path, &b);
                Some(entry)
            })
        };
        if let Some(entry) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(entry);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    let meta = meta_for(container);
    (converter.translate)(container, meta)
}

const MAGIC: &[u8; 4] = b"VSH2";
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

fn resource_code(k: ResourceType) -> u32 {
    match k {
        ResourceType::Srv => 0,
        ResourceType::Sampler => 1,
        ResourceType::Cbv => 2,
        ResourceType::Uav => 3,
        ResourceType::Other(x) => 4 + u32::from(x),
    }
}

fn resource_type(code: u32) -> Option<ResourceType> {
    match code {
        0 => Some(ResourceType::Srv),
        1 => Some(ResourceType::Sampler),
        2 => Some(ResourceType::Cbv),
        3 => Some(ResourceType::Uav),
        x => Some(ResourceType::Other(u8::try_from(x - 4).ok()?)),
    }
}

fn encode_entry(s: &HostShader, m: &NativeMeta) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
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
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    word(&mut out, m.used.len() as u32);
    for u in &m.used {
        for v in [
            resource_code(u.kind),
            root_code(u.root),
            u.table_offset_dwords,
            u.lower_bound,
            u.stride,
            u32::from(u.dwords),
            u32::from(u.user_data),
            u32::from(u.slot),
        ] {
            word(&mut out, v);
        }
    }
    let flags = u32::from(m.stores)
        | u32::from(m.stores_by_address) << 1
        | u32::from(m.stores_images) << 2
        | u32::from(m.depth_first) << 3
        | u32::from(m.builder_spilled) << 4;
    word(&mut out, flags);
    match m.threads {
        None => word(&mut out, 0),
        Some(t) => {
            word(&mut out, 1);
            for v in t {
                word(&mut out, v);
            }
        }
    }
    out
}

fn decode_entry(bytes: &[u8]) -> Option<(HostShader, NativeMeta)> {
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
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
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
    let n = r.word()? as usize;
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
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut used = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        used.push(UsedResource {
            kind: resource_type(r.word()?)?,
            root: root_type(r.word()?),
            table_offset_dwords: r.word()?,
            lower_bound: r.word()?,
            stride: r.word()?,
            dwords: u8::try_from(r.word()?).ok()?,
            user_data: u8::try_from(r.word()?).ok()?,
            slot: u8::try_from(r.word()?).ok()?,
        });
    }
    let flags = r.word()?;
    if flags & !0x1f != 0 {
        return None;
    }
    let threads = match r.word()? {
        0 => None,
        1 => Some([r.word()?, r.word()?, r.word()?]),
        _ => return None,
    };
    let meta = NativeMeta {
        used,
        stores: flags & 1 != 0,
        stores_by_address: flags & 2 != 0,
        stores_images: flags & 4 != 0,
        depth_first: flags & 8 != 0,
        builder_spilled: flags & 16 != 0,
        threads,
    };
    r.0.is_empty().then_some((
        HostShader {
            stage,
            dxil,
            user_data,
            samplers,
            static_samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
            root_indexed_views,
            half_views,
            half_accesses,
            lds_meetings,
            constant_reads,
            slot_views,
        },
        meta,
    ))
}

#[cfg(test)]
#[path = "../../Shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use leila_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("leila-shader-boundary-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        cached(
            cache,
            "shader.dxil",
            build,
            &[],
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            move |bytes, meta| {
                let shader = translate(bytes)?;
                Ok((shader, meta))
            },
        )
        .expect("load shader translation")
        .0
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

#[cfg(test)]
#[test]
fn scoped_rules_invalidation_preserves_unaffected_cache_entries() {
    use std::sync::atomic::AtomicUsize;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("leila-shader-scoped-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open scoped cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    };

    let build_digest = [0xAAu8; 32];
    let containers: [&[u8]; 4] = [
        b"bucket-rayquery",
        b"bucket-alike",
        b"bucket-own-bits",
        b"bucket-plain",
    ];
    let base_rules: [[u8; 32]; 4] = [[1u8; 32], [2u8; 32], [3u8; 32], [0u8; 32]];

    let run_pass = |rules: &[[u8; 32]; 4]| -> usize {
        let misses = AtomicUsize::new(0);
        for (i, &c) in containers.iter().enumerate() {
            let tag = i as u8;
            let (got, _meta) = cached(&cache, "shader.dxil", &build_digest, &[], true, false, &rules[i], c, |_, meta| {
                misses.fetch_add(1, Ordering::Relaxed);
                Ok((stub(tag), meta))
            })
            .expect("cached lookup");
            assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
        }
        misses.load(Ordering::Relaxed)
    };

    assert_eq!(run_pass(&base_rules), 4);
    assert_eq!(run_pass(&base_rules), 0);

    for bucket in 0..3 {
        let mut mutated = base_rules;
        mutated[bucket][0] ^= 0xFF;
        assert_eq!(run_pass(&mutated), 1, "bucket {bucket} flip must miss exactly 1 entry");
        assert_eq!(run_pass(&mutated), 0);
    }

    assert_eq!(run_pass(&base_rules), 0);
    std::fs::remove_dir_all(dir).expect("remove test scoped cache");
}

#[cfg(test)]
mod rule_switch_tests {
    use super::build_hashes_switch;

    #[test]
    fn rule_scoped_switches_are_not_in_the_global_build_key() {
        for &name in leila_shader::RULE_SWITCHES {
            assert!(leila_shader::SWITCHES.contains(&name), "{name} not in SWITCHES");
            assert!(!build_hashes_switch(name), "{name} still hashed globally");
        }
        for &name in leila_shader::SWITCHES {
            if !leila_shader::RULE_SWITCHES.contains(&name) {
                assert!(build_hashes_switch(name), "{name} must stay in the build key");
            }
        }
        assert!(!build_hashes_switch("LEILA_SSR_WAVEWIDE"));
        assert!(build_hashes_switch("LEILA_WHOLE_QUAD_READS"));
    }
}
fn hash_switches(
    add: &mut dyn FnMut(&[u8]),
    value_of: impl Fn(&str) -> Option<std::ffi::OsString>,
    valued: &dyn Fn(&str) -> bool,
) {
    for name in leila_shader::SWITCHES {
        if !build_hashes_switch(name) {
            continue;
        }
        add(name.as_bytes());
        add(b"=");
        if (!leila_shader::NAME_KEYED_SWITCHES.contains(name) || valued(name))
            && let Some(value) = value_of(name)
        {
            add(value.as_encoded_bytes());
        }
        add(&[0]);
    }
}

#[cfg(test)]
mod name_keyed_switch_tests {
    use super::{build_hashes_switch, hash_switches};

    type Set = [(&'static str, &'static str)];

    fn value(set: &Set, name: &str) -> Option<std::ffi::OsString> {
        set.iter().find(|s| s.0 == name).map(|s| s.1.into())
    }

    fn key(set: &Set) -> [u8; 32] {
        let mut hash = blake3::Hasher::new();
        hash_switches(&mut |b| drop(hash.update(b)), |name| value(set, name), &|_| false);
        *hash.finalize().as_bytes()
    }

    fn key_before(set: &Set) -> [u8; 32] {
        let mut hash = blake3::Hasher::new();
        for name in leila_shader::SWITCHES {
            if !build_hashes_switch(name) {
                continue;
            }
            hash.update(name.as_bytes());
            hash.update(b"=");
            if let Some(value) = value(set, name) {
                hash.update(value.as_encoded_bytes());
            }
            hash.update(&[0]);
        }
        *hash.finalize().as_bytes()
    }

    #[test]
    fn a_name_keyed_switch_leaves_the_build_key_as_it_was() {
        let off = key(&[]);
        assert_eq!(off, key_before(&[]));
        for &name in leila_shader::NAME_KEYED_SWITCHES {
            for value in ["1", "on", "0", ""] {
                assert_eq!(key(&[(name, value)]), off, "{name}={value}");
            }
            assert_ne!(key_before(&[(name, "1")]), off, "{name}");
        }
    }

    #[test]
    fn every_other_switch_is_keyed_as_before() {
        for &name in leila_shader::SWITCHES {
            if leila_shader::NAME_KEYED_SWITCHES.contains(&name) {
                continue;
            }
            let set = [(name, "1")];
            assert_eq!(key(&set), key_before(&set), "{name}");
            assert_eq!(key(&set) != key(&[]), build_hashes_switch(name), "{name}");
        }
    }
}

#[cfg(test)]
#[test]
fn an_older_builds_entry_is_taken_over_without_a_translation() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("leila-shader-older-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open cache");
    let made = AtomicU64::new(0);
    let ask = |build: u8, older: &[[u8; 32]], rules: u8| {
        cached(&cache, "shader.dxil", &[build; 32], older, true, false, &[rules; 32], b"program", |_, meta| {
            made.fetch_add(1, Ordering::Relaxed);
            Ok((leila_shader::emit::host::stub_ps(), meta))
        })
        .expect("cached lookup")
        .0
    };
    let count = || made.load(Ordering::Relaxed);
    let first = ask(1, &[], 0);
    assert_eq!(count(), 1);
    assert_eq!(ask(2, &[[9; 32], [1; 32]], 0), first);
    assert_eq!(count(), 1, "taken over");
    assert_eq!(ask(2, &[], 0), first);
    assert_eq!(count(), 1, "kept under the current key");
    ask(2, &[[1; 32]], 5);
    assert_eq!(count(), 2, "other rules: translated");
    ask(3, &[], 0);
    assert_eq!(count(), 3, "another build: translated");
    std::fs::remove_dir_all(dir).expect("remove test cache");
}

#[cfg(test)]
#[test]
fn the_entries_are_written_as_before() {
    let shader = HostShader {
        stage: HwStage::Ps,
        dxil: vec![1, 2, 3],
        user_data: vec![UserData { index: 4, root: RootType::Other(0x110), slot: 2, dword: 8 }],
        samplers: vec![[5, 6, 7, 8]],
        static_samplers: vec![StaticSampler {
            filter: 9,
            address: [10, 11, 12],
            mip_lod_bias: 0.5,
            max_anisotropy: 13,
            comparison: 14,
            border: 15,
            min_lod: 1.5,
            max_lod: 2.5,
        }],
        root_cbvs: vec![16],
        root_srvs: vec![17, 18],
        root_uavs: vec![19],
        root_indexed_views: vec![RootIndexedView {
            table_slot: 20,
            constant_slot: 21,
            constant_dword: 22,
            byte_offset: 23,
            shift: 24,
        }],
        half_views: vec![(25, 26)],
        half_accesses: 27,
        lds_meetings: [28, 29],
        constant_reads: vec![(30, 31, 32, 33)],
        slot_views: vec![(34, 35)],
    };
    let meta = NativeMeta {
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 36,
            lower_bound: 37,
            stride: 38,
            dwords: 39,
            user_data: 40,
            slot: 41,
        }],
        stores: true,
        stores_by_address: false,
        stores_images: true,
        threads: Some([42, 43, 44]),
        depth_first: true,
        builder_spilled: false,
    };
    let entry = encode_entry(&shader, &meta);
    assert_eq!(blake3::hash(&entry).to_hex().as_str(), "c202322f08e7393788d593134ca8a8572b34ea56161151a6dd7146d48622302a");
    assert_eq!(decode_entry(&entry), Some((shader, meta)));
}
