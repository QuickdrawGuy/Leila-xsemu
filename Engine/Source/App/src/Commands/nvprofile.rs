use std::ffi::c_void;

use anyhow::{Context, Result, bail};

pub const SHADER_HEAP_SETTING: u32 = 0x001A_BC0F;
pub const SHADER_DISK_CACHE_MAX_SIZE_SETTING: u32 = 0x00AC_8497;
pub const SHADER_DISK_CACHE_UNLIMITED: u32 = u32::MAX;
pub const MIN_DXCACHE_MB: u32 = 4096;
pub const MAX_DXCACHE_MB: u32 = 1_048_576;
const NVDRS_DWORD_TYPE: u32 = 0;
pub const PROFILE: &str = "Leila (shader heap)";
pub const SIZES_MB: [u32; 2] = [1024, 2048];

const UNICODE_LEN: usize = 2048;
type Unicode = [u16; UNICODE_LEN];

const OK: i32 = 0;
const SETTING_NOT_FOUND: i32 = -160;
const PROFILE_NOT_FOUND: i32 = -163;
const EXECUTABLE_NOT_FOUND: i32 = -166;
const INVALID_USER_PRIVILEGE: i32 = -137;
const ACCESS_DENIED: i32 = -175;

fn write_failed(call: &str, status: i32) -> anyhow::Error {
    if matches!(status, INVALID_USER_PRIVILEGE | ACCESS_DENIED) {
        anyhow::anyhow!(
            "{call}: the driver refused the change ({status}): run this from an administrator prompt (right-click Terminal or PowerShell, Run as administrator)"
        )
    } else {
        anyhow::anyhow!("{call} failed ({status})")
    }
}

const fn version<T>(v: u32) -> u32 {
    size_of::<T>() as u32 | (v << 16)
}

#[repr(C)]
struct Profile {
    version: u32,
    name: Unicode,
    gpu_support: u32,
    is_predefined: u32,
    num_apps: u32,
    num_settings: u32,
}

#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    app_name: Unicode,
    friendly_name: Unicode,
    launcher: Unicode,
}

#[repr(C)]
struct Setting {
    version: u32,
    name: Unicode,
    id: u32,
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: [u8; 4100],
    current: [u8; 4100],
}

const _: () = assert!(size_of::<Profile>() == 4116);
const _: () = assert!(size_of::<Application>() == 12296);
const _: () = assert!(size_of::<Setting>() == 12320);

fn unicode(s: &str) -> Box<Unicode> {
    let mut out = Box::new([0u16; UNICODE_LEN]);
    for (slot, unit) in out.iter_mut().take(UNICODE_LEN - 1).zip(s.encode_utf16()) {
        *slot = unit;
    }
    out
}

fn from_unicode(s: &Unicode) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

fn zeroed<T>() -> Box<T> {
    unsafe { Box::new(std::mem::zeroed()) }
}

pub fn bytes_of(mb: u32) -> u32 {
    mb << 20
}

pub fn parse_dxcache_mb(raw: &str) -> std::result::Result<u32, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("unlimited") {
        return Ok(SHADER_DISK_CACHE_UNLIMITED);
    }
    match trimmed.parse::<u32>() {
        Ok(mb) if (MIN_DXCACHE_MB..=MAX_DXCACHE_MB).contains(&mb) => Ok(mb),
        _ => Err(format!(
            "DXCache cap must be {MIN_DXCACHE_MB}..={MAX_DXCACHE_MB} MiB or `unlimited` (smaller values or 0 evict/disable DXCache and slow warm starts)"
        )),
    }
}

pub fn own_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "leila.exe".to_owned())
}

pub fn exe_names(own: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let candidates = std::iter::once("leila.exe")
        .chain(own)
        .chain(extra.iter().map(String::as_str));
    for name in candidates {
        let name = name.rsplit(['\\', '/']).next().unwrap_or(name).trim();
        if name.is_empty() {
            continue;
        }
        let name = if name.to_ascii_lowercase().ends_with(".exe") {
            name.to_owned()
        } else {
            format!("{name}.exe")
        };
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

fn lookup_name(exe: &str) -> Result<String> {
    use std::path::{Component, Path, Prefix};

    let mut name = exe.replace('/', "\\");
    if name.starts_with(r"\\?\") && name.split('\\').any(|part| part.ends_with(['.', ' '])) {
        bail!("stripping the verbatim path prefix would change the executable name");
    }
    let path = Path::new(&name);
    match path.components().next() {
        Some(Component::Prefix(p)) if path.is_absolute() => match p.kind() {
            Prefix::VerbatimDisk(_) => name.replace_range(..4, ""),
            Prefix::VerbatimUNC(_, _) => name.replace_range(..8, r"\\"),
            Prefix::Disk(_) | Prefix::UNC(_, _) => (),
            _ => bail!("not a DOS or UNC executable path"),
        },
        Some(Component::Normal(_)) if !name.contains(['\\', ':']) => {
            if !name.to_ascii_lowercase().ends_with(".exe") {
                name.push_str(".exe");
            }
        }
        _ => bail!("use a full executable path or a bare executable name"),
    }
    if name.contains('\0') || name.encode_utf16().count() >= UNICODE_LEN {
        bail!("executable name does not fit the driver's {UNICODE_LEN}-unit NUL-terminated string");
    }
    Ok(name)
}

pub fn own_path() -> Result<String> {
    let path = std::env::current_exe()?;
    lookup_name(path.to_str().context("executable path is not valid Unicode")?)
}

fn status_names(own: &str, extra: &[String]) -> Result<Vec<String>> {
    let mut names = vec![lookup_name(own)?];
    for exe in extra {
        let name = lookup_name(exe)?;
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    Ok(names)
}

type Session = *mut c_void;
type Handle = *mut c_void;

struct MatchedApp {
    profile: Handle,
    name: String,
}

fn effective_application(
    exe: &str,
    mut find: impl FnMut(&str) -> Result<Option<MatchedApp>>,
) -> Result<(Option<MatchedApp>, bool)> {
    let effective = find(exe)?;
    let same_profile = exe.rsplit_once('\\').is_none_or(|(_, bare)| {
        find(bare).is_ok_and(|other| other.map(|a| a.profile) == effective.as_ref().map(|a| a.profile))
    });
    Ok((effective, same_profile))
}

struct Api {
    create_session: unsafe extern "C" fn(*mut Session) -> i32,
    destroy_session: unsafe extern "C" fn(Session) -> i32,
    load_settings: unsafe extern "C" fn(Session) -> i32,
    save_settings: unsafe extern "C" fn(Session) -> i32,
    find_profile: unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32,
    create_profile: unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32,
    delete_profile: unsafe extern "C" fn(Session, Handle) -> i32,
    create_application: unsafe extern "C" fn(Session, Handle, *mut Application) -> i32,
    find_application: unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32,
    set_setting: unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32,
    get_setting: unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32,
    get_profile_info: unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32,
    get_current_global_profile: Option<unsafe extern "C" fn(Session, *mut Handle) -> i32>,
}

impl Api {
    fn load() -> Result<Self> {
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
        let module = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            bail!("nvapi64.dll is not on this PC: no NVIDIA driver, nothing to do");
        }
        let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
            .context("nvapi64.dll has no nvapi_QueryInterface")?;
        let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
        let get = |id: u32, what: &str| -> Result<*mut c_void> {
            let f = unsafe { query(id) };
            if f.is_null() {
                bail!("this NVIDIA driver does not give {what}")
            } else {
                Ok(f)
            }
        };
        let initialize = get(0x0150_E828, "NvAPI_Initialize")?;
        let status =
            unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(initialize)() };
        if status != OK {
            bail!("NvAPI_Initialize failed ({status}): no NVIDIA card in use?");
        }
        unsafe {
            Ok(Self {
                create_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Session) -> i32>(get(0x0694_D52E, "NvAPI_DRS_CreateSession")?),
                destroy_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0xDAD9_CFF8, "NvAPI_DRS_DestroySession")?),
                load_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0x375D_BD6B, "NvAPI_DRS_LoadSettings")?),
                save_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(get(0xFCBC_7E14, "NvAPI_DRS_SaveSettings")?),
                find_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32>(get(0x7E4A_9A0B, "NvAPI_DRS_FindProfileByName")?),
                create_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32>(get(0xCC17_6068, "NvAPI_DRS_CreateProfile")?),
                delete_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle) -> i32>(get(0x1709_3206, "NvAPI_DRS_DeleteProfile")?),
                create_application: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Application) -> i32>(get(0x4347_A9DE, "NvAPI_DRS_CreateApplication")?),
                find_application: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32>(get(0xEEE5_66B2, "NvAPI_DRS_FindApplicationByName")?),
                set_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32>(get(0x577D_D202, "NvAPI_DRS_SetSetting")?),
                get_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32>(get(0x73BF_8338, "NvAPI_DRS_GetSetting")?),
                get_profile_info: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32>(get(0x61CD_6FD6, "NvAPI_DRS_GetProfileInfo")?),
                get_current_global_profile: get(0x617B_FF9F, "NvAPI_DRS_GetCurrentGlobalProfile")
                    .ok()
                    .map(|f| std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Session, *mut Handle) -> i32>(f)),
            })
        }
    }
}

struct Drs {
    api: Api,
    session: Session,
}

impl Drs {
    fn open() -> Result<Self> {
        let api = Api::load()?;
        let mut session: Session = std::ptr::null_mut();
        let status = unsafe { (api.create_session)(&mut session) };
        if status != OK {
            bail!("NvAPI_DRS_CreateSession failed ({status})");
        }
        let drs = Self { api, session };
        let status = unsafe { (drs.api.load_settings)(drs.session) };
        if status != OK {
            bail!("NvAPI_DRS_LoadSettings failed ({status})");
        }
        Ok(drs)
    }

    fn find_profile(&self, name: &str) -> Result<Option<Handle>> {
        let name = unicode(name);
        let mut handle: Handle = std::ptr::null_mut();
        match unsafe { (self.api.find_profile)(self.session, name.as_ptr(), &mut handle) } {
            OK => Ok(Some(handle)),
            PROFILE_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_FindProfileByName failed ({status})"),
        }
    }

    fn application(&self, exe: &str) -> Result<Option<MatchedApp>> {
        let name = unicode(exe);
        let mut handle: Handle = std::ptr::null_mut();
        let mut app = zeroed::<Application>();
        app.version = version::<Application>(1);
        match unsafe { (self.api.find_application)(self.session, name.as_ptr(), &mut handle, &mut *app) } {
            OK => Ok(Some(MatchedApp { profile: handle, name: from_unicode(&app.app_name) })),
            EXECUTABLE_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_FindApplicationByName({exe}) failed ({status})"),
        }
    }

    fn profile_of(&self, exe: &str) -> Result<Option<(Handle, String)>> {
        self.application(exe)?.map(|a| Ok((a.profile, self.profile_name(a.profile)?))).transpose()
    }

    fn report_heap(&self, exe: &str, label: Option<&str>, cap: bool) -> Result<(Option<u32>, bool)> {
        let (app, same_profile) = effective_application(exe, |key| self.application(key))?;
        let label = label.unwrap_or_else(|| if same_profile { exe.rsplit('\\').next().unwrap_or(exe) } else { exe });
        let bytes = if let Some(app) = app {
            let name = self.profile_name(app.profile)?;
            let bytes = self.heap(app.profile)?;
            leila_core::say!(
                "{label}: profile \"{name}\", matched application \"{}\" (lookup \"{exe}\"), shader heap {}",
                app.name, describe(bytes)
            );
            if cap {
                println!("{}", cap_row(label, self.dxcache_cap(app.profile)));
            }
            bytes
        } else {
            leila_core::say!("{label}: in no profile, shader heap not set (the driver's 512 MiB); lookup \"{exe}\"");
            if cap {
                println!("{}", cap_row(label, Ok(None)));
            }
            None
        };
        if !same_profile {
            eprintln!("{label}: the basename lookup did not identify the same profile. `nv-profile --mb` uses basenames; check the application's path in NVIDIA Profile Inspector instead.");
        }
        Ok((bytes.map(heap_mib), same_profile))
    }

    fn profile_name(&self, handle: Handle) -> Result<String> {
        let mut info = zeroed::<Profile>();
        info.version = version::<Profile>(1);
        let status = unsafe { (self.api.get_profile_info)(self.session, handle, &mut *info) };
        if status != OK {
            bail!("NvAPI_DRS_GetProfileInfo failed ({status})");
        }
        Ok(from_unicode(&info.name))
    }

    fn heap(&self, profile: Handle) -> Result<Option<u32>> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        match unsafe {
            (self.api.get_setting)(self.session, profile, SHADER_HEAP_SETTING, &mut *setting)
        } {
            OK => Ok(Some(u32::from_le_bytes(
                setting.current[..4].try_into().expect("4 bytes"),
            ))),
            SETTING_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_GetSetting failed ({status})"),
        }
    }

    fn set_heap(&self, profile: Handle, bytes: u32) -> Result<()> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        setting.id = SHADER_HEAP_SETTING;
        setting.kind = 0;
        setting.current[..4].copy_from_slice(&bytes.to_le_bytes());
        let status = unsafe { (self.api.set_setting)(self.session, profile, &mut *setting) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_SetSetting", status));
        }
        Ok(())
    }

    fn global_profile(&self) -> Result<Handle> {
        let get = self.api.get_current_global_profile.context("this NVIDIA driver does not give NvAPI_DRS_GetCurrentGlobalProfile")?;
        let mut handle: Handle = std::ptr::null_mut();
        match unsafe { get(self.session, &mut handle) } {
            OK => Ok(handle),
            status => bail!("NvAPI_DRS_GetCurrentGlobalProfile failed ({status})"),
        }
    }

    fn dxcache_cap(&self, profile: Handle) -> Result<Option<u32>> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        match unsafe {
            (self.api.get_setting)(self.session, profile, SHADER_DISK_CACHE_MAX_SIZE_SETTING, &mut *setting)
        } {
            OK if setting.kind != NVDRS_DWORD_TYPE => {
                bail!("the shader disk cache cap (0x{SHADER_DISK_CACHE_MAX_SIZE_SETTING:08X}) has type {}, not a DWORD", setting.kind)
            }
            OK => Ok(Some(u32::from_le_bytes(setting.current[..4].try_into().expect("4 bytes")))),
            SETTING_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_GetSetting(shader disk cache cap) failed ({status})"),
        }
    }

    fn set_dxcache_cap(&self, profile: Handle, mb: u32) -> Result<()> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        setting.id = SHADER_DISK_CACHE_MAX_SIZE_SETTING;
        setting.kind = NVDRS_DWORD_TYPE;
        setting.current[..4].copy_from_slice(&mb.to_le_bytes());
        let status = unsafe { (self.api.set_setting)(self.session, profile, &mut *setting) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_SetSetting", status));
        }
        Ok(())
    }

    fn create_profile(&self, name: &str) -> Result<Handle> {
        let mut profile = zeroed::<Profile>();
        profile.version = version::<Profile>(1);
        profile.name = *unicode(name);
        let mut handle: Handle = std::ptr::null_mut();
        let status = unsafe { (self.api.create_profile)(self.session, &mut *profile, &mut handle) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_CreateProfile", status));
        }
        Ok(handle)
    }

    fn add_app(&self, profile: Handle, exe: &str) -> Result<()> {
        let mut app = zeroed::<Application>();
        app.version = version::<Application>(1);
        app.app_name = *unicode(exe);
        app.friendly_name = *unicode(exe);
        let status = unsafe { (self.api.create_application)(self.session, profile, &mut *app) };
        if status != OK {
            let call = format!("NvAPI_DRS_CreateApplication({exe})");
            return Err(write_failed(&call, status));
        }
        Ok(())
    }

    fn delete_profile(&self, profile: Handle) -> Result<()> {
        let status = unsafe { (self.api.delete_profile)(self.session, profile) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_DeleteProfile", status));
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        match unsafe { (self.api.save_settings)(self.session) } {
            OK => Ok(()),
            status => Err(write_failed("NvAPI_DRS_SaveSettings", status)),
        }
    }
}

impl Drop for Drs {
    fn drop(&mut self) {
        unsafe { (self.api.destroy_session)(self.session) };
    }
}

fn heap_mib(bytes: u32) -> u32 {
    (((bytes as u64) + (1 << 19)) >> 20) as u32
}

fn describe(value: Option<u32>) -> String {
    match value {
        Some(bytes) if bytes % (1 << 20) == 0 => {
            format!("{} MiB (0x{bytes:08X})", bytes >> 20)
        }
        Some(bytes) => {
            let mib = bytes as f64 / (1u64 << 20) as f64;
            let text = format!("{mib:.2}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned();
            format!("{text} MiB (0x{bytes:08X})")
        }
        None => "not set (the driver's 512 MiB)".to_owned(),
    }
}

fn describe_dxcache_cap(value: Option<u32>, is_global: bool) -> String {
    match value {
        None if is_global => "not set (driver default)".to_owned(),
        None => "not set (inherits global/driver default)".to_owned(),
        Some(SHADER_DISK_CACHE_UNLIMITED) => "Unlimited (0xFFFFFFFF)".to_owned(),
        Some(0) => "Disabled (0 MiB)".to_owned(),
        Some(mb) => format!("{mb} MiB (0x{mb:08X})"),
    }
}

fn global_cap_row(read: Result<Option<u32>>) -> String {
    match read {
        Ok(cap) => format!("global NVIDIA shader disk cache: cap {}", describe_dxcache_cap(cap, true)),
        Err(error) => format!("global NVIDIA shader disk cache: could not be read ({error})"),
    }
}

fn cap_row(label: &str, read: Result<Option<u32>>) -> String {
    match read {
        Ok(cap) => format!("{label}: shader disk cache cap {}", describe_dxcache_cap(cap, false)),
        Err(error) => format!("{label}: shader disk cache cap could not be read ({error})"),
    }
}

pub fn status(extra: &[String]) -> Result<()> {
    let names = status_names(&own_path()?, extra)?;
    let drs = Drs::open()?;
    println!("{}", global_cap_row(drs.global_profile().and_then(|global| drs.dxcache_cap(global))));
    for exe in names {
        drs.report_heap(&exe, None, true)?;
    }
    Ok(())
}

pub fn startup_heap(exe: Result<String>) -> Option<(Option<u32>, bool)> {
    let drs = Drs::open().ok()?;
    match exe.and_then(|key| drs.report_heap(&key, Some("nvidia         effective application"), false)) {
        Ok(read) => Some(read),
        Err(error) => {
            eprintln!("nvidia         effective shader heap unknown: {error}");
            None
        }
    }
}

pub fn install(mb: Option<u32>, dxcache_mb: Option<u32>, exes: &[String]) -> Result<()> {
    if let Some(mb) = mb
        && !SIZES_MB.contains(&mb)
    {
        bail!("--mb {mb}: use 1024 or 2048");
    }
    if let Some(cap) = dxcache_mb
        && cap != SHADER_DISK_CACHE_UNLIMITED
        && !(MIN_DXCACHE_MB..=MAX_DXCACHE_MB).contains(&cap)
    {
        bail!("--dxcache-mb {cap}: use {MIN_DXCACHE_MB}..={MAX_DXCACHE_MB} or `unlimited`");
    }
    if mb.is_none() && dxcache_mb.is_none() {
        bail!("nothing to set: give --mb and/or --dxcache-mb");
    }
    let drs = Drs::open()?;
    let set = |profile: Handle| -> Result<()> {
        if let Some(mb) = mb {
            drs.set_heap(profile, bytes_of(mb))?;
        }
        if let Some(cap) = dxcache_mb {
            drs.set_dxcache_cap(profile, cap)?;
        }
        Ok(())
    };
    let ours = match drs.find_profile(PROFILE)? {
        Some(handle) => handle,
        None => drs.create_profile(PROFILE)?,
    };
    set(ours)?;
    for exe in exes {
        match drs.profile_of(exe)? {
            Some((_, name)) if name == PROFILE => println!("{exe}: already in \"{PROFILE}\""),
            Some((handle, name)) => {
                set(handle)?;
                println!(
                    "{exe}: is in the profile \"{name}\"; the {} set there (remove will not undo that one)",
                    what_is_set(mb.is_some(), dxcache_mb.is_some())
                );
            }
            None => {
                drs.add_app(ours, exe)?;
                println!("{exe}: added to \"{PROFILE}\"");
            }
        }
    }
    drs.save()?;
    if let Some(mb) = mb {
        println!(
            "shader heap set to {mb} MiB. Start the game again for it to apply; `leila nv-profile --remove` takes it away."
        );
    }
    if let Some(cap) = dxcache_mb {
        println!(
            "shader disk cache cap set to {}. Start the game again for it to apply; `leila nv-profile --remove` takes it away.",
            describe_dxcache_cap(Some(cap), false)
        );
    }
    Ok(())
}

fn what_is_set(heap: bool, cap: bool) -> &'static str {
    match (heap, cap) {
        (true, true) => "shader heap and the shader disk cache cap are",
        (false, true) => "shader disk cache cap is",
        _ => "shader heap is",
    }
}

pub fn remove() -> Result<()> {
    let drs = Drs::open()?;
    match drs.find_profile(PROFILE)? {
        Some(handle) => {
            drs.delete_profile(handle)?;
            drs.save()?;
            println!(
                "removed the profile \"{PROFILE}\"; the driver's own settings apply again"
            );
        }
        None => println!("there is no profile \"{PROFILE}\": nothing to remove"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_distinguishes_two_installations_from_the_bare_name() {
        let own = r"C:\Games\leila.exe";
        let extra = [r"D:\Games\leila.exe".to_owned(), "leila.exe".to_owned()];
        assert_eq!(status_names(own, &extra).unwrap(), [own, r"D:\Games\leila.exe", "leila.exe"]);
        assert_eq!(exe_names(Some(own), &extra), ["leila.exe"]);
    }

    #[test]
    fn driver_keys_use_dos_and_unc_paths_without_verbatim_prefixes() {
        for (input, expected) in [
            (r"\\?\C:\Games ü\leila.exe", r"C:\Games ü\leila.exe"),
            ("C:/Games ü/leila.exe", r"C:\Games ü\leila.exe"),
            (r"\\?\UNC\server\share\leila.exe", r"\\server\share\leila.exe"),
            ("//server/share/leila.exe", r"\\server\share\leila.exe"),
            ("runner", "runner.exe"),
        ] {
            assert_eq!(lookup_name(input).unwrap(), expected);
        }
        for invalid in [r"C:leila.exe", r"\Games\leila.exe", r"\\.\pipe\leila", r"\\?\GLOBALROOT\Device\leila", r"\\?\C:\Games.\leila.exe", "foo\0bar.exe"] {
            assert!(lookup_name(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn a_driver_key_needs_room_for_its_utf16_terminator() {
        let fits = format!("C:\\{}🦀.exe", "a".repeat(2038));
        assert_eq!(lookup_name(&fits).unwrap(), fits);
        assert!(lookup_name(&format!("{fits}x")).is_err());
    }

    #[test]
    fn describe_keeps_whole_mib_reports_byte_identical() {
        assert_eq!(describe(Some(1024 << 20)), "1024 MiB (0x40000000)");
        assert_eq!(describe(Some(2048 << 20)), "2048 MiB (0x80000000)");
        assert_eq!(describe(None), "not set (the driver's 512 MiB)");
    }

    #[test]
    fn describe_shows_a_fractional_heap_exactly() {
        assert_eq!(describe(Some(1_835_008)), "1.75 MiB (0x001C0000)");
        assert_eq!(describe(Some(1_835_009)), "1.75 MiB (0x001C0001)");
        assert_eq!(heap_mib(1_835_008), 2);
        assert_eq!(heap_mib(1024 << 20), 1024);
        assert_eq!(heap_mib(2048 << 20), 2048);
    }

    #[test]
    fn the_effective_match_is_not_replaced_by_the_install_targets_match() {
        let path = r"C:\Games\leila.exe";
        let app = |id, name: &str| MatchedApp { profile: std::ptr::without_provenance_mut(id), name: name.to_owned() };
        for (actual, bare, same) in [(1, 2, false), (2, 1, false), (1, 1, true), (0, 1, false), (1, 0, false), (0, 0, true)] {
            let (found, can_install) = effective_application(path, |key| {
                let id = if key == path { actual } else { assert_eq!(key, "leila.exe"); bare };
                Ok((id != 0).then(|| app(id, key)))
            }).unwrap();
            assert_eq!(found.as_ref().map(|a| a.name.as_str()), (actual != 0).then_some(path));
            assert_eq!(can_install, same);
        }
        let (found, can_install) = effective_application(path, |key| {
            if key == path { Ok(Some(app(1, path))) } else { bail!("ambiguous basename") }
        }).unwrap();
        assert_eq!(found.unwrap().name, path);
        assert!(!can_install);
        assert!(effective_application(path, |_| bail!("effective lookup failed")).is_err());
    }

    #[test]
    fn dxcache_mb_parser_accepts_unlimited_and_bounded_values() {
        assert_eq!(parse_dxcache_mb("unlimited").unwrap(), SHADER_DISK_CACHE_UNLIMITED);
        assert_eq!(parse_dxcache_mb("  UNLIMITED ").unwrap(), SHADER_DISK_CACHE_UNLIMITED);
        assert_eq!(parse_dxcache_mb("4096").unwrap(), 4096);
        assert_eq!(parse_dxcache_mb("16384").unwrap(), 16384);
        assert_eq!(parse_dxcache_mb("1048576").unwrap(), 1_048_576);
        for invalid in ["", "0", "1024", "4095", "1048577", "-1", "4096MB", "unlimitedx"] {
            assert!(parse_dxcache_mb(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn dxcache_cap_rows_are_stable_and_never_name_the_shader_heap() {
        assert_eq!(global_cap_row(Ok(None)), "global NVIDIA shader disk cache: cap not set (driver default)");
        assert_eq!(global_cap_row(Ok(Some(4096))), "global NVIDIA shader disk cache: cap 4096 MiB (0x00001000)");
        assert_eq!(global_cap_row(Ok(Some(0))), "global NVIDIA shader disk cache: cap Disabled (0 MiB)");
        assert_eq!(
            global_cap_row(Ok(Some(SHADER_DISK_CACHE_UNLIMITED))),
            "global NVIDIA shader disk cache: cap Unlimited (0xFFFFFFFF)"
        );
        assert_eq!(
            global_cap_row(Err(anyhow::anyhow!("NvAPI_DRS_GetCurrentGlobalProfile failed (-3)"))),
            "global NVIDIA shader disk cache: could not be read (NvAPI_DRS_GetCurrentGlobalProfile failed (-3))"
        );
        assert_eq!(cap_row("leila.exe", Ok(None)), "leila.exe: shader disk cache cap not set (inherits global/driver default)");
        assert_eq!(cap_row("leila.exe", Ok(Some(16384))), "leila.exe: shader disk cache cap 16384 MiB (0x00004000)");
        assert_eq!(cap_row("leila.exe", Ok(Some(SHADER_DISK_CACHE_UNLIMITED))), "leila.exe: shader disk cache cap Unlimited (0xFFFFFFFF)");
        assert_eq!(
            cap_row("leila.exe", Err(anyhow::anyhow!("x"))),
            "leila.exe: shader disk cache cap could not be read (x)"
        );
        for row in [
            global_cap_row(Ok(None)),
            global_cap_row(Ok(Some(16384))),
            cap_row("leila.exe", Ok(None)),
            cap_row("leila.exe", Ok(Some(16384))),
        ] {
            assert!(!row.contains("shader heap"), "{row}");
        }
    }

    #[test]
    fn a_foreign_profile_row_names_what_was_set_there() {
        assert_eq!(what_is_set(true, false), "shader heap is");
        assert_eq!(what_is_set(false, true), "shader disk cache cap is");
        assert_eq!(what_is_set(true, true), "shader heap and the shader disk cache cap are");
    }

    #[test]
    fn a_refused_save_asks_for_an_administrator_prompt_too() {
        let denied = write_failed("NvAPI_DRS_SaveSettings", ACCESS_DENIED).to_string();
        assert!(denied.contains("administrator prompt"), "{denied}");
    }

    #[test]
    fn a_refused_write_asks_for_an_administrator_prompt() {
        let refused = write_failed("NvAPI_DRS_SetSetting", INVALID_USER_PRIVILEGE).to_string();
        assert!(refused.contains("administrator prompt"), "{refused}");
        assert!(refused.starts_with("NvAPI_DRS_SetSetting"), "{refused}");
        let other = write_failed("NvAPI_DRS_SetSetting", SETTING_NOT_FOUND).to_string();
        assert_eq!(other, "NvAPI_DRS_SetSetting failed (-160)");
    }
}
