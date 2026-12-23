//! Read shader assets from the SHA-256-pinned official v2.2.0 launcher.
//! The caller verifies the complete release before this read-only extraction;
//! the downloaded executable is never run or used as our engine.
use std::collections::BTreeSet;

pub const RELEASE_URL: &str =
    "https://github.com/tshadofr/Leila/releases/download/v2.2.0/Leila.V2.2.exe";
pub const RELEASE_SHA256: &str = "fc7040d08e680ad7e83a0e806c1394bf9b6c05f4493133cd186a8fc3ec20bf61";
pub const RELEASE_BYTES: usize = 157_411_840;
pub const SHADER_FILES: usize = 446;
pub const DXIL_FILES: usize = 374;

// Location of the original engine_files.rs slice in that exact pinned release.
// Each x64 entry is (&str, &[u8]): name VA/length and contents VA/length.
const SHADER_TABLE_OFFSET: usize = 0x0940_4788;
type Result<T> = std::result::Result<T, String>;

fn take(bytes: &[u8], at: usize, len: usize) -> Result<&[u8]> {
    let end = at.checked_add(len).ok_or("release asset range overflow")?;
    bytes
        .get(at..end)
        .ok_or_else(|| "release asset range is outside the file".into())
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(take(bytes, at, 2)?.try_into().unwrap()))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(take(bytes, at, 4)?.try_into().unwrap()))
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(take(bytes, at, 8)?.try_into().unwrap()))
}

struct Section {
    address: u64,
    start: usize,
    size: usize,
}

struct Image<'a> {
    bytes: &'a [u8],
    sections: Vec<Section>,
}

impl<'a> Image<'a> {
    fn read(bytes: &'a [u8]) -> Result<Self> {
        if take(bytes, 0, 2)? != b"MZ" {
            return Err("release is not a PE executable".into());
        }
        let pe = u32_at(bytes, 0x3c)? as usize;
        // Bound the header before computing its field offsets.
        take(bytes, pe, 24)?;
        if take(bytes, pe, 4)? != b"PE\0\0" || u16_at(bytes, pe + 4)? != 0x8664 {
            return Err("release is not an x64 PE executable".into());
        }
        let count = u16_at(bytes, pe + 6)? as usize;
        let optional_len = u16_at(bytes, pe + 20)? as usize;
        if count == 0 || count > 96 || optional_len < 112 {
            return Err("invalid release PE header".into());
        }
        let optional = pe + 24;
        take(bytes, optional, optional_len)?;
        if u16_at(bytes, optional)? != 0x20b {
            return Err("release does not use the PE32+ format".into());
        }
        let base = u64_at(bytes, optional + 24)?;
        let table = optional + optional_len;
        take(bytes, table, count * 40)?;
        let mut sections = Vec::with_capacity(count);
        for index in 0..count {
            let at = table + index * 40;
            let address = base
                .checked_add(u32_at(bytes, at + 12)? as u64)
                .ok_or("release section address overflow")?;
            let size = u32_at(bytes, at + 16)? as usize;
            let start = u32_at(bytes, at + 20)? as usize;
            take(bytes, start, size)?;
            sections.push(Section {
                address,
                start,
                size,
            });
        }
        Ok(Self { bytes, sections })
    }

    fn slice(&self, address: u64, len: usize) -> Result<&'a [u8]> {
        for section in &self.sections {
            let Some(delta) = address
                .checked_sub(section.address)
                .and_then(|n| usize::try_from(n).ok())
            else {
                continue;
            };
            if len <= section.size && delta <= section.size - len {
                return take(self.bytes, section.start + delta, len);
            }
        }
        Err("release asset address is not backed by file bytes".into())
    }
}

fn shader_name(name: &str) -> Result<&str> {
    let relative = name
        .strip_prefix("shader-replace/")
        .ok_or("unexpected release asset folder")?;
    if relative.split('/').any(|part| {
        part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with('.')
            || !part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    }) || ![".dxil", ".views", ".interface"]
        .iter()
        .any(|ext| relative.ends_with(ext))
    {
        return Err("invalid release shader path".into());
    }
    Ok(relative)
}

fn read_table(bytes: &[u8], table: usize, count: usize) -> Result<Vec<(String, &[u8])>> {
    let image = Image::read(bytes)?;
    let size = count
        .checked_mul(32)
        .ok_or("release asset table overflow")?;
    take(bytes, table, size)?;
    let mut seen = BTreeSet::new();
    let mut files = Vec::with_capacity(count);
    for index in 0..count {
        let at = table + index * 32;
        let name_len =
            usize::try_from(u64_at(bytes, at + 8)?).map_err(|_| "release name overflow")?;
        let data_len =
            usize::try_from(u64_at(bytes, at + 24)?).map_err(|_| "release shader overflow")?;
        if !(1..=256).contains(&name_len) || !(1..=16 * 1024 * 1024).contains(&data_len) {
            return Err("invalid release shader size".into());
        }
        let name = std::str::from_utf8(image.slice(u64_at(bytes, at)?, name_len)?)
            .map_err(|_| "release asset name is not UTF-8")?;
        let name = shader_name(name)?;
        if !seen.insert(name) {
            return Err("duplicate release shader path".into());
        }
        let data = image.slice(u64_at(bytes, at + 16)?, data_len)?;
        if name.ends_with(".dxil") {
            if take(data, 0, 4)? != b"DXBC" || u32_at(data, 24)? as usize != data.len() {
                return Err(format!("invalid DXIL container in release asset {name}"));
            }
        } else {
            std::str::from_utf8(data).map_err(|_| "release shader metadata is not UTF-8")?;
        }
        files.push((name.to_string(), data));
    }
    Ok(files)
}

pub fn shaders(verified_release: &[u8]) -> Result<Vec<(String, &[u8])>> {
    if verified_release.len() != RELEASE_BYTES {
        return Err("official Leila v2.2.0 release has the wrong size".into());
    }
    let files = read_table(verified_release, SHADER_TABLE_OFFSET, SHADER_FILES)?;
    if files
        .iter()
        .filter(|(name, _)| name.ends_with(".dxil"))
        .count()
        != DXIL_FILES
    {
        return Err("official Leila v2.2.0 shader set is incomplete".into());
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(names: &[&str]) -> Vec<u8> {
        let mut b = vec![0u8; 4096];
        b[..2].copy_from_slice(b"MZ");
        b[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        b[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        b[0x94..0x96].copy_from_slice(&0xf0u16.to_le_bytes());
        b[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        b[0xb0..0xb8].copy_from_slice(&0x140000000u64.to_le_bytes());
        for (at, n) in [(0x194, 0x1000u32), (0x198, 0xe00), (0x19c, 0x200)] {
            b[at..at + 4].copy_from_slice(&n.to_le_bytes());
        }
        for (i, name) in names.iter().enumerate() {
            let at = 0x300 + i * 32;
            let text = 0x600 + i * 256;
            let data = text + 128;
            b[text..text + name.len()].copy_from_slice(name.as_bytes());
            b[data..data + 4].copy_from_slice(b"DXBC");
            b[data + 24..data + 28].copy_from_slice(&32u32.to_le_bytes());
            for (slot, value) in [
                0x140001000u64 + text as u64 - 0x200,
                name.len() as u64,
                0x140001000u64 + data as u64 - 0x200,
                32,
            ]
            .into_iter()
            .enumerate()
            {
                b[at + slot * 8..at + slot * 8 + 8].copy_from_slice(&value.to_le_bytes());
            }
        }
        b
    }

    #[test]
    fn reads_base_and_variant_assets_without_running_the_executable() {
        let b = fixture(&[
            "shader-replace/example.compute.dxil",
            "shader-replace/gi-v1/example.compute.dxil",
        ]);
        let files = read_table(&b, 0x300, 2).unwrap();
        assert_eq!(files[0].0, "example.compute.dxil");
        assert_eq!(files[1].0, "gi-v1/example.compute.dxil");
        assert_eq!(&files[0].1[..4], b"DXBC");
    }

    #[test]
    fn rejects_paths_outside_the_shader_folder_and_windows_unsafe_names() {
        for name in [
            "leila.exe",
            "shader-replace/../outside.dxil",
            "shader-replace/a\\b.dxil",
            "shader-replace//a.dxil",
            "shader-replace/C:a.dxil",
            "shader-replace/./a.dxil",
            "shader-replace/a.exe",
            "shader-replace/a./b.dxil",
        ] {
            assert!(read_table(&fixture(&[name]), 0x300, 1).is_err(), "{name}");
        }
    }

    #[test]
    fn rejects_duplicates_and_bad_containers() {
        let mut b = fixture(&["shader-replace/a.dxil", "shader-replace/a.dxil"]);
        assert!(read_table(&b, 0x300, 2).is_err());
        b[0x680] = 0;
        assert!(read_table(&b, 0x300, 1).is_err());
        let mut b = fixture(&["shader-replace/a.dxil"]);
        b[0x698..0x69c].copy_from_slice(&33u32.to_le_bytes());
        assert!(read_table(&b, 0x300, 1).is_err());
    }

    #[test]
    fn rejects_truncated_headers_tables_and_unbacked_addresses() {
        let b = fixture(&["shader-replace/a.dxil"]);
        for end in [0, 2, 64, 0x84, 0x98, 0x180, 0x318, 0x680] {
            assert!(read_table(&b[..end], 0x300, 1).is_err());
        }
        assert!(read_table(&b, usize::MAX, 1).is_err());
        assert!(read_table(&b, 0x300, usize::MAX).is_err());
        let mut b = b;
        b[0x310..0x318].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(read_table(&b, 0x300, 1).is_err());
    }

    #[test]
    fn rejects_the_wrong_release_size() {
        assert!(shaders(&fixture(&["shader-replace/a.dxil"])).is_err());
    }
}
