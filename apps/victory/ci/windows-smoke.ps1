param([Parameter(Mandatory=$true)][string]$Runner)
$ErrorActionPreference = 'Stop'
$Runner = (Resolve-Path $Runner).Path
$version = (Get-Item $Runner).VersionInfo
if ($version.ProductName -ne 'Leila' -or $version.CompanyName -ne 'tshado') {
    throw 'Original launcher product/publisher metadata was not retained'
}
Write-Host 'PASS: original Leila product and publisher metadata preserved'
$fixture = Join-Path $env:RUNNER_TEMP ('leila-xsemu-smoke-' + [guid]::NewGuid().ToString('N'))
$oldRoaming = $env:APPDATA
$oldLocal = $env:LOCALAPPDATA
$process = $null
function Open-Launcher([string[]]$Arguments) {
    $start = @{FilePath=$Runner; PassThru=$true}
    if ($Arguments.Count) { $start.ArgumentList = $Arguments }
    $script:process = Start-Process @start
    $until = [DateTime]::UtcNow.AddSeconds(60)
    do {
        $script:process.Refresh()
        if ($script:process.HasExited) { throw "Launcher exited early: $($script:process.ExitCode)" }
        if ($script:process.MainWindowHandle -ne 0 -and $script:process.MainWindowTitle -eq 'Leila') {
            Write-Host 'PASS: original Leila release window opened'
            return
        }
        Start-Sleep -Milliseconds 250
    } while ([DateTime]::UtcNow -lt $until)
    throw "Original launcher window did not open (title: $($script:process.MainWindowTitle))"
}
function Close-Launcher {
    if ($script:process -and -not $script:process.HasExited) {
        & taskkill.exe /PID $script:process.Id /T /F | Out-Null
        $script:process.WaitForExit()
    }
    $script:process = $null
}
try {
    $env:APPDATA = Join-Path $fixture 'Roaming'
    $env:LOCALAPPDATA = Join-Path $fixture 'Local'
    New-Item -ItemType Directory -Force $env:APPDATA,$env:LOCALAPPDATA | Out-Null
    $configPath = Join-Path $env:APPDATA 'Leila\config.json'
    Open-Launcher @()
    $until = [DateTime]::UtcNow.AddSeconds(30)
    while (-not (Test-Path $configPath)) {
        if ([DateTime]::UtcNow -gt $until) { throw 'Native first-start settings were not created' }
        Start-Sleep -Milliseconds 200
    }
    Close-Launcher
    $cfg = Get-Content $configPath -Raw | ConvertFrom-Json
    if ($cfg.settingsVersion -ne 25 -or -not $cfg.askWish -or -not $cfg.options.preset) {
        throw 'Original first-start hardware presets were bypassed'
    }
    Write-Host 'PASS: original first-start hardware presets and setup question initialized'
    $cfg.options.fpsCap = 51
    $cfg.options.frameGen = 'off'
    $cfg.showPicker = $false
    $cfg.askWish = $false
    $install = Join-Path $fixture 'Custom Leila install'
    $cfg.installDir = $install
    $cfg | ConvertTo-Json -Depth 40 | Set-Content $configPath -Encoding utf8
    $game = Join-Path $fixture 'Game folder with spaces é'
    New-Item -ItemType Directory -Force $game | Out-Null
    $exe = Join-Path $game 'game_scarlett_master.exe'
    [IO.File]::WriteAllBytes($exe, [byte[]](1,2,3,4))
    $token = [guid]::NewGuid().ToString('N')
    [IO.File]::WriteAllText((Join-Path $game '.xsemu-folder-fixture'), $token)
    Open-Launcher @('run', ('"' + $exe + '"'), '--execute', '--console', 'series-s')
    $saved = Get-Content $configPath -Raw | ConvertFrom-Json
    # Compare a unique file in the selected directory, accepting Windows'
    # equivalent long and 8.3 path spellings without weakening the assertion.
    if ([IO.File]::ReadAllText((Join-Path $saved.gameDir '.xsemu-folder-fixture')) -cne $token) {
        throw "XSEmu's selected folder was not retained"
    }
    if ($saved.options.fpsCap -ne 51 -or $saved.options.frameGen -ne 'off' -or
        $saved.installDir -ne $install -or $saved.showPicker -or $saved.askWish) {
        throw 'Existing user options or custom install directory were changed'
    }
    Write-Host 'PASS: XSEmu selected folder, Unicode/spaces, user settings and custom install preserved'
    Close-Launcher
    $pack = Join-Path (Split-Path (Split-Path (Split-Path $PSScriptRoot))) 'Launcher\src-tauri\resources\engine'
    foreach ($file in 'leila.exe','engine.txt','SDL3.dll','D3D12\D3D12Core.dll',
        'amd\amd_fidelityfx_loader_dx12.dll','amd\amd_fidelityfx_upscaler_dx12.dll',
        'amd\amd_fidelityfx_framegeneration_dx12.dll') {
        if (-not (Test-Path (Join-Path $pack $file))) { throw "Bundled engine file missing: $file" }
    }
    $shaderFiles = @(Get-ChildItem (Join-Path $pack 'shader-replace') -File -Recurse)
    if ($shaderFiles.Count -ne 497 -or @($shaderFiles | Where-Object Extension -eq '.dxil').Count -ne 425) {
        throw 'The original v2.4.1 replacement shader bundle is missing or incomplete'
    }
    Write-Host 'PASS: complete original v2.4.1 replacement shader bundle is packaged'
    $native = Join-Path (Split-Path $pack) '..'
    $xessFiles = Get-Content (Join-Path $native 'xess.json') -Raw | ConvertFrom-Json
    foreach ($file in $xessFiles) {
        $path = Join-Path $native ('resources\xess\' + $file.name)
        if (-not (Test-Path $path) -or (Get-Item $path).Length -ne $file.size -or
            (Get-FileHash $path -Algorithm SHA256).Hash -ne $file.sha256) {
            throw "Original XeSS runtime missing or changed: $($file.name)"
        }
    }
    Write-Host 'PASS: all three Intel XeSS DLLs match the original runtime manifest'
    & (Join-Path $pack 'leila.exe') --help
    if ($LASTEXITCODE -ne 0) { throw 'Native engine CLI failed' }
    Write-Host 'PASS: source-built engine CLI and SDL/FSR/Agility runtime package'
    $listed = & (Join-Path $pack 'leila.exe') input list-devices
    if ($LASTEXITCODE -ne 0) { throw 'Native controller enumeration failed' }
    $inputs = $listed | ConvertFrom-Json
    if ($inputs.version -ne 1 -or $null -eq $inputs.devices) {
        throw 'Native controller enumeration returned an invalid device list'
    }
    Write-Host 'PASS: original controller enumeration returns a valid device list'
} finally {
    Close-Launcher
    $env:APPDATA = $oldRoaming
    $env:LOCALAPPDATA = $oldLocal
    Remove-Item -Recurse -Force $fixture -ErrorAction SilentlyContinue
}
