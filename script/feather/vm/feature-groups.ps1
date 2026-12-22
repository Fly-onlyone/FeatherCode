# The groups T5 to T10 of test-feather.ps1, which dot-sources this file. It only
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

function Test-Selected {
    param([string]$Id)
    (-not $Only -or $Only -contains $Id) -and -not ($Skip | Where-Object { $Id -like $_ })
}

# Before the guest starts, so that a download that fails is known at once.
function Initialize-FeatureGroups {
    param([string]$GitZip, [string]$Cache)
    if (-not (@("T8", "T5", "T9", "T10") | Where-Object { Test-Selected $_ })) { return }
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
    $code = @'
$env:Path = '__GIT__;' + $env:Path
Start-Process -FilePath '__EXE__' -ArgumentList '"__PROJECT__"'
'@.Replace('__GIT__', $script:guestGit).Replace('__EXE__', "$($app.Target)\feathercode.exe").Replace('__PROJECT__', $Project)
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

# A control of the app found by its accessible name through UI Automation, and
# clicked with the mouse. $false when the tree does not give it, so that the
# caller can fall back to the keyboard.
function Invoke-NamedControl {
    param([string]$Name, [string]$ProcessName = $app.Process, [int]$TimeoutSec = 8, [switch]$NoClick)
    $code = $script:GuestTypes + "`n" + @'
[void][VmTest.Windows]::SetProcessDPIAware()
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$everything = [System.Windows.Automation.Condition]::TrueCondition
$deadline = (Get-Date).AddSeconds(__TIMEOUT__)
$found = $false
do {
    $ids = @(Get-Process -Name '__PROCESS__' -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    foreach ($window in [System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $everything)) {
        if ($found -or $ids -notcontains $window.Current.ProcessId) { continue }
        foreach ($element in $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $everything)) {
            if ($element.Current.Name -like '__NAME__') {
                $area = $element.Current.BoundingRectangle
                if (-not $area.IsEmpty -and $area.Width -gt 0) {
                    "center=$([int]($area.X + $area.Width / 2)),$([int]($area.Y + $area.Height / 2))"
                    $found = $true
                    break
                }
            }
        }
    }
    if (-not $found) { Start-Sleep -Milliseconds 400 }
} while (-not $found -and (Get-Date) -lt $deadline)
'@.Replace('__TIMEOUT__', "$TimeoutSec").Replace('__PROCESS__', $ProcessName).Replace('__NAME__', $Name.Replace("'", "''"))
    $run = Invoke-GuestScript -TimeoutSec ($TimeoutSec + 45) -Script $code
    if ($run.Output -notmatch 'center=(\d+),(\d+)') { return $false }
    if (-not $NoClick) { Send-Click -X ([int]$Matches[1]) -Y ([int]$Matches[2]) }
    $true
}

# ---------------------------------------------------------------- steps

$script:groupEnd = [datetime]::MaxValue
$script:stepEnd = [datetime]::MaxValue

function Start-GroupClock {
    param([double]$Minutes)
    $script:groupEnd = (Get-Date).AddMinutes($Minutes * $Pace)
    $script:stepProject = ""
}

# One step of a group, with its own result and time limit. A step that fails
# does not stop the next one.
function Invoke-Step {
    param([string]$Id, [string]$Title, [string]$Expect, [int]$LimitSec, [scriptblock]$Body, [switch]$Setup)
    if ((Get-Date) -ge $script:groupEnd) {
        Add-Result -Id $Id -Title $Title -Expect $Expect -Status inconclusive -Observed "not run: the group's time was used up, or its setup failed"
        return
    }
    $script:stepEnd = (Get-Date).AddSeconds($LimitSec * $Pace)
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
        if ($Setup) { $script:groupEnd = Get-Date }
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
    $remaining = ($script:stepEnd - (Get-Date)).TotalSeconds / $Pace
    if ($remaining -le 0) { throw "the step ran out of time before: $What" }
    [bool](Wait-Until -What $What -TimeoutSec ([math]::Min($Seconds, $remaining)) -IntervalMs 700 $Until)
}

# ---------------------------------------------------------------- T8 and T5
function Start-SampleProject {
    param([string]$Project)
    Install-IfMissing
    if (-not $script:gitProblem) { Install-GuestGit }
    Stop-App
    $script:openProject = ""
    $made = Invoke-GuestCode -Code (Get-ProjectFixture -Project $Project -GitFolder $script:guestGit) -TimeoutSec 120
    Set-GuestSettings
    [void](Invoke-GuestCode -Code "Remove-Item `"`$env:APPDATA\FeatherCode\keymap.json`", `"`$env:LOCALAPPDATA\FeatherCode\scratches\*`" -Force -ErrorAction SilentlyContinue" -InProcess)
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
        $made = Start-SampleProject $project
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
        Wait-ScreenSettled -TimeoutSec 3 -What "the label is asked for"
        Send-Text "VMMARK"
        Send-Keys "enter"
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
        Set-Check ($at -eq 4) "the marker typed after Enter in the tool window is on line $at; read the picture for the label VMMARK"
    }

    Invoke-Step -Id "T8.4" -Title "Run configurations dialog" -Expect "it shows the configurations of .idea\runConfigurations" -LimitSec 40 {
        Open-InApp $main
        Invoke-Palette "feather run: edit configurations"
        Wait-ScreenSettled -TimeoutSec 4 -What "the dialog is drawn"
        Add-Picture "run-configurations-dialog"
        Send-Keys "esc"
        Set-Verdict -Status note -Observed "read the picture: 'Write marker' and 'Show versions', and the fields of a Shell Script configuration"
    }

    Invoke-Step -Id "T8.5" -Title "Run a shell script configuration" -Expect "the script runs in a terminal and writes run-output.txt" -LimitSec 70 {
        $output = "$project\run-output.txt"
        Open-InApp $main
        Send-Keys "alt+shift+f10"
        Wait-ScreenSettled -TimeoutSec 4 -What "the list of run configurations"
        Add-Picture "run-list"
        Send-Text "Write marker"
        Wait-ScreenSettled -TimeoutSec 3 -MinSec 0.7 -What "the configuration is listed"
        Send-Keys "enter"
        $ran = Wait-Step "the script's file is written" 40 { (Get-GuestText $output) -match 'feather-run-42' }
        Wait-ScreenSettled -TimeoutSec 4 -What "the terminal shows the output"
        Add-Picture "run-terminal"
        Set-Check $ran "run-output.txt: '$((Get-GuestText $output).Trim())'; read the second picture for 'feather-run-shown-42' in the terminal and the name on the run widget"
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

    Invoke-Step -Id "T9.4" -Title "Unshelve" -Expect "beta.txt has its change again" -LimitSec 40 {
        Send-Keys "alt+0"
        Send-Keys "ctrl+2"
        Send-Keys "home"
        Invoke-Palette "feather vcs: unshelve"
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
        Invoke-Palette "feather sessions: new session"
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

# ---------------------------------------------------------------- T6, the tray
function Get-TrayProcesses {
    $code = @'
Get-CimInstance Win32_Process -Filter "Name='feathercode-tray.exe'" | ForEach-Object {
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

function Invoke-TrayGroup {
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    Start-GroupClock 2.5

    Invoke-Step -Id "T6.0" -Title "A project has been opened" -Expect "the IDE's database holds one; then the IDE is closed" -LimitSec 90 -Setup {
        Install-IfMissing
        if (-not $script:openedProjects.Count) {
            $project = "$guestHome\Documents\Feather tray"
            [void](Invoke-GuestCode -Code "New-Item -ItemType Directory -Force '$project' | Out-Null; [IO.File]::WriteAllText('$project\readme.txt', 'tray')")
            Set-GuestSettings
            $script:openProject = ""
            Start-Feather $project
            Hold-For 3 -Reason "T6.0: the opened project reaches the database"
        }
        $script:stepProject = ""
        if (@(Get-AppWindows).Count) { Close-AllWindows }
        Stop-App
        $script:openProject = ""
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

    Invoke-Step -Id "T6.2" -Title "The popup opens and lists the project" -Expect "a second start opens the popup; its Projects page names the project; Escape closes it" -LimitSec 75 {
        $name = Split-Path -Leaf $(if ($script:openedProjects.Count) { $script:openedProjects[$script:openedProjects.Count - 1] } else { "Feather tray" })
        Start-GuestExe -Exe $tray
        $opened = Wait-Step "the popup's process" 10 { @(Get-TrayProcesses | Where-Object { $_.Popup }).Count }
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the popup is drawn"
        Add-Picture "tray-popup"
        $route = "UI Automation"
        if (-not (Invoke-NamedControl "Projects" -ProcessName "feathercode-tray")) {
            $route = "Tab, Tab, Enter"
            Send-Keys "tab", "tab", "enter"
        }
        Wait-ScreenSettled -TimeoutSec 4 -What "the Projects page"
        Add-Picture "tray-projects"
        $listed = Invoke-NamedControl "Open $name" -ProcessName "feathercode-tray" -TimeoutSec 5 -NoClick
        # Escape goes back to the first page, a second one closes.
        Send-Keys "esc", "esc"
        $closed = Wait-Step "the popup closes" 6 { -not @(Get-TrayProcesses | Where-Object { $_.Popup }).Count }
        Add-Picture "tray-popup-closed"
        # Without the accessibility tree only the picture can tell what is listed.
        $status = if (-not $opened -or -not $closed) { "fail" } elseif ($listed) { "pass" } elseif ($route -ne "UI Automation") { "note" } else { "fail" }
        Set-Verdict -Status $status -Observed "popup opened: $opened; Projects page through $route; 'Open $name' listed: $listed; closed by Escape: $closed"
    }

    # The tray must not stay: it runs from the folder an uninstall removes.
    Invoke-Step -Id "T6.3" -Title "The tray program quits" -Expect "--quit ends every process of it" -LimitSec 30 {
        [void](Invoke-GuestExe -Exe $tray -Arguments "--quit" -TimeoutSec 20)
        $left = @(Get-TrayProcesses).Count
        Set-Check ($left -eq 0) "processes left: $left"
    }
}

# ---------------------------------------------------------------- the groups
function Invoke-FeatureGroups {
    $ran = @("T8", "T5", "T9", "T10", "T7", "T6") | Where-Object { Test-Selected $_ }
    if (-not $ran) { return }
    Test-Case "T8" "Tools: tool windows, run configurations, templates, scratch" "see T8.x" { Invoke-ToolsGroup }
    Test-Case "T5" "Editor colours" "see T5.x" { Invoke-EditorGroup }
    Test-Case "T9" "Git: Commit window, shelf, log, Local History" "see T9.x" { Invoke-GitGroup }
    Test-Case "T10" "Agent sessions" "see T10.1" { Invoke-SessionGroup }
    Test-Case "T7" "Backup and Sync, JetBrains import" "see T7.x" { Invoke-SyncGroup }
    Test-Case "T6" "Tray program" "see T6.x" { Invoke-TrayGroup }
    # H1 closes the app and would pass without looking when none runs.
    if (Test-Selected "H1") { Start-Feather "$guestHome\Documents\Feather tools" }
}
