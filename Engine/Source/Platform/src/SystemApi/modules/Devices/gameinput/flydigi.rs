use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::playstation::{Triggers, triggers};

static CONNECTED: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

pub(super) fn connected() -> bool {
    CONNECTED.load(Ordering::Acquire)
}

const NORMAL: u8 = 0;
const RACE: u8 = 1;
const RECOIL_RATTLE: u8 = 2;
const SNIPER_BREAK: u8 = 3;

type Effect = (u8, [u8; 5]);

fn stroke_for_zone(zone: u32) -> u8 {
    ((zone * 192 + 5) / 10) as u8
}

fn limited_force(strength: u8) -> Option<u8> {
    (strength <= 10).then(|| ((u32::from(strength) * 64 + 5) / 10) as u8)
}

fn translate(e: &[u8; 11]) -> Option<Effect> {
    let t = e[0];
    match t {
        0x00 | 0x05 => Some((NORMAL, [0; 5])),
        0x01 => Some((RACE, [e[1], e[2], 0, 0, 0])),
        0x11 => limited_force(e[2]).map(|f| if f == 0 { (NORMAL, [0; 5]) } else { (RACE, [e[1], f, 0, 0, 0]) }),
        0x02 | 0x12 => {
            if e[2] < e[1] {
                return None;
            }
            let length = (e[2] - e[1]).max(1);
            if t == 0x02 {
                return Some((SNIPER_BREAK, [e[1], length, e[3], 0, 0]));
            }
            limited_force(e[3]).map(|f| if f == 0 { (NORMAL, [0; 5]) } else { (SNIPER_BREAK, [e[1], length, f, 0, 0]) })
        }
        0x06 => Some((RECOIL_RATTLE, [e[3], e[2], e[2], e[1], 0])),
        0x21..=0x23 | 0x25..=0x27 => native(e),
        _ => None,
    }
}

fn native(e: &[u8; 11]) -> Option<Effect> {
    let mask = u32::from(e[1]) | u32::from(e[2]) << 8;
    if mask & !0x03FF != 0 {
        return None;
    }
    if mask == 0 {
        return Some((NORMAL, [0; 5]));
    }
    let (mut first, mut last) = (10u32, 0u32);
    for zone in 0..10 {
        if mask & (1 << zone) != 0 {
            first = first.min(zone);
            last = zone;
        }
    }
    let start = stroke_for_zone(first);
    match e[0] {
        0x22 => {
            let draw = u32::from(e[3] & 7) + 1;
            let snap = u32::from((e[3] >> 3) & 7) + 1;
            let resistance = (draw * 8) as u8;
            if first >= last || last >= 9 || snap < 7 {
                return Some((RACE, [start, resistance, 0, 0, 0]));
            }
            return Some((SNIPER_BREAK, [start, stroke_for_zone(last) - start, resistance, 0, 0]));
        }
        0x25 => {
            let (mut a, mut b) = (first, last);
            if a == b {
                b = (a + 1).min(9);
                a = b - 1;
            }
            let s = stroke_for_zone(a);
            return Some((SNIPER_BREAK, [s, stroke_for_zone(b) - s, (((u32::from(e[3]) & 7) + 1) * 8) as u8, 0, 0]));
        }
        0x23 => return Some(if e[4] == 0 { (NORMAL, [0; 5]) } else { (RECOIL_RATTLE, [start, 1, 60, e[4], 0]) }),
        0x27 => {
            if e[4] == 0 {
                return Some((NORMAL, [0; 5]));
            }
            let average = ((u32::from(e[3]) & 7) + ((u32::from(e[3]) >> 3) & 7)) / 2 + 1;
            return Some((RECOIL_RATTLE, [start, 1, (average * 10) as u8, e[4], 0]));
        }
        _ => {}
    }
    let packed = u32::from(e[3]) | u32::from(e[4]) << 8 | u32::from(e[5]) << 16 | u32::from(e[6]) << 24;
    let mut strengths = [0u32; 10];
    let mut peak = 0;
    for zone in 0..10 {
        if mask & (1 << zone) != 0 {
            strengths[zone as usize] = ((packed >> (zone * 3)) & 7) + 1;
            peak = peak.max(strengths[zone as usize]);
        }
    }
    if e[0] == 0x21 {
        return Some((RACE, [start, (peak * 8) as u8, 0, 0, 0]));
    }
    let frequency = e[9];
    if frequency == 0 {
        return Some((NORMAL, [0; 5]));
    }
    let mut from = first as usize;
    while strengths[from] * 2 < peak {
        from += 1;
    }
    let (mut sum, mut count) = (0u32, 0u32);
    for &s in &strengths[from..] {
        if s != 0 {
            sum += s;
            count += 1;
        }
    }
    let mut amplitude = (sum * 10 + count / 2) / count.max(1);
    if frequency < 10 {
        amplitude /= 2;
    }
    Some((RECOIL_RATTLE, [stroke_for_zone(from as u32), 1, amplitude.max(1) as u8, frequency, 0]))
}

fn command(side: u8, (mode, p): Effect) -> [u8; 15] {
    let mut r = [0u8; 15];
    r[0] = 0x05;
    r[1] = 0xA0;
    r[2] = 0x01;
    r[3] = 0;
    r[4] = side;
    r[5] = mode;
    let one = |v: u8| v.max(1);
    match mode {
        RACE => {
            r[6] = p[0];
            r[7] = one(p[1]);
        }
        RECOIL_RATTLE => {
            r[6] = p[0];
            r[7] = one(p[1]);
            r[8] = one(p[2]);
            r[9] = one(p[3]);
        }
        SNIPER_BREAK => {
            r[6] = p[0];
            r[7] = one(p[1]);
            r[8] = one(p[2]);
        }
        _ => {}
    }
    r
}

#[cfg(windows)]
mod device {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetHidGuid, HidD_GetPreparsedData,
        HidD_SetOutputReport, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, WriteFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
    use windows_sys::Win32::System::Threading::CreateEventW;

    pub struct Pad {
        handle: HANDLE,
        event: HANDLE,
        pub report_len: usize,
        pub path: String,
    }
    unsafe impl Send for Pad {}

    impl Drop for Pad {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
                CloseHandle(self.event);
            }
        }
    }

    fn paths() -> Vec<Vec<u16>> {
        let mut out = Vec::new();
        unsafe {
            let mut guid = std::mem::zeroed();
            HidD_GetHidGuid(&mut guid);
            let set = SetupDiGetClassDevsW(&guid, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
            if set == INVALID_HANDLE_VALUE as isize {
                return out;
            }
            let mut index = 0;
            loop {
                let mut data: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                data.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
                if SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, index, &mut data) == 0 {
                    break;
                }
                index += 1;
                let mut buffer = vec![0u8; 1024];
                let detail = buffer.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &data, detail, buffer.len() as u32, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
                    continue;
                }
                let start = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
                let mut len = 0;
                while *start.add(len) != 0 && len < 500 {
                    len += 1;
                }
                out.push(std::slice::from_raw_parts(start, len).to_vec());
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        out
    }

    pub fn find() -> Option<Pad> {
        for path in paths() {
            let text = String::from_utf16_lossy(&path).to_ascii_lowercase();
            if !text.contains("vid_04b4&pid_2412") || (text.contains("&mi_") && !text.contains("&mi_02")) {
                continue;
            }
            let mut name = path.clone();
            name.push(0);
            let handle = unsafe {
                CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
                            std::ptr::null(), OPEN_EXISTING, FILE_FLAG_OVERLAPPED, std::ptr::null_mut())
            };
            if handle == INVALID_HANDLE_VALUE {
                tracing::info!(path = %text, "flydigi triggers: an Apex 4 interface could not be opened (Space Station or another app holding it?)");
                continue;
            }
            let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
            let mut parsed = 0;
            let ok = unsafe {
                HidD_GetPreparsedData(handle, &mut parsed) && {
                    let s = HidP_GetCaps(parsed, &mut caps);
                    HidD_FreePreparsedData(parsed);
                    s == HIDP_STATUS_SUCCESS
                }
            };
            if !ok || caps.UsagePage != 0xFFA0 || caps.OutputReportByteLength < 15 {
                unsafe { CloseHandle(handle) };
                continue;
            }
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            return Some(Pad { handle, event, report_len: usize::from(caps.OutputReportByteLength), path: text });
        }
        None
    }

    impl Pad {
        pub fn write(&self, bytes: &[u8]) -> bool {
            let mut report = vec![0u8; self.report_len];
            report[..bytes.len()].copy_from_slice(bytes);
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = self.event;
            let mut put = 0;
            let started = unsafe { WriteFile(self.handle, report.as_ptr(), report.len() as u32, std::ptr::null_mut(), &mut overlapped) };
            if started != 0 || unsafe { GetLastError() } == ERROR_IO_PENDING {
                if unsafe { GetOverlappedResultEx(self.handle, &overlapped, &mut put, 100, 0) } != 0 {
                    return true;
                }
                unsafe {
                    CancelIoEx(self.handle, &overlapped);
                    GetOverlappedResult(self.handle, &overlapped, &mut put, 1);
                }
            }
            unsafe { HidD_SetOutputReport(self.handle, report.as_ptr().cast(), report.len() as u32) }
        }
    }
}

pub(super) fn start() {
    #[cfg(windows)]
    {
        static STARTED: AtomicBool = AtomicBool::new(false);
        let off = std::env::var("LEILA_FLYDIGI_TRIGGERS").is_ok_and(|v| v.trim() == "0");
        if off || STARTED.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = std::thread::Builder::new().name("flydigi-triggers".into()).spawn(run);
    }
}

pub(super) fn stop() {
    STOP.store(true, Ordering::Release);
}

#[cfg(windows)]
fn run() {
    const PACE: Duration = Duration::from_millis(25);
    let mut pad: Option<device::Pad> = None;
    let mut next_scan = Instant::now();
    let mut sent: [Option<[u8; 15]>; 2] = [None, None];
    let mut last_write = Instant::now() - PACE;
    let mut logged_unknown: Vec<u8> = Vec::new();
    let mut writes = 0u32;
    loop {
        if pad.is_none() {
            if STOP.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(next_scan.saturating_duration_since(Instant::now()).max(Duration::from_millis(16)));
            next_scan = Instant::now() + Duration::from_secs(2);
            if let Some(p) = device::find() {
                tracing::info!(path = %p.path, report = p.report_len, "flydigi triggers: Apex 4 trigger interface open");
                CONNECTED.store(true, Ordering::Release);
                sent = [None, None];
                pad = Some(p);
            } else {
                continue;
            }
        }
        let Some(p) = pad.as_ref() else { continue };
        std::thread::sleep(Duration::from_millis(16));
        if STOP.load(Ordering::Acquire) {
            let _ = p.write(&command(1, (NORMAL, [0; 5])));
            std::thread::sleep(PACE);
            let _ = p.write(&command(2, (NORMAL, [0; 5])));
            CONNECTED.store(false, Ordering::Release);
            return;
        }
        let Triggers { left, right } = triggers();
        for (i, (side, effect)) in [(1u8, left), (2u8, right)].into_iter().enumerate() {
            let Some(fx) = translate(&effect) else {
                if !logged_unknown.contains(&effect[0]) && logged_unknown.len() < 16 {
                    logged_unknown.push(effect[0]);
                    tracing::info!(mode = effect[0], "flydigi triggers: a DualSense effect mode with no Apex 4 translation");
                }
                continue;
            };
            let wanted = command(side, fx);
            if sent[i] == Some(wanted) || last_write.elapsed() < PACE {
                continue;
            }
            last_write = Instant::now();
            if p.write(&wanted) {
                sent[i] = Some(wanted);
                writes += 1;
                if writes <= 20 || writes % 500 == 0 {
                    tracing::info!(side, mode = wanted[5], p0 = wanted[6], p1 = wanted[7], p2 = wanted[8], p3 = wanted[9],
                                   ds_mode = effect[0], "flydigi triggers: effect sent ({writes} so far)");
                }
            } else {
                tracing::info!("flydigi triggers: write failed; the Apex 4 is gone or another app holds it; looking again");
                CONNECTED.store(false, Ordering::Release);
                pad = None;
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_and_race() {
        assert_eq!(translate(&[0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), Some((NORMAL, [0; 5])));
        assert_eq!(translate(&[0x01, 40, 120, 0, 0, 0, 0, 0, 0, 0, 0]), Some((RACE, [40, 120, 0, 0, 0])));
    }

    #[test]
    fn a_command_has_the_family_byte_and_side() {
        let c = command(2, (RACE, [10, 0, 0, 0, 0]));
        assert_eq!(&c[..8], &[0x05, 0xA0, 0x01, 0x00, 2, RACE, 10, 1]);
    }

    #[test]
    fn feedback_per_zone_is_race_from_the_first_zone() {
        let mask: u16 = 0b11_1111_1000;
        let mut e = [0u8; 11];
        e[0] = 0x21;
        e[1] = mask as u8;
        e[2] = (mask >> 8) as u8;
        let mut packed = 0u32;
        for z in 3..10 {
            packed |= 1 << (z * 3);
        }
        e[3..7].copy_from_slice(&packed.to_le_bytes());
        assert_eq!(translate(&e), Some((RACE, [stroke_for_zone(3), 16, 0, 0, 0])));
    }
}
