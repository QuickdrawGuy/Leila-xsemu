param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Notes,
    [switch]$SkipEngine
)
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..')
$launcher = Join-Path $root 'launcher'
$tauri = Join-Path $launcher 'src-tauri'
$utf8 = New-Object System.Text.UTF8Encoding($false)

if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw 'Use a version like 0.2.0' }
if (git -C $root status --porcelain) { throw 'Commit or stash your changes first.' }

function Set-Version([string]$Path, [string]$Pattern, [string]$Replacement) {
    $text = [IO.File]::ReadAllText($Path)
    $new = [regex]::Replace($text, $Pattern, $Replacement, 1)
    [IO.File]::WriteAllText($Path, $new, $utf8)
}
Set-Version (Join-Path $tauri 'Cargo.toml') '(?m)^version = "[^"]+"' "version = `"$Version`""
Set-Version (Join-Path $tauri 'tauri.conf.json') '"version": "[^"]+"' "`"version`": `"$Version`""
Set-Version (Join-Path $launcher 'package.json') '"version": "[^"]+"' "`"version`": `"$Version`""

if (-not $SkipEngine) { & (Join-Path $root 'engine\build.ps1') }
$engine = Join-Path $tauri 'resources\engine'
foreach ($f in 'leila.exe', 'engine.txt') {
    if (-not (Test-Path (Join-Path $engine $f))) { throw "The engine is not built: $f is missing from $engine" }
}
$lines = @((Get-Content (Join-Path $engine 'engine.txt') -Raw) -split "`n" | Where-Object { $_.Trim() })
if ($lines.Count -lt 3) { throw 'engine.txt needs three lines: commit, engine hash, shader key' }
if ((Get-FileHash (Join-Path $engine 'leila.exe') -Algorithm SHA256).Hash.ToLower() -ne $lines[1].Trim()) {
    throw 'engine.txt does not match the leila.exe beside it'
}

$art = Join-Path $launcher 'src\assets\local'
$aside = Join-Path ([IO.Path]::GetTempPath()) "leila-local-art-$PID"
if (Test-Path $art) { Move-Item $art $aside }
Push-Location $launcher
try {
    npm ci
    if ($LASTEXITCODE -ne 0) { throw 'npm ci failed' }
    npm run release
    if ($LASTEXITCODE -ne 0) { throw 'build failed' }
}
finally {
    Pop-Location
    if (Test-Path $aside) { Move-Item $aside $art }
}

$exe = Join-Path $tauri 'target\release\leila.exe'
$local = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
$fullNotes = "$Notes`n`n**leila.exe SHA-256:** ``$local```n`nCheck it in PowerShell: ``Get-FileHash .\leila.exe -Algorithm SHA256``. If it differs, do not run the file."
git -C $root add -A
git -C $root commit -q -m "Leila $Version"
git -C $root tag "v$Version"
git -C $root push -q origin HEAD "v$Version"
gh release create "v$Version" $exe --repo tshadofr/Leila --title "Leila $Version" --notes $fullNotes
if ($LASTEXITCODE -ne 0) { throw 'gh release create failed' }

$asset = gh api "repos/tshadofr/Leila/releases/tags/v$Version" --jq '.assets[] | select(.name == "leila.exe") | "\(.size) \(.digest)"'
if (-not $asset) { throw 'The release has no leila.exe' }
$size, $digest = $asset -split ' ', 2
if ([int64]$size -ne (Get-Item $exe).Length) { throw "The uploaded leila.exe is $size bytes, not $((Get-Item $exe).Length)" }
if ($digest -ne "sha256:$local") { throw "GitHub's digest $digest is not the built exe's sha256:$local; launchers would refuse this update" }
Write-Host "Released Leila $Version (sha256 $local)"
