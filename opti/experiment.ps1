# vodka-opti: several bench.ps1 runs, configurations taken in turn (A B A B ...),
# so what drifts over the evening (heat, background work) falls on all of them alike.
#   -Configs 'base=;;direct=LARP_HEAP_DIRECT=1'   name=variables (as bench.ps1 -Extra), configs split by ';;'
#   PRISTINE=<folder> among a config's variables picks the saves and settings it starts from.
param(
    [string]$Configs = 'base=',
    [int]$Rounds = 2,
    [int]$WorldSeconds = 180,
    [string]$Pristine = 'data-pristine-city',
    [string]$Tag = 'exp'
)
$ErrorActionPreference = 'Continue'
$bench = Join-Path $PSScriptRoot 'bench.ps1'
$list = @()
foreach ($c in ($Configs -split ';;')) {
    $name, $vars = $c -split '=', 2
    $list += [pscustomobject]@{ Name = $name.Trim(); Vars = $vars }
}
for ($r = 1; $r -le $Rounds; $r++) {
    $order = if ($r % 2 -eq 1) { @($list) } else { @($list)[($list.Count - 1)..0] }
    foreach ($c in $order) {
        $extra = 'LARP_OPTI_STAGES=1'
        $pristineHere = $Pristine
        foreach ($v in ($c.Vars -split ';')) {
            if ($v -match '^\s*PRISTINE\s*=\s*(\S+)') { $pristineHere = $Matches[1] }
            elseif ($v.Trim()) { $extra = "$extra;$($v.Trim())" }
        }
        "== round $r config $($c.Name): $extra"
        try {
            & $bench -Label "$Tag-$($c.Name)-r$r" -Live -AutoStart -MaxMinutes 20 -WorldSeconds $WorldSeconds -Pristine $pristineHere -Extra $extra
        } catch { "bench failed: $_" }
        if ($LASTEXITCODE -eq 99) { 'someone is playing: experiment stopped'; exit 99 }
        Start-Sleep -Seconds 20
    }
}
