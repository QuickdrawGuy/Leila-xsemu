pub fn configured() -> Option<String> {
    let value = std::env::var("LEILA_HOST_NAME").ok()?;
    let name = value.trim();
    if name.is_empty() {
        return None;
    }
    if !valid(name) {
        tracing::warn!(
            value = name,
            "LEILA_HOST_NAME is not a plain file name (e.g. `host.exe`): ignored"
        );
        eprintln!("LEILA_HOST_NAME={name} is not a plain file name: ignored.");
        return None;
    }
    Some(name.to_owned())
}

pub fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= 200
        && name != "."
        && name != ".."
        && !name.chars().any(|c| {
            matches!(
                c,
                '\\' | '/' | ':' | '\0' | '<' | '>' | '"' | '|' | '?' | '*'
            )
        })
}

pub fn with_file_name(full: &[u16], name: &str) -> Vec<u16> {
    let cut = full
        .iter()
        .rposition(|&c| c == u16::from(b'\\') || c == u16::from(b'/'))
        .map_or(0, |i| i + 1);
    let mut out = full[..cut].to_vec();
    out.extend(name.encode_utf16());
    out
}

#[cfg(windows)]
use imp::rename_main_module;

#[cfg(not(windows))]
fn rename_main_module(_name: &str) -> Option<()> {
    None
}

pub struct Guard {
    #[cfg(windows)]
    _renamed: Option<imp::Renamed>,
    name: Option<String>,
}

impl Guard {
    pub fn shown_as(&self) -> Option<&str> {
        self.name.as_deref()
    }
}

pub fn apply() -> Guard {
    let Some(name) = configured() else {
        return Guard {
            #[cfg(windows)]
            _renamed: None,
            name: None,
        };
    };
    let renamed = rename_main_module(&name);
    if renamed.is_some() {
        tracing::info!(name = %name, "main module shown under LEILA_HOST_NAME until the mods are loaded");
    } else {
        tracing::warn!(name = %name, "LEILA_HOST_NAME: main module entry not found, name unchanged");
    }
    Guard {
        name: renamed.is_some().then_some(name),
        #[cfg(windows)]
        _renamed: renamed,
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    const PEB_IMAGE_BASE: usize = 0x10;
    const PEB_LDR: usize = 0x18;
    const LDR_IN_LOAD_ORDER: usize = 0x10;
    const ENTRY_DLL_BASE: usize = 0x30;
    const ENTRY_FULL_NAME: usize = 0x48;
    const ENTRY_BASE_NAME: usize = 0x58;

    type LockFn = unsafe extern "system" fn(u32, *mut u32, *mut usize) -> i32;
    type UnlockFn = unsafe extern "system" fn(u32, usize) -> i32;

    struct LoaderLock {
        unlock: UnlockFn,
        cookie: usize,
    }

    impl LoaderLock {
        fn take() -> Option<Self> {
            let ntdll: Vec<u16> = "ntdll.dll".encode_utf16().chain(Some(0)).collect();
            let module = unsafe { GetModuleHandleW(ntdll.as_ptr()) };
            if module.is_null() {
                return None;
            }
            let (lock, unlock) = unsafe {
                (
                    GetProcAddress(module, c"LdrLockLoaderLock".as_ptr().cast())?,
                    GetProcAddress(module, c"LdrUnlockLoaderLock".as_ptr().cast())?,
                )
            };
            let (lock, unlock): (LockFn, UnlockFn) =
                unsafe { (std::mem::transmute(lock), std::mem::transmute(unlock)) };
            let mut cookie = 0usize;
            let status = unsafe { lock(0, std::ptr::null_mut(), &mut cookie) };
            (status >= 0).then_some(Self { unlock, cookie })
        }
    }

    impl Drop for LoaderLock {
        fn drop(&mut self) {
            unsafe { (self.unlock)(0, self.cookie) };
        }
    }

    fn peb() -> *const u8 {
        let peb: *const u8;
        unsafe {
            core::arch::asm!("mov {}, gs:[0x60]", out(reg) peb, options(nostack, readonly, preserves_flags))
        };
        peb
    }

    unsafe fn main_entry() -> Option<*mut u8> {
        let peb = peb();
        unsafe {
            let base = *(peb.add(PEB_IMAGE_BASE) as *const usize);
            let ldr = *(peb.add(PEB_LDR) as *const *mut u8);
            if ldr.is_null() {
                return None;
            }
            let head = ldr.add(LDR_IN_LOAD_ORDER);
            let mut link = *(head as *const *mut u8);
            while !link.is_null() && link != head {
                if *(link.add(ENTRY_DLL_BASE) as *const usize) == base {
                    return Some(link);
                }
                link = *(link as *const *mut u8);
            }
        }
        None
    }

    fn leaked(text: Vec<u16>) -> UnicodeString {
        let length = (text.len() * 2) as u16;
        let mut text = text;
        text.push(0);
        let buffer = Box::leak(text.into_boxed_slice()).as_mut_ptr();
        UnicodeString {
            length,
            maximum_length: length + 2,
            buffer,
        }
    }

    pub struct Renamed {
        entry: *mut u8,
        full: UnicodeString,
        base: UnicodeString,
    }

    pub fn rename_main_module(name: &str) -> Option<Renamed> {
        let _lock = LoaderLock::take()?;
        unsafe {
            let entry = main_entry()?;
            let full_at = entry.add(ENTRY_FULL_NAME) as *mut UnicodeString;
            let base_at = entry.add(ENTRY_BASE_NAME) as *mut UnicodeString;
            let full = *full_at;
            let base = *base_at;
            let old: &[u16] = if full.buffer.is_null() {
                &[]
            } else {
                std::slice::from_raw_parts(full.buffer, usize::from(full.length / 2))
            };
            full_at.write(leaked(super::with_file_name(old, name)));
            base_at.write(leaked(name.encode_utf16().collect()));
            Some(Renamed { entry, full, base })
        }
    }

    impl Drop for Renamed {
        fn drop(&mut self) {
            let lock = LoaderLock::take();
            if lock.is_none() {
                tracing::warn!("loader lock not taken; restoring the main module's name anyway");
            }
            unsafe {
                (self.entry.add(ENTRY_FULL_NAME) as *mut UnicodeString).write(self.full);
                (self.entry.add(ENTRY_BASE_NAME) as *mut UnicodeString).write(self.base);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_file_names_only() {
        assert!(valid("host.exe"));
        assert!(valid("my host.exe"));
        assert!(!valid(""));
        assert!(!valid(".."));
        assert!(!valid("a\\b.exe"));
        assert!(!valid("a/b.exe"));
        assert!(!valid("C:b.exe"));
        assert!(!valid("b.exe:stream"));
        assert!(!valid(&"x".repeat(201)));
    }

    #[test]
    fn keeps_the_folder() {
        let full: Vec<u16> = "C:\\games\\leila\\bin\\leila.exe".encode_utf16().collect();
        let out = String::from_utf16(&with_file_name(&full, "host.exe")).unwrap();
        assert_eq!(out, "C:\\games\\leila\\bin\\host.exe");
        let bare: Vec<u16> = "leila.exe".encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&with_file_name(&bare, "host.exe")).unwrap(),
            "host.exe"
        );
    }

    #[cfg(windows)]
    fn module_file_name() -> String {
        use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
        let mut buf = [0u16; 1024];
        let n =
            unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
        String::from_utf16_lossy(&buf[..n as usize])
    }

    #[cfg(windows)]
    #[test]
    fn module_file_name_follows_and_comes_back() {
        let before = module_file_name();
        let profile = crate::nvprofile::own_name();
        let folder = &before[..before.rfind('\\').map_or(0, |i| i + 1)];
        {
            let _renamed = rename_main_module("leila-host-test.exe").expect("main module entry");
            assert_eq!(module_file_name(), format!("{folder}leila-host-test.exe"));
            assert_eq!(profile, &before[folder.len()..]);
            assert_ne!(profile, crate::nvprofile::own_name());
        }
        assert_eq!(module_file_name(), before);
    }
}
