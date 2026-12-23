$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path (Split-Path $PSScriptRoot))
$engine = Join-Path $repo 'Engine'
$pack = Join-Path $repo 'Launcher\src-tauri\resources\engine\shader-replace'
$probe = Join-Path $env:RUNNER_TEMP 'leila-original-shader-loader'
$target = Join-Path $engine 'target'
New-Item -ItemType Directory -Force (Join-Path $probe 'src') | Out-Null
$graphics = (Join-Path $engine 'Source/Graphics').Replace('\','/') | ConvertTo-Json -Compress
$shader = (Join-Path $engine 'Source/Shader').Replace('\','/') | ConvertTo-Json -Compress
@"
[package]
name = "leila-shader-loader-probe"
version = "0.0.0"
edition = "2021"
[workspace]
[dependencies]
leila-gpu = { path = $graphics }
leila-shader = { path = $shader, features = ["host"] }
[profile.release]
debug = "line-tables-only"
lto = "thin"
"@ | Set-Content (Join-Path $probe 'Cargo.toml') -Encoding utf8
$switches = (Join-Path $repo 'Launcher/src-tauri/src/switches.rs').Replace('\','/') | ConvertTo-Json -Compress
$source = @'
use std::path::PathBuf;
fn main() {
    let path = PathBuf::from(std::env::args_os().nth(1).expect("shader directory"));
    // Match the defaults that exposed the missing bundle on the user's PC.
    for (key, value) in switches::measured(Some("NVIDIA"), 16) {
        unsafe { std::env::set_var(key, value); }
    }
    unsafe { std::env::set_var("LEILA_SHADER_REPLACE", &path); }
    leila_gpu::shader_replace::open().expect("original Leila shader loader rejected the bundle");
    let mut loaded = 0;
    for entry in std::fs::read_dir(&path).expect("shader folder") {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let parts: Vec<_> = name.split('.').collect();
        if parts.len() == 3 && parts[2] == "dxil" &&
            leila_gpu::shader_replace::has_entry(parts[0], parts[1]) { loaded += 1; }
    }
    assert!(loaded > 0, "shader bundle has no usable programs; an empty directory is not a fix");
    println!("PASS: original Leila shader loader accepted {loaded} base programs; refused count {}",
        leila_gpu::shader_replace::counts()[1]);
}
'@
("#[allow(dead_code)]`n#[path = $switches]`nmod switches;`n" + $source) | Set-Content (Join-Path $probe 'src/main.rs') -Encoding utf8
# Keep the engine's exact dependency versions; Cargo prunes unused entries offline.
Copy-Item (Join-Path $engine 'Cargo.lock') (Join-Path $probe 'Cargo.lock') -Force
$oldFlags = $env:RUSTFLAGS
$oldEncoded = $env:CARGO_ENCODED_RUSTFLAGS
try {
    $env:CARGO_ENCODED_RUSTFLAGS = $null
    $env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
    cargo run --offline --release --manifest-path (Join-Path $probe 'Cargo.toml') --target x86_64-pc-windows-msvc --target-dir $target -- $pack
    if ($LASTEXITCODE -ne 0) { throw 'Original shader loader failed on the packaged release assets' }
    $binary = Join-Path $target 'x86_64-pc-windows-msvc\release\leila-shader-loader-probe.exe'
    $empty = Join-Path $probe 'empty-shader-set'
    New-Item -ItemType Directory -Force $empty | Out-Null
    $negative = Start-Process -FilePath $binary -ArgumentList ('"' + $empty + '"') -PassThru -Wait -RedirectStandardOutput (Join-Path $probe 'empty.out') -RedirectStandardError (Join-Path $probe 'empty.err')
    if ($negative.ExitCode -eq 0) { throw 'Regression: an empty shader directory incorrectly passed validation' }
    Write-Host 'PASS: empty shader bundle is rejected by the startup regression check'
} finally {
    $env:RUSTFLAGS = $oldFlags
    $env:CARGO_ENCODED_RUSTFLAGS = $oldEncoded
}
