use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

const CREATE_CALL: usize = 0x5cb_2ffa;
const CREATE_CALL_BYTES: [u8; 5] = [0xe8, 0x81, 0xb3, 0xb5, 0xfb];
const CREATE: usize = 0x180_e380;
const REGISTER: usize = 0x58f_baa0;
const REGISTER_BYTES: [u8; 7] = [0x48, 0x63, 0x81, 0xd0, 0x12, 0x00, 0x00];

const REWRITE: usize = 0x4de_69cf;
const REWRITE_BYTES: [u8; 10] = [0xbf, 2, 0, 0, 0, 0xe9, 0xdf, 0xfd, 0xff, 0xff];
const REWRITE_KEPT: [u8; 10] = [0xbf, 6, 0, 0, 0, 0xe9, 0xdf, 0xfd, 0xff, 0xff];
const ROUTE_CALL: usize = 0x4de_67fd;
const ROUTE_CALL_BYTES: [u8; 5] = [0xe8, 0x1e, 0x02, 0x00, 0x00];
const ROUTE: usize = 0x4de_6a20;
const SOUND_VOLUME: usize = 0x124;
const SEND: usize = 0x4de_7800;
const SEND_BYTES: [u8; 9] = [0x48, 0x83, 0xec, 0x48, 0x83, 0xf9, 0xff, 0x74, 0x43];

const RADIO: usize = 0xb9_a3bd;
const RADIO_BYTES: [u8; 9] = [0x66, 0x41, 0x89, 0x84, 0x24, 0x82, 0x03, 0x00, 0x00];

const CAPACITY: usize = 0x10;
const COUNT: usize = 0x14;
const GROUPS: usize = 0x18;
const GROUP_SIZE: usize = 0x820;
const REGISTERED: usize = 0x12d0;
const REGISTERED_MOST: u32 = 18;

const ROUTE_SPEAKER: u32 = 6;
const ROUTE_MAIN: u32 = 2;

static BASE: AtomicUsize = AtomicUsize::new(0);
static GROUP: AtomicUsize = AtomicUsize::new(0);
static GROUP_ID: AtomicU32 = AtomicU32::new(u32::MAX);
static ON: AtomicBool = AtomicBool::new(false);
static PLAYING: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static VOLUME: AtomicU32 = AtomicU32::new(DEFAULT_VOLUME);
const DEFAULT_VOLUME: u32 = 75;
static RADIO_LIVE: AtomicU32 = AtomicU32::new(0);

pub(super) fn asked() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| leila_core::switch::on("LEILA_DS_SPEAKER"))
}

pub(super) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

fn live() -> bool {
    on() && PLAYING.load(Ordering::Relaxed) && READY.load(Ordering::Relaxed) && VOLUME.load(Ordering::Relaxed) != 0
}

fn note_live() {
    RADIO_LIVE.store(u32::from(live()), Ordering::Relaxed);
}

pub(super) fn set_playing(playing: bool) {
    PLAYING.store(playing, Ordering::Relaxed);
    note_live();
}

fn set_ready(ready: bool) {
    READY.store(ready, Ordering::Relaxed);
    note_live();
}

pub(super) fn set_volume(percent: u32) {
    VOLUME.store(percent.min(100), Ordering::Relaxed);
    note_live();
}

fn volume_said(text: Option<&str>) -> u32 {
    let text = text.map(|t| t.trim().trim_end_matches('%').trim()).filter(|t| !t.is_empty());
    let Some(text) = text else { return DEFAULT_VOLUME };
    match text.parse::<u32>() {
        Ok(v) if v <= 100 => v,
        _ => {
            tracing::warn!("LEILA_DS_SPEAKER_VOLUME: {text:?} is not a number from 0 to 100, {DEFAULT_VOLUME} used");
            DEFAULT_VOLUME
        }
    }
}

pub(super) fn gain() -> f32 {
    let v = VOLUME.load(Ordering::Relaxed) as f32 / 100.0;
    v * v
}

pub(super) fn is_group(group: usize) -> bool {
    group == GROUP.load(Ordering::Relaxed)
}

type Create = unsafe extern "system" fn(usize, *const u8, u32, u8, u8, i32) -> usize;

unsafe extern "system" fn create(manager: usize, name: *const u8, channels: u32, a: u8, b: u8, c: i32) -> usize {
    let base = BASE.load(Ordering::Acquire);
    unsafe {
        let make: Create = std::mem::transmute(base + CREATE);
        let haptics = make(manager, name, channels, a, b, c);
        let word = |at: usize| std::ptr::read_volatile((manager + at) as *const u32);
        if GROUP.load(Ordering::Relaxed) == 0 && room(word(COUNT), word(CAPACITY), word(REGISTERED)) {
            let group = make(manager, c"PadSpeaker".as_ptr().cast(), 2, 1, 0, -1);
            let groups = std::ptr::read_volatile((manager + GROUPS) as *const usize);
            if let Some(id) = index(group, groups) {
                let register: unsafe extern "system" fn(usize, usize) = std::mem::transmute(base + REGISTER);
                register(manager, group);
                GROUP_ID.store(id, Ordering::Relaxed);
                GROUP.store(group, Ordering::Release);
            }
        }
        if GROUP.load(Ordering::Relaxed) == 0 {
            tracing::warn!("speaker: no room for its mix group; its sounds stay on the main output");
        }
        haptics
    }
}

fn room(count: u32, capacity: u32, registered: u32) -> bool {
    count < capacity && count < 0xff && registered + 1 < REGISTERED_MOST
}

fn index(group: usize, groups: usize) -> Option<u32> {
    let past = group.checked_sub(groups).filter(|_| groups != 0)?;
    (past % GROUP_SIZE == 0).then(|| u32::try_from(past / GROUP_SIZE).ok()).flatten()
}

type Route = unsafe extern "system" fn(usize, usize, usize, usize, usize, u32, f32, f32, f32, usize);

fn routed(route: u32, live: bool, group: u32) -> (u32, bool) {
    match route {
        ROUTE_SPEAKER if live && group != u32::MAX => (route, true),
        ROUTE_SPEAKER => (ROUTE_MAIN, false),
        _ => (route, false),
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn route(
    engine: usize,
    sound: usize,
    matrix: usize,
    front: usize,
    params: usize,
    route: u32,
    volume: f32,
    wet: f32,
    dry: f32,
    sends: usize,
) {
    let base = BASE.load(Ordering::Acquire);
    let group = GROUP_ID.load(Ordering::Relaxed);
    let (route, ours) = routed(route, live(), group);
    unsafe {
        if ours {
            let send: unsafe extern "system" fn(u32, f32, usize, u32) = std::mem::transmute(base + SEND);
            let own = std::ptr::read_unaligned((params + SOUND_VOLUME) as *const f32);
            send(group, volume * own, sends, 0);
        } else {
            let on: Route = std::mem::transmute(base + ROUTE);
            on(engine, sound, matrix, front, params, route, volume, wet, dry, sends);
        }
    }
}

fn radio_stub(flag: usize) -> Vec<u8> {
    let mut code = RADIO_BYTES.to_vec();
    code.extend([0x48, 0xb8]);
    code.extend((flag as u64).to_le_bytes());
    code.extend([0x83, 0x38, 0x00]);
    code.extend([0x74, 0x09]);
    code.extend([0x41, 0xc6, 0x84, 0x24, 0x94, 0x03, 0x00, 0x00, ROUTE_SPEAKER as u8]);
    code.push(0xc3);
    code
}

#[cfg(windows)]
pub(super) unsafe fn install(base: usize, size: usize) {
    if !asked() || on() || size <= CREATE_CALL + 16 {
        return;
    }
    let is = |rva: usize, want: &[u8]| {
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, want.len()) == want }
    };
    if !(is(CREATE_CALL, &CREATE_CALL_BYTES)
        && is(REGISTER, &REGISTER_BYTES)
        && is(REWRITE, &REWRITE_BYTES)
        && is(ROUTE_CALL, &ROUTE_CALL_BYTES)
        && is(SEND, &SEND_BYTES))
    {
        tracing::warn!("speaker: not in place, the sound engine is not the expected code; its sounds stay on the main output");
        return;
    }
    BASE.store(base, Ordering::Release);
    VOLUME.store(volume_said(std::env::var("LEILA_DS_SPEAKER_VOLUME").ok().as_deref()), Ordering::Relaxed);
    let placed = unsafe {
        leila_loader::call_site(base + CREATE_CALL, &CREATE_CALL_BYTES, create as *const () as usize)
            .and_then(|()| leila_loader::call_site(base + ROUTE_CALL, &ROUTE_CALL_BYTES, route as *const () as usize))
            .and_then(|()| leila_loader::patch(base + REWRITE, &REWRITE_BYTES, &REWRITE_KEPT))
    };
    if let Err(e) = placed {
        tracing::warn!("speaker: not in place ({e}); its sounds stay on the main output");
        return;
    }
    let radio = !leila_core::switch::off("LEILA_DS_SPEAKER_RADIO");
    if radio {
        let stub = unsafe { leila_loader::call_stub(base + RADIO, &RADIO_BYTES, &radio_stub(RADIO_LIVE.as_ptr() as usize)) };
        if let Err(e) = stub {
            tracing::warn!("speaker: the police radio stays on the main output ({e})");
        }
    }
    ON.store(true, Ordering::Release);
    if let Err(e) = std::thread::Builder::new().name("leila-pad-speaker".into()).spawn(link::run) {
        tracing::warn!(error = %e, "speaker: no thread for the controller; its sounds stay on the main output");
        return;
    }
    tracing::info!(
        volume = VOLUME.load(Ordering::Relaxed),
        radio,
        "speaker: calls and controller sounds play on a DualSense connected by USB (LEILA_DS_SPEAKER)"
    );
}

fn speaker_report(length: usize) -> Vec<u8> {
    let mut r = vec![0u8; length.max(48)];
    r[0] = 0x02;
    r[1] = 0x20 | 0x80;
    r[2] = 0x80;
    r[1 + 5] = 0x64;
    r[1 + 7] = 0x30;
    r[1 + 37] = 0x02;
    r
}

fn headphones(report: &[u8]) -> Option<bool> {
    (report.first() == Some(&0x01) && report.len() >= 64).then(|| report[54] & 0x01 != 0)
}

fn usb_dualsense(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    !lower.contains("{00001124-") && super::playstation::in_path(&lower) == Some(super::playstation::Sony::DualSense)
}

#[cfg(windows)]
mod link {
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
    use windows_sys::Win32::System::Threading::CreateEventW;

    const QUIET_MS: u32 = 1000;
    const AGAIN: Duration = Duration::from_secs(3);
    const LOOK: Duration = Duration::from_millis(100);

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    pub(super) fn run() {
        while !super::super::playstation::releasing() {
            let path = super::super::playstation::hid_paths()
                .into_iter()
                .find(|p| super::usb_dualsense(String::from_utf16_lossy(p).trim_end_matches('\0')));
            if let Some(path) = path {
                follow(&path);
                super::set_ready(false);
            }
            std::thread::sleep(AGAIN);
        }
    }

    fn follow(path: &[u16]) {
        let mut wide = path.to_vec();
        if wide.last() != Some(&0) {
            wide.push(0);
        }
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return;
        }
        let handle = Handle(handle);
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return;
        }
        let event = Handle(event);
        let mut report = [0u8; 64];
        let mut speaks = false;
        while !super::super::playstation::releasing() {
            if !transfer(&handle, &event, Io::Read(&mut report)) {
                return;
            }
            let Some(phones) = super::headphones(&report) else { continue };
            if phones == speaks || !speaks && !phones {
                speaks = !phones && transfer(&handle, &event, Io::Write(&super::speaker_report(48)));
                super::set_ready(speaks);
                tracing::info!(headphones = phones, speaker = speaks, "speaker: the controller's sound output");
                if !speaks && !phones {
                    return;
                }
            }
            std::thread::sleep(LOOK);
        }
    }

    enum Io<'a> {
        Read(&'a mut [u8]),
        Write(&'a [u8]),
    }

    fn transfer(handle: &Handle, event: &Handle, io: Io) -> bool {
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event.0;
        let mut moved = 0;
        unsafe {
            let started = match io {
                Io::Read(b) => ReadFile(handle.0, b.as_mut_ptr().cast(), b.len() as u32, std::ptr::null_mut(), &mut overlapped),
                Io::Write(b) => WriteFile(handle.0, b.as_ptr().cast(), b.len() as u32, std::ptr::null_mut(), &mut overlapped),
            };
            if started == 0 && GetLastError() != ERROR_IO_PENDING {
                return false;
            }
            if GetOverlappedResultEx(handle.0, &overlapped, &mut moved, QUIET_MS, 0) != 0 {
                return true;
            }
            CancelIoEx(handle.0, &overlapped);
            GetOverlappedResult(handle.0, &overlapped, &mut moved, 1);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_speakers_sounds_change_their_way() {
        assert_eq!(routed(6, true, 40), (6, true));
        assert_eq!(routed(6, false, 40), (2, false));
        assert_eq!(routed(6, true, u32::MAX), (2, false));
        for route in [0, 1, 2, 3, 5, 7, 8, 0x12, 0x5a] {
            assert_eq!(routed(route, true, 40), (route, false));
        }
    }

    #[test]
    fn a_group_is_made_only_where_there_is_room() {
        assert!(room(40, 64, 5));
        assert!(!room(64, 64, 5));
        assert!(!room(255, 400, 5));
        assert!(room(40, 64, 16) && !room(40, 64, 17));
        assert_eq!(index(0x1000 + 3 * GROUP_SIZE, 0x1000), Some(3));
        assert_eq!(index(0x1001, 0x1000), None);
        assert_eq!(index(0x1000, 0), None);
        assert_eq!(index(0x10, 0x1000), None);
    }

    #[test]
    fn the_radio_keeps_its_group_and_gets_the_route_behind_the_flag() {
        let code = radio_stub(0x1122_3344_5566_7788);
        assert_eq!(code[..9], RADIO_BYTES);
        assert_eq!(code[11..19], 0x1122_3344_5566_7788u64.to_le_bytes());
        let jump = code.iter().rposition(|&b| b == 0x74).unwrap();
        assert_eq!(code[jump + 2 + usize::from(code[jump + 1])], 0xc3);
        assert_eq!(jump + 2 + 9 + 1, code.len());
    }

    #[test]
    fn the_report_names_the_speaker_and_nothing_else() {
        let r = speaker_report(0);
        assert_eq!((r.len(), r[0]), (48, 2));
        assert_eq!(r[1] & 0x0f, 0, "motors and triggers are left alone");
        assert_eq!(r[2] & 0x7f, 0, "lights are left alone");
        assert_eq!((r[6], r[8], r[38]), (0x64, 0x30, 0x02));
        assert_eq!(r.iter().filter(|&&b| b != 0).count(), 6);
    }

    #[test]
    fn headphones_are_read_from_the_full_report() {
        let mut r = [0u8; 64];
        r[0] = 1;
        assert_eq!(headphones(&r), Some(false));
        r[54] = 0x09;
        assert_eq!(headphones(&r), Some(true));
        r[54] = 0x08;
        assert_eq!(headphones(&r), Some(false));
        r[0] = 0x31;
        assert_eq!(headphones(&r), None);
        assert_eq!(headphones(&[1, 2, 3]), None);
    }

    #[test]
    fn only_a_dualsense_on_usb_has_the_speaker() {
        assert!(usb_dualsense(r"\\?\HID#VID_054C&PID_0CE6&MI_03#7&1&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"));
        assert!(usb_dualsense(r"\\?\hid#vid_054c&pid_0df2&mi_03#7&1&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"));
        assert!(!usb_dualsense(r"\\?\hid#vid_054c&pid_09cc&mi_03#7&1&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"));
        assert!(!usb_dualsense(r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#9&2&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"));
    }

    #[test]
    fn the_volume_is_read_as_a_percentage() {
        assert_eq!(volume_said(None), DEFAULT_VOLUME);
        assert_eq!(volume_said(Some(" ")), DEFAULT_VOLUME);
        assert_eq!(volume_said(Some("50")), 50);
        assert_eq!(volume_said(Some(" 100% ")), 100);
        assert_eq!(volume_said(Some("0")), 0);
        assert_eq!(volume_said(Some("250")), DEFAULT_VOLUME);
    }
}
