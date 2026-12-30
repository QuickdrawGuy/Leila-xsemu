use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FILETIME, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessId, GetProcessTimes, OpenProcess, WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

pub fn system32(name: &str) -> PathBuf {
    let mut buf = [0u16; 300];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf[..])) } as usize;
    let dir = if len == 0 || len >= buf.len() { PathBuf::from(r"C:\Windows\System32") } else { PathBuf::from(OsString::from_wide(&buf[..len])) };
    dir.join(name)
}

pub struct Process(HANDLE);

impl Process {
    pub fn open(pid: u32) -> windows::core::Result<Process> {
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) }.map(Process)
    }

    pub fn born(&self) -> Option<u64> {
        let (mut born, mut a, mut b, mut c) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetProcessTimes(self.0, &mut born, &mut a, &mut b, &mut c) }.ok()?;
        Some(u64::from(born.dwHighDateTime) << 32 | u64::from(born.dwLowDateTime))
    }

    pub fn ended(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }

    pub fn wait(&self) -> Option<i32> {
        let mut code = 0u32;
        unsafe {
            WaitForSingleObject(self.0, INFINITE);
            GetExitCodeProcess(self.0, &mut code).ok()?;
        }
        Some(code as i32)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn process_lives(pid: u32) -> bool {
    match Process::open(pid) {
        Ok(process) => !process.ended(),
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

fn start(file: &Path, args: &str, admin: bool, wait: Duration) -> Result<bool, String> {
    let verb = HSTRING::from(if admin { "runas" } else { "open" });
    let file = HSTRING::from(&*file.to_string_lossy());
    let args = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: if admin { SW_HIDE.0 } else { SW_SHOWNORMAL.0 },
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| e.to_string())?;
        if info.hProcess.0.is_null() {
            return Ok(true);
        }
        let _helper = admin.then(|| crate::launch::Helper::new(GetProcessId(info.hProcess)));
        let wait = if admin { INFINITE } else { wait.as_millis() as u32 };
        let done = WaitForSingleObject(info.hProcess, wait) == WAIT_OBJECT_0;
        let _ = CloseHandle(info.hProcess);
        Ok(done)
    }
}

pub fn open(file: &Path) -> Result<(), String> {
    start(file, "", false, Duration::ZERO).map(|_| ())
}

pub fn run_as_admin(file: &Path, args: &str, limit: Duration) -> bool {
    let (tell, told) = std::sync::mpsc::channel();
    let (file, args) = (file.to_path_buf(), args.to_string());
    std::thread::spawn(move || {
        let _ = tell.send(start(&file, &args, true, Duration::ZERO).unwrap_or(false));
    });
    told.recv_timeout(limit).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_known_by_its_number_and_its_start() {
        let me = Process::open(std::process::id()).unwrap();
        assert!(me.born().is_some_and(|b| b > 0) && !me.ended());
        let mut child = std::process::Command::new(system32("cmd.exe")).args(["/c", "exit 7"]).spawn().unwrap();
        let other = Process::open(child.id()).unwrap();
        assert_eq!(other.wait(), Some(7));
        assert!(other.ended() && other.born() >= me.born());
        child.wait().unwrap();
    }

    #[test]
    fn windows_programs_have_full_paths() {
        for name in ["taskkill.exe", "SystemPropertiesPerformance.exe"] {
            let path = system32(name);
            assert!(path.is_absolute() && path.is_file(), "{}", path.display());
        }
    }
}
