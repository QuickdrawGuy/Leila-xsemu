pub fn asked() -> bool {
    asked_for(std::env::var("LEILA_KEEP_AWAKE").ok().as_deref())
}

fn asked_for(value: Option<&str>) -> bool {
    value != Some("0")
}

#[cfg(windows)]
#[must_use = "the request is let go as soon as the guard is dropped"]
pub struct Awake {
    request: *mut std::ffi::c_void,
}

#[cfg(not(windows))]
#[must_use = "the request is let go as soon as the guard is dropped"]
pub struct Awake;

#[cfg(windows)]
pub fn hold() -> Option<Awake> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Power::{
        PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired,
        PowerSetRequest,
    };
    use windows_sys::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT,
    };

    let mut reason: Vec<u16> = "Leila: the title is running\0".encode_utf16().collect();
    let mut context = REASON_CONTEXT {
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        ..Default::default()
    };
    context.Reason.SimpleReasonString = reason.as_mut_ptr();
    let request = unsafe { PowerCreateRequest(&context) };
    if request.is_null() || request as isize == -1 {
        tracing::info!("the screen's power request was not created");
        return None;
    }
    for flag in [PowerRequestDisplayRequired, PowerRequestSystemRequired] {
        if unsafe { PowerSetRequest(request, flag) } == 0 {
            tracing::info!(flag, "the screen's power request was refused");
            unsafe {
                windows_sys::Win32::System::Power::PowerClearRequest(
                    request,
                    PowerRequestDisplayRequired,
                );
                CloseHandle(request);
            }
            return None;
        }
    }
    Some(Awake { request })
}

#[cfg(not(windows))]
pub fn hold() -> Option<Awake> {
    None
}

#[cfg(windows)]
impl Drop for Awake {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Power::{
            PowerClearRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired,
        };
        unsafe {
            for flag in [PowerRequestDisplayRequired, PowerRequestSystemRequired] {
                PowerClearRequest(self.request, flag);
            }
            CloseHandle(self.request);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_on_unless_asked_off() {
        assert!(asked_for(None));
        assert!(asked_for(Some("1")));
        assert!(!asked_for(Some("0")));
    }

    #[cfg(windows)]
    #[test]
    fn a_request_is_taken_and_let_go() {
        if let Some(held) = hold() {
            drop(held);
        }
        if let Some(held) = hold() {
            drop(held);
        }
    }
}
