#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR, w};

use crate::{HleModule, hle_export};

type Routine = extern "system" fn(flag: u8, context: *mut c_void);

type Registration = (usize, Routine, usize);

struct NotificationState {
    entries: Vec<Registration>,
    running: Vec<(usize, ThreadId)>,
}

struct Notifications {
    state: Mutex<NotificationState>,
    done: Condvar,
}

impl Notifications {
    const fn new() -> Self {
        Self {
            state: Mutex::new(NotificationState {
                entries: Vec::new(),
                running: Vec::new(),
            }),
            done: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, NotificationState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn len(&self) -> usize {
        self.lock().entries.len()
    }

    fn register(
        &self,
        routine: Option<Routine>,
        context: *mut c_void,
        registration: *mut usize,
    ) -> u32 {
        let Some(routine) = routine else {
            return ERROR_INVALID_PARAMETER;
        };
        if registration.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut state = self.lock();
        unsafe { registration.write(id) };
        state.entries.push((id, routine, context as usize));
        0
    }

    fn unregister(&self, registration: usize) {
        let me = std::thread::current().id();
        let mut state = self.lock();
        state.entries.retain(|&(id, ..)| id != registration);
        while state
            .running
            .iter()
            .any(|&(id, thread)| id == registration && thread != me)
        {
            state = self.done.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn notify(&self, flag: u8) {
        let ids: Vec<usize> = self.lock().entries.iter().map(|&(id, ..)| id).collect();
        let me = std::thread::current().id();
        for id in ids {
            let target = {
                let mut state = self.lock();
                let found = state
                    .entries
                    .iter()
                    .find(|&&(entry_id, ..)| entry_id == id)
                    .map(|&(_, routine, context)| (routine, context));
                if found.is_some() {
                    state.running.push((id, me));
                }
                found
            };
            let Some((routine, context)) = target else {
                continue;
            };
            let _active = Active {
                notifications: self,
                id,
                thread: me,
            };
            routine(flag, context as *mut c_void);
        }
    }
}

struct Active<'a> {
    notifications: &'a Notifications,
    id: usize,
    thread: ThreadId,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        let mut state = self.notifications.lock();
        if let Some(pos) = state
            .running
            .iter()
            .rposition(|&(id, thread)| id == self.id && thread == self.thread)
        {
            state.running.swap_remove(pos);
        }
        drop(state);
        self.notifications.done.notify_all();
    }
}

static ROUTINES: Notifications = Notifications::new();

static CONSTRAINED: Notifications = Notifications::new();

const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);

const ERROR_INVALID_PARAMETER: u32 = 87;

pub extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    ROUTINES.register(routine, context, registration)
}

pub extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    ROUTINES.unregister(registration);
}

pub extern "system" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    CONSTRAINED.register(routine, context, registration)
}

pub extern "system" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    CONSTRAINED.unregister(registration);
}

const TITLE_PROC: PCWSTR = w!("leila.wndproc");
const BACKDROP_PROP: PCWSTR = w!("leila.backdrop");

pub(super) fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1" || (name == "LEILA_FULLSCREEN" && v == "stretch"))
}

fn ensure_dpi_aware() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("LEILA_DPI_AWARE").is_some_and(|v| v == "0") {
            return;
        }
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        const PER_MONITOR_AWARE_V2: isize = -4;
        unsafe {
            let user32 = GetModuleHandleW(w!("user32.dll"));
            if !user32.is_null()
                && let Some(proc) = GetProcAddress(user32, c"SetProcessDpiAwarenessContext".as_ptr().cast())
            {
                let set_dpi: unsafe extern "system" fn(isize) -> i32 = std::mem::transmute(proc);
                let ok = set_dpi(PER_MONITOR_AWARE_V2);
                tracing::info!(ok = ok != 0, "per-monitor v2 DPI awareness requested");
            }
        }
    });
}

fn fullscreen_box(
    screen_w: i32,
    screen_h: i32,
    content_w: i32,
    content_h: i32,
    stretch: bool,
) -> (i32, i32, i32, i32) {
    if stretch || content_w <= 0 || content_h <= 0 || screen_w <= 0 || screen_h <= 0 {
        return (0, 0, screen_w, screen_h);
    }
    let scale = f64::min(
        f64::from(screen_w) / f64::from(content_w),
        f64::from(screen_h) / f64::from(content_h),
    );
    let w = ((f64::from(content_w) * scale).round() as i32).clamp(1, screen_w);
    let h = ((f64::from(content_h) * scale).round() as i32).clamp(1, screen_h);
    ((screen_w - w) / 2, (screen_h - h) / 2, w, h)
}

fn spawn_backdrop(hwnd: HWND, screen_w: i32, screen_h: i32) {
    use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    static CLASS: std::sync::Once = std::sync::Once::new();
    const CLASS_NAME: PCWSTR = w!("LeilaBackdrop");
    unsafe {
        CLASS.call_once(|| {
            let wc = wm::WNDCLASSEXW {
                cbSize: size_of::<wm::WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(wm::DefWindowProcW),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: GetModuleHandleW(std::ptr::null()),
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: GetStockObject(BLACK_BRUSH),
                lpszMenuName: std::ptr::null(),
                lpszClassName: CLASS_NAME,
                hIconSm: std::ptr::null_mut(),
            };
            let _ = wm::RegisterClassExW(&wc);
        });
        let backdrop = wm::CreateWindowExW(
            wm::WS_EX_TOOLWINDOW | wm::WS_EX_NOACTIVATE,
            CLASS_NAME,
            w!(""),
            wm::WS_POPUP | wm::WS_DISABLED,
            0,
            0,
            screen_w,
            screen_h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        );
        if !backdrop.is_null() {
            wm::SetPropW(hwnd, BACKDROP_PROP, backdrop);
            wm::SetWindowPos(
                backdrop,
                hwnd,
                0,
                0,
                screen_w,
                screen_h,
                wm::SWP_NOACTIVATE | wm::SWP_SHOWWINDOW,
            );
        }
    }
}

fn fullscreen(hwnd: HWND, orig_w: i32, orig_h: i32) {
    if !enabled("LEILA_FULLSCREEN") {
        return;
    }
    ensure_dpi_aware();
    let stretch = std::env::var_os("LEILA_FULLSCREEN").is_some_and(|v| v == "stretch");
    unsafe {
        let (cw, ch) = if orig_w > 0 && orig_h > 0 {
            (orig_w, orig_h)
        } else {
            let mut client = RECT::default();
            if wm::GetClientRect(hwnd, &mut client) != 0 {
                (client.right - client.left, client.bottom - client.top)
            } else {
                (0, 0)
            }
        };
        let (sw, sh) = std::env::var("LEILA_FULLSCREEN_RES")
            .ok()
            .as_deref()
            .and_then(parse_window_limit)
            .unwrap_or_else(|| (wm::GetSystemMetrics(wm::SM_CXSCREEN), wm::GetSystemMetrics(wm::SM_CYSCREEN)));
        let (x, y, width, height) = fullscreen_box(sw, sh, cw, ch, stretch);
        enter_borderless(hwnd, RECT { left: x, top: y, right: x + width, bottom: y + height });
        let bars = std::env::var_os("LEILA_FULLSCREEN_BARS").is_none_or(|v| v != "0");
        if bars && cw >= 320 && ch >= 200 && (width < sw || height < sh) {
            spawn_backdrop(hwnd, sw, sh);
        }
        tracing::info!(
            screen = ?(sw, sh),
            content = ?(cw, ch),
            placed = ?(x, y, width, height),
            stretch,
            "borderless fullscreen applied"
        );
    }
}

fn borderless_style(style: u32, ex: u32) -> (u32, u32) {
    (
        (style & !wm::WS_OVERLAPPEDWINDOW) | wm::WS_POPUP,
        ex & !(wm::WS_EX_CLIENTEDGE | wm::WS_EX_WINDOWEDGE | wm::WS_EX_DLGMODALFRAME | wm::WS_EX_STATICEDGE),
    )
}

struct Windowed {
    window: usize,
    style: u32,
    ex: u32,
    rect: RECT,
}
static WINDOWED: Mutex<Option<Windowed>> = Mutex::new(None);

unsafe fn enter_borderless(hwnd: HWND, area: RECT) {
    unsafe {
        let style = wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32;
        let ex = wm::GetWindowLongW(hwnd, wm::GWL_EXSTYLE) as u32;
        let mut rect = RECT::default();
        wm::GetWindowRect(hwnd, &mut rect);
        *WINDOWED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Windowed { window: hwnd as usize, style, ex, rect });
        let (style, ex) = borderless_style(style, ex);
        wm::SetWindowLongW(hwnd, wm::GWL_STYLE, style as i32);
        wm::SetWindowLongW(hwnd, wm::GWL_EXSTYLE, ex as i32);
        wm::SetWindowPos(hwnd, std::ptr::null_mut(), area.left, area.top, area.right - area.left, area.bottom - area.top,
            wm::SWP_FRAMECHANGED | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE);
    }
}

fn toggle_fullscreen(hwnd: HWND) {
    use windows_sys::Win32::Graphics::Gdi as gdi;
    unsafe {
        let saved = {
            let mut windowed = WINDOWED.lock().unwrap_or_else(|e| e.into_inner());
            if windowed.as_ref().is_some_and(|w| w.window == hwnd as usize) { windowed.take() } else { None }
        };
        if let Some(saved) = saved {
            let backdrop = wm::RemovePropW(hwnd, BACKDROP_PROP);
            if !backdrop.is_null() {
                wm::DestroyWindow(backdrop);
            }
            wm::SetWindowLongW(hwnd, wm::GWL_STYLE, saved.style as i32);
            wm::SetWindowLongW(hwnd, wm::GWL_EXSTYLE, saved.ex as i32);
            let r = saved.rect;
            wm::SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top,
                wm::SWP_FRAMECHANGED | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE);
            return;
        }
        let mut info: gdi::MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<gdi::MONITORINFO>() as u32;
        let monitor = gdi::MonitorFromWindow(hwnd, gdi::MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() || gdi::GetMonitorInfoW(monitor, &mut info) == 0 {
            return;
        }
        enter_borderless(hwnd, info.rcMonitor);
    }
}

fn is_alt_enter(message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
    let alt = lparam & (1 << 29) != 0;
    match message {
        wm::WM_SYSKEYDOWN | wm::WM_SYSKEYUP => alt && wparam == VK_RETURN as usize,
        wm::WM_SYSCHAR => alt && wparam == 0x0d,
        _ => false,
    }
}

fn english_input() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;
    if !enabled("LEILA_IME_ENGLISH") {
        return;
    }
    unsafe {
        static ENGLISH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let layout = *ENGLISH.get_or_init(|| {
            let mut layouts = vec![std::ptr::null_mut(); kb::GetKeyboardLayoutList(0, std::ptr::null_mut()).max(0) as usize];
            let count = kb::GetKeyboardLayoutList(layouts.len() as i32, layouts.as_mut_ptr()).max(0) as usize;
            let found = layouts.iter().take(count).find(|&&h| h as usize & 0xffff_ffff == 0x0409_0409).copied();
            if found.is_none() { tracing::warn!("en-US keyboard layout unavailable; keeping current input language"); }
            found.unwrap_or(std::ptr::null_mut()) as usize
        });
        if layout != 0 { kb::ActivateKeyboardLayout(layout as kb::HKL, 0); }
    }
}

#[derive(Default)]
struct MouseCapture {
    window: usize,
    center: (i32, i32),
    reference: Option<(i32, i32)>,
    hidden: i32,
}
static MOUSE_CAPTURE: std::sync::LazyLock<Mutex<MouseCapture>> =
    std::sync::LazyLock::new(|| Mutex::new(MouseCapture::default()));

fn mouse_capture_enabled() -> bool {
    use super::gameinput::{Controls, controls};

    match controls() {
        Controls::Auto | Controls::Keyboard => enabled("LEILA_MOUSE_CAPTURE"),
        Controls::Gamepad | Controls::DualSense => false,
    }
}

static MOUSE_DRAGGING: AtomicBool = AtomicBool::new(false);

pub(crate) fn mouse_dragging() -> bool {
    MOUSE_DRAGGING.load(Ordering::Relaxed)
}

fn capture_mouse(hwnd: HWND, active: bool) {
    if super::gameinput::native_mouse_enabled() || !mouse_capture_enabled() || offscreen() { return; }
    let mut state = MOUSE_CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        if active && !wm::GetParent(hwnd).is_null() { return; }
        let active = active
            && !MOUSE_DRAGGING.load(Ordering::Relaxed)
            && wm::GetForegroundWindow() == hwnd
            && wm::IsIconic(hwnd) == 0;
        if !active {
            if state.window == hwnd as usize {
                wm::ClipCursor(std::ptr::null());
                for _ in 0..state.hidden { wm::ShowCursor(1); }
                *state = MouseCapture::default();
            }
            return;
        }
        if state.window != 0 && state.window != hwnd as usize { return; }
        let (mut area, mut origin) = (RECT::default(), POINT::default());
        if wm::GetClientRect(hwnd, &mut area) == 0 || ClientToScreen(hwnd, &mut origin) == 0
            || area.right <= 0 || area.bottom <= 0 { return; }
        let center = (origin.x + area.right / 2, origin.y + area.bottom / 2);
        area.left += origin.x; area.right += origin.x;
        area.top += origin.y; area.bottom += origin.y;
        if wm::ClipCursor(&area) == 0 { return; }
        if state.window == 0 {
            state.hidden = 1 + (wm::ShowCursor(0) + 1).max(0);
            for _ in 1..state.hidden { wm::ShowCursor(0); }
        }
        if state.center != center { state.reference = None; }
        state.window = hwnd as usize;
        state.center = center;
    }
}

pub(super) fn captured_mouse_delta(menu_open: bool) -> Option<(i64, i64)> {
    if super::gameinput::native_mouse_enabled() || !mouse_capture_enabled() { return None; }
    let mut state = MOUSE_CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        if state.window == 0
            || MOUSE_DRAGGING.load(Ordering::Relaxed)
            || wm::GetForegroundWindow() as usize != state.window
        {
            return None;
        }
        if menu_open {
            state.reference = None;
            return Some((0, 0));
        }
        let mut point = POINT::default();
        if wm::GetCursorPos(&mut point) == 0 { state.reference = None; return None; }
        let point = (point.x, point.y);
        let warp = std::env::var_os("LEILA_MOUSE_WARP").is_some_and(|v| v == "1");
        let warped = (warp && wm::SetCursorPos(state.center.0, state.center.1) != 0)
            .then_some(state.center);
        Some(mouse_motion(&mut state.reference, point, warped))
    }
}

fn mouse_motion(reference: &mut Option<(i32, i32)>, point: (i32, i32), warped: Option<(i32, i32)>) -> (i64, i64) {
    let delta = reference.map_or((0, 0), |(x, y)|
        (i64::from(point.0) - i64::from(x), i64::from(point.1) - i64::from(y)));
    *reference = Some(warped.unwrap_or(point));
    delta
}

pub extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (orig_w, orig_h) = (width, height);
    let (x, y, width, height) = fit(parent, x, y, width, height);
    let (ex_style, x, y) = offscreen_at_creation(parent, ex_style, x, y);
    let hwnd = unsafe {
        wm::CreateWindowExW(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd, orig_w, orig_h);
    hwnd
}

pub extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (orig_w, orig_h) = (width, height);
    let (x, y, width, height) = fit(parent, x, y, width, height);
    let (ex_style, x, y) = offscreen_at_creation(parent, ex_style, x, y);
    let hwnd = unsafe {
        wm::CreateWindowExA(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd, orig_w, orig_h);
    hwnd
}

fn offscreen() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WINDOW_OFFSCREEN").is_some_and(|v| v == "1"))
}

const OFFSCREEN: i32 = -32000;

fn offscreen_at_creation(parent: HWND, ex_style: u32, x: i32, y: i32) -> (u32, i32, i32) {
    if !offscreen() || !parent.is_null() {
        return (ex_style, x, y);
    }
    tracing::info!("the title's window is kept off the screen (LEILA_WINDOW_OFFSCREEN=1)");
    (ex_style | wm::WS_EX_TOOLWINDOW | wm::WS_EX_NOACTIVATE, OFFSCREEN, OFFSCREEN)
}

fn fit(parent: HWND, x: i32, y: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    if parent.is_null() && width >= 320 && height >= 200 {
        ensure_dpi_aware();
    }
    let mut area = RECT::default();
    let known =
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    let limit = window_limit();
    let fitted = fit_with_limit(&area, width, height, limit);
    if !parent.is_null() || known == 0 {
        return (x, y, width, height);
    }
    if fitted == (width, height) {
        if x == 0 && y == 0 && width >= 320 && height >= 200 {
            let left = area.left + (area.right - area.left - width) / 2;
            let top = area.top + (area.bottom - area.top - height) / 2;
            return (left, top, width, height);
        }
        return (x, y, width, height);
    }
    tracing::info!(width, height, to = ?fitted, ?limit, "title window fitted to the screen");
    let (w, h) = fitted;
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

fn parse_window_limit(value: &str) -> Option<(i32, i32)> {
    let (width, height) = value.trim().split_once(['x', 'X'])?;
    let (width, height) = (width.trim().parse().ok()?, height.trim().parse().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn window_limit() -> Option<(i32, i32)> {
    static LIMIT: std::sync::OnceLock<Option<(i32, i32)>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let value = std::env::var_os("LEILA_WINDOW_MAX")?;
        let parsed = value.to_str().and_then(parse_window_limit);
        if parsed.is_none() {
            tracing::warn!(
                ?value,
                "ignoring invalid LEILA_WINDOW_MAX; expected positive WIDTHxHEIGHT"
            );
        }
        parsed
    })
}

fn fit_with_limit(
    area: &RECT,
    width: i32,
    height: i32,
    limit: Option<(i32, i32)>,
) -> (i32, i32) {
    let Some((max_width, max_height)) = limit else {
        return fit_into(area, width, height);
    };
    let bounded = RECT {
        left: 0,
        top: 0,
        right: (area.right - area.left).min(max_width),
        bottom: (area.bottom - area.top).min(max_height),
    };
    fit_into(&bounded, width, height)
}

fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

fn hook(hwnd: HWND, orig_w: i32, orig_h: i32) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let title = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        wm::SetPropW(hwnd, TITLE_PROC, title as *mut c_void);
        wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, window_proc as *const () as isize);
        if wm::GetParent(hwnd).is_null() && !offscreen() {
            fullscreen(hwnd, orig_w, orig_h);
            english_input();
            super::icon::start(hwnd);
            super::theme::apply(hwnd);
            capture_mouse(hwnd, true);
        }
    }
    super::gameinput::register_raw_mouse(hwnd);
}

fn client_xy(lparam: LPARAM) -> (i32, i32) {
    let bits = lparam as usize;
    let x = ((bits & 0xffff) as u16) as i16;
    let y = (((bits >> 16) & 0xffff) as u16) as i16;
    (i32::from(x), i32::from(y))
}

fn client_size(hwnd: HWND) -> Option<(i32, i32)> {
    if hwnd.is_null() {
        return None;
    }
    let mut rect = RECT::default();
    if unsafe { wm::GetClientRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    (w > 0 && h > 0).then_some((w, h))
}

fn wheel_client_xy(hwnd: HWND) -> Option<(i32, i32)> {
    if hwnd.is_null() {
        return None;
    }
    let mut pt = POINT::default();
    unsafe {
        if wm::GetCursorPos(&mut pt) == 0 || ScreenToClient(hwnd, &mut pt) == 0 {
            return None;
        }
    }
    Some((pt.x, pt.y))
}

fn release_drag_capture(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == wm::WM_SETCURSOR
        && (lparam as u16) == wm::HTCLIENT as u16
        && !super::gameinput::native_mouse_enabled()
        && unsafe { wm::GetForegroundWindow() } == hwnd
    {
        let menu = leila_gpu::menu_open();
        unsafe {
            wm::SetCursor(if menu { wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW) } else { std::ptr::null_mut() })
        };
        return 1;
    }
    if message == wm::WM_SETFOCUS {
        english_input();
    }
    if message == wm::WM_SETICON && !super::icon::is_ours(lparam) {
        tracing::debug!(big = wparam == wm::ICON_BIG as usize, "icon: the title set its own");
        if super::icon::has_ours() {
            return 0;
        }
    }
    if message == wm::WM_SETTINGCHANGE && unsafe { wm::GetParent(hwnd) }.is_null() {
        super::theme::apply_for_setting(hwnd, lparam);
    }
    if message == wm::WM_MOUSEWHEEL {
        super::gameinput::mnk::wheel_scroll(hwnd, ((wparam >> 16) as u16 as i16).into());
    }
    let top_level = message == wm::WM_CLOSE && unsafe { wm::GetParent(hwnd) }.is_null();
    if let Some(why) = close_request(message, wparam, top_level) {
        super::gameinput::on_window_unfocused(hwnd);
        end_title(why, Box::new(|| {}));
        return 0;
    }
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    let _ = super::gameinput::mnk::note_button(message, wparam);
    if matches!(
        message,
        wm::WM_KEYDOWN
            | wm::WM_LBUTTONDOWN
            | wm::WM_RBUTTONDOWN
            | wm::WM_MBUTTONDOWN
            | wm::WM_XBUTTONDOWN
            | wm::WM_MOUSEWHEEL
    ) {
        leila_gpu::frame::note_input_activity();
    }
    let f1_open = leila_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed);
    match message {
        wm::WM_SETCURSOR => {
            if super::gameinput::native_mouse_enabled()
                && (lparam & 0xffff) == wm::HTCLIENT as isize
            {
                unsafe {
                    if super::gameinput::mouse_captured() {
                        wm::SetCursor(std::ptr::null_mut());
                    } else if !f1_open && super::gameinput::is_map_dragging() {
                        wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_SIZEALL));
                    } else {
                        wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW));
                    }
                }
                return 1;
            }
        }
        wm::WM_INPUT => {
            if super::gameinput::mouse_captured() {
                super::gameinput::on_raw_input(hwnd, lparam);
                return 0;
            }
        }
        wm::WM_KILLFOCUS => {
            MOUSE_DRAGGING.store(false, Ordering::Relaxed);
            super::gameinput::mnk::forget_buttons();
            release_drag_capture(hwnd);
            capture_mouse(hwnd, false);
            super::gameinput::on_window_unfocused(std::ptr::null_mut());
        }
        wm::WM_NCDESTROY => {
            MOUSE_DRAGGING.store(false, Ordering::Relaxed);
            super::gameinput::mnk::forget_buttons();
            release_drag_capture(hwnd);
            capture_mouse(hwnd, false);
            super::gameinput::on_window_unfocused(hwnd);
        }
        wm::WM_ENTERSIZEMOVE | wm::WM_NCLBUTTONDOWN => {
            MOUSE_DRAGGING.store(true, Ordering::Relaxed);
            capture_mouse(hwnd, false);
        }
        wm::WM_EXITSIZEMOVE => {
            if MOUSE_DRAGGING.swap(false, Ordering::Relaxed) {
                capture_mouse(hwnd, true);
            }
        }
        wm::WM_MOUSEMOVE if !f1_open => {
            let (x, y) = client_xy(lparam);
            super::gameinput::on_ui_mouse_move(hwnd, x, y, client_size(hwnd));
        }
        wm::WM_LBUTTONDOWN => {
            MOUSE_DRAGGING.store(false, Ordering::Relaxed);
            capture_mouse(hwnd, true);
            if !f1_open {
                let (x, y) = client_xy(lparam);
                let size = client_size(hwnd);
                if super::gameinput::on_client_lbutton_down(hwnd, x, y, size) {
                    return 0;
                }
                if crate::mousehook::is_map_active() && super::gameinput::menu_mouse_enabled() {
                    unsafe { SetCapture(hwnd) };
                }
            }
        }
        wm::WM_LBUTTONUP => {
            super::gameinput::on_lbutton_up(hwnd);
            if !super::gameinput::is_ui_map_button_held() {
                release_drag_capture(hwnd);
            }
        }
        wm::WM_RBUTTONDOWN if !f1_open => {
            let (x, y) = client_xy(lparam);
            super::gameinput::on_ui_rbutton_down(hwnd, x, y, client_size(hwnd));
        }
        wm::WM_RBUTTONUP => {
            super::gameinput::on_rbutton_up();
        }
        wm::WM_MBUTTONDOWN if !f1_open => {
            let (x, y) = client_xy(lparam);
            super::gameinput::on_ui_mbutton_down(hwnd, x, y, client_size(hwnd));
            if crate::mousehook::is_map_active() && super::gameinput::menu_mouse_enabled() {
                unsafe { SetCapture(hwnd) };
            }
        }
        wm::WM_MBUTTONUP => {
            super::gameinput::on_mbutton_up(hwnd);
            if !super::gameinput::is_ui_map_button_held() {
                release_drag_capture(hwnd);
            }
        }
        wm::WM_XBUTTONDOWN if !f1_open => {
            let button = ((wparam >> 16) & 0xffff) as u16;
            super::gameinput::on_ui_xbutton_down(button);
        }
        wm::WM_XBUTTONUP => {
            let button = ((wparam >> 16) & 0xffff) as u16;
            super::gameinput::on_ui_xbutton_up(button);
        }
        wm::WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as u16) as i16;
            if f1_open {
                leila_gpu::push_settings_menu_wheel(delta);
                return 0;
            } else if super::gameinput::mouse_captured() {
                super::gameinput::on_mouse_wheel(delta);
                return 0;
            } else if crate::mousehook::is_menu_or_paused()
                && super::gameinput::menu_mouse_enabled()
            {
                if let Some((x, y)) = wheel_client_xy(hwnd) {
                    super::gameinput::refresh_ui_cursor(x, y, client_size(hwnd));
                }
                super::gameinput::on_ui_mouse_wheel(delta);
                return 0;
            }
        }
        wm::WM_KEYDOWN if (lparam & (1 << 30)) == 0 && !f1_open => match wparam as u32 {
            0x77 if super::gameinput::native_mouse_enabled() => {
                crate::mousehook::toggle_vehicle_auto_center();
                return 0;
            }
            0x78 => {
                super::gameinput::toggle_user_mouse_capture(hwnd);
                return 0;
            }
            0xDB if super::gameinput::native_mouse_enabled() => {
                super::gameinput::adjust_mouse_sensitivity(1.0 / 1.15);
                return 0;
            }
            0xDD if super::gameinput::native_mouse_enabled() => {
                super::gameinput::adjust_mouse_sensitivity(1.15);
                return 0;
            }
            _ => {}
        },
        wm::WM_ACTIVATE => {
            let active = wparam & 0xffff != wm::WA_INACTIVE as usize;
            if !active {
                MOUSE_DRAGGING.store(false, Ordering::Relaxed);
            }
            capture_mouse(hwnd, active);
            if active {
                unsafe {
                    let backdrop = wm::GetPropW(hwnd, BACKDROP_PROP);
                    if !backdrop.is_null() {
                        wm::SetWindowPos(
                            backdrop,
                            hwnd,
                            0,
                            0,
                            0,
                            0,
                            wm::SWP_NOMOVE | wm::SWP_NOSIZE | wm::SWP_NOACTIVATE,
                        );
                    }
                }
            }
        }
        wm::WM_ACTIVATEAPP if wparam == 0 => {
            release_drag_capture(hwnd);
            super::gameinput::on_window_unfocused(std::ptr::null_mut());
        }
        wm::WM_SETFOCUS => capture_mouse(hwnd, true),
        wm::WM_MOVE | wm::WM_SIZE => {
            if !MOUSE_DRAGGING.load(Ordering::Relaxed) {
                capture_mouse(hwnd, true);
            }
            super::gameinput::refresh_cursor_clip(hwnd);
        }
        _ => {}
    }
    if is_alt_enter(message, wparam, lparam) {
        if message == wm::WM_SYSKEYDOWN && lparam & (1 << 30) == 0 && unsafe { wm::GetParent(hwnd) }.is_null() {
            toggle_fullscreen(hwnd);
        }
        return 0;
    }
    if message == wm::WM_WINDOWPOSCHANGING
        && lparam != 0
        && offscreen()
        && unsafe { wm::GetParent(hwnd) }.is_null()
    {
        let pos = unsafe { &mut *(lparam as *mut wm::WINDOWPOS) };
        pos.x = OFFSCREEN;
        pos.y = OFFSCREEN;
        pos.flags = (pos.flags & !wm::SWP_NOMOVE) | wm::SWP_NOACTIVATE;
    }
    if super::gameinput::pads_only() && keys_or_mouse(message) {
        return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    unsafe {
        let title = wm::GetPropW(hwnd, TITLE_PROC);
        if message == wm::WM_NCDESTROY {
            let backdrop = wm::RemovePropW(hwnd, BACKDROP_PROP);
            if !backdrop.is_null() {
                wm::DestroyWindow(backdrop);
            }
            wm::RemovePropW(hwnd, TITLE_PROC);
        }
        let title = std::mem::transmute::<*mut c_void, wm::WNDPROC>(title);
        wm::CallWindowProcW(title, hwnd, message, wparam, lparam)
    }
}

fn close_request(message: u32, wparam: WPARAM, top_level: bool) -> Option<&'static str> {
    match message {
        wm::WM_SYSCOMMAND if wparam & 0xFFF0 == wm::SC_CLOSE as usize => Some("window closed"),
        wm::WM_CLOSE if top_level => Some("window closed (WM_CLOSE)"),
        _ => None,
    }
}

pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!(
        constrained = CONSTRAINED.len(),
        routines = ROUTINES.len(),
        "{why}: suspending the title"
    );
    leila_gpu::log_defrag_counters();
    let then = std::sync::Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("{how}; ending the title");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    std::thread::spawn(move || {
        constrain_then_suspend(&CONSTRAINED, &ROUTINES);
        finish("title suspended");
    });
    std::thread::spawn(move || {
        std::thread::sleep(SUSPEND_DEADLINE);
        late("title did not finish suspending in time");
    });
}

fn constrain_then_suspend(constrain: &Notifications, suspend: &Notifications) {
    constrain.notify(1);
    suspend.notify(1);
}

const RELAUNCHED_FROM: &str = "LEILA_RELAUNCHED_FROM";

pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    let mut me: HANDLE = std::ptr::null_mut();
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut me,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut command = std::process::Command::new(exe);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (me as usize).to_string());
        }
        command.spawn()
    });
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunched"),
        Err(e) => tracing::warn!(%e, "relaunch failed; the title just ends"),
    }
}

pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let Some(handle) = std::env::var(RELAUNCHED_FROM)
        .ok()
        .and_then(|h| h.parse::<usize>().ok())
    else {
        return;
    };
    unsafe { std::env::remove_var(RELAUNCHED_FROM) };
    let handle = handle as HANDLE;
    unsafe {
        WaitForSingleObject(handle, 30_000);
        CloseHandle(handle);
    }
}

fn end() {
    crate::modules::gameinput::stop_rumble();
    #[cfg(windows)]
    leila_gpu::pipeline::save_pipeline_cache();
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(RegisterAppConstrainedChangeNotification),
            hle_export!(UnregisterAppConstrainedChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}

#[cfg(windows)]
fn keys_or_mouse(message: u32) -> bool {
    message == 0x00FF || (0x0100..=0x0109).contains(&message) || (0x0200..=0x020E).contains(&message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_reference_handles_focus_reset_and_warp() {
        if !mouse_capture_enabled() { assert_eq!(captured_mouse_delta(false), None); }
        let mut reference = None;
        assert_eq!(mouse_motion(&mut reference, (480, 390), None), (0, 0));
        assert_eq!(mouse_motion(&mut reference, (500, 400), None), (20, 10));
        reference = None;
        assert_eq!(mouse_motion(&mut reference, (500, 400), Some((960, 540))), (0, 0));
        assert_eq!(mouse_motion(&mut reference, (970, 535), Some((960, 540))), (10, -5));
        assert_eq!(mouse_motion(&mut reference, (960, 540), None), (0, 0));
        assert_eq!(reference, Some((960, 540)));
    }

    extern "system" fn noop(_: u8, _: *mut c_void) {}

    #[test]
    fn registrations_come_and_go() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        UnregisterAppStateChangeNotification(a);
        let left: Vec<_> = ROUTINES.lock().entries.iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
        UnregisterAppStateChangeNotification(b);
    }

    #[test]
    fn constrained_registrations_come_and_go() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(None, std::ptr::null_mut(), &mut a),
            ERROR_INVALID_PARAMETER
        );
        UnregisterAppConstrainedChangeNotification(a);
        let left: Vec<_> = CONSTRAINED.lock().entries.iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
        UnregisterAppConstrainedChangeNotification(b);
    }

    static CALLS: Mutex<Vec<(usize, u8)>> = Mutex::new(Vec::new());

    extern "system" fn recording_routine(flag: u8, context: *mut c_void) {
        CALLS.lock().unwrap().push((context as usize, flag));
    }

    #[test]
    fn constrained_routines_run_before_suspend_routines() {
        let constrain = Notifications::new();
        let suspend = Notifications::new();
        let mut id = 0;
        for ctx in [10usize, 11] {
            assert_eq!(
                constrain.register(Some(recording_routine), ctx as *mut c_void, &mut id),
                0
            );
        }
        for ctx in [20usize, 21] {
            assert_eq!(
                suspend.register(Some(recording_routine), ctx as *mut c_void, &mut id),
                0
            );
        }
        constrain_then_suspend(&constrain, &suspend);
        assert_eq!(*CALLS.lock().unwrap(), [(10, 1), (11, 1), (20, 1), (21, 1)]);
    }

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn unregister_waits_for_in_flight_lifecycle_callbacks() {
        use std::sync::mpsc;

        struct Context {
            entered: mpsc::Sender<()>,
            release: Mutex<mpsc::Receiver<()>>,
            destroyed: AtomicBool,
            saw_destroyed: AtomicBool,
        }

        extern "system" fn slow_routine(_: u8, ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<Context>() };
            let _ = ctx.entered.send(());
            let _ = ctx.release.lock().unwrap().recv();
            if ctx.destroyed.load(Ordering::Acquire) {
                ctx.saw_destroyed.store(true, Ordering::Release);
            }
        }

        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for is_constrained in [false, true] {
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let ctx = std::sync::Arc::new(Context {
                entered: entered_tx,
                release: Mutex::new(release_rx),
                destroyed: AtomicBool::new(false),
                saw_destroyed: AtomicBool::new(false),
            });
            let mut reg = 0usize;
            let raw = std::sync::Arc::as_ptr(&ctx) as *mut c_void;
            let rc = if is_constrained {
                RegisterAppConstrainedChangeNotification(Some(slow_routine), raw, &mut reg)
            } else {
                RegisterAppStateChangeNotification(Some(slow_routine), raw, &mut reg)
            };
            assert_eq!(rc, 0);

            let dispatch = std::thread::spawn(|| {
                constrain_then_suspend(&CONSTRAINED, &ROUTINES);
            });

            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("callback entered");

            let (unreg_tx, unreg_rx) = mpsc::channel();
            let ctx_unreg = ctx.clone();
            let unreg = std::thread::spawn(move || {
                if is_constrained {
                    UnregisterAppConstrainedChangeNotification(reg);
                } else {
                    UnregisterAppStateChangeNotification(reg);
                }
                ctx_unreg.destroyed.store(true, Ordering::Release);
                let _ = unreg_tx.send(());
            });

            let returned_early = unreg_rx.recv_timeout(Duration::from_millis(50)).is_ok();
            let _ = release_tx.send(());
            if !returned_early {
                unreg_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("unregister completed after callback returned");
            }
            dispatch.join().unwrap();
            unreg.join().unwrap();
            assert!(
                !returned_early && !ctx.saw_destroyed.load(Ordering::Acquire),
                "unregister returned while callback was still running (constrained={is_constrained}, returned_early={returned_early}, saw_destroyed={})",
                ctx.saw_destroyed.load(Ordering::Acquire),
            );
        }
    }

    #[test]
    fn unregister_skips_unstarted_sibling_and_suspend_callbacks() {
        struct UnregOther {
            called: AtomicBool,
            targets: [(bool, AtomicUsize); 2],
        }
        struct Flag(AtomicBool);

        extern "system" fn unreg_siblings(_: u8, ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<UnregOther>() };
            ctx.called.store(true, Ordering::SeqCst);
            for (is_constrained, target) in &ctx.targets {
                let id = target.load(Ordering::Acquire);
                if id != 0 {
                    if *is_constrained {
                        UnregisterAppConstrainedChangeNotification(id);
                    } else {
                        UnregisterAppStateChangeNotification(id);
                    }
                }
            }
        }
        extern "system" fn mark_called(_: u8, ctx: *mut c_void) {
            let flag = unsafe { &*ctx.cast::<Flag>() };
            flag.0.store(true, Ordering::SeqCst);
        }

        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let c1_ctx = UnregOther {
            called: AtomicBool::new(false),
            targets: [(true, AtomicUsize::new(0)), (false, AtomicUsize::new(0))],
        };
        let c2_ctx = Flag(AtomicBool::new(false));
        let s1_ctx = Flag(AtomicBool::new(false));
        let s2_ctx = UnregOther {
            called: AtomicBool::new(false),
            targets: [(false, AtomicUsize::new(0)), (false, AtomicUsize::new(0))],
        };
        let s3_ctx = Flag(AtomicBool::new(false));

        let (mut c1, mut c2, mut s1, mut s2, mut s3) = (0, 0, 0, 0, 0);
        assert_eq!(
            RegisterAppConstrainedChangeNotification(
                Some(unreg_siblings),
                (&raw const c1_ctx) as *mut c_void,
                &mut c1
            ),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(
                Some(mark_called),
                (&raw const c2_ctx) as *mut c_void,
                &mut c2
            ),
            0
        );
        assert_eq!(
            RegisterAppStateChangeNotification(
                Some(mark_called),
                (&raw const s1_ctx) as *mut c_void,
                &mut s1
            ),
            0
        );
        assert_eq!(
            RegisterAppStateChangeNotification(
                Some(unreg_siblings),
                (&raw const s2_ctx) as *mut c_void,
                &mut s2
            ),
            0
        );
        assert_eq!(
            RegisterAppStateChangeNotification(
                Some(mark_called),
                (&raw const s3_ctx) as *mut c_void,
                &mut s3
            ),
            0
        );
        c1_ctx.targets[0].1.store(c2, Ordering::Release);
        c1_ctx.targets[1].1.store(s1, Ordering::Release);
        s2_ctx.targets[0].1.store(s3, Ordering::Release);

        constrain_then_suspend(&CONSTRAINED, &ROUTINES);

        UnregisterAppConstrainedChangeNotification(c1);
        UnregisterAppConstrainedChangeNotification(c2);
        UnregisterAppStateChangeNotification(s1);
        UnregisterAppStateChangeNotification(s2);
        UnregisterAppStateChangeNotification(s3);

        assert!(c1_ctx.called.load(Ordering::SeqCst));
        assert!(s2_ctx.called.load(Ordering::SeqCst));
        assert!(
            !c2_ctx.0.load(Ordering::SeqCst),
            "unregistered sibling constrained callback must not run"
        );
        assert!(
            !s1_ctx.0.load(Ordering::SeqCst),
            "suspend callback unregistered during constrained phase must not run"
        );
        assert!(
            !s3_ctx.0.load(Ordering::SeqCst),
            "unregistered sibling suspend callback must not run"
        );
    }

    #[test]
    fn self_unregister_does_not_deadlock_while_other_thread_waits_and_unrelated_returns() {
        use std::sync::mpsc;

        struct Context {
            is_constrained: bool,
            reg: AtomicUsize,
            self_unregistered: mpsc::Sender<()>,
            release: Mutex<mpsc::Receiver<()>>,
            destroyed: AtomicBool,
            saw_destroyed: AtomicBool,
        }

        extern "system" fn self_unreg_routine(_: u8, ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<Context>() };
            let reg = ctx.reg.load(Ordering::Acquire);
            if ctx.is_constrained {
                UnregisterAppConstrainedChangeNotification(reg);
            } else {
                UnregisterAppStateChangeNotification(reg);
            }
            let _ = ctx.self_unregistered.send(());
            let _ = ctx.release.lock().unwrap().recv();
            if ctx.destroyed.load(Ordering::Acquire) {
                ctx.saw_destroyed.store(true, Ordering::Release);
            }
        }

        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for is_constrained in [false, true] {
            let (self_tx, self_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let ctx = std::sync::Arc::new(Context {
                is_constrained,
                reg: AtomicUsize::new(0),
                self_unregistered: self_tx,
                release: Mutex::new(release_rx),
                destroyed: AtomicBool::new(false),
                saw_destroyed: AtomicBool::new(false),
            });
            let mut reg = 0usize;
            let raw = std::sync::Arc::as_ptr(&ctx) as *mut c_void;
            let rc = if is_constrained {
                RegisterAppConstrainedChangeNotification(Some(self_unreg_routine), raw, &mut reg)
            } else {
                RegisterAppStateChangeNotification(Some(self_unreg_routine), raw, &mut reg)
            };
            assert_eq!(rc, 0);
            ctx.reg.store(reg, Ordering::Release);

            let dispatch = std::thread::spawn(|| {
                constrain_then_suspend(&CONSTRAINED, &ROUTINES);
            });

            self_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("callback self-unregistered without deadlocking");

            UnregisterAppStateChangeNotification(0);
            UnregisterAppConstrainedChangeNotification(0);
            UnregisterAppStateChangeNotification(usize::MAX);
            UnregisterAppConstrainedChangeNotification(usize::MAX);

            let (other_tx, other_rx) = mpsc::channel();
            let ctx_other = ctx.clone();
            let other = std::thread::spawn(move || {
                if is_constrained {
                    UnregisterAppConstrainedChangeNotification(reg);
                } else {
                    UnregisterAppStateChangeNotification(reg);
                }
                ctx_other.destroyed.store(true, Ordering::Release);
                let _ = other_tx.send(());
            });

            let returned_early = other_rx.recv_timeout(Duration::from_millis(50)).is_ok();
            let _ = release_tx.send(());
            if !returned_early {
                other_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("other thread's unregister finished after callback returned");
            }
            dispatch.join().unwrap();
            other.join().unwrap();
            assert!(
                !returned_early && !ctx.saw_destroyed.load(Ordering::Acquire),
                "other thread's unregister returned while self-unregistered callback was still running (constrained={is_constrained})",
            );
        }
    }

    #[test]
    fn oversized_windows_shrink_to_the_screen() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_into(&area, 3840, 2160), (1848, 1040));
        assert_eq!(fit_into(&area, 1280, 720), (1280, 720));
        assert_eq!(
            fit_into(&area, wm::CW_USEDEFAULT, 0),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_fits_4k_into_1080p() {
        let area = RECT {
            left: 100,
            top: 50,
            right: 2660,
            bottom: 1490,
        };
        assert_eq!(fit_with_limit(&area, 3840, 2160, Some((1920, 1080))), (1920, 1080));
        assert_eq!(fit_with_limit(&area, 640, 480, Some((1920, 1080))), (640, 480));
        assert_eq!(fit_with_limit(&area, 3840, 2160, None), (2560, 1440));
    }

    #[test]
    fn configured_window_limit_still_respects_the_work_area() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_with_limit(&area, 3840, 2160, Some((2560, 1440))), (1848, 1040));
        assert_eq!(
            fit_with_limit(&area, wm::CW_USEDEFAULT, 0, Some((1920, 1080))),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_preserves_non_widescreen_proportions() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        assert_eq!(fit_with_limit(&area, 1600, 1200, Some((1920, 1080))), (1440, 1080));
    }

    #[test]
    fn window_limit_requires_two_positive_dimensions() {
        assert_eq!(parse_window_limit("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_window_limit(" 1920 X 1080 "), Some((1920, 1080)));
        for bad in [
            "",
            "1920",
            "0x1080",
            "1920x0",
            "-1x1080",
            "1920x-1",
            "1920x1080x2",
            "2147483648x1080",
        ] {
            assert_eq!(parse_window_limit(bad), None, "{bad}");
        }
    }

    #[test]
    fn fullscreen_box_preserves_aspect_on_ultrawide_and_tall_screens() {
        assert_eq!(fullscreen_box(5120, 2160, 3840, 2160, false), (640, 0, 3840, 2160));
        assert_eq!(fullscreen_box(5120, 2160, 2560, 1440, false), (640, 0, 3840, 2160));
        assert_eq!(fullscreen_box(5120, 1440, 2560, 1440, false), (1280, 0, 2560, 1440));
        assert_eq!(fullscreen_box(2560, 1600, 2560, 1440, false), (0, 80, 2560, 1440));
        assert_eq!(fullscreen_box(5120, 2160, 3840, 2160, true), (0, 0, 5120, 2160));
    }

    #[test]
    fn borderless_style_drops_the_frame_and_keeps_the_rest() {
        let style = wm::WS_OVERLAPPEDWINDOW | wm::WS_VISIBLE;
        let ex = wm::WS_EX_WINDOWEDGE | wm::WS_EX_CLIENTEDGE | wm::WS_EX_TOPMOST;
        let (s, e) = borderless_style(style, ex);
        assert_eq!(s, wm::WS_POPUP | wm::WS_VISIBLE);
        assert_eq!(e, wm::WS_EX_TOPMOST);
        assert_eq!(borderless_style(s, e), (s, e));
    }

    #[test]
    fn alt_enter_is_told_from_enter_and_other_keys() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_RETURN};
        let alt = 1isize << 29;
        let ret = VK_RETURN as usize;
        assert!(is_alt_enter(wm::WM_SYSKEYDOWN, ret, alt));
        assert!(is_alt_enter(wm::WM_SYSKEYUP, ret, alt));
        assert!(is_alt_enter(wm::WM_SYSCHAR, 0x0d, alt));
        assert!(!is_alt_enter(wm::WM_SYSKEYDOWN, ret, 0));
        assert!(!is_alt_enter(wm::WM_KEYDOWN, ret, alt));
        assert!(!is_alt_enter(wm::WM_SYSKEYDOWN, VK_F4 as usize, alt));
    }

    #[test]
    fn hooked_windows_still_reach_the_title_procedure() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("before"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        let mut text = [0u16; 16];
        unsafe {
            assert_eq!(wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32 & wm::WS_POPUP != 0, enabled("LEILA_FULLSCREEN"));
            wm::SetWindowTextW(hwnd, w!("after"));
            let n = wm::GetWindowTextW(hwnd, text.as_mut_ptr(), 16);
            assert_eq!(String::from_utf16_lossy(&text[..n as usize]), "after");
            assert!(!wm::GetPropW(hwnd, TITLE_PROC).is_null());
            wm::DestroyWindow(hwnd);
        }
    }

    thread_local! {
        static COMMANDS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    extern "system" fn recording(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == wm::WM_SYSCOMMAND {
            COMMANDS.with(|c| c.borrow_mut().push(wparam & 0xFFF0));
            return 0;
        }
        unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    #[test]
    fn the_keyboard_menu_never_reaches_the_title() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("menu"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        unsafe {
            let title = wm::GetPropW(hwnd, TITLE_PROC);
            wm::SetPropW(hwnd, TITLE_PROC, recording as *const () as *mut c_void);
            let command = |c: u32, key: u8| {
                wm::SendMessageW(hwnd, wm::WM_SYSCOMMAND, c as usize, LPARAM::from(key))
            };
            command(wm::SC_KEYMENU, 0);
            command(wm::SC_KEYMENU, b' ');
            command(wm::SC_KEYMENU | 1, 0);
            command(wm::SC_MINIMIZE, 0);
            wm::SetPropW(hwnd, TITLE_PROC, title);
            wm::DestroyWindow(hwnd);
        }
        let seen = COMMANDS.with(|c| c.borrow().clone());
        assert_eq!(seen, [wm::SC_MINIMIZE as usize]);
    }

    #[test]
    fn closes_asked_of_the_window_end_the_title() {
        let command = |c: u32| close_request(wm::WM_SYSCOMMAND, c as usize, true);
        assert_eq!(command(wm::SC_CLOSE), Some("window closed"));
        assert_eq!(command(wm::SC_CLOSE | 2), Some("window closed"));
        assert_eq!(close_request(wm::WM_CLOSE, 0, true), Some("window closed (WM_CLOSE)"));
        assert_eq!(close_request(wm::WM_CLOSE, 0, false), None);
        for c in [wm::SC_KEYMENU, wm::SC_MINIMIZE, wm::SC_MAXIMIZE] {
            assert_eq!(command(c), None);
        }
        for message in [wm::WM_DESTROY, wm::WM_NCDESTROY, wm::WM_SIZE] {
            assert_eq!(close_request(message, wm::SC_CLOSE as usize, true), None);
        }
    }

    #[test]
    fn client_xy_extracts_signed_coordinates() {
        assert_eq!(client_xy(0), (0, 0));
        assert_eq!(client_xy(((540_i32 << 16) | 960_i32) as isize), (960, 540));
        let neg = ((-12_i16 as u16 as usize) << 16) | (-5_i16 as u16 as usize);
        assert_eq!(client_xy(neg as isize), (-5, -12));
    }
}
