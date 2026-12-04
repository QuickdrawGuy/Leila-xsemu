use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    was_slow: AtomicBool,
    was_unasked: AtomicBool,
    was_early_compute: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    key: String,
    used: AtomicBool,
    screen: bool,
    character: bool,
    scene_input: bool,
    left_out: Option<&'static str>,
    long: bool,
    asked_frame: AtomicU64,
    maker: AtomicU64,
    waiters: AtomicU32,
    building: Mutex<()>,
    retry_at: AtomicU64,
    driver_oom: AtomicBool,
    screen_dropped: AtomicU64,
    dropped_draws: AtomicU64,
    ran_out: AtomicBool,
    waited_ms: AtomicU64,
    expedited: AtomicBool,
    kept_up: AtomicBool,
    family: u64,
    sibling: AtomicBool,
    was_sibling: AtomicBool,
}

fn named(shaders: &[Arc<Shader>], name: &[u8]) -> bool {
    shaders
        .iter()
        .any(|s| s.stage == "compute" && s.container.windows(name.len()).any(|w| w == name))
}

fn long_compute(shaders: &[Arc<Shader>]) -> bool {
    named(shaders, b"CS_RaytracingResolve") || named(shaders, b"CS_GatherRaymarchedLocalLights")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeadRtKind {
    Skin,
    Hair,
    ProbeTraceBvh,
    RaytraceVBuffer,
    PrimaryGatherCopy,
}

fn dead_rt_kind(container: &[u8]) -> Option<DeadRtKind> {
    let has = |needle: &[u8]| container.windows(needle.len()).any(|w| w == needle);
    if has(b"CSComputeSkinning") {
        Some(DeadRtKind::Skin)
    } else if has(b"CSGenerateHairVB") {
        Some(DeadRtKind::Hair)
    } else if has(b"CS_ScreenProbes_TraceRays")
        && has(b"_BVH")
        && !has(b"Voxels")
        && !has(b"Fallback")
    {
        Some(DeadRtKind::ProbeTraceBvh)
    } else if has(b"CS_RaytraceVBuffer") && !has(b"Voxels") && !has(b"Fallback") {
        Some(DeadRtKind::RaytraceVBuffer)
    } else if has(b"CS_Primary_GatherCopy") {
        Some(DeadRtKind::PrimaryGatherCopy)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeadRtPolicy {
    skip_dead: bool,
    skip_gather_copy: bool,
}

impl DeadRtPolicy {
    fn from_env(
        builder_env: Option<&std::ffi::OsStr>,
        skip_dead_env: Option<&std::ffi::OsStr>,
        skip_gather_copy_env: Option<&std::ffi::OsStr>,
    ) -> Self {
        let builder_on = builder_env.is_some_and(|v| v == "1");
        let skip_dead = !builder_on && skip_dead_env.is_some_and(|v| v == "1");
        let skip_gather_copy = !builder_on && skip_gather_copy_env.is_some_and(|v| v == "1");
        Self {
            skip_dead,
            skip_gather_copy,
        }
    }

    fn current() -> Self {
        static POLICY: OnceLock<DeadRtPolicy> = OnceLock::new();
        *POLICY.get_or_init(|| {
            let hw = crate::hwrt::requested().then(|| std::ffi::OsString::from("1"));
            let policy = Self::from_env(
                hw.as_deref().or(std::env::var_os("LEILA_BVH_BUILDER").as_deref()),
                std::env::var_os("LEILA_RT_SKIP_DEAD").as_deref(),
                std::env::var_os("LEILA_RT_SKIP_GATHER_COPY").as_deref(),
            );
            if policy.skip_dead || policy.skip_gather_copy {
                tracing::info!(
                    skip_dead = policy.skip_dead,
                    skip_gather_copy = policy.skip_gather_copy,
                    "opt-in ray-tracing compute pass skipping enabled while BVH builder is off"
                );
            }
            policy
        })
    }
}

fn dead_rt_left_out(shaders: &[Arc<Shader>], policy: DeadRtPolicy) -> Option<&'static str> {
    if !policy.skip_dead && !policy.skip_gather_copy {
        return None;
    }
    for shader in shaders {
        if shader.stage != "compute" {
            continue;
        }
        match dead_rt_kind(&shader.container) {
            Some(DeadRtKind::Skin) if policy.skip_dead => {
                return Some("ray-tracing skinning pass without BVH, left out");
            }
            Some(DeadRtKind::Hair) if policy.skip_dead => {
                return Some("ray-tracing hair geometry pass without BVH, left out");
            }
            Some(DeadRtKind::ProbeTraceBvh) if policy.skip_dead => {
                return Some("screen-probe BVH trace pass without BVH, left out");
            }
            Some(DeadRtKind::RaytraceVBuffer) if policy.skip_dead => {
                return Some("ray-tracing vbuffer pass without BVH, left out");
            }
            Some(DeadRtKind::PrimaryGatherCopy) if policy.skip_gather_copy => {
                return Some("primary probe gather-copy pass without BVH, left out");
            }
            _ => {}
        }
    }
    None
}

fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        std::env::var("LEILA_LEAVE_OUT")
            .unwrap_or_default()
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect()
    })
}

const WATER_LIGHT: [&str; 2] = ["5dc3b25986622949", "6f225b641c5b0708"];

fn water_light_left_out(shaders: &[Arc<Shader>]) -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    !*ASKED.get_or_init(|| std::env::var_os("LEILA_WATER_LIGHT").is_some_and(|v| v == "1"))
        && leila_shader::emit::host_settings()[0] == 32
        && shaders.iter().any(|s| WATER_LIGHT.contains(&s.hash.as_str()))
}

fn crashed_the_compiler(key: &str) -> bool {
    static LISTED: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    if std::env::var_os("LEILA_SKIP_CRASHED").is_some_and(|v| v == "0") || crate::host::host().is_none() {
        return false;
    }
    LISTED
        .get_or_init(|| {
            let Some(text) = super::library::folder().and_then(|dir| std::fs::read_to_string(dir.join("warm-bad.txt")).ok()) else {
                return Default::default();
            };
            let listed = crashed_keys(&text, &bad_fingerprint());
            if !listed.is_empty() {
                tracing::info!(pipelines = listed.len(), "pipelines that crashed the driver's compiler in the preload are left out (LEILA_SKIP_CRASHED=0: made)");
            }
            listed
        })
        .contains(key)
        || super::guard::crashed_now(key)
}

pub(super) fn remember_crash(key: &str) {
    use std::io::Write;
    let Some(dir) = super::library::folder() else { return };
    let line = format!("{key} fp={} crashed the driver's compiler in the game
", bad_fingerprint());
    if let Err(e) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("warm-bad.txt")).and_then(|mut f| f.write_all(line.as_bytes())) {
        tracing::warn!(error = %e, "a pipeline that crashed the driver's compiler is not written down for the next launch");
    }
}

fn bad_fingerprint() -> String {
    static FP: OnceLock<String> = OnceLock::new();
    FP.get_or_init(|| {
        let card = leila_shader::emit::host::hardware_adapter().map(|(_, name, _)| name).unwrap_or_default();
        let program = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
        let mut h = blake3::Hasher::new();
        h.update(super::known::fingerprint().as_bytes());
        h.update(program.as_bytes());
        h.update(card.as_bytes());
        h.finalize().to_hex()[..16].to_owned()
    })
    .clone()
}

fn crashed_keys(text: &str, fingerprint: &str) -> std::collections::HashSet<String> {
    let hex = |word: &str, len| word.len() == len && word.bytes().all(|b| b.is_ascii_hexdigit());
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let first = words.next()?;
            let second = words.next();
            let (key, recorded) = match second {
                Some(key) if hex(first, 16) && hex(key, 32) => (key, Some(first)),
                _ => (first, second.and_then(|word| word.strip_prefix("fp=")).filter(|fp| hex(fp, 16))),
            };
            (hex(key, 32) && recorded.is_none_or(|fp| fp.eq_ignore_ascii_case(fingerprint))).then(|| key.to_owned())
        })
        .collect()
}

fn left_out(shaders: &[Arc<Shader>], dead_rt: DeadRtPolicy) -> Option<&'static str> {
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some("named in LEILA_LEAVE_OUT, left out");
    }
    if water_light_left_out(shaders) {
        return Some("the water's tiled light on a host of 32-lane waves (dark blocks; LEILA_WATER_LIGHT=1 runs it), left out");
    }
    static SKIP_RT_RESOLVE: OnceLock<bool> = OnceLock::new();
    let skip_rt = *SKIP_RT_RESOLVE.get_or_init(|| {
        let builder = std::env::var_os("LEILA_BVH_BUILDER").is_some_and(|v| v == "1")
            || crate::hwrt::requested();
        if builder {
            return false;
        }
        std::env::var_os("LEILA_RT_RESOLVE").is_none_or(|v| v == "0")
    });
    if skip_rt && named(shaders, b"CS_RaytracingResolve") {
        return Some("shades ray-tracing hits without BVH, left out");
    }
    static SKIP_ACTIVATE_RAYS: OnceLock<bool> = OnceLock::new();
    let skip_activate =
        *SKIP_ACTIVATE_RAYS.get_or_init(|| std::env::var_os("LEILA_ACTIVATE_RAYS").is_some_and(|v| v == "0"));
    if skip_activate && named(shaders, b"CS_ScreenProbes_ActivateRays") {
        return Some("ray activation shader without BVH, left out");
    }
    if let Some(reason) = dead_rt_left_out(shaders, dead_rt) {
        return Some(reason);
    }
    None
}

fn scene_input(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| {
        matches!(
            s.hash.as_str(),
            "970c4fbb3b017c0e"
                | "068c90badc86f1fd"
                | "e4a7e088c7780ce8"
                | "ebe4e53f031f5249"
                | "2cc4c197ee29e291"
                | "369cbe906ea72764"
                | HEAD_BLEND_SHAPE_MAP
        ) || crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str())
    })
}

const HEAD_BLEND_SHAPE_MAP: &str = "61e54e90adccaf6a";

unsafe impl Send for Pending {}
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        Self::new_with(shaders, graphics, DeadRtPolicy::current())
    }

    fn new_with(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Box<GraphicsState>>,
        dead_rt: DeadRtPolicy,
    ) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        let family = family_of(&key);
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        let scene_input = scene_input(&shaders);
        let screen = (graphics.as_ref().is_some_and(|g| g.screen_pass())
            && shaders.iter().all(|s| s.stage != "mesh"))
            || scene_input;
        let character = character_wait() && graphics.as_ref().is_some_and(|g| g.skinned());
        if character {
            let n = CHARACTERS.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::info!(n, "skinned pipelines, waited for as passes over the screen (LEILA_CHARACTER_WAIT)");
            }
        }
        let key = key.finalize().to_hex()[..32].to_owned();
        let left_out = left_out(&shaders, dead_rt).or_else(|| crashed_the_compiler(&key).then_some("crashed the driver's compiler in the preload"));
        let long = long_compute(&shaders);
        Pending {
            screen,
            character,
            scene_input,
            left_out,
            long,
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            was_unasked: AtomicBool::new(false),
            was_early_compute: AtomicBool::new(false),
            asked_frame: AtomicU64::new(0),
            screen_dropped: AtomicU64::new(u64::MAX),
            dropped_draws: AtomicU64::new(0),
            ran_out: AtomicBool::new(false),
            waited_ms: AtomicU64::new(0),
            made: OnceLock::new(),
            key,
            used: AtomicBool::new(false),
            maker: AtomicU64::new(0),
            waiters: AtomicU32::new(0),
            building: Mutex::new(()),
            retry_at: AtomicU64::new(0),
            driver_oom: AtomicBool::new(false),
            expedited: AtomicBool::new(false),
            kept_up: AtomicBool::new(false),
            family,
            sibling: AtomicBool::new(false),
            was_sibling: AtomicBool::new(false),
        }
    }

    pub(super) fn crashed(&self) {
        let _ = self.made.set(None);
        self.queue_state.store(MAKING, Ordering::Relaxed);
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    fn waits_as_screen(&self) -> bool {
        (self.screen || self.character || (self.graphics.is_some() && wait_all())) && screens_first()
    }

    fn make(&self) {
        self.make_with(|driver_oom| {
            let began = Instant::now();
            let made = super::guard::limited(|| HostPipeline::build(&self.shaders, self.graphics.as_deref(), Some(driver_oom)));
            super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
            made
        });
    }

    fn make_with(&self, build: impl FnOnce(&mut bool) -> Option<HostPipeline>) {
        {
            let _one = loop {
                match self.building.try_lock() {
                    Ok(held) => break held,
                    Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => {
                        if self.made.get().is_some() {
                            return;
                        }
                        let (lock, done) = &DONE;
                        let held = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if self.made.get().is_some() {
                            return;
                        }
                        let _ = done.wait_timeout(held, Duration::from_millis(5));
                    }
                }
            };
            if self.made.get().is_none() && self.retry_blocked() {
                let _ = self.queue_state.compare_exchange(MAKING, NOT_QUEUED, Ordering::Relaxed, Ordering::Relaxed);
            } else if self.made.get().is_none() {
                let mut driver_oom = false;
                crate::memguard::take_deferred();
                let (built, deferred) = match catch_unwind(AssertUnwindSafe(|| build(&mut driver_oom))) {
                    Ok(pipeline) => {
                        let guarded = crate::memguard::take_deferred();
                        if driver_oom && pipeline.is_none() {
                            self.driver_oom.store(true, Ordering::Relaxed);
                        }
                        (pipeline, guarded || driver_oom)
                    }
                    Err(_) => {
                        tracing::warn!(shaders = ?self.shaders, "host pipeline build panicked");
                        crate::memguard::take_deferred();
                        (None, false)
                    }
                };
                if !settle(&self.made, built, deferred) && self.made.get().is_none() {
                    self.defer(driver_oom);
                }
            }
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

const RETRY_AFTER_MS: u64 = 1000;

const DRIVER_RETRY_INTERVAL_MS: u64 = 250;
static NEXT_DRIVER_RETRY: AtomicU64 = AtomicU64::new(0);

fn reserve_driver_retry(next: &AtomicU64, now: u64) -> bool {
    let at = next.load(Ordering::Relaxed);
    now >= at && next.compare_exchange(at, now.saturating_add(DRIVER_RETRY_INTERVAL_MS),
                                       Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

fn settle<T>(slot: &OnceLock<Option<T>>, built: Option<T>, deferred: bool) -> bool {
    if deferred && built.is_none() {
        return false;
    }
    slot.set(built).is_ok()
}

impl Pending {
    fn retry_waits(&self) -> bool {
        let at = self.retry_at.load(Ordering::Relaxed);
        if at == 0 {
            return false;
        }
        let now = crate::host::now_ms();
        now < at || (self.driver_oom.load(Ordering::Relaxed) && now < NEXT_DRIVER_RETRY.load(Ordering::Relaxed))
    }

    fn retry_blocked(&self) -> bool {
        let at = self.retry_at.load(Ordering::Relaxed);
        if at == 0 {
            return false;
        }
        let now = crate::host::now_ms();
        now < at || (self.driver_oom.load(Ordering::Relaxed) && !reserve_driver_retry(&NEXT_DRIVER_RETRY, now))
    }

    fn defer(&self, driver_oom: bool) {
        static GUARD: AtomicU64 = AtomicU64::new(0);
        static DRIVER: AtomicU64 = AtomicU64::new(0);
        let (counter, reason) = if driver_oom {
            (&DRIVER, "D3D12 returned E_OUTOFMEMORY")
        } else {
            (&GUARD, "memory guard")
        };
        let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n.is_power_of_two() {
            tracing::warn!(
                shaders = ?self.shaders,
                so_far = n, reason,
                "host pipeline not made: {reason}; it is tried again {RETRY_AFTER_MS} ms later, its draws are dropped until then"
            );
        }
        self.retry_at.store(crate::host::now_ms() + RETRY_AFTER_MS, Ordering::Relaxed);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    if let Some(why) = p.left_out {
        return Some(format!("left out on purpose: {why}"));
    }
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

#[cfg(test)]
pub(super) fn test_pending() -> Pending {
    Pending::new(Vec::new(), None)
}

#[cfg(test)]
pub(super) fn settled(p: &Pending) -> bool {
    p.made.get().is_some_and(Option::is_none)
}

pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("LEILA_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(millis, "host pipeline wait budget per frame");
        Duration::from_millis(millis)
    })
}

fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("LEILA_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

fn screens_first() -> bool {
    !screen_budget().is_zero()
}

fn character_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_CHARACTER_WAIT").is_some_and(|v| v == "1"))
}

fn wait_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_WAIT_ALL").is_none_or(|v| v != "0"))
}

static CHARACTERS: AtomicU64 = AtomicU64::new(0);

fn screen_early() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SCREEN_EARLY").is_none_or(|v| v != "0"))
}

static WAITING: AtomicU64 = AtomicU64::new(0);

static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn is_left_out(p: &Pending) -> bool {
    p.left_out.is_some()
}

pub(crate) fn take_left_out() -> u64 {
    LEFT_OUT.swap(0, Ordering::Relaxed)
}

pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() {
        LEFT_OUT.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        first_use(p);
    }
    if p.made.get().is_none() {
        let frame = crate::frame::current();
        p.asked_frame.store(frame, Ordering::Relaxed);
        start(p, REQUESTED);
        if !p.retry_waits() {
            if big_aside(p) {
                dropped(p, frame);
            } else if p.graphics.is_none() && compute_waits() && compute_room(frame) {
                let began = Instant::now();
                if p.waiters.fetch_add(1, Ordering::SeqCst) == 0 {
                    boost(p, true);
                }
                p.make();
                if p.waiters.fetch_sub(1, Ordering::SeqCst) == 1 && p.made.get().is_none() {
                    boost(p, false);
                }
                let waited = began.elapsed();
                if crate::bench::on() {
                    crate::bench::PIPELINE_WAITS.record(waited, p.made.get().is_some_and(Option::is_some));
                }
                compute_spent(frame, waited);
            } else {
                let frame = crate::frame::current();
                wait(p, frame);
                if p.graphics.is_some() && p.made.get().is_none() {
                    p.dropped_draws.fetch_add(1, Ordering::Relaxed);
                }
                if p.made.get().is_none() {
                    dropped(p, frame);
                }
            }
        }
    }
    if p.screen && p.screen_dropped.load(Ordering::Relaxed) != u64::MAX {
        screen_drawn(p);
    }
    p.made.get()?.as_ref()
}

fn first_use(p: &Arc<Pending>) {
    if p.sibling.load(Ordering::Relaxed) {
        SIBLINGS_ASKED.fetch_add(1, Ordering::Relaxed);
        if p.made.get().is_some() {
            SIBLINGS_READY.fetch_add(1, Ordering::Relaxed);
        }
    }
    if super::library::note_used(&p.key) && p.made.get().is_none() {
        warm_siblings(p);
    }
}

fn big_aside(p: &Pending) -> bool {
    static FROM: OnceLock<usize> = OnceLock::new();
    let from = *FROM.get_or_init(|| std::env::var("LEILA_RT_BIG_ASIDE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    from > 0
        && p.graphics.is_none()
        && !p.screen
        && !p.scene_input
        && crate::hwrt::requested()
        && p.shaders.iter().any(|s| s.container.len() >= from)
}

pub(crate) fn made_or_start(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() {
        return None;
    }
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
    }
    match p.made.get() {
        Some(made) => made.as_ref(),
        None => {
            start(p, REQUESTED);
            None
        }
    }
}

#[derive(Default)]
struct Dropped {
    frame: u64,
    draws: u64,
    pipelines: std::collections::HashSet<usize>,
    keys: Vec<String>,
    logged_at: Option<Instant>,
    lines: u32,
    skipped: u64,
}

fn dropped(p: &Arc<Pending>, frame: u64) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_DROP_LOG").is_none_or(|v| v != "0")) {
        return;
    }
    static DROPPED: Mutex<Option<Dropped>> = Mutex::new(None);
    let mut d = DROPPED.lock().unwrap_or_else(|e| e.into_inner());
    let d = d.get_or_insert_with(Dropped::default);
    if d.frame != frame {
        if d.draws > 0 {
            let now = Instant::now();
            if d.logged_at.is_none_or(|at| now - at >= Duration::from_secs(1)) {
                d.logged_at = Some(now);
                d.lines = 0;
            }
            if d.lines < 4 {
                d.lines += 1;
                tracing::info!(
                    frame = d.frame,
                    draws = d.draws,
                    pipelines = d.pipelines.len(),
                    frames_not_logged = d.skipped,
                    keys = %d.keys.join(" "),
                    "draws dropped for pipelines not made yet"
                );
                d.skipped = 0;
            } else {
                d.skipped += 1;
            }
        }
        d.frame = frame;
        d.draws = 0;
        d.pipelines.clear();
        d.keys.clear();
    }
    d.draws += 1;
    if d.pipelines.insert(Arc::as_ptr(p) as usize) && d.keys.len() < 16 {
        d.keys.push(p.key.clone());
    }
}

fn compute_waits_most() -> Duration {
    static MOST: OnceLock<Duration> = OnceLock::new();
    *MOST.get_or_init(|| {
        let ms = std::env::var("LEILA_PIPELINE_COMPUTE_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(3000);
        Duration::from_millis(ms)
    })
}

static COMPUTE_SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));

fn time_for_frame(spent: &mut (u64, Duration), frame: u64) -> Option<&mut Duration> {
    if spent.0 == u64::MAX || frame > spent.0 {
        *spent = (frame, Duration::ZERO);
    }
    (spent.0 == frame).then_some(&mut spent.1)
}

fn compute_room(frame: u64) -> bool {
    let mut spent = COMPUTE_SPENT.lock().unwrap_or_else(|e| e.into_inner());
    time_for_frame(&mut spent, frame).is_some_and(|time| *time < compute_waits_most())
}

fn compute_spent(frame: u64, took: Duration) {
    let mut spent = COMPUTE_SPENT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(time) = time_for_frame(&mut spent, frame) else { return };
    *time += took;
    if *time >= compute_waits_most() && *time - took < compute_waits_most() {
        tracing::info!(frame, waited_ms = time.as_millis() as u64, "compute pipelines: this frame waited its most for them; the rest are made by the workers");
    }
}

fn compute_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_COMPUTE_WAIT").is_none_or(|v| v != "0"))
}

pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() {
        return false;
    }
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

fn prefetch_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_PREFETCH").is_none_or(|v| v != "0"))
}

static PREFETCHED: Mutex<Option<std::collections::HashMap<String, Arc<Pending>>>> = Mutex::new(None);

pub(crate) fn adopt(p: Pending) -> Arc<Pending> {
    let p = if !prefetch_on() || !super::library::wanted_early(&p.key) {
        Arc::new(p)
    } else {
        let mut map = PREFETCHED.lock().unwrap_or_else(|e| e.into_inner());
        match map.get_or_insert_default().entry(p.key.clone()) {
            std::collections::hash_map::Entry::Occupied(made_ready) => return made_ready.get().clone(),
            std::collections::hash_map::Entry::Vacant(new) => new.insert(Arc::new(p)).clone(),
        }
    };
    note_family(&p);
    p
}

fn family_of(shaders: &blake3::Hasher) -> u64 {
    let hash = shaders.finalize();
    let bytes: [u8; 8] = hash.as_bytes()[..8].try_into().expect("32 bytes");
    u64::from_le_bytes(bytes)
}

static FAMILIES: Mutex<Option<std::collections::HashMap<u64, Vec<std::sync::Weak<Pending>>>>> = Mutex::new(None);

static SIBLINGS: AtomicU64 = AtomicU64::new(0);
static SIBLINGS_ASKED: AtomicU64 = AtomicU64::new(0);
static SIBLINGS_READY: AtomicU64 = AtomicU64::new(0);

fn note_family(p: &Arc<Pending>) {
    if p.graphics.is_none() || p.shaders.is_empty() || siblings_most() == 0 {
        return;
    }
    let mut families = FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
    let family = families.get_or_insert_default().entry(p.family).or_default();
    family.push(Arc::downgrade(p));
    if family.len() >= 16 && family.len().is_power_of_two() {
        family.retain(|q| q.strong_count() > 0);
    }
}

fn siblings_most() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| siblings_most_from(std::env::var("LEILA_PIPELINE_SIBLINGS").ok().as_deref()))
}

fn siblings_most_from(asked: Option<&str>) -> usize {
    asked.and_then(|v| v.trim().parse().ok()).unwrap_or(8).min(64)
}

fn siblings_of(p: &Arc<Pending>, family: &[std::sync::Weak<Pending>], most: usize) -> Vec<Arc<Pending>> {
    family
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .filter(|q| {
            !Arc::ptr_eq(q, p)
                && q.key != p.key
                && q.left_out.is_none()
                && q.queue_state.load(Ordering::Relaxed) == NOT_QUEUED
                && q.made.get().is_none()
                && !q.retry_waits()
        })
        .take(most)
        .collect()
}

fn warm_siblings(p: &Arc<Pending>) {
    let most = siblings_most();
    if most == 0 || p.graphics.is_none() || !workers() {
        return;
    }
    let siblings = {
        let families = FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(family) = families.as_ref().and_then(|f| f.get(&p.family)) else { return };
        siblings_of(p, family, most)
    };
    if siblings.is_empty() {
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let mut queued: u64 = 0;
    for q in &siblings {
        if queue.push_sibling(q) {
            queued += 1;
        }
    }
    drop(queue);
    if queued == 0 {
        return;
    }
    PEAK.fetch_max(WAITING.fetch_add(queued, Ordering::Relaxed) + queued, Ordering::Relaxed);
    let before = SIBLINGS.fetch_add(queued, Ordering::Relaxed);
    if (before + queued).ilog2() != before.checked_ilog2().unwrap_or(u32::MAX) {
        tracing::info!(
            queued = before + queued,
            asked_for = SIBLINGS_ASKED.load(Ordering::Relaxed),
            found_made = SIBLINGS_READY.load(Ordering::Relaxed),
            "pipelines queued ahead with a sibling's first draw (LEILA_PIPELINE_SIBLINGS=0: not)"
        );
    }
    AVAILABLE.notify_all();
}

fn prefetch() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !prefetch_on() {
        return;
    }
    ONCE.call_once(|| {
        let Some(dir) = super::library::folder() else { return };
        let _ = std::thread::Builder::new().name("leila-pipeline-prefetch".into()).spawn(move || {
            let began = Instant::now();
            let wanted = super::library::early_keys();
            let recipes = super::known::recipes(&dir, &wanted);
            let described = recipes.len();
            let mut started = 0;
            for (shaders, graphics) in recipes {
                let p = adopt(Pending::new(shaders, graphics));
                if p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED && p.made.get().is_none() {
                    started += 1;
                }
                early_start(&p);
            }
            tracing::info!(
                wanted = wanted.len(),
                described,
                started,
                ms = began.elapsed().as_millis() as u64,
                "the early list's pipelines started from the book (LEILA_PIPELINE_PREFETCH=0: not)"
            );
        });
    });
}

pub(crate) fn early(p: &Arc<Pending>) {
    prefetch();
    early_start(p);
}

fn early_start(p: &Arc<Pending>) {
    if p.left_out.is_some() {
        return;
    }
    let screen = p.screen && screens_first() && screen_early();
    if !p.shaders.is_empty() && (p.scene_input || screen || super::library::wanted_early(&p.key)) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, if p.scene_input { REQUESTED } else { EARLY });
    }
}

fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

static BOOSTED: AtomicU64 = AtomicU64::new(0);

fn boosting() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_BOOST").is_none_or(|v| v != "0"))
}

fn base_priority(screens_only: bool) -> i32 {
    use windows_sys::Win32::System::Threading::{THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_LOWEST};
    let lowest = !screens_only && std::env::var_os("LEILA_PIPELINE_LOWEST").is_none_or(|v| v != "0");
    if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL }
}

fn boost(p: &Pending, up: bool) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenThread, SetThreadPriority, THREAD_PRIORITY_NORMAL, THREAD_SET_LIMITED_INFORMATION,
    };
    if !boosting() {
        return;
    }
    let maker = p.maker.load(Ordering::SeqCst);
    if maker == 0 {
        return;
    }
    let (id, screens_only) = (maker as u32, maker >> 32 != 0);
    unsafe {
        let thread = OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, id);
        if thread.is_null() {
            return;
        }
        let priority = if up { THREAD_PRIORITY_NORMAL } else { base_priority(screens_only) };
        if SetThreadPriority(thread, priority) != 0 && up {
            BOOSTED.fetch_add(1, Ordering::Relaxed);
        }
        CloseHandle(thread);
    }
}

static PRESENTED_US: AtomicU64 = AtomicU64::new(0);
static EPOCH: OnceLock<Instant> = OnceLock::new();
static HELD_TOLD: AtomicU64 = AtomicU64::new(0);

fn since_epoch_us() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

pub(crate) fn presented() {
    if held_limit().is_some() {
        PRESENTED_US.store(since_epoch_us() + 1, Ordering::Relaxed);
    }
}

fn held_limit() -> Option<Duration> {
    static LIMIT: OnceLock<Option<Duration>> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let millis = match std::env::var("LEILA_HELD_FRAME_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
            Some(ms) => ms,
            None if wait_all() => 20_000,
            None => return None,
        };
        tracing::info!(millis, "pipeline waits stop once a frame is held this long");
        (millis > 0).then(|| Duration::from_millis(millis))
    })
}

fn held_room() -> Option<Duration> {
    let limit = held_limit()?;
    let at = PRESENTED_US.load(Ordering::Relaxed);
    if at == 0 {
        return None;
    }
    let held = Duration::from_micros(since_epoch_us().saturating_sub(at - 1));
    let room = limit.saturating_sub(held);
    if room.is_zero() && HELD_TOLD.swap(at, Ordering::Relaxed) != at {
        tracing::warn!(
            held_ms = held.as_millis() as u64,
            still_being_made = waiting(),
            "a frame held past LEILA_HELD_FRAME_MS: its draws do not wait for pipelines until the next present"
        );
    }
    Some(room)
}

fn wait_free_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_WAIT_FREE").is_some_and(|v| v == "1"))
}

fn screen_wait_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SCREEN_WAIT_ONCE").is_some_and(|v| v == "1"))
}

fn wait_for_pipeline(p: &Pending, started: Instant, budget: Duration) -> bool {
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none()
        && !p.retry_waits()
        && !(p.driver_oom.load(Ordering::Relaxed) && p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED)
    {
        let rest = budget.saturating_sub(started.elapsed());
        if rest.is_zero() {
            return true;
        }
        let _span = crate::timeline::span("wait for demanded pipeline");
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    false
}

fn reserve_wait(spent: &mut (u64, Duration), frame: u64, budget: Duration, room: Option<Duration>, shared: bool) -> Duration {
    let Some(time) = time_for_frame(spent, frame) else { return Duration::ZERO };
    let left = budget.saturating_sub(*time).min(room.unwrap_or(Duration::MAX));
    if shared {
        *time += left;
    }
    left
}

fn wait_once() -> Option<Duration> {
    static ONCE: OnceLock<Option<Duration>> = OnceLock::new();
    *ONCE.get_or_init(|| wait_once_from(std::env::var("LEILA_PIPELINE_WAIT_ONCE_MS").ok().as_deref()))
}

fn wait_once_from(asked: Option<&str>) -> Option<Duration> {
    let ms = asked?.trim().parse::<u64>().ok()?;
    (ms > 0).then_some(Duration::from_millis(ms))
}

fn wait_once_left(cap: Option<Duration>, waited_ms: u64) -> Option<Duration> {
    cap.map(|cap| cap.saturating_sub(Duration::from_millis(waited_ms)))
}

static WAITED_OUT: AtomicU64 = AtomicU64::new(0);

const DRAW_ONCE_MS: u64 = 100;

fn draw_once() -> Option<Duration> {
    static ONCE: OnceLock<Option<Duration>> = OnceLock::new();
    *ONCE.get_or_init(|| draw_once_from(std::env::var("LEILA_PIPELINE_DRAW_ONCE_MS").ok().as_deref()))
}

fn draw_once_from(asked: Option<&str>) -> Option<Duration> {
    let ms = asked.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(DRAW_ONCE_MS);
    (ms > 0).then_some(Duration::from_millis(ms))
}

fn has_fallback(p: &Pending) -> bool {
    has_fallback_with(p, wait_all())
}

fn has_fallback_with(p: &Pending, wait_all: bool) -> bool {
    p.graphics.is_some() && !p.screen && !p.character && !wait_all
}

fn once_cap(p: &Pending) -> Option<Duration> {
    once_cap_for(wait_once(), draw_once(), has_fallback(p))
}

fn once_cap_for(all: Option<Duration>, draws: Option<Duration>, fallback: bool) -> Option<Duration> {
    match (all, draws.filter(|_| fallback)) {
        (Some(all), Some(draws)) => Some(all.min(draws)),
        (all, draws) => all.or(draws),
    }
}

fn waited_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_WAITED_FIRST").is_none_or(|v| v != "0"))
}

static KEPT_UP: AtomicUsize = AtomicUsize::new(0);

fn keep_up_most() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| keep_up_most_from(std::env::var("LEILA_PIPELINE_BOOST_KEEP").ok().as_deref()))
}

fn keep_up_most_from(asked: Option<&str>) -> usize {
    asked.and_then(|v| v.trim().parse().ok()).unwrap_or(2).min(16)
}

fn keep_up(p: &Pending) -> bool {
    keep_up_with(p, has_fallback(p), &KEPT_UP, keep_up_most())
}

fn keep_up_with(p: &Pending, fallback: bool, kept: &AtomicUsize, most: usize) -> bool {
    let gone = |p: &Pending| {
        p.made.get().is_some() || p.retry_waits() || p.queue_state.load(Ordering::SeqCst) == NOT_QUEUED
    };
    if !boosting() || !fallback || gone(p) {
        return false;
    }
    if p.kept_up.load(Ordering::SeqCst) {
        return true;
    }
    if kept.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < most).then_some(n + 1)).is_err() {
        return false;
    }
    if p.kept_up.swap(true, Ordering::SeqCst) {
        kept.fetch_sub(1, Ordering::SeqCst);
        return true;
    }
    if gone(p) {
        let_down_with(p, kept);
        return false;
    }
    true
}

fn let_down(p: &Pending) {
    let_down_with(p, &KEPT_UP);
}

fn let_down_with(p: &Pending, kept: &AtomicUsize) {
    if p.kept_up.swap(false, Ordering::SeqCst) {
        kept.fetch_sub(1, Ordering::SeqCst);
    }
}

fn wait(p: &Pending, frame: u64) {
    wait_capped(p, frame, once_cap(p));
}

fn wait_capped(p: &Pending, frame: u64, once: Option<Duration>) {
    let screen = p.waits_as_screen();
    if screen && p.ran_out.load(Ordering::Relaxed) {
        return;
    }
    let budget = if screen { screen_budget() } else { wait_budget() };
    let room = held_room();
    if budget.is_zero() || room.is_some_and(|r| r.is_zero()) {
        return;
    }
    let once_left = wait_once_left(once, p.waited_ms.load(Ordering::Relaxed));
    if once_left.is_some_and(|left| left.is_zero()) {
        return;
    }
    if !screen
        && wait_free_only()
        && p.queue_state.load(Ordering::Relaxed) != MAKING
        && GENERAL_BUSY.load(Ordering::Relaxed) >= GENERAL_WORKERS.load(Ordering::Relaxed)
    {
        return;
    }
    static SPENT: [Mutex<(u64, Duration)>; 2] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 2];
    let spent_of = &SPENT[usize::from(screen)];
    let shared = shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        let room = [room, once_left].into_iter().flatten().min();
        reserve_wait(&mut spent, frame, budget, room, shared)
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if p.waiters.fetch_add(1, Ordering::SeqCst) == 0 {
        boost(p, true);
    }
    if waited_first() && p.queue_state.load(Ordering::Relaxed) == REQUESTED && !p.expedited.load(Ordering::Relaxed) {
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).expedite(p);
    }
    let timed_out = wait_for_pipeline(p, started, left);
    if p.waiters.fetch_sub(1, Ordering::SeqCst) == 1 && p.made.get().is_none() && !keep_up(p) {
        boost(p, false);
    }
    let elapsed = started.elapsed();
    if crate::bench::on() {
        crate::bench::PIPELINE_WAITS.record(elapsed, p.made.get().is_some_and(Option::is_some));
    }
    let waited = elapsed.min(left);
    let before = p.waited_ms.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
    if let Some(cap) = once
        && Duration::from_millis(before) < cap
        && Duration::from_millis(before) + waited >= cap
    {
        let n = WAITED_OUT.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                n,
                "pipelines whose once-wait is spent: they build on the workers, their draws dropped until made (LEILA_PIPELINE_DRAW_ONCE_MS, LEILA_PIPELINE_WAIT_ONCE_MS)"
            );
        }
    }
    if screen
        && timed_out
        && screen_wait_once()
        && p.made.get().is_none()
        && !p.ran_out.swap(true, Ordering::Relaxed)
    {
        tracing::info!(
            ms = waited.as_millis() as u64,
            shaders = ?p.shaders,
            "a pass over the screen ran out its wait: later frames draw without it until it is made (LEILA_SCREEN_WAIT_ONCE)"
        );
    }
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            frame,
            formats = ?target_formats(p),
            character = p.character,
            shaders = ?p.shaders,
            "a pass over the screen was waited for (LEILA_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    if screen && p.made.get().is_none() {
        let _ = p.screen_dropped.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed);
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

fn target_formats(p: &Pending) -> &[DXGI_FORMAT] {
    p.graphics.as_ref().map_or(&[], |g| &g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize])
}

#[cold]
fn screen_drawn(p: &Pending) {
    if p.made.get().is_none_or(Option::is_none) {
        return;
    }
    let first = p.screen_dropped.swap(u64::MAX, Ordering::Relaxed);
    if first != u64::MAX {
        tracing::info!(
            dropped_at = first,
            frame = crate::frame::current(),
            formats = ?target_formats(p),
            shaders = ?p.shaders,
            "a pass over the screen dropped after its wait is drawn"
        );
    }
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

fn slow_limit() -> usize {
    static COLD: OnceLock<usize> = OnceLock::new();
    let cold = *COLD.get_or_init(|| (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1));
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| match std::env::var_os("LEILA_PIPELINE_SLOW") {
        Some(v) if v == "0" => Some(false),
        Some(v) if v == "1" => Some(true),
        _ => None,
    });
    slow_limit_for(asked, serving(), cold)
}

fn serving() -> bool {
    use super::library::{LOADED, MADE};
    super::library::warm() && MADE.load(Ordering::Relaxed) * 4 <= LOADED.load(Ordering::Relaxed)
}

fn slow_limit_for(asked: Option<bool>, warm: bool, cold: usize) -> usize {
    match asked {
        Some(false) => usize::MAX,
        Some(true) => cold,
        None if warm => usize::MAX,
        None => cold,
    }
}

fn keep_free() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("LEILA_PIPELINE_KEEP_FREE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        n.min(GENERAL_WORKERS.load(Ordering::Relaxed).saturating_sub(1))
    })
}

const QUIET: Duration = Duration::from_secs(2);

fn quiet_slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let workers = worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get()));
        quiet_limit(std::env::var("LEILA_PIPELINE_SLOW_QUIET").ok().as_deref(), workers, slow_limit())
    })
}

fn quiet_limit(asked: Option<&str>, workers: usize, slow: usize) -> usize {
    match asked.map(str::trim) {
        Some("all") => workers.max(slow),
        Some("3/4") => (workers * 3 / 4).max(slow),
        _ => slow,
    }
}

fn longest_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_SLOW_FIRST").is_some_and(|v| v == "1"))
}

const LONG_MS: u64 = 10_000;

fn longest(list: &mut VecDeque<Arc<Pending>>, ms: impl Fn(&str) -> u64) -> Option<Arc<Pending>> {
    list.retain(|p| p.queue_state.load(Ordering::Relaxed) == EARLY);
    let at = (0..list.len()).max_by_key(|&i| (ms(&list[i].key), std::cmp::Reverse(i)))?;
    list.remove(at)
}

struct Queue {
    screen: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    promotions_since_sweep: usize,
    requested: VecDeque<Arc<Pending>>,
    blocked: VecDeque<Arc<Pending>>,
    siblings: VecDeque<Arc<Pending>>,
    siblings_now: usize,
    unasked_now: usize,
    others_at: Option<Instant>,
    early_compute_now: usize,
    early_compute_cap: usize,
    compute_now: usize,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            promotions_since_sweep: 0,
            requested: VecDeque::new(),
            blocked: VecDeque::new(),
            siblings: VecDeque::new(),
            siblings_now: 0,
            unasked_now: 0,
            others_at: None,
            early_compute_now: 0,
            early_compute_cap: usize::MAX,
            compute_now: 0,
        }
    }

    fn slow_cap(&self) -> usize {
        if self.others_at.is_none_or(|at| at.elapsed() >= QUIET) { quiet_slow_limit() } else { slow_limit() }
    }

    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        let slow = slow_limit() != usize::MAX
            && super::library::slow(&p.key)
            && !(p.screen && screen_early());
        self.push_as(p, priority, slow)
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if prev == NOT_QUEUED {
            p.expedited.store(false, Ordering::Relaxed);
        }
        if priority == REQUESTED || !slow {
            self.others_at = Some(Instant::now());
        }
        if p.screen && screens_first() && screen_early() {
            if prev == NOT_QUEUED {
                self.screen.push_back(p.clone());
            }
        } else if priority == REQUESTED && p.waits_as_screen() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        if prev == EARLY {
            self.promotions_since_sweep += 1;
        }
        Some(prev == NOT_QUEUED)
    }

    fn expedite(&mut self, p: &Pending) -> bool {
        if p.queue_state.load(Ordering::Relaxed) != REQUESTED || p.expedited.swap(true, Ordering::Relaxed) {
            return false;
        }
        let is = |q: &Arc<Pending>| std::ptr::eq(Arc::as_ptr(q), p);
        if let Some(at) = self.requested.iter().position(is) {
            let p = self.requested.remove(at).expect("in the list");
            self.blocked.push_back(p);
            return true;
        }
        let Some(at) = self.screen.iter().position(is) else { return false };
        let p = self.screen.remove(at).expect("in the list");
        self.screen.push_front(p);
        true
    }

    fn push_sibling(&mut self, p: &Arc<Pending>) -> bool {
        if p.queue_state
            .compare_exchange(NOT_QUEUED, EARLY, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return false;
        }
        p.expedited.store(false, Ordering::Relaxed);
        p.sibling.store(true, Ordering::Relaxed);
        self.siblings.push_back(p.clone());
        true
    }

    #[allow(dead_code)]
    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        self.pop_in(screens_only, false, slow_limit)
    }

    fn pop_in(&mut self, screens_only: bool, asked_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        let early_slots = self.early.len() + self.slow.len() + self.siblings.len();
        if self.promotions_since_sweep != 0 && self.promotions_since_sweep >= early_slots.div_ceil(2) {
            let early = |p: &Arc<Pending>| p.queue_state.load(Ordering::Relaxed) == EARLY;
            self.early.retain(early);
            self.slow.retain(early);
            self.siblings.retain(early);
            self.promotions_since_sweep = 0;
        }
        let compute_free = self.early_compute_now < self.early_compute_cap;
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            if compute_free {
                return std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY);
            }
            let at = list.iter().position(|p| p.graphics.is_some() && p.queue_state.load(Ordering::Relaxed) == EARLY)?;
            list.remove(at)
        };
        let mut p = self.screen.pop_front();
        let mut unasked = false;
        if p.is_none() && !screens_only {
            p = self.blocked.pop_front();
        }
        if p.is_none() && !screens_only {
            if compute_first() && compute_ahead_places().is_none_or(|n| self.compute_now < n) {
                p = compute_ahead(&mut self.requested, super::library::slow_ms);
            }
            if p.is_none() {
                p = if most_dropped_first() { most_dropped(&mut self.requested) } else { newest(&mut self.requested) }
                    .map(|p| quickest(&mut self.requested, p));
            }
            let free = keep_free() == 0 || self.unasked_now + keep_free() < GENERAL_WORKERS.load(Ordering::Relaxed);
            let mut early = p.is_none() && free && !asked_only;
            if early {
                p = unclaimed(&mut self.early);
                unasked = p.is_some();
            }
            if p.is_none() && free && !asked_only && self.slow_now < slow_limit {
                p = if hits_first() {
                    shortest(&mut self.slow, super::library::slow_ms)
                } else if longest_first() {
                    longest(&mut self.slow, super::library::slow_ms)
                } else {
                    unclaimed(&mut self.slow)
                };
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                    unasked = true;
                }
            }
            if p.is_none() && free && !asked_only && self.siblings_now < sibling_limit() {
                p = unclaimed(&mut self.siblings);
                if let Some(p) = &p {
                    p.was_sibling.store(true, Ordering::Relaxed);
                    self.siblings_now += 1;
                    unasked = true;
                }
            }
            early &= p.is_some();
            if let Some(p) = p.as_ref().filter(|p| early && p.graphics.is_none() && self.early_compute_cap != usize::MAX) {
                p.was_early_compute.store(true, Ordering::Relaxed);
                self.early_compute_now += 1;
            }
        }
        let p = p?;
        if unasked && keep_free() > 0 {
            p.was_unasked.store(true, Ordering::Relaxed);
            self.unasked_now += 1;
        }
        p.queue_state.store(MAKING, Ordering::Relaxed);
        if p.graphics.is_none() && compute_ahead_places().is_some() {
            self.compute_now += 1;
        }
        Some(p)
    }
}

fn compute_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_COMPUTE_FIRST").is_some_and(|v| v == "1"))
}

fn compute_ahead_places() -> Option<usize> {
    static N: OnceLock<Option<usize>> = OnceLock::new();
    *N.get_or_init(|| std::env::var("LEILA_COMPUTE_AHEAD").ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0))
}

fn compute_ahead(list: &mut VecDeque<Arc<Pending>>, ms: impl Fn(&str) -> u64) -> Option<Arc<Pending>> {
    let at = (0..list.len()).filter(|&i| list[i].graphics.is_none() && !list[i].long).min_by_key(|&i| ms(&list[i].key))?;
    list.remove(at)
}

fn now_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_NOW_FIRST").is_some_and(|v| v == "1"))
}

fn newest(list: &mut VecDeque<Arc<Pending>>) -> Option<Arc<Pending>> {
    if !now_first() {
        return list.pop_front();
    }
    let since = crate::frame::current().saturating_sub(1);
    let at = list.iter().position(|p| p.asked_frame.load(Ordering::Relaxed) >= since);
    match at {
        Some(at) => list.remove(at),
        None => list.pop_front(),
    }
}

fn hits_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_HITS_FIRST").is_some_and(|v| v == "1"))
}

fn shortest(list: &mut VecDeque<Arc<Pending>>, ms: impl Fn(&str) -> u64) -> Option<Arc<Pending>> {
    list.retain(|p| p.queue_state.load(Ordering::Relaxed) == EARLY);
    let at = (0..list.len()).min_by_key(|&i| (ms(&list[i].key), i))?;
    list.remove(at)
}

fn most_dropped_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("LEILA_PIPELINE_MOST_DROPPED").is_some_and(|v| v == "1")
    })
}

fn most_dropped(list: &mut VecDeque<Arc<Pending>>) -> Option<Arc<Pending>> {
    let at = (0..list.len())
        .max_by_key(|&i| (list[i].dropped_draws.load(Ordering::Relaxed), std::cmp::Reverse(i)))?;
    list.remove(at)
}

fn quick_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PIPELINE_QUICK_FIRST").is_some_and(|v| v == "1"))
}

fn quickest(list: &mut VecDeque<Arc<Pending>>, p: Arc<Pending>) -> Arc<Pending> {
    if !quick_first() || p.graphics.is_some() {
        return p;
    }
    quicker(list, p, super::library::slow_ms)
}

fn quicker(list: &mut VecDeque<Arc<Pending>>, p: Arc<Pending>, ms: impl Fn(&str) -> u64) -> Arc<Pending> {
    let at = (0..list.len()).filter(|&i| list[i].graphics.is_none()).min_by_key(|&i| ms(&list[i].key));
    match at {
        Some(at) if ms(&list[at].key) < ms(&p.key) => {
            let q = list.remove(at).expect("in the list");
            list.push_front(p);
            q
        }
        _ => p,
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority || p.retry_waits() {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        AVAILABLE.notify_all();
    }
}

fn compute_kept() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::env::var("LEILA_COMPUTE_KEEP").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

const SCREEN_WORKERS: usize = 2;

fn sibling_limit() -> usize {
    (GENERAL_WORKERS.load(Ordering::Relaxed) / 4).max(1)
}

static GENERAL_WORKERS: AtomicUsize = AtomicUsize::new(0);
static GENERAL_BUSY: AtomicUsize = AtomicUsize::new(0);

fn asked_workers() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("LEILA_PIPELINE_ASKED_WORKERS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
            .min(8)
    })
}

fn next(screens_only: bool, asked_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let quiet = quiet_slow_limit() > slow_limit();
        let cap = if quiet { queue.slow_cap() } else { slow_limit() };
        if let Some(p) = queue.pop_in(screens_only, asked_only, cap) {
            return p;
        }
        if quiet {
            queue = AVAILABLE.wait_timeout(queue, QUIET).unwrap_or_else(|e| e.into_inner()).0;
        } else {
            queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    worker_count_for(asked, processors, false)
}

fn worker_count_for(asked: Option<usize>, processors: usize, limited_ram: bool) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None if limited_ram => (processors * 3 / 4).clamp(2, 8),
        None => (processors * 3 / 4).clamp(2, 24),
    }
}

fn worker(screens_only: bool, asked_only: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_NORMAL,
    };
    if !screens_only {
        crate::cores::keep_off_the_frames_cores("leila-pipelines");
    }
    let not_lowest = screens_only || asked_only;
    let base = base_priority(not_lowest);
    let me = unsafe { u64::from(GetCurrentThreadId()) } | (u64::from(not_lowest) << 32);
    let set = |priority| {
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
    };
    loop {
        let p = next(screens_only, asked_only);
        p.maker.store(me, Ordering::SeqCst);
        let long = longest_first()
            && p.was_slow.load(Ordering::Relaxed)
            && super::library::slow_ms(&p.key) >= LONG_MS;
        let waited = boosting()
            && (p.waiters.load(Ordering::SeqCst) > 0 || p.kept_up.load(Ordering::SeqCst));
        if waited {
            BOOSTED.fetch_add(1, Ordering::Relaxed);
        }
        set(if long || waited { THREAD_PRIORITY_NORMAL } else { base });
        let hold = crate::cores::hold_long_on_fast_cores()
            && p.was_slow.load(Ordering::Relaxed)
            && super::library::slow_ms(&p.key) >= LONG_MS;
        if hold {
            crate::cores::hold_on_fast_cores(true);
        }
        if !screens_only && !asked_only {
            GENERAL_BUSY.fetch_add(1, Ordering::Relaxed);
        }
        super::guard::building(&p, screens_only, asked_only, || p.make());
        p.maker.store(0, Ordering::SeqCst);
        if hold {
            crate::cores::hold_on_fast_cores(false);
        }
        if long {
            set(base);
        }
        finished(&p, !screens_only && !asked_only);
    }
}

pub(super) fn spawn_worker(i: usize, screens_only: bool, asked_only: bool) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(format!("leila-pipelines-{i}"))
        .spawn(move || worker(screens_only, asked_only))
        .map(|_| ())
}

pub(super) fn finished(p: &Pending, general: bool) {
    let_down(p);
    if general {
        GENERAL_BUSY.fetch_sub(1, Ordering::Relaxed);
    }
    let slow = p.was_slow.swap(false, Ordering::Relaxed);
    let unasked = p.was_unasked.swap(false, Ordering::Relaxed);
    let early_compute = p.was_early_compute.swap(false, Ordering::Relaxed);
    let compute = p.graphics.is_none() && compute_ahead_places().is_some();
    let sibling = p.was_sibling.swap(false, Ordering::Relaxed);
    if slow || unasked || early_compute || compute || sibling {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.slow_now -= usize::from(slow);
        queue.siblings_now -= usize::from(sibling);
        queue.unasked_now -= usize::from(unasked);
        queue.early_compute_now -= usize::from(early_compute);
        queue.compute_now -= usize::from(compute);
        AVAILABLE.notify_all();
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        drained();
    } else {
        super::library::save_while_busy();
    }
}

fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        crate::indirect::early();
        let workers = worker_count_for(
            std::env::var("LEILA_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
            crate::residency::limited_host_ram(),
        );
        tracing::info!(workers, "pipeline workers");
        GENERAL_WORKERS.store(workers, Ordering::Relaxed);
        if compute_kept() > 0 {
            let cap = workers.saturating_sub(compute_kept()).max(1);
            tracing::info!(cap, "workers for compute pipelines no draw asked for (LEILA_COMPUTE_KEEP)");
            QUEUE.lock().unwrap_or_else(|e| e.into_inner()).early_compute_cap = cap;
        }
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        for i in 0..workers + screens + asked_workers() {
            let screens_only = (workers..workers + screens).contains(&i);
            let asked_only = i >= workers + screens;
            let spawned = spawn_worker(i, screens_only, asked_only);
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "no pipeline worker");
            } else {
                running = true;
            }
        }
        if let Some(every) = save_timer() {
            tracing::info!(secs = every.as_secs(), "pipeline library also saved on a timer");
            let saver = std::thread::Builder::new().name("leila-pipelines-save".into()).spawn(move || loop {
                std::thread::sleep(every);
                super::library::save(false);
            });
            if let Err(e) = saver {
                tracing::warn!(error = %e, "no pipeline library saver");
            }
        }
        running
    })
}

fn save_timer() -> Option<Duration> {
    save_timer_from(std::env::var("LEILA_LIBRARY_SAVE_TIMER_S").ok().as_deref())
}

fn save_timer_from(v: Option<&str>) -> Option<Duration> {
    let secs: u64 = v?.trim().parse().ok()?;
    (secs > 0).then(|| Duration::from_secs(secs.clamp(5, 3600)))
}

static PEAK: AtomicU64 = AtomicU64::new(0);

fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            boosted = BOOSTED.load(Ordering::Relaxed),
            siblings_ahead = SIBLINGS.load(Ordering::Relaxed),
            siblings_asked_for = SIBLINGS_ASKED.load(Ordering::Relaxed),
            siblings_found_made = SIBLINGS_READY.load(Ordering::Relaxed),
            waited_out = WAITED_OUT.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::refused::summary(false);
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crashed_keys_follow_the_fingerprint() {
        let k = "7891433dafb4d8fa11d084f157e7e236";
        let text = format!("{k} fp=aaaaaaaaaaaaaaaa exit code: 0xc0000005
bbbbbbbbbbbbbbbb {}
{} old
", "1".repeat(32), "2".repeat(32));
        let here = crashed_keys(&text, "aaaaaaaaaaaaaaaa");
        assert!(here.contains(k) && !here.contains(&"1".repeat(32)) && here.contains(&"2".repeat(32)));
        assert!(!crashed_keys(&text, "cccccccccccccccc").contains(k));
    }

    #[test]
    fn a_late_draw_cannot_reopen_the_next_frames_pipeline_wait_budget() {
        for budget in [Duration::from_millis(500), Duration::from_secs(10)] {
            for shared in [true, false] {
                let mut spent = (u64::MAX, Duration::ZERO);
                assert_eq!(reserve_wait(&mut spent, 11, budget, None, shared), budget);
                if !shared {
                    spent.1 += budget;
                }
                assert_eq!(reserve_wait(&mut spent, 10, budget, None, shared), Duration::ZERO);
                assert_eq!(spent, (11, budget));
                assert_eq!(reserve_wait(&mut spent, 11, budget, None, shared), Duration::ZERO);
                let room = Duration::from_millis(2);
                assert_eq!(reserve_wait(&mut spent, 12, budget, Some(room), shared), room);
            }
        }
    }

    #[test]
    fn the_slow_limit_is_lifted_with_a_warm_library() {
        assert_eq!(slow_limit_for(None, false, 3), 3, "cold: a quarter of the workers");
        assert_eq!(slow_limit_for(None, true, 3), usize::MAX, "warm: no limit");
        assert_eq!(slow_limit_for(Some(true), true, 3), 3, "LEILA_PIPELINE_SLOW=1: as before");
        assert_eq!(slow_limit_for(Some(false), false, 3), usize::MAX, "LEILA_PIPELINE_SLOW=0: none");
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (a, b) = (new(), new());
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&a, EARLY, true), Some(true));
        assert_eq!(queue.push_as(&b, EARLY, true), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(false, usize::MAX).unwrap(), &a));
        assert!(Arc::ptr_eq(&queue.pop(false, usize::MAX).unwrap(), &b));
    }

    #[test]
    fn a_waiting_draw_raises_the_worker_making_its_pipeline() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetCurrentThreadId, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_LOWEST,
            THREAD_PRIORITY_NORMAL,
        };
        if !boosting() {
            return;
        }
        let p = Arc::new(Pending::new(Vec::new(), None));
        let (to_test, from_worker) = std::sync::mpsc::channel::<i32>();
        let (to_worker, from_test) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
                to_test.send(GetCurrentThreadId() as i32).unwrap();
                for () in from_test {
                    to_test.send(GetThreadPriority(GetCurrentThread())).unwrap();
                }
            }
        });
        let id = from_worker.recv().unwrap() as u32;
        let ask = || {
            to_worker.send(()).unwrap();
            from_worker.recv().unwrap()
        };
        boost(&p, true);
        assert_eq!(ask(), THREAD_PRIORITY_LOWEST);
        p.maker.store(u64::from(id), Ordering::SeqCst);
        boost(&p, true);
        assert_eq!(ask(), THREAD_PRIORITY_NORMAL, "raised while a draw waits");
        boost(&p, false);
        assert_eq!(ask(), base_priority(false), "its own again after the wait");
        drop(to_worker);
        worker.join().unwrap();
    }

    #[test]
    fn a_pipeline_made_ready_is_the_one_the_title_gets() {
        let graphics = || None;
        let first = adopt(Pending::new(Vec::new(), graphics()));
        let again = adopt(Pending::new(Vec::new(), graphics()));
        assert!(!Arc::ptr_eq(&first, &again), "not on the early list: each its own");
        super::super::library::note_used(&first.key);
        let ready = adopt(Pending::new(Vec::new(), graphics()));
        let title = adopt(Pending::new(Vec::new(), graphics()));
        assert!(Arc::ptr_eq(&ready, &title), "on the early list: one for its key");
    }

    #[test]
    fn save_timer_is_off_unless_asked() {
        assert_eq!(save_timer_from(None), None);
        assert_eq!(save_timer_from(Some("0")), None);
        assert_eq!(save_timer_from(Some("x")), None);
        assert_eq!(save_timer_from(Some("20")), Some(Duration::from_secs(20)));
        assert_eq!(save_timer_from(Some("1")), Some(Duration::from_secs(5)));
    }

    #[test]
    fn compute_budget_ignores_older_frames() {
        let mut spent = (u64::MAX, Duration::ZERO);
        assert_eq!(time_for_frame(&mut spent, 41).copied(), Some(Duration::ZERO));
        let exhausted = Duration::from_secs(3);
        *time_for_frame(&mut spent, 42).unwrap() = exhausted;
        assert!(time_for_frame(&mut spent, 41).is_none());
        assert_eq!(time_for_frame(&mut spent, 42).copied(), Some(exhausted));
        assert_eq!(time_for_frame(&mut spent, 43).copied(), Some(Duration::ZERO));
    }

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 18);
        assert_eq!(worker_count(None, 32), 24);
        assert_eq!(worker_count(None, 64), 24);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
        assert_eq!(worker_count_for(None, 8, true), 6);
        assert_eq!(worker_count_for(None, 16, true), 8);
        assert_eq!(worker_count_for(None, 24, true), 8);
        assert_eq!(worker_count_for(Some(12), 8, true), 12);
    }

    #[test]
    fn a_compile_put_off_for_memory_is_tried_again_not_recorded() {
        let slot: OnceLock<Option<u32>> = OnceLock::new();
        assert!(!settle(&slot, None, true));
        assert!(slot.get().is_none());
        assert!(settle(&slot, Some(7), false));
        assert_eq!(slot.get(), Some(&Some(7)));
        assert!(!settle(&slot, Some(8), false), "recorded once");
        let other: OnceLock<Option<u32>> = OnceLock::new();
        assert!(settle(&other, Some(1), true));
        let own: OnceLock<Option<u32>> = OnceLock::new();
        assert!(settle(&own, None, false));
        assert_eq!(own.get(), Some(&None));
    }

    #[test]
    fn a_deferred_compile_exits_the_wait_without_a_timeout() {
        let p = Pending::new(Vec::new(), None);
        assert!(wait_for_pipeline(&p, Instant::now(), Duration::ZERO));
        std::thread::scope(|threads| {
            let (starting, started) = std::sync::mpsc::channel();
            let (result, finished) = std::sync::mpsc::channel();
            let pipeline = &p;
            threads.spawn(move || {
                starting.send(()).unwrap();
                let timed_out = wait_for_pipeline(pipeline, Instant::now(), Duration::from_secs(5));
                result.send(timed_out).unwrap();
            });
            started.recv().unwrap();
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|error| error.into_inner());
            p.retry_at.store(u64::MAX, Ordering::Relaxed);
            done.notify_all();
            drop(_held);
            assert!(!finished.recv_timeout(Duration::from_secs(2)).expect("waiter left on deferral"));
            assert!(p.made.get().is_none());
        });
    }

    #[test]
    fn a_pipeline_whose_compile_was_put_off_for_memory_is_made_later() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.make_with(|_| {
            let low = Some(crate::memguard::Figures { physical: 1 << 35, free_physical: 1 << 36, free_commit: 1 << 30 });
            crate::memguard::refuse_compile("a test", crate::memguard::Verdict::Commit, low);
            None
        });
        assert!(p.made.get().is_none(), "not recorded as refused");
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED, "the next ask queues it again");
        assert!(p.retry_waits(), "but not at once");
        assert!(!crate::memguard::deferred(), "the thread's flag is taken");
        start(&p, REQUESTED);
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let began = Instant::now();
        assert!(ready(&p).is_none());
        assert!(began.elapsed() < Duration::from_millis(400), "no budget spent waiting for a paused pipeline");
        p.retry_at.store(0, Ordering::Relaxed);
        assert!(!p.retry_waits());
        let mut ran = false;
        p.make_with(|_| {
            ran = true;
            None
        });
        assert!(ran);
        assert!(matches!(p.made.get(), Some(None)), "now recorded (here: the host had no pipeline for no shaders)");
    }

    #[test]
    fn actual_driver_allocation_error_leaves_the_pipeline_retryable() {
        use windows::core::Error;
        use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
        const CHILD: &str = "LEILA_TEST_DRIVER_PSO_OOM";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "pipeline::make::tests::actual_driver_allocation_error_leaves_the_pipeline_retryable", "--nocapture"])
                .env(CHILD, "1").output().unwrap();
            assert!(result.status.success(), "{}{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
            return;
        }
        if crate::host::host().is_none() {
            return;
        }
        let oom = Error::from_hresult(E_OUTOFMEMORY);
        assert!(!super::super::refused::failed("compute", &[], &oom, &[], None),
                "a caller without a pending retry must see the failure");
        let p = Pending::new(Vec::new(), None);
        p.make_with(|driver_oom| {
            super::super::refused::failed("compute", &[], &Error::from_hresult(E_OUTOFMEMORY), &[], Some(driver_oom));
            None
        });
        assert!(p.made.get().is_none(), "driver OOM permanently poisoned this pipeline");
        assert!(p.retry_waits());
        p.make_with(|_| panic!("immediate worker/draw duplicate reached compilation"));
        assert!(p.made.get().is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while p.retry_waits() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut retried = false;
        p.make_with(|_| { retried = true; None });
        assert!(retried, "a later demand should be allowed to enter the compiler");
        let bad = Pending::new(Vec::new(), None);
        bad.make_with(|driver_oom| {
            super::super::refused::failed("mesh", &[], &Error::from_hresult(E_INVALIDARG), &[], Some(driver_oom));
            None
        });
        assert!(matches!(bad.made.get(), Some(None)));
    }

    #[test]
    fn driver_retry_slot_is_shared_across_contending_workers() {
        let next = AtomicU64::new(0);
        let until = super::DRIVER_RETRY_INTERVAL_MS;
        let granted = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| { if super::reserve_driver_retry(&next, 1000) { granted.fetch_add(1, Ordering::Relaxed); } });
            }
        });
        assert_eq!(granted.load(Ordering::Relaxed), 1);
        assert!(!super::reserve_driver_retry(&next, 1000 + until - 1));
        assert!(super::reserve_driver_retry(&next, 1000 + until));
    }

    #[test]
    fn an_already_admitted_builder_rechecks_after_the_first_builder_defers() {
        let p = Pending::new(Vec::new(), None);
        let first_holds_build_lock = std::sync::Barrier::new(2);
        let second_saw_no_cooldown = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            let first = threads.spawn(|| p.make_with(|_| {
                first_holds_build_lock.wait();
                second_saw_no_cooldown.wait();
                crate::memguard::refuse_compile("test", crate::memguard::Verdict::Commit, None);
                None
            }));
            first_holds_build_lock.wait();
            assert!(!p.retry_waits());
            second_saw_no_cooldown.wait();
            let mut ran = false;
            p.make_with(|_| { ran = true; None });
            first.join().unwrap();
            assert!(!ran, "the second caller repeated the deferred build");
            assert!(p.made.get().is_none());
        });
    }

    #[test]
    fn a_queued_worker_honours_a_deferral_by_the_asking_thread() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&p, REQUESTED, false), Some(true));
        p.make_with(|_| {
            crate::memguard::refuse_compile("test", crate::memguard::Verdict::Commit, None);
            None
        });
        assert!(p.retry_waits());
        p.retry_at.store(u64::MAX, Ordering::Relaxed);
        let worker = queue.pop(false, 1).expect("the original queue entry");
        let mut attempts = 0;
        worker.make_with(|_| { attempts += 1; None });
        assert_eq!(attempts, 0, "a second builder ran during the cooldown");
        assert!(p.made.get().is_none(), "the result must stay retryable");

        p.retry_at.store(0, Ordering::Relaxed);
        assert_eq!(queue.push_as(&p, REQUESTED, false), Some(true));
        queue.pop(false, 1).unwrap().make_with(|_| { attempts += 1; None });
        assert_eq!(attempts, 1);
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn a_waiter_wakes_when_the_driver_defers_a_live_pipeline() {
        let p = Pending::new(Vec::new(), None);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        std::thread::scope(|threads| {
            let (starting, started) = std::sync::mpsc::channel();
            let pending = &p;
            let waiter = threads.spawn(move || {
                starting.send(()).unwrap();
                super::wait_for_pipeline(pending, Instant::now(), Duration::from_secs(2))
            });
            started.recv().unwrap();
            p.make_with(|driver_oom| {
                *driver_oom = true;
                None
            });
            assert!(!waiter.join().unwrap(), "driver deferral should finish the wait before timeout");
        });
    }

    #[test]
    fn an_expired_global_driver_retry_with_no_worker_is_not_waited_for() {
        const CHILD: &str = "LEILA_TEST_IDLE_DRIVER_RETRY";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "pipeline::make::tests::an_expired_global_driver_retry_with_no_worker_is_not_waited_for"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
            return;
        }
        let p = Pending::new(Vec::new(), None);
        p.driver_oom.store(true, Ordering::Relaxed);
        p.retry_at.store(1, Ordering::Relaxed);
        while crate::host::now_ms() <= 1 {
            std::thread::yield_now();
        }
        p.queue_state.store(MAKING, Ordering::Relaxed);
        super::NEXT_DRIVER_RETRY.store(u64::MAX, Ordering::Relaxed);
        p.make_with(|_| panic!("a worker entered during another key's retry slot"));
        assert!(p.made.get().is_none());
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        super::NEXT_DRIVER_RETRY.store(0, Ordering::Relaxed);
        assert!(!p.retry_waits());
        assert!(!super::wait_for_pipeline(&p, Instant::now(), Duration::ZERO),
                "an idle deferred key has no worker to wait for");
    }

    #[test]
    fn a_panicking_build_is_recorded_even_after_a_put_off_compile() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        p.make_with(|_| {
            crate::memguard::refuse_compile("a test", crate::memguard::Verdict::Commit, None);
            panic!("synthetic build panic after a compile was put off")
        });
        assert!(matches!(p.made.get(), Some(None)));
        assert!(!p.retry_waits());
    }

    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn a_panicking_pipeline_is_refused_and_the_worker_continues() {
        let bad = Arc::new(Pending::new(Vec::new(), None));
        let good = Arc::new(Pending::new(Vec::new(), None));
        let failed = bad.clone();
        let next = good.clone();
        let worker = std::thread::spawn(move || {
            failed.make_with(|_| panic!("synthetic pipeline build panic"));
            next.make_with(|_| None);
        });

        worker.join().expect("the pipeline worker should survive");
        assert!(matches!(bad.made.get(), Some(None)));
        assert!(matches!(good.made.get(), Some(None)));

        bad.make_with(|_| panic!("the refused pipeline should stay complete"));
        assert!(matches!(bad.made.get(), Some(None)));
    }

    #[test]
    fn pipelines_left_out_are_counted_and_never_queued() {
        let mut p = Pending::new(Vec::new(), None);
        p.left_out = Some("shades ray-tracing hits without BVH, left out");
        let p = Arc::new(p);
        let before = LEFT_OUT.load(Ordering::Relaxed);
        assert!(ready(&p).is_none());
        assert!(ready(&p).is_none());
        assert!(!now(&p));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert!(p.made.get().is_none());
        assert!(LEFT_OUT.load(Ordering::Relaxed) >= before + 2);
        #[cfg(feature = "diagnostics")]
        assert_eq!(
            missing(&p).as_deref(),
            Some("left out on purpose: shades ray-tracing hits without BVH, left out")
        );
    }

    #[test]
    fn the_most_dropped_is_taken_first() {
        let one = |(key, draws): (&str, u64)| {
            let mut p = Pending::new(Vec::new(), None);
            p.key = key.to_owned();
            p.dropped_draws.store(draws, Ordering::Relaxed);
            Arc::new(p)
        };
        let mut list: VecDeque<_> =
            [("a", 3), ("b", 0), ("c", 4013), ("d", 3), ("e", 40)].map(one).into();
        let taken: Vec<String> =
            std::iter::from_fn(|| most_dropped(&mut list)).map(|p| p.key.clone()).collect();
        assert_eq!(taken, ["c", "e", "a", "d", "b"]);
    }

    #[test]
    fn the_head_blend_shape_map_is_made_at_creation() {
        let shader = |hash: &str| {
            Arc::new(Shader {
                stage: "compute",
                hash: hash.to_owned(),
                container: Vec::new(),
                #[cfg(windows)]
                ambient: None,
                #[cfg(windows)]
                mirror: None,
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                masked: false,
                #[cfg(windows)]
                masked_twin: OnceLock::new(),
            })
        };
        let head = Pending::new(vec![shader(HEAD_BLEND_SHAPE_MAP)], None);
        assert!(head.scene_input && head.screen, "made at creation, with the screen passes' budget");
        let other = Pending::new(vec![shader("0123456789abcdef")], None);
        assert!(!other.scene_input && !other.screen);
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        let r = ready(&p);
        if compute_waits() {
            assert!(p.made.get().is_some());
            return;
        }
        assert!(r.is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn kept_workers_are_not_for_early_compute_ones() {
        let compute = || Arc::new(Pending::new(Vec::new(), None));
        let (early_a, early_b, long_c, asked) = (compute(), compute(), compute(), compute());
        let mut queue = Queue::new();
        queue.early_compute_cap = 1;
        queue.push_as(&early_a, EARLY, false);
        queue.push_as(&early_b, EARLY, false);
        queue.push_as(&long_c, EARLY, true);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &early_a));
        assert!(queue.pop(false, 1).is_none(), "the kept worker is not for early or slow ones");
        queue.push_as(&asked, REQUESTED, false);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert_eq!(queue.early_compute_now, 1, "an asked-for one is not counted");
        queue.early_compute_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &early_b));
    }

    #[test]
    fn a_quicker_compute_one_goes_first() {
        let one = |key: &str| {
            let mut p = Pending::new(Vec::new(), None);
            p.key = key.to_owned();
            Arc::new(p)
        };
        let ms = |key: &str| match key {
            "long" => 20_000,
            "slow" => 3_000,
            _ => 0,
        };
        let (long, slow, quick, also_quick) = (one("long"), one("slow"), one("quick"), one("also quick"));
        let mut list: VecDeque<_> = [slow.clone(), quick.clone(), also_quick.clone()].into();
        assert!(Arc::ptr_eq(&quicker(&mut list, long.clone(), ms), &quick));
        assert!(Arc::ptr_eq(&list[0], &long), "the long one is next in line again");
        assert!(Arc::ptr_eq(&quicker(&mut list, quick.clone(), ms), &quick), "none is quicker");
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn compute_ahead_takes_the_quickest_and_never_a_long_one() {
        let one = |key: &str, long: bool| {
            let mut p = Pending::new(Vec::new(), None);
            p.key = key.to_owned();
            p.long = long;
            Arc::new(p)
        };
        let ms = |key: &str| if key == "slow" { 3_000 } else { 0 };
        let (slow, resolve, quick, also_quick) =
            (one("slow", false), one("resolve", true), one("quick", false), one("also quick", false));
        let mut list: VecDeque<_> = [slow.clone(), resolve.clone(), quick.clone(), also_quick.clone()].into();
        assert!(Arc::ptr_eq(&compute_ahead(&mut list, ms).unwrap(), &quick));
        assert!(Arc::ptr_eq(&compute_ahead(&mut list, ms).unwrap(), &also_quick));
        assert!(Arc::ptr_eq(&compute_ahead(&mut list, ms).unwrap(), &slow));
        assert!(compute_ahead(&mut list, ms).is_none(), "the long one waits its turn");
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn asked_workers_leave_the_slow_list() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (slow, early, asked, screen) = (of(false), of(false), of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&slow, EARLY, true), Some(true));
        assert_eq!(queue.push_as(&early, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&asked, REQUESTED, false), Some(true));
        assert_eq!(queue.push_as(&screen, REQUESTED, false), Some(true));
        assert!(Arc::ptr_eq(&queue.pop_in(false, true, 1).unwrap(), &screen));
        assert!(Arc::ptr_eq(&queue.pop_in(false, true, 1).unwrap(), &asked));
        assert!(queue.pop_in(false, true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &early));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &slow));
    }

    #[test]
    fn promoted_work_releases_its_early_references_while_requests_continue() {
        let mut queue = Queue::new();
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (regular, slow) = (new(), new());
        queue.push_as(&regular, EARLY, false);
        queue.push_as(&slow, EARLY, true);
        let mut completed = Vec::new();
        for i in 0..128 {
            let p = new();
            completed.push(Arc::downgrade(&p));
            assert_eq!(queue.push_as(&p, EARLY, i % 2 == 0), Some(true));
            assert_eq!(queue.push_as(&p, REQUESTED, false), Some(false));
            assert!(Arc::ptr_eq(&p, &queue.pop(false, 1).unwrap()));
        }
        let held = completed.iter().filter(|p| p.strong_count() != 0).count();
        assert!(held <= 2, "{held} completed jobs still held by early queues");
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &regular));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &slow));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn slow_pipelines_get_the_quiet_limit_while_nothing_else_is_queued() {
        let mut queue = Queue::new();
        assert_eq!(queue.slow_cap(), quiet_slow_limit());
        let long = Arc::new(Pending::new(Vec::new(), None));
        assert_eq!(queue.push_as(&long, EARLY, true), Some(true));
        assert_eq!(queue.slow_cap(), quiet_slow_limit());
        let quick = Arc::new(Pending::new(Vec::new(), None));
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        assert_eq!(queue.slow_cap(), slow_limit());
        queue.others_at = Instant::now().checked_sub(QUIET);
        assert_eq!(queue.slow_cap(), quiet_slow_limit());
    }

    #[test]
    fn the_quiet_slow_limit_follows_its_switch() {
        assert_eq!(quiet_limit(None, 24, 6), 6);
        assert_eq!(quiet_limit(Some("0"), 24, 6), 6);
        assert_eq!(quiet_limit(Some("3/4"), 24, 6), 18);
        assert_eq!(quiet_limit(Some("3/4"), 4, 2), 3);
        assert_eq!(quiet_limit(Some("all"), 24, 6), 24);
        assert_eq!(quiet_limit(Some("all"), 1, 1), 1);
    }

    #[test]
    fn the_longest_unclaimed_is_taken_first() {
        let one = |key: &str| {
            let mut p = Pending::new(Vec::new(), None);
            p.key = key.to_owned();
            p.queue_state.store(EARLY, Ordering::Relaxed);
            Arc::new(p)
        };
        let ms = |key: &str| match key {
            "a" => 5_000,
            "b" | "c" | "d" => 130_000,
            _ => 0,
        };
        let mut list: VecDeque<_> = ["a", "b", "c", "d", "e"].map(one).into();
        list[1].queue_state.store(MAKING, Ordering::Relaxed);
        let taken: Vec<String> = std::iter::from_fn(|| longest(&mut list, ms)).map(|p| p.key.clone()).collect();
        assert_eq!(taken, ["c", "d", "a", "e"]);
    }

    #[test]
    fn the_shortest_unclaimed_is_taken_first() {
        let one = |key: &str| {
            let mut p = Pending::new(Vec::new(), None);
            p.key = key.to_owned();
            p.queue_state.store(EARLY, Ordering::Relaxed);
            Arc::new(p)
        };
        let ms = |key: &str| match key {
            "a" => 5_000,
            "b" | "c" => 1_200,
            "d" => 130_000,
            _ => 0,
        };
        let mut list: VecDeque<_> = ["a", "b", "c", "d", "e"].map(one).into();
        list[1].queue_state.store(MAKING, Ordering::Relaxed);
        let taken: Vec<String> = std::iter::from_fn(|| shortest(&mut list, ms)).map(|p| p.key.clone()).collect();
        assert_eq!(taken, ["e", "c", "a", "d"]);
    }

    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }

    #[test]
    fn dead_rt_container_matcher_skips_only_rt_passes_and_never_non_rt_skinning() {
        assert_eq!(
            dead_rt_kind(b"..\0CSComputeSkinningRigidVelocity_1c34db0a_Wrapped\0.."),
            Some(DeadRtKind::Skin)
        );
        assert_eq!(
            dead_rt_kind(b"..\0CSComputeSkinningTreeAnimVelocity_a1b2c3d4_Wrapped\0.."),
            Some(DeadRtKind::Skin)
        );
        assert_eq!(
            dead_rt_kind(b"..\0CSComputeSkinningPedSecMotionVelocity_deadbeef_Wrapped\0.."),
            Some(DeadRtKind::Skin)
        );
        assert_eq!(
            dead_rt_kind(b"..\0CSGenerateHairVB_c88a8f19_Wrapped\0.."),
            Some(DeadRtKind::Hair)
        );

        assert_eq!(
            dead_rt_kind(b"..\0CS_PedStandardSkinning_3_00aa11bb_Wrapped\0.."),
            None
        );
        assert_eq!(
            dead_rt_kind(b"..\0CS_PosOnlyLodSkinning_01234567_Wrapped\0.."),
            None
        );
        assert_eq!(dead_rt_kind(b"..\0computeclothSkinning\0.."), None);
        assert_eq!(dead_rt_kind(b"..\0PS_PedSkin_0001\0.."), None);

        assert_eq!(
            dead_rt_kind(b"..\0CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed\0.."),
            Some(DeadRtKind::ProbeTraceBvh)
        );
        assert_eq!(
            dead_rt_kind(b"..\0CS_ScreenProbes_TraceRays_Voxels\0.."),
            None
        );
        assert_eq!(
            dead_rt_kind(b"..\0CS_ScreenProbes_TraceRays_Fallback\0.."),
            None
        );
        assert_eq!(
            dead_rt_kind(b"..\0CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped\0.."),
            None
        );
        assert_eq!(
            dead_rt_kind(b"..\0CS_RaytraceVBuffer_ShaderBinning_WithFar\0.."),
            Some(DeadRtKind::RaytraceVBuffer)
        );
        assert_eq!(
            dead_rt_kind(b"..\0CS_RaytraceVBuffer_Voxels_RayBinning\0.."),
            None
        );
        assert_eq!(
            dead_rt_kind(b"..\0CS_RaytraceVBuffer_Fallback\0.."),
            None
        );

        assert_eq!(
            dead_rt_kind(b"..\0CS_Primary_GatherCopy_00112233_Wrapped\0.."),
            Some(DeadRtKind::PrimaryGatherCopy)
        );
    }

    #[test]
    fn dead_rt_policy_is_opt_in_independent_and_blocked_when_builder_is_on() {
        use std::ffi::OsStr;
        let s = OsStr::new;

        assert_eq!(
            DeadRtPolicy::from_env(None, None, None),
            DeadRtPolicy {
                skip_dead: false,
                skip_gather_copy: false,
            }
        );
        assert_eq!(
            DeadRtPolicy::from_env(Some(s("0")), Some(s("0")), Some(s("0"))),
            DeadRtPolicy {
                skip_dead: false,
                skip_gather_copy: false,
            }
        );
        assert_eq!(
            DeadRtPolicy::from_env(None, Some(s("1")), None),
            DeadRtPolicy {
                skip_dead: true,
                skip_gather_copy: false,
            }
        );
        assert_eq!(
            DeadRtPolicy::from_env(None, None, Some(s("1"))),
            DeadRtPolicy {
                skip_dead: false,
                skip_gather_copy: true,
            }
        );
        assert_eq!(
            DeadRtPolicy::from_env(Some(s("0")), Some(s("1")), Some(s("1"))),
            DeadRtPolicy {
                skip_dead: true,
                skip_gather_copy: true,
            }
        );
        assert_eq!(
            DeadRtPolicy::from_env(Some(s("1")), Some(s("1")), Some(s("1"))),
            DeadRtPolicy {
                skip_dead: false,
                skip_gather_copy: false,
            }
        );
    }

    #[test]
    fn dead_rt_policy_gates_pending_pipelines_by_stage_and_opt_in() {
        let shader = |stage: &'static str, name: &[u8]| {
            Arc::new(Shader {
                stage,
                hash: "1122334455667788".to_owned(),
                container: name.to_vec(),
                ambient: None,
                mirror: None,
                translated: OnceLock::from(None),
                masked: false,
                masked_twin: OnceLock::new(),
            })
        };
        let skip_dead_only = DeadRtPolicy {
            skip_dead: true,
            skip_gather_copy: false,
        };
        let gather_only = DeadRtPolicy {
            skip_dead: false,
            skip_gather_copy: true,
        };
        let default_off = DeadRtPolicy {
            skip_dead: false,
            skip_gather_copy: false,
        };

        let rt_skin = Pending::new_with(
            vec![shader("compute", b"CSComputeSkinningRigidVelocity_1")],
            None,
            skip_dead_only,
        );
        assert!(rt_skin.left_out.is_some());

        let non_compute = Pending::new_with(
            vec![shader("vertex", b"CSComputeSkinningRigidVelocity_1")],
            None,
            skip_dead_only,
        );
        assert_eq!(non_compute.left_out, None);

        let ped_skin = Pending::new_with(
            vec![shader("compute", b"CS_PedStandardSkinning_3")],
            None,
            skip_dead_only,
        );
        assert_eq!(ped_skin.left_out, None);

        let gather_without_opt_in = Pending::new_with(
            vec![shader("compute", b"CS_Primary_GatherCopy_1")],
            None,
            skip_dead_only,
        );
        assert_eq!(gather_without_opt_in.left_out, None);

        let gather_independent = Pending::new_with(
            vec![shader("compute", b"CS_Primary_GatherCopy_1")],
            None,
            gather_only,
        );
        assert!(gather_independent.left_out.is_some());

        let rt_skin_under_gather_only = Pending::new_with(
            vec![shader("compute", b"CSComputeSkinningRigidVelocity_1")],
            None,
            gather_only,
        );
        assert_eq!(rt_skin_under_gather_only.left_out, None);

        let rt_skin_default = Pending::new_with(
            vec![shader("compute", b"CSComputeSkinningRigidVelocity_1")],
            None,
            default_off,
        );
        assert_eq!(rt_skin_default.left_out, None);
    }

    #[test]
    fn wait_once_is_off_unless_asked() {
        assert_eq!(wait_once_from(None), None);
        assert_eq!(wait_once_from(Some("0")), None);
        assert_eq!(wait_once_from(Some("x")), None);
        assert_eq!(
            wait_once_from(Some("100")),
            Some(Duration::from_millis(100))
        );
    }

    #[test]
    fn the_once_cap_is_spent_once() {
        let cap = Some(Duration::from_millis(100));
        assert_eq!(wait_once_left(None, 1000), None);
        assert_eq!(wait_once_left(cap, 0), Some(Duration::from_millis(100)));
        assert_eq!(wait_once_left(cap, 40), Some(Duration::from_millis(60)));
        assert_eq!(wait_once_left(cap, 100), Some(Duration::ZERO));
        assert_eq!(
            wait_once_left(cap, 150),
            Some(Duration::ZERO),
            "a wait that ran long does not go negative"
        );
    }

    #[test]
    fn a_pipelines_waits_accumulate_toward_the_cap() {
        let p = Pending::new(Vec::new(), None);
        let cap = wait_once_from(Some("100"));
        let left = || wait_once_left(cap, p.waited_ms.load(Ordering::Relaxed));
        assert_eq!(left(), Some(Duration::from_millis(100)));
        p.waited_ms.fetch_add(40, Ordering::Relaxed);
        assert_eq!(left(), Some(Duration::from_millis(60)));
        p.waited_ms.fetch_add(60, Ordering::Relaxed);
        assert_eq!(left(), Some(Duration::ZERO));
    }

    fn of_shaders(hashes: &[&str], screen: bool, cull: i32) -> Pending {
        let shader = |stage: &'static str, hash: &str| {
            Arc::new(Shader {
                stage,
                hash: hash.to_owned(),
                container: Vec::new(),
                ambient: None,
                mirror: None,
                translated: OnceLock::from(None),
                masked: false,
                masked_twin: OnceLock::new(),
            })
        };
        if hashes.len() == 1 {
            return Pending::new(vec![shader("compute", hashes[0])], None);
        }
        let mut g = GraphicsState::default();
        g.rasterizer.CullMode = windows::Win32::Graphics::Direct3D12::D3D12_CULL_MODE(cull);
        if screen {
            g.targets.NumRenderTargets = 1;
            g.topology = windows::Win32::Graphics::Direct3D12::D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
            g.depth.DepthEnable = false.into();
        }
        Pending::new(vec![shader("vertex", hashes[0]), shader("pixel", hashes[1])], Some(Box::new(g)))
    }

    #[test]
    fn the_draw_once_wait_is_on_by_default() {
        assert_eq!(draw_once_from(None), Some(Duration::from_millis(100)));
        assert_eq!(draw_once_from(Some("x")), Some(Duration::from_millis(100)));
        assert_eq!(draw_once_from(Some(" 40 ")), Some(Duration::from_millis(40)));
        assert_eq!(draw_once_from(Some("0")), None, "0: within the frame's budget alone, as before");
    }

    #[test]
    fn only_draws_with_a_fallback_have_the_draw_cap() {
        let draw = of_shaders(&["aaaaaaaaaaaaaaa1", "aaaaaaaaaaaaaaa2"], false, 3);
        let screen = of_shaders(&["aaaaaaaaaaaaaaa1", "aaaaaaaaaaaaaaa3"], true, 3);
        let dispatch = of_shaders(&["aaaaaaaaaaaaaaa4"], false, 3);
        assert!(has_fallback_with(&draw, false));
        assert!(!has_fallback_with(&draw, true), "LEILA_PIPELINE_WAIT_ALL: every draw waits");
        assert!(screen.screen && !has_fallback_with(&screen, false));
        assert!(!has_fallback_with(&dispatch, false));
        let mut character = of_shaders(&["aaaaaaaaaaaaaaa1", "aaaaaaaaaaaaaaa5"], false, 3);
        character.character = true;
        assert!(!has_fallback_with(&character, false));

        let ms = |ms| Some(Duration::from_millis(ms));
        assert_eq!(once_cap_for(None, ms(100), true), ms(100));
        assert_eq!(once_cap_for(None, ms(100), false), None, "others as before");
        assert_eq!(once_cap_for(ms(50), ms(100), true), ms(50), "#3819's switch, if shorter");
        assert_eq!(once_cap_for(ms(300), ms(100), true), ms(100));
        assert_eq!(once_cap_for(ms(300), ms(100), false), ms(300), "#3819's switch for every pipeline");
        assert_eq!(once_cap_for(None, None, true), None);
    }

    #[test]
    fn a_capped_draw_waits_once_then_drops() {
        let cap = Duration::from_millis(100);
        let p = of_shaders(&["bbbbbbbbbbbbbbb1", "bbbbbbbbbbbbbbb2"], false, 3);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let frame = u64::MAX - 101;
        let budget = if p.waits_as_screen() { screen_budget() } else { wait_budget() };
        let began = Instant::now();
        wait_capped(&p, frame, Some(cap));
        let first = began.elapsed();
        assert!(first >= cap.min(budget), "waited its cap ({first:?})");
        assert!(first < cap + Duration::from_millis(400), "not the frame's whole budget ({first:?})");
        let began = Instant::now();
        wait_capped(&p, frame + 1, Some(cap));
        assert!(began.elapsed() < Duration::from_millis(50), "the next frame does not wait again");
        assert!(p.waited_ms.load(Ordering::Relaxed) >= cap.as_millis() as u64);
        let_down(&p);
    }

    #[test]
    fn a_pipeline_a_frame_waits_on_goes_first() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (a, b, c, early) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&a, &b, &c] {
            assert_eq!(queue.push_as(p, REQUESTED, false), Some(true));
        }
        assert_eq!(queue.push_as(&early, EARLY, false), Some(true));
        assert!(!queue.expedite(&early), "not asked for by a draw");
        assert!(queue.expedite(&c));
        assert!(!queue.expedite(&c), "once");
        assert_eq!(queue.requested.len(), 2, "moved, not copied");
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &c));
        assert!(!queue.expedite(&c), "taken by a worker");
        assert!(queue.expedite(&b));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &b));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &a));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &early));
        a.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        assert_eq!(queue.push_as(&a, REQUESTED, false), Some(true));
        assert!(queue.expedite(&a));
        assert!(Arc::ptr_eq(&queue.pop_in(false, true, 1).unwrap(), &a));
        let screen = || {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = true;
            Arc::new(p)
        };
        if !screens_first() {
            return;
        }
        let (s1, s2, s3) = (screen(), screen(), screen());
        for p in [&s1, &s2, &s3] {
            assert_eq!(queue.push_as(p, REQUESTED, false), Some(true));
        }
        assert!(queue.expedite(&s3));
        assert!(!queue.expedite(&s3), "once");
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &s3));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &s1));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &s2));
    }

    #[test]
    fn workers_stay_raised_for_dropped_draws_a_few_at_a_time() {
        if !boosting() {
            return;
        }
        let kept = AtomicUsize::new(0);
        let draw = |n: &str| {
            let p = of_shaders(&["ccccccccccccccc1", n], false, 3);
            p.queue_state.store(MAKING, Ordering::Relaxed);
            p
        };
        let (one, two) = (draw("ccccccccccccccc2"), draw("ccccccccccccccc3"));
        let fallback = |p: &Pending| has_fallback_with(p, false);
        assert!(keep_up_with(&one, fallback(&one), &kept, 1));
        assert!(keep_up_with(&one, fallback(&one), &kept, 1), "held already");
        assert_eq!(kept.load(Ordering::SeqCst), 1);
        assert!(!keep_up_with(&two, fallback(&two), &kept, 1), "the places are taken");
        let_down_with(&one, &kept);
        let_down_with(&one, &kept);
        assert_eq!(kept.load(Ordering::SeqCst), 0, "given back once");
        assert!(keep_up_with(&two, fallback(&two), &kept, 1));
        let_down_with(&two, &kept);
        assert!(!keep_up_with(&one, fallback(&one), &kept, 0), "LEILA_PIPELINE_BOOST_KEEP=0");
        assert!(!keep_up_with(&one, has_fallback_with(&one, true), &kept, 1), "every draw waits: its waiter keeps the boost");
        let made = draw("ccccccccccccccc4");
        let _ = made.made.set(None);
        assert!(!keep_up_with(&made, fallback(&made), &kept, 1), "made");
        let unqueued = draw("ccccccccccccccc5");
        unqueued.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        assert!(!keep_up_with(&unqueued, fallback(&unqueued), &kept, 1), "put off: nobody makes it now");
        let screen = of_shaders(&["ccccccccccccccc1", "ccccccccccccccc6"], true, 3);
        screen.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!keep_up_with(&screen, fallback(&screen), &kept, 1));
        let dispatch = of_shaders(&["ccccccccccccccc7"], false, 3);
        dispatch.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!keep_up_with(&dispatch, fallback(&dispatch), &kept, 1));
        assert_eq!(kept.load(Ordering::SeqCst), 0);
        assert_eq!(keep_up_most_from(None), 2);
        assert_eq!(keep_up_most_from(Some("0")), 0);
        assert_eq!(keep_up_most_from(Some("99")), 16);
    }

    #[test]
    fn a_dispatch_waiting_on_a_worker_raises_it() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetCurrentThreadId, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_LOWEST,
            THREAD_PRIORITY_NORMAL,
        };
        if !boosting() || !compute_waits() {
            return;
        }
        let mut p = of_shaders(&["ddddddddddddddd1"], false, 3);
        p.key = "a-dispatch-waiting-on-a-worker-raises-it".to_owned();
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);
        let (to_test, from_worker) = std::sync::mpsc::channel::<i32>();
        let (to_worker, from_test) = std::sync::mpsc::channel::<bool>();
        let worker = {
            let p = p.clone();
            std::thread::spawn(move || {
                unsafe {
                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
                    p.maker.store(u64::from(GetCurrentThreadId()), Ordering::SeqCst);
                }
                p.make_with(|_| {
                    to_test.send(0).unwrap();
                    while from_test.recv().unwrap() {
                        to_test.send(unsafe { GetThreadPriority(GetCurrentThread()) }).unwrap();
                    }
                    None
                });
                p.maker.store(0, Ordering::SeqCst);
            })
        };
        from_worker.recv().unwrap();
        let ask = || {
            to_worker.send(true).unwrap();
            from_worker.recv().unwrap()
        };
        assert_eq!(ask(), THREAD_PRIORITY_LOWEST);
        let dispatch = {
            let p = p.clone();
            std::thread::spawn(move || ready(&p).is_none())
        };
        let began = Instant::now();
        while ask() != THREAD_PRIORITY_NORMAL {
            assert!(began.elapsed() < Duration::from_secs(5), "the worker was not raised");
            std::thread::yield_now();
        }
        assert!(p.made.get().is_none(), "the dispatch waits for the build");
        to_worker.send(false).unwrap();
        assert!(dispatch.join().unwrap(), "no host pipeline for no container");
        worker.join().unwrap();
        assert!(matches!(p.made.get(), Some(None)), "made by the worker, not dropped");
        assert_eq!(p.waiters.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn siblings_are_the_same_shaders_in_another_state() {
        let shaders = ["eeeeeeeeeeeeeee1", "eeeeeeeeeeeeeee2"];
        let first = Arc::new(of_shaders(&shaders, false, 3));
        let twin = Arc::new(of_shaders(&shaders, false, 3));
        let (front, none) = (Arc::new(of_shaders(&shaders, false, 2)), Arc::new(of_shaders(&shaders, false, 1)));
        let other = Arc::new(of_shaders(&["eeeeeeeeeeeeeee1", "eeeeeeeeeeeeeee3"], false, 2));
        assert_eq!(first.family, front.family, "the same shaders");
        assert_ne!(first.key, front.key, "another state");
        assert_ne!(first.family, other.family);
        let queued = Arc::new(of_shaders(&shaders, true, 3));
        queued.queue_state.store(EARLY, Ordering::Relaxed);
        let mut left_out = of_shaders(&shaders, false, 0);
        left_out.left_out = Some("a test");
        let left_out = Arc::new(left_out);
        let gone = Arc::downgrade(&Arc::new(of_shaders(&shaders, true, 1)));
        let family: Vec<_> = [&first, &twin, &queued, &left_out, &front, &none].iter().map(|p| Arc::downgrade(p)).chain([gone]).collect();
        let taken = siblings_of(&first, &family, 8);
        assert_eq!(taken.len(), 2);
        assert!(Arc::ptr_eq(&taken[0], &front) && Arc::ptr_eq(&taken[1], &none));
        assert_eq!(siblings_of(&first, &family, 1).len(), 1);
        assert_eq!(siblings_most_from(None), 8);
        assert_eq!(siblings_most_from(Some("0")), 0);
        assert_eq!(siblings_most_from(Some("1000")), 64);
    }

    #[test]
    fn siblings_wait_behind_the_rest_and_are_taken_once() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (sibling, asked, early, later) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        assert!(queue.push_sibling(&sibling));
        assert!(!queue.push_sibling(&sibling), "queued already");
        assert!(sibling.sibling.load(Ordering::Relaxed));
        assert_eq!(queue.push_as(&early, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&asked, REQUESTED, false), Some(true));
        assert!(!queue.push_sibling(&asked));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &early));
        assert!(queue.pop_in(false, true, 1).is_none(), "not for a worker of what draws wait on");
        queue.siblings_now = sibling_limit();
        assert!(queue.pop(false, 1).is_none(), "the siblings' workers are busy");
        queue.siblings_now = 0;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &sibling));
        assert!(sibling.was_sibling.load(Ordering::Relaxed));
        assert_eq!(queue.siblings_now, 1);
        assert!(queue.push_sibling(&later));
        assert_eq!(queue.push_as(&later, REQUESTED, false), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &later));
        assert!(!later.was_sibling.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none(), "its sibling entry is not taken again");
    }

    #[test]
    fn a_new_first_use_queues_its_siblings() {
        if siblings_most() == 0 {
            return;
        }
        let shaders = ["fffffffffffffff1", "fffffffffffffff2"];
        let used = adopt(of_shaders(&shaders, false, 3));
        let sibling = adopt(of_shaders(&shaders, false, 2));
        let other = adopt(of_shaders(&["fffffffffffffff1", "fffffffffffffff3"], false, 2));
        assert!(super::super::library::note_used("a-new-first-use-queues-its-siblings"), "new to the book");
        assert!(!super::super::library::note_used("a-new-first-use-queues-its-siblings"), "known");
        used.queue_state.store(MAKING, Ordering::Relaxed);
        first_use(&used);
        assert_ne!(sibling.queue_state.load(Ordering::Relaxed), NOT_QUEUED, "queued ahead");
        assert!(sibling.sibling.load(Ordering::Relaxed));
        assert_eq!(other.queue_state.load(Ordering::Relaxed), NOT_QUEUED, "another family");
    }
}
