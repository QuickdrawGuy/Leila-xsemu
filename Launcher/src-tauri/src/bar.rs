use crate::system::{self, Gpu, Specs};
use serde::Serialize;

const SMALL_MB: u64 = 256;
const USES_FROM_BUILD: u32 = 26100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Bar {
    On,
    OnNeedsWindows,
    OnNeedsDriver,
    Off,
    OffNeedsWindows,
    NotThisCard,
    NotThisPc,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CardState {
    pub bar: Option<Bar>,
    pub old_driver: bool,
}

fn radeon_series(gpu: &Gpu) -> Option<u32> {
    system::number_after(&gpu.name.to_uppercase(), "RX").filter(|n| *n >= 1000).map(|n| n / 1000)
}

fn discrete_arc(gpu: &Gpu) -> bool {
    let name = gpu.name.to_uppercase();
    name.contains("ARC") && name.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| {
        word.len() >= 4 && word.starts_with(['A', 'B']) && word[1..4].bytes().all(|b| b.is_ascii_digit())
    })
}

fn card_can(gpu: &Gpu) -> Option<bool> {
    let name = gpu.name.to_uppercase();
    match gpu.vendor.as_str() {
        "NVIDIA" if name.contains("RTX 2050") => None,
        "NVIDIA" if name.contains("GTX") => Some(false),
        "NVIDIA" if name.contains("GEFORCE") => system::rtx_series(gpu).map(|n| n >= 3),
        "AMD" if name.contains("VEGA") || name.contains("RADEON VII") => Some(false),
        "AMD" => match radeon_series(gpu) {
            Some(5..=9) => Some(true),
            Some(_) => None,
            None => system::number_after(&name, "RX").map(|_| false),
        },
        "Intel" => discrete_arc(gpu).then_some(true),
        _ => None,
    }
}

fn traces_rays(gpu: &Gpu) -> bool {
    match gpu.vendor.as_str() {
        "NVIDIA" => system::rtx_series(gpu).is_some(),
        "AMD" => radeon_series(gpu).is_some_and(|n| n >= 6),
        "Intel" => discrete_arc(gpu),
        _ => false,
    }
}

fn judge(gpu: &Gpu, window_mb: Option<u64>, heaps: bool, build: u32, uefi: Option<bool>) -> Option<Bar> {
    if gpu.integrated || gpu.is_integrated() {
        return None;
    }
    if heaps {
        return Some(Bar::On);
    }
    let window = window_mb?;
    let new_windows = build >= USES_FROM_BUILD;
    if window > SMALL_MB {
        return (window * 2 >= gpu.vram_mb).then_some(if new_windows { Bar::OnNeedsDriver } else { Bar::OnNeedsWindows });
    }
    if gpu.vram_mb <= SMALL_MB * 2 {
        return None;
    }
    match (card_can(gpu)?, uefi?) {
        (false, _) => Some(Bar::NotThisCard),
        (true, false) => Some(Bar::NotThisPc),
        (true, true) if new_windows => Some(Bar::Off),
        (true, true) => Some(Bar::OffNeedsWindows),
    }
}

fn old_driver(gpu: &Gpu, features: &system::Features) -> bool {
    !gpu.rdna1() && ((features.enhanced_barriers == Some(false) && !system::lacks_enhanced_barriers(gpu) && (traces_rays(gpu) || card_can(gpu) == Some(true)))
        || (features.raytracing_tier == Some(0) && traces_rays(gpu)))
}

pub fn look(specs: &Specs) -> CardState {
    let Some(gpu) = &specs.gpu else { return CardState { bar: None, old_driver: false } };
    let features = system::features(specs);
    CardState {
        bar: judge(gpu, windows_of(gpu).and_then(same), features.upload, specs.os_build, uefi()),
        old_driver: old_driver(gpu, &features),
    }
}

fn same(windows: Vec<u64>) -> Option<u64> {
    let first = *windows.first()?;
    windows.iter().all(|w| *w == first).then_some(first / (1 << 20))
}

fn windows_of(gpu: &Gpu) -> Option<Vec<u64>> {
    let vendor = match gpu.vendor.as_str() {
        "NVIDIA" => 0x10DE,
        "AMD" => 0x1002,
        "Intel" => 0x8086,
        _ => return None,
    };
    let start = format!("PCI\\VEN_{vendor:04X}&DEV_{:04X}&", gpu.device_id);
    let found: Vec<u64> = device::present("PCI").iter()
        .filter(|id| id.to_ascii_uppercase().starts_with(&start))
        .filter_map(|id| device::largest_window(id))
        .collect();
    (!found.is_empty()).then_some(found)
}

fn uefi() -> Option<bool> {
    let mut kind = 0u32;
    (unsafe { device::GetFirmwareType(&mut kind) } != 0).then_some(kind)
        .and_then(|kind| match kind { 1 => Some(false), 2 => Some(true), _ => None })
}

mod device {
    use std::ffi::c_void;

    const ENUMERATOR: u32 = 0x1;
    const PRESENT: u32 = 0x100;
    const ALLOCATED: u32 = 0x2;
    const ANY: u32 = 0;
    const MEMORY: u32 = 1;
    const LARGE_MEMORY: u32 = 7;

    #[link(name = "cfgmgr32")]
    extern "system" {
        fn CM_Get_Device_ID_List_SizeW(len: *mut u32, filter: *const u16, flags: u32) -> u32;
        fn CM_Get_Device_ID_ListW(filter: *const u16, buffer: *mut u16, len: u32, flags: u32) -> u32;
        fn CM_Locate_DevNodeW(node: *mut u32, id: *const u16, flags: u32) -> u32;
        fn CM_Get_First_Log_Conf(conf: *mut usize, node: u32, flags: u32) -> u32;
        fn CM_Free_Log_Conf_Handle(conf: usize) -> u32;
        fn CM_Get_Next_Res_Des(next: *mut usize, from: usize, kind: u32, found: *mut u32, flags: u32) -> u32;
        fn CM_Free_Res_Des_Handle(resource: usize) -> u32;
        fn CM_Get_Res_Des_Data_Size(size: *mut u32, resource: usize, flags: u32) -> u32;
        fn CM_Get_Res_Des_Data(resource: usize, buffer: *mut c_void, len: u32, flags: u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetFirmwareType(kind: *mut u32) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn present(enumerator: &str) -> Vec<String> {
        let filter = wide(enumerator);
        let mut len = 0u32;
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, filter.as_ptr(), ENUMERATOR | PRESENT) } != 0 || len == 0 {
            return Vec::new();
        }
        let mut buffer = vec![0u16; len as usize];
        if unsafe { CM_Get_Device_ID_ListW(filter.as_ptr(), buffer.as_mut_ptr(), len, ENUMERATOR | PRESENT) } != 0 {
            return Vec::new();
        }
        buffer.split(|c| *c == 0).filter(|id| !id.is_empty()).map(String::from_utf16_lossy).collect()
    }

    pub fn range(data: &[u8]) -> Option<u64> {
        let word = |at: usize| Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?));
        word(16)?.checked_sub(word(8)?)?.checked_add(1)
    }

    pub fn largest_window(id: &str) -> Option<u64> {
        let id = wide(id);
        let mut node = 0u32;
        let mut conf = 0usize;
        unsafe {
            if CM_Locate_DevNodeW(&mut node, id.as_ptr(), 0) != 0 || CM_Get_First_Log_Conf(&mut conf, node, ALLOCATED) != 0 {
                return None;
            }
            let mut largest = None;
            let mut from = conf;
            loop {
                let (mut next, mut kind, mut size) = (0usize, 0u32, 0u32);
                let more = CM_Get_Next_Res_Des(&mut next, from, ANY, &mut kind, 0) == 0;
                if from != conf {
                    CM_Free_Res_Des_Handle(from);
                }
                if !more {
                    break;
                }
                if matches!(kind, MEMORY | LARGE_MEMORY) && CM_Get_Res_Des_Data_Size(&mut size, next, 0) == 0 {
                    let mut data = vec![0u8; size as usize];
                    if CM_Get_Res_Des_Data(next, data.as_mut_ptr().cast(), size, 0) == 0 {
                        largest = largest.max(range(&data));
                    }
                }
                from = next;
            }
            CM_Free_Log_Conf_Handle(conf);
            largest
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(vendor: &str, name: &str, vram_mb: u64) -> Gpu {
        Gpu { name: name.into(), vram_mb, vendor: vendor.into(), device_id: 0, shared_mb: 0, integrated: false }
    }

    #[test]
    fn the_state_follows_window_card_windows_and_firmware() {
        let old = gpu("NVIDIA", "NVIDIA GeForce RTX 2060 SUPER", 8192);
        let new = gpu("NVIDIA", "NVIDIA GeForce RTX 3070", 8192);
        let at = |g: &Gpu, mb, heaps, build, uefi| judge(g, mb, heaps, build, uefi);
        assert_eq!(at(&old, Some(256), false, 26100, Some(true)), Some(Bar::NotThisCard));
        assert_eq!(at(&new, Some(256), false, 26100, Some(true)), Some(Bar::Off));
        assert_eq!(at(&new, Some(256), false, 22631, Some(true)), Some(Bar::OffNeedsWindows));
        assert_eq!(at(&new, Some(256), false, 26100, Some(false)), Some(Bar::NotThisPc));
        assert_eq!(at(&new, Some(256), false, 26100, None), None);
        assert_eq!(at(&new, None, false, 26100, Some(true)), None);
        assert_eq!(at(&new, None, true, 26100, None), Some(Bar::On));
        assert_eq!(at(&new, Some(8192), true, 26100, Some(true)), Some(Bar::On));
        assert_eq!(at(&new, Some(8192), false, 22631, Some(true)), Some(Bar::OnNeedsWindows));
        assert_eq!(at(&new, Some(8192), false, 26100, Some(true)), Some(Bar::OnNeedsDriver));
        assert_eq!(at(&new, Some(1024), false, 26100, Some(true)), None);
        let shared = gpu("AMD", "AMD Radeon 780M Graphics", 4096);
        assert_eq!(at(&shared, Some(256), true, 26100, Some(true)), None);
    }

    #[test]
    fn cards_that_can_are_known_for_every_maker() {
        for (vendor, name, can) in [
            ("NVIDIA", "NVIDIA GeForce GTX 1660 Ti", Some(false)),
            ("NVIDIA", "NVIDIA GeForce RTX 2080", Some(false)),
            ("NVIDIA", "NVIDIA GeForce RTX 2050", None),
            ("NVIDIA", "NVIDIA GeForce RTX 3060 Laptop GPU", Some(true)),
            ("NVIDIA", "NVIDIA GeForce RTX 5090", Some(true)),
            ("NVIDIA", "NVIDIA RTX A2000", None),
            ("NVIDIA", "Quadro RTX 4000", None),
            ("AMD", "AMD Radeon RX 580", Some(false)),
            ("AMD", "AMD Radeon RX Vega 64", Some(false)),
            ("AMD", "AMD Radeon VII", Some(false)),
            ("AMD", "AMD Radeon RX 5700 XT", Some(true)),
            ("AMD", "AMD Radeon RX 6600", Some(true)),
            ("AMD", "AMD Radeon RX 9070 XT", Some(true)),
            ("AMD", "AMD Radeon Graphics", None),
            ("Intel", "Intel(R) Arc(TM) A770 Graphics", Some(true)),
            ("Intel", "Intel(R) Arc(TM) B580 Graphics", Some(true)),
            ("Intel", "Intel(R) Arc(TM) Graphics", None),
            ("Other", "Something", None),
        ] {
            assert_eq!(card_can(&gpu(vendor, name, 8192)), can, "{name}");
        }
    }

    #[test]
    fn a_driver_is_old_only_when_the_card_can_do_more() {
        let lacking = system::Features { enhanced_barriers: Some(false), raytracing_tier: Some(0), ..Default::default() };
        assert!(old_driver(&gpu("NVIDIA", "NVIDIA GeForce RTX 3070", 8192), &lacking));
        assert!(old_driver(&gpu("AMD", "AMD Radeon RX 6600", 8192), &lacking));
        assert!(!old_driver(&gpu("NVIDIA", "NVIDIA GeForce GTX 1060", 6144), &lacking));
        assert!(!old_driver(&gpu("AMD", "AMD Radeon RX 580", 8192), &lacking));
        assert!(!old_driver(&gpu("NVIDIA", "NVIDIA GeForce RTX 3070", 8192), &system::Features::default()));
        let fine = system::Features { enhanced_barriers: Some(true), raytracing_tier: Some(11), ..Default::default() };
        assert!(!old_driver(&gpu("NVIDIA", "NVIDIA GeForce RTX 3070", 8192), &fine));
    }

    #[test]
    fn ranges_are_read_and_equal_cards_must_agree() {
        let mut data = vec![0u8; 28];
        data[8..16].copy_from_slice(&0xE000_0000u64.to_le_bytes());
        data[16..24].copy_from_slice(&0xEFFF_FFFFu64.to_le_bytes());
        assert_eq!(device::range(&data), Some(256 << 20));
        assert_eq!(device::range(&data[..20]), None);
        assert_eq!(same(vec![256 << 20, 256 << 20]), Some(256));
        assert_eq!(same(vec![256 << 20, 8 << 30]), None);
        assert_eq!(same(vec![]), None);
    }

    #[test]
    #[ignore]
    fn this_pc() {
        let specs = system::specs();
        let gpu = specs.gpu.as_ref().unwrap();
        println!("{} {:x} {} MiB, windows {:?}, uefi {:?}, build {}", gpu.name, gpu.device_id, gpu.vram_mb, windows_of(gpu), uefi(), specs.os_build);
        println!("{:?}", look(&specs));
    }
}
