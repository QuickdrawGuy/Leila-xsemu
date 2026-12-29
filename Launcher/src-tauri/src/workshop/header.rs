use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const DAMAGED: &str = "This mod file is damaged or not a mod.";

fn read(file: &Path) -> std::io::Result<Option<[u8; 26]>> {
    let mut f = std::fs::File::open(file)?;
    let mut start = [0u8; 64];
    let mut head = [0u8; 26];
    if f.read_exact(&mut start).is_err() || &start[..2] != b"MZ" {
        return Ok(None);
    }
    let at = u32::from_le_bytes([start[60], start[61], start[62], start[63]]);
    f.seek(SeekFrom::Start(at.into()))?;
    Ok(f.read_exact(&mut head).is_ok().then_some(head))
}

pub fn check(file: &Path) -> Result<(), String> {
    let head = read(file).map_err(|e| format!("Leila cannot open this file. {e}"))?.filter(|h| &h[..4] == b"PE\0\0").ok_or(DAMAGED)?;
    let word = |at: usize| u16::from_le_bytes([head[at], head[at + 1]]);
    let (machine, sections, flags, kind) = (word(4), word(6), word(22), word(24));
    if machine == 0x14C || kind == 0x10B {
        return Err("This mod is made for 32-bit programs and cannot run here.".into());
    }
    if flags & 0x2000 == 0 {
        return Err("This is a program, not a mod.".into());
    }
    if machine != 0x8664 || kind != 0x20B || !(1..=96).contains(&sections) {
        return Err(DAMAGED.into());
    }
    Ok(())
}

#[cfg(test)]
pub fn sample(machine: u16, sections: u16, flags: u16, kind: u16, rest: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 64];
    out[..2].copy_from_slice(b"MZ");
    out[60] = 64;
    out.extend(b"PE\0\0");
    out.extend(machine.to_le_bytes());
    out.extend(sections.to_le_bytes());
    out.extend([0; 14]);
    out.extend(flags.to_le_bytes());
    out.extend(kind.to_le_bytes());
    out.extend(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_64_bit_library_is_a_mod() {
        let dir = std::env::temp_dir().join(format!("leila-header-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("mod.asi");
        let told = |bytes: &[u8]| {
            std::fs::write(&file, bytes).unwrap();
            check(&file).err().unwrap_or_default()
        };
        assert_eq!(told(&sample(0x8664, 5, 0x2022, 0x20B, b"")), "");
        for (machine, kind) in [(0x14C, 0x10B), (0x8664, 0x10B), (0x14C, 0x20B)] {
            assert!(told(&sample(machine, 5, 0x2102, kind, b"")).contains("32-bit"));
        }
        assert!(told(&sample(0x8664, 5, 0x22, 0x20B, b"")).starts_with("This is a program"));
        let mut lost = sample(0x8664, 5, 0x2022, 0x20B, b"");
        lost[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        for bad in [sample(0xAA64, 5, 0x2022, 0x20B, b""), sample(0x8664, 0, 0x2022, 0x20B, b""), sample(0x8664, 97, 0x2022, 0x20B, b""), lost, b"text".to_vec(), Vec::new(), b"MZ".to_vec()] {
            assert_eq!(told(&bad), DAMAGED);
        }
        assert!(check(&dir.join("none.dll")).is_err());
        assert_eq!(check(Path::new(&crate::shell::system32("version.dll"))), Ok(()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
