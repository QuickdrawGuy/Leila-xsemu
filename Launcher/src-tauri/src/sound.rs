use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{DEVICE_STATE_ACTIVE, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eRender};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, STGM_READ};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::GUID;

const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

pub fn outputs() -> Vec<String> {
    std::thread::spawn(|| unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return Vec::new();
        }
        let names = active().unwrap_or_default();
        CoUninitialize();
        names
    })
    .join()
    .unwrap_or_default()
}

unsafe fn active() -> windows::core::Result<Vec<String>> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut names = Vec::new();
        for i in 0..all.GetCount()? {
            if let Some(name) = all.Item(i).ok().and_then(|device| name_of(&device)).filter(|name| !name.is_empty() && !names.contains(name)) {
                names.push(name);
            }
        }
        Ok(names)
    }
}

unsafe fn name_of(device: &IMMDevice) -> Option<String> {
    unsafe {
        let mut value = device.OpenPropertyStore(STGM_READ).ok()?.GetValue(&FRIENDLY_NAME).ok()?;
        let inner = &value.Anonymous.Anonymous;
        let name = (inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null()).then(|| inner.Anonymous.pwszVal.to_string().ok()).flatten();
        let _ = PropVariantClear(&mut value);
        name
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_output_is_listed_once_by_name() {
        let all = super::outputs();
        println!("{all:?}");
        assert!(all.iter().enumerate().all(|(i, name)| !name.is_empty() && !all[..i].contains(name)));
    }
}
