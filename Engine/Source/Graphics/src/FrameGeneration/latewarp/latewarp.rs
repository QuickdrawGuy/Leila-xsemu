//! NVIDIA's experimental NGX Frame Warp feature, with the parameter contract
//! adapted from chasmlol/reflex2-framewarp-reshade (MIT, commit 020e048d60c1).
//! See Docs/licenses/chasmlol-frame-warp.txt. No NVIDIA runtime is bundled.

mod depth;
mod runtime;
mod timing;

use std::ffi::{CStr, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::dlss::{self, Map, Ngx};
use crate::host::{Host, HostList, transition};

const FEATURE: i32 = 15;
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
static NGX_PATH_READY: AtomicBool = AtomicBool::new(false);
static REFUSED: OnceLock<String> = OnceLock::new();

pub(crate) fn at_ngx_start(host: &Host, model: Option<&Path>) -> Option<&'static Path> {
    if !crate::frame_warp::wants_nvidia() {
        return None;
    }
    let unavailable = if crate::slfg::backend_streamline() {
        Some("Streamline owns the swap chain. Select native DLSS-G and restart.")
    } else if crate::host::on_wine() || !host.is_discrete_nvidia() {
        Some("Latewarp requires native Windows and an NVIDIA adapter.")
    } else {
        None
    };
    if let Some(reason) = unavailable {
        refuse(reason.into());
        return None;
    }
    match runtime::get(model) {
        Ok(runtime) => runtime.path.parent(),
        Err(reason) => {
            refuse(reason.into());
            None
        }
    }
}

pub(crate) fn ngx_initialized(result: Result<bool, &str>) {
    if !crate::frame_warp::wants_nvidia() {
        return;
    }
    match result {
        Ok(true) => {
            NGX_PATH_READY.store(true, Relaxed);
            tracing::info!("NVIDIA Frame Warp NGX ready; waiting for a camera and depth");
        }
        Ok(false) => refuse("Latewarp was not added to NGX's search path.".into()),
        Err(reason) => refuse(format!("NGX initialization failed: {reason}")),
    }
}

pub(crate) fn ready() -> bool {
    NGX_PATH_READY.load(Relaxed) && runtime::ready() && REFUSED.get().is_none()
}

pub fn file_found() -> bool {
    runtime::found()
}

pub(crate) fn status() -> &'static str {
    if let Some(why) = REFUSED.get().map(String::as_str).or_else(runtime::status) {
        why
    } else if NATIVE_DRAWS.iter().any(|d| d.load(Relaxed) != 0) {
        "NVIDIA Frame Warp active"
    } else if ready() {
        "NVIDIA runtime ready; waiting for a valid camera, depth and turn"
    } else {
        "Enable at startup to initialize NGX. Install THE FINALS or set LEILA_FRAMEWARP_DLL."
    }
}

pub(crate) struct Skip {
    reason: &'static str,
    count: AtomicU64,
}

impl Skip {
    const fn new(reason: &'static str) -> Self {
        Self {
            reason,
            count: AtomicU64::new(0),
        }
    }

    pub(crate) fn mark(&self) {
        if self.count.fetch_add(1, Relaxed) == 0 {
            tracing::info!(reason = self.reason, "NVIDIA Frame Warp skipped");
        }
    }

    fn count(&self) -> u64 {
        self.count.load(Relaxed)
    }
}

pub(crate) static NO_CAMERA: Skip = Skip::new("no matching upscaler camera");
pub(crate) static NO_POSE: Skip = Skip::new("no fresh camera correction or active turn");
pub(crate) static NO_DEPTH: Skip = Skip::new("present has no matching depth snapshot");
pub(crate) static NO_DRAW: Skip = Skip::new("no warp presentation shader or free descriptor");
static NOT_READY: Skip = Skip::new("Latewarp was not initialized or was refused");
static CREATING: Skip = Skip::new("feature creation list has not been submitted");
static DEPTH_CAPTURED: AtomicU64 = AtomicU64::new(0);
static DEPTH_REJECTED: AtomicU64 = AtomicU64::new(0);
static COMPOSITED_HUD: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct FailureLog {
    seen: Vec<String>,
    count: u64,
}

impl FailureLog {
    fn note(&mut self, why: &str) -> bool {
        self.count += 1;
        if self.seen.iter().any(|seen| seen == why) || self.seen.len() >= 8 {
            return false;
        }
        self.seen.push(why.to_owned());
        true
    }
}

static FAILURES: Mutex<FailureLog> = Mutex::new(FailureLog {
    seen: Vec::new(),
    count: 0,
});

fn failed(why: &str) {
    let note = FAILURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .note(why);
    if note {
        tracing::warn!(reason = why, "NVIDIA Frame Warp skipped a picture");
    }
}

pub(crate) fn report() {
    if !crate::frame_warp::wants_nvidia() {
        return;
    }
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if last.is_some_and(|then| now.duration_since(then) < Duration::from_secs(1)) {
        return;
    }
    *last = Some(now);
    let [real, generated] = timing::take();
    tracing::info!(
        gpu_real_samples = real.samples,
        gpu_real_mean_ms = ?real.mean_ms(),
        gpu_real_max_ms = real.max_ms,
        gpu_generated_samples = generated.samples,
        gpu_generated_mean_ms = ?generated.mean_ms(),
        gpu_generated_max_ms = generated.max_ms,
        gpu_sample_every = timing::SAMPLE_EVERY,
        status = status(),
        evaluated_real = NATIVE_DRAWS[0].load(Relaxed),
        evaluated_generated = NATIVE_DRAWS[1].load(Relaxed),
        depth_captured = DEPTH_CAPTURED.load(Relaxed),
        depth_rejected = DEPTH_REJECTED.load(Relaxed),
        no_camera = NO_CAMERA.count(),
        no_pose = NO_POSE.count(),
        no_depth = NO_DEPTH.count(),
        no_draw = NO_DRAW.count(),
        failed_pictures = FAILURES.lock().unwrap_or_else(|e| e.into_inner()).count,
        composited_hud = COMPOSITED_HUD.load(Relaxed),
        "NVIDIA Frame Warp evaluations (cumulative, submitted)"
    );
}

struct Feature {
    handle: usize,
    params: usize,
    release: dlss::ReleaseFeature,
    destroy: dlss::DestroyParams,
    frame: u32,
}

impl Drop for Feature {
    fn drop(&mut self) {
        let _lock = dlss::lock();
        unsafe {
            (self.release)(self.handle as *mut c_void);
            (self.destroy)(self.params as *mut dlss::Params);
        }
    }
}

type Matrix = [[f32; 4]; 4];

fn positive_view_z(mut from_view: Matrix) -> Matrix {
    from_view[2] = from_view[2].map(std::ops::Neg::neg);
    from_view
}

pub(crate) struct Geometry {
    pub(crate) render: [u32; 2],
    pub(crate) upscale: [u32; 2],
    pub(crate) to_clip: Matrix,
    pub(crate) inverted: bool,
    pub(crate) upscaler_jitter: [f32; 2],
}

struct Inputs<'a> {
    colour: &'a ID3D12Resource,
    depth: &'a ID3D12Resource,
    output: &'a ID3D12Resource,
    size: [u32; 2],
    depth_size: [u32; 2],
    inverted: bool,
    source: &'a Matrix,
    target: &'a Matrix,
    projection: &'a Matrix,
}

fn subrect(p: &Map, keys: [&CStr; 4], size: [u32; 2]) {
    for (key, value) in keys.into_iter().zip([0, 0, size[0], size[1]]) {
        p.set_u32(key, value);
    }
}

macro_rules! rect {
    ($map:ident, $base:literal, $size:expr) => {{
        const fn key(bytes: &'static [u8]) -> &'static CStr {
            match CStr::from_bytes_with_nul(bytes) {
                Ok(s) => s,
                Err(_) => panic!("invalid NGX parameter key"),
            }
        }
        subrect(
            &$map,
            [
                key(concat!($base, ".Subrect.Base.X\0").as_bytes()),
                key(concat!($base, ".Subrect.Base.Y\0").as_bytes()),
                key(concat!($base, ".Subrect.Width\0").as_bytes()),
                key(concat!($base, ".Subrect.Height\0").as_bytes()),
            ],
            $size,
        );
    }};
}

impl Feature {
    fn create(ngx: &Ngx, list: &ID3D12GraphicsCommandList, size: [u32; 2]) -> Result<Self, String> {
        let _lock = dlss::lock();
        let mut params = std::ptr::null_mut();
        let result = unsafe { (ngx.allocate)(&mut params) };
        if !dlss::succeeded(result) || params.is_null() {
            return Err(format!(
                "allocate Latewarp parameters ({})",
                dlss::result_text(result)
            ));
        }
        let p = Map {
            params,
            layout: ngx.layout,
        };
        p.set_u32(c"Latewarp.Output.Width", size[0]);
        p.set_u32(c"Latewarp.Output.Height", size[1]);
        let mut handle = std::ptr::null_mut();
        let result = unsafe { (ngx.create)(list.as_raw(), FEATURE, params, &mut handle) };
        if !dlss::succeeded(result) || handle.is_null() {
            unsafe { (ngx.destroy)(params) };
            return Err(format!(
                "create Latewarp feature ({})",
                dlss::result_text(result)
            ));
        }
        Ok(Self {
            handle: handle as usize,
            params: params as usize,
            release: ngx.release,
            destroy: ngx.destroy,
            frame: 0,
        })
    }

    fn evaluate(
        &mut self,
        ngx: &Ngx,
        list: &ID3D12GraphicsCommandList,
        in_: &Inputs<'_>,
    ) -> Result<(), String> {
        let _lock = dlss::lock();
        let p = Map {
            params: self.params as *mut dlss::Params,
            layout: ngx.layout,
        };
        p.set_resource(c"Latewarp.HudlessColor", in_.colour.as_raw());
        p.set_resource(c"Depth", in_.depth.as_raw());
        p.set_resource(c"Output", in_.output.as_raw());
        let none = std::ptr::null_mut();
        for key in [
            c"MotionVectors",
            c"Latewarp.Backbuffer",
            c"Latewarp.UIColorAlpha",
            c"Latewarp.NoWarpMask",
        ] {
            p.set_resource(key, none);
        }
        rect!(p, "Latewarp.HudlessColor", in_.size);
        rect!(p, "Latewarp.Depth", in_.depth_size);
        rect!(p, "Latewarp.Output", in_.size);
        rect!(p, "Latewarp.Backbuffer", in_.size);
        rect!(p, "Latewarp.UIColorAlpha", in_.size);
        rect!(p, "Latewarp.NoWarpMask", [0; 2]);
        p.set_pointer(c"Latewarp.MatrixBuffer", std::ptr::null());
        p.set_pointer(c"Latewarp.WorldToViewMatrix", in_.target.as_ptr().cast());
        p.set_pointer(c"Latewarp.ViewToClipMatrix", in_.projection.as_ptr().cast());
        p.set_pointer(
            c"Latewarp.PrevRenderedWorldToViewMatrix",
            in_.source.as_ptr().cast(),
        );
        p.set_pointer(
            c"Latewarp.PrevRenderedViewToClipMatrix",
            in_.projection.as_ptr().cast(),
        );
        p.set_u32(c"Latewarp.DepthInverted", u32::from(in_.inverted));
        p.set_u32(c"Latewarp.EvalFlags", 0);
        p.set_u32(c"Latewarp.UsePremultiplyUIAlpha", 0);
        p.set_u32(c"Latewarp.IsRenderedFrame", 0);
        self.frame = self.frame.wrapping_add(1);
        p.set_u32(c"Latewarp.FrameID", self.frame);
        let result = unsafe {
            (ngx.evaluate)(
                list.as_raw(),
                self.handle as *const c_void,
                p.params,
                std::ptr::null(),
            )
        };
        if dlss::succeeded(result) {
            Ok(())
        } else {
            Err(format!(
                "evaluate Latewarp feature ({})",
                dlss::result_text(result)
            ))
        }
    }
}

#[derive(Clone)]
pub(crate) struct Depth {
    surface: Arc<depth::Surface>,
    extent: [u32; 2],
    upscale: [u32; 2],
    projection: Matrix,
    inverted: bool,
    upscaler_jitter: [f32; 2],
}

impl Depth {
    pub(crate) fn uses_compute(&self) -> bool {
        self.surface.uses_compute()
    }

    pub(crate) fn touch_read(&self, own: &mut crate::host::OwnTouch) {
        self.surface.each_resource(|resource| own.private_read(resource));
    }
}

pub(crate) fn capture_depth(
    list: &HostList,
    depth: crate::object::This,
    geometry: Geometry,
) -> Option<Depth> {
    let Geometry {
        render: extent,
        upscale,
        to_clip,
        inverted,
        upscaler_jitter,
    } = geometry;
    if !ready() {
        NOT_READY.mark();
        return None;
    }
    static LAST_ERROR: Mutex<Option<(&'static str, Option<i32>)>> = Mutex::new(None);
    let rejected = |reason, source_format: Option<i32>| {
        DEPTH_REJECTED.fetch_add(1, Relaxed);
        let mut last = LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner());
        if *last != Some((reason, source_format)) {
            *last = Some((reason, source_format));
            tracing::warn!(
                reason,
                ?source_format,
                ?extent,
                "NVIDIA Frame Warp depth snapshot refused"
            );
        }
        None
    };
    if to_clip.iter().flatten().any(|v| !v.is_finite()) {
        return rejected("invalid projection", None);
    }
    let Some(source) = crate::resource::host_resource(depth) else {
        return rejected("upscaler depth has no host texture", None);
    };
    let desc = unsafe { source.GetDesc() };
    let source_format = Some(desc.Format.0);
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.MipLevels != 1
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
        || extent.contains(&0)
        || u64::from(extent[0]) > desc.Width
        || extent[1] > desc.Height
    {
        return rejected(
            "depth texture shape differs from the upscaler viewport",
            source_format,
        );
    }
    let Some(format) = depth::Format::of(desc.Format) else {
        return rejected("unsupported depth format", source_format);
    };
    let host = crate::host::host()?;
    let surface = match depth::Surface::reserve(&host.device, desc, format) {
        Ok(surface) => surface,
        Err(reason) => return rejected(reason, source_format),
    };
    surface.each_resource(|resource| list.private_use(resource, true));
    crate::list::uses(list, depth, crate::barriers::ACCESS_COPY_SOURCE);
    surface.record(&list.list, source);
    list.hold(Box::new(surface.clone()));
    static LAST_FORMAT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
    DEPTH_CAPTURED.fetch_add(1, Relaxed);
    if LAST_FORMAT.swap(desc.Format.0, Relaxed) != desc.Format.0 {
        tracing::info!(
            source_format = desc.Format.0,
            width = desc.Width,
            height = desc.Height,
            ?extent,
            ?format,
            inverted,
            "NVIDIA Frame Warp depth snapshot recorded"
        );
    }
    Some(Depth {
        surface,
        extent,
        upscale,
        projection: positive_view_z(to_clip),
        inverted,
        upscaler_jitter,
    })
}

const SHOW: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
static NATIVE_DRAWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[derive(Clone, Copy, PartialEq, Eq)]
struct PictureKey {
    size: [u32; 2],
    format: DXGI_FORMAT,
    present_queue: bool,
}

struct Work {
    key: PictureKey,
    output: ID3D12Resource,
    feature: Mutex<Option<Feature>>,
    initialized: AtomicBool,
}

static WORK: Mutex<[Option<Arc<Work>>; 2]> = Mutex::new([None, None]);

fn output_format_ok(support2: D3D12_FORMAT_SUPPORT2) -> bool {
    support2.contains(D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD)
        && support2.contains(D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE)
}

fn work(device: &ID3D12Device, key: PictureKey) -> Result<Arc<Work>, &'static str> {
    let mut cache = WORK.lock().unwrap_or_else(|e| e.into_inner());
    let cached = &mut cache[usize::from(key.present_queue)];
    if let Some(old) = cached.as_ref().filter(|old| old.key == key) {
        return Ok(old.clone());
    }
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: key.format,
        ..Default::default()
    };
    if unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            (&raw mut support).cast(),
            size_of_val(&support) as u32,
        )
    }
    .is_err()
        || !output_format_ok(support.Support2)
    {
        return Err("presentation output format lacks typed UAV load and store");
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(key.size[0]),
        Height: key.size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: key.format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let made = Arc::new(Work {
        key,
        output: crate::dlssfg::texture(&desc, SHOW).ok_or("could not allocate the warp output")?,
        feature: Mutex::new(None),
        initialized: AtomicBool::new(false),
    });
    *cached = Some(made.clone());
    Ok(made)
}

pub(crate) struct Picture<'a> {
    pub(crate) colour: &'a ID3D12Resource,
    pub(crate) format: DXGI_FORMAT,
    pub(crate) rest: Option<D3D12_RESOURCE_STATES>,
    pub(crate) present_queue: bool,
    pub(crate) separate_hud: bool,
    pub(crate) hudless: Option<&'a ID3D12Resource>,
}

pub(crate) struct Evaluation {
    work: Arc<Work>,
    _depth: Depth,
    _hudless: Option<ID3D12Resource>,
    timing: Option<timing::Ticket>,
    created: bool,
    success: bool,
    sent: bool,
}

impl Evaluation {
    pub(crate) fn output(&self) -> Option<&ID3D12Resource> {
        self.success.then_some(&self.work.output)
    }

    pub(crate) fn touch(&self, own: &mut crate::host::OwnTouch) {
        self._depth.touch_read(own);
        own.private_write(&self.work.output);
        if let Some(hudless) = &self._hudless {
            own.private_read(hudless);
        }
    }

    pub(crate) fn sent(&mut self, generated: bool) {
        self.sent = true;
        self.work.initialized.store(true, Relaxed);
        if !self.success {
            return;
        }
        if let Some(ticket) = &mut self.timing {
            ticket.submitted(generated);
        }
        if NATIVE_DRAWS[usize::from(generated)].fetch_add(1, Relaxed) == 0 {
            tracing::info!(
                generated,
                "NVIDIA Frame Warp: first presentation draw submitted"
            );
        }
    }
}

impl Drop for Evaluation {
    fn drop(&mut self) {
        if self.created && !self.sent {
            self.work
                .feature
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
        }
    }
}

fn refuse(why: String) {
    if REFUSED.set(why).is_ok() {
        tracing::warn!(reason = %status(), "NVIDIA Frame Warp refused");
    }
}

pub(crate) fn record(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    depth: &Depth,
    pose: &crate::frame_warp::Sample,
    picture: Picture<'_>,
) -> Option<Evaluation> {
    if !ready() {
        NOT_READY.mark();
        return None;
    }
    let Some(ngx) = dlss::ngx() else {
        refuse("NGX reported ready without a live core.".into());
        return None;
    };
    let desc = unsafe { picture.colour.GetDesc() };
    if desc.Width > u64::from(u32::MAX) || !crate::planes::warp_readable(&desc, picture.format) {
        static COLOR_REFUSED: AtomicBool = AtomicBool::new(false);
        if !COLOR_REFUSED.swap(true, Relaxed) {
            tracing::warn!(
                source_format = desc.Format.0,
                view_format = picture.format.0,
                width = desc.Width,
                height = desc.Height,
                flags = desc.Flags.0,
                "NVIDIA Frame Warp skipped: incompatible picture texture"
            );
        }
        return None;
    }
    let size = [desc.Width as u32, desc.Height];
    if size != depth.upscale {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                colour_size = ?size, expected_colour_size = ?depth.upscale, depth_size = ?depth.extent,
                "NVIDIA Frame Warp skipped: picture does not match the upscaler output extent"
            );
        }
        return None;
    }
    let work = match work(
        &host.device,
        PictureKey {
            size,
            format: picture.format,
            present_queue: picture.present_queue,
        },
    ) {
        Ok(work) => work,
        Err(reason) => {
            failed(&format!("{reason} (DXGI format {}).", desc.Format.0));
            return None;
        }
    };
    let mut slot = work.feature.lock().unwrap_or_else(|e| e.into_inner());
    let created = slot.is_none();
    if created {
        match Feature::create(ngx, list, size) {
            Ok(feature) => {
                *slot = Some(feature);
                tracing::info!(
                    feature = FEATURE, present_queue = picture.present_queue, ?size,
                    depth_size = ?depth.extent, color_format = picture.format.0,
                    "NVIDIA Frame Warp feature created"
                );
            }
            Err(why) => {
                refuse(why);
                return None;
            }
        }
    } else if !work.initialized.load(Relaxed) {
        CREATING.mark();
        return None;
    }
    let [source, target] = pose.cameras();
    let hudless = picture.hudless.filter(|bare| {
        let d = unsafe { bare.GetDesc() };
        (d.Width, d.Height) == (desc.Width, desc.Height)
            && crate::planes::warp_readable(&d, picture.format)
            && crate::mvfg::interface_ready()
    });
    if hudless.is_none() && !picture.separate_hud && COMPOSITED_HUD.fetch_add(1, Relaxed) == 0 {
        tracing::info!("NVIDIA Frame Warp: warping a picture with HUD already composited");
    }
    let colour = hudless.unwrap_or(picture.colour);
    let unrest = |resource, from, to| {
        if from != to {
            unsafe { list.ResourceBarrier(&[transition(resource, from, to)]) };
        }
    };
    if let Some(rest) = picture.rest {
        unrest(picture.colour, rest, READ);
    }
    if let Some(bare) = hudless {
        unrest(bare, D3D12_RESOURCE_STATE_COPY_DEST, READ);
    }
    unrest(&work.output, SHOW, WRITE);
    let inputs = Inputs {
        colour,
        depth: &depth.surface.output,
        output: &work.output,
        size,
        depth_size: depth.extent,
        inverted: depth.inverted,
        source: &source,
        target: &target,
        projection: &depth.projection,
    };
    log_first_pose(&inputs, depth.upscaler_jitter, pose, picture.present_queue);
    let timing = timing::Ticket::reserve(host, picture.present_queue, pose.fraction < 1.0);
    if let Some(ticket) = &timing {
        ticket.begin(list);
    }
    let result = slot.as_mut().unwrap().evaluate(ngx, list, &inputs);
    if let Some(ticket) = &timing {
        ticket.end(list);
    }
    let result = result.and_then(|()| {
        if let Some(bare) = hudless {
            crate::mvfg::interface(
                list,
                picture.colour,
                bare,
                std::slice::from_ref(&work.output),
                size,
                picture.format,
            )
        } else {
            Ok(())
        }
    });
    unrest(&work.output, WRITE, SHOW);
    if let Some(bare) = hudless {
        unrest(bare, READ, D3D12_RESOURCE_STATE_COPY_DEST);
    }
    if let Some(rest) = picture.rest {
        unrest(picture.colour, READ, rest);
    }
    let success = result.is_ok();
    if let Err(why) = &result {
        failed(why);
    }
    drop(slot);
    Some(Evaluation {
        work,
        _depth: depth.clone(),
        _hudless: hudless.cloned(),
        timing,
        created,
        success,
        sent: false,
    })
}

fn log_first_pose(
    inputs: &Inputs<'_>,
    upscaler_jitter: [f32; 2],
    pose: &crate::frame_warp::Sample,
    present_queue: bool,
) {
    static SAID: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    let generated = pose.fraction < 1.0;
    if SAID[usize::from(generated)].swap(true, Relaxed) {
        return;
    }
    let [rendered_angles, target_angles] = pose.yaw_pitch_roll_degrees();
    let delta = std::array::from_fn::<_, 3, _>(|i| {
        (target_angles[i] - rendered_angles[i] + 180.0).rem_euclid(360.0) - 180.0
    });
    let p = inputs.projection;
    let fov_y = (2.0 * p[1][1].recip().atan()).to_degrees();
    let aspect = p[1][1] / p[0][0];
    let z = |d: f32| p[3][2] / (d - p[2][2]);
    let [near, far] = if inputs.inverted {
        [z(1.0), z(0.0)]
    } else {
        [z(0.0), z(1.0)]
    };
    let depth_desc = unsafe { inputs.depth.GetDesc() };
    tracing::info!(
        generated, present_queue, fraction = pose.fraction,
        input_source = pose.input_source, strength = pose.strength, lead = pose.lead,
        input_delay_ms = crate::frame_warp::input_delay().as_secs_f64() * 1000.0,
        rendered_yaw_pitch_roll_deg = ?rendered_angles, target_yaw_pitch_roll_deg = ?target_angles,
        delta_yaw_pitch_roll_deg = ?delta, title_eye = ?pose.title_eye(), warp_eye = ?pose.warp_eye(),
        fov_y_deg = fov_y, aspect, near, far, reverse_z = inputs.inverted,
        projection_jitter_ndc = ?[p[2][0], p[2][1]], upscaler_jitter_pixels = ?upscaler_jitter,
        colour_size = ?inputs.size, depth_size = ?inputs.depth_size,
        depth_allocation = ?[depth_desc.Width, u64::from(depth_desc.Height)],
        depth_base = ?[0, 0],
        rendered_world_to_view = ?inputs.source, target_world_to_view = ?inputs.target,
        view_to_clip = ?p,
        "NVIDIA Frame Warp first evaluation camera"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::{Direct3D::D3D_FEATURE_LEVEL_11_0, Dxgi::*};

    #[test]
    fn per_picture_failures_are_noted_once_per_reason() {
        let mut log = FailureLog::default();
        assert!(log.note("evaluate failed (0x1)"));
        assert!(!log.note("evaluate failed (0x1)"));
        assert!(log.note("evaluate failed (0x2)"));
        assert_eq!(log.count, 3);
        for i in 0..16 {
            let _ = log.note(&format!("reason {i}"));
        }
        assert_eq!(log.seen.len(), 8);
    }

    #[test]
    fn output_format_needs_both_typed_uav_load_and_store() {
        let store = D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE;
        let load = D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD;
        assert!(output_format_ok(load | store));
        assert!(!output_format_ok(store));
        assert!(!output_format_ok(load));
        assert!(!output_format_ok(D3D12_FORMAT_SUPPORT2(0)));
    }

    #[test]
    fn forward_z_conversion_preserves_clip_and_reversed_depth() {
        let near = 0.15;
        let far = 5000.0;
        let a = near / (far - near);
        let b = far * a;
        let title = [
            [0.766, 0.0, 0.0, 0.0],
            [0.0, 1.83, 0.0, 0.0],
            [0.0, 0.0, a, -1.0],
            [0.0, 0.0, b, 0.0],
        ];
        let projection = positive_view_z(title);
        let apply = |p: Matrix, v: [f32; 4]| {
            std::array::from_fn::<_, 4, _>(|j| (0..4).map(|i| v[i] * p[i][j]).sum::<f32>())
        };
        assert_eq!(projection[2], [0.0, 0.0, -a, 1.0]);
        for (z, depth) in [(near, 1.0), (far, 0.0)] {
            let at = apply(projection, [0.05, 0.1, z, 1.0]);
            assert_eq!(at, apply(title, [0.05, 0.1, -z, 1.0]));
            assert!((at[2] / at[3] - depth).abs() < 1e-6);
        }
    }

    #[test]
    #[ignore = "requires an NVIDIA adapter and a locally installed, signed Latewarp DLL"]
    fn nvidia_latewarp_dummy_frame() {
        test_nvidia_latewarp(false);
    }

    #[test]
    #[ignore = "requires an NVIDIA adapter and a locally installed, signed Latewarp DLL"]
    fn nvidia_latewarp_full_resolution_cost() {
        test_nvidia_latewarp(true);
    }

    fn test_nvidia_latewarp(full_resolution: bool) {
        let directory = dlss::model_folder();
        let runtime =
            runtime::get(directory.as_deref().map(Path::new)).expect("verified NVIDIA runtime");
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
            let adapter = (0..32)
                .map_while(|i| factory.EnumAdapters1(i).ok())
                .find(|a| a.GetDesc1().is_ok_and(|d| d.VendorId == 0x10de))
                .expect("NVIDIA adapter");
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)
                .expect("NVIDIA D3D12 device");
            let device = device.unwrap();
            let (ngx, info) =
                dlss::initialize(&device, directory.as_deref(), runtime.path.parent())
                    .expect("NGX core initialized");
            eprintln!("{info}");
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let size = if full_resolution {
                [3440, 1440]
            } else {
                [344, 144]
            };
            let depth_size = if full_resolution {
                [2576, 1088]
            } else {
                [256, 108]
            };
            let tex = |format, flags, state| {
                let mut out: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(size[0]),
                            Height: size[1],
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: format,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Flags: flags,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut out,
                    )
                    .unwrap();
                out.unwrap()
            };
            let colour = tex(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            );
            let (depth, depth_inputs) = depth::tests::record_packed(
                &device,
                &list,
                depth_size,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            );
            let output = || {
                tex(
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )
            };
            let rtv: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let target = rtv.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&colour, None, target);
            list.ClearRenderTargetView(target, &[0., 0., 0., 1.], None);
            list.ClearRenderTargetView(
                target,
                &[1., 0., 0., 1.],
                Some(&[RECT {
                    left: 152,
                    right: 192,
                    top: 52,
                    bottom: 92,
                }]),
            );
            list.ResourceBarrier(&[transition(
                &colour,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                READ,
            )]);
            let eye = [2567., -1691., 85.];
            let view = |heading: f32, [x, y, z]: [f32; 3], forward_sign: f32| -> Matrix {
                let (s, c) = heading.sin_cos();
                [
                    [c, 0., -s * forward_sign, 0.],
                    [s, 0., c * forward_sign, 0.],
                    [0., 1., 0., 0.],
                    [-x * c - y * s, -z, (x * s - y * c) * forward_sign, 1.],
                ]
            };
            let title_projection = [
                [0.766, 0., 0., 0.],
                [0., 1.83, 0., 0.],
                [0., 0., 0.0001, -1.],
                [0., 0., 0.1, 0.],
            ];
            let mut feature = Feature::create(&ngx, &list, size).expect("Latewarp creation");
            if full_resolution {
                const WARMUP: u32 = 4;
                const SAMPLES: u32 = 16;
                let output = output();
                let projection = positive_view_z(title_projection);
                let source = view(0., [0.0; 3], 1.0);
                let queries =
                    crate::cardzones::Stamps::new(&device, 2 * (WARMUP + SAMPLES)).unwrap();
                for i in 0..WARMUP + SAMPLES {
                    let target = view(-0.005 * (1 + i % 4) as f32, [0.0; 3], 1.0);
                    queries.mark(&list, 2 * i);
                    feature
                        .evaluate(
                            &ngx,
                            &list,
                            &Inputs {
                                colour: &colour,
                                depth: &depth.output,
                                output: &output,
                                size,
                                depth_size,
                                inverted: true,
                                source: &source,
                                target: &target,
                                projection: &projection,
                            },
                        )
                        .expect("Latewarp evaluation");
                    queries.mark(&list, 2 * i + 1);
                    queries.resolve_pair(&list, 2 * i);
                    list.ResourceBarrier(&[transition(&output, WRITE, SHOW)]);
                    list.ResourceBarrier(&[transition(&output, SHOW, WRITE)]);
                }
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                queue.Signal(&fence, 1).unwrap();
                let until = Instant::now() + Duration::from_secs(2);
                while fence.GetCompletedValue() == 0 && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if fence.GetCompletedValue() == 0 {
                    std::mem::forget((
                        feature,
                        colour,
                        depth,
                        depth_inputs,
                        output,
                        queries,
                        rtv,
                        list,
                        alloc,
                        queue,
                        device,
                    ));
                    panic!("GPU did not finish the Latewarp benchmark in two seconds");
                }
                device.GetDeviceRemovedReason().expect("device stayed live");
                let frequency = queue.GetTimestampFrequency().unwrap();
                let mut times: Vec<f64> = (WARMUP..WARMUP + SAMPLES)
                    .map(|i| {
                        let [start, end] = queries.read_pair(2 * i);
                        assert!(end > start, "invalid GPU timestamp pair");
                        (end - start) as f64 * 1000.0 / frequency as f64
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                let mid = times.len() / 2;
                let median = (times[mid - 1] + times[mid]) / 2.0;
                let mean = times.iter().sum::<f64>() / SAMPLES as f64;
                let p95 = times[(95 * times.len()).div_ceil(100) - 1];
                eprintln!(
                    "Latewarp GPU cost {size:?}, depth {depth_size:?}, {WARMUP} warmups, {SAMPLES} samples"
                );
                eprintln!(
                    "per evaluation ms: median={median:.4} mean={mean:.4} p95={p95:.4} min={:.4} max={:.4}",
                    times[0],
                    times[times.len() - 1]
                );
                eprintln!(
                    "FG 4x at full warp coverage: {:.4} GPU ms per rendered frame (4 evaluations)",
                    4.0 * mean
                );
                return;
            }
            let outputs = [
                ("legacy view pair, identity", eye, -1.0, 0.0),
                ("legacy view pair, yaw", eye, -1.0, -0.03),
                ("camera-relative view pair, identity", [0.0; 3], 1.0, 0.0),
                ("camera-relative view pair, yaw", [0.0; 3], 1.0, -0.03),
            ]
            .map(|(label, at, sign, angle)| {
                let output = output();
                let projection = if sign > 0.0 {
                    positive_view_z(title_projection)
                } else {
                    title_projection
                };
                feature
                    .evaluate(
                        &ngx,
                        &list,
                        &Inputs {
                            colour: &colour,
                            depth: &depth.output,
                            output: &output,
                            size,
                            depth_size,
                            inverted: true,
                            source: &view(0., at, sign),
                            target: &view(angle, at, sign),
                            projection: &projection,
                        },
                    )
                    .expect("Latewarp evaluation");
                list.ResourceBarrier(&[transition(
                    &output,
                    WRITE,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                let read = crate::capture::read_back(&device, &list, &output).unwrap();
                (label, output, read, angle)
            });
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while fence.GetCompletedValue() == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if fence.GetCompletedValue() == 0 {
                std::mem::forget(feature);
                std::mem::forget((
                    colour,
                    depth,
                    depth_inputs,
                    outputs,
                    rtv,
                    list,
                    alloc,
                    queue,
                    device,
                ));
                panic!("GPU did not finish the dummy frame in two seconds");
            }
            device.GetDeviceRemovedReason().expect("device stayed live");
            for (label, _, (buffer, footprint), angle) in outputs {
                let mut data = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut data)).unwrap();
                let pitch = footprint.Footprint.RowPitch as usize;
                let data = data.cast::<u8>().add(footprint.Offset as usize);
                let mut red = 0.0;
                let mut sum = [0.0; 2];
                let mut differing_pixels = 0;
                for y in 0..size[1] as usize {
                    for x in 0..size[0] as usize {
                        let sample = *data.add(y * pitch + 4 * x);
                        let inside = (152..192).contains(&x) && (52..92).contains(&y);
                        differing_pixels += u32::from(sample != if inside { 255 } else { 0 });
                        let value = f64::from(sample) / 255.0;
                        sum[0] += (x as f64 + 0.5) * value;
                        sum[1] += (y as f64 + 0.5) * value;
                        red += value;
                    }
                }
                buffer.Unmap(0, None);
                let centre = sum.map(|v| v / red);
                eprintln!("{label}: red area {red:.2}, centre {centre:?}");
                assert!(red > 1500.0, "{label}: marker lost");
                if angle == 0.0 {
                    assert_eq!(
                        differing_pixels, 0,
                        "{label}: identity changed the red channel"
                    );
                } else {
                    let expected_x =
                        172.0 * (1.0 + f64::from(title_projection[0][0] * angle.tan()));
                    assert!((centre[0] - expected_x).abs() < 1.0, "{label}: wrong yaw");
                    assert!((centre[1] - 72.0).abs() < 1.0, "{label}: vertical shift");
                }
            }
        }
    }
}
