$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$engine = Join-Path $root 'Engine'
$launcher = Join-Path $root 'Launcher'
$pack = Join-Path $launcher 'src-tauri\resources\engine'
$extras = Join-Path $root 'extras'

function Invoke-Step([string]$Name, [scriptblock]$Run) {
    Write-Host ''
    Write-Host "== $Name =="
    $global:LASTEXITCODE = 0
    & $Run
    if ($LASTEXITCODE -ne 0) { throw "$Name failed (code $LASTEXITCODE)" }
}

foreach ($tool in 'cargo', 'npm') {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "$tool was not found. Install it first, then open a new PowerShell window." }
}

$oldFlags = $env:RUSTFLAGS
$oldChannel = $env:LEILA_CHANNEL
$oldTarget = $env:CARGO_TARGET_DIR
try {
    $env:CARGO_TARGET_DIR = $null
    $env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
    Push-Location $engine
    try {
        Invoke-Step 'Engine' { cargo build --release --locked -p leila }
        Invoke-Step 'Direct3D 12 files from Microsoft' { & (Join-Path $engine 'Scripts\get-d3d12.ps1') }
    } finally { Pop-Location }

    if (Test-Path $pack) { Remove-Item -Recurse -Force $pack }
    New-Item -ItemType Directory -Force $pack | Out-Null
    Copy-Item (Join-Path $engine 'target\release\leila.exe') $pack
    Copy-Item -Recurse (Join-Path $engine 'target\release\D3D12') $pack
    $shaders = Join-Path $engine 'target\shader-replace'
    if (Test-Path $shaders) { Copy-Item -Recurse $shaders $pack }
    Copy-Item (Join-Path $root 'LICENSE') (Join-Path $pack 'LICENSE.txt')
    if (Test-Path $extras) { Copy-Item -Recurse -Force (Join-Path $extras '*') $pack }
    $id = 'local-' + (Get-FileHash (Join-Path $pack 'leila.exe') -Algorithm SHA256).Hash.Substring(0, 8).ToLower()
    Set-Content (Join-Path $pack 'engine.txt') 'leila', $id, 'local' -Encoding ascii

    $env:RUSTFLAGS = $null
    $env:LEILA_CHANNEL = 'release'
    Push-Location $launcher
    try {
        Invoke-Step 'Launcher packages' { npm ci }
        Invoke-Step 'Launcher' { npm run release }
    } finally { Pop-Location }
} finally {
    $env:RUSTFLAGS = $oldFlags
    $env:LEILA_CHANNEL = $oldChannel
    $env:CARGO_TARGET_DIR = $oldTarget
}

$exe = Join-Path $launcher 'src-tauri\target\release\leila.exe'
Write-Host ''
Write-Host "Done: $exe"
Write-Host "SHA-256: $((Get-FileHash $exe -Algorithm SHA256).Hash.ToLower())"
