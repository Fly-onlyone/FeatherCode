# The groups T5 to T14 of test-feather.ps1, which dot-sources this file and then
# package-groups.ps1 with the groups T15 to T30. It only
# defines functions, so that the parts that need no guest (the test projects,
# the git download, the archive check) can be run by themselves.
#
# Keys are read from assets\keymaps (default-windows, linux\jetbrains, then
# feather\*, the last one winning); an action without a key is run by its name
# from the command palette (Ctrl+Shift+A).

# ---------------------------------------------------------------- host parts

# The portable git that goes into the guest, which has none. Downloaded once
# from the latest release of git-for-windows and kept in -Folder.
function Get-MinGit {
    param([Parameter(Mandatory)][string]$Folder)
    $pattern = '^MinGit-[\d.]+-64-bit\.zip$'
    $found = Get-ChildItem $Folder -Filter "MinGit-*.zip" -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match $pattern } | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($found) { return $found.FullName }
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/git-for-windows/git/releases/latest" -TimeoutSec 60
    $asset = $release.assets | Where-Object { $_.name -match $pattern } | Select-Object -First 1
    if (-not $asset) { throw "the latest release of git-for-windows has no 64-bit MinGit" }
    New-Item -ItemType Directory -Force $Folder | Out-Null
    $target = Join-Path $Folder $asset.name
    $partial = "$target.partial"
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $partial -TimeoutSec 180
    if ("$($asset.digest)" -like "sha256:*") {
        $hash = (Get-FileHash $partial -Algorithm SHA256).Hash
        if ($hash -ne $asset.digest.Substring(7)) {
            Remove-Item -LiteralPath $partial -Force
            throw "the downloaded $($asset.name) does not have the SHA256 of the release"
        }
    }
    Move-Item -LiteralPath $partial -Destination $target -Force
    $target
}

# What the sync archive holds: its entries, whether -Secret is in any of them
# (or in the raw bytes), and whether -Setting is.
function Test-SyncArchive {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][string]$Secret, [Parameter(Mandatory)][string]$Setting)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $names = @()
    $secretIn = @()
    $settingIn = @()
    $zip = [System.IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $Path).Path)
    try {
        foreach ($entry in $zip.Entries) {
            $names += $entry.FullName
            $reader = [System.IO.StreamReader]::new($entry.Open())
            try { $text = $reader.ReadToEnd() } finally { $reader.Dispose() }
            if ($text.Contains($Secret) -or $entry.FullName.Contains($Secret)) { $secretIn += $entry.FullName }
            if ($text.Contains($Setting)) { $settingIn += $entry.FullName }
        }
    } finally {
        $zip.Dispose()
    }
    if ([System.Text.Encoding]::UTF8.GetString([System.IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $Path).Path)).Contains($Secret)) {
        $secretIn += "(the raw bytes)"
    }
    [pscustomobject]@{ Entries = $names; SecretIn = $secretIn; SettingIn = $settingIn }
}

# Code for Windows PowerShell that makes the test project anew: made-up files,
# run configurations and a file template in .idea, and a Git repository with a
# branch, three commits on main and three uncommitted changes. -GitFolder is put
# in front of PATH; empty uses what PATH has.
function Get-ProjectFixture {
    param([Parameter(Mandatory)][string]$Project, [string]$GitFolder = "")
    @'
$ErrorActionPreference = 'Continue'
$project = '__PROJECT__'
if ('__GIT__') { $env:Path = '__GIT__;' + $env:Path }
if (Test-Path -LiteralPath $project) { Remove-Item -LiteralPath $project -Recurse -Force }
function Write-Lines([string]$Name, [string[]]$Lines) {
    $path = Join-Path $project $Name
    New-Item -ItemType Directory -Force (Split-Path -Parent $path) | Out-Null
    [IO.File]::WriteAllText($path, (($Lines -join "`n") + "`n"))
}
Write-Lines '.gitignore' @('.idea/workspace.xml', '.idea/shelf/', 'run-output.txt')
Write-Lines '.idea\.name' @('vm-sample')
Write-Lines '.idea\runConfigurations\Write_marker.xml' @(
    '<component name="ProjectRunConfigurationManager">',
    '  <configuration default="false" name="Write marker" type="ShConfigurationType">',
    '    <option name="SCRIPT_TEXT" value="Set-Content -Path run-output.txt -Value (''feather-run-'' + (6 * 7)); Write-Output (''feather-run-shown-'' + (6 * 7))" />',
    '    <option name="SCRIPT_WORKING_DIRECTORY" value="$PROJECT_DIR$" />',
    '    <option name="EXECUTE_SCRIPT_FILE" value="false" />',
    '    <envs />',
    '    <method v="2" />',
    '  </configuration>',
    '</component>')
Write-Lines '.idea\runConfigurations\Show_versions.xml' @(
    '<component name="ProjectRunConfigurationManager">',
    '  <configuration default="false" name="Show versions" type="ShConfigurationType">',
    '    <option name="SCRIPT_TEXT" value="git --version" />',
    '    <option name="SCRIPT_WORKING_DIRECTORY" value="$PROJECT_DIR$" />',
    '    <option name="EXECUTE_SCRIPT_FILE" value="false" />',
    '    <envs />',
    '    <method v="2" />',
    '  </configuration>',
    '</component>')
Write-Lines '.idea\fileTemplates\Vm note.txt' @('note ${NAME} of ${PROJECT_NAME}')
Write-Lines 'alpha.txt' @('alpha original')
Write-Lines 'beta.txt' @('beta original')
Write-Lines 'gamma.txt' @('gamma original')
Write-Lines 'notes.md' @('# Notes', '', 'first note')
Write-Lines 'src\main.rs' @(
    '// TODO: greet the visitor by name',
    'fn main() {',
    '    let shapes = shapes::sample();',
    '    println!("{}", shapes.len());',
    '}')
Write-Lines 'src\shapes.rs' @(
    'pub struct Square {',
    '    pub side: f64,',
    '}',
    '',
    'impl Square {',
    '    pub fn area(&self) -> f64 {',
    '        self.side * self.side',
    '    }',
    '',
    '    pub fn perimeter(&self) -> f64 {',
    '        4.0 * self.side',
    '    }',
    '}',
    '',
    '// TODO: round shapes',
    'pub fn sample() -> Vec<Square> {',
    '    vec![Square { side: 1.0 }, Square { side: 2.0 }]',
    '}')
Write-Lines 'src\brackets.rs' @(
    'fn nested() {',
    '      let table = vec![((1, [2, {3 + (4 * [5, 6][0])}]), {[(7)]})];',
    '  if true {',
    '            if table.len() > 0 {',
    ' for row in &table {',
    '        println!("{}", {{{ table.len() + (row.1[0] * (2 + [1][0])) }}});',
    '   }',
    '      }',
    ' }',
    '}')

if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
    'git=missing'
} else {
Set-Location -LiteralPath $project
function Invoke-Git {
    $said = & git @args 2>&1
    if ($LASTEXITCODE) { throw "git $args failed: $said" }
}
function Save-Commit([string]$Message, [int]$Day) {
    $env:GIT_AUTHOR_DATE = $env:GIT_COMMITTER_DATE = "2026-01-0${Day}T10:00:00"
    Invoke-Git add -A
    Invoke-Git commit -q -m $Message
}
Invoke-Git init -q -b main
Invoke-Git config user.name 'Vm Tester'
Invoke-Git config user.email 'vm@example.invalid'
Invoke-Git config core.autocrlf false
Invoke-Git config commit.gpgsign false
Save-Commit 'Initial commit' 1
Invoke-Git switch -q -c feature/shapes
Write-Lines 'feature.txt' @('a feature')
Save-Commit 'Feature shapes' 2
Invoke-Git switch -q main
Write-Lines 'notes.md' @('# Notes', '', 'first note', 'second note')
Save-Commit 'Second change' 3
Write-Lines 'delta.txt' @('delta')
Save-Commit 'Third change' 4
Write-Lines 'alpha.txt' @('alpha original', 'alpha changed')
Write-Lines 'beta.txt' @('beta original', 'beta changed')
Write-Lines 'gamma.txt' @('gamma original', 'gamma changed')
"commits=$(@(git log --all --format=%H).Count)"
'git=ready'
}
$global:LASTEXITCODE = 0
'@.Replace('__PROJECT__', $Project).Replace('__GIT__', $GitFolder)
}

# Code for Windows PowerShell that writes a made-up JetBrains configuration
# folder below -Root (%APPDATA%\JetBrains in the guest).
function Get-JetbrainsFixture {
    param([Parameter(Mandatory)][string]$Root)
    @'
$ide = Join-Path '__ROOT__' 'IntelliJIdea2026.2'
function Write-Lines([string]$Name, [string[]]$Lines) {
    $path = Join-Path $ide $Name
    New-Item -ItemType Directory -Force (Split-Path -Parent $path) | Out-Null
    [IO.File]::WriteAllText($path, (($Lines -join "`n") + "`n"))
}
Write-Lines 'options\windows\keymap.xml' @(
    '<application><component name="KeymapManager"><active_keymap name="VM Child" /></component></application>')
Write-Lines 'options\colors.scheme.xml' @(
    '<application><component name="EditorColorsManagerImpl"><global_color_scheme name="VM Night" /></component></application>')
Write-Lines 'keymaps\VM Child.xml' @(
    '<keymap version="1" name="VM Child" parent="$default">',
    '  <action id="GotoFile">',
    '    <keyboard-shortcut first-keystroke="control alt shift K" />',
    '  </action>',
    '  <action id="GotoLine">',
    '    <keyboard-shortcut first-keystroke="control alt shift L" />',
    '  </action>',
    '</keymap>')
Write-Lines 'colors\_@user_VM Night.icls' @(
    '<scheme name="_@user_VM Night" version="142" parent_scheme="Darcula">',
    '  <colors>',
    '    <option name="CARET_COLOR" value="ff8800" />',
    '    <option name="GUTTER_BACKGROUND" value="202020" />',
    '  </colors>',
    '  <attributes>',
    '    <option name="TEXT"><value><option name="FOREGROUND" value="c0c0c0" /><option name="BACKGROUND" value="14141e" /></value></option>',
    '    <option name="DEFAULT_KEYWORD"><value><option name="FOREGROUND" value="ff55aa" /><option name="FONT_TYPE" value="1" /></value></option>',
    '  </attributes>',
    '</scheme>')
'jetbrains=ready'
'@.Replace('__ROOT__', $Root)
}

# ---------------------------------------------------------------- guest helpers
# They use what test-feather.ps1 has: $app, $guestHome, $guestSetup, $logs,
# Add-Result, Shot and the helpers of Vm.ps1.

$script:guestGit = "C:\vmtest\git\cmd"
$script:gitZipPath = $null
$script:gitProblem = ""
$script:gitInstalled = $false
$script:openProject = ""
$script:openedProjects = [System.Collections.Generic.List[string]]::new()
# A folder that a group puts in front of the app's PATH, for its made-up programs.
$script:guestExtraPath = ""

# -Only names cases, and steps of a group as "T46.3": the group then runs with its setup and those
# steps. "T6.4" is a group of its own.
function Test-Selected {
    param([string]$Id)
    (-not $Only -or $Only -contains $Id -or (@($Only -like "$Id.*" -ne "T6.4").Count -gt 0)) -and -not ($Skip | Where-Object { $Id -like $_ })
}

# Before the guest starts, so that a download that fails is known at once.
function Initialize-FeatureGroups {
    param([string]$GitZip, [string]$Cache)
    $withGit = @("T14", "T8", "T5", "T9", "T10") + @($script:packageGroups | ForEach-Object { $_.Id })
    if (-not ($withGit | Where-Object { Test-Selected $_ })) { return }
    try {
        $script:gitZipPath = if ($GitZip) { (Resolve-Path -LiteralPath $GitZip).Path } else { Get-MinGit -Folder $Cache }
    } catch {
        $script:gitProblem = $_.Exception.Message
        Write-Host "no git for the guest: $($script:gitProblem)"
    }
}

function Invoke-GuestCode {
    param([Parameter(Mandatory)][string]$Code, [int]$TimeoutSec = 90, [switch]$InProcess, [switch]$Background)
    $run = Invoke-GuestScript -TimeoutSec $TimeoutSec -InProcess:$InProcess -Background:$Background -Script $Code
    if (-not $run.Completed -or $run.ExitCode -ne 0) { throw "guest script failed: $($run.Output) $($run.Stderr)" }
    $run.Output
}

function Set-GuestFile {
    param([string]$Path, [string]$Text)
    $code = @'
New-Item -ItemType Directory -Force (Split-Path -Parent '__PATH__') | Out-Null
[IO.File]::WriteAllBytes('__PATH__', [Convert]::FromBase64String('__DATA__'))
'@.Replace('__PATH__', $Path).Replace('__DATA__', [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($Text)))
    [void](Invoke-GuestCode -Code $code -InProcess)
}

# Git's answer in the guest, one text.
function Get-GuestGit {
    param([string]$Project, [string]$Arguments)
    $code = "`$env:Path = '$($script:guestGit);' + `$env:Path`nSet-Location -LiteralPath '$Project'`ngit --no-optional-locks $Arguments"
    (Invoke-GuestCode -Code $code).Trim()
}

# The settings every group starts from: no trust question, nothing restored,
# no language server downloaded or started.
function Set-GuestSettings {
    param([hashtable]$Extra = @{})
    $settings = @{
        session                = @{ trust_all_worktrees = $true }
        restore_on_startup     = "empty_tab"
        enable_language_server = $false
        auto_update            = $false
    }
    foreach ($key in $Extra.Keys) { $settings[$key] = $Extra[$key] }
    Set-GuestFile "$guestHome\AppData\Roaming\FeatherCode\settings.json" ($settings | ConvertTo-Json -Depth 10)
}

# The groups can be chosen alone, so each installs the app when it is missing.
function Install-IfMissing {
    # For the tray program too: Feather starts it with the variables of the user, not with its own.
    [void](Invoke-GuestCode -Code "if (-not [Environment]::GetEnvironmentVariable('ZED_EXPERIMENTAL_A11Y', 'User')) { [Environment]::SetEnvironmentVariable('ZED_EXPERIMENTAL_A11Y', '1', 'User') }" -InProcess)
    $there = "there=`$(Test-Path '$($app.Target)\feathercode.exe')"
    if ((Invoke-GuestCode -Code "`"$there`"" -InProcess) -match "there=True") { return }
    $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-groups"
    if ($run.Output -notmatch 'setup exit: 0') { throw "the silent install failed: $($run.Output)" }
}

function Install-GuestGit {
    if ($script:gitInstalled) { return }
    if (-not $script:gitZipPath) { throw "there is no git for the guest: $($script:gitProblem)" }
    Copy-ToGuest -Path $script:gitZipPath -GuestDirectory "C:\vmtest\download"
    $code = @'
New-Item -ItemType Directory -Force 'C:\vmtest\git' | Out-Null
& "$env:SystemRoot\System32\tar.exe" -xf 'C:\vmtest\download\__ZIP__' -C 'C:\vmtest\git'
if ($LASTEXITCODE) { throw "tar failed with $LASTEXITCODE" }
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
[Environment]::SetEnvironmentVariable('Path', ("$path".TrimEnd(';') + ';__GIT__'), 'User')
& '__GIT__\git.exe' --version
'@.Replace('__ZIP__', (Split-Path -Leaf $script:gitZipPath)).Replace('__GIT__', $script:guestGit)
    [void](Invoke-GuestCode -Code $code -TimeoutSec 120)
    $script:gitInstalled = $true
}

# Start the app on a project, or take the one that runs on it. Started from a
# guest script, so that the app's PATH holds the guest's git for certain.
function Start-Feather {
    param([Parameter(Mandatory)][string]$Project)
    if ($script:openProject -eq $Project -and @(Get-AppWindows).Count) {
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        return
    }
    Stop-App
    $folders = @($script:guestExtraPath, $script:guestGit | Where-Object { $_ }) -join ";"
    # Without this variable the app gives UI Automation nothing but the dialogs of Windows.
    $code = @'
$env:Path = '__FOLDERS__;' + $env:Path
$env:ZED_EXPERIMENTAL_A11Y = '1'
Start-Process -FilePath '__EXE__' -ArgumentList '"__PROJECT__"'
'@.Replace('__FOLDERS__', $folders).Replace('__EXE__', "$($app.Target)\feathercode.exe").Replace('__PROJECT__', $Project)
    [void](Invoke-GuestCode -Code $code)
    if (-not (Wait-Until -What "the app's window on the project" -TimeoutSec 60 -IntervalMs 700 { @(Get-AppWindows).Count })) {
        throw "no window of the app 60 s after starting it on $Project"
    }
    Wait-ScreenStill -TimeoutSec 20 -MinSec 3 -QuietMs 2000 -What "the project is drawn"
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Wait-ScreenSettled -TimeoutSec 3 -What "the window has the focus"
    $script:openProject = $Project
    $script:openedProjects.Add($Project)
}

function Invoke-Palette {
    param([string]$Name)
    Send-Keys "ctrl+shift+a"
    Wait-ScreenSettled -TimeoutSec 3 -What "the command palette opens"
    Send-Text $Name
    Wait-ScreenSettled -TimeoutSec 3 -MinSec 0.7 -What "the command '$Name' is listed"
    Send-Keys "enter"
    Wait-ScreenSettled -TimeoutSec 4 -What "the command '$Name' has run"
}

# Every accessible name of the app's windows with the middle of its control, once
# one of them is like -Until or the time is used up. -Dialog looks only into the
# question and file windows of Windows.
function Get-AppElements {
    param([string]$Until = "*", [switch]$Dialog, [string]$ProcessName = $app.Process, [int]$TimeoutSec = 8)
    $code = $script:GuestTypes + "`n" + @'
[void][VmTest.Windows]::SetProcessDPIAware()
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$automation = [System.Windows.Automation.AutomationElement]
$everything = [System.Windows.Automation.Condition]::TrueCondition
$isDialog = New-Object System.Windows.Automation.PropertyCondition($automation::ClassNameProperty, '#32770')
$deadline = (Get-Date).AddSeconds(__TIMEOUT__)
do {
    $ids = @(Get-Process -Name '__PROCESS__' -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    $lines = New-Object System.Collections.Generic.List[string]
    $found = $false
    foreach ($window in $automation::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $everything)) {
        if ($ids -notcontains $window.Current.ProcessId) { continue }
        $roots = @($window)
        # An owned window is a child of its owner in this tree.
        if (__DIALOG__) { $roots = @($window.FindAll([System.Windows.Automation.TreeScope]::Subtree, $isDialog)) }
        foreach ($root in $roots) {
            foreach ($element in $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $everything)) {
                $name = $element.Current.Name -replace '\s+', ' '
                if (-not $name) { continue }
                $area = $element.Current.BoundingRectangle
                if ($area.IsEmpty -or $area.Width -le 0) { continue }
                $lines.Add("$([int]($area.X + $area.Width / 2))`t$([int]($area.Y + $area.Height / 2))`t$name")
                if ($name -like '__UNTIL__') { $found = $true }
            }
        }
    }
    if (-not $found) { Start-Sleep -Milliseconds 400 }
} while (-not $found -and (Get-Date) -lt $deadline)
$data = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($lines -join "`n")))
for ($at = 0; $at -lt $data.Length; $at += 4000) { 'data=' + $data.Substring($at, [Math]::Min(4000, $data.Length - $at)) }
'listed'
'@.Replace('__TIMEOUT__', "$TimeoutSec").Replace('__PROCESS__', $ProcessName).Replace('__DIALOG__', "`$$($Dialog.IsPresent)").Replace('__UNTIL__', $Until.Replace("'", "''"))
    # In the helper's own process: a new PowerShell for each look costs seconds.
    $run = Invoke-GuestScript -InProcess -TimeoutSec ($TimeoutSec + 45) -Script $code
    if ($run.Output -notmatch '(?m)^listed') { throw "the guest did not list the app's controls: $($run.Output) $($run.Stderr)" }
    $data = @($run.Output -split "`r?`n" | Where-Object { $_ -like "data=*" } | ForEach-Object { $_.Substring(5) }) -join ""
    foreach ($line in [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($data)) -split "`n") {
        $x, $y, $name = $line -split "`t", 3
        if ($name) { [pscustomobject]@{ X = [int]$x; Y = [int]$y; Name = $name } }
    }
}

# A control of the app found by its accessible name through UI Automation, and
# clicked with the mouse. $false when the tree does not give it, so that the
# caller can fall back to the keyboard. The names seen are then in
# $script:seenNames, and after a hit its middle is in $script:namedPoint.
function Invoke-NamedControl {
    param([string]$Name, [string]$ProcessName = $app.Process, [int]$TimeoutSec = 8, [switch]$NoClick, [switch]$Dialog,
        [ValidateSet("left", "right")][string]$Button = "left")
    $elements = @(Get-AppElements -Until $Name -ProcessName $ProcessName -TimeoutSec $TimeoutSec -Dialog:$Dialog)
    $script:seenNames = @($elements | ForEach-Object { $_.Name })
    $script:namedPoint = $elements | Where-Object { $_.Name -like $Name } | Select-Object -First 1
    if (-not $script:namedPoint) { return $false }
    if (-not $NoClick) { Send-Click -X $script:namedPoint.X -Y $script:namedPoint.Y -Button $Button }
    $true
}

# ---------------------------------------------------------------- steps

# The deadlines of the groups and steps count the seconds that the computer was awake:
# one that sleeps during a run takes no time from a step.
Add-Type -Namespace VmHost -Name Clock -MemberDefinition '[DllImport("kernel32.dll")] public static extern bool QueryUnbiasedInterruptTime(out ulong time);'
function Get-AwakeSeconds {
    $time = [uint64]0
    if (-not [VmHost.Clock]::QueryUnbiasedInterruptTime([ref]$time)) { throw "Windows did not give the time it was awake" }
    $time / 1e7
}

$script:groupEnd = [double]::MaxValue
$script:stepEnd = [double]::MaxValue

function Start-GroupClock {
    param([double]$Minutes)
    $script:groupEnd = (Get-AwakeSeconds) + 60 * $Minutes * $Pace
    $script:stepProject = ""
}

# One step of a group, with its own result and time limit. A step that fails
# does not stop the next one.
function Invoke-Step {
    param([string]$Id, [string]$Title, [string]$Expect, [int]$LimitSec, [scriptblock]$Body, [switch]$Setup)
    $parent = $Id -replace '\.[^.]+$', ''
    if (-not $Setup -and $Only -and $Only -notcontains $parent -and $Only -like "$parent.*" -and $Only -notcontains $Id) { return }
    if ((Get-AwakeSeconds) -ge $script:groupEnd) {
        Add-Result -Id $Id -Title $Title -Expect $Expect -Status inconclusive -Observed "not run: the group's time was used up, or its setup failed"
        return
    }
    $script:stepEnd = (Get-AwakeSeconds) + $LimitSec * $Pace
    $script:pictures = [System.Collections.Generic.List[string]]::new()
    $script:verdict = $null
    $first = $results.Count
    $began = Get-Date
    $group = $script:Timing.Case
    $script:Timing.Case = $Id
    try {
        if (-not $Setup) {
            # A crash of an earlier step must not take this one with it.
            if ($script:stepProject -and -not @(Get-AppWindows).Count) {
                $script:openProject = ""
                Start-Feather $script:stepProject
            }
            Send-Keys "esc", "esc"
        }
        & $Body
        if (-not $script:verdict) { throw "the step gave no verdict" }
        Add-Result -Id $Id -Title $Title -Expect $Expect -Status $script:verdict.Status -Observed $script:verdict.Observed `
            -Output $script:verdict.Output -Shots @($script:pictures)
    } catch {
        try { Add-Picture "$Id-error" } catch { Write-Host "no picture: $($_.Exception.Message)" }
        Add-Result -Id $Id -Title $Title -Expect $Expect -Status error -Observed "the harness failed: $($_.Exception.Message)" -Shots @($script:pictures)
        if ($Setup) { $script:groupEnd = Get-AwakeSeconds }
    } finally {
        Add-ErrorCheck $Id
        $ended = Get-Date
        for ($i = $first; $i -lt $results.Count; $i++) {
            $results[$i] | Add-Member -NotePropertyName started -NotePropertyValue $began.ToString("o") -Force
            $results[$i] | Add-Member -NotePropertyName ended -NotePropertyValue $ended.ToString("o") -Force
            $results[$i] | Add-Member -NotePropertyName seconds -NotePropertyValue ([math]::Round(($ended - $began).TotalSeconds, 1)) -Force
        }
        Save-Results
        Write-Timing -Kind case -What $Id -Sec ($ended - $began).TotalSeconds
        $script:Timing.Case = $group
    }
}

function Add-Picture {
    param([string]$Name)
    $script:pictures.Add((Shot $Name))
}

# A picture for the user guide, under a name without the run's number.
function Add-GuidePicture {
    param([string]$Name)
    Save-Screenshot (Join-Path $shots "$Name.png") | Out-Null
    $script:pictures.Add("$Name.png")
}

function Set-Verdict {
    param([string]$Status, [string]$Observed, [string]$Output = "")
    $script:verdict = @{ Status = $Status; Observed = $Observed; Output = $Output }
}

function Set-Check {
    param([bool]$Ok, [string]$Observed, [string]$Output = "")
    Set-Verdict -Status $(if ($Ok) { "pass" } else { "fail" }) -Observed $Observed -Output $Output
}

# Wait-Until within what is left of the step's time.
function Wait-Step {
    param([string]$What, [double]$Seconds, [scriptblock]$Until)
    $remaining = ($script:stepEnd - (Get-AwakeSeconds)) / $Pace
    if ($remaining -le 0) { throw "the step ran out of time before: $What" }
    [bool](Wait-Until -What $What -TimeoutSec ([math]::Min($Seconds, $remaining)) -IntervalMs 700 $Until)
}

# ---------------------------------------------------------------- T8 and T5
# -ClearScratches is for the group that checks a scratch file of its own. Another group must
# not remove one that a window of that group still shows: opening it again logs an error.
function Start-SampleProject {
    param([string]$Project, [switch]$ClearScratches)
    Install-IfMissing
    if (-not $script:gitProblem) { Install-GuestGit }
    Stop-App
    $script:openProject = ""
    $made = Invoke-GuestCode -Code (Get-ProjectFixture -Project $Project -GitFolder $script:guestGit) -TimeoutSec 120
    Set-GuestSettings
    $old = "`"`$env:APPDATA\FeatherCode\keymap.json`""
    if ($ClearScratches) { $old += ", `"`$env:LOCALAPPDATA\FeatherCode\scratches\*`"" }
    [void](Invoke-GuestCode -Code "Remove-Item $old -Force -ErrorAction SilentlyContinue" -InProcess)
    Start-Feather $Project
    $script:stepProject = $Project
    $made
}

function Invoke-ToolsGroup {
    $project = "$guestHome\Documents\Feather tools"
    $shapes = "$project\src\shapes.rs"
    $main = "$project\src\main.rs"
    Start-GroupClock 5.5

    Invoke-Step -Id "T8.0" -Title "Sample project with .idea and Git" -Expect "the app opens it" -LimitSec 180 -Setup {
        $made = Start-SampleProject $project -ClearScratches
        Add-Picture "tools-project"
        Set-Check ($made -match 'git=ready') "project opened; $(($made -split "`r?`n") -join '; ')"
    }

    Invoke-Step -Id "T8.1" -Title "Structure tool window and file structure popup" -Expect "choosing 'perimeter' in Ctrl+F12 puts the caret on that method" -LimitSec 60 {
        Open-InApp $shapes
        Send-Keys "alt+7"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Structure tool window"
        Add-Picture "structure-window"
        Send-Keys "alt+7"
        # The focus is back in the editor only after the window is gone.
        Wait-ScreenSettled -TimeoutSec 3 -What "the Structure tool window is closed"
        Send-Keys "ctrl+f12"
        Wait-ScreenSettled -TimeoutSec 4 -What "the file structure popup"
        Add-Picture "structure-popup"
        Send-Text "perimeter"
        Wait-ScreenSettled -TimeoutSec 3 -What "the symbol is filtered"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 3 -What "the caret is on the symbol"
        Send-Keys "end"
        Send-Text " // VMSTRUCT"
        Send-Keys "ctrl+s"
        [void](Wait-Step "the marker is saved" 8 { (Get-GuestText $shapes) -cmatch 'VMSTRUCT' })
        $line = @((Get-GuestText $shapes) -split "`r?`n" | Where-Object { $_ -cmatch 'VMSTRUCT' }) -join "; "
        Set-Check ($line -match 'fn perimeter') "line with the marker: '$line'"
    }

    Invoke-Step -Id "T8.2" -Title "TODO tool window" -Expect "it lists the comments, and Enter opens the first at its line" -LimitSec 45 {
        Open-InApp $shapes
        Invoke-Palette "feather todo: toggle focus"
        Wait-ScreenSettled -TimeoutSec 5 -What "the TODO items are listed"
        Add-Picture "todo-window"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the TODO's file opens"
        Send-Keys "end"
        Send-Text " VMTODO"
        Send-Keys "ctrl+s"
        [void](Wait-Step "the marker is saved" 8 { (Get-GuestText $main) -cmatch 'VMTODO' })
        $line = @((Get-GuestText $main) -split "`r?`n" | Where-Object { $_ -cmatch 'VMTODO' }) -join "; "
        Set-Check ($line -match 'TODO: greet') "line with the marker in src\main.rs: '$line'"
    }

    Invoke-Step -Id "T8.3" -Title "Bookmarks tool window" -Expect "Enter in the tool window goes back to the bookmarked line 4" -LimitSec 60 {
        Open-InApp $main
        Send-Keys "ctrl+g"
        Send-Text "4"
        Send-Keys "enter"
        Send-Keys "ctrl+f11"
        Wait-ScreenSettled -TimeoutSec 3 -What "the digits and letters are offered"
        # A mnemonic is one key and closes the popup. The popup takes keys, not text that
        # comes with no key.
        Send-Keys "m"
        Wait-ScreenSettled -TimeoutSec 3 -What "the popup closes"
        Send-Keys "ctrl+g"
        Send-Text "1"
        Send-Keys "enter"
        Send-Keys "alt+2"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Bookmarks tool window"
        Add-Picture "bookmarks-window"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the bookmark opens"
        Send-Keys "end"
        Send-Text " // VMBOOK"
        Send-Keys "ctrl+s"
        [void](Wait-Step "the marker is saved" 8 { (Get-GuestText $main) -cmatch 'VMBOOK' })
        $lines = @((Get-GuestText $main) -split "`r?`n")
        $at = 1 + [array]::FindIndex([string[]]$lines, [Predicate[string]] { param($line) $line -cmatch 'VMBOOK' })
        Set-Check ($at -eq 4) "the marker typed after Enter in the tool window is on line $at; read the picture for the mnemonic M"
    }

    Invoke-Step -Id "T8.4" -Title "Run configurations dialog" -Expect "it shows the configurations of .idea\runConfigurations" -LimitSec 40 {
        Open-InApp $main
        Invoke-Palette "feather run: edit configurations"
        Wait-ScreenSettled -TimeoutSec 4 -What "the dialog is drawn"
        Add-Picture "run-configurations-dialog"
        Send-Keys "esc"
        Set-Verdict -Status note -Observed "read the picture: 'Write marker' and 'Show versions', and the fields of a Shell Script configuration"
    }

    Invoke-Step -Id "T8.5" -Title "Run a shell script configuration" -Expect "the script runs in the Run window and writes run-output.txt" -LimitSec 70 {
        $output = "$project\run-output.txt"
        Open-InApp $main
        Send-Keys "alt+shift+f10"
        Wait-ScreenSettled -TimeoutSec 4 -What "the list of run configurations"
        Add-Picture "run-list"
        Send-Text "Write marker"
        Wait-ScreenSettled -TimeoutSec 3 -MinSec 0.7 -What "the configuration is listed"
        Send-Keys "enter"
        $ran = Wait-Step "the script's file is written" 40 { (Get-GuestText $output) -match 'feather-run-42' }
        Wait-ScreenSettled -TimeoutSec 4 -What "the Run window shows the output"
        Add-Picture "run-window-output"
        Set-Check $ran "run-output.txt: '$((Get-GuestText $output).Trim())'; read the second picture for 'feather-run-shown-42' in the Run window and the name on the run widget"
    }

    Invoke-Step -Id "T8.6" -Title "New file from a template" -Expect "the project's template 'Vm note' is offered and its variables are filled in" -LimitSec 50 {
        Open-InApp $main
        Send-Keys "alt+1"
        Wait-ScreenSettled -TimeoutSec 3 -What "the project tool window has the focus"
        Send-Keys "alt+insert"
        Wait-ScreenSettled -TimeoutSec 4 -What "the New list"
        Add-Picture "new-menu"
        Send-Text "Vm note"
        Wait-ScreenSettled -TimeoutSec 3 -MinSec 0.7 -What "the template is listed"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the name is asked for"
        Send-Text "vm_note"
        Send-Keys "enter"
        $find = "Get-ChildItem -LiteralPath '$project' -Recurse -File -Filter 'vm_note.txt' | ForEach-Object { 'file=' + `$_.FullName; 'text=' + [IO.File]::ReadAllText(`$_.FullName).Trim() }"
        $script:found = ""
        [void](Wait-Step "the file of the template" 12 { $script:found = Invoke-GuestCode -Code $find; $script:found -match 'text=note ' })
        Add-Picture "new-from-template"
        Set-Check ($script:found -match '(?m)^text=note vm_note of vm-sample\s*$') "$(($script:found -split "`r?`n") -join '; ')"
    }

    Invoke-Step -Id "T8.7" -Title "Scratch file" -Expect "Ctrl+Alt+Shift+Insert makes a scratch file outside the project" -LimitSec 45 {
        Open-InApp $main
        Send-Keys "ctrl+alt+shift+insert"
        Wait-ScreenSettled -TimeoutSec 4 -What "the list of languages"
        Add-Picture "scratch-languages"
        Send-Text "Markdown"
        Wait-ScreenSettled -TimeoutSec 3 -MinSec 0.7 -What "the language is listed"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 5 -What "the scratch file opens"
        Send-Text "VMSCRATCH "
        Send-Keys "ctrl+s"
        $read = "Get-ChildItem `"`$env:LOCALAPPDATA\FeatherCode\scratches`" -File -ErrorAction SilentlyContinue | ForEach-Object { `$_.Name + ': ' + [IO.File]::ReadAllText(`$_.FullName) }"
        $script:found = ""
        [void](Wait-Step "the scratch file is saved" 10 { $script:found = Invoke-GuestCode -Code $read; $script:found -cmatch 'VMSCRATCH' })
        Add-Picture "scratch-file"
        Set-Check ($script:found -cmatch '\.md: VMSCRATCH') "scratches folder: $script:found"
    }
}

function Invoke-EditorGroup {
    $project = "$guestHome\Documents\Feather tools"
    $brackets = "$project\src\brackets.rs"
    Start-GroupClock 2

    Invoke-Step -Id "T5.0" -Title "A file with nested brackets and wrong indentation" -Expect "it opens" -LimitSec 90 -Setup {
        if ($script:openProject -eq $project -and @(Get-AppWindows).Count) {
            $script:stepProject = $project
        } else {
            [void](Start-SampleProject $project)
        }
        Open-InApp $brackets
        Invoke-Palette "workspace: close all docks"
        Add-Picture "brackets-default-theme"
        Set-Verdict -Status note -Observed "read the picture: bracket colours by depth, indentation colours, in the default theme"
    }

    $looks = @(
        @{ Id = "T5.1"; Title = "Light theme"; Picture = "theme-light"; Extra = @{ theme = "Material Lighter" } },
        @{ Id = "T5.2"; Title = "Contrast theme"; Picture = "theme-contrast"; Extra = @{ theme = "Material Darker Contrast" } },
        @{ Id = "T5.3"; Title = "Indentation colours on the guides"; Picture = "indent-colours"
            Extra = @{ theme = "Material Lighter Contrast"; indent_guides = @{ enabled = $true; coloring = "indent_aware"; background_coloring = "indent_aware"; line_width = 2 } }
        }
    )
    foreach ($look in $looks) {
        Invoke-Step -Id $look.Id -Title $look.Title -Expect "the editor changes its colours as the settings say" -LimitSec 30 {
            $before = Get-ScreenFrame
            Set-GuestSettings $look.Extra
            $changed = Wait-ScreenChange -TimeoutSec 10 -Since $before -Tolerance 0.02 -What "the new colours" -PassThru
            Wait-ScreenSettled -TimeoutSec 3 -What "the colours are drawn"
            Add-Picture $look.Picture
            Set-Check $changed "screen changed: $changed; read the picture: text, brackets and indentation stay readable"
        }
    }
    Set-GuestSettings
}

# ---------------------------------------------------------------- T9 and T10
function Invoke-GitGroup {
    $project = "$guestHome\Documents\Feather git"
    Start-GroupClock 5.5

    Invoke-Step -Id "T9.0" -Title "Git project with three changed files" -Expect "the app opens it" -LimitSec 180 -Setup {
        $made = Start-SampleProject $project
        if ($made -notmatch 'git=ready') { throw "no Git repository was made: $made" }
        Open-InApp "$project\notes.md"
        Set-Check $true "$(($made -split "`r?`n") -join '; ')"
    }

    Invoke-Step -Id "T9.1" -Title "Commit window: a second changelist" -Expect "Alt+Insert makes a list, Alt+Shift+M moves gamma.txt into it, both in .idea\workspace.xml" -LimitSec 60 {
        Send-Keys "alt+0"
        Wait-ScreenSettled -TimeoutSec 6 -What "the Commit window"
        Add-Picture "commit-window"
        Send-Keys "alt+insert"
        Wait-ScreenSettled -TimeoutSec 3 -What "the name is asked for"
        Send-Text "VM second"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the list is made"
        # Rows: the list "Changes", alpha, beta, gamma, then the new list.
        Send-Keys "home", "down", "down", "down"
        Send-Keys "alt+shift+m"
        Wait-ScreenSettled -TimeoutSec 3 -What "the menu of lists"
        Send-Keys "down", "enter"
        $read = @'
[xml]$xml = Get-Content -LiteralPath '__FILE__' -Raw
foreach ($list in $xml.SelectNodes("//component[@name='ChangeListManager']/list")) {
    'list=' + $list.name + ': ' + (@($list.change | ForEach-Object { "$($_.beforePath)$($_.afterPath)" }) -join ' ')
}
'@.Replace('__FILE__', "$project\.idea\workspace.xml")
        $script:found = ""
        $moved = Wait-Step "gamma.txt is in the second list" 10 {
            $script:found = try { Invoke-GuestCode -Code $read } catch { "$($_.Exception.Message)" }
            $script:found -match '(?m)^list=VM second: .*gamma\.txt'
        }
        Add-Picture "commit-two-changelists"
        Set-Check $moved "changelists in workspace.xml: $(($script:found -split "`r?`n") -join '; ')"
    }

    Invoke-Step -Id "T9.2" -Title "Commit one ticked file" -Expect "the commit holds alpha.txt only; the others stay changed" -LimitSec 45 {
        # From the editor the chord goes to the window; inside the window it would close it.
        Open-InApp "$project\notes.md"
        Send-Keys "alt+0"
        Wait-ScreenSettled -TimeoutSec 3 -What "the Commit window has the focus"
        Send-Keys "home", "down", "space"
        Add-Picture "commit-ticked"
        Send-Keys "tab"
        Send-Text "vm commit of one file"
        Send-Keys "ctrl+enter"
        [void](Wait-Step "the commit" 15 { (Get-GuestGit $project "log -1 --format=%s") -eq "vm commit of one file" })
        $files = Get-GuestGit $project "show --name-only --format=%s HEAD"
        $status = Get-GuestGit $project "status --porcelain"
        Add-Picture "committed"
        $ok = ($files -replace '\s+', ' ') -eq "vm commit of one file alpha.txt" -and $status -match 'beta\.txt' -and $status -match 'gamma\.txt' -and $status -notmatch 'alpha\.txt'
        Set-Check $ok "HEAD: $($files -replace '\s+', ' '); status: $($status -replace '\r?\n', ', ')"
    }

    Invoke-Step -Id "T9.3" -Title "Shelve a change" -Expect "the ticked beta.txt goes to .idea\shelf and leaves the working copy" -LimitSec 45 {
        Open-InApp "$project\notes.md"
        Send-Keys "alt+0"
        Wait-ScreenSettled -TimeoutSec 3 -What "the Commit window has the focus"
        Send-Keys "home", "down", "space"
        Invoke-Palette "feather vcs: shelve"
        Send-Text "vm shelved"
        Send-Keys "enter"
        [void](Wait-Step "beta.txt leaves the working copy" 15 { (Get-GuestGit $project "diff --name-only") -notmatch 'beta\.txt' })
        $diff = Get-GuestGit $project "diff --name-only"
        $shelf = Invoke-GuestCode -Code "Get-ChildItem -LiteralPath '$project\.idea\shelf' -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object { `$_.Name + ' beta=' + [bool](Select-String -LiteralPath `$_.FullName -Pattern 'beta changed' -Quiet) }"
        Send-Keys "ctrl+2"
        Wait-ScreenSettled -TimeoutSec 3 -What "the Shelf tab"
        Add-Picture "shelf"
        $ok = $diff -notmatch 'beta\.txt' -and $diff -match 'gamma\.txt' -and $shelf -match '\.patch beta=True'
        Set-Check $ok "git diff: $($diff -replace '\r?\n', ', '); .idea\shelf: $($shelf -replace '\r?\n', ', ')"
    }

    Invoke-Step -Id "T9.4" -Title "Unshelve Silently" -Expect "beta.txt has its change again" -LimitSec 40 {
        Send-Keys "alt+0"
        Send-Keys "ctrl+2"
        Send-Keys "home"
        Invoke-Palette "feather vcs: unshelve silently"
        $back = Wait-Step "beta.txt is changed again" 15 { (Get-GuestText "$project\beta.txt") -match 'beta changed' }
        $diff = Get-GuestGit $project "diff --name-only"
        Add-Picture "unshelved"
        Send-Keys "ctrl+1"
        Set-Check ($back -and $diff -match 'beta\.txt') "git diff: $($diff -replace '\r?\n', ', '); beta.txt: $((Get-GuestText "$project\beta.txt") -replace '\r?\n', ' | ')"
    }

    Invoke-Step -Id "T9.5" -Title "Git log: text filter and new branch" -Expect "the filter leaves 'Second change', and a branch made from it points to that commit" -LimitSec 70 {
        Open-InApp "$project\notes.md"
        Send-Keys "alt+9"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1200 -What "the log is read"
        Add-Picture "git-log"
        Send-Keys "ctrl+f"
        Send-Text "Second"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the filtered log"
        Add-Picture "git-log-filtered"
        # Closed and opened again, the window keeps the filter and focuses the rows.
        Send-Keys "alt+9"
        Send-Keys "alt+9"
        Wait-ScreenSettled -TimeoutSec 4 -What "the log has the focus"
        Send-Keys "home"
        Send-Keys "shift+f10"
        Wait-ScreenSettled -TimeoutSec 4 -What "the commit's menu"
        Add-Picture "git-log-menu"
        $route = "UI Automation"
        if (-not (Invoke-NamedControl "New Branch from Here*")) {
            $route = "the keyboard"
            # View Changes, Copy Hash, Check Out Commit, New Branch from Here.
            Send-Keys "down", "down", "down", "down", "enter"
        }
        # Git is asked first, so the dialog comes after the menu is gone.
        Start-Sleep -Milliseconds 1500
        Wait-ScreenSettled -TimeoutSec 4 -What "the branch's name is asked for"
        Send-Text "vm-from-log"
        Send-Keys "enter"
        [void](Wait-Step "the new branch is checked out" 15 { (Get-GuestGit $project "branch --show-current") -eq "vm-from-log" })
        $branch = Get-GuestGit $project "branch --show-current"
        $subject = Get-GuestGit $project "log -1 --format=%s"
        Add-Picture "git-log-new-branch"
        Set-Check ($branch -eq "vm-from-log" -and $subject -eq "Second change") "menu entry chosen through $route; current branch '$branch' at '$subject'"
    }

    Invoke-Step -Id "T9.6" -Title "Local History: bring a version back" -Expect "after two saves, Revert gives the file its content of the first" -LimitSec 75 {
        $file = "$project\alpha.txt"
        Open-InApp $file
        Send-Text "VERSION-ONE "
        Send-Keys "ctrl+s"
        [void](Wait-Step "the first save" 8 { (Get-GuestText $file) -cmatch 'VERSION-ONE' })
        Hold-For 2 -Reason "T9.6: Local History groups changes within half a second"
        Send-Text "VERSION-TWO "
        Send-Keys "ctrl+s"
        [void](Wait-Step "the second save" 8 { (Get-GuestText $file) -cmatch 'VERSION-TWO' })
        Hold-For 2 -Reason "T9.6: the second version is recorded"
        Invoke-Palette "local history: show history"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the versions are listed"
        Add-Picture "local-history"
        $route = "the Revert button"
        $reverted = {
            $text = Get-GuestText $file
            $text -cmatch 'VERSION-ONE' -and $text -cnotmatch 'VERSION-TWO'
        }
        if (-not (Invoke-NamedControl "Revert") -or -not (Wait-Step "the file is reverted" 8 $reverted)) {
            $route = "Ctrl+Alt+Z in the difference"
            Send-Keys "right"
            Send-Keys "ctrl+a", "ctrl+alt+z", "ctrl+s"
            [void](Wait-Step "the file is reverted" 8 $reverted)
        }
        Add-Picture "local-history-reverted"
        Set-Check (& $reverted) "through $route; alpha.txt: $((Get-GuestText $file) -replace '\r?\n', ' | ')"
    }
}

function Invoke-SessionGroup {
    $project = "$guestHome\Documents\Feather git"
    Start-GroupClock 1.5

    Invoke-Step -Id "T10.1" -Title "New Session dialog opens and cancels" -Expect "the dialog opens; Escape closes it and no worktree or branch is made" -LimitSec 120 -Setup {
        if ($script:openProject -eq $project -and @(Get-AppWindows).Count) {
            $script:stepProject = $project
        } else {
            [void](Start-SampleProject $project)
        }
        Open-InApp "$project\notes.md"
        $listing = { (Get-GuestGit $project "worktree list") + "`n" + (Get-GuestGit $project "branch --list") }
        $before = & $listing
        $closed = Get-ScreenFrame
        Invoke-Palette "feather sessions: new session in worktree"
        Wait-ScreenSettled -TimeoutSec 5 -What "the New Session dialog"
        $opened = (Get-ScreenShare $closed (Get-ScreenFrame) @(0, 0, 480, 270)) -gt 0.05
        Add-Picture "new-session-dialog"
        Send-Keys "esc"
        Wait-ScreenSettled -TimeoutSec 4 -What "the dialog closes"
        $gone = (Get-ScreenShare $closed (Get-ScreenFrame) @(0, 0, 480, 270)) -lt 0.05
        Add-Picture "new-session-cancelled"
        $after = & $listing
        Set-Check ($opened -and $gone -and $before -eq $after) "dialog opened: $opened; closed by Escape: $gone; worktrees and branches unchanged: $($before -eq $after)" -Output $after
    }
}

# ---------------------------------------------------------------- T7, sync and import
function Invoke-SyncGroup {
    $project = "$guestHome\Documents\Feather sync"
    $archive = "C:\vmtest\sync\feather-settings.zip"
    $secret = "feather-vmtest-made-up-secret-5309"
    $config = "$guestHome\AppData\Roaming\FeatherCode"
    Start-GroupClock 3.5

    Invoke-Step -Id "T7.0" -Title "Settings with made-up secrets, a sync folder and a JetBrains configuration" -Expect "the app starts" -LimitSec 150 -Setup {
        Install-IfMissing
        Stop-App
        $script:openProject = ""
        $code = @'
Remove-Item 'C:\vmtest\sync', "$env:APPDATA\FeatherCode\keymap.json", "$env:APPDATA\FeatherCode\themes\jetbrains-*.json", "$env:LOCALAPPDATA\FeatherCode\backup_and_sync.json" -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force 'C:\vmtest\sync', '__PROJECT__' | Out-Null
[IO.File]::WriteAllText('__PROJECT__\readme.txt', "sync and import`r`n")
'@.Replace('__PROJECT__', $project)
        [void](Invoke-GuestCode -Code $code)
        [void](Invoke-GuestCode -Code (Get-JetbrainsFixture -Root "$guestHome\AppData\Roaming\JetBrains"))
        Set-GuestFile "$config\tasks.json" "[{ `"label`": `"vm task`", `"command`": `"echo`", `"env`": { `"VM_TOKEN`": `"$secret`" } }]"
        Set-GuestSettings @{
            buffer_font_size = 17
            terminal         = @{ env = @{ VM_SECRET_TOKEN = $secret } }
            language_models  = @{ openai_compatible = @{ "VM made up" = @{ api_url = "https://vm.invalid/v1"; available_models = @(); custom_headers = @{ Authorization = "Bearer $secret" } } } }
            backup_and_sync  = @{ enabled = $true; path = $archive }
        }
        Start-Feather $project
        $script:stepProject = $project
        Set-Check $true "app started with sync to $archive"
    }

    Invoke-Step -Id "T7.1" -Title "Sync to a local folder" -Expect "the archive is made" -LimitSec 45 {
        $exists = { (Invoke-GuestCode -Code "`"there=`$(Test-Path '$archive')`"" -InProcess) -match 'there=True' }
        $route = "by itself after the start"
        if (-not (Wait-Step "the archive of the first sync" 10 $exists)) {
            $route = "after 'backup and sync: sync now'"
            Open-InApp "$project\readme.txt"
            Invoke-Palette "backup and sync: sync now"
            [void](Wait-Step "the archive after Sync Now" 20 $exists)
        }
        Set-Check (& $exists) "$archive made $route"
    }

    Invoke-Step -Id "T7.2" -Title "The archive holds no secret" -Expect "it holds the settings (buffer_font_size) and nowhere the made-up secret" -LimitSec 30 {
        $copy = Join-Path $logs "feather-settings.zip"
        Copy-FromGuest -GuestPath $archive -Destination $copy
        $held = Test-SyncArchive -Path $copy -Secret $secret -Setting "buffer_font_size"
        $ok = $held.SettingIn.Count -ge 1 -and $held.SecretIn.Count -eq 0 -and $held.Entries -contains "manifest.json"
        Set-Check $ok "entries: $($held.Entries -join ', '); buffer_font_size in: $($held.SettingIn -join ', '); secret in: $(if ($held.SecretIn) { $held.SecretIn -join ', ' } else { 'none' })"
    }

    Invoke-Step -Id "T7.3" -Title "Backup and Sync page" -Expect "the settings window shows the page with the path and the status" -LimitSec 45 {
        Open-InApp "$project\readme.txt"
        $windows = @(Get-AppWindows).Count
        Invoke-Palette "backup and sync: open settings"
        [void](Wait-Step "the settings window" 10 { @(Get-AppWindows).Count -gt $windows })
        Wait-ScreenSettled -TimeoutSec 5 -What "the page is drawn"
        Add-Picture "backup-and-sync-page"
        if (@(Get-AppWindows).Count -gt $windows) {
            Send-Keys "alt+f4"
            [void](Wait-Step "the settings window closes" 8 { @(Get-AppWindows).Count -le $windows })
        }
        Set-Verdict -Status note -Observed "read the picture: Backup and Sync, enabled, the archive's path, a last sync and no error"
    }

    Invoke-Step -Id "T7.4" -Title "Import from a JetBrains IDE" -Expect "the dialog finds IntelliJ IDEA 2026.2; Ctrl+Enter writes the keymap, the theme and the setting" -LimitSec 70 {
        Open-InApp "$project\readme.txt"
        Invoke-Palette "feather: import jetbrains settings"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the preview of the import"
        Add-Picture "jetbrains-import-dialog"
        Send-Keys "ctrl+enter"
        [void](Wait-Step "the imported keymap" 15 { (Get-GuestText "$config\keymap.json") -match 'ctrl-alt-shift-k' })
        [void](Wait-Step "the theme is chosen" 10 { (Get-GuestText "$config\settings.json") -match 'VM Night \(JetBrains\)' })
        Wait-ScreenSettled -TimeoutSec 4 -What "the imported colours"
        Add-Picture "jetbrains-imported"
        $keymap = Get-GuestText "$config\keymap.json"
        $theme = Get-GuestText "$config\themes\jetbrains-vm-night.json"
        $settings = Get-GuestText "$config\settings.json"
        $checks = [ordered]@{
            "keymap.json binds ctrl-alt-shift-k" = $keymap -match 'ctrl-alt-shift-k'
            "keymap.json binds ctrl-alt-shift-l" = $keymap -match 'ctrl-alt-shift-l'
            "theme file has the scheme's keyword colour" = $theme -match 'ff55aa'
            "settings.json chooses the theme"    = $settings -match 'VM Night \(JetBrains\)'
        }
        Set-Check (-not ($checks.Values -contains $false)) (($checks.Keys | ForEach-Object { "${_}: $($checks[$_])" }) -join '; ') -Output "$keymap`n$settings"
    }
}

# ---------------------------------------------------------------- T11, databases
# A made-up password and file name, which the app's log must not hold.
$script:databaseName = "vm-orders-7731.db"
$script:databasePassword = "vm-made-up-pg-password-8812"

# A Python of this computer that has sqlite3, or nothing.
function Find-Python {
    foreach ($name in "python", "py") {
        $command = Get-Command $name -ErrorAction SilentlyContinue
        if (-not $command) { continue }
        & $command.Source -I -c "import sqlite3" 2>&1 | Out-Null
        if (-not $LASTEXITCODE) { return $command.Source }
        $global:LASTEXITCODE = 0
    }
}

# A table with a key, 300 rows, NULLs and one long text, and a table without a
# key. No double quotes: the code travels as one argument.
function New-SampleDatabase {
    param([Parameter(Mandatory)][string]$Python, [Parameter(Mandatory)][string]$Path)
    $code = @'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute('CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT NOT NULL, kind TEXT, note TEXT)')
db.executemany('INSERT INTO items VALUES (?, ?, ?, ?)', [(i, 'item-%03d' % i, 'tool' if i % 2 else 'part', None if i % 3 == 0 else ('long-text ' * 500 if i == 2 else 'note %d' % i)) for i in range(1, 301)])
db.execute('CREATE TABLE log(message TEXT, at TEXT)')
db.execute('INSERT INTO log VALUES (?, ?)', ('first', '2026-01-01'))
db.commit()
db.close()
'@
    Remove-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    $said = & $Python -I -c $code $Path 2>&1
    if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; throw "Python did not make the database: $said" }
}

# The rows of a query, one line each with "|" between the columns.
function Get-DatabaseRows {
    param([Parameter(Mandatory)][string]$Python, [Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][string]$Sql)
    $code = @'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
for row in db.execute(sys.argv[2]):
    print('|'.join('NULL' if value is None else str(value) for value in row))
db.close()
'@
    $said = & $Python -I -c $code $Path $Sql 2>&1
    if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; return "query failed: $said" }
    @($said) -join "`n"
}

# Code for Windows PowerShell that makes the project of the database group
# anew: two data sources, one of them a server nobody listens for, and the
# console file of the first with its statements on lines 1, 3, 5, 7 and 9.
function Get-DatabaseProjectFixture {
    param([Parameter(Mandatory)][string]$Project)
    @'
$project = '__PROJECT__'
if (Test-Path -LiteralPath $project) { Remove-Item -LiteralPath $project -Recurse -Force }
function Write-Lines([string]$Name, [string[]]$Lines) {
    $path = Join-Path $project $Name
    New-Item -ItemType Directory -Force (Split-Path -Parent $path) | Out-Null
    [IO.File]::WriteAllText($path, (($Lines -join "`n") + "`n"))
}
Write-Lines '.idea\dataSources.xml' @(
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<project version="4">',
    '  <component name="DataSourceManagerImpl" format="xml" multifile-model="true">',
    '    <data-source source="LOCAL" name="shop" uuid="vm-shop">',
    '      <driver-ref>sqlite.xerial</driver-ref>',
    '      <jdbc-url>jdbc:sqlite:$PROJECT_DIR$/data/__DATABASE__</jdbc-url>',
    '    </data-source>',
    '    <data-source source="LOCAL" name="unreachable" uuid="vm-server">',
    '      <driver-ref>postgresql</driver-ref>',
    '      <jdbc-url>jdbc:postgresql://127.0.0.1:1/vmdb?user=vm&amp;password=__PASSWORD__</jdbc-url>',
    '    </data-source>',
    '  </component>',
    '</project>')
Write-Lines '.idea\queries\shop.sql' @(
    'SELECT id, name, kind, note FROM items WHERE id <= 20;',
    '',
    'INSERT INTO log (message) VALUES (''written-by-console'');',
    '',
    'DELETE FROM items;',
    '',
    'BEGIN;',
    '',
    'INSERT INTO log (message) VALUES (''uncommitted-row'');')
Write-Lines 'readme.txt' @('databases')
New-Item -ItemType Directory -Force (Join-Path $project 'data') | Out-Null
'database=ready'
'@.Replace('__PROJECT__', $Project).Replace('__DATABASE__', $script:databaseName).Replace('__PASSWORD__', $script:databasePassword)
}

# The guest's database, read on the host from a fresh copy. The app has the file
# open for writing, so the guest first copies it with a handle that allows that.
function Get-GuestRows {
    param([Parameter(Mandatory)][string]$Sql)
    $copy = Join-Path $logs "database\read.db"
    # Through the script's output: a copy over PowerShell Direct takes ten seconds and more.
    $code = @'
$from = [IO.File]::Open('__FROM__', 'Open', 'Read', 'ReadWrite, Delete')
try { $bytes = New-Object IO.MemoryStream; $from.CopyTo($bytes) } finally { $from.Dispose() }
$data = [Convert]::ToBase64String($bytes.ToArray())
for ($at = 0; $at -lt $data.Length; $at += 4000) { 'data=' + $data.Substring($at, [Math]::Min(4000, $data.Length - $at)) }
'copied'
'@.Replace('__FROM__', $script:guestDatabase)
    $output = Invoke-GuestCode -Code $code -InProcess
    if ($output -notmatch '(?m)^copied') { throw "the guest did not give its database: $output" }
    $data = @($output -split "`r?`n" | Where-Object { $_ -like "data=*" } | ForEach-Object { $_.Substring(5) }) -join ""
    [IO.File]::WriteAllBytes($copy, [Convert]::FromBase64String($data))
    Get-DatabaseRows -Python $script:python -Path $copy -Sql $Sql
}

# The palette's toggle focuses a tool window from the editor, where every step
# begins, and the window needs a moment before it takes keys.
function Show-DatabaseWindow {
    Invoke-Palette "feather database: toggle focus"
    Wait-ScreenSettled -TimeoutSec 3 -What "the Database window has the focus"
}

function Show-DatabaseResults {
    Invoke-Palette "feather database: toggle results"
    Wait-ScreenSettled -TimeoutSec 3 -What "the results have the focus"
}

# The console tab is the active one; put the caret on a line and run it.
function Invoke-ConsoleLine {
    param([int]$Line)
    Send-Keys "ctrl+g"
    Send-Text "$Line"
    Send-Keys "enter"
    Wait-ScreenSettled -TimeoutSec 2 -What "the caret is on line $Line"
    Send-Keys "ctrl+enter"
}

# A question of the app is a Windows task dialog of its own, titled by its level.
function Test-Question {
    @(Get-AppWindows | Where-Object { $_ -eq "Warning" }).Count -gt 0
}

function Invoke-DatabaseGroup {
    $project = "$guestHome\Documents\Feather data"
    $script:guestDatabase = "$project\data\$($script:databaseName)"
    $export = "C:\vmtest\db-export\export.csv"
    Start-GroupClock 6

    Invoke-Step -Id "T11.0" -Title "A project with an SQLite file and two data sources" -Expect "the app opens it" -LimitSec 120 -Setup {
        $script:python = Find-Python
        if (-not $script:python) { throw "the host has no Python with sqlite3 to make the database and to read it back" }
        $folder = Join-Path $logs "database"
        New-Item -ItemType Directory -Force $folder | Out-Null
        $seed = Join-Path $folder $script:databaseName
        New-SampleDatabase -Python $script:python -Path $seed
        Install-IfMissing
        Stop-App
        $script:openProject = ""
        [void](Invoke-GuestCode -Code (Get-DatabaseProjectFixture -Project $project))
        [void](Invoke-GuestCode -Code "New-Item -ItemType Directory -Force 'C:\vmtest\db-export' | Out-Null; Remove-Item '$export' -Force -ErrorAction SilentlyContinue")
        Copy-ToGuest -Path $seed -GuestDirectory "$project\data"
        Set-GuestSettings
        Start-Feather $project
        $script:stepProject = $project
        Open-InApp "$project\readme.txt"
        Set-Check ((Get-GuestRows "SELECT count(*) FROM items") -eq "300") "items in the guest's file: $(Get-GuestRows 'SELECT count(*) FROM items')"
    }

    Invoke-Step -Id "T11.1" -Title "Database window lists the sources and opens the tables" -Expect "both sources; the tables items and log open as tabs of the editor area" -LimitSec 60 {
        Show-DatabaseWindow
        Add-Picture "database-window"
        Send-Keys "home", "right"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the schema is read"
        Add-Picture "database-tree"
        # Rows: shop, main, tables, items, log.
        Send-Keys "down", "down", "down", "down", "enter"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the rows of log"
        Add-Picture "database-table-without-key"
        # From the results the toggle goes back to the tree, which keeps its row.
        Show-DatabaseWindow
        Send-Keys "up", "enter"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the rows of items"
        Add-Picture "database-table-with-key"
        Set-Verdict -Status note -Observed "read the pictures: the sources shop and unreachable, the tables, log with its row, items with NULLs and a long text"
    }

    Invoke-Step -Id "T11.2" -Title "Edit a cell, preview and submit" -Expect "the name of the first item changes in the file" -LimitSec 60 {
        # The table that T11.1 opened last has the focus: the toggle would close it.
        Send-Keys "ctrl+home", "right", "enter"
        Send-Text "vm-edited-name"
        Send-Keys "enter"
        Invoke-Palette "feather database: preview changes"
        Add-Picture "database-preview"
        Send-Keys "esc"
        Wait-ScreenSettled -TimeoutSec 3 -What "the preview closes"
        $untouched = Get-GuestRows "SELECT name FROM items WHERE id = 1"
        Send-Keys "ctrl+enter"
        [void](Wait-Step "the change is in the file" 12 { (Get-GuestRows "SELECT name FROM items WHERE id = 1") -eq "vm-edited-name" })
        $name = Get-GuestRows "SELECT name FROM items WHERE id = 1"
        Add-Picture "database-submitted"
        Set-Check ($untouched -eq "item-001" -and $name -eq "vm-edited-name") "name of item 1 before Submit: '$untouched'; after: '$name'; read the preview picture for the UPDATE"
    }

    Invoke-Step -Id "T11.3" -Title "A console runs the statement at the cursor" -Expect "Ctrl+Enter shows the rows of the first statement, and the third line writes one" -LimitSec 60 {
        Show-DatabaseWindow
        Send-Keys "home", "ctrl+shift+f10"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the console opens"
        Invoke-ConsoleLine 1
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the rows"
        Add-Picture "database-console-rows"
        $before = Get-GuestRows "SELECT count(*) FROM log"
        Invoke-ConsoleLine 3
        [void](Wait-Step "the row is in the file" 12 { (Get-GuestRows "SELECT message FROM log") -match 'written-by-console' })
        $messages = Get-GuestRows "SELECT message FROM log"
        Add-Picture "database-console-written"
        Set-Check ($before -eq "1" -and $messages -match 'written-by-console') "log before: $before row; after: $($messages -replace '\n', ', ')"
    }

    Invoke-Step -Id "T11.4" -Title "DELETE without WHERE asks first" -Expect "a question; Escape leaves all 300 rows in the file" -LimitSec 40 {
        Invoke-ConsoleLine 5
        $asked = Wait-Step "the question" 8 { Test-Question }
        Add-Picture "database-delete-question"
        if ($asked) {
            Send-Keys "esc"
            [void](Wait-Step "the question closes" 6 { -not (Test-Question) })
        }
        Hold-For 2 -Reason "T11.4: a statement that ran in spite of the answer would have written by now"
        $count = Get-GuestRows "SELECT count(*) FROM items"
        Set-Check ($asked -and $count -eq "300") "asked: $asked; rows in items afterwards: $count"
    }

    Invoke-Step -Id "T11.5" -Title "Export a result as CSV" -Expect "the file holds the header and the 20 rows" -LimitSec 60 {
        Invoke-ConsoleLine 1
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the rows"
        Show-DatabaseResults
        Invoke-Palette "feather database: export"
        Add-Picture "database-export-dialog"
        $windows = @(Get-AppWindows).Count
        # CSV is chosen already; Enter opens the dialog of Windows, where the
        # typed path replaces the selected name.
        Send-Keys "enter"
        [void](Wait-Step "the Save As dialog" 10 { @(Get-AppWindows).Count -gt $windows })
        Wait-ScreenSettled -TimeoutSec 3 -What "the dialog has the focus"
        Send-Text $export
        Send-Keys "enter"
        [void](Wait-Step "the exported file" 12 { (Get-GuestText $export) -match 'item-020' })
        $lines = @((Get-GuestText $export) -split "`r?`n" | Where-Object { $_ })
        Add-Picture "database-exported"
        $ok = $lines.Count -eq 21 -and $lines[0] -match 'id.*name.*kind.*note' -and $lines[1] -match 'vm-edited-name|item-001'
        Set-Check $ok "lines: $($lines.Count); first: '$($lines | Select-Object -First 1)'"
    }

    Invoke-Step -Id "T11.6" -Title "Closing a console with an open transaction asks" -Expect "a question; Escape keeps the console and nothing is committed" -LimitSec 50 {
        Invoke-ConsoleLine 7
        Wait-ScreenSettled -TimeoutSec 4 -What "the transaction begins"
        Invoke-ConsoleLine 9
        Wait-ScreenSettled -TimeoutSec 4 -What "the row is inserted in the transaction"
        Add-Picture "database-transaction-open"
        Send-Keys "ctrl+f4"
        $asked = Wait-Step "the question" 8 { Test-Question }
        Add-Picture "database-close-question"
        if ($asked) {
            Send-Keys "esc"
            [void](Wait-Step "the question closes" 6 { -not (Test-Question) })
        }
        Add-Picture "database-console-kept"
        $messages = Get-GuestRows "SELECT message FROM log"
        Set-Check ($asked -and $messages -notmatch 'uncommitted-row') "asked: $asked; rows of log in the file: $($messages -replace '\n', ', ')"
        # An open transaction would hold up the next close of the app.
        Invoke-Palette "feather database: roll back"
    }

    Invoke-Step -Id "T11.7" -Title "A server that cannot be reached" -Expect "its error is a sentence in the tree" -LimitSec 40 {
        Show-DatabaseWindow
        # The last row is the second source.
        Send-Keys "end", "right"
        Wait-ScreenSettled -TimeoutSec 10 -QuietMs 2000 -What "the connection is refused"
        Add-Picture "database-unreachable"
        Set-Verdict -Status note -Observed "read the picture: under 'unreachable' a plain sentence says why it cannot connect, without the password or the URL"
    }

    # Read even when the time is used up: it takes seconds.
    if ($script:stepProject) { $script:groupEnd = [double]::MaxValue }
    Invoke-Step -Id "T11.8" -Title "The app's log holds no password and no connection text" -Expect "neither the password, the database's file name nor a JDBC URL" -LimitSec 30 {
        $log = Get-GuestText $app.Log
        if (-not $log) { throw "the app's log is empty or absent" }
        $found = @($script:databasePassword, $script:databaseName, "jdbc:" | Where-Object { $log.Contains($_) })
        $lines = @($log -split "`r?`n" | Where-Object { $line = $_; $found | Where-Object { $line.Contains($_) } } | Select-Object -First 10)
        Set-Check ($found.Count -eq 0) "found in the log: $(if ($found) { $found -join ', ' } else { 'nothing' })" -Output ($lines -join "`n")
    }
}

# ---------------------------------------------------------------- T12, the HTTP client
$script:apiKey = "vm-made-up-api-key-2291"
$script:httpLog = "C:\vmtest\http\requests.log"

# Code for Windows PowerShell: a server on localhost, which needs no rights
# there, that writes one line for each request and answers with JSON. The answer
# repeats the key it was sent, so that the history has something to hide.
function Get-HttpServerScript {
    param([Parameter(Mandatory)][string]$Folder, [int]$Port = 18765)
    @'
$listener = New-Object System.Net.HttpListener
$listener.Prefixes.Add('http://localhost:__PORT__/')
$listener.Start()
Set-Content -LiteralPath '__FOLDER__\server.pid' $PID
while ($listener.IsListening) {
    $context = $listener.GetContext()
    $request = $context.Request
    $body = (New-Object IO.StreamReader($request.InputStream, [Text.Encoding]::UTF8)).ReadToEnd()
    $headers = ($request.Headers.AllKeys | ForEach-Object { "${_}: $($request.Headers[$_])" }) -join ' | '
    Add-Content -LiteralPath '__FOLDER__\requests.log' "request=$($request.HttpMethod) $($request.Url.PathAndQuery) | $headers | body: $($body -replace '\s+', ' ')"
    $answer = [Text.Encoding]::UTF8.GetBytes('{"token":"vm-token-77","echo":"' + $request.Headers['X-Api-Key'] + '"}')
    $context.Response.Headers.Add('Set-Cookie', 'vmcookie=made-up-cookie; Path=/')
    $context.Response.ContentType = 'application/json'
    $context.Response.ContentLength64 = $answer.Length
    $context.Response.OutputStream.Write($answer, 0, $answer.Length)
    $context.Response.Close()
}
'@.Replace('__FOLDER__', $Folder).Replace('__PORT__', "$Port")
}

# Code for Windows PowerShell that makes the project of the HTTP group anew.
# The request lines that the steps go to: 5 (POST), 19 (the global), 28.
function Get-HttpProjectFixture {
    param([Parameter(Mandatory)][string]$Project, [int]$Port = 18765)
    @'
$project = '__PROJECT__'
if (Test-Path -LiteralPath $project) { Remove-Item -LiteralPath $project -Recurse -Force }
function Write-Lines([string]$Name, [string[]]$Lines) {
    $path = Join-Path $project $Name
    New-Item -ItemType Directory -Force (Split-Path -Parent $path) | Out-Null
    [IO.File]::WriteAllText($path, (($Lines -join "`n") + "`n"))
}
Write-Lines 'vm.http' @(
    '@server = http://localhost:__PORT__',
    '',
    '### Create',
    '< {% request.variables.set("runId", "vm-" + (6 * 7)); %}',
    'POST {{server}}/items',
    'Content-Type: application/json',
    'X-Env: {{envName}}',
    'X-Api-Key: {{apiKey}}',
    '',
    '{"run": "{{runId}}", "name": "made-up item"}',
    '',
    '> {%',
    '    client.test("status is 200", function () { client.assert(response.status === 200, "not 200"); });',
    '    client.global.set("token", response.body.token);',
    '    client.log("token stored");',
    '%}',
    '',
    '### Use the global',
    'GET {{server}}/me',
    'Authorization: Bearer {{token}}',
    '',
    '### Into a file',
    'GET {{server}}/file',
    '',
    '>> out/response.json',
    '',
    '### Unknown variable',
    'GET {{server}}/unknown/{{missingValue}}')
Write-Lines 'http-client.env.json' @('{ "dev": { "envName": "vm-dev" } }')
Write-Lines 'http-client.private.env.json' @('{ "dev": { "apiKey": "__KEY__" } }')
Write-Lines 'readme.txt' @('requests')
New-Item -ItemType Directory -Force (Join-Path $project 'out') | Out-Null
'http=ready'
'@.Replace('__PROJECT__', $Project).Replace('__PORT__', "$Port").Replace('__KEY__', $script:apiKey)
}

function Start-HttpServer {
    Set-GuestFile "C:\vmtest\http\server.ps1" (Get-HttpServerScript -Folder "C:\vmtest\http")
    $code = @'
Remove-Item 'C:\vmtest\http\server.pid', 'C:\vmtest\http\requests.log' -Force -ErrorAction SilentlyContinue
Start-Process -FilePath powershell.exe -WindowStyle Hidden -ArgumentList '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', 'C:\vmtest\http\server.ps1'
$deadline = (Get-Date).AddSeconds(30)
do {
    try { [void](Invoke-WebRequest -Uri 'http://localhost:18765/ping' -TimeoutSec 3 -UseBasicParsing); 'server=up' } catch { Start-Sleep -Milliseconds 500 }
} while (-not (Test-Path 'C:\vmtest\http\server.pid') -and (Get-Date) -lt $deadline)
if (Test-Path 'C:\vmtest\http\server.pid') { 'server=up' }
Set-Content -LiteralPath 'C:\vmtest\http\requests.log' -Value $null
'@
    if ((Invoke-GuestCode -Code $code) -notmatch 'server=up') { throw "the web server did not start in the guest" }
}

function Stop-HttpServer {
    $code = @'
if (Test-Path 'C:\vmtest\http\server.pid') {
    Stop-Process -Id ([int](Get-Content 'C:\vmtest\http\server.pid')) -Force -ErrorAction SilentlyContinue
    Remove-Item 'C:\vmtest\http\server.pid' -Force
}
'stopped'
'@
    [void](Invoke-GuestCode -Code $code -InProcess)
}

# The requests that the server got since the log was last emptied.
function Get-HttpRequests {
    @((Get-GuestText $script:httpLog) -split "`r?`n" | Where-Object { $_ -like "request=*" })
}

function Clear-HttpRequests {
    [void](Invoke-GuestCode -Code "Set-Content -LiteralPath '$($script:httpLog)' -Value `$null" -InProcess)
}

function Invoke-RequestLine {
    param([string]$File, [int]$Line)
    Open-InApp $File
    Send-Keys "ctrl+g"
    Send-Text "$Line"
    Send-Keys "enter"
    Wait-ScreenSettled -TimeoutSec 2 -What "the caret is on line $Line"
    Send-Keys "ctrl+shift+f10"
}

function Invoke-HttpGroup {
    $project = "$guestHome\Documents\Feather http"
    $file = "$project\vm.http"
    Start-GroupClock 4

    Invoke-Step -Id "T12.0" -Title "A request file, its environments and a web server in the guest" -Expect "the server answers and the app opens the project" -LimitSec 90 -Setup {
        Install-IfMissing
        Stop-App
        $script:openProject = ""
        [void](Invoke-GuestCode -Code (Get-HttpProjectFixture -Project $project))
        Start-HttpServer
        Set-GuestSettings
        Start-Feather $project
        $script:stepProject = $project
        Set-Check $true "server on localhost:18765; app started"
    }

    Invoke-Step -Id "T12.1" -Title "The request file, and the environment chosen" -Expect "colours, run marks and the bar; 'dev' is chosen in its list" -LimitSec 45 {
        Open-InApp $file
        Invoke-Palette "workspace: close all docks"
        Wait-ScreenSettled -TimeoutSec 4 -What "the request file is drawn"
        Add-Picture "http-file"
        # The button of the bar says which environment is chosen.
        if (-not (Invoke-NamedControl "No Environment")) {
            Set-Check $false "expected a button 'No Environment' in the bar of the file; saw: $($script:seenNames -join ', ')"
            return
        }
        Wait-ScreenSettled -TimeoutSec 3 -What "the list of environments"
        Add-Picture "http-environments"
        $listed = Invoke-NamedControl "dev"
        $seen = $script:seenNames -join ', '
        Wait-ScreenSettled -TimeoutSec 3 -What "the environment is chosen"
        Add-Picture "http-environment-chosen"
        Set-Check $listed "expected 'dev' in the list of environments, and on the button afterwards; saw: $seen. Read the pictures: colours and run marks"
    }

    Invoke-Step -Id "T12.2" -Title "The request at the cursor" -Expect "the server gets the environment's header, the key and the body of the pre-request script" -LimitSec 60 {
        Clear-HttpRequests
        Invoke-RequestLine $file 5
        [void](Wait-Step "the server has the request" 15 { @(Get-HttpRequests).Count })
        $got = @(Get-HttpRequests)
        $sent = $got -join "`n"
        Wait-ScreenSettled -TimeoutSec 4 -What "the response is shown"
        Add-Picture "http-response"
        Add-GuidePicture "guide-http-client"
        # From the list of requests, Enter goes into the response, where the tabs are.
        Invoke-Palette "feather http: toggle focus"
        Wait-ScreenSettled -TimeoutSec 3 -What "the HTTP Client window has the focus"
        Send-Keys "enter"
        Send-Keys "alt+right", "alt+right"
        Wait-ScreenSettled -TimeoutSec 2 -What "the tests"
        Add-Picture "http-tests"
        Send-Keys "alt+right"
        Wait-ScreenSettled -TimeoutSec 2 -What "the log of the script"
        Add-Picture "http-log"
        $ok = $got.Count -eq 1 -and $sent -match 'request=POST /items ' -and $sent -match 'X-Env: vm-dev' -and $sent -match "X-Api-Key: $($script:apiKey)" -and $sent -match '"run": "vm-42"'
        Set-Check $ok "requests: $($got.Count); $($sent -replace $script:apiKey, '(the key)')"
    }

    Invoke-Step -Id "T12.3" -Title "Run all requests in the file" -Expect "three requests in order, the second with the global of the first's script" -LimitSec 60 {
        Open-InApp $file
        Clear-HttpRequests
        Invoke-Palette "feather http: run all requests"
        [void](Wait-Step "the server has the requests" 20 { @(Get-HttpRequests).Count -ge 3 })
        Hold-For 3 -Reason "T12.3: the request with the unknown variable must not arrive either"
        $got = @(Get-HttpRequests)
        Add-Picture "http-run-all"
        $order = @($got | ForEach-Object { ($_ -split '\|')[0].Trim() -replace '^request=', '' }) -join ", "
        $global = @($got | Where-Object { $_ -match 'request=GET /me ' }) -join "" -match 'Authorization: Bearer vm-token-77'
        Set-Check ($order -eq "POST /items, GET /me, GET /file" -and $global) "server got: $order; the global arrived: $global"
    }

    Invoke-Step -Id "T12.4" -Title "A variable without a value" -Expect "nothing is sent and the problem is shown" -LimitSec 40 {
        Clear-HttpRequests
        Invoke-RequestLine $file 28
        Hold-For 5 -Reason "T12.4: a request that was sent would be at the server by now"
        $got = @(Get-HttpRequests)
        Add-Picture "http-unknown-variable"
        Set-Check ($got.Count -eq 0) "requests at the server: $($got.Count); read the picture for a sentence that names missingValue"
    }

    Invoke-Step -Id "T12.5" -Title "The response file, and no secret in the history or the log" -Expect "out\response.json is written; neither .idea\httpRequests nor the app's log holds the key" -LimitSec 40 {
        $code = @'
$history = @(Get-ChildItem -LiteralPath '__PROJECT__\.idea\httpRequests' -Recurse -File -Force -ErrorAction SilentlyContinue)
"files=$($history.Count)"
foreach ($entry in $history) { if (Select-String -LiteralPath $entry.FullName -SimpleMatch '__KEY__' -Quiet) { "holds=$($entry.Name)" } }
if (Test-Path -LiteralPath '__PROJECT__\out\response.json') { "response=$([IO.File]::ReadAllText('__PROJECT__\out\response.json').Trim())" }
'@.Replace('__PROJECT__', $project).Replace('__KEY__', $script:apiKey)
        $found = Invoke-GuestCode -Code $code -InProcess
        $files = if ($found -match '(?m)^files=(\d+)') { [int]$Matches[1] } else { 0 }
        $holding = @([regex]::Matches($found, '(?m)^holds=(.+?)\s*$') | ForEach-Object { $_.Groups[1].Value })
        $response = if ($found -match '(?m)^response=(.*)$') { $Matches[1].Trim() } else { "" }
        $log = Get-GuestText $app.Log
        if (-not $log) { throw "the app's log is empty or absent" }
        $inLog = $log.Contains($script:apiKey)
        $ok = $files -gt 0 -and -not $holding -and -not $inLog -and $response -match 'vm-token-77'
        Set-Check $ok "history files: $files, holding the key: $(if ($holding) { $holding -join ', ' } else { 'none' }); the app's log holds it: $inLog; out\response.json: '$response'"
    }

    Invoke-Step -Id "T12.6" -Title "A server that is stopped" -Expect "a plain sentence says that nothing answers" -LimitSec 40 {
        Stop-HttpServer
        Invoke-RequestLine $file 19
        Hold-For 6 -Reason "T12.6: localhost is tried on both addresses before it is given up"
        Add-Picture "http-server-stopped"
        $alive = @(Get-AppWindows).Count -ge 1
        Set-Verdict -Status $(if ($alive) { "note" } else { "fail" }) -Observed "app still open: $alive; read the picture for a plain sentence, without a stack of internal errors"
    }

    # Also when the steps above were skipped.
    Stop-HttpServer
}

# ---------------------------------------------------------------- T6, the tray
function Get-TrayProcesses {
    $code = @'
# A look for updates is a process of its own, which ends by itself.
Get-CimInstance Win32_Process -Filter "Name='feathercode-tray.exe'" | Where-Object { "$($_.CommandLine)" -notmatch '--check' } | ForEach-Object {
    $memory = (Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "IDProcess=$($_.ProcessId)").WorkingSetPrivate
    "tray=$($_.ProcessId);popup=$([bool]("$($_.CommandLine)" -match '--popup'));bytes=$memory"
}
'listed'
'@
    # Elevated: the performance counters are not every user's to read.
    $output = Invoke-GuestCode -Code $code -Background
    if ($output -notmatch '(?m)^listed') { throw "the guest did not list the tray's processes: $output" }
    @([regex]::Matches($output, 'tray=(\d+);popup=(\w+);bytes=(\d*)') | ForEach-Object {
            [pscustomobject]@{ Id = [int]$_.Groups[1].Value; Popup = $_.Groups[2].Value -eq "True"; Megabytes = [math]::Round([double]"0$($_.Groups[3].Value)" / 1MB, 1) }
        })
}

# The window of the popup, or nothing. A process alone is no popup: one that
# fails to draw its window is there for a moment too.
function Get-TrayPopupWindow {
    $code = $script:GuestTypes + "`n" + @'
[void][VmTest.Windows]::SetProcessDPIAware()
foreach ($process in @(Get-CimInstance Win32_Process -Filter "Name='feathercode-tray.exe'" | Where-Object { "$($_.CommandLine)" -match '--popup' })) {
    $window = [VmTest.Windows]::Largest($process.ProcessId)
    if ($window -eq [IntPtr]::Zero) { continue }
    $rect = New-Object VmTest.Windows+Rect
    [void][VmTest.Windows]::GetWindowRect($window, [ref]$rect)
    if ($rect.Right - $rect.Left -gt 200) { "rect=$($rect.Left),$($rect.Top),$($rect.Right),$($rect.Bottom)" }
}
'listed'
'@
    $output = Invoke-GuestCode -Code $code
    if ($output -notmatch '(?m)^listed') { throw "the guest did not look for the popup: $output" }
    if ($output -match 'rect=(-?\d+),(-?\d+),(-?\d+),(-?\d+)') {
        [pscustomobject]@{ Left = [int]$Matches[1]; Top = [int]$Matches[2]; Right = [int]$Matches[3]; Bottom = [int]$Matches[4] }
    }
}

function Get-GuestTime {
    (Invoke-GuestCode -Code "(Get-Date).ToString('o')" -InProcess).Trim()
}

# The crash entries of the tray program since a time of the guest.
function Get-TrayCrashes {
    param([string]$Since)
    $code = @'
Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'Application Error'; StartTime = [datetime]'__SINCE__' } -ErrorAction SilentlyContinue |
    Where-Object { $_.Message -match 'feathercode-tray' } | ForEach-Object { 'crash=' + (($_.Message -replace '\s+', ' ') -replace '^(.{0,300}).*$', '$1') }
'listed'
'@.Replace('__SINCE__', $Since)
    $output = Invoke-GuestCode -Code $code -InProcess
    if ($output -notmatch '(?m)^listed') { throw "the guest did not give the crash entries: $output" }
    @($output -split "`r?`n" | Where-Object { $_ -like "crash=*" } | ForEach-Object { $_.Substring(6) })
}

# The tray's own log, kept in the report as well.
function Get-TrayLog {
    $text = Get-GuestText "$guestHome\AppData\Local\FeatherCode\logs\tray.log"
    if ($text) { Set-Content (Join-Path $logs "tray.log") $text -NoNewline }
    if ($text) { "tray.log:`n$text" } else { "tray.log is absent or empty" }
}

# The tray program by a shortcut, as a user who has pinned it to the taskbar starts it. When the icon
# is there already, only such a start opens the popup.
function Start-TrayByShortcut {
    [void](Invoke-GuestCode -Code "`$link = (New-Object -ComObject WScript.Shell).CreateShortcut('C:\vmtest\tray.lnk'); `$link.TargetPath = '$($app.Target)\tools\feathercode-tray.exe'; `$link.Save()")
    Start-GuestExe -Exe "C:\Windows\explorer.exe" -Arguments "C:\vmtest\tray.lnk"
}

# Start the program that shows the popup and wait for its window. The crash
# entries are looked at only after it had time to fail.
function Open-TrayPopup {
    param([string[]]$Arguments = @())
    $since = Get-GuestTime
    if ($Arguments) { Start-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments $Arguments }
    else { Start-TrayByShortcut }
    $script:popup = $null
    [void](Wait-Step "the popup's window" 15 { $script:popup = Get-TrayPopupWindow; $script:popup })
    # The list of releases comes from GitHub after the window is there.
    Wait-ScreenSettled -TimeoutSec 8 -MinSec 4 -QuietMs 1500 -What "the popup is drawn"
    [pscustomobject]@{ Since = $since; Window = $script:popup; Alive = [bool](Get-TrayPopupWindow); Crashes = @(Get-TrayCrashes $since) }
}

# A click on the middle of the header, between the name and the gear, gives the
# popup the keyboard without pressing anything.
function Set-TrayFocus {
    param($Window)
    Send-Click -X ([int](($Window.Left + $Window.Right) / 2)) -Y ($Window.Top + 28)
}

function Show-TrayProjects {
    param($Window)
    Set-TrayFocus $Window
    Send-Keys "ctrl+2"
    Wait-ScreenSettled -TimeoutSec 4 -What "the Projects page"
}

# The list of older versions is an entry of the menu of Feather's row, which is
# the first row of the Tools page.
function Show-TrayOlderVersions {
    param($Window)
    Set-TrayFocus $Window
    Send-Keys "down", "shift+f10"
    Wait-ScreenSettled -TimeoutSec 4 -What "the menu of Feather"
    if (-not (Invoke-NamedControl "Older Versions*" -ProcessName "feathercode-tray" -TimeoutSec 6)) { throw "the menu of Feather has no 'Older Versions': $($script:seenNames -join ', ')" }
    Wait-ScreenSettled -TimeoutSec 4 -What "the older versions"
}

# A project in the IDE's database and no IDE running.
function Initialize-TrayProject {
    Install-IfMissing
    if (-not $script:openedProjects.Count) {
        $project = "$guestHome\Documents\Feather icon"
        [void](Invoke-GuestCode -Code "New-Item -ItemType Directory -Force '$project' | Out-Null; [IO.File]::WriteAllText('$project\readme.txt', 'tray')")
        Set-GuestSettings
        $script:openProject = ""
        Start-Feather $project
        Hold-For 3 -Reason "the opened project reaches the database"
    }
    $script:stepProject = ""
    if (@(Get-AppWindows).Count) { Close-AllWindows }
    Stop-App
    $script:openProject = ""
    # Feather has brought the icon back, and the steps start the tray program themselves.
    if (Test-GuestProcess "feathercode-tray") { [void](Invoke-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit" -TimeoutSec 20) }
}

function Invoke-TrayGroup {
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    Start-GroupClock 2.5

    Invoke-Step -Id "T6.0" -Title "A project has been opened" -Expect "the IDE's database holds one; then the IDE is closed" -LimitSec 90 -Setup {
        Initialize-TrayProject
        Set-Check $true "opened before: $($script:openedProjects -join ', ')"
    }

    Invoke-Step -Id "T6.1" -Title "The tray program runs, and its memory" -Expect "one process, private working set at most 30 MB" -LimitSec 45 {
        if ((Invoke-GuestCode -Code "`"there=`$(Test-Path '$tray')`"" -InProcess) -notmatch 'there=True') {
            Set-Check $false "the installer put no $tray"
            return
        }
        Start-GuestExe -Exe $tray
        [void](Wait-Step "the tray process" 10 { @(Get-TrayProcesses).Count })
        Hold-For 10 -Reason "T6.1: the memory of the icon is read after it has settled"
        $processes = @(Get-TrayProcesses)
        $icon = @($processes | Where-Object { -not $_.Popup })
        $ok = $icon.Count -eq 1 -and $icon[0].Megabytes -gt 0 -and $icon[0].Megabytes -le 30
        Set-Check $ok "tray processes: $($processes.Count); private working set of the icon: $($icon.Megabytes -join ', ') MB (limit 30 MB)"
    }

    Invoke-Step -Id "T6.2" -Title "A second start by a shortcut opens the popup" -Expect "a window that stays, with the project on its Projects page; Escape closes it" -LimitSec 75 {
        $popup = Open-TrayPopup
        Add-Picture "tray-popup"
        $closed = $false
        if ($popup.Alive) {
            Show-TrayProjects $popup.Window
            Add-Picture "tray-projects"
            # No menu and no search is open, so this closes the window.
            Send-Keys "esc"
            $closed = Wait-Step "the popup closes" 6 { -not @(Get-TrayProcesses | Where-Object { $_.Popup }).Count }
        }
        $crashes = @(Get-TrayCrashes $popup.Since)
        $status = if (-not $popup.Alive -or $crashes -or -not $closed) { "fail" } else { "note" }
        Set-Verdict -Status $status -Observed "window: $([bool]$popup.Window); still there after it was drawn: $($popup.Alive); crash entries: $($crashes.Count); closed by Escape: $closed; read tray-projects for the project's name" `
            -Output (($crashes + (Get-TrayLog)) -join "`n")
    }

    # The tray must not stay: it runs from the folder an uninstall removes.
    Invoke-Step -Id "T6.3" -Title "The tray program quits" -Expect "--quit ends every process of it" -LimitSec 30 {
        [void](Invoke-GuestExe -Exe $tray -Arguments "--quit" -TimeoutSec 20)
        $left = @(Get-TrayProcesses).Count
        Set-Check ($left -eq 0) "processes left: $left"
    }
}

# ---------------------------------------------------------------- T6.4, the tray's versions
# An update needs a release newer than the installer, so only what needs none
# is checked: the popup, the installed version, the projects and the list of
# the published builds.
function Invoke-TrayUpdateGroup {
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    Start-GroupClock 2.5

    Invoke-Step -Id "T6.4.0" -Title "A project has been opened, and no tray program runs" -Expect "the popup has something to list" -LimitSec 90 -Setup {
        Initialize-TrayProject
        if ((Invoke-GuestCode -Code "`"there=`$(Test-Path '$tray')`"" -InProcess) -notmatch 'there=True') { throw "the installer put no $tray" }
        [void](Invoke-GuestCode -Code "Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force" -InProcess)
        Set-Check $true "opened before: $($script:openedProjects -join ', ')"
    }

    Invoke-Step -Id "T6.4.1" -Title "The popup with the installed version and the published builds" -Expect "it stays open, shows the installed version and whether it is current, and lists the older releases of GitHub" -LimitSec 90 {
        # Asked from the guest as the popup asks, so that no internet is not read as a fault of the app.
        $code = @'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
"installed=$((Get-Item '__EXE__').VersionInfo.ProductVersion)"
try {
    $releases = Invoke-RestMethod -Uri 'https://api.github.com/repos/Fly-onlyone/FeatherCode/releases' -TimeoutSec 20 -UseBasicParsing
    foreach ($release in $releases) {
        if (-not $release.draft -and ($release.assets | Where-Object { $_.name -like '*.exe' })) { "release=$($release.tag_name)" }
    }
    'network=yes'
} catch {
    "network=no $($_.Exception.Message)"
}
'@.Replace('__EXE__', "$($app.Target)\feathercode.exe")
        $asked = Invoke-GuestCode -Code $code
        $installed = if ($asked -match '(?m)^installed=(.+?)\s*$') { $Matches[1] } else { "unknown" }
        $releases = @([regex]::Matches($asked, '(?m)^release=(\S+)') | ForEach-Object { $_.Groups[1].Value })
        $online = $asked -match '(?m)^network=yes'
        $popup = Open-TrayPopup -Arguments "--popup"
        Add-Picture "tray-versions"
        if ($popup.Alive -and $online) {
            Show-TrayOlderVersions $popup.Window
            Add-Picture "tray-older-versions"
        }
        $crashes = @(Get-TrayCrashes $popup.Since)
        $status = if (-not $popup.Alive -or $crashes) { "fail" } elseif (-not $online) { "inconclusive" } else { "note" }
        $expected = if ($online) { "GitHub gave the guest: $($releases -join ', '); read the pictures: in tray-versions 'Version $installed' with 'is available' or 'Up to date', in tray-older-versions the older of these with 'Go Back to This'" }
        else { "the guest has no way to GitHub ($(($asked -split "`r?`n" | Where-Object { $_ -like 'network=*' }) -join '')), so the list cannot be judged" }
        Set-Verdict -Status $status -Observed "window: $([bool]$popup.Window); still there after it was drawn: $($popup.Alive); crash entries: $($crashes.Count); installed $installed. $expected" `
            -Output (($crashes + (Get-TrayLog)) -join "`n")
    }

    Invoke-Step -Id "T6.4.2" -Title "The popup's projects" -Expect "the Projects page names the opened projects; Escape closes the popup" -LimitSec 45 {
        # The step's first Escape keys may have closed the popup of the last step.
        $since = Get-GuestTime
        $window = Get-TrayPopupWindow
        if (-not $window) { $window = (Open-TrayPopup -Arguments "--popup").Window }
        $closed = $false
        if ($window) {
            Show-TrayProjects $window
            Add-Picture "tray-update-projects"
            Send-Keys "esc"
            $closed = Wait-Step "the popup closes" 6 { -not (Get-TrayPopupWindow) }
        }
        $crashes = @(Get-TrayCrashes $since)
        $status = if (-not $window -or $crashes -or -not $closed) { "fail" } else { "note" }
        Set-Verdict -Status $status -Observed "window: $([bool]$window); crash entries: $($crashes.Count); closed by Escape: $closed; read the picture for: $(($script:openedProjects | ForEach-Object { Split-Path -Leaf $_ } | Sort-Object -Unique) -join ', ')" `
            -Output (($crashes + (Get-TrayLog)) -join "`n")
        [void](Invoke-GuestCode -Code "Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force" -InProcess)
    }
}

# ---------------------------------------------------------------- T13, closing the window while agents work
# The guest has no real agent: made-up-agent.ps1 is a custom agent that does
# what the words of its prompt say, and writes down what it got and sent.
$script:agentFolder = "C:\vmtest\made-up-agent"
$script:agentLog = "C:\vmtest\made-up-agent\agent.log"
$script:agentLogStart = 0
$script:guestPowershell = "C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"

# The made-up agent, and the shortest answer time the app takes.
function Set-AgentSettings {
    param([hashtable]$Extra = @{})
    $settings = @{
        agent         = @{ background_answer_minutes = 1 }
        agent_servers = @{
            "made-up" = @{
                type    = "custom"
                command = $script:guestPowershell
                args    = @("-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", "$($script:agentFolder)\made-up-agent.ps1")
            }
        }
    }
    foreach ($key in $Extra.Keys) { $settings[$key] = $Extra[$key] }
    Set-GuestSettings $settings
}

# The agent's log since the current project was started.
function Get-AgentLines {
    @((Get-GuestText $script:agentLog) -split "`r?`n" | Where-Object { $_ } | Select-Object -Skip $script:agentLogStart)
}

function Get-LineTime {
    param([string]$Line)
    [datetimeoffset]::Parse($Line.Split(" ")[0], [cultureinfo]::InvariantCulture)
}

function Wait-AgentLine {
    param([string]$Pattern, [double]$Within, [string]$Awaited)
    $script:agentLine = $null
    [void](Wait-Step $Awaited $Within { $script:agentLine = Get-AgentLines | Where-Object { $_ -match $Pattern } | Select-Object -First 1; $script:agentLine })
    if (-not $script:agentLine) { throw "not seen: $Awaited. The agent's log: $((Get-AgentLines | Select-Object -Last 5) -join ' / ')" }
    $script:agentLine
}

# Every process of the app: each feathercode.exe and everything below it, but
# for the tray program, which is meant to stay.
function Get-AppProcesses {
    $code = @'
$all = @(Get-CimInstance Win32_Process)
$seen = @{}
$queue = New-Object System.Collections.Queue
$all | Where-Object { $_.Name -eq 'feathercode.exe' } | ForEach-Object { $queue.Enqueue($_) }
while ($queue.Count) {
    $process = $queue.Dequeue()
    $number = [int]$process.ProcessId
    if ($seen.ContainsKey($number)) { continue }
    $seen[$number] = $true
    $main = $process.ExecutablePath -eq '__TARGET__\feathercode.exe' -and "$($process.CommandLine)" -notmatch '--crash-handler|--agent-tools'
    $line = "$($process.CommandLine)" -replace '\s+', ' '
    'process={0}|{1}|{2}|{3}|{4}' -f $number, $process.CreationDate.ToFileTimeUtc(), $main, $process.Name, $line.Substring(0, [Math]::Min(300, $line.Length))
    $all | Where-Object { $_.ParentProcessId -eq $number -and $_.Name -ne 'feathercode-tray.exe' -and $_.CreationDate -ge $process.CreationDate } | ForEach-Object { $queue.Enqueue($_) }
}
'listed'
'@.Replace('__TARGET__', $app.Target)
    $output = Invoke-GuestCode -Code $code -InProcess
    if ($output -notmatch '(?m)^listed') { throw "the guest did not list the app's processes: $output" }
    @([regex]::Matches($output, '(?m)^process=(\d+)\|(\d+)\|(True|False)\|([^|]*)\|(.*?)\s*$') | ForEach-Object {
            [pscustomobject]@{ Id = [int]$_.Groups[1].Value; Started = $_.Groups[2].Value; Main = $_.Groups[3].Value -eq "True"; Name = $_.Groups[4].Value; Command = $_.Groups[5].Value }
        })
}

function Format-Processes {
    param([object[]]$Processes)
    @($Processes | ForEach-Object { "$($_.Id) $($_.Name): $($_.Command)" }) -join "`n"
}

# Wait until none of the listed processes, and nothing that they have started
# since, runs any more. The time is taken in the guest, from after -Kill when
# one is given. -Ignore is a pattern of command lines that may stay.
function Wait-ProcessesGone {
    param([object[]]$Processes, [double]$Within, [int]$Kill = 0, [string]$Ignore = '(?!)')
    if (-not $Processes) { throw "there is no list of processes to wait for" }
    $limit = [math]::Max(1, [math]::Min($Within * $script:Timing.Pace, ($script:stepEnd - (Get-AwakeSeconds))))
    $code = @'
$watch = @{}
foreach ($pair in '__PAIRS__' -split ',') { $number, $started = $pair -split ':'; $watch[[int]$number] = [long]$started }
if (__KILL__) { Stop-Process -Id __KILL__ -Force }
$clock = [Diagnostics.Stopwatch]::StartNew()
do {
    $alive = @(Get-CimInstance Win32_Process | Where-Object {
            if (-not $_.CreationDate) { return $false }
            $started = $_.CreationDate.ToFileTimeUtc()
            $number = [int]$_.ProcessId
            $parent = [int]$_.ParentProcessId
            ($watch.ContainsKey($number) -and $watch[$number] -eq $started) -or
            ($watch.ContainsKey($parent) -and $started -ge $watch[$parent] -and $_.Name -ne 'feathercode-tray.exe')
        })
    foreach ($process in $alive) { $watch[[int]$process.ProcessId] = $process.CreationDate.ToFileTimeUtc() }
    $left = @($alive | Where-Object { "$($_.CommandLine)" -notmatch '__IGNORE__' })
    if (-not $left.Count) { break }
    Start-Sleep -Milliseconds 700
} while ($clock.Elapsed.TotalSeconds -lt __LIMIT__)
"seconds=$([int][math]::Ceiling($clock.Elapsed.TotalSeconds))"
"at=$((Get-Date).ToString('o'))"
$left | ForEach-Object { 'left={0} {1} {2}' -f $_.ProcessId, $_.Name, ("$($_.CommandLine)" -replace '\s+', ' ') }
'done'
'@.Replace('__PAIRS__', (@($Processes | ForEach-Object { "$($_.Id):$($_.Started)" }) -join ",")).Replace('__KILL__', "$Kill").Replace('__IGNORE__', $Ignore).Replace('__LIMIT__', "$([int][math]::Ceiling($limit))")
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $output = Invoke-GuestCode -Code $code -InProcess -TimeoutSec ([int]$limit + 45)
    if ($output -notmatch '(?m)^done' -or $output -notmatch '(?m)^seconds=(\d+)') { throw "the guest did not watch the processes: $output" }
    $seconds = [int]$Matches[1]
    $at = [datetimeoffset]::Parse([regex]::Match($output, '(?m)^at=(\S+)').Groups[1].Value, [cultureinfo]::InvariantCulture)
    $left = @([regex]::Matches($output, '(?m)^left=(.*?)\s*$') | ForEach-Object { $_.Groups[1].Value })
    Write-Timing -Kind wait -What "the app's processes end" -Sec $clock.Elapsed.TotalSeconds -Deadline $limit -Met ($left.Count -eq 0)
    [pscustomobject]@{ Left = $left; Seconds = $seconds; At = $at }
}

function Test-GuestProcess {
    param([string]$Name)
    (Invoke-GuestCode -Code "`"there=`$([bool](Get-Process '$Name' -ErrorAction SilentlyContinue))`"" -InProcess) -match "there=True"
}

# A fresh app on a project of its own, a new session of the made-up agent in a
# tab and one prompt. A project of its own has no session of an earlier step to
# restore.
function Start-AgentProject {
    param([string]$Name, [string]$Prompt)
    $project = "$guestHome\Documents\$Name"
    Stop-App
    $script:openProject = ""
    $code = @'
New-Item -ItemType Directory -Force '__PROJECT__\src' | Out-Null
[IO.File]::WriteAllText('__PROJECT__\readme.txt', "agents`n")
[IO.File]::WriteAllText('__PROJECT__\src\main.rs', "fn main() {}`n")
Remove-Item "$env:LOCALAPPDATA\FeatherCode\background_agents.json", '__AGENT__\left.pid' -Force -ErrorAction SilentlyContinue
'@.Replace('__PROJECT__', $project).Replace('__AGENT__', $script:agentFolder)
    [void](Invoke-GuestCode -Code $code -InProcess)
    $script:agentLogStart = 0
    $script:agentLogStart = @(Get-AgentLines).Count
    Start-Feather $project
    # The guest's keymap binds this to a new session of the made-up agent, which
    # opens as a tab of the editor area and takes the focus.
    Send-Keys "ctrl+alt+shift+g"
    [void](Wait-AgentLine ' out \{.*"result":\{"sessionId"' 30 "a new session of the made-up agent")
    Wait-ScreenSettled -TimeoutSec 4 -What "the session's tab takes text"
    Send-Text $Prompt
    Send-Keys "enter"
    $line = Wait-AgentLine ' in \{.*"method":"session/prompt"' 20 "the prompt '$Prompt' at the agent"
    [pscustomobject]@{ Project = $project; AgentId = [int][regex]::Match($line, ' pid=(\d+) ').Groups[1].Value; PromptedAt = Get-LineTime $line }
}

# Alt+F4 on the app's window. False when a window, as a question, stays.
function Close-AgentWindow {
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Send-Keys "alt+f4"
    Wait-Step "no window of the app is left" 10 { -not @(Get-AppWindows).Count }
}

# A notification stays for a few seconds only.
function Add-ToastPicture {
    param([string]$Name)
    Wait-ScreenSettled -TimeoutSec 4 -MinSec 1.5 -What "the notification is drawn"
    Add-Picture $Name
}

function Get-BackgroundStatus {
    $text = Get-GuestText "$guestHome\AppData\Local\FeatherCode\background_agents.json"
    if ($text) { $text | ConvertFrom-Json }
}

# What the tray sends to the IDE, through the pipe of its second instance.
function Send-BackgroundRequest {
    param([string]$Request)
    $code = @'
$pipe = New-Object IO.Pipes.NamedPipeClientStream('.', 'FeatherCode-Editor-Named-Pipe', [IO.Pipes.PipeDirection]::Out)
try {
    $pipe.Connect(5000)
    $bytes = [Text.Encoding]::UTF8.GetBytes('feathercode-background://__REQUEST__')
    $pipe.Write($bytes, 0, $bytes.Length)
    $pipe.Flush()
} finally { $pipe.Dispose() }
'sent'
'@.Replace('__REQUEST__', $Request)
    [void](Invoke-GuestCode -Code $code)
}

function Invoke-BackgroundGroup {
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $script:working = $null
    $script:workingProcesses = @()
    Start-GroupClock 9

    Invoke-Step -Id "T13.0" -Title "The made-up agent in the guest, and the tray program" -Expect "the agent answers in Windows PowerShell; the tray runs" -LimitSec 150 -Setup {
        Install-IfMissing
        Stop-App
        $script:openProject = ""
        [void](Invoke-GuestCode -Code "Remove-Item '$($script:agentFolder)' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$($script:agentFolder)' | Out-Null" -InProcess)
        Copy-ToGuest -Path (Join-Path $PSScriptRoot "made-up-agent.ps1") -GuestDirectory $script:agentFolder
        Set-GuestFile $keymap '[{"context":"Workspace","bindings":{"ctrl-alt-shift-g":["agent::NewExternalAgentThread",{"agent":"made-up"}]}}]'
        Set-AgentSettings
        $code = @'
'{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":1}}' | & '__EXE__' -NoProfile -NonInteractive -ExecutionPolicy Bypass -File '__AGENT__\made-up-agent.ps1' -Folder '__AGENT__-check'
'@.Replace('__EXE__', $script:guestPowershell).Replace('__AGENT__', $script:agentFolder)
        $answer = Invoke-GuestCode -Code $code
        if (-not (Test-GuestProcess "feathercode-tray")) { Start-GuestExe -Exe $tray }
        $runs = Wait-Step "the tray process" 15 { Test-GuestProcess "feathercode-tray" }
        Set-Check ($answer -match '"protocolVersion":1' -and $runs) "the agent answered initialize: $($answer -match '"protocolVersion":1'); tray runs: $runs" -Output $answer
    }

    Invoke-Step -Id "T13.1" -Title "Alt+F4 while an agent works" -Expect "no question and no window; the IDE and the agent run on; a notification says so" -LimitSec 100 {
        $script:working = Start-AgentProject "Feather agents 1" "work 40"
        $script:workingProcesses = @(Get-AppProcesses)
        $closed = Close-AgentWindow
        Add-ToastPicture "agents-toast-working"
        $after = @(Get-AppProcesses)
        $main = @($after | Where-Object { $_.Main })
        $agent = @($after | Where-Object { $_.Id -eq $script:working.AgentId })
        Set-Check ($closed -and $main.Count -eq 1 -and $agent.Count -eq 1) "no window after Alt+F4: $closed; IDE processes: $($main.Count); agent process $($script:working.AgentId) runs: $($agent.Count -eq 1); read the picture: a notification that an agent still works, and no question" -Output (Format-Processes $after)
    }

    Invoke-Step -Id "T13.2" -Title "The status file and the tray's popup name the agent" -Expect "background_agents.json holds the working agent; the popup shows it" -LimitSec 50 {
        $main = @($script:workingProcesses | Where-Object { $_.Main })
        $script:status = $null
        [void](Wait-Step "the status file names an agent" 8 { $script:status = Get-BackgroundStatus; $script:status.agents.Count })
        $popup = Open-TrayPopup -Arguments "--popup"
        Add-Picture "agents-tray-popup"
        Send-Keys "esc"
        [void](Wait-Step "the popup closes" 6 { -not (Get-TrayPopupWindow) })
        $agents = @($script:status.agents | Where-Object { $_ })
        $ok = $popup.Alive -and $agents.Count -eq 1 -and $main.Count -eq 1 -and $script:status.process_id -eq $main[0].Id -and
        $agents[0].agent -match 'made.?up' -and $agents[0].state.kind -eq "working"
        Set-Check $ok "popup open: $($popup.Alive); status file: $(if ($script:status) { $script:status | ConvertTo-Json -Depth 5 -Compress } else { 'absent' }); read the picture: the popup names this agent"
    }

    Invoke-Step -Id "T13.3" -Title "The turn ends and the idle time passes" -Expect "the IDE, the agent and everything below them are gone; the tray stays" -LimitSec 170 {
        if (-not $script:workingProcesses) { throw "T13.1 listed no processes" }
        $before = @(@($script:workingProcesses) + @(Get-AppProcesses) | Sort-Object Id, Started -Unique)
        $gone = Wait-ProcessesGone $before 150
        $turn = Get-AgentLines | Where-Object { $_ -match ' out \{.*"stopReason":"end_turn"' } | Select-Object -Last 1
        $idle = if ($turn) { [int]($gone.At - (Get-LineTime $turn)).TotalSeconds } else { -1 }
        $trayRuns = Test-GuestProcess "feathercode-tray"
        $status = Get-BackgroundStatus
        Add-Picture "agents-all-gone"
        # The idle time is 60 s: an app that went sooner did not wait for it.
        $ok = $turn -and $gone.Left.Count -eq 0 -and $idle -ge 55 -and $trayRuns
        Set-Check $ok "turn finished: $([bool]$turn); gone $idle s after it; processes before: $($before.Count), left: $($gone.Left.Count); tray runs: $trayRuns; status file afterwards: $(if ($status) { $status | ConvertTo-Json -Depth 5 -Compress } else { 'absent' })" `
            -Output "before:`n$(Format-Processes $before)`nleft:`n$($gone.Left -join "`n")"
    }

    Invoke-Step -Id "T13.4" -Title "A command left running keeps the IDE, and Stop ends it" -Expect "after the idle time the IDE and the command still run, without a notification, because the command was left before the window closed, and Stop ends all" -LimitSec 170 {
        $session = Start-AgentProject "Feather agents 4" "leave"
        [void](Wait-AgentLine ' out \{.*"stopReason":"end_turn"' 20 "the end of the turn")
        $since = [System.Diagnostics.Stopwatch]::StartNew()
        $command = [int](Get-GuestText "$($script:agentFolder)\left.pid").Trim()
        $closed = Close-AgentWindow
        Add-ToastPicture "agents-toast-at-close"
        # A notification about the command would come when the idle time has passed.
        Hold-For ([math]::Max(0, 61 - $since.Elapsed.TotalSeconds)) -Exact -Reason "T13.4: the app's idle time of 60 s passes while the command runs"
        Add-ToastPicture "agents-toast-command"
        Hold-For ([math]::Max(0, 70 - $since.Elapsed.TotalSeconds)) -Exact -Reason "T13.4: the command still runs after the idle time"
        $running = @(Get-AppProcesses)
        $main = @($running | Where-Object { $_.Main })
        $sleeper = @($running | Where-Object { $_.Name -eq "powershell.exe" -and $_.Command -match 'Start-Sleep 600' })
        $status = Get-BackgroundStatus
        $agents = @($status.agents | Where-Object { $_ })
        $kept = $main.Count -eq 1 -and @($running | Where-Object { $_.Id -eq $command }).Count -eq 1 -and $sleeper.Count -ge 1
        $named = $agents.Count -eq 1 -and $agents[0].state.kind -eq "commands_left"
        $left = @("not asked to stop: the status file names no agent")
        if ($agents.Count) {
            Send-BackgroundRequest "stop/$($agents[0].id)"
            $left = @((Wait-ProcessesGone $running 30).Left)
        }
        Set-Check ($closed -and $kept -and $named -and $left.Count -eq 0) "no window after Alt+F4: $closed; 70 s after the turn IDE and command run: $kept; status file: $(if ($status) { $status | ConvertTo-Json -Depth 5 -Compress } else { 'absent' }); processes left after Stop: $($left.Count); read the picture: no notification about the command" `
            -Output "while the command ran:`n$(Format-Processes $running)`nleft after Stop:`n$($left -join "`n")"
    }

    Invoke-Step -Id "T13.5" -Title "Open the project again while its agent works" -Expect "the same process shows one window with the live session" -LimitSec 90 {
        $session = Start-AgentProject "Feather agents 5" "work 60"
        $first = @(Get-AppProcesses | Where-Object { $_.Main })
        $closed = Close-AgentWindow
        Start-GuestExe -Exe "$($app.Target)\bin\feathercode.exe" -Arguments $session.Project
        $shown = Wait-Step "a window of the app again" 20 { @(Get-AppWindows).Count }
        Wait-ScreenSettled -TimeoutSec 4 -MinSec 2 -What "the session is drawn"
        Add-Picture "agents-shown-again"
        $windows = @(Get-AppWindows).Count
        $now = @(Get-AppProcesses)
        $main = @($now | Where-Object { $_.Main })
        $agent = @($now | Where-Object { $_.Id -eq $session.AgentId }).Count -eq 1
        $reopened = @(Get-AgentLines | Where-Object { $_ -match ' in \{.*"method":"session/(new|load|resume)"' -and (Get-LineTime $_) -gt $session.PromptedAt })
        $same = $first.Count -eq 1 -and $main.Count -eq 1 -and $main[0].Id -eq $first[0].Id
        Set-Check ($closed -and $shown -and $windows -eq 1 -and $same -and $agent -and $reopened.Count -eq 0) "no window after Alt+F4: $closed; windows after the command line: $windows; same IDE process: $same; same agent process runs: $agent; sessions opened anew: $($reopened.Count); read the picture: the tab of the session 'work 60' with its parts"
    }

    Invoke-Step -Id "T13.6" -Title "An agent asks while no window is there" -Expect "a notification; after the answer time of 1 minute the agent ends and the IDE ends" -LimitSec 180 {
        $session = Start-AgentProject "Feather agents 6" "ask"
        [void](Wait-AgentLine ' out \{.*session/request_permission' 10 "the agent's question")
        $processes = @(Get-AppProcesses)
        $closed = Close-AgentWindow
        $clock = [System.Diagnostics.Stopwatch]::StartNew()
        Add-ToastPicture "agents-toast-question"
        # The second notification comes when the agent is ended, so the picture is taken then.
        [void](Wait-ProcessesGone @($processes | Where-Object { $_.Id -eq $session.AgentId }) 130)
        $waited = [int]$clock.Elapsed.TotalSeconds
        Add-ToastPicture "agents-toast-ended"
        $gone = Wait-ProcessesGone $processes 30
        $heard = @(Get-AgentLines | Where-Object { $_ -match ' in \{.*("outcome"|session/cancel)' } | ForEach-Object { $_ -replace '^.*? in ', '' })
        Set-Check ($closed -and $gone.Left.Count -eq 0 -and $waited -ge 50) "no window after Alt+F4: $closed; the agent ended after $waited s; processes left: $($gone.Left.Count); read the picture with the question's notification, and the film for the one that says the agent was ended: it is gone after 5 seconds" `
            -Output "the agent heard:`n$($heard -join "`n")`nleft:`n$($gone.Left -join "`n")"
    }

    Invoke-Step -Id "T13.7" -Title "Alt+F4 without a working agent" -Expect "the IDE and its agent end within 15 seconds" -LimitSec 60 {
        [void](Start-AgentProject "Feather agents 7" "work 1")
        [void](Wait-AgentLine ' out \{.*"stopReason":"end_turn"' 15 "the end of the turn")
        $processes = @(Get-AppProcesses)
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Keys "alt+f4"
        $gone = Wait-ProcessesGone $processes 15
        $windows = @(Get-AppWindows).Count
        Add-Picture "agents-closed-idle"
        Set-Check ($gone.Left.Count -eq 0 -and $windows -eq 0) "gone after $($gone.Seconds) s; processes before: $($processes.Count), left: $($gone.Left.Count); windows: $windows" `
            -Output "before:`n$(Format-Processes $processes)`nleft:`n$($gone.Left -join "`n")"
    }

    Invoke-Step -Id "T13.8" -Title "The IDE is ended hard" -Expect "a terminal's programs, the language server and the agent with its command are gone within 10 seconds" -LimitSec 110 {
        # A made-up language server: a process that only waits, started the way a real one is.
        $server = @{ path = $script:guestPowershell; arguments = @("-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 600 # feather-vm-language-server") }
        Set-AgentSettings @{ enable_language_server = $true; lsp = @{ "rust-analyzer" = @{ binary = $server } } }
        $session = Start-AgentProject "Feather agents 8" "leave"
        [void](Wait-AgentLine ' out \{.*"stopReason":"end_turn"' 20 "the end of the turn")
        $command = [int](Get-GuestText "$($script:agentFolder)\left.pid").Trim()
        Open-InApp "$($session.Project)\src\main.rs"
        $hasServer = Wait-Step "the language server runs" 15 { @(Get-AppProcesses | Where-Object { $_.Command -match 'feather-vm-language-server' }).Count }
        # A classic program. Notepad and other apps of the Store start outside of every job of their
        # caller, so they outlive the IDE.
        $windowed = @'
Get-CimInstance Win32_Process -Filter "Name='winver.exe'" | ForEach-Object { 'winver={0}|{1}' -f $_.ProcessId, $_.CreationDate.ToFileTimeUtc() }
'listed'
'@
        $old = Invoke-GuestCode -Code $windowed -InProcess
        Send-Keys "alt+f12"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1500 -What "the terminal and its shell"
        Send-Text "start winver; ping -t localhost"
        Send-Keys "enter"
        $script:new = @()
        $started = Wait-Step "ping and winver run" 15 {
            $script:new = @([regex]::Matches((Invoke-GuestCode -Code $windowed -InProcess), 'winver=(\d+)\|(\d+)') | Where-Object { $old -notmatch [regex]::Escape($_.Value) })
            $script:new.Count -and @(Get-AppProcesses | Where-Object { $_.Name -eq "PING.EXE" }).Count
        }
        Add-Picture "agents-terminal-before-kill"
        $processes = @(Get-AppProcesses)
        $processes += @($script:new | ForEach-Object { [pscustomobject]@{ Id = [int]$_.Groups[1].Value; Started = $_.Groups[2].Value; Main = $false; Name = "winver"; Command = "started from the terminal" } } |
                Where-Object { $processes.Id -notcontains $_.Id })
        $main = @($processes | Where-Object { $_.Main })
        if ($main.Count -ne 1) { throw "IDE processes before the end: $($main.Count)" }
        $have = [ordered]@{
            ping              = @($processes | Where-Object { $_.Name -eq "PING.EXE" }).Count -ge 1
            winver            = $script:new.Count -ge 1
            "language server" = $hasServer
            agent             = @($processes | Where-Object { $_.Id -eq $session.AgentId }).Count -eq 1
            "agent's command" = @($processes | Where-Object { $_.Id -eq $command }).Count -eq 1
        }
        # The crash handler outlives the IDE on purpose.
        $gone = Wait-ProcessesGone $processes 10 -Kill $main[0].Id -Ignore '--crash-handler'
        $script:openProject = ""
        Add-Picture "agents-after-kill"
        if ($gone.Left.Count) {
            $numbers = @($gone.Left | ForEach-Object { $_.Split(" ")[0] }) -join ","
            [void](Invoke-GuestCode -Code "Stop-Process -Id $numbers -Force -ErrorAction SilentlyContinue" -InProcess)
        }
        $missing = @($have.Keys | Where-Object { -not $have[$_] })
        Set-Check ($started -and -not $missing -and $gone.Left.Count -eq 0) "running before the end: $(($have.Keys | Where-Object { $have[$_] }) -join ', ')$(if ($missing) { "; not running, so not proven: $($missing -join ', ')" }); left after $($gone.Seconds) s: $($gone.Left.Count)" `
            -Output "before:`n$(Format-Processes $processes)`nleft:`n$($gone.Left -join "`n")"
    }

    # Also when the steps above were skipped: the tray runs from the folder an
    # uninstall removes, and the other groups expect none of these settings.
    Stop-App
    $script:openProject = ""
    [void](Invoke-GuestCode -Code "Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item '$keymap' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
    $log = Get-GuestText $script:agentLog
    if ($log) { Set-Content (Join-Path $logs "agent.log") $log -NoNewline }
}

# ---------------------------------------------------------------- T14, agents in a terminal
# The guest has no real agent: made-up-claude.ps1, behind a claude.cmd on the
# PATH, does what Feather sees of Claude Code and writes each step to claude.log.
$script:claudeFolder = "C:\vmtest\made-up-claude"
$script:claudeLog = "C:\vmtest\made-up-claude\claude.log"
$script:claudeCommand = '@"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0made-up-claude.ps1" %*'
$script:claudeLogStart = 0
# Its sessions, as the rows of the list are named: title, agent, state, age.
$script:claudeRow = "*, Claude Code, "
$script:newClaudeSession = "New Session with Claude Code in Terminal"

# The list of sessions at the left. The key focuses it, and hides it when it has
# the focus.
function Switch-SessionList {
    Send-Keys "ctrl+alt+shift+j"
    Wait-ScreenSettled -TimeoutSec 4 -MinSec 1 -What "the list of sessions"
}

# The made-up claude's log since the last Skip-ClaudeLines.
function Get-ClaudeLines {
    @((Get-GuestText $script:claudeLog) -split "`r?`n" | Where-Object { $_ } | Select-Object -Skip $script:claudeLogStart)
}

function Skip-ClaudeLines {
    $script:claudeLogStart = 0
    $script:claudeLogStart = @(Get-ClaudeLines).Count
}

function Wait-ClaudeLine {
    param([string]$Pattern, [double]$Within, [string]$Awaited)
    $script:claudeLine = $null
    [void](Wait-Step $Awaited $Within { $script:claudeLine = Get-ClaudeLines | Where-Object { $_ -match $Pattern } | Select-Object -First 1; $script:claudeLine })
    if (-not $script:claudeLine) { throw "not seen: $Awaited. The made-up claude's log: $((Get-ClaudeLines | Select-Object -Last 5) -join ' / ')" }
    $script:claudeLine
}

# What Feather's own program last wrote for the terminal's agent.
function Get-ReportState {
    $text = Get-GuestText $script:claudeReport
    if ($text) { "$(($text | ConvertFrom-Json).state)" }
}

# The made-up claude's cmd.exe and PowerShell, whoever their parent is.
function Get-ClaudeProcesses {
    $code = @'
Get-CimInstance Win32_Process | Where-Object { "$($_.CommandLine)" -match 'made-up-claude\\(claude\.cmd|made-up-claude\.ps1)' } |
    ForEach-Object { 'claude={0}|{1}' -f $_.ProcessId, $_.Name }
'listed'
'@
    $output = Invoke-GuestCode -Code $code -InProcess
    if ($output -notmatch '(?m)^listed') { throw "the guest did not list the made-up claude's processes: $output" }
    @([regex]::Matches($output, '(?m)^claude=(\d+)\|(.*?)\s*$') | ForEach-Object { [pscustomobject]@{ Id = [int]$_.Groups[1].Value; Name = $_.Groups[2].Value } })
}

function Invoke-TerminalAgentGroup {
    $project = "$guestHome\Documents\Feather terminal"
    $shellProject = "$guestHome\Documents\Feather shell"
    $otherProject = "$guestHome\Documents\Feather other"
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $script:claudeSession = $null
    $script:claudeReport = $null
    Start-GroupClock 17

    Invoke-Step -Id "T14.0" -Title "The made-up claude on the guest's PATH, a project and the tray program" -Expect "claude.cmd answers in Windows PowerShell; the tray runs; the app opens the project" -LimitSec 180 -Setup {
        Install-IfMissing
        if (-not $script:gitProblem) { Install-GuestGit }
        Stop-App
        $script:openProject = ""
        [void](Invoke-GuestCode -Code "Remove-Item '$($script:claudeFolder)' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$($script:claudeFolder)' | Out-Null" -InProcess)
        Copy-ToGuest -Path (Join-Path $PSScriptRoot "made-up-claude.ps1") -GuestDirectory $script:claudeFolder
        Set-GuestFile "$($script:claudeFolder)\claude.cmd" "$($script:claudeCommand)`r`n"
        $code = @'
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
[Environment]::SetEnvironmentVariable('Path', ("$path".TrimEnd(';') + ';__FOLDER__'), 'User')
'exit' | & '__FOLDER__\claude.cmd'
'@.Replace('__FOLDER__', $script:claudeFolder)
        $answer = Invoke-GuestCode -Code $code
        $script:guestExtraPath = $script:claudeFolder
        # A repository, so that the New Session dialog has all its fields.
        $code = @'
Remove-Item -LiteralPath '__PROJECT__', '__SHELL__', '__OTHER__' -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force '__PROJECT__', '__SHELL__', '__OTHER__' | Out-Null
[IO.File]::WriteAllText('__OTHER__\readme.txt', "another project`n")
[IO.File]::WriteAllText('__PROJECT__\notes.md', "# Notes`n`nA made-up project.`n")
[IO.File]::WriteAllText('__SHELL__\readme.txt', "a shell`n")
if (Test-Path '__GIT__\git.exe') {
    Set-Location -LiteralPath '__PROJECT__'
    & '__GIT__\git.exe' init -q -b main
    & '__GIT__\git.exe' config user.name 'Vm Tester'
    & '__GIT__\git.exe' config user.email 'vm@example.invalid'
    & '__GIT__\git.exe' config core.autocrlf false
    & '__GIT__\git.exe' config commit.gpgsign false
    & '__GIT__\git.exe' add -A
    & '__GIT__\git.exe' commit -q -m 'Initial commit'
}
$global:LASTEXITCODE = 0
'@.Replace('__PROJECT__', $project).Replace('__SHELL__', $shellProject).Replace('__OTHER__', $otherProject).Replace('__GIT__', $script:guestGit)
        [void](Invoke-GuestCode -Code $code)
        # Without a context, so that it works from the terminal and from the session list.
        Set-GuestFile $keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        Set-GuestSettings
        if (-not (Test-GuestProcess "feathercode-tray")) { Start-GuestExe -Exe $tray }
        $runs = Wait-Step "the tray process" 15 { Test-GuestProcess "feathercode-tray" }
        Start-Feather $project
        $script:stepProject = $project
        Set-Check ($answer -match 'Made-up claude' -and $runs) "claude.cmd answered: $($answer -match 'Made-up claude'); tray runs: $runs" -Output $answer
    }

    Invoke-Step -Id "T14.1" -Title "New Session in the toolbar starts 'Claude Code in Terminal' in a tab" -Expect "the menu of the toolbar lists it; the program gets --settings and its SessionStart hook runs; the terminal is a tab of the editor area" -LimitSec 180 {
        Open-InApp "$project\notes.md"
        Invoke-Palette "workspace: close all docks"
        # The user guide's picture of the dialog, with the list of agents open.
        Invoke-Palette "feather sessions: new session in worktree"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the New Session dialog lists its agents"
        $agentList = Invoke-NamedControl "Feather Agent" -TimeoutSec 6
        Wait-ScreenSettled -TimeoutSec 3 -What "the list of agents"
        Add-GuidePicture "guide-new-session"
        Send-Keys "esc"
        if ($agentList) { Send-Keys "esc" }
        Wait-ScreenSettled -TimeoutSec 3 -What "the dialog closes"

        Skip-ClaudeLines
        $listed = $false
        foreach ($attempt in 1, 2) {
            if (-not (Invoke-NamedControl "Agents and Presets" -TimeoutSec 8)) { throw "the toolbar has no 'Agents and Presets' for UI Automation" }
            Wait-ScreenSettled -TimeoutSec 4 -MinSec 1 -What "the menu of New Session"
            # The menu looks for the agents when it opens.
            $listed = Invoke-NamedControl "Claude Code in Terminal" -NoClick -TimeoutSec 6
            if ($listed -or $attempt -eq 2) { break }
            Send-Keys "esc"
            Wait-ScreenSettled -TimeoutSec 4 -MinSec 3 -What "the menu closes"
        }
        Add-Picture "terminal-agent-menu"
        if (-not (Invoke-NamedControl "Claude Code in Terminal")) { throw "'Claude Code in Terminal' is not found in the menu of New Session" }
        $start = Wait-ClaudeLine ' start arguments=' 30 "the start of the made-up claude"
        $hook = Wait-ClaudeLine ' hook SessionStart ' 20 "its SessionStart hook"
        $script:claudeSession = [regex]::Match((Wait-ClaudeLine ' session=' 5 "its session id"), ' session=(\S+)').Groups[1].Value
        $script:claudeReport = [regex]::Match((Wait-ClaudeLine ' report=' 5 "the path of its report"), ' report=(.*?)\s*$').Groups[1].Value
        Wait-ScreenSettled -TimeoutSec 4 -What "the terminal is drawn"
        Add-Picture "terminal-agent-started"
        $ok = $start -match '--settings \S' -and $hook -match 'hook SessionStart exit=0' -and $script:claudeReport -match '\\terminal_agents\\[0-9a-f-]+\.json$'
        Set-Check $ok "entry found by name: $listed; the agent list of the dialog opened: $agentList; read the pictures: the entry in the menu, then the terminal in a tab of the editor area" -Output "$start`n$hook`nreport: $($script:claudeReport)"
    }

    Invoke-Step -Id "T14.2" -Title "The list at the left shows the session working, then not" -Expect "the report says working and then done; the row of the session says 'working' and then 'idle' or 'done, not read'" -LimitSec 100 {
        if (-not $script:claudeReport) { throw "T14.1 started no agent" }
        Skip-ClaudeLines
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Text "work 20"
        Send-Keys "enter"
        [void](Wait-ClaudeLine ' read work 20$' 10 "the typed line at the made-up claude")
        $working = Wait-Step "the report says working" 10 { (Get-ReportState) -eq "working" }
        Switch-SessionList
        $listedWorking = Invoke-NamedControl "$($script:claudeRow)working, *" -NoClick
        Add-Picture "session-list-working"
        [void](Wait-ClaudeLine ' hook Stop ' 40 "the Stop hook")
        $done = Wait-Step "the report says done" 10 { (Get-ReportState) -eq "done" }
        Wait-ScreenSettled -TimeoutSec 4 -MinSec 1.5 -What "the session list shows the end"
        # Its tab is on the screen, so the end can count as read.
        $listedDone = (Invoke-NamedControl "$($script:claudeRow)idle, *" -NoClick -TimeoutSec 4) -or
        (Invoke-NamedControl "$($script:claudeRow)done, not read, *" -NoClick -TimeoutSec 2)
        Add-Picture "session-list-done"
        # The list has the focus, so this hides it.
        Switch-SessionList
        Set-Check ($working -and $done -and $listedWorking -and $listedDone) "the report said working: $working, then done: $done; the row said working: $listedWorking, then no longer: $listedDone; read the pictures: the list at the left with the Claude Code session" -Output (Get-GuestText $script:claudeReport)
    }

    Invoke-Step -Id "T14.3" -Title "Closing the tab leaves the agent at work; a click in the list opens it again" -Expect "the program runs on after its tab is closed; the click shows the same program, which takes a typed line" -LimitSec 120 {
        if (-not $script:claudeReport) { throw "T14.1 started no agent" }
        Skip-ClaudeLines
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Text "work 30"
        Send-Keys "enter"
        [void](Wait-ClaudeLine ' read work 30$' 10 "the typed line at the made-up claude")
        [void](Wait-Step "the report says working" 10 { (Get-ReportState) -eq "working" })
        $claude = @(Get-ClaudeProcesses)
        # Closes the tab from inside a terminal, which keeps the palette's key for itself.
        Send-Keys "ctrl+shift+w"
        Wait-ScreenSettled -TimeoutSec 4 -What "the tab is closed"
        Add-Picture "session-tab-closed"
        Switch-SessionList
        $alive = @(Get-ClaudeProcesses)
        $runsOn = $claude.Count -ge 2 -and @($claude | Where-Object { $alive.Id -notcontains $_.Id }).Count -eq 0 -and (Get-ReportState) -eq "working"
        $clicked = Invoke-NamedControl "$($script:claudeRow)working, *"
        Wait-ScreenSettled -TimeoutSec 5 -MinSec 1.5 -What "the session's tab is back"
        Add-Picture "session-tab-reopened"
        [void](Wait-ClaudeLine ' hook Stop ' 45 "the Stop hook")
        Send-Text "hello"
        Send-Keys "enter"
        $typed = Wait-Step "the line reaches the program" 10 { Get-ClaudeLines | Where-Object { $_ -match ' read hello$' } }
        $restarted = @(Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' })
        Set-Check ($runsOn -and $clicked -and $typed -and $restarted.Count -eq 0) "the program ran on without its tab: $runsOn; its row was clicked: $clicked; a line typed into the opened tab reached it: $typed; programs started anew: $($restarted.Count); read the pictures: no tab, then the tab again"
    }

    Invoke-Step -Id "T14.4" -Title "Alt+F4 while the agent in the terminal works" -Expect "no question and no window; the program runs on and the status file lists it; 60 s after its Stop the IDE and the program are gone; the tray stays" -LimitSec 220 {
        if (-not $script:claudeReport) { throw "T14.1 started no agent" }
        Skip-ClaudeLines
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Text "work 40"
        Send-Keys "enter"
        [void](Wait-ClaudeLine ' read work 40$' 10 "the typed line at the made-up claude")
        [void](Wait-Step "the report says working" 10 { (Get-ReportState) -eq "working" })
        Hold-For 3 -Reason "T14.4: Feather reads the report"
        $before = @(Get-AppProcesses)
        $claude = @(Get-ClaudeProcesses)
        $closed = Close-AgentWindow
        Add-ToastPicture "terminal-agent-toast-working"
        $script:status = $null
        [void](Wait-Step "the status file names an agent" 8 { $script:status = Get-BackgroundStatus; $script:status.agents.Count })
        $agents = @($script:status.agents | Where-Object { $_ })
        $alive = @(Get-ClaudeProcesses)
        $main = @(Get-AppProcesses | Where-Object { $_.Main -and $_.Command -notmatch '--agent-report' })
        $runsOn = $claude.Count -ge 2 -and @($claude | Where-Object { $alive.Id -notcontains $_.Id }).Count -eq 0
        $named = $agents.Count -eq 1 -and $agents[0].agent -eq "Claude Code" -and $agents[0].state.kind -eq "working" -and
        $main.Count -eq 1 -and $script:status.process_id -eq $main[0].Id
        $statusText = if ($script:status) { $script:status | ConvertTo-Json -Depth 5 -Compress } else { 'absent' }
        $stopped = Wait-ClaudeLine ' hook Stop ' 60 "the Stop hook"
        $gone = Wait-ProcessesGone $before 100
        $left = @(Get-ClaudeProcesses)
        $idle = [int]($gone.At - (Get-LineTime $stopped)).TotalSeconds
        $trayRuns = Test-GuestProcess "feathercode-tray"
        Add-Picture "terminal-agent-all-gone"
        # The idle time is 60 s: an app that went sooner did not wait for it.
        $ok = $closed -and $runsOn -and $named -and $gone.Left.Count -eq 0 -and $left.Count -eq 0 -and $idle -ge 55 -and $trayRuns
        Set-Check $ok "no window after Alt+F4: $closed; the program ran on: $runsOn; status file names it as working: $named; gone $idle s after Stop; processes left: $($gone.Left.Count), of the made-up claude: $($left.Count); tray runs: $trayRuns; read the pictures: a notification and no question" `
            -Output "status: $statusText`nbefore:`n$(Format-Processes $before)`nleft:`n$($gone.Left -join "`n")"
        # The next step opens the project itself.
        $script:stepProject = ""
        $script:openProject = ""
    }

    Invoke-Step -Id "T14.5" -Title "Open the project again: the tab comes back and continues" -Expect "the restored tab starts the program with --resume and the same id" -LimitSec 120 {
        if (-not $script:claudeSession) { throw "T14.1 started no agent" }
        $script:stepProject = ""
        Skip-ClaudeLines
        $script:openProject = ""
        Start-Feather $project
        $script:stepProject = $project
        $pattern = ' RESUMED '
        $byItself = Wait-Step "the restored tab starts the program" 30 { Get-ClaudeLines | Where-Object { $_ -match $pattern } }
        if (-not $byItself) {
            Switch-SessionList
            [void](Invoke-NamedControl "$($script:claudeRow)*")
        }
        $resumed = Wait-ClaudeLine $pattern 30 "the program started with --resume"
        $start = Wait-ClaudeLine ' start arguments=' 5 "its arguments"
        Wait-ScreenSettled -TimeoutSec 6 -MinSec 2 -What "the restored tab is drawn"
        Add-Picture "terminal-agent-resumed"
        $id = [regex]::Escape($script:claudeSession)
        Set-Check ($start -match "--resume $id(\s|$)" -and $resumed -match "RESUMED $id\s*$") "first id: $($script:claudeSession); started before the list was asked: $byItself; read the picture: 'RESUMED' with this id in the restored tab" -Output "$start`n$resumed"
    }

    Invoke-Step -Id "T14.6" -Title "New Session in the toolbar starts the last agent in a new tab" -Expect "one click starts a second program without --resume" -LimitSec 90 {
        if (-not $script:claudeSession) { throw "T14.1 started no agent" }
        Skip-ClaudeLines
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        $clicked = Invoke-NamedControl $script:newClaudeSession
        $start = Wait-ClaudeLine ' start arguments=' 30 "the start of a new made-up claude"
        $hook = Wait-ClaudeLine ' hook SessionStart ' 20 "its SessionStart hook"
        Wait-ScreenSettled -TimeoutSec 4 -What "the new tab is drawn"
        Add-Picture "session-new-from-toolbar"
        Set-Check ($clicked -and $start -notmatch '--resume' -and $hook -match 'exit=0') "the button was found by name: $clicked; read the picture: a second tab of Claude Code" -Output "$start`n$hook"
    }

    Invoke-Step -Id "T14.7" -Title "A session of another project opens as a tab in this window" -Expect "one window and the same IDE process; the program continues that session in its own folder" -LimitSec 180 {
        if (-not $script:claudeSession) { throw "T14.1 started no agent" }
        $script:stepProject = ""
        $script:openProject = ""
        Start-Feather $otherProject
        $script:stepProject = $otherProject
        Skip-ClaudeLines
        if (-not (Invoke-NamedControl $script:newClaudeSession)) { throw "the toolbar has no '$($script:newClaudeSession)' for UI Automation" }
        [void](Wait-ClaudeLine ' hook SessionStart ' 30 "the program in the other project")
        $other = [regex]::Match((Wait-ClaudeLine ' session=' 5 "its session id"), ' session=(\S+)').Groups[1].Value
        Wait-ScreenSettled -TimeoutSec 4 -What "the terminal is drawn"
        # Only a conversation with a message can be continued.
        Send-Text "work 2"
        Send-Keys "enter"
        [void](Wait-ClaudeLine ' hook Stop ' 30 "the end of its turn")

        $script:stepProject = ""
        $script:openProject = ""
        Start-Feather $project
        $script:stepProject = $project
        Skip-ClaudeLines
        $before = @(Get-AppProcesses | Where-Object { $_.Main -and $_.Command -notmatch '--agent-report' })
        Switch-SessionList
        Send-Keys "ctrl+f"
        Send-Text "Feather other"
        Wait-ScreenSettled -TimeoutSec 4 -MinSec 1 -What "the sessions of the other project are found"
        Add-Picture "session-search-other-project"
        Send-Keys "enter"
        $resumed = Wait-ClaudeLine " RESUMED $([regex]::Escape($other))\s*$" 60 "the other project's session continues"
        $program = [regex]::Match($resumed, ' pid=(\d+) ').Groups[1].Value
        $folder = Wait-ClaudeLine " pid=$program folder=" 10 "the folder of that program"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the tab of the other project's session"
        Add-Picture "session-of-other-project"
        $windows = @(Get-AppWindows).Count
        $now = @(Get-AppProcesses | Where-Object { $_.Main -and $_.Command -notmatch '--agent-report' })
        $same = $before.Count -eq 1 -and $now.Count -eq 1 -and $now[0].Id -eq $before[0].Id
        $inFolder = $folder -match 'folder=.*\\Feather other\s*$'
        Set-Check ($windows -eq 1 -and $same -and $inFolder) "windows: $windows; same IDE process: $same; the program works in the other project: $inFolder; read the pictures: the search, then the session's tab in the window of 'Feather terminal'" -Output "$resumed`n$folder"
    }

    Invoke-Step -Id "T14.8" -Title "Alt+F4 while a terminal runs a command that is no agent" -Expect "Feather asks; Cancel keeps the window and the command; Close Anyway ends both" -LimitSec 150 {
        $script:stepProject = ""
        $script:openProject = ""
        Start-Feather $shellProject
        $script:stepProject = $shellProject
        Send-Keys "alt+f12"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1500 -What "the terminal and its shell"
        Send-Text "ping -t localhost"
        Send-Keys "enter"
        if (-not (Wait-Step "ping runs" 15 { @(Get-AppProcesses | Where-Object { $_.Name -eq "PING.EXE" }).Count })) { throw "ping does not run in the terminal" }
        $processes = @(Get-AppProcesses)
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Keys "alt+f4"
        Wait-ScreenSettled -TimeoutSec 5 -MinSec 1 -What "the question"
        $asked = Invoke-NamedControl "Close Anyway" -NoClick
        Add-Picture "terminal-close-question"
        if (-not (Invoke-NamedControl "Cancel")) { Send-Keys "esc" }
        Wait-ScreenSettled -TimeoutSec 4 -What "the question is gone"
        $kept = @(Get-AppWindows).Count -ge 1 -and @(Get-AppProcesses | Where-Object { $_.Name -eq "PING.EXE" }).Count -ge 1
        $ended = $false
        if ($asked -and $kept) {
            Show-GuestWindow -ProcessName $app.Process | Out-Null
            Send-Keys "alt+f4"
            Wait-ScreenSettled -TimeoutSec 5 -MinSec 1 -What "the question again"
            if (Invoke-NamedControl "Close Anyway") {
                $gone = Wait-ProcessesGone $processes 20
                $ended = $gone.Left.Count -eq 0
                $script:stepProject = ""
                $script:openProject = ""
            }
        }
        Add-Picture "terminal-closed-anyway"
        $observed = "question with 'Close Anyway': $asked; window and ping kept after Cancel: $kept; all ended after Close Anyway: $ended"
        if (-not $asked -and $kept) {
            Set-Verdict -Status note -Observed "$observed. The window stayed, but UI Automation gave no button: read the picture for the question"
        } else {
            Set-Check ($asked -and $kept -and $ended) $observed
        }
    }

    # Also when the steps above were skipped: the other groups expect no claude,
    # no tray and none of these keys.
    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    $script:guestExtraPath = ""
    $numbers = @(Get-ClaudeProcesses | ForEach-Object { $_.Id }) -join ","
    if ($numbers) { [void](Invoke-GuestCode -Code "Stop-Process -Id $numbers -Force -ErrorAction SilentlyContinue" -InProcess) }
    $code = @'
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
[Environment]::SetEnvironmentVariable('Path', (@($path -split ';' | Where-Object { $_ -and $_ -ne '__FOLDER__' }) -join ';'), 'User')
Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force
Remove-Item '__KEYMAP__' -Force -ErrorAction SilentlyContinue
'@.Replace('__FOLDER__', $script:claudeFolder).Replace('__KEYMAP__', $keymap)
    [void](Invoke-GuestCode -Code $code -InProcess)
    Set-GuestSettings
    $log = Get-GuestText $script:claudeLog
    if ($log) { Set-Content (Join-Path $logs "claude.log") $log -NoNewline }
}

# ---------------------------------------------------------------- the groups
function Invoke-FeatureGroups {
    $ran = @(@($script:packageGroups | ForEach-Object { $_.Id }) + @("T14", "T13", "T11", "T12", "T8", "T5", "T9", "T10", "T7", "T6", "T6.4")) |
        Where-Object { Test-Selected $_ }
    if (-not $ran) { return }
    # The newest groups run first, so that a run that is cut short has them. A
    # group that shares the app of another follows it: T5 T8's, T10 T9's. The
    # tray groups close the app and come last.
    foreach ($group in $script:packageGroups) { Test-Case $group.Id $group.Title "see $($group.Id).x" $group.Body }
    Test-Case "T14" "Agents in a terminal" "see T14.x" { Invoke-TerminalAgentGroup }
    Test-Case "T13" "Closing the window while agents work" "see T13.x" { Invoke-BackgroundGroup }
    Test-Case "T11" "Databases" "see T11.x" { Invoke-DatabaseGroup }
    Test-Case "T12" "HTTP client" "see T12.x" { Invoke-HttpGroup }
    Test-Case "T8" "Tools: tool windows, run configurations, templates, scratch" "see T8.x" { Invoke-ToolsGroup }
    Test-Case "T5" "Editor colours" "see T5.x" { Invoke-EditorGroup }
    Test-Case "T9" "Git: Commit window, shelf, log, Local History" "see T9.x" { Invoke-GitGroup }
    Test-Case "T10" "Agent sessions" "see T10.1" { Invoke-SessionGroup }
    Test-Case "T7" "Backup and Sync, JetBrains import" "see T7.x" { Invoke-SyncGroup }
    Test-Case "T6" "Tray program" "see T6.x" { Invoke-TrayGroup }
    Test-Case "T6.4" "Tray program: versions and projects" "see T6.4.x" { Invoke-TrayUpdateGroup }
    # H1 closes the app and would pass without looking when none runs.
    if (Test-Selected "H1") {
        $project = "$guestHome\Documents\Feather tools"
        # The folder is T8's, which did not run when other groups were chosen.
        [void](Invoke-GuestCode -Code "New-Item -ItemType Directory -Force '$project' | Out-Null" -InProcess)
        Start-Feather $project
    }
}
