//! Reproduce engine/build.ps1's checkout, rename.py and patch assembly without
//! adding Python or PowerShell to XSEmu's Git/Rust/MSVC build requirements.
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const RENAME_SHA: &str = "7346345e391de8585c2a9f2c1a8716aa290cc4b433d4e4ce98917b2a0cc4446d";
const UPSTREAM: &str = "https://github.com/larpcity/larp.git";

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(dir).args(args).output()?;
    if !output.status.success() {
        return Err(format!("git {} failed in {}: {}", args.join(" "), dir.display(),
            String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn name(s: &str) -> String {
    s.replace("LARP", "LEILA").replace("Larp", "Leila").replace("larp", "leila")
}

fn text(s: &str) -> String {
    // Equivalent to rename.py's negative-lookbehind padding rule. Work in
    // bytes so UTF-8 and CRLF are retained, just as in the original script.
    let protected = s.replace("larpcity", "\0KEEP\0");
    let bytes = protected.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let start = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        let word = bytes.get(i..i + 4);
        let matched = matches!(word, Some(b"larp" | b"LARP" | b"Larp"));
        if start && matched && bytes.get(i + 4..i + 6) == Some(b"  ") {
            out.extend_from_slice(&bytes[i..i + 4]);
            i += 5; // Leave all but one of the padding spaces.
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    name(std::str::from_utf8(&out).unwrap()).replace("\0KEEP\0", "larpcity")
}

fn rename_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let dest = to.join(name(entry.file_name().to_str().ok_or("non-UTF-8 engine filename")?));
        if entry.file_type()?.is_dir() {
            rename_tree(&source, &dest)?;
            continue;
        }
        let bytes = fs::read(&source)?;
        let extension = source.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        let binary = matches!(extension.as_str(), "png" | "ico" | "bin" | "dxil" | "dll" | "exe" |
            "zip" | "wav" | "ogg" | "opus" | "ttf" | "otf" | "jpg" | "gif" | "pdb" | "lib");
        match std::str::from_utf8(&bytes) {
            Ok(s) if !binary => fs::write(dest, text(s))?,
            _ => fs::write(dest, bytes)?,
        }
    }
    Ok(())
}

fn fixes(src: &Path) -> Result<()> {
    for (path, old, new) in [
        ("crates/leila-hle/src/modules/dstorage/store.rs",
         "const MAGIC: &[u8; 16] = b\"leila dstorage\\0\\0\\0\";",
         "const MAGIC: &[u8; 16] = b\"leila dstorage\\0\\0\";"),
        ("crates/leila-hle/src/modules/gameinput.rs",
         "id[..4].copy_from_slice(b\"leila\");",
         "id[..5].copy_from_slice(b\"leila\");"),
    ] {
        let path = src.join(path);
        // Python's text-mode reads normalize newlines in these two files only.
        let value = fs::read_to_string(&path)?.replace("\r\n", "\n").replace('\r', "\n");
        if value.matches(old).count() != 1 {
            return Err(format!("rename.py fix not found in {}", path.display()).into());
        }
        fs::write(path, value.replace(old, new))?;
    }
    Ok(())
}

fn verified_rename(bytes: &[u8]) -> Result<Vec<u8>> {
    // Git's Windows checkout can convert this text file from LF to CRLF.
    // Verify its contents in Git's canonical LF form, without accepting any
    // other source changes. Use the same bytes for the source-cache key.
    let canonical = std::str::from_utf8(bytes)?.replace("\r\n", "\n").into_bytes();
    if format!("{:x}", Sha256::digest(&canonical)) != RENAME_SHA {
        return Err("Leila's rename.py changed; its XSEmu port must be verified before building".into());
    }
    Ok(canonical)
}

pub fn prepare(root: &Path) -> Result<PathBuf> {
    let engine = root.join("engine");
    let rename = verified_rename(&fs::read(engine.join("rename.py"))?)?;
    let base = fs::read_to_string(engine.join("BASE"))?.trim().to_string();
    if base.len() != 40 || !base.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("engine/BASE must contain a Git commit SHA".into());
    }
    let mut patches = fs::read_dir(engine.join("patches"))?
        .map(|e| e.map(|e| e.path())).collect::<std::io::Result<Vec<_>>>()?;
    patches.retain(|p| p.extension().is_some_and(|s| s == "patch"));
    patches.sort();
    if patches.is_empty() { return Err("Leila's engine patches are missing".into()); }
    let mut key = Sha256::new();
    key.update(b"xsemu-rename-port-v1\0");
    key.update(base.as_bytes());
    key.update(rename);
    for patch in &patches {
        key.update(patch.file_name().unwrap().to_string_lossy().as_bytes());
        key.update(fs::read(patch)?);
    }
    let fingerprint = format!("{:x}", key.finalize());
    let work = engine.join("work");
    let src = work.join("src");
    let marker = work.join("source-key");
    if let Ok(saved) = fs::read_to_string(&marker) {
        let mut lines = saved.lines();
        if lines.next() == Some(fingerprint.as_str()) {
            if let (Some(tree), Ok(actual), Ok(status)) = (
                lines.next(), git(&src, &["rev-parse", "HEAD^{tree}"]),
                git(&src, &["status", "--porcelain", "--untracked-files=no"]),
            ) {
                if tree == actual && status.is_empty() { return Ok(src); }
            }
        }
    }
    fs::create_dir_all(&work)?;
    let upstream = work.join("upstream");
    if !upstream.join(".git").exists() {
        let status = Command::new("git").args(["clone", "--quiet", "--no-checkout", "--filter=blob:none", UPSTREAM])
            .arg(&upstream).status()?;
        if !status.success() { return Err("could not clone Leila's pinned engine base".into()); }
    }
    git(&upstream, &["-c", "core.autocrlf=false", "fetch", "--quiet", "origin", &base])?;
    let plain = work.join("plain");
    if plain.exists() { fs::remove_dir_all(&plain)?; }
    git(&upstream, &["worktree", "prune"])?;
    let plain_str = plain.to_str().ok_or("non-UTF-8 build path")?;
    git(&upstream, &["-c", "core.autocrlf=true", "worktree", "add", "--quiet", "--force", "--detach", plain_str, &base])?;
    fs::remove_file(plain.join(".git"))?;
    if src.exists() { fs::remove_dir_all(&src)?; }
    rename_tree(&plain, &src)?;
    fixes(&src)?;
    fs::remove_dir_all(plain)?;
    git(&upstream, &["worktree", "prune"])?;
    git(&src, &["init", "--quiet"])?;
    for (k, v) in [("core.autocrlf", "false"), ("user.name", "leila"),
        ("user.email", "leila@localhost"), ("commit.gpgsign", "false")] {
        git(&src, &["config", k, v])?;
    }
    git(&src, &["add", "-A"])?;
    git(&src, &["commit", "--quiet", "-m", "base"])?;
    for patch in patches {
        if let Err(e) = git(&src, &["am", "--quiet", "--keep-cr", patch.to_str().ok_or("non-UTF-8 patch path")?]) {
            let _ = git(&src, &["am", "--abort"]);
            return Err(e);
        }
    }
    let tree = git(&src, &["rev-parse", "HEAD^{tree}"])?;
    fs::write(marker, format!("{fingerprint}\n{tree}\n"))?;
    Ok(src)
}

#[cfg(test)]
mod tests {
    #[test]
    fn verifies_the_pinned_script_with_lf_or_windows_crlf() {
        let source = std::str::from_utf8(include_bytes!("../../engine/rename.py")).unwrap();
        let lf = source.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        assert_ne!(lf.as_bytes(), crlf.as_bytes());
        assert_eq!(super::verified_rename(lf.as_bytes()).unwrap(), lf.as_bytes());
        assert_eq!(super::verified_rename(crlf.as_bytes()).unwrap(), lf.as_bytes());
    }

    #[test]
    fn rejects_script_changes_with_either_line_ending() {
        let source = std::str::from_utf8(include_bytes!("../../engine/rename.py")).unwrap();
        let changed = source.replace("\r\n", "\n").replacen("import os", "import sys", 1);
        let changed_crlf = changed.replace('\n', "\r\n");
        for bytes in [changed.as_bytes(), changed_crlf.as_bytes()] {
            assert!(super::verified_rename(bytes).is_err());
        }
    }

    #[test]
    fn matches_original_rename_padding_cases_and_protected_host() {
        assert_eq!(super::text("larp  LARP   Larp  _larp  alarp  larp\r\nlarpcity/larp"),
            "leila LEILA  Leila _leila  aleila  leila\r\nlarpcity/leila");
        assert_eq!(super::text("élarp   larp    larp"), "éleila  leila   leila");
        assert_eq!(super::name("LARP-Larp-larp"), "LEILA-Leila-leila");
    }
}
