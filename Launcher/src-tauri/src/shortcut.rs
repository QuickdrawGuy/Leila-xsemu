use crate::config;
use std::path::{Path, PathBuf};
use windows::core::{Interface, HSTRING};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT};

struct Com(bool);

impl Com {
    fn new() -> Com {
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn desktop() -> Option<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let path = text.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(text.0 as *const _));
        path
    }
}

fn place() -> Option<PathBuf> {
    Some(desktop()?.join(format!("Play {}.lnk", config::PRODUCT)))
}

fn write(link: &Path, exe: &Path) -> windows::core::Result<()> {
    let _com = Com::new();
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(&HSTRING::from(exe))?;
        shell.SetArguments(&HSTRING::from("--play"))?;
        shell.SetIconLocation(&HSTRING::from(exe), 0)?;
        if let Some(dir) = exe.parent() {
            shell.SetWorkingDirectory(&HSTRING::from(dir))?;
        }
        shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link), true)
    }
}

fn target(link: &Path) -> Option<PathBuf> {
    let _com = Com::new();
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        shell.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(link), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        let mut found = WIN32_FIND_DATAW::default();
        shell.GetPath(&mut buf, &mut found, 0).ok()?;
        let len = buf.iter().position(|c| *c == 0)?;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len]))).filter(|p| !p.as_os_str().is_empty())
    }
}

fn renew(link: &Path, exe: &Path) -> bool {
    link.is_file() && target(link).is_some_and(|t| matches!(t.try_exists(), Ok(false))) && write(link, exe).is_ok()
}

pub fn follow() {
    if let (Some(link), Ok(exe)) = (place(), std::env::current_exe()) {
        renew(&link, &exe);
    }
}

#[tauri::command]
pub async fn add_shortcut() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let link = place().ok_or("Windows did not say where your desktop is.")?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        write(&link, &exe).map_err(|e| format!("The shortcut could not be made. {}", e.message()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_starts_the_game_and_follows_a_new_version() {
        let dir = std::env::temp_dir().join(format!("leila-shortcut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new, link) = (dir.join("old.exe"), dir.join("new.exe"), dir.join("Play.lnk"));
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        assert!(!renew(&link, &new) && !link.exists(), "nothing is made without being asked");
        write(&link, &old).unwrap();
        let bytes = std::fs::read(&link).unwrap();
        let wanted: Vec<u8> = "--play".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(bytes.windows(wanted.len()).any(|w| w == wanted));
        assert!(target(&link).unwrap().ends_with("old.exe"));
        assert!(!renew(&link, &new), "a shortcut that works is left alone");
        std::fs::remove_file(&old).unwrap();
        assert!(renew(&link, &new) && target(&link).unwrap().ends_with("new.exe"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
