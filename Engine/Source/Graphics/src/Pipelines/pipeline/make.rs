use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use blake3::hazmat::{ChainingValue, HasherExt, Mode, left_subtree_len, merge_subtrees_non_root, merge_subtrees_root};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

const NO_DROPPED_FRAME: u64 = u64::MAX;

pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Arc<GraphicsState>>,
    queue_state: AtomicU8,
    maker: AtomicU32,
    made: OnceLock<Option<HostPipeline>>,
    key: String,
    asked: AtomicU64,
    warmed: AtomicBool,
    world: AtomicBool,
    listed: AtomicBool,
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    dropped_frame: AtomicU64,
    base: Option<Arc<Pending>>,
    first: AtomicBool,
}

unsafe impl Send for Pending {}
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>) -> Pending {
        let key = key_of(shaders.iter().map(|s| (s.stage, s.hash.as_str())), graphics.as_deref());
        Self::with_key(shaders, graphics, key)
    }

    pub(crate) fn new_described(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Arc<GraphicsState>>,
        described: Option<&Described>,
    ) -> Pending {
        let named = shaders.iter().map(|s| (s.stage, s.hash.as_str()));
        let key = match described {
            Some(described) => described.key(named),
            None => key_of_described(named, ""),
        };
        Self::with_key(shaders, graphics, key)
    }

    fn with_key(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>, key: String) -> Pending {
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: OnceLock::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            listed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_frame: AtomicU64::new(NO_DROPPED_FRAME),
            base: None,
            first: AtomicBool::new(false),
        }
    }

    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: OnceLock::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            listed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_frame: AtomicU64::new(NO_DROPPED_FRAME),
            base: Some(base.clone()),
            first: AtomicBool::new(false),
        }
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    pub(super) fn shader_hashes(&self) -> Vec<String> {
        self.shaders.iter().map(|s| s.hash.clone()).collect()
    }

    fn is_mesh(&self) -> bool {
        self.shaders.iter().any(|s| s.stage == "mesh")
    }

    fn make(&self, worker_cpu: Option<usize>) {
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        let _ = worker_cpu;
        if self.made.get().is_some() {
            return;
        }
        let why = left_out(&self.shaders).or_else(|| {
            super::compiler_guard::left_out(&self.key)
                .then_some("the driver's compiler crashed making it in an earlier run")
        });
        if let Some(why) = why {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            let _ = self.made.set(None);
            self.announce();
            return;
        }
        let host = || {
            #[cfg(all(windows, target_arch = "x86_64"))]
            let _affinity = worker_cpu.and_then(|cpu| {
                crate::affinity::pin(cpu, holding_input(), self.asked.load(Ordering::Relaxed))
            });
            match &self.base {
                None => HostPipeline::new(&self.shaders, self.graphics.as_ref(), false),
                Some(base) => {
                    let made = HostPipeline::new(&self.shaders, base.graphics.as_ref(), true);
                    if let Some(p) = &made {
                        tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                        #[cfg(feature = "diagnostics")]
                        crate::draw::quad_variant_made(p.quad_stage);
                    }
                    made
                }
            }
        };
        let compute = self.computes();
        let keep_drawn = !compute && keep_drawn_pipeline(&self.key);
        if !compute && self.base.is_some() {
            ensure_drawn_guards_sampled();
        }
        let keep_quad = !compute
            && keeps_quad_variant(
                self.base.is_some(),
                DRAWN_COMMIT_LOW.load(Ordering::Relaxed),
                DRAWN_VRAM_LOW.load(Ordering::Relaxed),
            );
        let world = !compute
            && kept_under_commit_guard(self.world.load(Ordering::Relaxed), DRAWN_COMMIT_LOW.load(Ordering::Relaxed));
        let keep_resident =
            (if compute {
                !keep_compute_unused() || super::created::dispatched_before(&self.key)
            } else {
                !release_undrawn()
                    || self.base.is_some()
                    || !self.listed.load(Ordering::Relaxed)
                    || drawn_before(&self.key)
            })
                || keep_quad
                || keep_graphics_pipelines()
                || keep_drawn
                || world;
        let warming = self.needs_blob_only(keep_resident);
        let expected = if warming { super::manifest::expected(&self.key) } else { None };
        let decision = super::manifest::warm_decision(
            super::manifest::mode(),
            warming,
            expected.is_some(),
            expected.as_deref().is_some_and(|name| {
                if release_undrawn() { super::blobs::on_disk(name) } else { super::blobs::folder_there() }
            }),
        );
        let unstored = std::cell::Cell::new(false);
        let skip = decision == super::manifest::Warm::Skip;
        let warmed = warm_or_make(
            skip,
            || {
                forget_described();
                let (made, passed) = super::blobs::unless_on_disk(warming, host);
                let name = super::blobs::take_last_name();
                if warming && !compute && release_undrawn() && made.is_some() {
                    let stored = name.as_deref().is_some_and(super::blobs::on_disk);
                    unstored.set(keeps_unstored(stored, super::blobs::writes_failed()));
                }
                let checked = match (decision, expected.as_deref()) {
                    (super::manifest::Warm::Verify, Some(expected)) => {
                        super::manifest::verified(&self.key, expected, name.as_deref())
                    }
                    _ => true,
                };
                if made.is_some() || passed {
                    super::manifest::note(&self.key, name, super::samplers::take_run_own());
                } else if !checked {
                    super::manifest::forget(&self.key);
                }
                (made, passed)
            },
            || self.release_if_unasked(keep_resident),
            || {
                forget_described();
                let made = host();
                if made.is_some() {
                    let name = super::blobs::take_last_name();
                    super::manifest::note(&self.key, name, super::samplers::take_run_own());
                }
                made
            },
        );
        let (passed_over, skipped) = passed_over_counted(skip, warmed.is_none());
        if passed_over {
            super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
        }
        if skipped {
            super::manifest::SKIPPED.fetch_add(1, Ordering::Relaxed);
        }
        let Some(made) = warmed else {
            self.announce();
            return;
        };
        if let Some(p) = made.as_ref() {
            if warm_mesh_wanted(p.mesh, WORKER_THREAD.get(), holding_input(), mesh_warm()) {
                warm_mesh(p);
            }
        }
        if made.is_none() || !self.release_if_unasked(keep_resident || unstored.get()) {
            if world && made.is_some() {
                WORLD_LOAD_KEPT.fetch_add(1, Ordering::Relaxed);
            }
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            let prev = kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            if (keep_drawn || keep_quad || world) && made.is_some() && (prev + 1).is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE) {
                refresh_drawn_guards();
            }
            let _ = self.made.set(made);
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        self.announce();
        if let Some(p) = peek(self) && let Some(fallback) = &p.table_fallback {
            fallback.prepare_stock(p);
            if WORKER_THREAD.get() && super::host::fallback_ahead() {
                let dispatched = compute && super::blobs::dir().is_some() && super::created::dispatched_before(&self.key);
                if super::host::misses_often(self.shaders.iter().map(|s| (s.stage, s.hash.as_str())), dispatched) {
                    fallback.prepare_table(p);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    fn announce(&self) {
        let shard = done_of(self);
        let _held = shard.lock.lock().unwrap_or_else(|e| e.into_inner());
        shard.done.notify_all();
    }

    pub(super) fn release_if_unasked(&self, keep_resident: bool) -> bool {
        if keep_resident {
            return false;
        }
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if self.asked.load(Ordering::Relaxed) != u64::MAX {
            return false;
        }
        self.warmed.store(true, Ordering::Relaxed);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        true
    }

    pub(super) fn needs_blob_only(&self, keep_resident: bool) -> bool {
        !keep_resident && self.asked.load(Ordering::Relaxed) == u64::MAX
    }

    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    fn first_lane(&self) -> bool {
        if self.computes() {
            let dispatched = dispatched_list();
            dispatched.is_empty() || dispatched.contains(&self.key)
        } else {
            drawn_list().contains(&self.key)
        }
    }

    fn stage_keys(&self) -> impl Iterator<Item = usize> + '_ {
        let quad = self.base.is_some();
        self.shaders
            .iter()
            .map(move |s| Arc::as_ptr(s) as usize | usize::from(quad && s.stage == "pixel"))
    }

    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
            || (self.shaders.iter().any(|s| s.shadow) && shadow_wait())
    }

    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

pub(crate) fn shadow_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_SHADOW_WAIT")
            .is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes"));
        if on {
            tracing::info!("pipelines: shadow draws wait for their pipeline (LEILA_SHADOW_WAIT)");
        }
        on
    })
}

pub(crate) fn key_of_described<'a>(
    shaders: impl Iterator<Item = (&'a str, &'a str)>,
    described: &str,
) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(described.as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

pub(crate) struct Described {
    text: String,
    tails: RefCell<Vec<(usize, Vec<ChainingValue>)>>,
}

impl Described {
    pub(crate) fn new(text: String) -> Described {
        Described { text, tails: RefCell::new(Vec::new()) }
    }

    pub(crate) fn key<'a>(&self, shaders: impl Iterator<Item = (&'a str, &'a str)> + Clone) -> String {
        let text = self.text.as_bytes();
        let names: usize = shaders.clone().map(|(stage, hash)| stage.len() + hash.len()).sum();
        if names >= blake3::CHUNK_LEN || names + text.len() <= blake3::CHUNK_LEN {
            return key_of_described(shaders, &self.text);
        }
        let mut tails = self.tails.borrow_mut();
        let at = tails.iter().position(|(n, _)| *n == names).unwrap_or_else(|| {
            tails.push((names, right_subtrees(names, text)));
            tails.len() - 1
        });
        let mut first = blake3::Hasher::new();
        for (stage, hash) in shaders {
            first.update(stage.as_bytes());
            first.update(hash.as_bytes());
        }
        first.update(&text[..blake3::CHUNK_LEN - names]);
        let mut left = first.finalize_non_root();
        let (root, below) = tails[at].1.split_first().expect("more than one chunk");
        for right in below.iter().rev() {
            left = merge_subtrees_non_root(&left, right, Mode::Hash);
        }
        merge_subtrees_root(&left, root, Mode::Hash).to_hex()[..32].to_owned()
    }
}

fn right_subtrees(names: usize, text: &[u8]) -> Vec<ChainingValue> {
    let mut rights = Vec::new();
    let mut len = names + text.len();
    while len > blake3::CHUNK_LEN {
        let left = left_subtree_len(len as u64) as usize;
        let mut right = blake3::Hasher::new();
        right.set_input_offset(left as u64);
        right.update(&text[left - names..len - names]);
        rights.push(right.finalize_non_root());
        len = left;
    }
    rights
}

pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let described = graphics.map(GraphicsState::describe);
    key_of_described(shaders, described.unwrap_or(""))
}

pub(super) fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

pub(crate) fn unmade(p: &Pending) -> Option<bool> {
    match p.made.get() {
        Some(Some(_)) => None,
        Some(None) => Some(true),
        None => Some(false),
    }
}

pub(crate) fn programs(p: &Pending) -> String {
    let named: Vec<String> = p
        .shaders
        .iter()
        .map(|s| {
            let failed = if matches!(s.translated.get(), Some(None)) { " (does not translate)" } else { "" };
            format!("{} {}{failed}", s.stage, s.hash)
        })
        .collect();
    named.join(", ")
}

#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

static KEEP_GRAPHICS_PIPELINES: OnceLock<bool> = OnceLock::new();

const STARTUP_COMMIT_HEADROOM_BYTES: u64 = 64 << 30;
const LOW_COMMIT_HEADROOM_BYTES: u64 = 8 << 30;
const DRAWN_LOW_COMMIT_HEADROOM_BYTES: u64 = 4 << 30;
const DRAWN_RESUME_COMMIT_HEADROOM_BYTES: u64 = 6 << 30;
const DRAWN_COMMIT_CHECK_STRIDE: u64 = 64;
const COMMIT_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

static DRAWN_COMMIT_LOW: AtomicBool = AtomicBool::new(false);
static DRAWN_COMMIT_WARNED: AtomicBool = AtomicBool::new(false);

fn parse_keep_drawn_pipelines(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn keep_drawn_pipelines_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let preload = preload_asked(std::env::var("LEILA_PRELOAD").ok().as_deref());
        !preload && parse_keep_drawn_pipelines(std::env::var("LEILA_KEEP_DRAWN_PIPELINES").ok().as_deref())
    })
}

fn parse_keep_compute(value: Option<&str>) -> bool {
    let said = value.unwrap_or("").trim().to_ascii_lowercase();
    matches!(said.as_str(), "1" | "on" | "true" | "yes" | "unused")
}

fn keep_compute_unused() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let preload = preload_asked(std::env::var("LEILA_PRELOAD").ok().as_deref());
        let on = !preload && parse_keep_compute(std::env::var("LEILA_KEEP_COMPUTE").ok().as_deref());
        if on {
            tracing::info!(
                "pipelines: compute pipelines dispatches of earlier runs never asked for are released once made for their blob (LEILA_KEEP_COMPUTE)"
            );
        }
        on
    })
}

const RELEASE_UNDRAWN_MIN: usize = 1000;

fn releases_undrawn(drawn: usize, found: usize) -> bool {
    drawn >= RELEASE_UNDRAWN_MIN && found * 4 >= drawn * 3
}

fn release_undrawn_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !leila_core::switch::off("LEILA_RELEASE_UNDRAWN"))
}

static RELEASE_UNDRAWN: AtomicBool = AtomicBool::new(false);
static DRAWN_CREATED: AtomicU64 = AtomicU64::new(0);

fn release_undrawn() -> bool {
    RELEASE_UNDRAWN.load(Ordering::Relaxed)
}

fn settle_release_undrawn(found: usize) {
    if !release_undrawn_asked() {
        return;
    }
    let drawn = drawn_list().len();
    let on = releases_undrawn(drawn, found);
    RELEASE_UNDRAWN.store(on, Ordering::Relaxed);
    tracing::info!(
        on,
        drawn,
        found,
        at_least = RELEASE_UNDRAWN_MIN,
        "pipelines: graphics pipelines no draw of earlier runs asked for are not kept in memory (LEILA_RELEASE_UNDRAWN)"
    );
}

fn waits_as_released(p: &Pending) -> bool {
    released_waits(release_undrawn(), p.warmed.load(Ordering::Relaxed), p.computes())
}

fn released_waits(on: bool, warmed: bool, compute: bool) -> bool {
    on && warmed && !compute
}

fn keeps_unstored(stored: bool, writes_failed: bool) -> bool {
    !stored || writes_failed
}

fn drawn_commit_headroom_low(headroom_bytes: u64) -> bool {
    headroom_bytes < DRAWN_LOW_COMMIT_HEADROOM_BYTES
}

fn physical_guard_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_physical_guard(std::env::var("LEILA_PIPELINE_PHYSICAL_GUARD").ok().as_deref()))
}

fn parse_physical_guard(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn drawn_physical_headroom_low(available_bytes: u64, total_bytes: u64) -> bool {
    total_bytes != 0 && u128::from(available_bytes) * 8 < u128::from(total_bytes)
}

fn retain_built_graphics(
    guarded: bool,
    builds: &AtomicU64,
    low: &AtomicBool,
    refresh: impl FnOnce(),
) -> bool {
    if !guarded || low.load(Ordering::Relaxed) {
        return false;
    }
    let previous = builds.fetch_add(1, Ordering::Relaxed);
    if previous % DRAWN_COMMIT_CHECK_STRIDE == DRAWN_COMMIT_CHECK_STRIDE - 1 {
        refresh();
    }
    !low.load(Ordering::Relaxed)
}

fn commit_sample_wanted(keep_graphics: bool, keep_drawn: bool, paused: bool) -> bool {
    keep_graphics || keep_drawn || paused
}

fn drawn_commit_paused(paused: bool, headroom_bytes: u64) -> bool {
    match paused {
        true => headroom_bytes < DRAWN_RESUME_COMMIT_HEADROOM_BYTES,
        false => drawn_commit_headroom_low(headroom_bytes),
    }
}

fn retention_ram_floor_mb(value: Option<&str>) -> u64 {
    match value.map(str::trim) {
        None | Some("") => 0,
        Some(text) => text.parse::<u64>().map_or_else(
            |_| {
                tracing::warn!(value = text, "LEILA_RETENTION_RAM_FLOOR_MB is not a number of MiB; off");
                0
            },
            |mb| mb.min(1 << 20),
        ),
    }
}

fn retention_ram_floor() -> u64 {
    static FLOOR: OnceLock<u64> = OnceLock::new();
    *FLOOR.get_or_init(|| {
        let value = std::env::var("LEILA_RETENTION_RAM_FLOOR_MB").ok();
        let mb = retention_ram_floor_mb(value.as_deref());
        if mb != 0 {
            tracing::info!(
                floor_mib = mb,
                "pipelines: retention paused while available physical RAM is under this floor (LEILA_RETENTION_RAM_FLOOR_MB)"
            );
        }
        mb
    })
}

fn retention_ram_low(paused: bool, avail: Option<u64>, floor_mb: u64) -> bool {
    if floor_mb == 0 {
        return false;
    }
    let Some(avail) = avail else { return paused };
    let floor = floor_mb.saturating_mul(1 << 20);
    let threshold = if paused { floor.saturating_add(floor / 2) } else { floor };
    avail < threshold
}

fn refresh_drawn_commit_guard() {
    let _one = GUARD_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    apply_drawn_commit_guard(SystemCommit::sample().as_ref());
}

static GUARD_REFRESH: Mutex<()> = Mutex::new(());

fn drawn_vram_guard_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LEILA_DRAWN_VRAM_GUARD")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

fn drawn_vram_pressure(used: u64, target: u64) -> bool {
    used >= target
}

fn drawn_vram_guard_trips(figures: Option<crate::cardmem::Figures>) -> bool {
    figures.is_some_and(|f| f.budget != 0 && drawn_vram_pressure(f.used, f.target()))
}

static DRAWN_VRAM_LOW: AtomicBool = AtomicBool::new(false);

fn refresh_drawn_vram_guard() {
    if !drawn_vram_guard_enabled() || DRAWN_VRAM_LOW.load(Ordering::Relaxed) {
        return;
    }
    static WARNED: AtomicBool = AtomicBool::new(false);
    static UNKNOWN_WARNED: AtomicBool = AtomicBool::new(false);
    match crate::cardmem::figures() {
        Some(f) if f.budget != 0 => {
            if drawn_vram_guard_trips(Some(f)) {
                DRAWN_VRAM_LOW.store(true, Ordering::Relaxed);
                if !WARNED.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        used_mib = f.used >> 20,
                        budget_mib = f.budget >> 20,
                        target_mib = f.target() >> 20,
                        "pipelines: the card's memory reached the layer's target; pausing drawn-pipeline and quad mask variant retention for the rest of this launch (those held stay; LEILA_DRAWN_VRAM_GUARD)"
                    );
                }
            }
        }
        _ => {
            if !UNKNOWN_WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "pipelines: the card's memory could not be read; drawn-pipeline and quad mask variant retention continues without a VRAM guard until figures are available"
                );
            }
        }
    }
}

fn refresh_drawn_guards() {
    refresh_drawn_commit_guard();
    refresh_drawn_vram_guard();
}

fn ensure_drawn_guards_sampled() {
    static SAMPLED: std::sync::Once = std::sync::Once::new();
    SAMPLED.call_once(refresh_drawn_guards);
}

fn apply_drawn_commit_guard(commit: Option<&SystemCommit>) {
    let was = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
    let floor_mb = retention_ram_floor();
    let avail = if floor_mb != 0 { crate::host::available_physical_ram() } else { None };
    if commit.is_none() && avail.is_none() {
        return;
    }
    let commit_paused = commit.is_some_and(|c| drawn_commit_paused(was, c.headroom()));
    let physical_low = commit.is_some_and(|c| {
        physical_guard_enabled() && drawn_physical_headroom_low(c.physical_available, c.physical_total)
    });
    let ram_paused = retention_ram_low(was, avail, floor_mb);
    let paused = commit_paused || physical_low || ram_paused;
    if paused == was {
        return;
    }
    DRAWN_COMMIT_LOW.store(paused, Ordering::Relaxed);
    let (used, limit, growable, headroom, physical_available, physical_total) = commit.map_or(
        (0, 0, 0, 0, 0, 0),
        |c| (c.used, c.limit, c.growable(), c.headroom(), c.physical_available, c.physical_total),
    );
    if paused && !DRAWN_COMMIT_WARNED.swap(true, Ordering::Relaxed) {
        if ram_paused && !commit_paused && !physical_low {
            tracing::warn!(
                used_mib = used >> 20,
                limit_mib = limit >> 20,
                page_file_can_grow_mib = growable >> 20,
                headroom_mib = headroom >> 20,
                avail_phys_mib = avail.map(|b| b >> 20),
                ram_floor_mib = floor_mb,
                floor_mib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 20,
                resume_mib = DRAWN_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: available physical RAM fell below LEILA_RETENTION_RAM_FLOOR_MB; pausing drawn-pipeline and quad mask variant retention to avoid OOM until the guard clears"
            );
        } else if physical_low && !drawn_commit_headroom_low(headroom) {
            tracing::warn!(
                used_mib = used >> 20,
                limit_mib = limit >> 20,
                page_file_can_grow_mib = growable >> 20,
                headroom_mib = headroom >> 20,
                physical_available_mib = physical_available >> 20,
                physical_total_mib = physical_total >> 20,
                avail_phys_mib = avail.map(|b| b >> 20),
                ram_floor_mib = floor_mb,
                "pipelines: available physical RAM fell below one eighth of installed; pausing drawn-pipeline and quad mask variant retention to avoid paging or OOM (LEILA_PIPELINE_PHYSICAL_GUARD)"
            );
        } else {
            tracing::warn!(
                used_mib = used >> 20,
                limit_mib = limit >> 20,
                page_file_can_grow_mib = growable >> 20,
                headroom_mib = headroom >> 20,
                avail_phys_mib = avail.map(|b| b >> 20),
                ram_floor_mib = floor_mb,
                floor_mib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 20,
                resume_mib = DRAWN_RESUME_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom fell below 4 GiB; pausing drawn-pipeline and quad mask variant retention to avoid OOM until it is back to 6 GiB"
            );
        }
    } else {
        tracing::info!(
            used_mib = used >> 20,
            limit_mib = limit >> 20,
            headroom_mib = headroom >> 20,
            avail_phys_mib = avail.map(|b| b >> 20),
            "pipelines: drawn-pipeline and quad mask variant retention {}",
            if paused {
                "paused again (the guard is still below its floor)"
            } else {
                "resumed (Windows commit headroom back to 6 GiB or more and available RAM clear)"
            }
        );
    }
}

fn drawn_before(key: &str) -> bool {
    drawn_list().contains(key)
}

fn drawn_list() -> &'static HashSet<String> {
    static DRAWN: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN.get_or_init(|| {
        if !keep_drawn_pipelines_enabled() {
            return HashSet::new();
        }
        ensure_drawn_guards_sampled();
        let drawn = super::created::drawn();
        tracing::info!(
            count = drawn.len(),
            "pipelines: graphics pipelines draws asked for in earlier runs are kept resident (LEILA_KEEP_DRAWN_PIPELINES=0 to disable)"
        );
        drawn
    })
}

fn dispatched_list() -> &'static HashSet<String> {
    static DISPATCHED: OnceLock<HashSet<String>> = OnceLock::new();
    DISPATCHED.get_or_init(|| {
        if keep_drawn_pipelines_enabled() {
            super::created::dispatched()
        } else {
            HashSet::new()
        }
    })
}

fn hold_drawn() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LEILA_PIPELINE_HOLD").ok();
        if !parse_hold_drawn(asked.as_deref()) {
            if asked.is_some() {
                tracing::info!("pipelines: the title is held until every queued pipeline is made (LEILA_PIPELINE_HOLD=all)");
            }
            return false;
        }
        let drawn = drawn_list().len();
        if drawn < DRAWN_HOLD_MIN {
            tracing::warn!(
                drawn,
                needed = DRAWN_HOLD_MIN,
                keep_drawn = keep_drawn_pipelines_enabled(),
                "pipelines: LEILA_PIPELINE_HOLD=drawn, but the drawn list is too short; the title is held until every \
                 queued pipeline is made"
            );
            return false;
        }
        let dispatched = dispatched_list().len();
        tracing::info!(
            drawn,
            dispatched,
            every_compute_pipeline = dispatched == 0,
            background_workers = background_workers(),
            "pipelines: the title is held for the pipelines draws and dispatches of earlier runs asked for, the \
             rest is made after the hold in the background (LEILA_PIPELINE_HOLD=drawn)"
        );
        true
    })
}

const DRAWN_HOLD_MIN: usize = 200;

fn parse_hold_drawn(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("drawn"))
}

fn background_workers() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        parse_background_workers(std::env::var("LEILA_PIPELINE_BACKGROUND_THREADS").ok().as_deref())
    })
}

fn parse_background_workers(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).map_or(BACKGROUND_WORKERS, |n| n.clamp(1, 32))
}

const BACKGROUND_WORKERS: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Any,
    Foreground,
    Leave,
}

fn role(index: usize, workers: usize, background: usize) -> Role {
    if workers < 2 {
        return Role::Any;
    }
    match index {
        0 => Role::Foreground,
        i if i <= background => Role::Any,
        _ => Role::Leave,
    }
}

fn warm_or_make<T>(
    skip: bool,
    describe: impl FnOnce() -> (Option<T>, bool),
    release: impl FnOnce() -> bool,
    host: impl FnOnce() -> Option<T>,
) -> Option<Option<T>> {
    let (made, passed) = if skip { (None, true) } else { describe() };
    if !passed {
        return Some(made);
    }
    if release() {
        return None;
    }
    Some(host())
}

fn passed_over_counted(skip: bool, released: bool) -> (bool, bool) {
    (released, released && skip)
}

fn forget_described() {
    let _ = super::blobs::take_last_name();
    let _ = super::samplers::take_run_own();
}

fn keeps_quad_variant(is_quad_variant: bool, commit_low: bool, vram_low: bool) -> bool {
    is_quad_variant && !commit_low && !vram_low
}

fn kept_under_commit_guard(wanted: bool, commit_low: bool) -> bool {
    wanted && !commit_low
}

fn keep_drawn_pipeline(key: &str) -> bool {
    keep_drawn_pipelines_enabled()
        && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed)
        && !DRAWN_VRAM_LOW.load(Ordering::Relaxed)
        && drawn_before(key)
}

pub fn configure_graphics_pipeline_residency(keep: bool) {
    if KEEP_GRAPHICS_PIPELINES.set(keep).is_ok() {
        tracing::info!(keep_graphics_pipelines = keep, "pipelines: graphics pipeline residency");
        if keep {
            if let Some(commit) = SystemCommit::sample() {
                commit.report(STARTUP_COMMIT_HEADROOM_BYTES, "startup");
            } else {
                tracing::warn!("resident graphics pipelines: could not read Windows system commit");
            }
        }
    }
}

fn keep_graphics_pipelines() -> bool {
    KEEP_GRAPHICS_PIPELINES.get().copied().unwrap_or(false)
}

struct SystemCommit {
    used: u64,
    limit: u64,
    physical_available: u64,
    physical_total: u64,
    ceiling: u64,
}

#[derive(Clone, Copy, Debug)]
struct PageFile {
    size: u64,
    most: u64,
    volume_free: u64,
}

fn growth_of(files: &[(PageFile, char)]) -> u64 {
    let mut per_volume: Vec<(char, u64, u64)> = Vec::new();
    for &(f, volume) in files {
        let grows = f.most.saturating_sub(f.size);
        match per_volume.iter_mut().find(|v| v.0 == volume) {
            Some(v) => v.1 = v.1.saturating_add(grows),
            None => per_volume.push((volume, grows, f.volume_free)),
        }
    }
    per_volume.iter().fold(0u64, |sum, &(_, grows, free)| {
        sum.saturating_add(grows.min(free))
    })
}

fn page_file_volume(name: &str) -> Option<char> {
    let path = name.strip_prefix("\\??\\").unwrap_or(name);
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => {
            Some(letter.to_ascii_uppercase())
        }
        _ => None,
    }
}

fn commit_ceiling_cached(limit: u64) -> u64 {
    static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    cached(&LAST, Instant::now(), COMMIT_SAMPLE_INTERVAL, || {
        limit.saturating_add(page_file_growth())
    })
}

fn cached<T: Copy>(
    cell: &Mutex<Option<(Instant, T)>>,
    now: Instant,
    every: Duration,
    read: impl FnOnce() -> T,
) -> T {
    let mut last = cell.lock().unwrap_or_else(|e| e.into_inner());
    match *last {
        Some((at, value)) if now.saturating_duration_since(at) < every => value,
        _ => {
            let value = read();
            *last = Some((now, value));
            value
        }
    }
}

fn page_file_growth() -> u64 {
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }
    #[repr(C)]
    struct PageFileInformationEx {
        next_entry_offset: u32,
        total_size: u32,
        total_in_use: u32,
        peak_usage: u32,
        page_file_name: UnicodeString,
        minimum_size: u32,
        maximum_size: u32,
    }
    const SYSTEM_PAGE_FILE_INFORMATION_EX: u32 = 144;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            class: u32,
            info: *mut std::ffi::c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            root: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    let page = unsafe {
        let mut info: SYSTEM_INFO = std::mem::zeroed();
        GetSystemInfo(&mut info);
        u64::from(info.dwPageSize)
    };
    const LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    let mut buffer = vec![0u64; 512];
    let mut returned = 0u32;
    let mut status = 0;
    for _ in 0..3 {
        status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PAGE_FILE_INFORMATION_EX,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
                &mut returned,
            )
        };
        if status != LENGTH_MISMATCH {
            break;
        }
        let wanted = (returned as usize).div_ceil(8).max(buffer.len() * 2);
        buffer = vec![0u64; wanted];
    }
    if status < 0 || returned == 0 || page == 0 {
        tracing::debug!(
            status = format_args!("{status:#x}"),
            returned,
            "pipelines: the page files' sizes are not read; the commit guard counts no growth"
        );
        return 0;
    }
    let bytes = (returned as usize).min(buffer.len() * 8);
    let base = buffer.as_ptr().cast::<u8>();
    let mut files = Vec::new();
    let entries = entry_offsets(bytes, size_of::<PageFileInformationEx>(), |at| {
        unsafe { base.add(at).cast::<u32>().read() }
    });
    for at in entries {
        let entry = unsafe { &*base.add(at).cast::<PageFileInformationEx>() };
        let name = unsafe {
            String::from_utf16_lossy(std::slice::from_raw_parts(
                entry.page_file_name.buffer,
                usize::from(entry.page_file_name.length) / 2,
            ))
        };
        if let Some(volume) = page_file_volume(&name) {
            let root: Vec<u16> = format!("{volume}:\\").encode_utf16().chain([0]).collect();
            let mut free = 0u64;
            let known = unsafe {
                GetDiskFreeSpaceExW(
                    root.as_ptr(),
                    &mut free,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            } != 0;
            let file = PageFile {
                size: u64::from(entry.total_size) * page,
                most: u64::from(entry.maximum_size) * page,
                volume_free: if known { free } else { 0 },
            };
            files.push((file, volume));
        } else if !UNNAMED_SAID.swap(true, Ordering::Relaxed) {
            tracing::debug!(name = %name, "pipelines: a page file named without a drive letter; its growth is not counted");
        }
    }
    growth_of(&files)
}

static UNNAMED_SAID: AtomicBool = AtomicBool::new(false);

fn entry_offsets(bytes: usize, entry: usize, next: impl Fn(usize) -> u32) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at.checked_add(entry).is_some_and(|end| end <= bytes) {
        out.push(at);
        let step = next(at) as usize;
        if step < entry {
            break;
        }
        at += step;
    }
    out
}

fn peak_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let filled = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0;
    filled.then_some((c.PeakPagefileUsage as u64, c.PeakWorkingSetSize as u64))
}

impl SystemCommit {
    fn sample() -> Option<Self> {
        use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
        let size = size_of::<PERFORMANCE_INFORMATION>() as u32;
        let mut info = PERFORMANCE_INFORMATION {
            cb: size,
            ..Default::default()
        };
        if unsafe { K32GetPerformanceInfo(&mut info, size) } == 0 || info.PageSize == 0 || info.CommitLimit == 0 {
            return None;
        }
        let limit = (info.CommitLimit as u64).saturating_mul(info.PageSize as u64);
        Some(Self {
            used: (info.CommitTotal as u64).saturating_mul(info.PageSize as u64),
            limit,
            physical_available: (info.PhysicalAvailable as u64).saturating_mul(info.PageSize as u64),
            physical_total: (info.PhysicalTotal as u64).saturating_mul(info.PageSize as u64),
            ceiling: commit_ceiling_cached(limit),
        })
    }

    fn growable(&self) -> u64 {
        self.ceiling.saturating_sub(self.limit)
    }

    fn headroom(&self) -> u64 {
        self.ceiling.max(self.limit).saturating_sub(self.used)
    }

    fn report(&self, threshold: u64, phase: &str) {
        let used_mib = self.used >> 20;
        let limit_mib = self.limit >> 20;
        let page_file_can_grow_mib = self.growable() >> 20;
        let headroom_mib = self.headroom() >> 20;
        if self.headroom() < threshold {
            tracing::warn!(
                phase,
                used_mib,
                limit_mib,
                page_file_can_grow_mib,
                headroom_mib,
                warning_below_mib = threshold >> 20,
                "resident graphics pipelines: Windows commit headroom is low. Close other apps, check the Windows page file, or disable pipeline retention and restart."
            );
        } else {
            tracing::info!(
                phase,
                used_mib,
                limit_mib,
                page_file_can_grow_mib,
                headroom_mib,
                "resident graphics pipelines: Windows system commit"
            );
        }
    }
}

static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static RELEASED_ASKED: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);

static DONE: [Shard; SHARDS] = [const { Shard { lock: Mutex::new(()), done: Condvar::new() } }; SHARDS];

#[repr(align(64))]
struct Shard {
    lock: Mutex<()>,
    done: Condvar,
}

const SHARDS: usize = 64;

fn done_of(p: &Pending) -> &'static Shard {
    let hashed = (std::ptr::from_ref(p) as usize as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    &DONE[(hashed >> (64 - SHARDS.trailing_zeros())) as usize]
}

const WAIT_BUDGET: Duration = Duration::from_millis(500);

static WAITING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

pub(crate) fn peek(p: &Pending) -> Option<&HostPipeline> {
    p.made.get()?.as_ref()
}

pub(crate) fn near(p: &Arc<Pending>, n: u8) -> bool {
    use crate::listahead::fetch;
    if n == 1 {
        fetch(&raw const p.made, size_of_val(&p.made));
        fetch(&raw const p.asked, 8);
        return true;
    }
    peek(p).is_some_and(|host| host.near(n))
}

pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    let first_ask = p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok();
    if first_ask {
        if let Some(base) = &p.base {
            super::created::note_quad(&base.key);
        }
        if p.computes() {
            super::created::note_dispatched(&p.key);
        } else {
            super::created::note_drawn(&p.key);
        }
    }
    if p.made.get().is_none() {
        start(p, REQUESTED);
        if p.made.get().is_none() {
            let cull_first = crate::cullfirst::on() && p.shaders.iter().any(|s| s.cull);
            let released = waits_as_released(p);
            if released && first_ask {
                RELEASED_ASKED.fetch_add(1, Ordering::Relaxed);
            }
            let whole = cull_first || released;
            match run_budgeted_wait_multi(
                p.lasting() || whole,
                p.base.is_some(),
                p.is_mesh(),
                &p.dropped_frame,
                frame,
                pipeline_wait_budget(),
                quad_variant_waits(),
                pipeline_wait_multi_drop(),
                |budget| wait_budgeted(p, frame, budget),
                || p.made.get().is_some(),
            ) {
                BudgetedWait::SkipQuadVariant => {
                }
                BudgetedWait::SkipInFlight => {
                }
                BudgetedWait::Wait(_) => {
                }
                BudgetedWait::DefaultPath => {
                    if !whole && made_beside_play(p) {
                        if first_ask {
                            bump(p);
                        }
                    } else if waits_for_all() || whole {
                        wait_for(p, frame);
                    } else {
                        wait(p, frame);
                        if p.made.get().is_none() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                            wait_lasting(p, frame);
                        }
                    }
                }
            }
        }
    }
    p.made.get()?.as_ref()
}

fn made_beside_play(p: &Pending) -> bool {
    static WAITS: OnceLock<bool> = OnceLock::new();
    let waits = *WAITS.get_or_init(|| {
        let on = std::env::var_os("LEILA_WORLD_PIPELINES_WAIT").is_some_and(|v| v == "1");
        if on {
            tracing::info!("pipelines: draws in play wait for world pipelines being made (LEILA_WORLD_PIPELINES_WAIT)");
        }
        on
    });
    !waits
        && !holding_input()
        && p.base.is_none()
        && !p.lasting()
        && p.graphics.as_deref().is_some_and(super::host::GraphicsState::draws_world_colour)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetedWait {
    SkipQuadVariant,
    SkipInFlight,
    Wait(Duration),
    DefaultPath,
}

#[cfg_attr(not(test), allow(dead_code))]
fn budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    dropped_frame: u64,
    frame: u64,
    budget: Option<Duration>,
    quad_variant_waits: bool,
) -> BudgetedWait {
    budgeted_wait_with_flags(
        lasting,
        is_quad_variant,
        false,
        dropped_frame,
        frame,
        budget,
        quad_variant_waits,
        false,
        pipeline_wait_repeat(),
    )
}

fn budgeted_wait_multi(
    lasting: bool,
    is_quad_variant: bool,
    is_mesh: bool,
    dropped_frame: u64,
    frame: u64,
    budget: Option<Duration>,
    quad_variant_waits: bool,
    multi_drop: bool,
) -> BudgetedWait {
    budgeted_wait_with_flags(
        lasting,
        is_quad_variant,
        is_mesh,
        dropped_frame,
        frame,
        budget,
        quad_variant_waits,
        multi_drop,
        pipeline_wait_repeat(),
    )
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn budgeted_wait_with_repeat(
    lasting: bool,
    is_quad_variant: bool,
    dropped_frame: u64,
    frame: u64,
    budget: Option<Duration>,
    quad_variant_waits: bool,
    repeat: bool,
) -> BudgetedWait {
    budgeted_wait_with_flags(
        lasting,
        is_quad_variant,
        false,
        dropped_frame,
        frame,
        budget,
        quad_variant_waits,
        false,
        repeat,
    )
}

#[allow(clippy::too_many_arguments)]
fn budgeted_wait_with_flags(
    lasting: bool,
    is_quad_variant: bool,
    is_mesh: bool,
    dropped_frame: u64,
    frame: u64,
    budget: Option<Duration>,
    quad_variant_waits: bool,
    multi_drop: bool,
    repeat: bool,
) -> BudgetedWait {
    if lasting {
        return BudgetedWait::DefaultPath;
    }
    if is_quad_variant && !quad_variant_waits {
        return BudgetedWait::SkipQuadVariant;
    }
    match budget {
        Some(_) if is_quad_variant => BudgetedWait::SkipQuadVariant,
        Some(d) if dropped_frame == NO_DROPPED_FRAME => BudgetedWait::Wait(d),
        Some(_) if frame <= dropped_frame || (multi_drop && is_mesh) => BudgetedWait::SkipInFlight,
        Some(d) if multi_drop || repeat => BudgetedWait::Wait(d),
        _ => BudgetedWait::DefaultPath,
    }
}

fn parse_pipeline_wait_repeat(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn pipeline_wait_repeat() -> bool {
    static REPEAT: OnceLock<bool> = OnceLock::new();
    *REPEAT.get_or_init(|| {
        let raw = std::env::var("LEILA_PIPELINE_WAIT_REPEAT").ok();
        let trimmed = raw.as_deref().map(str::trim);
        let on = match trimmed.map(str::to_ascii_lowercase).as_deref() {
            Some("0" | "off" | "false" | "no") => false,
            Some(v) if parse_pipeline_wait_repeat(Some(v)) => true,
            _ => true,
        };
        if !on {
            tracing::info!(
                "pipelines: a pipeline that missed the wait budget waits in full on later frames (LEILA_PIPELINE_WAIT_REPEAT=0)"
            );
        }
        on
    })
}

fn quad_variant_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_QUAD_VARIANT_WAIT").as_deref() == Ok("1");
        if on {
            tracing::info!("pipelines: draws wait for their quad mask variant being made (LEILA_QUAD_VARIANT_WAIT)");
        }
        on
    })
}

fn record_budget_miss(dropped_frame: &AtomicU64, frame: u64) {
    let recorded = frame.min(NO_DROPPED_FRAME - 1);
    let _ = dropped_frame.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        if cur == NO_DROPPED_FRAME || recorded > cur {
            Some(recorded)
        } else {
            None
        }
    });
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn run_budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    dropped_frame: &AtomicU64,
    frame: u64,
    budget: Option<Duration>,
    quad_variant_waits: bool,
    wait_fn: impl FnOnce(Duration),
    is_ready: impl FnOnce() -> bool,
) -> BudgetedWait {
    run_budgeted_wait_multi(
        lasting,
        is_quad_variant,
        false,
        dropped_frame,
        frame,
        budget,
        quad_variant_waits,
        false,
        wait_fn,
        is_ready,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_budgeted_wait_multi(
    lasting: bool,
    is_quad_variant: bool,
    is_mesh: bool,
    dropped_frame: &AtomicU64,
    frame: u64,
    budget: Option<Duration>,
    quad_variant_waits: bool,
    multi_drop: bool,
    wait_fn: impl FnOnce(Duration),
    is_ready: impl FnOnce() -> bool,
) -> BudgetedWait {
    let action = budgeted_wait_multi(
        lasting,
        is_quad_variant,
        is_mesh,
        dropped_frame.load(Ordering::Acquire),
        frame,
        budget,
        quad_variant_waits,
        multi_drop,
    );
    if let BudgetedWait::Wait(d) = action {
        wait_fn(d);
        if !is_ready() {
            record_budget_miss(dropped_frame, frame);
        }
    }
    action
}

fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

fn pipeline_wait_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let budget = parse_wait_budget(std::env::var("LEILA_PIPELINE_WAIT_MS").ok().as_deref());
        if let Some(d) = budget {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                "pipelines: graphics pipelines use opt-in per-frame wait budget (LEILA_PIPELINE_WAIT_MS)"
            );
        }
        budget
    })
}

fn parse_multi_drop(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

fn pipeline_wait_multi_drop() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_multi_drop(std::env::var("LEILA_PIPELINE_WAIT_MULTI_DROP").ok().as_deref());
        if on {
            tracing::info!(
                "pipelines: in-flight mesh pipelines stay non-blocking and other graphics pipelines keep \
                 the per-frame wait budget across frames under LEILA_PIPELINE_WAIT_MS (LEILA_PIPELINE_WAIT_MULTI_DROP)"
            );
        }
        on
    })
}

fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

fn feeds_always() -> bool {
    crate::host::d3d12_gbv_on()
}

static IN_WAIT: AtomicU64 = AtomicU64::new(0);

struct Episode {
    began: Instant,
    frame: u64,
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    ended: Option<Instant>,
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static BLOCKED_US: AtomicU64 = AtomicU64::new(0);

fn blocked_ms() -> f64 {
    BLOCKED_US.load(Ordering::Relaxed) as f64 / 1e3
}

pub(super) fn released_asked() -> (u64, f64) {
    (RELEASED_ASKED.load(Ordering::Relaxed), blocked_ms())
}

static PLAY_WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn play_wait_log_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_PIPELINE_WAIT_LOG"))
}

fn record_play_wait(us: u64) {
    PLAY_WAITS[0].fetch_add(1, Ordering::Relaxed);
    PLAY_WAITS[1].fetch_add(us, Ordering::Relaxed);
    PLAY_WAITS[2].fetch_max(us, Ordering::Relaxed);
}

fn note_play_wait(waited: Duration) {
    if !play_wait_log_on() || waited.is_zero() || holding_input() {
        return;
    }
    record_play_wait(waited.as_micros().min(u128::from(u64::MAX)) as u64);
}

pub(crate) fn take_play_waits() -> [u64; 3] {
    PLAY_WAITS.each_ref().map(|c| c.swap(0, Ordering::Relaxed))
}

#[cfg(test)]
mod play_wait_tests {
    use super::*;

    #[test]
    fn play_waits_are_taken_as_count_total_and_longest() {
        PLAY_WAITS.each_ref().iter().for_each(|c| c.store(0, Ordering::Relaxed));
        record_play_wait(2_000);
        record_play_wait(5_000);
        record_play_wait(1_000);
        assert_eq!(take_play_waits(), [3, 8_000, 5_000]);
        assert_eq!(take_play_waits(), [0, 0, 0]);
    }
}

fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = leila_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let here = claim(p);
    if here {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        boost_maker(p);
        let shard = done_of(p);
        let mut held = shard.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() {
            held = shard.done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    if waited >= Duration::from_millis(20) {
        crate::hitch::note("a draw or dispatch waited for its pipeline", Some(waited));
    }
    BLOCKED_US.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    note_play_wait(waited);
    if long_in_play(waited, holding_input()) {
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            let (from_blob, compiled) = super::blobs::in_play_counts();
            let (tr, rd, dr, all) = if here { HERE_PHASES.get() } else { (0, 0, 0, 0) };
            tracing::info!(
                ms = waited.as_millis() as u64,
                translations_ms = tr / 1000,
                blob_read_ms = rd / 1000,
                driver_ms = dr / 1000,
                rest_ms = all.saturating_sub(tr + rd + dr) / 1000,
                made_by_this_thread = here,
                compute = p.computes(),
                lasting = p.lasting(),
                shaders = ?p.shaders,
                nth,
                frame,
                pso = %p.key(),
                quad = p.base.is_some(),
                base_pso = p.base.as_ref().map(|base| base.key()),
                created_in_play = from_blob.n + compiled.n,
                created_in_play_from_blob = from_blob.n,
                from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
                from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
                created_in_play_compiled = compiled.n,
                compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
                compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
                blocked_ms_total = format_args!("{:.3}", blocked_ms()),
                read_ahead = ?super::blobs::prefetch_counts(),
                "pipeline: a draw or dispatch waited for its pipeline in play"
            );
        }
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

const LONG_WAIT: Duration = Duration::from_millis(250);

fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("leila-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (queue_feeds()
                        || IN_WAIT.load(Ordering::Relaxed) != 0
                        || AT_PHASES.load(Ordering::Relaxed)
                        || feeds_always())
                {
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

fn queue_feeds() -> bool {
    if DRAWN_RELEASED.load(Ordering::Relaxed) {
        FIRST_WAITING.load(Ordering::Relaxed) != 0
    } else {
        WAITING.load(Ordering::Relaxed) != 0
    }
}

static FEEDS: AtomicU64 = AtomicU64::new(0);

const LASTING_BANK: Duration = Duration::from_secs(8);

fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        queue.promote_request(p);
    }
}

fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    let began = Instant::now();
    for shader in &p.shaders {
        let _ = shader.translated();
    }
    let translating = began.elapsed();
    super::blobs::in_play(|| make_guarded(p));
    let (read_us, driver_us) = super::blobs::in_play_phases();
    HERE_PHASES.with(|phases| phases.set((translating.as_micros() as u64, read_us, driver_us, began.elapsed().as_micros() as u64)));
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished(p);
}

fn make_guarded(p: &Pending) {
    let here = super::compiler_guard::Here::new();
    p.make(None);
    if here.crashed() && matches!(p.made.get(), Some(None)) {
        super::compiler_guard::crashed_here(p.key(), &p.shader_hashes());
    }
}

thread_local! {
    static HERE_PHASES: std::cell::Cell<(u64, u64, u64, u64)> = const { std::cell::Cell::new((0, 0, 0, 0)) };
}

static MADE_HERE: AtomicU64 = AtomicU64::new(0);
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);

pub(super) fn given_up(p: &Pending) {
    if p.made.set(None).is_ok() {
        p.announce();
    }
    BUSY.fetch_sub(1, Ordering::Relaxed);
    WORKERS.fetch_sub(1, Ordering::Relaxed);
    finished(p);
}
static WORKERS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

const LASTING_FRAME: Duration = Duration::from_secs(4);

fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = leila_tracy::zone!("pipeline: wait past the frame's budget");
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    note_play_wait(whole);
    let waited = whole.min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let shard = done_of(p);
    loop {
        boost_maker(p);
        let held = shard.lock.lock().unwrap_or_else(|e| e.into_inner());
        if p.made.get().is_some() {
            break;
        }
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        let _ = shard.done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner());
    }
}

fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

fn queue(p: &Arc<Pending>) {
    if queue_skips_warmed(p.warmed.load(Ordering::Relaxed), p.world.load(Ordering::Relaxed)) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

fn queue_skips_warmed(warmed: bool, world: bool) -> bool {
    warmed && !world
}

pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    if release_undrawn_asked() && !p.computes() && drawn_before(&p.key) {
        DRAWN_CREATED.fetch_add(1, Ordering::Relaxed);
    }
    let p = shared(p);
    if keep_world_load()
        && !p.computes()
        && in_world_load(
            PHASES_HOOKED.load(Ordering::Relaxed),
            HOLD.load(Ordering::Relaxed),
            PHASES_DONE.load(Ordering::Relaxed),
            HOLD_ENDED_MS.load(Ordering::Relaxed),
            crate::host::now_ms(),
        )
        && world_load_admits(&p)
    {
        p.world.store(true, Ordering::Relaxed);
    }
    queue(&p);
    if PHASES_DONE.load(Ordering::Relaxed)
        && !p.computes()
        && p.made.get().is_none()
        && p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED
        && let Some(name) = super::manifest::expected(&p.key)
    {
        super::blobs::prefetch(name);
    }
    if quad_prewarm()
        && !PHASES_DONE.load(Ordering::Relaxed)
        && let Some(g) = p.graphics.as_deref()
        && g.takes_quad_mask()
    {
        let q = shared(Pending::quad_of(&p));
        if q.made.get().is_none() {
            queue(&q);
            QUAD_AT_CREATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    p
}

static WORLD_LOAD_KEPT: AtomicU64 = AtomicU64::new(0);

const WORLD_LOAD_MAX: u64 = 256;

static WORLD_LOAD_MARKED: AtomicU64 = AtomicU64::new(0);

fn world_load_admits(p: &Pending) -> bool {
    if p.world.load(Ordering::Relaxed) {
        return true;
    }
    let marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed);
    if marked.is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE) {
        refresh_drawn_commit_guard();
    }
    if !world_load_may_mark(marked, DRAWN_COMMIT_LOW.load(Ordering::Relaxed)) {
        return false;
    }
    WORLD_LOAD_MARKED.fetch_add(1, Ordering::Relaxed) < WORLD_LOAD_MAX
}

fn world_load_may_mark(marked: u64, commit_low: bool) -> bool {
    kept_under_commit_guard(marked < WORLD_LOAD_MAX, commit_low)
}

fn parse_keep_world_load(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

fn keep_world_load() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_keep_world_load(std::env::var("LEILA_KEEP_WORLD_LOAD").ok().as_deref()))
}

static PHASES_HOOKED: AtomicBool = AtomicBool::new(false);

static HOLD_ENDED_MS: AtomicU64 = AtomicU64::new(0);

const WORLD_LOAD_WINDOW_MS: u64 = 600_000;

fn note_hold_ended() {
    if keep_world_load() {
        HOLD_ENDED_MS.store(crate::host::now_ms().max(1), Ordering::Relaxed);
    }
}

pub(crate) fn render_phases_hooked() {
    PHASES_HOOKED.store(true, Ordering::Relaxed);
}

fn in_world_load(hooked: bool, hold: bool, phases_done: bool, hold_ended_ms: u64, now_ms: u64) -> bool {
    hooked && !hold && !phases_done && hold_ended_ms != 0 && now_ms.saturating_sub(hold_ended_ms) < WORLD_LOAD_WINDOW_MS
}

fn listed() {
    hold_drawn();
    let _ = HELD_FROM.set(Instant::now());
    HOLD.store(true, Ordering::Relaxed);
    let bulk = super::readpack::bulk();
    let load = || {
        load_listed_caches(super::blobs::dir().map(|dir| dir.as_path()), super::manifest::load, super::readpack::load);
    };
    if bulk { load(); }
    let spawned = std::thread::Builder::new().name("leila-pipelines-listed".into()).spawn(move || {
        let began = Instant::now();
        if !bulk { load(); }
        let with_variant = super::created::quads();
        let [mut queued, mut variants] = [0u64; 2];
        let mut drawn_found = HashSet::new();
        let read = super::blobs::dir().map(|dir| super::created::read_listed(dir, |pending| {
            let p = shared(pending);
            p.listed.store(true, Ordering::Relaxed);
            queue(&p);
            queued += 1;
            if release_undrawn_asked() && !p.computes() && drawn_before(&p.key) {
                drawn_found.insert(p.key.clone());
            }
            if let Some(g) = p.graphics.as_deref()
                && (with_variant.contains(p.key()) || (quad_prewarm() && g.takes_quad_mask()))
            {
                queue(&shared(Pending::quad_of(&p)));
                variants += 1;
            }
            p
        }));
        let (without_shader, catalog_bytes, catalog_mapped) = match read {
            Some(Ok(read)) => {
                let n = read.without_shader;
                let bytes = read.catalog_bytes;
                let mapped = read.catalog_mapped;
                super::created::seed(read);
                (n, bytes, mapped)
            }
            Some(Err(e)) => {
                tracing::warn!(error = %e, "pipelines: the listed creations could not be read");
                (0, 0, false)
            }
            None => (0, 0, false),
        };
        let (peak_private, peak_working) = peak_memory().unwrap_or((0, 0));
        tracing::info!(
            catalog_bytes,
            catalog_mmap = catalog_mapped,
            listed = queued + without_shader,
            queued,
            quad_mask_variants = variants,
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            peak_private_mib = peak_private >> 20,
            peak_working_mib = peak_working >> 20,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        settle_release_undrawn(drawn_found.len());
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress();
}

fn load_listed_caches(
    dir: Option<&Path>,
    manifest: impl FnOnce(),
    pack: impl FnOnce(&Path),
) {
    manifest();
    if let Some(dir) = dir {
        pack(dir);
    }
}

fn quad_prewarm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_quad_prewarm(std::env::var("LEILA_QUAD_PREWARM").ok().as_deref());
        if on {
            tracing::info!("pipelines (LEILA_QUAD_PREWARM): quad mask variants of every depth-tested triangle pipeline are prewarmed");
        }
        on
    })
}

fn parse_quad_prewarm(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

static QUAD_AT_CREATION: AtomicU64 = AtomicU64::new(0);

static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

static HOLD: AtomicBool = AtomicBool::new(false);

static HELD_FROM: OnceLock<Instant> = OnceLock::new();

fn held_ms() -> u64 {
    HELD_FROM.get().map_or(0, |at| at.elapsed().as_millis() as u64)
}

static DRAWN_RELEASED: AtomicBool = AtomicBool::new(false);

pub fn holding_input() -> bool {
    HOLD.load(Ordering::Acquire)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

static PHASES_DONE: AtomicBool = AtomicBool::new(false);

pub(crate) fn none_being_made() -> bool {
    WAITING.load(Ordering::Relaxed) == 0
}

pub(crate) fn phases_done() -> bool {
    PHASES_DONE.load(Ordering::Relaxed)
}

static AT_PHASES: AtomicBool = AtomicBool::new(false);

pub fn wait_until_all_made() {
    let began = Instant::now();
    let drawn = hold_drawn();
    let counted = if drawn { &FIRST_WAITING } else { &WAITING };
    let waiting = counted.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    while counted.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    publish_phase_flag(&QUEUE, &AVAILABLE, &PHASES_DONE, true);
    if drawn {
        tracing::info!(
            queued_at_its_start = waiting,
            ms = began.elapsed().as_millis() as u64,
            still_made_in_the_background = WAITING.load(Ordering::Relaxed),
            "pipelines: the title's render phases are built, it was held until those drawn and dispatched before were \
             made (LEILA_PIPELINE_HOLD=drawn)"
        );
    } else {
        tracing::info!(
            queued_at_its_start = waiting,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
        );
    }
    if keep_world_load() {
        tracing::info!(
            world_load_kept = WORLD_LOAD_KEPT.load(Ordering::Relaxed),
            world_load_marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed),
            "pipelines (LEILA_KEEP_WORLD_LOAD): the world's load is over"
        );
    }
}

static FINISHED: AtomicU64 = AtomicU64::new(0);

static FIRST_WAITING: AtomicU64 = AtomicU64::new(0);
static FIRST_FINISHED: AtomicU64 = AtomicU64::new(0);

fn finished(p: &Pending) {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if p.first.swap(false, Ordering::Relaxed) {
        FIRST_FINISHED.fetch_add(1, Ordering::Relaxed);
        FIRST_WAITING.fetch_sub(1, Ordering::Relaxed);
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

fn progress() {
    const SHOWN_FROM: u64 = 10;
    let drawn = hold_drawn();
    let (counted, done) = if drawn { (&FIRST_WAITING, &FIRST_FINISHED) } else { (&WAITING, &FINISHED) };
    let spawned = std::thread::Builder::new().name("leila-pipelines-progress".into()).spawn(move || {
        let mut batch_from = 0;
        let mut previous = CacheCounts::default();
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<(u64, u64, bool, Option<Pace>)> = None;
        let bar = !leila_core::switch::off("LEILA_SHADER_BAR");
        let mut pace = PaceMeter::default();
        let mut last_commit_sample = Instant::now();
        let mut commit_warning_active = false;
        let mut background: Option<(Instant, u64)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            if let Some((since, from)) = background
                && WAITING.load(Ordering::Relaxed) == 0
            {
                background = None;
                tracing::info!(
                    made = FINISHED.load(Ordering::Relaxed).saturating_sub(from),
                    s = since.elapsed().as_secs(),
                    "pipelines: the rest is made, in the background since the title got its input \
                     (LEILA_PIPELINE_HOLD=drawn)"
                );
            }
            let paused = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
            let vram_guard = drawn_vram_guard_enabled();
            if (commit_sample_wanted(keep_graphics_pipelines(), keep_drawn_pipelines_enabled(), paused) || vram_guard)
                && last_commit_sample.elapsed() >= COMMIT_SAMPLE_INTERVAL
            {
                last_commit_sample = Instant::now();
                if commit_sample_wanted(keep_graphics_pipelines(), keep_drawn_pipelines_enabled(), paused) {
                    let _one = GUARD_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
                    let commit = SystemCommit::sample();
                    if let Some(commit) = &commit {
                        if keep_graphics_pipelines() {
                            let low = commit.headroom() < LOW_COMMIT_HEADROOM_BYTES;
                            if low && !commit_warning_active {
                                commit.report(LOW_COMMIT_HEADROOM_BYTES, "running");
                            }
                            commit_warning_active = low;
                        }
                    }
                    if keep_drawn_pipelines_enabled() || DRAWN_COMMIT_LOW.load(Ordering::Relaxed) {
                        apply_drawn_commit_guard(commit.as_ref());
                    }
                }
                refresh_drawn_vram_guard();
            }
            let waiting = counted.load(Ordering::Relaxed);
            let finished = done.load(Ordering::Relaxed);
            let made = finished.saturating_sub(batch_from);
            let of = made + waiting;
            let totals = CacheCounts::read();
            let counts = totals.since(previous);
            let loading_cache = counts.loaded > 0 && counts.loaded >= counts.new;
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if hold && LISTED_QUEUED.load(Ordering::Relaxed) && since.elapsed() >= HOLD_EMPTY {
                    note_hold_ended();
                    super::readpack::finish();
                    if drawn {
                        {
                            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            DRAWN_RELEASED.store(true, Ordering::Relaxed);
                            HOLD.store(false, Ordering::Relaxed);
                            AVAILABLE.notify_all();
                        }
                        background = Some((Instant::now(), FINISHED.load(Ordering::Relaxed)));
                    } else {
                        publish_phase_flag(&QUEUE, &AVAILABLE, &HOLD, false);
                    }
                    let (shader_cache_hits, shader_cache_misses) = crate::shader_cache::counts();
                    let secs = |ns: &AtomicU64| ns.load(Ordering::Relaxed) as f64 / 1e9;
                    if drawn {
                        tracing::info!(
                            made,
                            held_ms = held_ms(),
                            made_in_the_background = WAITING.load(Ordering::Relaxed),
                            background_workers = background_workers(),
                            resident_graphics = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                            loaded_with_blob = super::blobs::LOADED.load(Ordering::Relaxed),
                            skipped_with_blob = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                            created_without_blob = super::blobs::MADE.load(Ordering::Relaxed),
                            manifest_skipped = super::manifest::SKIPPED.load(Ordering::Relaxed),
                            translating_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[0])),
                            waiting_for_translations_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[1])),
                            workers_making_s = format_args!("{:.1}", secs(&WORKER_NS[1])),
                            pipeline_queue_peak = HOLD_PEAK.load(Ordering::Relaxed),
                            blob_writer_queue_peak = super::blobs::queue_peak(),
                            shader_cache_hits,
                            shader_cache_misses,
                            worker_priority_boosts = BOOSTS.load(Ordering::Relaxed),
                            "pipelines: those drawn and dispatched before are made, the title gets its input \
                             (LEILA_PIPELINE_HOLD=drawn)"
                        );
                    } else {
                        tracing::info!(
                            made,
                            resident_graphics = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                            loaded_with_blob = super::blobs::LOADED.load(Ordering::Relaxed),
                            skipped_with_blob = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                            created_without_blob = super::blobs::MADE.load(Ordering::Relaxed),
                            manifest_skipped = super::manifest::SKIPPED.load(Ordering::Relaxed),
                            translating_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[0])),
                            waiting_for_translations_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[1])),
                            workers_making_s = format_args!("{:.1}", secs(&WORKER_NS[1])),
                            pipeline_queue_peak = HOLD_PEAK.load(Ordering::Relaxed),
                            blob_writer_queue_peak = super::blobs::queue_peak(),
                            shader_cache_hits,
                            shader_cache_misses,
                            worker_priority_boosts = BOOSTS.load(Ordering::Relaxed),
                            "pipelines: every queued one is made, the title gets its input"
                        );
                    }
                    if quad_prewarm() {
                        tracing::info!(
                            quad_variants_at_creation = QUAD_AT_CREATION.load(Ordering::Relaxed),
                            "pipelines (LEILA_QUAD_PREWARM): quad mask variants queued with their pipeline's creation"
                        );
                    }
                    if preload_asked(std::env::var("LEILA_PRELOAD").ok().as_deref()) {
                        preload_done(made);
                    }
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = finished;
                    previous = totals;
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            let step = (made * 200).checked_div(of).unwrap_or(200);
            let now = pace.pace(Instant::now(), finished, waiting, hold && LISTED_QUEUED.load(Ordering::Relaxed));
            if (hold || of >= SHOWN_FROM)
                && bar_shown(bar, hold, held_ms())
                && shown != Some((step, of, loading_cache, now))
            {
                shown = Some((step, of, loading_cache, now));
                crate::overlay::show_painted_at_top(progress_card(made, of, loading_cache, counts, now));
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        note_hold_ended();
        publish_phase_flag(&QUEUE, &AVAILABLE, &HOLD, false);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CacheCounts {
    loaded: u64,
    skipped: u64,
    new: u64,
}

impl CacheCounts {
    fn read() -> Self {
        Self {
            loaded: super::blobs::LOADED.load(Ordering::Relaxed),
            skipped: super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            new: super::blobs::MADE.load(Ordering::Relaxed),
        }
    }

    fn since(self, previous: Self) -> Self {
        Self {
            loaded: self.loaded.saturating_sub(previous.loaded),
            skipped: self.skipped.saturating_sub(previous.skipped),
            new: self.new.saturating_sub(previous.new),
        }
    }
}

fn progress_detail(counts: CacheCounts) -> String {
    use crate::overlay::card::grouped;
    use leila_core::i18n::text;
    format!(
        "{} {}  {} {}  {} {}",
        text("overlay.pipelines_loaded"), grouped(counts.loaded),
        text("overlay.pipelines_new"), grouped(counts.new),
        text("overlay.pipelines_skipped"), grouped(counts.skipped),
    )
}

fn bar_shown(on: bool, hold: bool, held_ms: u64) -> bool {
    const LONG_WAIT_MS: u64 = 15_000;
    on || (hold && held_ms >= LONG_WAIT_MS)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pace {
    a_second: u64,
    left_s: u64,
}

#[derive(Default)]
struct PaceMeter {
    seen: std::collections::VecDeque<(Instant, u64)>,
    last: Option<Pace>,
}

impl PaceMeter {
    const WINDOW: Duration = Duration::from_secs(20);
    const EVERY: Duration = Duration::from_secs(2);
    const LEAST: Duration = Duration::from_secs(4);

    fn pace(&mut self, now: Instant, finished: u64, waiting: u64, wanted: bool) -> Option<Pace> {
        if !wanted || waiting == 0 {
            self.seen.clear();
            self.last = None;
            return None;
        }
        if self.seen.back().is_some_and(|&(at, _)| now.saturating_duration_since(at) < Self::EVERY) {
            return self.last;
        }
        self.seen.push_back((now, finished));
        while self.seen.len() > 2 && self.seen.front().is_some_and(|&(at, _)| now.saturating_duration_since(at) > Self::WINDOW) {
            self.seen.pop_front();
        }
        let &(from, before) = self.seen.front()?;
        let past = now.saturating_duration_since(from);
        let made = finished.saturating_sub(before);
        self.last = (past >= Self::LEAST && made > 0).then(|| {
            let rate = made as f64 / past.as_secs_f64();
            Pace { a_second: rate.round().max(1.0) as u64, left_s: (waiting as f64 / rate).ceil() as u64 }
        });
        self.last
    }
}

fn pace_text(pace: Pace) -> String {
    use leila_core::i18n::{format, text};
    let speed = format("overlay.pipelines_speed", &[&crate::overlay::card::grouped(pace.a_second)]);
    let left = match pace.left_s {
        0..60 => text("overlay.time_left_short").to_owned(),
        s => format("overlay.time_left_minutes", &[&s.div_ceil(60)]),
    };
    format!("{speed}, {left}")
}

fn progress_card(made: u64, of: u64, loading_cache: bool, counts: CacheCounts, pace: Option<Pace>) -> crate::overlay::Painter {
    let key = if loading_cache { "overlay.loading_pipelines" } else { "overlay.compiling_pipelines" };
    crate::overlay::card::progress(
        leila_core::i18n::text(key).into(),
        progress_detail(counts),
        pace.map_or_else(String::new, pace_text),
        made,
        of,
    )
}

static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

type FrameSpent = (Option<u64>, Duration);

fn run_with_frame_budget(
    spent_lock: &Mutex<FrameSpent>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        match spent.0 {
            Some(newest) if frame < newest => Duration::ZERO,
            Some(newest) if frame == newest => {
                let left = budget.saturating_sub(spent.1);
                spent.1 += left;
                left
            }
            _ => {
                *spent = (Some(frame), budget);
                budget
            }
        }
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    note_play_wait(whole);
    let waited = whole.min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 == Some(frame) {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::PipelineWaitUs, whole.as_micros() as u64);
}

fn wait(p: &Pending, frame: u64) {
    let _zone = leila_tracy::zone!("pipeline: wait in the frame's budget");
    static SPENT: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        if !p.computes() && claim(p) {
            make_here(p);
        } else {
            until_made(p, left);
        }
    });
}

fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    let _zone = leila_tracy::zone!("pipeline: budgeted worker wait");
    static SPENT: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
    run_with_frame_budget(&SPENT, budget, frame, |left| {
        until_made(p, left);
    });
}

const NOT_QUEUED: u8 = 0;
const QUEUED: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

const GRAPHICS_SCAN: usize = 256;

fn bulk_building() -> bool {
    holding_input() || AT_PHASES.load(Ordering::Relaxed)
}

fn bulk_memory_headroom() -> Option<u64> {
    crate::host::memory_headroom().map(|(commit, phys)| commit.min(phys))
}

const BULK_LOW_BYTES: u64 = 2 << 30;
const BULK_CRITICAL_BYTES: u64 = 1 << 30;
const BULK_RESUME_BYTES: u64 = 3 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BulkLimit {
    Full,
    Low,
    Critical,
}

impl BulkLimit {
    fn update(self, headroom: Option<u64>) -> Self {
        match headroom {
            Some(n) if n < BULK_CRITICAL_BYTES || (self == Self::Critical && n < BULK_LOW_BYTES) => Self::Critical,
            Some(n) if n < BULK_LOW_BYTES || (self != Self::Full && n < BULK_RESUME_BYTES) => Self::Low,
            _ => Self::Full,
        }
    }

    fn slots(self, max_threads: usize) -> usize {
        let max = max_threads.max(1);
        match self {
            Self::Full => max,
            Self::Low => max.min(THROTTLED_WORKERS),
            Self::Critical => 1,
        }
    }
}

struct Queue {
    first: VecDeque<Arc<Pending>>,
    compute_queued: VecDeque<Arc<Pending>>,
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
    started: BTreeSet<usize>,
    compiling: BTreeMap<usize, usize>,
    idle: usize,
    bulk_limit: BulkLimit,
}

fn take_at(lane: &mut VecDeque<Arc<Pending>>, state: u8) -> Option<Arc<Pending>> {
    std::iter::from_fn(|| lane.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == state)
}

impl Queue {
    const fn new() -> Self {
        Self {
            first: VecDeque::new(),
            compute_queued: VecDeque::new(),
            queued: VecDeque::new(),
            requested: VecDeque::new(),
            started: BTreeSet::new(),
            compiling: BTreeMap::new(),
            idle: 0,
            bulk_limit: BulkLimit::Full,
        }
    }

    fn has_work(&self) -> bool {
        !self.requested.is_empty() || !self.compute_queued.is_empty() || !self.queued.is_empty()
    }

    fn pause_for_memory(
        &mut self,
        worker: usize,
        guard: bool,
        bulk: bool,
        sample: impl FnOnce() -> Option<u64>,
    ) -> bool {
        if !guard || !bulk || !self.has_work() {
            self.bulk_limit = BulkLimit::Full;
            return false;
        }
        let available = sample();
        let next = self.bulk_limit.update(available);
        if next != self.bulk_limit {
            self.bulk_limit = next;
            if let Some(avail) = available
                && next != BulkLimit::Full
            {
                static WARNED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
                if !WARNED[usize::from(next == BulkLimit::Critical)].swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        avail_mb = avail >> 20,
                        workers = next.slots(usize::MAX),
                        "host pipeline workers: low Windows memory headroom, throttling bulk compile"
                    );
                }
            }
        }
        worker != 0 && worker >= next.slots(usize::MAX)
    }

    fn done(&mut self, worker: usize) {
        self.compiling.retain(|_, w| *w != worker);
    }

    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_lane(p, priority, false)
    }

    fn push_lane(&mut self, p: &Arc<Pending>, priority: u8, first: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if first {
            p.first.store(true, Ordering::Relaxed);
            self.first.push_back(p.clone());
        } else if p.computes() {
            self.compute_queued.push_back(p.clone());
        } else {
            self.queued.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn promote_request(&mut self, p: &Arc<Pending>) {
        if self.requested.front().is_some_and(|first| Arc::ptr_eq(first, p)) {
            return;
        }
        if self.requested.back().is_some_and(|last| Arc::ptr_eq(last, p)) {
            self.requested.rotate_right(1);
        } else {
            self.requested.push_front(p.clone());
        }
    }

    fn pop(&mut self, worker: usize) -> Option<Arc<Pending>> {
        self.pop_lane(worker, true)
    }

    fn pop_lane(&mut self, worker: usize, rest: bool) -> Option<Arc<Pending>> {
        self.done(worker);
        let mut p = take_at(&mut self.requested, REQUESTED).or_else(|| take_at(&mut self.first, QUEUED));
        if p.is_none() && rest {
            p = take_at(&mut self.compute_queued, QUEUED).or_else(|| self.pop_graphics());
        }
        let p = p?;
        for key in p.stage_keys() {
            if self.started.insert(key) {
                self.compiling.insert(key, worker);
            }
        }
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.maker.store(worker_id(worker), Ordering::Release);
        Some(p)
    }

    fn pop_graphics(&mut self) -> Option<Arc<Pending>> {
        while self.queued.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != QUEUED) {
            self.queued.pop_front();
        }
        let compiling = &self.compiling;
        let at = if compiling.is_empty() {
            0
        } else {
            self.queued
                .iter()
                .take(GRAPHICS_SCAN)
                .position(|p| {
                    p.queue_state.load(Ordering::Relaxed) == QUEUED
                        && !p.stage_keys().any(|k| compiling.contains_key(&k))
                })
                .unwrap_or(0)
        };
        self.queued.remove(at)
    }
}
static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

fn start(p: &Arc<Pending>, priority: u8) {
    if skips_lock(p.queue_state.load(Ordering::Relaxed), priority) {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            make_guarded(p);
        }
        return;
    }
    let first = priority == QUEUED && hold_drawn() && p.first_lane();
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push_lane(p, priority, first) {
        if new {
            let waiting = WAITING.fetch_add(1, Ordering::Relaxed) + 1;
            PEAK.fetch_max(waiting, Ordering::Relaxed);
            HOLD_PEAK.fetch_max(waiting, Ordering::Relaxed);
            if p.first.load(Ordering::Relaxed) {
                FIRST_WAITING.fetch_add(1, Ordering::Relaxed);
            }
        }
        if queue.idle > 0 {
            if DRAWN_RELEASED.load(Ordering::Relaxed) {
                AVAILABLE.notify_all();
            } else {
                AVAILABLE.notify_one();
            }
        }
    }
}

fn skips_lock(state: u8, priority: u8) -> bool {
    if priority == REQUESTED { state == REQUESTED } else { state >= priority }
}

fn publish_phase_flag(stack: &Mutex<Queue>, available: &Condvar, flag: &AtomicBool, value: bool) {
    let _q = stack.lock().unwrap_or_else(|e| e.into_inner());
    flag.store(value, Ordering::Release);
    available.notify_all();
}

fn next(worker: usize, steady: usize, while_held: usize, in_play: usize) -> Option<Arc<Pending>> {
    let drawn = hold_drawn();
    let background = background_workers();
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        queue.done(worker);
        let phases_done = PHASES_DONE.load(Ordering::Acquire);
        let leaving = if pipeline_hold_phases() && !phases_done {
            false
        } else {
            leaves_for_phase(worker, steady, in_play, holding_input(), phases_done)
        };
        if leaving {
            return None;
        }
        let worker_role = if drawn && DRAWN_RELEASED.load(Ordering::Relaxed) {
            role(worker, while_held, background)
        } else {
            Role::Any
        };
        if worker_role == Role::Leave {
            return None;
        }
        let guard = pipeline_memory_guard();
        let throttled = queue.pause_for_memory(worker, guard, bulk_building(), bulk_memory_headroom);
        let popped = if throttled {
            None
        } else if worker_role == Role::Any {
            queue.pop(worker)
        } else {
            queue.pop_lane(worker, false)
        };
        if let Some(p) = popped {
            return Some(p);
        }
        queue.idle += 1;
        queue = if throttled {
            let (queue, _) = AVAILABLE.wait_timeout(queue, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner());
            queue
        } else {
            AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner())
        };
        queue.idle -= 1;
    }
}

fn in_play_worker_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| parse_in_play_worker_cap(std::env::var("LEILA_PIPELINE_IN_PLAY_WORKERS").ok().as_deref()))
}

fn parse_in_play_worker_cap(value: Option<&str>) -> usize {
    let cap = value
        .map(str::trim)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(32);
    if cap > 0 {
        tracing::info!(
            in_play_workers = cap,
            "pipeline workers (LEILA_PIPELINE_IN_PLAY_WORKERS): excess workers retire once the world load ends"
        );
    }
    cap
}

fn requested_workers(value: &str, logical: usize, ram_gib: Option<u64>) -> Option<usize> {
    let capped = |n: usize| n.min(memory_cap(ram_gib));
    match value.trim().to_ascii_lowercase().as_str() {
        "low" => Some(capped((logical / 4).max(1))),
        "medium" | "med" => Some(capped((logical / 2).max(2))),
        "high" => Some(capped((logical * 3 / 4).clamp(2, 24))),
        "max" | "full" => Some(capped(logical.clamp(2, 32))),
        _ => value.trim().parse::<usize>().ok().map(|n| n.clamp(1, 32)),
    }
}

fn worker_count() -> (usize, usize, usize) {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let ram_gib = total_ram_gib();
    let default = default_workers_for(logical, ram_gib);
    let env_val = std::env::var("LEILA_PRELOAD_THREADS")
        .or_else(|_| std::env::var("LEILA_PRELOAD_CPU"))
        .ok();
    let (asked, named) = match env_val.as_deref() {
        Some(value) => {
            let lower = value.trim().to_ascii_lowercase();
            let named = matches!(lower.as_str(), "low" | "medium" | "med" | "high" | "max" | "full");
            (requested_workers(value, logical, ram_gib), named)
        }
        None => (None, false),
    };
    let host = crate::host::host_if_initialized();
    let amd = host.is_some_and(|h| h.is_amd());
    let rdna4_capped = amd
        && !crate::host::on_wine()
        && host.is_some_and(|h| h.is_amd_rdna4())
        && rdna4_preload_cap_requested(std::env::var("LEILA_AMD_RDNA4_PRELOAD_CAP").ok().as_deref());
    let (mut workers, mut while_held) = match asked {
        Some(n) => (n, n),
        None => amd_capped((default, hold_workers_for(logical, ram_gib)), amd, rdna4_capped),
    };
    let fit = pipeline_memory_guard() && (asked.is_none() || named);
    let avail_phys = fit.then(crate::host::available_physical_ram).flatten();
    if fit {
        (workers, while_held) = fit_to_free_ram((workers, while_held), avail_phys);
    }
    let in_play = in_play_count(workers, in_play_worker_cap());
    tracing::info!(
        workers,
        while_held,
        in_play,
        logical,
        ram_gib = ?ram_gib,
        avail_phys_mb = ?avail_phys.map(|b| b >> 20),
        rdna4_capped,
        "host pipeline workers: started"
    );
    (workers, while_held, in_play)
}

fn in_play_count(steady: usize, cap: usize) -> usize {
    if cap == 0 { steady } else { steady.min(cap) }
}

const AMD_WORKERS: usize = 8;
const AMD_RDNA4_WORKERS: usize = 4;

fn amd_capped((workers, while_held): (usize, usize), amd: bool, rdna4: bool) -> (usize, usize) {
    let cap = if !amd {
        return (workers, while_held);
    } else if rdna4 {
        AMD_RDNA4_WORKERS
    } else {
        AMD_WORKERS
    };
    (workers.min(cap), while_held.min(cap))
}

fn rdna4_preload_cap_requested(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

pub(crate) fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 && mem.ullTotalPhys > 0 {
        Some(mem.ullTotalPhys >> 30)
    } else {
        None
    }
}

fn default_workers_for(logical: usize, ram_gib: Option<u64>) -> usize {
    let cpu_target = (logical * 3 / 4).clamp(2, 24);
    cpu_target.min(memory_cap(ram_gib)).max(2)
}

fn pipeline_memory_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_PIPELINE_MEMORY_GUARD");
        if on {
            tracing::info!(
                "host pipeline workers: fitted to Windows memory headroom and throttled when it runs low \
                 (LEILA_PIPELINE_MEMORY_GUARD)"
            );
        }
        on
    })
}

const PHYS_PER_WORKER: u64 = 3 << 29;

const THROTTLED_WORKERS: usize = 2;

fn fit_to_free_ram(counts: (usize, usize), avail_phys: Option<u64>) -> (usize, usize) {
    let (steady, while_held) = counts;
    let Some(avail) = avail_phys else {
        return counts;
    };
    let cap = usize::try_from(avail / PHYS_PER_WORKER).unwrap_or(usize::MAX).max(THROTTLED_WORKERS);
    (steady.min(cap), while_held.min(cap))
}

fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

fn hold_workers_ram_capped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_PRELOAD_HOLD_RAM_CAP");
        if on {
            tracing::info!(
                "host pipeline workers: the menu hold's worker count is capped by installed memory \
                 (LEILA_PRELOAD_HOLD_RAM_CAP)"
            );
        }
        on
    })
}

fn hold_workers_for(logical: usize, ram_gib: Option<u64>) -> usize {
    hold_workers_for_mode(logical, ram_gib, hold_workers_ram_capped())
}

fn hold_workers_for_mode(logical: usize, ram_gib: Option<u64>, ram_capped: bool) -> usize {
    let by_memory = if ram_capped {
        memory_cap(ram_gib)
    } else {
        ram_gib.map_or(8, |gb| (gb.saturating_sub(6) * 2) as usize)
    };
    logical.clamp(2, 24).min(by_memory).max(default_workers_for(logical, ram_gib))
}

#[cfg_attr(not(test), allow(dead_code))]
fn leaves(index: usize, steady: usize, holding: bool) -> bool {
    index >= steady && !holding
}

fn leaves_for_phase(index: usize, steady: usize, in_play: usize, holding: bool, phases_done: bool) -> bool {
    if holding {
        return false;
    }
    let cap = if phases_done { in_play } else { steady };
    index >= cap
}

fn parse_hold_phases(raw: Option<&str>) -> bool {
    parse_multi_drop(raw)
}

fn pipeline_hold_phases() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_hold_phases(std::env::var("LEILA_PIPELINE_HOLD_PHASES").ok().as_deref());
        if on {
            tracing::info!(
                "pipelines: the hold's extra workers park during play and return while the title builds \
                 its render phases (LEILA_PIPELINE_HOLD_PHASES)"
            );
        }
        on
    })
}

fn title_waits_on_queue() -> bool {
    holding_input() || (pipeline_hold_phases() && AT_PHASES.load(Ordering::Relaxed))
}

fn parks(index: usize, steady: usize, title_waits: bool) -> bool {
    index >= steady && !title_waits
}

const PARKED_LOOK: Duration = Duration::from_millis(100);

pub(crate) fn worker_stack() -> Option<usize> {
    let mb = std::env::var("LEILA_WORKER_STACK_MB").ok().and_then(|v| v.trim().parse::<usize>().ok());
    match mb {
        Some(0) => None,
        Some(mb) => Some(mb.min(1024) << 20),
        None => crate::host::on_wine().then_some(64 << 20),
    }
}

fn mesh_warm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_MESH_WARM");
        if on {
            tracing::info!("pipelines: mesh pipelines made in play are drawn with once on the worker that made them (LEILA_MESH_WARM=1, from bandaid)");
        }
        on
    })
}

fn warm_mesh_wanted(mesh: bool, worker: bool, holding: bool, on: bool) -> bool {
    mesh && worker && !holding && on
}

thread_local! {
    static WORKER_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static WARM_LIST: std::cell::RefCell<
        Option<(crate::allocators::Lease, windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList)>,
    > = const { std::cell::RefCell::new(None) };
}

static WARMED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn warm_mesh(p: &HostPipeline) {
    use windows::core::Interface;
    let Some(host) = crate::host::host() else { return };
    let began = Instant::now();
    WARM_LIST.with_borrow_mut(|slot| {
        let opened = match slot.take() {
            Some((lease, list)) => {
                drop(lease);
                crate::allocators::open(crate::allocators::DIRECT, &list).map(|lease| (lease, list))
            }
            None => crate::allocators::create(crate::allocators::DIRECT, &host.device),
        };
        let Ok((lease, list)) = opened else { return };
        unsafe {
            list.SetGraphicsRootSignature(&p.root);
            p.first_bind.run(p.pso.as_raw() as usize, || list.SetPipelineState(&p.pso));
            if let Ok(l6) = list.cast::<windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList6>() {
                l6.DispatchMesh(1, 1, 1);
            }
            let _ = list.Close();
        }
        lease.closed();
        *slot = Some((lease, list));
    });
    WARMED[0].fetch_add(1, Ordering::Relaxed);
    WARMED[1].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    let n = WARMED[0].load(Ordering::Relaxed);
    if n <= 16 || n.is_power_of_two() {
        tracing::info!(
            warmed = n,
            ms_so_far = WARMED[1].load(Ordering::Relaxed) / 1000,
            this_ms = began.elapsed().as_millis() as u64,
            "pipelines: a mesh pipeline made in play drawn with once on its worker (LEILA_MESH_WARM=1)"
        );
    }
}

fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut started = 0usize;
        let (steady, while_held, in_play) = worker_count();
        super::compiler_guard::install();
        #[cfg(all(windows, target_arch = "x86_64"))]
        let plan = crate::affinity::plan(while_held);
        for _ in 0..while_held {
            let slot = started;
            #[cfg(all(windows, target_arch = "x86_64"))]
            let worker_cpu = plan.get(slot).copied();
            let mut builder = std::thread::Builder::new().name(format!("leila-pipelines-{slot}"));
            if let Some(stack) = worker_stack() {
                builder = builder.stack_size(stack);
            }
            let spawned = builder.spawn(move || {
                    register_worker(slot);
                    #[cfg(all(windows, target_arch = "x86_64"))]
                    let worker_cpu = worker_cpu.filter(|_| crate::affinity::unrestricted_thread());
                    #[cfg(not(all(windows, target_arch = "x86_64")))]
                    let worker_cpu = None::<usize>;
                    WORKER_THREAD.set(true);
                    let spare = (Mutex::new(()), AtomicU8::new(BOOST_NONE));
                    let (lock, mark) = match (PRIORITY_LOCKS.get(slot), BOOSTED.get(slot)) {
                        (Some(lock), Some(mark)) => (lock, mark),
                        _ => (&spare.0, &spare.1),
                    };
                    let mut raised: Option<bool> = None;
                    let hold_phases = pipeline_hold_phases();
                    let mut parked = false;
                    loop {
                        if hold_phases {
                            if parks(slot, steady, title_waits_on_queue()) {
                                if !parked {
                                    parked = true;
                                    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).done(slot);
                                    WORKERS.fetch_sub(1, Ordering::Relaxed);
                                }
                                std::thread::sleep(PARKED_LOOK);
                                continue;
                            }
                            if parked {
                                parked = false;
                                WORKERS.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        let asked = Instant::now();
                        let Some(p) = next(slot, steady, while_held, in_play) else {
                            QUEUE.lock().unwrap_or_else(|e| e.into_inner()).done(slot);
                            WORKERS.fetch_sub(1, Ordering::Relaxed);
                            tracing::debug!(worker = slot, "host pipeline workers: one ends");
                            return;
                        };
                        if boost_on_pop(lock, mark, &p, || set_own_thread_priority(true)) {
                            BOOSTS.fetch_add(1, Ordering::Relaxed);
                        }
                        let want = raised_now(title_waits_on_queue(), raise_in_hold());
                        raised = set_own_priority(lock, mark, raised, want, |normal| {
                            set_own_thread_priority(normal);
                        });
                        let began = Instant::now();
                        BUSY.fetch_add(1, Ordering::Relaxed);
                        {
                            let _making = Making::new(&p.maker, worker_id(slot));
                            let _guarded = super::compiler_guard::Making::new(&p);
                            p.make(worker_cpu);
                        }
                        BUSY.fetch_sub(1, Ordering::Relaxed);
                        raised = after_made(lock, mark, raised);
                        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                        WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                        finished(&p);
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "host pipeline workers: one not started");
            } else {
                WORKERS.fetch_add(1, Ordering::Relaxed);
                started += 1;
            }
        }
        started > 0
    })
}

fn raise_in_hold() -> bool {
    static RAISE: OnceLock<bool> = OnceLock::new();
    *RAISE.get_or_init(|| parse_raise_in_hold(std::env::var("LEILA_PIPELINE_HOLD_PRIORITY").ok().as_deref()))
}

fn parse_raise_in_hold(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("normal" | "1") => true,
        Some("below" | "below_normal" | "0") => false,
        _ => RAISE_IN_HOLD_DEFAULT,
    }
}

const RAISE_IN_HOLD_DEFAULT: bool = false;

fn raised_now(holding: bool, raise_in_hold: bool) -> bool {
    holding && raise_in_hold
}

const BOOSTABLE: usize = 64;

static WORKER_HANDLES: [AtomicUsize; BOOSTABLE] = [const { AtomicUsize::new(0) }; BOOSTABLE];

const BOOST_NONE: u8 = 0;
const BOOST_CHECKING: u8 = 1;
const BOOST_RAISED: u8 = 2;

static BOOSTED: [AtomicU8; BOOSTABLE] = [const { AtomicU8::new(BOOST_NONE) }; BOOSTABLE];

static PRIORITY_LOCKS: [Mutex<()>; BOOSTABLE] = [const { Mutex::new(()) }; BOOSTABLE];

fn worker_id(i: usize) -> u32 {
    u32::try_from(i + 1).unwrap_or(u32::MAX)
}

fn set_own_thread_priority(normal: bool) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let priority = if normal { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_BELOW_NORMAL };
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

fn register_worker(i: usize) {
    use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
    };
    let Some(slot) = WORKER_HANDLES.get(i) else { return };
    let mut handle: HANDLE = std::ptr::null_mut();
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            0,
        )
    } != 0;
    if duplicated {
        slot.store(handle as usize, Ordering::Release);
    } else {
        tracing::debug!(worker = i, "host pipeline workers: no handle to raise one by, waits on it are not boosted");
    }
}

fn boost_target(maker: u32, made: bool) -> Option<usize> {
    let i = usize::try_from(maker).ok()?.checked_sub(1)?;
    (!made && i < BOOSTABLE).then_some(i)
}

fn raise_marked(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    still_making: impl FnOnce() -> bool,
    raise: impl FnOnce() -> bool,
) -> bool {
    if mark.load(Ordering::Acquire) == BOOST_RAISED {
        return false;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return false;
    }
    mark.store(BOOST_CHECKING, Ordering::SeqCst);
    if still_making() && raise() {
        mark.store(BOOST_RAISED, Ordering::SeqCst);
        return true;
    }
    mark.store(BOOST_NONE, Ordering::SeqCst);
    false
}

fn after_made(lock: &Mutex<()>, mark: &AtomicU8, raised: Option<bool>) -> Option<bool> {
    if mark.load(Ordering::SeqCst) == BOOST_NONE {
        return raised;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.swap(BOOST_NONE, Ordering::SeqCst) == BOOST_RAISED { None } else { raised }
}

fn set_own_priority(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    raised: Option<bool>,
    want: bool,
    set: impl FnOnce(bool),
) -> Option<bool> {
    if raised == Some(want) {
        return raised;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return raised;
    }
    set(want);
    Some(want)
}

fn boost_on_pop(lock: &Mutex<()>, mark: &AtomicU8, p: &Pending, raise: impl FnOnce() -> bool) -> bool {
    p.asked.load(Ordering::Relaxed) != u64::MAX && raise_marked(lock, mark, || true, raise)
}

fn boost_maker_in(p: &Pending, locks: &[Mutex<()>], marks: &[AtomicU8], raise: impl FnOnce(usize) -> bool) -> bool {
    let target = || boost_target(p.maker.load(Ordering::SeqCst), p.made.get().is_some());
    let Some(i) = target() else { return false };
    let (Some(lock), Some(mark)) = (locks.get(i), marks.get(i)) else { return false };
    raise_marked(lock, mark, || target() == Some(i), || raise(i))
}

fn boost_maker(p: &Pending) {
    let raised = boost_maker_in(p, &PRIORITY_LOCKS, &BOOSTED, |i| {
        let handle = WORKER_HANDLES[i].load(Ordering::Acquire);
        handle != 0
            && unsafe {
                use windows_sys::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_NORMAL};
                SetThreadPriority(handle as windows_sys::Win32::Foundation::HANDLE, THREAD_PRIORITY_NORMAL) != 0
            }
    });
    if raised {
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
}

static BOOSTS: AtomicU64 = AtomicU64::new(0);

struct Making<'a> {
    slot: &'a AtomicU32,
    id: u32,
}

impl<'a> Making<'a> {
    fn new(slot: &'a AtomicU32, id: u32) -> Self {
        Self { slot, id }
    }
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        let _ = self.slot.compare_exchange(self.id, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static PEAK: AtomicU64 = AtomicU64::new(0);

static HOLD_PEAK: AtomicU64 = AtomicU64::new(0);

fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_asked_for = RELEASED_ASKED.load(Ordering::Relaxed),
            drawn_created = DRAWN_CREATED.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

const AMD_CUTSCENE_COMPUTE: &str = "3e28ebd6128bd351";

static GLASS_SAFE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static HOST_IDS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn set_glass_safe(vendor: u32, device: u32) {
    GLASS_SAFE.store(glass_safe_card(vendor, device), std::sync::atomic::Ordering::Relaxed);
    HOST_IDS.store(u64::from(vendor) << 32 | u64::from(device), std::sync::atomic::Ordering::Relaxed);
}

fn glass_safe_card(vendor: u32, device: u32) -> bool {
    vendor == 0x1002 && matches!(device, 0x73a0..=0x73ff | 0x7420..=0x743f | 0x7440..=0x749f)
}

#[test]
fn the_glass_prepass_is_made_on_rx6000_and_rx7000_cards_only() {
    for (device, safe) in [(0x73df, true), (0x743f, true), (0x744c, true), (0x747e, true), (0x7480, true)] {
        assert_eq!(glass_safe_card(0x1002, device), safe, "{device:#x}");
    }
    for (vendor, device) in [(0x1002, 0x7550), (0x1002, 0x7590), (0x1002, 0x731f), (0x1002, 0x1638), (0x10de, 0x73df)] {
        assert!(!glass_safe_card(vendor, device), "{vendor:#x} {device:#x}");
    }
}

const AMD_MESH_RX9000: &str = "06a8af4c912176a2";

const AMD_MESH_ASKED: &str = "4cc64e0e379e2541";

fn amd_rx9000(device_id: u32) -> bool {
    device_id & 0xff00 == 0x7500
}

fn parse_amd_leave_out(value: Option<&str>, rx9000: bool) -> Vec<String> {
    let value = match value.map(str::trim) {
        None | Some("") => return Vec::new(),
        Some(v) => v,
    };
    if matches!(value.to_ascii_lowercase().as_str(), "off" | "0" | "none") {
        return Vec::new();
    }
    let mut list = Vec::new();
    for token in value.split(',').map(|t| t.trim().to_ascii_lowercase()) {
        let add = match token.as_str() {
            "default" if rx9000 => AMD_MESH_RX9000.to_owned(),
            "default" => continue,
            "on" | "1" => AMD_MESH_RX9000.to_owned(),
            h if h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()) => token,
            _ => continue,
        };
        if !list.contains(&add) {
            list.push(add);
        }
    }
    list
}

fn amd_leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let ids = HOST_IDS.load(Ordering::Relaxed);
        let (vendor, device) = ((ids >> 32) as u32, ids as u32);
        if vendor != 0x1002 {
            return Vec::new();
        }
        parse_amd_leave_out(std::env::var("LEILA_AMD_LEAVE_OUT").ok().as_deref(), amd_rx9000(device))
    })
}

fn amd_leave_out_why(hash: &str) -> &'static str {
    match hash {
        AMD_MESH_RX9000 => {
            "AMD RX 9000: the driver loses the device at this mesh program's dispatch (LEILA_AMD_LEAVE_OUT=off draws it)"
        }
        AMD_MESH_ASKED => "AMD: named in LEILA_AMD_LEAVE_OUT (mesh program of a second crash record)",
        _ => "AMD: named in LEILA_AMD_LEAVE_OUT",
    }
}

fn say_amd_left_out() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        let list = amd_leave_out();
        if list.is_empty() {
            return;
        }
        let out: Vec<String> = list.iter().map(|h| format!("{h} ({})", amd_leave_out_why(h))).collect();
        tracing::info!(
            count = out.len(),
            "pipelines left out by LEILA_AMD_LEAVE_OUT (their draws and dispatches are skipped): {}",
            out.join("; ")
        );
    });
}

fn parse_leave_out(value: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut hashes = Vec::new();
    let mut invalid = Vec::new();
    for raw in value.unwrap_or_default().split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let hash = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token)
            .to_ascii_lowercase();
        if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            if !hashes.contains(&hash) {
                hashes.push(hash);
            }
        } else {
            invalid.push(token.to_owned());
        }
    }
    (hashes, invalid)
}

fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = std::env::var("LEILA_LEAVE_OUT").ok();
        let (hashes, invalid) = parse_leave_out(value.as_deref());
        if !invalid.is_empty() {
            tracing::warn!(
                invalid = ?invalid,
                valid = hashes.len(),
                "LEILA_LEAVE_OUT ignored invalid shader hash entries"
            );
        }
        hashes
    })
}

fn amd_glass_left_out(shaders: &[Arc<Shader>]) -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var("LEILA_AMD_GLASS_PREPASS").ok().as_deref().map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    });
    if asked.unwrap_or_else(|| GLASS_SAFE.load(std::sync::atomic::Ordering::Relaxed)) {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    is_amd && shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(AMD_GLASS_PREPASS))
}

fn amd_cutscene_left_out_rule(is_amd: bool, keep: bool) -> bool {
    is_amd && !keep
}

fn amd_cutscene_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(|| match std::env::var("LEILA_AMD_CUTSCENE_COMPUTE").ok().as_deref().map(str::trim) {
        Some("1" | "on") => true,
        Some("0" | "off") => false,
        _ => false,
    });
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    amd_cutscene_left_out_rule(is_amd, keep)
        && shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(AMD_CUTSCENE_COMPUTE))
}

#[cfg(test)]
mod cutscene_left_out_tests {
    use super::{AMD_CUTSCENE_COMPUTE, amd_cutscene_left_out_rule};

    #[test]
    fn the_cutscene_compute_is_left_out_on_amd_only_unless_kept() {
        assert!(amd_cutscene_left_out_rule(true, false));
        assert!(!amd_cutscene_left_out_rule(true, true));
        assert!(!amd_cutscene_left_out_rule(false, false));
        assert!(!amd_cutscene_left_out_rule(false, true));
        assert_eq!(AMD_CUTSCENE_COMPUTE.len(), 16);
        assert_eq!(AMD_CUTSCENE_COMPUTE, AMD_CUTSCENE_COMPUTE.to_ascii_lowercase());
    }
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    say_amd_left_out();
    if crate::cullfirst::on() && shaders.iter().any(|s| s.cull) {
        return None;
    }
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some("named in LEILA_LEAVE_OUT");
    }
    let amd = amd_leave_out();
    if let Some(s) = shaders.iter().find(|s| amd.iter().any(|h| s.hash.eq_ignore_ascii_case(h))) {
        return Some(amd_leave_out_why(&s.hash.to_ascii_lowercase()));
    }
    if amd_glass_left_out(shaders) {
        return Some("AMD amdxc64 breakable-glass prepass crash workaround, RX 9000 and unknown AMD cards (LEILA_AMD_GLASS_PREPASS=1 keeps it)");
    }
    if amd_cutscene_left_out(shaders) {
        return Some("AMD first-cutscene compute page fault workaround (LEILA_AMD_CUTSCENE_COMPUTE=1 keeps it)");
    }
    None
}

fn preload_done(made: u64) {
    super::blobs::save_created();
    let limit = Duration::from_secs(flush_limit_s(std::env::var("LEILA_PRELOAD_FLUSH_S").ok().as_deref()));
    let began = Instant::now();
    while !flushed(super::blobs::queued_writes(), began.elapsed(), limit) {
        std::thread::sleep(Duration::from_millis(100));
    }
    super::readpack::wait();
    let not_written = super::blobs::queued_writes();
    tracing::info!(made, blobs_not_written = not_written, "pipelines: preload done, leaving");
    std::process::exit(0);
}

pub(crate) fn preload_list(each: &mut dyn FnMut(u64, u64)) -> Option<(usize, u64)> {
    crate::host::host()?;
    HOLD.store(true, Ordering::Relaxed);
    super::manifest::load();
    let with_variant = super::created::quads();
    let from = FINISHED.load(Ordering::Relaxed);
    let mut queued = 0usize;
    let read = super::blobs::dir().map(|dir| {
        super::created::read_listed(dir, |pending| {
            let p = shared(pending);
            queue(&p);
            queued += 1;
            if let Some(g) = p.graphics.as_deref()
                && (with_variant.contains(p.key()) || (quad_prewarm() && g.takes_quad_mask()))
            {
                queue(&shared(Pending::quad_of(&p)));
                queued += 1;
            }
            p
        })
    });
    match read {
        Some(Ok(read)) => {
            super::created::seed(read);
        }
        Some(Err(e)) => tracing::warn!(error = %e, "pipelines: the listed creations could not be read"),
        None => {}
    }
    LISTED_QUEUED.store(true, Ordering::Relaxed);
    let stall = Duration::from_secs(PRELOAD_STALL_S);
    let mut last = (u64::MAX, Instant::now());
    let made = loop {
        let waiting = WAITING.load(Ordering::Relaxed);
        let made = FINISHED.load(Ordering::Relaxed).saturating_sub(from);
        each(made, made + waiting);
        if waiting == 0 {
            break made;
        }
        if made != last.0 {
            last = (made, Instant::now());
        } else if last.1.elapsed() >= stall {
            tracing::warn!(made, waiting, "preload: nothing made for {PRELOAD_STALL_S} s, leaving the rest to the game");
            break made;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    HOLD.store(false, Ordering::Relaxed);
    super::blobs::save_created();
    let limit = Duration::from_secs(PRELOAD_FLUSH_S);
    let began = Instant::now();
    while !flushed(super::blobs::queued_writes(), began.elapsed(), limit) {
        std::thread::sleep(Duration::from_millis(100));
    }
    Some((queued, made))
}

const PRELOAD_FLUSH_S: u64 = 120;

fn preload_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn flush_limit_s(value: Option<&str>) -> u64 {
    value.and_then(|s| s.trim().parse().ok()).unwrap_or(PRELOAD_FLUSH_S)
}

const PRELOAD_STALL_S: u64 = 300;

fn flushed(queued: u64, waited: Duration, limit: Duration) -> bool {
    waited >= limit || (queued == 0 && waited >= Duration::from_secs(1).min(limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cached_description_keys_as_the_plain_hash_does() {
        let hash = "0123456789abcdef";
        let long = "s".repeat(1100);
        let name_sets: [&[(&str, &str)]; 6] = [
            &[],
            &[("compute", hash)],
            &[("vertex", hash), ("pixel", hash)],
            &[("mesh", hash), ("amplification", hash), ("pixel", hash)],
            &[(&long[..1008], hash)],
            &[(&long, hash)],
        ];
        let lengths = [0, 1, 950, 981, 982, 1001, 1023, 1024, 1025, 2000, 2047, 2048, 2049, 3071, 3072, 4095, 4096, 4097, 5000, 8192, 9001];
        for len in lengths {
            let text: String = (0..len).map(|i| char::from(b'!' + (i * 7 % 90) as u8)).collect();
            let described = Described::new(text.clone());
            for names in name_sets.iter().chain(&name_sets) {
                let plain = key_of_described(names.iter().copied(), &text);
                assert_eq!(described.key(names.iter().copied()), plain, "text of {len} bytes after {names:?}");
            }
        }
    }

    #[test]
    fn different_hashes_of_the_same_length_share_only_the_right_subtrees() {
        let text = "s".repeat(4097);
        let described = Described::new(text.clone());
        let first = [("compute", "0123456789abcdef")];
        let second = [("compute", "fedcba9876543210")];

        let first_plain = key_of_described(first.iter().copied(), &text);
        let second_plain = key_of_described(second.iter().copied(), &text);
        assert_ne!(first_plain, second_plain);

        assert_eq!(described.key(first.iter().copied()), first_plain);
        assert_eq!(described.key(second.iter().copied()), second_plain);
        assert_eq!(described.key(first.iter().copied()), first_plain);
    }

    #[test]
    fn the_warm_manifest_loads_before_the_hold_pack() {
        let order = std::cell::RefCell::new(Vec::new());
        load_listed_caches(
            Some(Path::new("pipelines")),
            || order.borrow_mut().push("manifest"),
            |dir| {
                assert_eq!(dir, Path::new("pipelines"));
                order.borrow_mut().push("pack");
            },
        );
        assert_eq!(order.borrow().as_slice(), &["manifest", "pack"][..]);
        order.borrow_mut().clear();
        load_listed_caches(None, || order.borrow_mut().push("manifest"), |_| order.borrow_mut().push("pack"));
        assert_eq!(order.borrow().as_slice(), &["manifest"][..], "no folder: no pack");
    }

    #[test]
    fn a_paused_guard_is_sampled_with_every_retention_setting_off() {
        assert!(commit_sample_wanted(false, false, true));
        assert!(!commit_sample_wanted(false, false, false));
        assert!(commit_sample_wanted(true, false, false));
        assert!(commit_sample_wanted(false, true, false));
    }

    #[test]
    fn the_page_file_query_runs_once_per_interval_however_often_it_is_asked() {
        let cell = Mutex::new(None);
        let reads = std::cell::Cell::new(0u32);
        let read = || {
            reads.set(reads.get() + 1);
            u64::from(reads.get()) << 30
        };
        let start = Instant::now();
        let every = Duration::from_secs(30);
        for k in 0..1000u64 {
            assert_eq!(
                cached(&cell, start + Duration::from_millis(k * 20), every, read),
                1 << 30
            );
        }
        assert_eq!(reads.get(), 1);
        assert_eq!(cached(&cell, start + every, every, read), 2 << 30);
        assert_eq!(
            cached(&cell, start + every + Duration::from_secs(1), every, read),
            2 << 30
        );
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn a_made_pipeline_wakes_its_waiter_and_never_loses_the_wake() {
        for round in 0..200u32 {
            let p = Arc::new(Pending::new(Vec::new(), None));
            let waiter = {
                let p = p.clone();
                std::thread::spawn(move || {
                    let began = Instant::now();
                    until_made(&p, Duration::from_secs(10));
                    (p.made.get().is_some(), began.elapsed())
                })
            };
            if round % 2 == 0 {
                std::thread::yield_now();
            }
            let _ = p.made.set(None);
            p.announce();
            let (made, took) = waiter.join().unwrap();
            assert!(made);
            assert!(took < Duration::from_secs(5), "round {round} woke after {took:?}");
        }
    }

    #[test]
    fn an_amd_card_makes_at_most_eight_at_once() {
        assert_eq!(amd_capped((18, 24), true, false), (8, 8));
        assert_eq!(amd_capped((4, 4), true, false), (4, 4));
        assert_eq!(amd_capped((18, 24), false, false), (18, 24));
    }

    #[test]
    fn rdna4_preload_cap_is_opt_in_and_only_affects_amd_rdna4() {
        assert_eq!(amd_capped((18, 24), true, true), (4, 4));
        assert_eq!(amd_capped((2, 2), true, true), (2, 2));
        assert_eq!(amd_capped((18, 24), false, true), (18, 24));

        assert!(!rdna4_preload_cap_requested(None));
        for value in ["0", "off", "false", "no", "", "other"] {
            assert!(!rdna4_preload_cap_requested(Some(value)), "{value:?}");
        }
        for value in ["1", "on", "TRUE", "yes", " 1 "] {
            assert!(rdna4_preload_cap_requested(Some(value)), "{value:?}");
        }

        for (vendor, device, rdna4) in [
            (0x1002, 0x7550, true),
            (0x1002, 0x7551, true),
            (0x1002, 0x7590, true),
            (0x1002, 0x747e, false),
            (0x1002, 0x73df, false),
            (0x10de, 0x7550, false),
        ] {
            assert_eq!(crate::host::Host::rdna4_adapter(vendor, device), rdna4, "{vendor:#x}:{device:#x}");
        }
    }

    #[test]
    fn an_ask_skips_the_lock_only_where_it_cannot_change_anything() {
        assert!(skips_lock(REQUESTED, REQUESTED));
        assert!(!skips_lock(QUEUED, REQUESTED));
        assert!(!skips_lock(MAKING, REQUESTED));
        assert!(!skips_lock(NOT_QUEUED, REQUESTED));
        assert!(skips_lock(QUEUED, QUEUED));
        assert!(skips_lock(MAKING, QUEUED));
        assert!(!skips_lock(NOT_QUEUED, QUEUED));
    }

    #[test]
    fn the_world_load_marks_at_most_its_cap_and_none_when_commit_is_low() {
        assert!(world_load_may_mark(0, false));
        assert!(world_load_may_mark(WORLD_LOAD_MAX - 1, false));
        assert!(!world_load_may_mark(WORLD_LOAD_MAX, false));
        assert!(!world_load_may_mark(0, true));
    }

    #[test]
    fn a_warmed_pipeline_is_queued_again_only_for_the_world_load() {
        assert!(!queue_skips_warmed(false, false));
        assert!(!queue_skips_warmed(false, true));
        assert!(queue_skips_warmed(true, false));
        assert!(!queue_skips_warmed(true, true));
    }

    #[test]
    fn world_load_window_needs_the_detour_and_closes() {
        let ended = 10_000;
        assert!(in_world_load(true, false, false, ended, ended + 5_000));
        assert!(!in_world_load(false, false, false, ended, ended + 5_000));
        assert!(!in_world_load(true, true, false, ended, ended + 5_000));
        assert!(!in_world_load(true, false, false, 0, 5_000));
        assert!(!in_world_load(true, false, true, ended, ended + 5_000));
        assert!(in_world_load(true, false, false, ended, ended + WORLD_LOAD_WINDOW_MS - 1));
        assert!(!in_world_load(true, false, false, ended, ended + WORLD_LOAD_WINDOW_MS));
    }

    #[test]
    fn keep_world_load_is_off_unless_one() {
        assert!(!parse_keep_world_load(None));
        assert!(parse_keep_world_load(Some("1")));
        assert!(parse_keep_world_load(Some(" 1 ")));
        assert!(!parse_keep_world_load(Some("")));
        assert!(!parse_keep_world_load(Some("junk")));
        assert!(!parse_keep_world_load(Some("0")));
        assert!(!parse_keep_world_load(Some(" 0 ")));
    }

    #[test]
    fn commit_headroom_saturates_at_zero() {
        let commit = SystemCommit {
            used: 60 << 30,
            limit: 64 << 30,
            physical_available: 8 << 30,
            physical_total: 32 << 30,
            ceiling: 64 << 30,
        };
        assert_eq!(commit.headroom(), 4 << 30);
        let over_limit = SystemCommit { used: 65 << 30, ..commit };
        assert_eq!(over_limit.headroom(), 0);
    }

    #[test]
    fn headroom_counts_what_the_page_file_can_still_grow() {
        const GIB: u64 = 1 << 30;
        let pf = PageFile {
            size: 8 * GIB,
            most: 24 * GIB,
            volume_free: 500 * GIB,
        };
        let growable = growth_of(&[(pf, 'C')]);
        assert_eq!(growable, 16 * GIB);
        let commit = SystemCommit {
            used: 37_387 << 20,
            limit: 40_084 << 20,
            physical_available: 8 * GIB,
            physical_total: 32 * GIB,
            ceiling: (40_084 << 20) + growable,
        };
        assert!(commit.headroom() > 18 * GIB);
        assert!(!drawn_commit_headroom_low(commit.headroom()));
        assert_eq!(commit.growable(), 16 * GIB);

        assert_eq!(
            growth_of(&[(
                PageFile {
                    most: 8 * GIB,
                    ..pf
                },
                'C'
            )]),
            0
        );
        assert_eq!(
            growth_of(&[(
                PageFile {
                    volume_free: 3 * GIB,
                    ..pf
                },
                'C'
            )]),
            3 * GIB
        );
        let d = PageFile {
            size: GIB,
            most: 5 * GIB,
            volume_free: 2 * GIB,
        };
        assert_eq!(
            growth_of(&[
                (
                    PageFile {
                        volume_free: 10 * GIB,
                        ..pf
                    },
                    'C'
                ),
                (d, 'C')
            ]),
            10 * GIB
        );
        assert_eq!(growth_of(&[(pf, 'C'), (d, 'D')]), 18 * GIB);
        assert_eq!(growth_of(&[]), 0);
    }

    #[test]
    fn page_file_names_give_their_drive() {
        assert_eq!(page_file_volume("\\??\\C:\\pagefile.sys"), Some('C'));
        assert_eq!(page_file_volume("d:\\pagefile.sys"), Some('D'));
        assert_eq!(
            page_file_volume("\\Device\\HarddiskVolume3\\pagefile.sys"),
            None
        );
        assert_eq!(page_file_volume(""), None);
    }

    #[test]
    fn a_page_file_grown_after_the_reading_is_not_counted_twice() {
        const GIB: u64 = 1 << 30;
        let ceiling = 40 * GIB + 16 * GIB;
        let grown = SystemCommit {
            used: 50 * GIB,
            limit: 44 * GIB,
            physical_available: 8 * GIB,
            physical_total: 32 * GIB,
            ceiling,
        };
        assert_eq!(grown.headroom(), 6 * GIB);
        assert_eq!(grown.growable(), 12 * GIB);
        let raised = SystemCommit {
            used: 50 * GIB,
            limit: 60 * GIB,
            physical_available: 8 * GIB,
            physical_total: 32 * GIB,
            ceiling,
        };
        assert_eq!(raised.headroom(), 10 * GIB);
        assert_eq!(raised.growable(), 0);
    }

    #[test]
    fn the_page_file_list_is_walked_only_over_whole_entries() {
        let chain = |nexts: &'static [(usize, u32)]| {
            move |at: usize| nexts.iter().find(|n| n.0 == at).map_or(0, |n| n.1)
        };
        assert_eq!(entry_offsets(0, 48, chain(&[])), Vec::<usize>::new());
        assert_eq!(entry_offsets(40, 48, chain(&[])), Vec::<usize>::new());
        assert_eq!(entry_offsets(48, 48, chain(&[(0, 0)])), vec![0]);
        assert_eq!(entry_offsets(160, 48, chain(&[(0, 56), (56, 56), (112, 0)])), vec![0, 56, 112]);
        assert_eq!(entry_offsets(80, 48, chain(&[(0, 56)])), vec![0]);
        assert_eq!(entry_offsets(200, 48, chain(&[(0, 8)])), vec![0]);
        assert_eq!(entry_offsets(100, 48, chain(&[(0, u32::MAX)])), vec![0]);
    }

    #[test]
    fn the_page_file_query_reads_on_this_machine() {
        let _ = page_file_growth();
    }

    #[test]
    fn only_disk_warmed_unasked_pipelines_become_eligible_for_recreation() {
        let base = Arc::new(Pending::new(Vec::new(), None));
        let quad = Pending::quad_of(&base);
        for pipeline in [&*base, &quad] {
            pipeline.queue_state.store(MAKING, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(true));
            assert!(!pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(0, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(false));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(u64::MAX, Ordering::Relaxed);
            assert!(pipeline.release_if_unasked(false));
            assert!(pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        }
    }

    #[test]
    fn preload_runs_only_when_asked_for() {
        assert!(!preload_asked(None));
        for off in ["0", "0 ", " 0", "", " ", "off", "OFF", "false", "no"] {
            assert!(!preload_asked(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "True", "yes"] {
            assert!(preload_asked(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn flush_limit_reads_a_padded_number() {
        assert_eq!(flush_limit_s(None), PRELOAD_FLUSH_S);
        assert_eq!(flush_limit_s(Some("30")), 30);
        assert_eq!(flush_limit_s(Some("30 ")), 30);
        assert_eq!(flush_limit_s(Some("soon")), PRELOAD_FLUSH_S);
    }

    #[test]
    fn a_hidden_bar_comes_back_for_a_long_wait_at_the_start() {
        assert!(bar_shown(true, false, 0) && bar_shown(true, true, 0));
        assert!(!bar_shown(false, false, 600_000));
        assert!(!bar_shown(false, true, 14_999));
        assert!(bar_shown(false, true, 15_000));
    }

    #[test]
    fn the_pace_tells_the_time_left_once_the_queue_stands() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut meter = PaceMeter::default();
        assert_eq!(meter.pace(at(0), 0, 9000, false), None);
        assert_eq!(meter.pace(at(1), 100, 8900, true), None);
        assert_eq!(meter.pace(at(3), 300, 8700, true), None);
        let pace = meter.pace(at(6), 600, 8400, true);
        assert_eq!(pace, Some(Pace { a_second: 100, left_s: 84 }));
        assert_eq!(meter.pace(at(7), 5000, 4000, true), pace);
        let mut still = PaceMeter::default();
        still.pace(at(0), 10, 5, true);
        assert_eq!(still.pace(at(10), 10, 5, true), None);
        assert_eq!(meter.pace(at(9), 9000, 0, true), None);
        assert!(pace_text(Pace { a_second: 1200, left_s: 84 }).contains('2'));
        assert!(!pace_text(Pace { a_second: 5, left_s: 20 }).contains("20"));
    }

    #[test]
    fn progress_distinguishes_cache_skips_from_new_creations() {
        use crate::overlay::card::grouped;
        use leila_core::i18n::text;
        let warm = CacheCounts { loaded: 2000, skipped: 80000, new: 0 };
        for counts in [
            CacheCounts::default(),
            CacheCounts { skipped: 100, ..Default::default() },
            warm,
            CacheCounts { loaded: 100, skipped: 1900, new: 58000 },
        ] {
            let detail = progress_detail(counts);
            assert!(detail.starts_with(&format!("{} {}", text("overlay.pipelines_loaded"), grouped(counts.loaded))));
            assert!(detail.contains(&format!("{} {}", text("overlay.pipelines_skipped"), grouped(counts.skipped))));
            assert!(detail.ends_with(&format!("{} {}", text("overlay.pipelines_new"), grouped(counts.new))));
        }
        assert_eq!(warm.since(warm), CacheCounts::default());
        let next = CacheCounts { new: 3, ..warm };
        assert_eq!(next.since(warm), CacheCounts { new: 3, ..Default::default() });
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn parse_quad_prewarm_is_on_only_for_one() {
        assert!(!parse_quad_prewarm(None));
        assert!(!parse_quad_prewarm(Some("")));
        assert!(!parse_quad_prewarm(Some("0")));
        assert!(!parse_quad_prewarm(Some("true")));
        assert!(!parse_quad_prewarm(Some("11")));
        assert!(parse_quad_prewarm(Some("1")));
        assert!(parse_quad_prewarm(Some(" 1 ")));
    }

    #[test]
    fn default_workers_are_capped_by_memory_and_never_exceed_the_processors_share() {
        assert_eq!(default_workers_for(12, Some(31)), 9);
        assert_eq!(default_workers_for(12, Some(32)), 9);
        assert_eq!(default_workers_for(24, Some(31)), 12);
        assert_eq!(default_workers_for(12, Some(15)), 4);
        assert_eq!(default_workers_for(12, Some(23)), 6);
        assert_eq!(default_workers_for(12, Some(63)), 9);
        assert_eq!(default_workers_for(12, None), 8);
        assert_eq!(default_workers_for(32, Some(63)), 16);
        assert_eq!(default_workers_for(32, Some(127)), 24);
        assert_eq!(default_workers_for(64, Some(255)), 24);
        assert_eq!(default_workers_for(1, Some(7)), 2);
        assert_eq!(default_workers_for(4, Some(127)), 3);
    }

    #[test]
    fn hold_workers_can_be_capped_by_memory() {
        assert_eq!(hold_workers_for_mode(12, Some(15), false), 12);
        assert_eq!(hold_workers_for_mode(12, Some(23), false), 12);
        assert_eq!(hold_workers_for_mode(12, Some(31), false), 12);
        assert_eq!(hold_workers_for_mode(6, Some(15), false), 6);
        assert_eq!(hold_workers_for_mode(12, Some(15), true), 4);
        assert_eq!(hold_workers_for_mode(12, Some(23), true), 6);
        assert_eq!(hold_workers_for_mode(12, Some(31), true), 12);
        assert_eq!(hold_workers_for_mode(6, Some(15), true), 4);
        assert_eq!(hold_workers_for_mode(32, Some(63), true), 16);
        assert_eq!(hold_workers_for_mode(8, Some(7), true), 4);
        for logical in [1usize, 2, 4, 6, 12, 32, 64] {
            for ram in [None, Some(7), Some(15), Some(23), Some(31), Some(63), Some(255)] {
                let capped = hold_workers_for_mode(logical, ram, true);
                assert!(capped >= default_workers_for(logical, ram), "{logical} {ram:?}");
                assert!(capped <= logical.clamp(2, 24).max(2), "{logical} {ram:?}");
            }
        }
    }

    #[test]
    fn named_preload_worker_presets_are_capped_by_installed_memory_but_numbers_are_not() {
        assert_eq!(requested_workers("high", 32, Some(15)), Some(4));
        assert_eq!(requested_workers(" HIGH ", 32, Some(15)), Some(4));
        assert_eq!(requested_workers("low", 32, Some(15)), Some(4));
        assert_eq!(requested_workers("max", 32, Some(15)), Some(4));
        assert_eq!(requested_workers("high", 32, Some(31)), Some(12));
        assert_eq!(requested_workers("max", 32, Some(31)), Some(12));
        assert_eq!(requested_workers("medium", 8, Some(31)), Some(4));
        assert_eq!(requested_workers("24", 32, Some(15)), Some(24));
        assert_eq!(requested_workers(" 64 ", 32, Some(15)), Some(32));
        assert_eq!(requested_workers("0", 32, Some(15)), Some(1));
        assert_eq!(requested_workers("bogus", 32, Some(15)), None);
    }

    fn pending(stage: &'static str, name: &str) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            container: Default::default(),
            shadow: false,
            builder_spilled: OnceLock::new(),
            translated: OnceLock::new(),
            lists: OnceLock::new(),
            quad: OnceLock::new(),
            unreplaced: OnceLock::new(),
            unreplaced_quad: OnceLock::new(),
            cull: false,
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    fn drained(queue: &mut Queue) -> Vec<String> {
        std::iter::from_fn(|| queue.pop(0)).map(|p| p.shaders[0].hash.clone()).collect()
    }

    #[test]
    fn queue_makes_asked_first_then_compute_then_graphics() {
        let mut queue = Queue::new();
        let [v1, c1, v2, c2] =
            [pending("vertex", "v1"), pending("compute", "c1"), pending("vertex", "v2"), pending("compute", "c2")];
        for p in [&v1, &c1, &v2, &c2] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        assert_eq!(queue.push(&v1, QUEUED), None);
        assert_eq!(queue.push(&v2, REQUESTED), Some(false));
        assert_eq!(drained(&mut queue), ["v2", "c1", "c2", "v1"]);
        assert_eq!(v1.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn hold_switch_parses_all_and_drawn() {
        assert!(!parse_hold_drawn(None));
        assert!(!parse_hold_drawn(Some("all")));
        assert!(!parse_hold_drawn(Some("")));
        assert!(!parse_hold_drawn(Some("1")));
        assert!(parse_hold_drawn(Some("drawn")));
        assert!(parse_hold_drawn(Some(" Drawn ")));
    }

    #[test]
    fn background_workers_parse_within_1_to_32() {
        assert_eq!(parse_background_workers(None), BACKGROUND_WORKERS);
        assert_eq!(parse_background_workers(Some("x")), BACKGROUND_WORKERS);
        assert_eq!(parse_background_workers(Some(" 4 ")), 4);
        assert_eq!(parse_background_workers(Some("0")), 1);
        assert_eq!(parse_background_workers(Some("99")), 32);
    }

    #[test]
    fn role_after_drawn_hold_keeps_one_foreground_and_the_background_workers() {
        assert_eq!(role(0, 12, 2), Role::Foreground);
        assert_eq!(role(1, 12, 2), Role::Any);
        assert_eq!(role(2, 12, 2), Role::Any);
        assert_eq!(role(3, 12, 2), Role::Leave);
        assert_eq!(role(11, 12, 2), Role::Leave);
        assert_eq!(role(0, 1, 2), Role::Any);
        assert_eq!(role(1, 2, 5), Role::Any);
    }

    #[test]
    fn queue_makes_asked_then_first_lane_then_the_rest() {
        let mut queue = Queue::new();
        let [v1, c1, v2, c2] =
            [pending("vertex", "v1"), pending("compute", "c1"), pending("vertex", "v2"), pending("compute", "c2")];
        assert_eq!(queue.push_lane(&v1, QUEUED, false), Some(true));
        assert_eq!(queue.push_lane(&c1, QUEUED, false), Some(true));
        assert_eq!(queue.push_lane(&v2, QUEUED, true), Some(true));
        assert_eq!(queue.push_lane(&c2, QUEUED, true), Some(true));
        assert!(v2.first.load(Ordering::Relaxed));
        assert!(c2.first.load(Ordering::Relaxed));
        assert!(!v1.first.load(Ordering::Relaxed));
        let foreground = |q: &mut Queue| q.pop_lane(0, false).map(|p| p.shaders[0].hash.clone());
        assert_eq!(foreground(&mut queue).as_deref(), Some("v2"));
        assert_eq!(foreground(&mut queue).as_deref(), Some("c2"));
        let requested = pending("pixel", "p3");
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(foreground(&mut queue).as_deref(), Some("p3"));
        assert_eq!(foreground(&mut queue), None);
        let rest = |q: &mut Queue| q.pop_lane(0, true).map(|p| p.shaders[0].hash.clone());
        assert_eq!(rest(&mut queue).as_deref(), Some("c1"));
        assert_eq!(rest(&mut queue).as_deref(), Some("v1"));
        assert_eq!(rest(&mut queue), None);
    }

    #[test]
    fn promoting_requested_entries_keeps_one_entry_each() {
        let mut queue = Queue::new();
        let jobs = ["p0", "p1", "p2"].map(|n| pending("compute", n));
        for p in &jobs {
            assert_eq!(queue.push(p, REQUESTED), Some(true));
        }
        for _ in 0..64 {
            queue.promote_request(&jobs[2]);
        }
        assert_eq!(queue.requested.len(), 3);
        for _ in 0..64 {
            queue.promote_request(&jobs[2]);
        }
        assert_eq!(queue.requested.len(), 3);
        let order: Vec<&str> = queue.requested.iter().map(|p| p.shaders[0].hash.as_str()).collect();
        assert_eq!(order, ["p2", "p0", "p1"]);
        assert_eq!(drained(&mut queue), ["p2", "p0", "p1"]);
    }

    fn shader(stage: &'static str, name: &str) -> Arc<Shader> {
        Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            container: Default::default(),
            shadow: false,
            builder_spilled: OnceLock::new(),
            translated: OnceLock::new(),
            lists: OnceLock::new(),
            quad: OnceLock::new(),
            unreplaced: OnceLock::new(),
            unreplaced_quad: OnceLock::new(),
            cull: false,
        })
    }

    fn took(queue: &mut Queue, worker: usize) -> String {
        let p = queue.pop(worker).expect("a pipeline queued");
        p.shaders.iter().map(|s| s.hash.as_str()).collect::<Vec<_>>().join("+")
    }

    #[test]
    fn graphics_lane_passes_over_a_shader_another_worker_compiles_first() {
        let [m1, m2, m3, m4] = ["m1", "m2", "m3", "m4"].map(|n| shader("mesh", n));
        let [pa, pb, pc, pd, pe, pf, pg] = ["pa", "pb", "pc", "pd", "pe", "pf", "pg"].map(|n| shader("pixel", n));
        let of = |m: &Arc<Shader>, p: &Arc<Shader>| Arc::new(Pending::new(vec![m.clone(), p.clone()], None));
        let mut queue = Queue::new();
        let [a1, a2, b1, c1] = [of(&m1, &pa), of(&m1, &pb), of(&m2, &pc), of(&m3, &pd)];
        for p in [&a1, &a2, &b1, &c1] {
            queue.push(p, QUEUED);
        }
        assert_eq!(took(&mut queue, 0), "m1+pa");
        assert_eq!(took(&mut queue, 1), "m2+pc");
        let asked = of(&m1, &pe);
        queue.push(&asked, REQUESTED);
        assert_eq!(took(&mut queue, 2), "m1+pe");
        assert_eq!(took(&mut queue, 0), "m1+pb");
        assert_eq!(took(&mut queue, 1), "m3+pd");
        let [e1, e2] = [of(&m4, &pf), of(&m4, &pg)];
        queue.push(&e1, QUEUED);
        queue.push(&e2, QUEUED);
        assert_eq!(took(&mut queue, 0), "m4+pf");
        assert_eq!(took(&mut queue, 1), "m4+pg");
        assert!(queue.pop(2).is_none());
        let quad = Pending::quad_of(&a1);
        let [base, variant] = [a1.stage_keys().collect::<Vec<_>>(), quad.stage_keys().collect::<Vec<_>>()];
        assert_eq!(base[0], variant[0]);
        assert_ne!(base[1], variant[1]);
    }

    #[test]
    fn a_workers_done_releases_the_shaders_it_started_but_not_their_started_mark() {
        let [m1, pa, pb] = ["m1", "pa", "pb"].map(|n| shader("mesh", n));
        let of = |m: &Arc<Shader>, p: &Arc<Shader>| Arc::new(Pending::new(vec![m.clone(), p.clone()], None));
        let mut queue = Queue::new();
        let [a1, a2] = [of(&m1, &pa), of(&m1, &pb)];
        for p in [&a1, &a2] {
            queue.push(p, QUEUED);
        }
        let mesh = a1.stage_keys().next().unwrap();
        let pixel = a1.stage_keys().nth(1).unwrap();
        let pb_key = a2.stage_keys().nth(1).unwrap();
        assert!(Arc::ptr_eq(&queue.pop(0).unwrap(), &a1));
        assert_eq!(queue.compiling.get(&mesh), Some(&0));
        assert!(queue.compiling.contains_key(&pixel));
        queue.done(0);
        assert!(queue.compiling.is_empty());
        assert!(queue.started.contains(&mesh) && queue.started.contains(&pixel));
        assert!(Arc::ptr_eq(&queue.pop(1).unwrap(), &a2));
        assert!(!queue.compiling.contains_key(&mesh), "already started: not compiling anew");
        assert!(!queue.compiling.contains_key(&pixel), "already started: not compiling anew");
        assert_eq!(queue.compiling.get(&pb_key), Some(&1), "a2's own pixel key, started now");
    }

    #[test]
    fn queue_passes_over_one_a_title_thread_claimed() {
        let mut queue = Queue::new();
        let [a, b] = [pending("compute", "a"), pending("compute", "b")];
        queue.push(&a, QUEUED);
        queue.push(&b, QUEUED);
        a.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue), ["b"]);
    }

    #[test]
    fn worker_counts_fit_the_free_ram_at_the_start() {
        let gib = 1u64 << 30;
        assert_eq!(fit_to_free_ram((8, 8), None), (8, 8));
        assert_eq!(fit_to_free_ram((8, 8), Some(20 * gib)), (8, 8));
        assert_eq!(fit_to_free_ram((12, 16), Some(48 * gib)), (12, 16));
        assert_eq!(fit_to_free_ram((8, 8), Some(12 * gib)), (8, 8));
        assert_eq!(fit_to_free_ram((8, 8), Some(9 * gib)), (6, 6));
        assert_eq!(fit_to_free_ram((12, 16), Some(16 * gib)), (10, 10));
        assert_eq!(fit_to_free_ram((8, 8), Some(6 * gib - 1)), (3, 3));
        assert_eq!(fit_to_free_ram((8, 8), Some(gib)), (2, 2));
        assert_eq!(fit_to_free_ram((8, 8), Some(0)), (2, 2));
        assert_eq!(fit_to_free_ram((2, 4), Some(0)), (2, 2));
        assert_eq!(fit_to_free_ram((1, 1), Some(0)), (1, 1));
    }

    #[test]
    fn the_bulk_memory_throttle_follows_headroom_with_hysteresis() {
        let gib = 1u64 << 30;
        assert_eq!(BulkLimit::Full.update(None), BulkLimit::Full);
        assert_eq!(BulkLimit::Full.update(Some(64 * gib)), BulkLimit::Full);
        assert_eq!(BulkLimit::Full.update(Some(BULK_LOW_BYTES)), BulkLimit::Full);
        assert_eq!(BulkLimit::Full.update(Some(BULK_LOW_BYTES - 1)), BulkLimit::Low);
        assert_eq!(BulkLimit::Full.update(Some(BULK_CRITICAL_BYTES)), BulkLimit::Low);
        assert_eq!(BulkLimit::Full.update(Some(BULK_CRITICAL_BYTES - 1)), BulkLimit::Critical);
        assert_eq!(BulkLimit::Low.update(Some(BULK_RESUME_BYTES - 1)), BulkLimit::Low);
        assert_eq!(BulkLimit::Low.update(Some(BULK_RESUME_BYTES)), BulkLimit::Full);
        assert_eq!(BulkLimit::Critical.update(Some(BULK_LOW_BYTES - 1)), BulkLimit::Critical);
        assert_eq!(BulkLimit::Critical.update(Some(BULK_LOW_BYTES)), BulkLimit::Low);
        assert_eq!(BulkLimit::Critical.update(None), BulkLimit::Full);
        assert_eq!(BulkLimit::Low.slots(24), THROTTLED_WORKERS);
        assert_eq!(BulkLimit::Critical.slots(24), 1);
        assert_eq!(BulkLimit::Full.slots(24), 24);
        assert_eq!(BulkLimit::Full.slots(0), 1);
    }

    #[test]
    fn the_bulk_throttle_parks_workers_past_the_slots_but_never_worker_zero() {
        let mut queue = Queue::new();
        assert!(!queue.pause_for_memory(3, true, true, || Some(0)));
        let a = pending("compute", "a");
        queue.push(&a, QUEUED);
        assert!(!queue.pause_for_memory(0, true, true, || Some(0)));
        assert!(!queue.pause_for_memory(3, false, true, || Some(0)));
        assert!(!queue.pause_for_memory(3, true, false, || Some(0)));
        assert!(queue.pause_for_memory(1, true, true, || Some(BULK_CRITICAL_BYTES - 1)));
        assert!(queue.pause_for_memory(1, true, true, || Some(BULK_LOW_BYTES - 1)));
        assert!(!queue.pause_for_memory(1, true, true, || Some(BULK_LOW_BYTES)));
        assert!(queue.pause_for_memory(2, true, true, || Some(BULK_LOW_BYTES)));
        assert!(queue.pause_for_memory(2, true, true, || Some(BULK_RESUME_BYTES - 1)));
        assert!(!queue.pause_for_memory(2, true, true, || Some(BULK_RESUME_BYTES)));
    }

    #[test]
    fn hold_priority_switch_parses() {
        assert!(parse_raise_in_hold(Some("normal")));
        assert!(parse_raise_in_hold(Some(" 1 ")));
        assert!(!parse_raise_in_hold(Some("Below")));
        assert!(!parse_raise_in_hold(Some(" 0 ")));
        assert!(!parse_raise_in_hold(None));
        assert!(!parse_raise_in_hold(Some("")));
        assert!(!parse_raise_in_hold(Some("other")));
        assert!(!raised_now(true, parse_raise_in_hold(None)));
    }

    #[test]
    fn the_hold_has_a_worker_for_each_processor_within_the_memory_and_the_extra_leave_after() {
        for cap in [false, true] {
            assert_eq!(hold_workers_for_mode(12, Some(31), cap), 12);
            if !cap {
                assert_eq!(hold_workers_for_mode(12, Some(15), cap), 12);
                assert_eq!(hold_workers_for_mode(16, Some(15), cap), 16);
                assert_eq!(hold_workers_for_mode(32, Some(63), cap), 24);
                assert_eq!(hold_workers_for_mode(64, Some(255), cap), 24);
            }
            assert_eq!(hold_workers_for_mode(16, Some(7), cap), 4);
            assert_eq!(hold_workers_for_mode(1, None, cap), 2);
            for (logical, ram) in [(1, None), (4, Some(7)), (12, Some(31)), (32, Some(127)), (128, Some(15))] {
                assert!(hold_workers_for_mode(logical, ram, cap) >= default_workers_for(logical, ram), "{logical} {ram:?}");
            }
        }
        assert!(!leaves(8, 9, false));
        assert!(!leaves(9, 9, true));
        assert!(leaves(9, 9, false));
        assert!(leaves(11, 9, false));
    }

    #[test]
    fn the_ram_capped_hold_keeps_sixteen_gib_laptops_to_the_memory_cap() {
        assert_eq!(hold_workers_for_mode(12, Some(15), false), 12);
        assert_eq!(hold_workers_for_mode(16, Some(15), false), 16);
        assert_eq!(hold_workers_for_mode(12, Some(7), false), 4);
        assert_eq!(hold_workers_for_mode(12, Some(15), true), 4);
        assert_eq!(hold_workers_for_mode(16, Some(15), true), 4);
        assert_eq!(hold_workers_for_mode(12, Some(23), true), 6);
        assert_eq!(hold_workers_for_mode(16, Some(31), true), 12);
        assert_eq!(hold_workers_for_mode(32, Some(63), true), 16);
        assert_eq!(hold_workers_for_mode(64, Some(255), true), 24);
        assert_eq!(hold_workers_for_mode(12, Some(7), true), 4);
        assert_eq!(hold_workers_for_mode(1, None, true), 2);
        for (logical, ram) in [
            (1, None),
            (4, Some(7)),
            (8, Some(15)),
            (12, Some(15)),
            (16, Some(15)),
            (12, Some(23)),
            (16, Some(31)),
            (32, Some(63)),
            (64, Some(255)),
        ] {
            let capped = hold_workers_for_mode(logical, ram, true);
            let steady = default_workers_for(logical, ram);
            assert!(capped >= steady, "{logical} {ram:?}: {capped} < {steady}");
            assert!(capped <= logical.max(2).min(24), "{logical} {ram:?}: {capped} over the processors");
        }
    }

    #[test]
    fn in_play_worker_cap_retires_extra_workers_only_after_phases_done() {
        assert_eq!(in_play_count(9, 0), 9);
        assert_eq!(in_play_count(9, 2), 2);
        assert_eq!(in_play_count(1, 2), 1);
        assert!(!leaves_for_phase(11, 9, 2, true, false));
        assert!(!leaves_for_phase(11, 9, 2, true, true));
        assert!(!leaves_for_phase(2, 9, 2, false, false));
        assert!(!leaves_for_phase(8, 9, 2, false, false));
        assert!(leaves_for_phase(9, 9, 2, false, false));
        assert!(!leaves_for_phase(0, 9, 2, false, true));
        assert!(!leaves_for_phase(1, 9, 2, false, true));
        assert!(leaves_for_phase(2, 9, 2, false, true));
        assert!(leaves_for_phase(8, 9, 2, false, true));
    }

    #[test]
    fn parse_in_play_worker_cap_reads_a_number_or_off() {
        assert_eq!(parse_in_play_worker_cap(None), 0);
        assert_eq!(parse_in_play_worker_cap(Some("")), 0);
        assert_eq!(parse_in_play_worker_cap(Some("0")), 0);
        assert_eq!(parse_in_play_worker_cap(Some("garbage")), 0);
        assert_eq!(parse_in_play_worker_cap(Some("2")), 2);
        assert_eq!(parse_in_play_worker_cap(Some(" 3 ")), 3);
        assert_eq!(parse_in_play_worker_cap(Some("64")), 32);
    }

    #[test]
    fn a_preload_run_leaves_when_the_writer_has_none_queued_or_at_its_limit() {
        let s = Duration::from_secs;
        assert!(!flushed(5, s(0), s(120)));
        assert!(!flushed(5, s(119), s(120)));
        assert!(flushed(5, s(120), s(120)));
        assert!(!flushed(0, Duration::from_millis(500), s(120)));
        assert!(flushed(0, s(1), s(120)));
        assert!(flushed(0, s(0), s(0)));
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    #[test]
    fn workers_are_raised_only_while_the_title_is_held_and_only_if_asked() {
        assert!(raised_now(true, true));
        assert!(!raised_now(false, true));
        assert!(!raised_now(true, false));
        assert!(!raised_now(false, false));
    }

    #[test]
    fn drawn_pipeline_residency_defaults_on_with_opt_out_and_commit_guard() {
        assert!(parse_keep_drawn_pipelines(None));
        assert!(parse_keep_drawn_pipelines(Some("")));
        assert!(parse_keep_drawn_pipelines(Some("1")));
        assert!(parse_keep_drawn_pipelines(Some("on")));
        assert!(!parse_keep_drawn_pipelines(Some("0")));
        assert!(!parse_keep_drawn_pipelines(Some("off")));
        assert!(!parse_keep_drawn_pipelines(Some("FALSE")));
        assert!(!parse_keep_drawn_pipelines(Some(" no ")));

        assert!(drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1));
        assert!(!drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES));
        assert!(!drawn_commit_headroom_low(16 << 30));
    }

    #[test]
    fn physical_guard_trips_below_one_eighth_available_and_parses_opt_in() {
        const GIB: u64 = 1 << 30;
        assert!(!parse_physical_guard(None));
        assert!(!parse_physical_guard(Some("0")));
        assert!(parse_physical_guard(Some("1")));
        assert!(parse_physical_guard(Some(" on ")));
        assert!(!drawn_physical_headroom_low(4 * GIB, 32 * GIB));
        assert!(drawn_physical_headroom_low(4 * GIB - 1, 32 * GIB));
        assert!(drawn_physical_headroom_low(1 * GIB, 16 * GIB));
        assert!(!drawn_physical_headroom_low(0, 0));
    }

    #[test]
    fn the_physical_ram_floor_parses_and_pauses_with_hysteresis() {
        assert_eq!(retention_ram_floor_mb(None), 0);
        assert_eq!(retention_ram_floor_mb(Some("")), 0);
        assert_eq!(retention_ram_floor_mb(Some(" 0 ")), 0);
        assert_eq!(retention_ram_floor_mb(Some("1536")), 1536);
        assert_eq!(retention_ram_floor_mb(Some("junk")), 0);
        assert_eq!(retention_ram_floor_mb(Some("999999999")), 1 << 20);

        const MIB: u64 = 1 << 20;
        assert!(!retention_ram_low(false, Some(0), 0));
        assert!(!retention_ram_low(true, Some(0), 0));
        assert!(!retention_ram_low(false, None, 1024));
        assert!(retention_ram_low(true, None, 1024));
        assert!(!retention_ram_low(false, Some(2048 * MIB), 1024));
        assert!(!retention_ram_low(false, Some(1024 * MIB), 1024));
        assert!(retention_ram_low(false, Some(1024 * MIB - 1), 1024));
        assert!(retention_ram_low(true, Some(1024 * MIB), 1024));
        assert!(retention_ram_low(true, Some(1536 * MIB - 1), 1024));
        assert!(!retention_ram_low(true, Some(1536 * MIB), 1024));
        assert!(!retention_ram_low(true, Some(4096 * MIB), 1024));
    }

    #[test]
    fn the_commit_pause_ends_once_headroom_is_back_above_the_band() {
        const GIB: u64 = 1 << 30;
        assert!(!drawn_commit_paused(false, 5 * GIB));
        assert!(!drawn_commit_paused(false, 4 * GIB));
        assert!(drawn_commit_paused(false, 4 * GIB - 1));
        assert!(drawn_commit_paused(true, 2 * GIB));
        assert!(drawn_commit_paused(true, 5 * GIB));
        assert!(drawn_commit_paused(true, 6 * GIB - 1));
        assert!(!drawn_commit_paused(true, 6 * GIB));
        assert!(!drawn_commit_paused(true, 16 * GIB));

        let mut paused = false;
        let mut seen = Vec::new();
        for headroom_mib in [9000u64, 2696, 3500, 5000, 7000, 7500, 4500, 3000] {
            paused = drawn_commit_paused(paused, headroom_mib << 20);
            seen.push(paused);
        }
        assert_eq!(seen, [false, true, true, true, false, false, false, true]);
    }

    #[test]
    fn multi_drop_parses_and_only_skips_in_flight_mesh_pipelines() {
        assert!(!parse_multi_drop(None));
        for off in ["", " ", "0", "off", "false", "no", "2"] {
            assert!(!parse_multi_drop(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "true", "YES"] {
            assert!(parse_multi_drop(Some(on)), "{on:?}");
        }
        let b = Some(Duration::from_millis(8));
        for is_mesh in [false, true] {
            assert_eq!(
                budgeted_wait_multi(false, false, is_mesh, u64::MAX, 10, b, true, false),
                BudgetedWait::Wait(Duration::from_millis(8))
            );
            assert_eq!(
                budgeted_wait_multi(false, false, is_mesh, 10, 10, b, true, false),
                BudgetedWait::SkipInFlight
            );
            assert_eq!(
                budgeted_wait_with_flags(false, false, is_mesh, 10, 11, b, true, false, false),
                BudgetedWait::DefaultPath
            );
        }
        assert_eq!(
            budgeted_wait_multi(false, false, true, u64::MAX, 10, b, true, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(budgeted_wait_multi(false, false, true, 10, 11, b, true, true), BudgetedWait::SkipInFlight);
        assert_eq!(
            budgeted_wait_multi(false, false, false, 10, 11, b, true, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(budgeted_wait_multi(true, false, true, 10, 11, b, true, true), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait_multi(false, true, true, 10, 11, b, true, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait_multi(false, false, true, 10, 11, None, true, true), BudgetedWait::DefaultPath);
    }

    #[test]
    fn pending_is_mesh_classifies_mesh_and_quad_variants() {
        assert!(!pending("vertex", "v").is_mesh());
        assert!(!pending("pixel", "p").is_mesh());
        assert!(!pending("compute", "c").is_mesh());
        let mesh = pending("mesh", "m");
        assert!(mesh.is_mesh());
        let quad = Arc::new(Pending::quad_of(&mesh));
        assert!(quad.is_mesh());
        let mixed = Arc::new(Pending::new(vec![shader("vertex", "a"), shader("mesh", "b")], None));
        assert!(mixed.is_mesh());
    }

    #[test]
    fn hold_phases_parses_and_parks_extra_workers_while_not_waiting() {
        assert!(!parse_hold_phases(None));
        assert!(!parse_hold_phases(Some("0")));
        assert!(parse_hold_phases(Some("1")));
        assert!(parse_hold_phases(Some(" on ")));
        assert!(!parks(8, 9, false));
        assert!(!parks(9, 9, true));
        assert!(parks(9, 9, false));
        assert!(parks(11, 9, false));
        assert!(!parks(11, 9, true));
    }

    #[test]
    fn keep_compute_off_by_default_and_reads_unused_words() {
        for off in [None, Some(""), Some("0"), Some(" off "), Some("false"), Some("no"), Some("all")] {
            assert!(!parse_keep_compute(off), "{off:?}");
        }
        for on in [Some("1"), Some("on"), Some("TRUE"), Some("unused"), Some(" yes ")] {
            assert!(parse_keep_compute(on), "{on:?}");
        }
    }

    #[test]
    fn quad_mask_variants_skip_wait_budget_and_same_frame_retries_skip_in_flight() {
        let b = Some(Duration::from_millis(8));
        for lasting in [false, true] {
            for is_quad in [false, true] {
                for dropped_frame in [u64::MAX, 10, 11] {
                    assert_eq!(
                        budgeted_wait(lasting, is_quad, dropped_frame, 11, None, true),
                        BudgetedWait::DefaultPath
                    );
                }
            }
        }
        for is_quad in [false, true] {
            for dropped_frame in [u64::MAX, 10, 11] {
                assert_eq!(
                    budgeted_wait(true, is_quad, dropped_frame, 11, b, true),
                    BudgetedWait::DefaultPath
                );
            }
        }
        assert_eq!(budgeted_wait(false, true, u64::MAX, 10, b, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait(false, true, 10, 10, b, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait(false, true, 10, 11, b, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(
            budgeted_wait(false, false, u64::MAX, 10, b, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(budgeted_wait(false, false, 10, 10, b, true), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait(false, false, 11, 10, b, true), BudgetedWait::SkipInFlight);
        assert_eq!(
            budgeted_wait(false, false, 10, 11, b, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
    }

    #[test]
    fn multi_drop_keeps_the_budget_on_later_frames_for_non_lasting_pipelines() {
        let b = Some(Duration::from_millis(8));
        assert_eq!(
            budgeted_wait_multi(false, false, false, u64::MAX, 10, b, true, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(budgeted_wait_multi(false, false, false, 10, 10, b, true, true), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait_multi(false, false, false, 11, 10, b, true, true), BudgetedWait::SkipInFlight);
        assert_eq!(
            budgeted_wait_multi(false, false, false, 10, 11, b, true, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(
            budgeted_wait_multi(false, false, false, 11, 20, b, true, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(
            budgeted_wait_with_flags(false, false, false, 10, 11, b, true, false, false),
            BudgetedWait::DefaultPath
        );
        assert_eq!(budgeted_wait_multi(false, false, true, 10, 11, b, true, true), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait_multi(true, false, false, 10, 11, b, true, true), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait_multi(false, true, false, 10, 11, b, true, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait_multi(false, false, false, 10, 11, None, true, true), BudgetedWait::DefaultPath);
    }

    #[test]
    fn pipeline_wait_repeat_retries_the_budget_on_later_frames() {
        let b = Some(Duration::from_millis(8));
        for on in ["1", "on", "TRUE", " yes "] {
            assert!(parse_pipeline_wait_repeat(Some(on)), "{on}");
        }
        for off in [None, Some(""), Some("0"), Some("off"), Some("no"), Some("junk")] {
            assert!(!parse_pipeline_wait_repeat(off), "{off:?}");
        }
        let wait = budgeted_wait_with_repeat(false, false, 10, 11, b, true, true);
        assert_eq!(wait, BudgetedWait::Wait(Duration::from_millis(8)));
        assert_eq!(
            budgeted_wait_with_repeat(false, false, 10, 10, b, true, true),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(
            budgeted_wait_with_repeat(false, false, u64::MAX, 11, b, true, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(
            budgeted_wait_with_repeat(true, false, 10, 11, b, true, true),
            BudgetedWait::DefaultPath
        );
        assert_eq!(
            budgeted_wait_with_repeat(false, true, 10, 11, b, true, true),
            BudgetedWait::SkipQuadVariant
        );
        assert_eq!(
            budgeted_wait_with_repeat(false, false, 10, 11, None, true, true),
            BudgetedWait::DefaultPath
        );
        assert_eq!(
            budgeted_wait_with_repeat(false, false, 10, 11, b, true, false),
            BudgetedWait::DefaultPath
        );
    }

    #[test]
    fn quad_mask_variants_stay_resident_only_while_commit_headroom_holds() {
        assert!(keeps_quad_variant(true, false, false));
        assert!(!keeps_quad_variant(true, true, false));
        assert!(!keeps_quad_variant(true, false, true));
        assert!(!keeps_quad_variant(true, true, true));
        assert!(!keeps_quad_variant(false, false, false));
        assert!(!keeps_quad_variant(false, true, false));
    }

    #[test]
    fn drawn_vram_guard_trips_at_the_card_target_and_fails_open() {
        use crate::cardmem::Figures;
        let figs = |budget: u64, used: u64| Figures { budget, system: budget, used, small: false };
        let f = figs(8 << 30, 0);
        let target = f.target();
        assert!(drawn_vram_pressure(target, target));
        assert!(drawn_vram_pressure(target + 1, target));
        assert!(!drawn_vram_pressure(target - 1, target));
        assert!(drawn_vram_guard_trips(Some(figs(8 << 30, target))));
        assert!(!drawn_vram_guard_trips(Some(figs(8 << 30, target - 1))));
        assert!(!drawn_vram_guard_trips(None));
        assert!(!drawn_vram_guard_trips(Some(figs(0, u64::MAX))));
    }

    #[test]
    fn quad_mask_variants_are_not_waited_for_by_default() {
        let b = Some(Duration::from_millis(8));
        for budget in [None, b] {
            for dropped_frame in [u64::MAX, 10, 11] {
                assert_eq!(
                    budgeted_wait(false, true, dropped_frame, 11, budget, false),
                    BudgetedWait::SkipQuadVariant
                );
                assert_eq!(
                    budgeted_wait(true, true, dropped_frame, 11, budget, false),
                    BudgetedWait::DefaultPath
                );
            }
        }
        assert_eq!(budgeted_wait(false, false, u64::MAX, 10, None, false), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(true, false, u64::MAX, 10, None, false), BudgetedWait::DefaultPath);
        assert_eq!(
            budgeted_wait(false, false, u64::MAX, 10, b, false),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
    }

    #[test]
    fn blocked_time_counts_the_whole_wait_past_the_frame_budget() {
        static SPENT: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
        let before = BLOCKED_US.load(Ordering::Relaxed);
        run_with_frame_budget(&SPENT, Duration::from_millis(2), 42, |left| {
            assert!(left <= Duration::from_millis(2));
            std::thread::sleep(Duration::from_millis(20));
        });
        let added = BLOCKED_US.load(Ordering::Relaxed).saturating_sub(before);
        assert!(added >= 10_000, "only {added} us of a >=20 ms wait counted");
    }

    #[test]
    fn boost_targets_only_a_worker_making_a_pipeline_not_yet_made() {
        assert_eq!(boost_target(0, false), None);
        assert_eq!(boost_target(1, false), Some(0));
        assert_eq!(boost_target(BOOSTABLE as u32, false), Some(BOOSTABLE - 1));
        assert_eq!(boost_target(3, true), None);
        assert_eq!(boost_target(BOOSTABLE as u32 + 1, false), None);
        assert_eq!(boost_target(u32::MAX, false), None);
    }

    fn priority_slot() -> (Mutex<()>, AtomicU8) {
        (Mutex::new(()), AtomicU8::new(BOOST_NONE))
    }

    fn without_lock<T: Send>(lock: &Mutex<()>, f: impl FnOnce() -> T + Send) -> Option<T> {
        let held = lock.lock().unwrap();
        std::thread::scope(|s| {
            let (sent, got) = std::sync::mpsc::channel();
            s.spawn(move || {
                let _ = sent.send(f());
            });
            let got = got.recv_timeout(Duration::from_secs(5)).ok();
            drop(held);
            got
        })
    }

    #[test]
    fn boost_is_raised_once_and_only_the_worker_sets_itself_back() {
        let (lock, mark) = priority_slot();
        assert_eq!(without_lock(&lock, || after_made(&lock, &mark, Some(false))), Some(Some(false)));
        let kept = without_lock(&lock, || set_own_priority(&lock, &mark, Some(false), false, |_| panic!("kept")));
        assert_eq!(kept, Some(Some(false)));
        let mut raises = 0;
        assert!(raise_marked(&lock, &mark, || true, || {
            raises += 1;
            true
        }));
        assert_eq!(raises, 1);
        let later = without_lock(&lock, || raise_marked(&lock, &mark, || true, || panic!("raised already")));
        assert_eq!(later, Some(false));
        assert_eq!(set_own_priority(&lock, &mark, None, false, |_| panic!("raised by a waiter")), None);
        assert_eq!(after_made(&lock, &mark, Some(false)), None);
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        assert_eq!(after_made(&lock, &mark, Some(false)), Some(false));
        let mut set = Vec::new();
        assert_eq!(set_own_priority(&lock, &mark, None, false, |normal| set.push(normal)), Some(false));
        assert_eq!(set, [false]);
        assert!(!raise_marked(&lock, &mark, || true, || false));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
    }

    #[test]
    fn a_raise_never_retries_or_outlasts_the_pipeline_it_was_for() {
        let id = worker_id(0);
        let still = |maker: &AtomicU32| boost_target(maker.load(Ordering::SeqCst), false) == Some(0);

        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        drop(Making::new(&maker, id));
        assert!(!raise_marked(&lock, &mark, || still(&maker), || panic!("no raise for a pipeline given up")));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        let (did, after) = std::thread::scope(|s| {
            let mut worker = None;
            let did = raise_marked(
                &lock,
                &mark,
                || {
                    assert_eq!(mark.load(Ordering::SeqCst), BOOST_CHECKING, "checking before the look");
                    assert!(lock.try_lock().is_err(), "looked at under the lock");
                    drop(Making::new(&maker, id));
                    worker = Some(s.spawn(|| after_made(&lock, &mark, Some(false))));
                    still(&maker)
                },
                || panic!("no raise for a pipeline given up"),
            );
            (did, worker.unwrap().join().unwrap())
        });
        assert_eq!((did, after), (false, Some(false)));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        let mut raises = 0;
        let (did, after) = std::thread::scope(|s| {
            let mut worker = None;
            let did = raise_marked(&lock, &mark, || still(&maker), || {
                raises += 1;
                drop(Making::new(&maker, id));
                worker = Some(s.spawn(|| after_made(&lock, &mark, Some(false))));
                true
            });
            (did, worker.unwrap().join().unwrap())
        });
        assert_eq!((did, after, raises), (true, None, 1));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        for worker_first in [true, false] {
            let (lock, mark) = priority_slot();
            let normal = AtomicBool::new(true);
            let set = |n: bool| normal.store(n, Ordering::SeqCst);
            let raise = || {
                normal.store(true, Ordering::SeqCst);
                true
            };
            let raised = if worker_first {
                let raised = set_own_priority(&lock, &mark, None, false, set);
                assert!(raise_marked(&lock, &mark, || true, raise));
                raised
            } else {
                assert!(raise_marked(&lock, &mark, || true, raise));
                set_own_priority(&lock, &mark, None, false, set)
            };
            assert!(
                normal.load(Ordering::SeqCst) && mark.load(Ordering::SeqCst) == BOOST_RAISED,
                "worker_first={worker_first}"
            );
            assert_eq!(after_made(&lock, &mark, raised), None);
            assert_eq!(set_own_priority(&lock, &mark, None, false, set), Some(false));
            assert!(!normal.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn a_stale_waiter_checking_does_not_skip_a_live_waiter() {
        let (lock, mark) = priority_slot();
        let raises = AtomicU64::new(0);
        let (in_check_tx, in_check_rx) = std::sync::mpsc::channel();
        let (live_entered_tx, live_entered_rx) = std::sync::mpsc::channel();
        let (live_done_tx, live_done_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (stale_did, live_did) = std::thread::scope(|s| {
            let (lock, mark, raises) = (&lock, &mark, &raises);
            let stale = s.spawn(move || {
                raise_marked(
                    lock,
                    mark,
                    || {
                        in_check_tx.send(()).unwrap();
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        false
                    },
                    || panic!("stale waiter must not raise"),
                )
            });
            in_check_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(mark.load(Ordering::SeqCst), BOOST_CHECKING);
            let live = s.spawn(move || {
                live_entered_tx.send(()).unwrap();
                let did = raise_marked(
                    lock,
                    mark,
                    || true,
                    || {
                        raises.fetch_add(1, Ordering::SeqCst);
                        true
                    },
                );
                let _ = live_done_tx.send(did);
                did
            });
            live_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(
                live_done_rx.recv_timeout(Duration::from_millis(30)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout),
                "live waiter returned early while stale waiter held BOOST_CHECKING"
            );
            release_tx.send(()).unwrap();
            let live_did = live_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(live.join().unwrap(), live_did);
            (stale.join().unwrap(), live_did)
        });
        assert!(!stale_did);
        assert!(live_did, "live waiter must raise once stale waiter rolls back");
        assert_eq!(raises.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn raises_and_set_backs_on_one_worker_never_leave_it_raised() {
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(0);
        let normal = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let raises = AtomicU64::new(0);
        let started = std::sync::Barrier::new(2);
        let id = worker_id(0);
        let raised = std::thread::scope(|s| {
            let waiter = s.spawn(|| {
                started.wait();
                while !stop.load(Ordering::SeqCst) {
                    let target = || boost_target(maker.load(Ordering::SeqCst), false);
                    if target() == Some(0)
                        && raise_marked(&lock, &mark, || target() == Some(0), || {
                            normal.store(true, Ordering::SeqCst);
                            true
                        })
                    {
                        raises.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
            started.wait();
            let mut raised = None;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut iter = 0u32;
            while iter < 20_000 || (raises.load(Ordering::Relaxed) == 0 && Instant::now() < deadline) {
                maker.store(id, Ordering::Release);
                raised = set_own_priority(&lock, &mark, raised, false, |n| normal.store(n, Ordering::SeqCst));
                {
                    let _making = Making::new(&maker, id);
                    if iter >= 20_000 && raises.load(Ordering::Relaxed) == 0 {
                        std::thread::yield_now();
                    }
                    let _held = lock.lock().unwrap();
                    assert!(
                        mark.load(Ordering::SeqCst) == BOOST_RAISED || raised == Some(normal.load(Ordering::SeqCst)),
                        "raised without the worker knowing it"
                    );
                }
                raised = after_made(&lock, &mark, raised);
                iter += 1;
            }
            stop.store(true, Ordering::SeqCst);
            waiter.join().unwrap();
            assert!(raises.load(Ordering::Relaxed) > 0, "the waiter raised it at least once");
            raised
        });
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE, "no mark outlasts the last pipeline");
        set_own_priority(&lock, &mark, raised, false, |n| normal.store(n, Ordering::SeqCst));
        assert!(!normal.load(Ordering::SeqCst), "back below normal");
    }

    #[test]
    fn a_waiter_leaves_a_worker_that_finished_or_gave_up_its_pipeline() {
        let locks = [const { Mutex::new(()) }; 4];
        let marks = [const { AtomicU8::new(BOOST_NONE) }; 4];
        for switched in [false, true] {
            let p = pending("pixel", "awaited");
            p.maker.store(worker_id(2), Ordering::Release);
            let raised = Mutex::new(Vec::new());
            let did = std::thread::scope(|s| {
                let held = locks[2].lock().unwrap();
                let waiter = s.spawn(|| {
                    boost_maker_in(&p, &locks, &marks, |i| {
                        raised.lock().unwrap().push(i);
                        true
                    })
                });
                std::thread::sleep(Duration::from_millis(20));
                if switched {
                    let _making = Making::new(&p.maker, worker_id(2));
                    p.maker.store(worker_id(3), Ordering::Release);
                } else {
                    let _ = p.made.set(None);
                    drop(Making::new(&p.maker, worker_id(2)));
                }
                drop(held);
                waiter.join().unwrap()
            });
            let raised = raised.into_inner().unwrap();
            assert_eq!(marks[2].load(Ordering::SeqCst), BOOST_NONE, "switched={switched}: worker 2 not raised");
            assert!(raised.iter().all(|&i| switched && i == 3), "switched={switched}: {raised:?}");
            assert_eq!(did, !raised.is_empty());
            assert_eq!(p.maker.load(Ordering::Acquire), if switched { worker_id(3) } else { 0 });
            marks.iter().for_each(|m| m.store(BOOST_NONE, Ordering::SeqCst));
        }
        let p = pending("pixel", "made");
        p.maker.store(worker_id(1), Ordering::Release);
        let _ = p.made.set(None);
        assert!(!boost_maker_in(&p, &locks, &marks, |_| panic!("made already")));
        let past = pending("pixel", "past the slots");
        past.maker.store(worker_id(9), Ordering::Release);
        assert!(!boost_maker_in(&past, &locks, &marks, |_| panic!("no slot, no raise")));
    }

    #[test]
    fn a_worker_raises_itself_for_a_pipeline_asked_for_before_it_took_it() {
        let locks = [const { Mutex::new(()) }; 4];
        let boosted = [const { AtomicU8::new(BOOST_NONE) }; 4];
        let mut queue = Queue::new();
        let [asked, unasked] = [pending("pixel", "asked"), pending("vertex", "unasked")];
        asked.asked.store(7, Ordering::Relaxed);
        assert_eq!(queue.push(&unasked, QUEUED), Some(true));
        assert_eq!(queue.push(&asked, REQUESTED), Some(true));
        assert_eq!(boost_target(asked.maker.load(Ordering::Acquire), false), None);

        let first = queue.pop(2).unwrap();
        assert!(Arc::ptr_eq(&first, &asked));
        let mut raises = 0;
        assert!(
            boost_on_pop(&locks[2], &boosted[2], &first, || {
                raises += 1;
                true
            }),
            "raised at the pop"
        );
        assert_eq!(raises, 1);
        assert_eq!(boosted[2].load(Ordering::SeqCst), BOOST_RAISED);
        assert_eq!(boost_target(first.maker.load(Ordering::Acquire), false), Some(2));
        assert!(!boost_maker_in(&first, &locks, &boosted, |_| panic!("raised already")));
        assert_eq!(after_made(&locks[2], &boosted[2], Some(false)), None);
        assert_eq!(boosted[2].load(Ordering::SeqCst), BOOST_NONE);

        let second = queue.pop(1).unwrap();
        assert!(Arc::ptr_eq(&second, &unasked));
        assert!(!boost_on_pop(&locks[1], &boosted[1], &second, || panic!("not asked for")));
        assert_eq!(boosted[1].load(Ordering::SeqCst), BOOST_NONE);
    }

    #[test]
    fn a_pipeline_the_manifest_passes_over_is_made_if_a_draw_asks_meanwhile() {
        let p = pending("pixel", "warm");
        let warming = p.needs_blob_only(false);
        assert!(warming);
        let skip = super::super::manifest::warm_decision(super::super::manifest::Mode::On, warming, true, true)
            == super::super::manifest::Warm::Skip;
        assert!(skip);
        p.asked.store(3, Ordering::Relaxed);
        let made = warm_or_make(
            skip,
            || panic!("passed over undescribed"),
            || p.release_if_unasked(false),
            || Some("host pipeline"),
        );
        assert_eq!(made, Some(Some("host pipeline")));
        assert!(!p.warmed.load(Ordering::Relaxed), "not released");

        let q = pending("pixel", "warm unasked");
        let made = warm_or_make(true, || panic!("undescribed"), || q.release_if_unasked(false), || -> Option<&str> {
            panic!("not made")
        });
        assert_eq!(made, None);
        assert!(q.warmed.load(Ordering::Relaxed));
        assert_eq!(q.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        let r = pending("pixel", "on disk");
        let made = warm_or_make(
            false,
            || {
                r.asked.store(4, Ordering::Relaxed);
                (None, true)
            },
            || r.release_if_unasked(false),
            || Some("host pipeline"),
        );
        assert_eq!(made, Some(Some("host pipeline")));
        assert_eq!(warm_or_make(false, || (Some(1), false), || panic!("no release"), || panic!("no remake")), Some(Some(1)));
        assert_eq!(warm_or_make(false, || (None::<u8>, false), || panic!("no release"), || panic!("no remake")), Some(None));
    }

    #[test]
    fn a_pipeline_passed_over_is_counted_only_once_released() {
        for (skip, released, expected) in [
            (true, true, (true, true)),
            (false, true, (true, false)),
            (true, false, (false, false)),
            (false, false, (false, false)),
        ] {
            assert_eq!(passed_over_counted(skip, released), expected, "skip={skip} released={released}");
        }
        let p = pending("pixel", "refused then made");
        p.asked.store(1, Ordering::Relaxed);
        assert_eq!(warm_or_make(true, || panic!("undescribed"), || p.release_if_unasked(false), || Some(1)), Some(Some(1)));
    }

    #[test]
    fn a_kept_pipeline_is_never_passed_over_by_the_manifest() {
        use super::super::manifest::{Mode, Warm, warm_decision};
        let p = pending("pixel", "world load");
        p.world.store(true, Ordering::Relaxed);
        let kept = kept_under_commit_guard(p.world.load(Ordering::Relaxed), false);
        assert!(!p.needs_blob_only(kept));
        for mode in [Mode::Off, Mode::On, Mode::Verify] {
            assert_eq!(warm_decision(mode, p.needs_blob_only(kept), true, true), Warm::Normal, "{mode:?}");
        }
        let under_pressure = kept_under_commit_guard(p.world.load(Ordering::Relaxed), true);
        assert!(p.needs_blob_only(under_pressure));
        assert_eq!(warm_decision(Mode::On, p.needs_blob_only(under_pressure), true, true), Warm::Skip);
    }

    #[test]
    fn undrawn_pipelines_are_released_only_with_a_long_drawn_list_that_fits() {
        assert!(!releases_undrawn(0, 0) && !releases_undrawn(RELEASE_UNDRAWN_MIN - 1, RELEASE_UNDRAWN_MIN - 1));
        assert!(releases_undrawn(RELEASE_UNDRAWN_MIN, RELEASE_UNDRAWN_MIN));
        assert!(releases_undrawn(4000, 3000) && !releases_undrawn(4000, 2999));
        settle_release_undrawn(usize::MAX / 8);
        assert!(!release_undrawn());
    }

    #[test]
    fn a_pipeline_whose_blob_is_not_stored_is_kept_with_the_switch() {
        assert!(!keeps_unstored(true, false));
        assert!(keeps_unstored(false, false) && keeps_unstored(true, true));
    }

    #[test]
    fn a_draw_waits_for_a_pipeline_the_switch_released() {
        assert!(released_waits(true, true, false));
        for other in [(false, true, false), (true, false, false), (true, true, true)] {
            assert!(!released_waits(other.0, other.1, other.2), "{other:?}");
        }
        let p = pending("pixel", "released");
        assert!(p.release_if_unasked(false));
        assert!(!waits_as_released(&p), "the switch is off");
        let budget = Some(Duration::from_millis(4));
        assert_eq!(budgeted_wait(true, false, u64::MAX, 7, budget, false), BudgetedWait::DefaultPath);
        assert!(matches!(budgeted_wait(false, false, u64::MAX, 7, budget, false), BudgetedWait::Wait(_)));
    }

    #[test]
    fn a_popped_pipeline_names_its_worker_until_it_is_done() {
        let mut queue = Queue::new();
        let [v, c] = [pending("vertex", "v"), pending("compute", "c")];
        for p in [&v, &c] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        assert_eq!(v.maker.load(Ordering::Acquire), 0);
        let first = queue.pop(3).unwrap();
        assert!(Arc::ptr_eq(&first, &c));
        assert_eq!(c.maker.load(Ordering::Acquire), 4);
        assert_eq!(boost_target(c.maker.load(Ordering::Acquire), false), Some(3));
        {
            let _making = Making::new(&c.maker, worker_id(3));
        }
        assert_eq!(c.maker.load(Ordering::Acquire), 0);
        let second = queue.pop(0).unwrap();
        assert_eq!(second.maker.load(Ordering::Acquire), worker_id(0));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _making = Making::new(&second.maker, worker_id(0));
            panic!("make failed");
        }));
        assert!(unwound.is_err());
        assert_eq!(v.maker.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_departing_worker_clears_only_its_own_maker() {
        let mut queue = Queue::new();
        let p = pending("pixel", "released and taken again");
        assert_eq!(queue.push(&p, QUEUED), Some(true));
        let taken = queue.pop(2).unwrap();
        {
            let _making = Making::new(&taken.maker, worker_id(2));
            assert!(taken.release_if_unasked(false));
            taken.asked.store(5, Ordering::Relaxed);
            assert_eq!(queue.push(&taken, REQUESTED), Some(true));
            let again = queue.pop(5).unwrap();
            assert!(Arc::ptr_eq(&again, &taken));
        }
        assert_eq!(taken.maker.load(Ordering::Acquire), worker_id(5), "the successor's id is kept");
        assert_eq!(boost_target(taken.maker.load(Ordering::Acquire), false), Some(5));
        drop(Making::new(&taken.maker, worker_id(5)));
        assert_eq!(taken.maker.load(Ordering::Acquire), 0);
    }

    #[test]
    fn dropped_frame_state_transitions_across_same_and_next_frame() {
        let b = Some(Duration::from_millis(8));

        let fast = pending("vertex", "v_fast");
        let mut waited = 0usize;
        assert_eq!(
            run_budgeted_wait(
                fast.lasting(),
                fast.base.is_some(),
                &fast.dropped_frame,
                10,
                b,
                false,
                |_| waited += 1,
                || true,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(waited, 1);
        assert_eq!(fast.dropped_frame.load(Ordering::Acquire), NO_DROPPED_FRAME);

        let slow = pending("vertex", "v_slow");
        let mut wait_calls = 0usize;
        assert_eq!(
            run_budgeted_wait(
                slow.lasting(),
                slow.base.is_some(),
                &slow.dropped_frame,
                10,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(wait_calls, 1);
        assert_eq!(slow.dropped_frame.load(Ordering::Acquire), 10);

        assert_eq!(
            run_budgeted_wait(
                slow.lasting(),
                slow.base.is_some(),
                &slow.dropped_frame,
                10,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(wait_calls, 1);

        assert_eq!(
            run_budgeted_wait(
                slow.lasting(),
                slow.base.is_some(),
                &slow.dropped_frame,
                11,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(wait_calls, 2);

        let zero = pending("vertex", "v_zero");
        let mut zero_waits = 0usize;
        assert_eq!(
            run_budgeted_wait(
                zero.lasting(),
                zero.base.is_some(),
                &zero.dropped_frame,
                0,
                b,
                false,
                |_| zero_waits += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(zero_waits, 1);
        assert_eq!(zero.dropped_frame.load(Ordering::Acquire), 0);
        assert_eq!(
            run_budgeted_wait(
                zero.lasting(),
                zero.base.is_some(),
                &zero.dropped_frame,
                0,
                b,
                false,
                |_| zero_waits += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(
            run_budgeted_wait(
                zero.lasting(),
                zero.base.is_some(),
                &zero.dropped_frame,
                1,
                b,
                false,
                |_| zero_waits += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(zero_waits, 2);
    }

    #[test]
    fn out_of_order_budget_misses_preserve_latest_frame() {
        let b = Some(Duration::from_millis(8));

        let p = pending("vertex", "v_race_12_11");
        record_budget_miss(&p.dropped_frame, 12);
        assert_eq!(p.dropped_frame.load(Ordering::Acquire), 12);
        record_budget_miss(&p.dropped_frame, 11);
        assert_eq!(p.dropped_frame.load(Ordering::Acquire), 12);

        let mut wait_calls = 0usize;
        assert_eq!(
            run_budgeted_wait(
                p.lasting(),
                p.base.is_some(),
                &p.dropped_frame,
                12,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(
            run_budgeted_wait(
                p.lasting(),
                p.base.is_some(),
                &p.dropped_frame,
                11,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(
            run_budgeted_wait(
                p.lasting(),
                p.base.is_some(),
                &p.dropped_frame,
                13,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(wait_calls, 1);

        let q = pending("vertex", "v_race_12_13_12");
        record_budget_miss(&q.dropped_frame, 12);
        assert_eq!(q.dropped_frame.load(Ordering::Acquire), 12);
        record_budget_miss(&q.dropped_frame, 13);
        assert_eq!(q.dropped_frame.load(Ordering::Acquire), 13);
        record_budget_miss(&q.dropped_frame, 12);
        assert_eq!(q.dropped_frame.load(Ordering::Acquire), 13);

        assert_eq!(
            run_budgeted_wait(
                q.lasting(),
                q.base.is_some(),
                &q.dropped_frame,
                13,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(
            run_budgeted_wait(
                q.lasting(),
                q.base.is_some(),
                &q.dropped_frame,
                12,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(
            run_budgeted_wait(
                q.lasting(),
                q.base.is_some(),
                &q.dropped_frame,
                14,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(wait_calls, 2);
    }

    #[test]
    fn peek_returns_none_without_side_effects_on_cold_pipeline() {
        let p = pending("vertex", "v_cold");
        assert!(peek(&p).is_none());
        assert_eq!(p.asked.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert_eq!(p.dropped_frame.load(Ordering::Relaxed), u64::MAX);
    }

    #[test]
    fn frame_budget_exhausts_within_frame_and_resets_next_frame() {
        let spent: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
        let budget = Duration::from_millis(8);
        let mut ran = 0usize;

        run_with_frame_budget(&spent, budget, 100, |left| {
            assert_eq!(left, budget);
            ran += 1;
            std::thread::sleep(Duration::from_millis(12));
        });
        assert_eq!(ran, 1);

        run_with_frame_budget(&spent, budget, 100, |_| {
            ran += 1;
        });
        assert_eq!(ran, 1);

        {
            let mut guard = spent.lock().unwrap();
            *guard = (Some(101), budget);
        }
        run_with_frame_budget(&spent, budget, 101, |_| {
            ran += 1;
        });
        assert_eq!(ran, 1);

        run_with_frame_budget(&spent, budget, 102, |left| {
            assert_eq!(left, budget);
            ran += 1;
        });
        assert_eq!(ran, 2);
    }

    #[test]
    fn a_thread_still_on_an_older_frame_takes_none_of_a_newer_frames_budget() {
        let budget = Duration::from_millis(500);
        let spent: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
        let mut ran = 0;
        run_with_frame_budget(&spent, budget, 11, |left| {
            assert_eq!(left, budget);
            ran += 1;
        });
        let after_11 = *spent.lock().unwrap();
        assert_eq!(after_11.0, Some(11));
        assert!(after_11.1 < budget);
        run_with_frame_budget(&spent, budget, 10, |_| ran += 1);
        assert_eq!(ran, 1, "the older frame waited");
        assert_eq!(*spent.lock().unwrap(), after_11);
        run_with_frame_budget(&spent, budget, 11, |left| {
            assert_eq!(left, budget - after_11.1);
            ran += 1;
        });
        assert_eq!(ran, 2);
        run_with_frame_budget(&spent, budget, 12, |left| {
            assert_eq!(left, budget);
            ran += 1;
        });
        assert_eq!(ran, 3);
        assert_eq!(spent.lock().unwrap().0, Some(12));
    }

    #[test]
    fn a_frame_whose_budget_is_taken_gives_a_second_thread_nothing() {
        let budget = Duration::from_millis(500);
        let spent: Mutex<FrameSpent> = Mutex::new((None, Duration::ZERO));
        run_with_frame_budget(&spent, budget, 7, |left| {
            assert_eq!(left, budget);
            run_with_frame_budget(&spent, budget, 7, |_| panic!("a second budget in one frame"));
        });
    }
}

#[cfg(test)]
mod leave_out_tests {
    use super::{AMD_MESH_ASKED, AMD_MESH_RX9000, amd_rx9000, parse_amd_leave_out, parse_leave_out};

    #[test]
    fn parses_prefixed_and_unprefixed_hashes_case_insensitively() {
        let (hashes, invalid) = parse_leave_out(Some(
            " 0xC10E7D95D8266D2A, 0X43FC2AF1F70920F1, c10e7d95d8266d2a, ",
        ));
        assert_eq!(hashes, [
            "c10e7d95d8266d2a",
            "43fc2af1f70920f1",
        ]);
        assert!(invalid.is_empty());
    }

    #[test]
    fn reports_non_hash_tokens_and_ignores_empty_entries() {
        let (hashes, invalid) = parse_leave_out(Some(" , all,not-a-hash,0x,1234, "));
        assert!(hashes.is_empty());
        assert_eq!(invalid, ["all", "not-a-hash", "0x", "1234"]);
        assert_eq!(parse_leave_out(None), (Vec::new(), Vec::new()));
        assert_eq!(parse_leave_out(Some(" , ")), (Vec::new(), Vec::new()));
    }

    #[test]
    fn rx9000_by_device_id() {
        assert!(amd_rx9000(0x7550));
        assert!(amd_rx9000(0x7590));
        assert!(!amd_rx9000(0x744c));
        assert!(!amd_rx9000(0x747e));
        assert!(!amd_rx9000(0x73df));
        assert!(!amd_rx9000(0x73bf));
    }

    #[test]
    fn amd_leave_out_is_off_unless_asked() {
        for off in [None, Some(""), Some(" "), Some("off"), Some("0"), Some("none"), Some(" OFF ")] {
            assert!(parse_amd_leave_out(off, true).is_empty(), "{off:?}");
            assert!(parse_amd_leave_out(off, false).is_empty(), "{off:?}");
        }
        assert_eq!(parse_amd_leave_out(Some("default"), true), vec![AMD_MESH_RX9000]);
        assert!(parse_amd_leave_out(Some(" DEFAULT "), false).is_empty());
        assert_eq!(parse_amd_leave_out(Some("on"), false), vec![AMD_MESH_RX9000]);
        assert_eq!(parse_amd_leave_out(Some("1"), true), vec![AMD_MESH_RX9000]);
        assert_eq!(parse_amd_leave_out(Some("default,4cc64e0e379e2541"), true), vec![AMD_MESH_RX9000, AMD_MESH_ASKED]);
        assert_eq!(parse_amd_leave_out(Some("default,4CC64E0E379E2541"), false), vec![AMD_MESH_ASKED]);
        assert_eq!(parse_amd_leave_out(Some("4cc64e0e379e2541"), true), vec![AMD_MESH_ASKED]);
        assert_eq!(parse_amd_leave_out(Some("on,4cc64e0e379e2541"), false), vec![AMD_MESH_RX9000, AMD_MESH_ASKED]);
        assert_eq!(parse_amd_leave_out(Some("default,on,06a8af4c912176a2,xyz,1234"), true), vec![AMD_MESH_RX9000]);
    }
}

#[cfg(test)]
mod mesh_warm_tests {
    use super::{warm_mesh_wanted, WORKER_THREAD};

    #[test]
    fn only_a_mesh_pipeline_made_on_a_worker_in_play_is_warmed() {
        assert!(warm_mesh_wanted(true, true, false, true));
        assert!(!warm_mesh_wanted(true, true, false, false), "switch off");
        assert!(!warm_mesh_wanted(false, true, false, true), "graphics pipeline");
        assert!(!warm_mesh_wanted(true, false, false, true), "made on the title's thread");
        assert!(!warm_mesh_wanted(true, true, true, true), "held at the menu");
    }

    #[test]
    fn worker_threads_are_not_marked_by_default() {
        assert!(!WORKER_THREAD.get());
    }
}
