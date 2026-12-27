use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| {
        let words = rest.chunks_exact(2).map(|c| word([c[0], c[1]]));
        let mut text: String = char::decode_utf16(words)
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect();
        if !rest.len().is_multiple_of(2) {
            text.push('\u{FFFD}');
        }
        text
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn add_text_file(entries: &mut Vec<(String, Vec<u8>)>, zip_name: String, path: &Path) {
    if let Ok(bytes) = fs::read(path) {
        let text = decode_text(&bytes);
        let clean = leila_core::redact::text(&text).into_owned();
        entries.push((zip_name, clean.into_bytes()));
    }
}

fn next_zip_path(out_dir: &Path, stamp: u64) -> PathBuf {
    let first = out_dir.join(format!("leila-logs-{stamp}.zip"));
    if !first.exists() {
        return first;
    }
    for suffix in 1u64.. {
        let candidate = out_dir.join(format!("leila-logs-{stamp}-{suffix}.zip"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("the finite directory cannot contain every u64 suffix")
}

fn validate_zip_sizes(entries: &[(&str, usize)]) -> Result<()> {
    if entries.len() > usize::from(u16::MAX) {
        anyhow::bail!(
            "zip has {} entries, more than the u16::MAX ({}) a classic zip can hold",
            entries.len(),
            u16::MAX
        );
    }
    let mut offset: u64 = 0;
    let mut central: u64 = 0;
    for (name, len) in entries {
        let len = u64::try_from(*len).unwrap_or(u64::MAX);
        let name_len = u64::try_from(name.len()).unwrap_or(u64::MAX);
        if name_len > u64::from(u16::MAX) {
            anyhow::bail!(
                "zip entry {name:?} has a name of {name_len} bytes, longer than u16::MAX ({})",
                u16::MAX
            );
        }
        let entry = 30u64.saturating_add(name_len).saturating_add(len);
        offset = offset.saturating_add(entry);
        central = central.saturating_add(46u64.saturating_add(name_len));
        if len > u32::MAX as u64 || offset > u32::MAX as u64 {
            anyhow::bail!(
                "zip entry {name:?} does not fit in a 32-bit zip (size {len} bytes, running offset {offset})"
            );
        }
    }
    if central > u32::MAX as u64 {
        anyhow::bail!(
            "zip central directory would be {central} bytes, larger than u32::MAX ({})",
            u32::MAX
        );
    }
    Ok(())
}

fn write_zip(dest: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    write_zip_as(dest, entries, false)
}

fn deflated(data: &[u8]) -> Option<Vec<u8>> {
    let mut room = vec![0u8; zlib_rs::compress_bound(data.len())];
    let (packed, rc) = zlib_rs::compress_slice(&mut room, data, zlib_rs::DeflateConfig::new(6));
    (rc == zlib_rs::ReturnCode::Ok && packed.len() > 6 && packed.len() - 6 < data.len())
        .then(|| packed[2..packed.len() - 4].to_vec())
}

fn write_zip_as(dest: &Path, entries: &[(String, Vec<u8>)], pack: bool) -> Result<()> {
    let sizes: Vec<(&str, usize)> = entries.iter().map(|(n, d)| (n.as_str(), d.len())).collect();
    validate_zip_sizes(&sizes)?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .with_context(|| format!("creating {}", dest.display()))?;
    let mut central = Vec::new();
    let mut offset = 0u32;

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = u32::try_from(data.len()).expect("entry size validated before writing");
        let packed = if pack { deflated(data) } else { None };
        let method: u16 = if packed.is_some() { 8 } else { 0 };
        let data = packed.as_deref().unwrap_or(data);
        let stored = u32::try_from(data.len()).expect("no larger than the entry");

        let mut local = Vec::with_capacity(30 + name_bytes.len());
        local.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes());
        const UTF8_NAMES: u16 = 1 << 11;
        local.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        local.extend_from_slice(&method.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&stored.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(name_bytes);

        f.write_all(&local)?;
        f.write_all(data)?;

        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&stored.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);

        offset += u32::try_from(local.len() + data.len()).expect("entry size validated before writing");
    }

    let cd_offset = offset;
    let cd_size = u32::try_from(central.len()).expect("central directory size validated before writing");
    f.write_all(&central)?;

    let count = u16::try_from(entries.len()).expect("entry count validated before writing");
    f.write_all(&0x0605_4B50u32.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    f.write_all(&count.to_le_bytes())?;
    f.write_all(&count.to_le_bytes())?;
    f.write_all(&cd_size.to_le_bytes())?;
    f.write_all(&cd_offset.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    Ok(())
}

fn write_zip_unique(out_dir: &Path, stamp: u64, entries: &[(String, Vec<u8>)]) -> Result<PathBuf> {
    write_zip_unique_with(out_dir, stamp, entries, write_zip)
}

fn write_zip_unique_with(
    out_dir: &Path,
    stamp: u64,
    entries: &[(String, Vec<u8>)],
    mut write: impl FnMut(&Path, &[(String, Vec<u8>)]) -> Result<()>,
) -> Result<PathBuf> {
    loop {
        let dest = next_zip_path(out_dir, stamp);
        match write(&dest, entries) {
            Ok(()) => return Ok(dest),
            Err(error)
                if error.chain().any(|cause| {
                    cause
                        .downcast_ref::<io::Error>()
                        .is_some_and(|io_error| io_error.kind() == io::ErrorKind::AlreadyExists)
                }) =>
            {
            }
            Err(error) => return Err(error),
        }
    }
}
fn controls_file(
    explicit: Option<&str>,
    root: &Path,
    bin_dir: &Path,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let explicit = explicit.map(str::trim).filter(|p| !p.is_empty()).map(PathBuf::from);
    explicit
        .into_iter()
        .chain([
            root.join("controls.ini"),
            root.join("data").join("7952987A").join("controls.ini"),
            bin_dir.join("controls.ini"),
        ])
        .chain(cwd.map(|d| d.join("controls.ini")))
        .find(|p| p.is_file())
}

fn data_dirs(configured: Option<PathBuf>, env_set: bool, root: &Path) -> Vec<(&'static str, PathBuf)> {
    let beside = root.join("data");
    match configured {
        Some(dir) if env_set || dir == beside => vec![("data", dir)],
        Some(dir) => vec![("data", dir), ("data-beside-leila", beside)],
        None => vec![("data", beside)],
    }
}

fn is_log_text(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("log") || e.eq_ignore_ascii_case("txt"))
}

const PIPELINE_NOTES: [&str; 3] = ["static-samplers.txt", "quad-pipelines.txt", "drawn-pipelines.txt"];
const PIPELINE_NOTE_MAX: u64 = 8 << 20;

fn pipeline_dirs(explicit: Option<&str>, cache: Option<&Path>, root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let explicit = explicit.map(str::trim).filter(|p| !p.is_empty()).map(PathBuf::from);
    for dir in explicit
        .into_iter()
        .chain(cache.map(|c| c.join("pipelines")))
        .chain([root.join("cache").join("pipelines")])
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

fn add_pipeline_notes(entries: &mut Vec<(String, Vec<u8>)>, dirs: &[PathBuf]) {
    for name in PIPELINE_NOTES {
        let found = dirs.iter().map(|dir| dir.join(name)).find(|p| p.is_file());
        if let Some(path) = found
            && fs::metadata(&path).is_ok_and(|m| m.len() <= PIPELINE_NOTE_MAX)
        {
            add_text_file(entries, format!("cache/pipelines/{name}"), &path);
        }
    }
}

fn add_logs(entries: &mut Vec<(String, Vec<u8>)>, root: &Path, bin_dir: &Path) {
    for (dir, prefix) in [
        (root.join("logs"), "logs"),
        (bin_dir.join("logs"), "bin/logs"),
    ] {
        add_folder(entries, &dir, prefix);
    }
}

fn add_folder(entries: &mut Vec<(String, Vec<u8>)>, dir: &Path, prefix: &str) {
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() && is_log_text(&p) {
                if let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) {
                    add_text_file(entries, format!("{prefix}/{name}"), &p);
                }
            }
        }
    }
}

fn add_newest_logs(entries: &mut Vec<(String, Vec<u8>)>, root: &Path, bin_dir: &Path, folders: &[PathBuf]) {
    let mut places = vec![(root.join("logs"), "logs".to_owned()), (bin_dir.join("logs"), "bin/logs".to_owned())];
    for (i, folder) in folders.iter().enumerate() {
        let same = |known: &Path| known == folder || fs::canonicalize(known).is_ok_and(|k| fs::canonicalize(folder).is_ok_and(|f| f == k));
        if !places.iter().any(|(known, _)| same(known)) {
            places.push((folder.clone(), if i == 0 { "launcher".to_owned() } else { format!("launcher-{}", i + 1) }));
        }
    }
    let of = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir).map_or_else(|_| Vec::new(), |rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && is_log_text(p)).collect())
    };
    for path in crate::support::newest(places.iter().flat_map(|(dir, _)| of(dir)).collect()) {
        let prefix = places.iter().find(|(dir, _)| path.parent() == Some(dir)).map_or("logs", |(_, p)| p);
        if let (Some(name), Ok(bytes)) = (path.file_name(), crate::support::read(&path)) {
            entries.push((format!("{prefix}/{}", name.to_string_lossy()), decode_text(&bytes).into_bytes()));
        }
    }
}

pub fn run(support: bool, folders: &[PathBuf], out: Option<&Path>) -> Result<()> {
    let exe = std::env::current_exe().context("locating leila.exe")?;
    let bin_dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let root = bin_dir.parent().unwrap_or(bin_dir);

    let mut entries = Vec::new();
    if support {
        add_newest_logs(&mut entries, root, bin_dir, folders);
    } else {
        add_logs(&mut entries, root, bin_dir);
        for (i, folder) in folders.iter().enumerate() {
            add_folder(&mut entries, folder, &format!("launcher-{}", i + 1));
        }
    }
    let mut add_file = |zip_name: String, path: &Path| add_text_file(&mut entries, zip_name, path);

    for name in ["options.ini", "BUILD.txt"] {
        let path = root.join(name);
        if path.is_file() {
            add_file(name.to_owned(), &path);
        }
    }
    let explicit = std::env::var("LEILA_CONTROLS_INI").ok();
    if let Some(controls) = controls_file(explicit.as_deref(), root, bin_dir, std::env::current_dir().ok().as_deref()) {
        add_file("controls.ini".to_owned(), &controls);
    }

    let configured = leila_core::Config::load().ok().map(|c| c.data_dir);
    let env_set = std::env::var_os("LEILA_DATA_DIR").is_some_and(|v| !v.is_empty());
    for (prefix, data_dir) in data_dirs(configured, env_set, root) {
        if let Ok(rd) = fs::read_dir(&data_dir) {
            for ent in rd.flatten() {
                let sub = ent.path();
                if sub.is_dir() {
                    let title_id = sub.file_name().unwrap_or_default().to_string_lossy();
                    for fname in ["crashes.log", "settings.ini"] {
                        let p = sub.join(fname);
                        if p.is_file() {
                            add_file(format!("{prefix}/{title_id}/{fname}"), &p);
                        }
                    }
                }
            }
        }
    }

    let cache = leila_core::Config::load().ok().map(|c| c.cache_dir);
    let explicit = std::env::var("LEILA_PIPELINE_CACHE_DIR").ok();
    add_pipeline_notes(&mut entries, &pipeline_dirs(explicit.as_deref(), cache.as_deref(), root));

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if support {
        let names = crate::support::names();
        for (name, data) in &mut entries {
            *data = crate::support::clean(&String::from_utf8_lossy(data), &names).into_bytes();
            *name = crate::support::clean(name, &names).replace(['<', '>'], "");
        }
    }
    let out_dir = if let Some(out) = out {
        fs::create_dir_all(out).with_context(|| format!("making {}", out.display()))?;
        out.to_path_buf()
    } else if root.join("logs").is_dir() {
        root.join("logs")
    } else {
        root.to_path_buf()
    };
    let zip_path = write_zip_unique_with(&out_dir, stamp, &entries, |dest, entries| write_zip_as(dest, entries, support))?;

    for (name, _) in &entries {
        println!("in the zip: {name}");
    }
    if entries.is_empty() {
        println!("No log files found yet.");
    }
    let kb = fs::metadata(&zip_path)
        .map_or(0, |m| m.len())
        .div_ceil(1024);
    println!("Review the ZIP before sharing. File names and other personal information may remain.");
    println!("Logs zipped ({kb} KB): {}", zip_path.display());
    Ok(())
}

#[cfg(test)]
mod zip_path_tests {
    use super::{
        next_zip_path, validate_zip_sizes, write_zip, write_zip_unique, write_zip_unique_with,
    };

    #[test]
    fn write_zip_bytes_match_the_store_format_for_valid_entries() {
        let dir = std::env::temp_dir().join(format!("leila-zip-golden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("golden.zip");
        let entries = vec![
            ("a.txt".to_owned(), b"hi".to_vec()),
            ("b.txt".to_owned(), b"there".to_vec()),
        ];
        write_zip(&dest, &entries).unwrap();
        let zip = std::fs::read(&dest).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let local = |name: &[u8], data: &[u8]| -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            v.extend_from_slice(&20u16.to_le_bytes());
            v.extend_from_slice(&(1u16 << 11).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&super::crc32(data).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(name);
            v
        };
        let central = |name: &[u8], data: &[u8], offset: u32| -> Vec<u8> {
            let mut v = Vec::new();
            v.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            v.extend_from_slice(&20u16.to_le_bytes());
            v.extend_from_slice(&20u16.to_le_bytes());
            v.extend_from_slice(&(1u16 << 11).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&super::crc32(data).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&offset.to_le_bytes());
            v.extend_from_slice(name);
            v
        };
        let mut want = Vec::new();
        want.extend(local(b"a.txt", b"hi"));
        want.extend(b"hi");
        want.extend(local(b"b.txt", b"there"));
        want.extend(b"there");
        want.extend(central(b"a.txt", b"hi", 0));
        want.extend(central(b"b.txt", b"there", 37));
        want.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        want.extend_from_slice(&0u16.to_le_bytes());
        want.extend_from_slice(&0u16.to_le_bytes());
        want.extend_from_slice(&2u16.to_le_bytes());
        want.extend_from_slice(&2u16.to_le_bytes());
        want.extend_from_slice(&102u32.to_le_bytes());
        want.extend_from_slice(&77u32.to_le_bytes());
        want.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(zip, want, "the zip bytes for valid entries are unchanged");
    }

    #[test]
    fn a_support_zip_is_compressed() {
        let text = "the same line again\n".repeat(500).into_bytes();
        let packed = super::deflated(&text).expect("smaller");
        assert!(packed.len() < text.len() / 10);
        assert!(super::deflated(b"x").is_none());
        let mut whole = vec![0x78, 0x9C];
        whole.extend(&packed);
        let (a, b) = text.iter().fold((1u32, 0u32), |(a, b), &c| {
            let a = (a + u32::from(c)) % 65521;
            (a, (b + a) % 65521)
        });
        whole.extend((b << 16 | a).to_be_bytes());
        let mut out = vec![0u8; text.len()];
        let (back, rc) = zlib_rs::decompress_slice(&mut out, &whole, zlib_rs::InflateConfig::default());
        assert!(rc == zlib_rs::ReturnCode::Ok && back == text);

        let dir = std::env::temp_dir().join(format!("leila-zip-packed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("a.zip");
        super::write_zip_as(&dest, &[("a.log".to_owned(), text.clone())], true).unwrap();
        let zip = std::fs::read(&dest).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let at = |i: usize| u32::from_le_bytes(zip[i..i + 4].try_into().unwrap());
        assert_eq!((zip[8], at(18), at(22)), (8, packed.len() as u32, text.len() as u32));
        assert_eq!(&zip[35..35 + packed.len()], packed);
    }

    #[test]
    fn oversized_entries_are_rejected_instead_of_truncated() {
        let huge: usize = (1usize << 32) + 16;
        let error = validate_zip_sizes(&[("big.log", huge)]).unwrap_err();
        assert!(error.to_string().contains("big.log"), "{error}");
        let fits = u32::MAX as usize - 30 - "max.log".len();
        assert!(validate_zip_sizes(&[("max.log", fits)]).is_ok());
        assert!(validate_zip_sizes(&[("max.log", u32::MAX as usize)]).is_err());
    }

    #[test]
    fn oversized_names_are_rejected_instead_of_truncated() {
        let max_name = "a".repeat(u16::MAX as usize);
        let max_data = u32::MAX as usize - 30 - max_name.len();
        assert!(validate_zip_sizes(&[(&max_name, max_data)]).is_ok());
        let over_name = "a".repeat(u16::MAX as usize + 1);
        let error = validate_zip_sizes(&[(&over_name, 1)]).unwrap_err();
        assert!(error.to_string().contains("u16::MAX"), "{error}");
    }

    #[test]
    fn too_many_entries_are_rejected_instead_of_truncated() {
        let max_entries: Vec<(&str, usize)> =
            (0..u16::MAX).map(|_| ("e", 0)).collect();
        assert_eq!(max_entries.len(), usize::from(u16::MAX));
        assert!(validate_zip_sizes(&max_entries).is_ok());
        let over_entries: Vec<(&str, usize)> =
            (0..=u16::MAX).map(|_| ("e", 0)).collect();
        let error = validate_zip_sizes(&over_entries).unwrap_err();
        assert!(error.to_string().contains("u16::MAX"), "{error}");
    }

    #[test]
    fn oversized_central_directory_is_rejected_instead_of_truncated() {
        let big_name = "b".repeat(65_500);
        let entries: Vec<(&str, usize)> = vec![(&big_name, 0); u16::MAX as usize];
        let error = validate_zip_sizes(&entries).unwrap_err();
        assert!(
            error.to_string().contains("central directory"),
            "{error}"
        );
    }

    #[test]
    fn zip_path_uses_a_suffix_instead_of_replacing_an_existing_archive() {
        let dir = std::env::temp_dir().join(format!("leila-zip-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let first = next_zip_path(&dir, 42);
        assert_eq!(first.file_name().unwrap(), "leila-logs-42.zip");
        std::fs::write(&first, b"keep this archive").unwrap();

        let second = next_zip_path(&dir, 42);
        assert_eq!(second.file_name().unwrap(), "leila-logs-42-1.zip");
        std::fs::write(&second, b"keep this archive too").unwrap();

        let third = next_zip_path(&dir, 42);
        assert_eq!(third.file_name().unwrap(), "leila-logs-42-2.zip");
        assert_eq!(std::fs::read(&first).unwrap(), b"keep this archive");
        assert_eq!(std::fs::read(&second).unwrap(), b"keep this archive too");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unique_writer_skips_names_claimed_before_it_starts() {
        let dir = std::env::temp_dir().join(format!("leila-zip-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("leila-logs-42.zip");
        let second = dir.join("leila-logs-42-1.zip");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();

        let path = write_zip_unique(&dir, 42, &[]).unwrap();
        assert_eq!(path.file_name().unwrap(), "leila-logs-42-2.zip");
        assert_eq!(std::fs::read(first).unwrap(), b"first");
        assert_eq!(std::fs::read(second).unwrap(), b"second");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unique_writer_retries_when_another_process_claims_the_name() {
        let dir = std::env::temp_dir().join(format!("leila-zip-race-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut attempts = 0;
        let path = write_zip_unique_with(&dir, 42, &[], |dest, entries| {
            attempts += 1;
            if attempts == 1 {
                std::fs::write(dest, b"created by racing process").unwrap();
                return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
            }
            write_zip(dest, entries)
        })
        .unwrap();

        assert_eq!(attempts, 2);
        assert_eq!(path.file_name().unwrap(), "leila-logs-42-1.zip");
        assert_eq!(
            std::fs::read(dir.join("leila-logs-42.zip")).unwrap(),
            b"created by racing process"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_zip_never_truncates_an_existing_archive() {
        let dir = std::env::temp_dir().join(format!("leila-zip-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("existing.zip");
        std::fs::write(&dest, b"keep this archive").unwrap();

        assert!(write_zip(&dest, &[]).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"keep this archive");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod encoding_tests {
    use super::{add_text_file, decode_text};

    #[test]
    fn unicode_entry_names_are_marked_as_utf8_in_both_headers() {
        let name = "logs/日本語.log";
        let dest = std::env::temp_dir().join(format!("leila-zip-utf8-{}.zip", std::process::id()));
        super::write_zip(&dest, &[(name.to_owned(), Vec::new())]).unwrap();
        let zip = std::fs::read(&dest).unwrap();
        std::fs::remove_file(dest).unwrap();
        let central = 30 + name.len();
        for (flags, filename) in [(6, 30), (central + 8, central + 46)] {
            assert_ne!(u16::from_le_bytes([zip[flags], zip[flags + 1]]) & (1 << 11), 0);
            assert_eq!(&zip[filename..filename + name.len()], name.as_bytes());
        }
    }

    #[test]
    fn same_named_logs_keep_their_source_directories() {
        let root = std::env::temp_dir().join(format!("leila-log-paths-{}", std::process::id()));
        let bin = root.join("bin");
        for (dir, data) in [(&root, "root"), (&bin, "bin")] {
            std::fs::create_dir_all(dir.join("logs")).unwrap();
            std::fs::write(dir.join("logs/play.log"), data).unwrap();
        }
        let mut entries = Vec::new();
        super::add_logs(&mut entries, &root, &bin);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            entries,
            [
                ("logs/play.log".into(), b"root".to_vec()),
                ("bin/logs/play.log".into(), b"bin".to_vec()),
            ]
        );
    }

    #[test]
    fn a_utf16_play_log_is_included_and_redacted() {
        let text = r"INFO mods: C:\Users\Example Name\Leila\bin\leila.exe".to_owned()
            + "\r\nERROR device removed\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let dir = std::env::temp_dir().join(format!("leila-ziplogs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("play.log");
        std::fs::write(&path, &bytes).expect("the log written");
        let mut entries = Vec::new();
        add_text_file(&mut entries, "logs/play.log".to_owned(), &path);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(entries.len(), 1, "the log is in the zip");
        let got = String::from_utf8(entries[0].1.clone()).expect("UTF-8 in the zip");
        assert_eq!(
            got,
            r"INFO mods: C:\Users\<user>\Leila\bin\leila.exe".to_owned()
                + "\r\nERROR device removed\r\n"
        );
    }

    #[test]
    fn every_encoding_decodes() {
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("é ok".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode_text(&be), "é ok", "UTF-16 BE");
        assert_eq!(
            decode_text(&[0xFF, 0xFE, b'o', 0, b'k', 0, b'!']),
            "ok\u{FFFD}"
        );
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x00, 0xD8, b'a', 0]), "\u{FFFD}a");
        assert_eq!(
            decode_text(b"\xEF\xBB\xBFkey = 1"),
            "key = 1",
            "UTF-8 without its mark"
        );
        assert_eq!(decode_text("plain é".as_bytes()), "plain é");
        assert_eq!(
            decode_text(b"caf\xE9 crash at +0x19f4f58"),
            "caf\u{FFFD} crash at +0x19f4f58"
        );
    }
}

#[cfg(test)]
mod place_tests {
    use super::{controls_file, data_dirs};
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leila-ziplogs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        dir
    }

    #[test]
    fn the_controls_file_is_the_one_leila_reads() {
        let root = scratch("controls");
        let bin = root.join("bin");
        let title = root.join("data").join("7952987A");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&title).unwrap();
        assert_eq!(controls_file(None, &root, &bin, None), None);
        let cwd = root.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("controls.ini"), "w").unwrap();
        assert_eq!(controls_file(None, &root, &bin, Some(&cwd)), Some(cwd.join("controls.ini")));
        std::fs::write(bin.join("controls.ini"), "a").unwrap();
        assert_eq!(controls_file(None, &root, &bin, None), Some(bin.join("controls.ini")));
        assert_eq!(controls_file(None, &root, &bin, Some(&cwd)), Some(bin.join("controls.ini")));
        std::fs::write(title.join("controls.ini"), "b").unwrap();
        assert_eq!(controls_file(None, &root, &bin, None), Some(title.join("controls.ini")));
        std::fs::write(root.join("controls.ini"), "c").unwrap();
        assert_eq!(controls_file(None, &root, &bin, None), Some(root.join("controls.ini")));
        let elsewhere = root.join("mine.ini");
        std::fs::write(&elsewhere, "d").unwrap();
        let given = format!(" {} ", elsewhere.display());
        assert_eq!(controls_file(Some(&given), &root, &bin, None), Some(elsewhere.clone()));
        let missing = root.join("missing.ini").display().to_string();
        assert_eq!(controls_file(Some(&missing), &root, &bin, None), Some(root.join("controls.ini")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_data_folders_are_the_ones_leila_writes() {
        let root = Path::new("L:/Leila");
        let user = PathBuf::from("U:/AppData/Local/leila/data");
        assert_eq!(
            data_dirs(Some(user.clone()), false, root),
            vec![("data", user.clone()), ("data-beside-leila", root.join("data"))]
        );
        let set = PathBuf::from("D:/saves");
        assert_eq!(data_dirs(Some(set.clone()), true, root), vec![("data", set)]);
        assert_eq!(data_dirs(Some(root.join("data")), false, root), vec![("data", root.join("data"))]);
        assert_eq!(data_dirs(None, false, root), vec![("data", root.join("data"))]);
    }
}

#[cfg(test)]
mod contents_tests {
    use super::{PIPELINE_NOTES, add_logs, add_pipeline_notes, pipeline_dirs};
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leila-zip-contents-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn text_files_in_the_logs_folder_are_taken_with_the_logs() {
        let root = scratch("logs");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        for name in ["play.log", "stacks.TXT", "leila-logs-1.zip", "frame.png"] {
            std::fs::write(logs.join(name), name).unwrap();
        }
        let mut entries = Vec::new();
        add_logs(&mut entries, &root, &root.join("bin"));
        std::fs::remove_dir_all(&root).unwrap();
        let mut names: Vec<_> = entries.into_iter().map(|(name, _)| name).collect();
        names.sort();
        assert_eq!(names, ["logs/play.log", "logs/stacks.TXT"]);
    }

    #[test]
    fn the_pipelines_folder_in_use_is_looked_in_first() {
        let root = Path::new("root");
        assert_eq!(
            pipeline_dirs(Some(" elsewhere "), Some(Path::new("cache")), root),
            [PathBuf::from("elsewhere"), Path::new("cache").join("pipelines"), root.join("cache").join("pipelines")]
        );
        assert_eq!(
            pipeline_dirs(Some(""), Some(&root.join("cache")), root),
            [root.join("cache").join("pipelines")]
        );
        assert_eq!(pipeline_dirs(None, None, root), [root.join("cache").join("pipelines")]);
    }

    #[test]
    fn the_notes_beside_the_pipelines_are_taken_and_nothing_else_there() {
        let root = scratch("notes");
        let (first, second) = (root.join("first"), root.join("second"));
        for dir in [&first, &second] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(second.join("static-samplers.txt"), "second").unwrap();
        std::fs::write(first.join("quad-pipelines.txt"), r"C:\Users\Example Name\x").unwrap();
        std::fs::write(second.join("quad-pipelines.txt"), "not this one").unwrap();
        std::fs::write(first.join("created-pipelines.bin"), [0u8; 8]).unwrap();
        let mut entries = Vec::new();
        add_pipeline_notes(&mut entries, &[first, second, root.join("missing")]);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            entries,
            [
                ("cache/pipelines/static-samplers.txt".to_owned(), b"second".to_vec()),
                ("cache/pipelines/quad-pipelines.txt".to_owned(), br"C:\Users\<user>\x".to_vec()),
            ]
        );
        assert!(PIPELINE_NOTES.contains(&"static-samplers.txt"));
    }
}
