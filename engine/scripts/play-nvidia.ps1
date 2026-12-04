param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('diag', 'release')][string]$Build = 'release',
    [switch]$SeriesS,
    [ValidateSet('1440', '1080to1440', '4k')][string]$Res = '1440',
    [ValidateSet('off', 'dlaa', 'quality', 'balanced', 'performance', 'ultraperformance')][string]$Dlss = 'quality',
    [switch]$FrameGen,
    [ValidateRange(2, 6)][int]$FrameGenX = 2,
    [switch]$FrameGenReady,
    [switch]$NoFrameGenReady,
    [ValidateSet('auto', 'dlss', 'fsr', 'fsr4')][string]$FgType = 'auto',
    [ValidateRange(1, 1000)][int]$Fps = 1000,
    [switch]$FixedStep,
    [switch]$ForceMfg,
    [switch]$Preload,
    [string]$Splash = '',
    [switch]$NoPreloadWindow,
    [switch]$WarmUsed,
    [switch]$NoMenu,
    [object[]]$More = @()
)
$repo = Split-Path $PSScriptRoot -Parent
. (Join-Path $PSScriptRoot 'preload-window.ps1')
$preloadWindow = $null
$preload = $Preload -or $env:LEILA_PRELOAD -eq '1'
$clearShaders = $env:LEILA_CLEAR_SHADERS -eq '1'
$homeDir = if ($env:LEILA_HOME) { $env:LEILA_HOME } else { Join-Path $env:LOCALAPPDATA 'leila' }
$homeDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($homeDir)
$menuDir = if ($env:LEILA_HOME) { $homeDir } else { $repo }
$menuFile = Join-Path $menuDir 'leila-settings.txt'
$menu = [ordered]@{}
if (-not $NoMenu -and (Test-Path -LiteralPath $menuFile)) {
    foreach ($line in Get-Content -LiteralPath $menuFile) {
        if ($line -match '^\s*(LEILA_[A-Z0-9_]+)\s*=(.*)$') { $menu[$Matches[1]] = $Matches[2].Trim() }
    }
}
$fpsWanted = $Fps
if ($menu.Contains('LEILA_MENU_CONSOLE')) { $SeriesS = $menu['LEILA_MENU_CONSOLE'] -eq 'series-s' }
if ($menu['LEILA_MENU_RES'] -in '1440', '1080to1440', '4k') { $Res = $menu['LEILA_MENU_RES'] }
$hasSavedDlss = $menu['LEILA_MENU_DLSS'] -in 'off', 'dlaa', 'quality', 'balanced', 'performance', 'ultraperformance'
if ($hasSavedDlss) { $Dlss = $menu['LEILA_MENU_DLSS'] }
$timesWanted = $FrameGenX
if ($menu.Contains('LEILA_MENU_FRAMEGEN')) {
    $FrameGen = $menu['LEILA_MENU_FRAMEGEN'] -match '^[1-6]$'
    if ($menu['LEILA_MENU_FRAMEGEN'] -match '^[2-6]$') { $timesWanted = [int]$menu['LEILA_MENU_FRAMEGEN'] }
}
if ($menu['LEILA_MENU_FG_TYPE'] -in 'auto', 'dlss', 'fsr', 'fsr4') { $FgType = $menu['LEILA_MENU_FG_TYPE'] }
if ($menu.Contains('LEILA_FORCE_MFG_RTX40')) { $ForceMfg = $menu['LEILA_FORCE_MFG_RTX40'] -eq '1' }
if ($ForceMfg -and $timesWanted -eq 2) { $timesWanted = 3 }
if ($menu['LEILA_MENU_FPS'] -match '^\d+$' -and [int]$menu['LEILA_MENU_FPS'] -ge 1 -and [int]$menu['LEILA_MENU_FPS'] -le 1000) { $fpsWanted = [int]$menu['LEILA_MENU_FPS'] }
$physicalRam = (Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction SilentlyContinue).TotalPhysicalMemory
$pipelineWorkers = '8'
if ($physicalRam) { $pipelineWorkers = if ($physicalRam -le 16GB) { '4' } else { '12' } }
$settings = @{
    LEILA_THIN = '1'; LEILA_JOIN_PARTS = '8'; LEILA_RELAY_COPY = '1'; LEILA_WIDE_BACK = '1'
    LEILA_CARD_REHASH_RUNS = '1'; LEILA_JOIN_COPIES = '1'; LEILA_CARD_STEPS = '2'
    LEILA_CARD_BUFFERS_MIN_KB = '64'; LEILA_INDIRECT_WINDOW = '1'; LEILA_INDIRECT_BATCH = '2'
    LEILA_UPLOAD_AHEAD = '1'; LEILA_SHOW_AFTER = '1'; LEILA_MAP_THREADS = '1'
    LEILA_WC_NO_BACK = '1'; LEILA_WC_NO_BACK_MIN_KB = '1024'
    LEILA_SOFT_VIEWS = 'copies'
    LEILA_TEXTURE_POOL = '1'; LEILA_RIPE_BLOCKS = '0'; LEILA_TEXTURE_NO_WAIT = '1'; LEILA_TEXTURE_CATCHUP = '1'
    LEILA_TEXTURE_STAGE_MS = '24'; LEILA_LEVELS_ON_DEMAND = '0'
    LEILA_PRELUDE_UPLOADS = '1'; LEILA_SHOW_NEW_LATER = '1'; LEILA_POOL_SMALL = '0'; LEILA_TABLED_REREAD = '1'
    LEILA_QUEUE_HOST_TEXTURES = '0'
    LEILA_HEAP_SYNC_FIRST = '1'; LEILA_SYNC_IN_PLACE = '1'; LEILA_SPANS_QUICK = '1'; LEILA_SYNC_FINE = '1'
    LEILA_HEAP_SYNC_AT_SUBMIT = '1'
    LEILA_TEXSPK_PASS_MS = '8'; LEILA_PASSES_HOT = '1'; LEILA_HELPER_PRIORITY = '1'
    LEILA_AMBIENT = '0.8'
    LEILA_EARLY_DEPTH = '1'
    LEILA_LEAVE_OUT = '02384a60fda6f2d0,731a39171b568298'
    LEILA_PIPELINE_BOOK = '1'
    LEILA_PIPELINE_WORKERS = $pipelineWorkers
    LEILA_SLOT_EVICT = '1'
    LEILA_ALLOCATOR_TRIM = '1'
    LEILA_BUDGET_PACK = '1'
}
$ramGb = try { (Get-CimInstance Win32_ComputerSystem -ErrorAction Stop).TotalPhysicalMemory / 1GB } catch { 0 }
if ($ramGb -gt 0 -and $ramGb -le 16.5) {
    $settings.LEILA_WINDOW_KB = '1024'; $settings.LEILA_WINDOW_TAILS = '1'
}
if (-not $SeriesS) {
    if ($Res -eq '1440') { $settings.LEILA_NATIVE_1440P = '1' }
    elseif ($Res -eq '1080to1440') { $settings.LEILA_RENDER_1080P = '1' }
}
$leilaHome = if ($env:LEILA_HOME) { $env:LEILA_HOME } else { Join-Path $env:LOCALAPPDATA 'leila' }
if ($Dlss -ne 'off' -and $FgType -ne 'fsr4') {
    $sl = if ($env:LEILA_STREAMLINE_DIR) { $env:LEILA_STREAMLINE_DIR } else {
        @((Join-Path $repo 'nvidia-sdk\Streamline\bin\x64'), (Join-Path $leilaHome 'nvidia-sdk\Streamline\bin\x64')) |
            Where-Object { Test-Path (Join-Path $_ 'sl.interposer.dll') } | Select-Object -First 1
    }
    if (-not $sl) { $sl = Join-Path $repo 'nvidia-sdk\Streamline\bin\x64' }
    if (Test-Path (Join-Path $sl 'sl.interposer.dll')) {
        $sl = (Resolve-Path -LiteralPath $sl).ProviderPath
        $settings.LEILA_DLSS = '1'; $settings.LEILA_DLSS_MODE = $Dlss; $settings.LEILA_STREAMLINE_DIR = $sl
        if ($FrameGen) { $settings.LEILA_FRAMEGEN = '1'; $settings.LEILA_FRAMEGEN_X = [string]$timesWanted }
        elseif ($FrameGenReady -and -not $NoFrameGenReady) { $settings.LEILA_FRAMEGEN = '1'; $settings.LEILA_FRAMEGEN_X = '0' }
        if ($settings.LEILA_FRAMEGEN -eq '1') {
            $settings.LEILA_TEXTURE_ROOM_PERCENT = if ($FrameGen -and $timesWanted -gt 2) { '74' } elseif ($FrameGen) { '80' } else { '86' }
            $settings.LEILA_FRAMEGEN_ROOM_RESERVE = '1'
        }
    } else {
        Write-Host "No NVIDIA files in ${sl}: running without DLSS and frame generation. Get-NVIDIA-DLSS.cmd in the"
        Write-Host "repository folder fetches them from NVIDIA once (about 70 MB); LEILA_STREAMLINE_DIR names another folder."
    }
}
$fx = if ($env:LEILA_FIDELITYFX_DIR) { $env:LEILA_FIDELITYFX_DIR } else {
    @((Join-Path $repo 'amd-sdk\FidelityFX\bin'), (Join-Path $leilaHome 'amd-fidelityfx')) |
        Where-Object { Test-Path (Join-Path $_ 'amd_fidelityfx_framegeneration_dx12.dll') } | Select-Object -First 1
}
if (-not $fx) { $fx = Join-Path $repo 'amd-sdk\FidelityFX\bin' }
if (Test-Path -LiteralPath $fx) { $fx = (Resolve-Path -LiteralPath $fx).ProviderPath }
if ($FgType -eq 'fsr4') {
    $settings.LEILA_PC_FSR = '1'; $settings.LEILA_FIDELITYFX_DIR = $fx
    $settings.LEILA_DLSS_MODE = if ($Dlss -eq 'off') { 'quality' } else { $Dlss }
    if (-not (Test-Path (Join-Path $fx 'amd_fidelityfx_upscaler_dx12.dll'))) {
        Write-Host "No AMD FSR files in ${fx}: Get-AMD-FSR.cmd in the repository's folder fetches them from AMD (about"
        Write-Host '30 MB, once). Without them the title upscales on its own.'
    }
}
if ($FgType -ne 'dlss' -and ($FrameGen -or ($FrameGenReady -and -not $NoFrameGenReady))) {
    $settings.LEILA_FSR_FRAMEGEN = if ($FgType -eq 'fsr4') { '4' } else { '1' }; $settings.LEILA_FIDELITYFX_DIR = $fx
    if (-not (Test-Path (Join-Path $fx 'amd_fidelityfx_framegeneration_dx12.dll'))) {
        Write-Host "No AMD FSR 3 files in ${fx}: Get-AMD-FSR.cmd in the repository's folder fetches them from AMD (about"
        Write-Host '30 MB, once). Needed only on cards without DLSS frame generation, or with FSR 3 chosen in F1.'
    }
    if ($FgType -in 'fsr', 'fsr4') { $settings.Remove('LEILA_FRAMEGEN') }
    if (-not $settings.LEILA_FRAMEGEN_X) { $settings.LEILA_FRAMEGEN_X = if ($FrameGen) { [string]$timesWanted } else { '0' } }
    if (-not $settings.LEILA_TEXTURE_ROOM_PERCENT) {
        $settings.LEILA_TEXTURE_ROOM_PERCENT = if ($FrameGen) { '80' } else { '86' }
        $settings.LEILA_FRAMEGEN_ROOM_RESERVE = '1'
    }
}
if ($FixedStep) { $settings.LEILA_FRAME_INTERVAL_US = [string][int][math]::Round(1000000 / $fpsWanted) }
elseif ($fpsWanted -ge 1000) {
    $settings.LEILA_FRAME_INTERVAL_MS = '0'; $settings.LEILA_TITLE_FPS = '59'
}
else { $settings.LEILA_FRAME_INTERVAL_MS = ([math]::Round(1000 / $fpsWanted, 3)).ToString([Globalization.CultureInfo]::InvariantCulture) }
$asked = @{}
foreach ($k in $menu.Keys) {
    if ($k -like 'LEILA_MENU_*') { continue }
    $asked[$k] = $true
    if ($k -eq 'LEILA_TEXTURE_ROOM_PERCENT') { $settings.Remove('LEILA_FRAMEGEN_ROOM_RESERVE') }
    if ($menu[$k]) { $settings[$k] = $menu[$k] } else { $settings.Remove($k) }
}
if ($menu['LEILA_MENU_RT'] -in 'off', 'software', 'hardware') {
    $settings.Remove('LEILA_BVH_BUILDER'); $settings.Remove('LEILA_HW_RT')
    if ($menu['LEILA_MENU_RT'] -eq 'software') { $settings.LEILA_BVH_BUILDER = '1' }
    elseif ($menu['LEILA_MENU_RT'] -eq 'hardware') { $settings.LEILA_HW_RT = '1' }
}
$moreSettings = [ordered]@{}
foreach ($item in $More) {
    if ($item -is [System.Collections.IDictionary]) {
        foreach ($k in $item.Keys) { $moreSettings["$k"] = "$($item[$k])" }
        continue
    }
    foreach ($pair in ("$item" -split ',(?=\s*LEILA_[A-Z0-9_]+\s*=)')) {
        if ($pair -match '^\s*(LEILA_[A-Z0-9_]+)\s*=(.*)$') {
            $moreSettings[$Matches[1]] = $Matches[2].Trim()
        } elseif ("$pair") {
            Write-Host "Ignoring -More `"$pair`": not NAME=VALUE."
        }
    }
}
foreach ($k in $moreSettings.Keys) {
    $asked[$k] = $true
    if ($k -eq 'LEILA_TEXTURE_ROOM_PERCENT') { $settings.Remove('LEILA_FRAMEGEN_ROOM_RESERVE') }
    if ($moreSettings[$k]) { $settings[$k] = $moreSettings[$k] } else { $settings.Remove($k) }
}
if ($settings.LEILA_MOUSE_CAPTURE -eq '1' -and -not $settings.Contains('LEILA_MOUSE_WARP')) { $settings.LEILA_MOUSE_WARP = '1' }
if ($settings.LEILA_MNK -eq '1' -and -not $settings.LEILA_MNK_BINDINGS) {
    $mnkHome = if ($env:LEILA_HOME) { $env:LEILA_HOME } else { Join-Path $env:LOCALAPPDATA 'leila' }
    $bindings = Join-Path $mnkHome 'bindings.ini'
    if (-not (Test-Path -LiteralPath $bindings)) {
        New-Item -ItemType Directory -Force -Path $mnkHome | Out-Null
        try { [System.IO.File]::Copy((Join-Path $repo 'bindings.ini'), $bindings, $false) } catch { }
    }
    if (Test-Path -LiteralPath $bindings) {
        $settings.LEILA_MNK_BINDINGS = $bindings
        Write-Host "mouse/keyboard on: keys and sensitivity in $bindings"
    }
}
$console = if ($SeriesS) { 'series-s' } else { 'series-x' }
$settings.LEILA_MENU_CONSOLE = $console
$settings.LEILA_MENU_RES = $Res
$settings.LEILA_MENU_DLSS = if ($hasSavedDlss -or $settings.LEILA_DLSS -eq '1') { $Dlss } else { 'off' }
if ($ForceMfg -and $settings.LEILA_DLSS -eq '1') {
    $mfgDir = Join-Path $env:LOCALAPPDATA 'leila\mfg-unlocker'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'get-mfg-unlocker.ps1') -To $mfgDir
    $mfgDll = Join-Path $mfgDir 'MFGUnlocker.dll'
    if (Test-Path -LiteralPath $mfgDll) {
        $settings.LEILA_MFG_UNLOCKER = '1'; $settings.LEILA_MFG_UNLOCKER_DLL = $mfgDll; $settings.LEILA_FORCE_MFG_RTX40 = '1'
    } else {
        Write-Warning 'MFG Unlocker did not arrive: frame generation stays at what the card gives (2x on RTX 40).'
    }
}
$settings.LEILA_MENU_FRAMEGEN = if ($settings.LEILA_FRAMEGEN -eq '1' -or $settings.LEILA_FSR_FRAMEGEN -in '1', '4') { [string]$settings.LEILA_FRAMEGEN_X } else { '0' }
$settings.LEILA_MENU_FG_TYPE = $FgType
$settings.LEILA_MENU_RT = if ($settings.LEILA_HW_RT -eq '1') { 'hardware' } elseif ($settings.LEILA_BVH_BUILDER -eq '1') { 'software' } else { 'off' }
$settings.LEILA_MENU_FPS = [string]$fpsWanted
$settings.LEILA_MENU_FILE = $menuFile
$settings.LEILA_MENU_PLAY = $MyInvocation.MyCommand.Path
$settings.LEILA_MENU_CWD = $PWD.ProviderPath
$settings.LEILA_MENU_ARGS = "-Exe `$env:LEILA_MENU_EXE -Build $Build$(if ($FrameGenReady -and -not $NoFrameGenReady) { ' -FrameGenReady' })$(if ($FixedStep) { ' -FixedStep' })" +
    $(if ($Splash) { " -Splash '$($Splash -replace "'", "''")'" }) + $(if ($NoPreloadWindow) { ' -NoPreloadWindow' })

$leila = Join-Path $repo "target\$Build\leila.exe"
if (-not (Test-Path $leila)) {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Write-Host "No $leila, and no cargo to build it with: install Rust (README), then start this again."; exit 1 }
    Write-Host 'Building the layer (a few minutes the first time) ...'
    Push-Location $repo
    try {
        if ($Build -eq 'diag') { cargo build --locked --profile diag -p leila --features diagnostics }
        else { cargo build --release --locked -p leila }
    } finally { Pop-Location }
    if (-not (Test-Path $leila)) { Write-Host "The build did not make $leila."; exit 1 }
}
if (-not (Test-Path -LiteralPath $Exe)) { Write-Host "No $Exe."; exit 1 }
$Exe = (Resolve-Path -LiteralPath $Exe).ProviderPath
if (Test-Path -LiteralPath $Exe -PathType Container) {
    $inside = Join-Path $Exe 'game_scarlett_master.exe'
    if (-not (Test-Path -LiteralPath $inside -PathType Leaf)) { Write-Host "No game_scarlett_master.exe in $Exe."; exit 1 }
    $Exe = $inside
}
if (-not (Test-Path -LiteralPath (Join-Path (Split-Path -Parent $leila) 'D3D12\D3D12Core.dll'))) {
    $model = "$(& $leila shader-model 2>$null | Select-Object -Last 1)".Trim()
    if ($model -notmatch '^\d+\.\d+$' -or [version]$model -lt [version]'6.6') {
        Write-Host "Direct3D 12 here runs shader model $(if ($model -match '^\d+\.\d+$') { $model } else { 'none (no device)' }); the game's translated shaders need 6.6."
        & $leila get-d3d12
        if ($LASTEXITCODE -ne 0 -and $model -match '^\d+\.\d+$') {
            Write-Host "Microsoft's Direct3D 12 runtime did not arrive: every shader would be refused. ``$leila get-d3d12`` tries again."
            exit 1
        }
    }
}
$defaults = & $leila play-defaults 2>$null
if ($LASTEXITCODE -ne 0 -or -not $defaults) { throw "$leila play-defaults gave no settings: rebuild leila.exe" }
foreach ($line in $defaults) {
    if ("$line" -match '^(LEILA_[A-Z0-9_]+)=(.*)$' -and -not $asked.ContainsKey($Matches[1])) { $settings[$Matches[1]] = $Matches[2] }
}
$settings.LEILA_MENU_EXE = $Exe
if ($env:NVIDIA_ADA_MFG -eq '1') {
    $hostDir = Join-Path $repo "target\$Build\ada-mfg"
    foreach ($file in 'dxgi.dll', 'renodx-mfgunlock.addon64') {
        if (-not (Test-Path -LiteralPath (Join-Path $hostDir $file) -PathType Leaf)) {
            throw "The optional Ada MFG host is missing $file in $hostDir"
        }
    }
    $hostExe = Join-Path $hostDir 'leila.exe'
    if (-not (Test-Path -LiteralPath $hostExe) -or (Get-FileHash $leila).Hash -ne (Get-FileHash $hostExe).Hash) {
        Copy-Item -LiteralPath $leila -Destination $hostExe -Force -ErrorAction Stop
    }
    $leila = $hostExe
}
$paths = 'LEILA_MENU_PAD', 'LEILA_HOME', 'LEILA_ADAPTER', 'LEILA_CONFIG', 'LEILA_GAME_DIR', 'LEILA_CACHE_DIR', 'LEILA_DATA_DIR', 'LEILA_STREAMLINE_DIR', 'LEILA_FIDELITYFX_DIR', 'LEILA_LOG'
Get-ChildItem Env:LEILA_* -ErrorAction SilentlyContinue | Where-Object { $_.Name -notin $paths } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
foreach ($k in 'LEILA_BVH_MISS', 'LEILA_NAN_SCRUB', 'LEILA_SAMPLED_MARKS') { if (-not $settings.ContainsKey($k)) { $settings[$k] = '1' } }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }

$logs = Join-Path $homeDir 'logs'; New-Item -ItemType Directory -Force $logs | Out-Null
$log = Join-Path $logs ('leila-nvidia-{0:yyyyMMdd-HHmmss}.log' -f (Get-Date))
$writer = [IO.StreamWriter]::new($log, $false, [Text.UTF8Encoding]::new($false)); $writer.AutoFlush = $true
$writer.WriteLine("# console=$console build=$Build preload=$preload warm-used=$WarmUsed switches: " + (($settings.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ' '))
Write-Host "Log: $log"
Push-Location $repo
try {
    if ($clearShaders) {
        & $leila clear-shaders 2>&1 | ForEach-Object { $line = "$_"; $writer.WriteLine("# clear-shaders: $line"); $line }
    }
    if ($WarmUsed) {
        $warmArgs = @('warm', '--used')
        if ($settings.LEILA_PRELOAD_JOBS -match '^[1-9][0-9]*$') {
            $warmArgs += @('--jobs', $settings.LEILA_PRELOAD_JOBS)
        }
        & $leila @warmArgs 2>&1 | ForEach-Object { $line = "$_"; $writer.WriteLine($line); $line }
        exit $LASTEXITCODE
    }
    if ($preload) {
        Write-Host 'Preloading shaders before the game starts. This takes a while (see the lines below).'
        $began = Get-Date
        if (-not $NoPreloadWindow) {
            $preloadWindow = Start-PreloadWindow -Splash (Get-SplashImage $Exe $Splash $homeDir) -Icon (Get-SplashIcon $Exe) `
                -StateFile (Join-Path $homeDir 'preload-last.txt')
        }
        & $leila preload ([IO.Path]::GetDirectoryName($Exe)) 2>&1 | ForEach-Object {
            $line = "$_"; $writer.WriteLine("# preload: $line"); Update-PreloadWindow $preloadWindow $line; $line
        }
        $code = $LASTEXITCODE
        $minutes = ((Get-Date) - $began).TotalMinutes
        $how = if ($preloadWindow -and $preloadWindow.Skipped) { 'skipped (what it did is kept)' } elseif ($code -eq 0) { 'done' } else { "ended with code $code" }
        $said = 'Preload {0} after {1:N1} min. Starting the game.' -f $how, $minutes
        $writer.WriteLine("# $said"); Write-Host $said
        Complete-PreloadWindow $preloadWindow ('Preload {0} after {1:N1} min.' -f $how, $minutes) ($code -eq 0)
    }
    $env:VFG_BIN = $leila; $env:VFG_EXE = $Exe
    $psi = [Diagnostics.ProcessStartInfo]::new('cmd.exe', ('/d /s /c ""%VFG_BIN%" run "%VFG_EXE%" --console {0} --execute 2>&1"' -f $console))
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true
    $psi.StandardOutputEncoding = [Text.UTF8Encoding]::new($false); $psi.WorkingDirectory = $repo
    $p = [Diagnostics.Process]::Start($psi)
    while ($null -ne ($line = $p.StandardOutput.ReadLine())) { $writer.WriteLine($line); $line }
    $p.WaitForExit()
    $global:LASTEXITCODE = $p.ExitCode
}
finally { Pop-Location; $writer.Dispose(); Close-PreloadWindow $preloadWindow }
exit $LASTEXITCODE
