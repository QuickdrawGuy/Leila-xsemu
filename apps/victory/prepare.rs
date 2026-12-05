//! Package the unchanged Leila engine and UI for XSEmu's single-Cargo build.
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn copy(from: &Path, to: &Path) -> Result<()> {
    let bytes = fs::read(from)?;
    if fs::read(to).ok().as_deref() != Some(bytes.as_slice()) {
        fs::create_dir_all(to.parent().ok_or("missing destination folder")?)?;
        fs::write(to, bytes)?;
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        } else {
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn fidelityfx(out: &Path) -> Result<()> {
    // Same upstream URLs and pinned hashes as Leila's original build.ps1.
    let base = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX";
    let dir = out.join("amd");
    fs::create_dir_all(&dir)?;
    for (name, expected) in [
        (
            "amd_fidelityfx_loader_dx12.dll",
            "e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb",
        ),
        (
            "amd_fidelityfx_framegeneration_dx12.dll",
            "e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6",
        ),
        (
            "amd_fidelityfx_upscaler_dx12.dll",
            "aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace",
        ),
    ] {
        let path = dir.join(name);
        if fs::read(&path).ok().is_some_and(|b| digest(&b) == expected) {
            continue;
        }
        println!("cargo:warning=Fetching Leila's original {name}");
        let bytes = ureq::get(format!("{base}/signedbin/{name}"))
            .call()?
            .body_mut()
            .with_config()
            .limit(128 * 1024 * 1024)
            .read_to_vec()?;
        if digest(&bytes) != expected {
            return Err(format!(
                "{name} does not match Leila's pinned SHA-256; refusing to bundle it"
            )
            .into());
        }
        fs::write(path, bytes)?;
    }
    let license = dir.join("LICENSE.md");
    if !license.is_file() {
        let bytes = ureq::get(format!("{base}/docs/license.md"))
            .call()?
            .body_mut()
            .read_to_vec()?;
        fs::write(license, bytes)?;
    }
    Ok(())
}

fn translator(build: &Path) -> Result<String> {
    let mut outputs = Vec::new();
    for entry in fs::read_dir(build)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("leila-gpu-")
        {
            let output = entry.path().join("output");
            if let Ok(metadata) = fs::metadata(&output) {
                outputs.push((metadata.modified()?, output));
            }
        }
    }
    outputs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in outputs {
        for line in fs::read_to_string(path)?.lines() {
            if let Some(value) = line.strip_prefix("cargo:rustc-env=LEILA_TRANSLATOR=") {
                if !value.is_empty() && value.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Ok(value.to_string());
                }
            }
        }
    }
    Err("Leila's translator key was not found in the engine build output".into())
}

pub fn run(root: &Path) -> Result<()> {
    let target = std::env::var("TARGET")?;
    if target != "x86_64-pc-windows-msvc" {
        return Err("The XSEmu Leila launcher requires --target x86_64-pc-windows-msvc".into());
    }
    let engine = root.join("engine");
    let target_dir = root.join("target/xsemu-engine");
    // Separate target folders prevent nested Cargo from waiting on its parent.
    println!("cargo:rerun-if-changed={}", engine.display());
    println!(
        "cargo:rerun-if-changed={}",
        root.join("apps/victory/frontend").display()
    );
    println!("cargo:warning=Building Leila's unchanged engine with its original lockfile");
    let status = Command::new(std::env::var_os("CARGO").ok_or("Cargo executable missing")?)
        .current_dir(&engine)
        .args([
            "build",
            "--release",
            "--locked",
            "--target",
            &target,
            "--target-dir",
        ])
        .arg(&target_dir)
        .args(["-p", "leila"])
        .status()?;
    if !status.success() {
        return Err(format!("Leila engine build failed: {status}").into());
    }
    let built = target_dir.join(&target).join("release");
    let out = root.join("launcher/src-tauri/resources/engine");
    for (from, to) in [
        (built.join("leila.exe"), out.join("leila.exe")),
        (engine.join("LICENSE"), out.join("LICENSE.txt")),
        (
            engine.join("THIRD-PARTY-NOTICES.txt"),
            out.join("THIRD-PARTY-NOTICES.txt"),
        ),
        (
            engine.join("starter-pipelines.bin"),
            out.join("starter-pipelines.bin"),
        ),
    ] {
        copy(&from, &to)?;
    }
    fidelityfx(&out)?;
    let version = fs::read_to_string(engine.join("Cargo.toml"))?
        .lines()
        .find_map(|l| {
            l.strip_prefix("version = \"")
                .and_then(|v| v.strip_suffix('"'))
        })
        .ok_or("Leila engine version missing")?
        .to_string();
    let engine_hash = digest(&fs::read(out.join("leila.exe"))?);
    let translator = translator(&built.join("build"))?;
    fs::write(
        out.join("engine.txt"),
        format!("{version}\n{engine_hash}\n{translator}"),
    )?;
    // This is the production output of the original locked npm build. Shipping
    // it here keeps XSEmu's Rust/MSVC-only build usable without Node.js.
    copy_tree(
        &root.join("apps/victory/frontend"),
        &root.join("launcher/dist"),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_original_cargo_translator_line() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("leila-translator-{}-{unique}", std::process::id()));
        let gpu = root.join("leila-gpu-fixture");
        std::fs::create_dir_all(&gpu).unwrap();
        let key = "a".repeat(64);
        std::fs::write(
            gpu.join("output"),
            format!("cargo:rustc-env=LEILA_BUILD=v2.0.0\ncargo:rustc-env=LEILA_TRANSLATOR={key}\n"),
        )
        .unwrap();
        assert_eq!(super::translator(&root).unwrap(), key);
        std::fs::remove_dir_all(root).unwrap();
    }
}
