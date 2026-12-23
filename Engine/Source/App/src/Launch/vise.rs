use std::path::{Path, PathBuf};

pub fn wanted() -> bool {
    leila_core::switch::on("LEILA_VISE")
}

fn folder() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let dir = std::env::var_os("LEILA_VISE_DIR");
    folder_in(exe.as_deref(), dir.as_deref())
}

fn folder_in(exe: Option<&Path>, dir: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if let Some(dir) = dir.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    exe?.parent().map(|bin| bin.join("vise"))
}

pub fn start() {
    if !wanted() {
        return;
    }
    let Some(dir) = folder() else {
        tracing::warn!("VISE: no folder for it (the program's own folder unknown); not started");
        println!("vise           not started: no folder for it");
        return;
    };
    match start_in(&dir) {
        Ok(()) => {
            tracing::info!(
                folder = %dir.display(),
                "VISE: started (game build 1.0.2.1 only; its own menu key opens its menu; its log is vise.log there)"
            );
            leila_core::say!("vise           started from {} (its menu opens with its own key; see vise.log there)", dir.display());
            report_later();
        }
        Err(why) => {
            tracing::warn!(folder = %dir.display(), "VISE: not started: {why}");
            leila_core::say!("vise           not started: {why}");
        }
    }
}

fn proxy_beside_program() -> Option<PathBuf> {
    let bin = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let proxy = bin.join("xinput1_4.dll");
    proxy.is_file().then_some(proxy)
}

#[cfg(windows)]
mod sys {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
        LoadLibraryExW,
    };

    pub fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn load(path: &Path) -> Result<HMODULE, String> {
        let w = wide(path);
        let m = unsafe {
            LoadLibraryExW(
                w.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        };
        if m.is_null() {
            Err(format!("{} not loaded ({})", path.display(), std::io::Error::last_os_error()))
        } else {
            Ok(m)
        }
    }

    pub fn export(m: HMODULE, name: &[u8]) -> Option<usize> {
        unsafe { GetProcAddress(m, name.as_ptr()) }.map(|f| f as usize)
    }
}

type Bootstrap = unsafe extern "C" fn(*const u16) -> i32;
type GetStatus = unsafe extern "C" fn(*mut Status) -> i32;

#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct Status {
    size: u32,
    state: i32,
    loaded_plugins: u32,
    failed_plugins: u32,
    matched_image_base: u64,
    tick_count: u64,
    luau_watch_active: u32,
    reserved: u32,
}

static STATUS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

#[cfg(windows)]
fn start_in(dir: &Path) -> Result<(), String> {
    let core = dir.join("vise_core.dll");
    if !core.is_file() {
        return Err(format!(
            "no vise_core.dll in {} (put VISE's runner bundle there, or set LEILA_VISE_DIR)",
            dir.display()
        ));
    }
    if let Some(proxy) = proxy_beside_program() {
        return Err(format!(
            "{} is there (VISE's own installer's proxy, which starts VISE by itself): remove it so VISE does not run twice",
            proxy.display()
        ));
    }
    let m = sys::load(&core)?;
    let bootstrap = sys::export(m, b"vise_core_bootstrap\0")
        .ok_or("vise_core.dll has no vise_core_bootstrap (not VISE's core, or too old a VISE)")?;
    if let Some(status) = sys::export(m, b"vise_core_get_status\0") {
        let _ = STATUS.set(status);
    }
    let root = sys::wide(dir);
    let ok = unsafe { std::mem::transmute::<usize, Bootstrap>(bootstrap)(root.as_ptr()) };
    if ok == 1 {
        Ok(())
    } else {
        Err("vise_core_bootstrap failed (see vise.log in its folder)".to_owned())
    }
}

#[cfg(not(windows))]
fn start_in(_dir: &Path) -> Result<(), String> {
    Err("Windows only".to_owned())
}

fn state_name(state: i32) -> &'static str {
    match state {
        0 => "stopped",
        1 => "waiting for the game (it runs on build 1.0.2.1 only)",
        2 => "running",
        3 => "failed",
        _ => "unknown",
    }
}

fn report_later() {
    let Some(&status) = STATUS.get() else { return };
    let _ = std::thread::Builder::new().name("vise status".into()).spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(60));
        let mut s = Status { size: 24, ..Default::default() };
        let filled = unsafe { std::mem::transmute::<usize, GetStatus>(status)(&mut s) } == 1;
        if !filled {
            tracing::warn!("VISE: no status from its core");
            return;
        }
        tracing::info!(
            state = state_name(s.state),
            plugins = s.loaded_plugins,
            failed_plugins = s.failed_plugins,
            game_at = format_args!("{:#x}", s.matched_image_base),
            "VISE: 60 s in (its own log: vise.log in its folder)"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn a_non_empty_vise_dir_names_the_folder_before_the_program_s_one() {
        let exe = Path::new("Leila").join("bin").join("leila.exe");
        assert_eq!(
            folder_in(Some(&exe), Some(OsStr::new("D:/VISE"))),
            Some(PathBuf::from("D:/VISE"))
        );
    }

    #[test]
    fn unset_or_empty_vise_dir_uses_vise_beside_the_program() {
        let exe = Path::new("Leila").join("bin").join("leila.exe");
        let expected = Some(Path::new("Leila").join("bin").join("vise"));
        assert_eq!(folder_in(Some(&exe), None), expected);
        assert_eq!(folder_in(Some(&exe), Some(OsStr::new(""))), expected);
    }

    #[test]
    fn without_a_program_folder_and_a_dir_there_is_none() {
        assert_eq!(folder_in(None, None), None);
    }

    #[test]
    fn the_status_states_are_named() {
        assert_eq!(state_name(0), "stopped");
        assert!(state_name(1).starts_with("waiting for the game"));
        assert_eq!(state_name(2), "running");
        assert_eq!(state_name(3), "failed");
        assert_eq!(state_name(99), "unknown");
    }
}
