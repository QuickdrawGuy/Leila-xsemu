use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek};
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::OpenOptionsExt,
    io::AsRawHandle,
};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows_sys::Win32::Security::{Cryptography::*, WinTrust::*};
use windows_sys::Win32::System::{LibraryLoader::*, Registry::*};

const DLL: &str = "nvngx_latewarp.dll";
const FINALS_RUNTIME: &str = r"steamapps\common\THE FINALS\Engine\Plugins\Runtime\Nvidia\StreamlineCore\Binaries\ThirdParty\Win64\nvngx_latewarp.dll";
const SHA256: &str = "4CD075C1602458F731480DB39C8C84965FB15C36E77C5ECC3304A6C199A893D2";

pub(super) struct Runtime {
    pub(super) path: PathBuf,
    _file: File,
    _module: usize,
}

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

pub(super) fn ready() -> bool {
    RUNTIME.get().is_some_and(Result::is_ok)
}

pub(super) fn status() -> Option<&'static str> {
    RUNTIME
        .get()
        .and_then(|r| r.as_ref().err().map(String::as_str))
}

pub(super) fn found() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    ready()
        || *FOUND.get_or_init(|| {
            let explicit = std::env::var_os("LEILA_FRAMEWARP_DLL");
            let folder = |var: &str| std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from);
            let (model, streamline) = (folder("LEILA_DLSS_PATH"), folder("LEILA_STREAMLINE_DIR"));
            select(explicit.as_deref(), model.as_deref(), streamline.as_deref(), steam_candidate).is_ok_and(|p| p.is_file())
        })
}

pub(super) fn get(model: Option<&Path>) -> Result<&'static Runtime, &'static str> {
    RUNTIME
        .get_or_init(|| {
            let explicit = std::env::var_os("LEILA_FRAMEWARP_DLL");
            let streamline = std::env::var_os("LEILA_STREAMLINE_DIR").map(PathBuf::from);
            let path = select(
                explicit.as_deref(),
                model,
                streamline.as_deref(),
                steam_candidate,
            )?;
            load(&path)
                .inspect_err(|reason| tracing::warn!(%reason, "NVIDIA Frame Warp unavailable"))
        })
        .as_ref()
        .map_err(String::as_str)
}

fn select(
    explicit: Option<&OsStr>,
    model: Option<&Path>,
    streamline: Option<&Path>,
    steam: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf, String> {
    if let Some(path) = explicit.filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    model
        .into_iter()
        .chain(streamline)
        .map(|p| p.join(DLL))
        .find(|p| p.is_file())
        .or_else(steam)
        .ok_or_else(|| {
            format!("Install THE FINALS in Steam or set LEILA_FRAMEWARP_DLL to its {DLL}.")
        })
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn steam_dir(hive: HKEY, key: &str, name: &str) -> Option<PathBuf> {
    let key = wide(OsStr::new(key));
    let name = wide(OsStr::new(name));
    let mut buffer = [0u16; 4096];
    let mut bytes = size_of_val(&buffer) as u32;
    let result = unsafe {
        RegGetValueW(
            hive,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    (result == 0).then(|| {
        PathBuf::from(OsString::from_wide(
            &buffer[..buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len())],
        ))
    })
}

fn steam_candidate() -> Option<PathBuf> {
    let roots = [
        steam_dir(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
        steam_dir(
            HKEY_LOCAL_MACHINE,
            r"Software\WOW6432Node\Valve\Steam",
            "InstallPath",
        ),
        std::env::var_os("ProgramFiles(x86)").map(|d| PathBuf::from(d).join("Steam")),
    ];
    for root in roots.into_iter().flatten().filter(|p| p.is_absolute()) {
        let default = root.join(FINALS_RUNTIME);
        if default.is_file() {
            return Some(default);
        }
        let Ok(file) = File::open(root.join(r"steamapps\libraryfolders.vdf")) else {
            continue;
        };
        let mut vdf = String::new();
        if file.take(1024 * 1024).read_to_string(&mut vdf).is_ok() {
            if let Some(path) = library_paths(&vdf)
                .into_iter()
                .map(|p| p.join(FINALS_RUNTIME))
                .find(|p| p.is_file())
            {
                return Some(path);
            }
        }
    }
    None
}

fn library_paths(vdf: &str) -> Vec<PathBuf> {
    let mut chars = vdf.chars().peekable();
    let mut depth = 0usize;
    let mut path_value = false;
    let mut key = true;
    let mut paths = Vec::new();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '{' => {
                depth += 1;
                key = true;
                path_value = false;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                key = true;
                path_value = false;
            }
            '"' => {
                let mut word = String::new();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('\\' | '"')) => {
                            word.push(chars.next().unwrap())
                        }
                        Some(c) => word.push(c),
                        None => return paths,
                    }
                }
                if path_value {
                    let path = PathBuf::from(word);
                    if path.is_absolute() {
                        paths.push(path);
                    }
                    path_value = false;
                } else {
                    path_value = depth == 2 && key && word.eq_ignore_ascii_case("path");
                }
                key = !key;
            }
            _ => {}
        }
    }
    paths
}

fn verify_publisher(path: &[u16], file: &File) -> Result<(), String> {
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: path.as_ptr(),
        hFile: file.as_raw_handle(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    unsafe {
        let code = WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast());
        let signer = if code == 0 {
            publisher_from_state(data.hWVTStateData)
        } else {
            None
        };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast());
        if code != 0 {
            Err(format!(
                "invalid Authenticode signature (0x{:08X})",
                code as u32
            ))
        } else if signer.as_deref() != Some("NVIDIA Corporation") {
            Err(format!(
                "expected the NVIDIA Corporation publisher, got {signer:?}"
            ))
        } else {
            Ok(())
        }
    }
}

unsafe fn publisher_from_state(state: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    unsafe {
        let data = WTHelperProvDataFromStateData(state).as_mut()?;
        let signer = WTHelperGetProvSignerFromChain(data, 0, 0, 0).as_mut()?;
        let cert = WTHelperGetProvCertFromChain(signer, 0).as_ref()?;
        let mut cn = [0u16; 256];
        let count = CertGetNameStringW(
            cert.pCert,
            CERT_NAME_ATTR_TYPE,
            0,
            c"2.5.4.3".as_ptr().cast(),
            cn.as_mut_ptr(),
            cn.len() as u32,
        );
        (count > 1 && count as usize <= cn.len())
            .then(|| String::from_utf16_lossy(&cn[..count as usize - 1]))
    }
}

fn hash(mut file: &File) -> Result<String, String> {
    file.rewind().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(16 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let algorithm = wide(OsStr::new("SHA256"));
    let mut digest = [0u8; 32];
    let mut len = digest.len() as u32;
    let ok = unsafe {
        CryptHashCertificate2(
            algorithm.as_ptr(),
            0,
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as u32,
            digest.as_mut_ptr(),
            &mut len,
        )
    };
    if ok == 0 || len != 32 {
        return Err("could not hash Latewarp runtime".into());
    }
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut hex, "{b:02X}");
    }
    Ok(hex)
}

fn load(chosen: &Path) -> Result<Runtime, String> {
    let path = chosen
        .canonicalize()
        .map_err(|e| format!("{}: {e}", chosen.display()))?;
    if !path
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|s| s.eq_ignore_ascii_case(DLL))
    {
        return Err(format!("expected a file named {DLL}"));
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .map_err(|e| e.to_string())?;
    let full = wide(path.as_os_str());
    verify_publisher(&full, &file)?;
    let actual = hash(&file)?;
    if actual != SHA256 {
        return Err(format!(
            "signed Latewarp build has an untested ABI (SHA-256 {actual})"
        ));
    }
    let name = wide(OsStr::new(DLL));
    let module = unsafe {
        let loaded = GetModuleHandleW(name.as_ptr());
        if !loaded.is_null() && !is_module_at(loaded, &path) {
            return Err("a different Latewarp DLL is already loaded".into());
        }
        let module = LoadLibraryExW(
            full.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return Err(format!(
                "could not load {} ({})",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        module
    };
    tracing::info!(path = %path.display(), sha256 = %actual, signer = "NVIDIA Corporation", "NVIDIA Frame Warp runtime verified");
    Ok(Runtime {
        path,
        _file: file,
        _module: module as usize,
    })
}

unsafe fn is_module_at(module: windows_sys::Win32::Foundation::HMODULE, expected: &Path) -> bool {
    let mut buf = [0u16; 32768];
    let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    n > 0
        && n < buf.len()
        && PathBuf::from(OsString::from_wide(&buf[..n]))
            .canonicalize()
            .is_ok_and(|p| p == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_runtime_wins_even_if_missing() {
        let p = select(
            Some(OsStr::new(r"D:\test\nvngx_latewarp.dll")),
            None,
            None,
            || panic!("Steam was checked"),
        )
        .unwrap();
        assert_eq!(p, PathBuf::from(r"D:\test\nvngx_latewarp.dll"));
    }

    #[test]
    fn vdf_finds_only_absolute_library_paths() {
        let vdf = r#"
"libraryfolders" {
    // "path" "Z:\\bogus"
    "0" { "path" "D:\\Steam Library" "apps" { "path" "Z:\\bogus" } }
    "1" { "path" "relative" }
    "2" { "path" "E:\\More Games" }
}"#;
        assert_eq!(
            library_paths(vdf),
            [
                PathBuf::from(r"D:\Steam Library"),
                PathBuf::from(r"E:\More Games")
            ]
        );
    }
}
