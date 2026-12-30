# Helpers for driving a Hyper-V guest from the host.
# Dot-source this file, then call Initialize-Vm once:
#   . scripts\vm\Vm.ps1
#   Initialize-Vm -Name "Software Tester" -User tester -Password vmtest
#
# Needs PowerShell 7, the Hyper-V PowerShell module and membership of the
# local group "Hyper-V Administrators" (or an elevated shell). Nothing here
# needs elevation once the account is in that group.
#
# What is used for what:
#   files and commands   PowerShell Direct (New-PSSession -VMName), no network
#   a program on the     a scheduled task that runs in the logged-in session;
#   guest's desktop      a PowerShell Direct session has no desktop
#   screenshots          the thumbnail call of the virtualization WMI provider
#   keyboard and mouse   Msvm_Keyboard and Msvm_SyntheticMouse
#   recording            record.ps1, which pipes screenshots to ffmpeg
#   guest scripts        one helper process in the guest (guest\agent.ps1), fed
#                        through one shared PowerShell Direct session
#                        (Invoke-InGuest -Reuse); the scheduled task of
#                        Invoke-GuestScriptByTask is the fallback and -NoAgent
#   errors               Get-GuestAppErrors: new error lines of the app's log and
#                        new crash entries of the event log, since a mark
#   waiting              Wait-Until (a condition, with a deadline), Hold-For (a
#                        pause that is a test), Wait-ScreenChange,
#                        Wait-ScreenStill, Wait-ScreenSettled (the host watches
#                        the guest's thumbnail), Wait-GuestProcessGone
#   timing               Initialize-Timing, Write-Timing, Measure-Step and
#                        Write-TimingSummary: logs\timing.jsonl, logs\timing.md
#   host memory          Start-Guest makes the room a guest needs by itself:
#                        Request-HostMemory, Clear-HostWorkingSet,
#                        Set-GuestMemory; it never closes a program
#
# Microsoft's pages for these interfaces:
#   PowerShell Direct    https://learn.microsoft.com/windows-server/virtualization/hyper-v/powershell-direct
#   screenshot           https://learn.microsoft.com/windows/win32/hyperv_v2/getvirtualsystemthumbnailimage-msvm-virtualsystemmanagementservice
#   keyboard             https://learn.microsoft.com/windows/win32/hyperv_v2/msvm-keyboard
#   key codes            https://learn.microsoft.com/windows/win32/inputdev/virtual-key-codes
#   mouse                https://learn.microsoft.com/windows/win32/hyperv_v2/msvm-syntheticmouse
#   graphics card        https://learn.microsoft.com/windows-hardware/drivers/display/gpu-paravirtualization

$ErrorActionPreference = "Stop"

$script:Vm = $null
$script:VirtualizationNamespace = "root\virtualization\v2"

function Initialize-Vm {
    param(
        [Parameter(Mandatory)][string]$Name,
        [string]$User = "tester",
        [string]$Password = "vmtest",
        # Folder in the guest that holds everything the test copies in.
        [string]$GuestDir = "C:\vmtest",
        # Run every guest script the old way, as a scheduled task of its own,
        # and not through the helper (guest\agent.ps1).
        [switch]$NoAgent
    )
    if (-not (Get-Command Get-VM -ErrorAction SilentlyContinue)) {
        throw "the Hyper-V PowerShell module is missing; turn on the Windows feature 'Hyper-V'"
    }
    # A guest account may have no password; ConvertTo-SecureString refuses an
    # empty text. Such a guest must also allow a blank password over
    # PowerShell Direct: HKLM\SYSTEM\CurrentControlSet\Control\Lsa,
    # LimitBlankPasswordUse = 0.
    $secret = if ($Password) { ConvertTo-SecureString $Password -AsPlainText -Force } else { [securestring]::new() }
    $script:Vm = @{
        Name       = $Name
        User       = $User
        Password   = $Password
        Credential = [pscredential]::new($User, $secret)
        GuestDir   = $GuestDir
        Sequence   = 0
        Recorder   = $null
        # When the recording began, for the timing log's "rec" column.
        RecStart   = $null
        # The one PowerShell Direct session that calls with -Reuse share.
        Session    = $null
        # The helper that runs guest scripts (Start-GuestAgent): its folder in
        # the guest. AgentFailedAt: when it last failed to start.
        Agent         = $null
        AgentFailedAt = $null
        NoAgent       = [bool]$NoAgent
        # Whether the guest draws on a shared graphics card; widens the screen
        # compare's tolerance (Get-ScreenTolerance). The caller sets it.
        Gpu        = $false
        # WMI objects of the running VM; cleared whenever the VM stops.
        Devices    = $null
    }
}

# ------------------------------------------------------------ timing and waits
# What takes the time in a run is written down as it happens, one JSON line per
# event, in logs\timing.jsonl: t (host time, UTC), rec (seconds into the film,
# null before it), case, kind (case, step, wait, hold, guest), what, sec,
# deadline and met for a wait, lane and exit for a guest call. Never the text
# of a script: it can hold a token.
$script:Timing = @{ Path = $null; Pace = 1.0; Case = "" }

# Call once after Initialize-Vm. -Pace multiplies deadlines and holds, never
# the intervals of a poll. The test script sets $script:Timing.Case to the
# running case's id, which every line then carries.
function Initialize-Timing {
    param([string]$Path, [double]$Pace = 1.0)
    $script:Timing = @{ Path = $Path; Pace = $Pace; Case = "" }
    if ($Path) { Remove-Item $Path -Force -ErrorAction SilentlyContinue }
}

function Write-Timing {
    param(
        [Parameter(Mandatory)][string]$Kind,
        [Parameter(Mandatory)][string]$What,
        [double]$Sec = 0,
        $Deadline = $null,
        $Met = $null,
        [string]$Lane = "",
        $Exit = $null
    )
    if (-not $script:Timing.Path) { return }
    $record = [ordered]@{
        t    = [DateTime]::UtcNow.ToString("o")
        rec  = if ($script:Vm -and $script:Vm.RecStart) { [math]::Round(([DateTime]::UtcNow - $script:Vm.RecStart).TotalSeconds, 1) } else { $null }
        case = $script:Timing.Case
        kind = $Kind
        what = $What
        sec  = [math]::Round($Sec, 2)
    }
    if ($null -ne $Deadline) { $record.deadline = [math]::Round([double]$Deadline, 2) }
    if ($null -ne $Met) { $record.met = [bool]$Met }
    if ($Lane) { $record.lane = $Lane }
    if ($null -ne $Exit) { $record.exit = $Exit }
    try {
        [System.IO.File]::AppendAllText($script:Timing.Path, ((ConvertTo-Json $record -Compress) + "`n"))
    } catch {
        # A log that cannot be written must not stop the run.
    }
}

# Run a block and write down how long it took. For the steps of the setup:
# restore, boot, copies, install. The block runs in a scope of its own, so it
# sets what it hands on with $script:.
function Measure-Step {
    param([Parameter(Mandatory, Position = 0)][string]$Name, [Parameter(Mandatory, Position = 1)][scriptblock]$Block)
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        & $Block
    } finally {
        Write-Timing -Kind step -What $Name -Sec $clock.Elapsed.TotalSeconds
    }
}

# Wait until the condition gives a value, and return that value; $null when
# -TimeoutSec has passed. It does not throw by default: the fixed sleep it
# replaces went on after its time, and the case's own checks judge what is
# there. -Pace multiplies the deadline, never -IntervalMs.
function Wait-Until {
    param(
        [Parameter(Mandatory)][string]$What,
        [Parameter(Mandatory)][double]$TimeoutSec,
        [int]$IntervalMs = 250,
        [switch]$Throw,
        [Parameter(Mandatory, Position = 0)][scriptblock]$Condition
    )
    $limit = $TimeoutSec * $script:Timing.Pace
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $value = $null
    while ($true) {
        $value = & $Condition
        if ($value) { break }
        $left = $limit - $clock.Elapsed.TotalSeconds
        if ($left -le 0) { $value = $null; break }
        Start-Sleep -Milliseconds ([int][math]::Max(1, [math]::Min($IntervalMs, $left * 1000)))
    }
    Write-Timing -Kind wait -What $What -Sec $clock.Elapsed.TotalSeconds -Deadline $limit -Met ([bool]$value)
    if ($Throw -and -not $value) { throw "gave up waiting for '$What' after $([math]::Round($limit, 1)) seconds" }
    $value
}

# A pause that is part of the test: a window that must stay quiet while it is
# watched, a pointer that rests, an animation that must have finished. It says
# why, and it stays as long as it is. -Exact is not stretched by -Pace.
function Hold-For {
    param(
        [Parameter(Mandatory)][double]$Seconds,
        [Parameter(Mandatory)][string]$Reason,
        [switch]$Exact
    )
    $length = if ($Exact) { $Seconds } else { $Seconds * $script:Timing.Pace }
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Milliseconds ([int]($length * 1000))
    Write-Timing -Kind hold -What $Reason -Sec $clock.Elapsed.TotalSeconds -Deadline $length
}

# Read logs\timing.jsonl of a report folder; an empty list when there is none.
function Read-TimingLog {
    param([Parameter(Mandatory)][string]$Report)
    $file = Join-Path $Report "logs\timing.jsonl"
    if (-not (Test-Path $file)) { return @() }
    @(Get-Content $file | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
}

# What a timing log says about the run, in minutes: from its first event's
# start to its last event, and how long the setup before the film took.
function Get-TimingTotal {
    param($Events)
    $events = @($Events)
    if (-not $events.Count) { return $null }
    $first = $events | Sort-Object { [DateTime]$_.t } | Select-Object -First 1
    $last = $events | Sort-Object { [DateTime]$_.t } | Select-Object -Last 1
    $begin = ([DateTime]$first.t).AddSeconds(-[double]$first.sec)
    $end = [DateTime]$last.t
    $filmed = $events | Where-Object { $null -ne $_.rec -and $_.rec -ge 0 } | Select-Object -First 1
    $setup = $null
    if ($filmed) { $setup = (([DateTime]$filmed.t).AddSeconds(-[double]$filmed.rec) - $begin).TotalMinutes }
    [pscustomobject]@{ Total = ($end - $begin).TotalMinutes; Setup = $setup; Film = if ($null -ne $setup) { ($end - $begin).TotalMinutes - $setup } else { $null } }
}

# Write logs\timing.md for a finished run: the total, the slowest cases and
# waits, what each kind of wait added up to, the waits that gave up at their
# deadline, the fallbacks taken, and each case against an earlier run's.
function Write-TimingSummary {
    param(
        [Parameter(Mandatory)][string]$Report,
        # The report folder of an earlier run to compare with.
        [string]$Previous
    )
    $events = @(Read-TimingLog $Report)
    if (-not $events.Count) { return }
    $text = [System.Collections.Generic.List[string]]::new()
    $minutes = { param($value) if ($null -eq $value) { "n/a" } else { "{0:n1} min" -f $value } }
    $totals = Get-TimingTotal $events
    $text.Add("# Timing")
    $text.Add("")
    $text.Add("- Run: $(& $minutes $totals.Total) from the first step to the end; setup before the film: $(& $minutes $totals.Setup); the film: $(& $minutes $totals.Film).")
    if ($Previous) {
        $before = @(Read-TimingLog $Previous)
        if ($before.Count) {
            $old = Get-TimingTotal $before
            $text.Add("- Earlier run ($(Split-Path -Leaf $Previous)): $(& $minutes $old.Total), setup $(& $minutes $old.Setup), film $(& $minutes $old.Film).")
        } else {
            $film = Join-Path $Previous "recording\session.mp4"
            $length = $null
            if ((Test-Path $film) -and (Get-Command ffprobe -ErrorAction SilentlyContinue)) {
                $length = [double](& ffprobe -v error -show_entries format=duration -of csv=p=0 $film) / 60
            }
            $text.Add("- Earlier run ($(Split-Path -Leaf $Previous)) has no timing log; its film is $(& $minutes $length).")
        }
    }
    $text.Add("")

    $text.Add("## Slowest cases")
    $text.Add("")
    $text.Add("| Case | Seconds |")
    $text.Add("|---|---|")
    foreach ($row in @($events | Where-Object { $_.kind -eq "case" } | Sort-Object sec -Descending | Select-Object -First 15)) {
        $text.Add("| $($row.what) | $($row.sec) |")
    }
    $text.Add("")

    $text.Add("## Slowest waits and pauses")
    $text.Add("")
    $text.Add("| Case | Kind | What | Seconds | Deadline | Met |")
    $text.Add("|---|---|---|---|---|---|")
    foreach ($row in @($events | Where-Object { $_.kind -in "wait", "hold" } | Sort-Object sec -Descending | Select-Object -First 15)) {
        $text.Add("| $($row.case) | $($row.kind) | $($row.what) | $($row.sec) | $($row.deadline) | $(if ($null -eq $row.met) { '' } else { $row.met }) |")
    }
    $text.Add("")

    $text.Add("## Time by kind")
    $text.Add("")
    $text.Add("| Kind | Events | Seconds |")
    $text.Add("|---|---|---|")
    foreach ($group in $events | Group-Object { if ($_.kind -eq "wait" -and $null -eq $_.met) { "fixed sleep" } elseif ($_.kind -eq "guest") { "guest call, $($_.lane)" } else { $_.kind } } | Sort-Object Name) {
        $sum = ($group.Group | Measure-Object sec -Sum).Sum
        $text.Add("| $($group.Name) | $($group.Count) | $([math]::Round($sum, 1)) |")
    }
    $text.Add("")

    $text.Add("## Steps before the film")
    $text.Add("")
    $text.Add("| Step | Seconds |")
    $text.Add("|---|---|")
    foreach ($row in @($events | Where-Object { $_.kind -eq "step" })) { $text.Add("| $($row.what) | $($row.sec) |") }
    $text.Add("")

    $text.Add("## Waits that gave up at their deadline")
    $text.Add("")
    $gaveUp = @($events | Where-Object { $_.kind -eq "wait" -and $_.met -eq $false })
    if ($gaveUp) {
        $text.Add("| Case | What | Seconds |")
        $text.Add("|---|---|---|")
        foreach ($row in $gaveUp) { $text.Add("| $($row.case) | $($row.what) | $($row.sec) |") }
    } else {
        $text.Add("None.")
    }
    $text.Add("")

    $text.Add("## Fallbacks taken")
    $text.Add("")
    $fallbacks = @($events | Where-Object { $_.kind -eq "guest" -and $_.what -like "fallback*" })
    if ($fallbacks) {
        foreach ($row in $fallbacks) { $text.Add("- $($row.case): $($row.what)") }
    } else {
        $text.Add("None.")
    }
    $text.Add("")

    $text.Add("## Guest calls by lane")
    $text.Add("")
    $text.Add("| Lane | Calls | Seconds | Mean |")
    $text.Add("|---|---|---|---|")
    foreach ($group in $events | Where-Object { $_.kind -eq "guest" -and $_.what -notlike "fallback*" } | Group-Object lane | Sort-Object Name) {
        $sum = ($group.Group | Measure-Object sec -Sum).Sum
        $text.Add("| $($group.Name) | $($group.Count) | $([math]::Round($sum, 1)) | $([math]::Round($sum / $group.Count, 2)) |")
    }
    $text.Add("")

    if ($Previous) {
        $oldResults = Join-Path $Previous "logs\results.json"
        $oldCases = @{}
        if (Test-Path $oldResults) {
            foreach ($row in @(Get-Content $oldResults -Raw | ConvertFrom-Json)) { if ($null -ne $row.seconds) { $oldCases[$row.id] = [double]$row.seconds } }
        }
        $text.Add("## Cases against the earlier run")
        $text.Add("")
        if ($oldCases.Count) {
            $text.Add("| Case | Now | Earlier | Difference |")
            $text.Add("|---|---|---|---|")
            foreach ($row in @($events | Where-Object { $_.kind -eq "case" -and $oldCases.ContainsKey($_.what) })) {
                $text.Add("| $($row.what) | $($row.sec) | $($oldCases[$row.what]) | $([math]::Round($row.sec - $oldCases[$row.what], 1)) |")
            }
        } else {
            $text.Add("The earlier run has no per-case times; only the totals compare.")
        }
        $text.Add("")
    }
    Set-Content -Path (Join-Path $Report "logs\timing.md") -Value $text
}

function Get-VmState {
    $machine = Get-VM -Name $script:Vm.Name -ErrorAction SilentlyContinue
    if ($machine) { "$($machine.State)" } else { "Missing" }
}

# ------------------------------------------------------------ guest commands

# Open a PowerShell Direct session as the guest user. It fails while Windows
# starts; the callers that expect that use Wait-Guest first.
function New-GuestSession {
    param([int]$Attempts = 4)
    $problem = $null
    foreach ($attempt in 1..$Attempts) {
        try {
            return New-PSSession -VMName $script:Vm.Name -Credential $script:Vm.Credential -ErrorAction Stop
        } catch {
            $problem = $_
            if ($attempt -lt $Attempts) { Start-Sleep -Seconds 5 }
        }
    }
    throw "no PowerShell Direct session to '$($script:Vm.Name)': $($problem.Exception.Message)"
}

# The session that calls with -Reuse share. Opening one costs about a second
# and a half, and a run makes some five hundred calls. It is dropped whenever
# the guest stops or restarts, and when a call on it fails or times out.
function Get-GuestSession {
    param([int]$Attempts = 4)
    $session = $script:Vm.Session
    if ($session -and $session.State -eq "Opened") { return $session }
    Clear-GuestSession
    $script:Vm.Session = New-GuestSession -Attempts $Attempts
    $script:Vm.Session
}

function Clear-GuestSession {
    if ($script:Vm -and $script:Vm.Session) { Remove-PSSession $script:Vm.Session -ErrorAction SilentlyContinue }
    if ($script:Vm) { $script:Vm.Session = $null }
}

# What the host holds of a running guest: the shared session and the link to
# the helper. Dropped whenever the guest stops, starts or is restored; the
# next call opens them again.
function Clear-GuestLinks {
    Clear-GuestSession
    if ($script:Vm) { $script:Vm.Agent = $null; $script:Vm.AgentFailedAt = $null }
}

# Run a script block in the guest. By default in a session of its own, so
# that it sees the environment (PATH and the rest) as a newly started program
# would. With -Reuse, in the session that calls share: for work that does not
# depend on a fresh environment (the transport of a script, starting a
# program, copying, reading a log).
# Returns Completed (false after a timeout), Output and Errors.
function Invoke-InGuest {
    param(
        [Parameter(Mandatory)][scriptblock]$ScriptBlock,
        [object[]]$ArgumentList = @(),
        [int]$TimeoutSec = 300,
        # How often to try to open the session; 1 while Windows may not be up yet.
        [int]$Attempts = 4,
        # What the timing log calls this call; "none" for a call that a caller
        # of its own writes down (Invoke-GuestScript). Default: "direct", or
        # "session" with -Reuse.
        [string]$Lane = "",
        [switch]$Reuse
    )
    if (-not $Lane) { $Lane = if ($Reuse) { "session" } else { "direct" } }
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        foreach ($try in 1..2) {
            $session = if ($Reuse) { Get-GuestSession -Attempts $Attempts } else { New-GuestSession -Attempts $Attempts }
            $job = $null
            $answer = $null
            $lost = $false
            try {
                $job = Invoke-Command -Session $session -ScriptBlock $ScriptBlock -ArgumentList $ArgumentList -AsJob
                if (-not (Wait-Job $job -Timeout $TimeoutSec)) {
                    # The command still runs in the session: the session goes.
                    $lost = $true
                    return [pscustomobject]@{ Completed = $false; Output = @(); Errors = @("no answer within $TimeoutSec seconds") }
                }
                $problems = @()
                $output = @(Receive-Job $job -ErrorAction SilentlyContinue -ErrorVariable problems)
                $errors = @($problems | ForEach-Object { "$_" })
                # A session that broke mid-way leaves its reason on the job, not in the output.
                $reason = $job.ChildJobs | ForEach-Object { $_.JobStateInfo.Reason } | Where-Object { $_ } | Select-Object -First 1
                if ($reason) { $errors += "$($reason.Message)" }
                $answer = [pscustomobject]@{
                    Completed = $job.State -eq "Completed"
                    Output    = $output
                    Errors    = $errors
                }
                $lost = $session.State -ne "Opened"
            } catch {
                if (-not $Reuse -or $try -eq 2) { throw }
                $lost = $true
            } finally {
                if ($Reuse) {
                    if ($lost -or $session.State -ne "Opened") { Clear-GuestSession }
                } else {
                    # Closing the session first ends a command that is still running.
                    Remove-PSSession $session -ErrorAction SilentlyContinue
                }
                if ($job) { Remove-Job $job -Force -ErrorAction SilentlyContinue }
            }
            # A shared session that broke under the call, with nothing to show
            # for it, is opened again once.
            if ($answer -and -not ($Reuse -and $lost -and $try -eq 1 -and $answer.Output.Count -eq 0)) { return $answer }
        }
    } finally {
        if ($Lane -ne "none") { Write-Timing -Kind guest -What "in-guest" -Sec $clock.Elapsed.TotalSeconds -Lane $Lane }
    }
}

# Guest-side code of Invoke-GuestExe: start the program named in {{SPEC}},
# collect what it prints, and print the result as one line.
$script:RunExeTemplate = @'
$spec = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{{SPEC}}')) | ConvertFrom-Json
# Quoted the way Windows programs split a command line: backslashes before a
# quote, and at the end of a quoted argument, are doubled.
$line = (@($spec.arguments) | Where-Object { $null -ne $_ } | ForEach-Object {
        if ($_ -match '[\s"]' -or $_ -eq '') { '"' + ($_ -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"' } else { $_ }
    }) -join ' '
$info = New-Object System.Diagnostics.ProcessStartInfo
$info.FileName = $spec.exe
$info.Arguments = $line
$info.UseShellExecute = $false
$info.RedirectStandardOutput = $true
$info.RedirectStandardError = $true
$info.CreateNoWindow = $true
$process = [System.Diagnostics.Process]::Start($info)
$err = $process.StandardError.ReadToEndAsync()
$out = $process.StandardOutput.ReadToEnd()
$process.WaitForExit()
$answer = @{ code = $process.ExitCode; out = $out; err = $err.Result } | ConvertTo-Json -Compress
"__RESULT=" + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($answer))
$global:LASTEXITCODE = 0
'@

# Run a program in the guest and wait for it. Returns ExitCode (null when it
# did not finish in time), Stdout and Stderr. Where it runs: see
# Invoke-GuestScript. Use Start-GuestExe for a program that opens a window.
function Invoke-GuestExe {
    param(
        [Parameter(Mandatory)][string]$Exe,
        [string[]]$Arguments = @(),
        [int]$TimeoutSec = 300,
        [switch]$Background
    )
    $json = @{ exe = $Exe; arguments = @($Arguments) } | ConvertTo-Json -Compress
    $spec = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($json))
    $run = Invoke-GuestScript -TimeoutSec $TimeoutSec -Background:$Background -Script $script:RunExeTemplate.Replace("{{SPEC}}", $spec)
    if ($run.Output -match '(?m)^__RESULT=(\S+)') {
        $answer = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Matches[1])) | ConvertFrom-Json
        return [pscustomobject]@{ ExitCode = $answer.code; Stdout = "$($answer.out)"; Stderr = "$($answer.err)" }
    }
    [pscustomobject]@{ ExitCode = $null; Stdout = ""; Stderr = ("$($run.Output)`n$($run.Stderr)").Trim() }
}

# Start a program on the desktop of the logged-in guest user and do not wait
# for it. It runs as a scheduled task with normal priority and the user's
# everyday rights, which is as close to a double-click as a script gets.
function Start-GuestExe {
    param(
        [Parameter(Mandatory)][string]$Exe,
        [string[]]$Arguments = @(),
        [string]$WorkingDirectory
    )
    $script:Vm.Sequence += 1
    $task = "vmtest-app-{0:d3}" -f $script:Vm.Sequence
    $run = Invoke-InGuest -Reuse -TimeoutSec 120 -ArgumentList $Exe, $Arguments, $WorkingDirectory, $task -ScriptBlock {
        param($exe, $arguments, $directory, $task)
        Get-ScheduledTask -TaskName "vmtest-app-*" -ErrorAction SilentlyContinue | Where-Object { $_.State -ne "Running" } |
            Unregister-ScheduledTask -Confirm:$false -ErrorAction SilentlyContinue
        # Quoted as in Invoke-GuestExe, the way Windows programs split a command line.
        $line = (@($arguments) | Where-Object { $null -ne $_ } | ForEach-Object {
                if ($_ -match '[\s"]' -or $_ -eq '') { '"' + ($_ -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"' } else { $_ }
            }) -join " "
        # Task Scheduler cuts an unquoted path at its first space, and both the
        # guest account's profile and the install folder have one.
        $options = @{ Execute = if ($exe -match '\s') { '"' + $exe + '"' } else { $exe } }
        if ($line) { $options.Argument = $line }
        if ($directory) { $options.WorkingDirectory = $directory }
        $action = New-ScheduledTaskAction @options
        $principal = New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$env:USERNAME" -LogonType Interactive -RunLevel Limited
        # A task runs below normal priority unless told otherwise.
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -Priority 4 -ExecutionTimeLimit ([TimeSpan]::Zero)
        Register-ScheduledTask -TaskName $task -Action $action -Principal $principal -Settings $settings -Force | Out-Null
        Start-ScheduledTask -TaskName $task
        "started"
    }
    if ($run.Output -notcontains "started") { throw "could not start $Exe on the guest's desktop: $($run.Errors -join '; ')" }
}

# The C# the window helpers use, in the guest: one type, VmTest.Windows, with
# the window functions of user32 and a way to find a program's main window.
# Not the process's MainWindowHandle: that is whichever of its top-level
# windows Windows lists first, and when the pointer rests where the app's close
# button appears, it is the tooltip Windows shows for that button, 35 pixels
# wide. The main window is the largest one on screen.
#
# The text begins every script that needs it. The type is compiled only when
# the process does not have it yet: the helper in the guest (guest\agent.ps1)
# compiles it once, at its start, and a fresh process, as on the fallback
# path, once per call. In memory, never as a DLL on disk.
$script:GuestTypes = @'
if (-not ('VmTest.Windows' -as [type])) {
Add-Type -Namespace VmTest -Name Windows -MemberDefinition '
[StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
[StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }
public delegate bool EachWindow(IntPtr window, IntPtr data);
[DllImport("user32.dll")] public static extern bool EnumWindows(EachWindow each, IntPtr data);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr window, out Rect rect);
[DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr window, ref Point point);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int command);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
[DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr window);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
[DllImport("user32.dll")] public static extern bool SystemParametersInfo(uint action, uint param, out Rect rect, uint winIni);
[DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
public static IntPtr Largest(int process) {
    IntPtr best = IntPtr.Zero;
    long most = 0;
    EnumWindows(delegate(IntPtr window, IntPtr data) {
        uint owner;
        GetWindowThreadProcessId(window, out owner);
        if (owner == (uint)process && IsWindowVisible(window)) {
            Rect rect;
            GetWindowRect(window, out rect);
            long area = (long)(rect.Right - rect.Left) * (rect.Bottom - rect.Top);
            if (area > most) { most = area; best = window; }
        }
        return true;
    }, IntPtr.Zero);
    return best;
}'
}
'@

# The main window of the first process of that name that has one, or zero.
$script:GuestWindowOf = @'
function Get-MainWindow($name) {
    foreach ($process in @(Get-Process $name -ErrorAction SilentlyContinue)) {
        $window = [VmTest.Windows]::Largest($process.Id)
        if ($window -ne [IntPtr]::Zero) { return $window }
    }
    [IntPtr]::Zero
}
'@

# Wait for a program's window, click its top edge so that it has the keyboard
# focus, and return where it is on the guest's screen (Left, Top, Right,
# Bottom, in pixels). A window that Start-GuestExe opened does not get the
# focus by itself: Windows gives it only to what the user started, and keys
# sent before this call go to the desktop instead. The returned position
# lets a test click at a place relative to the window.
function Show-GuestWindow {
    param(
        [Parameter(Mandatory)][string]$ProcessName,
        [int]$TimeoutSec = 60
    )
    $run = Invoke-GuestScript -InProcess -TimeoutSec ($TimeoutSec + 60) -Script @"
$script:GuestTypes
$script:GuestWindowOf
[void][VmTest.Windows]::SetProcessDPIAware()
`$deadline = (Get-Date).AddSeconds($TimeoutSec)
do {
    `$window = Get-MainWindow '$ProcessName'
    if (`$window -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 250 }
} while (`$window -eq [IntPtr]::Zero -and (Get-Date) -lt `$deadline)
if (`$window -ne [IntPtr]::Zero) {
    `$rect = New-Object VmTest.Windows+Rect
    [void][VmTest.Windows]::GetWindowRect(`$window, [ref]`$rect)
    "rect=`$(`$rect.Left),`$(`$rect.Top),`$(`$rect.Right),`$(`$rect.Bottom)"
}
"@
    if ($run.Output -notmatch 'rect=(-?\d+),(-?\d+),(-?\d+),(-?\d+)') {
        throw "no window of '$ProcessName' appeared within $TimeoutSec seconds: $($run.Output) $($run.Stderr)"
    }
    $window = [pscustomobject]@{ Left = [int]$Matches[1]; Top = [int]$Matches[2]; Right = [int]$Matches[3]; Bottom = [int]$Matches[4] }
    Send-Click -X ([int](($window.Left + $window.Right) / 2)) -Y ($window.Top + 10)
    $window
}

# Give a program's main window a size, in pixels of the guest's screen, and
# return where it then is (Left, Top, Right, Bottom). For the window-state
# cases: a layout that holds at the size the app opens with can break at a
# narrow one. A maximized or minimized window is restored first; the window
# keeps its place. An app may refuse a size below its own minimum: compare
# what comes back with what was asked for. Take a screenshot afterwards and
# read the click positions again, they have moved.
function Set-GuestWindowSize {
    param(
        [Parameter(Mandatory)][string]$ProcessName,
        [Parameter(Mandatory)][int]$Width,
        [Parameter(Mandatory)][int]$Height,
        [int]$TimeoutSec = 30
    )
    $run = Invoke-GuestScript -InProcess -TimeoutSec $TimeoutSec -Script @"
$script:GuestTypes
$script:GuestWindowOf
[void][VmTest.Windows]::SetProcessDPIAware()
`$window = Get-MainWindow '$ProcessName'
if (`$window -ne [IntPtr]::Zero) {
    # 9 is SW_RESTORE. 0x16 is SWP_NOMOVE, SWP_NOZORDER and SWP_NOACTIVATE.
    if ([VmTest.Windows]::IsZoomed(`$window) -or [VmTest.Windows]::IsIconic(`$window)) { [void][VmTest.Windows]::ShowWindow(`$window, 9) }
    [void][VmTest.Windows]::SetWindowPos(`$window, [IntPtr]::Zero, 0, 0, $Width, $Height, 0x16)
    Start-Sleep -Milliseconds 300
    `$rect = New-Object VmTest.Windows+Rect
    [void][VmTest.Windows]::GetWindowRect(`$window, [ref]`$rect)
    "rect=`$(`$rect.Left),`$(`$rect.Top),`$(`$rect.Right),`$(`$rect.Bottom)"
}
"@
    if ($run.Output -notmatch 'rect=(-?\d+),(-?\d+),(-?\d+),(-?\d+)') {
        throw "no window of '$ProcessName' to resize: $($run.Output) $($run.Stderr)"
    }
    [pscustomobject]@{ Left = [int]$Matches[1]; Top = [int]$Matches[2]; Right = [int]$Matches[3]; Bottom = [int]$Matches[4] }
}

# What went wrong in the guest since the last look: the lines of the app's log
# that match -Pattern, and the entries of the Windows event log that record a
# crash or a hang of -ProcessName. Returns Lines (empty when all is well) and
# Mark. Hand the mark to the next call, which then reports only what came
# after it. A call without a mark reports nothing and only takes the mark:
# what the log held before the test began is not the test's.
#
# -LogPath is a file in the guest (UTF-8 or ASCII), or a pattern with
# wildcards for a log that rolls over. -Expected holds patterns for lines that
# only the test itself can cause; a line that a user or another program can
# cause too does not belong there. It reads and starts nothing, so it runs in
# the helper's own process. It throws when the guest gave no answer: no answer
# must never read as "no errors".
function Get-GuestAppErrors {
    param(
        [string]$LogPath,
        [string]$Pattern = '\b(ERROR|FATAL|PANIC)\b|panicked at|Unhandled exception',
        [string]$ProcessName,
        [string[]]$Expected = @(),
        [string]$Mark,
        [int]$TimeoutSec = 30
    )
    # The values go into the guest's script as single-quoted text.
    $quoted = { param($text) "$text" -replace "'", "''" }
    $run = Invoke-GuestScript -InProcess -TimeoutSec $TimeoutSec -Script @"
`$logPath = '$(& $quoted $LogPath)'
`$pattern = '$(& $quoted $Pattern)'
`$process = '$(& $quoted $ProcessName)'
`$markText = '$(& $quoted $Mark)'
`$old = @{}
`$since = `$null
if (`$markText) {
    `$mark = `$markText | ConvertFrom-Json
    if (`$mark.files) { `$mark.files.psobject.Properties | ForEach-Object { `$old[`$_.Name] = [long]`$_.Value } }
    `$since = [datetime]::Parse("`$(`$mark.time)", [System.Globalization.CultureInfo]::InvariantCulture, [System.Globalization.DateTimeStyles]::RoundtripKind)
}
`$now = Get-Date
`$files = [ordered]@{}
`$found = New-Object System.Collections.Generic.List[string]
if (`$logPath) {
    foreach (`$file in @(Get-Item -Path `$logPath -ErrorAction SilentlyContinue | Where-Object { -not `$_.PSIsContainer })) {
        `$stream = [System.IO.File]::Open(`$file.FullName, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]'ReadWrite, Delete')
        try {
            # A known file is read from where the last look ended; one that became
            # shorter, or is new, from its start; with no mark, nothing is read.
            `$from = if (`$old.ContainsKey(`$file.FullName) -and `$old[`$file.FullName] -le `$stream.Length) { `$old[`$file.FullName] } elseif (`$markText) { 0 } else { `$stream.Length }
            [void]`$stream.Seek(`$from, [System.IO.SeekOrigin]::Begin)
            `$bytes = New-Object byte[] ([int](`$stream.Length - `$from))
            `$read = 0
            while (`$read -lt `$bytes.Length) {
                `$count = `$stream.Read(`$bytes, `$read, `$bytes.Length - `$read)
                if (`$count -le 0) { break }
                `$read += `$count
            }
        } finally { `$stream.Dispose() }
        # Whole lines only: a line still being written is read the next time.
        `$whole = if (`$read -gt 0) { [Array]::LastIndexOf(`$bytes, [byte]10, `$read - 1) + 1 } else { 0 }
        `$files[`$file.FullName] = `$from + `$whole
        foreach (`$line in ([System.Text.Encoding]::UTF8.GetString(`$bytes, 0, `$whole) -split '\r?\n')) {
            if (`$line -match `$pattern -and `$found.Count -lt 50) {
                `$text = `$line.Trim()
                `$found.Add(`$file.Name + ': ' + `$text.Substring(0, [Math]::Min(400, `$text.Length)))
            }
        }
    }
}
if (`$process -and `$since) {
    Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'Application Error', 'Application Hang'; StartTime = `$since } -ErrorAction SilentlyContinue |
        Where-Object { `$_.Message -match [regex]::Escape(`$process) } | Select-Object -First 10 | ForEach-Object {
            `$text = (`$_.Message -replace '\s+', ' ').Trim()
            `$found.Add('event log: ' + `$_.ProviderName + ' ' + `$_.TimeCreated.ToString('o') + ' ' + `$text.Substring(0, [Math]::Min(300, `$text.Length)))
        }
}
'__MARK=' + (@{ files = `$files; time = `$now.ToString('o') } | ConvertTo-Json -Compress -Depth 3)
`$found | ForEach-Object { '__LINE=' + `$_ }
"@
    $answer = @("$($run.Output)" -split "`r?`n")
    $taken = $answer | Where-Object { $_ -like "__MARK=*" } | Select-Object -Last 1
    if (-not $run.Completed -or -not $taken) { throw "the guest gave no answer about errors: $($run.Output) $($run.Stderr)" }
    $lines = @($answer | Where-Object { $_ -like "__LINE=*" } | ForEach-Object { $_.Substring(7) } | Where-Object {
            $text = $_
            -not ($Expected | Where-Object { $text -match $_ })
        })
    # The mark stays the guest's own text: its time is the guest's clock.
    [pscustomobject]@{ Lines = $lines; Mark = $taken.Substring(7) }
}

function New-GuestDirectory {
    param([Parameter(Mandatory)][string]$GuestPath)
    Invoke-InGuest -Reuse -ArgumentList $GuestPath -ScriptBlock {
        param($path) New-Item -ItemType Directory -Force $path | Out-Null
    } | Out-Null
}

# Copy a file or a folder into a guest folder; a folder arrives under its own
# name. The content travels as one zip file: that is quick for many small
# files, and it leaves behind file attributes the guest does not know (a
# cloud-synced folder marks its files in a way that makes a plain copy fail).
# -MarkDownloaded marks every copied file as downloaded from the internet
# (the Mark of the Web), as a browser does; Windows then treats a script from
# it more strictly, for example under the RemoteSigned policy.
function Copy-ToGuest {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$GuestDirectory,
        [switch]$MarkDownloaded
    )
    $source = (Resolve-Path $Path).Path
    $script:Vm.Sequence += 1
    $name = "vmtest-copy-$PID-$($script:Vm.Sequence).zip"
    $package = Join-Path ([System.IO.Path]::GetTempPath()) $name
    Remove-Item $package -Force -ErrorAction SilentlyContinue
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    if (Test-Path $source -PathType Container) {
        [System.IO.Compression.ZipFile]::CreateFromDirectory($source, $package, [System.IO.Compression.CompressionLevel]::Fastest, $true)
    } else {
        $archive = [System.IO.Compression.ZipFile]::Open($package, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $source, (Split-Path -Leaf $source), [System.IO.Compression.CompressionLevel]::Fastest) | Out-Null
        } finally {
            $archive.Dispose()
        }
    }
    $session = Get-GuestSession
    try {
        $guestPackage = Join-Path $script:Vm.GuestDir $name
        Invoke-Command -Session $session -ArgumentList $script:Vm.GuestDir -ScriptBlock {
            param($staging) New-Item -ItemType Directory -Force $staging | Out-Null
        }
        Copy-Item -ToSession $session -Path $package -Destination $guestPackage -Force
    } finally {
        # The shared session stays; one that broke under the copy goes.
        if ($session.State -ne "Opened") { Clear-GuestSession }
        Remove-Item $package -Force -ErrorAction SilentlyContinue
    }
    $mark = ""
    if ($MarkDownloaded) {
        $copied = Join-Path $GuestDirectory (Split-Path -Leaf $source)
        $mark = "Get-ChildItem -LiteralPath '$copied' -Recurse -File -Force | ForEach-Object { Set-Content -LiteralPath `$_.FullName -Stream Zone.Identifier -Value '[ZoneTransfer]', 'ZoneId=3' }"
    }
    # Unpacked by the user, so that the files belong to the user as downloaded files do.
    $run = Invoke-GuestScript -TimeoutSec 600 -Script @"
New-Item -ItemType Directory -Force '$GuestDirectory' | Out-Null
Expand-Archive -Path '$guestPackage' -DestinationPath '$GuestDirectory' -Force
Remove-Item '$guestPackage' -Force
$mark
"@
    if (-not $run.Completed -or $run.ExitCode -ne 0) { throw "could not unpack $Path in the guest: $($run.Output) $($run.Stderr)" }
}
# Copy a file or a folder out of the guest.
function Copy-FromGuest {
    param(
        [Parameter(Mandatory)][string]$GuestPath,
        [Parameter(Mandatory)][string]$Destination
    )
    $session = Get-GuestSession
    try {
        Copy-Item -FromSession $session -Path $GuestPath -Destination $Destination -Recurse -Force
    } finally {
        if ($session.State -ne "Opened") { Clear-GuestSession }
    }
}

# Run PowerShell code in the guest as a new Windows PowerShell 5.1 process,
# which is what a clean Windows has. The code travels as a file, so it needs
# no quoting. Returns the output, the exit code the code left in
# $LASTEXITCODE (0 when it ran no program), and Completed, which is false
# when the code did not run to its end.
#
# By default the code runs where the user's own programs run: in the
# logged-in desktop session, with the user's everyday rights, without a
# window of its own. It can see the windows on the desktop, and a dialog it
# raises shows in a screenshot. With -Background it runs in the PowerShell
# Direct session instead: elevated and without a desktop. Use that for
# housekeeping, not for what a user would do.
#
# The desktop lane goes through the helper in the guest (guest\agent.ps1),
# which starts the script's own powershell.exe at once; it falls back to the
# scheduled task of Invoke-GuestScriptByTask when the helper cannot be had,
# and with -NoAgent (Initialize-Vm's too) goes that way throughout.
function Invoke-GuestScript {
    param(
        [Parameter(Mandatory)][string]$Script,
        [int]$TimeoutSec = 300,
        [switch]$Background,
        # For the rig's own instruments that read the screen, the log or the
        # processes and start nothing of their own: the helper runs the code
        # in a runspace of its own process, which saves the start of a
        # powershell.exe (0.1 to 0.25 s a call against 0.6 to 1.1). The code
        # sees the helper's environment, not a fresh one, and nothing it
        # starts ends with it. Without the helper it runs as any script.
        [switch]$InProcess,
        [switch]$NoAgent
    )
    if (-not $Background -and -not $NoAgent -and -not $script:Vm.NoAgent) {
        $answer = Invoke-GuestAgent -Script $Script -TimeoutSec $TimeoutSec -InProcess:$InProcess
        if ($answer) { return $answer }
    }
    Invoke-GuestScriptByTask -Script $Script -TimeoutSec $TimeoutSec -Background:$Background
}

# Start the helper in the guest: guest\agent.ps1 as the scheduled task
# "vmtest-agent", in the desktop session, with the same principal and settings
# as the task of a script. It has no logon trigger: nothing may start by
# itself at boot, or a case that watches what starts by itself would see it.
# Returns false when it did not come up; that is remembered for a minute so
# that each call does not pay for it again.
function Start-GuestAgent {
    if ($script:Vm.AgentFailedAt -and ((Get-Date) - $script:Vm.AgentFailedAt).TotalSeconds -lt 60) { return $false }
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $source = Get-Content (Join-Path $PSScriptRoot "guest\agent.ps1") -Raw
    $dir = Join-Path (Join-Path $script:Vm.GuestDir "agent") ([guid]::NewGuid().ToString("N").Substring(0, 8))
    $ready = $false
    try {
        $run = Invoke-InGuest -Reuse -Lane none -TimeoutSec 120 -ArgumentList $source, $dir, $script:Vm.GuestDir, $script:GuestTypes -ScriptBlock {
            param($source, $dir, $base, $types)
            New-Item -ItemType Directory -Force (Join-Path $dir "in") | Out-Null
            [System.IO.File]::WriteAllText((Join-Path $dir "types.ps1"), $types, (New-Object System.Text.UTF8Encoding $true))
            $file = Join-Path $base "agent.ps1"
            [System.IO.File]::WriteAllText($file, $source, (New-Object System.Text.UTF8Encoding $true))
            $shell = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
            $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\conhost.exe" `
                -Argument "--headless `"$shell`" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$file`" -Dir `"$dir`""
            $principal = New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$env:USERNAME" -LogonType Interactive -RunLevel Limited
            $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -Priority 4 -ExecutionTimeLimit ([TimeSpan]::Zero)
            Register-ScheduledTask -TaskName "vmtest-agent" -Action $action -Principal $principal -Settings $settings -Force | Out-Null
            Start-ScheduledTask -TaskName "vmtest-agent"
            $deadline = (Get-Date).AddSeconds(40)
            while ((Get-Date) -lt $deadline) {
                if (Test-Path (Join-Path $dir "pid")) { "agent=ready"; return }
                Start-Sleep -Milliseconds 100
            }
            "agent=not-ready"
        }
        $ready = [bool]($run.Output -contains "agent=ready")
    } catch {
        $ready = $false
    }
    Write-Timing -Kind guest -What $(if ($ready) { "agent start" } else { "fallback: the helper did not start" }) -Sec $clock.Elapsed.TotalSeconds -Lane agent
    if ($ready) {
        $script:Vm.Agent = @{ Dir = $dir }
    } else {
        $script:Vm.AgentFailedAt = Get-Date
    }
    $ready
}

# Ask the helper to end; remove its task. Stop-Guest does not need it (the
# guest goes off), but a run that keeps the guest running can.
function Stop-GuestAgent {
    if (-not $script:Vm.Agent) { return }
    $dir = $script:Vm.Agent.Dir
    $script:Vm.Agent = $null
    try {
        Invoke-InGuest -Reuse -Lane none -TimeoutSec 60 -ArgumentList $dir -ScriptBlock {
            param($dir)
            [System.IO.File]::WriteAllText((Join-Path $dir "stop"), "stop")
            $deadline = (Get-Date).AddSeconds(10)
            while ((Get-Date) -lt $deadline -and (Get-ScheduledTask -TaskName "vmtest-agent" -ErrorAction SilentlyContinue).State -eq "Running") {
                Start-Sleep -Milliseconds 200
            }
            Stop-ScheduledTask -TaskName "vmtest-agent" -ErrorAction SilentlyContinue
            Unregister-ScheduledTask -TaskName "vmtest-agent" -Confirm:$false -ErrorAction SilentlyContinue
        } | Out-Null
    } catch {
        # The guest is gone; so is the helper.
    }
}

# Run a script through the helper. Returns the result of Invoke-GuestScript,
# or $null when the script was not run and the caller should run it the old
# way: the helper is not there, never took the request, or could not start the
# script. A request the helper took is never run a second time.
function Invoke-GuestAgent {
    param(
        [Parameter(Mandatory)][string]$Script,
        [int]$TimeoutSec = 300,
        [switch]$InProcess
    )
    if (-not $script:Vm.Agent -and -not (Start-GuestAgent)) { return $null }
    $dir = $script:Vm.Agent.Dir
    $script:Vm.Sequence += 1
    $id = "vmtest-{0:d3}" -f $script:Vm.Sequence
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $kind = if ($InProcess) { "inproc" } else { "script" }
    $request = @{ kind = $kind; timeoutSec = $TimeoutSec } | ConvertTo-Json -Compress
    $body = if ($InProcess) { Get-GuestInProcBody $Script } else { Get-GuestScriptBody $Script }
    try {
        $run = Invoke-InGuest -Reuse -Lane none -TimeoutSec ($TimeoutSec + 90) -ArgumentList $dir, $id, $body, $request, $TimeoutSec -ScriptBlock {
            param($dir, $id, $body, $request, $timeout)
            $in = Join-Path $dir "in"
            $file = Join-Path $in "$id.ps1"
            $json = Join-Path $in "$id.json"
            $done = Join-Path $in "$id.done"
            $alive = Join-Path $dir "alive"
            # A call that is made again (a broken session is opened once more)
            # must not hand the helper the same request twice.
            $known = ($json, "$json.run", "$json.cancelled", $done | Where-Object { [System.IO.File]::Exists($_) })
            if (-not $known) {
                [System.IO.File]::WriteAllText($file, $body, (New-Object System.Text.UTF8Encoding $true))
                [System.IO.File]::WriteAllText("$json.tmp", $request)
                [System.IO.File]::Move("$json.tmp", $json)
            }
            $started = [DateTime]::UtcNow
            $deadline = $started.AddSeconds($timeout + 60)
            $checked = [System.Diagnostics.Stopwatch]::StartNew()
            $status = $null
            while ([DateTime]::UtcNow -lt $deadline) {
                if ([System.IO.File]::Exists($done)) { $status = "done"; break }
                if ($checked.ElapsedMilliseconds -ge 1000) {
                    $checked.Restart()
                    $silent = try { ([DateTime]::UtcNow - [System.IO.File]::GetLastWriteTimeUtc($alive)).TotalSeconds } catch { 999 }
                    $taken = [System.IO.File]::Exists("$json.run")
                    if (-not $taken -and $silent -gt 5) {
                        # Never taken, and the helper is quiet: cancel by rename. If
                        # that fails the helper took it just now; go on waiting.
                        try { [System.IO.File]::Move($json, "$json.cancelled"); $status = "cancelled"; break } catch { }
                    }
                    if ($taken -and $silent -gt 15) { $status = "lost"; break }
                }
                Start-Sleep -Milliseconds 20
            }
            if (-not $status) { $status = "timeout" }
            "__STATUS=$status"
            if ($status -eq "done") {
                $first = @([System.IO.File]::ReadAllLines($done))
                "__DONE=" + $first[0]
                if (Test-Path "$file.out") { Get-Content "$file.out" }
            }
            Remove-Item "$in\$id.*" -Force -ErrorAction SilentlyContinue
        }
    } catch {
        $run = $null
    }
    $lines = @($run.Output | ForEach-Object { "$_" })
    $status = ($lines | Where-Object { $_ -like "__STATUS=*" } | Select-Object -First 1)
    $finished = ($lines | Where-Object { $_ -like "__DONE=*" } | Select-Object -First 1)
    if ($status -eq "__STATUS=cancelled" -or ($finished -and $finished -like "__DONE=notstarted*")) {
        # The script never ran: the old way runs it, once.
        $why = if ($finished) { $finished.Substring(7) } else { "the helper did not take the request" }
        Write-Timing -Kind guest -What "fallback: $why" -Sec $clock.Elapsed.TotalSeconds -Lane agent
        if (-not $finished) { $script:Vm.Agent = $null }
        return $null
    }
    $text = @($lines | Where-Object { $_ -notlike "__STATUS=*" -and $_ -notlike "__DONE=*" })
    $result = ConvertTo-GuestScriptResult -Lines $text -Errors $(if ($run) { $run.Errors } else { "the call to the guest failed" })
    # A helper that lost a request, or had to stop a runspace, is gone or about
    # to be: the next call starts a new one.
    if ($status -eq "__STATUS=lost" -or ($InProcess -and $finished -like "__DONE=timeout")) { $script:Vm.Agent = $null }
    Write-Timing -Kind guest -What $id -Sec $clock.Elapsed.TotalSeconds -Lane $(if ($InProcess) { "inproc" } else { "script" }) -Exit $result.ExitCode
    $result
}

# What a guest script runs: the code, wrapped so that its output, its errors
# and the exit code it leaves land in "<file>.out", one line "__EXIT=<code>" last.
function Get-GuestScriptBody {
    param([Parameter(Mandatory)][string]$Script)
    @"
# This file runs with -ExecutionPolicy Bypass, which travels to every child
# process in this variable. Without it, what the code starts sees the policy
# the guest really has.
Remove-Item Env:PSExecutionPolicyPreference -ErrorAction SilentlyContinue
& {
`$ErrorActionPreference = 'Continue'
`$global:LASTEXITCODE = 0
try {
$Script
    `$__code = `$global:LASTEXITCODE
} catch {
    `$_ | Out-String | Write-Output
    `$__code = 997
}
Write-Output "__EXIT=`$__code"
} 2>&1 | ForEach-Object { "`$_" } | Out-File -FilePath "`$PSCommandPath.out" -Encoding utf8 -Width 8192
"@
}

# The same for the helper's in-process lane: no output file (the helper
# collects what the runspace writes), and nothing that relies on being a file.
function Get-GuestInProcBody {
    param([Parameter(Mandatory)][string]$Script)
    @"
`$ErrorActionPreference = 'Continue'
`$global:LASTEXITCODE = 0
& {
try {
$Script
    `$__code = `$global:LASTEXITCODE
} catch {
    `$_ | Out-String | Write-Output
    `$__code = 997
}
Write-Output "__EXIT=`$__code"
} 2>&1 | ForEach-Object { "`$_" }
"@
}

# The result of a guest script from the lines the guest sent back: the code
# after "__EXIT=" and the rest as output.
function ConvertTo-GuestScriptResult {
    param($Lines, $Errors)
    $code = $null
    $text = foreach ($line in $Lines) {
        if ("$line" -match '^__EXIT=(-?\d+)$') { $code = [int]$Matches[1] } else { "$line" }
    }
    [pscustomobject]@{
        ExitCode  = $code
        Output    = ($text -join "`n").Trim()
        Stderr    = (@($Errors) -join "`n").Trim()
        Completed = $null -ne $code
    }
}

# Run a guest script as a scheduled task of its own: a new conhost and
# powershell.exe each time, with the output polled every half second. This is
# how every script ran before the helper, and what -NoAgent and the fallback do.
function Invoke-GuestScriptByTask {
    param(
        [Parameter(Mandatory)][string]$Script,
        [int]$TimeoutSec = 300,
        [switch]$Background
    )
    $script:Vm.Sequence += 1
    $task = "vmtest-{0:d3}" -f $script:Vm.Sequence
    $callClock = [System.Diagnostics.Stopwatch]::StartNew()
    $file = Join-Path $script:Vm.GuestDir "$task.ps1"
    $body = Get-GuestScriptBody $Script
    $inBackground = [bool]$Background
    # The transport may share a session; a background script runs as a child of
    # it and so needs one of its own, with a fresh environment.
    $run = Invoke-InGuest -Reuse:(-not $inBackground) -TimeoutSec ($TimeoutSec + 60) -Lane none -ArgumentList $file, $body, $TimeoutSec, $inBackground, $task -ScriptBlock {
        param($file, $body, $timeout, $background, $task)
        $ErrorActionPreference = "Continue"
        New-Item -ItemType Directory -Force (Split-Path -Parent $file) | Out-Null
        [System.IO.File]::WriteAllText($file, $body, (New-Object System.Text.UTF8Encoding $true))
        $out = "$file.out"
        Remove-Item $out -Force -ErrorAction SilentlyContinue
        $shell = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
        if ($background) {
            & $shell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $file | Out-Null
        } else {
            # conhost --headless gives the console program no window, so nothing
            # flashes on the desktop and the program under test keeps the focus.
            $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\conhost.exe" `
                -Argument "--headless `"$shell`" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$file`""
            $principal = New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$env:USERNAME" -LogonType Interactive -RunLevel Limited
            $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -Priority 4 -ExecutionTimeLimit ([TimeSpan]::Zero)
            Register-ScheduledTask -TaskName $task -Action $action -Principal $principal -Settings $settings -Force | Out-Null
            Start-ScheduledTask -TaskName $task
            $deadline = (Get-Date).AddSeconds($timeout)
            $idle = 0
            while ((Get-Date) -lt $deadline) {
                Start-Sleep -Milliseconds 500
                if ((Test-Path $out) -and (Select-String -Path $out -Pattern '^__EXIT=' -Quiet)) { break }
                # A task that stopped without the last line has crashed or was closed.
                if ((Get-ScheduledTask -TaskName $task).State -eq "Running") { $idle = 0 } else { $idle += 1 }
                if ($idle -ge 20) { break }
            }
            Stop-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
            Unregister-ScheduledTask -TaskName $task -Confirm:$false -ErrorAction SilentlyContinue
        }
        if (Test-Path $out) { Get-Content $out }
    }
    $result = ConvertTo-GuestScriptResult -Lines $run.Output -Errors $run.Errors
    Write-Timing -Kind guest -What $task -Sec $callClock.Elapsed.TotalSeconds -Lane $(if ($inBackground) { "background" } else { "task" }) -Exit $result.ExitCode
    $result
}

# ------------------------------------------------------------ host memory
# Hyper-V takes a guest's whole startup memory when the guest starts, and
# refuses the start when the host cannot give it (0x800705AA, after about ten
# seconds, with nothing left behind). The host is somebody's working machine
# and is usually full, so Start-Guest makes the room itself, in the order of
# references\hyperv-notes.md ("Memory"). Nothing here closes a program and
# nothing asks anybody.
#   EmptyWorkingSet      https://learn.microsoft.com/windows/win32/api/psapi/nf-psapi-emptyworkingset
#   "available" memory   https://learn.microsoft.com/windows/win32/api/psapi/ns-psapi-performance_information
#   startup memory       https://learn.microsoft.com/windows-server/virtualization/hyper-v/dynamic-memory

# Never trimmed: Windows itself, the sound engine (a trim is heard), the virus
# scanner, and Hyper-V with its guests.
$script:HostMemoryLeave = "System", "Idle", "Registry", "Memory Compression", "Secure System", "smss", "csrss",
    "wininit", "winlogon", "services", "lsass", "dwm", "audiodg", "MsMpEng", "vmms", "vmcompute", "vmwp", "vmmem", "vmmemWSL"
# the program that the user works in, and the session that runs this
$script:HostMemoryLeave += "feathercode", "feathercode-tray", "claude"
# Wanted on top of the guest's memory before the first try, so that a start
# that would only just fit is not the first thing tried.
$script:HostMemoryReserveMb = 256

# What the host can hand out, in MB. Available is free, zeroed and standby
# pages: what Windows gives away without writing to disk first, and what a
# guest's start can use. Modified pages count only once they are written out.
function Get-HostMemory {
    try {
        $m = Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory -ErrorAction Stop
        [pscustomobject]@{
            AvailableMb   = [int]$m.AvailableMBytes
            FreeMb        = [int]($m.FreeAndZeroPageListBytes / 1MB)
            StandbyMb     = [int](($m.StandbyCacheCoreBytes + $m.StandbyCacheNormalPriorityBytes + $m.StandbyCacheReserveBytes) / 1MB)
            ModifiedMb    = [int]($m.ModifiedPageListBytes / 1MB)
            # What the programs were promised, against memory plus page file.
            CommitMb      = [int]($m.CommittedBytes / 1MB)
            CommitLimitMb = [int]($m.CommitLimit / 1MB)
        }
    } catch {
        # A host's performance counters can be broken. These are the same numbers.
        $os = Get-CimInstance Win32_OperatingSystem
        [pscustomobject]@{
            AvailableMb   = [int]($os.FreePhysicalMemory / 1KB)
            FreeMb = $null; StandbyMb = $null; ModifiedMb = $null
            CommitMb      = [int](($os.TotalVirtualMemorySize - $os.FreeVirtualMemory) / 1KB)
            CommitLimitMb = [int]($os.TotalVirtualMemorySize / 1KB)
        }
    }
}

# Who holds the memory, largest first: programs by the memory that is theirs
# alone (what closing one would give back; a working set says little after a
# trim), and the other running guests.
function Get-HostMemoryUser {
    param([int]$Top = 6)
    $own = if ($script:Vm) { $script:Vm.Name }
    $programs = Get-Process | Where-Object { $_.ProcessName -notin "System", "Idle", "Registry", "Memory Compression", "Secure System" } |
        Group-Object ProcessName | ForEach-Object {
            [pscustomobject]@{ Name = $_.Name; Count = $_.Count; Mb = [int](($_.Group | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB) }
        }
    # No Hyper-V, or no right to read it: then there is no guest to name.
    $guests = try {
        Get-VM -ErrorAction Stop | Where-Object { $_.State -eq "Running" -and $_.Name -ne $own } | ForEach-Object {
            [pscustomobject]@{ Name = "guest '$($_.Name)'"; Count = 1; Mb = [int]($_.MemoryAssigned / 1MB) }
        }
    } catch { @() }
    @($programs) + @($guests) | Sort-Object Mb -Descending | Select-Object -First $Top
}

function Initialize-HostMemory {
    if ("VmTest.HostMemory" -as [type]) { return }
    Add-Type -Namespace VmTest -Name HostMemory -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true)] public static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
[DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr handle);
[DllImport("psapi.dll", SetLastError = true)] public static extern bool EmptyWorkingSet(IntPtr process);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
'@
}

# Take the pages of the running programs out of their working sets. Nothing is
# closed and nothing is lost: Windows keeps the pages and gives them back when
# the program touches them, which makes that program slow for a moment. The
# gain is gone within minutes (half of it after ten, measured), so call this
# right before the memory is needed and not in a loop. Returns how many
# processes were trimmed and the available memory before and after.
function Clear-HostWorkingSet {
    param(
        # Smaller working sets stay: they give little.
        [int]$MinMb = 50,
        # Also trim the program whose window is in front. Without it that
        # program keeps its pages: somebody may be typing in it.
        [switch]$IncludeForeground,
        # Stop waiting once this much is available. 0: until the number stops rising.
        [int]$NeedMb = 0,
        [int]$SettleSec = 30
    )
    Initialize-HostMemory
    $leave = [System.Collections.Generic.HashSet[string]]::new([string[]]$script:HostMemoryLeave, [System.StringComparer]::OrdinalIgnoreCase)
    $front = $null
    if (-not $IncludeForeground) {
        # Reading which window is in front changes nothing on the screen.
        $frontId = [uint32]0
        [void][VmTest.HostMemory]::GetWindowThreadProcessId([VmTest.HostMemory]::GetForegroundWindow(), [ref]$frontId)
        $front = (Get-Process -Id $frontId -ErrorAction SilentlyContinue).ProcessName
        if ($front) { [void]$leave.Add($front) }
    }
    $before = (Get-HostMemory).AvailableMb
    $trimmed = 0
    foreach ($process in Get-Process) {
        if ($process.WorkingSet64 -lt $MinMb * 1MB -or $process.Id -eq $PID -or $leave.Contains($process.ProcessName)) { continue }
        # PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION. A protected
        # process, or one of another account, does not open: it is left.
        $handle = [VmTest.HostMemory]::OpenProcess(0x1100, $false, $process.Id)
        if ($handle -eq [IntPtr]::Zero) { continue }
        try {
            if ([VmTest.HostMemory]::EmptyWorkingSet($handle)) { $trimmed++ }
        } finally {
            [void][VmTest.HostMemory]::CloseHandle($handle)
        }
    }
    # Changed pages are written to the page file before they count as available.
    $deadline = (Get-Date).AddSeconds($SettleSec)
    $now = $before
    $best = $before
    $flat = 0
    while ($flat -lt 2 -and (Get-Date) -lt $deadline) {
        Start-Sleep -Seconds 2
        $now = (Get-HostMemory).AvailableMb
        if ($NeedMb -gt 0 -and $now -ge $NeedMb) { break }
        if ($now -gt $best + 50) { $best = $now; $flat = 0 } else { $flat++ }
    }
    [pscustomobject]@{ Trimmed = $trimmed; BeforeMb = $before; AfterMb = $now; Left = $front }
}

# Make room for -NeedMb and return what is available then. Nothing when it is
# there; else a trim that leaves the program in front alone; else a trim of
# that one too.
function Request-HostMemory {
    param([Parameter(Mandatory)][int]$NeedMb)
    $have = (Get-HostMemory).AvailableMb
    if ($have -ge $NeedMb) { return $have }
    Write-Information "memory: $have MB available, $NeedMb MB wanted; trimming working sets, the program in front left alone" -InformationAction Continue
    $have = (Clear-HostWorkingSet -NeedMb $NeedMb).AfterMb
    if ($have -ge $NeedMb) { return $have }
    Write-Information "memory: $have MB available; trimming the program in front too" -InformationAction Continue
    (Clear-HostWorkingSet -IncludeForeground -NeedMb $NeedMb).AfterMb
}

# The VM's memory settings in MB, read past the Hyper-V module: for some
# seconds after a checkpoint restore, Get-VMMemory still shows the values from
# before it. A restore brings the checkpoint's values back.
function Get-GuestMemory {
    $id = (Get-VM -Name $script:Vm.Name).Id
    $m = Get-CimInstance -Namespace $script:VirtualizationNamespace -ClassName Msvm_MemorySettingData -Filter "InstanceID like 'Microsoft:$id%'" |
        Select-Object -First 1
    if (-not $m) { throw "no memory settings found for the virtual machine '$($script:Vm.Name)'" }
    [pscustomobject]@{
        StartupMb = [int]$m.VirtualQuantity; MinimumMb = [int]$m.Reservation; MaximumMb = [long]$m.Limit
        Dynamic   = [bool]$m.DynamicMemoryEnabled
    }
}

# Set what the guest starts with; the VM must be off. With dynamic memory the
# guest may grow to -MaximumMb once it runs (0: the maximum the VM has); with
# fixed memory the startup is all it gets. Do it after Restore-Guest: a
# restore puts the checkpoint's values back.
function Set-GuestMemory {
    param([Parameter(Mandatory)][int]$StartupMb, [long]$MaximumMb = 0)
    $now = Get-GuestMemory
    if (-not $now.Dynamic) {
        Set-VMMemory -VMName $script:Vm.Name -StartupBytes ($StartupMb * 1MB)
        return
    }
    $maximum = [math]::Max($(if ($MaximumMb -gt 0) { $MaximumMb } else { $now.MaximumMb }), [long]$StartupMb)
    Set-VMMemory -VMName $script:Vm.Name -StartupBytes ($StartupMb * 1MB) `
        -MinimumBytes ([math]::Min($now.MinimumMb, $StartupMb) * 1MB) -MaximumBytes ($maximum * 1MB)
}

# ------------------------------------------------------------ power

# Wait until the guest user is logged in at the desktop and commands answer.
function Wait-Guest {
    param([int]$TimeoutSec = 900)
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if ((Get-VmState) -eq "Running") {
            try {
                $user = $script:Vm.User
                $run = Invoke-InGuest -TimeoutSec 60 -Attempts 1 -ArgumentList $user -ScriptBlock {
                    param($user)
                    $shell = Get-CimInstance Win32_Process -Filter "Name='explorer.exe'" |
                        Where-Object { (Invoke-CimMethod -InputObject $_ -MethodName GetOwner).User -eq $user }
                    if ($shell) { "desktop" }
                }
                if ($run.Output -contains "desktop") { return }
            } catch {
                # Windows is still starting.
            }
        }
        Start-Sleep -Seconds 5
    }
    throw "the guest did not reach a logged-in desktop within $TimeoutSec seconds"
}

function Wait-VmState {
    param(
        [Parameter(Mandatory)][string]$State,
        [int]$TimeoutSec = 300
    )
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if ((Get-VmState) -eq $State) { return $true }
        Start-Sleep -Seconds 2
    }
    $false
}

# Start the VM. When the host cannot give the guest its memory, make the room
# and try again, each step only when the one before did not do: trim working
# sets with the program in front left alone, trim that one too, start with
# less (down to -MinMemoryMb), and keep trying for -WaitMin minutes. Throws
# when all of that failed, and names who holds the memory. What happened is in
# $script:Vm.Memory (AskedMb, StartedMb, Tries) and in the run's output.
function Start-Guest {
    param(
        # Memory the guest starts with, in MB, and the most it may take from
        # the host. 0: what the VM has.
        [int]$MemoryMb = 0,
        # The least it may start with when the host stays short. 0: never
        # less than asked. A later call without it keeps the last value.
        [int]$MinMemoryMb = 0,
        # How long to keep trying at the end, for memory that a build or
        # another guest gives back by itself.
        [int]$WaitMin = 10
    )
    $script:Vm.Devices = $null
    Clear-GuestLinks
    $state = Get-VmState
    if ($state -eq "Running") { return }
    $name = $script:Vm.Name
    # Only a VM that is off takes new settings; a saved one starts with the
    # memory it was saved with.
    $off = $state -eq "Off"
    if ($off -and $MemoryMb -gt 0) { Set-GuestMemory -StartupMb $MemoryMb -MaximumMb $MemoryMb }
    $asked = (Get-GuestMemory).StartupMb
    if (-not $PSBoundParameters.ContainsKey("MinMemoryMb") -and $script:Vm.Memory) { $MinMemoryMb = $script:Vm.Memory.MinMb }
    $floor = if ($off -and $MinMemoryMb -gt 0 -and $MinMemoryMb -lt $asked) { $MinMemoryMb } else { $asked }
    $memory = @{ AskedMb = $asked; StartedMb = $null; MinMb = $MinMemoryMb; Tries = 0 }
    $script:Vm.Memory = $memory
    $reserve = $script:HostMemoryReserveMb
    $attempt = {
        param([int]$Mb)
        $memory.Tries++
        try {
            Start-VM -Name $name -ErrorAction Stop
            $memory.StartedMb = $Mb
            $true
        } catch {
            # Anything but "no memory" is not for this ladder.
            if ("$($_.Exception.Message)" -notmatch "0x800705AA|0x8007000E") { throw }
            Write-Information "memory: no start with $Mb MB ($((Get-HostMemory).AvailableMb) MB available afterwards)" -InformationAction Continue
            $false
        }
    }

    # 1. As asked; trimmed first when the host is short.
    Request-HostMemory -NeedMb ($asked + $reserve) | Out-Null
    if (& $attempt $asked) { return }
    # 2. The failed start made Windows free memory by itself, and the trim
    #    above may have left the program in front alone.
    Clear-HostWorkingSet -IncludeForeground -NeedMb ($asked + $reserve) | Out-Null
    if (& $attempt $asked) { return }
    # 3. A smaller guest. With dynamic memory it grows again once it runs.
    #    No trim here: everything was trimmed a moment ago.
    $sizes = @(for ($mb = $asked - 512; $mb -gt $floor; $mb -= 512) { $mb })
    if ($floor -lt $asked) { $sizes += $floor }
    foreach ($mb in $sizes) {
        Write-Information "memory: starting the guest with $mb MB, not $asked" -InformationAction Continue
        Set-GuestMemory -StartupMb $mb
        if (& $attempt $mb) { return }
    }
    # 4. Wait for memory that somebody else gives back.
    $deadline = (Get-Date).AddMinutes($WaitMin)
    while ((Get-Date) -lt $deadline) {
        Write-Information "memory: trying again every two minutes until $($deadline.ToString('HH:mm'))" -InformationAction Continue
        Start-Sleep -Seconds 120
        Request-HostMemory -NeedMb ($floor + $reserve) | Out-Null
        if (& $attempt $floor) { return }
    }
    # Leave the VM as it was asked for, not as the last try had it.
    if ($floor -lt $asked) { Set-GuestMemory -StartupMb $asked }
    $holders = (Get-HostMemoryUser | ForEach-Object { "$($_.Name) $($_.Mb) MB" }) -join ", "
    $tried = "trimming every working set, $(if ($floor -lt $asked) { "a guest of $floor MB instead of $asked, " })$($memory.Tries) tries, $WaitMin minutes of waiting"
    throw "the guest did not start: it needs $floor MB and the host has $((Get-HostMemory).AvailableMb) MB available after $tried. Holding the memory: $holders. End what this run started and no longer needs (its own builds, helpers, an app or a guest it left running) and call Start-Guest again; ask the user to close a program only when that did not do. Never close one of theirs."
}

# Ask Windows to shut down; pull the plug if it does not within the timeout.
function Stop-Guest {
    param([int]$TimeoutSec = 180)
    $script:Vm.Devices = $null
    Clear-GuestLinks
    if ((Get-VmState) -eq "Off") { return }
    try {
        Stop-VM -Name $script:Vm.Name -Force -AsJob | Out-Null
    } catch {
        # Falls through to the plug.
    }
    if (-not (Wait-VmState -State "Off" -TimeoutSec $TimeoutSec)) {
        Stop-VM -Name $script:Vm.Name -TurnOff -Force
        Wait-VmState -State "Off" -TimeoutSec 60 | Out-Null
    }
}

# Shut Windows down and start it again.
function Restart-Guest {
    Stop-Guest
    Start-Guest
}

# Put the VM back to the named checkpoint. A checkpoint taken while the VM
# was off leaves it off; Start-Guest then boots it.
function Restore-Guest {
    param([string]$Snapshot = "clean")
    $script:Vm.Devices = $null
    Clear-GuestLinks
    if ((Get-VmState) -ne "Off") {
        Stop-VM -Name $script:Vm.Name -TurnOff -Force
        Wait-VmState -State "Off" -TimeoutSec 60 | Out-Null
    }
    Restore-VMCheckpoint -VMName $script:Vm.Name -Name $Snapshot -Confirm:$false
}

# How busy the guest's processors are, in percent of all of them, averaged
# over the given time. Measured by the host, so it works when the guest is too
# busy to answer a command, which is exactly when the number matters.
function Get-GuestProcessorLoad {
    param([int]$Seconds = 10)
    $samples = Get-Counter '\Hyper-V Hypervisor Virtual Processor(*)\% Guest Run Time' -SampleInterval 1 -MaxSamples $Seconds
    $prefix = $script:Vm.Name.ToLowerInvariant() + ":"
    $values = @($samples | ForEach-Object { $_.CounterSamples } |
            Where-Object { $_.InstanceName.StartsWith($prefix) } | ForEach-Object { $_.CookedValue })
    if (-not $values.Count) { throw "the host has no processor counters for '$($script:Vm.Name)'; is it running?" }
    [math]::Round(($values | Measure-Object -Average).Average, 1)
}

# Wait until the guest's processors are quiet and return their load. Right
# after a start or an install Windows is busy by itself for a minute or two,
# and a measurement taken then says nothing about the program under test.
function Wait-GuestIdle {
    param([int]$BelowPercent = 20, [int]$TimeoutSec = 180)
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    do { $load = Get-GuestProcessorLoad -Seconds 5 } while ($load -ge $BelowPercent -and (Get-Date) -lt $deadline)
    $load
}
# ------------------------------------------------------------ screen, keys, mouse

function Get-VmDevices {
    if ($script:Vm.Devices) { return $script:Vm.Devices }
    $namespace = $script:VirtualizationNamespace
    $name = $script:Vm.Name -replace "'", "''"
    $system = Get-CimInstance -Namespace $namespace -ClassName Msvm_ComputerSystem -Filter "ElementName='$name'"
    if (-not $system) { throw "no virtual machine named '$($script:Vm.Name)'" }
    $script:Vm.Devices = @{
        System   = $system
        Settings = Get-CimAssociatedInstance -InputObject $system -ResultClassName Msvm_VirtualSystemSettingData -Association Msvm_SettingsDefineState
        Service  = Get-CimInstance -Namespace $namespace -ClassName Msvm_VirtualSystemManagementService
        Keyboard = Get-CimAssociatedInstance -InputObject $system -ResultClassName Msvm_Keyboard
        Mouse    = Get-CimAssociatedInstance -InputObject $system -ResultClassName Msvm_SyntheticMouse | Select-Object -First 1
    }
    $script:Vm.Devices
}

# Width and height of the guest's screen in pixels; null while the VM is off.
function Get-GuestScreenSize {
    $devices = Get-VmDevices
    $head = Get-CimInstance -Namespace $script:VirtualizationNamespace -ClassName Msvm_VideoHead -Filter "SystemName='$($devices.System.Name)'" |
        Select-Object -First 1
    if (-not $head -or -not $head.CurrentHorizontalResolution) { return $null }
    [pscustomobject]@{ Width = [int]$head.CurrentHorizontalResolution; Height = [int]$head.CurrentVerticalResolution }
}

# The guest's screen as raw pixels, two bytes each (RGB565), scaled to the
# given size. Null when the VM shows nothing.
function Get-GuestScreenBytes {
    param([Parameter(Mandatory)][int]$Width, [Parameter(Mandatory)][int]$Height)
    $devices = Get-VmDevices
    $answer = Invoke-CimMethod -InputObject $devices.Service -MethodName GetVirtualSystemThumbnailImage -Arguments @{
        TargetSystem = $devices.Settings
        WidthPixels  = [uint16]$Width
        HeightPixels = [uint16]$Height
    }
    if ($answer.ReturnValue -ne 0 -or -not $answer.ImageData) { return $null }
    $bytes = [byte[]]$answer.ImageData
    # The WMI layer puts the array's length in front of the pixels.
    $pixels = $Width * $Height * 2
    if ($bytes.Length -eq $pixels + 4) {
        $picture = [byte[]]::new($pixels)
        [Array]::Copy($bytes, 4, $picture, 0, $pixels)
        $bytes = $picture
    }
    , $bytes
}

# ------------------------------------------------------------ waiting on the screen
# What a program that has no log line to wait for shows on the screen is read
# from the host's thumbnail (480x270, as the film is), compared in C# that is
# compiled once. A region is given in thumbnail pixels: left, top, right,
# bottom. The recorder reads the same WMI service; the film must still hold
# about four frames a second after these run (check with ffprobe).
function Initialize-ScreenCompare {
    if ('VmTest.ScreenDiff' -as [type]) { return }
    Add-Type -Namespace VmTest -Name ScreenDiff -MemberDefinition @'
public static double Share(byte[] a, byte[] b, int width, int left, int top, int right, int bottom, int threshold) {
    long differing = 0;
    long area = (long)(right - left) * (bottom - top);
    if (area <= 0 || a == null || b == null || a.Length != b.Length) { return 1.0; }
    for (int y = top; y < bottom; y++) {
        for (int x = left; x < right; x++) {
            int i = (y * width + x) * 2;
            int p = a[i] | (a[i + 1] << 8);
            int q = b[i] | (b[i + 1] << 8);
            if (p == q) { continue; }
            int dr = Math.Abs(((p >> 11) & 31) - ((q >> 11) & 31)) << 3;
            int dg = Math.Abs(((p >> 5) & 63) - ((q >> 5) & 63)) << 2;
            int db = Math.Abs((p & 31) - (q & 31)) << 3;
            if (Math.Max(dr, Math.Max(dg, db)) > threshold) { differing++; }
        }
    }
    return (double)differing / area;
}
'@
}

$script:ThumbnailWidth = 480
$script:ThumbnailHeight = 270

# The screen as a small picture to compare; null when the VM shows nothing.
function Get-ScreenFrame {
    Get-GuestScreenBytes -Width $script:ThumbnailWidth -Height $script:ThumbnailHeight
}

# The share (0 to 1) of a region's pixels that differ clearly between two frames.
function Get-ScreenShare {
    param($A, $B, [int[]]$Region = @(0, 0, 480, 270))
    Initialize-ScreenCompare
    if (-not $A -or -not $B) { return 1.0 }
    [VmTest.ScreenDiff]::Share([byte[]]$A, [byte[]]$B, $script:ThumbnailWidth, $Region[0], $Region[1], $Region[2], $Region[3], 24)
}

# Share of a region that may differ between two frames and still count as the
# same picture. With a graphics card the backdrop drifts in a few percent of
# the pixels all the time (Vm.Gpu, set by Initialize-Vm's caller).
function Get-ScreenTolerance {
    param([double]$Tolerance = -1)
    if ($Tolerance -ge 0) { return $Tolerance }
    if ($script:Vm.Gpu) { 0.05 } else { 0.005 }
}

# Wait until the screen (or a region of it) has stood still for -QuietMs, and
# at least -MinSec has passed. $false at the deadline: the caller goes on, as it
# did after the fixed sleep this replaces.
function Wait-ScreenStill {
    param(
        [Parameter(Mandatory)][double]$TimeoutSec,
        [int]$QuietMs = 400,
        [double]$MinSec = 0,
        [int[]]$Region = @(0, 0, 480, 270),
        [double]$Tolerance = -1,
        [string]$What = "screen still",
        [switch]$PassThru
    )
    $tolerance = Get-ScreenTolerance $Tolerance
    $limit = $TimeoutSec * $script:Timing.Pace
    $floor = $MinSec * $script:Timing.Pace
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $previous = Get-ScreenFrame
    $lastChange = 0.0
    $met = $false
    while ($true) {
        Start-Sleep -Milliseconds 150
        $frame = Get-ScreenFrame
        $now = $clock.Elapsed.TotalSeconds
        if ((Get-ScreenShare $previous $frame $Region) -gt $tolerance) { $lastChange = $now }
        $previous = $frame
        if ($now -ge $floor -and ($now - $lastChange) * 1000 -ge $QuietMs) { $met = $true; break }
        if ($now -ge $limit) { break }
    }
    Write-Timing -Kind wait -What $What -Sec $clock.Elapsed.TotalSeconds -Deadline $limit -Met $met
    if ($PassThru) { $met }
}

# Wait until the screen (or a region) differs from -Since, a frame taken before
# the input (Get-ScreenFrame). $false at the deadline.
function Wait-ScreenChange {
    param(
        [Parameter(Mandatory)][double]$TimeoutSec,
        $Since,
        [int[]]$Region = @(0, 0, 480, 270),
        [double]$Tolerance = -1,
        [string]$What = "screen change",
        [switch]$PassThru
    )
    $tolerance = Get-ScreenTolerance $Tolerance
    $limit = $TimeoutSec * $script:Timing.Pace
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    if (-not $Since) { $Since = Get-ScreenFrame }
    $met = $false
    while ($true) {
        if ((Get-ScreenShare $Since (Get-ScreenFrame) $Region) -gt $tolerance) { $met = $true; break }
        if ($clock.Elapsed.TotalSeconds -ge $limit) { break }
        Start-Sleep -Milliseconds 150
    }
    Write-Timing -Kind wait -What $What -Sec $clock.Elapsed.TotalSeconds -Deadline $limit -Met $met
    if ($PassThru) { $met }
}

# What most waits after an input come to: the screen has reacted (the menu
# opened, the page changed) and stands still again. -TimeoutSec is what the
# fixed sleep it replaces was; at least 40 percent of it (and 0.5 s) always
# passes first, so that a reaction that has not begun yet is not mistaken for
# none, and the screen then has to stand still for -QuietMs. The deadline is
# the old time: at it the case goes on, as it did after the sleep.
function Wait-ScreenSettled {
    param(
        [Parameter(Mandatory)][double]$TimeoutSec,
        [double]$MinSec = -1,
        [int]$QuietMs = 600,
        [int[]]$Region = @(0, 0, 480, 270),
        [string]$What = ""
    )
    if (-not $What) { $What = "screen settled after input, line $((Get-PSCallStack)[1].ScriptLineNumber)" }
    if ($MinSec -lt 0) { $MinSec = [math]::Min($TimeoutSec, [math]::Max(0.5, 0.4 * $TimeoutSec)) }
    Wait-ScreenStill -TimeoutSec $TimeoutSec -MinSec $MinSec -QuietMs $QuietMs -Region $Region -What $What
}

# Wait until no process of these names runs in the guest, in one call with a
# loop of 200 ms inside it. Returns how many were left when it stopped (0: all
# gone), or $null when the guest did not answer: empty output is a failed
# probe, never "nothing is running".
function Wait-GuestProcessGone {
    param(
        [Parameter(Mandatory)][string[]]$Name,
        [Parameter(Mandatory)][double]$TimeoutSec,
        [string]$What = ""
    )
    if (-not $What) { $What = "processes gone: $($Name -join ', ')" }
    $limit = $TimeoutSec * $script:Timing.Pace
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $names = ($Name | ForEach-Object { "'$_'" }) -join ", "
    $run = Invoke-GuestScript -InProcess -TimeoutSec ([int]$limit + 30) -Script @"
`$deadline = (Get-Date).AddSeconds($limit)
do {
    `$left = @(Get-Process -Name $names -ErrorAction SilentlyContinue).Count
    if (`$left -eq 0) { break }
    Start-Sleep -Milliseconds 200
} while ((Get-Date) -lt `$deadline)
"left=`$left"
"@
    $left = if ($run.Output -match 'left=(\d+)') { [int]$Matches[1] } else { $null }
    Write-Timing -Kind wait -What $What -Sec $clock.Elapsed.TotalSeconds -Deadline $limit -Met ($left -eq 0)
    $left
}

# Save the guest's screen as a PNG at its own size. Colors come from the
# host as 16 bits per pixel, so smooth gradients show faint bands.
function Save-Screenshot {
    param([Parameter(Mandatory)][string]$Path)
    New-Item -ItemType Directory -Force (Split-Path -Parent $Path) | Out-Null
    $size = Get-GuestScreenSize
    if (-not $size) { throw "the guest shows no screen (state $(Get-VmState))" }
    $bytes = Get-GuestScreenBytes -Width $size.Width -Height $size.Height
    if (-not $bytes) { throw "the host returned no picture of the guest's screen" }
    Add-Type -AssemblyName System.Drawing
    $bitmap = [System.Drawing.Bitmap]::new($size.Width, $size.Height, [System.Drawing.Imaging.PixelFormat]::Format16bppRgb565)
    try {
        $area = [System.Drawing.Rectangle]::new(0, 0, $size.Width, $size.Height)
        $data = $bitmap.LockBits($area, [System.Drawing.Imaging.ImageLockMode]::WriteOnly, $bitmap.PixelFormat)
        $rowBytes = $size.Width * 2
        foreach ($row in 0..($size.Height - 1)) {
            [System.Runtime.InteropServices.Marshal]::Copy($bytes, $row * $rowBytes, [IntPtr]::Add($data.Scan0, $row * $data.Stride), $rowBytes)
        }
        $bitmap.UnlockBits($data)
        $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $bitmap.Dispose()
    }
    $Path
}

function Invoke-Device {
    param([string]$Device, [string]$Method, [hashtable]$Arguments = @{})
    $target = (Get-VmDevices)[$Device]
    if (-not $target) { throw "the VM has no $Device device; is it running?" }
    $answer = Invoke-CimMethod -InputObject $target -MethodName $Method -Arguments $Arguments
    if ($answer.ReturnValue -ne 0) { throw "$Device.$Method failed with $($answer.ReturnValue)" }
}

# Windows virtual-key codes. Letters and digits are their own character codes.
$script:KeyCodes = @{
    "backspace" = 0x08; "tab" = 0x09; "enter" = 0x0D; "shift" = 0x10; "ctrl" = 0x11; "alt" = 0x12
    "esc" = 0x1B; "space" = 0x20; "pgup" = 0x21; "pgdn" = 0x22; "end" = 0x23; "home" = 0x24
    "left" = 0x25; "up" = 0x26; "right" = 0x27; "down" = 0x28; "insert" = 0x2D; "delete" = 0x2E
    "win" = 0x5B; "quote" = 0xDE; "equal" = 0xBB; "f1" = 0x70; "f2" = 0x71; "f3" = 0x72; "f4" = 0x73; "f5" = 0x74; "f6" = 0x75
    "f7" = 0x76; "f8" = 0x77; "f9" = 0x78; "f10" = 0x79; "f11" = 0x7A; "f12" = 0x7B
    "equals" = 0xBB; "minus" = 0xBD; "backtick" = 0xC0; "menu" = 0x5D; "period" = 0xBE; "comma" = 0xBC; "semicolon" = 0xBA
    "add" = 0x6B; "subtract" = 0x6D
}

# Press keys on the guest's keyboard. Each argument is one key or a chord
# joined with "+": Send-Keys "ctrl+k", "down", "enter". A chord holds its keys
# down in order and releases them in reverse, as a hand does.
function Send-Keys {
    param(
        [Parameter(Mandatory, Position = 0)][string[]]$Keys,
        [int]$DelayMs = 150
    )
    foreach ($chord in $Keys) {
        $codes = foreach ($name in ($chord.ToLowerInvariant() -split "\+")) {
            if ($script:KeyCodes.ContainsKey($name)) { [uint32]$script:KeyCodes[$name] }
            elseif ($name -match '^[a-z0-9]$') { [uint32][char]$name.ToUpperInvariant() }
            else { throw "unknown key '$name'" }
        }
        $codes = @($codes)
        foreach ($code in $codes) { Invoke-Device Keyboard PressKey @{ KeyCode = $code }; Start-Sleep -Milliseconds 30 }
        [array]::Reverse($codes)
        foreach ($code in $codes) { Invoke-Device Keyboard ReleaseKey @{ KeyCode = $code }; Start-Sleep -Milliseconds 30 }
        Start-Sleep -Milliseconds $DelayMs
    }
}

# Type plain ASCII text on the guest's keyboard, one character at a time.
# Handed over as one string, or faster than this, the guest loses characters.
function Send-Text {
    param(
        [Parameter(Mandatory)][string]$Text,
        [int]$DelayMs = 60
    )
    foreach ($character in $Text.ToCharArray()) {
        Invoke-Device Keyboard TypeText @{ AsciiText = [string]$character }
        Start-Sleep -Milliseconds $DelayMs
    }
    Start-Sleep -Milliseconds 300
}

# Move the guest's pointer to a point of its screen, in pixels from the top left.
function Move-Pointer {
    param([Parameter(Mandatory)][int]$X, [Parameter(Mandatory)][int]$Y)
    Invoke-Device Mouse SetAbsolutePosition @{ HorizontalPosition = [int32]$X; VerticalPosition = [int32]$Y }
}

# Click at a point of the guest's screen. Read the point off a screenshot.
function Send-Click {
    param(
        [Parameter(Mandatory)][int]$X,
        [Parameter(Mandatory)][int]$Y,
        [ValidateSet("left", "right", "middle")][string]$Button = "left",
        [switch]$Double
    )
    $index = @{ left = 1; right = 2; middle = 3 }[$Button]
    Move-Pointer -X $X -Y $Y
    Start-Sleep -Milliseconds 150
    Invoke-Device Mouse ClickButton @{ ButtonIndex = [uint32]$index }
    if ($Double) {
        Start-Sleep -Milliseconds 80
        Invoke-Device Mouse ClickButton @{ ButtonIndex = [uint32]$index }
    }
    Start-Sleep -Milliseconds 300
}

# Press the left button at one point of the guest's screen, move and release it at another.
# A point outside the screen is taken as its edge.
function Send-Drag {
    param([Parameter(Mandatory)][int]$FromX, [Parameter(Mandatory)][int]$FromY, [Parameter(Mandatory)][int]$ToX, [Parameter(Mandatory)][int]$ToY)
    $size = Get-GuestScreenSize
    $ToX = [math]::Max(0, [math]::Min($ToX, $size.Width - 1))
    $ToY = [math]::Max(0, [math]::Min($ToY, $size.Height - 1))
    Move-Pointer -X $FromX -Y $FromY
    Start-Sleep -Milliseconds 200
    Invoke-Device Mouse SetButtonState @{ ButtonIndex = [uint32]1; IsDown = $true }
    try {
        # A program takes a drag from the moves between the two points.
        foreach ($step in 1..8) {
            Move-Pointer -X ([int]($FromX + ($ToX - $FromX) * $step / 8)) -Y ([int]($FromY + ($ToY - $FromY) * $step / 8))
            Start-Sleep -Milliseconds 60
        }
    } finally {
        Invoke-Device Mouse SetButtonState @{ ButtonIndex = [uint32]1; IsDown = $false }
    }
    Start-Sleep -Milliseconds 300
}

# Turn the mouse wheel; a positive number scrolls up.
function Send-Scroll {
    param([Parameter(Mandatory)][int]$Notches)
    Invoke-Device Mouse SetScrollPosition @{ ScrollPositionDelta = [int32]($Notches * 120) }
    Start-Sleep -Milliseconds 300
}

# ------------------------------------------------------------ Windows Update
# Windows version of the running guest as "build.revision", for example 26200.6584.
function Get-GuestBuild {
    $run = Invoke-InGuest -TimeoutSec 120 -ScriptBlock {
        $current = Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion"
        "$($current.CurrentBuild).$($current.UBR)"
    }
    "$($run.Output | Select-Object -Last 1)"
}

# Install the updates whose title matches the pattern in the running guest,
# through Windows Update, and return the log. The guest needs internet. The
# work is done by guest\update-windows.ps1 as a SYSTEM task; restart the
# guest afterwards. Takes from ten minutes to over an hour.
function Update-GuestWindows {
    param(
        # The monthly Windows update: "2026-11 Security Update (KB...)", earlier
        # "... Cumulative Update for Windows 11 ...". Not the .NET or Defender ones.
        [string]$Pattern = '^\d{4}-\d{2} (Security|Cumulative) Update',
        [int]$TimeoutMin = 120
    )
    $updateScript = Get-Content (Join-Path $PSScriptRoot "guest\update-windows.ps1") -Raw
    $log = Join-Path $script:Vm.GuestDir "update.log"
    $start = Invoke-InGuest -TimeoutSec 120 -ArgumentList $updateScript, $script:Vm.GuestDir, $Pattern, $log -ScriptBlock {
        param($updateScript, $directory, $pattern, $log)
        New-Item -ItemType Directory -Force $directory | Out-Null
        $file = Join-Path $directory "update-windows.ps1"
        [System.IO.File]::WriteAllText($file, $updateScript, (New-Object System.Text.UTF8Encoding $true))
        Remove-Item $log -Force -ErrorAction SilentlyContinue
        $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" `
            -Argument "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$file`" -Pattern `"$pattern`" -Log `"$log`""
        $principal = New-ScheduledTaskPrincipal -UserId "SYSTEM" -LogonType ServiceAccount -RunLevel Highest
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
        Register-ScheduledTask -TaskName "vmtest-update" -Action $action -Principal $principal -Settings $settings -Force | Out-Null
        Start-ScheduledTask -TaskName "vmtest-update"
        "started"
    }
    if ($start.Output -notcontains "started") { throw "could not start the update in the guest: $($start.Errors -join '; ')" }
    $deadline = (Get-Date).AddMinutes($TimeoutMin)
    $lines = @()
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Seconds 30
        try {
            $read = Invoke-InGuest -TimeoutSec 60 -Attempts 1 -ArgumentList $log -ScriptBlock { param($log) if (Test-Path $log) { Get-Content $log } }
            $lines = @($read.Output | ForEach-Object { "$_" })
        } catch {
            # The guest is busy installing; ask again.
        }
        if ($lines | Where-Object { $_ -match '^\S+ (DONE|FAILED)' }) { break }
    }
    Invoke-InGuest -TimeoutSec 60 -ScriptBlock { Unregister-ScheduledTask -TaskName "vmtest-update" -Confirm:$false -ErrorAction SilentlyContinue } | Out-Null
    $lines
}
# ------------------------------------------------------------ graphics card
# A guest normally has the "Microsoft Hyper-V Video" adapter only and draws
# everything on the processor. These helpers give it a share of the host's
# graphics card (GPU paravirtualization, the mechanism Windows Sandbox and
# WSL use). Microsoft documents GPU partitioning for Windows Server hosts and
# data-center cards; on a Windows 11 host with a desktop card it works when
# Get-VMHostPartitionableGpu lists the card, but it is not a supported setup.
#   https://learn.microsoft.com/windows-server/virtualization/hyper-v/gpu-partitioning
#   https://learn.microsoft.com/windows-hardware/drivers/display/gpu-paravirtualization

# Folder in the host's driver store that holds the driver of the first
# graphics card Hyper-V can share.
function Get-HostGpuDriverFolder {
    $gpu = Get-VMHostPartitionableGpu | Select-Object -First 1
    if (-not $gpu) { throw "this host has no graphics card that Hyper-V can share (Get-VMHostPartitionableGpu is empty)" }
    # \\?\PCI#VEN_...#4&22f77229&0&0008#{guid}\GPUPARAV  ->  PCI\VEN_...\4&22f77229&0&0008
    if ($gpu.Name -notmatch '^\\\\\?\\(.+?)#\{') { throw "cannot read a device id from '$($gpu.Name)'" }
    $device = $Matches[1] -replace '#', '\'
    $service = (Get-PnpDeviceProperty -InstanceId $device -KeyName DEVPKEY_Device_Service).Data
    $image = (Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Services\$service").ImagePath
    if ($image -notmatch '(?i)DriverStore\\FileRepository\\([^\\]+)\\') { throw "the driver of $device is not in the driver store: $image" }
    Join-Path $env:SystemRoot "System32\DriverStore\FileRepository\$($Matches[1])"
}

# Copy the host's graphics driver into the running guest. The guest loads its
# user-mode half from System32\HostDriverStore; Windows does not copy it there
# by itself. About 2 GB for an NVIDIA driver. Repeat after a driver update on
# the host: guest and host must hold the same version.
function Copy-GpuDriverToGuest {
    $folder = Get-HostGpuDriverFolder
    $name = Split-Path -Leaf $folder
    $package = Join-Path ([System.IO.Path]::GetTempPath()) "vmtest-gpu-$PID.zip"
    Remove-Item $package -Force -ErrorAction SilentlyContinue
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [System.IO.Compression.ZipFile]::Open($package, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        # Without the Linux libraries the driver carries for WSL.
        foreach ($file in Get-ChildItem $folder -Recurse -File | Where-Object { $_.Name -notmatch '\.so(\.|$)' }) {
            $entry = $file.FullName.Substring($folder.Length + 1) -replace '\\', '/'
            [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.FullName, $entry, [System.IO.Compression.CompressionLevel]::Fastest) | Out-Null
        }
    } finally {
        $archive.Dispose()
    }
    $session = New-GuestSession
    try {
        $guestPackage = "C:\vmtest-gpu.zip"
        Copy-Item -ToSession $session -Path $package -Destination $guestPackage -Force
        # The PowerShell Direct session is elevated, which System32 needs.
        Invoke-Command -Session $session -ArgumentList $guestPackage, $name -ScriptBlock {
            param($package, $name)
            $target = Join-Path $env:SystemRoot "System32\HostDriverStore\FileRepository\$name"
            if (Test-Path $target) { Remove-Item $target -Recurse -Force }
            New-Item -ItemType Directory -Force $target | Out-Null
            Add-Type -AssemblyName System.IO.Compression.FileSystem
            [System.IO.Compression.ZipFile]::ExtractToDirectory($package, $target)
            Remove-Item $package -Force
        }
    } finally {
        Remove-PSSession $session -ErrorAction SilentlyContinue
        Remove-Item $package -Force -ErrorAction SilentlyContinue
    }
    $name
}

# Attach a share of the host's graphics card to the VM, which must be off.
# The settings are those of Microsoft's GPU paravirtualization sample. A
# checkpoint does not keep the adapter, so call this after every Restore-Guest.
function Enable-GuestGpu {
    if ((Get-VmState) -ne "Off") { throw "turn the VM off before attaching the graphics card" }
    if (-not (Get-VMGpuPartitionAdapter -VMName $script:Vm.Name -ErrorAction SilentlyContinue)) {
        Add-VMGpuPartitionAdapter -VMName $script:Vm.Name
    }
    Set-VM -Name $script:Vm.Name -GuestControlledCacheTypes $true -LowMemoryMappedIoSpace 1GB -HighMemoryMappedIoSpace 16GB
}

function Disable-GuestGpu {
    if ((Get-VmState) -ne "Off") { throw "turn the VM off before removing the graphics card" }
    Get-VMGpuPartitionAdapter -VMName $script:Vm.Name -ErrorAction SilentlyContinue | Remove-VMGpuPartitionAdapter
}

# Whether the running guest holds the same graphics driver as the host. The
# driver's folder name changes with every driver version, so after a driver
# update on the host the guest's copy is stale and the card may not start
# there. provision-gpu.ps1 -Force copies the new one and retakes the checkpoint.
function Test-GuestGpuDriver {
    $expected = Split-Path -Leaf (Get-HostGpuDriverFolder)
    $run = Invoke-InGuest -TimeoutSec 120 -ScriptBlock {
        Get-ChildItem "$env:SystemRoot\System32\HostDriverStore\FileRepository" -Directory -ErrorAction SilentlyContinue | ForEach-Object { $_.Name }
    }
    $found = @($run.Output | ForEach-Object { "$_" })
    [pscustomobject]@{ Match = $found -contains $expected; HostDriver = $expected; GuestDrivers = $found }
}
# Whether the logged-in desktop has a screen. With a graphics card attached,
# Windows 11 builds 26100.4484 to 26100.7170 (and the same revisions of
# 26200) lose it: the session's display device is then "WinDisc", the host's
# screenshots stay on the boot logo, and nothing is drawn at all, which makes
# an idle-load measurement look perfect. Microsoft fixed it in KB5068861
# (revision 7171); Update-GuestWindows brings a guest past it.
function Test-GuestDisplay {
    $run = Invoke-GuestScript -TimeoutSec 120 -Script 'Add-Type -AssemblyName System.Windows.Forms; "device=" + [System.Windows.Forms.Screen]::PrimaryScreen.DeviceName'
    $run.Output -match 'device=\\\\\.\\DISPLAY'
}
# Display adapters as the guest sees them: name, driver version, and whether
# Windows started the device (problem code 0).
function Get-GuestDisplayAdapters {
    $run = Invoke-InGuest -TimeoutSec 120 -ScriptBlock {
        Get-CimInstance Win32_VideoController | ForEach-Object { "$($_.Name) | driver $($_.DriverVersion) | problem code $($_.ConfigManagerErrorCode)" }
    }
    $run.Output | ForEach-Object { "$_" }
}
# ------------------------------------------------------------ recording

function Find-Ffmpeg {
    $found = Get-Command ffmpeg -ErrorAction SilentlyContinue
    if ($found) { $found.Source } else { $null }
}

# Record the guest's screen to an MP4 file until Stop-Recording. Hyper-V has
# no recorder, so record.ps1 takes screenshots and hands them to ffmpeg.
# Returns false, and records nothing, when ffmpeg is not on PATH.
function Start-Recording {
    param(
        [Parameter(Mandatory)][string]$Path,
        [int]$Fps = 4,
        # Width of the film in pixels. A full-size picture takes the host over
        # half a second to hand over, one of 1280 pixels a fifth of a second.
        [int]$Width = 1280
    )
    $ffmpeg = Find-Ffmpeg
    if (-not $ffmpeg) {
        Write-Warning "ffmpeg is not on PATH; the screen is not recorded"
        return $false
    }
    New-Item -ItemType Directory -Force (Split-Path -Parent $Path) | Out-Null
    $stop = "$Path.stop"
    Remove-Item $stop, $Path, ([IO.Path]::ChangeExtension($Path, ".start.txt")) -Force -ErrorAction SilentlyContinue
    $arguments = "-NoProfile", "-File", (Join-Path $PSScriptRoot "record.ps1"),
        "-VmName", $script:Vm.Name, "-Path", $Path, "-StopFile", $stop, "-Fps", $Fps, "-Width", $Width, "-Ffmpeg", $ffmpeg
    $process = Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList ($arguments | ForEach-Object { if ("$_" -match '\s') { "`"$_`"" } else { "$_" } }) `
        -WindowStyle Hidden -PassThru
    $script:Vm.Recorder = @{ Process = $process; Stop = $stop }
    $script:Vm.RecStart = [DateTime]::UtcNow
    $true
}

function Stop-Recording {
    $recorder = $script:Vm.Recorder
    if (-not $recorder) { return }
    Set-Content -Path $recorder.Stop -Value "stop"
    if (-not $recorder.Process.WaitForExit(60000)) { $recorder.Process.Kill() }
    Remove-Item $recorder.Stop -Force -ErrorAction SilentlyContinue
    $script:Vm.Recorder = $null
}
