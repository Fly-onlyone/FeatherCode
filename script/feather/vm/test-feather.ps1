# Install the Feather installer into the Hyper-V test guest, use it the way a
# user would, uninstall it, and keep the evidence. The unfinished IDE is never
# installed or started on the host: this script only reads the installer there.
#   $env:FEATHER_VM_USER = '<guest account>'
#   pwsh script\feather\vm\test-feather.ps1 -Installer target\FeatherCode-x86_64.exe
#
# The groups T5 to T14 are in feature-groups.ps1, T15 to T60 in
# package-groups.ps1. Each installs the app when it is missing and starts it by
# itself, so each can be chosen alone, as -Only T9. The minutes are estimates for
# one run, on top of about 3.5 minutes for the restored guest with A1, C1b, E1 and
# PG1; a group stops starting new steps after its limit and calls the rest
# inconclusive. The app gives UI Automation its controls only when it is started
# with ZED_EXPERIMENTAL_A11Y=1, which Start-Feather sets.
#
# T15 to T30, one for each package, limit 8 min each after the install and git;
# the estimates are not yet measured:
#   T15  about 4 min: saving without Ctrl+S, a run saves first, Ctrl+F2, status
#        bar and tabs.
#   T16  about 5 min: the Commit window, a part of a file, .gitignore, amend,
#        Check TODO, Unshelve.
#   T17  about 4 min: Find and Replace in Files, the Find and Problems windows.
#   T18  about 4 min: the Conflicts dialog and the merge window.
#   T19  about 4.5 min: the Run window and test results, with a made-up cargo.
#   T20  about 5 min: HTTP history, cookies, cURL, generated requests, terminal
#        tabs, a restricted project.
#   T21  about 5 min: database tables, filter, edit, DDL, import. Needs the
#        host's Python.
#   T22  about 6 min: the main menu, push, the branches popup, Update Project,
#        reset and force push.
#   T23  about 4 min: the editor's menu, statements, column mode, templates.
#   T24  about 4 min: the Settings window, a color scheme, a shortcut, View Mode.
#   T25  about 5 min: the Project window, move, copy, delete, another project.
#   T26  about 5 min: Search Everywhere, recent files, bookmarks, a patch.
#   T27  about 5 min: message, drop, squash, undo, interactive rebase, stash.
#   T28  about 4.5 min: welcome screen, New Project, notifications, status bar.
#   T29  about 3 min: breakpoints and their dialog.
#   T30  about 4.5 min: agent sessions as tabs and their list, with the made-up
#        agent.
# T31 to T35, the second wave; their estimates are not measured either:
#   T31  limit 11: command line, Pause Output, stack trace, split, Modify options,
#        test export, history and import, with a made-up cargo.
#   T32  limit 10: tree view options, table updates, console parameters, Copy
#        Table, diagrams. Needs the host's Python.
#   T33  limit 10: completion in Windows PowerShell, the icons of an OpenAPI file.
#   T34  limit 10: Undock, Float, their sizes and places, Maximize Tool Window.
#   T35  limit 14: several rows and the shelf, Commit and Rebase, simple conflicts,
#        Update Project, worktree, remotes, patch, the log's view options.
# T36 to T40, for the packages after them; each limit 10, not measured:
#   T36  main toolbar and Customize Toolbar, navigation bar, project groups.
#   T37  delete in the Switcher, a color scheme of your own, an abbreviation, Undo
#        of a paste, a long file name.
#   T38  bookmarks and their lists, TODO filters, Search Everywhere to Find, recent
#        files over a restart, the usages before a delete.
#   T39  one log of three repositories: rows, the filter Paths, checkout in one and
#        in all.
#   T40  sessions of Claude Code started elsewhere, from made-up session files; one
#        is resumed with the made-up claude.
#   T41  editor tabs and the Project window in windows of their own.
#   T42  repairs a user notices: one file moved alone, names and size of popups,
#        the Project menu low in the window, the Debug window without a session.
#   T43  scheduled jobs of agents, with the made-up claude: the mark in the list,
#        the window closed while a job waits, the tray, the question of Exit.
#   T44  limit 6: no "Open Remote", an ssh address is refused in a sentence.
#   T45  limit 30: real language servers and debuggers for TypeScript, JSON, Python
#        and Rust. The guest needs the internet; Python and rustup come from
#        target\vm-cache, downloaded there on the first run.
# T46 to T50, what is new in 1.0.1; the minutes are not yet measured:
#   T46  zoom from 75 to 200 percent in every window and dialog. Run it again with
#        -Screen 1920x1080, where it looks at 100 and 200 percent. Also the keys of
#        the Background Image dialog and the questions about new and deleted files.
#   T47  the background image, and frame times with a 4K picture.
#   T48  settings search, a character the encoding lacks, status bar, Vim, sessions.
#   T49  the update helper with locked files and ended half way. Needs -UpdateFrom
#        with the installer of the version before.
#   T50  what later builds of 1.0.1 add: the menu View, languages, the bubble,
#        trailing spaces.
#   T51  the last repairs of 1.0.1; its zoom steps are for -Screen 1024x768.
#   T52  the candidate over the published version, and the way back: what stays. Needs
#        -UpdateFrom.
#   T53  the tray menu and Exit, the way back to a window that is behind, minimized
#        or hidden, a second start, notifications, continued sessions with and
#        without a job, Tab in the dialogs, the tray's settings and the zoom; its
#        zoom steps are for -Screen 1024x768.
#   T54  limit 26: a script starts sessions of the made-up claude with
#        "feathercode --new-session": behind the tab in use, in new worktrees, in a
#        folder that nobody trusted, and each error with its exit code.
#   T55  the toolbox without the worktrees of sessions and at every zoom, and Ctrl
#        with =, - and 0 in the editor, terminal, tool windows, a session, Settings.
#   T56  limit 34, not measured: the code tools of agents through the installed
#        program and the made-up claude, a second Windows account, and sessions
#        that are kept when the window closes. The real Claude Code is checked by
#        real-claude.ps1.
#   T57  limit 100, not measured: the code tools with rust-analyzer, vtsls,
#        basedpyright and ruff, and after a window with a kept session is closed. It
#        needs the internet, as T45, and waits 10 minutes for a server to end.
#   T58  limit 45, not measured: the pause of an agent at its usage limit, with the
#        made-up claude, and what Windows lists as the reason not to sleep.
#   T59  limit 35, not measured: one entry in the Start menu after a new installation
#        and after an update, the tray icon that comes back with Feather, and an
#        update that a restart of Windows finishes. Needs -UpdateFrom for the last two.
#   T60  limit 35, not measured: the priority of Feather after a minute in the
#        background with every core busy, windows that were minimized or closed while
#        the screens changed, and an update from an idle Feather. Run it with
#        -ScreenChanges and -UpdateFrom.
#   T62  limit 18, not measured: another project opened while the only window is
#        hidden with a working agent, by five ways, and from a window without a
#        project; each timed until its window is in front.
#   T63  limit 14, not measured, about 10: how fast a row of the tray window and of
#        the Project window lights up under the pointer, in numbers. Run it again
#        with -Gpu for a guest with the graphics card.
#   T64  limit 22, not measured: each way that closes a project on its agent, with
#        the made-up claude in a terminal and the made-up chat agent, working,
#        idle and kept.
#   T14  about 12 min, limit 17: a made-up claude (made-up-claude.ps1) in a
#        terminal tab: New Session in the toolbar, its states in the list at the
#        left, a closed tab, Alt+F4 while it works, the conversation continued, a
#        session of another project in the same window, and the question before
#        an ordinary command ends.
#   T13  about 8 min, limit 9: Alt+F4 while a made-up agent (made-up-agent.ps1)
#        works, asks or has left a command running, the status file and the tray,
#        the window shown again, and every process gone after a hard end.
#   T8   about 4.5 min, limit 5.5: Structure, TODO, Bookmarks, run configurations,
#        a Shell Script run, a file from a template, a scratch file. Holds the
#        silent install and the guest's git when it is the first group.
#   T5   about 1 min, limit 2: bracket and indentation colours, a light and
#        a contrast theme. Uses T8's app when it runs.
#   T9   about 4 min, limit 5.5: Commit window with two changelists, shelve and
#        Unshelve Silently, the Git log, Local History.
#   T10  under 1 min, limit 1.5: the New Session dialog. Uses T9's app.
#   T7   about 2.5 min, limit 3.5: Backup and Sync, the archive without secrets,
#        the JetBrains import.
#   T11  about 4.5 min, limit 6: an SQLite file in the Database window, a cell
#        edited and submitted, a console, the question before DELETE, a CSV
#        export, an open transaction, an unreachable server, and the log. The
#        host's Python makes the database and reads it back.
#   T12  about 3 min, limit 4: the HTTP client against a web server started in
#        the guest, with environments, scripts, a response file and the history.
#   T6   about 2 min, limit 2.5: the tray program, its memory and its popup.
#   T6.4 about 1.5 min, limit 2.5: the popup's installed version, published
#        builds (from GitHub) and projects.
# T14 to T50, T8, T5, T9 and T10 need git in the guest: -GitZip, else the MinGit zip in
# target\vm-cache, else the newest one is downloaded there before the guest
# starts.
#
# The guest account is not written into the repository (it is public): it comes
# from FEATHER_VM_USER and FEATHER_VM_PASSWORD. Leave the password variable
# unset for an account without one.
#
# Every run restores the checkpoint "Clean" (with -Gpu "Clean GPU"), and a
# second time for the update cases of -UpdateFrom. Results go
# to target\vm-reports\<date>[-gpu]\: screenshots\, recording\session.mp4,
# logs\results.json, logs\facts-*.json, logs\timing.md, logs\run.log and the
# app's own log. The script decides only what a program can decide; whether a
# page was drawn correctly is for whoever reads the screenshots.
param(
    # The setup program to test. Default: target\FeatherCode-x86_64.exe.
    [string]$Installer,
    # Give the guest a share of the host's graphics card.
    [switch]$Gpu,
    # Run only these cases (their IDs), after the usual setup of the guest. Most
    # cases build on the install and first-start cases before them. A step of a
    # group, as T46.3, runs with the group's setup and without its other steps.
    [string[]]$Only,
    # An older installer. After the normal cases, on a fresh checkpoint, cases
    # UP1 to UP10 install it and let the app update itself to the newest GitHub
    # release.
    [string]$UpdateFrom,
    # Leave these cases out (their IDs; wildcards allowed, as "PG*").
    [string[]]$Skip,
    [string]$VmName = "Tiny 11",
    [string]$Snapshot = "Clean",
    [string]$Report,
    # Memory the guest starts with, in MB. 0: what the checkpoint has.
    [int]$MemoryMb = 0,
    # When the host is short of memory, the guest may start with this little.
    [int]$MinMemoryMb = 2048,
    # Leave the VM running at the end, for a hunt by hand (hunt.ps1).
    [switch]$KeepRunning,
    # Multiplies every deadline and every Hold-For.
    [double]$Pace = 1.0,
    # The report folder of an earlier run, to compare the timing with.
    [string]$Previous,
    # Run every guest script as a scheduled task of its own, without the helper.
    [switch]$NoGuestAgent,
    # A MinGit zip for the guest, for the groups that need git.
    [string]$GitZip,
    # The size of the guest's screen, as "1920x1080". Default: what the VM has.
    [ValidatePattern('^\d+x\d+$')][string]$Screen,
    # Let the guest change the size of its own screen, which T60.2 and T60.4 need.
    [switch]$ScreenChanges
)
$ErrorActionPreference = "Stop"
# "pwsh -File ... -Only A1,C1" hands the list over as one text.
if ($Only) { $Only = @($Only | ForEach-Object { $_ -split "," } | ForEach-Object { $_.Trim() } | Where-Object { $_ }) }
if ($Skip) { $Skip = @($Skip | ForEach-Object { $_ -split "," } | ForEach-Object { $_.Trim() } | Where-Object { $_ }) }

$guestUser = $env:FEATHER_VM_USER
if (-not $guestUser) { throw "set FEATHER_VM_USER to the guest's account (and FEATHER_VM_PASSWORD, unless the account has none)" }
. (Join-Path $PSScriptRoot "Vm.ps1")
Initialize-Vm -Name $VmName -User $guestUser -Password "$env:FEATHER_VM_PASSWORD" -NoAgent:$NoGuestAgent
# Widens the screen compare's tolerance: with a graphics card the backdrop drifts.
$script:Vm.Gpu = [bool]$Gpu
if ($Gpu -and -not $PSBoundParameters.ContainsKey("Snapshot")) { $Snapshot = "Clean GPU" }
# The guest is shared with other projects, and a restore turns it off: a guest
# that is not off may be somebody else's run.
if ((Get-VmState) -ne "Off") {
    throw "the guest '$VmName' is $(Get-VmState), not Off; another run may be using it. If it is yours: Stop-VM -Name '$VmName' -Force"
}

# ---------------------------------------------------------------- settings
function New-AppSettings {
    param([string]$ProfileFolder, [string]$Name = "Feather")
    @{
        Name           = $Name
        Process        = "feathercode"
        Target         = "$ProfileFolder\AppData\Local\Programs\$Name"
        Log            = "$ProfileFolder\AppData\Local\FeatherCode\logs\FeatherCode.log"
        # A line is "<time> ERROR [module] message".
        ErrorPattern   = '^\S+ ERROR |panicked at|\bPANIC\b|Unhandled exception'
        # An INFO line of the start that the pattern's "PANIC" would take, and the terminal of a program
        # that has ended.
        # The guest has no cargo, so rust-analyzer finds no workspace, and package-version-server
        # does not start on a clean Windows, which lacks its runtime library.
        ExpectedErrors = @('panic handler registered', 'failed to resize alacritty pty: sending on a closed channel',
            'Language server rust-analyzer \(id \d+\) status update: Failed to (load workspaces|discover workspace)',
            'server package-version-server', 'language server "package-version-server"', 'cannot read LSP message headers',
            'Server reset connection for a request "initialize"',
            'The pipe is being closed\. \(os error 232\)')
    }
}
$guestHome = "C:\Users\$guestUser"
$app = New-AppSettings $guestHome

$root = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
if (-not $Installer) { $Installer = Join-Path $root "target\FeatherCode-x86_64.exe" }
if (-not (Test-Path $Installer -PathType Leaf)) { throw "no installer at $Installer" }
$Installer = (Resolve-Path $Installer).Path
$setupName = [IO.Path]::GetFileNameWithoutExtension($Installer)
if (-not $Report) {
    $folder = (Get-Date -Format "yyyy-MM-dd") + $(if ($Gpu) { "-gpu" })
    $Report = Join-Path $root "target\vm-reports\$folder"
}
$shots = Join-Path $Report "screenshots"
$logs = Join-Path $Report "logs"
New-Item -ItemType Directory -Force $shots, $logs, (Join-Path $Report "recording") | Out-Null
$Report = (Resolve-Path $Report).Path
# Evidence of an earlier run into the same folder would mix with this one's.
Get-ChildItem $shots -Filter "*.png" | Remove-Item -Force
Get-ChildItem $logs -Filter "facts-*.json" | Remove-Item -Force
Remove-Item (Join-Path $logs "timing.md") -Force -ErrorAction SilentlyContinue
Initialize-Timing -Path (Join-Path $logs "timing.jsonl") -Pace $Pace
Start-Transcript -Path (Join-Path $logs "run.log") -Force | Out-Null

# ---------------------------------------------------------------- harness
$results = [System.Collections.Generic.List[object]]::new()
$shotCount = 0

function Shot {
    param([string]$Name)
    $script:shotCount += 1
    $file = "{0:d2}-{1}.png" -f $script:shotCount, $Name
    Save-Screenshot (Join-Path $shots $file) | Out-Null
    $file
}

# "note" is for a case whose result only a reader of the screenshots can
# judge; "error" means the harness failed, which says nothing about the app.
function Add-Result {
    param(
        [string]$Id, [string]$Title, [string]$Expect,
        [ValidateSet("pass", "fail", "note", "error", "inconclusive")][string]$Status,
        [string]$Observed, [string[]]$Shots = @(), [string]$Output = ""
    )
    $results.Add([pscustomobject]@{
            id = $Id; title = $Title; expect = $Expect; status = $Status
            observed = $Observed; screenshots = $Shots; output = $Output
        })
    "{0,-5} {1,-4} {2}" -f $Status, $Id, $Observed
    Save-Results
}

function Save-Results {
    $file = Join-Path $logs "results.json"
    $results | ConvertTo-Json -Depth 5 | Set-Content "$file.tmp"
    Move-Item "$file.tmp" $file -Force
}

# True once P1 has found that the idle app keeps the guest too busy to answer.
$starved = $false
$script:errorMark = $null

# After every case: did the app log an error or crash while it ran?
function Add-ErrorCheck {
    param([string]$Id)
    if ($starved -or (Get-VmState) -ne "Running") { return }
    try {
        $probe = Get-GuestAppErrors -LogPath $app.Log -Pattern $app.ErrorPattern -ProcessName $app.Process `
            -Expected $app.ExpectedErrors -Mark $script:errorMark
    } catch {
        "probe ${Id}: the error check got no answer: $($_.Exception.Message)"
        return
    }
    $script:errorMark = $probe.Mark
    $lines = @($probe.Lines)
    # T29.4 starts the debugger without Node.js: the one line of that refusal is expected.
    if ($Id -eq "T29.4") {
        $refusal = $lines | Where-Object { $_ -match 'Node\.js was not found' } | Select-Object -First 1
        if ($refusal) { $lines = @($lines | Where-Object { $_ -ne $refusal }) }
    }
    if ($lines.Count) {
        Add-Result -Id "$Id-errors" -Title "Errors while $Id ran" -Expect "no new error line in the app's log, no crash entry in the event log" `
            -Status fail -Observed "$($lines.Count) new error lines or crash entries" -Output ($lines -join "`n")
    }
}

function Test-Case {
    param([string]$Id, [string]$Title, [string]$Expect, [scriptblock]$Body)
    if (-not (Test-Selected $Id)) { return }
    $first = $results.Count
    $began = Get-Date
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $script:Timing.Case = $Id
    try {
        & $Body
    } catch {
        $shot = try { Shot "$Id-error" } catch { $null }
        Add-Result -Id $Id -Title $Title -Expect $Expect -Status error `
            -Observed "the harness failed: $($_.Exception.Message)" -Shots @($shot | Where-Object { $_ })
    } finally {
        Add-ErrorCheck $Id
        $seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1)
        for ($i = $first; $i -lt $results.Count; $i++) {
            # A step of a group has written its own times.
            if ($results[$i].started) { continue }
            $results[$i] | Add-Member -NotePropertyName started -NotePropertyValue $began.ToString("o") -Force
            $results[$i] | Add-Member -NotePropertyName ended -NotePropertyValue (Get-Date).ToString("o") -Force
            $results[$i] | Add-Member -NotePropertyName seconds -NotePropertyValue $seconds -Force
        }
        if ($results.Count -gt $first) { Save-Results }
        Write-Timing -Kind case -What $Id -Sec $seconds
        $script:Timing.Case = ""
    }
}

# ---------------------------------------------------------------- guest probes
# Each throws or returns nothing on no answer: empty output is a failed probe,
# never "nothing is there".

function Get-Facts {
    param([string]$Name, [int]$TimeoutSec = 300)
    $code = @'
$target = '__TARGET__'
$system32 = Join-Path $env:WINDIR 'System32'
$userPath = @([Environment]::GetEnvironmentVariable('Path', 'User') -split ';' | Where-Object { $_ })
$shell = New-Object -ComObject WScript.Shell
$shortcuts = @(Get-ChildItem "$env:APPDATA\Microsoft\Windows\Start Menu\Programs" -Recurse -Filter '*.lnk' -ErrorAction SilentlyContinue |
        Where-Object { $_.BaseName -like 'Feather*' } | ForEach-Object { [ordered]@{ path = $_.FullName; target = $shell.CreateShortcut($_.FullName).TargetPath } })
$processes = @(Get-CimInstance Win32_Process | Where-Object { $_.Name -eq 'feathercode.exe' -or ($_.ExecutablePath -and $_.ExecutablePath.StartsWith($target + '\', [System.StringComparison]::OrdinalIgnoreCase)) } | ForEach-Object {
        $process = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue
        [ordered]@{ name = $_.Name; id = $_.ProcessId; path = $_.ExecutablePath
            main = ($_.ExecutablePath -eq "$target\feathercode.exe" -and "$($_.CommandLine)" -notmatch '--crash-handler')
            window = [bool]($process -and $process.MainWindowHandle -ne 0); title = "$($process.MainWindowTitle)" }
    })
$data = @("$env:LOCALAPPDATA\FeatherCode", "$env:APPDATA\FeatherCode" | Where-Object { Test-Path $_ } | ForEach-Object {
        $files = @(Get-ChildItem $_ -Recurse -File -Force -ErrorAction SilentlyContinue)
        '{0} ({1} files, {2:n1} MB)' -f $_, $files.Count, (($files | Measure-Object Length -Sum).Sum / 1MB)
    })
[ordered]@{
    build        = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion').CurrentBuild
    policy       = "$(Get-ExecutionPolicy)"
    smartScreen  = "$((Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer' -ErrorAction SilentlyContinue).SmartScreenEnabled)"
    git          = [bool](Get-Command git -ErrorAction SilentlyContinue)
    rustAnalyzer = [bool](Get-Command rust-analyzer -ErrorAction SilentlyContinue)
    adapters     = @(Get-CimInstance Win32_VideoController | ForEach-Object { $_.Name })
    missingDll   = @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll' | Where-Object { -not (Test-Path (Join-Path $system32 $_)) })
    files        = @(Get-ChildItem $target -Recurse -File -Force -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName.Substring($target.Length + 1) })
    targetExists = Test-Path $target
    onUserPath   = @($userPath | Where-Object { $_.TrimEnd('\') -eq "$target\bin" }).Count
    shortcuts    = $shortcuts
    uninstall    = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue | Get-ItemProperty |
            Where-Object { $_.DisplayName -like 'Feather*' } | ForEach-Object { "$($_.DisplayName) $($_.DisplayVersion)" })
    entries      = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' -ErrorAction SilentlyContinue | Get-ItemProperty |
            Where-Object { $_.DisplayName -like 'Feather*' } | ForEach-Object { [ordered]@{ name = "$($_.DisplayName)"; version = "$($_.DisplayVersion)"; publisher = "$($_.Publisher)" } })
    oldGroup     = Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Feather IDE"
    programs     = @('Feather', 'Feather IDE' | Where-Object { Test-Path "$env:LOCALAPPDATA\Programs\$_" })
    urlCommand   = "$((Get-ItemProperty 'HKCU:\Software\Classes\feathercode\shell\open\command' -ErrorAction SilentlyContinue).'(default)')"
    classes      = @(Get-ChildItem 'HKCU:\Software\Classes' -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like 'FeatherCode*' } | ForEach-Object { $_.PSChildName })
    appx         = @(Get-AppxPackage -Name 'FeatherCode*' -ErrorAction SilentlyContinue | ForEach-Object { $_.PackageFullName })
    processes    = $processes
    data         = $data
    consoles     = @(Get-Process cmd, powershell, conhost, OpenConsole, WindowsTerminal -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | ForEach-Object { $_.ProcessName })
    crashes      = @(Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'Application Error', 'Application Hang'; StartTime = (Get-Date).AddHours(-12) } -ErrorAction SilentlyContinue |
            Where-Object { $_.Message -match 'feathercode|auto_update_helper' } | Select-Object -First 10 | ForEach-Object { $_.TimeCreated.ToString('o') + ' ' + $_.Message.Substring(0, [Math]::Min(400, $_.Message.Length)) })
    dumps        = @(Get-ChildItem "$env:LOCALAPPDATA\FeatherCode\logs" -Filter '*.dmp' -ErrorAction SilentlyContinue | ForEach-Object { $_.Name })
} | ConvertTo-Json -Depth 5
'@.Replace('__TARGET__', $app.Target)
    $run = Invoke-GuestScript -TimeoutSec $TimeoutSec -Script $code
    Set-Content (Join-Path $logs "facts-$Name.json") $run.Output
    if (-not $run.Completed -or -not $run.Output.Trim()) { throw "the guest gave no facts for '$Name': $($run.Stderr)" }
    $run.Output | ConvertFrom-Json
}

function Get-GuestText {
    param([string]$Path)
    # In short lines: a script that runs as a task writes its output through
    # Out-File, which breaks a long line.
    $code = @'
$data = ''
if (Test-Path -LiteralPath '__PATH__') {
    $stream = [IO.File]::Open('__PATH__', 'Open', 'Read', 'ReadWrite, Delete')
    try { $copy = New-Object IO.MemoryStream; $stream.CopyTo($copy); $data = [Convert]::ToBase64String($copy.ToArray()) } finally { $stream.Dispose() }
}
for ($at = 0; $at -lt $data.Length; $at += 4000) { 'data=' + $data.Substring($at, [Math]::Min(4000, $data.Length - $at)) }
'done'
'@.Replace('__PATH__', $Path)
    $run = Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $code
    if ($run.Output -notmatch '(?m)^done') { throw "the guest did not give the file ${Path}: $($run.Output) $($run.Stderr)" }
    $data = @($run.Output -split "`r?`n" | Where-Object { $_ -like "data=*" } | ForEach-Object { $_.Substring(5) }) -join ""
    [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($data))
}

# The titles of the app's visible top-level windows. The settings window is a
# second window of the same process, which MainWindowTitle cannot show.
function Get-AppWindows {
    $code = @'
if (-not ('VmTest.Titles' -as [type])) {
Add-Type -Namespace VmTest -Name Titles -MemberDefinition '
[StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
public delegate bool Each(IntPtr window, IntPtr data);
[DllImport("user32.dll")] public static extern bool EnumWindows(Each each, IntPtr data);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr window, System.Text.StringBuilder text, int count);
public static System.Collections.Generic.List<string> Of(int process) {
    var found = new System.Collections.Generic.List<string>();
    EnumWindows(delegate(IntPtr window, IntPtr data) {
        uint owner;
        GetWindowThreadProcessId(window, out owner);
        Rect rect;
        if (owner == (uint)process && IsWindowVisible(window) && GetWindowRect(window, out rect) && (rect.Right - rect.Left) > 200 && (rect.Bottom - rect.Top) > 150) {
            var text = new System.Text.StringBuilder(512);
            GetWindowText(window, text, 512);
            found.Add(text.ToString());
        }
        return true;
    }, IntPtr.Zero);
    return found;
}'
}
foreach ($process in @(Get-Process feathercode -ErrorAction SilentlyContinue)) { [VmTest.Titles]::Of($process.Id) | ForEach-Object { "window=$_" } }
"done"
'@
    $run = Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $code
    if ($run.Output -notmatch '(?m)^done') { throw "the guest did not list the app's windows: $($run.Output) $($run.Stderr)" }
    @($run.Output -split "`r?`n" | Where-Object { $_ -like "window=*" } | ForEach-Object { $_.Substring(7) })
}

# The name of the setup process that shows a window, or nothing.
function Find-SetupWindow {
    $code = $script:GuestTypes + "`n" + @'
foreach ($process in @(Get-Process -Name '__SETUP__', '__SETUP__.tmp' -ErrorAction SilentlyContinue)) {
    if ([VmTest.Windows]::Largest($process.Id) -ne [IntPtr]::Zero) { "window=$($process.ProcessName)" }
}
'@.Replace('__SETUP__', $setupName)
    $run = Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $code
    if ($run.Output -match '(?m)^window=(.+?)\s*$') { $Matches[1] }
}

# Press a control of the SmartScreen window by its name. False when UI
# Automation cannot find or press it.
function Invoke-GuestControl {
    param([string]$Name)
    $code = @'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$byName = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, '__NAME__')
foreach ($window in [System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
    $element = $window.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $byName)
    if ($element) {
        $element.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        'pressed=yes'
        break
    }
}
'@.Replace('__NAME__', $Name)
    (Invoke-GuestScript -TimeoutSec 60 -Script $code).Output -match 'pressed=yes'
}

# "More info", then "Run anyway", as a user does, both found by name. Where that
# gets nowhere, C1 ends SmartScreen instead. Returns the screenshot that shows the
# expanded window.
function Skip-SmartScreen {
    $before = Get-ScreenFrame
    if (-not (Invoke-GuestControl "More info")) { Write-Host "SmartScreen has no 'More info' for UI Automation" }
    Wait-ScreenChange -TimeoutSec 5 -Since $before -What "SmartScreen shows more"
    Wait-ScreenSettled -TimeoutSec 3 -What "SmartScreen's details are drawn"
    Shot "smartscreen-more-info"
    if (-not (Invoke-GuestControl "Run anyway")) { Write-Host "SmartScreen has no 'Run anyway' for UI Automation" }
}

# Give the wizard the focus, press the keys, and see that -Advance, the last
# key, changed the wizard's window.
function Send-WizardKeys {
    param([string]$Process, [string[]]$Keys = @(), [string]$Advance)
    $window = Show-GuestWindow -ProcessName $Process
    if ($Keys) { Send-Keys $Keys }
    Wait-ScreenSettled -TimeoutSec 3 -What "the wizard has the focus"
    # Only the window's own pixels: the desktop around it may drift.
    $size = Get-GuestScreenSize
    $region = @(
        [int][math]::Max(0, $window.Left * 480 / $size.Width)
        [int][math]::Max(0, $window.Top * 270 / $size.Height)
        [int][math]::Min(480, $window.Right * 480 / $size.Width)
        [int][math]::Min(270, $window.Bottom * 270 / $size.Height)
    )
    $before = Get-ScreenFrame
    Send-Keys $Advance
    Wait-ScreenChange -TimeoutSec 10 -Since $before -Region $region -Tolerance 0.002 -What "the wizard's page changes" -PassThru
}

# Run the setup program or the uninstaller without its windows and wait for it.
function Invoke-GuestSetup {
    param([string]$Exe, [string]$LogName)
    $code = @'
Unblock-File -LiteralPath '__EXE__' -ErrorAction SilentlyContinue
# Not -Wait: it waits for the children too, and the setup starts the tray again.
$process = Start-Process -FilePath '__EXE__' -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/LOG=C:\vmtest\__LOG__.log' -PassThru
$null = $process.Handle
if ($process.WaitForExit(300000)) { "setup exit: $($process.ExitCode)" } else { 'the setup still runs after 300 s' }
'@.Replace('__EXE__', $Exe).Replace('__LOG__', $LogName)
    Invoke-GuestScript -TimeoutSec 600 -Script $code
}

# $script:startText says how long the window took, for the case's result: a slow
# first start is a finding about the app.
function Start-FromStartMenu {
    Send-Keys "win"
    Wait-ScreenSettled -TimeoutSec 4 -MinSec 1 -What "the Start menu opens"
    Send-Text $app.Name
    Wait-ScreenSettled -TimeoutSec 6 -MinSec 2 -QuietMs 800 -What "the Start menu lists the app"
    $found = Shot "start-menu-search"
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    Send-Keys "enter"
    # Not a change of the screen: the caret blinking in the Start menu is one.
    $script:startAnswered = $false
    $script:startSeen = [bool](Wait-Until -What "a window of the app's process after Enter" -TimeoutSec 90 -IntervalMs 500 {
            try {
                $count = @(Get-AppWindows).Count
                $script:startAnswered = $true
                $count
            } catch {
                Write-Host "the window query got no answer: $($_.Exception.Message)"
            }
        })
    $seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1)
    $script:startText = if ($script:startSeen) { "window $seconds s after Enter" }
    elseif ($script:startAnswered) { "no window of the app $seconds s after Enter" }
    else { "the guest answered no window query for $seconds s after Enter" }
    Wait-ScreenStill -TimeoutSec 20 -MinSec 1 -QuietMs 1500 -What "the app's page is drawn (the screen stands still)"
    $found
}

# A second start of the program with paths hands them to the running window, as
# "Open with" in Explorer does.
function Open-InApp {
    param([string[]]$Path)
    Start-GuestExe -Exe "$($app.Target)\feathercode.exe" -Arguments $Path
    Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the app has opened the path"
}

function Close-AppByKeyboard {
    $before = Get-ScreenFrame
    Send-Keys "alt+f4"
    Wait-ScreenChange -TimeoutSec 5 -Since $before -What "the app's window closes"
    Wait-Guest -TimeoutSec 300
}

function Stop-App {
    Invoke-GuestScript -Script "Get-Process '$($app.Process)' -ErrorAction SilentlyContinue | Stop-Process -Force" | Out-Null
    [void](Wait-GuestProcessGone -Name $app.Process -TimeoutSec 5 -What "the app's processes end")
}

. (Join-Path $PSScriptRoot "feature-groups.ps1")
. (Join-Path $PSScriptRoot "package-groups.ps1")

# ---------------------------------------------------------------- A, host
Test-Case "A1" "The installer file" "a Feather setup program; README: unsigned unless a certificate is configured" {
    $file = Get-Item $Installer
    $version = $file.VersionInfo
    $signature = (Get-AuthenticodeSignature $Installer).Status
    $attestation = "gh is not installed on the host"
    if (Get-Command gh -ErrorAction SilentlyContinue) {
        # The check README gives for a download. A local build has no attestation.
        $attestation = (& gh attestation verify $Installer --repo Fly-onlyone/FeatherCode 2>&1 | Out-String).Trim()
        $attestation = "exit $LASTEXITCODE`n$attestation"
        $global:LASTEXITCODE = 0
    }
    $ok = "$($version.ProductName)".Trim() -eq "Feather" -and $file.Length -gt 10MB
    Add-Result -Id "A1" -Title "The installer file" -Expect "a Feather setup program; README: unsigned unless a certificate is configured" `
        -Status $(if ($ok) { "pass" } else { "fail" }) -Output "gh attestation verify: $attestation" `
        -Observed "$($file.Name), $([math]::Round($file.Length / 1MB, 1)) MB, product '$("$($version.ProductName)".Trim())' $("$($version.ProductVersion)".Trim()), signature $signature, SHA256 $((Get-FileHash $Installer).Hash)"
}

# ---------------------------------------------------------------- update, host
# The app's update feed is the repository's GitHub releases, so the update cases
# need a published release newer than the older installer. Asked of GitHub from
# the host, so that a missing release is not read as a broken updater.
function Find-NewerRelease {
    param([semver]$Than)
    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { return @{ Why = "gh is not installed, so GitHub could not be asked" } }
    $listed = & gh release list --repo Fly-onlyone/FeatherCode --limit 100 --json "tagName,isDraft" 2>&1 | Out-String
    if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; return @{ Why = "gh release list failed: $($listed.Trim())" } }
    $newer = @($listed | ConvertFrom-Json | Where-Object { -not $_.isDraft } | ForEach-Object {
            $version = $null
            if ([semver]::TryParse($_.tagName.TrimStart('v', 'V'), [ref]$version) -and $version -gt $Than) { @{ Tag = $_.tagName; Version = $version } }
        } | Sort-Object { $_.Version } -Descending)
    # The newest one that carries an installer, as the app picks it.
    foreach ($release in $newer) {
        $assets = & gh release view $release.Tag --repo Fly-onlyone/FeatherCode --json assets --jq '.assets[].name' 2>&1
        if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; return @{ Why = "gh release view $($release.Tag) failed: $assets" } }
        if ($assets | Where-Object { $_ -match '^feathercode.*\.exe$' -and $_ -notmatch 'arm64|aarch64' }) { return $release }
    }
    @{ Why = "no newer release published" }
}

$updateCases = [ordered]@{
    UP1  = "Install the older version", "it installs under the old names"
    UP2  = "Older version starts from its shortcut", "a window opens and reports the older version"
    UP3  = "The update is downloaded and staged", "the log shows the check and the download, the new setup has run, no failure"
    UP4  = "Restarting applies the update", "'workspace: reload' (the 'Restart to Update' button) replaces the program and starts it again"
    UP5  = "The new version runs", "feathercode --version and the program's version resource name the new release"
    UP6  = "One uninstall entry", "exactly one, named Feather, publisher Fly, at the new version"
    UP7  = "Start menu shortcut renamed", "the Feather IDE shortcut and group are gone; a Feather shortcut starts the app"
    UP8  = "Install folder", "the old folder is kept, with no temporary or stale files"
    UP9  = "User data survived", "the settings and the open file from before the update are still there"
    UP10 = "No updater error or crash", "no error from the updater in either log, no crash in the event log"
}
$updateRelease = $null
if ($UpdateFrom) {
    if (-not (Test-Path $UpdateFrom -PathType Leaf)) { throw "no older installer at $UpdateFrom" }
    $UpdateFrom = (Resolve-Path $UpdateFrom).Path
    $oldVersion = [semver]"$((Get-Item $UpdateFrom).VersionInfo.ProductVersion)".Trim()
    $updateRelease = Find-NewerRelease -Than $oldVersion
    if ($updateRelease.Why) {
        foreach ($id in $updateCases.Keys) {
            Test-Case $id $updateCases[$id][0] $updateCases[$id][1] {
                Add-Result -Id $id -Title $updateCases[$id][0] -Expect $updateCases[$id][1] -Status inconclusive `
                    -Observed "inconclusive: $($updateRelease.Why) (older installer: $oldVersion)"
            }
        }
        $updateRelease = $null
    }
}

# ---------------------------------------------------------------- guest up
# Restore the checkpoint and wait for the desktop.
function Start-FreshGuest {
    "restoring checkpoint '$Snapshot'"
    Measure-Step "restore checkpoint" { Restore-Guest -Snapshot $Snapshot }
    if ($Screen) {
        $width, $height = $Screen -split "x"
        Set-VMVideo -VMName $VmName -ResolutionType Single -HorizontalResolution $width -VerticalResolution $height
    }
    if ($ScreenChanges) {
        $video = Get-VMVideo -VMName $VmName
        Set-VMVideo -VMName $VmName -ResolutionType Maximum -HorizontalResolution $video.HorizontalResolution -VerticalResolution $video.VerticalResolution
    }
    # A checkpoint does not keep the card, so it is attached after every restore.
    # A restore without -Gpu leaves none attached.
    if ($Gpu) { Enable-GuestGpu }
    Measure-Step "start guest and wait for the desktop" {
        Start-Guest -MemoryMb $MemoryMb -MinMemoryMb $MinMemoryMb
        Wait-Guest -TimeoutSec 900
    }
    $memory = $script:Vm.Memory
    "guest memory: $($memory.StartedMb) MB at the start, $($memory.Tries) tries"
    if ($memory.StartedMb -lt $memory.AskedMb) {
        Add-Result -Id "M0" -Title "Guest memory" -Expect "the guest starts with $($memory.AskedMb) MB" -Status note `
            -Observed "the host was short of memory: the guest started with $($memory.StartedMb) MB; a slow step of this run may come from that"
    }
    if ($Gpu) {
        $driver = Measure-Step "check the graphics driver" { Test-GuestGpuDriver }
        if (-not $driver.Match) { throw "the checkpoint '$Snapshot' holds the graphics driver '$($driver.GuestDrivers -join ', ')' and the host now has '$($driver.HostDriver)'; the checkpoint has to be retaken, which is the owner's decision" }
        if (-not (Measure-Step "check the guest's display" { Test-GuestDisplay })) { throw "the guest's desktop has no screen with the graphics card attached; see Test-GuestDisplay in Vm.ps1" }
    }
    $profileRun = Invoke-GuestScript -TimeoutSec 120 -Script '$env:USERPROFILE'
    if (-not $profileRun.Output.Trim()) { throw "the guest did not give the account's profile folder: $($profileRun.Stderr)" }
    $script:guestHome = $profileRun.Output.Trim()
    Measure-Step "wait for the guest to be quiet" {
        $quiet = Wait-GuestIdle -BelowPercent 20 -TimeoutSec (30 * $Pace)
        Write-Timing -Kind wait -What "the guest's processors are quiet before the film" -Sec 0 -Deadline (30 * $Pace) -Met ($quiet -lt 20)
    }
}

# Keep the guest's logs: the next restore throws them away.
function Copy-GuestLogs {
    param([string]$Destination)
    if ((Get-VmState) -ne "Running") { return }
    New-Item -ItemType Directory -Force $Destination | Out-Null
    # The running app holds its log open, which Copy-Item cannot read past.
    try {
        $text = Get-GuestText $app.Log
        if ($text) { Set-Content (Join-Path $Destination (Split-Path -Leaf $app.Log)) $text -NoNewline }
        else { "not copied from the guest: $($app.Log) is absent or empty" }
    } catch { "not copied from the guest: $($app.Log): $($_.Exception.Message)" }
    foreach ($guestFile in "C:\vmtest\setup-*.log", "C:\vmtest\uninstall*.log", "$($app.Target)\tools\auto_update_helper.log") {
        try { Copy-FromGuest -GuestPath $guestFile -Destination $Destination } catch { "not copied from the guest: ${guestFile}: $($_.Exception.Message)" }
    }
}

# What the updater has got to, read in one call.
function Get-UpdateState {
    $code = @'
$target = '__TARGET__'
$flag = "$target\updates\versions.txt"
if (Test-Path $flag) { "staged=$(@(Get-Content $flag | Where-Object { $_.Trim() })[-1])" }
$updaters = @(Get-CimInstance Win32_Process | Where-Object { $_.Name -eq 'auto_update_helper.exe' -or ($_.ExecutablePath -and $_.ExecutablePath.StartsWith("$target\updates\", [System.StringComparison]::OrdinalIgnoreCase)) })
"updaters=$($updaters.Count)"
Get-CimInstance Win32_Process -Filter "Name='feathercode.exe'" | Where-Object { $_.ExecutablePath -eq "$target\feathercode.exe" -and "$($_.CommandLine)" -notmatch '--crash-handler' } | ForEach-Object { "main=$($_.ProcessId)" }
"done"
'@.Replace('__TARGET__', $app.Target)
    $run = Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $code
    if ($run.Output -notmatch '(?m)^done') { throw "the guest did not give the updater's state: $($run.Output) $($run.Stderr)" }
    [pscustomobject]@{
        Staged   = if ($run.Output -match '(?m)^staged=(\S+)') { $Matches[1] } else { "" }
        Updaters = if ($run.Output -match '(?m)^updaters=(\d+)') { [int]$Matches[1] } else { 0 }
        Main     = @([regex]::Matches($run.Output, '(?m)^main=(\d+)') | ForEach-Object { [int]$_.Groups[1].Value })
    }
}

# Alt+F4 on every window, then wait for the processes to end.
function Close-AllWindows {
    for ($attempt = 0; $attempt -lt 5 -and @(Get-AppWindows).Count; $attempt++) {
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Close-AppByKeyboard
    }
    [void](Wait-GuestProcessGone -Name $app.Process -TimeoutSec 20 -What "the closed app's processes end")
}

# An update case that only means something after the update was applied.
function Test-Updated {
    param([string]$Id, [scriptblock]$Checks)
    Test-Case $Id $updateCases[$Id][0] $updateCases[$Id][1] {
        if (-not $script:updated) {
            Add-Result -Id $Id -Title $updateCases[$Id][0] -Expect $updateCases[$Id][1] -Status inconclusive `
                -Observed "inconclusive: the update was not applied (see UP3 and UP4)"
            return
        }
        & $Checks
    }
}

function Add-UpdateResult {
    param([string]$Id, [string]$Status, [string]$Observed, [string[]]$Shots = @(), [string]$Output = "")
    Add-Result -Id $Id -Title $updateCases[$Id][0] -Expect $updateCases[$Id][1] -Status $Status -Observed $Observed -Shots $Shots -Output $Output
}

$freshFiles = $null
$updateLogs = $null
Initialize-FeatureGroups -GitZip $GitZip -Cache (Join-Path $root "target\vm-cache")
$videoBefore = if ($Screen -or $ScreenChanges) { Get-VMVideo -VMName $VmName }
try {
    Start-FreshGuest
    $app = New-AppSettings $guestHome
    Start-Recording -Path (Join-Path $Report "recording\session.mp4") | Out-Null
    Measure-Step "copy the installer" { Copy-ToGuest -Path $Installer -GuestDirectory "$guestHome\Downloads" -MarkDownloaded }
    $guestSetup = "$guestHome\Downloads\$(Split-Path -Leaf $Installer)"
    # A folder with a space, and Windows line endings.
    $guestProject = "$guestHome\Documents\Feather sample"
    Measure-Step "write the sample project" {
        $fixture = @'
$project = '__PROJECT__'
New-Item -ItemType Directory -Force "$project\src" | Out-Null
[IO.File]::WriteAllText("$project\Cargo.toml", "[package]`r`nname = `"feather_sample`"`r`nversion = `"0.1.0`"`r`nedition = `"2021`"`r`n")
[IO.File]::WriteAllText("$project\src\main.rs", "fn main() {`r`n    println!(`"hello from the guest`");`r`n}`r`n")
[IO.File]::WriteAllText("$project\notes.txt", "first line`r`nsecond line`r`n")
[IO.File]::WriteAllText("$project\mouse.txt", "line one`r`nline two`r`nline three`r`n")
'@.Replace('__PROJECT__', $guestProject)
        $run = Invoke-GuestScript -TimeoutSec 120 -Script $fixture
        if (-not $run.Completed -or $run.ExitCode -ne 0) { throw "could not write the sample project: $($run.Output) $($run.Stderr)" }
    }
    # Take the mark now: what the logs held before the first case is not the test's.
    Add-ErrorCheck "setup"

    Test-Case "B1" "Guest before install" "recorded only" {
        $facts = Get-Facts "before"
        $network = (Invoke-GuestScript -TimeoutSec 60 -Script "try { [void][Net.Dns]::GetHostAddresses('api.github.com'); 'network=yes' } catch { 'network=no' }").Output
        Add-Result -Id "B1" -Title "Guest before install" -Expect "recorded only" -Status note -Shots @(Shot "desktop") `
            -Observed "Windows build $($facts.build); script policy $($facts.policy); SmartScreen '$($facts.smartScreen)'; git $(if ($facts.git) { 'present' } else { 'absent' }); rust-analyzer $(if ($facts.rustAnalyzer) { 'present' } else { 'absent' }); $network; adapters: $($facts.adapters -join ', '); runtime DLLs missing: $(if ($facts.missingDll) { $facts.missingDll -join ', ' } else { 'none' })"
    }

    # ---------------------------------------------------------------- C, install
    # README documents no install step, only that the build writes an installer
    # to target\. So C1 does what a person does with a downloaded setup program.
    $expectInstall = "a double-click on the downloaded setup program and its default answers install the app (README documents no install step)"
    Test-Case "C1" "Install through the setup wizard" $expectInstall {
        $pictures = @()
        $blocked = ""
        Start-GuestExe -Exe "C:\Windows\explorer.exe" -Arguments $guestSetup
        $process = Wait-Until -What "the setup wizard's window" -TimeoutSec 40 -IntervalMs 1000 { Find-SetupWindow }
        if (-not $process) {
            # SmartScreen holds a downloaded, unsigned program back.
            $pictures += Shot "installer-blocked"
            $pictures += Skip-SmartScreen
            $process = Wait-Until -What "the setup wizard's window after 'Run anyway'" -TimeoutSec 40 -IntervalMs 1000 { Find-SetupWindow }
            $blocked = "Windows held the download back (see installer-blocked), passed with 'More info' and 'Run anyway'; "
        }
        if (-not $process) {
            $blocked = "Windows held the download back and 'Run anyway' brought no wizard; SmartScreen was ended and the download mark removed; "
            # Its window stays on top through Esc and would take the wizard's keys.
            $run = Invoke-InGuest -TimeoutSec 60 -ScriptBlock {
                Get-Process smartscreen -ErrorAction SilentlyContinue | Stop-Process -Force
                "ended"
            }
            if ($run.Output -notcontains "ended") { throw "could not end SmartScreen: $($run.Errors -join '; ')" }
            [void](Wait-GuestProcessGone -Name "smartscreen" -TimeoutSec 10 -What "SmartScreen's window is gone")
            Send-Keys "esc"
            Invoke-GuestScript -TimeoutSec 60 -Script "Unblock-File -LiteralPath '$guestSetup'" | Out-Null
            Start-GuestExe -Exe "C:\Windows\explorer.exe" -Arguments $guestSetup
            $process = Wait-Until -What "the setup wizard's window, unblocked" -TimeoutSec 40 -IntervalMs 1000 { Find-SetupWindow }
        }
        if ($process) {
            Show-GuestWindow -ProcessName $process | Out-Null
            Wait-ScreenSettled -TimeoutSec 5 -What "the licence page"
            $pictures += Shot "wizard-licence"
            $stuck = if (-not (Send-WizardKeys -Process $process -Keys "alt+a" -Advance "enter")) { "licence" }
            if (-not $stuck) {
                $pictures += Shot "wizard-folder"
                if (-not (Send-WizardKeys -Process $process -Advance "enter")) { $stuck = "folder" }
            }
            if (-not $stuck) {
                $pictures += Shot "wizard-tasks"
                if (-not (Send-WizardKeys -Process $process -Advance "enter")) { $stuck = "tasks" }
            }
            if ($stuck) {
                $pictures += Shot "wizard-stuck"
                Invoke-GuestScript -TimeoutSec 60 -Script "Get-Process -Name '$setupName*' -ErrorAction SilentlyContinue | Stop-Process -Force" | Out-Null
                Add-Result -Id "C1" -Title "Install through the setup wizard" -Expect $expectInstall -Status fail -Shots $pictures `
                    -Observed "${blocked}the wizard's $stuck page did not change after Enter"
                return
            }
            $finished = @'
$setup = @(Get-Process -Name '__SETUP__*' -ErrorAction SilentlyContinue)
$busy = @(Get-CimInstance Win32_Process -Filter "Name='powershell.exe'" | Where-Object { $setup.Id -contains $_.ParentProcessId })
$shortcut = Get-ChildItem "$env:APPDATA\Microsoft\Windows\Start Menu\Programs" -Recurse -Filter 'Feather.lnk'
if ((Test-Path '__TARGET__\unins000.dat') -and $shortcut -and -not $busy) { 'setup=finished' }
'@.Replace('__SETUP__', $setupName).Replace('__TARGET__', $app.Target)
            [void](Wait-Until -What "the files, the shortcut and the uninstaller are written" -TimeoutSec 300 -IntervalMs 2000 {
                    (Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $finished).Output -match 'setup=finished'
                })
            Wait-ScreenStill -TimeoutSec 60 -MinSec 3 -QuietMs 3000 -What "the wizard's last page"
            $pictures += Shot "wizard-finished"
            # "Finish" would also launch the app, and E1 has to be the first
            # start, from the Start menu. The install is complete by this page.
            Invoke-GuestScript -TimeoutSec 60 -Script "Get-Process -Name '$setupName*' -ErrorAction SilentlyContinue | Stop-Process -Force" | Out-Null
        }
        $facts = Get-Facts "installed-by-wizard"
        $installed = ($facts.files -contains "feathercode.exe") -and ($facts.files -contains "unins000.exe") -and @($facts.shortcuts).Count -ge 1
        $status = if (-not $installed) { "fail" } elseif ($blocked) { "note" } else { "pass" }
        Add-Result -Id "C1" -Title "Install through the setup wizard" -Expect $expectInstall -Status $status -Shots $pictures `
            -Observed "wizard window: $(if ($process) { $process } else { 'none appeared' }); ${blocked}installed: $installed; files: $(@($facts.files).Count); the wizard was ended on its last page"
    }

    Test-Case "C1b" "Silent install when the wizard did not finish" "installs, so the later cases can run" {
        $facts = Get-Facts "before-silent"
        if ($facts.files -contains "unins000.exe") { return }
        Stop-App
        $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-silent"
        $facts = Get-Facts "installed-silently"
        Add-Result -Id "C1b" -Title "Silent install when the wizard did not finish" -Expect "installs, so the later cases can run" `
            -Status $(if ($facts.files -contains "feathercode.exe") { "pass" } else { "fail" }) -Output $run.Output `
            -Observed "files in the install folder: $(@($facts.files).Count)"
    }

    Test-Case "C2" "Install a second time" "nothing is duplicated" {
        $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-second"
        $facts = Get-Facts "installed-twice"
        $ok = $run.Output -match 'setup exit: 0' -and $facts.onUserPath -eq 1 -and @($facts.shortcuts).Count -eq 1 -and @($facts.uninstall).Count -eq 1
        Add-Result -Id "C2" -Title "Install a second time" -Expect "nothing is duplicated" -Status $(if ($ok) { "pass" } else { "fail" }) -Output $run.Output `
            -Observed "silent setup over the install; on the user's PATH: $($facts.onUserPath) times; Start menu shortcuts: $(@($facts.shortcuts).Count); uninstall entries: $(@($facts.uninstall) -join ', ')"
    }

    Test-Case "C3" "Installed files and registrations" "program, command-line program, PATH entry, shortcut and feathercode:// as promised" {
        $facts = Get-Facts "installed"
        # What the release under test ships, for UP8.
        $script:freshFiles = @($facts.files)
        $problems = @()
        foreach ($file in "feathercode.exe", "bin\feathercode.exe", "bin\feathercode", "conpty.dll", "unins000.exe") {
            if ($facts.files -notcontains $file) { $problems += "no $file" }
        }
        if ($facts.onUserPath -ne 1) { $problems += "PATH entry $($facts.onUserPath) times" }
        if (-not ($facts.shortcuts | Where-Object { $_.target -eq "$($app.Target)\feathercode.exe" })) { $problems += "no Start menu shortcut to the program" }
        if (@($facts.shortcuts).Count -ne 1) { $problems += "Start menu entries: $(@($facts.shortcuts.path) -join ', ')" }
        if ($facts.urlCommand -notlike "*$($app.Target)\feathercode.exe*") { $problems += "feathercode:// not registered" }
        Add-Result -Id "C3" -Title "Installed files and registrations" -Expect "program, command-line program, PATH entry, shortcut and feathercode:// as promised" `
            -Status $(if ($problems) { "fail" } else { "pass" }) -Output (@($facts.files) -join "`n") `
            -Observed "$(if ($problems) { $problems -join '; ' } else { 'all present' }); recorded: context menu packages '$(@($facts.appx) -join ', ')', registry classes $(@($facts.classes).Count)"
    }

    Test-Case "CL1" "Command line from a new process" "feathercode --version runs from PATH" {
        $run = Invoke-GuestScript -TimeoutSec 120 -Script @'
$command = Get-Command feathercode -ErrorAction SilentlyContinue
"path=$($command.Source)"
if ($command) { $printed = & feathercode --version 2>&1; "exit=$LASTEXITCODE"; "printed=$printed" }
$global:LASTEXITCODE = 0
'@
        $ok = $run.Output -match [regex]::Escape("path=$($app.Target)\bin\feathercode.exe") -and $run.Output -match '(?m)^exit=0' -and $run.Output -match '(?m)^printed=Feather '
        Add-Result -Id "CL1" -Title "Command line from a new process" -Expect "feathercode --version runs from PATH" `
            -Status $(if ($ok) { "pass" } else { "fail" }) -Output $run.Output -Observed (($run.Output -split "`r?`n") -join '; ')
    }

    # ---------------------------------------------------------------- E, first start
    # The DNS client log carries the asking process. It is off in Windows as
    # shipped; turning it on only records, and the next restore turns it off.
    $dnsMark = $null
    Measure-Step "watch name lookups" {
        $run = Invoke-InGuest -TimeoutSec 120 -ScriptBlock {
            wevtutil.exe sl Microsoft-Windows-DNS-Client/Operational /e:true
            Clear-DnsClientCache
            (Get-Date).ToString("o")
        }
        $script:dnsMark = $run.Output | Select-Object -Last 1
    }

    $idleLoad = $null
    Test-Case "E1" "First start from the Start menu" "a window of the app opens, and no console window" {
        $script:idleLoad = Wait-GuestIdle
        $search = Start-FromStartMenu
        $shot = Shot "first-start"
        $facts = try { Get-Facts "first-start" -TimeoutSec 120 } catch { $null }
        if (-not $facts) {
            Add-Result -Id "E1" -Title "First start from the Start menu" -Expect "a window of the app opens, and no console window" -Status note -Shots @($search, $shot) `
                -Observed "$($script:startText); the guest answered no command while the app was open (see P1); read the screenshot"
            return
        }
        $windows = @($facts.processes | Where-Object { $_.window })
        $ok = $script:startSeen -and $windows.Count -ge 1 -and @($facts.consoles).Count -eq 0
        Add-Result -Id "E1" -Title "First start from the Start menu" -Expect "a window of the app opens, and no console window" `
            -Status $(if ($ok) { "pass" } else { "fail" }) -Shots @($search, $shot) `
            -Observed "$($script:startText); processes: $(@($facts.processes).Count), with a window: $($windows.Count), title '$($windows.title -join ',')', console windows: $(@($facts.consoles) -join ', ')"
    }

    # A picture only: started from the Start menu, the app gives UI Automation no names.
    $expectWelcome = "the welcome screen at 'Customize' with 'Done'; Feather icon, no 'Sign In', no telemetry switches"
    Test-Case "PG1" "Welcome screen on the first start" $expectWelcome {
        Add-Result -Id "PG1" -Title "Welcome screen on the first start" -Expect $expectWelcome -Status note -Shots @(Shot "welcome-first-start") `
            -Observed "read the screenshot: Projects, Customize and Learn at the left, on Customize with 'Done', the icon, no sign-in button or account entry anywhere in the window, no telemetry switches, no 'Zed' text"
    }

    $expectNetwork = "only Feather's releases on GitHub, the agent registry and what Windows asks about certificates, never a zed.dev host"
    Test-Case "NET1" "Hosts contacted at first run" $expectNetwork {
        Hold-For 45 -Reason "NET1: the running app's name lookups are watched; that nothing else is asked only shows over a window of time"
        $run = Invoke-InGuest -TimeoutSec 180 -ArgumentList $script:dnsMark -ScriptBlock {
            param($since)
            $ids = @(Get-Process feathercode -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
            Get-WinEvent -FilterHashtable @{ LogName = 'Microsoft-Windows-DNS-Client/Operational'; Id = 3006; StartTime = [datetime]$since } -ErrorAction SilentlyContinue |
                Where-Object { $ids -contains $_.ProcessId } | ForEach-Object { "query=$($_.Properties[0].Value)" }
            Get-DnsClientCache -ErrorAction SilentlyContinue | ForEach-Object { "cache=$($_.Entry)" }
            "processes=$($ids.Count)"
        }
        if (-not $run.Completed -or -not ($run.Output -like "processes=*")) { throw "the guest gave no name lookups: $($run.Errors -join '; ')" }
        $queried = @($run.Output | Where-Object { $_ -like "query=*" } | ForEach-Object { $_.Substring(6).TrimEnd('.').ToLowerInvariant() } | Sort-Object -Unique)
        $cached = @($run.Output | Where-Object { $_ -like "cache=*" } | ForEach-Object { $_.Substring(6).TrimEnd('.').ToLowerInvariant() } | Sort-Object -Unique)
        # docs/guide/reference/privacy.md: the releases hold the updates and the language support.
        $allowed = "api.github.com", "github.com", "release-assets.githubusercontent.com", "cdn.agentclientprotocol.com"
        # Windows asks these in the app's process to check a server's certificate.
        $certificates = '^(ctldl\.windowsupdate\.com|[a-z0-9]+\.pki\.goog|ocsp\.sectigo\.com|[a-z0-9]+\.[a-z]\.lencr\.org)$'
        $zed = @($queried + $cached | Where-Object { $_ -match '(^|\.)zed\.dev$' } | Sort-Object -Unique)
        $other = @($queried | Where-Object { $allowed -notcontains $_ -and $_ -notmatch $certificates -and $_ -ne "localhost" })
        $zedLines = @((Get-GuestText $app.Log) -split "`r?`n" | Where-Object { $_ -match 'zed\.dev' })
        $status = if ($zed) { "fail" } elseif (-not $queried) { "note" } elseif ($other) { "fail" } else { "pass" }
        Add-Result -Id "NET1" -Title "Hosts contacted at first run" -Expect $expectNetwork -Status $status `
            -Output "asked by the app: $($queried -join ', ')`nDNS cache of the guest: $($cached -join ', ')`nlog lines naming zed.dev:`n$($zedLines -join "`n")" `
            -Observed "not allowed: $(if ($other) { $other -join ', ' } else { 'none' }); asked by the app: $(if ($queried) { $queried -join ', ' } else { 'nothing attributed to its processes, so not proven' }); zed.dev: $(if ($zed) { $zed -join ', ' } else { 'none' }); log lines naming zed.dev: $($zedLines.Count)"
    }

    Test-Case "U1" "Update check" "the log shows 'Auto Update: checking for updates' and no failure" {
        [void](Wait-Until -What "the update check is in the log" -TimeoutSec 60 -IntervalMs 2000 {
                (Get-GuestText $app.Log) -match 'Auto Update: checking for updates'
            })
        $lines = @((Get-GuestText $app.Log) -split "`r?`n" | Where-Object { $_ -match 'auto.?update' })
        $checked = @($lines | Where-Object { $_ -match 'Auto Update: checking for updates' })
        $failed = @($lines | Where-Object { $_ -match 'auto-update check failed|auto-update failed|auto-update: ' })
        Add-Result -Id "U1" -Title "Update check" -Expect "the log shows 'Auto Update: checking for updates' and no failure" `
            -Status $(if ($checked -and -not $failed) { "pass" } else { "fail" }) -Output ($lines -join "`n") `
            -Observed "checks logged: $($checked.Count); failure lines: $($failed.Count)"
    }

    Test-Case "P1" "Idle processor use" "an idle window leaves the processors idle" {
        $window20 = [System.Diagnostics.Stopwatch]::StartNew()
        $load = Get-GuestProcessorLoad -Seconds 20
        Write-Timing -Kind hold -What "P1: the idle app's processor load is measured over 20 s" -Sec $window20.Elapsed.TotalSeconds -Deadline 20
        $script:starved = $load -ge 90
        $modules = "not asked, the guest is too busy"
        if (-not $starved) {
            $modules = (Invoke-GuestScript -TimeoutSec 60 -Script "(@(Get-Process '$($app.Process)').Modules | Where-Object { `$_.ModuleName -match '^(d3d10warp|nv|ati|amd|ig)' } | ForEach-Object ModuleName | Sort-Object -Unique) -join ', '").Output
        }
        Add-Result -Id "P1" -Title "Idle processor use" -Expect "an idle window leaves the processors idle" `
            -Status $(if ($load -le $idleLoad + 15) { "pass" } else { "fail" }) -Shots @(Shot "idle") `
            -Observed "the guest's processors were $load percent busy over 20 s with the app idle; $idleLoad percent before it started; graphics drivers loaded by the app: $modules"
    }

    # ---------------------------------------------------------------- PG, G, N
    Test-Case "PG2" "Open a Rust project folder" "the folder opens with its text file; no crash without rust-analyzer" {
        Open-InApp $guestProject, "$guestProject\src\main.rs"
        $before = Shot "project-trust-question"
        # The trust question of a new folder; Enter is "Trust and Continue".
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 8 -What "the trust question is answered"
        # Had there been no question, Enter went into main.rs: take it back, so
        # that no unsaved change holds up the later close.
        Send-Keys "ctrl+z"
        $after = Shot "project-open"
        $titles = @(Get-AppWindows)
        $facts = Get-Facts "project-open"
        $running = @($facts.processes | Where-Object { $_.main }).Count
        Add-Result -Id "PG2" -Title "Open a Rust project folder" -Expect "the folder opens with its text file; no crash without rust-analyzer" `
            -Status $(if ($running -ge 1 -and $titles.Count -ge 1) { "note" } else { "fail" }) -Shots @($before, $after) `
            -Observed "titles '$($titles -join "', '")'; main processes: $running; rust-analyzer $(if ($facts.rustAnalyzer) { 'present' } else { 'absent' }); read the screenshots: main.rs is shown highlighted"
    }

    Test-Case "PG3" "Settings window with Ctrl+Alt+S" "the settings window opens, and its title does not say Zed" {
        $before = @(Get-AppWindows)
        Send-Keys "ctrl+alt+s"
        [void](Wait-Until -What "a second window of the app" -TimeoutSec 15 -IntervalMs 1000 { @(Get-AppWindows).Count -gt $before.Count })
        Wait-ScreenSettled -TimeoutSec 5 -What "the settings are drawn"
        $shot = Shot "settings"
        $after = @(Get-AppWindows)
        $opened = $after.Count -gt $before.Count
        $zed = @($after | Where-Object { $_ -match '\bZed\b' })
        Add-Result -Id "PG3" -Title "Settings window with Ctrl+Alt+S" -Expect "the settings window opens, and its title does not say Zed" `
            -Status $(if ($opened -and -not $zed) { "pass" } else { "fail" }) -Shots @($shot) `
            -Observed "windows before: $($before.Count), after: $($after.Count); titles '$($after -join "', '")'"
        # Only with the second window open: otherwise this would close the editor.
        if ($opened) {
            Send-Keys "alt+f4"
            [void](Wait-Until -What "the settings window closes" -TimeoutSec 10 -IntervalMs 1000 { @(Get-AppWindows).Count -le $before.Count })
        }
    }

    Test-Case "G1" "Keyboard: type, save, command palette" "the typed text is saved with Ctrl+S and line endings stay CRLF" {
        $file = "$guestProject\notes.txt"
        Open-InApp $file
        $a = Shot "keys-before"
        Send-Text "VMTYPED "
        Send-Keys "ctrl+s"
        [void](Wait-Until -What "the saved file holds the typed text" -TimeoutSec 10 -IntervalMs 1000 { (Get-GuestText $file) -cmatch 'VMTYPED' })
        $text = Get-GuestText $file
        $b = Shot "keys-saved"
        Send-Keys "ctrl+shift+a"
        Wait-ScreenSettled -TimeoutSec 4 -What "the command palette opens"
        $c = Shot "command-palette"
        Send-Keys "esc"
        $ok = $text -cmatch 'VMTYPED' -and $text -match "`r`n" -and $text -notmatch "(?<!`r)`n"
        Add-Result -Id "G1" -Title "Keyboard: type, save, command palette" -Expect "the typed text is saved with Ctrl+S and line endings stay CRLF" `
            -Status $(if ($ok) { "pass" } else { "fail" }) -Shots @($a, $b, $c) -Output $text `
            -Observed "file after Ctrl+S: $($text.Length) characters; read the third screenshot for the palette of Ctrl+Shift+A"
    }

    Test-Case "N1" "Mouse: a click places the caret" "text typed after a click lands where the click was, not at the file's start" {
        if ($starved) { throw "the guest is too busy to give the window's position (see P1)" }
        $file = "$guestProject\mouse.txt"
        Open-InApp $file
        $window = Show-GuestWindow -ProcessName $app.Process
        Wait-ScreenSettled -TimeoutSec 3 -What "the window has the focus"
        $a = Shot "mouse-before"
        # Below the three lines: the caret goes to the end of the file.
        $x = [int](($window.Left + $window.Right) / 2)
        $y = [int](($window.Top + $window.Bottom) / 2)
        Send-Click -X $x -Y $y
        Send-Text "VMCLICK"
        Send-Keys "ctrl+s"
        [void](Wait-Until -What "the saved file holds the typed text" -TimeoutSec 10 -IntervalMs 1000 { (Get-GuestText $file) -cmatch 'VMCLICK' })
        $text = Get-GuestText $file
        $ok = $text -cmatch 'VMCLICK' -and -not $text.StartsWith("VMCLICK")
        Add-Result -Id "N1" -Title "Mouse: a click places the caret" -Expect "text typed after a click lands where the click was, not at the file's start" `
            -Status $(if ($ok) { "pass" } else { "fail" }) -Shots @($a, (Shot "mouse-after")) -Output $text -Observed "clicked ($x,$y)"
    }

    Test-Case "S1" "Start a second copy" "the running program takes it over; one main process stays" {
        Start-GuestExe -Exe "$($app.Target)\feathercode.exe"
        Hold-For 15 -Reason "S1: a second copy that stays alive shows only if it is given time"
        $facts = Get-Facts "second-copy"
        $main = @($facts.processes | Where-Object { $_.main })
        Add-Result -Id "S1" -Title "Start a second copy" -Expect "the running program takes it over; one main process stays" `
            -Status $(if ($main.Count -eq 1) { "pass" } else { "fail" }) -Shots @(Shot "second-copy") `
            -Observed "main processes: $($main.Count); windows: $(@(Get-AppWindows).Count)"
    }

    Invoke-FeatureGroups

    Test-Case "H1" "Close the app" "Alt+F4 on every window ends all its processes; only the tray program stays when it ran" {
        if ($starved) {
            Close-AppByKeyboard
        } else {
            for ($attempt = 0; $attempt -lt 5 -and @(Get-AppWindows).Count; $attempt++) {
                Show-GuestWindow -ProcessName $app.Process | Out-Null
                Close-AppByKeyboard
            }
            [void](Wait-GuestProcessGone -Name $app.Process -TimeoutSec 20 -What "the closed app's processes end")
        }
        $facts = Get-Facts "closed"
        $left = @($facts.processes | Where-Object { $_.name -ne "feathercode-tray.exe" })
        Add-Result -Id "H1" -Title "Close the app" -Expect "Alt+F4 on every window ends all its processes; only the tray program stays when it ran" `
            -Status $(if ($left.Count) { "fail" } else { "pass" }) -Shots @(Shot "after-close") `
            -Observed "processes left: $((@($facts.processes) | ForEach-Object { $_.name }) -join ', ')"
        Stop-App
    }

    # ---------------------------------------------------------------- I, restart
    $expectRestart = "only the tray icon starts by itself, as the wizard's option says; the app starts again from the Start menu"
    Test-Case "I1" "Restart Windows" $expectRestart {
        Restart-Guest
        Wait-Guest -TimeoutSec 900
        Hold-For 40 -Reason "I1: nothing of the app may start by itself after a restart, which only a window of this length that is watched can show"
        $a = Shot "after-restart"
        $facts = Get-Facts "after-restart"
        $tray = @($facts.processes | Where-Object { $_.name -eq "feathercode-tray.exe" }).Count
        if ($tray -eq 2) {
            # A minute after its start the tray program looks for updates in a second process that ends by itself.
            Hold-For 25 -Reason "I1: the update check of the tray program ends"
            $tray = @((Get-Facts "after-restart-again").processes | Where-Object { $_.name -eq "feathercode-tray.exe" }).Count
        }
        $others = @($facts.processes | Where-Object { $_.name -ne "feathercode-tray.exe" }).Count
        $atLogin = "tray icon processes right after the restart: $tray; others of the app: $others"
        $search = Start-FromStartMenu
        $b = Shot "start-after-restart"
        if ($starved) {
            Close-AppByKeyboard
            Add-Result -Id "I1" -Title "Restart Windows" -Expect $expectRestart -Status $(if ($others -or $tray -ne 1) { "fail" } else { "note" }) -Shots @($a, $search, $b) `
                -Observed "$atLogin; $($script:startText); read the screenshot for the second start"
            return
        }
        $second = Get-Facts "start-after-restart" -TimeoutSec 120
        $windows = @($second.processes | Where-Object { $_.window })
        $ok = $others -eq 0 -and $tray -eq 1 -and $windows.Count -ge 1
        Add-Result -Id "I1" -Title "Restart Windows" -Expect $expectRestart -Status $(if ($ok) { "pass" } else { "fail" }) -Shots @($a, $search, $b) `
            -Observed "$atLogin; $($script:startText); windows after starting it again: $($windows.Count), title '$($windows.title -join ',')'"
    }

    # ---------------------------------------------------------------- K, uninstall
    Test-Case "K1" "Uninstall while the app runs" "it refuses and leaves the install whole, or it removes everything" {
        $before = Get-Facts "before-uninstall"
        $run = Invoke-GuestSetup -Exe "$($app.Target)\unins000.exe" -LogName "uninstall-running"
        Hold-For 5 -Reason "K1: an uninstaller may return while a copy of itself still deletes"
        $facts = Get-Facts "uninstall-running"
        $running = @($before.processes | Where-Object { $_.main }).Count
        $whole = @($facts.files).Count -eq @($before.files).Count -and $facts.onUserPath -eq $before.onUserPath -and @($facts.shortcuts).Count -eq @($before.shortcuts).Count
        $gone = -not $facts.targetExists -and -not @($facts.processes).Count -and -not $facts.onUserPath -and -not @($facts.shortcuts).Count
        $status = if (-not $running) { "note" } elseif ($whole -or $gone) { "pass" } else { "fail" }
        Add-Result -Id "K1" -Title "Uninstall while the app runs" -Expect "it refuses and leaves the install whole, or it removes everything" `
            -Status $status -Shots @(Shot "uninstall-while-running") -Output $run.Output `
            -Observed "main processes before: $running; $($run.Output); outcome: $(if ($gone) { 'removed' } elseif ($whole) { 'refused, install untouched' } else { 'half removed' }); files now: $(@($facts.files).Count) of $(@($before.files).Count); PATH entries: $($facts.onUserPath), before $($before.onUserPath); shortcuts: $(@($facts.shortcuts).Count), before $(@($before.shortcuts).Count)"
    }

    Test-Case "K2" "Uninstall after closing the app" "files, PATH entry, shortcut and registrations are gone; what stays is listed" {
        Stop-App
        $facts = Get-Facts "before-second-uninstall"
        $run = $null
        if ($facts.files -contains "unins000.exe") {
            $run = Invoke-GuestSetup -Exe "$($app.Target)\unins000.exe" -LogName "uninstall"
            [void](Wait-Until -What "the install folder is gone" -TimeoutSec 30 -IntervalMs 2000 {
                    (Invoke-GuestScript -InProcess -TimeoutSec 30 -Script "`"there=`$(Test-Path '$($app.Target)')`"").Output -match 'there=False'
                })
        }
        $facts = Get-Facts "uninstalled"
        $problems = @()
        if ($run -and $run.Output -notmatch 'setup exit: 0') { $problems += "the uninstaller failed" }
        if (@($facts.processes).Count) { $problems += "$(@($facts.processes).Count) processes still run" }
        if ($facts.onUserPath) { $problems += "PATH entry left" }
        if (@($facts.shortcuts).Count) { $problems += "shortcut left" }
        if (@($facts.files).Count) { $problems += "files left in the install folder" }
        if (@($facts.uninstall).Count) { $problems += "uninstall entry left" }
        if ($facts.urlCommand) { $problems += "feathercode:// still registered" }
        $stays = "install folder: $(if ($facts.targetExists) { "kept, $(@($facts.files).Count) files" } else { 'gone' }); data: $(@($facts.data) -join ', '); registry classes: $(@($facts.classes) -join ', '); context menu packages: $(@($facts.appx) -join ', ')"
        Add-Result -Id "K2" -Title "Uninstall after closing the app" -Expect "files, PATH entry, shortcut and registrations are gone; what stays is listed" `
            -Status $(if ($problems) { "fail" } else { "pass" }) -Shots @(Shot "after-uninstall") -Output (@($facts.files) -join "`n") `
            -Observed "$(if ($problems) { $problems -join '; ' } else { 'removed' }); stays: $stays"
    }

    Test-Case "M1" "Windows event log and crash dumps" "no crash of the app was recorded" {
        $facts = Get-Facts "final"
        $count = @($facts.crashes).Count + @($facts.dumps).Count
        Add-Result -Id "M1" -Title "Windows event log and crash dumps" -Expect "no crash of the app was recorded" `
            -Status $(if ($count) { "fail" } else { "pass" }) -Shots @(Shot "final") `
            -Observed "$(@($facts.crashes).Count) crash entries name the app, $(@($facts.dumps).Count) dump files" -Output ((@($facts.crashes) + @($facts.dumps)) -join "`n`n")
    }

    # ---------------------------------------------------------------- UP, update
    if ($updateRelease -and (-not $Only -or ($Only -match '^UP'))) {
        Copy-GuestLogs $logs
        $updateLogs = Join-Path $logs "update"
        $script:starved = $false
        $script:errorMark = $null
        Start-FreshGuest
        # The first test version was still called "Feather IDE".
        $app = New-AppSettings $guestHome $(if ($oldVersion -eq [semver]"0.1.0-pre.1") { "Feather IDE" } else { "Feather" })
        $newVersion = "$($updateRelease.Version)"
        $guestOld = "$guestHome\Downloads\older\$(Split-Path -Leaf $UpdateFrom)"
        $marker = "$guestHome\Documents\Feather update\marker.txt"
        $settingsFile = "$guestHome\AppData\Roaming\FeatherCode\settings.json"
        Measure-Step "copy the older installer" { Copy-ToGuest -Path $UpdateFrom -GuestDirectory "$guestHome\Downloads\older" -MarkDownloaded }
        Add-ErrorCheck "setup-update"
        $script:oldFiles = @()
        $script:staged = $false
        $script:updated = $false
        $script:titlesAfter = @()

        Test-Case "UP1" $updateCases.UP1[0] $updateCases.UP1[1] {
            # Silently: C1 tests the documented path, with the release under test.
            $run = Invoke-GuestSetup -Exe $guestOld -LogName "setup-old"
            $facts = Get-Facts "up-old-installed"
            $script:oldFiles = @($facts.files)
            # A setting and a file of the user's, to find again after the update.
            $fixture = @'
New-Item -ItemType Directory -Force (Split-Path -Parent '__MARKER__'), (Split-Path -Parent '__SETTINGS__') | Out-Null
[IO.File]::WriteAllText('__MARKER__', "kept across the update`r`n")
[IO.File]::WriteAllText('__SETTINGS__', "{`r`n  `"buffer_font_size`": 22`r`n}`r`n")
'@.Replace('__MARKER__', $marker).Replace('__SETTINGS__', $settingsFile)
            $written = Invoke-GuestScript -TimeoutSec 120 -Script $fixture
            if (-not $written.Completed -or $written.ExitCode -ne 0) { throw "could not write the user's files: $($written.Output) $($written.Stderr)" }
            $entries = @($facts.entries)
            $ok = $facts.files -contains "feathercode.exe" -and @($facts.shortcuts | Where-Object { $_.path -like "*\$($app.Name).lnk" }).Count -eq 1 -and $entries.Count -eq 1
            Add-UpdateResult "UP1" $(if ($ok) { "pass" } else { "fail" }) `
                "files: $(@($facts.files).Count); shortcuts: $(@($facts.shortcuts.path) -join ', '); uninstall entry: $(($entries | ForEach-Object { "$($_.name) $($_.version), $($_.publisher)" }) -join '; ')" `
                -Output "$($run.Output)`n$(@($facts.files) -join "`n")"
        }

        Test-Case "UP2" $updateCases.UP2[0] $updateCases.UP2[1] {
            $search = Start-FromStartMenu
            $startText = $script:startText
            $shot = Shot "update-before"
            # The update check starts with the app, and runs beside what follows.
            Open-InApp $marker
            Send-Keys "enter"
            Wait-ScreenSettled -TimeoutSec 5 -What "the trust question is answered"
            Send-Keys "ctrl+z"
            $printed = (Invoke-GuestScript -TimeoutSec 120 -Script "& feathercode --version; `$global:LASTEXITCODE = 0").Output
            $running = @((Get-UpdateState).Main).Count
            $ok = $script:startSeen -and $running -ge 1 -and $printed -match [regex]::Escape(" $oldVersion ")
            Add-UpdateResult "UP2" $(if ($ok) { "pass" } else { "fail" }) "$startText; main processes: $running; $printed" -Shots @($search, $shot)
        }

        Test-Case "UP3" $updateCases.UP3[0] $updateCases.UP3[1] {
            $done = Wait-Until -What "the update is downloaded and its setup has run" -TimeoutSec 900 -IntervalMs 3000 {
                if ((Get-GuestText $app.Log) -match 'auto-update check failed|auto-update failed') { return "failed" }
                $state = Get-UpdateState
                if ($state.Staged -and -not $state.Updaters) { "staged" }
            }
            Wait-ScreenStill -TimeoutSec 20 -MinSec 3 -QuietMs 2000 -What "the 'Restart to Update' button is drawn"
            $state = Get-UpdateState
            $text = Get-GuestText $app.Log
            $lines = @($text -split "`r?`n" | Where-Object { $_ -match 'auto.?update|downloaded update' })
            $downloaded = $text -match 'downloaded update\. path:'
            $script:staged = $done -eq "staged"
            $status = if ($script:staged -and $downloaded -and $state.Staged -eq $newVersion) { "pass" } elseif ($text -match 'rate limit') { "inconclusive" } else { "fail" }
            Add-UpdateResult "UP3" $status "outcome: $(if ($done) { $done } else { 'timed out' }); download logged: $downloaded; staged version '$($state.Staged)', expected $newVersion; main processes still running: $(@($state.Main).Count)" `
                -Shots @(Shot "update-downloaded") -Output ($lines -join "`n")
        }

        Test-Case "UP4" $updateCases.UP4[0] $updateCases.UP4[1] {
            if (-not $script:staged) {
                Add-UpdateResult "UP4" "inconclusive" "inconclusive: nothing was staged (see UP3)"
                return
            }
            $helperLog = "$($app.Target)\tools\auto_update_helper.log"
            $before = @((Get-UpdateState).Main)
            Show-GuestWindow -ProcessName $app.Process | Out-Null
            Send-Keys "ctrl+shift+a"
            Wait-ScreenSettled -TimeoutSec 4 -What "the command palette opens"
            Send-Text "workspace: reload"
            Wait-ScreenSettled -TimeoutSec 3 -What "the command is listed"
            $command = Shot "update-restart-command"
            Send-Keys "enter"
            $route = "'workspace: reload'"
            $outcome = Wait-Until -What "the helper has applied the update and the app runs again" -TimeoutSec 180 -IntervalMs 3000 {
                $log = Get-GuestText $helperLog
                if ($log -match '\[ERROR\]') { return "failed" }
                if ($log -match 'Update completed successfully' -and @((Get-UpdateState).Main | Where-Object { $before -notcontains $_ }).Count) { "applied" }
            }
            if (-not $outcome -and (Get-GuestText $helperLog) -notmatch 'Starting Feather update') {
                # The command did nothing: the other way a user has is to quit,
                # which applies a staged update, and to start the app again.
                $route = "closing the app and starting it from the Start menu"
                Close-AllWindows
                [void](Wait-Until -What "the helper has applied the update on quit" -TimeoutSec 180 -IntervalMs 3000 {
                        (Get-GuestText $helperLog) -match 'Update completed successfully' -and -not (Get-UpdateState).Updaters
                    })
                $app.Name = "Feather"
                Start-FromStartMenu | Out-Null
                $route += " ($($script:startText))"
                if ((Get-GuestText $helperLog) -match 'Update completed successfully') { $outcome = "applied" }
            }
            $app.Name = "Feather"
            Wait-ScreenStill -TimeoutSec 30 -MinSec 5 -QuietMs 3000 -What "the updated app's window is drawn"
            $script:updated = $outcome -eq "applied"
            $script:titlesAfter = @(Get-AppWindows)
            $status = if (-not $script:updated) { "fail" } elseif ($route -like "'workspace*") { "pass" } else { "note" }
            Add-UpdateResult "UP4" $status "restart by $route; outcome: $(if ($outcome) { $outcome } else { 'not applied' }); main processes now: $(@((Get-UpdateState).Main).Count)" `
                -Shots @($command, (Shot "update-after-restart")) -Output (Get-GuestText $helperLog)
        }

        Test-Updated "UP5" {
            $code = @'
"printed=$(& feathercode --version)"
"resource=$((Get-Item '__TARGET__\feathercode.exe').VersionInfo.ProductVersion)"
$global:LASTEXITCODE = 0
'@.Replace('__TARGET__', $app.Target)
            $run = Invoke-GuestScript -TimeoutSec 120 -Script $code
            $running = @((Get-UpdateState).Main).Count
            $version = [regex]::Escape($newVersion)
            $ok = $run.Output -match "(?m)^printed=Feather $version " -and $run.Output -match "(?m)^resource=$version(\+|\s*$)" -and $running -ge 1
            Add-UpdateResult "UP5" $(if ($ok) { "pass" } else { "fail" }) "main processes: $running; $(($run.Output -split "`r?`n") -join '; ')"
        }

        Test-Updated "UP6" {
            $entries = @((Get-Facts "up-updated").entries)
            $ok = $entries.Count -eq 1 -and $entries[0].name -ceq "Feather" -and $entries[0].publisher -ceq "Fly" -and $entries[0].version -eq $newVersion
            Add-UpdateResult "UP6" $(if ($ok) { "pass" } else { "fail" }) "entries: $($entries.Count): $(($entries | ForEach-Object { "$($_.name) $($_.version), $($_.publisher)" }) -join '; ')"
        }

        Test-Updated "UP7" {
            $facts = Get-Facts "up-shortcuts"
            $shortcuts = @($facts.shortcuts)
            Close-AllWindows
            $search = Start-FromStartMenu
            $shot = Shot "update-started-by-shortcut"
            $running = @(Get-AppWindows).Count
            $ok = $shortcuts.Count -eq 1 -and $shortcuts[0].path -like "*\Feather.lnk" -and $shortcuts[0].target -eq "$($app.Target)\feathercode.exe" -and -not $facts.oldGroup -and $script:startSeen -and $running -ge 1
            Add-UpdateResult "UP7" $(if ($ok) { "pass" } else { "fail" }) "shortcuts: $(($shortcuts | ForEach-Object { "$($_.path) -> $($_.target)" }) -join '; '); old group folder present: $($facts.oldGroup); $($script:startText); windows after starting it: $running" `
                -Shots @($search, $shot)
        }

        Test-Updated "UP8" {
            $facts = Get-Facts "up-folder"
            $files = @($facts.files)
            $temporary = @($files | Where-Object { $_ -match '^(install|updates|old)\\' })
            # Stale: from the old version, still there, and not in a fresh install
            # of the release under test (-Installer).
            $stale = @()
            if ($freshFiles) {
                $stale = @($files | Where-Object { $oldFiles -contains $_ -and $freshFiles -notcontains $_ -and $_ -notlike "unins*" })
            }
            $otherName = if ($app.Name -eq "Feather") { "Feather IDE" } else { "Feather" }
            $kept = $files -contains "feathercode.exe" -and @($facts.programs) -notcontains $otherName
            $status = if (-not $kept -or $temporary -or $stale) { "fail" } elseif (-not $freshFiles) { "note" } else { "pass" }
            Add-UpdateResult "UP8" $status "folders under Programs: $(@($facts.programs) -join ', '); temporary files left: $($temporary.Count); stale files: $(if ($freshFiles) { $stale.Count } else { 'not compared, C3 did not run' })" `
                -Output (@($temporary) + @($stale) -join "`n")
        }

        Test-Updated "UP9" {
            $settings = Get-GuestText $settingsFile
            $kept = $settings -match '"buffer_font_size"\s*:\s*22'
            $reopened = @($script:titlesAfter | Where-Object { $_ -match 'marker\.txt' }).Count -ge 1
            $text = Get-GuestText $marker
            $status = if (-not $kept -or $text -notmatch 'kept across the update') { "fail" } elseif ($reopened) { "pass" } else { "note" }
            Add-UpdateResult "UP9" $status "setting kept: $kept; titles right after the restart: '$($script:titlesAfter -join "', '")'; read update-after-restart for the open file and the larger editor font" `
                -Output $settings
        }

        Test-Case "UP10" $updateCases.UP10[0] $updateCases.UP10[1] {
            $facts = Get-Facts "up-final"
            $appLines = @((Get-GuestText $app.Log) -split "`r?`n" | Where-Object { $_ -match 'auto-update check failed|auto-update failed|auto-update: |^\S+ ERROR .*(update|Failed to (download|install))' })
            $helperLines = @((Get-GuestText "$($app.Target)\tools\auto_update_helper.log") -split "`r?`n" | Where-Object { $_ -match '\[ERROR\]' })
            $crashes = @($facts.crashes) + @($facts.dumps)
            $count = $appLines.Count + $helperLines.Count + $crashes.Count
            Add-UpdateResult "UP10" $(if (-not $script:updated -and -not $count) { "inconclusive" } elseif ($count) { "fail" } else { "pass" }) `
                "updater error lines: app $($appLines.Count), helper $($helperLines.Count); crash entries and dumps: $($crashes.Count); update applied: $($script:updated)" `
                -Shots @(Shot "update-final") -Output ((@($appLines) + @($helperLines) + $crashes) -join "`n")
        }
    }
} finally {
    # ------------------------------------------------------------ wrap up
    Copy-GuestLogs $(if ($updateLogs) { $updateLogs } else { $logs })
    Stop-Recording
    if (-not $KeepRunning) { Stop-Guest } else { Stop-GuestAgent }
    if ($videoBefore -and (Get-VmState) -eq "Off") {
        Set-VMVideo -VMName $VmName -ResolutionType $videoBefore.ResolutionType -HorizontalResolution $videoBefore.HorizontalResolution -VerticalResolution $videoBefore.VerticalResolution
    }
}
Get-VM -Name $VmName | Select-Object Name, Generation, ProcessorCount, @{ n = "MemoryMb"; e = { $_.MemoryStartup / 1MB } }, Version |
    ConvertTo-Json | Set-Content (Join-Path $logs "vm.json")

Write-TimingSummary -Report $Report -Previous $Previous
$total = Get-TimingTotal (Read-TimingLog $Report)
if ($total) { "total: {0:n1} min ({1} min of setup before the film); timing in {2}" -f $total.Total, $(if ($null -ne $total.Setup) { "{0:n1}" -f $total.Setup } else { "n/a" }), (Join-Path $logs "timing.md") }

$counts = $results | Group-Object status | ForEach-Object { "$($_.Count) $($_.Name)" }
"done: $($counts -join ', '); evidence in $Report"
"next: read every screenshot, then write the report (the clean-vm-test skill says how)"
Stop-Transcript | Out-Null
