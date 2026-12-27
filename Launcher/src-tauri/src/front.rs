use tauri::{AppHandle, Manager};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, MessageBoxW, ASFW_ANY, IDYES, MB_ICONERROR, MB_SETFOREGROUND, MB_YESNO};

fn event_name(product: &str) -> HSTRING {
    HSTRING::from(format!("Local\\{product} show window"))
}

pub const NO_WINDOW: &str = "Leila could not open its window.\n\nRestart Windows, then try again. If it happens again, install the newest graphics driver.";
pub const NO_WEBVIEW: &str = "Windows is missing Microsoft Edge WebView2, a small free part that Leila needs to show its window.\n\nOpen Microsoft's download page now? Install it, then start Leila again.";
pub const WEBVIEW_PAGE: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";
pub const ALREADY_OPEN: &str = "Leila is already open, but its window did not answer.\n\nWait a moment and try again. If nothing changes, restart Windows.";
const STOPPED: &str = "Something went wrong and Leila had to close.\n\nStart it again. If it happens again, restart Windows.";

pub fn settings_blocked(folder: &std::path::Path) -> String {
    format!(
        "Leila cannot use its settings folder:\n{}\n\nA security program may be blocking it. Allow Leila there, then start it again. If that does not help, restart Windows.",
        folder.display()
    )
}

pub fn tell(text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(crate::config::TITLE), MB_ICONERROR | MB_SETFOREGROUND);
    }
}

pub fn offer(text: &str) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(crate::config::TITLE), MB_YESNO | MB_ICONERROR | MB_SETFOREGROUND) == IDYES }
}

pub fn explain_crashes() {
    static TOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before(info);
        if !TOLD.swap(true, std::sync::atomic::Ordering::SeqCst) {
            tell(STOPPED);
        }
    }));
}

pub fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn ask(product: &str) -> bool {
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, &event_name(product)) else { return false };
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let asked = SetEvent(event).is_ok();
        let _ = CloseHandle(event);
        asked
    }
}

pub fn ask_running() -> bool {
    (0..15).any(|_| {
        ask(crate::config::PRODUCT) || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            false
        }
    })
}

fn listen(product: &str, asked: impl Fn() + Send + 'static) -> bool {
    let Ok(event) = (unsafe { CreateEventW(None, false, false, &event_name(product)) }) else { return false };
    let event = event.0 as usize;
    std::thread::spawn(move || {
        while unsafe { WaitForSingleObject(HANDLE(event as *mut _), INFINITE) } == WAIT_OBJECT_0 {
            asked();
        }
    });
    true
}

pub fn answer(app: AppHandle) {
    listen(crate::config::PRODUCT, move || {
        app.state::<std::sync::Arc<crate::launch::Shared>>().leaving.store(false, std::sync::atomic::Ordering::SeqCst);
        show(&app)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_reaches_the_first() {
        let product = format!("Leila test {}", std::process::id());
        assert!(!ask(&product));
        let (tell, told) = std::sync::mpsc::channel();
        assert!(listen(&product, move || {
            let _ = tell.send(());
        }));
        for _ in 0..2 {
            assert!(ask(&product));
            told.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        }
    }
}
