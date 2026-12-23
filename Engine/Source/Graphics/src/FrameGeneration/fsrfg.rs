use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::core::Interface;

use crate::ffx::{self, Header, OK, Resource};

pub(crate) const DITTO_MOST: u32 = 4;

pub(crate) fn most(library: ffx::Library) -> u32 {
    match library {
        ffx::Library::Amd => 1,
        ffx::Library::Ditto => DITTO_MOST,
    }
}

pub(crate) fn ditto_multi() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_DITTOSR_MULTI");
        tracing::info!(on, "frame generation: DittoSR up to 4 frames per title frame (LEILA_DITTOSR_MULTI)");
        on
    })
}

const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

const NO_SWAP_CHAIN: u32 = 1 << 3;

const HEADERS_VERSION: u32 = make_version(4, 0, 2);

const fn make_version(major: u32, minor: u32, patch: u32) -> u32 {
    (major << 22) | (minor << 12) | patch
}

fn header_version(library: ffx::Library) -> u32 {
    if library != ffx::Library::Amd {
        return HEADERS_VERSION;
    }
    let runs = ffx::versions(library, ffx::CREATE_FRAMEGENERATION).into_iter().next().map(|(_, name)| name);
    let Some(parsed) = runs.as_deref().and_then(parse_version) else { return HEADERS_VERSION };
    parsed.min(HEADERS_VERSION)
}

fn parse_version(name: &str) -> Option<u32> {
    let mut parts = name.split_whitespace().next()?.split('.').map(|p| p.parse::<u32>().ok());
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next().flatten().unwrap_or(0));
    (major < 1024 && minor < 1024 && patch < 4096).then(|| make_version(major, minor, patch))
}

const TRANSFER_SRGB: u32 = 0;
const TRANSFER_PQ: u32 = 1;
const TRANSFER_SCRGB: u32 = 2;

#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct MemoryQuery {
    header: Header,
    usage: *mut MemoryUsage,
}

const _: () = {
    assert!(std::mem::size_of::<Resource>() == 48);
    assert!(std::mem::size_of::<CreateDesc>() == 40);
    assert!(std::mem::size_of::<Configure>() == 144);
    assert!(std::mem::size_of::<Prepare>() == 232);
    assert!(std::mem::size_of::<Generate>() == 312);
};

pub(crate) fn flags(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool, picture: DXGI_FORMAT) -> u32 {
    flags_with_hdr(depth_inverted, vectors_jittered, vectors_at_output, transfer(picture) != TRANSFER_SRGB)
}

fn flags_with_hdr(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool, is_hdr: bool) -> u32 {
    let mut flags = 0;
    for (on, flag) in [
        (depth_inverted, DEPTH_INVERTED),
        (vectors_jittered, MOTION_VECTORS_JITTERED),
        (vectors_at_output, MOTION_VECTORS_AT_OUTPUT),
        (is_hdr, HIGH_DYNAMIC_RANGE),
    ] {
        if on {
            flags |= flag;
        }
    }
    flags
}

fn transfer_with(picture: DXGI_FORMAT, hdr_active: bool) -> u32 {
    if picture == DXGI_FORMAT_R16G16B16A16_FLOAT {
        TRANSFER_SCRGB
    } else if (picture == DXGI_FORMAT_R10G10B10A2_UNORM || picture == DXGI_FORMAT_R10G10B10A2_TYPELESS)
        && hdr_active
    {
        TRANSFER_PQ
    } else {
        TRANSFER_SRGB
    }
}

fn transfer(picture: DXGI_FORMAT) -> u32 {
    transfer_with(picture, crate::hdr::hdr_active())
}

fn luminance_with(transfer: u32, display: Option<[f32; 3]>) -> [f32; 2] {
    match transfer {
        TRANSFER_SCRGB => [0.0, 80.0],
        TRANSFER_PQ => display
            .map(|[min, max, _]| [min, max])
            .filter(|[min, max]| *max > *min && *max > 0.0)
            .unwrap_or([0.01, 1000.0]),
        _ => [0.0, 0.0],
    }
}

fn luminance(transfer: u32) -> [f32; 2] {
    luminance_with(transfer, crate::hdr::display_info())
}

pub(crate) struct Context {
    library: ffx::Library,
    handle: ffx::Context,
    next: AtomicU64,
    pub(crate) provider: String,
    pub(crate) memory: u64,
}

unsafe impl Send for Context {}
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else { return };
        let result = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
        if result != OK {
            tracing::warn!(result, generator = self.library.name(), "frame generation: the context could not be destroyed");
        }
    }
}

pub(crate) struct Frame<'a> {
    pub swap_chain: *mut c_void,
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub picture: &'a ID3D12Resource,
    pub outputs: &'a [ID3D12Resource],
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub frame_ms: f32,
    pub reset: bool,
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    pub hudless: Option<&'a ID3D12Resource>,
}

impl Context {
    pub(crate) fn library(&self) -> ffx::Library {
        self.library
    }

    pub(crate) fn make(
        library: ffx::Library,
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
        flags: u32,
    ) -> Result<Context, String> {
        let api = ffx::api(library).ok_or("no FidelityFX runtime")?;
        let mut backend = ffx::backend().ok_or("no host device")?;
        let named = header_version(library);
        if named != HEADERS_VERSION {
            tracing::info!(
                named = format_args!("{}.{}.{}", named >> 22, (named >> 12) & 0x3ff, named & 0xfff),
                headers = "4.0.2",
                "FSR frame generation: the runtime's version is older than our headers; the context names the runtime's"
            );
        }
        let mut version =
            CreateVersion { header: Header { kind: ffx::CREATE_FRAMEGENERATION_VERSION, next: &mut backend.header }, version: named };
        let mut desc = CreateDesc {
            header: Header { kind: ffx::CREATE_FRAMEGENERATION, next: &mut version.header },
            flags,
            display: size,
            max_render: render,
            format: ffx::surface_format(format),
        };
        let offered = if library == ffx::Library::Amd {
            ffx::versions(library, ffx::CREATE_FRAMEGENERATION)
        } else {
            Vec::new()
        };
        let requested = std::env::var("LEILA_FSR_FG_VERSION").ok();
        let pinned = resolve_fg_version_override(library, requested.as_deref(), &offered);
        let mut handle = create_fg_context_with_fallback(library, pinned.as_ref(), &offered, |override_id| {
            let mut ov = override_id.map(|id| ffx::OverrideVersion {
                header: Header::new(ffx::OVERRIDE_VERSION),
                version: id,
            });
            backend.header.next = ov.as_mut().map_or(std::ptr::null_mut(), |o| &mut o.header);
            let mut h: ffx::Context = std::ptr::null_mut();
            let result = unsafe { (api.create)(&mut h, &mut desc.header, std::ptr::null()) };
            backend.header.next = std::ptr::null_mut();
            if result != OK || h.is_null() {
                Err(format!("the context could not be made (FidelityFX {result})"))
            } else {
                Ok(h)
            }
        })?;
        let provider = ffx::provider(library, &mut handle).unwrap_or_else(|| match library {
            ffx::Library::Amd => "?".to_owned(),
            ffx::Library::Ditto => "DittoSR".to_owned(),
        });
        let mut usage = MemoryUsage::default();
        let mut query = MemoryQuery { header: Header::new(ffx::QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE), usage: &mut usage };
        let memory = if unsafe { (api.query)(&mut handle, &mut query.header) } == OK { usage.total } else { 0 };
        Ok(Context { library, handle, next: AtomicU64::new(0), provider, memory })
    }

    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        let api = ffx::api(self.library).ok_or("no FidelityFX runtime")?;
        let most = most(self.library) as usize;
        if f.outputs.is_empty() || f.outputs.len() > most {
            return Err(format!("{} outputs given, 1 to {most} taken", f.outputs.len()));
        }
        let frame = self.next.fetch_add(1, Relaxed);
        let rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let mut handle = self.handle;
        let configure = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: f.swap_chain,
            present_callback: std::ptr::null(),
            present_callback_context: std::ptr::null_mut(),
            generation_callback: std::ptr::null(),
            generation_callback_context: std::ptr::null_mut(),
            enabled: true,
            allow_async: false,
            hudless: f.hudless.map_or(Resource::NONE, |t| ffx::resource(t, ffx::STATE_COMPUTE_READ)),
            flags: NO_SWAP_CHAIN,
            only_generated: false,
            rect,
            frame,
        };
        let result = unsafe { (api.configure)(&mut handle, &configure.header) };
        if result != OK {
            return Err(format!("configuring returned FidelityFX {result}"));
        }
        let prepare = Prepare {
            header: Header::new(match self.library {
                ffx::Library::Amd => ffx::DISPATCH_FRAMEGENERATION_PREPARE_V2,
                ffx::Library::Ditto => ffx::DISPATCH_FRAMEGENERATION_PREPARE,
            }),
            frame,
            flags: NO_SWAP_CHAIN,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter,
            vectors_scale: f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
            frame_ms: f.frame_ms,
            reset: f.reset,
            near: f.planes[0],
            far: f.planes[1],
            fov: f.fov,
            meters: 0.0,
            depth: ffx::resource(f.depth, ffx::STATE_COMPUTE_READ),
            vectors: ffx::resource(f.vectors, ffx::STATE_COMPUTE_READ),
            position: f.position,
            up: f.up,
            right: f.right,
            forward: f.forward,
        };
        let result = unsafe { (api.dispatch)(&mut handle, &prepare.header) };
        if result != OK {
            return Err(format!("the preparation returned FidelityFX {result}"));
        }
        let mut outputs = [Resource::NONE; 4];
        for (to, output) in outputs.iter_mut().zip(f.outputs) {
            *to = ffx::resource(output, ffx::STATE_UNORDERED_ACCESS);
        }
        let transfer = transfer(f.format);
        let generate = Generate {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION),
            list: list.as_raw(),
            picture: ffx::resource(f.picture, ffx::STATE_COMPUTE_READ),
            outputs,
            count: f.outputs.len() as u32,
            reset: f.reset,
            transfer,
            luminance: luminance(transfer),
            rect,
            frame,
        };
        let result = unsafe { (api.dispatch)(&mut handle, &generate.header) };
        if result != OK {
            return Err(format!("the generation returned FidelityFX {result}"));
        }
        Ok(())
    }
}

pub(crate) fn parse_version_tuple(name: &str) -> Vec<u32> {
    name.trim()
        .split('.')
        .map(|part| part.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u32>().unwrap_or(0))
        .collect()
}

fn version_matches(requested: &str, offered: &str) -> bool {
    let req = requested.trim();
    let off = offered.trim();
    if req.is_empty() {
        return false;
    }
    off.eq_ignore_ascii_case(req)
        || (off.len() > req.len()
            && off.get(..req.len()).is_some_and(|p| p.eq_ignore_ascii_case(req))
            && off.as_bytes().get(req.len()) == Some(&b'.'))
}

fn resolve_fg_version_override(
    library: ffx::Library,
    requested: Option<&str>,
    offered: &[(u64, String)],
) -> Option<(u64, String)> {
    if library != ffx::Library::Amd {
        return None;
    }
    let req = requested.map(str::trim).filter(|s| !s.is_empty())?;
    let best = offered
        .iter()
        .filter(|(_, name)| version_matches(req, name))
        .max_by(|(_, a), (_, b)| parse_version_tuple(a).cmp(&parse_version_tuple(b)))
        .cloned();
    if let Some((id, name)) = best {
        tracing::info!(requested = req, selected = %name, id, "FSR frame generation: LEILA_FSR_FG_VERSION selected provider");
        Some((id, name))
    } else {
        let list = offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ");
        tracing::warn!(
            requested = req,
            offered = %list,
            "FSR frame generation: LEILA_FSR_FG_VERSION matched no offered provider; using runtime default"
        );
        None
    }
}

pub(crate) fn older_offered_providers(offered: &[(u64, String)]) -> Vec<(u64, String)> {
    if offered.len() <= 1 {
        return Vec::new();
    }
    let mut sorted = offered.to_vec();
    sorted.sort_by(|(_, a), (_, b)| parse_version_tuple(b).cmp(&parse_version_tuple(a)));
    sorted.into_iter().skip(1).collect()
}

fn create_fg_context_with_fallback<T, F>(
    library: ffx::Library,
    pinned: Option<&(u64, String)>,
    offered: &[(u64, String)],
    mut try_create: F,
) -> Result<T, String>
where
    F: FnMut(Option<u64>) -> Result<T, String>,
{
    if library != ffx::Library::Amd {
        return try_create(None);
    }
    if let Some((id, name)) = pinned {
        match try_create(Some(*id)) {
            Ok(ctx) => return Ok(ctx),
            Err(err) => {
                tracing::warn!(
                    provider = %name,
                    id,
                    %err,
                    "FSR frame generation: pinned LEILA_FSR_FG_VERSION provider failed; retrying unpinned"
                );
                return try_create(None);
            }
        }
    }
    match try_create(None) {
        Ok(ctx) => Ok(ctx),
        Err(first_err) => {
            let fallbacks = older_offered_providers(offered);
            if fallbacks.is_empty() {
                return Err(first_err);
            }
            tracing::warn!(
                err = %first_err,
                "FSR frame generation: default provider failed context creation; trying older offered providers"
            );
            let mut last_err = first_err;
            for (id, name) in fallbacks {
                match try_create(Some(id)) {
                    Ok(ctx) => {
                        tracing::info!(provider = %name, id, "FSR frame generation: fallback provider succeeded");
                        return Ok(ctx);
                    }
                    Err(err) => {
                        tracing::warn!(provider = %name, id, %err, "FSR frame generation: fallback provider failed");
                        last_err = err;
                    }
                }
            }
            Err(last_err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

    #[test]
    fn each_runtime_is_given_no_more_outputs_than_the_generation_holds() {
        let held = std::mem::size_of::<[Resource; 4]>() / std::mem::size_of::<Resource>();
        assert_eq!(most(ffx::Library::Amd), 1);
        assert_eq!(most(ffx::Library::Ditto), 4);
        for library in [ffx::Library::Amd, ffx::Library::Ditto] {
            assert!((1..=held).contains(&(most(library) as usize)));
        }
    }

    #[test]
    fn versions_are_named_as_the_runtime_names_them() {
        assert_eq!(HEADERS_VERSION, (4 << 22) | 2);
        assert_eq!(parse_version("4.0.1 *"), Some(make_version(4, 0, 1)));
        assert_eq!(parse_version("3.1.6"), Some(make_version(3, 1, 6)));
        assert_eq!(parse_version("?"), None);
        assert!(parse_version("4.0.1 *").unwrap() < HEADERS_VERSION);
    }

    #[test]
    fn resolve_fg_version_override_picks_newest_matching_amd_provider() {
        let offered = vec![
            (1, "2.3.4".to_owned()),
            (2, "3.1.4".to_owned()),
            (3, "3.1.6".to_owned()),
            (4, "4.0.1".to_owned()),
            (5, "4.1.2".to_owned()),
        ];

        assert_eq!(resolve_fg_version_override(ffx::Library::Amd, Some("3.1"), &offered), Some((3, "3.1.6".to_owned())));
        assert_eq!(resolve_fg_version_override(ffx::Library::Amd, Some("4"), &offered), Some((5, "4.1.2".to_owned())));
        assert_eq!(resolve_fg_version_override(ffx::Library::Amd, Some("4.0.1"), &offered), Some((4, "4.0.1".to_owned())));
        assert_eq!(resolve_fg_version_override(ffx::Library::Amd, Some("3.1"), &[(9, "3.10.0".to_owned())]), None);
        assert_eq!(resolve_fg_version_override(ffx::Library::Amd, Some("9.9"), &offered), None);
        assert_eq!(resolve_fg_version_override(ffx::Library::Amd, Some("  "), &offered), None);
        assert_eq!(resolve_fg_version_override(ffx::Library::Ditto, Some("3.1"), &offered), None);
    }

    #[test]
    fn create_fg_context_falls_back_from_default_to_older_providers_in_order() {
        let offered = vec![(10, "2.3.4".to_owned()), (30, "4.0.1".to_owned()), (20, "3.1.6".to_owned())];
        let mut tried = Vec::new();
        let res = create_fg_context_with_fallback(ffx::Library::Amd, None, &offered, |ov| {
            tried.push(ov);
            match ov {
                None => Err("FidelityFX 6".to_owned()),
                Some(20) => Ok("ctx-3.1.6"),
                other => Err(format!("unexpected {other:?}")),
            }
        });
        assert_eq!(res.as_deref(), Ok("ctx-3.1.6"));
        assert_eq!(tried, vec![None, Some(20)]);
    }

    #[test]
    fn create_fg_context_pinned_override_retries_unpinned_on_failure() {
        let offered = vec![(20, "3.1.6".to_owned()), (30, "4.0.1".to_owned())];
        let pinned = (30, "4.0.1".to_owned());
        let mut tried = Vec::new();
        let res = create_fg_context_with_fallback(ffx::Library::Amd, Some(&pinned), &offered, |ov| {
            tried.push(ov);
            match ov {
                Some(30) => Err("FidelityFX 6".to_owned()),
                None => Ok("ctx-default"),
                _ => Err("other".to_owned()),
            }
        });
        assert_eq!(res.as_deref(), Ok("ctx-default"));
        assert_eq!(tried, vec![Some(30), None]);
    }

    #[test]
    fn create_fg_context_ditto_or_single_provider_retries_only_once() {
        let mut count = 0;
        let res = create_fg_context_with_fallback(ffx::Library::Ditto, None, &[], |ov| {
            count += 1;
            assert_eq!(ov, None);
            Err::<(), _>("missing".to_owned())
        });
        assert_eq!(res, Err("missing".to_owned()));
        assert_eq!(count, 1);
        let mut count = 0;
        let res = create_fg_context_with_fallback(ffx::Library::Amd, None, &[(1, "3.1.6".to_owned())], |_| {
            count += 1;
            Err::<(), _>("failed".to_owned())
        });
        assert_eq!(res, Err("failed".to_owned()));
        assert_eq!(count, 1);
    }

    #[test]
    fn sdr_backbuffers() {
        for format in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM] {
            assert_eq!(transfer_with(format, false), TRANSFER_SRGB);
            assert_eq!(luminance_with(TRANSFER_SRGB, Some([0.005, 1000.0, 400.0])), [0.0, 0.0]);
            assert_eq!(flags_with_hdr(false, false, false, false) & HIGH_DYNAMIC_RANGE, 0);
        }
    }

    #[test]
    fn hdr_and_transfer_distinguish_scrgb_hdr10_pq_and_sdr() {
        assert_eq!(transfer_with(DXGI_FORMAT_R16G16B16A16_FLOAT, false), TRANSFER_SCRGB);
        assert_eq!(transfer_with(DXGI_FORMAT_R10G10B10A2_UNORM, true), TRANSFER_PQ);
        assert_eq!(transfer_with(DXGI_FORMAT_R10G10B10A2_TYPELESS, true), TRANSFER_PQ);
        assert_eq!(transfer_with(DXGI_FORMAT_R10G10B10A2_UNORM, false), TRANSFER_SRGB);
        assert_eq!(transfer_with(DXGI_FORMAT_R8G8B8A8_UNORM, true), TRANSFER_SRGB);

        let display = Some([0.05, 800.0, 400.0]);
        assert_eq!(luminance_with(TRANSFER_SCRGB, None), [0.0, 80.0]);
        assert_eq!(luminance_with(TRANSFER_PQ, None), [0.01, 1000.0]);
        assert_eq!(luminance_with(TRANSFER_PQ, display), [0.05, 800.0]);
        assert_eq!(luminance_with(TRANSFER_PQ, Some([0.0, 0.0, 0.0])), [0.01, 1000.0]);
        assert_eq!(luminance_with(TRANSFER_SRGB, display), [0.0, 0.0]);

        let bits = flags(false, false, false, DXGI_FORMAT_R16G16B16A16_FLOAT);
        assert_ne!(bits & HIGH_DYNAMIC_RANGE, 0);
        let bits = flags(false, false, false, DXGI_FORMAT_R8G8B8A8_UNORM);
        assert_eq!(bits & HIGH_DYNAMIC_RANGE, 0);

        let hdr10 = transfer_with(DXGI_FORMAT_R10G10B10A2_UNORM, true) != TRANSFER_SRGB;
        assert!(hdr10);
        assert_ne!(flags_with_hdr(false, false, false, hdr10) & HIGH_DYNAMIC_RANGE, 0);
        assert_eq!(flags_with_hdr(false, false, false, false) & HIGH_DYNAMIC_RANGE, 0);
        assert_eq!(transfer_with(DXGI_FORMAT_R16G16B16A16_FLOAT, false), TRANSFER_SCRGB);
        assert_ne!(flags_with_hdr(false, false, false, true) & HIGH_DYNAMIC_RANGE, 0);
    }
}
