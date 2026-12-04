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

pub(crate) fn is_bare_dll_name(dll: &str) -> bool {
    !dll.is_empty() && dll != "." && dll != ".." && !dll.contains(['\\', '/', ':', '\0'])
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
        let address = imp::resolve(dll, symbol)?;
        #[cfg(windows)]
        if let ImportSymbol::Name { name, .. } = symbol {
            let ours = leila_gpu::titlewrite::import(name, address);
            let ours = leila_gpu::heap_hooks::import(name, ours);
            if ours != address {
                return Some(ours);
            }
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        if let ImportSymbol::Name { name, .. } = symbol {
            return Some(leila_gpu::timeline::import(name, address));
        }
        Some(address)
    }
}

pub(crate) fn function(dll: &str, name: &str) -> Option<usize> {
    let name = ImportSymbol::Name {
        hint: 0,
        name: name.into(),
    };
    imp::resolve(dll, &name)
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::sync::{LazyLock, Mutex};

    use leila_pe::ImportSymbol;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA,
    };

    static MODULES: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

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
        if !super::is_bare_dll_name(dll) {
            return None;
        }
        let key = dll.to_ascii_lowercase();
        let cache = || MODULES.lock().unwrap_or_else(|e| e.into_inner());
        let cached = cache().get(&key).copied();
        if cached.is_some() {
            return cached;
        }
        let name = CString::new(key.as_str()).ok()?;
        let handle = unsafe {
            LoadLibraryExA(
                name.as_ptr().cast(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        } as usize;
        (handle != 0).then(|| *cache().entry(key).or_insert(handle))
    }

    #[cfg(test)]
    mod tests {
        use std::ffi::c_void;
        use std::ptr::{null, null_mut};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        use windows_sys::Win32::System::Threading::{
            CreateThread, INFINITE, Sleep, WaitForSingleObject,
        };

        const CHILD: &str = "LEILA_HOST_LOCK_CHILD";
        static ARMED: AtomicBool = AtomicBool::new(false);
        static IN_ATTACH: AtomicBool = AtomicBool::new(false);
        static STARTED: AtomicBool = AtomicBool::new(false);

        #[used]
        #[unsafe(link_section = ".CRT$XLY")]
        static ON_THREAD: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = attach;

        unsafe extern "system" fn attach(_: *mut c_void, reason: u32, _: *mut c_void) {
            const DLL_THREAD_ATTACH: u32 = 2;
            if reason == DLL_THREAD_ATTACH && ARMED.swap(false, Ordering::SeqCst) {
                IN_ATTACH.store(true, Ordering::SeqCst);
                unsafe { Sleep(500) };
                let found = super::super::function("kernel32.dll", "GetTickCount");
                assert!(found.is_some());
            }
        }

        unsafe extern "system" fn idle(_: *mut c_void) -> u32 {
            0
        }

        #[test]
        fn loading_a_host_dll_does_not_block_thread_attach() {
            if std::env::var_os(CHILD).is_none() {
                let name = "host::imp::tests::loading_a_host_dll_does_not_block_thread_attach";
                let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", name])
                    .env(CHILD, "1")
                    .spawn()
                    .unwrap();
                let start = Instant::now();
                loop {
                    if let Some(status) = child.try_wait().unwrap() {
                        assert!(status.success());
                        return;
                    }
                    if start.elapsed() > Duration::from_secs(30) {
                        child.kill().unwrap();
                        panic!("deadlock: a host DLL loads under the module cache's lock");
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            assert!(super::super::function("kernel32.dll", "GetTickCount").is_some());
            let loader = std::thread::spawn(|| {
                STARTED.store(true, Ordering::SeqCst);
                while !IN_ATTACH.load(Ordering::SeqCst) {
                    std::hint::spin_loop();
                }
                super::super::function("cabinet.dll", "FDICreate")
            });
            while !STARTED.load(Ordering::SeqCst) {
                std::hint::spin_loop();
            }
            ARMED.store(true, Ordering::SeqCst);
            let (security, start) = (std::ptr::null(), Some(idle as _));
            let thread = unsafe { CreateThread(security, 0, start, null(), 0, null_mut()) };
            assert!(!thread.is_null());
            assert!(loader.join().unwrap().is_some());
            unsafe { WaitForSingleObject(thread, INFINITE) };
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn resolve(_dll: &str, _symbol: &leila_pe::ImportSymbol) -> Option<usize> {
        None
    }
}
