# One step of a bug hunt in the running guest: do something to the app, look at
# what it shows, and write both down.
#   pwsh scripts\vm\hunt.ps1 -Report report\vm-test-<date> -Charter "search: odd input" `
#       -Note "a query of 300 characters" -Do 'Send-Keys "ctrl+k"; Send-Text ("a" * 300)'
#
# A hunt is not a list of cases: whoever hunts decides the next step from what
# the last one showed. That only helps when every step can be found again, so
# each call appends one line to hunt\steps.jsonl in the report folder (number,
# time, charter, note, action, what the action printed, picture) and saves the
# screen as hunt\NNN-<note>.png. A defect found this way is repeated from a
# restored checkpoint with these lines, cut to its shortest steps, and then
# written as a case of the test script.
#
# The guest must be running already, with the app installed: run the test
# script with -Only <its install cases> -KeepRunning first. This script neither
# restores nor stops the guest; end the hunt with -Stop.
param(
    # The report folder of the run this hunt belongs to.
    [Parameter(Mandatory)][string]$Report,
    # What this part of the hunt goes after: a feature and a way to attack it.
    [string]$Charter = "",
    # What this step tries and what would be wrong, in words.
    [string]$Note = "",
    # PowerShell that uses the helpers of Vm.ps1 (Send-Keys, Send-Text,
    # Send-Click, Set-GuestWindowSize, Invoke-GuestScript, ...). Leave it out to
    # look only: the step then is the picture.
    [string]$Do = "",
    # Write the note but not the action into steps.jsonl: for a step whose
    # action holds a login or a token. The picture still shows the screen.
    [switch]$Private,
    # Seconds the screen may take to stand still before the picture.
    [int]$SettleSec = 4,
    [string]$VmName = "Tiny 11",
    [string]$User = $env:FEATHER_VM_USER,
    [string]$Password = "$env:FEATHER_VM_PASSWORD",
    # The guest draws on a shared graphics card: its backdrop never stands still.
    [switch]$Gpu,
    # End the hunt: shut the guest down. Takes no step.
    [switch]$Stop
)
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "Vm.ps1")
# Each step is a process of its own, and the helper in the guest belongs to
# the process that started it: guest scripts go the plain way here.
Initialize-Vm -Name $VmName -User $User -Password $Password -NoAgent
$script:Vm.Gpu = [bool]$Gpu

if ($Stop) {
    Stop-Guest
    "the guest is off"
    return
}
if (-not $Note) { throw "a step needs -Note: what it tries, and what would be wrong" }
if ((Get-VmState) -ne "Running") { throw "the guest '$VmName' is not running (state $(Get-VmState)); start the hunt from a run with -KeepRunning" }

$folder = Join-Path $Report "hunt"
New-Item -ItemType Directory -Force $folder | Out-Null
$log = Join-Path $folder "steps.jsonl"
$number = 1 + @(Get-Content $log -ErrorAction SilentlyContinue | Where-Object { $_.Trim() }).Count

$printed = ""
$failed = $null
if ($Do) {
    try {
        # Dot-sourced, so that the action sees the helpers and the settings above.
        $printed = (. ([scriptblock]::Create($Do)) | Out-String).Trim()
    } catch {
        $failed = "$($_.Exception.Message)"
    }
    # The picture shows what the app made of the action, not the action half done.
    try { Wait-ScreenSettled -TimeoutSec $SettleSec -What "hunt step $number" } catch {
        # A screen that cannot be watched still gets its picture below.
    }
}

$slug = (($Note -replace '[^A-Za-z0-9]+', '-').Trim('-').ToLowerInvariant())
if ($slug.Length -gt 40) { $slug = $slug.Substring(0, 40).Trim('-') }
$shot = "{0:d3}-{1}.png" -f $number, $slug
Save-Screenshot (Join-Path $folder $shot) | Out-Null

$step = [ordered]@{
    n       = $number
    time    = (Get-Date).ToString("o")
    charter = $Charter
    note    = $Note
    do      = if ($Private) { "(not written down)" } else { $Do }
    printed = if ($Private) { "" } elseif ($printed.Length -gt 2000) { $printed.Substring(0, 2000) } else { $printed }
    error   = $failed
    shot    = $shot
}
[System.IO.File]::AppendAllText($log, ((ConvertTo-Json $step -Compress) + "`n"))

"step $number -> $(Join-Path $folder $shot)"
if ($failed) { "the action failed: $failed" }
if ($printed -and -not $Private) { $printed }
"next: read the picture before the next step"
