use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::HRESULT;

const E_NOTFOUND: HRESULT = HRESULT(0x8007_0490_u32 as i32);

pub const NO_OUTPUT_NOTICE: [&str; 3] = [
    "NO AUDIO OUTPUT: THE GAME FREEZES WHEN LOADING",
    "TURN ON A PLAYBACK DEVICE (EVEN A VIRTUAL ONE)",
    "IN WINDOWS SOUND SETTINGS, THEN START AGAIN",
];

pub fn has_playback_device() -> Option<bool> {
    std::thread::Builder::new()
        .name("leila audio output check".into())
        .spawn(ask)
        .ok()?
        .join()
        .ok()
        .flatten()
}

fn ask() -> Option<bool> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let answer = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .ok()
            .and_then(|devices| match devices.GetDefaultAudioEndpoint(eRender, eConsole) {
                Ok(_) => Some(true),
                Err(e) if e.code() == E_NOTFOUND => Some(false),
                Err(_) => None,
            });
        CoUninitialize();
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_fits_the_picture() {
        for line in NO_OUTPUT_NOTICE {
            assert!(line.len() <= 52, "{line}");
            assert!(
                line.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || " .,:()/-+".contains(c)),
                "{line}"
            );
        }
    }

    #[test]
    fn asking_does_not_fail() {
        let _ = has_playback_device();
    }
}
