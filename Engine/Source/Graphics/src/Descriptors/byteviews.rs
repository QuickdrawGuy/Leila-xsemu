use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

const DEVICE15: GUID = GUID::from_u128(0x76cff76f_1e9b_4450_8cdc_34f1af788e5b);
const OPTIONS22: D3D12_FEATURE = D3D12_FEATURE(65);
const BYTE_OFFSET: D3D12_SRV_DIMENSION = D3D12_SRV_DIMENSION(12);
const LIMIT: u64 = 0xFFFF_FFC0;

fn plain_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_BYTEVIEW_PLAIN"))
}

fn by_element_end(first: u64, count: u32, element: u64) -> Option<u64> {
    (element > 0).then(|| first.saturating_add(u64::from(count)).saturating_mul(element))
}

fn past_limit(first: u64, count: u32, element: u64) -> bool {
    element > 0 && first.saturating_add(u64::from(count)).saturating_mul(element) > LIMIT
}

fn null_past_4g() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_BYTE_VIEW_4G").ok().is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes"
            )
        })
    })
}

#[repr(C)]
struct Desc {
    format: DXGI_FORMAT,
    dimension: D3D12_SRV_DIMENSION,
    mapping: u32,
    offset: u64,
    size: u64,
    stride: u32,
    flags: D3D12_BUFFER_SRV_FLAGS,
}
const _: () = assert!(size_of::<Desc>() == size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());

type TryCreate =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const Desc, D3D12_CPU_DESCRIPTOR_HANDLE) -> HRESULT;

struct ByOffset {
    device: IUnknown,
    create: TryCreate,
}
unsafe impl Send for ByOffset {}
unsafe impl Sync for ByOffset {}

pub(crate) fn supported(device: &ID3D12Device) -> bool {
    let mut options = [0i32; 4];
    let asked = unsafe { device.CheckFeatureSupport(OPTIONS22, options.as_mut_ptr().cast(), size_of_val(&options) as u32) };
    if asked.is_err() || options[1] == 0 {
        return false;
    }
    let mut raw: *mut c_void = std::ptr::null_mut();
    let found = unsafe { device.query(&DEVICE15, &mut raw) }.ok().ok().filter(|()| !raw.is_null());
    if let Some(()) = found {
        drop(unsafe { IUnknown::from_raw(raw) });
        true
    } else {
        false
    }
}

fn by_offset(device: &ID3D12Device) -> Option<&'static ByOffset> {
    static BY_OFFSET: OnceLock<Option<ByOffset>> = OnceLock::new();
    BY_OFFSET
        .get_or_init(|| {
            if std::env::var("LEILA_BYTE_VIEWS").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
                tracing::info!(
                    "buffer views by byte offset: off (LEILA_BYTE_VIEWS=0), every buffer view is made by element"
                );
                return None;
            }
            let mut options = [0i32; 4];
            let asked =
                unsafe { device.CheckFeatureSupport(OPTIONS22, options.as_mut_ptr().cast(), size_of_val(&options) as u32) };
            let supported = asked.is_ok() && options[1] != 0;
            let mut raw: *mut c_void = std::ptr::null_mut();
            let device15 = unsafe { device.query(&DEVICE15, &mut raw) }
                .ok()
                .ok()
                .filter(|()| !raw.is_null())
                .map(|()| unsafe { IUnknown::from_raw(raw) });
            tracing::info!(
                device15 = device15.is_some(),
                asked = ?asked.as_ref().err(),
                supported,
                "buffer views by byte offset (ID3D12Device15, D3D12_OPTIONS22): without them a view ending past a \
                 buffer's first 4 GiB is refused by Microsoft's runtime, which removes the device"
            );
            let device = device15.filter(|_| supported)?;
            let index = size_of::<ID3D12Device14_Vtbl>() / size_of::<usize>() + 2;
            let create = unsafe { *(*device.as_raw().cast::<*const TryCreate>()).add(index) };
            Some(ByOffset { device, create })
        })
        .as_ref()
}

pub(crate) fn srv(
    device: &ID3D12Device,
    buffer: &ID3D12Resource,
    desc: &D3D12_SHADER_RESOURCE_VIEW_DESC,
    element: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    let view = unsafe { desc.Anonymous.Buffer };
    let end = by_element_end(view.FirstElement, view.NumElements, element);
    let plain = plain_wanted() && end.is_some_and(|end| end <= LIMIT);
    let Some(by_offset) = by_offset(device).filter(|_| element > 0 && !plain) else {
        if element > 0 && null_past_4g() && !crate::host::on_wine() {
            if past_limit(view.FirstElement, view.NumElements, element) {
                static SAID: std::sync::Once = std::sync::Once::new();
                let end = view
                    .FirstElement
                    .saturating_add(u64::from(view.NumElements))
                    .saturating_mul(element);
                SAID.call_once(|| {
                    tracing::warn!(
                        end = format_args!("{end:#x}"),
                        first = view.FirstElement,
                        count = view.NumElements,
                        element,
                        "buffer view by element ending past 4 GiB (no byte offset views on this device): made null (said once; LEILA_BYTE_VIEW_4G)"
                    );
                });
                unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(desc), at) };
                crate::shows::wrote(at, None, "as a null buffer view");
                return false;
            }
        }
        unsafe { device.CreateShaderResourceView(buffer, Some(desc), at) };
        crate::shows::wrote(at, Some(buffer), "as a buffer view");
        return true;
    };
    let by_bytes = Desc {
        format: desc.Format,
        dimension: BYTE_OFFSET,
        mapping: desc.Shader4ComponentMapping,
        offset: view.FirstElement * element,
        size: u64::from(view.NumElements) * element,
        stride: view.StructureByteStride,
        flags: view.Flags,
    };
    let made = unsafe { (by_offset.create)(by_offset.device.as_raw(), buffer.as_raw(), &by_bytes, at) };
    if made.is_ok() {
        crate::shows::wrote(at, Some(buffer), "as a buffer view");
    }
    if made.is_err() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = %windows::core::Error::from(made),
                format = desc.Format.0,
                offset = format_args!("{:#x}", by_bytes.offset),
                size = format_args!("{:#x}", by_bytes.size),
                stride = by_bytes.stride,
                flags = by_bytes.flags.0,
                "buffer view by byte offset: refused, its slot is left as it was"
            );
        });
    }
    made.is_ok()
}

#[cfg(test)]
mod tests {
    use super::{LIMIT, by_element_end, past_limit};

    #[test]
    fn views_ending_at_the_limit_are_taken_by_element_and_past_it_are_not() {
        let at_limit = by_element_end(0, (LIMIT / 4) as u32, 4).unwrap();
        assert_eq!(at_limit, LIMIT);
        assert!(at_limit <= LIMIT);
        let past = by_element_end(0, (0xFFFF_FFF0_u64 / 4) as u32, 4).unwrap();
        assert_eq!(past, 0xFFFF_FFF0);
        assert!(past > LIMIT);
        assert_eq!(by_element_end(10, 5, 4), Some(60));
    }

    #[test]
    fn an_unknown_element_size_has_no_end_and_corrupt_views_do_not_wrap() {
        assert_eq!(by_element_end(0, 10, 0), None);
        assert_eq!(by_element_end(u64::MAX, u32::MAX, 4), Some(u64::MAX));
        assert_eq!(by_element_end(1 << 62, 1 << 30, 4), Some(u64::MAX));
    }

    #[test]
    fn by_element_views_past_4gib_are_told_apart() {
        assert!(!past_limit(0x3FFF_FFF0, 0, 4), "0xFFFFFFC0 is taken");
        assert!(past_limit(0x3FFF_FFF0, 1, 4), "ends at 0xFFFFFFC4");
        assert!(past_limit(0x3FFF_FFF8, 4, 4), "0xFFFFFFF0 is not taken");
        assert!(past_limit(0, 0x4000_0000, 4), "ends at 4 GiB + 0");
        assert!(!past_limit(0, 0x3FFF_FFF0, 4), "ends at LIMIT");
        assert!(!past_limit(0xFFFF_FFFF_FFFF_FFFF, u32::MAX, 0));
        assert!(past_limit(u64::MAX, 1, 4));
        assert!(past_limit(0xFFFF_FFFF, u32::MAX, 4));
        assert_eq!(LIMIT, 0xFFFF_FFC0);
    }
}
