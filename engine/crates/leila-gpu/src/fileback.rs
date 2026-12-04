use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::CloseHandle;
use crate::memcalls::sys::{
    CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};

pub(crate) struct MappedStorage {
    at: MEMORY_MAPPED_VIEW_ADDRESS,
    _file: File,
}

impl MappedStorage {
    pub(crate) fn new(folder: &Path, len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty file-backed CPU storage"));
        }
        let file = tempfile::tempfile_in(folder)?;
        file.set_len(len as u64)?;
        let at = unsafe {
            let section = CreateFileMappingW(file.as_raw_handle(), std::ptr::null(), PAGE_READWRITE, 0, 0, std::ptr::null());
            if section.is_null() {
                return Err(io::Error::last_os_error());
            }
            let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, len);
            let error = at.Value.is_null().then(io::Error::last_os_error);
            CloseHandle(section);
            if let Some(error) = error {
                return Err(error);
            }
            at
        };
        Ok(Self { at, _file: file })
    }

    pub(crate) fn address(&self) -> usize {
        self.at.Value as usize
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.at.Value.cast()
    }
}

impl Drop for MappedStorage {
    fn drop(&mut self) {
        unsafe { UnmapViewOfFile(self.at); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_snapshots_start_zero_and_keep_each_written_page() {
        let folder = tempfile::tempdir().unwrap();
        let len = 3 * 4096 + 37;
        let mut stored = MappedStorage::new(folder.path(), len).unwrap();
        let bytes = unsafe { std::slice::from_raw_parts_mut(stored.as_mut_ptr(), len) };
        assert!(bytes.iter().all(|&v| v == 0));
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = i.wrapping_mul(71) as u8;
        }
        for (i, byte) in bytes.iter().enumerate() {
            assert_eq!(*byte, i.wrapping_mul(71) as u8);
        }
        drop(stored);
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[test]
    fn empty_snapshots_are_rejected_without_creating_a_file() {
        let folder = tempfile::tempdir().unwrap();
        assert!(MappedStorage::new(folder.path(), 0).is_err());
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}
