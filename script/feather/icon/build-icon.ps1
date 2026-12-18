# Regenerates the three 1024 px candidate PNGs and .pcraft masters from candidate-*.json.
param([string]$Out = (Join-Path $PSScriptRoot '..\..\..\target\feather-icon'))
$ErrorActionPreference = 'Stop'
$cli = 'C:\Program Files\ArtCraft\PhotoCraft\photocraft-cli.exe'
New-Item -ItemType Directory -Force $Out | Out-Null
foreach ($name in 'a', 'b', 'c', 'd1', 'd2', 'e1', 'e2') {
    $steps = Get-Content (Join-Path $PSScriptRoot "candidate-$name.json") -Raw | ConvertFrom-Json
    # Windows PowerShell 5.1 drops embedded double quotes when passing arguments to native programs.
    $quote = { param($json) $json -replace '"', '\"' }
    $arguments = @('run', '--new', (& $quote '{"width":1024,"height":1024,"background":"transparent"}'))
    foreach ($step in $steps) {
        $arguments += '--cmd', $step.cmd, '--params', (& $quote ($step.params | ConvertTo-Json -Depth 20 -Compress))
    }
    foreach ($ext in 'png', 'pcraft') {
        & $cli @arguments --out (Join-Path $Out "candidate-$name.$ext") | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "photocraft-cli failed for candidate-$name.$ext" }
    }
}
