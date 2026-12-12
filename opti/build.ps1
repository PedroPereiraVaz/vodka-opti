# vodka-opti: builds vodka.exe (release, as Americas Launcher does) in this
# checkout and puts the runtimes it needs beside it (Agility SDK, DLSS,
# Streamline, MFG Unlocker, FSR, XeSS, SDL3), copied from Americas Launcher's
# build of Vodka. Prints BUILD_EXIT=<code> and the executable's SHA-256.
$ErrorActionPreference = 'Continue'
$src = Split-Path -Parent $PSScriptRoot
Set-Location $src
$env:CARGO_TERM_COLOR = 'never'
$env:CARGO_TERM_PROGRESS_WHEN = 'never'
$sw = [Diagnostics.Stopwatch]::StartNew()
& "$env:USERPROFILE\.cargo\bin\cargo.exe" build --release -p larp
$code = $LASTEXITCODE
"BUILD_EXIT=$code seconds=$([int]$sw.Elapsed.TotalSeconds)"
if ($code -eq 0) {
    $from = "$env:LOCALAPPDATA\AmericasLauncher\sources\vodka\target\release"
    $to = "$src\target\release"
    foreach ($d in 'D3D12', 'dlss', 'streamline', 'mfg', 'fsr', 'xess') {
        if (-not (Test-Path "$to\$d")) { robocopy "$from\$d" "$to\$d" /E /NFL /NDL /NJH /NJS /NP | Out-Null }
    }
    foreach ($f in 'SDL3.dll', 'sdl3-license.txt', 'RTX40MFG-UI.ini', 'RTX40MFG-UI-layout.ini') {
        if ((Test-Path "$from\$f") -and -not (Test-Path "$to\$f")) { Copy-Item "$from\$f" "$to\$f" }
    }
    "EXE_SHA256=" + (Get-FileHash "$to\vodka.exe" -Algorithm SHA256).Hash
}
exit $code
