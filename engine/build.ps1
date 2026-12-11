param(
    [string]$Work = (Join-Path $PSScriptRoot 'work'),
    [string]$Out = (Join-Path $PSScriptRoot '..\launcher\src-tauri\resources\engine')
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Invoke-Git { git @args; if ($LASTEXITCODE -ne 0) { throw "git $($args -join ' ') failed" } }

function Get-Checked([string]$Url, [string]$To, [string]$Sha) {
    if (-not (Test-Path $To) -or (Get-FileHash $To -Algorithm SHA256).Hash -ne $Sha) {
        Invoke-WebRequest -Uri $Url -OutFile $To -UseBasicParsing
    }
    if ((Get-FileHash $To -Algorithm SHA256).Hash -ne $Sha) { Remove-Item $To; throw "$(Split-Path $To -Leaf) does not match its expected hash" }
}

$upstream = 'https://github.com/larpcity/larp.git'
$base = (Get-Content (Join-Path $PSScriptRoot 'BASE') -Raw).Trim()
$patches = Get-ChildItem (Join-Path $PSScriptRoot 'patches') -Filter '*.patch' | Sort-Object Name
$python = (Get-Command python -ErrorAction SilentlyContinue).Source
if (-not $python) { throw 'Python 3 is needed' }

New-Item -ItemType Directory -Force $Work | Out-Null
$up = Join-Path $Work 'upstream'
$src = Join-Path $Work 'src'
$plain = Join-Path $Work 'plain'

if (-not (Test-Path (Join-Path $up '.git'))) { Invoke-Git clone --quiet --no-checkout --filter=blob:none $upstream $up }
Invoke-Git -C $up -c core.autocrlf=false fetch --quiet origin $base
if (Test-Path $plain) { Remove-Item $plain -Recurse -Force }
New-Item -ItemType Directory $plain | Out-Null
Invoke-Git -C $up -c core.autocrlf=false worktree prune
Invoke-Git -C $up -c core.autocrlf=true worktree add --quiet --force --detach $plain $base
Remove-Item (Join-Path $plain '.git') -Force

if (Test-Path $src) { Remove-Item $src -Recurse -Force }
& $python -I (Join-Path $PSScriptRoot 'rename.py') $plain $src
if ($LASTEXITCODE -ne 0) { throw 'rename failed' }
Remove-Item $plain -Recurse -Force
Invoke-Git -C $up worktree prune

Push-Location $src
try {
    Invoke-Git init --quiet
    Invoke-Git config core.autocrlf false
    Invoke-Git config user.name leila
    Invoke-Git config user.email leila@localhost
    Invoke-Git add -A
    Invoke-Git commit --quiet -m base
    foreach ($p in $patches) {
        git am --quiet --keep-cr $p.FullName
        if ($LASTEXITCODE -ne 0) { git am --abort; throw "patch $($p.Name) did not apply" }
    }
    $env:CARGO_TARGET_DIR = Join-Path $src 'target'
    cargo build --release --locked -p leila
    if ($LASTEXITCODE -ne 0) { throw 'engine build failed' }

    if (Test-Path $Out) { Remove-Item $Out -Recurse -Force }
    New-Item -ItemType Directory -Force $Out | Out-Null
    Copy-Item 'target\release\leila.exe' (Join-Path $Out 'leila.exe')
    Copy-Item 'LICENSE' (Join-Path $Out 'LICENSE.txt')
    Copy-Item 'target\shader-replace' (Join-Path $Out 'shader-replace') -Recurse
    $commit = (git rev-parse HEAD).Trim()
    $key = (git rev-parse HEAD:crates/leila-shader).Trim() + (git rev-parse HEAD:shaders).Trim()
}
finally { Pop-Location }

$sdlZip = Join-Path $Work 'SDL3-3.4.20-win32-x64.zip'
Get-Checked 'https://github.com/libsdl-org/SDL/releases/download/release-3.4.20/SDL3-3.4.20-win32-x64.zip' $sdlZip '368BED8B24E44AD9EA372990814F2343FCFB9E468ABB7F8F4A3BC146C7304752'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($sdlZip)
try { [IO.Compression.ZipFileExtensions]::ExtractToFile($zip.GetEntry('SDL3.dll'), (Join-Path $Out 'SDL3.dll'), $true) }
finally { $zip.Dispose() }
if ((Get-FileHash (Join-Path $Out 'SDL3.dll') -Algorithm SHA256).Hash -ne '66844F10251CC1C10619ED5D8E4E3224F564900EE6D69BA87D63DE782ADDAE40') { throw 'SDL3.dll does not match its expected hash' }

$fsrBase = 'https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX'
$fsr = [ordered]@{
    'amd_fidelityfx_loader_dx12.dll'          = 'E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB'
    'amd_fidelityfx_framegeneration_dx12.dll' = 'E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6'
    'amd_fidelityfx_upscaler_dx12.dll'        = 'AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE'
}
$fsrDir = Join-Path $Out 'amd'
New-Item -ItemType Directory -Force $fsrDir | Out-Null
foreach ($name in $fsr.Keys) { Get-Checked "$fsrBase/signedbin/$name" (Join-Path $fsrDir $name) $fsr[$name] }
Invoke-WebRequest -Uri "$fsrBase/docs/license.md" -OutFile (Join-Path $fsrDir 'LICENSE.md') -UseBasicParsing

$hash = (Get-FileHash (Join-Path $Out 'leila.exe') -Algorithm SHA256).Hash.ToLower()
Set-Content -Path (Join-Path $Out 'engine.txt') -Value "$commit`n$hash`n$key" -NoNewline
Write-Host "Engine ready in $((Resolve-Path $Out).Path)"
