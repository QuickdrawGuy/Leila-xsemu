use leila_pe::ImportSymbol;

#[derive(Debug, Clone)]
pub struct HostPolicy {
    pub allow: Vec<String>,
}

impl Default for HostPolicy {
    fn default() -> Self {
        let allow = [
            "api-ms-win-core-*",
            "api-ms-win-eventing-*",
            "api-ms-win-security-*",
            "api-ms-win-crt-*",
            "kernel32.dll",
            "kernelbase.dll",
            "ntdll.dll",
            "ucrtbase.dll",
            "vcruntime140*",
            "msvcp140*",
            "ws2_32.dll",
            "bcrypt.dll",
            "crypt32.dll",
            "ncrypt.dll",
            "winhttp.dll",
            "sspicli.dll",
            "cabinet.dll",
            "avrt.dll",
            "ext-ms-win-rtcore-ntuser-*",
            "api-ms-win-shcore-*",
            "msvcp_win.dll",
            "ole32.dll",
            "advapi32.dll",
            "iphlpapi.dll",
            "dbghelp.dll",
            "xaudio2_9.dll",
            "mfplat.dll",
            "mfreadwrite.dll",
        ];
        HostPolicy {
            allow: allow.iter().map(|s| s.to_string()).collect(),
        }
    }
}

pub(crate) fn is_bare_dll_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains(['\\', '/', ':', '\0'])
        && !name.contains("..")
}

impl HostPolicy {
    pub fn none() -> Self {
        HostPolicy { allow: Vec::new() }
    }

    pub fn allows(&self, dll: &str) -> bool {
        if !is_bare_dll_name(dll) {
            return false;
        }
        let dll = dll.to_ascii_lowercase();
        self.allow
            .iter()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => dll.starts_with(prefix),
                None => dll == *pattern,
            })
    }

    pub(crate) fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Option<usize> {
        if !self.allows(dll) {
            return None;
        }
        imp::resolve(dll, symbol)
    }
}

pub(crate) fn function(dll: &str, name: &str) -> Option<usize> {
    let name = ImportSymbol::Name {
        hint: 0,
        name: name.into(),
    };
    imp::resolve(dll, &name)
}

pub(crate) fn load_system_library(
    dll: &str,
    file: *mut std::ffi::c_void,
    flags: u32,
) -> *mut std::ffi::c_void {
    imp::load_system_library(dll, file, flags)
}

mod imp {
    use std::collections::HashMap;
    use std::ffi::{CString, c_void};
    use std::sync::{LazyLock, Mutex};

    use leila_pe::ImportSymbol;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LOAD_LIBRARY_SEARCH_USER_DIRS, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };

    const UNSAFE_SEARCH_FLAGS: u32 = LOAD_WITH_ALTERED_SEARCH_PATH
        | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
        | LOAD_LIBRARY_SEARCH_APPLICATION_DIR
        | LOAD_LIBRARY_SEARCH_USER_DIRS
        | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;

    static MODULES: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

    pub(super) fn load_system_library(
        dll: &str,
        file: *mut c_void,
        flags: u32,
    ) -> *mut c_void {
        if !super::is_bare_dll_name(dll) {
            return std::ptr::null_mut();
        }
        let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        let flags = (flags & !UNSAFE_SEARCH_FLAGS) | LOAD_LIBRARY_SEARCH_SYSTEM32;
        unsafe { LoadLibraryExW(wide.as_ptr(), file, flags) }
    }

    pub(super) fn resolve(dll: &str, symbol: &ImportSymbol) -> Option<usize> {
        let module = module(dll)?;
        let proc = match symbol {
            ImportSymbol::Name { name, .. } => {
                let name = CString::new(name.as_str()).ok()?;
                unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }
            }
            ImportSymbol::Ordinal(o) => unsafe { GetProcAddress(module as _, *o as usize as _) },
        };
        proc.map(|f| f as *const () as usize)
    }

    fn module(dll: &str) -> Option<usize> {
        let key = dll.to_ascii_lowercase();
        if !super::is_bare_dll_name(&key) {
            return None;
        }
        let mut cache = MODULES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&m) = cache.get(&key) {
            return Some(m);
        }
        let handle = load_system_library(&key, std::ptr::null_mut(), 0) as usize;
        (handle != 0).then(|| *cache.entry(key).or_insert(handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_policy_and_system_loader_reject_traversal_import_names() {
        let policy = HostPolicy::default();
        let sym = ImportSymbol::Name {
            hint: 0,
            name: "GetCurrentProcessId".into(),
        };
        assert!(policy.allows("kernel32.dll"));
        assert!(policy.allows("vcruntime140_1.dll"));

        for bad in [
            r"api-ms-win-core-..\..\evil.dll",
            r"vcruntime140\..\evil.dll",
            "vcruntime140/../evil.dll",
            "api-ms-win-core-..dll",
            r"C:\Windows\System32\kernel32.dll",
            "kernel32.dll\0evil.dll",
            ".",
            "..",
            "",
        ] {
            assert!(!policy.allows(bad), "policy must reject {bad:?}");
            assert_eq!(policy.resolve(bad, &sym), None, "resolve must reject {bad:?}");
            assert!(
                load_system_library(bad, std::ptr::null_mut(), 0).is_null(),
                "load_system_library must reject {bad:?}"
            );
        }
    }
}
