# vodka-opti: one unattended run of the game, measured.
#
# Starts vodka.exe with the same environment Americas Launcher gives it (data,
# cache, runtimes, 1920x1080, Series S), plays an input script on pad slot 0,
# waits for the world to be drawn, measures for -WorldSeconds and stops the
# game. Everything goes to results\<date>-<label>\: play.log (the game's own
# log), status.txt (updated every 10 s while it runs) and env.txt.
#
# The saves are put back from bench\data-pristine before every run, so every
# run starts from the same save. A vodka.exe already running (someone
# playing) stops the run before anything is touched.
param(
    [string]$Label = 'run',
    [string]$Exe = 'E:\Games\vodka-opti\src\target\release\vodka.exe',
    [int]$MaxMinutes = 25,
    [int]$WorldSeconds = 300,
    [string]$InputScript = '',
    [switch]$Live,
    [switch]$AutoStart,          # with -Live: press A every 8 s until the world is drawn (the title's start screen loads the last save)
    [int]$CaptureEvery = 0,
    [string]$Extra = '',         # more variables: 'LARP_X=1;LARP_Y=2'
    [string]$Pristine = 'data-pristine'   # bench\<this> holds the saves and settings the run starts from
)
$ErrorActionPreference = 'Stop'
$root = 'E:\Games\vodka-opti'
$game = 'E:\Games\Grand Theft Auto VI\_game\game_scarlett_master.exe'
$rel = Split-Path -Parent $Exe

if (Get-Process -Name vodka, larp -ErrorAction SilentlyContinue) {
    'ABORT: vodka.exe o larp.exe ya esta en marcha (alguien esta jugando); no se mide.'
    exit 99
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$out = Join-Path $root "results\$stamp-$Label"
New-Item -ItemType Directory -Force -Path $out | Out-Null
$status = Join-Path $out 'status.txt'
function Say($text) { $line = "{0}  {1}" -f (Get-Date -Format 'HH:mm:ss'), $text; $line; Add-Content -Path $status -Value $line }

# The saves and settings, as they were when the bench was set up.
$data = Join-Path $root 'bench\data'
robocopy (Join-Path $root "bench\$Pristine") $data /MIR /NFL /NDL /NJH /NJS /NP | Out-Null

$vars = [ordered]@{
    LARP_SHADER_REPLACE   = (Join-Path (Split-Path -Parent (Split-Path -Parent $rel)) 'target\shader-replace')
    LARP_DATA_DIR         = $data
    LARP_CACHE_DIR        = "$env:LOCALAPPDATA\larp\cache"
    LARP_DLSS_PATH        = "$rel\dlss"
    LARP_FSR_PATH         = "$rel\fsr"
    LARP_XESS_PATH        = "$rel\xess"
    LARP_STREAMLINE_DIR   = "$rel\streamline"
    LARP_MFG_UNLOCKER     = "$rel\mfg\MFGUnlocker.dll"
    LARP_MNK_BINDINGS     = "$env:LOCALAPPDATA\AmericasLauncher\sources\vodka\target\release\bindings.ini"
    LARP_RESOLUTION       = '1920x1080'
    LARP_RT               = 'hardware'
    LARP_SUBRENDER_WORKERS = '8'
    LARP_LAZY_PIPELINES   = '1'
    LARP_PERF_OVERLAY     = '0'
    LARP_ULTRAWIDE        = '0'
    LARP_FRAME_RATE       = '60'
    LARP_OPTI_THREADS     = '1'
}
if (-not (Test-Path $vars.LARP_SHADER_REPLACE)) { $vars.LARP_SHADER_REPLACE = "$rel\shader-replace" }
if ($InputScript) { $vars.LARP_INPUT_SCRIPT = $InputScript }
if ($Live) {
    $liveFile = Join-Path $root 'bench\live-input.txt'
    Set-Content -Path $liveFile -Value '# live input' -Encoding ascii
    $vars.LARP_OPTI_INPUT_LIVE = $liveFile
}
$shots = Join-Path $out 'shots'
if ($CaptureEvery -gt 0) { New-Item -ItemType Directory -Force -Path $shots | Out-Null; $vars.LARP_CAPTURE = $shots }
foreach ($pair in ($Extra -split ';')) {
    if ($pair -match '^\s*([A-Z0-9_]+)\s*=\s*(.*)$') { $vars[$Matches[1]] = $Matches[2].Trim() }
}
foreach ($k in $vars.Keys) { Set-Item -Path "env:$k" -Value $vars[$k] }
($vars.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) | Set-Content (Join-Path $out 'env.txt')
"exe=$Exe" | Add-Content (Join-Path $out 'env.txt')
(Get-FileHash $Exe -Algorithm SHA256).Hash | Add-Content (Join-Path $out 'env.txt')

$log = Join-Path $out 'play.log'
$argv = @('run', "`"$game`"", '--execute', '--console', 'series-s', '--', '-skipToIIS')
$p = Start-Process -FilePath $Exe -ArgumentList $argv -WorkingDirectory $rel -RedirectStandardError $log -RedirectStandardOutput (Join-Path $out 'stdout.log') -PassThru
Say "started pid $($p.Id) ($Label)"

$t0 = Get-Date
$world = $null
$lastShot = Get-Date
$lastPress = Get-Date
$presses = 0
$lastSay = Get-Date
$frameRe = 'larp_gpu::host:\S*\s+([0-9.]+) fps, .*?, ([0-9]+) draws/frame'
while (-not $p.HasExited) {
    Start-Sleep -Seconds 2
    $now = Get-Date
    $tail = Get-Content -Path $log -Tail 40 -ErrorAction SilentlyContinue | ForEach-Object { $_ -replace "$([char]27)\[[0-9;]*m", '' }
    $last = $tail | Where-Object { $_ -match $frameRe } | Select-Object -Last 1
    if ($null -eq $world -and $last -match $frameRe -and [int]$Matches[2] -gt 1500) {
        $world = $now
        Say "world drawn ($($Matches[1]) fps, $($Matches[2]) draws/frame); measuring $WorldSeconds s"
    }
    if ($AutoStart -and $Live -and $null -eq $world -and ($now - $t0).TotalSeconds -ge 30 -and ($now - $lastPress).TotalSeconds -ge 8) {
        $presses++
        Set-Content -Path $liveFile -Value "# press $presses`r`n0s press A" -Encoding ascii
        $lastPress = $now
    }
    if ($CaptureEvery -gt 0 -and ($now - $lastShot).TotalSeconds -ge $CaptureEvery) {
        Set-Content -Path (Join-Path $shots 'now') -Value '' ; $lastShot = $now
    }
    if (($now - $lastSay).TotalSeconds -ge 10) {
        $short = if ($last) { ($last -replace '^.*larp_gpu::host:\s*', '').Substring(0, [Math]::Min(90, ($last -replace '^.*larp_gpu::host:\s*', '').Length)) } else { '-' }
        Say ("t={0:N0}s world={1} {2}" -f ($now - $t0).TotalSeconds, ($(if ($world) { [int]($now - $world).TotalSeconds } else { '-' })), $short)
        $lastSay = $now
    }
    if (Test-Path (Join-Path $root 'bench\STOP')) { Say 'STOP file: stopping'; Remove-Item (Join-Path $root 'bench\STOP'); break }
    if ($world -and ($now - $world).TotalSeconds -ge $WorldSeconds) { Say 'measured long enough: stopping'; break }
    if (($now - $t0).TotalMinutes -ge $MaxMinutes) { Say "no world after $MaxMinutes min: stopping"; break }
}
if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force; Start-Sleep -Seconds 3 }
Say "exit code $($p.ExitCode)"
"RESULTS=$out"
exit 0
