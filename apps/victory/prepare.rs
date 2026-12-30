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
    // Retain the existing adapter's verified optional AMD runtime.
    // The SDK version is independent of Leila's launcher version.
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
    if fs::read(out.join("SDL3.dll"))
        .ok()
        .is_some_and(|b| digest(&b) == dll_sha)
    {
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

fn xess(root: &Path, downloads: &Path) -> Result<()> {
    // Match v2.4.1's Get-Xess in build.ps1, including Intel's SDK archive
    // checksum and every original file size/checksum from xess.json.
    let manifest: Vec<serde_json::Value> = serde_json::from_slice(&fs::read(
        root.join("Launcher/src-tauri/xess.json"),
    )?)?;
    let out = root.join("Launcher/src-tauri/resources/xess");
    if manifest.len() != 3 {
        return Err("Leila's XeSS file manifest changed; verify its packaging first".into());
    }
    let mut expected = Vec::new();
    for file in &manifest {
        let name = file["name"].as_str().ok_or("XeSS file name missing")?;
        if !matches!(name, "libxess.dll" | "libxess_fg.dll" | "libxell.dll") {
            return Err("Unexpected file in Leila's XeSS manifest".into());
        }
        let size = file["size"].as_u64().ok_or("XeSS file size missing")?;
        let sha = file["sha256"].as_str().ok_or("XeSS file checksum missing")?;
        expected.push((name, size, sha));
    }
    if expected.iter().all(|(name, size, sha)| {
        fs::read(out.join(name))
            .ok()
            .is_some_and(|bytes| bytes.len() as u64 == *size && digest(&bytes) == *sha)
    }) {
        return Ok(());
    }
    const SDK_SHA: &str = "88b8a373f30e33f3558a77a93e634f11b8132fc3047ea1a8edeead32b8471990";
    let sdk = downloads.join("XeSS_SDK_3.0.2.zip");
    let bytes = match fs::read(&sdk) {
        Ok(bytes) if digest(&bytes) == SDK_SHA => bytes,
        _ => {
            println!("cargo:warning=Fetching Leila's original Intel XeSS SDK 3.0.2");
            let bytes = ureq::get("https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip")
                .call()?.body_mut().with_config().limit(128 * 1024 * 1024).read_to_vec()?;
            if digest(&bytes) != SDK_SHA {
                return Err("XeSS SDK does not match Leila's pinned SHA-256".into());
            }
            fs::write(sdk, &bytes)?;
            bytes
        }
    };
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    fs::create_dir_all(&out)?;
    for (name, size, sha) in expected {
        let mut file = archive.by_name(&format!("bin/{name}"))?;
        if file.size() != size {
            return Err(format!("XeSS SDK file {name} has the wrong size").into());
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut bytes)?;
        if bytes.len() as u64 != size || digest(&bytes) != sha {
            return Err(format!("XeSS SDK file {name} does not match Leila's checksum").into());
        }
        fs::write(out.join(name), bytes)?;
    }
    Ok(())
}

fn release_shaders(out: &Path, downloads: &Path) -> Result<()> {
    use crate::release_assets::{RELEASE_BYTES, RELEASE_SHA256, RELEASE_URL};
    let archive = downloads.join("Leila.V2.4.1.exe");
    let bytes = match fs::read(&archive) {
        Ok(bytes) if bytes.len() == RELEASE_BYTES && digest(&bytes) == RELEASE_SHA256 => bytes,
        _ => {
            println!("cargo:warning=Fetching the pinned official Leila v2.4.1 shader assets");
            let bytes = ureq::get(RELEASE_URL)
                .call()?
                .body_mut()
                .with_config()
                .limit((RELEASE_BYTES + 1) as u64)
                .read_to_vec()?;
            if bytes.len() != RELEASE_BYTES || digest(&bytes) != RELEASE_SHA256 {
                return Err("Official Leila v2.4.1 does not match its pinned SHA-256; refusing to bundle shader assets".into());
            }
            fs::write(&archive, &bytes)?;
            bytes
        }
    };
    let files = crate::release_assets::shaders(&bytes)?;
    let inventory: std::collections::BTreeMap<_, _> = files
        .iter()
        .map(|(name, data)| (name.as_str(), digest(data)))
        .collect();
    let inventory_path = std::path::PathBuf::from(
        std::env::var_os("OUT_DIR").ok_or("Cargo build output folder missing")?,
    )
    .join("xsemu_shader_manifest.json");
    fs::write(inventory_path, serde_json::to_vec(&inventory)?)?;
    for (relative, data) in &files {
        let path = out.join("shader-replace").join(relative);
        fs::create_dir_all(path.parent().ok_or("shader destination missing")?)?;
        fs::write(path, data)?;
    }
    println!(
        "cargo:warning=Bundled {} original v2.4.1 shader assets ({} DXIL programs)",
        files.len(),
        crate::release_assets::DXIL_FILES
    );
    Ok(())
}

pub fn run(root: &Path) -> Result<()> {
    let target = std::env::var("TARGET")?;
    if target != "x86_64-pc-windows-msvc" {
        return Err("The XSEmu Leila launcher requires --target x86_64-pc-windows-msvc".into());
    }
    // Watch source inputs only. Generated targets and bundled resources are
    // deliberately excluded, so the nested build cannot invalidate itself.
    for input in [
        "Engine/Cargo.toml",
        "Engine/Cargo.lock",
        "Engine/rust-toolchain.toml",
        "Engine/.cargo",
        "Engine/Source",
        "Engine/Scripts/get-d3d12.ps1",
        "Shaders",
        "LICENSE",
        "apps/victory/frontend",
        "apps/victory/release_assets.rs",
        "Launcher/src-tauri/xess.json",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(input).display());
    }
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:warning=Preparing Leila v2.4.1's original engine and launcher");
    let engine = root.join("Engine");
    let target_dir = engine.join("target");
    // Match upstream build.ps1: separate workspace/lockfile/release profile,
    // AVX2 baseline, and a separate target directory from the parent Cargo.
    let status = Command::new(std::env::var_os("CARGO").ok_or("Cargo executable missing")?)
        .current_dir(&engine)
        // Cargo supplies encoded parent flags to build scripts; let the
        // engine use upstream build.ps1's CPU flags instead of the GUI CRT flags.
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env("RUSTFLAGS", "-C target-cpu=x86-64-v3")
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
    let out = root.join("Launcher/src-tauri/resources/engine");
    // Match upstream's clean packaging, including removal of retired engines
    // and shader replacements when a previously built checkout is updated.
    if out.exists() {
        fs::remove_dir_all(&out)?;
    }
    fs::create_dir_all(&out)?;
    copy(&built.join("leila.exe"), &out.join("leila.exe"))?;
    copy(&root.join("LICENSE"), &out.join("LICENSE.txt"))?;
    let status = Command::new("powershell.exe")
        // A PowerShell 7 parent can otherwise mask Windows PowerShell's
        // standard modules. This changes only the child process environment.
        .env_remove("PSModulePath")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(engine.join("Scripts/get-d3d12.ps1"))
        .arg("-To")
        .arg(out.join("D3D12"))
        .status()?;
    if !status.success() {
        return Err(format!("Leila's Direct3D 12 preparation failed: {status}").into());
    }
    // Retain the same pinned SDL/FSR runtimes provided by the existing adapter.
    // Upstream build.ps1 describes these as optional extras for source builds.
    let downloads = target_dir.join("xsemu-downloads");
    fs::create_dir_all(&downloads)?;
    // The public source omits the replacement programs used by the default
    // launcher settings. Bundle that exact release's complete shader set;
    // never replace our source-built engine with the downloaded executable.
    release_shaders(&out, &downloads)?;
    sdl(&out, &downloads)?;
    fidelityfx(&out)?;
    xess(root, &downloads)?;
    let engine_hash = digest(&fs::read(out.join("leila.exe"))?);
    fs::write(
        out.join("engine.txt"),
        format!("leila\nlocal-{}\nlocal\n", &engine_hash[..8]),
    )?;
    // Production UI generated from the unchanged upstream sources and lockfile;
    // checking it in keeps Node.js out of XSEmu's install requirements.
    let dist = root.join("Launcher/dist");
    if dist.exists() {
        fs::remove_dir_all(&dist)?;
    }
    copy_tree(&root.join("apps/victory/frontend"), &dist)?;
    Ok(())
}
