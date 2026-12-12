# vodka-opti: play with this fork's build.
#
# Same set-up Americas Launcher gives Vodka (your saves and settings in
# %LOCALAPPDATA%\larp\data, the shader cache in %LOCALAPPDATA%\larp\cache,
# 1920x1080, Series S), plus what this fork measured as better on this
# laptop (opti\RESULTADOS.md). Run it through play.cmd beside this folder.
param(
    [string]$Exe = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target\release\vodka.exe'),
    [string]$Extra = ''          # more variables: 'LARP_X=1;LARP_Y=2'
)
$ErrorActionPreference = 'Stop'
$game = 'E:\Games\Grand Theft Auto VI\_game\game_scarlett_master.exe'
$rel = Split-Path -Parent $Exe
if (Get-Process -Name vodka -ErrorAction SilentlyContinue) {
    'Ya hay un vodka.exe abierto.'
    exit 1
}
$vars = [ordered]@{
    LARP_SHADER_REPLACE    = (Join-Path (Split-Path -Parent (Split-Path -Parent $rel)) 'target\shader-replace')
    LARP_DATA_DIR          = "$env:LOCALAPPDATA\larp\data"
    LARP_CACHE_DIR         = "$env:LOCALAPPDATA\larp\cache"
    LARP_DLSS_PATH         = "$rel\dlss"
    LARP_FSR_PATH          = "$rel\fsr"
    LARP_XESS_PATH         = "$rel\xess"
    LARP_STREAMLINE_DIR    = "$rel\streamline"
    LARP_MFG_UNLOCKER      = "$rel\mfg\MFGUnlocker.dll"
    LARP_MNK_BINDINGS      = "$env:LOCALAPPDATA\AmericasLauncher\sources\vodka\target\release\bindings.ini"
    LARP_RESOLUTION        = '1920x1080'
    LARP_RT                = 'hardware'
    LARP_SUBRENDER_WORKERS = '8'
    LARP_PERF_OVERLAY      = '0'
    LARP_ULTRAWIDE         = '0'
    # The title holds itself at 30 frames a second; 60 lets it go past 30.
    LARP_FRAME_RATE        = '60'
}
if (-not (Test-Path $vars.LARP_SHADER_REPLACE)) { $vars.LARP_SHADER_REPLACE = "$rel\shader-replace" }
# What measured better on this laptop is added here as it is confirmed
# (opti\RESULTADOS.md).
$best = Join-Path $PSScriptRoot 'best.env'
if (Test-Path $best) {
    foreach ($line in Get-Content $best) {
        if ($line -match '^\s*([A-Z0-9_]+)\s*=\s*(.*?)\s*$') { $vars[$Matches[1]] = $Matches[2] }
    }
}
foreach ($pair in ($Extra -split ';')) {
    if ($pair -match '^\s*([A-Z0-9_]+)\s*=\s*(.*)$') { $vars[$Matches[1]] = $Matches[2].Trim() }
}
foreach ($k in $vars.Keys) { Set-Item -Path "env:$k" -Value $vars[$k] }
$logs = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'logs'
New-Item -ItemType Directory -Force -Path $logs | Out-Null
$log = Join-Path $logs ('play-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '.log')
"Jugando con vodka-opti ($Exe). Log: $log"
$argv = @('run', "`"$game`"", '--execute', '--console', 'series-s', '--', '-skipToIIS')
$p = Start-Process -FilePath $Exe -ArgumentList $argv -WorkingDirectory $rel -RedirectStandardError $log -PassThru
$p.WaitForExit()
exit 0
