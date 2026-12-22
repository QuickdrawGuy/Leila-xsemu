use std::sync::atomic::{AtomicU32, Ordering};

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: AtomicU32 = AtomicU32::new(620);

pub fn choose() {
    let off = std::env::var("LEILA_AGILITY").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "system"));
    let core = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("D3D12").join("D3D12Core.dll")));
    let bytes = core.as_ref().and_then(|c| std::fs::read(c).ok());
    let (version, why) = match (off, bytes.as_deref().map(agility_version)) {
        (true, _) => (os_runtime(), "LEILA_AGILITY=0"),
        (false, None) => (os_runtime(), "no D3D12\\D3D12Core.dll beside leila.exe"),
        (false, Some(None)) => (os_runtime(), "D3D12\\D3D12Core.dll is no Agility SDK runtime"),
        (false, Some(Some(620))) => return,
        (false, Some(Some(v))) => (v, "the version of D3D12\\D3D12Core.dll"),
    };
    D3D12SDKVersion.store(version, Ordering::Relaxed);
    eprintln!("D3D12 runtime: asking Windows for SDK version {version} ({why})");
}

fn agility_version(dll: &[u8]) -> Option<u32> {
    let signature = 0xFEEF_04BD_u32.to_le_bytes();
    let at = dll.windows(4).position(|w| w == signature)?;
    let most = u32::from_le_bytes(dll.get(at + 8..at + 12)?.try_into().ok()?);
    let (major, minor) = (most >> 16, most & 0xffff);
    (major == 1 && minor >= 600).then_some(minor)
}

fn os_runtime() -> u32 {
    let system = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    std::fs::read(system.join("System32").join("D3D12Core.dll"))
        .ok()
        .and_then(|dll| exported_sdk_version(&dll))
        .filter(|v| (4..10_000).contains(v))
        .unwrap_or(4)
}

fn exported_sdk_version(dll: &[u8]) -> Option<u32> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(dll.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(dll.get(at..at + 4)?.try_into().ok()?));
    let pe = u32_at(0x3c)? as usize;
    (dll.get(pe..pe + 4)? == b"PE\0\0").then_some(())?;
    let sections = usize::from(u16_at(pe + 6)?);
    let optional = pe + 24;
    let table = optional + usize::from(u16_at(pe + 20)?);
    (u16_at(optional)? == 0x20b).then_some(())?;
    let offset = |rva: u32| -> Option<usize> {
        (0..sections).find_map(|i| {
            let s = table + i * 40;
            let (size, va, raw_size, raw) = (u32_at(s + 8)?, u32_at(s + 12)?, u32_at(s + 16)?, u32_at(s + 20)?);
            let end = va.checked_add(size.max(raw_size))?;
            if va <= rva && rva < end {
                return (rva - va).checked_add(raw).map(|off| off as usize);
            }
            None
        })
    };
    let exports = offset(u32_at(optional + 112)?)?;
    let count = u32_at(exports + 24)? as usize;
    let functions_at = offset(u32_at(exports + 28)?)?;
    let names_at = offset(u32_at(exports + 32)?)?;
    let ordinals_at = offset(u32_at(exports + 36)?)?;
    (0..count).find_map(|i| {
        let name = offset(u32_at(names_at + 4 * i)?)?;
        if dll.get(name..name + 16)? != b"D3D12SDKVersion\0" {
            return None;
        }
        let ordinal = usize::from(u16_at(ordinals_at + 2 * i)?);
        u32_at(offset(u32_at(functions_at + 4 * ordinal)?)?)
    })
}

#[repr(transparent)]
pub struct Path(*const u8);
unsafe impl Sync for Path {}

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: Path = Path(c".\\D3D12\\".as_ptr().cast());

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(major: u32, minor: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 32];
        bytes.extend_from_slice(&0xFEEF_04BD_u32.to_le_bytes());
        bytes.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
        bytes.extend_from_slice(&((major << 16) | minor).to_le_bytes());
        bytes.extend_from_slice(&0x0002_0000_u32.to_le_bytes());
        bytes
    }

    #[test]
    fn agility_runtimes_are_read_by_their_file_version() {
        assert_eq!(agility_version(&fixed(1, 620)), Some(620));
        assert_eq!(agility_version(&fixed(1, 614)), Some(614));
    }

    #[test]
    fn a_system_file_version_is_no_agility_runtime() {
        assert_eq!(agility_version(&fixed(10, 0)), None);
        assert_eq!(agility_version(b"no version here"), None);
    }

    #[test]
    fn a_file_that_is_no_pe_exports_no_version() {
        assert_eq!(exported_sdk_version(&[0u8; 256]), None);
        assert_eq!(exported_sdk_version(b"MZ"), None);
    }

    fn synthetic_pe(va: u32, size: u32) -> Vec<u8> {
        let (pe, raw) = (0x80usize, 0x200usize);
        let optional = pe + 24;
        let table = optional + 120;
        let at = |rva: u32| raw + (rva.wrapping_sub(va)) as usize;
        let mut dll = vec![0u8; raw + size as usize];
        let mut writes: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut put = |rva: u32, bytes: Vec<u8>| writes.push((rva, bytes));
        dll[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        dll[pe..pe + 4].copy_from_slice(b"PE\0\0");
        dll[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes());
        dll[pe + 20..pe + 22].copy_from_slice(&120u16.to_le_bytes());
        dll[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        dll[optional + 112..optional + 116].copy_from_slice(&va.to_le_bytes());
        put(va.wrapping_add(24), (1u32).to_le_bytes().to_vec());
        put(va.wrapping_add(28), va.wrapping_add(0x28).to_le_bytes().to_vec());
        put(va.wrapping_add(32), va.wrapping_add(0x2c).to_le_bytes().to_vec());
        put(va.wrapping_add(36), va.wrapping_add(0x30).to_le_bytes().to_vec());
        put(va.wrapping_add(0x28), va.wrapping_add(0x42).to_le_bytes().to_vec());
        put(va.wrapping_add(0x2c), va.wrapping_add(0x32).to_le_bytes().to_vec());
        put(va.wrapping_add(0x30), (0u16).to_le_bytes().to_vec());
        put(va.wrapping_add(0x32), b"D3D12SDKVersion\0".to_vec());
        put(va.wrapping_add(0x42), (620u32).to_le_bytes().to_vec());
        for (rva, bytes) in writes {
            let start = at(rva);
            if start + bytes.len() <= dll.len() {
                dll[start..start + bytes.len()].copy_from_slice(&bytes);
            }
        }
        dll[table + 8..table + 12].copy_from_slice(&size.to_le_bytes());
        dll[table + 12..table + 16].copy_from_slice(&va.to_le_bytes());
        dll[table + 16..table + 20].copy_from_slice(&size.to_le_bytes());
        dll[table + 20..table + 24].copy_from_slice(&(raw as u32).to_le_bytes());
        dll
    }

    #[test]
    fn a_well_formed_synthetic_pe32_exports_its_version() {
        assert_eq!(exported_sdk_version(&synthetic_pe(0x1000, 0x60)), Some(620));
    }

    #[test]
    fn a_section_whose_end_wraps_u32_exports_no_version() {
        assert_eq!(exported_sdk_version(&synthetic_pe(u32::MAX - 8, 16)), None);
    }
}
