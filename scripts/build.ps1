param(
    [switch]$SkipEngine
)
$ErrorActionPreference = 'Continue'
$PSDefaultParameterValues['*:ErrorAction'] = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$engine = Join-Path $root 'engine'
$launcher = Join-Path $root 'launcher'
$out = Join-Path $launcher 'src-tauri\resources\engine'
$target = Join-Path $root 'target'

$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
$env:RUSTFLAGS = "--remap-path-prefix=$cargoHome=cargo --remap-path-prefix=$rustupHome=rustup --remap-path-prefix=$engine=leila --remap-path-prefix=$launcher=launcher -C link-arg=/PDBALTPATH:%_PDB%"

if (-not $SkipEngine) {
    Push-Location $engine
    try {
        $env:CARGO_TARGET_DIR = Join-Path $target 'engine'
        cargo build --release --locked -p leila
        if ($LASTEXITCODE -ne 0) { throw 'engine build failed' }
    }
    finally { Pop-Location }

    New-Item -ItemType Directory -Force $out | Out-Null
    $built = Join-Path $target 'engine\release'
    Copy-Item (Join-Path $built 'leila.exe') (Join-Path $out 'leila.exe') -Force
    Copy-Item (Join-Path $engine 'LICENSE') (Join-Path $out 'LICENSE.txt') -Force
    Copy-Item (Join-Path $engine 'THIRD-PARTY-NOTICES.txt') (Join-Path $out 'THIRD-PARTY-NOTICES.txt') -Force
    Copy-Item (Join-Path $engine 'starter-pipelines.bin') (Join-Path $out 'starter-pipelines.bin') -Force

    $fsrBase = 'https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX'
    $fsr = [ordered]@{
        'amd_fidelityfx_loader_dx12.dll'          = 'E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB'
        'amd_fidelityfx_framegeneration_dx12.dll' = 'E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6'
        'amd_fidelityfx_upscaler_dx12.dll'        = 'AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE'
    }
    $fsrDir = Join-Path $out 'amd'
    New-Item -ItemType Directory -Force $fsrDir | Out-Null
    foreach ($name in $fsr.Keys) {
        $to = Join-Path $fsrDir $name
        if (-not (Test-Path $to) -or (Get-FileHash $to -Algorithm SHA256).Hash -ne $fsr[$name]) {
            Invoke-WebRequest -Uri "$fsrBase/signedbin/$name" -OutFile $to -UseBasicParsing
        }
        if ((Get-FileHash $to -Algorithm SHA256).Hash -ne $fsr[$name]) { Remove-Item $to; throw "$name does not match its expected hash" }
    }
    $license = Join-Path $fsrDir 'LICENSE.md'
    if (-not (Test-Path $license)) { Invoke-WebRequest -Uri "$fsrBase/docs/license.md" -OutFile $license -UseBasicParsing }

    $key = Get-ChildItem (Join-Path $built 'build') -Directory -Filter 'leila-gpu-*' |
        ForEach-Object { Join-Path $_.FullName 'output' } |
        Where-Object { Test-Path $_ } |
        Sort-Object { (Get-Item $_).LastWriteTime } -Descending |
        ForEach-Object { Select-String -Path $_ -Pattern 'TRANSLATOR[^=]*=([0-9a-f]+)' } |
        Select-Object -First 1
    if (-not $key) { throw 'the translator key was not found in the engine build output' }
    $translator = $key.Matches[0].Groups[1].Value
    $hash = (Get-FileHash (Join-Path $out 'leila.exe') -Algorithm SHA256).Hash.ToLower()
    $version = (Select-String -Path (Join-Path $engine 'Cargo.toml') -Pattern '^version = "([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    Set-Content -Path (Join-Path $out 'engine.txt') -Value "$version`n$hash`n$translator" -NoNewline
}

foreach ($f in 'leila.exe', 'engine.txt') {
    if (-not (Test-Path (Join-Path $out $f))) { throw "The engine is not built: $f is missing from $out" }
}

$env:CARGO_TARGET_DIR = Join-Path $target 'launcher'
Push-Location $launcher
try {
    npm ci
    if ($LASTEXITCODE -ne 0) { throw 'npm ci failed' }
    npm run release
    if ($LASTEXITCODE -ne 0) { throw 'launcher build failed' }
}
finally { Pop-Location }

$exe = Join-Path $target 'launcher\release\leila.exe'
$sha = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
Write-Host "Built $exe"
Write-Host "SHA-256 $sha"
