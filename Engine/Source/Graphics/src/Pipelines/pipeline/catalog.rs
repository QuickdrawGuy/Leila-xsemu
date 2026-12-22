use std::fs::File;
use std::io::{self, Read};
use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub(crate) struct Catalog {
    source: Arc<Source>,
    valid: usize,
    full_len: usize,
    missing: bool,
}

#[derive(Clone)]
pub(crate) struct Shared {
    source: Arc<Source>,
}

impl Shared {
    pub(crate) fn slice(&self, bytes: &[u8]) -> Option<SharedSlice> {
        let all = self.source.bytes();
        let base = all.as_ptr() as usize;
        let at = (bytes.as_ptr() as usize).checked_sub(base)?;
        let end = at.checked_add(bytes.len())?;
        (end <= all.len()).then(|| SharedSlice { owner: self.clone(), at, len: bytes.len() })
    }
}

#[derive(Clone)]
pub(crate) struct SharedSlice {
    owner: Shared,
    at: usize,
    len: usize,
}

impl Deref for SharedSlice {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.owner.source.bytes()[self.at..self.at + self.len]
    }
}

enum Source {
    #[cfg(windows)]
    Mapped(Mapped),
    Owned(Vec<u8>),
}

impl Catalog {
    pub(crate) fn open(path: &Path, valid_len: impl Fn(&[u8]) -> u64) -> io::Result<Self> {
        Self::open_with(path, mmap_enabled(), valid_len)
    }

    pub(crate) fn open_with(
        path: &Path,
        mmap: bool,
        valid_len: impl Fn(&[u8]) -> u64,
    ) -> io::Result<Self> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::missing()),
            Err(error) => return Err(error),
        };
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "catalog longer than an address space"))?;
        if len == 0 {
            return Ok(Self::empty());
        }
        #[cfg(windows)]
        let mut catalog = match mmap.then(|| Self::map(&file, len)).transpose()? {
            Some(Some(mapped)) => {
                Self { source: Arc::new(Source::Mapped(mapped)), valid: len, full_len: len, missing: false }
            }
            _ => Self::owned(&mut file, len)?,
        };
        #[cfg(not(windows))]
        let mut catalog = {
            let _ = mmap;
            Self::owned(&mut file, len)?
        };
        let whole = usize::try_from(valid_len(catalog.bytes()))
            .unwrap_or(len)
            .min(catalog.source.len());
        if whole < catalog.source.len() {
            let prefix = catalog.bytes()[..whole].to_vec();
            catalog.source = Arc::new(Source::Owned(prefix));
        }
        catalog.valid = whole;
        Ok(catalog)
    }

    pub(crate) fn empty() -> Self {
        Self { source: Arc::new(Source::Owned(Vec::new())), valid: 0, full_len: 0, missing: false }
    }

    fn missing() -> Self {
        Self { source: Arc::new(Source::Owned(Vec::new())), valid: 0, full_len: 0, missing: true }
    }

    pub(crate) fn full_len(&self) -> u64 {
        self.full_len as u64
    }

    pub(crate) fn is_missing(&self) -> bool {
        self.missing
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.source.bytes()[..self.valid]
    }

    pub(crate) fn shared(&self) -> Shared {
        Shared { source: self.source.clone() }
    }

    pub(crate) fn len(&self) -> usize {
        self.valid
    }

    pub(crate) fn mapped(&self) -> bool {
        #[cfg(windows)]
        {
            matches!(&*self.source, Source::Mapped(_))
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn owned(file: &mut File, len: usize) -> io::Result<Self> {
        let mut bytes = Vec::with_capacity(len);
        file.read_to_end(&mut bytes)?;
        Ok(Self {
            valid: bytes.len(),
            full_len: bytes.len(),
            missing: false,
            source: Arc::new(Source::Owned(bytes)),
        })
    }

    #[cfg(windows)]
    fn map(file: &File, len: usize) -> io::Result<Option<Mapped>> {
        match unsafe { Mapped::new(file, len) } {
            Ok(mapped) => Ok(Some(mapped)),
            Err(_) => Ok(None),
        }
    }
}

impl Source {
    fn len(&self) -> usize {
        match self {
            #[cfg(windows)]
            Source::Mapped(mapped) => mapped.len,
            Source::Owned(bytes) => bytes.len(),
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            #[cfg(windows)]
            Source::Mapped(mapped) => unsafe {
                std::slice::from_raw_parts(mapped.view.Value.cast::<u8>(), mapped.len)
            },
            Source::Owned(bytes) => bytes,
        }
    }
}

#[cfg(windows)]
struct Mapped {
    mapping: windows_sys::Win32::Foundation::HANDLE,
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

#[cfg(windows)]
unsafe impl Send for Mapped {}
#[cfg(windows)]
unsafe impl Sync for Mapped {}

#[cfg(windows)]
impl Mapped {
    unsafe fn new(file: &File, len: usize) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
        };
        let max = u64::try_from(len).unwrap_or(u64::MAX);
        let mapping = unsafe {
            CreateFileMappingW(
                file.as_raw_handle().cast(),
                std::ptr::null(),
                PAGE_READONLY,
                (max >> 32) as u32,
                max as u32,
                std::ptr::null(),
            )
        };
        if mapping.is_null() {
            return Err(io::Error::last_os_error());
        }
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len) };
        if view.Value.is_null() {
            unsafe { CloseHandle(mapping) };
            return Err(io::Error::last_os_error());
        }
        Ok(Self { mapping, view, len })
    }
}

#[cfg(windows)]
impl Drop for Mapped {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        unsafe {
            UnmapViewOfFile(self.view);
            CloseHandle(self.mapping);
        }
    }
}

pub(crate) fn mmap_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_mmap(std::env::var("LEILA_CATALOG_MMAP").ok().as_deref()))
}

fn parse_mmap(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_mmap_switch_defaults_on_and_reads_the_usual_off_values() {
        assert!(parse_mmap(None));
        assert!(parse_mmap(Some("1")));
        assert!(parse_mmap(Some("on")));
        assert!(!parse_mmap(Some("0")));
        assert!(!parse_mmap(Some(" off ")));
        assert!(!parse_mmap(Some("false")));
        assert!(!parse_mmap(Some("NO")));
    }

    #[test]
    fn a_shared_slice_keeps_its_catalog_and_reads_the_same_bytes() {
        let path = std::env::temp_dir().join(format!("leila-catalog-shared-{}.bin", std::process::id()));
        let bytes: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(37) & 0xff) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        for mmap in [true, false] {
            let catalog = Catalog::open_with(&path, mmap, |bytes| bytes.len() as u64).unwrap();
            let shared = catalog.shared();
            let part = &catalog.bytes()[512..1024];
            let slice = shared.slice(part).expect("the slice lies in the catalog");
            assert!(shared.slice(&bytes[..16]).is_none(), "bytes outside the catalog are refused");
            drop(catalog);
            assert_eq!(&*slice, &bytes[512..1024]);
        }
        let _ = std::fs::remove_file(&path);
    }
}
