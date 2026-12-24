use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::object::This;

#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    resources: [ffx::Resource; RESOURCE_COUNT],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<ffx::Resource>() == 0x30);
    assert!(std::mem::size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const RESOURCE_COUNT: usize = 7;
const OUTPUT: usize = 6;
const REQUIRED: [usize; 4] = [0, 1, 2, OUTPUT];

fn missing_slots<T>(host: &[Option<T>; RESOURCE_COUNT], slots: &mut [usize; REQUIRED.len()]) -> usize {
    let mut count = 0;
    for i in REQUIRED {
        if host[i].is_none() {
            slots[count] = i;
            count += 1;
        }
    }
    count
}

const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;

const AUTO_EXPOSURE: u32 = 1 << 5;

static WITHOUT_AUTO_EXPOSURE: OnceLock<bool> = OnceLock::new();
static PRE_EXPOSURE: OnceLock<Option<f32>> = OnceLock::new();

fn parse_without_auto_exposure(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn without_auto_exposure() -> bool {
    *WITHOUT_AUTO_EXPOSURE.get_or_init(|| {
        parse_without_auto_exposure(std::env::var("LEILA_FSR_AUTO_EXPOSURE").ok().as_deref())
    })
}

fn parse_pre_exposure(value: Option<&str>) -> Option<f32> {
    value?
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn pre_exposure_override() -> Option<f32> {
    *PRE_EXPOSURE
        .get_or_init(|| parse_pre_exposure(std::env::var("LEILA_FSR_PRE_EXPOSURE").ok().as_deref()))
}

static PREPARED: [OnceLock<Result<String, String>>; 2] = [const { OnceLock::new() }; 2];

pub fn prepare(library: ffx::Library) -> Result<String, String> {
    PREPARED[library as usize]
        .get_or_init(|| {
            let line = ffx::prepare(library)?;
            if ffx::versions(library, ffx::CREATE_UPSCALE).is_empty() {
                return Err(format!("the FidelityFX runtime offers no upscaler on this device ({line})"));
            }
            Ok(line)
        })
        .clone()
}

pub fn ready(library: ffx::Library) -> bool {
    PREPARED[library as usize].get().is_some_and(Result::is_ok)
}

static RUNNING: [Mutex<Option<String>>; 2] = [const { Mutex::new(None) }; 2];

pub fn version(library: ffx::Library) -> Option<String> {
    let running = RUNNING[library as usize].lock().unwrap_or_else(|e| e.into_inner()).clone();
    running.or_else(|| {
        if ready(library) { ffx::versions(library, ffx::CREATE_UPSCALE).into_iter().next().map(|v| v.1) } else { None }
    })
}

struct Runtime {
    library: ffx::Library,
    context: Mutex<ffx::Context>,
}

unsafe impl Send for Runtime {}
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else { return };
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        let result = unsafe { (api.destroy)(context, std::ptr::null()) };
        if result != ffx::OK {
            tracing::warn!(result, upscaler = self.library.name(), "upscaler: a FidelityFX context could not be destroyed");
        }
        DESTROYED.fetch_add(1, Relaxed);
    }
}

pub(crate) struct Context {
    runtime: Option<Arc<Runtime>>,
}

static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    let mut len = 0;
    while unsafe { text.add(len).read() } != 0 {
        len += 1;
    }
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    let kind = if kind == 0 { "error" } else { "warning" };
    tracing::warn!(kind, "upscaler: the FidelityFX runtime says: {}", text.trim_end());
}

fn title_version(desc: *const u8) -> Option<u32> {
    let mut next = unsafe { desc.cast::<Header>().read_unaligned() }.next;
    for _ in 0..8 {
        if next.is_null() {
            return None;
        }
        let header = unsafe { next.read_unaligned() };
        if header.kind == ffx::CREATE_UPSCALE_VERSION {
            return Some(unsafe { next.cast::<UpscaleVersion>().read_unaligned() }.version);
        }
        next = header.next;
    }
    None
}

pub(crate) fn create(library: ffx::Library, desc: *const u8) -> (Context, u32) {
    let _zone = leila_tracy::zone!("upscaler: FidelityFX context");
    let name = library.name();
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "{name}: the title's upscaler context was not made: {why}; its dispatches record nothing and the output \
             keeps what it had"
        );
        (Context { runtime: None }, if result == ffx::OK { ffx::ERROR } else { result })
    };
    let Some(api) = ffx::api(library) else { return refused("no FidelityFX runtime", ffx::ERROR) };
    let Some(mut backend) = ffx::backend() else { return refused("no host device", ffx::ERROR) };
    let version = title_version(desc);
    let mut version_desc = UpscaleVersion { header: Header::new(ffx::CREATE_UPSCALE_VERSION), version: version.unwrap_or(0) };
    let offered =
        if library == ffx::Library::Amd { ffx::versions(library, ffx::CREATE_UPSCALE) } else { Vec::new() };
    let env_version = (library == ffx::Library::Amd).then(|| std::env::var("LEILA_FSR_VERSION").ok()).flatten();
    let requested = env_version.as_deref().map(str::trim).unwrap_or("");
    let pinned = if requested.is_empty() {
        None
    } else {
        match resolve_version_override(library, Some(requested), &offered) {
            VersionOverride::Matched { id, selected } => {
                tracing::info!(
                    requested,
                    selected,
                    id = format_args!("{id:#x}"),
                    "FSR: overriding upscaler version (LEILA_FSR_VERSION)"
                );
                Some((id, selected))
            }
            VersionOverride::Unmatched { requested } => {
                static SAID: std::sync::Once = std::sync::Once::new();
                let names: Vec<&str> = offered.iter().map(|(_, name)| name.as_str()).collect();
                SAID.call_once(|| {
                    tracing::warn!(
                        requested,
                        ?names,
                        "FSR: LEILA_FSR_VERSION names no version the runtime offers; its own pick is made (said once)"
                    );
                });
                None
            }
            VersionOverride::None => None,
        }
    };
    let mut create = CreateUpscale {
        header: Header { kind: ffx::CREATE_UPSCALE, next: &mut backend.header },
        flags: if library == ffx::Library::Amd && without_auto_exposure() {
            title.flags & !AUTO_EXPOSURE
        } else {
            title.flags
        },
        max_render: title.max_render,
        max_upscale: title.max_upscale,
        message: Some(message as Message),
    };
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the upscaler's FidelityFX context is made");
    let (mut context, result) = {
        let mut try_create = |override_id: Option<u64>| -> Result<ffx::Context, u32> {
            let mut ov = override_id
                .map(|id| ffx::OverrideVersion { header: Header::new(ffx::OVERRIDE_VERSION), version: id });
            backend.header.next = std::ptr::null_mut();
            version_desc.header.next = std::ptr::null_mut();
            let ov_ptr = match ov.as_mut() {
                Some(o) => {
                    o.header.next = std::ptr::null_mut();
                    &mut o.header as *mut Header
                }
                None => std::ptr::null_mut(),
            };
            if version.is_some() {
                version_desc.header.next = ov_ptr;
                backend.header.next = &mut version_desc.header;
            } else {
                backend.header.next = ov_ptr;
            }
            let mut context: ffx::Context = std::ptr::null_mut();
            let result = unsafe { (api.create)(&mut context, &mut create.header, std::ptr::null()) };
            backend.header.next = std::ptr::null_mut();
            version_desc.header.next = std::ptr::null_mut();
            if result == ffx::OK && !context.is_null() {
                Ok(context)
            } else {
                Err(if result == ffx::OK { ffx::ERROR } else { result })
            }
        };
        match create_upscaler_with_fallback(library, pinned.as_ref(), &offered, requested, &mut try_create) {
            Ok(context) => (context, ffx::OK),
            Err(code) => (std::ptr::null_mut(), code),
        }
    };
    memory("right after the upscaler's FidelityFX context is made");
    if result != ffx::OK || context.is_null() {
        return refused("the runtime refused it", result);
    }
    CREATED.fetch_add(1, Relaxed);
    let running = ffx::provider(library, &mut context);
    tracing::info!(
        flags = format_args!("{:#x}", create.flags),
        title_flags = format_args!("{:#x}", title.flags),
        auto_exposure = create.flags & AUTO_EXPOSURE != 0,
        pre_exposure = if library == ffx::Library::Amd {
            pre_exposure_override()
        } else {
            None
        },
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3FF, v & 0xFFF)),
        runs = running.as_deref().unwrap_or("?"),
        "{name}: the title's upscaler context made"
    );
    *RUNNING[library as usize].lock().unwrap_or_else(|e| e.into_inner()) = running;
    (Context { runtime: Some(Arc::new(Runtime { library, context: Mutex::new(context) })) }, ffx::OK)
}

pub(crate) fn query(ctx: &Context, desc: *mut u8) -> Option<u32> {
    let runtime = ctx.runtime.as_ref()?;
    let api = ffx::api(runtime.library)?;
    let kind = unsafe { desc.cast::<Header>().read_unaligned() }.kind;
    let size = match kind {
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
        ffx::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
        ffx::QUERY_UPSCALE_GPU_MEMORY => 0x18,
        _ => return None,
    };
    let mut copy = [0u64; 5];
    unsafe { std::ptr::copy_nonoverlapping(desc.cast_const(), copy.as_mut_ptr().cast::<u8>(), size) };
    copy[1] = 0;
    let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
    Some(unsafe { (api.query)(&mut *context, copy.as_mut_ptr().cast()) })
}

pub(crate) fn legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (ffx::STATE_UNORDERED_ACCESS, 0x8),
        (ffx::STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),
        (1 << 4, 0x800),
        (1 << 5, 0x400),
        (1 << 6, 0x200),
        (1 << 8, 0x4),
        (1 << 9, 0x10),
        (1 << 0, 0),
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "upscaler (FidelityFX): a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

pub(crate) fn card_name(library: ffx::Library) -> &'static str {
    match library {
        ffx::Library::Amd => "layer: FSR upscaling",
        ffx::Library::Ditto => "layer: DittoSR upscaling",
    }
}

pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This) -> u32 {
    let _zone = leila_tracy::zone!("upscaler: FSR dispatch");
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let Some(runtime) = ctx.runtime.clone() else {
        SKIPPED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    };
    let Some(api) = ffx::api(runtime.library) else { return ffx::ERROR };
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::to_direct(title_list);
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        crate::cardzones::own(list, "layer: upscaler (FSR)");
        let named = title.resources.map(|r| r.resource as This);
        let needs = |i: usize| if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
        let mut transitions = [(0, 0, 0); RESOURCE_COUNT];
        let mut count = 0;
        for (i, &resource) in named.iter().enumerate() {
            if !resource.is_null()
                && crate::resource::host_copy(resource).is_some()
                && title.resources[i].state & needs(i) == 0
            {
                transitions[count] = (i, legacy_state(title.resources[i].state), legacy_state(needs(i)));
                count += 1;
            }
        }
        let moved = &transitions[..count];
        for &(i, from, to) in moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to);
        }
        let host: [Option<_>; RESOURCE_COUNT] = std::array::from_fn(|i| match i {
            OUTPUT => crate::dlss::output_resource(list, named[i]),
            _ => crate::dlss::input_resource(list, named[i]),
        });
        let mut slots = [0; REQUIRED.len()];
        let missing_count = missing_slots(&host, &mut slots);
        let missing = &slots[..missing_count];
        let mut result = None;
        if missing.is_empty() {
            let mut d = title;
            d.header.next = std::ptr::null_mut();
            d.command_list = list.list.as_raw();
            for (i, resource) in d.resources.iter_mut().enumerate() {
                let stated = if moved.iter().any(|m| m.0 == i) { needs(i) } else { title.resources[i].state };
                *resource = match host[i] {
                    Some(h) => ffx::resource(h, stated),
                    None => ffx::Resource::NONE,
                };
            }
            crate::cardzones::own(list, card_name(runtime.library));
            let sharpness = crate::sharpen::strength();
            d.sharpen = u8::from(sharpness > 0.0);
            d.sharpness = sharpness;
            if runtime.library == ffx::Library::Amd {
                if let Some(pre_exposure) = pre_exposure_override() {
                    d.pre_exposure = pre_exposure;
                }
            }
            let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
            result = Some(if crate::ablate::left_out(crate::flip::NO_UPSCALE) {
                ffx::OK
            } else {
                unsafe { (api.dispatch)(&mut *context, &d.header) }
            });
        } else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    "upscaler (FidelityFX): a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                     motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                );
            }
        }
        for &(i, from, to) in moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
        }
        let Some(result) = result else { return };
        state.after_foreign(list);
        list.hold(Box::new(runtime.clone()));
        if result != ffx::OK {
            once_failed("dispatching", result);
            crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        code = ffx::OK;
        if crate::dlssfg::dispatched(
            list,
            title_list,
            &crate::dlssfg::Dispatched {
                depth: named[1],
                vectors: named[2],
                depth_state: title.resources[1].state,
                vectors_state: title.resources[2].state,
                render: title.render,
                upscale: title.upscale,
                vectors_scale: title.vectors_scale,
                jitter: title.jitter,
                reset: title.reset != 0,
                planes: title.planes,
                fov: title.fov,
                depth_inverted: ctx_flags & DEPTH_INVERTED != 0,
                vectors_jittered: ctx_flags & MV_JITTERED != 0,
                vectors_at_output: ctx_flags & DISPLAY_RESOLUTION_MV != 0,
            },
        ) {
            state.after_foreign(list);
        }
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "FidelityFX (FSR, DittoSR) {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
         the start {} contexts made, {} destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum VersionOverride<'a> {
    None,
    Matched { id: u64, selected: &'a str },
    Unmatched { requested: &'a str },
}

fn resolve_version_override<'a>(
    library: ffx::Library,
    raw: Option<&'a str>,
    available: &'a [(u64, String)],
) -> VersionOverride<'a> {
    if library != ffx::Library::Amd {
        return VersionOverride::None;
    }
    let Some(want) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return VersionOverride::None;
    };
    let best = available
        .iter()
        .filter(|(_, name)| {
            name == want || name.strip_prefix(want).is_some_and(|rest| rest.starts_with('.'))
        })
        .max_by(|(id_a, name_a), (id_b, name_b)| {
            crate::fsrfg::parse_version_tuple(name_a)
                .cmp(&crate::fsrfg::parse_version_tuple(name_b))
                .then_with(|| id_a.cmp(id_b))
        });
    match best {
        Some((id, name)) => VersionOverride::Matched { id: *id, selected: name.as_str() },
        None => VersionOverride::Unmatched { requested: want },
    }
}

fn create_upscaler_with_fallback<T, F>(
    library: ffx::Library,
    pinned: Option<&(u64, &str)>,
    offered: &[(u64, String)],
    requested: &str,
    mut try_create: F,
) -> Result<T, u32>
where
    F: FnMut(Option<u64>) -> Result<T, u32>,
{
    if library != ffx::Library::Amd {
        return try_create(None);
    }
    let mut last = ffx::ERROR;
    if let Some((id, name)) = pinned {
        match try_create(Some(*id)) {
            Ok(context) => return Ok(context),
            Err(code) => {
                last = code;
                tracing::warn!(
                    result = code,
                    requested,
                    provider = %name,
                    "FSR: pinned upscaler version (LEILA_FSR_VERSION) was refused; retrying with the runtime's default"
                );
            }
        }
    }
    match try_create(None) {
        Ok(context) => return Ok(context),
        Err(code) => last = code,
    }
    let fallbacks = crate::fsrfg::older_offered_providers(offered);
    if fallbacks.is_empty() {
        return Err(last);
    }
    tracing::warn!(
        result = last,
        "FSR: default upscaler provider failed context creation; trying older offered providers"
    );
    for (id, name) in fallbacks {
        match try_create(Some(id)) {
            Ok(context) => {
                tracing::info!(provider = %name, id, "FSR: fallback upscaler provider succeeded");
                return Ok(context);
            }
            Err(code) => {
                last = code;
                tracing::warn!(result = code, provider = %name, id, "FSR: fallback upscaler provider failed");
            }
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::{
        ffx, missing_slots, parse_pre_exposure, parse_without_auto_exposure, resolve_version_override,
        create_upscaler_with_fallback, REQUIRED, RESOURCE_COUNT, VersionOverride,
    };

    #[test]
    fn missing_slots_report_only_absent_required_resources_in_dispatch_order() {
        let mut slots = [0; REQUIRED.len()];
        for mask in 0u8..128 {
            let host: [_; RESOURCE_COUNT] = std::array::from_fn(|i| (mask & (1 << i) != 0).then_some(()));
            let expected: Vec<_> = [0, 1, 2, 6].into_iter().filter(|&i| host[i].is_none()).collect();
            let count = missing_slots(&host, &mut slots);
            assert_eq!(&slots[..count], expected.as_slice(), "presence mask {mask:#09b}");
        }
    }

    #[test]
    fn fsr_version_override_picks_highest_matching_amd_provider_and_gates_non_amd() {
        let versions = vec![
            (0x401u64, "4.0.1".to_owned()),
            (0x412, "4.1.2".to_owned()),
            (0x316, "3.1.6".to_owned()),
            (0x234, "2.3.4".to_owned()),
        ];
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some("4"), &versions),
            VersionOverride::Matched { id: 0x412, selected: "4.1.2" }
        );
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some(" 4 "), &versions),
            VersionOverride::Matched { id: 0x412, selected: "4.1.2" }
        );
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some(" 3.1 "), &versions),
            VersionOverride::Matched { id: 0x316, selected: "3.1.6" }
        );
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some("4.0.1"), &versions),
            VersionOverride::Matched { id: 0x401, selected: "4.0.1" }
        );
        let marked = vec![(0x401u64, "4.0.1".to_owned()), (0x402, "4.0.2 *".to_owned())];
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some("4"), &marked),
            VersionOverride::Matched { id: 0x402, selected: "4.0.2 *" }
        );
        assert_eq!(resolve_version_override(ffx::Library::Amd, None, &versions), VersionOverride::None);
        assert_eq!(resolve_version_override(ffx::Library::Amd, Some("   "), &versions), VersionOverride::None);
        assert_eq!(resolve_version_override(ffx::Library::Ditto, Some("4"), &versions), VersionOverride::None);
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some("31"), &versions),
            VersionOverride::Unmatched { requested: "31" }
        );
        assert_eq!(
            resolve_version_override(ffx::Library::Amd, Some("5"), &versions),
            VersionOverride::Unmatched { requested: "5" }
        );
    }

    #[test]
    fn upscaler_creation_falls_back_to_older_offered_providers() {
        let offered = vec![(10u64, "2.3.4".to_owned()), (30, "4.0.1".to_owned()), (20, "3.1.6".to_owned())];
        let mut tried = Vec::new();
        let res = create_upscaler_with_fallback(ffx::Library::Amd, None, &offered, "", |ov| {
            tried.push(ov);
            match ov {
                None => Err(6),
                Some(20) => Ok("ctx-3.1.6"),
                _ => Err(7),
            }
        });
        assert_eq!(res, Ok("ctx-3.1.6"));
        assert_eq!(tried, vec![None, Some(20)]);

        let mut tried = Vec::new();
        let res = create_upscaler_with_fallback(ffx::Library::Amd, None, &offered, "", |ov| {
            tried.push(ov);
            Err::<&str, u32>(if ov.is_none() { 6 } else { 7 })
        });
        assert_eq!(res, Err(7));
        assert_eq!(tried, vec![None, Some(20), Some(10)]);
    }

    #[test]
    fn pinned_upscaler_retries_unpinned_then_falls_back() {
        let offered = vec![(20u64, "3.1.6".to_owned()), (30, "4.0.1".to_owned())];
        let pinned = (30u64, "4.0.1");
        let mut tried = Vec::new();
        let res = create_upscaler_with_fallback(ffx::Library::Amd, Some(&pinned), &offered, "4.0.1", |ov| {
            tried.push(ov);
            match ov {
                Some(30) => Err(6),
                None => Ok("ctx-default"),
                _ => Err(7),
            }
        });
        assert_eq!(res, Ok("ctx-default"));
        assert_eq!(tried, vec![Some(30), None]);

        let mut count = 0;
        let res = create_upscaler_with_fallback(ffx::Library::Ditto, Some(&pinned), &offered, "4", |ov| {
            count += 1;
            assert_eq!(ov, None);
            Err::<&str, u32>(6)
        });
        assert_eq!(res, Err(6));
        assert_eq!(count, 1);
    }

    #[test]
    fn auto_exposure_override_only_disables_explicitly() {
        assert!(!parse_without_auto_exposure(None));
        assert!(!parse_without_auto_exposure(Some("1")));
        assert!(!parse_without_auto_exposure(Some("on")));
        assert!(!parse_without_auto_exposure(Some(" true ")));
        assert!(parse_without_auto_exposure(Some("0")));
        assert!(parse_without_auto_exposure(Some(" off ")));
        assert!(parse_without_auto_exposure(Some("FALSE")));
        assert!(parse_without_auto_exposure(Some("no")));
    }

    #[test]
    fn pre_exposure_override_accepts_only_positive_finite_floats() {
        assert_eq!(parse_pre_exposure(None), None);
        assert_eq!(parse_pre_exposure(Some("0.25")), Some(0.25));
        assert_eq!(parse_pre_exposure(Some(" 1.0 ")), Some(1.0));
        assert_eq!(parse_pre_exposure(Some("0")), None);
        assert_eq!(parse_pre_exposure(Some("-0.25")), None);
        assert_eq!(parse_pre_exposure(Some("NaN")), None);
        assert_eq!(parse_pre_exposure(Some("inf")), None);
        assert_eq!(parse_pre_exposure(Some("invalid")), None);
    }
}
