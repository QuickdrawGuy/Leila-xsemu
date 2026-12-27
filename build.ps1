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

function Get-Xess {
    $list = Get-Content (Join-Path $launcher 'src-tauri\xess.json') -Raw | ConvertFrom-Json
    $there = Join-Path $launcher 'src-tauri\resources\xess'
    $missing = @(foreach ($file in $list) {
        $path = Join-Path $there $file.name
        if (-not (Test-Path $path) -or (Get-FileHash $path -Algorithm SHA256).Hash -ne $file.sha256) { $file }
    })
    if (-not $missing) {
        Write-Host "Intel's XeSS files are already in $there"
        return
    }
    $url = 'https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip'
    $sha256 = '88b8a373f30e33f3558a77a93e634f11b8132fc3047ea1a8edeead32b8471990'
    Write-Host "Intel's XeSS SDK 3.0.2, from github.com/intel/xess (about 75 MB):"
    $work = Join-Path $launcher 'src-tauri\target\xess-sdk'
    New-Item -ItemType Directory -Force $work | Out-Null
    try {
        $sdk = Join-Path $work 'sdk.zip'
        if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
            & curl.exe --location --fail --silent --show-error --output $sdk $url
            if ($LASTEXITCODE -ne 0) { throw "could not get $url" }
        } else {
            $ProgressPreference = 'SilentlyContinue'
            Invoke-WebRequest -Uri $url -OutFile $sdk -UseBasicParsing
        }
        if ((Get-FileHash $sdk -Algorithm SHA256).Hash -ne $sha256) { throw "the download is not Intel's own file; not kept" }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = [IO.Compression.ZipFile]::OpenRead($sdk)
        try {
            foreach ($file in $missing) {
                $entry = $zip.Entries | Where-Object { $_.FullName.Replace('\', '/') -eq "bin/$($file.name)" }
                if (-not $entry) { throw "the SDK has no bin/$($file.name)" }
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $work $file.name), $true)
            }
        } finally { $zip.Dispose() }
        & node (Join-Path $launcher 'scripts\xess.mjs') $work
    } finally {
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
    }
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
        Invoke-Step 'XeSS files from Intel' { Get-Xess }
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
