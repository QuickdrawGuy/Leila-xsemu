use std::ptr::null_mut;
use std::sync::OnceLock;

use windows_sys::Win32::System::Threading::{
    GetActiveProcessorGroupCount, GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask,
    GetProcessDefaultCpuSets, GetThreadSelectedCpuSets, SetThreadAffinityMask,
};

struct PreloadCores {
    system: usize,
    large: usize,
    small: usize,
}

static PRELOAD: OnceLock<PreloadCores> = OnceLock::new();

pub fn set_preload_cores(system: usize, large: usize, small: usize) {
    let _ = PRELOAD.set(PreloadCores { system, large, small });
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_PRELOAD_CORES");
        if on {
            tracing::info!(
                "pipeline workers: warmup compiles prefer one physical core each, larger L3 domain first (LEILA_PRELOAD_CORES)"
            );
        }
        on
    })
}

fn take_bits(mut mask: usize, count: usize, out: &mut Vec<usize>) {
    for _ in 0..count {
        if mask == 0 {
            break;
        }
        let cpu = mask & mask.wrapping_neg();
        mask ^= cpu;
        out.push(cpu);
    }
}

fn placement(large: usize, small: usize, workers: usize) -> Vec<usize> {
    if workers == 0 || large == 0 {
        return Vec::new();
    }
    let mut plan = Vec::with_capacity(workers.min(64));
    take_bits(large, workers, &mut plan);
    let left = workers.saturating_sub(plan.len());
    take_bits(small, left, &mut plan);
    plan
}

fn unrestricted_process(system_at_start: usize) -> bool {
    let (mut process, mut system, mut sets) = (0, 0, 0);
    unsafe {
        let handle = GetCurrentProcess();
        if GetActiveProcessorGroupCount() != 1
            || GetProcessAffinityMask(handle, &mut process, &mut system) == 0
            || process != system
            || system != system_at_start
            || GetProcessDefaultCpuSets(handle, null_mut(), 0, &mut sets) == 0
            || sets != 0
        {
            return false;
        }
    }
    true
}

pub(crate) fn plan(workers: usize) -> Vec<usize> {
    if !enabled() {
        return Vec::new();
    }
    let Some(cores) = PRELOAD.get() else { return Vec::new() };
    if crate::host::on_wine()
        || !crate::host::host_if_initialized().is_some_and(|h| h.is_discrete_nvidia())
        || !unrestricted_process(cores.system)
    {
        return Vec::new();
    }
    placement(cores.large, cores.small, workers)
}

pub(crate) fn unrestricted_thread() -> bool {
    let mut sets = 0;
    unsafe {
        GetThreadSelectedCpuSets(GetCurrentThread(), null_mut(), 0, &mut sets) != 0 && sets == 0
    }
}

struct AffinityGuard<F: Fn(usize) -> usize> {
    set: F,
    previous: usize,
    process_mask: fn() -> usize,
}

impl<F: Fn(usize) -> usize> Drop for AffinityGuard<F> {
    fn drop(&mut self) {
        if (self.set)(self.previous) == 0 {
            let allowed = (self.process_mask)();
            if allowed != 0 {
                let overlap = self.previous & allowed;
                (self.set)(if overlap == 0 { allowed } else { overlap });
            }
        }
    }
}

fn process_mask() -> usize {
    let (mut allowed, mut system) = (0, 0);
    if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) } == 0 {
        return 0;
    }
    allowed
}

fn enter(
    cpu: usize,
    warming: bool,
    asked: u64,
    process_mask: fn() -> usize,
    set: impl Fn(usize) -> usize,
) -> Option<impl Drop> {
    if !warming || asked != u64::MAX {
        return None;
    }
    let previous = set(cpu);
    if previous == 0 {
        return None;
    }
    Some(AffinityGuard { set, previous, process_mask })
}

pub(crate) fn pin(cpu: usize, warming: bool, asked: u64) -> Option<impl Drop> {
    let thread = unsafe { GetCurrentThread() };
    enter(cpu, warming, asked, process_mask, move |mask| {
        unsafe { SetThreadAffinityMask(thread, mask) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn prefers_large_l3_physical_cores_first_and_spills_to_small_physical_cores() {
        let large = 0x5555;
        let small = 0x5555_0000;
        let large_cpus = [1, 4, 16, 64, 256, 1024, 4096, 16384];
        let small_cpus = large_cpus.map(|cpu| cpu << 16);

        assert_eq!(placement(large, small, 8), large_cpus);
        assert_eq!(placement(large, small, 3), [1, 4, 16]);

        let mut all_16 = Vec::with_capacity(16);
        all_16.extend_from_slice(&large_cpus);
        all_16.extend_from_slice(&small_cpus);
        assert_eq!(placement(large, small, 16), all_16);
        assert_eq!(placement(large, small, 10), [1, 4, 16, 64, 256, 1024, 4096, 16384, 1 << 16, 1 << 18]);
        assert_eq!(placement(large, small, 24), all_16);
        assert_eq!(placement(large, small, 32), all_16);
        assert!(placement(large, small, 0).is_empty());
        assert!(placement(0, small, 1).is_empty());
    }

    #[test]
    fn restore_retries_with_the_current_process_mask_after_a_restriction() {
        let current = Cell::new(0xff);
        let set = |mask| {
            if mask == 0xff { 0 } else { current.replace(mask) }
        };
        drop(enter(4, true, u64::MAX, || 0x0f, set).unwrap());
        assert_eq!(current.get(), 0x0f);
    }

    #[test]
    fn restored_after_normal_exit_early_return_and_unwind() {
        let current = Cell::new(0x55);
        let work = |fail| -> Result<(), ()> {
            let _guard = enter(4, true, u64::MAX, || unreachable!(), |m| current.replace(m)).unwrap();
            assert_eq!(current.get(), 4);
            if fail {
                return Err(());
            }
            Ok(())
        };
        assert_eq!(work(false), Ok(()));
        assert_eq!(current.get(), 0x55);
        assert_eq!(work(true), Err(()));
        assert_eq!(current.get(), 0x55);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = enter(4, true, u64::MAX, || unreachable!(), |m| current.replace(m)).unwrap();
            panic!("compile unwound");
        }));
        assert!(result.is_err());
        assert_eq!(current.get(), 0x55);
    }

    #[test]
    fn no_calls_for_draws_or_after_warmup_and_no_restore_on_failure() {
        let calls = Cell::new(0);
        let fail = |mask| {
            assert_eq!(mask, 4);
            calls.set(calls.get() + 1);
            0
        };
        assert!(enter(4, true, 0, || unreachable!(), fail).is_none());
        assert!(enter(4, false, u64::MAX, || unreachable!(), fail).is_none());
        assert_eq!(calls.get(), 0);
        assert!(enter(4, true, u64::MAX, || unreachable!(), fail).is_none());
        assert_eq!(calls.get(), 1);
    }
}
