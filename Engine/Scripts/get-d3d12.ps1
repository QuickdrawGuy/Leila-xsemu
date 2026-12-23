param(
    [string]$Version = '1.620.2',
    [string]$To = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$dir = if ($To) { $To } else { Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'target\release\D3D12' }
$package = '1oP/f1cmkGw/Q9KZ9s3UscrSL4MpzNJ7NJLQoUE9mQQQK41UNBm+w7NUXIa/SfalAOv0LZXJmaoJaeXWkwMnNQ=='
$coreSize = 4874024
function Test-Core($path) {
    if (-not (Test-Path $path) -or (Get-Item $path).Length -ne $coreSize) { return $false }
    $sig = Get-AuthenticodeSignature $path
    return ($sig.Status -eq 'Valid' -and $sig.SignerCertificate.Subject -like 'CN=Microsoft Corporation,*')
}
$url = "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/$Version/microsoft.direct3d.d3d12.$Version.nupkg"

$target = Join-Path $dir 'D3D12Core.dll'
if (Test-Core $target) {
    Write-Host "Microsoft's Direct3D 12 runtime $Version is already in $dir"
    exit 0
}
Write-Host "Microsoft's Direct3D 12 runtime $Version (the Agility SDK), from nuget.org (about 35 MB):"
New-Item -ItemType Directory -Force $dir | Out-Null
$part = Join-Path $dir "microsoft.direct3d.d3d12.$Version.nupkg.part"
try {
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe --location --fail --silent --show-error --progress-bar --output $part $url
        if ($LASTEXITCODE -ne 0) { throw "could not get $url" }
    } else {
        Invoke-WebRequest -Uri $url -OutFile $part -UseBasicParsing
    }
    $sha = [Security.Cryptography.SHA512]::Create()
    $stream = [IO.File]::OpenRead($part)
    try { $hash = [Convert]::ToBase64String($sha.ComputeHash($stream)) } finally { $stream.Dispose() }
    if ($hash -ne $package) { throw "the package is not the one nuget.org lists (SHA-512 $hash); not kept" }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($part)
    try {
        $entry = $zip.Entries | Where-Object FullName -eq 'build/native/bin/x64/D3D12Core.dll'
        if (-not $entry) { throw 'the package has no build/native/bin/x64/D3D12Core.dll' }
        $dll = "$target.part"
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dll, $true)
        $lic = $zip.Entries | Where-Object FullName -eq 'LICENSE.txt'
        if ($lic) { [IO.Compression.ZipFileExtensions]::ExtractToFile($lic, (Join-Path $dir 'microsoft-d3d12-license.txt'), $true) }
    } finally { $zip.Dispose() }
    if (-not (Test-Core $dll)) {
        Remove-Item $dll -Force; throw "D3D12Core.dll is not Microsoft's signed $Version; not kept"
    }
    Move-Item $dll $target -Force
} finally {
    Remove-Item $part -Force -ErrorAction SilentlyContinue
}
Write-Host ('  D3D12Core.dll  {0:N1} MB, signed by Microsoft' -f ((Get-Item $target).Length / 1MB))
Write-Host "  in $dir (licence: microsoft-d3d12-license.txt beside it)"
