use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

mod packed {
    include!(concat!(env!("OUT_DIR"), "/xess_files.rs"));
}

const LICENSES: [(&str, &str); 2] = [
    ("xess.license.txt", include_str!("../../src/licenses/xess.txt")),
    ("xess.third-party-programs.txt", include_str!("../../src/licenses/xess-third-party.txt")),
];

static FAILED: AtomicBool = AtomicBool::new(false);

pub fn size(name: &str) -> Option<u64> {
    packed::FILES.iter().find(|(n, _, _)| *n == name).map(|(_, size, _)| *size)
}

pub fn whole(dir: &Path, name: &str) -> bool {
    size(name).is_some_and(|size| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.len() == size))
}

pub fn packaged() -> bool {
    !cfg!(test) && packed::PACK.is_some() && !FAILED.load(Ordering::SeqCst)
}

pub fn place(dir: &Path) -> Result<(), String> {
    let Some(pack) = packed::PACK else { return Ok(()) };
    let done = unpack(dir, pack, packed::FILES);
    FAILED.store(done.is_err(), Ordering::SeqCst);
    done
}

fn unpack(dir: &Path, pack: &[u8], files: &[(&str, u64, &str)]) -> Result<(), String> {
    let here = |name: &str, size: u64| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.len() == size);
    if files.iter().all(|(name, size, _)| here(name, *size)) && LICENSES.iter().all(|(name, _)| dir.join(name).is_file()) {
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for (name, text) in LICENSES {
        std::fs::write(dir.join(name), text).map_err(|e| e.to_string())?;
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(pack)).map_err(|e| e.to_string())?;
    for (name, size, sha256) in files {
        if here(name, *size) {
            continue;
        }
        let part = dir.join(format!("{name}.part"));
        let written = (|| -> Result<(), String> {
            let mut from = archive.by_name(name).map_err(|e| e.to_string())?;
            let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
            let mut hash = Sha256::new();
            let mut buffer = vec![0u8; 1 << 20];
            loop {
                let n = from.read(&mut buffer).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                hash.update(&buffer[..n]);
                out.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
            }
            out.flush().map_err(|e| e.to_string())?;
            drop(out);
            if format!("{:x}", hash.finalize()) != *sha256 {
                return Err(format!("{name} is damaged"));
            }
            let to = dir.join(name);
            let _ = std::fs::remove_file(&to);
            std::fs::rename(&part, &to).map_err(|e| e.to_string())
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&part);
            return written;
        }
    }
    if files.iter().all(|(name, size, _)| here(name, *size)) { Ok(()) } else { Err(crate::engine::REMOVED.into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn unpacks_only_whole_files() {
        let dir = std::env::temp_dir().join(format!("leila-xess-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let one = format!("{:x}", Sha256::digest(b"first"));
        let two = format!("{:x}", Sha256::digest(b"second"));
        let files = [("a.dll", 5, one.as_str()), ("b.dll", 6, two.as_str())];
        let good = pack(&[("a.dll", b"first"), ("b.dll", b"second")]);
        unpack(&dir, &good, &files).unwrap();
        assert_eq!(std::fs::read(dir.join("b.dll")).unwrap(), b"second");
        assert_eq!(std::fs::read_to_string(dir.join("xess.license.txt")).unwrap(), LICENSES[0].1);
        assert!(dir.join("xess.third-party-programs.txt").is_file());
        std::fs::write(dir.join("a.dll"), b"cut").unwrap();
        unpack(&dir, &good, &files).unwrap();
        assert_eq!(std::fs::read(dir.join("a.dll")).unwrap(), b"first");
        std::fs::remove_file(dir.join("b.dll")).unwrap();
        assert!(unpack(&dir, &pack(&[("a.dll", b"first"), ("b.dll", b"sec0nd")]), &files).is_err());
        assert!(!dir.join("b.dll").exists() && !dir.join("b.dll.part").exists());
        assert!(unpack(&dir, &pack(&[("a.dll", b"first")]), &files).is_err());
        assert!(unpack(&dir, b"not a pack", &files).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_list_names_every_file() {
        assert_eq!(packed::FILES.len(), 3);
        for name in [crate::download::XESS_DLL, crate::download::XESS_FRAME_FILES[0], crate::download::XESS_FRAME_FILES[1]] {
            assert!(size(name).is_some_and(|s| s > 100_000), "{name}");
        }
        for (_, _, sha256) in packed::FILES {
            assert!(sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        }
        assert!(LICENSES[0].1.contains("Intel"));
    }

    #[test]
    fn a_built_in_pack_holds_the_right_files() {
        let Some(pack) = packed::PACK else { return };
        let dir = std::env::temp_dir().join(format!("leila-xess-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        unpack(&dir, pack, packed::FILES).unwrap();
        for (name, _, sha256) in packed::FILES {
            assert_eq!(crate::update::sha256(&dir.join(name)).unwrap(), *sha256);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
