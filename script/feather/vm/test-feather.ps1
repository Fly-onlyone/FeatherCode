# Install the Feather IDE installer into the Hyper-V test guest, use it the way a
# user would, uninstall it, and keep the evidence. The unfinished IDE is never
# installed or started on the host: this script only reads the installer there.
#   $env:FEATHER_VM_USER = '<guest account>'
#   pwsh script\feather\vm\test-feather.ps1 -Installer target\FeatherCode-x86_64.exe
#
# The guest account is not written into the repository (it is public): it comes
# from FEATHER_VM_USER and FEATHER_VM_PASSWORD. Leave the password variable
# unset for an account without one.
#
# Every run restores the checkpoint "Clean" (with -Gpu "Clean GPU"). Results go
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
    # cases build on the install and first-start cases before them.
    [string[]]$Only,
    # An older installer, for the in-app update test. Not implemented yet.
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
    [switch]$NoGuestAgent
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
    param([string]$ProfileFolder)
    @{
        Name           = "Feather IDE"
        Process        = "feathercode"
        Target         = "$ProfileFolder\AppData\Local\Programs\Feather IDE"
        Log            = "$ProfileFolder\AppData\Local\FeatherCode\logs\FeatherCode.log"
        # A line is "<time> ERROR [module] message".
        ErrorPattern   = '^\S+ ERROR |panicked at|\bPANIC\b|Unhandled exception'
        ExpectedErrors = @()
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
        [ValidateSet("pass", "fail", "note", "error")][string]$Status,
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
    if ($probe.Lines.Count) {
        Add-Result -Id "$Id-errors" -Title "Errors while $Id ran" -Expect "no new error line in the app's log, no crash entry in the event log" `
            -Status fail -Observed "$($probe.Lines.Count) new error lines or crash entries" -Output ($probe.Lines -join "`n")
    }
}

function Test-Case {
    param([string]$Id, [string]$Title, [string]$Expect, [scriptblock]$Body)
    if ($Only -and $Only -notcontains $Id) { return }
    if ($Skip | Where-Object { $Id -like $_ }) { return }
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
        Where-Object { $_.BaseName -eq 'Feather IDE' } | ForEach-Object { [ordered]@{ path = $_.FullName; target = $shell.CreateShortcut($_.FullName).TargetPath } })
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
            Where-Object { $_.DisplayName -like 'Feather IDE*' } | ForEach-Object { "$($_.DisplayName) $($_.DisplayVersion)" })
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

# Run the setup program or the uninstaller without its windows and wait for it.
function Invoke-GuestSetup {
    param([string]$Exe, [string]$LogName)
    $code = @'
Unblock-File -LiteralPath '__EXE__' -ErrorAction SilentlyContinue
$process = Start-Process -FilePath '__EXE__' -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/LOG=C:\vmtest\__LOG__.log' -Wait -PassThru
"setup exit: $($process.ExitCode)"
'@.Replace('__EXE__', $Exe).Replace('__LOG__', $LogName)
    Invoke-GuestScript -TimeoutSec 600 -Script $code
}

function Start-FromStartMenu {
    Send-Keys "win"
    Wait-ScreenSettled -TimeoutSec 4 -MinSec 1 -What "the Start menu opens"
    Send-Text $app.Name
    Wait-ScreenSettled -TimeoutSec 6 -MinSec 2 -QuietMs 800 -What "the Start menu lists the app"
    $found = Shot "start-menu-search"
    $before = Get-ScreenFrame
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    Send-Keys "enter"
    Wait-ScreenChange -TimeoutSec 20 -Since $before -What "the app's window opens"
    $left = [math]::Max(2, 20 - $clock.Elapsed.TotalSeconds / $Pace)
    Wait-ScreenStill -TimeoutSec $left -MinSec 1 -QuietMs 1500 -What "the app's page is drawn (the screen stands still)"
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

# ---------------------------------------------------------------- A, host
Test-Case "A1" "The installer file" "a Feather IDE setup program; README: unsigned unless a certificate is configured" {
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
    $ok = "$($version.ProductName)".Trim() -eq "Feather IDE" -and $file.Length -gt 10MB
    Add-Result -Id "A1" -Title "The installer file" -Expect "a Feather IDE setup program; README: unsigned unless a certificate is configured" `
        -Status $(if ($ok) { "pass" } else { "fail" }) -Output "gh attestation verify: $attestation" `
        -Observed "$($file.Name), $([math]::Round($file.Length / 1MB, 1)) MB, product '$("$($version.ProductName)".Trim())' $("$($version.ProductVersion)".Trim()), signature $signature, SHA256 $((Get-FileHash $Installer).Hash)"
}

if ($UpdateFrom) {
    Add-Result -Id "UP1" -Title "In-app update from an older version" -Expect "not tested yet" -Status note `
        -Observed "not implemented, skipped (-UpdateFrom $UpdateFrom)"
}

# ---------------------------------------------------------------- guest up
"restoring checkpoint '$Snapshot'"
try {
    Measure-Step "restore checkpoint" { Restore-Guest -Snapshot $Snapshot }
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
    $guestHome = $profileRun.Output.Trim()
    $app = New-AppSettings $guestHome
    Measure-Step "wait for the guest to be quiet" {
        $quiet = Wait-GuestIdle -BelowPercent 20 -TimeoutSec (30 * $Pace)
        Write-Timing -Kind wait -What "the guest's processors are quiet before the film" -Sec 0 -Deadline (30 * $Pace) -Met ($quiet -lt 20)
    }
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
        $blocked = $false
        Start-GuestExe -Exe "C:\Windows\explorer.exe" -Arguments $guestSetup
        $process = Wait-Until -What "the setup wizard's window" -TimeoutSec 40 -IntervalMs 1000 { Find-SetupWindow }
        if (-not $process) {
            # SmartScreen or the file-open warning. What a user does next
            # differs; the picture records it, and the mark is then removed.
            $blocked = $true
            $pictures += Shot "installer-blocked"
            Send-Keys "esc"
            Invoke-GuestScript -TimeoutSec 60 -Script "Unblock-File -LiteralPath '$guestSetup'" | Out-Null
            Start-GuestExe -Exe "C:\Windows\explorer.exe" -Arguments $guestSetup
            $process = Wait-Until -What "the setup wizard's window, unblocked" -TimeoutSec 40 -IntervalMs 1000 { Find-SetupWindow }
        }
        if ($process) {
            Show-GuestWindow -ProcessName $process | Out-Null
            Wait-ScreenSettled -TimeoutSec 5 -What "the licence page"
            $pictures += Shot "wizard-licence"
            Send-Keys "alt+a", "enter"
            Wait-ScreenSettled -TimeoutSec 4 -What "the folder page"
            $pictures += Shot "wizard-folder"
            Send-Keys "enter"
            Wait-ScreenSettled -TimeoutSec 4 -What "the tasks page"
            $pictures += Shot "wizard-tasks"
            Send-Keys "enter"
            $finished = @'
$setup = @(Get-Process -Name '__SETUP__*' -ErrorAction SilentlyContinue)
$busy = @(Get-CimInstance Win32_Process -Filter "Name='powershell.exe'" | Where-Object { $setup.Id -contains $_.ParentProcessId })
$shortcut = Get-ChildItem "$env:APPDATA\Microsoft\Windows\Start Menu\Programs" -Recurse -Filter 'Feather IDE.lnk'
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
            -Observed "wizard window: $(if ($process) { $process } else { 'none appeared' }); $(if ($blocked) { 'Windows held the download back first (see installer-blocked), its mark was removed; ' })installed: $installed; files: $(@($facts.files).Count); the wizard was ended on its last page"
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
        $problems = @()
        foreach ($file in "feathercode.exe", "bin\feathercode.exe", "bin\feathercode", "conpty.dll", "unins000.exe") {
            if ($facts.files -notcontains $file) { $problems += "no $file" }
        }
        if ($facts.onUserPath -ne 1) { $problems += "PATH entry $($facts.onUserPath) times" }
        if (-not ($facts.shortcuts | Where-Object { $_.target -eq "$($app.Target)\feathercode.exe" })) { $problems += "no Start menu shortcut to the program" }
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
        $ok = $run.Output -match [regex]::Escape("path=$($app.Target)\bin\feathercode.exe") -and $run.Output -match '(?m)^exit=0' -and $run.Output -match '(?m)^printed=Feather IDE '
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
                -Observed "the guest answered no command while the app was open (see P1); read the screenshot"
            return
        }
        $windows = @($facts.processes | Where-Object { $_.window })
        $ok = $windows.Count -ge 1 -and @($facts.consoles).Count -eq 0
        Add-Result -Id "E1" -Title "First start from the Start menu" -Expect "a window of the app opens, and no console window" `
            -Status $(if ($ok) { "pass" } else { "fail" }) -Shots @($search, $shot) `
            -Observed "processes: $(@($facts.processes).Count), with a window: $($windows.Count), title '$($windows.title -join ',')', console windows: $(@($facts.consoles) -join ', ')"
    }

    Test-Case "PG1" "Onboarding page" "Feather icon, no 'Sign In', no telemetry switches" {
        Add-Result -Id "PG1" -Title "Onboarding page" -Expect "Feather icon, no 'Sign In', no telemetry switches" -Status note -Shots @(Shot "onboarding") `
            -Observed "read the screenshot: the icon, the headline, no sign-in button or account entry anywhere in the window, no telemetry switches, no 'Zed' text"
    }

    $expectNetwork = "only api.github.com and cdn.agentclientprotocol.com, never a zed.dev host"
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
        $allowed = "api.github.com", "cdn.agentclientprotocol.com"
        $zed = @($queried + $cached | Where-Object { $_ -match '(^|\.)zed\.dev$' } | Sort-Object -Unique)
        $other = @($queried | Where-Object { $allowed -notcontains $_ -and $_ -ne "localhost" })
        $zedLines = @((Get-GuestText $app.Log) -split "`r?`n" | Where-Object { $_ -match 'zed\.dev' })
        $status = if ($zed) { "fail" } elseif (-not $queried) { "note" } elseif ($other) { "fail" } else { "pass" }
        Add-Result -Id "NET1" -Title "Hosts contacted at first run" -Expect $expectNetwork -Status $status `
            -Output "asked by the app: $($queried -join ', ')`nDNS cache of the guest: $($cached -join ', ')`nlog lines naming zed.dev:`n$($zedLines -join "`n")" `
            -Observed "asked by the app: $(if ($queried) { $queried -join ', ' } else { 'nothing attributed to its processes, so not proven' }); zed.dev: $(if ($zed) { $zed -join ', ' } else { 'none' }); log lines naming zed.dev: $($zedLines.Count)"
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

    Test-Case "H1" "Close the app" "Alt+F4 on every window ends all its processes" {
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
        Add-Result -Id "H1" -Title "Close the app" -Expect "Alt+F4 on every window ends all its processes" `
            -Status $(if (@($facts.processes).Count) { "fail" } else { "pass" }) -Shots @(Shot "after-close") `
            -Observed "processes left: $((@($facts.processes) | ForEach-Object { $_.name }) -join ', ')"
        Stop-App
    }

    # ---------------------------------------------------------------- I, restart
    Test-Case "I1" "Restart Windows" "nothing of the app starts by itself; it starts again from the Start menu" {
        Restart-Guest
        Wait-Guest -TimeoutSec 900
        Hold-For 40 -Reason "I1: nothing of the app may start by itself after a restart, which only a window of this length that is watched can show"
        $a = Shot "after-restart"
        $facts = Get-Facts "after-restart"
        $search = Start-FromStartMenu
        $b = Shot "start-after-restart"
        if ($starved) {
            Close-AppByKeyboard
            Add-Result -Id "I1" -Title "Restart Windows" -Expect "no autostart; the app starts again" -Status $(if (@($facts.processes).Count) { "fail" } else { "note" }) -Shots @($a, $search, $b) `
                -Observed "processes right after the restart: $(@($facts.processes).Count); read the screenshot for the second start"
            return
        }
        $second = Get-Facts "start-after-restart" -TimeoutSec 120
        $windows = @($second.processes | Where-Object { $_.window })
        $ok = @($facts.processes).Count -eq 0 -and $windows.Count -ge 1
        Add-Result -Id "I1" -Title "Restart Windows" -Expect "no autostart; the app starts again" -Status $(if ($ok) { "pass" } else { "fail" }) -Shots @($a, $search, $b) `
            -Observed "processes right after the restart: $(@($facts.processes).Count); windows after starting it again: $($windows.Count), title '$($windows.title -join ',')'"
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
            -Observed "main processes before: $running; $($run.Output); outcome: $(if ($gone) { 'removed' } elseif ($whole) { 'refused, install untouched' } else { 'half removed' }); files now: $(@($facts.files).Count) of $(@($before.files).Count)"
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
} finally {
    # ------------------------------------------------------------ wrap up
    if ((Get-VmState) -eq "Running") {
        foreach ($guestFile in $app.Log, "C:\vmtest\setup-*.log", "C:\vmtest\uninstall*.log") {
            try { Copy-FromGuest -GuestPath $guestFile -Destination $logs } catch { "not copied from the guest: ${guestFile}: $($_.Exception.Message)" }
        }
    }
    Stop-Recording
    if (-not $KeepRunning) { Stop-Guest } else { Stop-GuestAgent }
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
