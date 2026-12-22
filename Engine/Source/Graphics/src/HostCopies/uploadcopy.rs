use std::sync::OnceLock;

pub(crate) const MIN_LEN: usize = 1024;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SIMD_UPLOAD");
        tracing::info!(on, "perf: SIMD upload copy (LEILA_SIMD_UPLOAD)");
        on
    })
}

pub(crate) fn try_copy(dst: *mut u8, src: *const u8, len: usize) -> bool {
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (dst, src, len);
        false
    }
    #[cfg(target_arch = "x86_64")]
    {
        if len < MIN_LEN || !enabled() || !crate::simdbytes::can_copy_upload() {
            return false;
        }
        let _zone = leila_tracy::zone_fine!("copy of title memory");
        if crate::regions::in_committed_heap(src as usize, len) {
            let done = crate::vmcalls::timed(
                || unsafe { crate::simdbytes::copy_upload_safe(src, dst, len) },
                |_| crate::vmcalls::Vm::ReadInPlace,
            );
            crate::safecopy::step_read(if done {
                crate::safecopy::how::HEAPS
            } else {
                crate::safecopy::how::FAULTED
            });
            return done;
        }
        let Some(_held) = crate::watch::title_memory_reading_now(src as usize, len) else {
            return false;
        };
        let taken = if crate::titleviews::shown(src as usize, len) {
            crate::safecopy::how::VIEWS
        } else if crate::watch::read_only_why(src as usize, len) != 0 {
            return false;
        } else {
            crate::safecopy::how::GUARDS
        };
        let done = crate::vmcalls::timed(
            || unsafe { crate::simdbytes::copy_upload_safe(src, dst, len) },
            |_| crate::vmcalls::Vm::ReadInPlace,
        );
        crate::safecopy::step_read(if done { taken } else { crate::safecopy::how::FAULTED });
        done
    }
}

pub(crate) fn try_copy_known(dst: *mut u8, src: *const u8, len: usize) -> bool {
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (dst, src, len);
        false
    }
    #[cfg(target_arch = "x86_64")]
    {
        if len < MIN_LEN || !enabled() || !crate::simdbytes::can_copy_upload() {
            return false;
        }
        let _zone = leila_tracy::zone_fine!("copy of title memory");
        unsafe { crate::simdbytes::copy_upload_safe(src, dst, len) }
    }
}

#[track_caller]
pub(crate) fn copy_mapped_upload(dst: *mut u8, src: *const u8, len: usize) {
    #[cfg(feature = "diagnostics")]
    let moved = std::time::Instant::now();
    if try_copy(dst, src, len) {
        if crate::regions::touches_taken(src as usize, len) {
            crate::regions::stale_read(src as usize, len, std::panic::Location::caller());
        }
        #[cfg(feature = "diagnostics")]
        {
            crate::regions::read_any(src as usize, len);
            crate::copystat::add(crate::copystat::C::MoveUs, moved.elapsed().as_micros() as u64);
        }
        return;
    }
    crate::host::copy_mapped(dst, src, len, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_threshold_and_switch_leave_short_or_disabled_copies_to_the_old_path() {
        assert!(MIN_LEN >= 256);
        let mut dst = [0u8; 4096];
        let src = [7u8; 4096];
        assert!(!try_copy(dst.as_mut_ptr(), src.as_ptr(), MIN_LEN - 1));
        assert!(!try_copy_known(dst.as_mut_ptr(), src.as_ptr(), MIN_LEN - 1));
        if !leila_core::switch::on("LEILA_SIMD_UPLOAD") {
            assert!(!try_copy(dst.as_mut_ptr(), src.as_ptr(), 2048));
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_faulting_source_returns_false_without_reading_past_it() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect,
        };
        if !crate::simdbytes::can_copy_upload() {
            return;
        }
        let page = 4096usize;
        unsafe {
            let src = VirtualAlloc(std::ptr::null(), 2 * page, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            let dst = VirtualAlloc(std::ptr::null(), 2 * page, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            assert!(!src.is_null() && !dst.is_null());
            let mut old = 0u32;
            assert_ne!(VirtualProtect((src as *mut u8).add(page).cast(), page, PAGE_NOACCESS, &mut old), 0);
            assert!(!crate::simdbytes::copy_upload_safe((src as *const u8).add(page), dst.cast(), 2048));
            let s = src as *const u8;
            for i in 0..page {
                std::ptr::write_volatile((src as *mut u8).add(i), (i * 13 + 5) as u8);
            }
            let n = 2048;
            assert!(crate::simdbytes::copy_upload_safe(s.add(page - n), dst.cast(), n));
            let d = std::slice::from_raw_parts(dst as *const u8, n);
            let want = std::slice::from_raw_parts(s.add(page - n), n);
            assert_eq!(d, want);
            VirtualFree(src.cast(), 0, MEM_RELEASE);
            VirtualFree(dst.cast(), 0, MEM_RELEASE);
        }
    }
}
