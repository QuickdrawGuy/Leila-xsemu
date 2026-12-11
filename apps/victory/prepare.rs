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

fn sdl(out: &Path, work: &Path) -> Result<()> {
    let dll_sha = "66844f10251cc1c10619ed5d8e4e3224f564900ee6d69ba87d63de782addae40";
    if fs::read(out.join("SDL3.dll")).ok().is_some_and(|b| digest(&b) == dll_sha) {
        return Ok(());
    }
    let archive = work.join("SDL3-3.4.20-win32-x64.zip");
    let zip_sha = "368bed8b24e44ad9ea372990814f2343fcfb9e468abb7f8f4a3bc146c7304752";
    let bytes = match fs::read(&archive) {
        Ok(bytes) if digest(&bytes) == zip_sha => bytes,
        _ => {
            let bytes = ureq::get("https://github.com/libsdl-org/SDL/releases/download/release-3.4.20/SDL3-3.4.20-win32-x64.zip")
                .call()?.body_mut().with_config().limit(128 * 1024 * 1024).read_to_vec()?;
            if digest(&bytes) != zip_sha {
                return Err("SDL3 archive does not match Leila's pinned SHA-256".into());
            }
            fs::write(archive, &bytes)?;
            bytes
        }
    };
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut zip.by_name("SDL3.dll")?, &mut bytes)?;
    if digest(&bytes) != dll_sha {
        return Err("SDL3.dll does not match Leila's pinned SHA-256".into());
    }
    fs::write(out.join("SDL3.dll"), bytes)?;
    Ok(())
}

pub fn run(root: &Path) -> Result<()> {
    let target = std::env::var("TARGET")?;
    if target != "x86_64-pc-windows-msvc" {
        return Err("The XSEmu Leila launcher requires --target x86_64-pc-windows-msvc".into());
    }
    // Watch only inputs: engine/work contains generated sources and artifacts.
    for input in ["engine/BASE", "engine/rename.py", "engine/patches", "apps/victory/frontend"] {
        println!("cargo:rerun-if-changed={}", root.join(input).display());
    }
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:warning=Preparing Leila v2.1.0's original pinned engine and patches");
    let engine = crate::engine_source::prepare(root)?;
    let target_dir = engine.join("target");
    // Keep the engine's own workspace, lockfile and release profile. A separate
    // target directory prevents nested Cargo from waiting on its parent.
    let status = Command::new(std::env::var_os("CARGO").ok_or("Cargo executable missing")?)
        .current_dir(&engine)
        .args(["build", "--release", "--locked", "--target", &target, "--target-dir"])
        .arg(&target_dir)
        .args(["-p", "leila"])
        .status()?;
    if !status.success() {
        return Err(format!("Leila engine build failed: {status}").into());
    }
    let built = target_dir.join(&target).join("release");
    let out = root.join("launcher/src-tauri/resources/engine");
    // Remove obsolete resources from an older Leila installation of the source.
    for name in ["starter-pipelines.bin", "THIRD-PARTY-NOTICES.txt"] {
        let old = out.join(name);
        if old.is_file() { fs::remove_file(old)?; }
    }
    copy(&built.join("leila.exe"), &out.join("leila.exe"))?;
    copy(&engine.join("LICENSE"), &out.join("LICENSE.txt"))?;
    let shaders = out.join("shader-replace");
    if shaders.exists() { fs::remove_dir_all(&shaders)?; }
    copy_tree(&target_dir.join("shader-replace"), &shaders)?;
    sdl(&out, &root.join("engine/work"))?;
    fidelityfx(&out)?;
    let commit = crate::engine_source::git(&engine, &["rev-parse", "HEAD"])?;
    let shader = crate::engine_source::git(&engine, &["rev-parse", "HEAD:crates/leila-shader"])?;
    let shaders = crate::engine_source::git(&engine, &["rev-parse", "HEAD:shaders"])?;
    let engine_hash = digest(&fs::read(out.join("leila.exe"))?);
    fs::write(out.join("engine.txt"), format!("{commit}\n{engine_hash}\n{shader}{shaders}"))?;
    // Original production UI, checked in so XSEmu does not require Node.js.
    let dist = root.join("launcher/dist");
    if dist.exists() { fs::remove_dir_all(&dist)?; }
    copy_tree(&root.join("apps/victory/frontend"), &dist)?;
    Ok(())
}
