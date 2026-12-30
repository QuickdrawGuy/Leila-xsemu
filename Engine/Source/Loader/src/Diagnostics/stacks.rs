use std::ffi::c_void;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, ReadProcessMemory,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, ResumeThread,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, unwind_copy};

const COPY_BYTES: usize = 512 << 10;
const COPY_SLACK: usize = 64 << 10;

thread_local! {
    static COPY: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; COPY_BYTES + COPY_SLACK]);
}

pub fn dump_stacks_on_schedule() {
    let Ok(list) = std::env::var("LEILA_STACKS") else {
        return;
    };
    let times = parse_times(&list);
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for at in times {
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

fn parse_times(list: &str) -> Vec<std::time::Duration> {
    let mut times: Vec<std::time::Duration> = list
        .split(',')
        .filter_map(|t| t.trim().parse::<f64>().ok())
        .map(|t| {
            if !t.is_finite() {
                std::time::Duration::MAX
            } else if t <= 0.0 {
                std::time::Duration::ZERO
            } else if t >= u64::MAX as f64 {
                std::time::Duration::MAX
            } else {
                std::time::Duration::from_secs_f64(t)
            }
        })
        .collect();
    times.sort();
    times
}

#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

#[repr(C, align(16))]
struct Aligned(CONTEXT);

pub fn dump_stacks() {
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snapshot == INVALID_HANDLE_VALUE {
        return;
    }
    let mut ids = Vec::new();
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    eprintln!("leila: stacks of {} threads", ids.len());
    for id in ids {
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        if thread.is_null() {
            continue;
        }
        let (frames, (priority, base)) = frames_of(thread);
        eprintln!(
            "  thread {id} \"{}\" start {} priority {priority} (base {base})",
            name_of(thread),
            locate(start_of(thread))
        );
        for (i, pc) in frames.into_iter().enumerate() {
            eprintln!("    #{i:<2} {}", locate(pc as usize));
        }
        unsafe { CloseHandle(thread) };
    }
}

pub fn stack_of(id: u32, title: std::ops::Range<usize>) -> Vec<String> {
    let thread =
        unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id) };
    if thread.is_null() {
        return Vec::new();
    }
    let (frames, _) = frames_of(thread);
    unsafe { CloseHandle(thread) };
    frames
        .into_iter()
        .map(|pc| pc as usize)
        .map(|pc| if title.contains(&pc) { format!("title+{:#x}", pc - title.start) } else { locate(pc) })
        .collect()
}

fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    COPY.with(|_| ());
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        return (frames, (0, 0));
    }
    let (high, low) = unsafe { (info.teb.add(1).read(), info.teb.add(2).read()) };
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    COPY.with(|copy| {
        let mut copy = copy.borrow_mut();
        let mut got = None;
        unsafe {
            if SuspendThread(thread) == u32::MAX {
                return;
            }
            if GetThreadContext(thread, &mut context.0) != 0 {
                let rsp = context.0.Rsp as usize;
                let want = high.saturating_sub(rsp).min(COPY_BYTES);
                let mut read = 0usize;
                let ok = rsp >= low
                    && want > 0
                    && ReadProcessMemory(
                        GetCurrentProcess(),
                        rsp as *const c_void,
                        copy.as_mut_ptr().cast(),
                        want,
                        &mut read,
                    ) != 0;
                got = Some(if ok { want } else { read });
            }
            ResumeThread(thread);
        }
        if let Some(len) = got {
            copy[len..].fill(0);
            unwind_copy(context.0, &copy, len, &mut frames);
        }
    });
    (frames, (info.priority, info.base_priority))
}

fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

pub fn profile_on_schedule() {
    let Ok(list) = std::env::var("LEILA_PROFILE") else {
        return;
    };
    let mut parts = list.split(',').map(|t| t.trim().parse::<f64>().ok());
    let (Some(Some(start)), Some(Some(seconds))) = (parts.next(), parts.next()) else {
        eprintln!("leila: LEILA_PROFILE wants <start>,<seconds>[,<interval ms>]");
        return;
    };
    let interval = parts.next().flatten().unwrap_or(100.0).clamp(5.0, 5000.0);
    let finite = |v: f64| if v.is_finite() { v.clamp(0.0, 86_400.0) } else { 0.0 };
    let (start, seconds) = (finite(start), finite(seconds));
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs_f64(start));
        profile(
            std::time::Duration::from_secs_f64(seconds),
            std::time::Duration::from_secs_f64(interval / 1000.0),
        );
    });
}

fn other_threads() -> Vec<u32> {
    let mut ids = Vec::new();
    let (me, process, snapshot) =
        unsafe { (GetCurrentThreadId(), GetCurrentProcessId(), CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)) };
    if snapshot == INVALID_HANDLE_VALUE {
        return ids;
    }
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    ids
}

fn profile(length: std::time::Duration, interval: std::time::Duration) {
    const KEPT: usize = 24;
    let began = std::time::Instant::now();
    let mut threads: std::collections::HashMap<u32, HANDLE> = std::collections::HashMap::new();
    let mut samples: Vec<(u32, Vec<u64>)> = Vec::new();
    let mut rounds = 0u32;
    while began.elapsed() < length {
        let round = std::time::Instant::now();
        if rounds % 50 == 0 {
            for id in other_threads() {
                threads.entry(id).or_insert_with(|| {
                    unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id) }
                });
            }
        }
        rounds += 1;
        for (&id, &thread) in &threads {
            if thread.is_null() {
                continue;
            }
            let (mut frames, _) = frames_of(thread);
            frames.truncate(KEPT);
            if !frames.is_empty() {
                samples.push((id, frames));
            }
        }
        std::thread::sleep(interval.saturating_sub(round.elapsed()));
    }
    eprintln!(
        "leila: profile of {} threads, {rounds} rounds in {:.1} s, {} samples",
        threads.len(),
        began.elapsed().as_secs_f64(),
        samples.len()
    );
    for (&id, &thread) in &threads {
        if thread.is_null() {
            continue;
        }
        eprintln!("T {id} \"{}\" start {}", name_of(thread), locate(start_of(thread)));
    }
    let mut names: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
    let mut line = String::new();
    for (id, frames) in &samples {
        use std::fmt::Write;
        line.clear();
        let _ = write!(line, "P {id}");
        for &pc in frames {
            let name = names.entry(pc).or_insert_with(|| locate(pc as usize));
            let _ = write!(line, " {name}");
        }
        eprintln!("{line}");
    }
    eprintln!("leila: profile end");
    for (_, thread) in threads {
        if !thread.is_null() {
            unsafe { CloseHandle(thread) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_times;

    #[test]
    fn the_stack_of_one_thread_is_read_and_it_goes_on() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (tell, told) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            tell.send(unsafe { super::GetCurrentThreadId() }).unwrap();
            wait.recv().unwrap();
            7
        });
        let id = told.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let began = std::time::Instant::now();
        let stack = super::stack_of(id, 0..usize::MAX);
        println!("{:.0} us for a stack of {}", began.elapsed().as_secs_f64() * 1e6, stack.len());
        assert!(stack.len() > 3 && stack.iter().all(|place| place.starts_with("title+0x")), "{stack:?}");
        assert!(super::stack_of(id, 0..0).iter().any(|place| place.contains("leila_loader")));
        go.send(()).unwrap();
        assert_eq!(thread.join().unwrap(), 7);
    }

    #[test]
    fn parse_times_keeps_valid_values() {
        assert_eq!(
            parse_times("5,2.5"),
            vec![
                std::time::Duration::from_secs_f64(2.5),
                std::time::Duration::from_secs_f64(5.0)
            ]
        );
    }

    #[test]
    fn parse_times_saturates_non_finite() {
        assert_eq!(
            parse_times("inf,1e30"),
            vec![std::time::Duration::MAX, std::time::Duration::MAX]
        );
    }
}
