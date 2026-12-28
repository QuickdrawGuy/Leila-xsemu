use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::core::{GUID, HRESULT, Interface};

const IID_ANTI_LAG: GUID = GUID::from_u128(0x44085fbe_e839_40c5_bf38_0ebc5ab4d0a6);

#[repr(C)]
struct ApiDataV1 {
    size: u32,
    version: u32,
    mode: u32,
    control: *const u8,
    control_len: u32,
    max_fps: u32,
}
const _: () = assert!(std::mem::size_of::<ApiDataV1>() == 32);

const MODE_ON: u32 = 1;
const MODE_OFF: u32 = 2;

impl ApiDataV1 {
    fn mode(mode: u32, max_fps: u32) -> ApiDataV1 {
        ApiDataV1 {
            size: 32,
            version: 1,
            mode,
            control: std::ptr::null(),
            control_len: 0,
            max_fps,
        }
    }
}

#[repr(C)]
struct Vtbl {
    _query: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    update: unsafe extern "system" fn(this: *mut c_void, data: *mut c_void) -> HRESULT,
}

struct Api(*mut c_void);
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

impl Api {
    fn update_state(&self, mode: u32, max_fps: u32) -> HRESULT {
        let mut data = ApiDataV1::mode(mode, max_fps);
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, (&raw mut data).cast())
        }
    }

    fn insert_delay(&self) -> HRESULT {
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, std::ptr::null_mut())
        }
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).release)(self.0);
        }
    }
}

static WANTED: AtomicBool = AtomicBool::new(false);
static GIVEN: AtomicU32 = AtomicU32::new(NONE);
static GIVEN_FPS: AtomicU32 = AtomicU32::new(NONE);
static REFUSED: AtomicBool = AtomicBool::new(false);
static ASKED: AtomicBool = AtomicBool::new(false);
const NONE: u32 = u32::MAX;
static GIVING: Mutex<()> = Mutex::new(());

pub fn set(on: bool) {
    WANTED.store(on, Relaxed);
}

pub fn shown() -> bool {
    crate::host::host().is_some_and(|h| h.is_amd())
}

pub fn status() -> String {
    if !wanted() {
        return String::new();
    }
    if let Some(Err(why)) = API.get() {
        return leila_core::i18n::format("status.not_there", &[why]);
    }
    if fg_enabled() {
        return leila_core::i18n::text("status.antilag2_frame_generation").to_owned();
    }
    match API.get() {
        Some(Ok(_)) if GIVEN.load(Relaxed) == MODE_ON => String::new(),
        _ => leila_core::i18n::text("status.antilag2_next_tick").to_owned(),
    }
}

pub(crate) fn should_run(wanted: bool, fg_enabled: bool) -> bool {
    wanted && !fg_enabled
}

fn wanted() -> bool {
    WANTED.load(Relaxed)
}

fn fg_enabled() -> bool {
    crate::dlssfg::generated_each() != 0
        || (crate::slfg::live() && crate::dlssfg::asked_count() != 0)
        || crate::xefg::latency()
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn api(make: bool) -> Option<&'static Api> {
    let loaded = if make {
        API.get_or_init(|| {
            let made = crate::host::host()
                .map(|h| h.device.clone())
                .ok_or_else(|| "no host device".to_owned())
                .and_then(|device| create(&device));
            match &made {
                Ok(_) => tracing::info!("Anti-Lag 2 active"),
                Err(why) => tracing::info!("Anti-Lag 2 requested but unavailable: {why}"),
            }
            made
        })
    } else {
        API.get()?
    };
    loaded.as_ref().ok()
}

fn create(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Result<Api, String> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows::core::s;
    let host = crate::host::host().ok_or("no host device")?;
    if !host.is_amd() {
        return Err("not an AMD Radeon card".to_owned());
    }
    type Create = unsafe extern "system" fn(
        outer: *mut c_void,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT;
    let module = unsafe { GetModuleHandleA(s!("amdxc64.dll")) }
        .map_err(|_| "amdxc64.dll not loaded".to_owned())?;
    let proc = unsafe { GetProcAddress(module, s!("AmdExtD3DCreateInterface")) }
        .ok_or_else(|| "driver does not export AmdExtD3DCreateInterface".to_owned())?;
    let create_fn: Create = unsafe { std::mem::transmute(proc) };
    let mut out = std::ptr::null_mut();
    let hr = unsafe { create_fn(device.as_raw(), &IID_ANTI_LAG, &mut out) };
    if hr.is_err() || out.is_null() {
        return Err(format!("driver returned no IAmdExtAntiLagApi ({hr:?})"));
    }
    let api = Api(out);
    let max_fps = crate::frame::target_fps();
    let hr = api.update_state(MODE_ON, max_fps);
    if hr.is_err() {
        return Err(format!("driver refused Anti-Lag 2 initialization ({hr:?})"));
    }
    GIVEN.store(MODE_ON, Relaxed);
    GIVEN_FPS.store(max_fps, Relaxed);
    Ok(api)
}

pub fn tick_start() {
    if REFUSED.load(Relaxed) {
        return;
    }
    let wanted = wanted();
    if !wanted && GIVEN.load(Relaxed) != MODE_ON {
        return;
    }
    let run = should_run(wanted, fg_enabled());
    let mode = if run { MODE_ON } else { MODE_OFF };
    let max_fps = if run { crate::frame::target_fps() } else { 0 };
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let given = GIVEN.load(Relaxed);
    if !run && given != MODE_ON {
        return;
    }
    let Some(api) = api(run) else {
        return;
    };
    let given = GIVEN.load(Relaxed);
    let given_fps = GIVEN_FPS.load(Relaxed);
    let state_changed = given == NONE || given != mode || given_fps != max_fps;
    if state_changed {
        let hr = api.update_state(mode, max_fps);
        if hr.is_err() {
            REFUSED.store(true, Relaxed);
            tracing::warn!(
                ?hr,
                run,
                max_fps,
                "Anti-Lag 2: the driver refused a state update; off for this run"
            );
            return;
        }
        GIVEN.store(mode, Relaxed);
        GIVEN_FPS.store(max_fps, Relaxed);
        if given != NONE && run != (given == MODE_ON) {
            if wanted != ASKED.load(Relaxed) {
                tracing::info!("Anti-Lag 2 {}", if run { "on" } else { "off" });
            } else {
                tracing::info!(
                    "Anti-Lag 2: frame generation {}",
                    if run { "stopped, on again" } else { "started, off" }
                );
            }
        }
        if run && (given == NONE || given_fps != max_fps) {
            tracing::info!(max_fps, "Anti-Lag 2: maximum frame rate");
        }
    }
    if run {
        let hr = api.insert_delay();
        if hr.is_err() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(?hr, "Anti-Lag 2: the driver refused a tick's delay (said once)")
            });
        }
    }
    ASKED.store(wanted, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::{set, should_run, wanted};

    #[test]
    fn antilag2_starts_off_is_asked_and_yields_to_framegen() {
        assert!(!wanted());
        set(true);
        assert!(wanted());
        set(false);
        assert!(!wanted());

        assert!(!should_run(false, false));
        assert!(!should_run(false, true));
        assert!(should_run(true, false));
        assert!(!should_run(true, true));
    }
}
