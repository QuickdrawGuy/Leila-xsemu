use std::time::Duration;

const DEFAULT_EVERY: u64 = 60;
const LOOKS: u32 = 5;
const DEFAULT_LOW_MB: u64 = 0;
const PIECE: usize = 64 << 20;

const QUIET_AFTER_WORLD: Duration = Duration::from_secs(120);

fn quiet_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_DRIVER_CACHE_QUIET").is_ok_and(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
        });
        if on {
            tracing::info!(
                "driver shader cache: views taken out at quiet times only, at the menu after the warm-up or 120 s into the world (LEILA_DRIVER_CACHE_QUIET=1)"
            );
        }
        on
    })
}

fn quiet(held: bool, holding: bool, world: Option<Duration>) -> bool {
    if holding {
        return false;
    }
    match world {
        Some(t) => t >= QUIET_AFTER_WORLD,
        None => held,
    }
}

fn quiet_now() -> bool {
    static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static WORLD_AT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let holding = crate::pipeline::holding_input();
    if holding {
        HELD.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let world = (crate::draw::drawn() > 1000).then(|| WORLD_AT.get_or_init(std::time::Instant::now).elapsed());
    quiet(HELD.load(std::sync::atomic::Ordering::Relaxed), holding, world)
}

fn every() -> u64 {
    DEFAULT_EVERY
}

fn low_mb() -> u64 {
    DEFAULT_LOW_MB
}

fn short_of_memory(available: u64, low_mb: u64) -> bool {
    low_mb != 0 && available < low_mb << 20
}

fn is_driver_cache(path: &str) -> bool {
    path.to_ascii_lowercase().contains("\\nvidia\\dxcache\\")
}

pub(crate) fn second() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if !quiet_on() {
            return;
        }
        let every = every();
        if every == 0 {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("leila driver cache trim".into())
            .spawn(move || run(every));
    });
}

fn run(every: u64) {
    let low_mb = low_mb();
    let line = false;
    
    let mut done = Vec::new();
    let mut looks = 0u32;
    loop {
        std::thread::sleep(Duration::from_secs(if every == 0 { 60 } else { every }));
        looks = looks.saturating_add(1);
        let found = if every == 0 { Vec::new() } else { find() };
        let cache_mb = found.iter().map(|v| v.1 as u64).sum::<u64>() >> 20;
        let views = fresh(found.clone(), &done);
        let available = crate::host::available_physical_ram().unwrap_or(u64::MAX);
        let (views, again) = if views.is_empty() && short_of_memory(available, low_mb) {
            (found, true)
        } else {
            (views, false)
        };
        let views = if !again && !views.is_empty() && quiet_on() && !quiet_now() {
            while !quiet_now() {
                std::thread::sleep(Duration::from_secs(1));
            }
            fresh(find(), &done)
        } else {
            views
        };
        if !views.is_empty() {
            let before = working_set();
            for &(base, len) in &views {
                take_out(base, len, Duration::from_millis(2));
            }
            let after = working_set();
            let mb = |b: u64| b >> 20;
            if again {
                tracing::info!(
                    "driver shader cache: the PC has {} MB available (under LEILA_DRIVER_CACHE_PRESSURE_MB {low_mb}): {} views of {} MB taken out of the working set again; the working set {} -> {} MB",
                    mb(available),
                    views.len(),
                    mb(views.iter().map(|v| v.1 as u64).sum()),
                    mb(before),
                    mb(after),
                );
            } else {
                done.extend(views.iter().map(|v| v.0));
                tracing::info!(
                    "driver shader cache: {} views of {} MB taken out of the working set once{}; the working set {} -> {} MB",
                    views.len(),
                    mb(views.iter().map(|v| v.1 as u64).sum()),
                    if looks > LOOKS { " (mapped late)" } else { "" },
                    mb(before),
                    mb(after),
                );
            }
        }
        let _ = (line, cache_mb);
        if looks >= LOOKS && !line && low_mb == 0 {
            break;
        }
    }
}

fn fresh(found: Vec<(usize, usize)>, done: &[usize]) -> Vec<(usize, usize)> {
    found.into_iter().filter(|v| !done.contains(&v.0)).collect()
}

fn find() -> Vec<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut views = Vec::new();
    let mut at = 0usize;
    let mut name = [0u16; 1024];
    loop {
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let base = m.BaseAddress as usize;
        if m.Type == MEM_MAPPED && m.AllocationBase as usize == base {
            let n = unsafe {
                K32GetMappedFileNameW(
                    GetCurrentProcess(),
                    base as *const _,
                    name.as_mut_ptr(),
                    name.len() as u32,
                )
            };
            if n > 0 && is_driver_cache(&String::from_utf16_lossy(&name[..n as usize])) {
                views.push((base, view_len(base)));
            }
        }
        match base.checked_add(m.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    views
}

fn view_len(base: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut at = base;
    loop {
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0
            || m.AllocationBase as usize != base
        {
            return at - base;
        }
        at = m.BaseAddress as usize + m.RegionSize;
    }
}

fn take_out(base: usize, len: usize, pause: Duration) {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let mut at = base;
    while at < base + len {
        let n = PIECE.min(base + len - at);
        unsafe { VirtualUnlock(at as *const _, n) };
        at += n;
        std::thread::sleep(pause);
    }
}

fn working_set() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.WorkingSetSize as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_wait_for_a_quiet_time() {
        assert!(!quiet(true, true, None));
        assert!(!quiet(true, true, Some(Duration::from_secs(600))));
        assert!(quiet(true, false, None));
        assert!(!quiet(false, false, None));
        assert!(!quiet(true, false, Some(Duration::from_secs(9))));
        assert!(quiet(false, false, Some(QUIET_AFTER_WORLD)));
    }

    #[test]
    fn a_view_is_taken_out_once() {
        let found = vec![(0x1000_0000, 8 << 30), (0x9000_0000, 2 << 30)];
        assert_eq!(fresh(found.clone(), &[]), found);
        assert_eq!(
            fresh(found.clone(), &[0x1000_0000]),
            vec![(0x9000_0000, 2 << 30)]
        );
        assert!(fresh(found, &[0x1000_0000, 0x9000_0000]).is_empty());
    }

    #[test]
    fn views_are_taken_out_again_only_when_short() {
        assert!(short_of_memory(2 << 30, 3072));
        assert!(!short_of_memory(4 << 30, 3072));
        assert!(!short_of_memory(0, 0));
    }

    #[test]
    fn names_the_driver_cache() {
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DXCache\408da91c99a368bd.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DxCache\0002a91c.nvph"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\D3DSCache\31ef\a.dxcache-shm"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Windows\System32\locale.nls"
        ));
    }

    #[test]
    fn takes_a_view_out_of_the_working_set() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE, UnmapViewOfFile,
        };
        use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const LEN: usize = 8 << 20;
        let resident = |base: usize| {
            let mut q: Vec<[usize; 2]> = (0..LEN / 4096).map(|i| [base + i * 4096, 0]).collect();
            assert!(
                unsafe {
                    K32QueryWorkingSetEx(
                        GetCurrentProcess(),
                        q.as_mut_ptr().cast(),
                        (q.len() * 16) as u32,
                    )
                } != 0
            );
            q.iter().filter(|e| e[1] & 1 != 0).count()
        };
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                LEN as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as *mut u8;
            assert!(!view.is_null());
            for i in (0..LEN).step_by(4096) {
                view.add(i).write(i as u8 | 1);
            }
            let base = view as usize;
            assert_eq!(resident(base), LEN / 4096);
            assert_eq!(view_len(base), LEN);
            take_out(base, LEN, Duration::ZERO);
            assert!(
                resident(base) < LEN / 4096 / 8,
                "{} pages still in the working set",
                resident(base)
            );
            assert!(
                (0..LEN)
                    .step_by(4096)
                    .all(|i| view.add(i).read() == i as u8 | 1)
            );
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
            CloseHandle(section);
        }
    }
}
