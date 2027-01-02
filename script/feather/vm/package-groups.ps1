# The groups T15 to T30, one for each package of the JetBrains behaviour, T31 to T35
# for the second wave of five packages, T36 to T44 for the packages after them, and
# T45 for real language servers and debuggers.
# test-feather.ps1 dot-sources this file after feature-groups.ps1, whose helpers it
# uses. Every group installs the app when it is missing, makes its own project and
# starts it, so each runs alone, as -Only T22.
#
# The functions named *Fixture only return code for Windows PowerShell, with the
# folders as parameters, so that they can be run without a guest.
#
# A step passes or fails by a file, by git, by a process or by an accessible name.
# Where only a picture can tell, the step says so and its result is "note".
# Keep this file ASCII: names with other characters are matched with "*".

# ---------------------------------------------------------------- the framework

# Code that makes a project anew. -Files are written as they are; -Script runs in the
# project afterwards and has Set-File, Invoke-Git and Set-Identity.
function Get-Fixture {
    param(
        [Parameter(Mandatory)][string]$Project,
        [System.Collections.IDictionary]$Files = @{},
        [string]$Script = "",
        [string]$GitFolder = "",
        [string[]]$Clear = @()
    )
    $writes = @(foreach ($name in $Files.Keys) {
            "Write-Data '$name' '$([Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("$($Files[$name])")))'"
        }) -join "`n"
    $old = @(@($Project) + $Clear | Where-Object { $_ } | ForEach-Object { "'$_'" }) -join ", "
    @'
$ErrorActionPreference = 'Continue'
$project = '__PROJECT__'
if ('__GIT__') { $env:Path = '__GIT__;' + $env:Path }
foreach ($old in @(__OLD__)) { if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Recurse -Force } }
New-Item -ItemType Directory -Force $project | Out-Null
Set-Location -LiteralPath $project
function Get-ProjectPath([string]$Name) {
    $path = Join-Path (Get-Location).ProviderPath $Name
    New-Item -ItemType Directory -Force (Split-Path -Parent $path) | Out-Null
    $path
}
function Write-Data([string]$Name, [string]$Data) { [IO.File]::WriteAllBytes((Get-ProjectPath $Name), [Convert]::FromBase64String($Data)) }
function Set-File([string]$Name, [string]$Text) { [IO.File]::WriteAllText((Get-ProjectPath $Name), $Text) }
function Invoke-Git {
    $said = & git @args 2>&1
    if ($LASTEXITCODE) { throw "git $args failed: $said" }
}
function Set-Identity {
    Invoke-Git config user.name 'Vm Tester'
    Invoke-Git config user.email 'vm@example.invalid'
    Invoke-Git config core.autocrlf false
    Invoke-Git config commit.gpgsign false
}
__WRITES__
__SCRIPT__
$global:LASTEXITCODE = 0
'fixture=ready'
'@.Replace('__PROJECT__', $Project).Replace('__GIT__', $GitFolder).Replace('__OLD__', $old).Replace('__WRITES__', $writes).Replace('__SCRIPT__', $Script)
}

# A shell run configuration of .idea\runConfigurations.
function Get-ShellConfiguration {
    param([string]$Name, [string]$Text)
    @"
<component name="ProjectRunConfigurationManager">
  <configuration default="false" name="$Name" type="ShConfigurationType">
    <option name="SCRIPT_TEXT" value="$Text" />
    <option name="SCRIPT_WORKING_DIRECTORY" value="`$PROJECT_DIR`$" />
    <option name="EXECUTE_SCRIPT_FILE" value="false" />
    <envs />
    <method v="2" />
  </configuration>
</component>
"@
}

# The install and the guest's git come before the group's clock.
function Start-PackageGroup {
    param([double]$Minutes = 8)
    Install-IfMissing
    if (-not $script:gitProblem) { Install-GuestGit }
    Start-GroupClock $Minutes
}

function Start-PackageProject {
    param([string]$Project, [string]$Fixture, [hashtable]$Settings = @{}, [string]$Keymap = "")
    Stop-App
    $script:openProject = ""
    $made = Invoke-GuestCode -Code $Fixture -TimeoutSec 150
    if ($made -notmatch 'fixture=ready') { throw "the project was not made: $made" }
    Set-GuestSettings $Settings
    $file = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    if ($Keymap) { Set-GuestFile $file $Keymap }
    else { [void](Invoke-GuestCode -Code "Remove-Item '$file' -Force -ErrorAction SilentlyContinue" -InProcess) }
    Start-Feather $Project
    $script:stepProject = $Project
}

# What one thing was expected to be and what was seen.
function New-Check {
    param([string]$Expected, [bool]$Ok, [string]$Saw)
    $short = "$Saw" -replace '\r?\n', ' | '
    if ($short.Length -gt 300) { $short = $short.Substring(0, 300) + "..." }
    [pscustomobject]@{ Expected = $Expected; Ok = $Ok; Saw = $short }
}

# The verdict of a step from its checks. -Look says what only the pictures can tell.
function Set-Checks {
    param([object[]]$Checks, [string]$Look = "", [string]$Output = "")
    $failed = @($Checks | Where-Object { -not $_.Ok })
    $text = if ($failed) { @($failed | ForEach-Object { "expected $($_.Expected); saw: $($_.Saw)" }) -join " || " }
    else { "seen as expected: $(@($Checks | ForEach-Object { $_.Expected }) -join '; ')" }
    if ($Look) { $text += ". Read the pictures: $Look" }
    Set-Verdict -Status $(if ($failed) { "fail" } else { "pass" }) -Observed $text -Output $Output
}

# Real key presses. Send-Text hands the guest characters that come with no key: they
# reach a text field, and not a tree that searches as one types.
function Send-Typing {
    param([Parameter(Mandatory)][string]$Text)
    $names = @{ " " = "space"; "." = "period"; "-" = "minus" }
    Send-Keys @($Text.ToCharArray() | ForEach-Object { if ($names.ContainsKey("$_")) { $names["$_"] } else { "$_" } })
}

# A tool window, open and with the focus, whatever it was before: its key focuses it,
# and closes it when it has the focus already. The app gives UI Automation the controls
# of a tool window only in a frame that drew the window again, which a change of the
# focus is; -Marker is a control that only the open window has.
function Show-ToolWindow {
    param([Parameter(Mandatory)][string]$Key, [Parameter(Mandatory)][string]$Marker)
    foreach ($attempt in 1..3) {
        Send-Keys $Key
        Wait-ScreenSettled -TimeoutSec 4 -MinSec 1 -What "the tool window of $Key"
        if (Invoke-NamedControl $Marker -NoClick -TimeoutSec 2) { return }
    }
    throw "the key $Key opened no window with '$Marker'; saw: $(@($script:seenNames | Select-Object -Unique) -join ', ')"
}

# The list of agent sessions, with its rows.
function Show-SessionList {
    Show-ToolWindow -Key "ctrl+alt+shift+j" -Marker "Add Folder"
}

# Whether no row of the list is like this. The list and its rows are read from one
# frame, so that a list that is not given does not read as a row that is gone.
function Test-SessionGone {
    param([Parameter(Mandatory)][string]$Row)
    foreach ($attempt in 1..3) {
        Send-Keys "ctrl+alt+shift+j"
        Wait-ScreenSettled -TimeoutSec 4 -MinSec 1 -What "the list of sessions"
        $names = @(Get-AppElements -Until "Add Folder" -TimeoutSec 2 | ForEach-Object { $_.Name })
        if ($names -contains "Add Folder") { return -not ($names | Where-Object { $_ -like $Row }) }
    }
    throw "the list of sessions was not given"
}

# A check that the app's controls include these names.
function New-NameCheck {
    param([string[]]$Names, [string]$Where = "the app's controls", [switch]$Dialog)
    $seen = @(Get-AppElements -Until $Names[-1] -Dialog:$Dialog | ForEach-Object { $_.Name })
    $missing = @($Names | Where-Object { $name = $_; -not ($seen | Where-Object { $_ -like $name }) })
    New-Check "$Where with $($Names -join ', ')" (-not $missing) "missing $($missing -join ', '); seen: $(@($seen | Select-Object -Unique) -join ', ')"
}

# The text of a question or file window of Windows, once it matches -Pattern.
function Wait-Question {
    param([string]$Pattern = ".", [int]$TimeoutSec = 8)
    $deadline = (Get-Date).AddSeconds($TimeoutSec * $Pace)
    do {
        $text = @(Get-AppElements -Dialog -TimeoutSec 1 | ForEach-Object { $_.Name }) -join " / "
    } while ($text -notmatch $Pattern -and (Get-Date) -lt $deadline)
    [pscustomobject]@{ Asked = $text -match $Pattern; Text = $(if ($text) { $text } else { "no question window" }) }
}

function Send-Answer {
    param([string]$Button)
    if (-not (Invoke-NamedControl $Button -Dialog -TimeoutSec 5)) {
        throw "the question has no button '$Button': $($script:seenNames -join ', ')"
    }
    Wait-ScreenSettled -TimeoutSec 3 -What "the question is answered with $Button"
}

# The button of a file window of Windows.
function Select-DialogButton {
    param([string]$Name)
    if (-not (Invoke-NamedControl $Name -Dialog -TimeoutSec 8)) {
        throw "the window has no button '$Name': $(@($script:seenNames | Select-Object -Unique) -join ', ')"
    }
    Wait-ScreenSettled -TimeoutSec 3 -What "'$Name' was clicked"
}

# Click a control, or say which were there instead.
function Select-Named {
    param([string]$Name, [ValidateSet("left", "right")][string]$Button = "left", [int]$TimeoutSec = 8)
    if (-not (Invoke-NamedControl $Name -Button $Button -TimeoutSec $TimeoutSec)) {
        throw "expected a control '$Name'; saw: $(@($script:seenNames | Select-Object -Unique) -join ', ')"
    }
    Wait-ScreenSettled -TimeoutSec 3 -What "'$Name' was clicked"
}

# A control by its name, or at this place when the app gives it no name.
function Select-NamedOrAt {
    param([string]$Name, [int]$X, [int]$Y)
    if (Get-ControlPoint $Name 3) { Select-Named $Name; return }
    Send-Click -X $X -Y $Y
    Wait-ScreenSettled -TimeoutSec 3 -What "'$Name' was clicked by its place"
}

# Wait until the script block gives $true, and give the last value of -Value either way.
function Wait-Value {
    param([string]$Awaited, [scriptblock]$Probe, [scriptblock]$Good, [double]$Within = 12)
    $script:lastValue = $null
    $met = Wait-Step $Awaited $Within { $script:lastValue = & $Probe; [bool](& $Good $script:lastValue) }
    [pscustomobject]@{ Ok = $met; Value = $script:lastValue }
}

# Wait until a file of the guest matches.
function Wait-GuestFile {
    param([string]$Path, [string]$Pattern, [double]$Within = 10)
    Wait-Value "$(Split-Path -Leaf $Path) matches $Pattern" { Get-GuestText $Path } { param($text) $text -cmatch $Pattern } $Within
}

function Remove-GuestFile {
    param([string]$Path)
    [void](Invoke-GuestCode -Code "Remove-Item -LiteralPath '$Path' -Force -ErrorAction SilentlyContinue" -InProcess)
}

function Test-GuestPath {
    param([string]$Path)
    (Invoke-GuestCode -Code "`"there=`$(Test-Path -LiteralPath '$Path')`"" -InProcess) -match 'there=True'
}

# The processes whose command line matches.
function Get-CommandCount {
    param([string]$Pattern)
    $code = "`"count=`$(@(Get-CimInstance Win32_Process | Where-Object { `"`$(`$_.CommandLine)`" -match '$Pattern' }).Count)`""
    $output = Invoke-GuestCode -Code $code -InProcess
    if ($output -notmatch 'count=(\d+)') { throw "the guest did not count the processes: $output" }
    [int]$Matches[1]
}

function Set-GuestClipboard {
    param([string]$Text)
    $data = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($Text))
    [void](Invoke-GuestCode -Code "Set-Clipboard -Value ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('$data')))")
}

function Get-GuestClipboard {
    "$(Invoke-GuestCode -Code 'Get-Clipboard -Raw')".Trim()
}

# The window titles of the app: "<project> - <file>".
function Wait-Title {
    param([string]$Pattern, [double]$Within = 10)
    Wait-Value "a window title like $Pattern" { @(Get-AppWindows) -join " / " } { param($titles) $titles -match $Pattern } $Within
}

# The list of run configurations, filtered to one and started.
function Start-Configuration {
    param([string]$Name)
    Send-Keys "alt+shift+f10"
    Wait-ScreenSettled -TimeoutSec 4 -What "the list of run configurations"
    Send-Text $Name
    Wait-ScreenSettled -TimeoutSec 3 -MinSec 0.7 -What "'$Name' is listed"
    Send-Keys "enter"
}

# ---------------------------------------------------------------- T15, everyday behaviour

function Get-QuickFixture {
    param([string]$Project, [string]$GitFolder = "")
    $files = [ordered]@{
        "input.txt"                                  = "input`n"
        "dirty.txt"                                  = "dirty`n"
        "crlf.txt"                                   = "first`r`nsecond`r`n"
        ".gitignore"                                 = ".idea/workspace.xml`nrun-saw.txt`n"
        ".idea\runConfigurations\Copy_input.xml"     = Get-ShellConfiguration "Copy input" "Copy-Item input.txt run-saw.txt"
        ".idea\runConfigurations\Wait_one.xml"       = Get-ShellConfiguration "Wait one" "Start-Sleep -Seconds 601"
        ".idea\runConfigurations\Wait_two.xml"       = Get-ShellConfiguration "Wait two" "Start-Sleep -Seconds 602"
    }
    foreach ($number in 1..14) { $files["many\a_rather_long_file_name_$number.txt"] = "$number`n" }
    Get-Fixture -Project $Project -Files $files -GitFolder $GitFolder -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm base'
'@
}

function Invoke-QuickGroup {
    $project = "$guestHome\Documents\Feather quick"
    $input1 = "$project\input.txt"
    Start-PackageGroup

    Invoke-Step -Id "T15.0" -Title "A project with three run configurations" -Expect "the app opens it" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-QuickFixture $project $script:guestGit)
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T15.1" -Title "Switching to another program saves" -Expect "the typed text is on disk without Ctrl+S" -LimitSec 40 {
        Open-InApp $input1
        Send-Keys "ctrl+home"
        Send-Text "VMAUTO "
        # The Start menu takes the focus away from the app.
        Send-Keys "win"
        $saved = Wait-GuestFile $input1 'VMAUTO' 8
        Send-Keys "esc"
        Add-Picture "autosave-editor"
        Set-Checks @(New-Check "input.txt with VMAUTO after the app lost the focus" $saved.Ok $saved.Value)
    }

    Invoke-Step -Id "T15.2" -Title "Closing a tab saves without a question" -Expect "no question; the text is on disk" -LimitSec 30 {
        Open-InApp $input1
        Send-Keys "ctrl+home"
        Send-Text "VMCLOSE "
        Send-Keys "ctrl+f4"
        $saved = Wait-GuestFile $input1 'VMCLOSE' 8
        $windows = @(Get-AppWindows)
        Set-Checks @(
            (New-Check "input.txt with VMCLOSE" $saved.Ok $saved.Value),
            (New-Check "one window and no question" ($windows.Count -eq 1) ($windows -join ' / ')))
    }

    Invoke-Step -Id "T15.3" -Title "A file changed on disk is not overwritten" -Expect "Ctrl+S asks; Cancel keeps the file of the disk" -LimitSec 45 {
        $file = "$project\dirty.txt"
        Open-InApp $file
        Send-Keys "ctrl+home"
        Send-Text "VMMINE "
        Set-GuestFile $file "VMTHEIRS`n"
        Hold-For 3 -Reason "T15.3: the app sees the change of the file"
        Send-Keys "ctrl+s"
        $question = Wait-Question "Overwrite"
        Add-Picture "file-changed-on-disk"
        if ($question.Asked) { Send-Answer "Cancel" }
        $text = Get-GuestText $file
        Set-Checks @(
            (New-Check "a question with Overwrite" $question.Asked $question.Text),
            (New-Check "dirty.txt as the other program wrote it" ($text -cmatch 'VMTHEIRS' -and $text -cnotmatch 'VMMINE') $text))
        Invoke-Palette "editor: reload file"
    }

    Invoke-Step -Id "T15.4" -Title "A run saves first" -Expect "Shift+F10 copies the text that was just typed" -LimitSec 60 {
        $copy = "$project\run-saw.txt"
        Open-InApp $input1
        Start-Configuration "Copy input"
        [void](Wait-GuestFile $copy 'input' 20)
        Open-InApp $input1
        Send-Keys "ctrl+home"
        Send-Text "VMRUN "
        Send-Keys "shift+f10"
        $seen = Wait-GuestFile $copy 'VMRUN' 20
        Add-Picture "run-saves-first"
        Set-Checks @(New-Check "run-saw.txt with VMRUN" $seen.Ok $seen.Value)
    }

    Invoke-Step -Id "T15.5" -Title "Ctrl+F2 stops, and asks which of two runs" -Expect "Cancel stops nothing, Stop All ends both" -LimitSec 75 {
        Start-Configuration "Wait one"
        Start-Configuration "Wait two"
        $both = Wait-Value "both runs" { Get-CommandCount 'Start-Sleep -Seconds 60[12]' } { param($count) $count -ge 2 } 20
        Open-InApp $input1
        Send-Keys "ctrl+f2"
        $question = Wait-Question "Stop All"
        Add-Picture "stop-which-run"
        if ($question.Asked) { Send-Answer "Cancel" }
        $kept = Get-CommandCount 'Start-Sleep -Seconds 60[12]'
        Send-Keys "ctrl+f2"
        if ((Wait-Question "Stop All").Asked) { Send-Answer "Stop All" }
        $none = Wait-Value "no run is left" { Get-CommandCount 'Start-Sleep -Seconds 60[12]' } { param($count) $count -eq 0 } 15
        Set-Checks @(
            (New-Check "two runs" $both.Ok "$($both.Value) processes"),
            (New-Check "a question with 'Stop All'" $question.Asked $question.Text),
            (New-Check "both still running after Cancel" ($kept -eq $both.Value) "$kept processes"),
            (New-Check "no run after Stop All" $none.Ok "$($none.Value) processes"))
    }

    Invoke-Step -Id "T15.6" -Title "Status bar, tabs that do not fit, the window below" -Expect "CRLF and UTF-8 are named; many tabs scroll; the terminal spans the width" -LimitSec 70 {
        Open-InApp "$project\crlf.txt"
        $names = New-NameCheck @("CRLF", "UTF-8") "the status bar"
        Add-Picture "status-bar"
        Open-InApp @(1..14 | ForEach-Object { "$project\many\a_rather_long_file_name_$_.txt" })
        Add-Picture "tabs-that-do-not-fit"
        Send-Keys "alt+1"
        Send-Keys "alt+f12"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1500 -What "the terminal"
        Add-Picture "project-and-terminal-windows"
        Set-Checks @($names) -Look "no arrows or '+' in the tab bar and a chevron at its right end; the terminal spans the whole width and the Project window ends above it"
        Send-Keys "alt+f12"
    }
}

# ---------------------------------------------------------------- T16, the Commit window

function Get-CommitFixture {
    param([string]$Project, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Script @'
Invoke-Git init -q -b main
Set-Identity
$lines = 1..20 | ForEach-Object { "line $_" }
Set-File 'src\a.txt' (($lines -join "`n") + "`n")
Set-File 'src\b.txt' "bee`n"
Set-File 'root.txt' "root`n"
Invoke-Git add -A
Invoke-Git commit -q -m 'vm base'
Set-File 'src\b.txt' "bee`nsecond`n"
Invoke-Git add -A
Invoke-Git commit -q -m 'vm second'
$lines[1] = 'changed 2'; $lines[2] = 'changed 3'; $lines[11] = 'changed 12'
Set-File 'src\a.txt' (($lines -join "`n") + "`n")
Set-File 'src\b.txt' "bee`nsecond`nthird`n"
Set-File 'root.txt' "root`nmore`n"
Set-File 'staged.txt' "staged`n"
Invoke-Git add staged.txt
Set-File 'new.txt' "new`n"
Set-File 'junk.txt' "junk`n"
'@
}

# The Commit window from the editor, with its first row selected. The rows are then
# Changes, src, a.txt, b.txt, root.txt, staged.txt, Unversioned Files and its files.
# -File is opened first: from the editor alt+0 opens the window or focuses it, and a
# difference left in the centre keeps the window's controls from UI Automation.
function Show-CommitWindow {
    param([string]$File)
    Send-Keys "esc", "esc"
    if ($File) { Open-InApp $File }
    # Also "Unshelve Silently", of the Shelf tab.
    Show-ToolWindow -Key "alt+0" -Marker "*Shelve Silently"
    Send-Keys "home"
}

function Invoke-CommitGroup {
    $project = "$guestHome\Documents\Feather commit"
    $editor = "$project\root.txt"
    Start-PackageGroup

    Invoke-Step -Id "T16.0" -Title "A repository with changes of several kinds" -Expect "the app opens it" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-CommitFixture $project $script:guestGit)
        Open-InApp "$project\root.txt"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T16.1" -Title "The Commit window, its tree and its toolbar" -Expect "the toolbar's buttons have their names" -LimitSec 30 {
        Show-CommitWindow -File $editor
        $names = New-NameCheck @("Refresh", "Rollback*", "Show Diff", "Changelists", "Shelve Silently", "Patches", "View Options", "Expand All", "Collapse All") "the toolbar"
        Add-Picture "commit-window-tree"
        Set-Checks @($names) -Look "src with both files, root.txt without a folder, new.txt and junk.txt under Unversioned Files"
    }

    Invoke-Step -Id "T16.2" -Title "Commit a part of a file from its difference" -Expect "the commit holds one of the two chunks of a.txt; staged.txt stays staged" -LimitSec 60 {
        Show-CommitWindow -File $editor
        Send-Keys "down", "down", "space"
        Send-Keys "ctrl+d"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the difference of a.txt"
        # The caret is in the first chunk, which this takes out of the commit.
        Send-Keys "alt+shift+i"
        Add-Picture "commit-difference-with-checkboxes"
        Send-Keys "alt+0"
        Send-Keys "tab"
        Send-Text "vm part of a file"
        Send-Keys "ctrl+enter"
        $done = Wait-Value "the commit" { Get-GuestGit $project "log -1 --format=%s" } { param($subject) $subject -eq "vm part of a file" } 15
        $head = Get-GuestGit $project "show HEAD:src/a.txt"
        $staged = Get-GuestGit $project "diff --cached --name-only"
        $first = $head -match 'changed 2\b'
        $second = $head -match 'changed 12'
        Set-Checks @(
            (New-Check "the commit 'vm part of a file'" $done.Ok $done.Value),
            (New-Check "exactly one of the two chunks in HEAD" ($first -ne $second) "first chunk: $first, second chunk: $second"),
            (New-Check "staged.txt still staged" ($staged -eq "staged.txt") $staged))
    }

    Invoke-Step -Id "T16.3" -Title "Add to .gitignore and delete from the tree" -Expect "both ask; Cancel changes nothing; the deleted file is in the recycle bin" -LimitSec 110 {
        $ignore = "$project\.gitignore"
        $asked = @()
        foreach ($answer in "Cancel", "Add") {
            Show-CommitWindow -File $editor
            Send-Keys "end"
            Send-Keys "menu"
            Wait-ScreenSettled -TimeoutSec 4 -What "the menu of new.txt"
            if ($answer -eq "Cancel") { Add-Picture "commit-file-menu" }
            Select-Named "Git Ignore"
            Select-Named "Add to .gitignore*"
            $question = Wait-Question "gitignore"
            $asked += $question
            if ($question.Asked) { Send-Answer $answer }
            if ($answer -eq "Cancel") { $afterCancel = Test-GuestPath $ignore }
        }
        $ignored = Wait-GuestFile $ignore 'new\.txt' 8
        Show-CommitWindow -File $editor
        Send-Keys "end"
        Send-Keys "delete"
        $delete = Wait-Question "junk\.txt"
        if ($delete.Asked) { Send-Answer "Delete" }
        $gone = Wait-Value "junk.txt is gone" { Test-GuestPath "$project\junk.txt" } { param($there) -not $there } 8
        $bin = Invoke-GuestCode -Code "(New-Object -ComObject Shell.Application).NameSpace(10).Items() | ForEach-Object { 'bin=' + `$_.Name }; 'done'"
        Set-Checks @(
            (New-Check "a question before .gitignore is written" $asked[0].Asked $asked[0].Text),
            (New-Check "no .gitignore after Cancel" (-not $afterCancel) "the file is there: $afterCancel"),
            (New-Check ".gitignore with new.txt after Add" $ignored.Ok $ignored.Value),
            (New-Check "a question that names junk.txt" $delete.Asked $delete.Text),
            (New-Check "junk.txt gone from the project" $gone.Ok "there: $($gone.Value)"),
            (New-Check "junk in the recycle bin" ($bin -match 'bin=junk') $bin))
    }

    Invoke-Step -Id "T16.4" -Title "Amend an older commit" -Expect "root.txt goes into 'vm base'; the number of commits stays" -LimitSec 75 {
        $count = Get-GuestGit $project "rev-list --count HEAD"
        Show-CommitWindow -File $editor
        Send-Keys "down", "down", "down", "down", "space"
        Send-Keys "alt+m"
        Wait-ScreenSettled -TimeoutSec 4 -What "amend is on"
        Select-Named "last commit"
        Add-Picture "commit-amend-choice"
        Select-Named "vm base"
        Send-Keys "ctrl+enter"
        $done = Wait-Value "root.txt is clean" { Get-GuestGit $project "status --porcelain root.txt" } { param($status) -not $status } 25
        $after = Get-GuestGit $project "rev-list --count HEAD"
        $holder = Get-GuestGit $project "log -1 --format=%s -S more -- root.txt"
        Set-Checks @(
            (New-Check "root.txt committed" $done.Ok $done.Value),
            (New-Check "$count commits" ($after -eq $count) "$after commits"),
            (New-Check "the line of root.txt in 'vm base'" ($holder -eq "vm base") $holder))
    }

    Invoke-Step -Id "T16.5" -Title "Check TODO holds the commit back" -Expect "'Commit Anyway' is offered and nothing is committed until it is pressed" -LimitSec 75 {
        Set-GuestFile "$project\root.txt" "root`nmore`nTODO: vm`n"
        Hold-For 2 -Reason "T16.5: the Commit window sees the change"
        $head = Get-GuestGit $project "rev-parse HEAD"
        Show-CommitWindow -File $editor
        Send-Keys "down", "down", "down", "down"
        Send-Keys "alt+shift+o"
        Wait-ScreenSettled -TimeoutSec 4 -What "the commit options"
        Add-Picture "commit-options"
        Select-Named "Check TODO"
        Send-Keys "space"
        Send-Keys "tab"
        Send-Keys "ctrl+a"
        Send-Text "vm with a todo"
        Send-Keys "ctrl+enter"
        $offered = Invoke-NamedControl "Commit Anyway" -NoClick -TimeoutSec 10
        $seen = $script:seenNames -join ', '
        $held = (Get-GuestGit $project "rev-parse HEAD") -eq $head
        Add-Picture "commit-todo-found"
        if ($offered) { Select-Named "Commit Anyway" }
        $done = Wait-Value "the commit" { Get-GuestGit $project "log -1 --format=%s" } { param($subject) $subject -eq "vm with a todo" } 15
        Set-Checks @(
            (New-Check "the button 'Commit Anyway'" $offered $seen),
            (New-Check "HEAD unchanged while it asks" $held "HEAD moved: $(-not $held)"),
            (New-Check "the commit after 'Commit Anyway'" $done.Ok $done.Value))
    }

    Invoke-Step -Id "T16.6" -Title "Shelve, then Unshelve with its dialog" -Expect "Unshelve asks for the changelist, and Enter brings the change back" -LimitSec 75 {
        Show-CommitWindow -File $editor
        Send-Keys "down", "down", "down", "space"
        Send-Keys "ctrl+shift+h"
        $shelved = Wait-Value "b.txt is clean" { Get-GuestGit $project "status --porcelain src/b.txt" } { param($status) -not $status } 15
        Send-Keys "ctrl+2"
        Send-Keys "home"
        Add-Picture "shelf-tab"
        Send-Keys "ctrl+shift+u"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Unshelve dialog"
        Add-Picture "unshelve-dialog"
        $held = (Get-GuestGit $project "status --porcelain src/b.txt") -eq ""
        Send-Keys "enter"
        $back = Wait-GuestFile "$project\src\b.txt" 'third' 15
        Send-Keys "ctrl+1"
        Set-Checks @(
            (New-Check "b.txt clean after Shelve Silently" $shelved.Ok $shelved.Value),
            (New-Check "nothing unshelved while the dialog is open" $held "b.txt was back already"),
            (New-Check "b.txt changed again after Enter" $back.Ok $back.Value)) -Look "the dialog of Unshelve with the changelists"
    }
}

# ---------------------------------------------------------------- T17, Find and Problems

function Get-FindFixture {
    param([string]$Project, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Files ([ordered]@{
            "a.rs"     = "// needle`nfn needle() {}`nconst S: &str = `"needle`";`n"
            "src\b.rs" = "needle`n"
        }) -Script "Invoke-Git init -q -b main"
}

function Invoke-FindGroup {
    $project = "$guestHome\Documents\Feather find"
    $source1 = "$project\a.rs"
    $source2 = "$project\src\b.rs"
    Start-PackageGroup

    Invoke-Step -Id "T17.0" -Title "A project with four matches in two files" -Expect "the app opens it" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-FindFixture $project $script:guestGit)
        Open-InApp $source2
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T17.1" -Title "Find in Files" -Expect "the scope buttons, the filter and 'Open in Find Window'" -LimitSec 40 {
        Send-Keys "ctrl+shift+f"
        Wait-ScreenSettled -TimeoutSec 5 -What "Find in Files"
        Send-Keys "ctrl+a"
        Send-Text "needle"
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "the matches"
        $names = New-NameCheck @("In Project", "Directory", "Open Files", "Changed Files", "Anywhere", "Open in Find Window") "Find in Files"
        Add-Picture "find-in-files"
        Set-Checks @($names) -Look "4 matches"
    }

    Invoke-Step -Id "T17.2" -Title "Only in comments, then the Find window" -Expect "Enter on the one result goes to line 1 of a.rs" -LimitSec 60 {
        Send-Keys "ctrl+shift+f"
        Wait-ScreenSettled -TimeoutSec 5 -What "Find in Files"
        Send-Keys "ctrl+a"
        Send-Text "needle"
        Send-Keys "alt+f"
        Select-Named "In Comments"
        Add-Picture "find-in-comments"
        Send-Keys "ctrl+enter"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the Find window"
        Add-Picture "find-window"
        Send-Keys "end", "enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the result opens"
        Send-Keys "end"
        Send-Text " VMFIND"
        Send-Keys "ctrl+s"
        $marked = Wait-GuestFile $source1 'VMFIND' 8
        $line = @($marked.Value -split "`r?`n")[0]
        Set-Checks @(New-Check "VMFIND on the comment in line 1 of a.rs" ($line -cmatch '// needle VMFIND') $marked.Value) -Look "the tab 'Occurrences of needle' with a preview"
    }

    Invoke-Step -Id "T17.3" -Title "Replace in Files asks, and leaves out what was excluded" -Expect "Cancel changes nothing; Replace changes three of the four matches" -LimitSec 75 {
        Send-Keys "ctrl+shift+r"
        Wait-ScreenSettled -TimeoutSec 5 -What "Replace in Files"
        # The filter of the last step stays.
        Send-Keys "alt+f"
        Select-Named "Anywhere"
        Send-Keys "ctrl+a"
        Send-Text "needle"
        Send-Keys "tab"
        Send-Keys "ctrl+a"
        Send-Text "thread"
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "the matches"
        Add-Picture "replace-in-files"
        Select-Named "Open in Find Window"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the Find window"
        Send-Keys "end", "delete"
        Add-Picture "find-window-excluded"
        $read = { "$(Get-GuestText $source1)`n$(Get-GuestText $source2)" }
        $before = & $read
        Send-Keys "alt+d"
        $question = Wait-Question "Replace 3 occurrences"
        if ($question.Asked) { Send-Answer "Cancel" }
        $cancelled = & $read
        Send-Keys "alt+d"
        if ((Wait-Question "Replace 3 occurrences").Asked) { Send-Answer "Replace" }
        $done = Wait-Value "three replacements on disk" { & $read } { param($text) [regex]::Matches($text, 'thread').Count -eq 3 } 12
        $left = [regex]::Matches($done.Value, 'needle').Count
        Set-Checks @(
            (New-Check "the question 'Replace 3 occurrences'" $question.Asked $question.Text),
            (New-Check "both files unchanged after Cancel" ($cancelled -ceq $before) $cancelled),
            (New-Check "three 'thread' and one 'needle' left" ($done.Ok -and $left -eq 1) $done.Value)) -Look "the excluded result is struck through"
    }

    Invoke-Step -Id "T17.4" -Title "History, and the Problems window" -Expect "Alt+Down lists earlier searches; Alt+6 opens Problems" -LimitSec 45 {
        Send-Keys "ctrl+shift+f"
        Wait-ScreenSettled -TimeoutSec 5 -What "Find in Files"
        Send-Keys "alt+down"
        Wait-ScreenSettled -TimeoutSec 4 -What "the earlier searches"
        Add-Picture "find-history"
        Send-Keys "esc", "esc"
        Send-Keys "alt+6"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Problems window"
        Add-Picture "problems-window"
        Set-Verdict -Status note -Observed "read the pictures: the list of earlier searches with 'needle', and the Problems window. Usages, hierarchies and errors need a language server, which the guest does not have"
        Send-Keys "alt+6"
    }
}

# ---------------------------------------------------------------- T18, conflicts and the merge window

# file.txt has CRLF: main changes lines 2 and 5, topic lines 5 and 8. gone.txt is deleted on
# topic, image.png and folder\a.txt differ on both, and topic2 conflicts in notes.txt.
function Get-MergeFixture {
    param([string]$Project, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Script @'
Invoke-Git init -q -b main
Set-Identity
function Set-Numbers([hashtable]$Changed) {
    $lines = 1..9 | ForEach-Object { if ($Changed.ContainsKey($_)) { $Changed[$_] } else { "$_" } }
    Set-File 'file.txt' (($lines -join "`r`n") + "`r`n")
}
function Save-All([string]$Message) { Invoke-Git add -A; Invoke-Git commit -q -m $Message }
function Set-Picture([byte]$Last) { [IO.File]::WriteAllBytes((Get-ProjectPath 'image.png'), [byte[]](0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, $Last)) }
Set-Numbers @{}
Set-File 'gone.txt' "gone`n"
Set-File 'folder\a.txt' "base`n"
Set-File 'notes.txt' "notes`n"
Set-Picture 1
Save-All 'base'
Invoke-Git branch topic2
Invoke-Git checkout -q -b topic
Set-Numbers @{ 5 = 'topic 5'; 8 = 'topic 8' }
Invoke-Git rm -q gone.txt
Set-File 'folder\a.txt' "topic`n"
Set-Picture 2
Save-All 'topic changes'
Invoke-Git checkout -q topic2
Set-File 'notes.txt' "notes of topic2`n"
Save-All 'topic2 changes'
Invoke-Git checkout -q main
Set-Numbers @{ 2 = 'main 2'; 5 = 'main 5' }
Set-File 'gone.txt' "gone, changed on main`n"
Set-File 'folder\a.txt' "main`n"
Set-File 'notes.txt' "notes of main`n"
Set-Picture 3
Save-All 'main changes'
'@
}

# Each step starts with Escape, which closes the dialog.
function Show-ConflictsDialog {
    Invoke-Palette "feather merge: show conflicts"
    if (-not (Invoke-NamedControl "Accept Yours" -NoClick -TimeoutSec 10)) {
        throw "the Conflicts dialog did not open; saw: $(@($script:seenNames | Select-Object -Unique) -join ', ')"
    }
}

function Invoke-MergeGroup {
    $project = "$guestHome\Documents\Feather merge"
    Start-PackageGroup

    Invoke-Step -Id "T18.0" -Title "Two branches that conflict in four files" -Expect "the app opens the project" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-MergeFixture $project $script:guestGit)
        Open-InApp "$project\notes.txt"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T18.1" -Title "A merge with conflicts opens the dialog" -Expect "'Conflicts' opens by itself with its buttons" -LimitSec 50 {
        Invoke-Palette "git: merge branch"
        Send-Text "topic"
        Send-Keys "enter"
        $stopped = Wait-Value "the stopped merge" { Test-GuestPath "$project\.git\MERGE_HEAD" } { param($there) $there } 20
        $names = New-NameCheck @("Accept Yours", "Accept Theirs", "Merge?") "the Conflicts dialog"
        Add-Picture "conflicts-dialog"
        Set-Checks @((New-Check "a merge that waits" $stopped.Ok "MERGE_HEAD: $($stopped.Value)"), $names) -Look "columns Name, Yours (main), Theirs (topic); gone.txt shows Modified and Deleted"
    }

    Invoke-Step -Id "T18.2" -Title "Take one side of a whole file" -Expect "gone.txt is deleted by Accept Theirs, image.png is main's by Accept Yours" -LimitSec 75 {
        Show-ConflictsDialog
        # file.txt, folder\a.txt, gone.txt, image.png
        Send-Keys "home", "down", "down"
        Select-Named "Accept Theirs"
        $gone = Wait-Value "gone.txt is deleted" { Test-GuestPath "$project\gone.txt" } { param($there) -not $there } 12
        Send-Keys "end"
        Select-Named "Accept Yours"
        $picture = Wait-Value "image.png is resolved" { Get-GuestGit $project "ls-files -u" } { param($files) $files -notmatch 'image\.png|gone\.txt' } 12
        $same = (Get-GuestGit $project "hash-object image.png") -eq (Get-GuestGit $project "rev-parse main:image.png")
        Set-Checks @(
            (New-Check "gone.txt deleted" $gone.Ok "there: $($gone.Value)"),
            (New-Check "image.png and gone.txt resolved" $picture.Ok $picture.Value),
            (New-Check "image.png as on main" $same "another content"))
    }

    Invoke-Step -Id "T18.3" -Title "The merge window: both sides of a conflict" -Expect "non-conflicting lines apply, both sides of line 5 are taken, CRLF stays" -LimitSec 90 {
        Show-ConflictsDialog
        Send-Keys "home"
        Select-Named "Merge?"
        $window = Wait-Title "Merge Revisions for file\.txt" 15
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the three panes"
        Add-Picture "merge-window"
        Select-Named "All"
        # Only the conflict has arrows now: the left one first, then the right one.
        $arrows = @(Get-AppElements -Until "Accept" | Where-Object { $_.Name -eq "Accept" } | Sort-Object X)
        if ($arrows.Count -lt 2) { throw "expected an 'Accept' arrow on each side of the conflict; saw $($arrows.Count)" }
        Send-Click -X $arrows[0].X -Y $arrows[0].Y
        Wait-ScreenSettled -TimeoutSec 3 -What "the left side is taken"
        Select-Named "Accept"
        Add-Picture "merge-window-resolved"
        Send-Keys "esc"
        $question = Wait-Question "exit without applying"
        if ($question.Asked) { Send-Answer "Continue Merge" }
        Select-Named "Apply"
        $resolved = Wait-Value "file.txt is resolved" { Get-GuestGit $project "ls-files -u" } { param($files) $files -notmatch 'file\.txt' } 15
        $text = Get-GuestText "$project\file.txt"
        $wanted = "1`r`nmain 2`r`n3`r`n4`r`nmain 5`r`ntopic 5`r`n6`r`n7`r`ntopic 8`r`n9`r`n"
        Set-Checks @(
            (New-Check "a window 'Merge Revisions for file.txt'" $window.Ok $window.Value),
            (New-Check "a question on Escape" $question.Asked $question.Text),
            (New-Check "file.txt resolved in the index" $resolved.Ok $resolved.Value),
            (New-Check "lines 1, main 2, 3, 4, main 5, topic 5, 6, 7, topic 8, 9 with CRLF" ($text -ceq $wanted) ($text -replace "`r", '\r'))) -Look "three panes, the shapes that join the changes"
    }

    Invoke-Step -Id "T18.4" -Title "Continue Merge after the last file" -Expect "the dialog offers it and Git has a merge commit" -LimitSec 75 {
        Show-ConflictsDialog
        Send-Keys "home"
        Select-Named "Accept Yours"
        $none = Wait-Value "no conflict is left" { Get-GuestGit $project "ls-files -u" } { param($files) -not $files } 12
        Add-Picture "conflicts-all-resolved"
        Select-Named "Continue Merge"
        $merged = Wait-Value "the merge commit" { Get-GuestGit $project "rev-list --parents -1 HEAD" } { param($line) @($line -split ' ').Count -eq 3 } 20
        Set-Checks @((New-Check "no conflict left" $none.Ok $none.Value), (New-Check "HEAD with two parents" $merged.Ok $merged.Value))
    }

    Invoke-Step -Id "T18.5" -Title "A merge from a terminal opens no dialog" -Expect "the Commit window offers Resolve, which opens it" -LimitSec 50 {
        $said = Get-GuestGit $project "merge topic2 2>&1; `$global:LASTEXITCODE = 0"
        Hold-For 3 -Reason "T18.5: no dialog may open by itself"
        $unasked = -not (Invoke-NamedControl "Accept Yours" -NoClick -TimeoutSec 1)
        Show-CommitWindow -File "$project\file.txt"
        $offered = Invoke-NamedControl "Resolve" -NoClick -TimeoutSec 8
        Add-Picture "commit-window-merge-conflicts"
        if ($offered) { Select-Named "Resolve" }
        $opened = New-NameCheck @("Accept Yours") "the Conflicts dialog after Resolve"
        Add-Picture "conflicts-dialog-from-resolve"
        Set-Checks @(
            (New-Check "no dialog for a merge of a terminal" $unasked "it opened by itself"),
            (New-Check "a 'Resolve' button in the Commit window" $offered ($script:seenNames -join ', ')),
            $opened) -Output $said
        Send-Keys "esc"
        [void](Get-GuestGit $project "merge --abort")
    }
}

# ---------------------------------------------------------------- T19, the Run window and tests

# The guest has no cargo: this one logs its arguments, waits for "run" and prints
# what libtest prints for "test".
function Get-CargoScript {
    param([string]$Run = "    Say 'made-up cargo run'`n    Start-Sleep -Seconds 600")
    @'
$log = Join-Path $PSScriptRoot 'cargo.log'
[IO.File]::AppendAllText($log, "args=$($args -join ' ')`n")
function Say([string[]]$Lines) { foreach ($line in $Lines) { [Console]::Out.WriteLine($line) } }
if ($args[0] -eq 'run') {
__RUN__
    exit 0
}
if ($args[0] -ne 'test') { exit 0 }
$only = "$args" -match 'fails'
$failure = @(
    '', 'failures:', '', '---- tests::fails stdout ----',
    "thread 'tests::fails' panicked at src/lib.rs:12:9:",
    'assertion `left == right` failed', '  left: 1', ' right: 2',
    '', 'failures:', '    tests::fails', '')
Say '     Running unittests src\lib.rs (target\debug\deps\demo-0123456789abcdef.exe)', ''
if ($only) {
    Say 'running 1 test', 'test tests::fails ... FAILED'
    Say $failure
    Say 'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.00s'
} else {
    Say 'running 3 tests', 'test tests::left_out ... ignored', 'test tests::passes ... ok', 'test tests::fails ... FAILED'
    Say $failure
    Say 'test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s'
}
exit 101
'@.Replace('__RUN__', $Run)
}

function Get-RunFixture {
    param([string]$Project, [string]$Tools)
    $lib = @(1..11 | ForEach-Object { "// line $_" }) + @("        assert_eq!(1, 2);", "// line 13")
    $configurations = @"
<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="RunManager">
    <configuration name="main" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
      <option name="command" value="run" />
      <method v="2" />
    </configuration>
    <configuration name="tests" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
      <option name="command" value="test" />
      <method v="2" />
    </configuration>
  </component>
</project>
"@
    Get-Fixture -Project $Project -Clear $Tools -Files ([ordered]@{
            "Cargo.toml"          = "[package]`nname = `"demo`"`nversion = `"0.1.0`"`nedition = `"2021`"`n"
            "src\lib.rs"          = (($lib -join "`n") + "`n")
            "readme.txt"          = "run`n"
            ".idea\workspace.xml" = $configurations
        }) -Script @'
$tools = '__TOOLS__'
New-Item -ItemType Directory -Force $tools | Out-Null
$command = '@"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0made-up-cargo.ps1" %*'
[IO.File]::WriteAllText("$tools\cargo.cmd", "$command`r`n")
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
if (@($path -split ';') -notcontains $tools) { [Environment]::SetEnvironmentVariable('Path', ("$path".TrimEnd(';') + ";$tools"), 'User') }
'@.Replace('__TOOLS__', $Tools)
}

function Invoke-RunGroup {
    $project = "$guestHome\Documents\Feather run"
    $tools = "C:\vmtest\made-up-cargo"
    $cargoLog = "$tools\cargo.log"
    $readme = "$project\readme.txt"
    $calls = { param($pattern) @((Get-GuestText $cargoLog) -split "`r?`n" | Where-Object { $_ -match $pattern }).Count }
    Start-PackageGroup

    Invoke-Step -Id "T19.0" -Title "A made-up cargo and two run configurations" -Expect "the app opens the project" -LimitSec 90 -Setup {
        $fixture = Get-RunFixture $project $tools
        $script:guestExtraPath = $tools
        Start-PackageProject $project $fixture
        Set-GuestFile "$tools\made-up-cargo.ps1" (Get-CargoScript)
        Open-InApp $readme
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T19.1" -Title "The Run window, empty and with a run" -Expect "Alt+4 opens and closes it; the run has Stop and Rerun" -LimitSec 60 {
        Send-Keys "alt+4"
        Wait-ScreenSettled -TimeoutSec 4 -What "the empty Run window"
        Add-Picture "run-window-empty"
        Send-Keys "alt+4"
        Start-Configuration "main"
        $started = Wait-Value "cargo run" { & $calls 'args=run' } { param($count) $count -ge 1 } 20
        $names = New-NameCheck @("Rerun", "Stop") "the Run window"
        Add-Picture "run-window"
        Set-Checks @((New-Check "cargo started with 'run'" $started.Ok (Get-GuestText $cargoLog)), $names) -Look "a tab 'main' with 'made-up cargo run'"
    }

    Invoke-Step -Id "T19.2" -Title "A second start asks" -Expect "Cancel keeps the run; 'Stop and Rerun' starts it anew" -LimitSec 60 {
        Open-InApp $readme
        Send-Keys "shift+f10"
        $question = Wait-Question "not allowed to run in parallel"
        Add-Picture "run-in-parallel-question"
        if ($question.Asked) { Send-Answer "Cancel" }
        $kept = & $calls 'args=run'
        Send-Keys "shift+f10"
        if ((Wait-Question "parallel").Asked) { Send-Answer "Stop and Rerun" }
        $again = Wait-Value "the second run" { & $calls 'args=run' } { param($count) $count -eq 2 } 20
        $running = Get-CommandCount 'made-up-cargo\.ps1'
        Set-Checks @(
            (New-Check "the question about a second instance" $question.Asked $question.Text),
            (New-Check "one start after Cancel" ($kept -eq 1) "$kept starts"),
            (New-Check "two starts after 'Stop and Rerun'" $again.Ok "$($again.Value) starts"),
            (New-Check "one program running" ($running -ge 1) "$running processes"))
    }

    Invoke-Step -Id "T19.3" -Title "Closing a running tab asks; Ctrl+F2 stops" -Expect "Cancel keeps the program; Ctrl+F2 ends it" -LimitSec 60 {
        Send-Keys "esc", "esc"
        Send-Keys "alt+4"
        Wait-ScreenSettled -TimeoutSec 3 -What "the Run window has the focus"
        Send-Keys "ctrl+shift+f4"
        $question = Wait-Question "still running"
        Add-Picture "run-close-question"
        if ($question.Asked) { Send-Answer "Cancel" }
        $kept = Get-CommandCount 'made-up-cargo\.ps1'
        Open-InApp $readme
        Send-Keys "ctrl+f2"
        $stopped = Wait-Value "the run stops" { Get-CommandCount 'made-up-cargo\.ps1' } { param($count) $count -eq 0 } 15
        Add-Picture "run-stopped"
        Set-Checks @(
            (New-Check "a question before the running tab closes" $question.Asked $question.Text),
            (New-Check "the program still running after Cancel" ($kept -ge 1) "$kept processes"),
            (New-Check "no program after Ctrl+F2" $stopped.Ok "$($stopped.Value) processes")) -Look "the state 'Stopped'"
    }

    Invoke-Step -Id "T19.4" -Title "Test results, and the failed test at its line" -Expect "a tree; Enter on the failed test opens src\lib.rs line 12" -LimitSec 75 {
        Open-InApp $readme
        Start-Configuration "tests"
        $ran = Wait-Value "cargo test" { & $calls 'args=test' } { param($count) $count -ge 1 } 20
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the tree of tests"
        Show-ToolWindow -Key "alt+4" -Marker "Rerun Failed Tests"
        $names = New-NameCheck @("Rerun Failed Tests") "the Run window of a test"
        Add-Picture "test-results"
        # The failed test is the last row.
        Send-Keys "end", "enter"
        Wait-ScreenSettled -TimeoutSec 5 -What "the file of the test"
        Send-Keys "end"
        Send-Text " // VMFAIL"
        Send-Keys "ctrl+s"
        $marked = Wait-GuestFile "$project\src\lib.rs" 'VMFAIL' 8
        $lines = [string[]]@($marked.Value -split "`r?`n")
        $at = 1 + [array]::FindIndex($lines, [Predicate[string]] { param($line) $line -cmatch 'VMFAIL' })
        Set-Checks @(
            (New-Check "cargo started with 'test'" $ran.Ok (Get-GuestText $cargoLog)),
            $names,
            (New-Check "the marker on line 12 of src\lib.rs" ($at -eq 12) "line $at")) -Look "'Tests failed: 1, passed: 1, ignored: 1', a red bar, Expected and Actual for the failed one"
    }

    Invoke-Step -Id "T19.5" -Title "Rerun Failed Tests" -Expect "cargo is asked for the failed test only" -LimitSec 45 {
        Show-ToolWindow -Key "alt+4" -Marker "Rerun Failed Tests"
        Select-Named "Rerun Failed Tests"
        $again = Wait-Value "the second test run" { & $calls 'args=test.*fails' } { param($count) $count -ge 1 } 20
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "the tree of the failed test"
        Add-Picture "test-results-failed-only"
        Set-Checks @(New-Check "a 'cargo test' that names tests::fails" $again.Ok (Get-GuestText $cargoLog)) -Look "only the failed test in the tree"
    }

    Invoke-Step -Id "T19.6" -Title "Edit Configurations, OK without a change" -Expect ".idea\workspace.xml is byte for byte the same" -LimitSec 45 {
        Open-InApp $readme
        $hash = "(Get-FileHash -LiteralPath '$project\.idea\workspace.xml').Hash"
        Hold-For 2 -Reason "T19.6: the chosen configuration is written"
        $before = (Invoke-GuestCode -Code $hash).Trim()
        Invoke-Palette "feather run: edit configurations"
        $names = New-NameCheck @("Apply", "Cancel", "OK") "the dialog"
        Add-Picture "run-configurations-dialog-cargo"
        Select-Named "OK"
        Hold-For 2 -Reason "T19.6: a dialog that wrote would have done it by now"
        $after = (Invoke-GuestCode -Code $hash).Trim()
        Set-Checks @($names, (New-Check "the file unchanged" ($before -eq $after) "before $before, after $after")) -Look "the configurations by type"
    }

    Stop-App
    $script:openProject = ""
    $script:guestExtraPath = ""
    $code = @'
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
[Environment]::SetEnvironmentVariable('Path', (@($path -split ';' | Where-Object { $_ -and $_ -ne '__TOOLS__' }) -join ';'), 'User')
'@.Replace('__TOOLS__', $tools)
    [void](Invoke-GuestCode -Code $code -InProcess)
}

# ---------------------------------------------------------------- T20, HTTP client and terminal

function Get-HttpPackageFixture {
    param([string]$Project, [string]$GitFolder = "", [int]$Port = 18765)
    Get-Fixture -Project $Project -GitFolder $GitFolder -Clear "$Project restricted" -Files ([ordered]@{
            "api.http"  = "### Get`nGET http://localhost:$Port/a`n"
            "client.py" = "URL = `"http://localhost:$Port/items`"`n"
        }) -Script @'
Invoke-Git init -q -b main
$restricted = "$project restricted"
New-Item -ItemType Directory -Force $restricted | Out-Null
Copy-Item -LiteralPath "$project\api.http" -Destination $restricted
'@
}

function Invoke-HttpPackageGroup {
    $project = "$guestHome\Documents\Feather requests"
    $api = "$project\api.http"
    Start-PackageGroup

    Invoke-Step -Id "T20.0" -Title "A request file and a web server in the guest" -Expect "the server answers and the app opens the project" -LimitSec 90 -Setup {
        Start-HttpServer
        Start-PackageProject $project (Get-HttpPackageFixture $project $script:guestGit)
        Set-Check $true "server on localhost:18765; app started"
    }

    Invoke-Step -Id "T20.1" -Title "A request keeps its history and its cookies out of Git" -Expect "log and cookie file under .idea\httpRequests, ignored by .idea\.gitignore" -LimitSec 60 {
        Clear-HttpRequests
        Invoke-RequestLine $api 2
        $sent = Wait-Value "the request" { @(Get-HttpRequests) -join "`n" } { param($got) $got -match 'GET /a ' } 20
        $folder = "$project\.idea\httpRequests"
        $cookies = Wait-GuestFile "$folder\http-client.cookies" 'vmcookie' 10
        $history = Get-GuestText "$folder\http-requests-log.http"
        $ignore = Get-GuestText "$project\.idea\.gitignore"
        $status = Get-GuestGit $project "status --porcelain -uall"
        Add-Picture "http-response-with-cookie"
        $names = New-NameCheck @("Add Request", "More") "the bar of a request file"
        Set-Checks @(
            (New-Check "GET /a at the server" $sent.Ok $sent.Value),
            (New-Check "the cookie in http-client.cookies" $cookies.Ok $cookies.Value),
            (New-Check "the request in http-requests-log.http" ($history -match 'GET http://localhost:18765/a') $history),
            (New-Check "/httpRequests/ in .idea\.gitignore" ($ignore -match '/httpRequests/') $ignore),
            (New-Check "nothing of httpRequests in git status" ($status -notmatch 'httpRequests') $status),
            $names) -Look "'Response code: 200 (OK)' with time and length, and the order of the bar"
    }

    Invoke-Step -Id "T20.2" -Title "Convert cURL to HTTP Request" -Expect "the dialog takes the clipboard and Ctrl+Enter adds the request to the file" -LimitSec 45 {
        Open-InApp $api
        Set-GuestClipboard "curl http://localhost:18765/from-curl"
        Send-Keys "ctrl+end"
        Invoke-Palette "feather http: convert curl to request"
        Add-Picture "http-convert-curl"
        Send-Keys "ctrl+enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the request is added"
        Send-Keys "ctrl+s"
        $added = Wait-GuestFile $api '/from-curl' 8
        Set-Checks @(New-Check "api.http with GET .../from-curl" $added.Ok $added.Value)
    }

    Invoke-Step -Id "T20.3" -Title "Generate a request from an address in code" -Expect "Alt+Enter writes it to generated-requests.http" -LimitSec 45 {
        Open-InApp "$project\client.py"
        Send-Keys "ctrl+home", "end", "left", "left"
        Send-Keys "alt+enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the actions at the caret"
        Add-Picture "http-generate-action"
        Send-Keys "enter"
        $opened = Wait-Title "generated-requests\.http" 10
        Add-Picture "http-generated-request"
        # The request is in a tab with unsaved changes until it is saved.
        Send-Keys "ctrl+s"
        $file = "$guestHome\AppData\Local\FeatherCode\scratches\generated-requests.http"
        $made = Wait-GuestFile $file 'localhost:18765/items' 10
        Set-Checks @(
            (New-Check "a tab generated-requests.http" $opened.Ok $opened.Value),
            (New-Check "generated-requests.http with the address of client.py" $made.Ok $made.Value))
    }

    Invoke-Step -Id "T20.4" -Title "A terminal tab with another shell, and it comes back" -Expect "Command Prompt from the arrow runs cmd.exe, also after a restart" -LimitSec 100 {
        Open-InApp $api
        Send-Keys "alt+f12"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1500 -What "the terminal"
        $shells = { @(Get-AppProcesses | Where-Object { $_.Name -eq "cmd.exe" }).Count }
        Select-Named "New Predefined Session"
        Add-Picture "terminal-shells-menu"
        Select-Named "Command Prompt"
        $started = Wait-Value "cmd.exe" { & $shells } { param($count) $count -ge 1 } 15
        Invoke-NamedControl "New Terminal" -NoClick | Out-Null
        Invoke-Palette "pane: toggle pin tab"
        Add-Picture "terminal-tabs"
        Hold-For 3 -Reason "T20.4: the terminal's tabs are saved"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        $back = Wait-Value "cmd.exe after the restart" { & $shells } { param($count) $count -ge 1 } 25
        Add-Picture "terminal-restored"
        Set-Checks @(
            (New-Check "a cmd.exe under the app" $started.Ok "$($started.Value) processes"),
            (New-Check "a cmd.exe again after the restart" $back.Ok "$($back.Value) processes")) -Look "the tab 'Command Prompt', pinned, before and after"
    }

    Invoke-Step -Id "T20.5" -Title "A restricted project sends nothing" -Expect "Run asks for trust and the server gets no request" -LimitSec 75 {
        $other = "$project restricted"
        $script:stepProject = ""
        Stop-App
        $script:openProject = ""
        Set-GuestSettings @{ session = @{ trust_all_worktrees = $false } }
        Start-Feather $other
        # The trust question of the new folder: Escape stays in Restricted Mode.
        Send-Keys "esc"
        Wait-ScreenSettled -TimeoutSec 4 -What "the question is gone"
        Open-InApp "$other\api.http"
        Clear-HttpRequests
        Send-Keys "ctrl+home", "down"
        Send-Keys "ctrl+shift+f10"
        Hold-For 6 -Reason "T20.5: a request that was sent would be at the server by now"
        $got = @(Get-HttpRequests)
        Add-Picture "http-restricted"
        Set-Checks @(New-Check "no request at the server" ($got.Count -eq 0) ($got -join "`n")) -Look "a plain sentence that the project is not trusted"
        Set-GuestSettings
        $script:openProject = ""
    }

    Stop-HttpServer
}

# ---------------------------------------------------------------- T21, database tables

# customers 1 Anna, 2 Bob, 3 Cleo; order 1 is Anna's, orders 2 and 3 are Bob's. No double
# quotes: the code travels as one argument.
function New-ShopDatabase {
    param([Parameter(Mandatory)][string]$Python, [Parameter(Mandatory)][string]$Path)
    $code = @'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute('CREATE TABLE customers(id INTEGER PRIMARY KEY, name TEXT, note TEXT)')
db.executemany('INSERT INTO customers(name) VALUES (?)', [('Anna',), ('Bob',), ('Cleo',)])
db.execute('CREATE TABLE orders(id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id))')
db.executemany('INSERT INTO orders VALUES (?, ?)', [(1, 1), (2, 2), (3, 2)])
db.commit()
db.close()
'@
    Remove-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    $said = & $Python -I -c $code $Path 2>&1
    if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; throw "Python did not make the database: $said" }
}

function Get-DataFixture {
    param([string]$Project)
    Get-Fixture -Project $Project -Files ([ordered]@{
            ".idea\dataSources.xml" = @'
<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="DataSourceManagerImpl" format="xml" multifile-model="true">
    <data-source source="LOCAL" name="shop" uuid="vm-shop">
      <driver-ref>sqlite.xerial</driver-ref>
      <jdbc-url>jdbc:sqlite:$PROJECT_DIR$/data/shop.db</jdbc-url>
    </data-source>
  </component>
</project>
'@
            "import.csv"            = "name,note`nDora,x`n"
            "readme.txt"            = "data`n"
        }) -Script "New-Item -ItemType Directory -Force (Join-Path `$project 'data') | Out-Null"
}

function Invoke-DataGroup {
    $project = "$guestHome\Documents\Feather shop"
    Start-PackageGroup
    $script:guestDatabase = "$project\data\shop.db"
    $names = "SELECT name FROM customers ORDER BY id"

    Invoke-Step -Id "T21.0" -Title "A project with a shop database" -Expect "the app opens it and the table customers" -LimitSec 100 -Setup {
        $script:python = Find-Python
        if (-not $script:python) { throw "the host has no Python with sqlite3 to make the database and to read it back" }
        $folder = Join-Path $logs "database"
        New-Item -ItemType Directory -Force $folder | Out-Null
        $seed = Join-Path $folder "shop.db"
        New-ShopDatabase -Python $script:python -Path $seed
        Start-PackageProject $project (Get-DataFixture $project)
        Copy-ToGuest -Path $seed -GuestDirectory "$project\data"
        Open-InApp "$project\readme.txt"
        Show-DatabaseWindow
        Send-Keys "home", "right"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the schema is read"
        Add-Picture "database-tree-shop"
        # Rows: shop, main, tables, customers, orders.
        Send-Keys "down", "down", "down", "enter"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the rows of customers"
        Add-Picture "database-table-tab"
        Set-Check ((Get-GuestRows $names) -eq "Anna`nBob`nCleo") "customers: $(Get-GuestRows $names)"
    }

    Invoke-Step -Id "T21.1" -Title "WHERE filters the rows that are edited" -Expect "with 'id > 1' the first row is Bob's" -LimitSec 45 {
        Send-Keys "ctrl+alt+f"
        Send-Text "id > 1"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the filtered rows"
        Add-Picture "database-filtered"
        # Escape leaves the field for the grid.
        Send-Keys "esc"
        Send-Keys "ctrl+home", "right", "enter"
        Send-Keys "ctrl+a"
        Send-Text "vm-first-row"
        Send-Keys "enter"
        Send-Keys "ctrl+enter"
        $seen = Wait-Value "the change in the file" { Get-GuestRows $names } { param($rows) $rows -match 'vm-first-row' } 12
        Send-Keys "ctrl+alt+f"
        Send-Keys "ctrl+a", "backspace", "enter"
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "all rows again"
        Send-Keys "esc"
        Set-Checks @(New-Check "the name of customer 2 changed" ($seen.Value -eq "Anna`nvm-first-row`nCleo") $seen.Value)
    }

    Invoke-Step -Id "T21.2" -Title "Paste two cells, undo, submit, clone a row" -Expect "nothing is written before Submit; Ctrl+D then Submit adds a row" -LimitSec 60 {
        Set-GuestClipboard "vm-paste-1`nvm-paste-2"
        Send-Keys "ctrl+home", "right", "down", "shift+down"
        Send-Keys "ctrl+v"
        Add-Picture "database-pasted"
        $pending = Get-GuestRows $names
        Send-Keys "ctrl+z"
        Send-Keys "ctrl+v"
        Send-Keys "ctrl+enter"
        $written = Wait-Value "the pasted names" { Get-GuestRows $names } { param($rows) $rows -match 'vm-paste-2' } 12
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "the rows are read again"
        Send-Keys "ctrl+home", "ctrl+d"
        Send-Keys "ctrl+enter"
        $cloned = Wait-Value "a fourth customer" { Get-GuestRows "SELECT count(*) FROM customers" } { param($count) $count -eq "4" } 12
        Set-Checks @(
            (New-Check "the file unchanged before Submit" ($pending -notmatch 'vm-paste') $pending),
            (New-Check "both pasted names after Submit" ($written.Value -eq "Anna`nvm-paste-1`nvm-paste-2") $written.Value),
            (New-Check "four customers after the clone" $cloned.Ok "$($cloned.Value) rows"))
    }

    Invoke-Step -Id "T21.3" -Title "DDL, and the rows that refer to one" -Expect "Ctrl+B shows CREATE TABLE; F4 on Anna's id shows her order only" -LimitSec 60 {
        Set-GuestClipboard "vm-empty"
        Send-Keys "ctrl+b"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the DDL"
        Add-Picture "database-ddl"
        Send-Keys "ctrl+a", "ctrl+c"
        $ddl = Get-GuestClipboard
        Send-Keys "ctrl+f4"
        Wait-ScreenSettled -TimeoutSec 4 -What "the table again"
        Send-Keys "ctrl+home", "f4"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the rows of orders"
        Add-Picture "database-referencing-rows"
        Send-Keys "ctrl+a", "ctrl+c"
        $orders = Get-GuestClipboard
        Set-Checks @(
            (New-Check "CREATE TABLE in the DDL tab" ($ddl -match 'CREATE TABLE') $ddl),
            (New-Check "one row, order 1 of customer 1" (@($orders -split "`n").Count -eq 1 -and $orders -match '^1\b' -and $orders -notmatch '3') $orders)) -Look "a tab orders with customer_id = 1 in WHERE"
    }

    Invoke-Step -Id "T21.4" -Title "Deleting a table asks with the statement" -Expect "the question names DROP TABLE and the rows; Cancel keeps the table" -LimitSec 45 {
        Open-InApp "$project\readme.txt"
        Show-DatabaseWindow
        Send-Typing "ord"
        Send-Keys "delete"
        $question = Wait-Question "DROP TABLE"
        Add-Picture "database-drop-question"
        if ($question.Asked) { Send-Answer "Cancel" }
        $count = Get-GuestRows "SELECT count(*) FROM orders"
        Set-Checks @(
            (New-Check "a question with 'DROP TABLE', 'orders' and '3 rows'" ($question.Asked -and $question.Text -match 'orders' -and $question.Text -match '3 rows') $question.Text),
            (New-Check "orders with 3 rows after Cancel" ($count -eq "3") $count))
        Send-Keys "esc"
    }

    Invoke-Step -Id "T21.5" -Title "Import a CSV file into a table" -Expect "the mapping is shown and Import adds Dora" -LimitSec 60 {
        Open-InApp "$project\readme.txt"
        Show-DatabaseWindow
        Send-Typing "cus"
        Send-Keys "menu"
        Wait-ScreenSettled -TimeoutSec 4 -What "the menu of customers"
        Add-Picture "database-tree-menu"
        Select-Named "Import Data from CSV*"
        [void](Wait-Question "." 10)
        Send-Text "$project\import.csv"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the mapping of the columns"
        Add-Picture "database-csv-import"
        Select-Named "Import"
        $added = Wait-Value "Dora is in the table" { Get-GuestRows "SELECT name FROM customers WHERE name = 'Dora'" } { param($rows) $rows -eq "Dora" } 12
        Set-Checks @(New-Check "a customer Dora" $added.Ok $added.Value)
        Send-Keys "esc"
    }

    Invoke-Step -Id "T21.6" -Title "The data source dialog, OK without a change" -Expect "dataSources.xml is byte for byte the same" -LimitSec 45 {
        $hash = "(Get-FileHash -LiteralPath '$project\.idea\dataSources.xml').Hash"
        $before = (Invoke-GuestCode -Code $hash).Trim()
        Open-InApp "$project\readme.txt"
        Show-DatabaseWindow
        Send-Keys "home", "shift+enter"
        Wait-ScreenSettled -TimeoutSec 6 -What "the data source"
        $tabs = New-NameCheck @("General", "Options", "Advanced", "OK") "the dialog"
        Add-Picture "database-data-source-dialog"
        Select-Named "OK"
        Hold-For 2 -Reason "T21.6: a dialog that wrote would have done it by now"
        $after = (Invoke-GuestCode -Code $hash).Trim()
        Set-Checks @($tabs, (New-Check "the file unchanged" ($before -eq $after) "before $before, after $after"))
    }
}

# ---------------------------------------------------------------- T22, branches, push, update

# demo has a commit that is not pushed, the branch feature/one, and the branch topic that
# another clone has moved on while demo amended its own commit.
function Get-BranchFixture {
    param([string]$Project, [string]$Root, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Clear $Root -Script @'
$root = '__ROOT__'
New-Item -ItemType Directory -Force $root | Out-Null
Invoke-Git init -q --bare -b main "$root\origin.git"
Invoke-Git clone -q "$root\origin.git" .
Set-Identity
Invoke-Git checkout -q -B main
Set-File 'a.txt' "one`n"
Set-File 'second.txt' "kept`n"
Invoke-Git add -A
Invoke-Git commit -q -m base
Invoke-Git push -q -u origin main
Invoke-Git checkout -q -b topic
Set-File 'topic.txt' "topic`n"
Invoke-Git add -A
Invoke-Git commit -q -m mine
Invoke-Git push -q -u origin topic
Invoke-Git clone -q "$root\origin.git" "$root\other"
Set-Location -LiteralPath "$root\other"
Set-Identity
Invoke-Git checkout -q topic
Set-File 'theirs.txt' "theirs`n"
Invoke-Git add -A
Invoke-Git commit -q -m theirs
Invoke-Git push -q
Invoke-Git checkout -q main
Set-Location -LiteralPath $project
Invoke-Git commit -q --amend -m amended
Invoke-Git fetch -q
Invoke-Git checkout -q main
Invoke-Git branch feature/one
Set-File 'new.txt' "new`n"
Invoke-Git add -A
Invoke-Git commit -q -m second
'@.Replace('__ROOT__', $Root)
}

# A commit of the other clone, pushed.
function Push-OtherCommit {
    param([string]$Other, [string]$File, [string]$Text, [string]$Message)
    $code = @'
$env:Path = '__GIT__;' + $env:Path
Set-Location -LiteralPath '__OTHER__'
git pull -q 2>&1 | Out-Null
[IO.File]::WriteAllText('__OTHER__\__FILE__', "__TEXT__`n")
git add -A 2>&1 | Out-Null
git commit -q -m '__MESSAGE__' 2>&1 | Out-Null
git push -q 2>&1 | Out-Null
"pushed=$LASTEXITCODE"
'@.Replace('__GIT__', $script:guestGit).Replace('__OTHER__', $Other).Replace('__FILE__', $File).Replace('__TEXT__', $Text).Replace('__MESSAGE__', $Message)
    $said = Invoke-GuestCode -Code $code
    if ($said -notmatch 'pushed=0') { throw "the other clone did not push: $said" }
}

function Invoke-BranchGroup {
    $project = "$guestHome\Documents\Feather branch"
    $root = "C:\vmtest\branch"
    $origin = { param($reference) Get-GuestGit "$root\origin.git" "log -1 --format=%s $reference" }
    $here = { Get-GuestGit $project "branch --show-current" }
    Start-PackageGroup

    Invoke-Step -Id "T22.0" -Title "A clone with an unpushed commit and a diverged branch" -Expect "the app opens it" -LimitSec 100 -Setup {
        Start-PackageProject $project (Get-BranchFixture $project $root $script:guestGit)
        Open-InApp "$project\a.txt"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T22.1" -Title "F10 opens the main menu, in the order of JetBrains IDEs" -Expect "File to Help from left to right; the Git menu has its entries" -LimitSec 45 {
        Send-Keys "f10"
        Wait-ScreenSettled -TimeoutSec 4 -What "the File menu"
        $order = "File", "Edit", "View", "Navigate", "Code", "Refactor", "Run", "Tools", "Git", "Window", "Help"
        $elements = @(Get-AppElements -Until "Exit")
        $bar = @($order | ForEach-Object { $name = $_; $elements | Where-Object { $_.Name -ceq $name } | Sort-Object Y | Select-Object -First 1 })
        $shown = @($bar | Sort-Object X | ForEach-Object { $_.Name }) -join " "
        $exit = [bool]($elements | Where-Object { $_.Name -eq "Exit" })
        Add-Picture "main-menu-file"
        # The menu of the bar, not the button of the Git window, which has the same name.
        $menuOfGit = $bar | Where-Object { $_.Name -ceq "Git" }
        if (-not $menuOfGit) { throw "the menu bar has no 'Git'" }
        # With a menu open, the pointer alone opens the next one; a click would close it again.
        Move-Pointer -X $menuOfGit.X -Y $menuOfGit.Y
        Wait-ScreenSettled -TimeoutSec 3 -What "the Git menu"
        $git = New-NameCheck @("Commit*", "Push*", "Update Project*", "Pull*", "Fetch", "Merge*", "Rebase*", "Branches*", "New Branch*", "New Tag*", "Reset HEAD*") "the Git menu"
        Add-Picture "main-menu-git"
        Set-Checks @(
            (New-Check "the menus $($order -join ' ')" ($shown -ceq ($order -join " ")) $shown),
            (New-Check "'Exit' in the File menu" $exit (($elements | ForEach-Object { $_.Name }) -join ', ')),
            $git)
        Send-Keys "esc"
    }

    Invoke-Step -Id "T22.2" -Title "Ctrl+Shift+K pushes after the list of commits" -Expect "Cancel pushes nothing; Enter pushes" -LimitSec 60 {
        Open-InApp "$project\a.txt"
        Send-Keys "ctrl+shift+k"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "Push Commits"
        $names = New-NameCheck @("Cancel", "Push") "Push Commits"
        Add-Picture "push-dialog"
        Select-Named "Cancel"
        $before = & $origin main
        Send-Keys "ctrl+shift+k"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "Push Commits"
        Send-Keys "enter"
        $pushed = Wait-Value "origin has the commit" { & $origin main } { param($subject) $subject -eq "second" } 20
        Set-Checks @($names,
            (New-Check "origin's main at 'base' after Cancel" ($before -eq "base") $before),
            (New-Check "origin's main at 'second' after Enter" $pushed.Ok $pushed.Value)) -Look "the commit 'second' in the list"
    }

    Invoke-Step -Id "T22.3" -Title "Alt+backtick: the branches popup, without the mouse" -Expect "a filtered branch is checked out from its menu" -LimitSec 50 {
        Open-InApp "$project\a.txt"
        Send-Keys "alt+backtick"
        Wait-ScreenSettled -TimeoutSec 5 -What "the branches popup"
        Add-Picture "branches-popup"
        Send-Text "feature/one"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the menu of the branch"
        $menu = New-NameCheck @("Checkout") "the menu of feature/one"
        Add-Picture "branch-menu"
        Send-Keys "enter"
        $out = Wait-Value "feature/one is checked out" { & $here } { param($branch) $branch -eq "feature/one" } 15
        [void](Get-GuestGit $project "checkout -q main")
        Set-Checks @($menu, (New-Check "the current branch feature/one" $out.Ok $out.Value))
    }

    Invoke-Step -Id "T22.4" -Title "Update Project keeps uncommitted changes" -Expect "Ctrl+T, OK: the incoming commit arrives, the edit stays, no stash is left" -LimitSec 60 {
        Push-OtherCommit "$root\other" "incoming.txt" "incoming" "incoming"
        Set-GuestFile "$project\a.txt" "one`nmy edit`n"
        Open-InApp "$project\second.txt"
        Send-Keys "ctrl+t"
        Wait-ScreenSettled -TimeoutSec 5 -What "Update Project"
        $names = New-NameCheck @("Cancel", "OK") "Update Project"
        Add-Picture "update-project-dialog"
        Select-Named "OK"
        $came = Wait-Value "the incoming commit" { Test-GuestPath "$project\incoming.txt" } { param($there) $there } 25
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "Update Info"
        Add-Picture "update-info"
        $edit = Get-GuestText "$project\a.txt"
        $stashes = Get-GuestGit $project "stash list"
        Set-Checks @($names,
            (New-Check "incoming.txt in the project" $came.Ok "there: $($came.Value)"),
            (New-Check "a.txt with the edit" ($edit -match 'my edit') $edit),
            (New-Check "an empty stash list" (-not $stashes) $stashes)) -Look "the tab 'Update Info' with the commit 'incoming'"
    }

    Invoke-Step -Id "T22.5" -Title "Update Project stops on a conflict, and Abort goes back" -Expect "a stash 'before Update Project'; Abort brings the edit back" -LimitSec 90 {
        Push-OtherCommit "$root\other" "a.txt" "their line" "their a"
        [void](Get-GuestGit $project "commit -q -am 'my a'")
        Set-GuestFile "$project\second.txt" "kept`nuncommitted`n"
        Open-InApp "$project\new.txt"
        Send-Keys "ctrl+t"
        Wait-ScreenSettled -TimeoutSec 5 -What "Update Project"
        Select-Named "OK"
        $stopped = Wait-Value "the stopped merge" { Test-GuestPath "$project\.git\MERGE_HEAD" } { param($there) $there } 25
        $stash = Get-GuestGit $project "stash list"
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "the conflicts"
        Add-Picture "update-conflicts"
        if (Invoke-NamedControl "Accept Yours" -NoClick -TimeoutSec 2) { Select-Named "Close" }
        Send-Keys "esc", "esc"
        Send-Keys "alt+9"
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "the Git window"
        Add-Picture "git-window-stopped-merge"
        Select-Named "Abort"
        if ((Wait-Question "Abort the merge").Asked) { Send-Answer "Abort" }
        $back = Wait-GuestFile "$project\second.txt" 'uncommitted' 20
        $left = Get-GuestGit $project "stash list"
        Set-Checks @(
            (New-Check "a merge that waits" $stopped.Ok "MERGE_HEAD: $($stopped.Value)"),
            (New-Check "one stash 'before Update Project'" ($stash -match 'before Update Project') $stash),
            (New-Check "the uncommitted line in second.txt after Abort" $back.Ok $back.Value),
            (New-Check "an empty stash list after Abort" (-not $left) $left))
        Send-Keys "alt+9"
    }

    Invoke-Step -Id "T22.6" -Title "Reset HEAD hard asks about the edited file" -Expect "the question names second.txt; Cancel keeps it" -LimitSec 45 {
        Open-InApp "$project\new.txt"
        Invoke-Palette "git: reset head"
        Add-Picture "reset-head-dialog"
        Select-Named "Hard"
        $question = Wait-Question "second\.txt"
        if ($question.Asked) { Send-Answer "Cancel" }
        $text = Get-GuestText "$project\second.txt"
        Set-Checks @(
            (New-Check "a question that names second.txt" $question.Asked $question.Text),
            (New-Check "second.txt still edited" ($text -match 'uncommitted') $text))
        Send-Keys "esc"
    }

    Invoke-Step -Id "T22.7" -Title "Force Push names what it would remove" -Expect "the question names 'theirs'; only its Force Push overwrites" -LimitSec 75 {
        [void](Get-GuestGit $project "checkout -q -f topic")
        Open-InApp "$project\a.txt"
        Hold-For 3 -Reason "T22.7: the app sees the other branch"
        Send-Keys "ctrl+shift+k"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "Push Commits"
        Add-Picture "push-dialog-diverged"
        Select-Named "Force Push"
        $question = Wait-Question "theirs"
        Add-Picture "force-push-question"
        if ($question.Asked) { Send-Answer "Cancel" }
        $kept = & $origin topic
        if (-not (Invoke-NamedControl "Force Push" -NoClick -TimeoutSec 3)) { Send-Keys "ctrl+shift+k" }
        Select-Named "Force Push"
        if ((Wait-Question "theirs").Asked) { Send-Answer "Force Push" }
        $forced = Wait-Value "origin's topic is mine" { & $origin topic } { param($subject) $subject -eq "amended" } 20
        Set-Checks @(
            (New-Check "a question that names 'theirs'" $question.Asked $question.Text),
            (New-Check "origin's topic at 'theirs' after Cancel" ($kept -eq "theirs") $kept),
            (New-Check "origin's topic at 'amended' after Force Push" $forced.Ok $forced.Value))
    }
}

# ---------------------------------------------------------------- T23, editor

function Get-EditorFixture {
    param([string]$Project, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Files ([ordered]@{
            "main.rs"      = "fn main() {`n    let first = 1;`n    let second = 2;`n}`n`nfn helper() {`n    let third = 3`n}`n"
            "columns.txt"  = "alpha`nbravo`n"
            "template.rs"  = "fn loops() {`n    `n}`n"
            "README.md"    = "# Made up`n`nA **bold** word.`n"
        }) -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm editor'
$large = New-Object System.Text.StringBuilder
foreach ($number in 1..80000) { [void]$large.Append("pub const VALUE_$number`: u32 = $number;`n") }
Set-File 'large.rs' $large.ToString()
'@
}

function Invoke-EditorPackageGroup {
    $project = "$guestHome\Documents\Feather editor"
    $main = "$project\main.rs"
    Start-PackageGroup

    Invoke-Step -Id "T23.0" -Title "A Rust file, a Markdown file and a large file" -Expect "the app opens the project" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-EditorFixture $project $script:guestGit)
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T23.1" -Title "The editor's menu" -Expect "the entries of a JetBrains editor" -LimitSec 45 {
        Open-InApp $main
        Invoke-Palette "workspace: close all docks"
        # The menu key: Shift+F10 runs in this keymap.
        Send-Keys "menu"
        Wait-ScreenSettled -TimeoutSec 4 -What "the editor's menu"
        $menu = New-NameCheck @("Show Context Actions", "Cut", "Copy", "Paste", "Column Selection Mode", "Find Usages", "Folding", "Refactor", "Generate*", "Compare with Clipboard") "the editor's menu"
        Add-Picture "editor-context-menu"
        Set-Checks @($menu)
        Send-Keys "esc"
    }

    Invoke-Step -Id "T23.2" -Title "Move Statement and Complete Statement" -Expect "Ctrl+Shift+Up swaps the two lines; Ctrl+Shift+Enter adds the semicolon" -LimitSec 45 {
        Open-InApp $main
        Send-Keys "ctrl+g"
        Send-Text "3"
        Send-Keys "enter"
        Send-Keys "ctrl+shift+up"
        Send-Keys "ctrl+g"
        Send-Text "7"
        Send-Keys "enter"
        Send-Keys "ctrl+shift+enter"
        Send-Keys "ctrl+s"
        $moved = Wait-GuestFile $main 'let third = 3;' 8
        Add-Picture "editor-statements"
        Set-Checks @(
            (New-Check "'let second' before 'let first'" ($moved.Value -match 'let second = 2;\s+let first = 1;') $moved.Value),
            (New-Check "'let third = 3;'" $moved.Ok $moved.Value))
    }

    Invoke-Step -Id "T23.3" -Title "Column mode" -Expect "Shift+Down adds a caret in the same column" -LimitSec 40 {
        $file = "$project\columns.txt"
        Open-InApp $file
        Send-Keys "ctrl+home"
        Send-Keys "alt+shift+insert"
        Send-Keys "shift+down"
        Add-Picture "editor-column-mode"
        Send-Text "X"
        Send-Keys "ctrl+s"
        $typed = Wait-GuestFile $file 'Xbravo' 8
        Send-Keys "esc"
        Send-Keys "alt+shift+insert"
        Set-Checks @(New-Check "'Xalpha' and 'Xbravo'" ($typed.Value -match '^Xalpha\r?\nXbravo') $typed.Value) -Look "'Column' at the top right"
    }

    Invoke-Step -Id "T23.4" -Title "Surround With and a live template" -Expect "Ctrl+Alt+T wraps a line in 'if'; 'fori' Tab writes a loop" -LimitSec 60 {
        Open-InApp $main
        Send-Keys "ctrl+g"
        Send-Text "2"
        Send-Keys "enter"
        Send-Keys "ctrl+alt+t"
        Wait-ScreenSettled -TimeoutSec 4 -What "the list of Surround With"
        Add-Picture "editor-surround-with"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 3 -What "the line is wrapped"
        Send-Keys "esc"
        Send-Keys "ctrl+s"
        $wrapped = Wait-GuestFile $main 'if condition' 8
        $file = "$project\template.rs"
        Open-InApp $file
        Send-Keys "ctrl+home", "down", "end"
        Send-Text "fori"
        Wait-ScreenSettled -TimeoutSec 4 -MinSec 1 -What "the completion list"
        Add-Picture "editor-live-template"
        Send-Keys "tab"
        Send-Keys "ctrl+s"
        $loop = Wait-GuestFile $file 'for \w+ in ' 8
        Set-Checks @(
            (New-Check "'if condition {' around a line of main.rs" $wrapped.Ok $wrapped.Value),
            (New-Check "a 'for ... in' loop in template.rs" $loop.Ok $loop.Value))
    }

    Invoke-Step -Id "T23.5" -Title "Next method" -Expect "Alt+Down goes to the next declaration" -LimitSec 45 {
        Set-GuestFile $main "fn main() {`n}`n`nfn helper() {`n    let third = 3;`n}`n"
        Open-InApp $main
        Send-Keys "ctrl+home"
        Send-Keys "alt+down", "alt+down"
        Send-Keys "end"
        Send-Text " // VMNEXT"
        Send-Keys "ctrl+s"
        $next = Wait-GuestFile $main 'VMNEXT' 8
        Add-Picture "editor-next-method"
        Set-Checks @(New-Check "VMNEXT behind 'fn helper() {'" ($next.Value -match 'fn helper\(\) \{ // VMNEXT') $next.Value)
    }

    Invoke-Step -Id "T23.6" -Title "Markdown buttons, and a file above 2.5 MB" -Expect "'Editor and Preview' for Markdown only; the large file says why it is plain" -LimitSec 60 {
        Open-InApp "$project\README.md"
        $markdown = Invoke-NamedControl "Editor and Preview" -NoClick
        $seen = $script:seenNames -join ', '
        if ($markdown) { Select-Named "Editor and Preview" }
        Add-Picture "markdown-editor-and-preview"
        Open-InApp $main
        $rust = Invoke-NamedControl "Editor and Preview" -NoClick -TimeoutSec 2
        Open-InApp "$project\large.rs"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the large file"
        Add-Picture "large-file-banner"
        Set-Checks @(
            (New-Check "'Editor and Preview' on README.md" $markdown $seen),
            (New-Check "no 'Editor and Preview' on main.rs" (-not $rust) "it is there")) -Look "the line 'The file is larger than 2.5 MB...' above large.rs, plain text below"
    }
}

# ---------------------------------------------------------------- T24, settings

# Each step starts with Escape, which is Cancel in the Settings window.
function Show-Settings {
    if (@(Get-AppWindows).Count -gt 1) { return }
    Send-Keys "ctrl+alt+s"
    [void](Wait-Step "the settings window" 15 { @(Get-AppWindows).Count -gt 1 })
    Wait-ScreenSettled -TimeoutSec 5 -What "the settings are drawn"
}

function Invoke-SettingsGroup {
    $project = "$guestHome\Documents\Feather settings"
    $config = "$guestHome\AppData\Roaming\FeatherCode"
    $settings = "$config\settings.json"
    $keymap = "$config\keymap.json"
    $mine = "// mine`n{`n  `"session`": { `"trust_all_worktrees`": true },`n  `"restore_on_startup`": `"empty_tab`",`n  `"enable_language_server`": false,`n  `"auto_update`": false`n}`n"
    Start-PackageGroup

    Invoke-Step -Id "T24.0" -Title "Settings and a keymap with a comment of the user" -Expect "the app opens the project" -LimitSec 90 -Setup {
        [void](Invoke-GuestCode -Code "Remove-Item '$config\themes', '$config\keymaps' -Recurse -Force -ErrorAction SilentlyContinue" -InProcess)
        Start-PackageProject $project (Get-Fixture -Project $project -Files @{ "main.rs" = "fn main() {`n    let a = 1;`n}`n" }) -Keymap "// mine`n[]`n"
        Set-GuestFile $settings $mine
        Open-InApp "$project\main.rs"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T24.1" -Title "The Settings window and its tree" -Expect "the groups of a JetBrains IDE, in their order, with OK, Cancel and Apply" -LimitSec 45 {
        $before = @(Get-AppWindows).Count
        Send-Keys "ctrl+alt+s"
        [void](Wait-Step "the settings window" 15 { @(Get-AppWindows).Count -gt $before })
        Wait-ScreenSettled -TimeoutSec 5 -What "the settings are drawn"
        $order = "Appearance & Behavior", "Keymap", "Editor", "Version Control", "Languages & Frameworks", "Tools"
        $elements = @(Get-AppElements -Until "Apply")
        $rows = @($order | ForEach-Object { $name = $_; $elements | Where-Object { $_.Name -eq $name } | Sort-Object X | Select-Object -First 1 })
        $shown = @($rows | Sort-Object Y | ForEach-Object { $_.Name }) -join ", "
        Add-Picture "settings-window"
        $buttons = New-NameCheck @("OK", "Cancel", "Apply") "the window"
        # The tree is taller than the window: its last group is below what it shows at first.
        Send-Keys "ctrl+shift+e", "end"
        Wait-ScreenSettled -TimeoutSec 4 -What "the end of the tree"
        $below = @(Get-AppElements -Until "Backup and Sync")
        $last = $below | Where-Object { $_.Name -eq "Backup and Sync" } | Sort-Object X | Select-Object -First 1
        $lower = @($order | ForEach-Object { $name = $_; $below | Where-Object { $_.Name -eq $name } | Sort-Object X | Select-Object -First 1 } |
            Where-Object { $last -and $_.Y -ge $last.Y } | ForEach-Object { $_.Name })
        Add-Picture "settings-window-end"
        Set-Checks @(
            (New-Check "the tree with $($order -join ', ')" ($shown -eq ($order -join ", ")) $shown),
            (New-Check "'Backup and Sync' at the end of the tree" ($last -and -not $lower) $(if ($last) { "below it: $($lower -join ', ')" } else { "not listed: $(@($below | ForEach-Object { $_.Name }) -join ', ')" })),
            $buttons)
    }

    Invoke-Step -Id "T24.2" -Title "Search, change a switch, reset it" -Expect "'Enable Ligatures' off writes calt, Reset removes it, the comment stays" -LimitSec 80 {
        Show-Settings
        Select-Named "Search Settings"
        Send-Text "ligatures"
        Wait-ScreenSettled -TimeoutSec 5 -What "the option is found"
        Add-Picture "settings-search"
        Select-Named "Enable Ligatures"
        $off = Wait-GuestFile $settings '"calt"' 10
        Add-Picture "settings-changed"
        Select-Named "Reset to Default"
        $reset = Wait-Value "calt is gone" { Get-GuestText $settings } { param($text) $text -notmatch '"calt"' } 10
        Set-Checks @(
            (New-Check "calt in settings.json" $off.Ok $off.Value),
            (New-Check "no calt after Reset, the comment '// mine' kept" ($reset.Ok -and $reset.Value -match '// mine') $reset.Value)) -Look "the option marked and the others dimmed"
        Select-Named "Search Settings"
        Send-Keys "ctrl+a", "backspace"
    }

    Invoke-Step -Id "T24.3" -Title "Color Scheme: Duplicate, then Cancel" -Expect "a theme file is made and Cancel removes it" -LimitSec 60 {
        $themes = "@(Get-ChildItem '$config\themes' -Filter '*.json' -ErrorAction SilentlyContinue).Count"
        Show-Settings
        Select-Named "Search Settings"
        Send-Keys "ctrl+a"
        Send-Text "color scheme"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Color Scheme page"
        Add-Picture "settings-color-scheme"
        Select-Named "Duplicate"
        $made = Wait-Value "a theme file" { (Invoke-GuestCode -Code $themes).Trim() } { param($count) $count -ne "0" } 10
        Add-Picture "settings-color-scheme-duplicated"
        $before = @(Get-AppWindows).Count
        Select-Named "Cancel"
        $gone = Wait-Value "the theme file is removed" { (Invoke-GuestCode -Code $themes).Trim() } { param($count) $count -eq "0" } 10
        $closed = @(Get-AppWindows).Count -lt $before
        $text = Get-GuestText $settings
        Set-Checks @(
            (New-Check "a new file in themes" $made.Ok "$($made.Value) files"),
            (New-Check "no theme file after Cancel" $gone.Ok "$($gone.Value) files"),
            (New-Check "the window closed by Cancel" $closed "it stayed"),
            (New-Check "settings.json as before, with '// mine'" ($text -match '// mine' -and $text -notmatch '"theme"') $text))
    }

    Invoke-Step -Id "T24.4" -Title "Keymap: a shortcut of my own" -Expect "an action found by its Ctrl+D gets Ctrl+Alt+Shift+9 in keymap.json, the comment stays" -LimitSec 90 {
        Open-InApp "$project\main.rs"
        $before = @(Get-AppWindows).Count
        Send-Keys "ctrl+alt+s"
        [void](Wait-Step "the settings window" 15 { @(Get-AppWindows).Count -gt $before })
        Wait-ScreenSettled -TimeoutSec 4 -What "the settings are drawn"
        Select-Named "Keymap"
        # The field for names has no name of its own; the search by shortcut has a button with one.
        Select-Named "Find Actions by Shortcut"
        Send-Keys "ctrl+d"
        # Feather ends the recording only when they come within 300 ms of each other.
        Send-Keys "esc", "esc", "esc" -DelayMs 30
        Wait-ScreenSettled -TimeoutSec 4 -What "the actions with Ctrl+D"
        # From there to the list, and in it from the category to its first action.
        foreach ($attempt in 1..3) {
            Send-Keys "tab"
            Send-Keys "down", "down"
            if (Invoke-NamedControl "Add Keyboard Shortcut" -NoClick -TimeoutSec 2) { break }
        }
        Add-Picture "settings-keymap-search"
        Select-Named "Add Keyboard Shortcut"
        Send-Keys "ctrl+alt+shift+9"
        Add-Picture "settings-keymap-adding"
        Send-Keys "esc", "esc", "esc"
        Select-Named "OK"
        $added = Wait-GuestFile $keymap 'ctrl-alt-shift-9' 10
        if (@(Get-AppWindows).Count -gt $before) { Select-Named "OK" }
        Set-Checks @(New-Check "ctrl-alt-shift-9 in keymap.json, with '// mine'" ($added.Ok -and $added.Value -match '// mine') $added.Value)
    }

    Invoke-Step -Id "T24.5" -Title "Ctrl+backtick: View Mode" -Expect "'Compact' is written to the settings" -LimitSec 45 {
        Open-InApp "$project\main.rs"
        Send-Keys "ctrl+backtick"
        Wait-ScreenSettled -TimeoutSec 4 -What "the popup 'Switch'"
        Add-Picture "quick-switch"
        Send-Text "View"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the view modes"
        Send-Text "Compact"
        Send-Keys "enter"
        $compact = Wait-GuestFile $settings '"unstable\.ui_density"\s*:\s*"compact"' 10
        Wait-ScreenSettled -TimeoutSec 4 -What "the compact interface"
        Add-Picture "compact-view-mode"
        Set-Checks @(New-Check "ui_density compact in settings.json" $compact.Ok $compact.Value)
    }

    # Also when the steps above were skipped: the other groups expect the default keys.
    Stop-App
    $script:openProject = ""
    [void](Invoke-GuestCode -Code "Remove-Item '$config\themes', '$config\keymaps', '$keymap' -Recurse -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- T25, the Project window

function Get-ProjectPackageFixture {
    param([string]$Project, [string]$Root, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Clear $Root -Files ([ordered]@{
            "a.txt"                              = "one"
            "notes.txt"                          = "notes`n"
            "src\main.py"                        = "print('made up')`n"
            "keep\a.txt"                         = "two"
            ".gitignore"                         = "ignored.log`n"
            "ignored.log"                        = "ignored`n"
            "node_modules\left-pad\package.json" = "{`"version`":`"1.0.0`"}`n"
            "node_modules\left-pad\index.js"     = "module.exports = 1`n"
        }) -Script @'
New-Item -ItemType Directory -Force "$project\free", '__ROOT__\blog' | Out-Null
[IO.File]::WriteAllText('__ROOT__\blog\post.txt', "post`n")
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm shop'
'@.Replace('__ROOT__', $Root)
}

# The Project window with the entry selected that this text finds.
function Select-ProjectEntry {
    param([string]$Text)
    Send-Keys "esc", "esc"
    Send-Keys "alt+1"
    Wait-ScreenSettled -TimeoutSec 3 -What "the Project window has the focus"
    Send-Keys "home"
    Send-Typing $Text
    Wait-ScreenSettled -TimeoutSec 3 -What "'$Text' is selected"
    Send-Keys "esc"
}

function Invoke-ProjectGroup {
    $project = "$guestHome\Documents\shop"
    $root = "C:\vmtest\project"
    Start-PackageGroup

    Invoke-Step -Id "T25.0" -Title "A project with packages, an ignored file and an empty folder" -Expect "the app opens it" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-ProjectPackageFixture $project $root $script:guestGit)
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T25.1" -Title "Menu, speed search and views" -Expect "the entries of JetBrains; typing selects; the views change" -LimitSec 60 {
        Select-ProjectEntry "notes"
        Send-Keys "enter"
        $opened = Wait-Title "notes\.txt"
        Send-Keys "esc", "esc"
        Send-Keys "alt+1"
        Send-Keys "menu"
        Wait-ScreenSettled -TimeoutSec 4 -What "the menu of the entry"
        $menu = New-NameCheck @("New", "Cut", "Copy", "Paste", "Find Usages", "Refactor", "Delete*", "Open In", "Local History", "Git", "Reload from Disk") "the menu of a file"
        Add-Picture "project-context-menu"
        Send-Keys "esc"
        Send-Typing "zz"
        Add-Picture "project-speed-search-no-match"
        Send-Keys "esc"
        foreach ($view in "project-files", "open-files", "changed-files") {
            Send-Keys "alt+right"
            Wait-ScreenSettled -TimeoutSec 4 -What "the next view"
            Add-Picture "project-view-$view"
        }
        Send-Keys "alt+right"
        Set-Checks @((New-Check "Enter on the found entry opens notes.txt" $opened.Ok $opened.Value), $menu) -Look "'zz' in red; ignored.log hidden in Project Files; only open and only changed files in the last two views"
    }

    Invoke-Step -Id "T25.2" -Title "Move with F6, and take it back" -Expect "a target with the name refuses; an empty folder takes it; Ctrl+Z brings it back" -LimitSec 75 {
        Select-ProjectEntry "a.txt"
        Send-Keys "f6"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Move dialog"
        Send-Keys "ctrl+a"
        Send-Text "$project\keep"
        Send-Keys "enter"
        Hold-For 2 -Reason "T25.2: a move that happened would be done by now"
        $both = "$(Get-GuestText "$project\a.txt")+$(Get-GuestText "$project\keep\a.txt")"
        Add-Picture "project-move-refused"
        Send-Keys "esc"
        Select-ProjectEntry "a.txt"
        Send-Keys "f6"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Move dialog"
        Send-Keys "ctrl+a"
        Send-Text "$project\free"
        Send-Keys "enter"
        $moved = Wait-GuestFile "$project\free\a.txt" 'one' 10
        $source = Test-GuestPath "$project\a.txt"
        Send-Keys "ctrl+z"
        $back = Wait-GuestFile "$project\a.txt" 'one' 10
        Set-Checks @(
            (New-Check "a.txt 'one' and keep\a.txt 'two' after the refused move" ($both -eq "one+two") $both),
            (New-Check "free\a.txt with 'one' and no a.txt" ($moved.Ok -and -not $source) "moved: $($moved.Value); a.txt there: $source"),
            (New-Check "a.txt back after Ctrl+Z" $back.Ok $back.Value)) -Look "'already exists' in the dialog"
    }

    Invoke-Step -Id "T25.3" -Title "Copy with F5, and Copy Path" -Expect "both files exist; the clipboard holds the path" -LimitSec 45 {
        Select-ProjectEntry "a.txt"
        Send-Keys "f5"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Copy dialog"
        Add-Picture "project-copy-dialog"
        Send-Keys "ctrl+a"
        Send-Text "b.txt"
        Send-Keys "enter"
        $copy = Wait-GuestFile "$project\b.txt" 'one' 10
        Select-ProjectEntry "b.txt"
        Send-Keys "ctrl+shift+c"
        $path = Get-GuestClipboard
        Set-Checks @(
            (New-Check "b.txt with 'one' beside a.txt" ($copy.Ok -and (Test-GuestPath "$project\a.txt")) $copy.Value),
            (New-Check "the path of b.txt on the clipboard" ($path -match 'b\.txt') $path))
    }

    Invoke-Step -Id "T25.4" -Title "Safe Delete with Alt+Delete" -Expect "it asks and says the search was not complete; the file goes to the recycle bin" -LimitSec 60 {
        Select-ProjectEntry "notes"
        Send-Keys "alt+delete"
        $question = Wait-Question "notes\.txt" 20
        Add-Picture "project-safe-delete"
        if ($question.Asked) { Send-Answer "Cancel" }
        $kept = Test-GuestPath "$project\notes.txt"
        Send-Keys "alt+delete"
        if ((Wait-Question "notes\.txt" 20).Asked) { Send-Answer "Delete Anyway" }
        $gone = Wait-Value "notes.txt is gone" { Test-GuestPath "$project\notes.txt" } { param($there) -not $there } 8
        $bin = Invoke-GuestCode -Code "(New-Object -ComObject Shell.Application).NameSpace(10).Items() | ForEach-Object { 'bin=' + `$_.Name }; 'done'"
        Set-Checks @(
            (New-Check "a question about notes.txt that says the usages could not be searched" ($question.Asked -and $question.Text -match 'could not be searched') $question.Text),
            (New-Check "the file kept after Cancel" $kept "gone"),
            (New-Check "the file gone after Delete" $gone.Ok "there: $($gone.Value)"),
            (New-Check "notes in the recycle bin" ($bin -match 'bin=notes') $bin))
    }

    Invoke-Step -Id "T25.5" -Title "Open another project: this window or a new one" -Expect "Cancel changes nothing; New Window makes a second window" -LimitSec 90 {
        $open = {
            Send-Keys "esc", "esc"
            Invoke-Palette "workspace: open"
            [void](Wait-Question "." 10)
            Send-Text "$root\blog"
            Send-Keys "enter"
            # "Select Folder" is the title; Enter only goes into the folder.
            [void](Wait-Question "blog" 10)
            Select-DialogButton "Open"
        }
        Open-InApp "$project\b.txt"
        & $open
        $asked = New-NameCheck @("This Window", "New Window", "Cancel") "the question 'Open Project'"
        Add-Picture "open-project-question"
        Select-Named "Cancel"
        $one = @(Get-AppWindows)
        & $open
        Select-Named "New Window"
        $two = Wait-Value "a second window" { @(Get-AppWindows) -join " / " } { param($titles) $titles -match 'blog' -and $titles -match 'shop' } 20
        Add-Picture "open-project-new-window"
        Set-Checks @($asked,
            (New-Check "one window after Cancel" ($one.Count -eq 1) ($one -join ' / ')),
            (New-Check "a window of shop and one of blog" $two.Ok $two.Value))
    }
}

# ---------------------------------------------------------------- T26, search and navigation

function Get-SearchFixture {
    param([string]$Project, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Files ([ordered]@{
            ".gitignore"         = "*.log`n"
            "vm-ignored-7731.log" = "ignored`n"
            "main.rs"            = "fn main() {`n    let first = 1;`n    let second = 2;`n}`n"
            "other.txt"          = "other`n"
        }) -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm search'
Invoke-Git branch vm-other
'@
}

function Invoke-SearchGroup {
    $project = "$guestHome\Documents\Feather search"
    $main = "$project\main.rs"
    $lineOf = { param($text, $marker) $lines = @($text -split "`r?`n"); 1 + [array]::IndexOf([bool[]]@($lines | ForEach-Object { $_ -cmatch $marker }), $true) }
    $everywhere = {
        Send-Keys "shift", "shift"
        Wait-ScreenSettled -TimeoutSec 5 -What "Search Everywhere"
    }
    Start-PackageGroup

    Invoke-Step -Id "T26.0" -Title "A project with an ignored file and a second branch" -Expect "the app opens it" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-SearchFixture $project $script:guestGit)
        Open-InApp $main
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T26.1" -Title "Shift Shift, and the non-project items" -Expect "the ignored file opens only with 'Include non-project items'" -LimitSec 60 {
        & $everywhere
        Send-Text "vm-ignored-7731"
        Wait-ScreenSettled -TimeoutSec 4 -What "the results"
        Add-Picture "search-everywhere-without-ignored"
        Send-Keys "enter"
        Hold-For 2 -Reason "T26.1: a file that was listed would be open by now"
        $without = @(Get-AppWindows) -join " / "
        Send-Keys "esc", "esc"
        & $everywhere
        Send-Keys "ctrl+a"
        Send-Text "vm-ignored-7731"
        Send-Keys "alt+n"
        Wait-ScreenSettled -TimeoutSec 4 -QuietMs 1200 -What "the ignored file is listed"
        Add-Picture "search-everywhere-with-ignored"
        Send-Keys "enter"
        $with = Wait-Title "vm-ignored-7731"
        Set-Checks @(
            (New-Check "no window titled with the ignored file" ($without -notmatch 'vm-ignored') $without),
            (New-Check "the ignored file opens with Alt+N" $with.Ok $with.Value))
    }

    Invoke-Step -Id "T26.2" -Title "A setting switched from the Actions tab, a branch from the Git tab" -Expect "settings.json changes; Cancel keeps the branch, Check Out switches it" -LimitSec 90 {
        Open-InApp $main
        & $everywhere
        # All, Classes, Files, Symbols, Actions.
        Send-Keys "tab", "tab", "tab", "tab"
        Send-Keys "ctrl+a"
        Send-Text "line numbers"
        Wait-ScreenSettled -TimeoutSec 4 -What "the setting"
        Add-Picture "search-everywhere-actions"
        Send-Keys "enter"
        $off = Wait-GuestFile "$guestHome\AppData\Roaming\FeatherCode\settings.json" '"line_numbers"\s*:\s*false' 10
        Send-Keys "esc", "esc"
        $branch = { Get-GuestGit $project "branch --show-current" }
        $git = {
            & $everywhere
            # Git is the last tab.
            Send-Keys "shift+tab"
            Send-Keys "ctrl+a"
            Send-Text "vm-other"
            Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "the branches"
        }
        & $git
        Add-Picture "search-everywhere-git"
        Send-Keys "enter"
        $question = Wait-Question "vm-other"
        if ($question.Asked) { Send-Answer "Cancel" }
        $kept = & $branch
        Send-Keys "esc", "esc"
        & $git
        Send-Keys "enter"
        if ((Wait-Question "vm-other").Asked) { Send-Answer "Check Out" }
        $out = Wait-Value "vm-other is checked out" { & $branch } { param($name) $name -eq "vm-other" } 12
        Set-Checks @(
            (New-Check "line_numbers false in settings.json" $off.Ok $off.Value),
            (New-Check "a question before the checkout" $question.Asked $question.Text),
            (New-Check "the branch main after Cancel" ($kept -eq "main") $kept),
            (New-Check "the branch vm-other after Check Out" $out.Ok $out.Value))
        Send-Keys "esc", "esc"
        Set-GuestSettings
    }

    Invoke-Step -Id "T26.3" -Title "Recent files, and Ctrl+H in a terminal" -Expect "Ctrl+E opens a file again; the shell gets Ctrl+H as backspace" -LimitSec 60 {
        Open-InApp "$project\other.txt"
        Send-Keys "ctrl+e"
        Wait-ScreenSettled -TimeoutSec 4 -What "Recent Files"
        Add-Picture "recent-files"
        Send-Text "main"
        Send-Keys "enter"
        $recent = Wait-Title "main\.rs"
        Send-Keys "alt+f12"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1500 -What "the terminal"
        # In a Windows terminal Ctrl+H reaches PowerShell as Ctrl+Backspace, which may take a
        # whole word: the X is a word of its own, and the command fails if it stays.
        Send-Text "Set-Content C:\vmtest\ctrlh.txt abc X"
        Send-Keys "ctrl+h"
        Send-Keys "enter"
        $typed = Wait-GuestFile "C:\vmtest\ctrlh.txt" 'abc' 12
        Add-Picture "terminal-ctrl-h"
        Set-Checks @(
            (New-Check "main.rs from Recent Files" $recent.Ok $recent.Value),
            (New-Check "a file that holds 'abc': Ctrl+H reached the shell and took the X" ($typed.Value.Trim() -ceq "abc") $typed.Value))
        Send-Keys "alt+f12"
    }

    Invoke-Step -Id "T26.4" -Title "A bookmark with a mnemonic, also after a restart" -Expect "Ctrl+1 comes back to line 3" -LimitSec 90 {
        Open-InApp $main
        Send-Keys "ctrl+g"
        Send-Text "3"
        Send-Keys "enter"
        Send-Keys "ctrl+shift+1"
        Send-Keys "ctrl+g"
        Send-Text "1"
        Send-Keys "enter"
        Send-Keys "ctrl+1"
        Wait-ScreenSettled -TimeoutSec 4 -What "the bookmark"
        Send-Keys "end"
        Send-Text " // VMONE"
        Send-Keys "ctrl+s"
        $first = Wait-GuestFile $main 'VMONE' 8
        Send-Keys "alt+2"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Bookmarks window"
        Add-Picture "bookmarks-with-mnemonic"
        Hold-For 2 -Reason "T26.4: the bookmark is saved"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        Open-InApp "$project\other.txt"
        Send-Keys "ctrl+1"
        Wait-ScreenSettled -TimeoutSec 5 -What "the bookmark after the restart"
        Send-Keys "end"
        Send-Text " // VMAGAIN"
        Send-Keys "ctrl+s"
        $again = Wait-GuestFile $main 'VMAGAIN' 8
        Set-Checks @(
            (New-Check "VMONE on line 3 of main.rs" ((& $lineOf $first.Value 'VMONE') -eq 3) $first.Value),
            (New-Check "VMAGAIN on line 3 after the restart" ((& $lineOf $again.Value 'VMAGAIN') -eq 3) $again.Value))
    }

    Invoke-Step -Id "T26.5" -Title "A patch from Local History" -Expect "Create Patch writes a patch that git can apply in reverse" -LimitSec 75 {
        $patch = "C:\vmtest\history.patch"
        [void](Invoke-GuestCode -Code "Remove-Item '$patch' -Force -ErrorAction SilentlyContinue" -InProcess)
        $file = "$project\other.txt"
        Open-InApp $file
        Send-Keys "ctrl+end"
        Send-Text "VMHISTORY "
        Send-Keys "ctrl+s"
        [void](Wait-GuestFile $file 'VMHISTORY' 8)
        Hold-For 2 -Reason "T26.5: the version is recorded"
        Invoke-Palette "local history: show history"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the versions"
        Add-Picture "local-history-with-search"
        Select-Named "Create Patch*"
        [void](Wait-Question "." 10)
        Send-Text $patch
        Send-Keys "enter"
        $made = Wait-Value "the patch file" { Get-GuestText $patch } { param($text) $text -match '@@' } 12
        $applies = Get-GuestGit $project "apply --check -R $patch 2>&1; `"exit=`$LASTEXITCODE`"; `$global:LASTEXITCODE = 0"
        Set-Checks @(
            (New-Check "a patch file" $made.Ok $made.Value),
            (New-Check "'git apply --check -R' succeeds" ($applies -match 'exit=0') $applies))
    }
}

# ---------------------------------------------------------------- T27, history and stashes

# base is pushed; one, two and three are not; base.txt has an uncommitted line.
function Get-HistoryFixture {
    param([string]$Project, [string]$Root, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Clear $Root -Script @'
$root = '__ROOT__'
New-Item -ItemType Directory -Force $root | Out-Null
Invoke-Git init -q --bare -b main "$root\origin.git"
Invoke-Git clone -q "$root\origin.git" .
Set-Identity
Invoke-Git checkout -q -B main
Set-File 'base.txt' "base`n"
Invoke-Git add -A
Invoke-Git commit -q -m base
Invoke-Git push -q -u origin main
foreach ($name in 'one', 'two', 'three') {
    Set-File "$name.txt" "$name`n"
    Invoke-Git add -A
    Invoke-Git commit -q -m $name
}
Set-File 'base.txt' "base`nuncommitted`n"
'@.Replace('__ROOT__', $Root)
}

# The log with this commit selected, and the keys on it. -File is opened first: from the
# editor alt+9 opens the log or focuses it, and from the log itself it would close it.
function Select-LogCommit {
    param([string]$Reference, [string]$File)
    Send-Keys "esc", "esc"
    Open-InApp $File
    Send-Keys "alt+9"
    Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the Git log"
    Send-Keys "ctrl+g"
    Wait-ScreenSettled -TimeoutSec 3 -What "a name is asked for"
    Send-Text $Reference
    Send-Keys "enter"
    Wait-ScreenSettled -TimeoutSec 4 -What "$Reference is selected"
}

function Invoke-HistoryGroup {
    $project = "$guestHome\Documents\Feather history"
    $root = "C:\vmtest\history"
    $editor = "$project\one.txt"
    $log = { (Get-GuestGit $project "log --format=%s") -replace '\r?\n', ' ' }
    $waitLog = { param($expected) Wait-Value "the log '$expected'" { & $log } { param($now) $now -eq $expected } 20 }
    $all = "three two one base"
    Start-PackageGroup

    Invoke-Step -Id "T27.0" -Title "Three commits that are not pushed" -Expect "the app opens the project" -LimitSec 100 -Setup {
        Start-PackageProject $project (Get-HistoryFixture $project $root $script:guestGit)
        Open-InApp "$project\one.txt"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T27.1" -Title "Edit a commit message, and undo it" -Expect "F2 rewrites 'one'; the edit of base.txt stays; Undo brings the log back" -LimitSec 80 {
        Select-LogCommit "HEAD~2" $editor
        Send-Keys "menu"
        Wait-ScreenSettled -TimeoutSec 4 -What "the menu of the commit"
        $menu = New-NameCheck @("Undo Commit*", "Edit Commit Message*", "Fixup*", "Squash Into*", "Drop Commit", "Interactively Rebase from Here*", "Push up to Here*") "the menu of a commit"
        Add-Picture "git-log-commit-menu"
        Send-Keys "esc"
        Send-Keys "f2"
        Wait-ScreenSettled -TimeoutSec 4 -What "the message"
        Add-Picture "git-log-edit-message"
        # The dialog holds the old message with the caret behind it.
        Send-Keys "ctrl+a"
        Send-Text "uno"
        Send-Keys "ctrl+enter"
        $renamed = & $waitLog "three two uno base"
        $kept = Get-GuestText "$project\base.txt"
        Select-Named "Undo"
        $undone = & $waitLog $all
        Set-Checks @($menu,
            (New-Check "the log 'three two uno base'" $renamed.Ok $renamed.Value),
            (New-Check "base.txt still edited" ($kept -match 'uncommitted') $kept),
            (New-Check "the log '$all' after Undo" $undone.Ok $undone.Value)) -Look "'Undo Commit' greyed for 'one'"
    }

    Invoke-Step -Id "T27.2" -Title "Drop a commit, and squash two" -Expect "Drop asks and removes two.txt; Squash makes one commit of two; Undo restores" -LimitSec 120 {
        Select-LogCommit "HEAD~1" $editor
        Send-Keys "menu"
        Select-Named "Drop Commit"
        $question = Wait-Question "two"
        if ($question.Asked) { Send-Answer "Drop" }
        $dropped = & $waitLog "three one base"
        $there = Test-GuestPath "$project\two.txt"
        Select-Named "Undo"
        [void](& $waitLog $all)
        Select-LogCommit "HEAD~2" $editor
        Send-Keys "shift+up"
        Send-Keys "menu"
        Select-Named "Squash Commits*"
        Wait-ScreenSettled -TimeoutSec 4 -What "the message of the squashed commit"
        Add-Picture "git-log-squash-dialog"
        Select-Named "Squash"
        $squashed = Wait-Value "three commits" { Get-GuestGit $project "rev-list --count HEAD" } { param($count) $count -eq "3" } 20
        Select-Named "Undo"
        $undone = & $waitLog $all
        Set-Checks @(
            (New-Check "a question that names 'two'" $question.Asked $question.Text),
            (New-Check "the log 'three one base' and no two.txt" ($dropped.Ok -and -not $there) "$($dropped.Value); two.txt there: $there"),
            (New-Check "three commits after Squash" $squashed.Ok "$($squashed.Value) commits"),
            (New-Check "the log '$all' after Undo" $undone.Ok $undone.Value))
    }

    Invoke-Step -Id "T27.3" -Title "Undo Commit puts the changes into a changelist" -Expect "'three' leaves the log and three.txt waits in the list 'Later'" -LimitSec 75 {
        Select-LogCommit "HEAD" $editor
        Send-Keys "menu"
        Select-Named "Undo Commit*"
        Wait-ScreenSettled -TimeoutSec 4 -What "the name of the changelist"
        Send-Keys "ctrl+a"
        Send-Text "Later"
        Add-Picture "git-log-undo-commit"
        Send-Keys "enter"
        $undone = & $waitLog "two one base"
        $status = Get-GuestGit $project "status --porcelain"
        $lists = Wait-GuestFile "$project\.idea\workspace.xml" '(?s)name="Later".*three\.txt' 10
        Select-Named "Undo"
        $back = & $waitLog $all
        Set-Checks @(
            (New-Check "the log 'two one base'" $undone.Ok $undone.Value),
            (New-Check "three.txt uncommitted" ($status -match 'three\.txt') $status),
            (New-Check "three.txt in the changelist 'Later'" $lists.Ok $lists.Value),
            (New-Check "the log '$all' after Undo" $back.Ok $back.Value))
    }

    Invoke-Step -Id "T27.4" -Title "Interactively rebase" -Expect "a dropped row leaves the log only after 'Start Rebasing'" -LimitSec 75 {
        Select-LogCommit "HEAD~2" $editor
        Send-Keys "menu"
        Select-Named "Interactively Rebase from Here*"
        Wait-ScreenSettled -TimeoutSec 5 -What "the rebase dialog"
        Send-Keys "home", "down", "alt+d"
        Add-Picture "git-rebase-dialog"
        $held = & $log
        Select-Named "Start Rebasing"
        $rebased = & $waitLog "three one base"
        $kept = Get-GuestText "$project\base.txt"
        $status = Get-GuestGit $project "status --porcelain"
        Set-Checks @(
            (New-Check "the log unchanged while the dialog is open" ($held -eq $all) $held),
            (New-Check "the log 'three one base'" $rebased.Ok $rebased.Value),
            (New-Check "base.txt still edited" ($kept -match 'uncommitted') $kept),
            (New-Check "only base.txt changed" (((@($status -split "`r?`n" | Where-Object { $_ -notmatch '^\?\? \.idea/$' }) -join "`n")) -match '^\s*M base\.txt$') $status))
    }

    Invoke-Step -Id "T27.5" -Title "Stash and pop in the Commit window" -Expect "Create Stash cleans the file, Pop brings it back" -LimitSec 75 {
        Open-InApp "$project\one.txt"
        Send-Keys "ctrl+k"
        Send-Keys "ctrl+3"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Stash tab"
        Add-Picture "stash-tab-empty"
        Invoke-Palette "git: stash changes"
        Send-Text "mine"
        Add-Picture "stash-dialog"
        Select-Named "Create Stash"
        $stashed = Wait-Value "a stash" { Get-GuestGit $project "stash list" } { param($list) $list -match 'mine' } 15
        $clean = Get-GuestText "$project\base.txt"
        Send-Keys "esc", "esc"
        Send-Keys "ctrl+k"
        Send-Keys "ctrl+3"
        Wait-ScreenSettled -TimeoutSec 4 -What "the stash is listed"
        Send-Keys "home"
        Add-Picture "stash-tab"
        Select-Named "Pop"
        $popped = Wait-GuestFile "$project\base.txt" 'uncommitted' 15
        $left = Get-GuestGit $project "stash list"
        Set-Checks @(
            (New-Check "a stash 'mine' and base.txt without the edit" ($stashed.Ok -and $clean -notmatch 'uncommitted') "$($stashed.Value); base.txt: $clean"),
            (New-Check "base.txt edited again after Pop" $popped.Ok $popped.Value),
            (New-Check "an empty stash list" (-not $left) $left))
        Send-Keys "ctrl+1"
    }
}

# ---------------------------------------------------------------- T28, welcome screen and window

function Invoke-FrameGroup {
    $project = "$guestHome\Documents\Feather frame"
    $new = "C:\vmtest\frame"
    Start-PackageGroup

    Invoke-Step -Id "T28.0" -Title "A project and a folder with a file of the user" -Expect "the app opens the project" -LimitSec 90 -Setup {
        $fixture = Get-Fixture -Project $project -Clear $new -GitFolder $script:guestGit -Files @{ "alpha.txt" = "alpha`n"; "beta.txt" = "beta`n" } -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm frame'
New-Item -ItemType Directory -Force '__NEW__\vm-taken' | Out-Null
[IO.File]::WriteAllText('__NEW__\vm-taken\main.py', 'mine')
'@.Replace('__NEW__', $new)
        Start-PackageProject $project $fixture
        Open-InApp "$project\alpha.txt"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T28.1" -Title "Close Project shows the welcome screen" -Expect "Projects, Customize and Learn; the project is listed and opens again" -LimitSec 75 {
        Invoke-Palette "workspace: close project"
        $welcome = New-NameCheck @("Projects", "Customize", "Learn", "New Project", "Open", "Clone Repository", "Project Actions") "the welcome screen"
        Add-Picture "welcome-projects"
        Select-Named "Customize"
        Add-Picture "welcome-customize"
        Select-Named "Learn"
        Add-Picture "welcome-learn"
        Select-Named "Projects"
        Select-Named "Project Actions"
        $actions = New-NameCheck @("Open in New Window", "Copy Path", "Show in Explorer", "Remove from Recent Projects") "the actions of a listed project"
        Add-Picture "welcome-project-actions"
        Send-Keys "esc"
        # The search field has the keyboard; its placeholder is no accessible name.
        Send-Text "Feather frame"
        Send-Keys "down", "enter"
        $back = Wait-Title "Feather frame" 20
        Set-Checks @($welcome, $actions, (New-Check "the project open again from the list" $back.Ok $back.Value)) -Look "no stripes and no status bar; the path and the branch main beside the project"
    }

    Invoke-Step -Id "T28.2" -Title "New Project" -Expect "an empty project with Git is made and opened" -LimitSec 60 {
        Invoke-Palette "feather project: new project"
        Send-Keys "ctrl+a"
        Send-Text "vm-empty"
        Send-Keys "tab", "ctrl+a"
        Send-Text $new
        $names = New-NameCheck @("Empty", "Rust", "Python", "Node.js", "Create") "New Project"
        Add-Picture "new-project-dialog"
        Select-Named "Create"
        $made = Wait-Value "the new repository" { Test-GuestPath "$new\vm-empty\.git" } { param($there) $there } 20
        $opened = Wait-Title "vm-empty" 20
        Set-Checks @($names,
            (New-Check "a .git folder in vm-empty" $made.Ok "there: $($made.Value)"),
            (New-Check "a window of vm-empty" $opened.Ok $opened.Value)) -Look "'Creates ...' and 'Runs: git init' in the dialog"
    }

    Invoke-Step -Id "T28.3" -Title "New Project into a folder with files" -Expect "it asks; Cancel leaves the folder as it was" -LimitSec 60 {
        $script:stepProject = ""
        $script:openProject = ""
        Start-Feather $project
        $script:stepProject = $project
        Invoke-Palette "feather project: new project"
        Send-Keys "ctrl+a"
        Send-Text "vm-taken"
        Send-Keys "tab", "ctrl+a"
        Send-Text $new
        Select-Named "Python"
        Select-Named "Create"
        $question = Wait-Question "not empty"
        Add-Picture "new-project-folder-not-empty"
        if ($question.Asked) { Send-Answer "Cancel" }
        $mine = Get-GuestText "$new\vm-taken\main.py"
        $venv = Test-GuestPath "$new\vm-taken\.venv"
        Set-Checks @(
            (New-Check "a question 'The folder is not empty'" $question.Asked $question.Text),
            (New-Check "main.py as before and no .venv" ($mine -ceq "mine" -and -not $venv) "main.py: $mine; .venv: $venv"))
        Send-Keys "esc"
    }

    Invoke-Step -Id "T28.4" -Title "Notifications and status bar widgets" -Expect "a notice is kept; an unticked widget stays away after a restart" -LimitSec 90 {
        Open-InApp "$project\alpha.txt"
        Invoke-Palette "feather merge: show conflicts"
        Hold-For 3 -Reason "T28.4: it says that there are no conflicts"
        Add-Picture "toast"
        Invoke-Palette "feather notifications: toggle focus"
        $kept = New-NameCheck @("Clear all", "Remove") "the Notifications window"
        Add-Picture "notifications-window"
        Select-Named "Clear all"
        $cleared = -not (Invoke-NamedControl "Remove" -NoClick -TimeoutSec 2)
        Invoke-Palette "feather notifications: toggle focus"
        Open-InApp "$project\alpha.txt"
        $encoding = Invoke-NamedControl "UTF-8" -NoClick
        Invoke-Palette "feather status bar: choose widgets"
        Add-Picture "status-bar-widgets"
        $widgets = @(Get-AppElements -Until "File Encoding" | ForEach-Object { $_.Name })
        $named = New-Check "no 'PanelButtons' in the menu of the widgets" (($widgets -contains "File Encoding") -and ($widgets -notcontains "PanelButtons")) ($widgets -join ', ')
        Select-Named "File Encoding"
        Send-Keys "esc"
        Hold-For 2 -Reason "T28.4: the choice is saved"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        Open-InApp "$project\alpha.txt"
        $hidden = -not (Invoke-NamedControl "UTF-8" -NoClick -TimeoutSec 3)
        Add-Picture "status-bar-without-encoding"
        # The choice is for every project: put it back.
        Invoke-Palette "feather status bar: choose widgets"
        Select-Named "File Encoding"
        Send-Keys "esc"
        Set-Checks @($kept, $named,
            (New-Check "no entry after 'Clear all'" $cleared "an entry is still there"),
            (New-Check "'UTF-8' in the status bar at first" $encoding "not found"),
            (New-Check "no 'UTF-8' after unticking and a restart" $hidden "it is there"))
    }

    Invoke-Step -Id "T28.5" -Title "Tool window header and navigation bar" -Expect "a header has Options and Hide; Alt+Home opens a file of the folder" -LimitSec 60 {
        Open-InApp "$project\alpha.txt"
        Send-Keys "alt+1"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Project window"
        $header = New-NameCheck @("Options", "Hide") "the header of the Project window"
        Add-Picture "tool-window-header"
        Select-Named "Hide"
        # The Notifications window at the right has a "Hide" of its own.
        $middle = (Show-GuestWindow -ProcessName $app.Process).Right / 2
        $hidden = -not @(Get-AppElements -Until "Hide" -TimeoutSec 2 | Where-Object { $_.Name -eq "Hide" -and $_.X -lt $middle }).Count
        Open-InApp "$project\alpha.txt"
        Send-Keys "alt+home"
        Wait-ScreenSettled -TimeoutSec 4 -What "the navigation bar"
        Add-Picture "navigation-bar"
        # Down opens the list of the folder on the open file, and the next one is beta.txt.
        Send-Keys "down", "down", "enter"
        $moved = Wait-Title "beta\.txt"
        Set-Checks @($header,
            (New-Check "no header left after Hide" $hidden "a 'Hide' button is still there"),
            (New-Check "beta.txt from the navigation bar" $moved.Ok $moved.Value))
    }
}

# ---------------------------------------------------------------- T29, debugger and breakpoints

function Invoke-DebugGroup {
    $project = "$guestHome\Documents\Feather debug"
    $main = "$project\main.js"
    $set = {
        param($line, $keys)
        Send-Keys "ctrl+g"
        Send-Text "$line"
        Send-Keys "enter"
        Send-Keys $keys
    }
    $dialog = {
        Send-Keys "ctrl+shift+f8"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Breakpoints dialog"
    }
    Start-PackageGroup

    Invoke-Step -Id "T29.0" -Title "A JavaScript file with a loop" -Expect "the app opens it" -LimitSec 90 -Setup {
        $code = "let count = 0`nfor (let i = 0; i < 9; i++) {`n  const step = 1`n  count += step`n  console.log(count)`n}`n"
        Start-PackageProject $project (Get-Fixture -Project $project -Files @{ "main.js" = $code })
        Open-InApp $main
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T29.1" -Title "Breakpoints and their dialog" -Expect "Ctrl+Shift+F8 opens 'Breakpoints' with the line breakpoint" -LimitSec 45 {
        & $set 4 "ctrl+f8"
        Add-Picture "breakpoint-in-gutter"
        & $dialog
        $names = New-NameCheck @("Jump to Source", "Done") "the Breakpoints dialog"
        Add-Picture "breakpoints-dialog"
        Set-Checks @($names) -Look "'Line Breakpoints' with main.js line 4"
        Select-Named "Done"
    }

    Invoke-Step -Id "T29.2" -Title "A condition, kept after a restart" -Expect "removing the breakpoint asks and names its condition, also after a restart" -LimitSec 90 {
        Open-InApp $main
        & $dialog
        Send-Keys "right"
        Send-Text "count > 3"
        Add-Picture "breakpoint-condition"
        Select-Named "Done"
        & $dialog
        Send-Keys "delete"
        $first = Wait-Question "condition"
        if ($first.Asked) { Send-Answer "Cancel" }
        Select-Named "Done"
        Hold-For 3 -Reason "T29.2: the breakpoints are saved"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        Open-InApp $main
        & $dialog
        Add-Picture "breakpoints-after-restart"
        Send-Keys "delete"
        $second = Wait-Question "condition"
        if ($second.Asked) { Send-Answer "Cancel" }
        Select-Named "Done"
        Set-Checks @(
            (New-Check "a question that names the condition" $first.Asked $first.Text),
            (New-Check "the same question after a restart" $second.Asked $second.Text))
    }

    # Muting all breakpoints needs a debug session, which this step does not have.
    Invoke-Step -Id "T29.3" -Title "A temporary and a disabled breakpoint" -Expect "both are drawn with their own marks" -LimitSec 45 {
        Open-InApp $main
        & $set 5 "ctrl+alt+shift+f8"
        Add-Picture "breakpoint-temporary"
        Send-Keys "ctrl+g"
        Send-Text "4"
        Send-Keys "enter"
        Invoke-Palette "editor: disable breakpoint"
        Add-Picture "breakpoint-disabled"
        Set-Verdict -Status note -Observed "read the pictures: the temporary breakpoint of line 5 has a mark unlike the one of line 4, and the disabled one of line 4 has another"
        Invoke-Palette "editor: enable breakpoint"
    }

    Invoke-Step -Id "T29.4" -Title "The Debug window, and a debug start" -Expect "Alt+5 opens it; without Node.js a start says that it was not found and where to get it" -LimitSec 150 {
        Open-InApp $main
        Send-Keys "alt+5"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Debug window"
        # "Start Debug Session" is the button of the header that a window with a session has.
        # The button that starts and the one that edits have other names in newer builds.
        $seen = @(Get-AppElements -Until "Edit *" | ForEach-Object { $_.Name })
        $names = New-Check "the Debug window without a session: a button that starts and one that edits" (
            ($seen -contains "Start Debug Session" -or $seen -contains "New Session") -and ($seen -like "Edit *")) ($seen -join ', ')
        Add-Picture "debug-window-empty"
        Open-InApp $main
        $mark = (Get-GuestText $app.Log).Length
        Send-Keys "shift+f9"
        # The guest has no Node.js, so the start is refused. A session that is still starting when
        # the next group begins would leave its errors to that group.
        $adapter = Wait-Value "the debug adapter" {
            $text = Get-GuestText $app.Log
            $text.Substring([math]::Min($mark, $text.Length))
        } { param($added) $added -match 'Node\.js was not found|Debug adapter has connected|debugger shutdown|(?i)failed to (start|download)' } 90
        Wait-ScreenSettled -TimeoutSec 20 -QuietMs 3000 -What "the debug session has come to rest"
        Add-Picture "debug-start"
        Send-Keys "ctrl+f2"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the debug session is stopped"
        $alive = @(Get-AppWindows).Count -ge 1
        Set-Checks @($names, (New-Check "the app still open" $alive "no window"),
            (New-Check "'Node.js was not found. Install it from https://nodejs.org'" ($adapter.Value -match 'Node\.js was not found\. Install it from https://nodejs\.org') $adapter.Value)) -Look "the same sentence on the screen"
    }
}

# ---------------------------------------------------------------- T30, agent sessions

# Its rows are named "title, agent, state, age".
function Invoke-SessionPackageGroup {
    $project = "$guestHome\Documents\Feather sessions"
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $keys = '[{"context":"Workspace","bindings":{"ctrl-alt-shift-g":["agent::NewExternalAgentThread",{"agent":"made-up"}]}},{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
    $started = { @(Get-AgentLines | Where-Object { $_ -match ' in \{.*"method":"session/new"' }).Count }
    Start-PackageGroup

    Invoke-Step -Id "T30.0" -Title "The made-up agent and a repository" -Expect "the app opens it" -LimitSec 100 -Setup {
        [void](Invoke-GuestCode -Code "Remove-Item '$($script:agentFolder)' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$($script:agentFolder)' | Out-Null" -InProcess)
        Copy-ToGuest -Path (Join-Path $PSScriptRoot "made-up-agent.ps1") -GuestDirectory $script:agentFolder
        $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Clear "$guestHome\Documents\worktrees" -Files @{ "notes.md" = "# Notes`n" } -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm sessions'
'@
        Start-PackageProject $project $fixture -Keymap $keys
        Set-AgentSettings
        $script:agentLogStart = 0
        $script:agentLogStart = @(Get-AgentLines).Count
        Open-InApp "$project\notes.md"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T30.1" -Title "A session is a tab, and the list names it" -Expect "the list has the project and the session's row" -LimitSec 60 {
        Send-Keys "ctrl+alt+shift+g"
        [void](Wait-AgentLine ' out \{.*"result":\{"sessionId"' 30 "a new session of the made-up agent")
        Wait-ScreenSettled -TimeoutSec 4 -What "the session's tab takes text"
        Send-Text "work 1"
        Send-Keys "enter"
        [void](Wait-AgentLine ' out \{.*"stopReason":"end_turn"' 20 "the end of the turn")
        Add-Picture "session-tab"
        Show-SessionList
        $rows = New-NameCheck @("Project Feather sessions, branch main*", "*, made-up, *") "the list of sessions"
        Add-Picture "session-list"
        Set-Checks @($rows) -Look "the session as a tab of the editor area, with its header"
    }

    Invoke-Step -Id "T30.2" -Title "The lines changed since the session began" -Expect "'Review Code' counts three new lines" -LimitSec 45 {
        Show-SessionList
        Select-Named "*, made-up, *"
        Set-GuestFile "$project\made.txt" "1`n2`n3`n"
        $counted = Invoke-NamedControl "Review Code, 3 lines added, 0 removed" -NoClick -TimeoutSec 15
        Add-Picture "session-header-review"
        Set-Checks @(New-Check "'Review Code, 3 lines added, 0 removed'" $counted (@($script:seenNames | Where-Object { $_ -match 'Review' }) -join ', '))
    }

    Invoke-Step -Id "T30.3" -Title "Rename and pin from the list" -Expect "the row has the new name, under 'Pinned'" -LimitSec 90 {
        Show-SessionList
        Select-Named "*, made-up, *" -Button right
        Add-Picture "session-row-menu"
        Select-Named "Rename*"
        Send-Keys "ctrl+a"
        Send-Text "vm renamed"
        Send-Keys "enter"
        Show-SessionList
        $renamed = New-NameCheck @("vm renamed, made-up, *") "the list"
        Select-Named "vm renamed, made-up, *" -Button right
        Select-Named "Pin"
        Show-SessionList
        $pinned = New-NameCheck @("Pinned", "vm renamed, *") "the list"
        Add-Picture "session-pinned"
        Set-Checks @($renamed, $pinned)
    }

    Invoke-Step -Id "T30.4" -Title "New Session starts at once" -Expect "no dialog; the agent gets a second session" -LimitSec 45 {
        $before = & $started
        Show-SessionList
        Send-Keys "alt+insert"
        $second = Wait-Value "a second session at the agent" { & $started } { param($count) $count -gt $before } 25
        Wait-ScreenSettled -TimeoutSec 4 -What "the second tab"
        Add-Picture "session-second"
        Set-Checks @(New-Check "$($before + 1) sessions at the agent" $second.Ok "$($second.Value) sessions")
    }

    Invoke-Step -Id "T30.5" -Title "Archive and delete" -Expect "an archived session leaves the list, is shown under Archived, and Delete asks" -LimitSec 100 {
        Show-SessionList
        Select-Named "vm renamed, made-up, *" -Button right
        Select-Named "Archive"
        $gone = Test-SessionGone "vm renamed, *"
        Select-Named "View Options"
        Add-Picture "session-view-options"
        Select-Named "Archived"
        $archived = Invoke-NamedControl "vm renamed, made-up, archived, *" -NoClick
        $seen = $script:seenNames -join ', '
        Add-Picture "session-archived"
        $question = [pscustomobject]@{ Asked = $false; Text = "the row was not listed" }
        if ($archived) {
            Select-Named "vm renamed, *" -Button right
            Select-Named "Delete*"
            $question = Wait-Question "vm renamed"
            if ($question.Asked) { Send-Answer "Delete" }
        }
        $deleted = Test-SessionGone "vm renamed, *"
        Set-Checks @(
            (New-Check "no row after Archive" $gone "the row stayed"),
            (New-Check "the row under Archived" $archived $seen),
            (New-Check "a question before Delete" $question.Asked $question.Text),
            (New-Check "no row after Delete" $deleted "the row stayed"))
        Select-Named "View Options"
        Select-Named "Active"
    }

    Invoke-Step -Id "T30.6" -Title "A session in a worktree of its own" -Expect "a worktree and a branch are made, and the window stays on the project" -LimitSec 75 {
        Open-InApp "$project\notes.md"
        Invoke-Palette "feather sessions: new session in worktree"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the New Session dialog"
        if (-not (Invoke-NamedControl "made-up" -NoClick -TimeoutSec 3)) {
            Select-Named "Feather Agent"
            Select-Named "made-up"
        }
        # The dialog opens with the caret in "Task", which it needs.
        Send-Text "vm task in a worktree"
        Add-Picture "new-session-worktree-dialog"
        Select-Named "Start Session"
        $made = Wait-Value "a second worktree" { Get-GuestGit $project "worktree list" } { param($list) @($list -split "`r?`n").Count -eq 2 } 30
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the session's tab"
        $titles = @(Get-AppWindows) -join " / "
        Add-Picture "session-in-worktree"
        Set-Checks @(
            (New-Check "two worktrees" $made.Ok $made.Value),
            (New-Check "one window, still of Feather sessions" (@(Get-AppWindows).Count -eq 1 -and $titles -match 'Feather sessions') $titles))
    }

    # Also when the steps above were skipped: the other groups expect none of this.
    Stop-App
    $script:openProject = ""
    [void](Invoke-GuestCode -Code "Remove-Item '$keymap' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ================================================================ the second wave, T31 to T35

# A control's middle, or $null when the app gives no control of this name.
function Get-ControlPoint {
    param([string]$Name, [int]$TimeoutSec = 6)
    if (Invoke-NamedControl $Name -NoClick -TimeoutSec $TimeoutSec) { $script:namedPoint }
}

# ---------------------------------------------------------------- T31, the Run window, second wave

function Get-RunWaveFixture {
    param([string]$Project, [string]$Tools, [string]$Export)
    $lib = @(1..11 | ForEach-Object { "// line $_" }) + @("        assert_eq!(1, 2);", "// line 13")
    $configurations = @"
<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="RunManager" selected="Cargo Command.demo-run">
    <configuration default="true" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
      <later />
      <method v="2">
        <option name="ToolBeforeRunTask" enabled="true" actionId="Tool_A" />
      </method>
    </configuration>
    <configuration name="demo-run" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
      <option name="command" value="run" />
      <method v="2" />
    </configuration>
    <configuration name="demo-tests" type="CargoCommandRunConfiguration" factoryName="Cargo Command">
      <option name="command" value="test" />
      <method v="2" />
    </configuration>
  </component>
</project>
"@
    Get-Fixture -Project $Project -Clear $Tools, $Export -Files ([ordered]@{
            "Cargo.toml"                           = "[package]`nname = `"demo`"`nversion = `"0.1.0`"`nedition = `"2021`"`n"
            "src\lib.rs"                           = (($lib -join "`n") + "`n")
            "src\main.rs"                          = "fn main() {}`n"
            "readme.txt"                           = "run`n"
            ".idea\workspace.xml"                  = $configurations
            ".idea\runConfigurations\vm_exit3.xml" = (Get-ShellConfiguration "vm-exit3" "exit 3")
        }) -Script @'
$tools = '__TOOLS__'
New-Item -ItemType Directory -Force $tools, '__EXPORT__' | Out-Null
$command = '@"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0made-up-cargo.ps1" %*'
[IO.File]::WriteAllText("$tools\cargo.cmd", "$command`r`n")
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
if (@($path -split ';') -notcontains $tools) { [Environment]::SetEnvironmentVariable('Path', ("$path".TrimEnd(';') + ";$tools"), 'User') }
'@.Replace('__TOOLS__', $Tools).Replace('__EXPORT__', $Export)
}

# The RunManager's element of the configuration of this name, or of the template.
function Get-RunElement {
    param([string]$Text, [string]$Name)
    $document = [xml]$Text.TrimStart([char]0xFEFF)
    $all = @($document.project.component | Where-Object { $_.name -eq "RunManager" } | ForEach-Object { $_.configuration })
    if ($Name) { $all | Where-Object { $_.name -eq $Name } | Select-Object -First 1 }
    else { $all | Where-Object { $_.default -eq "true" } | Select-Object -First 1 }
}

function Invoke-RunWaveGroup {
    $project = "$guestHome\Documents\Feather results"
    $tools = "C:\vmtest\made-up-cargo-results"
    $export = "C:\vmtest\export"
    $cargoLog = "$tools\cargo.log"
    $readme = "$project\readme.txt"
    $workspace = "$project\.idea\workspace.xml"
    $calls = { param($pattern) @((Get-GuestText $cargoLog) -split "`r?`n" | Where-Object { $_ -match $pattern }).Count }
    $projectFiles = { "$(Invoke-GuestCode -InProcess -Code "Get-ChildItem -LiteralPath '$project' -Recurse -Force -File | Where-Object { `$_.Name -ne 'workspace.xml' } | ForEach-Object { `$_.FullName } | Sort-Object")".Trim() }
    $finished = { Wait-Value "the made-up cargo has ended" { Get-CommandCount 'made-up-cargo\.ps1' } { param($count) $count -eq 0 } 45 }
    Start-PackageGroup -Minutes 11

    Invoke-Step -Id "T31.0" -Title "A made-up cargo, three configurations and a template" -Expect "the app opens the project" -LimitSec 90 -Setup {
        $fixture = Get-RunWaveFixture $project $tools $export
        $script:guestExtraPath = $tools
        Start-PackageProject $project $fixture
        $run = "    Say '  --> src/lib.rs:3:1', 'see src/main.rs:1'`n    foreach (`$number in 1..200) { Say `"line `$number`"; Start-Sleep -Milliseconds 100 }"
        Set-GuestFile "$tools\made-up-cargo.ps1" (Get-CargoScript -Run $run)
        Open-InApp $readme
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T31.1" -Title "Modify options: a switch that changes one attribute" -Expect "Alt+M offers the options; only singleton=`"false`" is new in workspace.xml" -LimitSec 60 {
        $before = Get-GuestText $workspace
        Invoke-Palette "feather run: edit configurations"
        Send-Keys "alt+m"
        Wait-ScreenSettled -TimeoutSec 3 -What "Modify options"
        $names = New-NameCheck @("Environment variables", "Open run/debug tool window when started", "Allow multiple instances") "Modify options"
        Add-Picture "run-modify-options"
        Select-Named "Allow multiple instances"
        Select-Named "OK"
        $after = Wait-GuestFile $workspace 'singleton="false"' 10
        Set-Checks @($names,
            (New-Check "only singleton=`"false`" new in workspace.xml" (($after.Value -replace ' singleton="false"', '') -ceq $before) $after.Value))
    }

    Invoke-Step -Id "T31.2" -Title "A new configuration takes what the template holds" -Expect "'fresh' has <later /> and the template's step, and is no template" -LimitSec 60 {
        $template = (Get-RunElement (Get-GuestText $workspace) "").OuterXml
        Invoke-Palette "feather run: edit configurations"
        Select-Named "Add"
        # The first kind of the menu is Cargo; a click by name could take the list's group.
        Send-Keys "home", "enter"
        Wait-ScreenSettled -TimeoutSec 3 -What "the new configuration"
        Send-Keys "ctrl+a"
        Send-Text "fresh"
        Add-Picture "run-new-from-template"
        Select-Named "OK"
        $saved = Wait-GuestFile $workspace 'name="fresh"' 10
        $fresh = Get-RunElement $saved.Value "fresh"
        $kept = (Get-RunElement $saved.Value "").OuterXml
        Set-Checks @(
            (New-Check "a configuration 'fresh' with <later /> and Tool_A" ($fresh -and $fresh.OuterXml -match '<later' -and $fresh.OuterXml -match 'Tool_A' -and -not $fresh.default) "$($fresh.OuterXml)"),
            (New-Check "the template as before" ($kept -ceq $template) $kept))
    }

    Invoke-Step -Id "T31.3" -Title "The command line, the exit line and Stop" -Expect "the output begins with the command and ends with the exit code; no strip above it" -LimitSec 100 {
        Open-InApp $readme
        Start-Configuration "demo-run"
        $ran = Wait-Value "cargo run" { & $calls 'args=run' } { param($count) $count -ge 1 } 20
        $done = & $finished
        Wait-ScreenSettled -TimeoutSec 4 -What "the exit line"
        Add-Picture "run-exit-line"
        Start-Configuration "vm-exit3"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the script has ended"
        Add-Picture "run-exit-code-3"
        Open-InApp $readme
        Start-Configuration "demo-run"
        [void](Wait-Value "the second run" { & $calls 'args=run' } { param($count) $count -ge 2 } 20)
        Select-Named "Stop"
        $stopped = & $finished
        Add-Picture "run-stopped-line"
        Set-Checks @(
            (New-Check "cargo started with 'run'" $ran.Ok (Get-GuestText $cargoLog)),
            (New-Check "the program ended by itself" $done.Ok "$($done.Value) processes"),
            (New-Check "no program after Stop" $stopped.Ok "$($stopped.Value) processes")) -Look "'cargo run' in gray first and 'Process finished with exit code 0' last; a red last line for exit 3; 'Stopped' after Stop; no 'Command:' and no 'finished successfully'"
    }

    Invoke-Step -Id "T31.4" -Title "Pause Output" -Expect "the lines stand still while it is on" -LimitSec 90 {
        Open-InApp $readme
        Start-Configuration "demo-run"
        [void](Wait-Value "the run" { Get-CommandCount 'made-up-cargo\.ps1' } { param($count) $count -ge 1 } 20)
        $button = Get-ControlPoint "Pause Output"
        if (-not $button) { throw "the run has no button 'Pause Output'" }
        Send-Click -X $button.X -Y $button.Y
        Wait-ScreenSettled -TimeoutSec 3 -What "the output is held"
        $held = Get-ScreenFrame
        $moved = Wait-ScreenChange -TimeoutSec 3 -Since $held -What "the held output moves" -PassThru
        $running = Get-CommandCount 'made-up-cargo\.ps1'
        Add-Picture "run-output-paused"
        # The second press is at the same place, also when the button is not given by name:
        # a run that stays held would take the steps after this one with it.
        $given = [bool](Get-ControlPoint "Pause Output" 3)
        Send-Click -X $button.X -Y $button.Y
        $on = Wait-ScreenChange -TimeoutSec 6 -Since $held -What "the newest lines appear" -PassThru
        [void](& $finished)
        Set-Checks @(
            (New-Check "the program runs while the output is held" ($running -ge 1) "$running processes"),
            (New-Check "the screen stands still while paused" (-not $moved) "it changed"),
            (New-Check "the newest lines after the second press" $on "nothing changed"),
            (New-Check "'Pause Output' is still given to accessibility while the output is held" $given "not in the tree"))
    }

    Invoke-Step -Id "T31.5" -Title "Up and down the stack trace" -Expect "Ctrl+Alt+Down opens src\lib.rs line 3, then src\main.rs; Ctrl+Alt+Up goes back" -LimitSec 90 {
        Show-ToolWindow -Key "alt+4" -Marker "Pause Output"
        Send-Keys "ctrl+alt+down"
        $first = Wait-Title "lib\.rs" 10
        Add-Picture "run-stack-trace-first"
        Send-Keys "ctrl+alt+down"
        $second = Wait-Title "main\.rs" 10
        Send-Keys "ctrl+alt+up"
        $back = Wait-Title "lib\.rs" 10
        Open-InApp "$project\src\lib.rs"
        Send-Keys "end"
        Send-Text " VMTRACE"
        Send-Keys "ctrl+s"
        $marked = Wait-GuestFile "$project\src\lib.rs" 'VMTRACE' 8
        $line = @($marked.Value -split "`r?`n")[2]
        Set-Checks @(
            (New-Check "src\lib.rs from the first press" $first.Ok $first.Value),
            (New-Check "src\main.rs from the second: the keyboard stayed in the output" $second.Ok $second.Value),
            (New-Check "src\lib.rs again after Ctrl+Alt+Up" $back.Ok $back.Value),
            (New-Check "the caret on line 3 of lib.rs" ($line -cmatch 'VMTRACE') $marked.Value))
    }

    Invoke-Step -Id "T31.6" -Title "Split the run tabs and put them together" -Expect "two groups side by side, each run stays in its group; Unsplit makes one" -LimitSec 100 {
        Open-InApp $readme
        Start-Configuration "demo-tests"
        [void](Wait-Value "cargo test" { & $calls 'args=test' } { param($count) $count -ge 1 } 20)
        Show-ToolWindow -Key "alt+4" -Marker "Pause Output"
        Invoke-Palette "pane: split right"
        Add-Picture "run-split"
        Start-Configuration "demo-tests"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the run in its group"
        Add-Picture "run-split-rerun"
        Show-ToolWindow -Key "alt+4" -Marker "Rerun"
        Invoke-Palette "feather run window: unsplit"
        Add-Picture "run-unsplit"
        Set-Verdict -Status note -Observed "read the pictures: two groups side by side, the same two groups after the second run, then one group with two tabs"
    }

    $script:filesBefore = ""
    Invoke-Step -Id "T31.7" -Title "Sort, and export the results" -Expect "Sort by Duration is off without times; XML, HTML and Text files with the failed test" -LimitSec 120 {
        $script:filesBefore = & $projectFiles
        Open-InApp $readme
        Start-Configuration "demo-tests"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the test results"
        Select-Named "Sort"
        $sort = New-NameCheck @("Sort Alphabetically", "Sort by Duration") "the Sort menu"
        Add-Picture "test-sort-menu"
        Send-Keys "esc"
        $written = @()
        foreach ($kind in "XML", "HTML", "Text") {
            $file = "$export\results.$(@{ XML = 'xml'; HTML = 'html'; Text = 'txt' }[$kind])"
            Select-Named "Export Test Results"
            Select-Named "Export as $kind*"
            [void](Wait-Question "." 10)
            Send-Keys "ctrl+a"
            Send-Text $file
            Send-Keys "enter"
            $there = Wait-GuestFile $file 'fails' 12
            $written += New-Check "$file with the failed test" $there.Ok $there.Value
        }
        Set-Checks (@($sort) + $written) -Look "'Sort by Duration' greyed, with 'The test runner gave no times'"
    }

    Invoke-Step -Id "T31.8" -Title "Test history and Import" -Expect "an earlier run opens; the exported XML is imported; a file with a DTD is refused" -LimitSec 100 {
        Show-ToolWindow -Key "alt+4" -Marker "Test History"
        Select-Named "Test History"
        Add-Picture "test-history"
        $listed = Get-ControlPoint "demo-tests *"
        if ($listed) { Select-Named "demo-tests *" }
        Add-Picture "test-history-opened"
        $imports = {
            param($file)
            Show-ToolWindow -Key "alt+4" -Marker "Test History"
            Select-Named "Test History"
            Select-Named "Import Tests from File*"
            [void](Wait-Question "." 10)
            Send-Keys "ctrl+a"
            Send-Text $file
            Send-Keys "enter"
            Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the import"
            # A file window that stays with its complaint would take the keys of what follows.
            if ((Wait-Question "not found" 2).Asked) {
                Add-Picture "test-import-window-stays"
                Send-Keys "enter", "esc"
            }
        }
        $exported = Test-GuestPath "$export\results.xml"
        if ($exported) {
            & $imports "$export\results.xml"
            Add-Picture "test-imported"
        }
        Set-GuestFile "$export\dtd.xml" "<!DOCTYPE a [<!ENTITY b `"c`">]><testsuites/>"
        & $imports "$export\dtd.xml"
        Add-Picture "test-import-refused"
        $files = & $projectFiles
        Set-Checks @(
            (New-Check "an earlier run of demo-tests in the history" ([bool]$listed) "none listed"),
            (New-Check "an exported results.xml to import (T31.7 writes it)" $exported "not there: the import was not tried"),
            (New-Check "no new file in the project folder" ($files -eq $script:filesBefore) $files)) -Look "a tab 'Run of ...' with Rerun off; a tab 'Imported from results.xml'; a notice and no tab for dtd.xml"
        $script:guestExtraPath = ""
    }
}

# ---------------------------------------------------------------- T32, database tools, second wave

function New-WaveDatabase {
    param([Parameter(Mandatory)][string]$Python, [Parameter(Mandatory)][string]$Path)
    $code = @'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute('CREATE TABLE customers(id INTEGER PRIMARY KEY, name TEXT, note TEXT)')
db.executemany('INSERT INTO customers(name) VALUES (?)', [('Anna',), ('Bob',), ('Cleo',)])
db.execute('CREATE TABLE orders(id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id))')
db.execute('INSERT INTO orders VALUES (1, 1)')
db.execute("CREATE TABLE picky(id INTEGER, name TEXT CHECK (name <> 'Cleo'))")
db.execute('CREATE VIEW names AS SELECT name FROM customers')
db.commit()
db.close()
'@
    Remove-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    $said = & $Python -I -c $code $Path 2>&1
    if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; throw "Python did not make the database: $said" }
}

# Another program changes the guest's database: the guest has no Python, so the host changes
# a copy and writes its bytes into the same file.
function Set-GuestRows {
    param([Parameter(Mandatory)][string]$Sql)
    [void](Get-GuestRows "SELECT 1")
    $copy = Join-Path $logs "database\read.db"
    $code = "import sqlite3, sys; db = sqlite3.connect(sys.argv[1]); db.execute(sys.argv[2]); db.commit(); db.close()"
    $said = & $script:python -I -c $code $copy $Sql 2>&1
    if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; throw "Python did not change the database: $said" }
    $write = @'
$bytes = [Convert]::FromBase64String('__DATA__')
$file = [IO.File]::Open('__TO__', 'Open', 'Write', 'ReadWrite, Delete')
try { $file.SetLength($bytes.Length); $file.Write($bytes, 0, $bytes.Length) } finally { $file.Dispose() }
'written'
'@.Replace('__DATA__', [Convert]::ToBase64String([IO.File]::ReadAllBytes($copy))).Replace('__TO__', $script:guestDatabase)
    $output = Invoke-GuestCode -Code $write
    if ($output -notmatch '(?m)^written') { throw "the guest's database was not written: $output" }
}

# The Database window with the entry of this name selected by its speed search.
function Select-DatabaseEntry {
    param([string]$Name)
    # The action closes the window when it has the keyboard already: go to the editor first.
    # The speed search of the last time is still there, and the letters would be added to it.
    # Escape clears it, and without one leaves the window, so go there once more.
    foreach ($attempt in 1..2) {
        Open-InApp "$project\readme.txt"
        Show-DatabaseWindow
        if ($attempt -eq 1) { Send-Keys "esc" }
    }
    # A data source that was edited is closed again: open it, or the search finds nothing below it.
    Send-Keys "home", "right"
    Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1000 -What "the data source is open"
    Send-Keys "home"
    Send-Typing $Name
    Wait-ScreenSettled -TimeoutSec 3 -What "'$Name' is selected"
}

function Invoke-DataWaveGroup {
    $project = "$guestHome\Documents\Feather tables"
    Start-PackageGroup -Minutes 10
    $script:guestDatabase = "$project\data\shop.db"
    $count = { param($table) Get-GuestRows "SELECT count(*) FROM sqlite_master WHERE name='$table'" }
    $firstCell = {
        Send-Keys "esc"
        Wait-ScreenSettled -TimeoutSec 3 -What "Escape in the table"
        # The language of the status bar is there for a text file, not for a table.
        if (Get-ControlPoint "Language: Plain Text" 2) {
            $script:escapeLeftTable = $true
            Add-Picture "database-escape-left-the-table"
            Send-Keys "alt+right"
            Wait-ScreenSettled -TimeoutSec 3 -What "the table's tab again"
        }
        Send-Keys "ctrl+home", "right", "ctrl+c"
        Get-GuestClipboard
    }

    Invoke-Step -Id "T32.0" -Title "A project with a database of three tables and a view" -Expect "the app opens it and the schema is read" -LimitSec 100 -Setup {
        $script:python = Find-Python
        if (-not $script:python) { throw "the host has no Python with sqlite3 to make the database and to read it back" }
        $folder = Join-Path $logs "database"
        New-Item -ItemType Directory -Force $folder | Out-Null
        $seed = Join-Path $folder "shop.db"
        New-WaveDatabase -Python $script:python -Path $seed
        Start-PackageProject $project (Get-DataFixture $project)
        Copy-ToGuest -Path $seed -GuestDirectory "$project\data"
        Open-InApp "$project\readme.txt"
        Show-DatabaseWindow
        Send-Keys "home", "right"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the schema is read"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T32.1" -Title "View Options of the tree" -Expect "without Schema Objects the tables stand under main" -LimitSec 60 {
        Open-InApp "$project\readme.txt"
        Show-DatabaseWindow
        Select-Named "View Options"
        $names = New-NameCheck @("Schema Objects", "Empty Groups", "Views") "View Options"
        Select-Named "Schema Objects"
        Add-Picture "database-no-groups"
        Select-Named "View Options"
        Select-Named "Schema Objects"
        Add-Picture "database-grouped"
        Set-Checks @($names) -Look "no 'tables' and no 'views' folder in the first picture, both in the second"
    }

    Invoke-Step -Id "T32.2" -Title "Update every 5 seconds" -Expect "a change of another program shows by itself; an added row stops that" -LimitSec 120 {
        Select-DatabaseEntry "customers"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the rows of customers"
        Select-Named "Update: Off"
        Select-Named "5 s"
        $label = New-NameCheck @("Update: 5 s") "the toolbar of the table"
        $script:escapeLeftTable = $false
        Set-GuestRows "UPDATE customers SET name='vm-outside' WHERE id=1"
        Hold-For 9 -Reason "T32.2: more than one interval"
        $seen = & $firstCell
        Add-Picture "database-updated"
        Send-Keys "alt+insert"
        Set-GuestRows "UPDATE customers SET name='vm-second' WHERE id=1"
        Hold-For 9 -Reason "T32.2: an update would have dropped the added row by now"
        $held = & $firstCell
        Add-Picture "database-update-with-added-row"
        Select-Named "Revert"
        Hold-For 9 -Reason "T32.2: the update goes on after Revert"
        $reverted = & $firstCell
        Set-Checks @($label,
            (New-Check "'vm-outside' within 9 s" ($seen -eq "vm-outside") $seen),
            (New-Check "the old value while a row is added" ($held -eq "vm-outside") $held),
            (New-Check "'vm-second' after Revert" ($reverted -eq "vm-second") $reverted),
            (New-Check "Escape in the table keeps its tab" (-not $script:escapeLeftTable) "a text file came in front")) -Look "the added row is still there in the second picture"
    }

    Invoke-Step -Id "T32.3" -Title "A console: Explain Analyse and Parameters" -Expect "SQLite has no Explain Analyse; a parameter is remembered" -LimitSec 90 {
        Select-DatabaseEntry "shop"
        Send-Keys "ctrl+shift+f10"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the console"
        Send-Keys "ctrl+a"
        Send-Text "SELECT * FROM customers WHERE id = :id;"
        $names = New-NameCheck @("Explain Analyse", "Explain Plan", "Parameters") "the toolbar of the console"
        $analyse = Get-ControlPoint "Explain Analyse"
        if ($analyse) {
            Move-Pointer -X $analyse.X -Y $analyse.Y
            Hold-For 2 -Reason "T32.3: the tooltip appears"
        }
        Add-Picture "database-explain-analyse-off"
        Select-Named "Parameters"
        Send-Text "2"
        Select-Named "OK"
        Add-Picture "database-parameters-set"
        Send-Keys "ctrl+enter"
        Wait-ScreenSettled -TimeoutSec 5 -What "the parameters are asked"
        Add-Picture "database-parameters-asked"
        Send-Keys "esc"
        Set-Checks @($names) -Look "Explain Analyse greyed with 'SQLite has no Explain Analyse'; nothing run after OK; 2 in the dialog after Ctrl+Enter"
    }

    Invoke-Step -Id "T32.4" -Title "Copy a table, after its preview" -Expect "Preview writes nothing; Copy makes customers_copy with 3 rows" -LimitSec 100 {
        Select-DatabaseEntry "customers"
        Send-Keys "menu"
        Select-Named "Copy Table to*"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Copy Table dialog"
        $names = New-NameCheck @("Preview", "Copy", "Cancel") "Copy Table"
        Select-Named "Preview"
        Wait-ScreenSettled -TimeoutSec 5 -What "the statements"
        Add-Picture "database-copy-preview"
        $previewed = & $count "customers_copy"
        Select-Named "Copy"
        $copied = Wait-Value "the copy" { & $count "customers_copy" } { param($found) $found -eq "1" } 15
        $rows = if ($copied.Ok) { Get-GuestRows "SELECT count(*) FROM customers_copy" } else { "no table" }
        Add-Picture "database-copy-done"
        Set-Checks @($names,
            (New-Check "no customers_copy after Preview" ($previewed -eq "0") $previewed),
            (New-Check "3 rows in customers_copy" ($rows -eq "3") $rows)) -Look "CREATE TABLE, INSERT INTO and DROP TABLE as a comment; the notice '3 rows were copied'"
    }

    Invoke-Step -Id "T32.5" -Title "A copy that cannot be whole copies nothing" -Expect "picky refuses Cleo and stays empty" -LimitSec 100 {
        Select-DatabaseEntry "customers"
        Send-Keys "menu"
        Select-Named "Copy Table to*"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Copy Table dialog"
        Send-Keys "ctrl+a"
        Send-Text "picky"
        Select-Named "Preview"
        Wait-ScreenSettled -TimeoutSec 5 -What "the statements"
        Add-Picture "database-copy-into-picky"
        Select-Named "Copy"
        Hold-For 4 -Reason "T32.5: a copy that happened would be done by now"
        $rows = Get-GuestRows "SELECT count(*) FROM picky"
        Add-Picture "database-copy-refused"
        Send-Keys "esc"
        Set-Checks @(New-Check "no row in picky" ($rows -eq "0") "$rows rows") -Look "'Not copied: note' in the preview, then 'Nothing was copied. Row 3: ...'"
    }

    Invoke-Step -Id "T32.6" -Title "A read-only data source takes no copy" -Expect "Preview says why, and no table is made" -LimitSec 120 {
        $readOnly = {
            Select-DatabaseEntry "shop"
            Send-Keys "shift+enter"
            Wait-ScreenSettled -TimeoutSec 5 -What "the data source dialog"
            # "Read-only" is on the second tab. Tool window headers have an "Options" of
            # their own, so take the one beside "General".
            $general = Get-ControlPoint "General"
            $tab = @(Get-AppElements -Until "Options" | Where-Object { $_.Name -eq "Options" -and $general -and [math]::Abs($_.Y - $general.Y) -le 4 })[0]
            if (-not $tab) { throw "the data source dialog has no tab 'Options' beside 'General'" }
            Send-Click -X $tab.X -Y $tab.Y
            Wait-ScreenSettled -TimeoutSec 3 -What "the tab Options"
            # The switch has no accessible name: it stands at the right of the page, under the tabs.
            Select-NamedOrAt "Read-only" ($tab.X + 592) ($tab.Y + 43)
            Wait-ScreenSettled -TimeoutSec 3 -What "the switch"
            Add-Picture "database-options-read-only"
            Select-Named "OK"
        }
        & $readOnly
        # The changed data source connects again by itself.
        [void](Wait-Value "the tables are back" { [bool](Get-ControlPoint "customers" 2) } { param($there) $there } 15)
        Select-DatabaseEntry "customers"
        Send-Keys "menu"
        Select-Named "Copy Table to*"
        Wait-ScreenSettled -TimeoutSec 4 -What "the Copy Table dialog"
        Send-Keys "ctrl+a"
        Send-Text "vm_refused"
        Select-Named "Preview"
        Wait-ScreenSettled -TimeoutSec 5 -What "the refusal"
        Add-Picture "database-copy-read-only"
        if (Get-ControlPoint "Copy" 2) { Select-Named "Copy" }
        Hold-For 3 -Reason "T32.6: a copy that happened would be done by now"
        $made = & $count "vm_refused"
        Send-Keys "esc"
        & $readOnly
        Set-Checks @(New-Check "no table vm_refused" ($made -eq "0") $made) -Look "'This data source is read-only.'"
    }

    Invoke-Step -Id "T32.7" -Title "Diagrams of a schema and of one table" -Expect "Ctrl+S writes the boxes of the tables, without the view" -LimitSec 150 {
        $saveAs = {
            param($file)
            Send-Keys "ctrl+s"
            [void](Wait-Question "." 10)
            Send-Keys "ctrl+a"
            Send-Text $file
            Send-Keys "enter"
            (Wait-GuestFile $file '</svg>' 12).Value
        }
        Select-DatabaseEntry "main"
        Send-Keys "ctrl+alt+shift+u"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the diagram"
        Add-Picture "database-diagram"
        Send-Keys "tab", "right", "right", "down"
        Send-Keys "ctrl+equal", "ctrl+equal"
        Add-Picture "database-diagram-moved-and-zoomed"
        $all = & $saveAs "$project\shop.svg"
        Select-DatabaseEntry "orders"
        Send-Keys "ctrl+alt+shift+u"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the diagram of orders"
        Add-Picture "database-diagram-of-orders"
        $one = & $saveAs "$project\orders.svg"
        Set-Checks @(
            (New-Check "customers, orders and picky in shop.svg, and not the view" ($all -match '>customers<' -and $all -match '>orders<' -and $all -match '>picky<' -and $all -notmatch '>names<') $all),
            (New-Check "orders and customers in orders.svg, without picky" ($one -match '>orders<' -and $one -match '>customers<' -and $one -notmatch '>picky<') $one)) -Look "a line from orders to customers with the arrow at customers; the diagram opens whole, at most 100%, and two zoom steps make it larger"
    }
}

# ---------------------------------------------------------------- T33, terminal completion and OpenAPI

function Get-CompletionFixture {
    param([string]$Project, [string]$GitFolder = "")
    $api = "openapi: 3.0.0`ninfo:`n  title: Made up`n  version: '1'`nservers:`n  - url: http://localhost:8765`npaths:`n  /items:`n    get:`n      responses:`n        '200':`n          description: ok`n    post:`n      responses:`n        '201':`n          description: made`n"
    Get-Fixture -Project $Project -GitFolder $GitFolder -Files ([ordered]@{
            "src\main.rs"       = "fn main() {}`n"
            "My Files\kept.txt" = "kept`n"
            "settings.toml"     = "[made]`nup = true`n"
            "api.yaml"          = $api
        }) -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm completion'
Invoke-Git branch feature/a
Set-File 'new.txt' "new`n"
'@
}

function Invoke-CompletionGroup {
    $project = "$guestHome\Documents\Feather completion"
    $api = "$project\api.yaml"
    $profileFile = "$guestHome\Documents\WindowsPowerShell\Microsoft.PowerShell_profile.ps1"
    $policy = {
        param($value)
        $code = @'
$key = 'HKCU:\SOFTWARE\Microsoft\PowerShell\1\ShellIds\Microsoft.PowerShell'
if (-not (Test-Path $key)) { New-Item $key -Force | Out-Null }
if ('__VALUE__') { Set-ItemProperty $key ExecutionPolicy '__VALUE__' }
else { Remove-ItemProperty $key ExecutionPolicy -ErrorAction SilentlyContinue }
'set'
'@.Replace('__VALUE__', $value)
        [void](Invoke-GuestCode -Code $code -InProcess)
    }
    # The button of the list's footer is there while the list is open.
    $isOpen = { [bool](Get-ControlPoint "Command Completion Settings" 3) }
    $newTerminal = {
        # The key of the button's tooltip, when the button is not given by name.
        if (Get-ControlPoint "New Terminal" 3) { Select-Named "New Terminal" } else { Send-Keys "ctrl+shift+t" }
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 3 -QuietMs 1500 -What "the new shell"
    }
    Start-PackageGroup -Minutes 10

    Invoke-Step -Id "T33.0" -Title "A repository, an API file and a PowerShell profile" -Expect "the app opens the project" -LimitSec 90 -Setup {
        & $policy "RemoteSigned"
        Set-GuestFile $profileFile "function prompt { `"me> `" }`r`nSet-Alias gg git`r`n"
        Start-PackageProject $project (Get-CompletionFixture $project $script:guestGit)
        Open-InApp "$project\settings.toml"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T33.1" -Title "The shell with its profile, and a list of Git commands" -Expect "the alias works; the list opens and Enter takes an entry without running it" -LimitSec 90 {
        Send-Keys "alt+f12"
        Wait-ScreenSettled -TimeoutSec 12 -MinSec 4 -QuietMs 1500 -What "the shell"
        Send-Text "gg --version > C:\vmtest\gg.txt"
        Send-Keys "enter"
        $alias = Wait-Value "the version of git" { Get-GuestText "C:\vmtest\gg.txt" } { param($text) ($text -replace "`0", "") -match 'git version' } 12
        Add-Picture "terminal-profile-prompt"
        Send-Text "git st"
        $opened = & $isOpen
        Add-Picture "terminal-completion-git"
        Send-Keys "down", "enter"
        $closed = -not (& $isOpen)
        Add-Picture "terminal-completion-taken"
        Send-Keys "enter"
        Set-Checks @(
            (New-Check "'gg --version' answered" $alias.Ok $alias.Value),
            (New-Check "a list for 'git st'" $opened "no list"),
            (New-Check "no list after Enter" $closed "the list stayed")) -Look "the prompt 'me>', no ']133' and no '-NoExit' in the tab's name; 'stash' and 'status' with descriptions; 'git status' on the line, not run"
    }

    Invoke-Step -Id "T33.2" -Title "A branch with Tab, a folder and 'git add .'" -Expect "the branch is switched, the file is made in 'My Files', the file is staged" -LimitSec 100 {
        Send-Text "git switch f"
        Send-Keys "tab", "enter"
        $branch = Wait-Value "feature/a" { Get-GuestGit $project "branch --show-current" } { param($name) $name -eq "feature/a" } 12
        Send-Text "cd my"
        Send-Keys "enter"
        Add-Picture "terminal-completion-folder"
        Send-Keys "enter"
        Send-Text "New-Item mark.txt"
        Send-Keys "enter"
        $inside = Wait-Value "mark.txt in My Files" { Test-GuestPath "$project\My Files\mark.txt" } { param($there) $there } 12
        Send-Text "cd .."
        Send-Keys "enter"
        Send-Text "git add ."
        Send-Keys "enter"
        $staged = Wait-Value "new.txt is staged" { Get-GuestGit $project "diff --cached --name-only" } { param($names) $names -match 'new\.txt' } 12
        Set-Checks @(
            (New-Check "the branch feature/a" $branch.Ok $branch.Value),
            (New-Check "mark.txt in 'My Files'" $inside.Ok "there: $($inside.Value)"),
            (New-Check "new.txt staged by 'git add .'" $staged.Ok $staged.Value))
    }

    Invoke-Step -Id "T33.3" -Title "Escape, a password and the restricted policy" -Expect "a command with a password is not offered; a Restricted policy still has lists" -LimitSec 100 {
        Send-Text "tool --password abc"
        Send-Keys "enter"
        Send-Text "tool"
        Add-Picture "terminal-completion-password"
        Send-Keys "esc", "esc"
        & $policy "Restricted"
        & $newTerminal
        Send-Text "git st"
        $opened = & $isOpen
        Add-Picture "terminal-completion-restricted"
        Send-Keys "esc", "esc"
        & $policy "RemoteSigned"
        Set-Checks @(New-Check "a list under a Restricted policy" $opened "no list") -Look "'tool --password abc' is not offered; in the new tab PowerShell's own refusal of the profile, and no error that names a script of the app"
    }

    Invoke-Step -Id "T33.4" -Title "No list in Command Prompt, and none when it is off" -Expect "no list in either" -LimitSec 100 {
        Select-Named "New Predefined Session"
        Select-Named "Command Prompt"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1500 -What "cmd"
        Send-Text "git st"
        $inCmd = & $isOpen
        Add-Picture "terminal-cmd-no-list"
        Send-Keys "esc"
        Set-GuestSettings @{ terminal = @{ completion = $false } }
        Hold-For 3 -Reason "T33.4: the setting is read"
        & $newTerminal
        Send-Text "git st"
        $off = & $isOpen
        Add-Picture "terminal-completion-off"
        Send-Keys "esc"
        Set-GuestSettings
        Set-Checks @(
            (New-Check "no list in Command Prompt" (-not $inCmd) "a list opened"),
            (New-Check "no list with terminal.completion false" (-not $off) "a list opened"))
        Send-Keys "alt+f12"
    }

    Invoke-Step -Id "T33.5" -Title "Icons of an OpenAPI file" -Expect "a mark writes its request; the mark of a removed operation goes" -LimitSec 90 {
        Open-InApp $api
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1500 -What "the marks"
        $get = [bool](Get-ControlPoint "Generate request in HTTP Client: GET /items")
        Add-Picture "openapi-marks"
        Select-Named "Generate request in HTTP Client: POST /items"
        $opened = Wait-Title "generated-requests\.http" 10
        Send-Keys "ctrl+s"
        $request = Wait-GuestFile "$guestHome\AppData\Local\FeatherCode\scratches\generated-requests.http" 'POST http://localhost:8765/items' 10
        Add-Picture "openapi-request"
        $without = (Get-GuestText $api) -replace '(?s)    get:.*?(?=    post:)', ''
        Set-GuestFile $api $without
        Open-InApp $api
        Hold-For 3 -Reason "T33.5: the file is read again"
        $gone = -not (Get-ControlPoint "Generate request in HTTP Client: GET /items" 3)
        Set-Checks @(
            (New-Check "a mark for GET /items" $get "no mark"),
            (New-Check "a tab generated-requests.http" $opened.Ok $opened.Value),
            (New-Check "POST http://localhost:8765/items in it" $request.Ok $request.Value),
            (New-Check "no mark for the removed operation" $gone "it stayed")) -Look "a green mark beside get and post. Not checked: Git Bash and PowerShell 7, which the guest does not have"
    }

    # Also when the steps above were skipped: the other groups expect none of this.
    Stop-App
    $script:openProject = ""
    & $policy ""
    [void](Invoke-GuestCode -Code "Remove-Item '$profileFile' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- T34, view modes of tool windows

# Chooses a view mode in the header of the tool window that has the keyboard.
function Set-ViewMode {
    param([string]$Mode)
    Select-Named "Options"
    Select-Named "View Mode"
    Select-Named $Mode
}

function Invoke-OverlayGroup {
    $project = "$guestHome\Documents\Feather overlay"
    $notes = "$project\notes.txt"
    # "Hide" is in the header at its right end, so it says where the window is.
    $header = { Get-ControlPoint "Hide" }
    $editor = { Get-ControlPoint "Editor" }
    Start-PackageGroup -Minutes 10

    Invoke-Step -Id "T34.0" -Title "A few text files" -Expect "the app opens the project" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-Fixture -Project $project -Files @{ "notes.txt" = "notes`n"; "other.txt" = "other`n" })
        Open-InApp $notes
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T34.1" -Title "Undock" -Expect "the menu has five modes; the window lies over the editor" -LimitSec 90 {
        Open-InApp $notes
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        $script:dock = Get-ControlPoint "Left dock"
        $script:stripe = @(Get-AppElements -Until "Project" | Where-Object { $_.Name -eq "Project" } | Sort-Object X)[0]
        $pinned = & $editor
        Select-Named "Options"
        Select-Named "View Mode"
        $modes = New-NameCheck @("Dock Pinned", "Dock Unpinned", "Undock", "Float", "Window") "View Mode"
        Add-Picture "view-mode-menu"
        Select-Named "Undock"
        $under = & $editor
        Add-Picture "tool-window-undocked"
        Set-Checks @($modes,
            (New-Check "the editor reaches under the window" ($pinned -and $under -and $under.X -lt $pinned.X - 50) "editor centre before $($pinned.X), after $($under.X)"))
    }

    Invoke-Step -Id "T34.2" -Title "Resize the undocked window, Escape, and leave it" -Expect "it widens alone; Escape keeps it; a click in the editor hides it" -LimitSec 120 {
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        if (-not $script:dock -or -not $script:stripe) { throw "the dock was not measured by the step before" }
        $edge = 2 * $script:dock.X - 2 * $script:stripe.X - 1
        $before = & $header
        $editorBefore = & $editor
        Send-Drag -FromX ($edge - 1) -FromY $script:dock.Y -ToX ($edge + 99) -ToY $script:dock.Y
        Wait-ScreenSettled -TimeoutSec 4 -What "the new width"
        $wide = & $header
        $editorAfter = & $editor
        Add-Picture "tool-window-undocked-wider"
        Select-Named "Options"
        Send-Keys "esc"
        Send-Keys "ctrl+shift+a"
        Send-Keys "esc"
        $kept = [bool](& $header)
        Send-Click -X $editorAfter.X -Y $editorAfter.Y
        Wait-ScreenSettled -TimeoutSec 4 -What "the click in the editor"
        # A window that is still there shows "Hide" only for the pointer, once the editor has the keyboard.
        Move-Pointer -X ($wide.X - 100) -Y $wide.Y
        Wait-ScreenSettled -TimeoutSec 3 -What "the pointer over the header's place"
        $hidden = -not (Get-ControlPoint "Hide" 3)
        Send-Keys "alt+1"
        Wait-ScreenSettled -TimeoutSec 4 -What "the window is back"
        $back = & $header
        Set-Checks @(
            (New-Check "about 100 px wider" ($wide -and $before -and [math]::Abs($wide.X - $before.X - 100) -le 30) "Hide at $($before.X), then $($wide.X)"),
            (New-Check "the editor does not move" ($editorAfter.X -eq $editorBefore.X) "$($editorBefore.X), then $($editorAfter.X)"),
            (New-Check "the window stays through Escape" $kept "gone"),
            (New-Check "the window hides for a click in the editor" $hidden "still there"),
            (New-Check "it comes back with its width" ($back -and $wide -and [math]::Abs($back.X - $wide.X) -le 4) "Hide at $($back.X)"))
    }

    Invoke-Step -Id "T34.3" -Title "Float: typing goes to the editor, the header moves the card" -Expect "the card stays beside typing and stays inside the window" -LimitSec 150 {
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        Set-ViewMode "Float"
        Add-Picture "tool-window-float"
        $card = & $header
        if (-not $card) { throw "the floating Project window has no 'Hide'" }
        # The first lines of the editor, above the card.
        Send-Click -X ($card.X - 300) -Y ($card.Y - 55)
        Send-Keys "ctrl+end"
        Send-Text "VMFLOAT"
        Send-Keys "ctrl+s"
        $typed = Wait-GuestFile $notes 'VMFLOAT' 10
        Add-Picture "tool-window-float-typed"
        # The header's buttons, "Hide" too, show for the pointer or while the window has the keyboard.
        Move-Pointer -X ($card.X - 150) -Y $card.Y
        Wait-ScreenSettled -TimeoutSec 3 -What "the header's buttons"
        $stays = [bool](& $header)
        $button = Get-ControlPoint "Select Opened File"
        if (-not $button) { throw "the header of the floating Project window has no 'Select Opened File'" }
        Send-Drag -FromX ($button.X - 25) -FromY $button.Y -ToX ($button.X + 125) -ToY ($button.Y + 80)
        Wait-ScreenSettled -TimeoutSec 4 -What "the card moved"
        $moved = & $header
        Add-Picture "tool-window-float-moved"
        if (-not $moved) { throw "the card was gone after the drag" }
        Move-Pointer -X ($moved.X - 150) -Y $moved.Y
        $button = Get-ControlPoint "Select Opened File"
        if (-not $button) { throw "the header of the moved Project window has no 'Select Opened File'" }
        Send-Drag -FromX ($button.X - 25) -FromY $button.Y -ToX 3000 -ToY 3000
        Wait-ScreenSettled -TimeoutSec 4 -What "the card at the edge"
        $corner = & $header
        $status = Get-ControlPoint "Status bar"
        $window = Show-GuestWindow -ProcessName $app.Process
        Add-Picture "tool-window-float-corner"
        Set-Checks @(
            (New-Check "VMFLOAT in the file while the card floats" $typed.Ok $typed.Value),
            (New-Check "the card stays beside the typing" $stays "gone"),
            (New-Check "the card follows its header" ($moved -and [math]::Abs($moved.X - $card.X - 150) -le 30 -and [math]::Abs($moved.Y - $card.Y - 80) -le 30) "Hide at $($card.X),$($card.Y), then $($moved.X),$($moved.Y)"),
            (New-Check "the card stays inside the window, above the status bar" ($corner -and $status -and $corner.X -lt $window.Right -and $corner.Y -lt $status.Y) "Hide at $($corner.X),$($corner.Y)")) -Look "round corners and a shadow"
    }

    Invoke-Step -Id "T34.4" -Title "Float is kept over a restart" -Expect "the same window, mode and place" -LimitSec 100 {
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        $before = & $header
        Hold-For 3 -Reason "T34.4: the layout is saved"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        $after = & $header
        Add-Picture "tool-window-float-after-restart"
        Set-Checks @(New-Check "the card at the same place" ($before -and $after -and [math]::Abs($after.X - $before.X) -le 4 -and [math]::Abs($after.Y - $before.Y) -le 4) "Hide at $($before.X),$($before.Y), then $($after.X),$($after.Y)")
    }

    Invoke-Step -Id "T34.5" -Title "Maximize Tool Window" -Expect "Ctrl+Shift+' fills the width and gives the old size back" -LimitSec 100 {
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        Set-ViewMode "Dock Pinned"
        $normal = & $header
        $window = Show-GuestWindow -ProcessName $app.Process
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        Send-Keys "ctrl+shift+quote"
        Wait-ScreenSettled -TimeoutSec 4 -What "the maximized window"
        $full = & $header
        Add-Picture "tool-window-maximized"
        Select-Named "Options"
        Select-Named "Resize"
        $restore = New-NameCheck @("Restore Tool Window Size") "the menu Resize"
        Send-Keys "esc", "esc"
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        Send-Keys "ctrl+shift+quote"
        Wait-ScreenSettled -TimeoutSec 4 -What "the old size"
        $again = & $header
        Set-Checks @($restore,
            (New-Check "the header at the right of the window" ($full -and $full.X -gt $window.Right * 0.8) "Hide at $($full.X) of $($window.Right)"),
            (New-Check "the width before after the second press" ($again -and $normal -and [math]::Abs($again.X - $normal.X) -le 4) "Hide at $($normal.X), then $($again.X)"))
    }

    # The mode is kept for every project: put it back, whatever the steps above did.
    try {
        Start-Feather $project
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        Set-ViewMode "Dock Pinned"
    } catch { Write-Host "T34: the Project window was not set back to Dock Pinned: $($_.Exception.Message)" }
}

# ---------------------------------------------------------------- T35, Git, second wave

# main: base and 'main changes' are pushed, one and two are not. side conflicts with main in
# x.txt (different words) and y.txt (the same word).
function Get-GitWaveFixture {
    param([string]$Project, [string]$Root, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Clear $Root -Script @'
$root = '__ROOT__'
New-Item -ItemType Directory -Force $root | Out-Null
Invoke-Git init -q --bare -b main "$root\origin.git"
Invoke-Git clone -q "$root\origin.git" .
Set-Identity
Invoke-Git checkout -q -B main
Set-File 'src\a.txt' "a`n"
Set-File 'src\b.txt' "b`n"
Set-File 'c.txt' (((1..20 | ForEach-Object { "line $_" }) -join "`n") + "`n")
Set-File 'x.txt' "one two three`n"
Set-File 'y.txt' "one`n"
Invoke-Git add -A
Invoke-Git commit -q -m base
Invoke-Git checkout -q -b side
Set-File 'x.txt' "one two THREE`n"
Set-File 'y.txt' "side`n"
Invoke-Git commit -q -am side
Invoke-Git checkout -q main
Set-File 'x.txt' "ONE two three`n"
Set-File 'y.txt' "main`n"
Invoke-Git commit -q -am 'main changes'
Invoke-Git push -q -u origin main
foreach ($name in 'one', 'two') {
    Set-File "$name.txt" "$name`n"
    Invoke-Git add -A
    Invoke-Git commit -q -m $name
}
Invoke-Git clone -q "$root\origin.git" "$root\other"
Set-Location -LiteralPath "$root\other"
Set-Identity
Set-Location -LiteralPath $project
'@.Replace('__ROOT__', $Root)
}

function Invoke-GitWaveGroup {
    $project = "$guestHome\Documents\Feather git wave"
    $root = "C:\vmtest\gitwave"
    $editor = "$project\y.txt"
    $status = { Get-GuestGit $project "status --porcelain" }
    $log = { (Get-GuestGit $project "log --format=%s") -replace '\r?\n', ',' }
    # Ctrl+T and its dialog, which "Do not ask again" leaves out.
    $update = {
        Open-InApp $editor
        Send-Keys "ctrl+t"
        Wait-ScreenSettled -TimeoutSec 5 -What "Update Project"
        if (Get-ControlPoint "OK" 4) { Select-Named "OK" }
    }
    Start-PackageGroup -Minutes 14

    Invoke-Step -Id "T35.0" -Title "A clone with two branches that conflict and two unpushed commits" -Expect "the app opens it" -LimitSec 100 -Setup {
        Start-PackageProject $project (Get-GitWaveFixture $project $root $script:guestGit)
        Set-GuestFile "$project\src\a.txt" "a changed`n"
        Set-GuestFile "$project\src\b.txt" "b changed`n"
        Set-GuestFile "$project\c.txt" "c changed`n"
        Set-GuestFile "$project\new.txt" "new`n"
        Open-InApp $editor
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T35.1" -Title "Several rows of the Commit window" -Expect "Rollback names the two marked files; both go into a second changelist" -LimitSec 100 {
        Show-CommitWindow -File $editor
        Send-Keys "alt+insert"
        Wait-ScreenSettled -TimeoutSec 4 -What "the name of the changelist"
        Send-Text "Later"
        Send-Keys "enter"
        Show-CommitWindow -File $editor
        # Changes, src, a.txt, b.txt, c.txt.
        Send-Keys "home", "down", "down", "shift+down"
        $before = & $status
        Send-Keys "ctrl+alt+z"
        $question = Wait-Question "a\.txt"
        Add-Picture "commit-rollback-two"
        if ($question.Asked) { Send-Answer "Cancel" }
        $after = & $status
        Send-Keys "alt+shift+m"
        Wait-ScreenSettled -TimeoutSec 4 -What "the changelists"
        Send-Keys "home", "enter"
        $moved = Wait-GuestFile "$project\.idea\workspace.xml" '(?s)name="Later"(?:(?!</list>).)*a\.txt(?:(?!</list>).)*b\.txt' 10
        Add-Picture "commit-two-moved"
        Set-Checks @(
            (New-Check "a question with a.txt and b.txt, without c.txt" ($question.Asked -and $question.Text -match 'b\.txt' -and $question.Text -notmatch 'c\.txt') $question.Text),
            (New-Check "nothing rolled back after Cancel" ($after -eq $before) $after),
            (New-Check "a.txt and b.txt in 'Later'" $moved.Ok $moved.Value))
    }

    Invoke-Step -Id "T35.2" -Title "Shelve, then take one folder back" -Expect "src comes back, c.txt stays on the shelf" -LimitSec 120 {
        Show-CommitWindow -File $editor
        # Both changelists: "Changes" with c.txt, and "Later" with src.
        Send-Keys "home", "space", "down", "down", "space"
        Send-Keys "ctrl+shift+h"
        $shelved = Wait-Value "a clean src" { & $status } { param($now) $now -notmatch 'src/|c\.txt' } 20
        Send-Keys "ctrl+2"
        Send-Keys "home", "right", "down"
        Add-Picture "shelf-entry-with-folder"
        Send-Keys "ctrl+alt+u"
        $back = Wait-Value "src is changed again" { & $status } { param($now) $now -match 'src/a\.txt' -and $now -match 'src/b\.txt' } 20
        Select-Named "View Options"
        Add-Picture "shelf-view-options"
        Select-Named "Already Unshelved"
        Add-Picture "shelf-already-unshelved"
        Send-Keys "ctrl+1"
        Set-Checks @(
            (New-Check "nothing left after Shelve Silently" $shelved.Ok $shelved.Value),
            (New-Check "a.txt and b.txt changed again, c.txt not" ($back.Ok -and $back.Value -notmatch 'c\.txt') $back.Value)) -Look "an entry with a and b under Already Unshelved, and one that holds only c"
    }

    Invoke-Step -Id "T35.3" -Title "Commit and Rebase of a fixup, and Undo" -Expect "one.txt goes into 'one', two.txt keeps its edit; Undo brings the fixup back" -LimitSec 150 {
        [void](Get-GuestGit $project "checkout -q -- src c.txt")
        Stop-App
        $script:openProject = ""
        Set-GuestFile "$project\one.txt" "one`nfixed`n"
        Set-GuestFile "$project\two.txt" "two`nkept`n"
        Start-Feather $project
        Show-CommitWindow -File $editor
        # Changes, one.txt, two.txt.
        Send-Keys "home", "down", "space"
        Select-LogCommit "HEAD~1" $editor
        Send-Keys "menu"
        Select-Named "Fixup*"
        Wait-ScreenSettled -TimeoutSec 5 -What "the message of the fixup"
        $offered = [bool](Get-ControlPoint "Commit and Rebase*")
        Add-Picture "commit-and-rebase"
        Select-Named "Commit and Rebase*"
        $rebased = Wait-Value "the rebase" { Get-GuestGit $project "show HEAD~1:one.txt" } { param($text) $text -match 'fixed' } 25
        $subjects = & $log
        $left = & $status
        Select-Named "Undo"
        $undone = Wait-Value "the fixup commit" { & $log } { param($now) $now -match '^fixup! one,two,one,' } 20
        Set-Checks @(
            (New-Check "the button 'Commit and Rebase'" $offered "not offered"),
            (New-Check "one.txt's change in the commit 'one'" ($rebased.Ok -and $subjects -eq "two,one,main changes,base") "$subjects; $($rebased.Value)"),
            (New-Check "two.txt keeps its edit" ($left -match 'two\.txt') $left),
            (New-Check "'fixup! one' on top after Undo" $undone.Ok $undone.Value))
    }

    Invoke-Step -Id "T35.4" -Title "Resolve all simple conflicts, and take it back" -Expect "x.txt is merged, y.txt keeps its markers; Undo restores them" -LimitSec 150 {
        [void](Get-GuestGit $project "rebase --abort 2>&1; `$global:LASTEXITCODE = 0")
        [void](Get-GuestGit $project "reset -q --hard; `$global:LASTEXITCODE = 0")
        [void](Get-GuestGit $project "merge side 2>&1; `$global:LASTEXITCODE = 0")
        Show-ConflictsDialog
        $before = Get-GuestGit $project "ls-files -u"
        Select-Named "Resolve All Simple Conflicts*"
        $proposed = New-NameCheck @("Cancel", "Resolve 1 file") "the list of simple conflicts"
        Add-Picture "conflicts-simple-list"
        Send-Keys "esc"
        $untouched = (Get-GuestGit $project "ls-files -u") -eq $before
        Select-Named "Resolve All Simple Conflicts*"
        Select-Named "Resolve 1 file"
        $merged = Wait-GuestFile "$project\x.txt" '^ONE two THREE' 15
        $other = Get-GuestText "$project\y.txt"
        Add-Picture "conflicts-simple-done"
        # The balloon has an "Undo" too, and a click there only closes the dialog: the dialog's is higher.
        $undo = @(Get-AppElements -Until "Undo" | Where-Object { $_.Name -eq "Undo" } | Sort-Object Y)[0]
        if (-not $undo) { throw "the dialog has no 'Undo'" }
        Send-Click -X $undo.X -Y $undo.Y
        $marked = Wait-GuestFile "$project\x.txt" '<<<<<<<' 15
        $restored = (Get-GuestGit $project "ls-files -u") -eq $before
        Send-Keys "esc"
        [void](Get-GuestGit $project "merge --abort")
        Set-Checks @($proposed,
            (New-Check "the index unchanged after Escape" $untouched "changed"),
            (New-Check "x.txt 'ONE two THREE'" $merged.Ok $merged.Value),
            (New-Check "y.txt still with its markers" ($other -match '<<<<<<<') $other),
            (New-Check "x.txt's markers and the index back after Undo" ($marked.Ok -and $restored) $marked.Value))
    }

    Invoke-Step -Id "T35.5" -Title "Update Project keeps changes on the shelf, and names a file in the way" -Expect "staged and edited files come back; an ignored file stops the update" -LimitSec 150 {
        [void](Get-GuestGit $project "rebase --abort 2>&1; `$global:LASTEXITCODE = 0")
        [void](Get-GuestGit $project "reset -q --hard")
        Push-OtherCommit "$root\other" "c.txt" "theirs" "their c"
        Set-GuestFile "$project\src\a.txt" "a again`n"
        Set-GuestFile "$project\added.txt" "added`n"
        [void](Get-GuestGit $project "add added.txt")
        Open-InApp $editor
        Send-Keys "ctrl+t"
        Wait-ScreenSettled -TimeoutSec 5 -What "Update Project"
        $ok = Get-ControlPoint "OK"
        if (-not $ok) { throw "Update Project has no 'OK'" }
        Select-NamedOrAt "Shelve" ($ok.X - 430) ($ok.Y - 62)
        Add-Picture "update-with-shelf"
        Select-Named "OK"
        $came = Wait-GuestFile "$project\c.txt" 'theirs' 30
        $after = Wait-Value "the changes are back" { & $status } { param($now) $now -match 'src/a\.txt' -and $now -match 'A +added\.txt' } 20
        Push-OtherCommit "$root\other" "local.env" "theirs" "their env"
        Set-GuestFile "$project\.git\info\exclude" "local.env`n"
        Set-GuestFile "$project\local.env" "mine`n"
        $head = Get-GuestGit $project "rev-parse HEAD"
        & $update
        Hold-For 6 -Reason "T35.5: the update reads the remote"
        Add-Picture "update-file-in-the-way"
        $stopped = (Get-GuestGit $project "rev-parse HEAD") -eq $head -and (Get-GuestText "$project\local.env") -match 'mine'
        [void](Invoke-GuestCode -Code "Remove-Item -LiteralPath '$project\local.env' -Force" -InProcess)
        & $update
        $worked = Wait-GuestFile "$project\local.env" 'theirs' 30
        Set-Checks @(
            (New-Check "their c.txt" $came.Ok $came.Value),
            (New-Check "a.txt edited and added.txt staged again" $after.Ok $after.Value),
            (New-Check "nothing changed while local.env is in the way" $stopped "it went on"),
            (New-Check "the update after local.env is gone" $worked.Ok $worked.Value)) -Look "a message that names local.env"
    }

    Invoke-Step -Id "T35.6" -Title "Do not ask again" -Expect "the next Ctrl+T asks nothing; the menu's entry asks" -LimitSec 100 {
        Open-InApp $editor
        Send-Keys "ctrl+t"
        Wait-ScreenSettled -TimeoutSec 5 -What "Update Project"
        $ok = Get-ControlPoint "OK"
        if (-not $ok) { throw "Update Project has no 'OK'" }
        # The box "Do not ask again", which has no accessible name.
        Select-NamedOrAt "Do not ask again" ($ok.X - 472) ($ok.Y - 32)
        Wait-ScreenSettled -TimeoutSec 3 -What "the box"
        Add-Picture "update-do-not-ask"
        Select-Named "OK"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the update"
        Open-InApp $editor
        Send-Keys "ctrl+t"
        $silent = -not (Get-ControlPoint "OK" 4)
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the silent update"
        Invoke-Palette "git: update project options"
        $asked = [bool](Get-ControlPoint "OK")
        Add-Picture "update-project-options"
        if ($asked) {
            $ok = Get-ControlPoint "OK"
            if (-not $ok) { throw "Update Project has no 'OK'" }
            # The box "Do not ask again", which has no accessible name.
            Select-NamedOrAt "Do not ask again" ($ok.X - 472) ($ok.Y - 32)
            Wait-ScreenSettled -TimeoutSec 3 -What "the box"
            Add-Picture "update-do-not-ask"
            Select-Named "OK"
        }
        Set-Checks @(
            (New-Check "no dialog on the next Ctrl+T" $silent "it asked"),
            (New-Check "a dialog from Update Project Options" $asked "none"))
    }

    Invoke-Step -Id "T35.7" -Title "A new worktree from the branches popup" -Expect "a second worktree on the branch wt" -LimitSec 90 {
        Open-InApp $editor
        Send-Keys "alt+backtick"
        Wait-ScreenSettled -TimeoutSec 5 -What "the branches popup"
        Send-Text "New Worktree"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 5 -What "the fields of the worktree"
        Send-Keys "ctrl+a"
        Send-Text "wt"
        Add-Picture "new-worktree-dialog"
        Select-Named "Create"
        $made = Wait-Value "a second worktree" { Get-GuestGit $project "worktree list" } { param($list) @($list -split "`r?`n").Count -eq 2 -and $list -match '\[wt\]' } 30
        Set-Checks @(New-Check "two worktrees, one on wt" $made.Ok $made.Value)
    }

    Invoke-Step -Id "T35.8" -Title "Manage Remotes and a patch" -Expect "a remote is added and removed; a patch of the change is written" -LimitSec 120 {
        Open-InApp $editor
        Invoke-Palette "git: manage remotes"
        Send-Keys "alt+insert"
        Wait-ScreenSettled -TimeoutSec 4 -What "Add Remote"
        Send-Text "second"
        Send-Keys "tab", "ctrl+a"
        Send-Text "$root\origin.git"
        Send-Keys "enter"
        $added = Wait-Value "the remote" { Get-GuestGit $project "remote" } { param($names) $names -match 'second' } 12
        Add-Picture "git-remotes"
        # The dialog comes back with its first remote, origin, selected.
        Send-Keys "down", "delete"
        $question = Wait-Question "second"
        if ($question.Asked) { Send-Answer "Remove" }
        $removed = Wait-Value "the remote is gone" { Get-GuestGit $project "remote" } { param($names) $names -notmatch 'second' } 12
        Send-Keys "esc"
        $patch = "C:\vmtest\gitwave\change.patch"
        Set-GuestFile "$project\src\b.txt" "b for the patch`n"
        Open-InApp $editor
        Invoke-Palette "feather vcs: create patch"
        [void](Wait-Question "." 10)
        Send-Keys "ctrl+a"
        Send-Text $patch
        Send-Keys "enter"
        $written = Wait-GuestFile $patch 'b for the patch' 12
        Add-Picture "patch-created"
        # What Git sees, for a run where the patch is refused.
        $seen = if ($written.Ok) { "" } else { Get-GuestGit $project "diff HEAD --stat; git status --porcelain; git ls-files --eol src; git cat-file -s HEAD:src/b.txt" }
        Set-Checks @(
            (New-Check "a remote 'second'" $added.Ok $added.Value),
            (New-Check "a question, then no remote 'second'" ($question.Asked -and $removed.Ok) "$($question.Text); $($removed.Value)"),
            (New-Check "a patch with the change of b.txt" $written.Ok "$($written.Value) ; git: $seen"))
    }

    Invoke-Step -Id "T35.9" -Title "Collapse Linear Branches and Show My Branches" -Expect "read in the pictures" -LimitSec 100 {
        $logOptions = {
            $options = @(Get-AppElements -Until "View Options" | Where-Object { $_.Name -eq "View Options" } | Sort-Object Y)[-1]
            if (-not $options) { throw "the log has no 'View Options'" }
            Send-Click -X $options.X -Y $options.Y
            Wait-ScreenSettled -TimeoutSec 3 -What "the view options of the log"
        }
        Send-Keys "esc", "esc"
        Open-InApp $editor
        Send-Keys "alt+9"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the Git log"
        & $logOptions
        Add-Picture "log-view-options"
        Select-Named "Collapse Linear Branches"
        Add-Picture "log-collapsed"
        & $logOptions
        Select-Named "Expand Linear Branches"
        & $logOptions
        Select-Named "Show My Branches"
        Add-Picture "log-my-branches"
        Select-Named "Show My Branches"
        Set-Verdict -Status note -Observed "read the pictures: two rows for a line of commits when collapsed; 'Show My Branches' hides the branches of the other clone"
        Send-Keys "alt+9"
    }
}

# ---------------------------------------------------------------- the toolbar, the navigation bar and more, T36 to T40

function Get-SettingsText { Get-GuestText "$guestHome\AppData\Roaming\FeatherCode\settings.json" }

# ---------------------------------------------------------------- T36, toolbar, navigation bar, welcome screen

function Invoke-ChromeGroup {
    $project = "$guestHome\Documents\shop"
    $lib = "$project\src\main.rs"
    Start-PackageGroup -Minutes 10

    Invoke-Step -Id "T36.0" -Title "A repository with a few files" -Expect "the app opens it" -LimitSec 100 -Setup {
        $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Files ([ordered]@{
                "a.txt" = "a`n"; "notes.md" = "# Notes`n"; "Cargo.toml" = "[package]`nname = `"shop`"`n"
                "src\main.rs" = "fn main() {}`n"; "src\model.rs" = "struct Model;`n"
            }) -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm chrome'
'@
        Start-PackageProject $project $fixture
        Open-InApp "$project\notes.md"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T36.1" -Title "An action is added to the main toolbar" -Expect "the menu of a button offers three entries; settings.json holds main_toolbar" -LimitSec 90 {
        Select-Named "Settings" -Button right
        $menu = New-NameCheck @("Remove from Toolbar", "Add Action to Main Toolbar*", "Customize Toolbar*") "the menu of a toolbar button"
        Add-Picture "toolbar-button-menu"
        Select-Named "Add Action to Main Toolbar*"
        Send-Text "toggle left tool windows"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 3 -What "the action is chosen"
        if (Get-ControlPoint "OK" 3) { Select-Named "OK" }
        $written = Wait-Value "main_toolbar in the settings" { Get-SettingsText } { param($text) $text -match 'main_toolbar' } 10
        Add-Picture "toolbar-with-action"
        Set-Checks @($menu, (New-Check "main_toolbar in settings.json" $written.Ok $written.Value),
            (New-Check "the action that was searched, ToggleLeftDock, in it" ($written.Value -match 'ToggleLeftDock') $written.Value)) -Look "a new button at the right of the toolbar"
    }

    Invoke-Step -Id "T36.2" -Title "Customize Toolbar: Cancel keeps, Restore Defaults removes" -Expect "Cancel changes nothing; Restore Defaults and OK leave no main_toolbar" -LimitSec 100 {
        $before = Get-SettingsText
        Select-Named "Settings" -Button right
        Select-Named "Customize Toolbar*"
        Select-Named "Add Separator"
        Add-Picture "toolbar-customize"
        Select-Named "Cancel"
        Hold-For 2 -Reason "T36.2: a change would be written by now"
        $cancelled = Get-SettingsText
        Select-Named "Settings" -Button right
        Select-Named "Customize Toolbar*"
        Select-Named "Restore Defaults"
        Select-Named "OK"
        $restored = Wait-Value "no main_toolbar" { Get-SettingsText } { param($text) $text -notmatch 'main_toolbar' } 10
        Set-Checks @(
            (New-Check "settings.json unchanged after Cancel" ($cancelled -ceq $before) $cancelled),
            (New-Check "no main_toolbar after Restore Defaults" $restored.Ok $restored.Value))
    }

    Invoke-Step -Id "T36.3" -Title "The navigation bar: choose another file with the keyboard" -Expect "Alt+Home, Down, 'mod', Enter opens model.rs" -LimitSec 60 {
        Open-InApp $lib
        Send-Keys "alt+home"
        Add-Picture "navigation-bar"
        Send-Keys "down"
        Wait-ScreenSettled -TimeoutSec 3 -What "the list of the folder"
        Add-Picture "navigation-bar-list"
        Send-Typing "mod"
        Send-Keys "enter"
        $opened = Wait-Title "model\.rs" 10
        Set-Checks @(New-Check "model.rs opened" $opened.Ok $opened.Value) -Look "'src' marked in the first picture; a list with main.rs and model.rs in the second"
    }

    Invoke-Step -Id "T36.4" -Title "The navigation bar: walk and leave" -Expect "Right and Left walk the folders; Escape twice gives the editor the keyboard" -LimitSec 60 {
        Open-InApp $lib
        Send-Keys "alt+home", "left", "down"
        Add-Picture "navigation-bar-root"
        Send-Keys "right"
        Add-Picture "navigation-bar-inside"
        Send-Keys "left", "esc", "esc"
        Send-Keys "ctrl+end"
        Send-Text "VMNAV"
        Send-Keys "ctrl+s"
        $typed = Wait-GuestFile $lib 'VMNAV' 8
        Set-Checks @(New-Check "typing goes to main.rs after Escape" $typed.Ok $typed.Value) -Look "the list of 'shop', then the list of 'src' beside it"
    }

    Invoke-Step -Id "T36.5" -Title "Project groups of the welcome screen" -Expect "a group is made, renamed and removed; the project stays listed" -LimitSec 150 {
        Invoke-Palette "workspace: close project"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the welcome screen"
        $menu = {
            # The first row is the project that was closed last.
            Select-Named "Project Actions"
        }
        & $menu
        Select-Named "Move to Group"
        Select-Named "New Project Group*"
        Send-Text "Work"
        Send-Keys "enter"
        $made = New-NameCheck @("Work") "the welcome screen"
        Add-Picture "welcome-group"
        Select-Named "Work"
        Add-Picture "welcome-group-closed"
        Select-Named "Work" -Button right
        Select-Named "Rename Group*"
        Send-Keys "ctrl+a"
        Send-Text "Office"
        Send-Keys "enter"
        $renamed = New-NameCheck @("Office") "the welcome screen"
        Select-Named "Office" -Button right
        Select-Named "Remove Group"
        $gone = -not (Get-ControlPoint "Office" 3)
        Add-Picture "welcome-group-removed"
        Set-Checks @($made, $renamed, (New-Check "no group 'Office' after Remove Group" $gone "still there")) -Look "'Work' above shop; shop hidden when closed; shop listed after Remove Group"
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T37, switcher, color scheme, abbreviation, Project window

function Invoke-ChromeRestGroup {
    $project = "$guestHome\Documents\Feather chrome"
    $themes = "$guestHome\AppData\Roaming\FeatherCode\themes"
    $long = "a_very_long_file_name_" + ("abcdefghij" * 12) + ".txt"
    Start-PackageGroup -Minutes 10

    Invoke-Step -Id "T37.0" -Title "A repository with three files and a long name" -Expect "the app opens it" -LimitSec 100 -Setup {
        [void](Invoke-GuestCode -Code "Remove-Item '$themes' -Recurse -Force -ErrorAction SilentlyContinue" -InProcess)
        $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Files ([ordered]@{
                "one.txt" = "one`n"; "two.txt" = "two`n"; "three.txt" = "three`n"; $long = "long`n"; "sub\kept.txt" = "kept`n"
            }) -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm chrome two'
'@
        Start-PackageProject $project $fixture
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T37.1" -Title "Delete in the Switcher closes the marked tab" -Expect "the tab of two.txt is gone and the list stays" -LimitSec 60 {
        foreach ($name in "one", "two", "three") { Open-InApp "$project\$name.txt" }
        Invoke-Device Keyboard PressKey @{ KeyCode = [uint32]$script:KeyCodes["ctrl"] }
        try {
            Send-Keys "tab"
            Wait-ScreenSettled -TimeoutSec 3 -What "the Switcher"
            Add-Picture "switcher"
            Send-Keys "delete"
            Wait-ScreenSettled -TimeoutSec 3 -What "the tab is closed"
            Add-Picture "switcher-after-delete"
        } finally { Invoke-Device Keyboard ReleaseKey @{ KeyCode = [uint32]$script:KeyCodes["ctrl"] } }
        Wait-ScreenSettled -TimeoutSec 3 -What "the Switcher is closed"
        # Two tabs are left when the marked one closed: closing two leaves no file in the title.
        Send-Keys "ctrl+f4", "ctrl+f4"
        Wait-ScreenSettled -TimeoutSec 3 -What "the tabs are closed"
        $titles = @(Get-AppWindows) -join " / "
        Add-Picture "switcher-tabs-closed"
        Set-Checks @(New-Check "no file left after closing two tabs" ($titles -notmatch '\.txt') $titles) -Look "the list is still open in the second picture, without two.txt"
    }

    Invoke-Step -Id "T37.2" -Title "A color scheme of your own: rename and delete" -Expect "themes\mine.json appears, and goes after Delete" -LimitSec 150 {
        Show-Settings
        Select-Named "Search Settings"
        Send-Text "color scheme"
        Wait-ScreenSettled -TimeoutSec 4 -What "the page"
        Select-Named "Duplicate"
        Select-Named "Scheme name"
        Send-Keys "ctrl+a"
        Send-Text "Mine"
        Send-Keys "enter"
        if (Get-ControlPoint "OK" 2) { Select-Named "Apply" }
        $made = Wait-Value "mine.json" { Test-GuestPath "$themes\mine.json" } { param($there) $there } 10
        Add-Picture "color-scheme-renamed"
        Select-Named "Delete"
        [void](Wait-Question "Delete" 8)
        Send-Answer "Delete"
        $gone = Wait-Value "mine.json is gone" { Test-GuestPath "$themes\mine.json" } { param($there) -not $there } 10
        Add-Picture "color-scheme-deleted"
        if (@(Get-AppWindows).Count -gt 1) { Select-Named "OK" }
        Hold-For 2 -Reason "T37.2: the settings are written"
        $chosen = Get-SettingsText
        Set-Checks @(
            (New-Check "the IDE's own scheme after Delete, not 'One Dark'" ($chosen -notmatch 'One Dark') $chosen),
            (New-Check "themes\mine.json after the rename" $made.Ok "not there"),
            (New-Check "no mine.json after Delete" $gone.Ok "still there")) -Look "the default scheme after Delete"
    }

    Invoke-Step -Id "T37.3" -Title "An abbreviation for an action" -Expect "settings.json holds command_aliases with fmt" -LimitSec 120 {
        Open-InApp "$project\one.txt"
        Invoke-Palette "zed: open keymap"
        [void](Wait-Step "the settings window" 15 { @(Get-AppWindows).Count -gt 1 })
        Wait-ScreenSettled -TimeoutSec 5 -What "the page Keymap"
        # The rows of the page have no accessible names. The search field stands left of
        # "Find Actions by Shortcut", and under it a heading and then its first action.
        $by = Get-ControlPoint "Find Actions by Shortcut"
        if (-not $by) { throw "the page Keymap has no 'Find Actions by Shortcut'" }
        Send-Click -X ($by.X - 440) -Y $by.Y
        Send-Text "reformat"
        Wait-ScreenSettled -TimeoutSec 4 -What "the found actions"
        Send-Click -X ($by.X - 440) -Y ($by.Y + 65) -Button right
        Wait-ScreenSettled -TimeoutSec 3 -What "the menu of the action"
        Add-Picture "keymap-page"
        Select-Named "Add Abbreviation*"
        Send-Text "fmt"
        Send-Keys "enter"
        $written = Wait-Value "command_aliases" { Get-SettingsText } { param($text) $text -match 'command_aliases' -and $text -match '"fmt"' } 10
        if (@(Get-AppWindows).Count -gt 1) { Select-Named "OK" }
        Set-Checks @(New-Check "the alias fmt in settings.json" $written.Ok $written.Value)
    }

    Invoke-Step -Id "T37.4" -Title "Undo and Redo of a paste in the Project window" -Expect "the pasted file goes with Ctrl+Z and returns with Ctrl+Shift+Z" -LimitSec 100 {
        Select-ProjectEntry "one"
        Send-Keys "ctrl+c"
        Select-ProjectEntry "sub"
        Send-Keys "ctrl+v"
        Wait-ScreenSettled -TimeoutSec 4 -What "the paste"
        if (@(Get-AppWindows).Count -gt 1) { Send-Keys "enter" }
        $pasted = Wait-Value "the copy" { Test-GuestPath "$project\sub\one.txt" } { param($there) $there } 8
        # The paste opens the copy: Undo of the Project window needs the keyboard there.
        Select-ProjectEntry "sub"
        Send-Keys "ctrl+z"
        # It asks before a file goes to the recycle bin.
        $asked = Wait-Question "trash" 4
        if ($asked.Asked) { Send-Answer "Trash" }
        $undone = Wait-Value "undone" { Test-GuestPath "$project\sub\one.txt" } { param($there) -not $there } 8
        Select-ProjectEntry "sub"
        Send-Keys "ctrl+shift+z"
        # It asks before a file goes to the recycle bin.
        $asked = Wait-Question "trash" 4
        if ($asked.Asked) { Send-Answer "Trash" }
        $redone = Wait-Value "redone" { Test-GuestPath "$project\sub\one.txt" } { param($there) $there } 8
        Set-Checks @(
            (New-Check "sub\one.txt after Paste" $pasted.Ok "not there"),
            (New-Check "gone after Undo" $undone.Ok "still there"),
            (New-Check "back after Redo" $redone.Ok "not there"))
    }

    Invoke-Step -Id "T37.5" -Title "A long file name in a narrow row" -Expect "read in the picture" -LimitSec 60 {
        [void](Invoke-GuestCode -Code "Add-Content -LiteralPath '$project\$long' 'changed'" -InProcess)
        Send-Keys "alt+0"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1500 -What "the Commit window"
        Add-Picture "commit-long-name"
        Set-Verdict -Status note -Observed "read the picture: the long name keeps its end, with three dots in the middle"
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T38, bookmarks, TODO filters and popups

function Invoke-SearchWaveGroup {
    $project = "$guestHome\Documents\demo"
    $main = "$project\src\main.rs"
    Start-PackageGroup -Minutes 10

    Invoke-Step -Id "T38.0" -Title "A Rust and a web folder in a repository" -Expect "the app opens it" -LimitSec 100 -Setup {
        $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Files ([ordered]@{
                "src\main.rs" = "// TODO: one`n// HACK: two`nmod shape;`nfn main() {}`n"
                "src\shape.rs" = "pub trait Shape {}`npub struct Square;`nimpl Shape for Square {}`nimpl Square {}`n"
                "web\store.ts" = "export const x = 1;`n"; "web\view.ts" = "import { x } from `"./store`";`n"
            }) -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm search'
'@
        Start-PackageProject $project $fixture
        Open-InApp $main
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T38.1" -Title "Line bookmarks, a mnemonic and a file bookmark" -Expect "the Bookmarks window lists main.rs and shape.rs" -LimitSec 90 {
        Open-InApp $main
        Send-Keys "ctrl+home", "down", "down", "f11"
        Send-Keys "ctrl+home", "f11"
        Send-Keys "ctrl+f11"
        Wait-ScreenSettled -TimeoutSec 3 -What "the mnemonic chooser"
        Add-Picture "bookmark-mnemonic-chooser"
        Send-Keys "7"
        Add-Picture "bookmark-gutter"
        Select-ProjectEntry "shape"
        Send-Keys "f11"
        Show-ToolWindow -Key "alt+2" -Marker "Create Bookmark List"
        Add-Picture "bookmarks-window"
        Set-Verdict -Status note -Observed "read the pictures: a framed 7 on line 1 and a ribbon on line 3; in the window 'demo' as default list, line 1 above line 3, shape.rs with no line"
    }

    Invoke-Step -Id "T38.2" -Title "A second list: a name twice, and Delete asks" -Expect "Delete asks about 'Later'; Cancel keeps it, Delete removes it" -LimitSec 150 {
        Show-ToolWindow -Key "alt+2" -Marker "Create Bookmark List"
        Select-Named "Create Bookmark List"
        Send-Text "Later"
        # "Use as default list": it stands first then, and takes the next bookmark.
        Send-Keys "alt+d", "enter"
        Select-Named "Create Bookmark List"
        Send-Text "Later"
        Send-Keys "enter"
        Add-Picture "bookmarks-name-twice"
        Send-Keys "esc"
        Open-InApp $main
        Send-Keys "ctrl+end", "up", "f11"
        # The rows have no accessible names: the default list is the first row.
        $ask = {
            Show-ToolWindow -Key "alt+2" -Marker "Create Bookmark List"
            Send-Keys "home", "delete"
            Wait-Question "Later" 6
        }
        $first = & $ask
        Add-Picture "bookmarks-delete-question"
        if ($first.Asked) { Send-Answer "Cancel" }
        $second = & $ask
        if ($second.Asked) { Send-Answer "Delete" }
        $third = & $ask
        if ($third.Asked) { Send-Answer "Cancel" }
        Add-Picture "bookmarks-after-delete"
        Set-Checks @(
            (New-Check "a question before 'Later' is deleted" $first.Asked $first.Text),
            (New-Check "'Later' kept after Cancel" $second.Asked $second.Text),
            (New-Check "'Later' gone after Delete" (-not $third.Asked) $third.Text)) -Look "'A list with the specified name already exists' in the first picture"
    }

    Invoke-Step -Id "T38.3" -Title "TODO filters: Cancel writes nothing, OK writes the pattern" -Expect "settings.json holds todo patterns only after OK" -LimitSec 150 {
        # From the editor, so that the action opens the window and does not close it.
        $todo = {
            Open-InApp $main
            Invoke-Palette "feather todo: toggle focus"
            Wait-ScreenSettled -TimeoutSec 4 -What "the TODO window"
        }
        & $todo
        $edit = {
            Select-Named "Filter TODO Items"
            Select-Named "Edit Filters*"
            Select-Named "Add Pattern"
            # The new row takes no keyboard: its pattern field stands above the button.
            $add = Get-ControlPoint "Add Pattern"
            if (-not $add) { throw "the dialog has no 'Add Pattern'" }
            Send-Click -X ($add.X + 258) -Y ($add.Y - 32)
            Send-Text "HACK"
            Add-Picture "todo-filters"
        }
        $before = Get-SettingsText
        & $edit
        Select-Named "Cancel"
        Hold-For 2 -Reason "T38.3: a change would be written by now"
        $cancelled = Get-SettingsText
        & $todo
        & $edit
        Select-Named "OK"
        $written = Wait-Value "the pattern HACK" { Get-SettingsText } { param($text) $text -match '"todo"' -and $text -match 'HACK' } 10
        Add-Picture "todo-after-ok"
        Set-Checks @(
            (New-Check "settings.json unchanged after Cancel" ($cancelled -ceq $before) $cancelled),
            (New-Check "the pattern HACK in settings.json" $written.Ok $written.Value)) -Look "the fields of the dialog; both comments in the list after OK"
    }

    Invoke-Step -Id "T38.4" -Title "Search Everywhere to the Find window, and 'Show edited only'" -Expect "a tab of the occurrences; the box is still ticked after a restart" -LimitSec 150 {
        Open-InApp $main
        Send-Keys "shift", "shift"
        Wait-ScreenSettled -TimeoutSec 4 -What "Search Everywhere"
        Send-Text "TODO"
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "the results"
        if (Get-ControlPoint "Open in Find Window" 3) { Select-Named "Open in Find Window" }
        else {
            # Without a name: the arrow at the right, under the tabs.
            $tab = @(Get-AppElements -Until "Symbols" | Where-Object { $_.Name -eq "Text" })[0]
            if (-not $tab) { throw "Search Everywhere has no tab 'Text'" }
            $git = @(Get-AppElements -Until "Text" | Where-Object { $_.Name -eq "Git" -and [math]::Abs($_.Y - $tab.Y) -le 4 })[0]
            if (-not $git) { throw "Search Everywhere has no tab 'Git'" }
            Send-Click -X ($git.X + 360) -Y ($git.Y + 34)
        }
        Wait-ScreenSettled -TimeoutSec 4 -What "the Find window"
        Add-Picture "find-window-occurrences"
        Send-Keys "ctrl+e"
        # Ctrl+E again is "Show edited only".
        Send-Keys "ctrl+e"
        Wait-ScreenSettled -TimeoutSec 3 -What "the edited files alone"
        Add-Picture "recent-edited-only"
        Send-Keys "esc"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        Send-Keys "ctrl+e"
        Wait-ScreenSettled -TimeoutSec 4 -What "Recent Files"
        Add-Picture "recent-after-restart"
        Send-Keys "esc"
        Set-Verdict -Status note -Observed "read the pictures: a tab 'Occurrences of 'TODO'' in Find; 'Show edited only' ticked after the restart"
    }

    Invoke-Step -Id "T38.5" -Title "Delete a file that another one imports" -Expect "'Usages Detected' names web\b.ts; Cancel keeps the file" -LimitSec 90 {
        Open-InApp "$project\web\store.ts"
        Select-ProjectEntry "store"
        Send-Keys "alt+delete"
        $question = Wait-Question "Usages Detected" 15
        Add-Picture "safe-delete-usages"
        if ($question.Asked) { Send-Answer "Cancel" } else { Send-Keys "esc" }
        $there = Test-GuestPath "$project\web\store.ts"
        Set-Checks @(
            (New-Check "a question of the usages" $question.Asked $question.Text),
            (New-Check "store.ts is there after Cancel" $there "gone")) -Look "'web/view.ts:1' marked as a text search. Not checked: the hierarchy, which needs rust-analyzer"
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T39, one log of several repositories

function Get-ReposFixture {
    param([string]$Project, [string]$GitFolder = "")
    Get-Fixture -Project $Project -GitFolder $GitFolder -Script @'
foreach ($repository in 'backend', 'docs', 'web') {
    New-Item -ItemType Directory -Force "$project\$repository" | Out-Null
    Set-Location -LiteralPath "$project\$repository"
    Invoke-Git init -q -b main
    Set-Identity
}
function Add-Commit([string]$Repository, [string]$Name, [int]$Minute) {
    Set-Location -LiteralPath "$project\$Repository"
    Set-File "$Name.txt" "$Name`n"
    $env:GIT_AUTHOR_DATE = $env:GIT_COMMITTER_DATE = '2026-01-02T10:{0:d2}:00' -f $Minute
    Invoke-Git add -A
    Invoke-Git commit -q -m $Name
}
Add-Commit backend api 0
Add-Commit docs guide 5
Add-Commit web page 10
Add-Commit backend orders 20
Add-Commit docs index 25
Add-Commit web style 30
Add-Commit backend prices 40
Add-Commit web cart 50
foreach ($repository in 'backend', 'docs', 'web') {
    Set-Location -LiteralPath "$project\$repository"
    Invoke-Git switch -q -c topic
    Add-Commit $repository topic 56
    Invoke-Git switch -q main
}
Set-Location -LiteralPath "$project\web"
Invoke-Git branch only-web
'@
}

function Invoke-ReposGroup {
    $project = "$guestHome\Documents\Feather repositories"
    $heads = { @("backend", "docs", "web" | ForEach-Object { "${_}: " + (Get-GuestGit "$project\$_" "log -1 --format=%D/%s") }) -join " ; " }
    $branches = { @("backend", "docs", "web" | ForEach-Object { Get-GuestGit "$project\$_" "branch --show-current" }) -join " " }
    $onBranches = { param($expected) Wait-Value "the branches $expected" { & $branches } { param($now) $now -eq $expected } 20 }
    $checkout = {
        param($branch, $where)
        Select-Named $branch -Button right
        Select-Named $where
        Select-Named "Checkout"
    }
    Start-PackageGroup -Minutes 10

    Invoke-Step -Id "T39.0" -Title "Three repositories in one folder" -Expect "the app opens the folder and the Git log" -LimitSec 120 -Setup {
        Start-PackageProject $project (Get-ReposFixture $project $script:guestGit)
        Send-Keys "alt+9"
        Wait-ScreenSettled -TimeoutSec 10 -QuietMs 1500 -What "the Git log"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T39.1" -Title "The commits of all three in one list" -Expect "a control 'Paths' and no 'Show Another Repository'" -LimitSec 60 {
        $paths = New-NameCheck @("Paths*") "the filters of the log"
        $button = -not (Get-ControlPoint "Show Another Repository" 2)
        Add-Picture "log-of-three"
        Set-Checks @($paths, (New-Check "no 'Show Another Repository'" $button "there")) -Look "from the top: three 'topic', cart, prices, style, index, orders, page, guide, api; a stripe of three colors"
    }

    Invoke-Step -Id "T39.2" -Title "A commit from outside, and Go to a name" -Expect "'footer' comes in on top; Ctrl+G main asks for the repository" -LimitSec 90 {
        $code = "`$env:Path = '$($script:guestGit);' + `$env:Path`nSet-Location -LiteralPath '$project\web'`nSet-Content footer.txt footer`ngit add footer.txt`ngit commit -q -m footer"
        [void](Invoke-GuestCode -Code $code)
        Hold-For 5 -Reason "T39.2: the log reads the repository"
        Add-Picture "log-with-footer"
        Send-Keys "ctrl+g"
        Send-Text "only-web"
        Send-Keys "enter"
        Add-Picture "log-go-to-only-web"
        Send-Keys "ctrl+g"
        Send-Text "main"
        Send-Keys "enter"
        Add-Picture "log-go-to-main"
        Send-Keys "esc"
        Set-Verdict -Status note -Observed "read the pictures: 'footer' first; only-web selected; a list of repositories for 'main'"
    }

    Invoke-Step -Id "T39.3" -Title "The filter Paths, over a restart" -Expect "without docs a chip names backend and web, also after a restart" -LimitSec 150 {
        Select-Named "Paths*"
        $roots = New-NameCheck @("backend*", "docs*", "web*") "Paths"
        Add-Picture "log-paths"
        Select-Named "docs"
        Send-Keys "esc"
        $chip = New-NameCheck @("*Roots: backend, web*") "the filters"
        Add-Picture "log-without-docs"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        Show-ToolWindow -Key "alt+9" -Marker "Paths*"
        $kept = New-NameCheck @("*Roots: backend, web*") "the filters after a restart"
        Select-Named "Paths*"
        Select-Named "docs"
        Send-Keys "esc"
        Add-Picture "log-all-again"
        Set-Checks @($roots, $chip, $kept) -Look "no rows of docs while the chip is there; all again at the end"
    }

    Invoke-Step -Id "T39.4" -Title "Check out a branch in one repository" -Expect "only docs changes, and back" -LimitSec 100 {
        Show-ToolWindow -Key "alt+9" -Marker "Paths*"
        & $checkout "topic" "In docs"
        $there = & $onBranches "main topic main"
        & $checkout "main" "In docs"
        $back = & $onBranches "main main main"
        Set-Checks @(
            (New-Check "topic only in docs" $there.Ok $there.Value),
            (New-Check "main everywhere again" $back.Ok $back.Value))
    }

    Invoke-Step -Id "T39.5" -Title "Check out everywhere, with a file in the way" -Expect "the message names docs and nothing there is lost; then it works everywhere" -LimitSec 150 {
        Show-ToolWindow -Key "alt+9" -Marker "Paths*"
        foreach ($one in "backend", "docs", "web") { [void](Get-GuestGit "$project\$one" "checkout -q -- .; git clean -fdq") }
        Set-GuestFile "$project\docs\topic.txt" "other"
        & $checkout "topic" "In All Repositories"
        Wait-ScreenSettled -TimeoutSec 10 -QuietMs 2000 -What "the checkout"
        Add-Picture "log-checkout-blocked"
        $partly = & $branches
        $kept = Get-GuestText "$project\docs\topic.txt"
        # The refusal is a warning with "OK" alone, which Escape does not close.
        $refused = Wait-Question "did not work in docs" 15
        if ($refused.Asked) { Send-Answer "OK" }
        [void](Invoke-GuestCode -Code "Remove-Item -LiteralPath '$project\docs\topic.txt' -Force" -InProcess)
        Show-ToolWindow -Key "alt+9" -Marker "Paths*"
        & $checkout "topic" "In All Repositories"
        $all = & $onBranches "topic topic topic"
        & $checkout "main" "In All Repositories"
        $back = & $onBranches "main main main"
        $now = & $heads
        Set-Checks @(
            (New-Check "topic in backend alone while the file is in the way" ($partly -eq "topic main main") $partly),
            (New-Check "the file unchanged" ($kept -match '^other') $kept),
            (New-Check "a warning that names docs and topic.txt" ($refused.Asked -and $refused.Text -match 'topic\.txt') $refused.Text),
            (New-Check "topic everywhere" $all.Ok $all.Value),
            (New-Check "main everywhere" $back.Ok "$($back.Value) ; $now")) -Look "'The checkout did not work in docs'"
        Send-Keys "alt+9"
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T40, sessions of other programs

# Session files of Claude Code, all made up, below the guest user's .claude folder.
$script:madeUpSessions = @'
$claude = "$env:USERPROFILE\.claude"
$folder = '__PROJECT__'
$name = $folder -replace '[^a-zA-Z0-9]', '-'
function New-Session([string]$Id, [string]$Text, [datetime]$Time) {
    $target = New-Item -ItemType Directory -Force "$claude\projects\$name"
    $lines = foreach ($kind in 'user', 'assistant') {
        @{ isSidechain = $false; cwd = $folder; gitBranch = 'main'; type = $kind; message = @{ role = $kind; content = $Text }
            timestamp = $Time.ToUniversalTime().ToString('o') } | ConvertTo-Json -Compress
    }
    [IO.File]::WriteAllText("$target\$Id.jsonl", ($lines -join "`n") + "`n")
}
'@

function Invoke-OutsideGroup {
    $project = "$guestHome\Documents\my shop"
    $claude = "$guestHome\.claude"
    $folder = "$claude\projects\$($project -replace '[^a-zA-Z0-9]', '-')"
    $oldSession = "00000000-0000-4000-8000-000000000001"
    $newSession = "00000000-0000-4000-8000-000000000002"
    $thirdSession = "00000000-0000-4000-8000-000000000003"
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $keys = '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
    $make = { param($lines) [void](Invoke-GuestCode -Code ($script:madeUpSessions.Replace('__PROJECT__', $project) + "`n" + $lines) -InProcess) }
    Start-PackageGroup -Minutes 15

    Invoke-Step -Id "T40.0" -Title "A repository and two made-up session files" -Expect "the app opens the project" -LimitSec 100 -Setup {
        $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Files @{ "notes.md" = "# Notes`n" } -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm outside'
'@
        & $make "New-Session '$oldSession' 'Fix the cart' (Get-Date).AddDays(-20)`nNew-Session '$newSession' 'Write the tests' (Get-Date).AddHours(-3)"
        Start-PackageProject $project $fixture -Keymap $keys
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T40.1" -Title "The list shows them, and follows the files" -Expect "two rows; a new file adds one, deleting it removes it" -LimitSec 100 {
        Show-SessionList
        $rows = New-NameCheck @("Write the tests, *", "Fix the cart, *") "the list of sessions"
        Add-Picture "outside-list"
        if (-not $rows.Ok) {
            $files = Invoke-GuestCode -Code "Get-ChildItem -LiteralPath '$folder' | ForEach-Object { '{0} {1} {2}' -f `$_.Name, `$_.Length, (Get-Content -LiteralPath `$_.FullName -TotalCount 1) }" -InProcess
            $rows = New-Check $rows.Expected $false "files: $($files -replace '"content":[^}]*', '') ; $($rows.Saw)"
        }
        & $make "New-Session '$thirdSession' 'Third made up' (Get-Date)"
        $added = [bool](Get-ControlPoint "Third made up, *" 12)
        [void](Invoke-GuestCode -Code "Remove-Item -LiteralPath '$folder\$thirdSession.jsonl' -Force" -InProcess)
        Hold-For 6 -Reason "T40.1: the list reads the folder"
        $removed = Test-SessionGone "Third made up, *"
        [void](Invoke-GuestCode -Code "Add-Content -LiteralPath '$folder\$newSession.jsonl' '{`"type`":`"custom-title`",`"customTitle`":`"My tests`"}'" -InProcess)
        $titled = [bool](Get-ControlPoint "My tests, *" 12)
        Set-Checks @($rows,
            (New-Check "a row for the new file" $added "none"),
            (New-Check "no row after the file is deleted" $removed "still there"),
            (New-Check "the row takes the custom title 'My tests'" $titled "not renamed")) -Look "'Write the tests' (3h) above 'Fix the cart' (2w) under 'my shop'"
    }

    Invoke-Step -Id "T40.2" -Title "Delete hides, and leaves the file" -Expect "the question says Hide; the row goes; the file stays, also after a restart" -LimitSec 150 {
        Show-SessionList
        Select-Named "Fix the cart, *" -Button right
        $menu = New-NameCheck @("Rename*", "Pin", "Archive", "Delete*", "Copy Session ID") "the menu of a row"
        Add-Picture "outside-row-menu"
        Select-Named "Delete*"
        $question = Wait-Question "Hide"
        Add-Picture "outside-hide-question"
        if ($question.Asked) { Send-Answer "Hide" } else { Send-Keys "esc" }
        $gone = Test-SessionGone "Fix the cart, *"
        $there = Test-GuestPath "$folder\$oldSession.jsonl"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        $still = Test-SessionGone "Fix the cart, *"
        Set-Checks @($menu,
            (New-Check "a question that says Hide" $question.Asked $question.Text),
            (New-Check "no row after Hide" $gone "still there"),
            (New-Check "the file is still there" $there "deleted"),
            (New-Check "no row after a restart" $still "back"))
    }

    Invoke-Step -Id "T40.3" -Title "A session that runs elsewhere" -Expect "'Open elsewhere' on the row; a click asks, Cancel opens nothing" -LimitSec 150 {
        $code = @'
$process = Start-Process powershell -ArgumentList '-NoProfile', '-NoExit' -WindowStyle Hidden -PassThru
New-Item -ItemType Directory -Force "$env:USERPROFILE\.claude\sessions" | Out-Null
$now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
[IO.File]::WriteAllText("$env:USERPROFILE\.claude\sessions\$($process.Id).json",
    ('{{"pid":{0},"sessionId":"__ID__","startedAt":{1},"kind":"interactive","status":"busy"}}' -f $process.Id, $now))
"pid=$($process.Id)"
'@.Replace('__ID__', $newSession)
        $said = Invoke-GuestCode -Code $code
        if ($said -notmatch 'pid=(\d+)') { throw "no second program was started: $said" }
        $other = $Matches[1]
        try {
            Show-SessionList
            $marked = [bool](Get-ControlPoint "My tests, *another program*" 35)
            $seen = $script:seenNames -join ', '
            Add-Picture "outside-running"
            Select-Named "My tests, *"
            $question = Wait-Question "another program"
            Add-Picture "outside-open-question"
            if ($question.Asked) { Send-Answer "Cancel" }
        } finally {
            [void](Invoke-GuestCode -Code "Stop-Process -Id $other -Force -ErrorAction SilentlyContinue" -InProcess)
        }
        Hold-For 32 -Reason "T40.3: the list looks at running sessions again"
        Show-SessionList
        $free = -not (Get-ControlPoint "My tests, *another program*" 3)
        Set-Checks @(
            (New-Check "'Open elsewhere' on the row" $marked $seen),
            (New-Check "a question before it is opened here" $question.Asked $question.Text),
            (New-Check "not elsewhere after the program ended" $free "still marked")) -Look "three dots on the row and 'Working 1'"
    }

    Invoke-Step -Id "T40.4" -Title "Sessions of Other Programs, off and on" -Expect "off: no row and show_outside_sessions false; on: the row is back, the hidden one not" -LimitSec 100 {
        Show-SessionList
        Select-Named "View Options"
        Select-Named "Sessions of Other Programs"
        $written = Wait-Value "the setting" { Get-SettingsText } { param($text) $text -match '"show_outside_sessions"\s*:\s*false' } 10
        $off = Test-SessionGone "My tests, *"
        Add-Picture "outside-off"
        Show-SessionList
        Select-Named "View Options"
        Select-Named "Sessions of Other Programs"
        $on = [bool](Get-ControlPoint "My tests, *" 12)
        $hidden = Test-SessionGone "Fix the cart, *"
        Set-Checks @(
            (New-Check "show_outside_sessions false" $written.Ok $written.Value),
            (New-Check "no row while it is off" $off "still there"),
            (New-Check "the row is back" $on "not there"),
            (New-Check "the hidden one stays hidden" $hidden "back"))
    }

    Invoke-Step -Id "T40.5" -Title "A click resumes the session in a terminal" -Expect "without Claude Code the tab says so; the made-up claude gets --resume and the project folder" -LimitSec 150 {
        Show-SessionList
        Select-Named "My tests, *"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the terminal tab"
        Add-Picture "outside-resume-not-installed"
        [void](Invoke-GuestCode -Code "Remove-Item '$($script:claudeFolder)' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$($script:claudeFolder)' | Out-Null" -InProcess)
        Copy-ToGuest -Path (Join-Path $PSScriptRoot "made-up-claude.ps1") -GuestDirectory $script:claudeFolder
        Set-GuestFile "$($script:claudeFolder)\claude.cmd" "$($script:claudeCommand)`r`n"
        # The program takes its PATH at its start.
        Stop-App
        $script:openProject = ""
        $script:guestExtraPath = $script:claudeFolder
        try {
            Start-Feather $project
            Show-SessionList
            Select-Named "My tests, *"
            $log = Wait-GuestFile $script:claudeLog "--resume $newSession" 30
            Add-Picture "outside-resumed"
            Set-Checks @(
                (New-Check "claude started with --resume $newSession" $log.Ok $log.Value),
                (New-Check "in the folder 'my shop'" ($log.Value -match 'folder=.*my shop') $log.Value)) -Look "the first tab says that Claude Code is not installed, without an error window; the list has the row once"
            Send-Text "exit"
            Send-Keys "enter"
        } finally { $script:guestExtraPath = "" }
    }

    Invoke-Step -Id "T40.6" -Title "A session that Claude Code runs in the background" -Expect "a click joins it with 'claude attach' and asks nothing; one that ended in its open tab is resumed; closing the window asks nothing and leaves it" -LimitSec 420 {
        $code = @'
$process = Start-Process powershell -ArgumentList '-NoProfile', '-NoExit' -WindowStyle Hidden -PassThru
New-Item -ItemType Directory -Force "$env:USERPROFILE\.claude\sessions" | Out-Null
$now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
[IO.File]::WriteAllText("$env:USERPROFILE\.claude\sessions\$($process.Id).json",
    ('{{"pid":{0},"sessionId":"__ID__","startedAt":{1},"kind":"bg","jobId":"671f77ee","status":"waiting"}}' -f $process.Id, $now))
"pid=$($process.Id)"
'@.Replace('__ID__', $thirdSession)
        Install-MadeUpClaude
        & $make "New-Session '$thirdSession' 'Third made up' (Get-Date)"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        $said = Invoke-GuestCode -Code $code
        if ($said -notmatch 'pid=(\d+)') { throw "no second program was started: $said" }
        $other = $Matches[1]
        try {
            Show-SessionList
            $marked = [bool](Get-ControlPoint "Third made up, *in the background*" 35)
            $seen = $script:seenNames -join ', '
            Add-Picture "background-session-list"
            Skip-ClaudeLines
            Select-Named "Third made up, *"
            $asked = (Wait-Question "another program" 4).Asked
            if ($asked) { Send-Answer "Cancel" }
            $start = Wait-Step "the made-up claude starts" 30 { Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' } }
            $line = @(Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' }) -join ' | '
            Wait-Settled "the terminal" 3
            Add-Picture "background-session-tab"
            # It ends while its tab is open: the client and the process go, and the shell stays.
            Skip-ClaudeLines
            Send-Text "exit"
            Send-Keys "enter"
            [void](Invoke-GuestCode -Code "Move-Item `"`$env:USERPROFILE\.claude\sessions\$other.json`" C:\vmtest\background-session.json -Force" -InProcess)
            Hold-For 6 -Reason "T40.6: Feather looks at the session again"
            Add-Picture "background-session-ended"
            Show-SessionList
            Select-Named "Third made up, *"
            [void](Wait-Step "the session is resumed" 30 { Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' } })
            $resumed = @(Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' }) -join ' | '
            Add-Picture "background-session-resumed"
            # And it runs in the background again.
            Send-Text "exit"
            Send-Keys "enter"
            Hold-For 12 -Reason "T40.6: the agent has ended"
            [void](Invoke-GuestCode -Code "Move-Item C:\vmtest\background-session.json `"`$env:USERPROFILE\.claude\sessions\$other.json`" -Force" -InProcess)
            Close-AllWindows
            $script:openProject = ""
            # The tab that was shown last comes back and joins the session by itself.
            Skip-ClaudeLines
            Start-Feather $project
            Show-SessionList
            [void](Get-ControlPoint "Third made up, *in the background*" 35)
            Select-Named "Third made up, *"
            [void](Wait-Step "it is joined again" 30 { Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' } })
            $again = @(Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' }) -join ' | '
            Wait-Settled "the terminal" 3
            Show-GuestWindow -ProcessName $app.Process | Out-Null
            Send-Keys "alt+f4"
            $closed = Wait-Step "no window and no question" 12 { -not @(Get-AppWindows).Count }
            if (-not $closed) { Add-Picture "background-session-question" }
            $lives = (Invoke-GuestCode -Code "`"lives=`$([bool](Get-Process -Id $other -ErrorAction SilentlyContinue))`"" -InProcess) -match 'lives=True'
        } finally {
            [void](Invoke-GuestCode -Code "Stop-Process -Id $other -Force -ErrorAction SilentlyContinue; Remove-Item `"`$env:USERPROFILE\.claude\sessions\$other.json`" -Force -ErrorAction SilentlyContinue" -InProcess)
        }
        $script:openProject = ""
        Start-Feather $project
        Set-Checks @(
            (New-Check "'In background' on the row" $marked $seen),
            (New-Check "no question before it opens" (-not $asked) "a question"),
            (New-Check "claude attach 671f77ee, without other arguments" ($start -and $line -match 'start arguments=attach 671f77ee\s*$') $line),
            (New-Check "resumed by a click after it ended in its open tab" ($resumed -match "--resume $thirdSession") $resumed),
            (New-Check "joined again after a restart of Feather" ($again -match 'start arguments=attach 671f77ee\s*$') $again),
            (New-Check "the window closes without a question" $closed "a window stayed"),
            (New-Check "the session in the background still runs" $lives "it ended")) -Look "'In background' on the row in 'background-session-list'; the tab shows that the agent waits"
    }

    Stop-App
    $script:openProject = ""
    [void](Invoke-GuestCode -Code "Remove-Item -LiteralPath '$folder', '$claude\sessions', '$keymap' -Recurse -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- T41, windows of their own

function Invoke-WindowsGroup {
    $project = "$guestHome\Documents\Feather windows"
    $b = "$project\b.txt"
    $c = "$project\c.txt"
    $windows = { param($expected) Wait-Value "$expected window(s)" { @(Get-AppWindows).Count } { param($count) $count -eq $expected } 12 }
    $titles = { @(Get-AppWindows) -join " / " }
    Start-PackageGroup -Minutes 10

    Invoke-Step -Id "T41.0" -Title "Three text files, without automatic saving" -Expect "the app opens them" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-Fixture -Project $project -Files ([ordered]@{ "a.txt" = "a`n"; "b.txt" = "b`n"; "c.txt" = "c`n" })) -Settings @{ autosave = "off" }
        Open-InApp "$project\a.txt"
        Open-InApp $b
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T41.1" -Title "Shift+F4: the tab in a window of its own, and Dock" -Expect "a second window with b.txt and a button 'Dock'; typing there changes the file; Dock brings one window back" -LimitSec 100 {
        Send-Keys "shift+f4"
        $two = & $windows 2
        if (-not $two.Ok) {
            # Typing on would go into the main window.
            Add-Picture "side-window-missing"
            Set-Checks @(New-Check "two windows after Shift+F4" $false "$($two.Value): $(& $titles)")
            return
        }
        $names = New-NameCheck @("Dock") "the side window"
        Send-Keys "ctrl+end"
        Send-Text "VMSIDE"
        Send-Keys "ctrl+s"
        $typed = Wait-GuestFile $b 'VMSIDE' 10
        Add-Picture "side-window"
        Select-Named "Dock"
        $one = & $windows 1
        Add-Picture "side-window-docked"
        Set-Checks @(
            (New-Check "two windows after Shift+F4" $two.Ok "$($two.Value): $(& $titles)"),
            $names,
            (New-Check "VMSIDE typed in the side window is in b.txt" $typed.Ok $typed.Value),
            (New-Check "one window after Dock" $one.Ok "$($one.Value)")) -Look "the title of the side window says b.txt and the project; after Dock b.txt is a tab of the main window"
    }

    Invoke-Step -Id "T41.2" -Title "Closing a side window with an unsaved text asks" -Expect "Cancel keeps the window; Save writes the file" -LimitSec 100 {
        Open-InApp $c
        Send-Keys "shift+f4"
        # Without the second window, Alt+F4 would close the main window and then ask to shut down.
        if (-not (& $windows 2).Ok) { throw "Shift+F4 showed no second window" }
        Send-Keys "ctrl+end"
        Send-Text "VMUNSAVED"
        Send-Keys "alt+f4"
        $question = Wait-Question "Save" 8
        Add-Picture "side-window-save-question"
        if ($question.Asked) { Send-Answer "Cancel" }
        $kept = & $windows 2
        $before = Get-GuestText $c
        Send-Keys "alt+f4"
        [void](Wait-Question "Save" 8)
        Send-Answer "Save"
        $closed = & $windows 1
        $saved = Wait-GuestFile $c 'VMUNSAVED' 8
        Set-Checks @(
            (New-Check "a question with Save" $question.Asked $question.Text),
            (New-Check "the window and the unsaved text stay after Cancel" ($kept.Ok -and $before -notmatch 'VMUNSAVED') "$($kept.Value) windows; file: $before"),
            (New-Check "the file written and the window closed after Save" ($saved.Ok -and $closed.Ok) "$($closed.Value) windows; file: $($saved.Value)"))
    }

    Invoke-Step -Id "T41.3" -Title "The Project window in a window of its own" -Expect "View Mode > Window opens a second window; a file opens from it in the main window" -LimitSec 120 {
        Open-InApp "$project\a.txt"
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        Set-ViewMode "Window"
        $two = & $windows 2
        Add-Picture "tool-window-own"
        Send-Typing "c.txt"
        Send-Keys "enter"
        $opened = Wait-Title "c\.txt" 10
        Add-Picture "tool-window-own-opened"
        Set-Checks @(
            (New-Check "two windows with View Mode Window" $two.Ok "$($two.Value): $(& $titles)"),
            (New-Check "c.txt opened from that window" $opened.Ok $opened.Value)) -Look "the second window holds only Project; c.txt is a tab of the main window"
    }

    Invoke-Step -Id "T41.4" -Title "Both windows come back after a restart" -Expect "the main window, the Project window and a side window" -LimitSec 150 {
        Open-InApp $b
        Send-Keys "shift+f4"
        $three = & $windows 3
        Invoke-Palette "feather: quit"
        [void](Wait-Value "no window" { @(Get-AppWindows).Count } { param($count) $count -eq 0 } 20)
        $script:openProject = ""
        Start-Feather $project
        $back = & $windows 3
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1500 -What "the windows are back"
        Add-Picture "windows-after-restart"
        Set-Checks @(
            (New-Check "three windows before Exit" $three.Ok "$($three.Value)"),
            (New-Check "three windows after the restart" $back.Ok "$($back.Value): $(& $titles)"))
    }

    Invoke-Step -Id "T41.5" -Title "Back to the main window" -Expect "Dock and Dock Pinned leave one window" -LimitSec 100 {
        # A window that comes back does not take the focus, and the main window lies over it:
        # raise the smaller windows without giving them the focus, then dock one after the other.
        $raise = @'
if (-not ('VmTest.Raise' -as [type])) { Add-Type -Namespace VmTest -Name Raise -MemberDefinition '
public delegate bool Each(IntPtr window, IntPtr data);
[DllImport("user32.dll")] public static extern bool EnumWindows(Each each, IntPtr data);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
[DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr window);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
public static void Smaller(int process) {
    EnumWindows(delegate(IntPtr window, IntPtr data) {
        uint owner;
        GetWindowThreadProcessId(window, out owner);
        if (owner == (uint)process && IsWindowVisible(window) && !IsZoomed(window)) {
            SetWindowPos(window, (IntPtr)(-1), 0, 0, 0, 0, 0x13);
            SetWindowPos(window, (IntPtr)(-2), 0, 0, 0, 0, 0x13);
        }
        return true;
    }, IntPtr.Zero);
}' }
foreach ($process in @(Get-Process '__PROCESS__')) { [VmTest.Raise]::Smaller($process.Id) }
'@.Replace('__PROCESS__', $app.Process)
        foreach ($attempt in 1..3) {
            if (@(Get-AppWindows).Count -le 1) { break }
            [void](Invoke-GuestCode -Code $raise)
            if (-not (Get-ControlPoint "Dock" 3)) { break }
            Select-Named "Dock"
        }
        # The view mode holds for every project: put it back.
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        Set-ViewMode "Dock Pinned"
        $one = & $windows 1
        Add-Picture "windows-docked-again"
        Set-Checks @(New-Check "one window" $one.Ok "$($one.Value): $(& $titles)")
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T42, repairs that a user notices

function Invoke-LooksGroup {
    $project = "$guestHome\Documents\Feather looks"
    $root = "C:\vmtest\looks"
    Start-PackageGroup -Minutes 10

    Invoke-Step -Id "T42.0" -Title "A clone with two changed files" -Expect "the app opens it" -LimitSec 100 -Setup {
        $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Clear $root -Script @'
New-Item -ItemType Directory -Force '__ROOT__' | Out-Null
Invoke-Git init -q --bare -b main '__ROOT__\origin.git'
Invoke-Git clone -q '__ROOT__\origin.git' .
Set-Identity
Invoke-Git checkout -q -B main
Set-File 'a.txt' "a`n"
Set-File 'b.txt' "b`n"
foreach ($number in 10..39) { Set-File "z$number.txt" "$number`n" }
Invoke-Git add -A
Invoke-Git commit -q -m 'vm looks'
Invoke-Git push -q -u origin main
Set-File 'a.txt' "a changed`n"
Set-File 'b.txt' "b changed`n"
'@.Replace('__ROOT__', $root)
        Start-PackageProject $project $fixture
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T42.1" -Title "One file of a single changelist moves alone" -Expect "a.txt is in the new list, b.txt stays" -LimitSec 90 {
        Show-CommitWindow -File "$project\a.txt"
        # Changes, a.txt, b.txt.
        Send-Keys "home", "down", "alt+shift+m"
        Wait-ScreenSettled -TimeoutSec 4 -What "the changelists"
        Send-Text "Aside"
        Send-Keys "enter"
        $moved = Wait-GuestFile "$project\.idea\workspace.xml" 'name="Aside"' 10
        Add-Picture "commit-one-file-moved"
        $list = [regex]::Match($moved.Value, '(?s)<list[^>]*name="Aside".*?(</list>|/>)').Value
        Set-Checks @(New-Check "a.txt and not b.txt in 'Aside'" ($moved.Ok -and $list -match 'a\.txt' -and $list -notmatch 'b\.txt') $moved.Value)
    }

    Invoke-Step -Id "T42.2" -Title "The Git log: names, one row of buttons, a right-click selects" -Expect "the branch row and 'More' have names; the clicked commit is selected" -LimitSec 90 {
        Open-InApp "$project\a.txt"
        Show-ToolWindow -Key "alt+9" -Marker "More"
        $names = New-NameCheck @("main", "More") "the Git log"
        Select-Named "More"
        $more = New-NameCheck @("Expand All", "Collapse All", "Group by Directory", "Show Tags") "the menu More"
        Add-Picture "git-log-more"
        Send-Keys "esc"
        Send-Keys "ctrl+g"
        Send-Text "HEAD"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 4 -What "the commit is selected"
        Send-Keys "shift+f10"
        Add-Picture "git-log-commit-selected"
        Send-Keys "esc"
        Set-Checks @($names, $more) -Look "the date whole and the author readable; the details below name who made the commit, inside the window"
        Send-Keys "alt+9"
    }

    Invoke-Step -Id "T42.3" -Title "Search Everywhere keeps its size, and opens the Find window" -Expect "the popup is as high without results; the arrow has a name" -LimitSec 90 {
        Open-InApp "$project\a.txt"
        Send-Keys "shift", "shift"
        Wait-ScreenSettled -TimeoutSec 4 -What "Search Everywhere"
        $arrow = New-NameCheck @("Open in Find Window") "Search Everywhere"
        Add-Picture "search-everywhere-full"
        Send-Text "zzzznothing"
        Wait-ScreenSettled -TimeoutSec 5 -QuietMs 1200 -What "no result"
        Add-Picture "search-everywhere-nothing"
        Send-Keys "esc", "esc"
        Set-Checks @($arrow) -Look "both pictures show a popup of the same height; 'Recent Locations' of Ctrl+E is not cut"
        Send-Keys "ctrl+e"
        Wait-ScreenSettled -TimeoutSec 3 -What "Recent Files"
        Add-Picture "recent-files-header"
        Send-Keys "esc"
    }

    Invoke-Step -Id "T42.4" -Title "Views of the Project window, and its menu low in the window" -Expect "'Changed Files' is read whole; a menu opened low stays inside the window" -LimitSec 90 {
        Open-InApp "$project\b.txt"
        Show-ToolWindow -Key "alt+1" -Marker "Hide"
        $status = Get-ControlPoint "Status bar"
        # A row of the tree low in the window, left of the header's "Hide". The path in the status
        # bar names the file too, and has a menu of its own. The last row is cut in half: stay above.
        $hide = Get-ControlPoint "Hide"
        if (-not $status -or -not $hide) { throw "no status bar, or no header of the Project window" }
        foreach ($up in 110, 180) {
            Send-Click -X ($hide.X - 90) -Y ($status.Y - $up) -Button right
            Wait-ScreenSettled -TimeoutSec 3 -What "the menu"
            $opened = [bool](Get-ControlPoint "Cut" 3)
            if ($opened) { break }
        }
        Add-Picture "project-menu-low"
        # A menu that is higher than the window scrolls: End goes to its last entry.
        $last = if ($opened) { Get-ControlPoint "Reload from Disk*" 2 }
        $scrolled = $false
        if ($opened -and (-not $last -or $last.Y -gt $status.Y + 10)) {
            Send-Keys "end"
            Wait-ScreenSettled -TimeoutSec 3 -What "the last entry"
            $last = Get-ControlPoint "Reload from Disk*" 2
            $scrolled = $true
            Add-Picture "project-menu-low-end"
        }
        $inside = $opened -and $last -and $last.Y -le $status.Y + 10
        Send-Keys "esc"
        Invoke-Palette "feather project: view changed files"
        Wait-ScreenSettled -TimeoutSec 5 -What "the view"
        Add-Picture "view-changed-files"
        Invoke-Palette "feather project: view project"
        Set-Checks @(New-Check "the last entry 'Reload from Disk' inside the window, or reached by scrolling" $inside "menu open: $opened; scrolled: $scrolled; entry at $($last.Y), status bar at $($status.Y)") -Look "the menu is inside the window below the title bar; the whole title 'Changed Files'"
    }

    Invoke-Step -Id "T42.5" -Title "The Debug window without a session" -Expect "'Edit Configurations...' opens the dialog" -LimitSec 90 {
        Open-InApp "$project\a.txt"
        Send-Keys "alt+5"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Debug window"
        Add-Picture "debug-window-no-session"
        Select-Named "Edit Configurations*"
        $dialog = New-NameCheck @("OK", "Cancel") "the run configurations"
        Add-Picture "debug-edit-configurations"
        Send-Keys "esc"
        Set-Checks @($dialog) -Look "one header row in the Debug window"
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T43, scheduled jobs of agents

function Invoke-ScheduleGroup {
    $project = "$guestHome\Documents\Feather schedules"
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $waiting = "*, waits for its next scheduled run*"
    # One typed line, and the made-up claude's turn is over.
    $say = {
        param($line)
        Skip-ClaudeLines
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Text $line
        Send-Keys "enter"
        [void](Wait-ClaudeLine " read $line`$" 10 "the typed line at the made-up claude")
        [void](Wait-ClaudeLine ' hook Stop ' 30 "the end of the turn")
    }
    # Whether the row says that it waits, read from a list that is shown.
    $rowWaits = {
        Switch-SessionList
        $found = Invoke-NamedControl $waiting -NoClick -TimeoutSec 5
        if (-not (Invoke-NamedControl "Add Folder" -NoClick -TimeoutSec 2)) { throw "the list of sessions is not shown" }
        Add-Picture "schedule-list"
        Switch-SessionList
        $found
    }
    Start-PackageGroup -Minutes 10
    $script:claudeReport = $null

    Invoke-Step -Id "T43.0" -Title "The made-up claude, the tray and a session" -Expect "a session of Claude Code in a terminal" -LimitSec 150 -Setup {
        Stop-App
        $script:openProject = ""
        [void](Invoke-GuestCode -Code "Remove-Item '$($script:claudeFolder)' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$($script:claudeFolder)' | Out-Null" -InProcess)
        Copy-ToGuest -Path (Join-Path $PSScriptRoot "made-up-claude.ps1") -GuestDirectory $script:claudeFolder
        Set-GuestFile "$($script:claudeFolder)\claude.cmd" "$($script:claudeCommand)`r`n"
        $script:guestExtraPath = $script:claudeFolder
        Start-PackageProject $project (Get-Fixture -Project $project -Files @{ "notes.md" = "# Notes`n" }) -Keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        if (-not (Test-GuestProcess "feathercode-tray")) { Start-GuestExe -Exe $tray }
        Open-InApp "$project\notes.md"
        Skip-ClaudeLines
        Select-Named "Agents and Presets"
        Select-Named "Claude Code in Terminal"
        [void](Wait-ClaudeLine ' hook SessionStart ' 40 "the SessionStart hook")
        Wait-ScreenSettled -TimeoutSec 5 -What "the terminal is drawn"
        Set-Check $true "session started"
    }

    Invoke-Step -Id "T43.1" -Title "A scheduled job marks the session" -Expect "the row waits after 'plan', and not after 'unplan'" -LimitSec 100 {
        & $say "plan"
        $planned = & $rowWaits
        & $say "unplan"
        $unplanned = -not (& $rowWaits)
        Set-Checks @(
            (New-Check "the row's name ends with 'waits for its next scheduled run'" $planned (@($script:seenNames) -join ', ')),
            (New-Check "no such row after 'unplan'" $unplanned "still there")) -Look "a small clock at the right of the row in the first picture"
    }

    Invoke-Step -Id "T43.2" -Title "Closing the window keeps Feather for the job" -Expect "a notification; the processes stay past the idle time; the tray's window says why" -LimitSec 200 {
        & $say "plan"
        $closed = Close-AgentWindow
        Add-ToastPicture "schedule-toast-closed"
        Hold-For 15 -Reason "T43.2: the second notification"
        Add-Picture "schedule-toast-waiting"
        Hold-For 75 -Reason "T43.2: past the idle time of a finished agent"
        $main = @(Get-AppProcesses | Where-Object { $_.Main }).Count
        $claude = @(Get-ClaudeProcesses).Count
        $popup = Open-TrayPopup -Arguments "--popup"
        Add-Picture "schedule-tray-popup"
        Send-Keys "esc"
        Set-Checks @(
            (New-Check "no window after Alt+F4" $closed "a window stayed"),
            (New-Check "Feather and the made-up claude still run after 90 s" ($main -ge 1 -and $claude -ge 1) "$main of Feather, $claude of claude"),
            (New-Check "the tray's window" $popup.Alive "none")) -Look "'1 agent waits for its next scheduled run.'; in the tray's window 'Waits for its next scheduled run: Check the build, every hour at :23' with Stop"
    }

    Invoke-Step -Id "T43.3" -Title "The restarted window, and the question of Exit" -Expect "the clock is back; Cancel changes nothing; 'Stop Agents and Exit' ends all" -LimitSec 150 {
        # A second start reaches the Feather that waits: its window comes back with the session.
        [void](Invoke-GuestCode -Code "Start-Process -FilePath '$($app.Target)\feathercode.exe' -ArgumentList '`"$project`"'")
        [void](Wait-Value "the window is back" { @(Get-AppWindows).Count } { param($count) $count -ge 1 } 20)
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1500 -What "the window is drawn"
        $back = & $rowWaits
        Open-InApp "$project\notes.md"
        Invoke-Palette "feather: quit"
        $question = Wait-Question "scheduled" 10
        Add-Picture "schedule-exit-question"
        if ($question.Asked) { Send-Answer "Cancel" }
        $kept = @(Get-AppWindows).Count -ge 1 -and @(Get-ClaudeProcesses).Count -ge 1
        Open-InApp "$project\notes.md"
        $processes = @(Get-AppProcesses)
        Invoke-Palette "feather: quit"
        [void](Wait-Question "scheduled" 10)
        Send-Answer "Stop Agents and Exit"
        $gone = Wait-ProcessesGone $processes 30
        Set-Checks @(
            (New-Check "the row waits again after the restart" $back (@($script:seenNames) -join ', ')),
            (New-Check "a question that names the job" ($question.Asked -and $question.Text -match 'Check the build') $question.Text),
            (New-Check "the window and the agent stay after Cancel" $kept "gone"),
            (New-Check "all processes ended" ($gone.Left.Count -eq 0 -and @(Get-ClaudeProcesses).Count -eq 0) ($gone.Left -join ' ; ')))
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    $script:guestExtraPath = ""
    $numbers = @(Get-ClaudeProcesses | ForEach-Object { $_.Id }) -join ","
    if ($numbers) { [void](Invoke-GuestCode -Code "Stop-Process -Id $numbers -Force -ErrorAction SilentlyContinue" -InProcess) }
    [void](Invoke-GuestCode -Code "Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item '$keymap' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- T44, projects on other computers are off

function Invoke-RemoteOffGroup {
    $project = "$guestHome\Documents\Feather remote"
    Start-PackageGroup -Minutes 6

    Invoke-Step -Id "T44.0" -Title "A project with one file" -Expect "the app opens it" -LimitSec 90 -Setup {
        Start-PackageProject $project (Get-Fixture -Project $project -Files @{ "notes.txt" = "notes`n" })
        Open-InApp "$project\notes.txt"
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T44.1" -Title "No 'Open Remote' in the File menu" -Expect "'Open Recent' is there, 'Open Remote' is not" -LimitSec 45 {
        Send-Keys "f10"
        Wait-ScreenSettled -TimeoutSec 4 -What "the File menu"
        $names = @(Get-AppElements -Until "Close Project" | ForEach-Object { $_.Name })
        Add-Picture "file-menu-without-remote"
        Send-Keys "esc", "esc"
        Set-Checks @(New-Check "'Open Recent' without 'Open Remote'" (($names -like "Open Recent*") -and -not ($names -like "Open Remote*") -and -not ($names -like "Remote Projects*")) ($names -join ', '))
    }

    Invoke-Step -Id "T44.2" -Title "No 'Open Remote' in the project popup" -Expect "the popup of the project button has no such entry" -LimitSec 45 {
        Select-Named "Project: *"
        $names = @(Get-AppElements -Until "Open*" | ForEach-Object { $_.Name })
        Add-Picture "project-popup-without-remote"
        Send-Keys "esc"
        Set-Checks @(New-Check "a popup with 'Open', without 'Remote'" (($names -like "Open*") -and -not ($names -like "Open Remote*") -and -not ($names -like "Remote Projects*")) ($names -join ', '))
    }

    Invoke-Step -Id "T44.3" -Title "An address of another computer at the command line" -Expect "a plain sentence; nothing connects" -LimitSec 90 {
        $code = @'
$said = & '__CLI__' 'ssh://a@b/c' 2>&1 | Out-String
$global:LASTEXITCODE = 0
$said
'@.Replace('__CLI__', "$($app.Target)\bin\feathercode.exe")
        $said = Invoke-GuestCode -Code $code
        Wait-ScreenSettled -TimeoutSec 5 -MinSec 2 -What "the app has had time to say it"
        Add-Picture "remote-address-refused"
        $connections = Get-CommandCount 'ssh\.exe.*a@b'
        $windows = @(Get-AppWindows).Count
        Set-Checks @(
            (New-Check "'Feather 1.0 cannot open projects on another computer yet'" ($said -match 'cannot open projects on another computer yet') $said),
            (New-Check "no ssh program and one window" ($connections -eq 0 -and $windows -eq 1) "$connections ssh, $windows windows"))
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T45, language servers and debugger

# Downloaded once into target\vm-cache, and used only when it is the file that was published.
function Get-CachedDownload {
    param([Parameter(Mandatory)][string]$Uri, [Parameter(Mandatory)][string]$Folder, [string]$Sha256)
    New-Item -ItemType Directory -Force $Folder | Out-Null
    $target = Join-Path $Folder (Split-Path -Leaf $Uri)
    if (-not (Test-Path -LiteralPath $target)) {
        Invoke-WebRequest -Uri $Uri -OutFile "$target.partial" -TimeoutSec 600
        Move-Item -LiteralPath "$target.partial" -Destination $target -Force
    }
    if (-not $Sha256) {
        $published = Invoke-WebRequest -Uri "$Uri.sha256" -TimeoutSec 60
        # The server sends the checksum file as bytes.
        $text = if ($published.Content -is [byte[]]) { [Text.Encoding]::ASCII.GetString($published.Content) } else { "$($published.Content)" }
        $Sha256 = ($text.Trim() -split '\s+')[0]
    }
    if ((Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -ne $Sha256) {
        Remove-Item -LiteralPath $target -Force
        throw "$(Split-Path -Leaf $Uri) does not have its published SHA256"
    }
    $target
}

# Where the text caret is drawn, from the screen: the app gives no places of its text.
function Get-CaretPoint {
    Add-Type -AssemblyName System.Drawing
    $file = Join-Path $logs "caret.png"
    foreach ($attempt in 1..12) {
        Save-Screenshot $file | Out-Null
        $picture = [System.Drawing.Bitmap]::new($file)
        try {
            foreach ($x in 300..420) {
                $run = 0
                foreach ($y in 80..600) {
                    $pixel = $picture.GetPixel($x, $y)
                    if ($pixel.R -eq 255 -and $pixel.G -eq 207 -and $pixel.B -eq 0) { $run++ } else { $run = 0 }
                    if ($run -eq 10) { return [pscustomobject]@{ X = $x; Y = $y - 4 } }
                }
            }
        } finally { $picture.Dispose() }
        # The caret blinks.
        Start-Sleep -Milliseconds 300
    }
    throw "no caret was found on the screen"
}

# Whether the red dot of a breakpoint is drawn around this point.
function Test-BreakpointDot {
    param([int]$X, [int]$Y)
    Add-Type -AssemblyName System.Drawing
    $file = Join-Path $logs "gutter.png"
    Save-Screenshot $file | Out-Null
    $picture = [System.Drawing.Bitmap]::new($file)
    try {
        foreach ($across in ($X - 5)..($X + 5)) {
            foreach ($down in ($Y - 5)..($Y + 5)) {
                $pixel = $picture.GetPixel($across, $down)
                if ($pixel.R -gt 190 -and $pixel.G -lt 90 -and $pixel.B -lt 100) { return $true }
            }
        }
        $false
    } finally { $picture.Dispose() }
}

function Set-Caret {
    param([string]$Place)
    Send-Keys "ctrl+g"
    Send-Text $Place
    Send-Keys "enter"
    Wait-ScreenSettled -TimeoutSec 4 -What "the caret is at $Place"
}

# Waits for an accessible name, and says how long it took.
function Wait-Name {
    param([string]$Pattern, [double]$Within = 20)
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $script:seenNames = @()
    $met = Wait-Step "a control named $Pattern" $Within {
        $script:seenNames = @(Get-AppElements -Until $Pattern -TimeoutSec 2 | ForEach-Object { $_.Name })
        [bool]($script:seenNames -like $Pattern)
    }
    [pscustomobject]@{
        Ok = $met; Seconds = [math]::Round($clock.Elapsed.TotalSeconds, 1)
        Name = "$($script:seenNames -like $Pattern | Select-Object -First 1)"
        Names = @($script:seenNames | Select-Object -Unique) -join ', '
    }
}

# A line of the app's log that was written after -Since characters.
function Wait-LogLine {
    param([string]$Pattern, [int]$Since, [double]$Within = 120)
    Wait-Value "the log says $Pattern" {
        $text = Get-GuestText $app.Log
        $text.Substring([math]::Min($Since, $text.Length))
    } { param($added) $added -match $Pattern } $Within
}

function Get-LogMark { (Get-GuestText $app.Log).Length }

# The windows of Windows itself that say a program could not start.
function Get-SystemErrorWindows {
    $code = @'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
foreach ($window in [System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
    if ($window.Current.Name -like '*System Error*' -or $window.Current.Name -like '*Application Error*') { "window=$($window.Current.Name)" }
}
"done"
'@
    $run = Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $code
    if ($run.Output -notmatch '(?m)^done') { throw "the guest did not list its windows: $($run.Output) $($run.Stderr)" }
    @($run.Output -split "`r?`n" | Where-Object { $_ -like "window=*" } | ForEach-Object { $_.Substring(7) })
}

# Evaluate Expression of a stopped program, and what it says.
function Get-Evaluated {
    param([string]$Expression)
    Send-Keys "alt+f8"
    Wait-ScreenSettled -TimeoutSec 5 -What "Evaluate Expression"
    Send-Keys "ctrl+a"
    Send-Text $Expression
    Send-Keys "enter"
    $result = Wait-Name "$Expression = *" 10
    # What the debugger says instead of a value.
    if (-not $result.Ok) {
        $result.Name = "$(@(Get-AppElements -TimeoutSec 2 | ForEach-Object { $_.Name }) -like 'error:*' | Select-Object -First 1)"
    }
    Add-Picture "evaluate-$($Expression -replace '[^A-Za-z0-9]', '-')"
    Send-Keys "esc"
    Wait-ScreenSettled -TimeoutSec 3 -What "Evaluate Expression is closed"
    $result
}

# A project of git, with settings that let the language servers run.
function Start-LanguageProject {
    param([string]$Project, [System.Collections.IDictionary]$Files)
    $fixture = Get-Fixture -Project $Project -Files $Files -GitFolder $script:guestGit `
        -Script "git init -q; Set-Identity; Invoke-Git add -A; Invoke-Git commit -q -m start"
    Start-PackageProject $Project $fixture -Settings @{ enable_language_server = $true }
}

# Python from python.org, for this user alone. Gives the installer's exit line.
function Install-GuestPython {
    $installer = Get-CachedDownload "https://www.python.org/ftp/python/3.14.11/python-3.14.11-amd64.exe" (Join-Path $root "target\vm-cache") `
        -Sha256 "6151191BC5710E215E92EDD214056313415330105E563C8028B78054539DABAE"
    Copy-ToGuest -Path $installer -GuestDirectory "C:\vmtest\download"
    $code = @'
$process = Start-Process 'C:\vmtest\download\python-3.14.11-amd64.exe' -ArgumentList '/quiet', 'InstallAllUsers=0', 'PrependPath=1', 'Include_test=0', 'Include_doc=0', 'Include_tcltk=0' -PassThru
$null = $process.Handle
if (-not $process.WaitForExit(360000)) { throw 'the installer still runs' }
"exit=$($process.ExitCode)"
'@
    Invoke-GuestCode -Code $code -TimeoutSec 400
}

# rustup with a minimal toolchain of the GNU host, whose cargo check needs no Visual Studio.
function Install-GuestRust {
    $installer = Get-CachedDownload "https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-gnu/rustup-init.exe" (Join-Path $root "target\vm-cache")
    Stop-App
    $script:openProject = ""
    Copy-ToGuest -Path $installer -GuestDirectory "C:\vmtest\download"
    $code = @'
$process = Start-Process 'C:\vmtest\download\rustup-init.exe' -ArgumentList '-y', '--default-host', 'x86_64-pc-windows-gnu', '--default-toolchain', 'stable', '--profile', 'minimal' -PassThru -WindowStyle Hidden
$null = $process.Handle
if (-not $process.WaitForExit(330000)) { throw 'rustup still installs' }
"exit=$($process.ExitCode)"
'@
    if ((Invoke-GuestCode -Code $code -TimeoutSec 360) -notmatch 'exit=0') { throw "rustup was not installed" }
}

function Get-TypeScriptFiles {
    [ordered]@{
        "package.json"  = "{`n  `"name`": `"shapes`",`n  `"version`": `"1.0.0`",`n  `"private`": true`n}`n"
        "tsconfig.json" = "{`n  `"compilerOptions`": { `"strict`": true, `"target`": `"es2022`", `"module`": `"es2022`", `"moduleResolution`": `"bundler`" },`n  `"include`": [`"src`"]`n}`n"
        "src/shapes.ts" = @"
export interface Shape {
  name: string;
  area(): number;
}

/** A circle, measured by its radius. */
export class Circle implements Shape {
  name = "circle";
  constructor(public radius: number) {}

  area(): number {
    return Math.PI * this.radius * this.radius;
  }
}

export class Square implements Shape {
  name = "square";
  constructor(public side: number) {}

  area(): number {
    return this.side * this.side;
  }
}

/** Adds up the areas of all shapes, rounded to the given number of digits. */
export function totalArea(shapes: Shape[], digits: number): number {
  const sum = shapes.reduce((total, shape) => total + shape.area(), 0);
  return Number(sum.toFixed(digits));
}
"@
        "src/main.ts"   = @"
import { Square, Circle, totalArea, Shape } from "./shapes";

const shapes = [new Circle(2), new Square(3)];
const total = totalArea(shapes, 2);
const wrong: number = "text";

function report(): string {
  return ``total area: `${total}``;
}

function main(): void {
  console.log(report(), wrong);
}

main();
"@
        "src/fix.ts"    = "import { Square, Circle } from `"./shapes`";`nimport { totalArea } from `"./shapes`";`n`nconst   circle=new Circle( 1 )`n    console.log( totalAera([circle],2) )`n"
    }
}

function Get-PythonFiles {
    [ordered]@{
        "geometry.py" = @"
"""Shapes and their areas."""

import math


class Circle:
    def __init__(self, radius: float) -> None:
        self.radius = radius

    def area(self) -> float:
        return math.pi * self.radius**2


def total_area(shapes: list, digits: int = 2) -> float:
    """Adds up the areas of all shapes."""
    total = 0.0
    for shape in shapes:
        total += shape.area()
    return round(total, digits)
"@
        "main.py"     = @"
from geometry import Circle, total_area


def describe(count):
    shapes = [Circle(index + 1) for index in range(count)]
    area = total_area(shapes)
    label = f"{count} circles"
    return label, area


def fail():
    values = {"a": 1}
    return values["b"]


for number in range(1, 4):
    print(describe(number))

try:
    fail()
except KeyError as error:
    print("missing", error)
print(missing_name)
"@
    }
}

function Get-RustFiles {
    [ordered]@{
        "Cargo.toml"  = "[package]`nname = `"shapes`"`nversion = `"0.1.0`"`nedition = `"2024`"`n`n[dependencies]`n"
        ".gitignore"  = "target/`n"
        "src/main.rs" = @"
struct Circle {
    radius: f64,
}

/// Adds up the areas of all circles.
fn total_area(circles: &[Circle]) -> f64 {
    circles.iter().map(|circle| 3.14 * circle.radius * circle.radius).sum()
}

fn main() {
    let circles = [Circle { radius: 1.0 }, Circle { radius: 2.0 }];
    let total = total_area(&circles);
    let label: String = "total";
    println!("{label}: {total:.2}");
}
"@
    }
}

function Invoke-LanguageGroup {
    $typeScript = "$guestHome\Documents\Feather ts"
    $python = "$guestHome\Documents\Feather py"
    $rust = "$guestHome\Documents\Feather rs"
    $main = "$typeScript\src\main.ts"
    $shapes = "$typeScript\src\shapes.ts"
    $fix = "$typeScript\src\fix.ts"
    $pythonHome = "$guestHome\AppData\Local\Programs\Python\Python314"
    $expected = $app.ExpectedErrors
    # A server that is not there yet is logged as an error before it is downloaded.
    $app.ExpectedErrors += 'missing executable in directory', 'no cached binary', 'No selection history for undone transaction'
    # Gives the files back and leaves nothing unsaved and no tool window open.
    $reset = {
        param($file)
        Send-Keys "shift+esc", "ctrl+s"
        [void](Get-GuestGit $typeScript "checkout -q -- .")
        Open-InApp $file
    }
    Start-PackageGroup -Minutes 30

    Invoke-Step -Id "T45.0" -Title "A TypeScript project; the server is downloaded" -Expect "errors are marked without any action of the user" -LimitSec 300 -Setup {
        Start-LanguageProject $typeScript (Get-TypeScriptFiles)
        $mark = 0
        Open-InApp $main
        $started = Wait-LogLine 'starting language server process.*vtsls' $mark 200
        $marked = Wait-Name "Project diagnostics: [1-9]*" 120
        Add-Picture "typescript-ready"
        Set-Checks @((New-Check "the TypeScript server starts" $started.Ok "no such line in the log"),
            (New-Check "an error count" $marked.Ok $marked.Names)) -Look "a red mark under 'wrong'; '1 usage' and no second line '1 reference' above report()"
        if (-not $started.Ok) { $script:groupEnd = Get-AwakeSeconds }
    }

    Invoke-Step -Id "T45.1" -Title "Completion" -Expect "'shapes[0].' offers area, and Enter writes it" -LimitSec 90 {
        & $reset $main
        Set-Caret "14"
        Send-Text "shapes[0]."
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 1 -What "the completion popup"
        Add-Picture "typescript-completion"
        Send-Keys "enter", "ctrl+s"
        $written = Wait-GuestFile $main 'shapes\[0\]\.area'
        Set-Checks @(New-Check "shapes[0].area in the file" $written.Ok $written.Value)
    }

    Invoke-Step -Id "T45.2" -Title "Parameter info and quick documentation" -Expect "the parameters after '(', the comment of the function with Ctrl+Q" -LimitSec 90 {
        & $reset $main
        Set-Caret "14"
        Send-Text "totalArea("
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 2 -What "the parameter info"
        Add-Picture "typescript-parameter-info"
        Send-Keys "esc"
        & $reset $main
        Set-Caret "4:18"
        Send-Keys "ctrl+q"
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 1 -What "the quick documentation"
        Add-Picture "typescript-quick-documentation"
        Send-Keys "esc"
        Set-Verdict -Status note -Observed "read the pictures: 'shapes: Shape[], digits: number' with the first one marked, and the signature with 'Adds up the areas'"
    }

    Invoke-Step -Id "T45.3" -Title "Go to declaration" -Expect "Ctrl+B on totalArea opens shapes.ts" -LimitSec 60 {
        & $reset $main
        Set-Caret "4:18"
        Send-Keys "ctrl+b"
        $there = Wait-Title "shapes\.ts" 15
        Add-Picture "typescript-declaration"
        Set-Checks @(New-Check "shapes.ts in the title" $there.Ok $there.Value) -Look "one line above each declaration, and no 'no usages' above the arrow function in totalArea"
    }

    Invoke-Step -Id "T45.4" -Title "Find Usages" -Expect "the three usages of totalArea in main.ts and fix.ts, without its declaration" -LimitSec 90 {
        & $reset $shapes
        Set-Caret "26:20"
        Send-Keys "alt+f7"
        Wait-ScreenSettled -TimeoutSec 15 -MinSec 3 -What "the usages are listed"
        Add-Picture "typescript-usages"
        # The app names neither the count nor the rows of the Find window.
        Set-Verdict -Status note -Observed "read the picture: '3 usages in 2 files' as a tree by kind, file and line; no declaration among them, and no call under 'Unclassified'"
    }

    Invoke-Step -Id "T45.5" -Title "Rename at the declaration" -Expect "Shift+F6 renames in shapes.ts and in main.ts" -LimitSec 90 {
        & $reset $shapes
        Set-Caret "26:20"
        Send-Keys "shift+f6"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the name can be edited"
        Send-Text "sumOfAreas"
        Add-Picture "typescript-rename-typing"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 15 -MinSec 2 -What "the project is renamed"
        Add-Picture "typescript-renamed"
        Send-Keys "ctrl+s"
        $declared = Wait-GuestFile $shapes 'function sumOfAreas'
        $used = Wait-GuestFile $main 'sumOfAreas\(shapes'
        Send-Keys "ctrl+f4"
        Set-Checks @((New-Check "the new name in shapes.ts" $declared.Ok $declared.Value), (New-Check "the new name in main.ts" $used.Ok $used.Value))
    }

    Invoke-Step -Id "T45.6" -Title "Rename at a use of an imported function" -Expect "the function gets the new name, no 'as' is added to the import" -LimitSec 90 {
        & $reset $main
        Set-Caret "4:18"
        Send-Keys "shift+f6"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the name can be edited"
        Send-Text "sumOfAreas"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 15 -MinSec 2 -What "the project is renamed"
        Add-Picture "typescript-renamed-at-use"
        Send-Keys "ctrl+s"
        $declared = Wait-GuestFile $shapes 'function sumOfAreas'
        Set-Checks @(New-Check "the declaration renamed, no alias" ($declared.Ok -and (Get-GuestText $main) -notmatch ' as sumOfAreas') `
            ((Get-GuestText $main) -split "`r?`n" | Select-Object -First 1))
        Send-Keys "ctrl+f4"
    }

    Invoke-Step -Id "T45.7" -Title "Problems, quick fix, Optimize Imports, reformat" -Expect "the row in Problems; Alt+Enter, Ctrl+Alt+O and Ctrl+Alt+L repair the file" -LimitSec 150 {
        & $reset $fix
        [void](Wait-Name "Project diagnostics: [1-9]*" 30)
        Add-Picture "typescript-error-mark"
        Send-Keys "alt+6"
        $listed = Wait-Name "Cannot find name 'totalAera'*" 30
        Add-Picture "typescript-problems"
        Send-Keys "shift+esc"
        Set-Caret "5:22"
        Send-Keys "alt+enter"
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 1 -What "the quick fixes"
        Add-Picture "typescript-quick-fixes"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 1 -What "the fix is applied"
        Send-Keys "ctrl+alt+o"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the imports are optimized"
        Send-Keys "ctrl+alt+l"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the file is formatted"
        Add-Picture "typescript-repaired"
        Send-Keys "ctrl+s"
        $repaired = Wait-GuestFile $fix '^import \{ Circle, totalArea \} from "\./shapes";\s+const circle = new Circle\(1\);\s+console\.log\(totalArea\(\[circle\], 2\)\);\s*$'
        Set-Checks @((New-Check "the error in Problems" $listed.Ok $listed.Names), (New-Check "the repaired file" $repaired.Ok $repaired.Value))
    }

    Invoke-Step -Id "T45.8" -Title "File structure" -Expect "choosing 'totalArea' in Ctrl+F12 puts the caret on the function" -LimitSec 60 {
        & $reset $shapes
        Send-Keys "ctrl+f12"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 1 -What "the file structure popup"
        Add-Picture "typescript-structure"
        Send-Text "totalArea"
        Wait-ScreenSettled -TimeoutSec 3 -What "the symbol is filtered"
        Send-Keys "enter", "end"
        Send-Text " // VMSTRUCT"
        Send-Keys "ctrl+s"
        $marked = Wait-GuestFile $shapes 'function totalArea[^\r\n]*VMSTRUCT'
        Set-Checks @(New-Check "the caret on totalArea" $marked.Ok $marked.Value)
    }

    Invoke-Step -Id "T45.9" -Title "Call hierarchy" -Expect "Ctrl+Alt+H lists the callers; opening a row raises no error" -LimitSec 90 {
        & $reset $shapes
        Set-Caret "26:20"
        Send-Keys "ctrl+alt+h"
        $callers = Wait-Name "Callers" 30
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 2 -What "the callers are listed"
        Add-Picture "typescript-call-hierarchy"
        $mark = Get-LogMark
        # A caller that nobody calls in turn has no arrow.
        if (Invoke-NamedControl "Expand" -TimeoutSec 3) { Wait-Settled "the row opens" 1 }
        $failed = Wait-LogLine 'callHierarchy/incomingCalls|Cannot read properties' $mark 8
        $onScreen = @(Get-AppElements -TimeoutSec 2 | ForEach-Object { $_.Name }) -like "*failed with message*"
        Add-Picture "typescript-call-hierarchy-expanded"
        Set-Checks @((New-Check "the Hierarchy window" $callers.Ok $callers.Names),
            (New-Check "no error when a caller is opened" (-not $failed.Ok -and -not $onScreen) "$onScreen $($failed.Value)")) `
            -Look "each caller named with its function or a short path, and no message of the server"
    }

    Invoke-Step -Id "T45.10" -Title "package.json: schema error and completion" -Expect "a wrong type is listed, 'scripts' is offered, no server fails to start and Windows shows no error of its own" -LimitSec 240 {
        & $reset $main
        $mark = Get-LogMark
        $file = "$typeScript\package.json"
        Set-GuestFile $file "{`n  `"name`": `"shapes`",`n  `"version`": `"1.0.0`",`n  `"private`": `"yes`",`n`n}`n"
        Open-InApp $file
        Send-Keys "alt+6"
        $typed = Wait-Name "Incorrect type*" 90
        Add-Picture "json-schema-error"
        Send-Keys "shift+esc"
        Set-Caret "5"
        Send-Keys "end"
        Send-Text "`"scr"
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 2 -What "the completion popup"
        Add-Picture "json-completion"
        Send-Keys "enter", "ctrl+s"
        $written = Wait-GuestFile $file '"scripts"'
        # The server of the versions of the packages is downloaded on the side, so its failure comes late.
        # Windows does not show its own window each time.
        [void](Wait-LogLine 'Failed to start language server|initialized.*package-version-server' $mark 60)
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 3 -What "the servers have started or failed"
        $broken = @(Get-AppElements -TimeoutSec 2 | ForEach-Object { $_.Name }) -like "Failed to run *"
        $windows = @(Get-SystemErrorWindows)
        Add-Picture "json-after"
        if ($windows) {
            # OK of the window of Windows, which is in the middle of the screen.
            $size = Get-GuestScreenSize
            Send-Click -X ([int]($size.Width / 2 + 158)) -Y ([int]($size.Height / 2 + 61))
        }
        Set-Checks @((New-Check "'Incorrect type' in Problems" $typed.Ok $typed.Names), (New-Check "'scripts' written by completion" $written.Ok $written.Value),
            (New-Check "no error window of Windows" (-not $windows) ($windows -join '; ')),
            (New-Check "no server that fails to start" (-not $broken) ($broken -join '; ')))
    }

    Invoke-Step -Id "T45.11" -Title "Python in the guest" -Expect "python.org's installer runs without questions" -LimitSec 480 {
        $said = Install-GuestPython
        Set-Check ($said -match 'exit=0') $said.Trim()
    }

    Invoke-Step -Id "T45.12" -Title "Python: the server is downloaded; completion across files" -Expect "the unknown name is marked, 'Circle(2).rad' completes to radius" -LimitSec 240 {
        $script:guestExtraPath = "$pythonHome;$pythonHome\Scripts"
        $script:openProject = ""
        $mark = Get-LogMark
        Start-LanguageProject $python (Get-PythonFiles)
        $script:stepProject = $python
        Open-InApp "$python\main.py"
        # ruff marks errors before the server that completes is there.
        $started = Wait-LogLine 'starting language server process.*basedpyright' $mark 180
        $marked = Wait-Name "Project diagnostics: [1-9]*" 60
        Wait-ScreenSettled -TimeoutSec 30 -MinSec 8 -QuietMs 3000 -What "the server has read the project"
        Add-Picture "python-ready"
        Send-Keys "ctrl+end", "enter"
        Send-Text "Circle(2).rad"
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 2 -What "the completion popup"
        Add-Picture "python-completion"
        Send-Keys "enter", "ctrl+s"
        $written = Wait-GuestFile "$python\main.py" 'Circle\(2\)\.radius'
        [void](Get-GuestGit $python "checkout -q -- .")
        Set-Checks @((New-Check "the Python server starts" $started.Ok "no such line in the log"), (New-Check "an error count" $marked.Ok $marked.Names),
            (New-Check "Circle(2).radius written" $written.Ok (($written.Value -split "`r?`n")[-1]))) `
            -Look "the navigation bar and the status bar whole, and no banner about other editors' servers"
    }

    Invoke-Step -Id "T45.13" -Title "A breakpoint by a click in the gutter" -Expect "a click at the left of line 7, or on its number, sets a red dot" -LimitSec 90 {
        Open-InApp "$python\main.py"
        Set-Caret "7"
        $caret = Get-CaretPoint
        # The dot is at the left of the line numbers, this far from the first column of the text.
        $number = $caret.X - 29
        $dot = $caret.X - 58
        Set-Caret "1"
        Send-Click -X $number -Y $caret.Y
        Wait-ScreenSettled -TimeoutSec 3 -What "the click on the line number"
        $byNumber = Test-BreakpointDot $dot $caret.Y
        Add-Picture "python-click-on-line-number"
        if (-not $byNumber) {
            Set-Caret "1"
            Move-Pointer -X $dot -Y $caret.Y
            Send-Click -X $dot -Y $caret.Y
            Wait-ScreenSettled -TimeoutSec 3 -What "the click left of the line number"
        }
        $byDot = Test-BreakpointDot $dot $caret.Y
        Add-Picture "python-breakpoint"
        Set-Checks @((New-Check "a breakpoint after the click left of the number" $byDot "no red dot"),
            (New-Check "a breakpoint after the click on the number, as IntelliJ does" $byNumber "the click selected the line"))
    }

    Invoke-Step -Id "T45.14" -Title "Debug with debugpy: Shift+F9, variables, Evaluate, step over" -Expect "the program stops at the breakpoint; count is 1; F8 gives label" -LimitSec 240 {
        Open-InApp "$python\main.py"
        Send-Keys "shift+f9"
        $stopped = Wait-Name "Add to Watches" 150
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the variables"
        Add-Picture "python-stopped"
        $count = Get-Evaluated "count"
        Send-Keys "f8"
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 4 -What "one line further"
        Add-Picture "python-stepped"
        $label = Get-Evaluated "label"
        Set-Checks @((New-Check "a stop within 150 s" $stopped.Ok "after $($stopped.Seconds) s: $($stopped.Names)"),
            (New-Check "count = 1" ($count.Name -eq "count = 1") $count.Name), (New-Check "label = '1 circles'" ($label.Name -eq "label = '1 circles'") $label.Name)) `
            -Look "frames with their line numbers readable; values beside the code at the end of the lines, the code still readable, and still there after the step"
    }

    Invoke-Step -Id "T45.15" -Title "Debug Console: completion of a member" -Expect "after 'shapes[0].' the list offers the members of the circle" -LimitSec 90 {
        Select-Named "Console"
        $bar = Get-ControlPoint "Status bar" 8
        if (-not $bar) { throw "there is no status bar to find the console's field from" }
        # The field for the expression has no name: it is just above the status bar, in the right half.
        Send-Click -X ([int]((Get-GuestScreenSize).Width * 0.62)) -Y ($bar.Y - 31)
        Send-Text "shapes[0]."
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 2 -What "the completion list"
        Add-Picture "python-console-completion"
        Send-Keys "tab"
        Wait-ScreenSettled -TimeoutSec 3 -What "the first offer is taken"
        Set-GuestClipboard "nothing"
        Send-Keys "ctrl+a", "ctrl+c"
        $typed = Get-GuestClipboard
        Send-Keys "delete"
        Set-Checks @(New-Check "shapes[0].radius or shapes[0].area" ($typed -match '^shapes\[0\]\.(radius|area)') $typed)
    }

    Invoke-Step -Id "T45.16" -Title "A conditional breakpoint" -Expect "with 'count == 3', Resume stops when count is 3" -LimitSec 120 {
        Send-Keys "ctrl+shift+f8"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Breakpoints dialog"
        Select-Named "main.py:7"
        Send-Keys "right"
        Send-Text "count == 3"
        Add-Picture "python-condition"
        Select-Named "Done"
        Send-Keys "f9"
        Wait-ScreenSettled -TimeoutSec 15 -MinSec 4 -What "the next stop"
        Add-Picture "python-conditional-stop"
        $count = Get-Evaluated "count"
        Set-Checks @(New-Check "count = 3" ($count.Name -eq "count = 3") $count.Name)
    }

    Invoke-Step -Id "T45.17" -Title "An exception breakpoint" -Expect "with Raised Exceptions, the program stops in fail() and says that it is a KeyError" -LimitSec 120 {
        Send-Keys "ctrl+shift+f8"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Breakpoints dialog"
        $row = Get-ControlPoint "Raised Exceptions" 8
        if (-not $row) { throw "the dialog has no 'Raised Exceptions'" }
        # The row has the name; its check box is at its left.
        Send-Click -X ($row.X - 137) -Y $row.Y
        Add-Picture "python-exception-breakpoint"
        Select-Named "Done"
        Send-Keys "f9"
        Wait-ScreenSettled -TimeoutSec 15 -MinSec 4 -What "the stop at the exception"
        Add-Picture "python-exception-stop"
        $values = Get-Evaluated "values"
        Send-Keys "ctrl+f2"
        Wait-ScreenSettled -TimeoutSec 8 -What "the session is stopped"
        # The exception has no name for UI Automation.
        Set-Checks @(New-Check "a stop in fail()" ($values.Name -like "values = *'a': 1*") $values.Name) `
            -Look "'KeyError: 'b'' at the top of the variables and beside the line, in 'python-exception-stop'"
    }

    Invoke-Step -Id "T45.18" -Title "Rust: rustup, rust-analyzer, completion" -Expect "rustup with a minimal toolchain; the type error is marked, 'circles[0].rad' completes" -LimitSec 420 {
        Install-GuestRust
        $script:guestExtraPath = "$guestHome\.cargo\bin"
        Start-LanguageProject $rust (Get-RustFiles)
        $script:stepProject = $rust
        Open-InApp "$rust\src\main.rs"
        $marked = Wait-Name "Project diagnostics: [1-9]*" 180
        Add-Picture "rust-ready"
        Set-Caret "14"
        Send-Keys "end", "enter"
        Send-Text "circles[0].rad"
        Wait-ScreenSettled -TimeoutSec 15 -MinSec 3 -What "the completion popup"
        Add-Picture "rust-completion"
        Send-Keys "enter", "ctrl+s"
        $written = Wait-GuestFile "$rust\src\main.rs" 'circles\[0\]\.radius'
        Set-Checks @((New-Check "an error count" $marked.Ok $marked.Names), (New-Check "circles[0].radius written" $written.Ok $written.Value))
    }

    Invoke-Step -Id "T45.19" -Title "Rust: debug with CodeLLDB" -Expect "a stop at the breakpoint; total is 15.7" -LimitSec 300 {
        [void](Get-GuestGit $rust "checkout -q -- .")
        $file = "$rust\src\main.rs"
        Set-GuestFile $file ((Get-GuestText $file) -replace 'let label: String', 'let label')
        Open-InApp $file
        Set-Caret "14"
        Send-Keys "ctrl+f8", "shift+f9"
        $stopped = Wait-Name "Add to Watches" 240
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the variables"
        Add-Picture "rust-stopped"
        $total = Get-Evaluated "total"
        Send-Keys "ctrl+f2"
        Wait-ScreenSettled -TimeoutSec 8 -What "the session is stopped"
        Set-Checks @((New-Check "a stop" $stopped.Ok "after $($stopped.Seconds) s: $($stopped.Names)"),
            (New-Check "total = 15.7..." ($total.Name -like "total = 15.7*") "$(if ($total.Name) { $total.Name } else { 'no value: read the picture evaluate-total' })"))
    }

    Stop-App
    $script:openProject = ""
    $script:guestExtraPath = ""
    $app.ExpectedErrors = $expected
    Set-GuestSettings
}

# ---------------------------------------------------------------- T46 to T50, what is new in 1.0.1

# The pixels of two pictures that differ, above the line -Bottom: the taskbar below it has a clock.
function Get-PictureDifference {
    param([string]$First, [string]$Second, [int]$Bottom = 720)
    Add-Type -AssemblyName System.Drawing
    $one = [System.Drawing.Bitmap]::new($First)
    $two = [System.Drawing.Bitmap]::new($Second)
    try {
        if ($one.Width -ne $two.Width -or $one.Height -ne $two.Height) { return [int]::MaxValue }
        $height = [math]::Min($Bottom, $one.Height)
        $area = [System.Drawing.Rectangle]::new(0, 0, $one.Width, $height)
        $rows = foreach ($picture in $one, $two) {
            $data = $picture.LockBits($area, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
            $bytes = [byte[]]::new($data.Stride * $height)
            [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $bytes, 0, $bytes.Length)
            $picture.UnlockBits($data)
            , $bytes
        }
        $count = 0
        for ($at = 0; $at -lt $rows[0].Length; $at += 4) {
            if ($rows[0][$at] -ne $rows[1][$at] -or $rows[0][$at + 1] -ne $rows[1][$at + 1] -or $rows[0][$at + 2] -ne $rows[1][$at + 2]) { $count++ }
        }
        $count
    } finally { $one.Dispose(); $two.Dispose() }
}

# The last picture of the step, by its path.
function Get-LastPicture { Join-Path $shots $script:pictures[$script:pictures.Count - 1] }

# The window at this zoom, by the keys a user has. The steps are those of the app.
function Set-Zoom {
    param([int]$Percent)
    $steps = 75, 80, 90, 100, 110, 125, 150, 175, 200
    $count = [array]::IndexOf($steps, $Percent) - 3
    Send-Keys "alt+shift+0"
    Wait-ScreenSettled -TimeoutSec 8 -MinSec 1 -What "the window at 100 percent"
    for ($i = 0; $i -lt [math]::Abs($count); $i++) {
        Send-Keys $(if ($count -gt 0) { "alt+shift+equals" } else { "alt+shift+minus" })
        Wait-ScreenSettled -TimeoutSec 6 -What "one zoom step"
    }
    Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the window at $Percent percent"
}

function Get-ZoomSetting {
    if ((Get-SettingsText) -match '"ide_zoom"\s*:\s*(\d+)') { [int]$Matches[1] } else { 100 }
}

# The app's window over the whole screen again.
function Show-Maximized {
    $code = $script:GuestTypes + "`n" + $script:GuestWindowOf + "`n" + @'
[void][VmTest.Windows]::ShowWindow((Get-MainWindow 'feathercode'), 3)
'@
    [void](Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $code)
    Wait-Settled "the maximized window" 2
}

function Wait-Settled {
    param([string]$What = "the screen", [double]$Min = 1)
    Wait-ScreenSettled -TimeoutSec 10 -MinSec $Min -What $What
}

# Where the app's window is on the guest's screen.
function Get-WindowRect {
    $code = $script:GuestTypes + "`n" + $script:GuestWindowOf + "`n" + @'
[void][VmTest.Windows]::SetProcessDPIAware()
$window = Get-MainWindow 'feathercode'
$rect = New-Object VmTest.Windows+Rect
[void][VmTest.Windows]::GetWindowRect($window, [ref]$rect)
"rect=$($rect.Left),$($rect.Top),$($rect.Right),$($rect.Bottom)"
'@
    $run = Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $code
    if ($run.Output -notmatch 'rect=(-?\d+),(-?\d+),(-?\d+),(-?\d+)') { throw "no window of the app: $($run.Output) $($run.Stderr)" }
    [pscustomobject]@{ Left = [int]$Matches[1]; Top = [int]$Matches[2]; Right = [int]$Matches[3]; Bottom = [int]$Matches[4] }
}

# A project with something in every window that the zoom is looked at in.
function Start-NewsProject {
    param([string]$Project, [hashtable]$Settings = @{}, [hashtable]$Files = @{}, [string]$Keymap = "")
    $all = [ordered]@{
        "src/inventory.py" = (@("from dataclasses import dataclass", "", "", "@dataclass", "class Item:", "    name: str", "    count: int = 0", "", "") +
            @(1..40 | ForEach-Object { "def restock_shelf_$_(items: list[Item], amount: int) -> int:`n    return sum(item.count + amount for item in items)`n" })) -join "`n"
        "README.md" = "# Inventory`n`nA **small** shop.`n`n- one`n- two`n`n| Name | Count |`n| --- | ---: |`n| Apple | 3 |`n`n``````python`nprint('hello')`n```````n"
        "a-rather-long-file-name-that-must-not-be-cut-off-badly.txt" = "long`n"
        "notes.md" = "notes`n"
        ".gitignore" = "*.log`n"
    }
    foreach ($name in $Files.Keys) { $all[$name] = $Files[$name] }
    $script = @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'Start the inventory'
$bare = "$project.git"
if (Test-Path $bare) { Remove-Item $bare -Recurse -Force }
Invoke-Git clone -q --bare . $bare
Invoke-Git remote add origin $bare
Invoke-Git push -q -u origin main
Add-Content README.md 'A second line for the shop.'
Invoke-Git commit -q -am 'Say more about the shop'
Add-Content src/inventory.py '# a change that is not committed'
Set-File 'new-file.txt' 'not added yet'
'@
    Install-IfMissing
    if (-not $script:gitProblem) { Install-GuestGit }
    Start-PackageProject $Project (Get-Fixture -Project $Project -Files $all -GitFolder $script:guestGit -Script $script) -Settings $Settings -Keymap $Keymap
}

# The views of the zoom steps. Each opens, is pictured and closes. No closures: they would not see the
# functions of this script.
function Open-ZoomToolWindow {
    param([string]$Key)
    Send-Keys $Key
    Wait-Settled "the tool window of $Key"
}

function Close-ZoomDocks {
    # Shift+Escape first: a terminal with the focus keeps Ctrl+Shift+A, and the command would be typed
    # into the shell.
    Send-Keys "shift+esc", "esc"
    Invoke-Palette "workspace: close all docks"
    Wait-Settled "the tool windows close"
}

function Close-ZoomDialog {
    Send-Keys "esc"
    Wait-Settled "the dialog closes"
    Send-Keys "esc"
}

function Get-ZoomViews {
    param([string]$Project)
    $script:zoomFile = "$Project\src\inventory.py"
    [ordered]@{
        "project"           = @{ Open = { Open-InApp $script:zoomFile; Invoke-Palette "project panel: toggle focus" }; Close = { Close-ZoomDocks } }
        "commit"            = @{ Open = { Open-ZoomToolWindow "alt+0" }; Close = { Close-ZoomDocks } }
        "git-log"           = @{ Open = { Open-ZoomToolWindow "alt+9" }; Close = { Close-ZoomDocks } }
        "debug"             = @{ Open = { Open-ZoomToolWindow "alt+5" }; Close = { Close-ZoomDocks } }
        "database"          = @{ Open = { Invoke-Palette "feather database: toggle focus" }; Close = { Close-ZoomDocks } }
        "agent-sessions"    = @{ Open = { Invoke-Palette "feather agent sessions: toggle focus" }; Close = { Invoke-Palette "feather agent sessions: toggle focus" } }
        "terminal"          = @{ Open = { Open-ZoomToolWindow "alt+f12"; Wait-Settled "the prompt" 3 }; Close = { Close-ZoomDocks } }
        "structure"         = @{ Open = { Open-InApp $script:zoomFile; Open-ZoomToolWindow "alt+7" }; Close = { Close-ZoomDocks } }
        "settings"          = @{ Open = { Send-Keys "ctrl+alt+s"; Wait-Settled "Settings" 3 }; Close = { Send-Keys "esc"; Wait-Settled "Settings closes" } }
        "find-in-files"     = @{ Open = { Send-Keys "ctrl+shift+f"; Wait-Settled "Find in Files"; Send-Text "count"; Wait-Settled "the hits" 2 }; Close = { Close-ZoomDialog } }
        "search-everywhere" = @{ Open = { Send-Keys "shift", "shift"; Wait-Settled "Search Everywhere"; Send-Text "inv"; Wait-Settled "the hits" 2 }; Close = { Close-ZoomDialog } }
        "commit-dialog"     = @{ Open = { Send-Keys "ctrl+k"; Wait-Settled "the commit dialog" 2 }; Close = { Close-ZoomDocks } }
        "push-dialog"       = @{ Open = { Send-Keys "ctrl+shift+k"; Wait-Settled "Push Commits" 3 }; Close = { Close-ZoomDialog } }
        "menu"              = @{ Open = { Send-Keys "f10"; Wait-Settled "the main menu" }; Close = { Send-Keys "esc", "esc"; Wait-Settled "the menu closes" } }
        # Up from the top goes to the last entry: a menu that is higher than the window has to show it.
        "menu-end"          = @{ Open = { Send-Keys "f10"; Wait-Settled "the main menu"; Send-Keys "up"; Wait-Settled "the last entry" }; Close = { Send-Keys "esc", "esc"; Wait-Settled "the menu closes" } }
        "tooltip"           = @{ Open = {
                $search = Get-ControlPoint "Search Everywhere" 5
                if ($search) { Move-Pointer -X $search.X -Y $search.Y }
                Wait-Settled "the tooltip" 2
            }; Close = { Move-Pointer -X 500 -Y 300; Wait-Settled "the tooltip goes" }
        }
    }
}

function Add-ZoomPictures {
    param([string]$Project, [int]$Percent, [string[]]$Only)
    Set-Zoom $Percent
    $views = Get-ZoomViews $Project
    $failed = @()
    foreach ($name in $views.Keys) {
        if ($Only -and $Only -notcontains $name) { continue }
        try {
            & $views[$name].Open
            Add-Picture "zoom$Percent-$name"
            & $views[$name].Close
        } catch {
            $failed += "${name}: $($_.Exception.Message)"
            Send-Keys "esc", "esc", "shift+esc"
        }
    }
    $failed
}

# The name of the control that has the keyboard, as UI Automation gives it.
function Get-FocusedName {
    $code = @'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
"focused=$([System.Windows.Automation.AutomationElement]::FocusedElement.Current.Name)"
'@
    $said = Invoke-GuestCode -Code $code
    if ($said -match '(?m)^focused=(.*?)\s*$') { $Matches[1] } else { "" }
}

# Tab until the button has the keyboard. The names on the way are in $script:tabbed.
function Set-FocusByTab {
    param([string]$Name, [int]$Most = 20)
    $script:tabbed = @()
    for ($i = 0; $i -lt $Most; $i++) {
        Send-Keys "tab"
        $focused = Get-FocusedName
        $script:tabbed += $focused
        if ($focused -like $Name) { return $true }
    }
    $false
}

function Invoke-NewZoomGroup {
    $project = "$guestHome\Documents\Feather zoom"
    Start-PackageGroup -Minutes 45
    $screen = Get-GuestScreenSize
    $tag = "$($screen.Width)x$($screen.Height)"

    Invoke-Step -Id "T46.0" -Title "A project for the zoom, on a $tag screen" -Expect "the app opens it" -LimitSec 150 -Setup {
        Start-NewsProject $project
        Set-Check $true "project opened on $tag"
    }

    # On a large screen only the ends are looked at.
    $percents = if ($screen.Width -gt 1280) { 100, 200 } else { 75, 100, 125, 150, 200 }
    foreach ($percent in $percents) {
        Invoke-Step -Id "T46.$percent" -Title "Zoom $percent percent: the windows and dialogs, $tag" -Expect "nothing cut, overlapping, or off the screen" -LimitSec 420 {
            $failed = @(Add-ZoomPictures $project $percent)
            $setting = Get-ZoomSetting
            Set-Verdict -Status $(if ($failed -or $setting -ne $percent) { "fail" } else { "note" }) `
                -Observed "ide_zoom $setting; views that did not open: $($failed -join ' | '); read the pictures for clipped text, low rows, small icons, overlaps and things off the screen"
        }
    }

    Invoke-Step -Id "T46.1" -Title "The zoom bubble, and the zoom after a restart" -Expect "a bubble says the percent; 125 percent is kept after a restart" -LimitSec 120 {
        Set-Zoom 100
        Send-Keys "alt+shift+equals"
        Start-Sleep -Milliseconds 300
        Add-Picture "zoom-bubble-110"
        Send-Keys "alt+shift+equals"
        Wait-Settled "125 percent" 2
        Add-Picture "zoom-before-restart"
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        Wait-Settled "the restarted window" 3
        Add-Picture "zoom-after-restart"
        $kept = Get-ZoomSetting
        Send-Keys "alt+shift+0"
        Wait-Settled "100 percent" 2
        Set-Checks @(New-Check "125 percent after a restart" ($kept -eq 125) "$kept") -Look "the bubble 'Zoom: 110%' with 'Reset', and the same size before and after the restart"
    }

    Invoke-Step -Id "T46.2" -Title "The code alone: Alt+Shift+. and , and Ctrl with the wheel" -Expect "only the code grows; the wheel only with mouse_wheel_zoom" -LimitSec 150 {
        Set-Zoom 100
        Open-InApp "$project\src\inventory.py"
        Add-Picture "code-size-before"
        $before = Get-LastPicture
        Send-Keys "alt+shift+period", "alt+shift+period", "alt+shift+period"
        Wait-Settled "larger code" 3
        Add-Picture "code-size-larger"
        Send-Keys "alt+shift+comma", "alt+shift+comma", "alt+shift+comma"
        Wait-Settled "the code as before" 3
        Add-Picture "code-size-back"
        $back = Get-PictureDifference $before (Get-LastPicture)
        $wheel = {
            Move-Pointer -X 600 -Y 300
            Invoke-Device Keyboard PressKey @{ KeyCode = [uint32]0x11 }
            try { Send-Scroll 3 } finally { Invoke-Device Keyboard ReleaseKey @{ KeyCode = [uint32]0x11 } }
            Wait-Settled "the wheel" 2
        }
        & $wheel
        Add-Picture "wheel-without-setting"
        Set-GuestSettings @{ mouse_wheel_zoom = $true }
        Wait-Settled "the setting is read" 3
        & $wheel
        Add-Picture "wheel-with-setting"
        Set-GuestSettings
        Wait-Settled "the settings without it" 2
        Send-Keys "ctrl+home"
        Set-Checks @(New-Check "the same picture after three steps larger and three smaller" ($back -lt 2000) "$back pixels differ") `
            -Look "larger code in 'code-size-larger' with the rest unchanged; the wheel zooms the code only in 'wheel-with-setting'"
    }

    Invoke-Step -Id "T46.3" -Title "The title bar at 150 percent: drag, maximize, its buttons" -Expect "the window moves when the empty title bar is dragged" -LimitSec 100 {
        Set-Zoom 150
        $window = Set-GuestWindowSize -ProcessName "feathercode" -Width ([int]($screen.Width * 0.8)) -Height ([int]($screen.Height * 0.75))
        Wait-Settled "a smaller window" 2
        Add-Picture "title-bar-150-small"
        $from = Get-WindowRect
        # The bar has little empty room at this zoom: between the last button of the main toolbar and
        # those of the window, and at the left end.
        $search = Get-ControlPoint "Search Everywhere" 5
        $points = @(if ($search) { $search.X + 30 }) + @(($from.Left + 14), [int](($from.Left + $from.Right) / 2))
        foreach ($grab in $points) {
            Send-Drag -FromX $grab -FromY ($from.Top + 20) -ToX ($grab - 60) -ToY ($from.Top + 80)
            Wait-Settled "the window has moved" 2
            $to = Get-WindowRect
            if ($to.Left -ne $from.Left -or $to.Top -ne $from.Top) { break }
        }
        Add-Picture "title-bar-150-dragged"
        Set-Zoom 100
        Show-Maximized
        # A button that the bar has cut off keeps its name, so only the picture says whether it is there.
        Set-Checks @(New-Check "the window moved by a drag of the empty title bar" ($to.Left -ne $from.Left -or $to.Top -ne $from.Top) "from $($from.Left),$($from.Top) to $($to.Left),$($to.Top), tried at x $($points -join ', ')") `
            -Look "the buttons of the title bar are whole and in line, and the main menu button and the project are at its left end"
    }

    Invoke-Step -Id "T46.4" -Title "Background Image: Tab to Cancel and press Enter" -Expect "nothing is saved" -LimitSec 150 {
        Set-GuestSettings
        New-GuestPicture "$guestHome\Pictures\keys.png" 800 450
        Open-InApp "$project\src\inventory.py"
        Invoke-Palette "set background image"
        Send-Text "$guestHome\Pictures\keys.png"
        Wait-Settled "the preview" 3
        $there = Set-FocusByTab "Cancel"
        Add-Picture "dialog-keys-cancel-focused"
        Send-Keys "enter"
        Wait-Settled "the dialog closes" 3
        Add-Picture "dialog-keys-after-cancel"
        $text = Get-SettingsText
        $open = [bool](Get-ControlPoint "Clear and Close" 2)
        if ($open) { Send-Keys "esc" }
        Set-Checks @((New-Check "Tab reaches 'Cancel'" $there ($script:tabbed -join ', ')), (New-Check "the dialog is closed" (-not $open) "still open"),
            (New-Check "no picture in the settings" ($text -notmatch 'keys\.png') $text)) -Look "the focus ring on Cancel, and no picture behind the code afterwards"
    }

    Invoke-Step -Id "T46.5" -Title "Background Image: Tab to Clear and Close and press Enter" -Expect "the picture is taken away" -LimitSec 150 {
        New-GuestPicture "$guestHome\Pictures\keys.png" 800 450
        Set-Backdrop "$guestHome\Pictures\keys.png" @{ opacity = 40 }
        Open-InApp "$project\src\inventory.py"
        Add-Picture "dialog-keys-with-picture"
        Invoke-Palette "set background image"
        Wait-Settled "the preview" 3
        $there = Set-FocusByTab "Clear and Close"
        Add-Picture "dialog-keys-clear-focused"
        Send-Keys "enter"
        Wait-Settled "the dialog closes" 3
        Add-Picture "dialog-keys-after-clear"
        $text = Get-SettingsText
        $open = [bool](Get-ControlPoint "Clear and Close" 2)
        if ($open) { Send-Keys "esc" }
        Set-GuestSettings
        Set-Checks @((New-Check "Tab reaches 'Clear and Close'" $there ($script:tabbed -join ', ')), (New-Check "the dialog is closed" (-not $open) "still open"),
            (New-Check "no picture in the settings" ($text -notmatch 'keys\.png') $text)) -Look "the picture is gone behind the code"
    }

    Invoke-Step -Id "T46.6" -Title "A new file, then a deleted file, in a Git project" -Expect "'Add to Git', then 'Remove from Git', each answered" -LimitSec 180 {
        Set-GuestSettings
        Open-InApp "$project\src\inventory.py"
        Invoke-Palette "workspace: close all docks"
        Select-ProjectEntry "src"
        Send-Keys "alt+insert"
        Wait-Settled "the New menu"
        Send-Keys "enter"
        Wait-Settled "the name"
        Send-Text "made.txt"
        Send-Keys "enter"
        # The questions of the app have no names for UI Automation: the pictures show them, and git the answers.
        Wait-Settled "the question about the new file" 4
        Add-Picture "file-question-add"
        Send-Keys "enter"
        Wait-Settled "answered" 3
        $status = Get-GuestGit $project "status --short"
        Select-ProjectEntry "notes"
        Send-Keys "delete"
        Wait-Settled "the question before the delete" 2
        Add-Picture "file-question-before-delete"
        Send-Keys "enter"
        Wait-Settled "the question about the deleted file" 4
        Add-Picture "file-question-remove"
        Send-Keys "enter"
        Wait-Settled "answered" 3
        $after = Get-GuestGit $project "status --short"
        Add-Picture "file-question-done"
        Set-Checks @((New-Check "the new file added to Git by the answer" ($status -match 'A\s+(src/)?made\.txt') $status),
            (New-Check "the deleted file removed from Git by the answer" ($after -match '(?m)^D\s+notes\.md') $after)) `
            -Look "'Add to Git' with src/made.txt, later 'Remove from Git' with notes.md, one question at a time"
    }

    Set-Zoom 100
    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T47, background image

# A gradient with a grid and marked corners, so that a seam, a second layer or a wrong place shows.
function New-GuestPicture {
    param([string]$Path, [int]$Width, [int]$Height, [int]$Blue = 40)
    $code = @'
Add-Type -AssemblyName System.Drawing
$width = __WIDTH__; $height = __HEIGHT__
$picture = New-Object System.Drawing.Bitmap $width, $height
$graphics = [System.Drawing.Graphics]::FromImage($picture)
$area = New-Object System.Drawing.Rectangle 0, 0, $width, $height
$brush = New-Object System.Drawing.Drawing2D.LinearGradientBrush $area, ([System.Drawing.Color]::FromArgb(255, 0, __BLUE__)), ([System.Drawing.Color]::FromArgb(0, 255, __BLUE__)), 35.0
$graphics.FillRectangle($brush, $area)
$pen = New-Object System.Drawing.Pen ([System.Drawing.Color]::White), 2
for ($x = 0; $x -le $width; $x += 100) { $graphics.DrawLine($pen, $x, 0, $x, $height) }
for ($y = 0; $y -le $height; $y += 100) { $graphics.DrawLine($pen, 0, $y, $width, $y) }
$font = New-Object System.Drawing.Font 'Segoe UI', 48
$white = [System.Drawing.Brushes]::White
$graphics.DrawString('TOP LEFT', $font, $white, 10, 10)
$graphics.DrawString('TOP RIGHT', $font, $white, $width - 360, 10)
$graphics.DrawString('BOTTOM LEFT', $font, $white, 10, $height - 100)
$graphics.DrawString('BOTTOM RIGHT', $font, $white, $width - 480, $height - 100)
$graphics.FillEllipse([System.Drawing.Brushes]::Black, $width / 2 - 60, $height / 2 - 60, 120, 120)
New-Item -ItemType Directory -Force (Split-Path -Parent '__PATH__') | Out-Null
$picture.Save('__PATH__', [System.Drawing.Imaging.ImageFormat]::Png)
'@.Replace('__PATH__', $Path).Replace('__WIDTH__', "$Width").Replace('__HEIGHT__', "$Height").Replace('__BLUE__', "$Blue")
    [void](Invoke-GuestCode -Code $code -TimeoutSec 120)
}

# The settings with this picture behind the editor and the tool windows.
function Set-Backdrop {
    param([string]$Path, [hashtable]$Options = @{}, [hashtable]$Extra = @{})
    $image = @{ image = $Path.Replace('\', '/'); opacity = 50; fill = "scale"; place = "center"; mirror_horizontally = $false; mirror_vertically = $false }
    foreach ($key in $Options.Keys) { $image[$key] = $Options[$key] }
    $settings = @{ cursor_blink = $false; background_image = @{ editor_and_tools = $image } }
    foreach ($key in $Extra.Keys) { $settings[$key] = $Extra[$key] }
    Set-GuestSettings $settings
    Wait-Settled "the picture is read" 3
}

# Typing and scrolling, then the app's own histogram of the time from input to the drawn frame.
function Measure-Frames {
    param([string]$Project, [string]$Name)
    Close-AllWindows
    $script:openProject = ""
    Start-Feather $Project
    Open-InApp "$Project\src\inventory.py"
    Send-Keys "ctrl+home"
    Move-Pointer -X 600 -Y 350
    foreach ($i in 1..30) { Send-Scroll -3 }
    foreach ($i in 1..30) { Send-Scroll 3 }
    Send-Keys "ctrl+end", "enter"
    Send-Text "# the quick brown fox jumps over the lazy dog and counts the shelves again and again"
    Wait-Settled "the typing is drawn" 2
    Add-Picture "frames-$Name"
    Invoke-Palette "dev: dump input latency histogram"
    Wait-Settled "the report" 3
    Send-Keys "ctrl+a"
    Set-GuestClipboard "nothing"
    Send-Keys "ctrl+c"
    $report = Get-GuestClipboard
    Set-Content (Join-Path $logs "frames-$Name.txt") $report
    Add-Picture "frames-$Name-report"
    Send-Keys "ctrl+f4"
    # The report was never saved, so closing it asks.
    if ((Wait-Question "save").Asked) { Send-Answer "Don't Save" }
    [void](Get-GuestGit $Project "checkout -q -- src/inventory.py")
    $report
}

function Invoke-NewBackdropGroup {
    $project = "$guestHome\Documents\Feather backdrop"
    $pictures = "$guestHome\Pictures"
    $grid = "$pictures\grid.png"
    $large = "$pictures\large.png"
    $small = "$pictures\small.png"
    $inventory = "$project\src\inventory.py"
    Start-PackageGroup -Minutes 45

    Invoke-Step -Id "T47.0" -Title "A project and made-up pictures" -Expect "the app opens it" -LimitSec 240 -Setup {
        New-GuestPicture $grid 1600 900
        New-GuestPicture $large 3840 2160
        New-GuestPicture $small 500 300
        Start-NewsProject $project -Settings @{ cursor_blink = $false } -Files @{ "grid.png" = "" }
        [void](Invoke-GuestCode -Code "Copy-Item '$grid' '$project\grid.png' -Force")
        Open-InApp $inventory
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T47.1" -Title "The dialog from Find Action, by keyboard only" -Expect "path, Tab to the opacity, Page Up, Enter: the picture shows at 25" -LimitSec 120 {
        Open-InApp $inventory
        Send-Keys "ctrl+home"
        Move-Pointer -X 700 -Y 500
        Wait-Settled "before any picture" 3
        Add-Picture "backdrop-before"
        Copy-Item (Get-LastPicture) (Join-Path $logs "backdrop-before.png") -Force
        Invoke-Palette "set background image"
        Add-Picture "backdrop-dialog-empty"
        Send-Text $grid
        Wait-Settled "the preview" 3
        Add-Picture "backdrop-dialog-preview"
        Send-Keys "tab", "tab"
        Send-Keys "pgup"
        Wait-Settled "the opacity" 1
        Add-Picture "backdrop-dialog-keyboard"
        Send-Keys "enter"
        $written = Wait-Value "the setting" { Get-SettingsText } { param($text) $text -match '"image"\s*:\s*"[^"]*grid\.png"' } 15
        Wait-Settled "the picture behind the code" 3
        Add-Picture "backdrop-set-by-keyboard"
        Set-Checks @(
            (New-Check "the path written to the settings" $written.Ok $written.Value),
            (New-Check "opacity 25 by Page Up" ($written.Value -match '"opacity"\s*:\s*25') $written.Value)) -Look "the keyboard focus is seen in the dialog; the picture is behind the code"
    }

    Invoke-Step -Id "T47.2" -Title "The dialog from Settings and from a picture in the Project window" -Expect "both open it; the picture's path is filled in" -LimitSec 150 {
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        Send-Text "background image"
        Wait-Settled "the search" 2
        Add-Picture "backdrop-settings-search"
        # The last character of the name is an ellipsis; this file is ASCII.
        Select-Named "Background Image?"
        $fromSettings = [bool](Get-ControlPoint "Browse*" 6)
        Add-Picture "backdrop-dialog-from-settings"
        Send-Keys "esc"
        Wait-Settled "the dialog closes"
        Send-Keys "esc"
        Wait-Settled "Settings closes"
        # The rows of the tree have no names here: the row is found by typing, and its menu by its key.
        Select-ProjectEntry "grid"
        Send-Keys "menu"
        Wait-Settled "the menu of grid.png" 1
        Add-Picture "backdrop-picture-menu"
        Select-Named "Set Background Image"
        $fromProject = [bool](Get-ControlPoint "Browse*" 6)
        Add-Picture "backdrop-dialog-from-project"
        Send-Keys "esc"
        Wait-Settled "the dialog closes"
        Set-Checks @((New-Check "'Browse' in the dialog opened from Settings" $fromSettings "none"),
            (New-Check "'Browse' in the dialog opened from the Project window" $fromProject "none"))
    }

    Invoke-Step -Id "T47.3" -Title "Opacity 15, 50, 100 and the fills" -Expect "one layer, no seam; copies only with tile" -LimitSec 240 {
        Open-InApp $inventory
        foreach ($opacity in 15, 50, 100) {
            Set-Backdrop $grid @{ opacity = $opacity }
            Add-Picture "backdrop-opacity-$opacity"
        }
        Set-Backdrop $small @{ fill = "once"; place = "bottom_right" }
        Add-Picture "backdrop-once-bottom-right"
        Set-Backdrop $small @{ fill = "once"; place = "top_left" }
        Add-Picture "backdrop-once-top-left"
        Set-Backdrop $small @{ fill = "tile" }
        Add-Picture "backdrop-tile"
        Set-Backdrop $small @{ fill = "once"; place = "center"; mirror_horizontally = $true; mirror_vertically = $true }
        Add-Picture "backdrop-mirrored-both"
        Set-Verdict -Status note -Observed "read the pictures: the whole window has one layer of the picture without a seam between editor, tool windows and tabs; at 100 the text; the corner of the place; the letters mirrored in both ways"
    }

    Invoke-Step -Id "T47.4" -Title "Dark and light, split editors, sticky scroll, minimap" -Expect "the picture stays one layer and the text stays readable" -LimitSec 180 {
        Open-InApp $inventory
        Set-Backdrop $grid @{ opacity = 30 } @{ theme = @{ mode = "light"; light = "Material Lighter Contrast"; dark = "Material Oceanic Contrast" } }
        Add-Picture "backdrop-light"
        Set-Backdrop $grid @{ opacity = 30 } @{ sticky_scroll = @{ enabled = $true }; minimap = @{ show = "always" } }
        Send-Keys "ctrl+g"
        Send-Text "100"
        Send-Keys "enter"
        Wait-Settled "scrolled" 2
        Add-Picture "backdrop-sticky-minimap"
        Invoke-Palette "pane: split right"
        Open-InApp "$project\README.md"
        Add-Picture "backdrop-split"
        Invoke-Palette "pane: close all items"
        Set-Verdict -Status note -Observed "read the pictures: light theme, sticky lines, minimap and two editors have one layer of the picture"
    }

    Invoke-Step -Id "T47.5" -Title "Tool windows: docked, floating, maximized; terminal; Markdown preview; agents" -Expect "each shows the picture once, in its place" -LimitSec 240 {
        Set-Backdrop $grid @{ opacity = 30 }
        Open-InApp $inventory
        Invoke-Palette "workspace: close all docks"
        Send-Keys "alt+f12"
        Wait-Settled "the terminal" 4
        Add-Picture "backdrop-terminal"
        Invoke-Palette "workspace: close all docks"
        # Only the Project window is open: "Options" is then its button.
        Invoke-Palette "project panel: toggle focus"
        Set-ViewMode "Float"
        Wait-Settled "a floating window" 2
        Add-Picture "backdrop-floating"
        Set-ViewMode "Dock Pinned"
        Send-Keys "ctrl+shift+quote"
        Wait-Settled "maximized" 2
        Add-Picture "backdrop-maximized"
        Send-Keys "ctrl+shift+quote"
        Invoke-Palette "workspace: close all docks"
        Open-InApp "$project\README.md"
        Invoke-Palette "markdown: open preview to the side"
        Add-Picture "backdrop-markdown-preview"
        Invoke-Palette "pane: close all items"
        Invoke-Palette "agent: toggle focus"
        Wait-Settled "the agent panel" 3
        Add-Picture "backdrop-agent-panel"
        Invoke-Palette "agent: toggle focus"
        Set-Verdict -Status note -Observed "read the pictures: terminal, floating and maximized tool window, preview and agent panel"
    }

    Invoke-Step -Id "T47.6" -Title "The empty window, the welcome screen, and zoom 150" -Expect "the other picture or none, and the zoom does not move it" -LimitSec 180 {
        Set-Backdrop $grid @{ opacity = 30 } @{ }
        Invoke-Palette "pane: close all items"
        Add-Picture "backdrop-empty-frame-without-own-picture"
        Set-GuestSettings @{ background_image = @{ editor_and_tools = @{ image = $grid.Replace('\', '/'); opacity = 30 }
                empty_frame = @{ image = $small.Replace('\', '/'); opacity = 60; fill = "once"; place = "center" } } }
        Wait-Settled "the picture of the empty window" 3
        Add-Picture "backdrop-empty-frame"
        Set-Zoom 150
        Add-Picture "backdrop-empty-frame-150"
        Open-InApp $inventory
        Add-Picture "backdrop-editor-150"
        Set-Zoom 100
        Invoke-Palette "workspace: close project"
        Wait-Settled "the welcome screen" 3
        Add-Picture "backdrop-welcome"
        $script:openProject = ""
        Stop-App
        Start-Feather $project
        Set-Verdict -Status note -Observed "read the pictures: the picture of the empty frame in the empty window and on the welcome screen; at 150 percent the same place"
    }

    Invoke-Step -Id "T47.7" -Title "The picture file changes while Feather runs" -Expect "the new picture shows by itself" -LimitSec 90 {
        Set-Backdrop $grid @{ opacity = 60 }
        Open-InApp $inventory
        Add-Picture "backdrop-file-before"
        $before = Get-LastPicture
        New-GuestPicture $grid 1600 900 -Blue 255
        Wait-Settled "the changed file is read" 4
        Add-Picture "backdrop-file-after"
        $changed = Get-PictureDifference $before (Get-LastPicture)
        New-GuestPicture $grid 1600 900
        Set-Checks @(New-Check "another picture on the screen" ($changed -gt 50000) "$changed pixels differ")
    }

    Invoke-Step -Id "T47.8" -Title "A web address in the settings of a project is refused" -Expect "a message; nothing is loaded" -LimitSec 120 {
        Set-GuestSettings @{ cursor_blink = $false }
        $xml = "<?xml version=`"1.0`" encoding=`"UTF-8`"?>`n<project version=`"4`">`n  <component name=`"FeatherSettings`"><![CDATA[{`n  `"background_image`": { `"editor_and_tools`": { `"image`": `"https://example.invalid/picture.png`", `"opacity`": 50 } }`n}]]></component>`n</project>`n"
        Close-AllWindows
        $script:openProject = ""
        Set-GuestFile "$project\.idea\feather.xml" $xml
        $mark = Get-LogMark
        Start-Feather $project
        Open-InApp $inventory
        # The message has no accessible name: it is judged by the picture.
        Wait-Settled "the message" 5
        Add-Picture "backdrop-project-web-refused"
        $text = (Get-GuestText $app.Log)
        $asked = $text.Substring([math]::Min($mark, $text.Length)) -match 'example\.invalid'
        [void](Invoke-GuestCode -Code "Remove-Item '$project\.idea\feather.xml' -Force")
        Set-Checks @(New-Check "no request to the address" (-not $asked) "the log names example.invalid") -Look "the message 'Feather loads a picture from the web only from your own settings'"
    }

    Invoke-Step -Id "T47.9" -Title "Removing the picture gives back the pixels of before" -Expect "after Clear and Close the window is as before the picture" -LimitSec 150 {
        Set-GuestSettings @{ cursor_blink = $false }
        Close-AllWindows
        $script:openProject = ""
        Start-Feather $project
        Invoke-Palette "pane: close all items"
        Invoke-Palette "workspace: close all docks"
        Open-InApp $inventory
        Send-Keys "ctrl+home"
        Move-Pointer -X 700 -Y 500
        Wait-Settled "the window without a picture" 6
        Add-Picture "backdrop-none"
        $before = Get-LastPicture
        Set-Backdrop $grid @{ opacity = 30 }
        Add-Picture "backdrop-there"
        Invoke-Palette "set background image"
        Select-Named "Clear and Close"
        Move-Pointer -X 700 -Y 500
        Wait-Settled "the picture is gone" 4
        Add-Picture "backdrop-removed"
        $different = Get-PictureDifference $before (Get-LastPicture)
        Set-Checks @(New-Check "no pixel differs from the picture of before" ($different -eq 0) "$different pixels differ") -Look "compare 'backdrop-none' and 'backdrop-removed'"
    }

    Invoke-Step -Id "T47.10" -Title "Frame times of typing and scrolling: a 4K picture against none" -Expect "no clear difference" -LimitSec 420 {
        Set-GuestSettings @{ cursor_blink = $false }
        $none = Measure-Frames $project "none"
        Set-Backdrop $large @{ opacity = 30 }
        $with = Measure-Frames $project "4k"
        Set-GuestSettings
        Set-Verdict -Status note -Observed "read logs\frames-none.txt and logs\frames-4k.txt" -Output "NONE:`n$none`n4K:`n$with"
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T48, the other repairs of 1.0.1

function Invoke-NewRepairGroup {
    $project = "$guestHome\Documents\Feather repairs"
    $claude = "$guestHome\.claude"
    $folder = "$claude\projects\$($project -replace '[^a-zA-Z0-9]', '-')"
    $western = "$project\western.txt"
    $arrow = [string][char]0x2192
    # Feather logs each save that it refuses for a character, also the ones at a change of the window.
    $expected = $app.ExpectedErrors
    $app.ExpectedErrors += 'has no character for'
    Start-PackageGroup -Minutes 30

    Invoke-Step -Id "T48.0" -Title "A project with a Windows-1252 file, a CRLF file and a Markdown file" -Expect "the app opens it" -LimitSec 150 -Setup {
        # The key that Show-SessionList presses.
        Start-NewsProject $project -Files @{ "crlf.txt" = "one`r`ntwo`r`n" } -Keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        # Words with letters of Windows-1252, as that code page writes them.
        $code = @'
$text = "Caf$([char]0xE9) cr$([char]0xE8)me br$([char]0xFB)l$([char]0xE9)e, na$([char]0xEF)ve r$([char]0xE9)sum$([char]0xE9), d$([char]0xE9)j$([char]0xE0) vu $([char]0x97) $([char]0xE7)a c$([char]0xF4)te 5 $([char]0x80).`r`nLe c$([char]0x9C)ur a ses raisons.`r`n"
$bytes = [byte[]]@($text.ToCharArray() | ForEach-Object { [byte][int]$_ })
[IO.File]::WriteAllBytes('__FILE__', $bytes)
'@.Replace('__FILE__', $western)
        [void](Invoke-GuestCode -Code $code)
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T48.1" -Title "A character that the encoding lacks: Cancel, Save anyway, Save as UTF-8" -Expect "Ctrl+S asks; each answer does what it says" -LimitSec 240 {
        $bytes = { (Invoke-GuestCode -Code "([IO.File]::ReadAllBytes('$western') | ForEach-Object { '{0:X2}' -f `$_ }) -join ' '" -InProcess).Trim() }
        Open-InApp $western
        Add-Picture "western-open"
        $original = & $bytes
        $type = {
            Open-InApp $western
            Send-Keys "ctrl+end"
            Set-GuestClipboard "x $arrow y"
            Send-Keys "ctrl+v", "ctrl+s"
            Wait-Settled "the question" 2
        }
        & $type
        $asked = Wait-Name "*cannot be saved as*" 10
        Add-Picture "western-question"
        Select-Named "Cancel"
        $afterCancel = & $bytes
        Add-Picture "western-after-cancel"
        Send-Keys "ctrl+s"
        Wait-Settled "the question again" 2
        Select-Named "Save anyway"
        Wait-Settled "saved with codes" 3
        Add-Picture "western-saved-anyway"
        $anyway = & $bytes
        $anywayText = Get-GuestText $western
        [void](Get-GuestGit $project "status --short")
        & $type
        Select-Named "Save as UTF-8"
        Wait-Settled "saved as UTF-8" 3
        Add-Picture "western-saved-utf8"
        $utf8 = & $bytes
        Set-Checks @(
            (New-Check "a question that names the encoding" $asked.Ok $asked.Names),
            (New-Check "the file unchanged after Cancel" ($afterCancel -eq $original) "changed"),
            (New-Check "'&#8594;' in the file after Save anyway, still one byte per letter" ($anywayText -match '&#8594;' -and $anyway -match ' E9 ') $anywayText),
            (New-Check "UTF-8 bytes of the arrow after Save as UTF-8" ($utf8 -match 'E2 86 92' -and $utf8 -match 'C3 A9') $utf8))
    }

    Invoke-Step -Id "T48.2" -Title "An automatic save says it once" -Expect "one message; the file stays unsaved" -LimitSec 150 {
        $latin = "$project\latin.txt"
        [void](Invoke-GuestCode -Code "[IO.File]::WriteAllBytes('$latin', [byte[]](0x43, 0x61, 0x66, 0xE9, 0x20, 0x6E, 0x61, 0xEF, 0x76, 0x65, 0x20, 0x72, 0xE9, 0x73, 0x75, 0x6D, 0xE9, 0x0D, 0x0A))")
        Set-GuestSettings @{ autosave = @{ after_delay = @{ milliseconds = 1000 } } }
        Open-InApp $latin
        Send-Keys "ctrl+end"
        Set-GuestClipboard $arrow
        Send-Keys "ctrl+v"
        Wait-Settled "the automatic save" 4
        # The message has no accessible name, so the pictures say whether it is there once.
        Add-Picture "western-autosave"
        Send-Text "abc"
        Wait-Settled "the next automatic save" 4
        Send-Text "def"
        Wait-Settled "one more" 4
        Add-Picture "western-autosave-later"
        $disk = (Invoke-GuestCode -Code "([IO.File]::ReadAllBytes('$latin')).Length" -InProcess).Trim()
        Set-GuestSettings
        Set-Checks @(New-Check "the file on disk unchanged" ($disk -eq "19") "$disk bytes") `
            -Look "one message in plain words, the same after three automatic saves, and not over the text being typed"
    }

    Invoke-Step -Id "T48.3" -Title "The status bar beside a Markdown preview; line separators of a CRLF file" -Expect "position, separator, encoding and language stay; the list starts on CRLF" -LimitSec 120 {
        Invoke-Palette "pane: close all items"
        Open-InApp "$project\notes.md"
        Invoke-Palette "markdown: open preview to the side"
        Add-Picture "preview-status-bar"
        $names = @(Get-AppElements -Until "Language: *" -TimeoutSec 4 | ForEach-Object { $_.Name })
        Invoke-Palette "pane: close all items"
        Open-InApp "$project\crlf.txt"
        Select-Named "CRLF"
        Add-Picture "line-separator-list"
        Send-Keys "esc"
        Set-Checks @(New-Check "LF, UTF-8 and the language beside the preview" (($names -like "Line *, column *") -and ($names -like "LF") -and ($names -like "UTF-8") -and ($names -like "Language: *")) ($names -join ', ')) `
            -Look "'CRLF' is the marked row of the list"
    }

    Invoke-Step -Id "T48.4" -Title "Settings search: zoom, dark mode, word wrap, wallpaper, nonsense; Enter and F3" -Expect "the best hit opens and is marked; the tree counts; nonsense says so" -LimitSec 240 {
        Set-GuestSettings
        foreach ($query in "zoom", "dark mode", "word wrap", "wallpaper", "qqzzxx") {
            Send-Keys "ctrl+alt+s"
            Wait-Settled "Settings" 3
            Send-Text $query
            Wait-Settled "the hits of $query" 3
            Add-Picture "settings-search-$($query -replace ' ', '-')"
            if ($query -ne "qqzzxx") {
                Send-Keys "enter"
                Wait-Settled "the next hit" 1
                Add-Picture "settings-search-$($query -replace ' ', '-')-enter"
                Send-Keys "f3"
                Wait-Settled "the hit after it" 1
                Add-Picture "settings-search-$($query -replace ' ', '-')-f3"
            }
            Send-Keys "esc"
            Wait-Settled "the search or Settings closes"
            if (Get-ControlPoint "Cancel" 1) { Send-Keys "esc"; Wait-Settled "Settings closes" }
        }
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        Select-Named "Keymap"
        Wait-Settled "the Keymap page" 3
        Add-Picture "settings-keymap"
        Send-Keys "esc"
        Set-Verdict -Status note -Observed "read the pictures: the hit, its mark, the counts in the tree, the page for nonsense, and the words of the Keymap page"
    }

    Invoke-Step -Id "T48.5" -Title "Vim :1w and :sav, without and with a folder" -Expect "without: 'Open a folder first.'; with: the files are written" -LimitSec 200 {
        Stop-App
        $script:openProject = ""
        Set-GuestSettings @{ vim_mode = $true }
        Invoke-GuestCode -Code "Start-Process -FilePath '$($app.Target)\feathercode.exe'" | Out-Null
        [void](Wait-Until -What "a window without a folder" -TimeoutSec 60 -IntervalMs 700 { @(Get-AppWindows).Count })
        Wait-Settled "the window" 4
        Invoke-Palette "workspace: new file"
        Send-Keys "i"
        Send-Text "first line"
        Send-Keys "enter"
        Send-Text "second line"
        Send-Keys "esc"
        # Vim takes its keys as keys: typed characters do not open its command line.
        $said = foreach ($command in "1w one.txt", "sav two.txt") {
            Send-Keys "shift+semicolon"
            Send-Text $command
            Send-Keys "enter"
            $question = Wait-Name "Open a folder first*" 8
            Add-Picture "vim-no-folder-$($command -replace '[^a-z0-9]+', '-')"
            Invoke-NamedControl "Cancel" -TimeoutSec 3 | Out-Null
            Wait-Settled "the question closes"
            $question
        }
        $alive = @(Get-AppWindows).Count -ge 1
        Stop-App
        $script:openProject = ""
        Start-Feather $project
        Set-GuestSettings @{ vim_mode = $true }
        Wait-Settled "Vim mode" 3
        Open-InApp "$project\notes.md"
        Send-Keys "shift+semicolon"
        Send-Text "1w one.txt"
        Send-Keys "enter"
        Wait-Settled "written" 2
        Add-Picture "vim-1w-with-folder"
        Send-Keys "shift+semicolon"
        Send-Text "sav two.txt"
        Send-Keys "enter"
        Wait-Settled "saved as" 3
        Add-Picture "vim-sav-with-folder"
        $one = Test-GuestPath "$project\one.txt"
        $two = Test-GuestPath "$project\two.txt"
        Set-GuestSettings
        Set-Checks @((New-Check "'Open a folder first' for :1w" $said[0].Ok $said[0].Names), (New-Check "'Open a folder first' for :sav" $said[1].Ok $said[1].Names),
            (New-Check "the app still open" $alive "no window"), (New-Check "one.txt written with a folder" $one "missing"), (New-Check "two.txt saved with a folder" $two "missing"))
    }

    Invoke-Step -Id "T48.6" -Title "Sessions of claude -p, and the title of a narrow Agent Sessions window" -Expect "a print run is listed only with the switch; no counter is cut" -LimitSec 200 {
        $lines = @'
$claude = "$env:USERPROFILE\.claude"
$target = New-Item -ItemType Directory -Force '__FOLDER__'
foreach ($session in @(@{ id = '00000000-0000-4000-8000-000000000011'; text = 'Typed in a terminal'; by = 'cli' },
        @{ id = '00000000-0000-4000-8000-000000000012'; text = 'Run by a script'; by = 'sdk-cli' })) {
    $written = foreach ($kind in 'user', 'assistant') {
        @{ isSidechain = $false; cwd = '__PROJECT__'; gitBranch = 'main'; type = $kind; entrypoint = $session.by
            message = @{ role = $kind; content = $session.text }; timestamp = (Get-Date).AddHours(-2).ToUniversalTime().ToString('o') } | ConvertTo-Json -Compress
    }
    [IO.File]::WriteAllText("$target\$($session.id).jsonl", ($written -join "`n") + "`n")
}
'@.Replace('__FOLDER__', $folder).Replace('__PROJECT__', $project)
        [void](Invoke-GuestCode -Code $lines)
        Invoke-Palette "pane: close all items"
        Show-SessionList
        $typed = [bool](Get-ControlPoint "Typed in a terminal, *" 12)
        $hiddenAtFirst = Test-SessionGone "Run by a script, *"
        Add-Picture "print-runs-off"
        Select-Named "View Options"
        Add-Picture "print-runs-menu"
        Select-Named "Sessions of claude -p"
        $shown = [bool](Get-ControlPoint "Run by a script, *" 12)
        Add-Picture "print-runs-on"
        $written = Wait-Value "the setting" { Get-SettingsText } { param($text) $text -match '"show_claude_print_sessions"\s*:\s*true' } 10
        Set-GuestSettings
        $window = Set-GuestWindowSize -ProcessName "feathercode" -Width 700 -Height 650
        Wait-Settled "a small window" 2
        Add-Picture "sessions-small-window"
        foreach ($i in 1..12) { Invoke-Palette "workspace: decrease active dock size" }
        Add-Picture "sessions-narrowest"
        Invoke-Palette "workspace: reset active dock size"
        Show-Maximized
        [void](Invoke-GuestCode -Code "Remove-Item -LiteralPath '$folder' -Recurse -Force" -InProcess)
        Set-Checks @((New-Check "the session of the terminal is listed" $typed "none"), (New-Check "the print run is not listed at first" $hiddenAtFirst "listed"),
            (New-Check "the print run is listed with the switch" $shown "none"), (New-Check "show_claude_print_sessions true" $written.Ok $written.Value)) `
            -Look "at the narrowest the title and the counters are whole or end with dots, nothing is cut in half"
    }

    Stop-App
    $script:openProject = ""
    $app.ExpectedErrors = $expected
    Set-GuestSettings
}

# ---------------------------------------------------------------- T49, the update helper's hard cases

function Get-ProgramVersion {
    (Invoke-GuestCode -Code "(Get-Item '$($app.Target)\feathercode.exe').VersionInfo.ProductVersion" -InProcess).Trim()
}

# A process that keeps a file open so that others may read it and may not move or replace it. It runs as
# SYSTEM, as a virus scanner does: the updater asks a program of the user that holds a file to end,
# which the Restart Manager of Windows does for it.
function Start-FileLock {
    param([string]$Path, [int]$Seconds = 900)
    $code = @'
Set-Content 'C:\vmtest\lock.ps1' "`$file = [IO.File]::Open('__PATH__', 'Open', 'Read', 'Read'); Set-Content 'C:\vmtest\locked.txt' `$PID; Start-Sleep __SECONDS__"
Remove-Item 'C:\vmtest\locked.txt' -ErrorAction SilentlyContinue
$action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument '-NoProfile -ExecutionPolicy Bypass -File C:\vmtest\lock.ps1'
Register-ScheduledTask -TaskName 'vmtest-lock' -Action $action -User 'SYSTEM' -RunLevel Highest -Force | Out-Null
Start-ScheduledTask -TaskName 'vmtest-lock'
for ($i = 0; $i -lt 200 -and -not (Test-Path 'C:\vmtest\locked.txt'); $i++) { Start-Sleep -Milliseconds 100 }
if (-not (Test-Path 'C:\vmtest\locked.txt')) { throw 'the file was not locked' }
"pid=$((Get-Content 'C:\vmtest\locked.txt' | Select-Object -First 1))"
'@.Replace('__PATH__', $Path).Replace('__SECONDS__', "$Seconds")
    $run = Invoke-GuestScript -Background -TimeoutSec 120 -Script $code
    if ($run.Output -notmatch 'pid=(\d+)') { throw "no process holds the file: $($run.Output) $($run.Stderr)" }
    [int]$Matches[1]
}

# Whether the process still ran, and ends it. Elevated, for the holder of a file.
function Stop-GuestProcess {
    param([int]$Id)
    $code = "`$there = [bool](Get-Process -Id $Id -ErrorAction SilentlyContinue); Stop-Process -Id $Id -Force -ErrorAction SilentlyContinue; `"there=`$there`""
    (Invoke-GuestScript -Background -TimeoutSec 60 -Script $code).Output -match 'there=True'
}

# The files that the updater moves, and its folders.
function Get-UpdateFiles {
    $code = @'
$target = '__TARGET__'
foreach ($folder in '', 'install', 'old') {
    foreach ($file in 'feathercode.exe', 'conpty.dll', 'bin\feathercode.exe') {
        $path = Join-Path (Join-Path $target $folder) $file
        if (Test-Path $path) { "$folder\$file=$((Get-Item $path).Length)" }
    }
}
"updates=$(@(Get-ChildItem "$target\updates" -ErrorAction SilentlyContinue | ForEach-Object Name) -join ',')"
'@.Replace('__TARGET__', $app.Target)
    ((Invoke-GuestCode -Code $code -InProcess).Trim() -split "`r?`n") -join '; '
}

# Installs the older version anew and stages the new one, as Feather's own update does.
function Start-StagedUpdate {
    param([string]$OldSetup)
    Stop-App
    $script:openProject = ""
    [void](Invoke-GuestCode -Code "Get-Process auto_update_helper -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item '$($app.Target)\install', '$($app.Target)\old', '$($app.Target)\updates' -Recurse -Force -ErrorAction SilentlyContinue")
    $run = Invoke-GuestSetup -Exe $OldSetup -LogName "setup-old"
    if ($run.Output -notmatch 'setup exit: 0') { throw "the older version was not installed: $($run.Output)" }
    Stop-App
    $code = @'
# Feather has made this folder and downloaded the installer into it when it starts the installer.
New-Item -ItemType Directory -Force '__TARGET__\updates' | Out-Null
Copy-Item -LiteralPath '__EXE__' -Destination '__TARGET__\updates\FeatherCode.exe' -Force
$process = Start-Process -FilePath '__TARGET__\updates\FeatherCode.exe' -ArgumentList '/verysilent', '/update=true', '/MERGETASKS=!desktopicon', '/LOG=C:\vmtest\setup-update.log' -PassThru
$null = $process.Handle
if ($process.WaitForExit(300000)) { "setup exit: $($process.ExitCode)" } else { 'the setup still runs' }
'@.Replace('__EXE__', $guestSetup).Replace('__TARGET__', $app.Target)
    $said = Invoke-GuestCode -Code $code -TimeoutSec 600
    if ($said -notmatch 'setup exit: 0') { throw "the update was not staged: $said" }
    $staged = Get-UpdateFiles
    if ($staged -notmatch 'install\\feathercode\.exe' -or $staged -notmatch 'versions\.txt') { throw "the update was not staged: $staged" }
    $staged
}

# The helper as Feather starts it when it ends.
function Start-UpdateHelper {
    $said = Invoke-GuestCode -Code "`$p = Start-Process '$($app.Target)\tools\auto_update_helper.exe' -ArgumentList '--launch', 'false' -PassThru; `"pid=`$(`$p.Id)`""
    if ($said -notmatch 'pid=(\d+)') { throw "the helper did not start: $said" }
    [int]$Matches[1]
}

# Until the helper has ended or shows its error window; the window's words, which stays open.
function Wait-UpdateHelper {
    param([int]$Id, [int]$TimeoutSec = 90)
    $code = @'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$deadline = (Get-Date).AddSeconds(__TIMEOUT__)
$said = @()
while (-not $said -and (Get-Date) -lt $deadline) {
    if (-not (Get-Process -Id __ID__ -ErrorAction SilentlyContinue)) { $said = @('ended'); break }
    foreach ($window in [System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
        if ($window.Current.ProcessId -ne __ID__ -or ($window.Current.Name -notlike 'Error*' -and $window.Current.Name -ne 'Feather Update')) { continue }
        $said = @("window=$($window.Current.Name)")
        $said += @($window.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { "text=$($_.Current.Name)" })
        break
    }
    if (-not $said) { Start-Sleep -Milliseconds 500 }
}
if (-not $said) { $said = @('still running') }
$said
'@.Replace('__ID__', "$Id").Replace('__TIMEOUT__', "$TimeoutSec")
    (Invoke-GuestCode -Code $code -TimeoutSec ($TimeoutSec + 30)).Trim()
}

# Feather starts and shows its window, and ends again as a user ends it, which tries the update once more.
function Test-FeatherStarts {
    param([string]$Name)
    $before = Get-ProgramVersion
    Invoke-GuestCode -Code "Start-Process -FilePath '$($app.Target)\feathercode.exe'" | Out-Null
    $started = [bool](Wait-Until -What "a window of the app" -TimeoutSec 60 -IntervalMs 700 { @(Get-AppWindows).Count })
    Wait-Settled "the window" 4
    Add-Picture "update-$Name-started"
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Send-Keys "alt+f4"
    [void](Wait-GuestProcessGone -Name $app.Process -TimeoutSec 30 -What "the app ends")
    [void](Wait-Until -What "the helper has ended" -TimeoutSec 90 -IntervalMs 1500 { (Invoke-GuestCode -Code '"n=$(@(Get-Process auto_update_helper -ErrorAction SilentlyContinue).Count)"' -InProcess) -match 'n=0' })
    [pscustomobject]@{ Started = $started; Version = $before; After = (Get-ProgramVersion) }
}

function Invoke-NewUpdateGroup {
    Start-PackageGroup -Minutes 40
    $oldSetup = "$guestHome\Downloads\FeatherCode-old.exe"
    $script:newVersion = "$((Get-Item $Installer).VersionInfo.ProductVersion)".Trim()

    Invoke-Step -Id "T49.0" -Title "The older installer in the guest" -Expect "given with -UpdateFrom" -LimitSec 150 -Setup {
        if (-not $UpdateFrom) { Set-Verdict -Status inconclusive -Observed "no -UpdateFrom installer"; $script:groupEnd = Get-AwakeSeconds; return }
        New-Item -ItemType Directory -Force (Join-Path $logs "older") | Out-Null
        $copy = Join-Path $logs "older\FeatherCode-old.exe"
        Copy-Item -LiteralPath $UpdateFrom -Destination $copy -Force
        Copy-ToGuest -Path $copy -GuestDirectory "$guestHome\Downloads"
        Remove-Item -LiteralPath $copy -Force
        Set-Check $true "from $((Get-Item $UpdateFrom).VersionInfo.ProductVersion) to $($script:newVersion)"
    }

    $cases = @(
        @{ Id = "T49.1"; Name = "nothing-locked"; Title = "No lock: the helper applies the update"; Lock = ""; Seconds = 0; Kill = $false }
        @{ Id = "T49.2"; Name = "program-locked-briefly"; Title = "feathercode.exe held for 4 seconds"; Lock = "feathercode.exe"; Seconds = 4; Kill = $false }
        @{ Id = "T49.3"; Name = "program-locked"; Title = "feathercode.exe held all along"; Lock = "feathercode.exe"; Seconds = 900; Kill = $false }
        @{ Id = "T49.4"; Name = "conpty-locked"; Title = "conpty.dll held all along"; Lock = "conpty.dll"; Seconds = 900; Kill = $false }
        @{ Id = "T49.5"; Name = "new-program-locked"; Title = "The new feathercode.exe held, as by a virus scanner"; Lock = "install\feathercode.exe"; Seconds = 900; Kill = $false }
        @{ Id = "T49.6"; Name = "killed-at-conpty"; Title = "The helper ended half way, while it waits for conpty.dll"; Lock = "conpty.dll"; Seconds = 900; Kill = $true }
        @{ Id = "T49.7"; Name = "killed-at-program"; Title = "The helper ended half way, while it waits for feathercode.exe"; Lock = "feathercode.exe"; Seconds = 900; Kill = $true }
    )
    foreach ($case in $cases) {
        $expect = "Feather starts after it, and is the new version after the next end at the latest"
        Invoke-Step -Id $case.Id -Title $case.Title -Expect $expect -LimitSec 420 {
            $staged = Start-StagedUpdate $oldSetup
            $holder = if ($case.Lock) { Start-FileLock "$($app.Target)\$($case.Lock)" $case.Seconds } else { 0 }
            $helper = Start-UpdateHelper
            $held = $false
            if ($case.Kill) {
                # Within the 10 seconds in which it retries the locked file.
                Start-Sleep -Seconds 4
                $alive = Stop-GuestProcess $helper
                $said = if ($alive) { "ended by the test after 4 s" } else { "it had ended before the test could end it" }
            } else {
                $said = Wait-UpdateHelper $helper 90
                Add-Picture "update-$($case.Name)-helper"
                if ($said -match 'window=') { [void](Stop-GuestProcess $helper) }
            }
            $middle = Get-UpdateFiles
            if ($holder) { $held = Stop-GuestProcess $holder }
            $first = Test-FeatherStarts "$($case.Name)-1"
            $second = Test-FeatherStarts "$($case.Name)-2"
            $log = (Get-GuestText "$($app.Target)\tools\auto_update_helper.log") -split "`r?`n" | Select-Object -Last 40
            Set-Checks @(
                (New-Check "Feather starts after the helper" $first.Started "no window; files: $middle"),
                (New-Check "Feather starts a second time" $second.Started "no window"),
                (New-Check "version $($script:newVersion) at the end" ($second.After -like "$($script:newVersion)*") "after the first end $($first.After), after the second $($second.After)")) `
                -Output "staged: $staged`nhelper: $said`nlock still held when released: $held`nfiles after the helper: $middle`nversion at first start: $($first.Version), at second: $($second.Version)`n$($log -join "`n")"
        }
    }

    Stop-App
    $script:openProject = ""
}

# ---------------------------------------------------------------- T50, for the build after the first one of 1.0.1

# The entry of an open menu by its exact name: "Status Bar" is not the region "Status bar".
function Select-MenuEntry {
    param([string]$Name)
    $found = @(Get-AppElements -Until $Name -TimeoutSec 8 | Where-Object { $_.Name -ceq $Name }) | Select-Object -First 1
    if (-not $found) { throw "the menu has no '$Name'" }
    Send-Click -X $found.X -Y $found.Y
    Wait-Settled "'$Name' was clicked"
}

# View and one of its submenus. The pointer only goes over "View": a click on the title of the
# menu that is open would close it.
function Open-ViewSubmenu {
    param([string]$Name)
    Send-Keys "f10"
    Wait-Settled "the main menu"
    $view = @(Get-AppElements -Until "View" -TimeoutSec 8 | Where-Object { $_.Name -ceq "View" }) | Select-Object -First 1
    if (-not $view) { throw "the menu bar has no 'View'" }
    Move-Pointer -X ($view.X - 20) -Y $view.Y
    Start-Sleep -Milliseconds 300
    Move-Pointer -X $view.X -Y $view.Y
    Wait-Settled "the View menu"
    Select-MenuEntry $Name
}

function Invoke-NextBuildGroup {
    $project = "$guestHome\Documents\Feather next"
    $file = "$project\spaces.txt"
    Start-PackageGroup -Minutes 15

    Invoke-Step -Id "T50.0" -Title "A repository with trailing spaces" -Expect "the app opens it" -LimitSec 150 -Setup {
        Start-NewsProject $project -Files @{ "spaces.txt" = "kept one   `nkept two   `nchange me`nlast   `n" }
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T50.1" -Title "View: each switch hides its part and shows it again" -Expect "Appearance and Active Editor with check marks" -LimitSec 300 {
        Open-InApp "$project\src\inventory.py"
        Open-ViewSubmenu "Appearance"
        Add-Picture "view-appearance"
        $names = @(Get-AppElements -Until "Status Bar" | ForEach-Object { $_.Name })
        Send-Keys "esc", "esc", "esc"
        $checks = @(New-Check "the switches under View, Appearance" (($names -like "Toolbar*") -and ($names -like "Navigation Bar*") -and ($names -like "Tool Window Bars*") -and ($names -like "Status Bar*") -and ($names -like "Compact Mode*")) ($names -join ', '))
        foreach ($entry in "Toolbar", "Navigation Bar", "Tool Window Bars", "Status Bar", "Main Menu") {
            foreach ($state in "switched", "back") {
                Open-ViewSubmenu "Appearance"
                Select-MenuEntry $entry
                Add-Picture "view-$($entry -replace ' ', '-')-$state"
            }
        }
        Open-ViewSubmenu "Active Editor"
        Add-Picture "view-active-editor"
        Send-Keys "esc", "esc", "esc"
        Set-Checks $checks -Look "each switch hides only its part and gives it back; the submenus open beside the menu; marks say what is shown; no shortcut in the menu that does something else in the editor"
    }

    Invoke-Step -Id "T50.2" -Title "Language settings in one place" -Expect "a search finds each language once" -LimitSec 120 {
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        Send-Text "python"
        Wait-Settled "the hits" 3
        Add-Picture "settings-languages"
        Send-Keys "esc", "esc"
        Set-Verdict -Status note -Observed "read the picture: the settings of a language appear under Editor, Code Style only"
    }

    Invoke-Step -Id "T50.3" -Title "The zoom bubble at the top" -Expect "it stands near the top of the window" -LimitSec 60 {
        Set-Zoom 100
        Send-Keys "alt+shift+equals"
        Start-Sleep -Milliseconds 300
        $reset = Get-ControlPoint "Reset" 2
        Add-Picture "bubble-at-top"
        Send-Keys "alt+shift+0"
        Set-Checks @(New-Check "the bubble in the upper third" ($reset -and $reset.Y -lt (Get-GuestScreenSize).Height / 3) "Reset at $($reset.X),$($reset.Y)")
    }

    Invoke-Step -Id "T50.4" -Title "Trailing spaces go only from changed lines" -Expect "Ctrl+S keeps the spaces of lines that were not changed" -LimitSec 90 {
        Open-InApp $file
        Send-Keys "ctrl+g"
        Send-Text "3"
        Send-Keys "enter", "end"
        Send-Text " now   "
        Send-Keys "up", "ctrl+s"
        Wait-Settled "saved" 3
        $text = Get-GuestText $file
        Set-Checks @((New-Check "untouched lines keep their spaces" ($text -match 'kept one   \r?\nkept two   ' -and $text -match 'last   ') $text),
            (New-Check "the changed line lost them" ($text -match 'change me now\r?\n') $text))
    }

    Stop-App
    $script:openProject = ""
    Set-GuestSettings
}

# ---------------------------------------------------------------- T51, the last repairs of 1.0.1
# The zoom steps T51.21 to T51.23 are meant for -Screen 1024x768.

# The toasts that Windows keeps for Feather, once there is one or the time is used up.
function Get-GuestToasts {
    param([int]$TimeoutSec = 0, [switch]$Clear)
    $code = @'
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
$history = [Windows.UI.Notifications.ToastNotificationManager]::History
if (__CLEAR__) { $history.Clear('FeatherCode.Editor') }
$deadline = (Get-Date).AddSeconds(__TIMEOUT__)
do {
    $toasts = @($history.GetHistory('FeatherCode.Editor'))
    if ($toasts.Count -or (Get-Date) -ge $deadline) { break }
    Start-Sleep -Milliseconds 300
} while ($true)
"count=$($toasts.Count)"
$toasts | ForEach-Object { 'toast=' + (@($_.Content.GetElementsByTagName('text') | ForEach-Object { $_.InnerText }) -join ' / ') }
'@.Replace('__TIMEOUT__', "$TimeoutSec").Replace('__CLEAR__', $(if ($Clear) { '$true' } else { '$false' }))
    $said = Invoke-GuestCode -Code $code -TimeoutSec ($TimeoutSec + 40)
    if ($said -notmatch 'count=(\d+)') { throw "the guest did not list the notifications: $said" }
    [pscustomobject]@{ Count = [int]$Matches[1]; Text = (@($said -split "`r?`n" | Where-Object { $_ -like 'toast=*' }) -join ' | ') }
}

# The menu of the tray icon, as a right click on the icon opens it.
function Show-TrayIconMenu {
    $code = @'
Add-Type -Namespace VmTest -Name TrayIcon -MemberDefinition '
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string name, string title);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr first, IntPtr second);'
$window = [VmTest.TrayIcon]::FindWindow('FeatherCode.Tray.Icon', [NullString]::Value)
"posted=$([VmTest.TrayIcon]::PostMessage($window, 0x8001, [IntPtr]::Zero, [IntPtr]0x7B)) window=$window"
'@
    $said = Invoke-GuestCode -Code $code
    if ($said -notmatch 'posted=True') { throw "the icon took no message: $said" }
    Wait-Settled "the menu of the icon" 2
}

function Set-GuestLightMode {
    param([int]$Light)
    [void](Invoke-GuestCode -Code "`$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize'; Set-ItemProperty `$key AppsUseLightTheme $Light -Type DWord; Set-ItemProperty `$key SystemUsesLightTheme $Light -Type DWord" -InProcess)
    Wait-Settled "Windows has changed its mode" 3
}

# A console program that writes the bytes it reads from its terminal into a file beside itself, as
# an agent reads them; 'q' ends it. Once named claude.exe and once named otherwise.
function New-KeyReaders {
    param([string]$Folder)
    $code = @'
New-Item -ItemType Directory -Force '__FOLDER__' | Out-Null
Get-Process claude, keys -ErrorAction SilentlyContinue | Stop-Process -Force
Remove-Item '__FOLDER__\*' -Force -ErrorAction SilentlyContinue
$source = @"
using System;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
public static class Keys {
    [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int handle);
    [DllImport("kernel32.dll")] static extern bool SetConsoleMode(IntPtr handle, uint mode);
    public static void Main() {
        var log = Assembly.GetExecutingAssembly().Location + ".log";
        // Virtual terminal input only: the bytes of the terminal, without line editing or echo.
        SetConsoleMode(GetStdHandle(-10), 0x200);
        var input = Console.OpenStandardInput();
        var buffer = new byte[256];
        File.AppendAllText(log, "ready\r\n");
        Console.WriteLine("reading keys, q ends");
        while (true) {
            var count = input.Read(buffer, 0, buffer.Length);
            if (count <= 0) break;
            File.AppendAllText(log, "read " + BitConverter.ToString(buffer, 0, count).Replace("-", " ") + "\r\n");
            if (count == 1 && buffer[0] == (byte)'q') break;
        }
    }
}
"@
Add-Type -TypeDefinition $source -OutputType ConsoleApplication -OutputAssembly '__FOLDER__\claude.exe'
Copy-Item '__FOLDER__\claude.exe' '__FOLDER__\keys.exe'
"built=$((Test-Path '__FOLDER__\claude.exe') -and (Test-Path '__FOLDER__\keys.exe'))"
'@.Replace('__FOLDER__', $Folder)
    $said = Invoke-GuestCode -Code $code -TimeoutSec 120
    if ($said -notmatch 'built=True') { throw "the key readers were not built: $said" }
}

# The made-up claude on the PATH of the app that is started next.
function Install-MadeUpClaude {
    [void](Invoke-GuestCode -Code "Remove-Item '$($script:claudeFolder)' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$($script:claudeFolder)' | Out-Null" -InProcess)
    Copy-ToGuest -Path (Join-Path $PSScriptRoot "made-up-claude.ps1") -GuestDirectory $script:claudeFolder
    Set-GuestFile "$($script:claudeFolder)\claude.cmd" "$($script:claudeCommand)`r`n"
    $script:guestExtraPath = $script:claudeFolder
}

function Start-MadeUpSession {
    Skip-ClaudeLines
    Select-Named "Agents and Presets"
    Wait-Settled "the menu of New Session" 1
    if (-not (Invoke-NamedControl "Claude Code in Terminal" -TimeoutSec 8)) {
        Send-Keys "esc"
        Wait-Settled "the menu closes" 3
        Select-Named "Agents and Presets"
        Select-Named "Claude Code in Terminal"
    }
    [void](Wait-ClaudeLine ' hook SessionStart ' 40 "the SessionStart hook of the made-up claude")
    $script:claudeReport = [regex]::Match((Wait-ClaudeLine ' report=' 5 "the path of its report"), ' report=(.*?)\s*$').Groups[1].Value
    Wait-Settled "the terminal of the agent" 2
}

function Get-ForegroundName {
    $code = @'
Add-Type -Namespace VmTest -Name Front -MemberDefinition '
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);'
$id = [uint32]0
[void][VmTest.Front]::GetWindowThreadProcessId([VmTest.Front]::GetForegroundWindow(), [ref]$id)
"front=$((Get-Process -Id $id -ErrorAction SilentlyContinue).ProcessName)"
'@
    if ((Invoke-GuestCode -Code $code) -match 'front=(\S*)') { $Matches[1].ToLowerInvariant() } else { "" }
}

function Invoke-LastRepairGroup {
    $project = "$guestHome\Documents\Feather last"
    $other = "$guestHome\Documents\Feather beside"
    $keys = "C:\vmtest\keys"
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    $arrow = [string][char]0x2192
    $expected = $app.ExpectedErrors
    $app.ExpectedErrors += 'has no character for'
    Start-PackageGroup -Minutes 60

    Invoke-Step -Id "T51.0" -Title "A project with a branch, the made-up claude and two key readers" -Expect "the app opens it" -LimitSec 240 -Setup {
        Install-MadeUpClaude
        New-KeyReaders $keys
        Start-NewsProject $project -Files @{ "spaces.txt" = "kept one   `nchange me`nthird   `nlast   `n" } `
            -Keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        [void](Get-GuestGit $project "branch side")
        Set-Check $true "project opened on $((Get-GuestScreenSize).Width)x$((Get-GuestScreenSize).Height)"
    }

    Invoke-Step -Id "T51.1" -Title "Trailing spaces: the caret line keeps them" -Expect "Ctrl+S keeps the spaces of the caret line and of untouched lines, not of other changed lines" -LimitSec 100 {
        Open-InApp "$project\spaces.txt"
        Send-Keys "ctrl+g"
        Send-Text "2"
        Send-Keys "enter", "end"
        Send-Text " edited   "
        Send-Keys "up", "end"
        Send-Text "  "
        Send-Keys "ctrl+s"
        Wait-Settled "saved" 3
        Add-Picture "spaces-saved"
        $lines = (Get-GuestText "$project\spaces.txt") -split "`r?`n"
        $seen = @($lines | ForEach-Object { "[$_]" }) -join ' '
        Set-Checks @((New-Check "the caret line keeps its five spaces" ($lines[0] -ceq "kept one     ") $seen),
            (New-Check "the other changed line lost its spaces" ($lines[1] -ceq "change me edited") $seen),
            (New-Check "untouched lines keep theirs" ($lines[2] -ceq "third   " -and $lines[3] -ceq "last   ") $seen))
    }

    foreach ($percent in 125, 150, 200) {
        Invoke-Step -Id "T51.2$((125, 150, 200).IndexOf($percent) + 1)" -Title "Zoom $percent percent in a small window: menus, headers and dialogs" -Expect "nothing off the window or printed over something else" -LimitSec 420 {
            $screen = Get-GuestScreenSize
            $script:zoomFailed = @()
            $name = "small$percent"
            $view = {
                param([string]$View, [scriptblock]$Open, [string[]]$Buttons = @())
                try {
                    & $Open
                    Add-Picture "$name-$View"
                    foreach ($button in $Buttons) {
                        $point = Get-ControlPoint $button 3
                        if (-not $point) { $script:zoomFailed += "${View}: no '$button'" }
                        elseif ($point.X -lt 0 -or $point.Y -lt 0 -or $point.X -ge $screen.Width -or $point.Y -ge $screen.Height) { $script:zoomFailed += "${View}: '$button' at $($point.X),$($point.Y)" }
                    }
                } catch { $script:zoomFailed += "${View}: $($_.Exception.Message)" }
                Send-Keys "esc", "esc"
                Wait-Settled "$View closes"
            }
            Open-InApp "$project\src\inventory.py"
            Invoke-Palette "workspace: close all docks"
            Set-Zoom $percent
            & $view "window" {} @("Application menu", "More Tool Windows")
            & $view "more-actions" { Select-Named "More Actions" }
            & $view "more-tool-windows" { Select-Named "More Tool Windows" }
            & $view "search-everywhere" { Send-Keys "shift", "shift"; Wait-Settled "Search Everywhere"; Send-Text "inv"; Wait-Settled "the hits" 2 }
            & $view "project-header" { Invoke-Palette "project panel: toggle focus" }
            & $view "database-header" { Invoke-Palette "feather database: toggle focus" }
            Invoke-Palette "workspace: close all docks"
            & $view "sessions-header" { Show-SessionList }
            Invoke-Palette "workspace: close all docks"
            & $view "file-menu" { Send-Keys "f10"; Wait-Settled "the main menu" 2 }
            & $view "file-menu-end-keys" { Send-Keys "f10"; Wait-Settled "the main menu" 2; Send-Keys "up"; Wait-Settled "the last entry" 2 }
            try {
                Send-Keys "f10"
                Wait-Settled "the main menu" 2
                $first = Get-ControlPoint "New Scratch File*" 3
                if (-not $first) { $first = Get-ControlPoint "New*" 3 }
                Move-Pointer -X $first.X -Y $first.Y
                foreach ($turn in 1..6) { Send-Scroll -5 }
                Wait-Settled "the menu is scrolled" 2
                Add-Picture "$name-file-menu-end-wheel"
                # A submenu low in the scrolled menu opens when the pointer rests on it.
                $entry = Get-ControlPoint "Settings" 3
                if (-not $entry) { foreach ($turn in 1..6) { Send-Scroll 5 }; $entry = Get-ControlPoint "Settings" 3 }
                if ($entry) {
                    Move-Pointer -X ($entry.X - 8) -Y $entry.Y
                    Start-Sleep -Milliseconds 300
                    Move-Pointer -X $entry.X -Y $entry.Y
                    Wait-Settled "the submenu" 2
                    Add-Picture "$name-file-submenu"
                } else { $script:zoomFailed += "file menu: no 'Settings' submenu" }
            } catch { $script:zoomFailed += "wheel: $($_.Exception.Message)" }
            Send-Keys "esc", "esc", "esc"
            Wait-Settled "the menu closes"
            & $view "push" { Send-Keys "ctrl+shift+k"; Wait-Settled "Push Commits" 3 } @("Push", "Cancel")
            & $view "update-project" { Send-Keys "ctrl+t"; Wait-Settled "Update Project" 3 } @("OK", "Cancel")
            & $view "find-in-files" { Send-Keys "ctrl+shift+f"; Wait-Settled "Find in Files"; Send-Text "count"; Wait-Settled "the hits" 2 }
            & $view "background-image" { Invoke-Palette "set background image"; Wait-Settled "the dialog" 2 } @("Cancel")
            & $view "settings" { Send-Keys "ctrl+alt+s"; Wait-Settled "Settings" 3 } @("Cancel")
            Set-Zoom 100
            Set-Verdict -Status $(if ($script:zoomFailed) { "fail" } else { "note" }) -Observed "screen $($screen.Width)x$($screen.Height); $($script:zoomFailed -join ' | '); read the pictures for things off the window or printed over others"
        }
    }

    Invoke-Step -Id "T51.3" -Title "More Tool Windows: icons; Hierarchy opens and closes from the edge" -Expect "every entry has an icon; Hierarchy stands at the edge while open, with '...' and '-' in its header" -LimitSec 150 {
        Set-GuestSettings
        Set-Zoom 100
        Open-InApp "$project\src\inventory.py"
        Invoke-Palette "workspace: close all docks"
        Select-Named "More Tool Windows"
        Wait-Settled "the list of tool windows" 2
        Add-Picture "more-windows-list"
        Select-Named "Hierarchy*"
        Wait-Settled "the Hierarchy window" 3
        Add-Picture "hierarchy-open"
        $button = Get-ControlPoint "Hierarchy" 5
        $openNames = @(Get-AppElements -TimeoutSec 3 | ForEach-Object { $_.Name })
        if ($button) { Send-Click -X $button.X -Y $button.Y; Wait-Settled "Hierarchy closes" 2 }
        Add-Picture "hierarchy-closed"
        Set-Checks @(New-Check "a button 'Hierarchy' at the edge while it is open" ([bool]$button) ($openNames -join ', ')) `
            -Look "icons beside every entry of 'more-windows-list'; in 'hierarchy-open' the icon at the edge and '...' and '-' in the header; in 'hierarchy-closed' the window is gone"
    }

    Invoke-Step -Id "T51.4" -Title "Settings search: word wrap, tab size, python; Enter and F3" -Expect "the hit is shown and marked, Enter and F3 walk on, 'Code Style' stands once" -LimitSec 200 {
        Set-GuestSettings
        foreach ($query in "word wrap", "tab size", "python") {
            $file = $query -replace ' ', '-'
            Send-Keys "ctrl+alt+s"
            Wait-Settled "Settings" 3
            Send-Text $query
            Wait-Settled "the hits of $query" 3
            Add-Picture "search-$file"
            Send-Keys "enter"
            Wait-Settled "the next hit" 1
            Add-Picture "search-$file-enter"
            Send-Keys "f3"
            Wait-Settled "the hit after it" 1
            Add-Picture "search-$file-f3"
            Send-Keys "esc"
            Wait-Settled "the search or Settings closes"
            if (Get-ControlPoint "Cancel" 1) { Send-Keys "esc"; Wait-Settled "Settings closes" }
        }
        Set-Verdict -Status note -Observed "read the pictures: the hit and its mark, another hit after Enter and F3, 'Code Style' once in the tree"
    }

    Invoke-Step -Id "T51.5" -Title "A character the encoding lacks: Cancel says nothing, an autosave tells once" -Expect "no message after Cancel; one message with 'Choose What to Do', which asks" -LimitSec 180 {
        $latin = "$project\last-latin.txt"
        [void](Invoke-GuestCode -Code "[IO.File]::WriteAllBytes('$latin', [byte[]](0x43, 0x61, 0x66, 0xE9, 0x0D, 0x0A))")
        $choices = { @(Get-AppElements -TimeoutSec 3 | Where-Object { $_.Name -ceq "Choose What to Do" }).Count }
        Set-GuestSettings
        Open-InApp $latin
        Send-Keys "ctrl+end"
        Set-GuestClipboard $arrow
        Send-Keys "ctrl+v", "ctrl+s"
        $asked = Wait-Name "*cannot be saved as*" 10
        Select-Named "Cancel"
        Wait-Settled "after Cancel" 3
        Add-Picture "encoding-after-cancel"
        $afterCancel = & $choices
        Set-GuestSettings @{ autosave = @{ after_delay = @{ milliseconds = 1000 } } }
        Wait-Settled "the setting is read" 3
        Send-Text "abc"
        Wait-Settled "the automatic save" 4
        $once = & $choices
        Add-Picture "encoding-autosave"
        Send-Text "def"
        Wait-Settled "the next automatic save" 4
        $still = & $choices
        Add-Picture "encoding-autosave-again"
        $again = [pscustomobject]@{ Ok = $false; Names = "no 'Choose What to Do'" }
        if ($once) {
            Select-Named "Choose What to Do"
            $again = Wait-Name "*cannot be saved as*" 10
            Add-Picture "encoding-choose"
            Select-Named "Cancel"
        }
        $size = (Invoke-GuestCode -Code "([IO.File]::ReadAllBytes('$latin')).Length" -InProcess).Trim()
        Set-GuestSettings
        Set-Checks @((New-Check "Ctrl+S asks" $asked.Ok $asked.Names), (New-Check "no message after Cancel" ($afterCancel -eq 0) "$afterCancel"),
            (New-Check "one message after an autosave" ($once -eq 1 -and $still -eq 1) "$once, then $still"),
            (New-Check "'Choose What to Do' asks" $again.Ok $again.Names), (New-Check "the file unchanged" ($size -eq "6") "$size bytes")) `
            -Look "a message in plain words, not over the text being typed"
    }

    Invoke-Step -Id "T51.6" -Title "Ctrl+V with an image in a terminal: claude.exe and another program" -Expect "claude.exe gets Esc v; the other program gets Ctrl+V" -LimitSec 180 {
        Set-GuestSettings
        Open-InApp "$project\src\inventory.py"
        Send-Keys "alt+f12"
        Wait-Settled "the prompt" 4
        $got = @{}
        foreach ($program in "claude", "keys") {
            Send-Text "$keys\$program.exe"
            Send-Keys "enter"
            $ready = Wait-GuestFile "$keys\$program.exe.log" "ready" 20
            $code = @'
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$picture = New-Object System.Drawing.Bitmap 64, 48
$graphics = [System.Drawing.Graphics]::FromImage($picture)
$graphics.Clear([System.Drawing.Color]::Tomato)
[System.Windows.Forms.Clipboard]::SetImage($picture)
"image=$([System.Windows.Forms.Clipboard]::ContainsImage())"
'@
            $image = Invoke-GuestCode -Code $code
            Wait-Settled "the program waits" 2
            Send-Keys "ctrl+v"
            $read = Wait-GuestFile "$keys\$program.exe.log" "read " 10
            Add-Picture "paste-image-$program"
            $got[$program] = @((Get-GuestText "$keys\$program.exe.log") -split "`r?`n" | Where-Object { $_ -like 'read *' }) -join ', '
            Send-Typing "q"
            Wait-Settled "the program ends" 2
        }
        Close-ZoomDocks
        Set-Checks @((New-Check "claude.exe gets Esc v (1B 76)" ($got.claude -ceq "read 1B 76") "$($got.claude); $image"),
            (New-Check "keys.exe gets Ctrl+V (16)" ($got.keys -ceq "read 16") "$($got.keys)"))
    }

    Invoke-Step -Id "T51.7" -Title "Notifications for Stop, in front and behind, and 'When Hidden'" -Expect "a toast each time; none in front with 'When Hidden'" -LimitSec 260 {
        Set-GuestSettings
        Open-InApp "$project\src\inventory.py"
        Invoke-Palette "workspace: close all docks"
        Start-MadeUpSession
        $checks = @()
        foreach ($case in @(@{ Name = "front-stop"; Line = "work 6"; Other = $false; Toast = $true }, @{ Name = "front-subagent"; Line = "sub 6"; Other = $false; Toast = $true },
                @{ Name = "behind-stop"; Line = "work 10"; Other = $true; Toast = $true }, @{ Name = "behind-subagent"; Line = "sub 10"; Other = $true; Toast = $true },
                @{ Name = "when-hidden-front"; Line = "work 6"; Other = $false; Toast = $false })) {
            if (-not $case.Toast) {
                Set-GuestSettings @{ agent = @{ notify_when_agent_waiting = "when_hidden" } }
                Wait-Settled "the setting is read" 3
            }
            Show-GuestWindow -ProcessName $app.Process | Out-Null
            Skip-ClaudeLines
            Send-Text $case.Line
            Send-Keys "enter"
            [void](Wait-ClaudeLine " read $($case.Line)$" 15 "the typed line at the made-up claude")
            if ($case.Other) {
                Start-GuestExe -Exe "C:\Windows\System32\notepad.exe"
                Start-Sleep -Seconds 2
                if ((Get-ForegroundName) -ne "notepad") { Send-Keys "alt+tab"; Start-Sleep -Seconds 1 }
                $front = Get-ForegroundName
                $checks += New-Check "another window in front for $($case.Name)" ($front -ne "feathercode") $front
            }
            [void](Get-GuestToasts -Clear)
            $toast = Get-GuestToasts -TimeoutSec $(if ($case.Toast) { 20 } else { 12 })
            Add-Picture "toast-$($case.Name)"
            $checks += if ($case.Toast) { New-Check "a toast for $($case.Name)" ($toast.Count -ge 1) "$($toast.Count) $($toast.Text)" }
            else { New-Check "no toast for $($case.Name)" ($toast.Count -eq 0) "$($toast.Count) $($toast.Text)" }
            if ($case.Other) {
                [void](Invoke-GuestCode -Code "Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force" -InProcess)
                Wait-Settled "Notepad is gone" 2
            }
        }
        Set-GuestSettings
        Set-Checks $checks -Look "the banner of each toast, with the project and what the agent did"
    }

    Invoke-Step -Id "T51.8" -Title "The menu of the tray icon follows the dark and light mode of Windows" -Expect "dark in the dark mode, light in the light one" -LimitSec 150 {
        Start-GuestExe -Exe $tray -Arguments "--quit"
        [void](Wait-GuestProcessGone -Name "feathercode-tray" -TimeoutSec 20)
        # With this variable the popup, which the icon starts, gives UI Automation its controls.
        [void](Invoke-GuestCode -Code "`$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process '$tray'")
        Wait-Settled "the icon" 5
        # A posted message gives the icon no right to the foreground, as a click would: with the app in
        # front the menu closes at once, so the desktop is shown.
        Send-Keys "win+d"
        foreach ($mode in @(@{ Name = "dark"; Light = 0 }, @{ Name = "light"; Light = 1 }, @{ Name = "dark-again"; Light = 0 })) {
            Set-GuestLightMode $mode.Light
            Show-TrayIconMenu
            Add-Picture "tray-menu-$($mode.Name)"
            Send-Keys "esc"
            Wait-Settled "the menu closes"
        }
        Set-GuestLightMode 1
        Send-Keys "win+d"
        Set-Verdict -Status note -Observed "read the pictures: the menu at the lower right is dark, light, dark"
    }

    Invoke-Step -Id "T51.9" -Title "Running Sessions: open window, closed window, Stop" -Expect "the working session is listed, says 'Window closed', and Stop ends it without closing another window" -LimitSec 260 {
        Set-GuestSettings
        Open-InApp "$project\src\inventory.py"
        Invoke-Palette "workspace: close all docks"
        Start-MadeUpSession
        Skip-ClaudeLines
        Send-Text "work 600"
        Send-Keys "enter"
        [void](Wait-ClaudeLine ' read work 600$' 15 "the typed line")
        [void](Wait-Step "the report says working" 15 { (Get-ReportState) -eq "working" })
        $row = "Open *Claude Code in *"
        [void](Open-TrayPopup)
        $open = Invoke-NamedControl $row -ProcessName "feathercode-tray" -NoClick -TimeoutSec 10
        $openNames = @($script:seenNames | Where-Object { $_ -like 'Open *' }) -join ' | '
        Add-Picture "running-window-open"
        Start-GuestExe -Exe $tray -Arguments "--quit"
        [void](Wait-GuestProcessGone -Name "feathercode-tray" -TimeoutSec 20)
        [void](Invoke-GuestCode -Code "`$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process '$tray'")
        Wait-Settled "the icon" 3
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Keys "alt+f4"
        Wait-Settled "the window closes" 3
        $hidden = @(Get-AppWindows).Count -eq 0
        [void](Open-TrayPopup)
        $closed = Invoke-NamedControl "*Window closed" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 10
        $closedNames = @($script:seenNames | Where-Object { $_ -like 'Open *' }) -join ' | '
        Add-Picture "running-window-closed"
        # Another window of the running IDE, which Stop must leave open.
        [void](Invoke-GuestCode -Code "New-Item -ItemType Directory -Force '$other' | Out-Null; [IO.File]::WriteAllText('$other\beside.txt', 'beside'); `$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process '$($app.Target)\feathercode.exe' -ArgumentList '`"$other`"'")
        [void](Wait-Until -What "the other window" -TimeoutSec 60 -IntervalMs 700 { @(Get-AppWindows).Count })
        Wait-Settled "the other window is drawn" 4
        $before = @(Get-AppWindows).Count
        [void](Open-TrayPopup)
        $stop = Invoke-NamedControl "Stop *" -ProcessName "feathercode-tray" -TimeoutSec 10
        $gone = Wait-Step "the made-up claude has ended" 30 { @(Get-ClaudeProcesses).Count -eq 0 }
        Wait-Settled "the list without it" 3
        Add-Picture "running-after-stop"
        $after = @(Get-AppWindows).Count
        $script:openProject = ""
        Set-Checks @((New-Check "the session is listed with its window open" $open $openNames), (New-Check "no window after Alt+F4" $hidden "a window"),
            (New-Check "the row says 'Window closed'" $closed $closedNames), (New-Check "Stop ends the agent" ($stop -and $gone) "Stop found: $stop; ended: $gone"),
            (New-Check "the other window stays open" ($before -ge 1 -and $after -eq $before) "$before, then $after"))
    }

    Invoke-Step -Id "T51.10" -Title "The popup asks GitHub once, and has 'Check for Updates'" -Expect "the second opening does not ask; the menu of Feather's row has 'Check for Updates'" -LimitSec 150 {
        Stop-App
        $script:openProject = ""
        $file = "$guestHome\AppData\Local\FeatherCode\tray_releases.json"
        $written = { (Invoke-GuestCode -Code "if (Test-Path '$file') { (Get-Item '$file').LastWriteTimeUtc.ToString('o') } else { 'absent' }" -InProcess).Trim() }
        Start-GuestExe -Exe $tray -Arguments "--quit"
        [void](Wait-GuestProcessGone -Name "feathercode-tray" -TimeoutSec 20)
        [void](Invoke-GuestCode -Code "Remove-Item '$file' -Force -ErrorAction SilentlyContinue; `$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process '$tray'")
        Wait-Settled "the icon" 3
        [void](Open-TrayPopup)
        Add-Picture "popup-first"
        $first = & $written
        Send-Keys "esc"
        $popup = Get-TrayPopupWindow
        if ($popup) { Set-TrayFocus $popup; Send-Keys "esc" }
        Wait-Settled "the popup closes" 2
        Start-TrayByShortcut
        [void](Wait-Step "the popup's window" 15 { $script:popup = Get-TrayPopupWindow; $script:popup })
        Add-Picture "popup-second-at-once"
        Hold-For 6 -Reason "T51.10: a second request would have answered by now"
        $second = & $written
        Set-TrayFocus $script:popup
        Send-Keys "down", "shift+f10"
        Wait-Settled "the menu of Feather" 2
        Add-Picture "popup-menu"
        $menu = Invoke-NamedControl "Check for Updates" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 6
        Send-Keys "esc", "esc"
        Start-GuestExe -Exe $tray -Arguments "--quit"
        Set-Checks @((New-Check "the first opening keeps what GitHub said" ($first -ne 'absent') $first), (New-Check "the second opening does not ask again" ($first -eq $second) "$first, then $second"),
            (New-Check "'Check for Updates' in the menu" $menu ($script:seenNames -join ', '))) -Look "no 'Checking for updates' in 'popup-second-at-once'"
    }

    Invoke-Step -Id "T51.11" -Title "Enter on a focused Cancel: New Project, Push, Rename of a branch" -Expect "each cancels" -LimitSec 240 {
        Set-GuestSettings
        Start-Feather $project
        Open-InApp "$project\src\inventory.py"
        $checks = @()
        $new = "$guestHome\Documents"
        Invoke-Palette "feather project: new project"
        Send-Keys "ctrl+a"
        Send-Text "vm-cancelled"
        Send-Keys "tab", "ctrl+a"
        Send-Text $new
        $there = Set-FocusByTab "Cancel" 30
        Add-Picture "cancel-new-project"
        Send-Keys "enter"
        Wait-Settled "the dialog closes" 3
        $open = [bool](Get-ControlPoint "Create" 2)
        $checks += New-Check "New Project: Cancel by Enter" ($there -and -not $open -and -not (Test-GuestPath "$new\vm-cancelled")) "reached: $there; dialog open: $open; tabbed: $($script:tabbed -join ', ')"
        if ($open) { Send-Keys "esc" }
        $remote = { (Get-GuestGit "$project.git" "rev-parse main") -join " " }
        $head = & $remote
        Send-Keys "ctrl+shift+k"
        Wait-Settled "Push Commits" 3
        $there = Set-FocusByTab "Cancel" 30
        Add-Picture "cancel-push"
        if ($there) { Send-Keys "enter" } else { Send-Keys "esc" }
        Wait-Settled "the dialog closes" 4
        $open = [bool](Get-ControlPoint "Push" 2)
        $now = & $remote
        $checks += New-Check "Push: Cancel by Enter" ($there -and -not $open -and $now -eq $head) "reached: $there; dialog open: $open; remote $head, then $now; tabbed: $($script:tabbed -join ', ')"
        if ($open) { Send-Keys "esc" }
        Send-Keys "alt+backtick"
        Wait-Settled "the branches popup" 3
        Send-Text "side"
        Send-Keys "enter"
        Wait-Settled "the menu of the branch" 2
        Select-Named "Rename*"
        Wait-Settled "the name form" 2
        Send-Keys "ctrl+a"
        Send-Text "renamed"
        $there = Set-FocusByTab "Cancel"
        Add-Picture "cancel-rename"
        if ($there) { Send-Keys "enter" } else { Send-Keys "esc" }
        Wait-Settled "the form closes" 3
        $branches = (Get-GuestGit $project "branch --list") -join " "
        $checks += New-Check "Rename: Cancel by Enter" ($there -and $branches -match '\bside\b' -and $branches -notmatch 'renamed') "reached: $there; branches: $branches; tabbed: $($script:tabbed -join ', ')"
        Send-Keys "esc"
        Set-Checks $checks
    }

    Invoke-Step -Id "T51.12" -Title "View, Appearance; Find Action from the terminal; Insert UUID v7" -Expect "no wrong shortcut in the menu; Ctrl+Shift+A opens Find Action; the command is found" -LimitSec 200 {
        Set-GuestSettings
        Start-Feather $project
        Open-InApp "$project\src\inventory.py"
        Invoke-Palette "workspace: close all docks"
        Send-Keys "f10"
        Wait-Settled "the main menu"
        $view = @(Get-AppElements -Until "View" -TimeoutSec 8 | Where-Object { $_.Name -ceq "View" }) | Select-Object -First 1
        Move-Pointer -X ($view.X - 20) -Y $view.Y
        Start-Sleep -Milliseconds 300
        Move-Pointer -X $view.X -Y $view.Y
        Wait-Settled "the View menu"
        Add-Picture "view-menu"
        Select-MenuEntry "Appearance"
        Add-Picture "view-appearance-shortcuts"
        Send-Keys "esc", "esc", "esc"
        Send-Keys "alt+f12"
        Wait-Settled "the prompt" 4
        Send-Keys "ctrl+shift+a"
        Wait-Settled "Find Action" 3
        Send-Text "insert uuid"
        Wait-Settled "the hits" 2
        Add-Picture "find-action-from-terminal"
        Send-Keys "esc"
        Wait-Settled "it closes"
        Invoke-Palette "workspace: close all docks"
        Open-InApp "$project\notes.md"
        Send-Keys "shift", "shift"
        Wait-Settled "Search Everywhere"
        Send-Text "Insert UUID"
        Wait-Settled "the hits" 3
        Add-Picture "search-insert-uuid"
        $found = Wait-Name "*UUID v7*" 6
        Send-Keys "esc", "esc"
        Set-Checks @(New-Check "'Insert UUID v7' in Search Everywhere" $found.Ok $found.Names) `
            -Look "no shortcut beside 'Toggle Left Tool Windows' and 'Reset Code Font Size' that does something else; in 'find-action-from-terminal' the Find Action window over the terminal"
    }

    Invoke-Step -Id "T51.13" -Title "A click on a session in the tray brings the hidden window at once" -Expect "'Opening Feather...' stays, and the window is in front within 3 seconds" -LimitSec 300 {
        Set-GuestSettings
        Start-Feather $project
        Open-InApp "$project\src\inventory.py"
        Invoke-Palette "workspace: close all docks"
        Start-MadeUpSession
        Skip-ClaudeLines
        Send-Text "work 600"
        Send-Keys "enter"
        [void](Wait-ClaudeLine ' read work 600$' 15 "the typed line")
        [void](Wait-Step "the report says working" 15 { (Get-ReportState) -eq "working" })
        Restart-GuestTray
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Keys "alt+f4"
        Wait-Settled "the window closes" 3
        $hidden = @(Get-AppWindows).Count -eq 0
        Hold-For 70 -Reason "T51.13: Windows puts the hidden program into efficiency mode"
        # Waits for the click, then for the window of the app in front, and writes down the time between.
        $watch = @'
Add-Type -Namespace VmTest -Name Click -MemberDefinition '
[DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);'
[void][VmTest.Click]::GetAsyncKeyState(1)
Set-Content C:\vmtest\click-ready.txt 'ready'
$end = (Get-Date).AddSeconds(90)
# 1: the button was pressed since the last look, also when it is up again.
while (-not ([VmTest.Click]::GetAsyncKeyState(1) -band 0x8001) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 10 }
$clock = [System.Diagnostics.Stopwatch]::StartNew()
while ($clock.Elapsed.TotalSeconds -lt 20) {
    $id = [uint32]0
    [void][VmTest.Click]::GetWindowThreadProcessId([VmTest.Click]::GetForegroundWindow(), [ref]$id)
    if ((Get-Process -Id $id -ErrorAction SilentlyContinue).ProcessName -eq 'feathercode') { break }
    Start-Sleep -Milliseconds 30
}
Set-Content C:\vmtest\click.txt "ms=$($clock.ElapsedMilliseconds)"
'@
        Set-GuestFile "C:\vmtest\click.ps1" $watch
        [void](Open-TrayPopup)
        $row = if (Invoke-NamedControl "Open *Claude Code in *" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 10) { $script:namedPoint }
        [void](Invoke-GuestCode -Code "Remove-Item C:\vmtest\click.txt, C:\vmtest\click-ready.txt -ErrorAction SilentlyContinue; Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','C:\vmtest\click.ps1'; foreach (`$i in 1..[Environment]::ProcessorCount) { Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-Command','`$end=(Get-Date).AddSeconds(40); while((Get-Date) -lt `$end){}' }")
        Hold-For 4 -Reason "T51.13: the load is there and the watcher waits"
        [void](Wait-GuestFile "C:\vmtest\click-ready.txt" 'ready' 30)
        if ($row) { Send-Click -X $row.X -Y $row.Y }
        Add-Picture "tray-opening"
        $timed = Wait-GuestFile "C:\vmtest\click.txt" 'ms=\d+' 40
        $milliseconds = if ($timed.Value -match 'ms=(\d+)') { [int]$Matches[1] } else { -1 }
        Add-Picture "tray-opened"
        Set-Checks @((New-Check "no window after Alt+F4" $hidden "a window"), (New-Check "the session is in the tray window" ([bool]$row) ($script:seenNames -join ', ')),
            (New-Check "the window of the app in front within 3 s of the click" ($milliseconds -ge 0 -and $milliseconds -le 3000) "$milliseconds ms")) `
            -Look "'Opening Feather...' in 'tray-opening'"
    }

    Stop-App
    $script:openProject = ""
    $script:guestExtraPath = $null
    $app.ExpectedErrors = $expected
    Set-GuestSettings
}

# ---------------------------------------------------------------- T52, the candidate over the published version
# What an update keeps, as far as it can be seen before the release. Needs -UpdateFrom.

# What T52 wants to find again after the program was replaced. Starts the app on the project.
function Get-KeptChecks {
    param([string]$Case)
    Stop-App
    $script:openProject = ""
    Skip-ClaudeLines
    Start-Feather $project
    Wait-Settled "the restored window" 4
    Add-Picture "$Case-after"
    # The command palette opens from the editor in every version; the terminal of the session keeps its keys.
    $resumed = Wait-Step "the session is resumed" 20 { Get-ClaudeLines | Where-Object { $_ -match ' RESUMED ' } }
    Open-InApp "$project\notes.md"
    Show-SessionList
    $names = @(Get-AppElements -Until "Add Folder" -TimeoutSec 5 | ForEach-Object { $_.Name })
    if (-not $resumed -and (Invoke-NamedControl "Claude Code, *" -TimeoutSec 5)) {
        # A tab behind another one goes on when it is shown.
        $resumed = Wait-Step "the session is resumed by a click" 30 { Get-ClaudeLines | Where-Object { $_ -match ' RESUMED ' } }
    }
    Add-Picture "$Case-sessions"
    Open-InApp "$project\notes.md"
    Invoke-Palette "projects: open recent"
    Wait-Settled "the recent projects" 3
    Add-Picture "$Case-recent"
    $recent = @(Get-AppElements -Until "*Feather earlier*" -TimeoutSec 5 | ForEach-Object { $_.Name })
    Send-Keys "esc"
    $after = Get-GuestText $settingsFile
    $keymapAfter = Get-GuestText "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    New-Check "settings.json unchanged" ($after -ceq $script:settingsBefore) $after
    New-Check "keymap.json unchanged" ($keymapAfter -ceq $script:keymapBefore) $keymapAfter
    New-Check "'Feather earlier' among the recent projects" ([bool]($recent -like "*Feather earlier*")) ($recent -join ', ')
    New-Check "the agent session is resumed and listed" ($script:session -eq "started" -and $resumed -and [bool]($names -like "*Claude Code*")) "$($script:session); resumed: $resumed; $($names -join ', ')"
}

function Invoke-OverOldGroup {
    $project = "$guestHome\Documents\Feather kept"
    $older = "$guestHome\Documents\Feather earlier"
    $settingsFile = "$guestHome\AppData\Roaming\FeatherCode\settings.json"
    $oldSetup = "$guestHome\Downloads\FeatherCode-published.exe"
    Start-PackageGroup -Minutes 36

    Invoke-Step -Id "T52.0" -Title "The published version alone in the guest" -Expect "the candidate is uninstalled, its data is removed, the published version is installed" -LimitSec 400 -Setup {
        if (-not $UpdateFrom) { Set-Verdict -Status inconclusive -Observed "no -UpdateFrom installer"; $script:groupEnd = Get-AwakeSeconds; return }
        Stop-App
        $script:openProject = ""
        New-Item -ItemType Directory -Force (Join-Path $logs "published") | Out-Null
        $copy = Join-Path $logs "published\FeatherCode-published.exe"
        Copy-Item -LiteralPath $UpdateFrom -Destination $copy -Force
        Copy-ToGuest -Path $copy -GuestDirectory "$guestHome\Downloads"
        Remove-Item -LiteralPath $copy -Force
        $removed = Invoke-GuestSetup -Exe "$($app.Target)\unins000.exe" -LogName "uninstall-before-published"
        [void](Invoke-GuestCode -Code "Start-Sleep 5; Remove-Item '$($app.Target)', `"`$env:APPDATA\FeatherCode`", `"`$env:LOCALAPPDATA\FeatherCode`" -Recurse -Force -ErrorAction SilentlyContinue")
        $run = Invoke-GuestSetup -Exe $oldSetup -LogName "setup-published"
        Stop-App
        $version = Get-ProgramVersion
        Set-Check ($run.Output -match 'setup exit: 0' -and $version -like "$oldVersion*") "installed $version" -Output "$($removed.Output)`n$($run.Output)"
    }

    Invoke-Step -Id "T52.1" -Title "The published version is used: settings, two projects, open tabs, an agent session" -Expect "all of it is there" -LimitSec 300 {
        Install-MadeUpClaude
        [void](Invoke-GuestCode -Code "New-Item -ItemType Directory -Force '$older' | Out-Null; [IO.File]::WriteAllText('$older\old.txt', 'old')")
        Set-GuestSettings @{ buffer_font_size = 17 }
        Start-Feather $older
        Hold-For 3 -Reason "T52.1: the project reaches the database"
        Close-AllWindows
        Stop-App
        $script:openProject = ""
        Start-NewsProject $project -Settings @{ buffer_font_size = 17 } -Keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        if (Get-ControlPoint "Trust and Continue" 3) { Select-Named "Trust and Continue" }
        Open-InApp "$project\notes.md"
        Open-InApp "$project\src\inventory.py"
        $script:session = "none"
        try {
            Start-MadeUpSession
            Skip-ClaudeLines
            Send-Text "work 3"
            Send-Keys "enter"
            [void](Wait-ClaudeLine ' hook Stop ' 30 "the Stop hook")
            $script:session = "started"
        } catch { $script:session = "not started: $($_.Exception.Message)" }
        Invoke-Palette "feather agent sessions: toggle focus"
        Wait-Settled "the list of sessions" 3
        Add-Picture "kept-before"
        $script:settingsBefore = Get-GuestText $settingsFile
        Close-AllWindows
        [void](Wait-GuestProcessGone -Name $app.Process -TimeoutSec 90 -What "the app ends")
        Stop-App
        $script:openProject = ""
        # Or the next step would start the app again before the setup runs over it.
        $script:stepProject = ""
        # Feather's own update copies the database first; the setup of the next step does not. The app has ended, so its log is in the file.
        $copied = Invoke-GuestCode -Code @'
$folder = "$env:LOCALAPPDATA\FeatherCode\db"
$file = Get-ChildItem $folder -Recurse -Filter db.sqlite | Where-Object { $_.Directory.Name -ne 'backups' } | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if ($file) {
    New-Item -ItemType Directory -Force "$folder\backups" | Out-Null
    Copy-Item -LiteralPath $file.FullName "$folder\backups\__VERSION__.sqlite" -Force
    $log = Get-Item "$($file.FullName)-wal" -ErrorAction SilentlyContinue
    "database=$($file.FullName) log=$([int64]$log.Length)"
}
'@.Replace('__VERSION__', "$oldVersion")
        Set-Verdict -Status $(if ($copied -match 'database=.* log=0') { "note" } else { "fail" }) -Observed "agent session: $($script:session); copy of the database: $copied; settings: $($script:settingsBefore)"
    }

    Invoke-Step -Id "T52.2" -Title "The candidate over it keeps settings, recent projects, tabs and sessions" -Expect "settings and keymap unchanged; the tabs, the other project and the session are there" -LimitSec 400 {
        $script:keymapBefore = Get-GuestText "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
        $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-over-published"
        $newVersion = "$((Get-Item $Installer).VersionInfo.ProductVersion)".Trim()
        $version = Get-ProgramVersion
        Set-Checks (@(New-Check "the setup of the candidate ends well" ($run.Output -match 'setup exit: 0' -and $version -like "$newVersion*") "$($run.Output) $version") + @(Get-KeptChecks "kept")) `
            -Look "'kept-after' has the tabs of 'kept-before' and the font size; the session in 'kept-sessions'"
    }

    # The real way back: the tray gets the published version from GitHub and puts its copy of the database in place.
    Invoke-Step -Id "T52.3" -Title "'Go Back to This' in the tray: the published version again" -Expect "it starts, and the settings, projects, tabs and session of that version are there" -LimitSec 700 {
        Close-AllWindows
        Stop-App
        $script:openProject = ""
        Restart-GuestTray
        $popup = Open-TrayPopup
        Show-TrayOlderVersions $popup.Window
        Add-Picture "back-versions"
        if (-not (Invoke-NamedControl "Go back to version $oldVersion" -ProcessName "feathercode-tray" -TimeoutSec 20)) { throw "the tray offers no $oldVersion`: $($script:seenNames -join ', ')" }
        Wait-Settled "the question" 2
        Add-Picture "back-question"
        $asked = Invoke-NamedControl "Go Back" -ProcessName "feathercode-tray" -TimeoutSec 8
        $question = $script:seenNames -join ' '
        $done = Wait-Step "the published version is installed" 300 {
            if (-not (Test-GuestPath "$($app.Target)\feathercode.exe")) { return $false }
            $script:backVersion = Get-ProgramVersion
            $script:backVersion -like "$oldVersion*" -and -not (Test-GuestProcess "auto_update_helper")
        }
        Hold-For 10 -Reason "T52.3: the tray finishes its work"
        Add-Picture "back-installed"
        $newVersion = "$((Get-Item $Installer).VersionInfo.ProductVersion)".Trim()
        $copies = Invoke-GuestCode -Code "Get-ChildItem `"`$env:LOCALAPPDATA\FeatherCode\db\backups`" | ForEach-Object { `"copy=`$(`$_.Name) `$(`$_.Length)`" }; 'listed'" -InProcess
        Set-Checks (@((New-Check "the tray asks first" $asked $question),
                (New-Check "version $oldVersion is installed" $done $script:backVersion),
                (New-Check "the database of $newVersion is kept as a copy" ($copies -match "copy=$([regex]::Escape($newVersion))\.sqlite [1-9]") $copies)) + @(Get-KeptChecks "back")) `
            -Look "'back-question' names the list of agent sessions; 'back-after' has the tabs of 'kept-before' and the font size; the session in 'back-sessions'" -Output ((Get-TrayLog) -join "`n")
    }

    Invoke-Step -Id "T52.4" -Title "The candidate once more, after the way back" -Expect "it starts, and the settings, projects, tabs and session are there" -LimitSec 400 {
        Close-AllWindows
        Stop-App
        $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-again"
        $newVersion = "$((Get-Item $Installer).VersionInfo.ProductVersion)".Trim()
        $version = Get-ProgramVersion
        Set-Checks (@(New-Check "the setup of the candidate ends well" ($run.Output -match 'setup exit: 0' -and $version -like "$newVersion*") "$($run.Output) $version") + @(Get-KeptChecks "again")) `
            -Look "'again-after' has the tabs of 'kept-before' and the font size; the session in 'again-sessions'"
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    $script:guestExtraPath = $null
    if ($UpdateFrom) {
        $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-t52-end"
        if ($run.Output -notmatch 'setup exit: 0') { Write-Warning "the release under test was not installed again: $($run.Output)" }
    }
    Set-GuestSettings
}

# ---------------------------------------------------------------- T53, the tray, the way back, jobs and Tab

# The tray program again, with the variable that makes its window give UI Automation its controls.
function Restart-GuestTray {
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    # Waited for: a "--quit" that is still on its way would end the program that starts next.
    if (Test-GuestProcess "feathercode-tray") {
        [void](Invoke-GuestExe -Exe $tray -Arguments "--quit" -TimeoutSec 20)
        [void](Wait-GuestProcessGone -Name "feathercode-tray" -TimeoutSec 20)
    }
    [void](Invoke-GuestCode -Code "`$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process '$tray'")
    Wait-Settled "the icon" 3
    if (-not (Test-GuestProcess "feathercode-tray")) { throw "the tray program did not stay" }
}

function Stop-T53Programs {
    Stop-App
    $script:openProject = ""
    $numbers = @(Get-ClaudeProcesses | ForEach-Object { $_.Id }) -join ","
    if ($numbers) { [void](Invoke-GuestCode -Code "Stop-Process -Id $numbers -Force -ErrorAction SilentlyContinue" -InProcess) }
    [void](Invoke-GuestCode -Code "Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item `"`$env:LOCALAPPDATA\FeatherCode\background_agents.json`" -Force -ErrorAction SilentlyContinue" -InProcess)
}

# A folder of its own for each use: the made-up claude's session of an earlier one is not restored.
function New-T53Folder {
    param([string]$Name)
    $folder = "$guestHome\Documents\Feather t53 $Name"
    [void](Invoke-GuestCode -Code "Remove-Item -LiteralPath '$folder' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$folder' | Out-Null; [IO.File]::WriteAllText('$folder\typed.txt', `"start``n`")" -InProcess)
    $folder
}

# A start restores the windows of the session before it; a step that counts windows wants its own only.
function Close-OtherWindows {
    param([string]$Project)
    $name = Split-Path -Leaf $Project
    if (-not @(@(Get-AppWindows) -notlike "*$name*").Count) { return }
    $code = @'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$ids = @(Get-Process feathercode -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
foreach ($window in [System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
    if ($ids -contains $window.Current.ProcessId -and $window.Current.Name -notlike '*__NAME__*') {
        $pattern = $null
        if ($window.TryGetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern, [ref]$pattern)) { $pattern.Close() }
    }
}
'@.Replace('__NAME__', $name)
    [void](Invoke-GuestCode -Code $code)
    [void](Wait-Step "only the window of $name" 15 { -not @(@(Get-AppWindows) -notlike "*$name*").Count })
    Show-GuestWindow -ProcessName $app.Process | Out-Null
}

# The app on the project with the tray running. -Line starts a session of the made-up claude and
# types this line into it.
function Start-T53App {
    param([string]$Project, [hashtable]$Settings = @{}, [string]$Line = "")
    Stop-T53Programs
    Set-GuestSettings $Settings
    if (-not (Test-GuestProcess "feathercode-tray")) { Restart-GuestTray }
    Start-Feather $Project
    Close-OtherWindows $Project
    Open-InApp "$Project\typed.txt"
    if ($Line) {
        Start-MadeUpSession
        Skip-ClaudeLines
        Send-Text $Line
        Send-Keys "enter"
        [void](Wait-ClaudeLine " read $Line`$" 15 "the typed line at the made-up claude")
        [void](Wait-Step "the report says working" 15 { (Get-ReportState) -eq "working" })
    }
}

# Feather started again without arguments, and with the variable without which the new process
# would give UI Automation nothing.
function Start-FeatherAgain {
    [void](Invoke-GuestCode -Code "`$env:Path = '$($script:claudeFolder);$($script:guestGit);' + `$env:Path; `$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process '$($app.Target)\feathercode.exe'")
}

# The X of a maximized window at 100 percent.
function Close-ByCross {
    Show-Maximized
    Send-Click -X ((Get-GuestScreenSize).Width - 22) -Y 19
}

# The tray icon, on the taskbar or in the list of hidden icons. A shortcut on the desktop and the
# taskbar button of the window have other places or names.
function Get-TrayIconPoint {
    $screen = Get-GuestScreenSize
    $find = {
        Get-AppElements -ProcessName "explorer" -Until "Feather" -TimeoutSec 3 |
            Where-Object { $_.Name -ceq "Feather" -and $_.X -gt $screen.Width / 2 -and $_.Y -gt $screen.Height / 2 } | Select-Object -First 1
    }
    $icon = & $find
    # Right after the tray program starts, the list of hidden icons can still be without its icon.
    foreach ($attempt in 1..3) {
        if ($icon) { break }
        if (Invoke-NamedControl "Show Hidden Icons*" -ProcessName "explorer" -TimeoutSec 6) {
            Wait-Settled "the hidden icons"
            $icon = & $find
        }
        if (-not $icon -and $attempt -lt 3) { Send-Keys "esc"; Wait-Settled "the taskbar" 3 }
    }
    $icon
}

# The entries of the icon's menu as Windows holds them, a separator as "-", with their middles.
function Get-TrayMenuEntries {
    $code = @'
Add-Type -Namespace VmTest -Name Menu -MemberDefinition '
[StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string name, IntPtr title);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
[DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr first, IntPtr second);
[DllImport("user32.dll")] public static extern int GetMenuItemCount(IntPtr menu);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetMenuString(IntPtr menu, uint item, System.Text.StringBuilder text, int count, uint flags);
[DllImport("user32.dll")] public static extern bool GetMenuItemRect(IntPtr window, IntPtr menu, uint item, out Rect rect);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();'
[void][VmTest.Menu]::SetProcessDPIAware()
$ids = @(Get-Process feathercode-tray -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
$window = [IntPtr]::Zero
while (($window = [VmTest.Menu]::FindWindowEx([IntPtr]::Zero, $window, '#32768', [IntPtr]::Zero)) -ne [IntPtr]::Zero) {
    $owner = [uint32]0
    [void][VmTest.Menu]::GetWindowThreadProcessId($window, [ref]$owner)
    if (-not [VmTest.Menu]::IsWindowVisible($window) -or $ids -notcontains $owner) { continue }
    # MN_GETHMENU
    $menu = [VmTest.Menu]::SendMessage($window, 0x01E1, [IntPtr]::Zero, [IntPtr]::Zero)
    for ($at = 0; $at -lt [VmTest.Menu]::GetMenuItemCount($menu); $at++) {
        $text = New-Object System.Text.StringBuilder 256
        [void][VmTest.Menu]::GetMenuString($menu, $at, $text, 256, 0x400)
        $rect = New-Object VmTest.Menu+Rect
        [void][VmTest.Menu]::GetMenuItemRect([IntPtr]::Zero, $menu, $at, [ref]$rect)
        "entry=$([int](($rect.Left + $rect.Right) / 2))|$([int](($rect.Top + $rect.Bottom) / 2))|$(if ($text.Length) { "$text" } else { '-' })"
    }
    break
}
'listed'
'@
    $said = Invoke-GuestCode -Code $code
    if ($said -notmatch '(?m)^listed') { throw "the guest did not look for the menu: $said" }
    @([regex]::Matches($said, '(?m)^entry=(-?\d+)\|(-?\d+)\|(.*?)\s*$') | ForEach-Object {
            [pscustomobject]@{ X = [int]$_.Groups[1].Value; Y = [int]$_.Groups[2].Value; Text = $_.Groups[3].Value }
        })
}

# A real right click on the icon, which gives the menu the foreground as the user's does.
function Open-TrayMenu {
    $icon = Get-TrayIconPoint
    if (-not $icon) { throw "there is no tray icon of Feather" }
    Send-Click -X $icon.X -Y $icon.Y -Button right
    $script:trayMenu = @()
    [void](Wait-Step "the menu of the icon" 10 { $script:trayMenu = @(Get-TrayMenuEntries); $script:trayMenu.Count })
    if (-not $script:trayMenu) { throw "a right click on the icon opened no menu" }
    $script:trayMenu
}

function Select-TrayMenu {
    param([string]$Text)
    $entry = Open-TrayMenu | Where-Object { $_.Text -ceq $Text } | Select-Object -First 1
    if (-not $entry) { throw "the menu has no '$Text': $($script:trayMenu.Text -join ', ')" }
    Send-Click -X $entry.X -Y $entry.Y
}

# A real click on the icon opens the tray window.
function Open-TrayByIcon {
    $icon = Get-TrayIconPoint
    if (-not $icon) { throw "there is no tray icon of Feather" }
    Send-Click -X $icon.X -Y $icon.Y
    $script:popup = $null
    [void](Wait-Step "the tray window" 15 { $script:popup = Get-TrayPopupWindow; $script:popup })
    if (-not $script:popup) { throw "a click on the icon opened no tray window" }
    Wait-Settled "the tray window" 2
}

# Waits until Feather and the tray program are gone, and says when each one went.
function Wait-FeatherAndTrayGone {
    param([int]$Within)
    $code = @'
$clock = [Diagnostics.Stopwatch]::StartNew()
$app = -1
$tray = -1
do {
    if ($app -lt 0 -and -not (Get-Process feathercode -ErrorAction SilentlyContinue)) { $app = $clock.ElapsedMilliseconds }
    if ($tray -lt 0 -and -not (Get-Process feathercode-tray -ErrorAction SilentlyContinue)) { $tray = $clock.ElapsedMilliseconds }
    if ($app -ge 0 -and $tray -ge 0) { break }
    Start-Sleep -Milliseconds 150
} while ($clock.Elapsed.TotalSeconds -lt __WITHIN__)
"app=$app tray=$tray"
'@.Replace('__WITHIN__', "$Within")
    $said = Invoke-GuestCode -Code $code -TimeoutSec ($Within + 40)
    if ($said -notmatch 'app=(-?\d+) tray=(-?\d+)') { throw "the guest did not watch the processes: $said" }
    [pscustomobject]@{ App = [int]$Matches[1]; Tray = [int]$Matches[2] }
}

function Start-Notepad {
    Start-GuestExe -Exe "C:\Windows\System32\notepad.exe"
    Start-Sleep -Seconds 2
    if ((Get-ForegroundName) -ne "notepad") { Send-Keys "alt+tab"; Start-Sleep -Seconds 1 }
    New-Check "Notepad in front" ((Get-ForegroundName) -eq "notepad") (Get-ForegroundName)
}

# Opens the tray window, clicks the row and times, in the guest, from the click until a window of
# Feather is in front. Meanwhile it looks for the note "Opening Feather..." in the tray window.
# -Load keeps every processor busy for 20 s around the click.
function Invoke-TrayReturn {
    param([string]$Row, [string]$Case, [switch]$Load)
    Open-TrayByIcon
    $found = Invoke-NamedControl $Row -ProcessName "feathercode-tray" -NoClick -TimeoutSec 10
    $point = $script:namedPoint
    Add-Picture "$Case-tray"
    if (-not $found) {
        $names = $script:seenNames -join ', '
        Send-Keys "esc"
        return [pscustomobject]@{ Found = $false; Names = $names; Milliseconds = -1; Opening = -1; PopupGone = $false }
    }
    $watch = @'
Add-Type -Namespace VmTest -Name Click -MemberDefinition '
[DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);'
[void][VmTest.Click]::SetProcessDPIAware()
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
$automation = [System.Windows.Automation.AutomationElement]
$popup = $null
foreach ($process in @(Get-CimInstance Win32_Process -Filter "Name='feathercode-tray.exe'" | Where-Object { "$($_.CommandLine)" -match '--popup' })) {
    $popup = $automation::RootElement.FindFirst([System.Windows.Automation.TreeScope]::Children,
        (New-Object System.Windows.Automation.PropertyCondition($automation::ProcessIdProperty, [int]$process.ProcessId)))
}
[void][VmTest.Click]::GetAsyncKeyState(1)
Set-Content C:\vmtest\click-ready.txt 'ready'
$end = (Get-Date).AddSeconds(60)
while (-not ([VmTest.Click]::GetAsyncKeyState(1) -band 0x8001) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 10 }
$clock = [System.Diagnostics.Stopwatch]::StartNew()
$front = -1
$opening = -1
while ($clock.Elapsed.TotalSeconds -lt 20) {
    $window = [VmTest.Click]::GetForegroundWindow()
    $id = [uint32]0
    [void][VmTest.Click]::GetWindowThreadProcessId($window, [ref]$id)
    if ((Get-Process -Id $id -ErrorAction SilentlyContinue).ProcessName -eq 'feathercode' -and -not [VmTest.Click]::IsIconic($window)) { $front = $clock.ElapsedMilliseconds; break }
    if ($popup -and $opening -lt 0 -and $clock.ElapsedMilliseconds -ge 400) {
        try {
            $note = @($popup.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition) |
                    Where-Object { $_.Current.Name -like 'Opening Feather*' })
            if ($note.Count) {
                $opening = $clock.ElapsedMilliseconds
                $area = [System.Windows.Forms.SystemInformation]::VirtualScreen
                $picture = New-Object System.Drawing.Bitmap $area.Width, $area.Height
                [System.Drawing.Graphics]::FromImage($picture).CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
                $picture.Save('C:\vmtest\opening.png')
            }
        } catch { $popup = $null }
    }
    Start-Sleep -Milliseconds 30
}
Set-Content C:\vmtest\click.txt "ms=$front opening=$opening"
'@
    Set-GuestFile "C:\vmtest\click.ps1" $watch
    [void](Invoke-GuestCode -Code "Remove-Item C:\vmtest\click.txt, C:\vmtest\click-ready.txt, C:\vmtest\opening.png -Force -ErrorAction SilentlyContinue; Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','C:\vmtest\click.ps1'" -InProcess)
    [void](Wait-GuestFile "C:\vmtest\click-ready.txt" 'ready' 20)
    if ($Load) {
        [void](Invoke-GuestCode -Code "foreach (`$i in 1..[Environment]::ProcessorCount) { Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-Command','`$end=(Get-Date).AddSeconds(20); while((Get-Date) -lt `$end){}' }" -InProcess)
        Start-Sleep -Seconds 3
    }
    Send-Click -X $point.X -Y $point.Y
    $timed = Wait-GuestFile "C:\vmtest\click.txt" 'ms=-?\d+ opening=-?\d+' 40
    $milliseconds = -1
    $opening = -1
    if ($timed.Value -match 'ms=(-?\d+) opening=(-?\d+)') { $milliseconds = [int]$Matches[1]; $opening = [int]$Matches[2] }
    Add-Picture "$Case-back"
    if ($opening -ge 0) {
        $script:shotCount += 1
        $file = "{0:d2}-{1}-opening.png" -f $script:shotCount, $Case
        Copy-FromGuest -GuestPath "C:\vmtest\opening.png" -Destination (Join-Path $shots $file)
        $script:pictures.Add($file)
    }
    $gone = Wait-Step "the tray window closes" 6 { -not (Get-TrayPopupWindow) }
    # A second window, as the welcome screen, can come a moment later.
    Wait-Settled "the window is back" 3
    [pscustomobject]@{ Found = $true; Names = ""; Milliseconds = $milliseconds; Opening = $opening; PopupGone = $gone }
}

# One window, and the one of the project.
function New-WindowCheck {
    param([string]$Case, [string]$Project)
    $windows = @(Get-AppWindows)
    $name = Split-Path -Leaf $Project
    New-Check "${Case}: one window, of the project" ($windows.Count -eq 1 -and $windows[0] -like "*$name*") "$($windows.Count): $($windows -join ' | ')"
}

function Get-ReturnChecks {
    param([string]$Case, [object]$Back, [string]$Project)
    New-Check "${Case}: the row is in the tray window" $Back.Found $Back.Names
    New-Check "${Case}: in front within 3 s of the click" ($Back.Milliseconds -ge 0 -and $Back.Milliseconds -le 3000) "$($Back.Milliseconds) ms"
    # The note comes after 0.4 s; the rest is the time that UI Automation needs to see it.
    New-Check "${Case}: 'Opening Feather...' while it waits longer" (($Back.Milliseconds -ge 0 -and $Back.Milliseconds -le 900) -or $Back.Opening -ge 0) "window after $($Back.Milliseconds) ms, note seen at $($Back.Opening) ms"
    New-Check "${Case}: the tray window closed by itself" $Back.PopupGone "still open"
    New-WindowCheck $Case $Project
}

# Typing without a click first: into the made-up claude, which waits for a line, or into the file.
function Test-ReturnTyping {
    param([string]$Case, [string]$Project)
    $marker = "t53$($Case -replace '[^a-z0-9]', '')"
    Skip-ClaudeLines
    Send-Text "${marker}one"
    Add-Picture "$Case-typing-1"
    $before = Get-LastPicture
    Start-Sleep -Seconds 1
    Send-Text "two"
    Add-Picture "$Case-typing-2"
    $pixels = Get-PictureDifference $before (Get-LastPicture) ((Get-GuestScreenSize).Height - 60)
    Send-Keys "enter"
    Start-Sleep -Seconds 2
    $where = ""
    if (@(Get-ClaudeLines) -like "* answer ${marker}onetwo*") { $where = "the terminal" }
    else {
        Send-Keys "ctrl+s"
        if ((Wait-GuestFile "$Project\typed.txt" "${marker}onetwo" 6).Ok) { $where = "the editor" }
    }
    New-Check "${Case}: the text arrives without a click" ([bool]$where) $(if ($where) { $where } else { "neither in the terminal nor in typed.txt" })
    New-Check "${Case}: two pictures 1 s apart while typing differ" ($pixels -gt 0) "$pixels pixels"
}

# Deletes what remembers that the notice of the first closed window was shown.
function Reset-ToldAboutBackground {
    $code = @'
Add-Type -Namespace VmTest -Name Sqlite -MemberDefinition '
[DllImport("winsqlite3.dll")] public static extern int sqlite3_open(byte[] path, out IntPtr database);
[DllImport("winsqlite3.dll")] public static extern int sqlite3_exec(IntPtr database, byte[] sql, IntPtr callback, IntPtr argument, IntPtr error);
[DllImport("winsqlite3.dll")] public static extern int sqlite3_changes(IntPtr database);
[DllImport("winsqlite3.dll")] public static extern int sqlite3_close(IntPtr database);'
foreach ($file in @(Get-ChildItem "$env:LOCALAPPDATA\FeatherCode\db" -Recurse -Filter db.sqlite -ErrorAction SilentlyContinue)) {
    $database = [IntPtr]::Zero
    $opened = [VmTest.Sqlite]::sqlite3_open([Text.Encoding]::UTF8.GetBytes("$($file.FullName)`0"), [ref]$database)
    $result = [VmTest.Sqlite]::sqlite3_exec($database, [Text.Encoding]::UTF8.GetBytes("DELETE FROM kv_store WHERE key='feather_told_about_background'`0"), [IntPtr]::Zero, [IntPtr]::Zero, [IntPtr]::Zero)
    "database=$($file.Directory.Name) open=$opened result=$result changes=$([VmTest.Sqlite]::sqlite3_changes($database))"
    [void][VmTest.Sqlite]::sqlite3_close($database)
}
'reset'
'@
    $said = Invoke-GuestCode -Code $code
    if ($said -notmatch '(?m)^reset') { throw "the guest did not reset the notice: $said" }
    $said
}

# The visible windows of the app as UI Automation places them.
function Get-AppWindowRects {
    $code = $script:GuestTypes + "`n" + @'
[void][VmTest.Windows]::SetProcessDPIAware()
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$ids = @(Get-Process feathercode -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
foreach ($window in [System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
    if ($ids -notcontains $window.Current.ProcessId) { continue }
    $area = $window.Current.BoundingRectangle
    if (-not $area.IsEmpty) { "window=$([int]$area.Left)|$([int]$area.Top)|$([int]$area.Right)|$([int]$area.Bottom)|$($window.Current.Name)" }
}
'listed'
'@
    $said = Invoke-GuestCode -Code $code
    if ($said -notmatch '(?m)^listed') { throw "the guest did not place the app's windows: $said" }
    @([regex]::Matches($said, '(?m)^window=(-?\d+)\|(-?\d+)\|(-?\d+)\|(-?\d+)\|(.*?)\s*$') | ForEach-Object {
            [pscustomobject]@{ Left = [int]$_.Groups[1].Value; Top = [int]$_.Groups[2].Value; Right = [int]$_.Groups[3].Value; Bottom = [int]$_.Groups[4].Value; Title = $_.Groups[5].Value }
        })
}

# One dialog: from where it opens, Tab reaches the controls of -DialogOrder, the next Tab goes on at
# the first control and Shift+Tab goes back to the last. Opened again, Enter on "Cancel" closes it and -DialogSame says that nothing was done.
function Invoke-TabStep {
    param([string]$Step, [string]$DialogName, [scriptblock]$DialogOpen, [string[]]$DialogOrder, [scriptblock]$DialogSame)
    Invoke-Step -Id $Step -Title "Tab and Enter in $DialogName" -Expect "Tab reaches $($DialogOrder -join ', ') with a focus ring, then goes on at the first control, and Shift+Tab back to the last; Enter on Cancel closes it and does nothing" -LimitSec 300 {
        Use-DialogProject
        $file = $DialogName -replace '[^A-Za-z]+', '-'
        & $DialogOpen
        Add-Picture "tab-$file-start"
        $start = Get-LastPicture
        $one = $null
        $tabbed = @()
        $reached = 0
        $rings = @()
        for ($i = 1; $i -le 24 -and $reached -lt $DialogOrder.Count; $i++) {
            Send-Keys "tab"
            $focused = Get-FocusedName
            $tabbed += $focused
            Add-Picture "tab-$file-t$i"
            if ($i -eq 1) { $one = Get-LastPicture }
            if ($focused -like $DialogOrder[$reached]) {
                $reached++
                $rings += Get-LastPicture
            }
        }
        $height = (Get-GuestScreenSize).Height - 60
        $moved = $rings.Count -ge 2
        for ($i = 1; $i -lt $rings.Count; $i++) { if (-not (Get-PictureDifference $rings[$i - 1] $rings[$i] $height)) { $moved = $false } }
        Send-Keys "tab"
        $past = Get-FocusedName
        Add-Picture "tab-$file-past"
        # A field gives UI Automation no name, so the first control is told by its picture: as at
        # the opening or after the first Tab. A blinking caret is fewer pixels than a focus ring.
        $wrapped = Get-LastPicture
        $fromStart = Get-PictureDifference $start $wrapped $height
        $fromOne = Get-PictureDifference $one $wrapped $height
        Send-Keys "shift+tab"
        $back = Get-FocusedName
        Add-Picture "tab-$file-back"
        Send-Keys "esc", "esc"
        Wait-Settled "the dialog closes" 3
        Use-DialogProject
        & $DialogOpen
        $onCancel = Set-FocusByTab "Cancel" 24
        Add-Picture "tab-$file-cancel"
        if ($onCancel) { Send-Keys "enter" } else { Send-Keys "esc" }
        Wait-Settled "the dialog closes" 3
        $open = [bool](Get-ControlPoint "Cancel" 2)
        $same = & $DialogSame
        if ($open) { Send-Keys "esc" }
        Set-Checks @((New-Check "Tab reaches $($DialogOrder -join ', ') in this order" ($reached -eq $DialogOrder.Count) "$reached reached; focused: $($tabbed -join ', ')"),
            (New-Check "the picture changes from one of them to the next" $moved "$($rings.Count) pictures"),
            (New-Check "Tab past the last control goes to the first" ($past -notlike "Application menu*" -and ($fromStart -lt 60 -or $fromOne -lt 60)) "focused: $past; $fromStart pixels from the opening, $fromOne from the first Tab"),
            (New-Check "Shift+Tab on the first goes to $($DialogOrder[-1])" ($back -like $DialogOrder[-1]) "focused: $back"),
            (New-Check "Enter on Cancel closes it" ($onCancel -and -not $open) "Cancel reached: $onCancel; still open: $open"), $same) `
            -Look "a focus ring in each of the 'tab-$file-t' pictures"
    }
}

function Use-DialogProject {
    $project = "$guestHome\Documents\Feather t53 dialogs"
    if (-not $script:t53Dialogs) {
        Stop-T53Programs
        Start-NewsProject $project
        [void](Get-GuestGit $project "branch side")
        $script:t53Dialogs = $true
    } else {
        Set-GuestSettings
        Start-Feather $project
    }
    $script:stepProject = ""
    Close-OtherWindows $project
    Open-InApp "$project\src\inventory.py"
    Close-ZoomDocks
}

function Invoke-TrayReturnGroup {
    $exe = "$($app.Target)\feathercode.exe"
    $dialogs = "$guestHome\Documents\Feather t53 dialogs"
    $script:t53Dialogs = $false
    Start-PackageGroup -Minutes 100

    Invoke-Step -Id "T53.0" -Title "The made-up claude, which can wait for a line, and the tray" -Expect "both are there" -LimitSec 150 -Setup {
        Stop-T53Programs
        Install-MadeUpClaude
        Set-GuestFile "$guestHome\AppData\Roaming\FeatherCode\keymap.json" '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        Set-GuestSettings
        Restart-GuestTray
        $icon = Get-TrayIconPoint
        Add-Picture "tray-icon"
        Send-Keys "esc"
        $runs = Test-GuestProcess "feathercode-tray"
        $said = if ($icon) { "" } else { Get-TrayLog }
        Set-Verdict -Status $(if ($icon) { "pass" } else { "fail" }) -Observed "the tray icon: $(if ($icon) { "at $($icon.X),$($icon.Y)" } else { "not found; the tray program runs: $runs" })" -Output $said
    }

    Invoke-Step -Id "T53.1" -Title "The menu of the tray icon" -Expect "'Open Feather', 'Settings', 'Exit' and nothing else" -LimitSec 150 {
        Start-T53App (New-T53Folder "menu")
        $entries = @(Open-TrayMenu | ForEach-Object { $_.Text })
        Add-Picture "tray-menu"
        Send-Keys "esc", "esc"
        $seen = $entries -join ', '
        Set-Checks @(New-Check "Open Feather, Settings, a line, Exit" (($entries -join '|') -ceq "Open Feather|Settings|-|Exit") $seen)
    }

    Invoke-Step -Id "T53.2" -Title "Exit with a project window and nothing running" -Expect "Feather closes, then the icon goes within 10 s" -LimitSec 180 {
        Start-T53App (New-T53Folder "exit")
        Add-Picture "exit-before"
        Select-TrayMenu "Exit"
        $gone = Wait-FeatherAndTrayGone 20
        $icon = Get-TrayIconPoint
        Add-Picture "exit-after"
        Send-Keys "esc"
        $script:openProject = ""
        Set-Checks @((New-Check "Feather has ended" ($gone.App -ge 0) "after $($gone.App) ms"),
            (New-Check "the tray program ends within 10 s, not before Feather" ($gone.App -ge 0 -and $gone.Tray -ge $gone.App -and $gone.Tray -le 10000) "Feather after $($gone.App) ms, tray after $($gone.Tray) ms"),
            (New-Check "no icon left" (-not $icon) "still there"))
    }

    Invoke-Step -Id "T53.3" -Title "Exit while an agent works, then Cancel" -Expect "Feather asks; Cancel keeps Feather and the icon, also 40 s later" -LimitSec 300 {
        Start-T53App (New-T53Folder "cancel") -Line "work 200"
        Select-TrayMenu "Exit"
        $question = Wait-Question "still working" 20
        $front = Get-ForegroundName
        Add-Picture "exit-question"
        if ($question.Asked) { Send-Answer "Cancel" }
        Hold-For 40 -Reason "T53.3: the tray would have gone by now"
        $windows = @(Get-AppWindows)
        $claude = @(Get-ClaudeProcesses).Count
        $tray = Test-GuestProcess "feathercode-tray"
        $icon = Get-TrayIconPoint
        Add-Picture "exit-cancelled-40s"
        Send-Keys "esc"
        Set-Checks @((New-Check "Feather asks about the agent" $question.Asked $question.Text), (New-Check "the question is in front" ($front -eq "feathercode") $front),
            (New-Check "after 40 s the window and the agent are there" ($windows.Count -eq 1 -and $claude -ge 1) "windows: $($windows -join ' | '); claude processes: $claude"),
            (New-Check "after 40 s the tray program and its icon are there" ($tray -and [bool]$icon) "program: $tray; icon: $([bool]$icon)"))
    }

    Invoke-Step -Id "T53.4" -Title "Exit, then Finish in Background" -Expect "the window hides; when the agent ends, Feather and the icon end" -LimitSec 300 {
        Start-T53App (New-T53Folder "finish") -Line "work 60"
        Select-TrayMenu "Exit"
        $question = Wait-Question "still working" 20
        Add-Picture "finish-question"
        if ($question.Asked) { Send-Answer "Finish in Background" }
        $hidden = Wait-Step "no window" 8 { -not @(Get-AppWindows).Count }
        $running = (Test-GuestProcess "feathercode") -and (Test-GuestProcess "feathercode-tray") -and @(Get-ClaudeProcesses).Count -ge 1
        Add-Picture "finish-hidden"
        [void](Wait-ClaudeLine ' hook Stop ' 90 "the end of the agent's work")
        # Feather keeps a hidden window for a minute after its last agent is idle.
        $gone = Wait-FeatherAndTrayGone 100
        $icon = Get-TrayIconPoint
        Add-Picture "finish-ended"
        Send-Keys "esc"
        $script:openProject = ""
        Set-Checks @((New-Check "Feather asks" $question.Asked $question.Text), (New-Check "no window" $hidden "a window"),
            (New-Check "Feather, the icon and the agent go on" $running "one of them ended"),
            (New-Check "both end after the agent" ($gone.App -ge 0 -and $gone.Tray -ge 0 -and -not $icon) "Feather: $($gone.App) ms, tray: $($gone.Tray) ms after; icon left: $([bool]$icon)"))
    }

    Invoke-Step -Id "T53.5" -Title "Feather's row in the tray window while Notepad is in front" -Expect "after 5 s and after 75 s: the project window in front within 3 s, no second window, typing arrives" -LimitSec 420 {
        $project = New-T53Folder "behind"
        Start-T53App $project
        $checks = @()
        foreach ($rest in 5, 75) {
            $checks += Start-Notepad
            Add-Picture "behind$rest-notepad"
            Hold-For $rest -Reason "T53.5: Feather is not used"
            $back = Invoke-TrayReturn "Open Feather, *" "behind$rest"
            $checks += Get-ReturnChecks "behind, $rest s" $back $project
            $checks += Test-ReturnTyping "behind$rest" $project
            [void](Invoke-GuestCode -Code "Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force" -InProcess)
        }
        Set-Checks $checks
    }

    Invoke-Step -Id "T53.6" -Title "Feather's row in the tray window with the window minimized" -Expect "after 5 s and after 75 s: in front within 3 s, no second window, typing arrives" -LimitSec 420 {
        $project = New-T53Folder "minimized"
        Start-T53App $project
        $checks = @()
        foreach ($rest in 5, 75) {
            $code = $script:GuestTypes + "`n" + $script:GuestWindowOf + "`n[void][VmTest.Windows]::ShowWindow((Get-MainWindow 'feathercode'), 6)"
            [void](Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $code)
            Wait-Settled "the window is minimized" 2
            Add-Picture "minimized$rest"
            $checks += New-Check "minimized before the $rest s" (@(Get-AppWindows).Count -eq 0) (@(Get-AppWindows) -join ' | ')
            Hold-For $rest -Reason "T53.6: Feather is not used"
            $back = Invoke-TrayReturn "Open Feather, *" "minimized$rest"
            $checks += Get-ReturnChecks "minimized, $rest s" $back $project
            $checks += Test-ReturnTyping "minimized$rest" $project
        }
        Set-Checks $checks
    }

    Invoke-Step -Id "T53.7" -Title "Feather's row in the tray window with the window hidden" -Expect "after 5 s and after 75 s: in front within 3 s, one window, typing arrives" -LimitSec 480 {
        $checks = @()
        foreach ($rest in 5, 75) {
            $project = New-T53Folder "hidden$rest"
            Start-T53App $project -Line "wait"
            Close-ByCross
            $checks += New-Check "no window after X ($rest s)" (Wait-Step "no window" 10 { -not @(Get-AppWindows).Count }) (@(Get-AppWindows) -join ' | ')
            Hold-For $rest -Reason "T53.7: Feather is hidden"
            $back = Invoke-TrayReturn "Open Feather, *" "hidden$rest"
            $checks += Get-ReturnChecks "hidden, $rest s" $back $project
            $checks += Test-ReturnTyping "hidden$rest" $project
        }
        Set-Checks $checks
    }

    Invoke-Step -Id "T53.8" -Title "The session's row with the window hidden, once with load" -Expect "after 5 s, and after 75 s with every processor busy: in front within 3 s, one window, typing arrives in the terminal" -LimitSec 480 {
        $checks = @()
        foreach ($case in @(@{ Rest = 5; Load = $false; Name = "session5" }, @{ Rest = 75; Load = $true; Name = "sessionload" })) {
            $project = New-T53Folder $case.Name
            Start-T53App $project -Line "wait"
            Close-ByCross
            $checks += New-Check "no window after X ($($case.Name))" (Wait-Step "no window" 10 { -not @(Get-AppWindows).Count }) (@(Get-AppWindows) -join ' | ')
            Hold-For $case.Rest -Reason "T53.8: Feather is hidden"
            $back = Invoke-TrayReturn "Open *Claude Code in *" $case.Name -Load:$case.Load
            $checks += Get-ReturnChecks $case.Name $back $project
            $checks += Test-ReturnTyping $case.Name $project
        }
        Set-Checks $checks
    }

    Invoke-Step -Id "T53.9" -Title "A second start without arguments while a project is open" -Expect "the same window, no Welcome window" -LimitSec 240 {
        $project = New-T53Folder "again"
        Start-T53App $project -Settings @{ restore_on_startup = "last_session" }
        $checks = @()
        foreach ($case in "in front", "behind Notepad") {
            if ($case -eq "behind Notepad") { $checks += Start-Notepad }
            Start-FeatherAgain
            Hold-For 6 -Reason "T53.9: a second window would be there by now"
            Add-Picture "again-$($case -replace ' ', '-')"
            $front = Get-ForegroundName
            $checks += New-WindowCheck "$case (in front afterwards: $front)" $project
            $checks += New-Check "no Welcome screen, $case" (-not (Get-ControlPoint "Clone Repository" 1)) "'Clone Repository' is there"
        }
        [void](Invoke-GuestCode -Code "Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force" -InProcess)
        Set-Checks $checks -Look "the taskbar in 'again-behind-Notepad'"
    }

    Invoke-Step -Id "T53.10" -Title "Ten rounds of X and start again" -Expect "each time the project, never the Welcome screen, never two windows; rounds 6 to 10 with a working agent" -LimitSec 720 {
        $project = New-T53Folder "rounds"
        Start-T53App $project -Settings @{ restore_on_startup = "last_session" }
        $checks = @()
        $pauses = 300, 1000, 2000, 4000, 6000
        foreach ($round in 1..10) {
            if ($round -eq 6) {
                Start-T53App $project -Settings @{ restore_on_startup = "last_session" }
                Start-MadeUpSession
                Skip-ClaudeLines
                Send-Text "work 600"
                Send-Keys "enter"
                [void](Wait-ClaudeLine ' read work 600$' 15 "the typed line")
            }
            Close-ByCross
            $pause = $pauses[($round - 1) % 5]
            Start-Sleep -Milliseconds $pause
            if ($round -in 1, 6) { Add-Picture "round$round-after-x" }
            $left = "windows: $(@(Get-AppWindows) -join ' | '); Feather runs: $(Test-GuestProcess 'feathercode')"
            Start-FeatherAgain
            $there = Wait-Step "a window in round $round" 30 { @(Get-AppWindows).Count }
            Wait-Settled "the window of round $round" 3
            $windows = @(Get-AppWindows)
            $welcome = [bool](Get-ControlPoint "Clone Repository" 1)
            $ok = $there -and $windows.Count -eq 1 -and $windows[0] -like "*Feather t53 rounds*" -and -not $welcome
            if (-not $ok -or $round -in 1, 5, 6, 10) { Add-Picture "round$round" }
            $checks += New-Check "round ${round}: the project after $pause ms" $ok "windows: $($windows -join ' | '); Welcome: $welcome; before the start: $left"
            if (-not $there) {
                Start-FeatherAgain
                [void](Wait-Step "a window at the next start" 30 { @(Get-AppWindows).Count })
                Wait-Settled "the window" 3
            }
        }
        Set-Checks $checks
    }

    Invoke-Step -Id "T53.11" -Title "Notifications of closing and of an agent that finishes" -Expect "one notification at the first X ever, none at the second, one when a hidden agent finishes" -LimitSec 360 {
        Stop-T53Programs
        $reset = Reset-ToldAboutBackground
        $project = New-T53Folder "toast"
        Start-T53App $project -Line "work 600"
        [void](Get-GuestToasts -Clear)
        Close-ByCross
        [void](Get-GuestToasts -TimeoutSec 20)
        Add-ToastPicture "toast-first-x"
        Hold-For 5 -Reason "T53.11: a second notification would be there by now"
        $first = Get-GuestToasts
        Start-GuestExe -Exe $exe
        [void](Wait-Step "the window is back" 20 { @(Get-AppWindows).Count })
        Wait-Settled "the window is back" 3
        [void](Get-GuestToasts -Clear)
        Close-ByCross
        $second = Get-GuestToasts -TimeoutSec 12
        Add-Picture "toast-second-x"
        $finishing = New-T53Folder "toastdone"
        Start-T53App $finishing -Line "work 30"
        [void](Get-GuestToasts -Clear)
        Close-ByCross
        $hidden = Wait-Step "no window" 10 { -not @(Get-AppWindows).Count }
        [void](Wait-ClaudeLine ' hook Stop ' 60 "the end of the agent's work")
        $done = Get-GuestToasts -TimeoutSec 90
        Add-ToastPicture "toast-finished"
        Set-Checks @((New-Check "one notification at the first X" ($first.Count -eq 1 -and $first.Text -match 'still working') "$($first.Count) $($first.Text); reset: $reset"),
            (New-Check "none at the second X" ($second.Count -eq 0) "$($second.Count) $($second.Text)"),
            (New-Check "one when the hidden agent finishes, also none for closing after a restart" ($hidden -and $done.Count -ge 1 -and $done.Text -notmatch 'still working') "hidden: $hidden; $($done.Count) $($done.Text)")) `
            -Look "the banners in 'toast-first-x' and 'toast-finished'"
    }

    foreach ($withJob in $false, $true) {
        $number = if ($withJob) { 13 } else { 12 }
        $expected = if ($withJob) { "Feather goes on, and the tray lists the session with 'Check the build'" } else { "no question, and Feather ends" }
        Invoke-Step -Id "T53.$number" -Title "A continued session $(if ($withJob) { 'with' } else { 'without' }) a scheduled job, closed while idle" -Expect $expected -LimitSec 300 {
            Stop-T53Programs
            $project = New-T53Folder "resumed$number"
            $session = "00000000-0000-4000-8000-0000000000$number"
            $lines = "New-Session '$session' 'Fix the cart' (Get-Date).AddHours(-3)"
            if ($withJob) {
                $lines += "`n" + @'
$now = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ss.fffZ")
$job = @"
{"type":"assistant","timestamp":"$now","sessionId":"__ID__","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"CronCreate","input":{"cron":"23 * * * *","recurring":true,"prompt":"Check the build"}}]}}
{"type":"user","timestamp":"$now","sessionId":"__ID__","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Scheduled"}]},"toolUseResult":{"id":"1a2b3c4d","humanSchedule":"Every hour at :23","recurring":true,"durable":false}}
"@
[IO.File]::AppendAllText("$claude\projects\$name\__ID__.jsonl", ($job -replace "`r", "") + "`n")
'@.Replace('__ID__', $session)
            }
            [void](Invoke-GuestCode -Code ($script:madeUpSessions.Replace('__PROJECT__', $project) + "`n" + $lines) -InProcess)
            Start-T53App $project
            Show-SessionList
            Skip-ClaudeLines
            Select-Named "Fix the cart, *"
            [void](Wait-ClaudeLine "--resume $session" 30 "claude with --resume")
            [void](Wait-ClaudeLine ' hook SessionStart ' 30 "the SessionStart hook")
            Hold-For 8 -Reason "T53.${number}: Feather reads the file of the session"
            Add-Picture "resumed$number"
            $processes = @(Get-AppProcesses)
            Close-ByCross
            if (-not $withJob) {
                Hold-For 4 -Reason "T53.12: a question would be there by now"
                $asked = Test-Question
                Add-Picture "resumed-no-job-closed"
                $gone = Wait-ProcessesGone $processes 30
                Set-Checks @((New-Check "no question" (-not $asked) "a question"),
                    (New-Check "Feather and the agent end" ($gone.Left.Count -eq 0 -and @(Get-ClaudeProcesses).Count -eq 0) ($gone.Left -join ' ; ')))
            } else {
                Hold-For 45 -Reason "T53.13: past the time an idle agent keeps a window"
                $asked = Test-Question
                $running = (Test-GuestProcess "feathercode") -and @(Get-ClaudeProcesses).Count -ge 1
                $windows = @(Get-AppWindows)
                Open-TrayByIcon
                $listed = Invoke-NamedControl "*Check the build*" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 10
                $seen = $script:seenNames -join ', '
                Add-Picture "resumed-job-tray"
                Send-Keys "esc"
                Set-Checks @((New-Check "no window, no question" (-not $asked -and $windows.Count -eq 0) "question: $asked; windows: $($windows -join ' | ')"),
                    (New-Check "Feather and the agent go on" $running "ended"),
                    (New-Check "the tray lists the session with 'Check the build'" $listed $seen))
            }
            $script:openProject = ""
        }
    }

    $remoteHead = { (Get-GuestGit "$dialogs.git" "rev-parse main") -join " " }
    $branches = { (Get-GuestGit $dialogs "branch --list") -join " " }
    Invoke-TabStep -Step "T53.14" -DialogName "Push Commits" -DialogOrder "Cancel", "Push" -DialogOpen {
        $script:headBefore = & $remoteHead
        Send-Keys "ctrl+shift+k"
        Wait-Settled "Push Commits" 3
    } -DialogSame { $now = & $remoteHead; New-Check "nothing pushed" ($now -eq $script:headBefore) "remote $($script:headBefore), then $now" }

    Invoke-TabStep -Step "T53.15" -DialogName "Rename branch" -DialogOrder "Cancel", "Rename" -DialogOpen {
        Send-Keys "alt+backtick"
        Wait-Settled "the branches popup" 3
        Send-Text "side"
        Send-Keys "enter"
        Wait-Settled "the menu of the branch" 2
        Select-Named "Rename*"
        Wait-Settled "the name form" 2
        Send-Keys "ctrl+a"
        Send-Text "renamed"
    } -DialogSame { $now = & $branches; New-Check "the branch keeps its name" ($now -match '\bside\b' -and $now -notmatch 'renamed') $now }

    Invoke-TabStep -Step "T53.16" -DialogName "New Branch" -DialogOrder "Cancel", "Create", "Create and Check Out" -DialogOpen {
        Invoke-Palette "git: new branch"
        Wait-Settled "New Branch" 2
        Send-Text "t53branch"
    } -DialogSame { $now = & $branches; New-Check "no new branch" ($now -notmatch 't53branch') $now }

    Invoke-TabStep -Step "T53.17" -DialogName "Merge" -DialogOrder "Cancel", "Merge" -DialogOpen {
        $script:headBefore = (Get-GuestGit $dialogs "rev-parse HEAD") -join " "
        Invoke-Palette "git: merge branch"
        Wait-Settled "Merge" 2
        Send-Text "side"
    } -DialogSame { $now = (Get-GuestGit $dialogs "rev-parse HEAD") -join " "; New-Check "nothing merged" ($now -eq $script:headBefore) "$($script:headBefore), then $now" }

    Invoke-TabStep -Step "T53.18" -DialogName "Update Project" -DialogOrder "Cancel", "OK" -DialogOpen {
        Send-Keys "ctrl+t"
        Wait-Settled "Update Project" 3
    } -DialogSame { $now = (Get-GuestGit $dialogs "stash list") -join " "; New-Check "no stash" (-not $now) $now }

    Invoke-TabStep -Step "T53.19" -DialogName "Put Label" -DialogOrder "Cancel", "Put Label" -DialogOpen {
        Invoke-Palette "local history: put label"
        Wait-Settled "Put Label" 2
        Send-Text "t53label"
    } -DialogSame { New-Check "no field of the dialog left" (-not (Get-ControlPoint "Put Label" 1)) "still there" }

    Invoke-TabStep -Step "T53.20" -DialogName "New Changelist" -DialogOrder "Cancel", "Create" -DialogOpen {
        Send-Keys "alt+0"
        Wait-Settled "the Commit window" 3
        Send-Keys "alt+insert"
        Wait-Settled "New Changelist" 2
        Send-Text "t53list"
    } -DialogSame { New-Check "no changelist 't53list'" (-not (Get-ControlPoint "t53list*" 2)) "there" }

    Invoke-Step -Id "T53.21" -Title "The question whether a project is trusted: Tab and Enter" -Expect "Tab reaches 'Stay in Restricted Mode', Enter keeps the project restricted" -LimitSec 240 {
        Stop-T53Programs
        $project = New-T53Folder "untrusted$(Get-Random)"
        Set-GuestSettings @{ session = @{ trust_all_worktrees = $false } }
        Start-Feather $project
        $asked = Wait-Name "Stay in Restricted Mode*" 20
        Add-Picture "trust-question"
        $there = Set-FocusByTab "Stay in Restricted Mode*" 12
        Add-Picture "trust-focused"
        if ($there) { Send-Keys "enter" }
        Wait-Settled "the question closes" 3
        $open = [bool](Get-ControlPoint "Stay in Restricted Mode*" 2)
        $marked = [bool](Get-ControlPoint "Restricted Mode" 5)
        Add-Picture "trust-after"
        Stop-App
        $script:openProject = ""
        Start-Feather $project
        Wait-Settled "the project again" 3
        $still = [bool](Get-ControlPoint "Restricted Mode*" 10) -or [bool](Get-ControlPoint "Stay in Restricted Mode*" 2)
        Add-Picture "trust-next-start"
        Send-Keys "esc"
        Set-GuestSettings
        Set-Checks @((New-Check "the question is asked" $asked.Ok $asked.Names), (New-Check "Tab reaches 'Stay in Restricted Mode'" $there ($script:tabbed -join ', ')),
            (New-Check "Enter closes the question" ($there -and -not $open) "still open: $open"), (New-Check "the title bar says 'Restricted Mode'" $marked "no such button"),
            (New-Check "not trusted at the next start" $still "trusted")) -Look "the focus ring in 'trust-focused'"
    }

    Invoke-Step -Id "T53.22" -Title "The tray with a comma after the last entry of settings.json" -Expect "no 'failed to parse the settings' in the tray log, and 'Check for Updates' works" -LimitSec 240 {
        Stop-T53Programs
        $file = "$guestHome\AppData\Local\FeatherCode\tray_releases.json"
        $written = { (Invoke-GuestCode -Code "if (Test-Path '$file') { (Get-Item '$file').LastWriteTimeUtc.ToString('o') } else { 'absent' }" -InProcess).Trim() }
        Start-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit"
        [void](Wait-GuestProcessGone -Name "feathercode-tray" -TimeoutSec 20)
        [void](Invoke-GuestCode -Code "Remove-Item '$file', '$guestHome\AppData\Local\FeatherCode\logs\tray.log' -Force -ErrorAction SilentlyContinue" -InProcess)
        Set-GuestFile "$guestHome\AppData\Roaming\FeatherCode\settings.json" '{ "theme": {"mode": "dark", "light": "Material Oceanic", "dark": "Material Oceanic",}, }'
        Restart-GuestTray
        Open-TrayByIcon
        $known = Wait-Step "the first answer of GitHub" 30 { (& $written) -ne 'absent' }
        $before = & $written
        Start-Sleep -Seconds 3
        if (-not (Invoke-NamedControl "More actions for Feather" -ProcessName "feathercode-tray" -TimeoutSec 8)) { throw "Feather's row has no menu: $($script:seenNames -join ', ')" }
        Wait-Settled "the menu of Feather" 2
        Add-Picture "comma-menu"
        $clicked = Invoke-NamedControl "Check for Updates" -ProcessName "feathercode-tray" -TimeoutSec 8
        $asked = Wait-Step "GitHub is asked again" 30 { (& $written) -ne $before }
        Wait-Settled "the answer" 3
        $row = Invoke-NamedControl "Open Feather, *" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 8
        $said = "$($script:namedPoint.Name)"
        Add-Picture "comma-checked"
        Send-Keys "esc", "esc"
        $log = Get-TrayLog
        Set-GuestSettings
        Set-Checks @((New-Check "'Check for Updates' is there and asks GitHub" ($known -and $clicked -and $asked) "first answer: $known; clicked: $clicked; asked again: $asked"),
            (New-Check "the row tells the result" ($row -and $said -match 'Up to date|is available') $said),
            (New-Check "no 'failed to parse the settings' in the tray log" ($log -notmatch 'failed to parse') $log))
    }

    foreach ($percent in 150, 200) {
        Invoke-Step -Id "T53.$(if ($percent -eq 150) { 23 } else { 24 })" -Title "Zoom $percent percent: tool window headers, Settings and the main menu" -Expect "'...' and Hide in view, 'Edit in settings.json' inside Settings, the menu below the menu bar, F10 Left and Right show Help and File" -LimitSec 420 {
            Use-DialogProject
            $screen = Get-GuestScreenSize
            $inView = { param($element) $element -and $element.X -ge 0 -and $element.Y -ge 0 -and $element.X -lt $screen.Width -and $element.Y -lt $screen.Height }
            $exact = { param($elements, $name) $elements | Where-Object { $_.Name -ceq $name } | Select-Object -First 1 }
            $checks = @()
            Set-Zoom $percent
            foreach ($view in @(@{ Name = "database"; Command = "feather database: toggle focus" }, @{ Name = "sessions"; Command = "feather agent sessions: toggle focus" },
                    @{ Name = "project"; Command = "project panel: toggle focus" }, @{ Name = "bookmarks"; Command = "feather bookmarks: toggle focus" })) {
                Close-ZoomDocks
                Invoke-Palette $view.Command
                Wait-Settled "the $($view.Name) window" 2
                Add-Picture "zoom$percent-$($view.Name)"
                $elements = @(Get-AppElements -Until "Hide" -TimeoutSec 5)
                $options = & $exact $elements "Options"
                $hide = & $exact $elements "Hide"
                $checks += New-Check "$($view.Name): '...' and Hide in view" ((& $inView $options) -and (& $inView $hide)) "Options at $($options.X),$($options.Y); Hide at $($hide.X),$($hide.Y)"
            }
            Close-ZoomDocks
            Send-Keys "ctrl+alt+s"
            Wait-Settled "Settings" 3
            Add-Picture "zoom$percent-settings"
            $button = Get-ControlPoint "Edit in settings.json" 6
            $rects = @(Get-AppWindowRects)
            $settings = $rects | Where-Object { $_.Title -like "*Settings*" } | Select-Object -First 1
            if (-not $settings) { $settings = $rects | Select-Object -First 1 }
            $inside = $button -and $settings -and $button.X -gt $settings.Left -and $button.X -lt $settings.Right -and $button.Y -gt $settings.Top -and $button.Y -lt $settings.Bottom -and (& $inView $button)
            $checks += New-Check "'Edit in settings.json' inside the Settings window" ([bool]$inside) "button $($button.X),$($button.Y); window $($settings.Left),$($settings.Top),$($settings.Right),$($settings.Bottom) '$($settings.Title)'"
            Send-Keys "esc"
            Wait-Settled "Settings closes"
            Send-Keys "f10"
            Wait-Settled "the main menu" 2
            Add-Picture "zoom$percent-menu"
            $elements = @(Get-AppElements -Until "New Project*" -TimeoutSec 5)
            $title = & $exact $elements "File"
            $entry = $elements | Where-Object { $_.Name -like "New Project*" } | Select-Object -First 1
            $checks += New-Check "the menu lies below the menu bar" ($title -and $entry -and $entry.Y -gt $title.Y + 10) "File at y $($title.Y), 'New Project' at y $($entry.Y)"
            Send-Keys "up"
            Wait-Settled "the last entry" 2
            Add-Picture "zoom$percent-menu-end"
            Send-Keys "esc", "esc"
            Wait-Settled "the menu closes"
            Send-Keys "f10"
            Wait-Settled "the main menu" 2
            Send-Keys "left"
            Wait-Settled "Help" 2
            Add-Picture "zoom$percent-help"
            $elements = @(Get-AppElements -Until "Documentation*" -TimeoutSec 5)
            $title = & $exact $elements "Help"
            $entry = $elements | Where-Object { $_.Name -like "Documentation*" } | Select-Object -First 1
            $checks += New-Check "F10, Left: Help in view" ((& $inView $title) -and (& $inView $entry)) "Help at $($title.X),$($title.Y); Documentation at $($entry.X),$($entry.Y)"
            Send-Keys "right"
            Wait-Settled "File" 2
            Add-Picture "zoom$percent-file-again"
            $elements = @(Get-AppElements -Until "New Project*" -TimeoutSec 5)
            $title = & $exact $elements "File"
            $entry = $elements | Where-Object { $_.Name -like "New Project*" } | Select-Object -First 1
            $checks += New-Check "then Right: File in view" ((& $inView $title) -and (& $inView $entry)) "File at $($title.X),$($title.Y); New Project at $($entry.X),$($entry.Y)"
            Send-Keys "esc", "esc"
            Set-Zoom 100
            Set-Checks $checks -Look "nothing cut in the middle in the 'zoom$percent-' pictures (screen $($screen.Width)x$($screen.Height)); the menu does not cover the menu bar"
        }
    }

    # The control for the zoom steps: the same keys at 100 percent.
    Invoke-Step -Id "T53.25" -Title "The main menu by keyboard: F10, Left, Right" -Expect "Left opens Help, Right opens File again" -LimitSec 180 {
        Use-DialogProject
        Set-Zoom 100
        Send-Keys "f10"
        Wait-Settled "the main menu" 2
        Send-Keys "left"
        Wait-Settled "Help" 2
        Add-Picture "menu-left"
        $help = [bool](Get-ControlPoint "Documentation*" 5)
        Send-Keys "right"
        Wait-Settled "File" 2
        Add-Picture "menu-right"
        $file = [bool](Get-ControlPoint "New Project*" 5)
        Send-Keys "esc", "esc"
        Set-Checks @((New-Check "F10, Left: the Help menu" $help "no 'Documentation'"), (New-Check "then Right: the File menu" $file "no 'New Project'"))
    }

    Invoke-Step -Id "T53.26" -Title "Settings: a zoom by key stays at Escape, and Tab reaches the pages and the buttons" -Expect "125 percent after Escape; Tab reaches the list of pages, 'OK' and 'Cancel'" -LimitSec 300 {
        Use-DialogProject
        Set-Zoom 100
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        Send-Keys "alt+shift+equals", "alt+shift+equals"
        Wait-Settled "the zoom" 3
        Add-Picture "settings-zoomed"
        Send-Keys "esc", "esc"
        Wait-Settled "Settings closes" 3
        $zoom = Get-ZoomSetting
        Add-Picture "settings-closed"
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        # Tab in the list of pages goes from page to page and stops at the last one, so the buttons
        # are looked for backwards from the search field and then from the page.
        $pages = @()
        foreach ($i in 1..6) { Send-Keys "tab"; $pages += Get-FocusedName; if ($i -le 2) { Add-Picture "settings-tab$i" } }
        Send-Keys "esc", "esc"
        Wait-Settled "Settings closes" 3
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        $backward = @()
        foreach ($i in 1..5) { Send-Keys "shift+tab"; $backward += Get-FocusedName; Add-Picture "settings-back$i" }
        Send-Keys "esc", "esc"
        Wait-Settled "Settings closes" 3
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        # The last page of the list is short, so the buttons are a few Tabs away.
        Send-Keys "tab", "end"
        Wait-Settled "the last page" 1
        Send-Keys "ctrl+shift+e"
        Wait-Settled "the page has the keyboard" 1
        $page = @()
        foreach ($i in 1..30) {
            Send-Keys "tab"
            $page += Get-FocusedName
            if ($page -ccontains "OK" -and $page -ccontains "Cancel") { break }
        }
        Add-Picture "settings-page-last"
        Send-Keys "esc", "esc"
        Set-Zoom 100
        $both = @($backward) + @($page)
        Set-Checks @((New-Check "125 percent after Escape" ($zoom -eq 125) "$zoom percent"),
            (New-Check "Tab reaches the list of pages" (@($pages -like "*Appearance*").Count -gt 0) ($pages -join ', ')),
            (New-Check "Shift+Tab or Tab from the page reaches 'OK' and 'Cancel'" (($both -ccontains "OK") -and ($both -ccontains "Cancel")) "backwards: $($backward -join ', ') | from the page: $($page -join ', ')")) `
            -Look "pages: $($pages -join ', ') | backwards: $($backward -join ', ') | from the page: $($page -join ', ')"
    }

    Invoke-Step -Id "T53.27" -Title "Settings: Tab through number fields writes nothing" -Expect "settings.json as before while Settings is open and after Escape" -LimitSec 240 {
        Use-DialogProject
        $before = Get-SettingsText
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        Send-Keys "tab", "home"
        Wait-Settled "the first page" 1
        Send-Keys "ctrl+shift+e"
        Wait-Settled "the page has the keyboard" 1
        $passed = Set-FocusByTab "Font Weight" 30
        Send-Keys "tab", "tab"
        Wait-Settled "a field that was left has written by now" 3
        Add-Picture "number-fields"
        $during = Get-SettingsText
        Send-Keys "esc", "esc"
        Wait-Settled "Settings closes" 3
        $after = Get-SettingsText
        Set-Checks @((New-Check "Tab passes IDE Zoom, Font Size and Font Weight" $passed ($script:tabbed -join ', ')),
            (New-Check "settings.json unchanged while Settings is open" ($during -ceq $before) ($during -replace '\s+', ' ')),
            (New-Check "and after Escape" ($after -ceq $before) ($after -replace '\s+', ' ')))
    }

    Stop-T53Programs
    Start-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit"
    $script:stepProject = ""
    $script:guestExtraPath = $null
    Set-GuestSettings
}

# ---------------------------------------------------------------- T55, the toolbox and the zoom keys

# What the page Projects of the toolbox names.
function Get-ToolboxProjects {
    param([string]$Picture)
    # The first start is the icon, and only the next one opens the window.
    Restart-GuestTray
    $popup = Open-TrayPopup
    if (-not $popup.Alive) { throw "the toolbox did not open: $($popup.Crashes -join ' ')" }
    Show-TrayProjects $popup.Window
    Add-Picture $Picture
    $names = @(Get-AppElements -ProcessName "feathercode-tray" -Until "no such name" -TimeoutSec 4 | ForEach-Object { $_.Name } | Select-Object -Unique)
    Send-Keys "esc"
    [void](Wait-Step "the toolbox closes" 6 { -not @(Get-TrayProcesses | Where-Object { $_.Popup }).Count })
    $names
}

function Invoke-ToolboxGroup {
    $project = "$guestHome\Documents\Feather t55"
    $mine = "$project\.claude\worktrees\mine"
    $databaseFolder = "$guestHome\AppData\Local\FeatherCode\db\0-stable"
    $copy = Join-Path $logs "t55-database"
    $keys = '[{"context":"Workspace","bindings":{"ctrl-alt-shift-g":["agent::NewExternalAgentThread",{"agent":"made-up"}]}},{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
    $script:t55Session = ""
    $script:python = Find-Python
    Start-PackageGroup -Minutes 30

    Invoke-Step -Id "T55.0" -Title "A repository with a worktree that the user opened" -Expect "the app opened both" -LimitSec 200 -Setup {
        [void](Invoke-GuestCode -Code "Remove-Item '$($script:agentFolder)' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$($script:agentFolder)' | Out-Null" -InProcess)
        Copy-ToGuest -Path (Join-Path $PSScriptRoot "made-up-agent.ps1") -GuestDirectory $script:agentFolder
        $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Clear "$guestHome\Documents\worktrees" -Files @{ "notes.md" = "# Notes`n"; "README.md" = "# Read me`n" } -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm toolbox'
Invoke-Git worktree add -q -b mine .claude/worktrees/mine
'@
        Start-PackageProject $project $fixture -Keymap $keys
        Set-AgentSettings
        Stop-App
        $script:openProject = ""
        Start-Feather $mine
        Hold-For 3 -Reason "the worktree reaches the database"
        Stop-App
        $script:openProject = ""
        Start-Feather $project
        Open-InApp "$project\notes.md"
        Set-Check $true "both were opened"
    }

    Invoke-Step -Id "T55.1" -Title "The toolbox lists no worktree of a session" -Expect "the repository and the worktree 'mine', and not the worktree of the session" -LimitSec 240 {
        Invoke-Palette "feather sessions: new session in worktree"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -What "the New Session dialog"
        if (-not (Invoke-NamedControl "made-up" -NoClick -TimeoutSec 3)) {
            # The dialog starts with the agent used last: Claude Code after a group that started it.
            $selected = "Feather Agent", "Claude Code in Terminal" | Where-Object { Invoke-NamedControl $_ -NoClick -TimeoutSec 2 } | Select-Object -First 1
            Select-Named $selected
            Select-Named "made-up"
        }
        Send-Text "vm toolbox task"
        Select-Named "Start Session"
        $made = Wait-Value "a third worktree" { Get-GuestGit $project "worktree list" } { param($list) @($list -split "`r?`n").Count -eq 3 } 30
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the session's tab"
        Hold-For 3 -Reason "the worktree of the session reaches the database"
        Add-Picture "session-in-worktree"
        $script:t55Session = @($made.Value -split "`r?`n" | Where-Object { $_ -match 'Documents/worktrees/' } | ForEach-Object { ($_ -split '\s{2,}|\s+[0-9a-f]{7,}\s')[0].Replace('/', '\') })[0]
        Close-AllWindows
        Stop-App
        $script:openProject = ""
        $names = Get-ToolboxProjects "toolbox-projects"
        $all = $names -join " | "
        Set-Checks @((New-Check "a worktree of the session" ($made.Ok -and $script:t55Session) $made.Value),
            (New-Check "the repository" ($all -like "*Documents\Feather t55*") $all),
            (New-Check "the worktree that the user opened" ($all -like "*worktrees\mine*") $all),
            (New-Check "not the worktree of the session" ($all -notlike "*Documents\worktrees\*") $all)) -Look "the list of projects in 'toolbox-projects'"
    }

    # What 1.0.1 left behind is the same database without the table, so it is taken out.
    Invoke-Step -Id "T55.2" -Title "The same with the database of an older version" -Expect "the row of the session's worktree is there, without editors and history, and the list is the same" -LimitSec 200 {
        if (-not $script:python) { throw "the host has no Python with sqlite3 to look into the database" }
        New-Item -ItemType Directory -Force $copy | Out-Null
        Stop-App
        $script:openProject = ""
        [void](Invoke-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit" -TimeoutSec 20)
        [void](Wait-GuestProcessGone -Name "feathercode-tray" -TimeoutSec 20)
        Copy-FromGuest -GuestPath "$databaseFolder\db.sqlite*" -Destination $copy
        $file = Join-Path $copy "db.sqlite"
        # As the app left it, for a look at the other columns.
        Get-ChildItem $copy | Copy-Item -Destination (New-Item -ItemType Directory -Force (Join-Path $logs "t55-database-before")).FullName
        # Version 1.0.1 itself has no such table.
        $origin = if (Get-DatabaseRows $script:python $file "SELECT name FROM sqlite_master WHERE name = 'feather_project_origins'") { "(SELECT opened_by_user FROM feather_project_origins AS origins WHERE origins.workspace_id = workspaces.workspace_id)" } else { "'none'" }
        $rows = Get-DatabaseRows $script:python $file "SELECT paths, (SELECT count(*) FROM items WHERE items.workspace_id = workspaces.workspace_id), (SELECT count(*) FROM recent_navigation_history AS history WHERE history.workspace_id = workspaces.workspace_id), $origin FROM workspaces WHERE paths LIKE '%t55%' OR paths LIKE '%Documents\worktrees\%'"
        $code = "import sqlite3, sys; db = sqlite3.connect(sys.argv[1], isolation_level=None); db.execute('DROP TABLE IF EXISTS feather_project_origins'); db.execute('DELETE FROM migrations WHERE domain = ?', ('ProjectOriginsDb',)); db.execute('PRAGMA wal_checkpoint(TRUNCATE)'); db.close()"
        $said = & $script:python -I -c $code $file 2>&1
        if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; throw "the table was not taken out: $said" }
        [void](Invoke-GuestCode -Code "Remove-Item '$databaseFolder\db.sqlite*' -Force" -InProcess)
        Copy-ToGuest -Path $file -GuestDirectory $databaseFolder
        $names = Get-ToolboxProjects "toolbox-projects-old-database"
        $all = $names -join " | "
        Set-Checks @((New-Check "a row of the session's worktree without editors and history, opened by no user" ($rows -match '(?m)Documents\\worktrees\\.*\|0\|0\|(0|none)\r?$') $rows),
            (New-Check "the worktree that the user opened" ($all -like "*worktrees\mine*") $all),
            (New-Check "not the worktree of the session" ($all -notlike "*Documents\worktrees\*") $all)) -Output $rows
        Remove-Item $copy -Recurse -Force
    }

    Invoke-Step -Id "T55.3" -Title "The toolbox at 75, 100 and 200 percent" -Expect "the same window each time, and a larger one with a larger font" -LimitSec 200 {
        $sizes = [ordered]@{}
        foreach ($case in @(@{ Name = "75"; Zoom = 75; Font = 16 }, @{ Name = "100"; Zoom = 100; Font = 16 }, @{ Name = "200"; Zoom = 200; Font = 16 }, @{ Name = "200 with font 20"; Zoom = 200; Font = 20 })) {
            Set-GuestSettings @{ ide_zoom = $case.Zoom; ui_font_size = $case.Font }
            $popup = Open-TrayPopup
            Add-Picture "toolbox-zoom-$($case.Zoom)-font-$($case.Font)"
            $sizes[$case.Name] = "$($popup.Window.Right - $popup.Window.Left)x$($popup.Window.Bottom - $popup.Window.Top)"
            Send-Keys "esc"
            [void](Wait-Step "the toolbox closes" 6 { -not @(Get-TrayProcesses | Where-Object { $_.Popup }).Count })
        }
        $all = @($sizes.Keys | ForEach-Object { "$($_): $($sizes[$_])" }) -join "; "
        Set-Checks @((New-Check "one size at every zoom" ($sizes["75"] -eq $sizes["100"] -and $sizes["100"] -eq $sizes["200"]) $all),
            (New-Check "another size with a larger font" ($sizes["200 with font 20"] -ne $sizes["200"]) $all)) -Look "text and icons as large in every 'toolbox-zoom-*-font-16'"
    }

    Invoke-Step -Id "T55.4" -Title "Ctrl with =, - and 0, and + and - of the number pad, zoom the window from everywhere" -Expect "110 and 100 by the number pad, then 110, 100, 125 and 100 percent in each place" -LimitSec 420 {
        Set-AgentSettings
        Start-Feather $project
        $wrong = @()
        $try = {
            param([string]$Place)
            $seen = @()
            foreach ($press in @("ctrl+add"), @("ctrl+subtract"), @("ctrl+equals"), @("ctrl+minus"), @("ctrl+equals", "ctrl+equals"), @("ctrl+0")) {
                foreach ($key in $press) { Send-Keys $key; Wait-Settled "one zoom step" 1 }
                $seen += Get-ZoomSetting
                if ($seen.Count -eq 5) { Add-Picture "zoom-125-$Place" }
            }
            if (($seen -join " ") -ne "110 100 110 100 125 100") { "$($Place): $($seen -join ' ')" }
        }
        Open-InApp "$project\notes.md"
        $wrong += & $try "editor"
        Send-Keys "alt+f12"
        Wait-Settled "the terminal" 3
        $wrong += & $try "terminal"
        Send-Keys "alt+f12"
        Send-Keys "alt+1"
        Wait-Settled "the Project window" 2
        $wrong += & $try "project-window"
        Send-Keys "alt+0"
        Wait-Settled "the Commit window" 2
        $wrong += & $try "commit-window"
        Open-InApp "$project\notes.md"
        Send-Keys "ctrl+alt+shift+g"
        Wait-Settled "the agent session" 4
        $wrong += & $try "agent-session"
        Send-Keys "ctrl+alt+s"
        Wait-Settled "Settings" 3
        $wrong += & $try "settings"
        Send-Keys "esc", "esc"
        Set-Checks @(New-Check "110 100 110 100 125 100 in every place" (-not $wrong) ($wrong -join " | ")) -Look "the place has the keyboard and the whole window is larger in each 'zoom-125-*'"
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    [void](Invoke-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit" -TimeoutSec 20)
    [void](Invoke-GuestCode -Code "Remove-Item '$guestHome\AppData\Roaming\FeatherCode\keymap.json' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- the list

# ---------------------------------------------------------------- T54, a session from a script

# A made-up claude.exe, which Feather gives a prompt on its command line. It hands its arguments to
# made-up-claude.ps1 in a file, because Windows PowerShell would change them.
function New-MadeUpClaudeProgram {
    $code = @'
$source = @"
using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Text;
public static class Claude {
    public static int Main(string[] arguments) {
        var folder = AppDomain.CurrentDomain.BaseDirectory;
        var file = Path.Combine(folder, "arguments-" + Process.GetCurrentProcess().Id + ".txt");
        File.WriteAllLines(file, arguments.Select(one => Convert.ToBase64String(Encoding.UTF8.GetBytes(one))).ToArray());
        Environment.SetEnvironmentVariable("MADE_UP_ARGUMENTS", file);
        var shell = Environment.ExpandEnvironmentVariables("%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
        var start = new ProcessStartInfo(shell, "-NoLogo -NoProfile -ExecutionPolicy Bypass -File \"" + Path.Combine(folder, "made-up-claude.ps1") + "\"");
        start.UseShellExecute = false;
        using (var process = Process.Start(start)) {
            process.WaitForExit();
            return process.ExitCode;
        }
    }
}
"@
Add-Type -TypeDefinition $source -OutputType ConsoleApplication -OutputAssembly '__FOLDER__\claude.exe'
"built=$(Test-Path '__FOLDER__\claude.exe')"
'@.Replace('__FOLDER__', $script:claudeFolder)
    $said = Invoke-GuestCode -Code $code -TimeoutSec 120
    if ($said -notmatch 'built=True') { throw "the made-up claude.exe was not built: $said" }
}

# Runs Feather's command line program in the desktop session of the guest, as a script of the user
# does. The prompt goes to its input.
function Invoke-SessionCommand {
    param([string]$Arguments, [string]$Prompt = "", [int]$TimeoutSec = 100)
    $code = @'
$start = New-Object System.Diagnostics.ProcessStartInfo
$start.FileName = '__EXE__'
$start.Arguments = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__ARGUMENTS__'))
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardInput = $true
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$process = [System.Diagnostics.Process]::Start($start)
$output = $process.StandardOutput.ReadToEndAsync()
$problem = $process.StandardError.ReadToEndAsync()
$bytes = [Convert]::FromBase64String('__PROMPT__')
# A program that refuses its options does not read the input.
try { $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length); $process.StandardInput.Close() } catch { }
if ($process.WaitForExit(__TIMEOUT__)) { "exit=$($process.ExitCode)" } else { $process.Kill(); 'exit=-1' }
'out=' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($output.Result))
'err=' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($problem.Result))
'@
    $encode = { param($text) [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($text)) }
    $code = $code.Replace('__EXE__', "$($app.Target)\bin\feathercode.exe").Replace('__ARGUMENTS__', (& $encode $Arguments)).
        Replace('__PROMPT__', (& $encode $Prompt)).Replace('__TIMEOUT__', "$($TimeoutSec * 1000)")
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    # In short lines: the guest's answer breaks a long one.
    $said = (Invoke-GuestCode -Code $code -TimeoutSec ($TimeoutSec + 40)) -replace '\r?\n(?!(exit|out|err)=)', ''
    if ($said -notmatch '(?m)^exit=(-?\d+)') { throw "the guest did not run the command: $said" }
    $exit = [int]$Matches[1]
    $decode = { param($name) if ($said -match "(?m)^$name=(\S*)") { [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Matches[1])).Trim() } }
    $output = & $decode 'out'
    $session = if ($output) { try { $output | ConvertFrom-Json } catch { $null } }
    [pscustomobject]@{ Exit = $exit; Output = $output; Problem = (& $decode 'err'); Session = $session; Seconds = [int]$clock.Elapsed.TotalSeconds }
}

function Invoke-ScriptSessionGroup {
    $project = "$guestHome\Documents\Feather director"
    $other = "$guestHome\Documents\Feather target"
    $plain = "$guestHome\Documents\Feather plain"
    $unknown = "$guestHome\Documents\Feather unknown"
    $tasks = "C:\vmtest\more tasks"
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $script:director = $null
    Start-PackageGroup -Minutes 26

    # The director types in its session while the script starts another one.
    $typeDraft = { Show-GuestWindow -ProcessName $app.Process | Out-Null; Send-Text "draft" }
    $finishDraft = {
        Send-Text " kept"
        Send-Keys "enter"
        Wait-ClaudeLine " pid=$($script:director) read " 15 "the line that the director typed"
    }
    # The program that began last, by the log of the made-up claude.
    $newProgram = { [regex]::Match((Wait-ClaudeLine ' start arguments=' 5 "the start of the new session"), ' pid=(\d+) ').Groups[1].Value }

    Invoke-Step -Id "T54.0" -Title "A session of the director, in a project of its own" -Expect "the made-up claude runs in a tab" -LimitSec 240 -Setup {
        Stop-App
        $script:openProject = ""
        Install-MadeUpClaude
        $code = @'
$ErrorActionPreference = 'Stop'
Remove-Item -LiteralPath '__PROJECT__', '__OTHER__', '__PLAIN__', '__UNKNOWN__', '__TASKS__', '__ROOT__\worktrees' -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force '__PROJECT__', '__OTHER__', '__PLAIN__', '__UNKNOWN__', '__TASKS__' | Out-Null
foreach ($folder in '__PROJECT__', '__OTHER__', '__PLAIN__', '__UNKNOWN__') { [IO.File]::WriteAllText("$folder\notes.md", "# Notes`n") }
$ErrorActionPreference = 'Continue'
foreach ($folder in '__PROJECT__', '__OTHER__') {
    Set-Location -LiteralPath $folder
    & '__GIT__\git.exe' init -q -b main
    & '__GIT__\git.exe' config user.name 'Vm Tester'
    & '__GIT__\git.exe' config user.email 'vm@example.invalid'
    & '__GIT__\git.exe' config core.autocrlf false
    & '__GIT__\git.exe' config commit.gpgsign false
    & '__GIT__\git.exe' add -A
    & '__GIT__\git.exe' commit -q -m 'Initial commit'
}
$global:LASTEXITCODE = 0
'@.Replace('__PROJECT__', $project).Replace('__OTHER__', $other).Replace('__PLAIN__', $plain).Replace('__UNKNOWN__', $unknown).
            Replace('__TASKS__', $tasks).Replace('__ROOT__', "$guestHome\Documents").Replace('__GIT__', $script:guestGit)
        [void](Invoke-GuestCode -Code $code)
        Set-GuestFile $keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        Set-GuestSettings
        Start-Feather $project
        $script:stepProject = $project
        Start-MadeUpSession
        $script:director = & $newProgram
        Set-Check ([bool]$script:director) "the director runs as process $($script:director)"
    }

    Invoke-Step -Id "T54.1" -Title "A script starts a session in a project that is not in the list" -Expect "a tab behind the current one, the prompt sent, every option at the program, and the focus where it was" -LimitSec 200 {
        Skip-ClaudeLines
        & $typeDraft
        $run = Invoke-SessionCommand "--new-session `"$other`" --name `"Vm task`" --model opus --permission-mode plan --add-dir `"$tasks`" --prompt -" "work 3"
        Add-Picture "script-session-behind"
        $start = Wait-ClaudeLine ' start arguments=' 5 "the start of the new session"
        $program = & $newProgram
        $prompt = Wait-ClaudeLine " pid=$program read " 5 "the prompt at the new session"
        $folder = Wait-ClaudeLine " pid=$program folder=" 5 "its folder"
        $draft = & $finishDraft
        Switch-SessionList
        Wait-Settled "the list of sessions" 2
        Add-Picture "script-session-list"
        $rows = @(Get-AppElements -Until "Vm task*" | ForEach-Object { $_.Name })
        Switch-SessionList
        $session = $run.Session
        Set-Checks @(
            (New-Check "exit code 0" ($run.Exit -eq 0) "$($run.Exit) after $($run.Seconds) s: $($run.Output) $($run.Problem)"),
            (New-Check "the JSON names the session" ($session.name -eq 'Vm task' -and $session.agent -eq 'claude' -and $session.prompt -eq 'sent' -and $session.folder -eq $other -and $null -eq $session.branch -and $session.session_id) $run.Output),
            (New-Check "the options at the program" ($start -like "*--model opus --permission-mode plan --name Vm task --add-dir $tasks --mcp-config *.json --settings *") $start),
            (New-Check "the prompt was sent" ($prompt -match ' read work 3\s*$') $prompt),
            (New-Check "it works in its project" ($folder -like "*folder=$other") $folder),
            (New-Check "the director kept the focus" ($draft -match ' read draft kept\s*$') $draft),
            (New-Check "one window" (@(Get-AppWindows).Count -eq 1) "$(@(Get-AppWindows) -join ', ')"),
            (New-Check "a row 'Vm task'" (@($rows | Where-Object { $_ -like 'Vm task*' }).Count -ge 1) ($rows -join ', '))) `
            -Look "a new tab 'Vm task' behind the director's, whose input shows 'draft'; then the list with 'Vm task' under 'Feather target'"
    }

    Invoke-Step -Id "T54.2" -Title "The same in new worktrees" -Expect "one on the branch that is named and one on a branch after the name of the session; the checkout stays" -LimitSec 240 {
        $checks = @()
        foreach ($case in @(
                @{ Option = "--worktree=task/vm"; Name = "Vm tree"; Branch = "task/vm" },
                @{ Option = "--worktree"; Name = "Vm second tree"; Branch = "feather/vm-second-tree" })) {
            Skip-ClaudeLines
            & $typeDraft
            $run = Invoke-SessionCommand "--new-session `"$other`" $($case.Option) --name `"$($case.Name)`" --prompt -" "work 2"
            $program = & $newProgram
            $folder = Wait-ClaudeLine " pid=$program folder=" 5 "its folder"
            $prompt = Wait-ClaudeLine " pid=$program read " 5 "the prompt at the new session"
            $draft = & $finishDraft
            $branch = if ($run.Session) { Get-GuestGit $run.Session.folder "branch --show-current" }
            $checks += New-Check "$($case.Name): exit 0 and the prompt sent" ($run.Exit -eq 0 -and $run.Session.prompt -eq 'sent' -and $prompt -match ' read work 2\s*$') "$($run.Exit): $($run.Output) $($run.Problem)"
            $checks += New-Check "$($case.Name): on $($case.Branch)" ($run.Session.branch -eq $case.Branch -and $branch -eq $case.Branch) "$($run.Session.branch), Git says $branch"
            $checks += New-Check "$($case.Name): the agent works in the worktree" ($run.Session.folder -like '*\worktrees\*' -and $folder -like "*folder=$($run.Session.folder)") $folder
            $checks += New-Check "$($case.Name): the director kept the focus" ($draft -match ' read draft kept\s*$') $draft
        }
        $main = Get-GuestGit $other "status --short --branch"
        $checks += New-Check "the checkout is still on main and clean" ($main -eq '## main') $main
        Switch-SessionList
        Wait-Settled "the list of sessions" 2
        Add-Picture "script-session-worktrees"
        Switch-SessionList
        Set-Checks $checks -Look "'Vm tree' and 'Vm second tree' in the list, under 'Feather target' and not under a project of their own"
    }

    Invoke-Step -Id "T54.3" -Title "What cannot start says why" -Expect "a plain message, the exit code, and no new session" -LimitSec 200 {
        Skip-ClaudeLines
        $worktrees = Get-GuestGit $other "worktree list"
        $checks = foreach ($case in @(
                @{ Arguments = "--new-session `"$guestHome\Documents\nope`""; Exit = 1; Says = 'is not a folder\.' },
                @{ Arguments = "--new-session `"$other`" --add-dir C:\nope"; Exit = 1; Says = 'C:\\nope is not a folder\.' },
                @{ Arguments = "--new-session `"$other`" --agent codex"; Exit = 1; Says = 'Codex is not installed on this computer\.' },
                @{ Arguments = "--new-session `"$other`" --agent nobody"; Exit = 1; Says = 'There is no agent' },
                @{ Arguments = "--new-session `"$other`" --agent gemini --prompt Go"; Exit = 1; Says = 'cannot take a prompt' },
                @{ Arguments = "--new-session `"$plain`" --worktree"; Exit = 1; Says = 'needs a Git repository with a commit' },
                # The made-up claude is a batch file here, and cmd would run what follows the "&".
                @{ Arguments = "--new-session `"$other`" --worktree --name `"x&calc`""; Exit = 1; Says = 'is a batch file' },
                @{ Arguments = "--new-session `"$other`" --worktree=task/vm"; Exit = 1; Says = 'exists already\.' },
                @{ Arguments = "--new-session `"$other`" --nothing"; Exit = 2; Says = '--nothing' },
                @{ Arguments = "--prompt Go"; Exit = 2; Says = '--new-session' })) {
            $run = Invoke-SessionCommand $case.Arguments
            New-Check "$($case.Arguments): $($case.Exit)" ($run.Exit -eq $case.Exit -and $run.Problem -match $case.Says -and -not $run.Output) "$($run.Exit): $($run.Problem) $($run.Output)"
        }
        $started = @(Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' })
        $after = Get-GuestGit $other "worktree list"
        $checks += New-Check "no agent started" ($started.Count -eq 0) ($started -join "`n")
        $checks += New-Check "no worktree left" ($after -eq $worktrees) $after
        Add-Picture "script-session-refused"
        Set-Checks $checks -Look "the director's tab, and no message of Feather over it"
    }

    Invoke-Step -Id "T54.4" -Title "A prompt on the command line of claude.exe arrives as it is" -Expect "quotes, a second line, a percent sign, a variable and an umlaut" -LimitSec 120 {
        New-MadeUpClaudeProgram
        Skip-ClaudeLines
        $prompt = "work 2`nSay `"it's done`" & 100% of `$env:PATH in C:\my dir\, " + [char]0xFC + " `"C:\end\\`""
        $run = Invoke-SessionCommand "--new-session `"$other`" --name Exact --prompt -" $prompt
        $line = Wait-ClaudeLine ' prompt=' 5 "the prompt of claude.exe"
        $got = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([regex]::Match($line, ' prompt=(\S+)').Groups[1].Value))
        Set-Checks @(
            (New-Check "exit code 0 and the prompt sent" ($run.Exit -eq 0 -and $run.Session.prompt -eq 'sent') "$($run.Exit): $($run.Output) $($run.Problem)"),
            (New-Check "the same text" ($got -ceq $prompt) $got))
    }

    Invoke-Step -Id "T54.8" -Title "A name with the marks that end a text in PowerShell" -Expect "claude.exe gets it as it is, and nothing in it runs" -LimitSec 90 {
        Skip-ClaudeLines
        $quote = [string][char]0x2019
        $name = "#1 x$quote; notepad; ${quote}y"
        $run = Invoke-SessionCommand "--new-session `"$other`" --name `"$name`" --prompt -" "work 2"
        $start = Wait-ClaudeLine ' start arguments=' 5 "the start of the new session"
        $ran = Test-GuestProcess "notepad"
        Set-Checks @(
            (New-Check "exit code 0 and the prompt sent" ($run.Exit -eq 0 -and $run.Session.prompt -eq 'sent') "$($run.Exit): $($run.Output) $($run.Problem)"),
            (New-Check "the name in the JSON" ($run.Session.name -ceq $name) "$($run.Session.name)"),
            (New-Check "the name at the program, with the tools and settings after it" ($start -clike "*--name $name --mcp-config *.json --settings *") $start),
            (New-Check "nothing of it runs" (-not $ran) "notepad runs: $ran"))
    }

    Invoke-Step -Id "T54.9" -Title "The project is in a window that was closed while its agent works" -Expect "nothing starts, the reason is said, and no window appears" -LimitSec 120 {
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Text "work 60"
        Send-Keys "enter"
        [void](Wait-ClaudeLine " pid=$($script:director) read work 60" 15 "the director at work")
        Skip-ClaudeLines
        Send-Keys "alt+f4"
        $hidden = Wait-Step "the window is closed" 15 { @(Get-AppWindows).Count -eq 0 }
        $there = Invoke-SessionCommand "--new-session `"$project`" --prompt `"Go on`""
        # A folder that no step before has loaded into this window.
        $elsewhere = Invoke-SessionCommand "--new-session `"$unknown`" --prompt `"Go on`""
        Add-Picture "script-session-no-window"
        $started = @(Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' })
        Set-Checks @(
            (New-Check "the window is gone and Feather runs" ($hidden -and (Test-GuestProcess $app.Process)) "$hidden"),
            (New-Check "exit code 1 for its project" ($there.Exit -eq 1 -and $there.Problem -match 'closed while its agents work') "$($there.Exit): $($there.Problem)"),
            (New-Check "exit code 1 for another one" ($elsewhere.Exit -eq 1 -and $elsewhere.Problem -match 'Feather has no window open') "$($elsewhere.Exit): $($elsewhere.Problem)"),
            (New-Check "no agent started" ($started.Count -eq 0) ($started -join "`n")),
            (New-Check "still no window" (@(Get-AppWindows).Count -eq 0) "$(@(Get-AppWindows) -join ', ')")) `
            -Look "the desktop without a window of Feather"
    }

    Invoke-Step -Id "T54.5" -Title "A folder that nobody has trusted" -Expect "the script learns that the prompt waits; no question over the director's tab; Feather asks in the tab, and the prompt is sent after the answer to claude" -LimitSec 330 {
        $script:stepProject = ""
        Stop-App
        $script:openProject = ""
        Remove-GuestFile "$($script:claudeFolder)\claude.exe"
        Set-GuestSettings @{ session = @{ trust_all_worktrees = $false } }
        Start-Feather $project
        Select-Named "Trust and Continue"
        $script:stepProject = $project
        Start-MadeUpSession
        $script:director = & $newProgram
        Set-GuestFile "$($script:claudeFolder)\trust.txt" "ask`n"
        Skip-ClaudeLines
        & $typeDraft
        $run = Invoke-SessionCommand "--new-session `"$unknown`" --name `"Vm trust`" --prompt -" "work 2"
        Add-Picture "script-session-untrusted-behind"
        $asked = Invoke-NamedControl "Trust and Continue" -NoClick -TimeoutSec 3
        $draft = & $finishDraft
        $early = @(Get-ClaudeLines | Where-Object { $_ -match ' read work 2' })
        # The tabs have no names for UI Automation, and the rows of the list have.
        Switch-SessionList
        Select-Named "Vm trust*"
        Wait-Settled "the tab of the new session" 2
        Add-Picture "script-session-trust-question"
        $question = Invoke-NamedControl "Trust and Continue" -TimeoutSec 8
        Wait-Settled "the question is gone" 2
        Send-Text "yes"
        Send-Keys "enter"
        # The name of the session has the word as well.
        $answer = Wait-ClaudeLine ' pid=\d+ trust ' 15 "the answer about the folder"
        $sent = Wait-ClaudeLine ' read work 2' 30 "the prompt after the answer"
        Add-Picture "script-session-trusted"
        Remove-GuestFile "$($script:claudeFolder)\trust.txt"
        Set-Checks @(
            (New-Check "exit code 3 after a minute" ($run.Exit -eq 3 -and $run.Session.prompt -eq 'waiting') "$($run.Exit) after $($run.Seconds) s: $($run.Output)"),
            (New-Check "a message" ($run.Problem -match 'has not taken the prompt yet\. Look at its tab\.') $run.Problem),
            (New-Check "no question while the director types" (-not $asked) "$asked"),
            (New-Check "the director kept the focus" ($draft -match ' read draft kept\s*$') $draft),
            (New-Check "no prompt before the answer" ($early.Count -eq 0) ($early -join "`n")),
            (New-Check "Feather asks in the tab" $question "$question"),
            (New-Check "the prompt is sent after the answer" ($answer -match ' trust yes' -and [bool]$sent) "$answer / $sent")) `
            -Look "the director's tab without a question; then the question of Feather over the tab 'Vm trust'; then the session at work"
    }

    Invoke-Step -Id "T54.6" -Title "Only the welcome screen is open" -Expect "the session opens in that window" -LimitSec 150 {
        $script:stepProject = ""
        Stop-App
        $script:openProject = ""
        # Still there when the step before stopped half way.
        Remove-GuestFile "$($script:claudeFolder)\trust.txt"
        Set-GuestSettings
        [void](Invoke-GuestCode -Code "`$env:Path = '$($script:claudeFolder);$($script:guestGit);' + `$env:Path; `$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process '$($app.Target)\feathercode.exe'")
        [void](Wait-Step "the window of Feather" 40 { @(Get-AppWindows).Count })
        Wait-Settled "the welcome screen" 3
        Add-Picture "script-session-welcome"
        Skip-ClaudeLines
        $run = Invoke-SessionCommand "--new-session `"$other`" --name `"Vm welcome`" --prompt -" "work 2"
        Wait-Settled "the tab of the session" 2
        Add-Picture "script-session-from-welcome"
        Set-Checks @(
            (New-Check "exit code 0 and the prompt sent" ($run.Exit -eq 0 -and $run.Session.prompt -eq 'sent') "$($run.Exit): $($run.Output) $($run.Problem)"),
            (New-Check "one window" (@(Get-AppWindows).Count -eq 1) "$(@(Get-AppWindows) -join ', ')")) `
            -Look "the welcome screen; then the session 'Vm welcome' in the same window"
    }

    Invoke-Step -Id "T54.7" -Title "Feather does not run" -Expect "a message, exit code 1, and Feather is not started" -LimitSec 90 {
        $script:stepProject = ""
        Stop-App
        $script:openProject = ""
        $run = Invoke-SessionCommand "--new-session `"$other`" --prompt Go"
        Hold-For 4 -Reason "T54.7: a Feather that was started would have a process by now"
        $runs = Test-GuestProcess $app.Process
        Set-Checks @(
            (New-Check "exit code 1 and the reason" ($run.Exit -eq 1 -and $run.Problem -match 'Feather is not running\.') "$($run.Exit): $($run.Problem)"),
            (New-Check "no process of Feather" (-not $runs) "$runs"))
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    $script:guestExtraPath = ""
    $log = Get-GuestText $script:claudeLog
    if ($log) { Set-Content (Join-Path $logs "claude-script-sessions.log") $log -NoNewline }
    Remove-GuestFile $keymap
    Set-GuestSettings
}

# ---------------------------------------------------------------- T56, the code tools of agents and kept sessions

# Every call of a step with its answer, for the step's result.
function Add-CodeToolEvidence {
    param([string]$Text)
    $script:toolEvidence.Add($Text)
    Add-Content (Join-Path $logs $script:toolCalls) $Text
}

# A line for the made-up claude from outside, as a message of another session: it needs no focus.
function Send-ClaudeMessage {
    param([int]$Agent, [string]$Line)
    $file = "$($script:claudeFolder)\message-$Agent.txt"
    Set-GuestFile "$file.new" $Line
    [void](Invoke-GuestCode -Code "Move-Item -LiteralPath '$file.new' -Destination '$file' -Force" -InProcess)
}

# One turn of the made-up claude with a call of a code tool, or with the list of the tools. -Text is
# all that the answer says, and -Refused whether it is an error.
function Invoke-CodeTool {
    param([int]$Agent, [string]$Tool, [System.Collections.IDictionary]$Arguments = @{}, [int]$Within = 60)
    Skip-ClaudeLines
    $label = if ($Tool -eq "tools") { "tools" } else { "call $Tool" }
    $line = if ($Tool -eq "tools") { "tools" } else { "call $Tool $(ConvertTo-Json -InputObject $Arguments -Depth 5 -Compress)" }
    Send-ClaudeMessage $Agent $line
    $mark = " pid=$Agent mcp $([regex]::Escape($label)) "
    $said = Wait-ClaudeLine $mark $Within "the answer of $Tool"
    [void](Wait-ClaudeLine " pid=$Agent hook Stop " 20 "the end of the turn")
    $raw = ($said -split $mark, 2)[1]
    # From the moment the made-up claude read the line to its answer.
    $read = Get-ClaudeLines | Where-Object { $_ -match " pid=$Agent read " } | Select-Object -Last 1
    $seconds = if ($read) { [math]::Round(((Get-LineTime $said) - (Get-LineTime $read)).TotalSeconds, 1) }
    Add-CodeToolEvidence "> $line`n< ($seconds s) $raw"
    Add-Content (Join-Path $logs "code-tool-seconds.txt") "$($script:Timing.Case) $seconds s $line"
    $answer = if ($raw -and $raw -ne "no answer") { $raw | ConvertFrom-Json }
    $parts = @($answer.result.content | ForEach-Object { $_.text })
    if ($answer.result.structuredContent) { $parts += ConvertTo-Json -InputObject $answer.result.structuredContent -Depth 10 -Compress }
    if ($answer.error) { $parts += $answer.error.message }
    [pscustomobject]@{
        Seconds  = $seconds
        Answered = [bool]$answer
        Refused  = [bool]($answer.error -or $answer.result.isError)
        Text     = ($parts -join "`n")
        Answer   = $answer
    }
}

# A named session of the made-up claude in a tab behind the current one, once its server has
# answered and its first turn is over.
function Start-ToolSession {
    param([Parameter(Mandatory)][string]$Folder, [Parameter(Mandatory)][string]$Name, [string]$Options = "")
    Skip-ClaudeLines
    $run = Invoke-SessionCommand "--new-session `"$Folder`" $Options --name `"$Name`" --prompt -" "work 1"
    if ($run.Exit -ne 0) { throw "the session '$Name' did not start: exit $($run.Exit): $($run.Problem) $($run.Output)" }
    $start = Wait-ClaudeLine ' start arguments=' 10 "the start of '$Name'"
    $agent = [int][regex]::Match($start, ' pid=(\d+) ').Groups[1].Value
    $initialize = Wait-ClaudeLine " pid=$agent mcp initialize " 40 "the server's answer to '$Name'"
    [void](Wait-ClaudeLine " pid=$agent hook Stop " 30 "the end of its first turn")
    $server = Wait-ClaudeLine " pid=$agent mcp server command=" 5 "the server of '$Name'"
    Add-CodeToolEvidence "session '$Name' (process $agent):`n$server`n$initialize"
    [pscustomobject]@{
        Agent = $agent; Name = $Name; Folder = $run.Session.folder; Server = $server; Initialize = $initialize
        Config = (Wait-ClaudeLine " pid=$agent mcp config=" 5 "its MCP file") -replace '^.*? mcp config=', ''
    }
}

# A row of the list of sessions, which stands at the left of a header with the same name.
function Select-SessionRow {
    param([Parameter(Mandatory)][string]$Name, [ValidateSet("left", "right")][string]$Button = "left")
    $elements = @(Get-AppElements -Until $Name -TimeoutSec 8)
    $row = $elements | Where-Object { $_.Name -like $Name } | Sort-Object X | Select-Object -First 1
    if (-not $row) { throw "expected a row '$Name'; saw: $(@($elements | ForEach-Object { $_.Name } | Select-Object -Unique) -join ', ')" }
    Send-Click -X $row.X -Y $row.Y -Button $Button
    Wait-ScreenSettled -TimeoutSec 3 -What "'$Name' was clicked"
}

# A git project with a run configuration that has a secret in a variable.
function New-ToolProject {
    param([string]$Project, [string]$Configuration = "vm tools run", [string[]]$Clear = @())
    $run = @"
<component name="ProjectRunConfigurationManager">
  <configuration default="false" name="$Configuration" type="ShConfigurationType">
    <option name="SCRIPT_TEXT" value="cmd /c ver" />
    <option name="SCRIPT_WORKING_DIRECTORY" value="`$PROJECT_DIR`$" />
    <option name="EXECUTE_SCRIPT_FILE" value="false" />
    <envs>
      <env name="VM_TOOLS_VARIABLE" value="s3cret-not-for-agents" />
    </envs>
    <method v="2" />
  </configuration>
</component>
"@
    $fixture = Get-Fixture -Project $Project -GitFolder $script:guestGit -Clear $Clear `
        -Files @{ "notes.txt" = "a note`n"; ".idea/runConfigurations/vm.xml" = $run } `
        -Script "Invoke-Git init -q -b main; Set-Identity; Invoke-Git add -A; Invoke-Git commit -q -m 'vm tools'"
    $made = Invoke-GuestCode -Code $fixture -TimeoutSec 120
    if ($made -notmatch 'fixture=ready') { throw "the project was not made: $made" }
}

# Feather on a project of its own, so that no session of an earlier step is restored into it.
function Start-ToolProject {
    param([string]$Name, [string]$Configuration = "vm tools run")
    $project = "$guestHome\Documents\Feather t56 $Name"
    $script:stepProject = ""
    Stop-App
    $script:openProject = ""
    New-ToolProject $project $Configuration
    Start-Feather $project
    Open-InApp "$project\notes.txt"
    $project
}

# Starts the server's program as an agent would, with the given token when one is named, and
# gives what it answered and how it ended.
function Invoke-GuestRelay {
    param([string]$Config, [string]$Token = "")
    $code = @'
$server = (Get-Content -Raw -LiteralPath '__CONFIG__' | ConvertFrom-Json).mcpServers.feather
$start = New-Object System.Diagnostics.ProcessStartInfo
$start.FileName = $server.command
$start.Arguments = $server.args -join ' '
foreach ($variable in $server.env.PSObject.Properties) { $start.EnvironmentVariables[$variable.Name] = [string]$variable.Value }
if ('__TOKEN__') { $start.EnvironmentVariables['FEATHER_AGENT_TOOLS_TOKEN'] = '__TOKEN__' }
$start.UseShellExecute = $false
$start.RedirectStandardInput = $true
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$process = [System.Diagnostics.Process]::Start($start)
$problem = $process.StandardError.ReadToEndAsync()
$text = '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"vm","version":"1"}}}' + "`n" +
    '{"jsonrpc":"2.0","method":"notifications/initialized"}' + "`n" + '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' + "`n"
$bytes = [Text.Encoding]::ASCII.GetBytes($text)
try { $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length); $process.StandardInput.BaseStream.Flush() } catch { 'write=failed' }
$answers = 0
$deadline = (Get-Date).AddSeconds(20)
while ($answers -lt 2) {
    $line = $process.StandardOutput.ReadLineAsync()
    if (-not $line.Wait([Math]::Max(1, [int]($deadline - (Get-Date)).TotalMilliseconds)) -or $null -eq $line.Result) { break }
    # A notification of the server has no id and answers nothing.
    if (-not ($line.Result | ConvertFrom-Json).id) { continue }
    $answers++
    'answer=' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($line.Result))
}
"answers=$answers"
# The input is still open here: a relay that Feather refused ends by itself.
"ended=$($process.WaitForExit(3000))"
$process.StandardInput.Close()
if (-not $process.WaitForExit(10000)) { $process.Kill(); 'killed' }
"exit=$($process.ExitCode)"
'error=' + ($problem.Result -replace '\s+', ' ')
'@.Replace('__CONFIG__', $Config).Replace('__TOKEN__', $Token)
    # In short lines: the guest's answer breaks a long one.
    $said = (Invoke-GuestCode -Code $code -TimeoutSec 90) -replace '\r?\n(?!(answer|answers|ended|exit|error|write|killed)\b)', ''
    if ($said -notmatch '(?m)^answers=(\d+)') { throw "the guest did not run the relay: $said" }
    $count = [int]$Matches[1]
    $answers = @([regex]::Matches($said, '(?m)^answer=(\S+)') | ForEach-Object { [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($_.Groups[1].Value)) })
    [pscustomobject]@{ Count = $count; Answers = $answers; Ended = $said -match '(?m)^ended=True'; Text = $said }
}

# The names of the tray's window, which the step's picture shows as well.
function Get-TrayWindowNames {
    param([string]$Picture, [string]$Until)
    $popup = Open-TrayPopup
    if (-not $popup.Alive) { throw "the tray's window did not open: $($popup.Crashes -join ' ')" }
    $names = @(Get-AppElements -ProcessName "feathercode-tray" -Until $Until -TimeoutSec 6 | ForEach-Object { $_.Name } | Select-Object -Unique)
    Add-Picture $Picture
    $names
}

function Close-TrayWindow {
    Send-Keys "esc"
    [void](Wait-Step "the tray's window closes" 6 { -not (Get-TrayPopupWindow) })
}

# Whether Feather and this made-up claude still run.
function Test-SessionRuns {
    param([int]$Agent)
    [pscustomobject]@{
        Feather = @(Get-AppProcesses | Where-Object { $_.Main }).Count -ge 1
        Claude  = @(Get-ClaudeProcesses | Where-Object { $_.Id -eq $Agent }).Count -eq 1
    }
}

# The folders that the code tools have made under the user's profile.
function Get-ToolFolders {
    $code = "Get-ChildItem `"`$env:LOCALAPPDATA\FeatherCode\agent_tools`" -Force -ErrorAction SilentlyContinue | ForEach-Object { 'folder=' + `$_.Name }`n'listed'"
    $said = Invoke-GuestCode -Code $code -InProcess
    if ($said -notmatch '(?m)^listed') { throw "the guest did not list the folders of the code tools: $said" }
    @([regex]::Matches($said, '(?m)^folder=(\S+)') | ForEach-Object { $_.Groups[1].Value })
}

# Where a control with this name lies, for a pointer that rests on a part of it.
function Get-ControlArea {
    param([Parameter(Mandatory)][string]$Pattern)
    $code = $script:GuestTypes + "`n" + @'
[void][VmTest.Windows]::SetProcessDPIAware()
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$automation = [System.Windows.Automation.AutomationElement]
$everything = [System.Windows.Automation.Condition]::TrueCondition
$ids = @(Get-Process feathercode -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
foreach ($window in $automation::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $everything)) {
    if ($ids -notcontains $window.Current.ProcessId) { continue }
    foreach ($element in $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $everything)) {
        $area = $element.Current.BoundingRectangle
        if ($element.Current.Name -like '__PATTERN__' -and -not $area.IsEmpty) { "area=$([int]$area.Left),$([int]$area.Top),$([int]$area.Right),$([int]$area.Bottom)" }
    }
}
'done'
'@.Replace('__PATTERN__', $Pattern)
    $said = Invoke-GuestCode -Code $code -TimeoutSec 90
    $areas = @([regex]::Matches($said, 'area=(-?\d+),(-?\d+),(-?\d+),(-?\d+)') | ForEach-Object {
            [pscustomobject]@{ Left = [int]$_.Groups[1].Value; Top = [int]$_.Groups[2].Value; Right = [int]$_.Groups[3].Value; Bottom = [int]$_.Groups[4].Value }
        })
    if (-not $areas) { throw "no control '$Pattern'" }
    # The leftmost: a row of the list, and not a header with the same name.
    $areas | Sort-Object Left | Select-Object -First 1
}

# The middle of the icon before the time of a row. The time is right-aligned and as wide as its
# text, as "now" or "2m", so the icon stands at no fixed place: it is found in the picture.
function Get-RowIcon {
    param([Parameter(Mandatory)]$Row)
    $middle = [int](($Row.Top + $Row.Bottom) / 2)
    $file = Join-Path $logs "row-icon.png"
    Save-Screenshot $file | Out-Null
    $picture = [System.Drawing.Bitmap]::new($file)
    try {
        $back = $picture.GetPixel($Row.Right - 3, $middle)
        $drawn = @(foreach ($x in ($Row.Right - 80)..($Row.Right - 4)) {
                foreach ($y in ($middle - 6)..($middle + 6)) {
                    $pixel = $picture.GetPixel($x, $y)
                    if ([math]::Abs($pixel.R - $back.R) + [math]::Abs($pixel.G - $back.G) + [math]::Abs($pixel.B - $back.B) -gt 40) { $x; break }
                }
            })
    } finally { $picture.Dispose() }
    Remove-Item $file -Force
    if (-not $drawn) { throw "nothing is drawn at the end of the row" }
    # The first group of drawn columns is the icon; a gap parts it from the time.
    $last = $drawn[0]
    foreach ($x in $drawn) {
        if ($x - $last -gt 4) { break }
        $last = $x
    }
    [pscustomobject]@{ X = [int](($drawn[0] + $last) / 2); Y = $middle }
}

# One picture of each visible part of keeping a session and of the code tools, in the given mode of
# Feather and of Windows, beside its neighbours. The window is open before and after.
function Add-LookPictures {
    param([string]$Mode, [string]$Project)
    Set-GuestSettings @{ theme = @{ mode = $Mode; light = "Material Lighter Contrast"; dark = "Material Oceanic Contrast" } }
    Set-GuestLightMode $(if ($Mode -eq "light") { 1 } else { 0 })
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Show-SessionList
    Wait-Settled "the $Mode theme" 3
    # 1: both icons in one list, and the tooltip of the one of a kept session.
    $row = Get-ControlArea "s56 look kept*Kept running by you*"
    # A pointer that is there already starts no tooltip.
    Move-Pointer -X ($row.Right + 300) -Y ($row.Bottom + 200)
    Start-Sleep -Milliseconds 500
    $icon = Get-RowIcon $row
    Move-Pointer -X $icon.X -Y $icon.Y
    Hold-For 2 -Reason "the tooltip of the icon opens"
    Add-GuidePicture "look-1-$Mode"
    # 2: the menu of the row, with the check mark.
    Select-SessionRow "s56 look kept*" -Button right
    Add-GuidePicture "look-2-$Mode"
    Send-Keys "esc"
    # 3: the menu of the header of the session.
    Select-SessionRow "s56 look kept*"
    Send-Keys "ctrl+alt+shift+i"
    Wait-Settled "the menu of the header" 2
    Add-GuidePicture "look-3-$Mode"
    $entry = Invoke-NamedControl "Keep Running When Closed" -NoClick -TimeoutSec 4
    Send-Keys "esc"
    # 4: the row of the setting among its neighbours.
    $before = @(Get-AppWindows).Count
    Send-Keys "ctrl+alt+shift+k"
    [void](Wait-Step "the settings window" 20 { @(Get-AppWindows).Count -gt $before })
    Wait-Settled "the settings" 4
    Add-GuidePicture "look-4-$Mode"
    $setting = Invoke-NamedControl "Code Tools for Claude Code in a Terminal*" -NoClick -TimeoutSec 6
    # Only the settings window has a button Cancel.
    if (@(Get-AppWindows).Count -gt $before -and -not (Invoke-NamedControl "Cancel" -TimeoutSec 5)) { Send-Keys "esc" }
    [void](Wait-Step "the settings are closed" 10 { @(Get-AppWindows).Count -le $before })
    # 5: the question of Exit.
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Invoke-Palette "feather: quit"
    $question = Wait-Question "kept running" 12
    Add-GuidePicture "look-5-$Mode"
    if ($question.Asked) { Send-Answer "Cancel" }
    # 6: the tray, which lists the sessions of a closed window.
    $closed = Close-AgentWindow
    Hold-For 8 -Reason "the notifications of the closed window are gone from the middle of the picture"
    $names = Get-TrayWindowNames "look-tray-$Mode" "Stop s56 look kept*"
    Add-GuidePicture "look-6-$Mode"
    Close-TrayWindow
    [void](Invoke-GuestCode -Code "`$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process -FilePath '$($app.Target)\feathercode.exe' -ArgumentList '`"$Project`"'")
    [void](Wait-Step "the window is back" 40 { @(Get-AppWindows).Count -ge 1 })
    Wait-Settled "the window again" 4
    @(
        (New-Check "${Mode}: the entry is in the menu of the header" $entry "not found"),
        (New-Check "${Mode}: the setting is shown" $setting "not found"),
        (New-Check "${Mode}: Exit asks about the kept session" $question.Asked $question.Text),
        (New-Check "${Mode}: the tray names the kept session" (@($names | Where-Object { $_ -like "*Kept running by you*" }).Count -ge 1) ($names -join " | "))
    )
}

# Moves in small steps from where the pointer was left, as a hand does.
function Move-PointerByHand {
    param([int]$X, [int]$Y)
    $from = $script:hand
    foreach ($step in 1..8) {
        Move-Pointer -X ([int]($from.X + ($X - $from.X) * $step / 8)) -Y ([int]($from.Y + ($Y - $from.Y) * $step / 8))
        Start-Sleep -Milliseconds 40
    }
    $script:hand = @{ X = $X; Y = $Y }
}

# The pointer on the icon of the kept session, on the clock of the session with a job and on the
# settings button of the main toolbar, one picture each.
function Add-TooltipRound {
    param([string]$Round)
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Show-SessionList
    Wait-Settled "the list, $Round" 2
    $kept = Get-ControlArea "s56 tips kept*Kept running by you*"
    $job = Get-ControlArea "s56 tips job*scheduled run*"
    $window = Get-WindowRect
    $right = [math]::Min($window.Right, (Get-GuestScreenSize).Width)
    Move-PointerByHand -X 600 -Y 400
    $keptIcon = Get-RowIcon $kept
    $clock = Get-RowIcon $job
    $targets = [ordered]@{
        "kept"    = @($keptIcon.X, $keptIcon.Y)
        "clock"   = @($clock.X, $clock.Y)
        "toolbar" = @(($right - 134), ([math]::Max($window.Top, 0) + 19))
    }
    Add-CodeToolEvidence "$Round at $(Get-GuestTime): window $($window.Left),$($window.Top),$($window.Right),$($window.Bottom); kept row $($kept.Left),$($kept.Top),$($kept.Right),$($kept.Bottom)"
    Add-CodeToolEvidence "$Round : the icons stand at x=$($keptIcon.X) (kept) and x=$($clock.X) (clock)"
    foreach ($target in $targets.Keys) {
        Move-PointerByHand -X $targets[$target][0] -Y $targets[$target][1]
        Hold-For 2 -Reason "the tooltip opens ($Round, $target)"
        Add-GuidePicture "tip-$Round-$target"
    }
    Move-PointerByHand -X 600 -Y 400
}

# The kept case: the window closed, past the quiet minute, the tray, a message, then Stop.
function Test-KeptSession {
    param([object]$Session, [string]$Project, [string]$TrayText, [string]$Prefix)
    Skip-ClaudeLines
    $closed = Close-AgentWindow
    Add-ToastPicture "$Prefix-toast"
    Hold-For 100 -Reason "past the quiet minute after which a session that nobody keeps ends"
    $runs = Test-SessionRuns $Session.Agent
    $names = Get-TrayWindowNames "$Prefix-tray" "Stop $($Session.Name)*"
    $shown = @($names | Where-Object { $_ -like $TrayText })
    Close-TrayWindow
    $answer = Invoke-CodeTool -Agent $Session.Agent -Tool "get_run_configurations" -Arguments @{ folder = $Project }
    $processes = @(Get-AppProcesses)
    $names2 = Get-TrayWindowNames "$Prefix-tray-before-stop" "Stop $($Session.Name)*"
    $stopped = Invoke-NamedControl "Stop $($Session.Name)*" -ProcessName "feathercode-tray" -TimeoutSec 8
    $gone = Wait-ProcessesGone $processes 60
    # The tray reads the sessions every 2 s.
    $dropped = Wait-Step "the tray no longer lists the session" 15 {
        (Get-TrayPopupWindow) -and -not (Invoke-NamedControl "Stop $($Session.Name)*" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 1)
    }
    Add-Picture "$Prefix-stopped"
    @(
        (New-Check "no window after Alt+F4" $closed "a window stayed"),
        (New-Check "Feather and the made-up claude still run after 100 s" ($runs.Feather -and $runs.Claude) "Feather $($runs.Feather), claude $($runs.Claude)"),
        (New-Check "the tray shows $TrayText" ($shown.Count -ge 1) ($names -join " | ")),
        (New-Check "the session takes a message and its code tool answers" ($answer.Answered -and -not $answer.Refused) $answer.Text),
        (New-Check "Stop in the tray" $stopped ($names2 -join " | ")),
        (New-Check "everything ended after Stop" ($gone.Left.Count -eq 0) ($gone.Left -join " ; ")),
        (New-Check "the tray no longer lists it" $dropped "it still does, or its window closed")
    )
}

function Invoke-AgentToolsGroup {
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $keys = '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
    $project = "$guestHome\Documents\Feather t56 tools"
    $outside = "$guestHome\Documents\Feather t56 outside"
    $eight = "get_file_problems get_run_configurations get_symbol_info keep_session_running reformat_file release_session rename_refactoring search_symbol"
    $script:t56 = $null
    $script:toolEvidence = [System.Collections.Generic.List[string]]::new()
    $script:toolCalls = "t56-calls.log"
    $expected = $app.ExpectedErrors
    # The editor logs this when a worktree appears inside a project, as after EnterWorktree, before
    # its scan has listed the folder. The tools answer from that worktree all the same (T56.3).
    $app.ExpectedErrors += 'working directory `\.claude\\worktrees\\entered` not indexed'
    Start-PackageGroup -Minutes 45

    Invoke-Step -Id "T56.0" -Title "A project, the made-up claude with the server it is given, and the tray" -Expect "Feather gives the terminal a server, and it answers" -LimitSec 240 -Setup {
        $script:toolEvidence.Clear()
        Stop-App
        $script:openProject = ""
        [void](Invoke-GuestCode -Code "Remove-Item `"`$env:LOCALAPPDATA\FeatherCode\agent_tools`" -Recurse -Force -ErrorAction SilentlyContinue" -InProcess)
        Install-MadeUpClaude
        New-ToolProject $project -Clear "$guestHome\Documents\worktrees", $outside
        [void](Invoke-GuestCode -Code "New-Item -ItemType Directory -Force '$outside' | Out-Null; [IO.File]::WriteAllText('$outside\notes.txt', 'elsewhere')" -InProcess)
        Set-GuestFile $keymap $keys
        Set-GuestSettings
        Restart-GuestTray
        Start-Feather $project
        $script:stepProject = $project
        Open-InApp "$project\notes.txt"
        $script:t56 = Start-ToolSession $project "s56 main"
        Set-Check ($script:t56.Initialize -match '"serverInfo"') $script:t56.Initialize -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.1" -Title "The server of the installed program lists its tools" -Expect "eight tools through the pipes of feathercode.exe, which has no console" -LimitSec 100 {
        $script:toolEvidence.Clear()
        $listed = Invoke-CodeTool -Agent $script:t56.Agent -Tool "tools"
        $names = @($listed.Answer.result.tools | ForEach-Object { $_.name } | Sort-Object) -join " "
        $code = @'
$bytes = New-Object byte[] 4096
$stream = [IO.File]::OpenRead('__EXE__')
try { [void]$stream.Read($bytes, 0, $bytes.Length) } finally { $stream.Dispose() }
"subsystem=$([BitConverter]::ToUInt16($bytes, [BitConverter]::ToInt32($bytes, 0x3C) + 0x5C))"
'@.Replace('__EXE__', "$($app.Target)\feathercode.exe")
        $subsystem = (Invoke-GuestCode -Code $code -InProcess).Trim()
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-SessionList
        Select-SessionRow "s56 main*"
        Wait-Settled "the terminal of the session" 2
        Add-Picture "tools-listed"
        Set-Checks @(
            (New-Check "the server is the installed feathercode.exe" ($script:t56.Server -like "*command=$($app.Target)\feathercode.exe *--agent-tools*") $script:t56.Server),
            (New-Check "a program without a console (subsystem 2)" ($subsystem -eq "subsystem=2") $subsystem),
            (New-Check "eight tools: $eight" ($names -eq $eight) $names)) -Look "the answers in the terminal of 's56 main'" -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.2" -Title "No server for the language, run configurations without values, refused paths" -Expect "no_language_server and no list; the names of variables only; outside and relative refused" -LimitSec 120 {
        $script:toolEvidence.Clear()
        $agent = $script:t56.Agent
        $none = Invoke-CodeTool -Agent $agent -Tool "get_file_problems" -Arguments @{ files = @("$project\notes.txt") }
        $runs = Invoke-CodeTool -Agent $agent -Tool "get_run_configurations" -Arguments @{ folder = $project }
        $far = Invoke-CodeTool -Agent $agent -Tool "get_file_problems" -Arguments @{ files = @("$outside\notes.txt") }
        $relative = Invoke-CodeTool -Agent $agent -Tool "get_file_problems" -Arguments @{ files = @("notes.txt") }
        Set-Checks @(
            (New-Check "no_language_server and no list of problems" ($none.Text -match 'no_language_server' -and $none.Text -notmatch '"problems"\s*:\s*\[' -and $none.Text -notmatch '"checked"') $none.Text),
            (New-Check "the run configuration with the name of its variable" ($runs.Text -match 'vm tools run' -and $runs.Text -match 'VM_TOOLS_VARIABLE') $runs.Text),
            (New-Check "not the value of the variable" ($runs.Answered -and $runs.Text -notmatch 's3cret') $runs.Text),
            (New-Check "a file outside the project is refused" ($far.Text -match 'outside') $far.Text),
            (New-Check "a relative path is refused" ($relative.Text -match 'absolute|full path|relative') $relative.Text)) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.3" -Title "A session in a worktree, and a worktree that Feather has not opened" -Expect "each answers from its own files" -LimitSec 240 {
        $script:toolEvidence.Clear()
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        $tree = Start-ToolSession $project "s56 tree" "--worktree=vm/tools"
        # Written after the worktree was made, so that only the worktree has them.
        $code = @'
$env:Path = '__GIT__;' + $env:Path
Set-Location -LiteralPath '__PROJECT__'
git worktree add -q -b vm/entered .claude/worktrees/entered
if ($LASTEXITCODE) { throw 'no worktree' }
foreach ($one in @(@('__TREE__', 'vm tree run', 'only-here.txt'), @('__PROJECT__\.claude\worktrees\entered', 'vm entered run', 'entered.txt'))) {
    $folder = $one[0]
    $text = [IO.File]::ReadAllText("$folder\.idea\runConfigurations\vm.xml").Replace('vm tools run', $one[1])
    [IO.File]::WriteAllText("$folder\.idea\runConfigurations\own.xml", $text)
    [IO.File]::WriteAllText("$folder\$($one[2])", 'own')
}
'@.Replace('__GIT__', $script:guestGit).Replace('__PROJECT__', $project).Replace('__TREE__', $tree.Folder)
        [void](Invoke-GuestCode -Code $code)
        Wait-Settled "Feather sees the new files" 3
        $own = Invoke-CodeTool -Agent $tree.Agent -Tool "get_run_configurations" -Arguments @{ folder = $tree.Folder }
        $file = Invoke-CodeTool -Agent $tree.Agent -Tool "get_file_problems" -Arguments @{ files = @("$($tree.Folder)\only-here.txt") }
        $main = Invoke-CodeTool -Agent $script:t56.Agent -Tool "get_run_configurations" -Arguments @{ folder = $project }
        $entered = Invoke-CodeTool -Agent $script:t56.Agent -Tool "get_run_configurations" -Arguments @{ folder = "$project\.claude\worktrees\entered" } -Within 90
        Show-SessionList
        Add-Picture "tools-worktrees"
        Set-Checks @(
            (New-Check "the worktree's session is in a worktree" ($tree.Folder -and $tree.Folder -ne $project) "$($tree.Folder)"),
            (New-Check "it sees the configuration that only its worktree has" ($own.Text -match 'vm tree run') $own.Text),
            (New-Check "it answers for a file that only its worktree has" ($file.Text -match 'no_language_server') $file.Text),
            (New-Check "the main checkout does not see it" ($main.Answered -and $main.Text -notmatch 'vm tree run') $main.Text),
            (New-Check "a worktree that was not open answers from its files" ($entered.Text -match 'vm entered run') $entered.Text),
            (New-Check "still one window" (@(Get-AppWindows).Count -eq 1) "$(@(Get-AppWindows) -join ', ')")) `
            -Look "no project for the worktree 'entered' in the list of sessions" -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.4" -Title "A project that the user has not trusted" -Expect "refused; after the user trusts it, the same session gets its answer" -LimitSec 240 {
        $script:toolEvidence.Clear()
        $script:stepProject = ""
        Stop-App
        $script:openProject = ""
        $unknown = "$guestHome\Documents\Feather t56 untrusted $(Get-Random)"
        New-ToolProject $unknown
        Set-GuestSettings @{ session = @{ trust_all_worktrees = $false } }
        Start-Feather $unknown
        Select-Named "Stay in Restricted Mode*"
        Open-InApp "$unknown\notes.txt"
        $session = Start-ToolSession $unknown "s56 untrusted"
        $refused = Invoke-CodeTool -Agent $session.Agent -Tool "get_run_configurations" -Arguments @{ folder = $unknown }
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Add-Picture "tools-restricted"
        Select-Named "Restricted Mode*"
        Add-Picture "tools-trust-question"
        Select-Named "Trust and Continue"
        Wait-Settled "the project is trusted" 3
        $trusted = Invoke-CodeTool -Agent $session.Agent -Tool "get_run_configurations" -Arguments @{ folder = $unknown }
        Set-GuestSettings
        Set-Checks @(
            (New-Check "refused with a word about trust" ($refused.Refused -and $refused.Text -match '(?i)trust') $refused.Text),
            (New-Check "nothing of the configuration before" ($refused.Text -notmatch 'vm tools run') $refused.Text),
            (New-Check "the answer after the user trusts the project" (-not $trusted.Refused -and $trusted.Text -match 'vm tools run') $trusted.Text)) `
            -Look "'Restricted Mode' in the title bar, then the question" -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.5" -Title "A wrong token, and another account of the computer" -Expect "no answer for the wrong token; the other account can neither read the folder nor connect" -LimitSec 300 {
        $script:toolEvidence.Clear()
        $own = Start-ToolProject "access"
        $script:stepProject = $own
        $session = Start-ToolSession $own "s56 access"
        $right = Invoke-GuestRelay -Config $session.Config
        $wrong = Invoke-GuestRelay -Config $session.Config -Token ("0" * 64)
        Add-CodeToolEvidence "relay with the right token:`n$($right.Answers -join "`n")`nrelay with a wrong token:`n$($wrong.Text)"
        $password = "Vm!" + [guid]::NewGuid().ToString("N").Substring(0, 12)
        # The class that names the path of a socket is built here, so that the other account needs no compiler.
        $code = @'
New-Item -ItemType Directory -Force 'C:\vmtest\other' | Out-Null
Remove-Item 'C:\vmtest\other\*' -Force -ErrorAction SilentlyContinue
$source = @"
using System.Net;
using System.Net.Sockets;
using System.Text;
public class VmUnixEndPoint : EndPoint {
    private readonly string path;
    public VmUnixEndPoint(string path) { this.path = path; }
    public override AddressFamily AddressFamily { get { return AddressFamily.Unix; } }
    public override SocketAddress Serialize() {
        var bytes = Encoding.UTF8.GetBytes(path);
        var address = new SocketAddress(AddressFamily.Unix, 110);
        for (var index = 0; index < bytes.Length; index++) address[2 + index] = bytes[index];
        return address;
    }
    public override EndPoint Create(SocketAddress address) { return this; }
}
"@
Add-Type -TypeDefinition $source -OutputType Library -OutputAssembly 'C:\vmtest\other\unix.dll'
$server = (Get-Content -Raw -LiteralPath '__CONFIG__' | ConvertFrom-Json).mcpServers.feather
$probe = @"
'who=' + [Environment]::UserName
try { `$found = @(Get-ChildItem -LiteralPath '$env:LOCALAPPDATA\FeatherCode\agent_tools' -Recurse -Force -ErrorAction Stop); 'list=ok ' + `$found.Count } catch { 'list=refused ' + `$_.Exception.GetType().Name }
try { [void][IO.File]::ReadAllText('__CONFIG__'); 'read=ok' } catch { 'read=refused ' + `$_.Exception.GetType().Name }
Add-Type -Path 'C:\vmtest\other\unix.dll'
`$socket = New-Object System.Net.Sockets.Socket ([System.Net.Sockets.AddressFamily]::Unix), ([System.Net.Sockets.SocketType]::Stream), ([System.Net.Sockets.ProtocolType]::Unspecified)
try { `$socket.Connect((New-Object VmUnixEndPoint '`$(`$args[0])')); 'connect=ok' } catch { 'connect=refused ' + `$_.Exception.GetBaseException().Message } finally { `$socket.Close() }
"@
[IO.File]::WriteAllText('C:\vmtest\other\probe.ps1', $probe.Replace("'`$(`$args[0])'", "'$($server.env.FEATHER_AGENT_TOOLS_SOCKET)'"))
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File 'C:\vmtest\other\probe.ps1'
$global:LASTEXITCODE = 0
'@.Replace('__CONFIG__', $session.Config)
        $mine = Invoke-GuestCode -Code $code -TimeoutSec 120
        # Making the account needs the elevated lane.
        $code = @'
$ErrorActionPreference = 'Stop'
$password = ConvertTo-SecureString '__PASSWORD__' -AsPlainText -Force
if (Get-LocalUser -Name 'vmother' -ErrorAction SilentlyContinue) { Set-LocalUser -Name 'vmother' -Password $password }
else {
    New-LocalUser -Name 'vmother' -Password $password -PasswordNeverExpires | Out-Null
    Add-LocalGroupMember -SID 'S-1-5-32-545' -Member 'vmother'
}
# The service that starts a program as another account.
if ((Get-Service seclogon).StartType -eq 'Disabled') { Set-Service seclogon -StartupType Manual }
Start-Service seclogon
& icacls.exe 'C:\vmtest\other' /grant 'vmother:(OI)(CI)M' | Out-Null
"admin=$([bool](@(Get-LocalGroupMember -SID 'S-1-5-32-544' -ErrorAction SilentlyContinue) | Where-Object { $_.Name -like '*\vmother' }))"
'@.Replace('__PASSWORD__', $password)
        $account = Invoke-GuestCode -Code $code -Background -TimeoutSec 120
        $code = @'
$credential = New-Object pscredential "$env:COMPUTERNAME\vmother", (ConvertTo-SecureString '__PASSWORD__' -AsPlainText -Force)
$process = Start-Process powershell.exe -Credential $credential -LoadUserProfile -WorkingDirectory 'C:\vmtest\other' -WindowStyle Hidden -PassThru `
    -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', 'C:\vmtest\other\probe.ps1' `
    -RedirectStandardOutput 'C:\vmtest\other\out.txt' -RedirectStandardError 'C:\vmtest\other\error.txt'
if (-not $process.WaitForExit(90000)) { $process.Kill(); throw 'the probe of the other account did not end' }
Get-Content 'C:\vmtest\other\out.txt', 'C:\vmtest\other\error.txt'
'@.Replace('__PASSWORD__', $password)
        $theirs = Invoke-GuestCode -Code $code -TimeoutSec 150
        [void](Invoke-GuestCode -Code "Remove-LocalUser -Name 'vmother' -ErrorAction SilentlyContinue" -Background)
        Add-CodeToolEvidence "the first account:`n$mine`nthe second account (vmother, $($account.Trim())):`n$theirs"
        Set-Checks @(
            (New-Check "with the right token the relay lists the tools" ($right.Count -eq 2 -and $right.Answers[1] -match 'keep_session_running') "$($right.Answers -join ' ')"),
            (New-Check "with a wrong token nothing comes back and the relay ends by itself" ($wrong.Count -eq 0 -and $wrong.Ended) $wrong.Text),
            (New-Check "the first account reads the folder and connects (so the probe works)" ($mine -match '(?m)^list=ok' -and $mine -match '(?m)^read=ok' -and $mine -match '(?m)^connect=ok') $mine),
            (New-Check "the second account is no administrator" ($account -match 'admin=False') $account),
            (New-Check "the second account ran the probe" ($theirs -match '(?m)^who=vmother') $theirs),
            (New-Check "it cannot read the folder" ($theirs -match '(?m)^list=refused' -and $theirs -match '(?m)^read=refused') $theirs),
            (New-Check "it cannot connect to the socket" ($theirs -match '(?m)^connect=refused') $theirs)) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.6" -Title "Kept by the user: Keep Running When Closed" -Expect "Feather goes on past the quiet minute, the tray says why, the session takes input, Stop ends it" -LimitSec 360 {
        $script:toolEvidence.Clear()
        $own = Start-ToolProject "kept user"
        $script:stepProject = ""
        $session = Start-ToolSession $own "s56 kept user"
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-SessionList
        Select-SessionRow "s56 kept user*" -Button right
        Add-Picture "kept-user-menu"
        Select-Named "Keep Running When Closed"
        Wait-Settled "the switch" 2
        Add-Picture "kept-user-list"
        Select-SessionRow "s56 kept user*" -Button right
        Add-Picture "kept-user-menu-checked"
        Send-Keys "esc"
        $checks = Test-KeptSession -Session $session -Project $own -TrayText "*Kept running by you*" -Prefix "kept-user"
        $script:openProject = ""
        Set-Checks $checks -Look "a check mark at the entry; an icon on the row; a notification; the tray's window" -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.7" -Title "Kept by Claude: keep_session_running" -Expect "the same, with the time and the reason in the tray" -LimitSec 360 {
        $script:toolEvidence.Clear()
        $own = Start-ToolProject "kept claude"
        $script:stepProject = ""
        $session = Start-ToolSession $own "s56 kept claude"
        $kept = Invoke-CodeTool -Agent $session.Agent -Tool "keep_session_running" -Arguments @{ reason = "waits for the vm message"; minutes = 30 }
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        $checks = @(New-Check "the answer gives the time until which it is kept" ($kept.Answered -and -not $kept.Refused -and $kept.Text -match '\d{1,2}:\d{2}') $kept.Text)
        $checks += Test-KeptSession -Session $session -Project $own -TrayText "*Kept running by Claude Code until *: waits for the vm message*" -Prefix "kept-claude"
        $script:openProject = ""
        Set-Checks $checks -Look "a notification; the tray's window with the time and the reason" -Output ($script:toolEvidence -join "`n")
    }

    # Only a session that still has work keeps its window alive, so an idle one that nobody keeps
    # ends at once, without the quiet minute that follows work.
    Invoke-Step -Id "T56.8" -Title "Not kept: an idle session ends with the window, as before" -Expect "everything but the tray is gone soon after the window" -LimitSec 200 {
        $script:toolEvidence.Clear()
        $own = Start-ToolProject "not kept"
        $script:stepProject = ""
        $session = Start-ToolSession $own "s56 not kept"
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        $processes = @(Get-AppProcesses)
        $clock = [System.Diagnostics.Stopwatch]::StartNew()
        $closed = Close-AgentWindow
        $gone = Wait-ProcessesGone $processes 40
        $seconds = [int]$clock.Elapsed.TotalSeconds
        Add-Picture "not-kept-closed"
        $alive = @(Get-ClaudeProcesses | Where-Object { $_.Id -eq $session.Agent }).Count
        $folders = @(Get-ToolFolders)
        $script:openProject = ""
        Set-Checks @(
            (New-Check "no window after Alt+F4" $closed "a window stayed"),
            (New-Check "everything ended without a quiet minute" ($gone.Left.Count -eq 0 -and $alive -eq 0 -and $seconds -lt 55) "after $seconds s: $($gone.Left -join ' ; ')"),
            (New-Check "the tray stays" (Test-GuestProcess "feathercode-tray") "gone")) -Output (($script:toolEvidence -join "`n") + "`nfolders of the code tools afterwards: $($folders -join ', ')")
    }

    Invoke-Step -Id "T56.9" -Title "Claude's keep of one minute ends by itself, and Exit names a kept session" -Expect "not kept after the minute; the question of Exit names the reason; the closed window ends after the keep" -LimitSec 520 {
        $script:toolEvidence.Clear()
        $own = Start-ToolProject "one minute"
        $script:stepProject = ""
        $session = Start-ToolSession $own "s56 minute"
        $keep = @{ reason = "waits for one vm minute"; minutes = 1 }
        [void](Invoke-CodeTool -Agent $session.Agent -Tool "keep_session_running" -Arguments $keep)
        Hold-For 70 -Reason "past the one minute of the keep"
        $after = Invoke-CodeTool -Agent $session.Agent -Tool "release_session"
        [void](Invoke-CodeTool -Agent $session.Agent -Tool "keep_session_running" -Arguments @{ reason = "waits for the vm question"; minutes = 10 })
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Invoke-Palette "feather: quit"
        $question = Wait-Question "kept running" 10
        Add-Picture "kept-exit-question"
        if ($question.Asked) { Send-Answer "Cancel" }
        $stays = Test-SessionRuns $session.Agent
        $released = Invoke-CodeTool -Agent $session.Agent -Tool "release_session"
        [void](Invoke-CodeTool -Agent $session.Agent -Tool "keep_session_running" -Arguments $keep)
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        $processes = @(Get-AppProcesses)
        $clock = [System.Diagnostics.Stopwatch]::StartNew()
        $closed = Close-AgentWindow
        $gone = Wait-ProcessesGone $processes 240
        $seconds = [int]$clock.Elapsed.TotalSeconds
        $script:openProject = ""
        Set-Checks @(
            (New-Check "release_session after the minute: it was not kept" ($after.Text -match 'was_?kept\W+false|not kept') $after.Text),
            (New-Check "a question that names the kept session" ($question.Asked -and $question.Text -match 'waits for the vm question') $question.Text),
            (New-Check "Feather and the session stay after Cancel" ($stays.Feather -and $stays.Claude) "Feather $($stays.Feather), claude $($stays.Claude)"),
            (New-Check "release_session ends a keep" ($released.Text -match 'was_?kept\W+true|was kept') $released.Text),
            (New-Check "a closed window ends by itself after a keep of one minute" ($closed -and $gone.Left.Count -eq 0 -and $seconds -ge 55) "after $seconds s: $($gone.Left -join ' ; ')")) `
            -Look "'1 agent is kept running.' with the reason and three buttons" -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.10" -Title "Nothing is left after Feather has ended" -Expect "no relay process, and the folder agent_tools is gone or empty" -LimitSec 200 {
        $script:toolEvidence.Clear()
        $script:stepProject = ""
        Stop-App
        $script:openProject = ""
        # The hard ends of the steps before leave their folders behind.
        [void](Invoke-GuestCode -Code "Remove-Item `"`$env:LOCALAPPDATA\FeatherCode\agent_tools`" -Recurse -Force -ErrorAction SilentlyContinue" -InProcess)
        $own = Start-ToolProject "leftovers"
        [void](Start-ToolSession $own "s56 leftovers")
        $relays = "`"relays=`$(@(Get-CimInstance Win32_Process -Filter `"Name='feathercode.exe'`" | Where-Object { `$_.CommandLine -match '--agent-tools' }).Count)`""
        $before = (Invoke-GuestCode -Code $relays -InProcess).Trim()
        $during = @(Get-ToolFolders)
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        $processes = @(Get-AppProcesses)
        Invoke-Palette "feather: quit"
        $question = Wait-Question "agent" 6
        if ($question.Asked) { Send-Answer "Stop Agents and Exit" }
        $gone = Wait-ProcessesGone $processes 60
        $after = (Invoke-GuestCode -Code $relays -InProcess).Trim()
        $folders = @(Get-ToolFolders)
        $script:openProject = ""
        Set-Checks @(
            (New-Check "a relay and a folder while Feather runs" ($before -match 'relays=[1-9]' -and $during.Count -ge 1) "$before, folders $($during -join ', ')"),
            (New-Check "all processes of Feather ended" ($gone.Left.Count -eq 0) ($gone.Left -join " ; ")),
            (New-Check "no relay process" ($after -eq "relays=0") $after),
            (New-Check "no folder left in agent_tools" ($folders.Count -eq 0) ($folders -join ", "))) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T56.11" -Title "Pictures for the finish check, dark and light" -Expect "the list with both icons, both menus, the setting, the question of Exit and the tray" -LimitSec 900 {
        $own = Start-ToolProject "look"
        $script:stepProject = ""
        Set-GuestFile $keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus","ctrl-alt-shift-i":"agent::ToggleOptionsMenu","ctrl-alt-shift-k":["zed::OpenSettingsAt",{"path":"agent.terminal_code_tools"}]}}]'
        $job = Start-ToolSession $own "s56 look job"
        Send-ClaudeMessage $job.Agent "plan"
        [void](Wait-ClaudeLine " pid=$($job.Agent) read plan" 30 "the job of the made-up claude")
        [void](Start-ToolSession $own "s56 look kept")
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-SessionList
        Select-SessionRow "s56 look kept*" -Button right
        Select-Named "Keep Running When Closed"
        Wait-Settled "the switch" 2
        $checks = @(Add-LookPictures -Mode "dark" -Project $own)
        $checks += Add-LookPictures -Mode "light" -Project $own
        # The guest's Windows is in dark mode.
        Set-GuestLightMode 0
        Set-GuestSettings
        Set-GuestFile $keymap $keys
        $script:openProject = ""
        Set-Checks $checks -Look "every 'look-<number>-<mode>' against the look standards" -Output (($checks | ForEach-Object { "$($_.Ok) $($_.Expected)" }) -join "`n")
    }

    Invoke-Step -Id "T56.13" -Title "The menus of Keep Running When Closed, on and off, dark and light" -Expect "on: a check mark in front and one cup at the end; off: no mark and one cup" -LimitSec 600 {
        $own = Start-ToolProject "menus"
        $script:stepProject = ""
        Set-GuestFile $keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus","ctrl-alt-shift-i":"agent::ToggleOptionsMenu"}}]'
        [void](Start-ToolSession $own "s56 menus")
        $switch = {
            Select-SessionRow "s56 menus*" -Button right
            Select-Named "Keep Running When Closed"
            Wait-Settled "the switch" 2
        }
        $checks = @()
        foreach ($mode in "dark", "light") {
            Set-GuestSettings @{ theme = @{ mode = $mode; light = "Material Lighter Contrast"; dark = "Material Oceanic Contrast" } }
            Set-GuestLightMode $(if ($mode -eq "light") { 1 } else { 0 })
            Show-GuestWindow -ProcessName $app.Process | Out-Null
            Show-SessionList
            Wait-Settled "the $mode theme" 3
            foreach ($state in "on", "off") {
                & $switch
                Select-SessionRow "s56 menus*" -Button right
                Add-GuidePicture "look-2-$state-$mode"
                $row = Invoke-NamedControl "Keep Running When Closed" -NoClick -TimeoutSec 4
                Send-Keys "esc"
                Select-SessionRow "s56 menus*"
                Send-Keys "ctrl+alt+shift+i"
                Wait-Settled "the menu of the header" 2
                Add-GuidePicture "look-3-$state-$mode"
                $header = Invoke-NamedControl "Keep Running When Closed" -NoClick -TimeoutSec 4
                Send-Keys "esc"
                $checks += New-Check "${mode}, ${state}: the entry is in both menus" ($row -and $header) "row $row, header $header"
            }
        }
        Set-GuestLightMode 0
        Set-GuestSettings
        Set-GuestFile $keymap $keys
        $script:openProject = ""
        Set-Checks $checks -Look "'look-2-*' and 'look-3-*': the mark and the cup" -Output (($checks | ForEach-Object { "$($_.Ok) $($_.Expected)" }) -join "`n")
    }

    Invoke-Step -Id "T56.12" -Title "Tooltips before the window is closed and after each way back" -Expect "each picture has its tooltip" -LimitSec 900 {
        $script:toolEvidence.Clear()
        $script:hand = @{ X = 600; Y = 400 }
        $own = Start-ToolProject "tips"
        $script:stepProject = ""
        Set-GuestFile $keymap $keys
        $job = Start-ToolSession $own "s56 tips job"
        Send-ClaudeMessage $job.Agent "plan"
        [void](Wait-ClaudeLine " pid=$($job.Agent) read plan" 30 "the job of the made-up claude")
        [void](Start-ToolSession $own "s56 tips kept")
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-SessionList
        Select-SessionRow "s56 tips kept*" -Button right
        Select-Named "Keep Running When Closed"
        Wait-Settled "the switch" 2
        Add-TooltipRound "1-before"
        $closed = Close-AgentWindow
        Hold-For 10 -Reason "T56.12: the window is closed for a while"
        $back = Invoke-TrayReturn "Open *s56 tips kept*" "tips"
        Add-TooltipRound "2-from-tray"
        Invoke-Palette "feather: quit"
        $question = Wait-Question "kept running" 12
        if ($question.Asked) { Send-Answer "Cancel" }
        Add-TooltipRound "3-after-exit-question"
        $again = Close-AgentWindow
        Hold-For 8 -Reason "T56.12: the window is closed again"
        [void](Invoke-GuestCode -Code "`$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process -FilePath '$($app.Target)\feathercode.exe' -ArgumentList '`"$own`"'")
        [void](Wait-Step "the window is back" 40 { @(Get-AppWindows).Count -ge 1 })
        Wait-Settled "the window again" 4
        Add-TooltipRound "4-from-a-second-start"
        $script:openProject = ""
        Set-Checks @(
            (New-Check "the window closed both times" ($closed -and $again) "$closed, $again"),
            (New-Check "the row of the tray brought it back" $back.Found $back.Names),
            (New-Check "Exit asked" $question.Asked $question.Text)) -Look "a tooltip in every 'tip-<round>-<target>'" -Output ($script:toolEvidence -join "`n")
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    $script:guestExtraPath = ""
    $log = Get-GuestText $script:claudeLog
    if ($log) { Set-Content (Join-Path $logs "claude-agent-tools.log") $log -NoNewline }
    $app.ExpectedErrors = $expected
    $numbers = @(Get-ClaudeProcesses | ForEach-Object { $_.Id }) -join ","
    if ($numbers) { [void](Invoke-GuestCode -Code "Stop-Process -Id $numbers -Force -ErrorAction SilentlyContinue" -InProcess) }
    [void](Invoke-GuestCode -Code "Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item '$keymap' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- T58, the pause at the usage limit, and no sleep

# Whether Windows lists Feather among the programs that keep the computer awake. Only an
# administrator may ask.
function Test-KeptAwake {
    param([Parameter(Mandatory)][string]$When)
    $said = (Invoke-InGuest -Reuse -TimeoutSec 30 -ScriptBlock { powercfg /requests | Out-String }).Output -join "`n"
    if ($said -notmatch 'SYSTEM:') { throw "powercfg did not answer: $said" }
    Add-Content (Join-Path $logs "power-requests.txt") "=== $When, $(Get-GuestTime)`n$said"
    $said -match 'feathercode\.exe[^\[]*Agents work'
}

function Wait-Awake {
    param([Parameter(Mandatory)][string]$When, [bool]$Expected, [int]$Within = 20)
    [bool](Wait-Step $When $Within { (Test-KeptAwake $When) -eq $Expected })
}

# A line for the session, and what the made-up claude logs once Feather has been told.
function Send-LimitLine {
    param([int]$Agent, [string]$Line, [string]$Until = " hook Stop ")
    Skip-ClaudeLines
    Send-ClaudeMessage $Agent $Line
    Wait-ClaudeLine " pid=$Agent$Until" 40 "the made-up claude after '$Line'"
}

function Invoke-LimitGroup {
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $keys = '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus","ctrl-alt-shift-k":["zed::OpenSettingsAt",{"path":"agent.prevent_idle_sleep"}]}}]'
    $pausedRow = "s58 *, goes on when the usage limit resets, *"
    $script:toolEvidence = [System.Collections.Generic.List[string]]::new()
    $script:toolCalls = "t58-calls.log"
    Start-PackageGroup -Minutes 45

    Invoke-Step -Id "T58.0" -Title "The made-up claude, the tray, and a computer that may sleep" -Expect "Feather runs without a request to Windows" -LimitSec 240 -Setup {
        Stop-App
        $script:openProject = ""
        Install-MadeUpClaude
        Set-GuestFile $keymap $keys
        Set-GuestSettings
        Restart-GuestTray
        $script:t58 = Start-ToolProject "limit"
        $script:stepProject = $script:t58
        Set-Check (Wait-Awake "no agent" $false 80) "a request without an agent"
    }

    Invoke-Step -Id "T58.1" -Title "A turn keeps the computer awake, and no gap follows it" -Expect "listed in the turn and 30 s after it, not 90 s after it" -LimitSec 300 {
        $session = Start-ToolSession $script:t58 "s58 turn"
        [void](Wait-Awake "before the turn" $false 90)
        Skip-ClaudeLines
        Send-ClaudeMessage $session.Agent "work 25"
        $during = Wait-Awake "in the turn" $true 15
        [void](Wait-ClaudeLine " pid=$($session.Agent) hook Stop " 60 "the end of the turn")
        Hold-For 30 -Reason "T58.1: the minute after the work"
        $lingers = Test-KeptAwake "30 s after the turn"
        $after = Wait-Awake "after the turn" $false 70
        [void](Send-LimitLine $session.Agent "plan")
        Hold-For 75 -Reason "T58.1: past the minute after the turn that planned a job"
        $job = Test-KeptAwake "a scheduled job waits"
        Send-ClaudeMessage $session.Agent "ask"
        Hold-For 75 -Reason "T58.1: past the minute after the question began"
        $question = Test-KeptAwake "the agent waits for an answer"
        Send-ClaudeMessage $session.Agent "yes"
        Set-Checks @(
            (New-Check "listed in the turn" $during "not listed"),
            (New-Check "listed 30 s after it" $lingers "not listed"),
            (New-Check "not listed soon after" $after "still listed"),
            (New-Check "not for a scheduled job" (-not $job) "listed"),
            (New-Check "not for a question" (-not $question) "listed")) -Look "logs\power-requests.txt"
    }

    Invoke-Step -Id "T58.2" -Title "A limit pauses the session, with the window open and closed" -Expect "the list, the tab and the tray say when it goes on; the computer stays awake; it works on without the window and ends" -LimitSec 500 {
        $own = Start-ToolProject "limit closed"
        $script:stepProject = ""
        $session = Start-ToolSession $own "s58 closed"
        $resets = [regex]::Match((Send-LimitLine $session.Agent "limit 40" " limit resets="), 'resets=(\d\d:\d\d)').Groups[1].Value
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-SessionList
        $row = Invoke-NamedControl $pausedRow -NoClick -TimeoutSec 8
        $names = @($script:seenNames | Where-Object { $_ -like $pausedRow })
        $done = @($names | Where-Object { $_ -like "*done, not read*" })
        Add-Picture "limit-list"
        Hold-For 75 -Reason "T58.2: past the minute after the turn"
        $open = Test-KeptAwake "paused, window open"
        $closed = Close-AgentWindow
        Add-ToastPicture "limit-toast"
        Hold-For 100 -Reason "T58.2: past the quiet minute after which a done session ends"
        $runs = Test-SessionRuns $session.Agent
        $hidden = Test-KeptAwake "paused, window closed"
        $tray = Get-TrayWindowNames "limit-tray" "Stop s58 closed*"
        Close-TrayWindow
        $processes = @(Get-AppProcesses)
        Skip-ClaudeLines
        Send-ClaudeMessage $session.Agent "resume"
        [void](Wait-ClaudeLine " pid=$($session.Agent) hook Notification " 20 "the notification that it goes on")
        $works = Test-KeptAwake "it goes on"
        $gone = Wait-ProcessesGone $processes 150
        $after = Wait-Awake "Feather has ended" $false 10
        $script:openProject = ""
        Set-Checks @(
            (New-Check "the row names the reset at $resets" ($row -and "$names" -match [regex]::Escape($resets)) "$names"),
            (New-Check "the row does not call it done" ($names -and -not $done) "$names"),
            (New-Check "awake with the window open" $open "not listed"),
            (New-Check "no window after Alt+F4, and no question" $closed "a window stayed"),
            (New-Check "Feather and the agent still run after 100 s" ($runs.Feather -and $runs.Claude) "Feather $($runs.Feather), claude $($runs.Claude)"),
            (New-Check "awake with the window closed" $hidden "not listed"),
            (New-Check "the tray says when it goes on" (@($tray | Where-Object { $_ -like "*Goes on when the usage limit resets, *$resets*" }).Count -ge 1) ($tray -join " | ")),
            (New-Check "awake when it goes on" $works "not listed"),
            (New-Check "it ends after its work, as any other" ($gone.Left.Count -eq 0) ($gone.Left -join " ; ")),
            (New-Check "no request is left" $after "listed")) -Look "a clock with the time in the row; 'Paused until the usage limit resets'; the tray's window" -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T58.3" -Title "Escape cancels the wait, and the user's own timer is a pause too" -Expect "the row is idle after Escape; with the timer, the time is back and the computer stays awake" -LimitSec 400 {
        $own = Start-ToolProject "limit cancel"
        $script:stepProject = ""
        $session = Start-ToolSession $own "s58 cancel"
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-SessionList
        Select-SessionRow "s58 cancel*"
        [void](Send-LimitLine $session.Agent "limit 40" " limit resets=")
        $paused = Invoke-NamedControl $pausedRow -NoClick -TimeoutSec 8
        Skip-ClaudeLines
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Send-Keys "esc"
        [void](Wait-ClaudeLine ' the wait is cancelled' 10 "Escape at the made-up claude")
        $ended = Wait-Step "the row is idle" 30 { -not (Invoke-NamedControl $pausedRow -NoClick -TimeoutSec 1) }
        $sleeps = Wait-Awake "cancelled" $false 90
        $own = [regex]::Match((Send-LimitLine $session.Agent "own 40" " own timer="), 'timer=(\d\d:\d\d)').Groups[1].Value
        Hold-For 75 -Reason "T58.3: past the minute after the turn"
        $timer = Test-KeptAwake "the agent's own timer, at $own"
        Add-Picture "limit-own-timer"
        Set-Checks @(
            (New-Check "paused before" $paused "no such row"),
            (New-Check "not paused after Escape" $ended "still paused"),
            (New-Check "the computer may sleep then" $sleeps "still listed"),
            (New-Check "awake for its own timer" $timer "not listed")) -Look "the time $own beside the clock in the row"
    }

    Invoke-Step -Id "T58.4" -Title "The setting lets the computer sleep" -Expect "with 'prevent_idle_sleep' off, a turn makes no request" -LimitSec 200 {
        $session = Start-ToolSession $script:t58 "s58 setting"
        Set-GuestSettings @{ agent = @{ prevent_idle_sleep = $false } }
        Send-ClaudeMessage $session.Agent "work 30"
        Hold-For 10 -Reason "T58.4: the turn runs"
        $off = Test-KeptAwake "a turn, and the setting is off"
        Set-GuestSettings
        $on = Wait-Awake "the setting is on again" $true 15
        Set-Checks @(
            (New-Check "not listed while it is off" (-not $off) "listed"),
            (New-Check "listed again in the same turn" $on "not listed"))
    }

    Invoke-Step -Id "T58.5" -Title "Pictures for the finish check, dark and light" -Expect "the list with its tooltip, a narrow list, the tab, the setting, the question of Exit and the tray" -LimitSec 900 {
        $script:hand = @{ X = 600; Y = 400 }
        $own = Start-ToolProject "limit look"
        $script:stepProject = ""
        $job = Start-ToolSession $own "s58 look job"
        [void](Send-LimitLine $job.Agent "plan")
        $session = Start-ToolSession $own "s58 look limit"
        [void](Send-LimitLine $session.Agent "limit 90" " limit resets=")
        $checks = @()
        foreach ($mode in "dark", "light") {
            Set-GuestSettings @{ theme = @{ mode = $mode; light = "Material Lighter Contrast"; dark = "Material Oceanic Contrast" } }
            Set-GuestLightMode $(if ($mode -eq "light") { 1 } else { 0 })
            Show-GuestWindow -ProcessName $app.Process | Out-Null
            Show-SessionList
            Select-SessionRow "s58 look limit*"
            Wait-Settled "the $mode theme" 3
            $row = Get-ControlArea "s58 look limit*goes on when the usage limit resets*"
            Move-PointerByHand -X ($row.Right - 60) -Y ([int](($row.Top + $row.Bottom) / 2))
            Hold-For 2 -Reason "the tooltip of the clock opens"
            Add-GuidePicture "limit-1-list-$mode"
            Move-PointerByHand -X 600 -Y 400
            $before = @(Get-AppWindows).Count
            Send-Keys "ctrl+alt+shift+k"
            [void](Wait-Step "the settings window" 20 { @(Get-AppWindows).Count -gt $before })
            Wait-Settled "the settings" 4
            Add-GuidePicture "limit-2-setting-$mode"
            $setting = Invoke-NamedControl "Prevent Idle Sleep*" -NoClick -TimeoutSec 6
            if (@(Get-AppWindows).Count -gt $before -and -not (Invoke-NamedControl "Cancel" -TimeoutSec 5)) { Send-Keys "esc" }
            [void](Wait-Step "the settings are closed" 10 { @(Get-AppWindows).Count -le $before })
            Show-GuestWindow -ProcessName $app.Process | Out-Null
            Invoke-Palette "feather: quit"
            $question = Wait-Question "usage limit" 12
            Add-GuidePicture "limit-3-exit-$mode"
            if ($question.Asked) { Send-Answer "Cancel" }
            $closed = Close-AgentWindow
            Hold-For 8 -Reason "the notifications are gone from the middle of the picture"
            $names = Get-TrayWindowNames "limit-tray-$mode" "Stop s58 look limit*"
            Add-GuidePicture "limit-4-tray-$mode"
            Close-TrayWindow
            [void](Invoke-GuestCode -Code "`$env:ZED_EXPERIMENTAL_A11Y = '1'; Start-Process -FilePath '$($app.Target)\feathercode.exe' -ArgumentList '`"$own`"'")
            [void](Wait-Step "the window is back" 40 { @(Get-AppWindows).Count -ge 1 })
            Wait-Settled "the window again" 4
            $checks += @(
                (New-Check "${mode}: the setting is shown" $setting "not found"),
                (New-Check "${mode}: Exit names the pause" ($question.Asked -and $question.Text -match 'Goes on when the usage limit resets') $question.Text),
                (New-Check "${mode}: the window closed" $closed "it stayed"),
                (New-Check "${mode}: the tray names the pause" (@($names | Where-Object { $_ -like "*Goes on when the usage limit resets*" }).Count -ge 1) ($names -join " | ")))
        }
        Set-GuestLightMode 0
        Set-GuestSettings
        $script:openProject = ""
        Set-Checks $checks -Look "every 'limit-<number>-<part>-<mode>' against the look standards"
    }

    Invoke-Step -Id "T58.6" -Title "The time of a pause in a narrow list and at 200 percent" -Expect "the clock and its time stay whole beside a name that is cut" -LimitSec 400 {
        $own = Start-ToolProject "limit narrow"
        $script:stepProject = ""
        $session = Start-ToolSession $own "s58 narrow with a long name"
        [void](Send-LimitLine $session.Agent "limit 90" " limit resets=")
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-Maximized
        Show-SessionList
        $checks = @()
        foreach ($percent in 100, 200) {
            Set-Zoom $percent
            # Each zoom keeps what was dragged before.
            $wide = Get-ControlArea "s58 narrow*goes on when the usage limit resets*"
            Add-Picture "limit-zoom-$percent"
            # The edge of the dock is a few pixels beside the row.
            $edge = $wide.Right
            foreach ($beside in 2, 5, 8, 11) {
                Send-Drag -FromX ($edge + $beside) -FromY ($wide.Bottom + 40) -ToX ($edge - $percent) -ToY ($wide.Bottom + 40)
                Wait-Settled "the narrow list" 2
                $narrow = Get-ControlArea "s58 narrow*goes on when the usage limit resets*"
                if ($narrow.Right -lt $wide.Right - 10) { break }
            }
            Add-Picture "limit-narrow-$percent"
            $checks += New-Check "the list is narrower at $percent percent" ($narrow.Right -lt $wide.Right - 10) "right edge $($wide.Right), then $($narrow.Right)"
        }
        Set-Zoom 100
        Set-Checks $checks -Look "the clock with its whole time in 'limit-zoom-200', 'limit-narrow-100' and 'limit-narrow-200'"
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    $script:guestExtraPath = ""
    $log = Get-GuestText $script:claudeLog
    if ($log) { Set-Content (Join-Path $logs "claude-limit.log") $log -NoNewline }
    $numbers = @(Get-ClaudeProcesses | ForEach-Object { $_.Id }) -join ","
    if ($numbers) { [void](Invoke-GuestCode -Code "Stop-Process -Id $numbers -Force -ErrorAction SilentlyContinue" -InProcess) }
    [void](Invoke-GuestCode -Code "Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item '$keymap' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- T57, the code tools with real language servers
# The guest needs the internet, as for T45: rustup, Python and the servers are downloaded.
# T57.2 to T57.7 use the session of T57.1: choose them together with it.

# What a tool answered, read from its JSON. Nothing when it answered with a sentence.
function Get-ToolJson {
    param($Call)
    try { $Call.Answer.result.content[0].text | ConvertFrom-Json } catch { $null }
}

# One check of a file, again while a server still starts. The seconds are those of the calls.
function Get-Problems {
    param([int]$Agent, [string]$File, [int]$Wait = 300, [int]$Attempts = 3)
    $seconds = @()
    foreach ($attempt in 1..$Attempts) {
        $call = Invoke-CodeTool -Agent $Agent -Tool "get_file_problems" -Arguments @{ files = @($File); wait_seconds = $Wait } -Within ($Wait + 180)
        $seconds += $call.Seconds
        $entry = @((Get-ToolJson $call).files)[0]
        if ($entry.status -ne "not_ready") { break }
    }
    $problems = @($entry.problems | Where-Object { $_ })
    [pscustomobject]@{
        Status    = "$($entry.status)"
        Note      = "$($entry.note)"
        CheckedBy = @($entry.checked_by) -join ", "
        HasList   = $entry.PSObject.Properties.Name -contains "problems"
        Problems  = $problems
        Errors    = @($problems | Where-Object { $_.severity -eq "error" } | ForEach-Object { "$($_.line): $($_.message) [$($_.source) $($_.code)]" }) -join "; "
        Sources   = @($problems | ForEach-Object { $_.source } | Sort-Object -Unique) -join ", "
        Last      = $seconds[-1]
        Seconds   = $seconds -join " + "
        Text      = $call.Text
    }
}

# What a check was expected to give, with what it gave and how long it took.
function New-ProblemCheck {
    param([string]$Expected, [bool]$Ok, $Answer)
    New-Check $Expected $Ok "$($Answer.Status) after $($Answer.Seconds) s; errors: $($Answer.Errors); $($Answer.Note) $(if (-not $Answer.Status) { $Answer.Text })"
}

# An edit as another program makes it: the editor hears of it only from the disk.
function Set-OutsideFile {
    param([string]$Path, [string]$Text)
    $data = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($Text))
    [void](Invoke-GuestCode -Code "Set-Content -LiteralPath '$Path' -Value ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('$data'))) -NoNewline -Encoding Ascii" -InProcess)
}

# The processes whose name starts like this, as the language servers.
function Get-ServerCount {
    param([string]$Name = "rust-analyzer")
    $code = "`"count=`$(@(Get-CimInstance Win32_Process -Filter `"Name like '$Name%'`").Count)`""
    $said = Invoke-GuestCode -Code $code -InProcess
    if ($said -notmatch 'count=(\d+)') { throw "the guest did not count the processes: $said" }
    [int]$Matches[1]
}

# A project of its own in Git, made by -Script after the files.
function New-ServerProject {
    param([string]$Project, [System.Collections.IDictionary]$Files, [string]$Script = "")
    $script:stepProject = ""
    Stop-App
    $script:openProject = ""
    # A server that outlived a hard end would hold its folder and count as running.
    [void](Invoke-GuestCode -Code "Get-Process rust-analyzer* -ErrorAction SilentlyContinue | Stop-Process -Force" -InProcess)
    $fixture = Get-Fixture -Project $Project -GitFolder $script:guestGit -Files $Files `
        -Script "$Script`nInvoke-Git init -q -b main; Set-Identity; Invoke-Git add -A; Invoke-Git commit -q -m 'vm servers'"
    $made = Invoke-GuestCode -Code $fixture -TimeoutSec 200
    if ($made -notmatch 'fixture=ready') { throw "the project was not made: $made" }
    Start-Feather $Project
}

# Two crates of a workspace, of which a uses b. The file report.rs of a has a type error.
function Get-WorkspaceFiles {
    [ordered]@{
        "Cargo.toml"      = "[workspace]`nmembers = [`"a`", `"b`"]`nresolver = `"3`"`n"
        ".gitignore"      = "target/`n.claude/`n"
        "a/Cargo.toml"    = "[package]`nname = `"a`"`nversion = `"0.1.0`"`nedition = `"2024`"`n`n[dependencies]`nb = { path = `"../b`" }`n"
        "a/src/lib.rs"    = "mod report;`n`npub use report::describe;`n`npub fn grand_total(values: &[u32]) -> u32 {`n    b::sum_all(values)`n}`n"
        "a/src/report.rs" = "pub fn describe(values: &[u32]) -> String {`n    let total: String = b::sum_all(values);`n    total`n}`n"
        "b/Cargo.toml"    = "[package]`nname = `"b`"`nversion = `"0.1.0`"`nedition = `"2024`"`n"
        "b/src/lib.rs"    = "/// Adds up all values.`npub fn sum_all(values: &[u32]) -> u32 {`n    values.iter().sum()`n}`n"
    }
}

# The processes of a language server: those of -Filter whose command line is like -Like.
function Get-ServerIds {
    param([string]$Filter, [string]$Like = "*")
    $code = @'
"ids=$(@(Get-CimInstance Win32_Process -Filter "__FILTER__" | Where-Object { "$($_.CommandLine)" -like '__LIKE__' } | ForEach-Object { $_.ProcessId }) -join ',')"
'@.Replace('__FILTER__', $Filter).Replace('__LIKE__', $Like)
    $said = Invoke-GuestCode -Code $code -InProcess
    if ($said -notmatch 'ids=([\d,]*)') { throw "the guest did not list the server: $said" }
    @($Matches[1] -split ',' | Where-Object { $_ })
}

function Stop-ServerProcesses {
    param([string[]]$Ids)
    if (-not $Ids) { throw "there is no process of the server to end" }
    [void](Invoke-GuestCode -Code "Stop-Process -Id $($Ids -join ',') -Force -ErrorAction SilentlyContinue" -InProcess)
}

# Ends in the guest each process of the server that starts from now on, -After milliseconds old.
function Start-ServerKiller {
    param([string]$Filter, [string]$Like = "*", [Parameter(Mandatory)][int]$After)
    $code = @'
$old = @(__OLD__)
$end = (Get-Date).AddSeconds(300)
function Get-New { @(Get-CimInstance Win32_Process -Filter "__FILTER__" | Where-Object { "$($_.CommandLine)" -like '__LIKE__' -and $old -notcontains $_.ProcessId }) }
Set-Content C:\vmtest\killer-ready.txt 'ready'
while ((Get-Date) -lt $end -and -not (Test-Path C:\vmtest\killer-stop.txt)) {
    if (Get-New) {
        Start-Sleep -Milliseconds __AFTER__
        foreach ($process in (Get-New)) {
            Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue
            Add-Content C:\vmtest\killed.txt "$($process.ProcessId) at $((Get-Date).ToString('HH:mm:ss.f'))"
        }
    }
    Start-Sleep -Milliseconds 100
}
'@.Replace('__OLD__', ((Get-ServerIds $Filter $Like) -join ',')).Replace('__FILTER__', $Filter).Replace('__LIKE__', $Like).Replace('__AFTER__', "$After")
    Set-GuestFile "C:\vmtest\killer.ps1" $code
    [void](Invoke-GuestCode -Code "Remove-Item C:\vmtest\killed.txt, C:\vmtest\killer-ready.txt, C:\vmtest\killer-stop.txt -Force -ErrorAction SilentlyContinue; Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','C:\vmtest\killer.ps1'" -InProcess)
    [void](Wait-GuestFile "C:\vmtest\killer-ready.txt" 'ready' 30)
}

# What it has ended.
function Stop-ServerKiller {
    [void](Invoke-GuestCode -Code "Set-Content C:\vmtest\killer-stop.txt 'stop'" -InProcess)
    "$(Get-GuestText 'C:\vmtest\killed.txt')".Trim() -replace '\s*\r?\n', '; '
}

# The server ends between two calls, and again before the new one has confirmed.
function Test-ServerCrash {
    param([int]$Agent, [string]$File, [string]$Name, [string]$Filter, [string]$Like = "*", [int]$After)
    $note = { param($Which, $Answer) Add-CodeToolEvidence "$Name, $Which : $($Answer.Status) after $($Answer.Seconds) s; checked_by: $($Answer.CheckedBy); note: $($Answer.Note) $(if (-not $Answer.Status) { $Answer.Text })" }
    $open = Get-Problems -Agent $Agent -File $File -Wait 900
    & $note "before" $open
    $old = @(Get-ServerIds $Filter $Like)
    Stop-ServerProcesses $old
    $second = Get-Problems -Agent $Agent -File $File -Wait 900 -Attempts 1
    & $note "after it was ended" $second
    $new = @(Get-ServerIds $Filter $Like)
    Start-ServerKiller -Filter $Filter -Like $Like -After $After
    Stop-ServerProcesses $new
    $third = Get-Problems -Agent $Agent -File $File -Wait 600 -Attempts 1
    $killed = Stop-ServerKiller
    & $note "ended again before it confirmed (killed: $killed)" $third
    $fourth = Get-Problems -Agent $Agent -File $File -Wait 60 -Attempts 1
    & $note "the call after that" $fourth
    $left = @(Get-ServerIds $Filter $Like)
    Add-CodeToolEvidence "$Name processes: $($old -join ',') then $($new -join ',') then $($left -join ',')"
    @(
        (New-ProblemCheck "$Name ended between two calls: the next is checked again" ($open.Status -eq "checked" -and $second.Status -eq "checked") $second),
        (New-Check "by a new process" ($new.Count -and -not @($new | Where-Object { $old -contains $_ }).Count) "$($old -join ',') then $($new -join ',')"),
        (New-ProblemCheck "ended before it confirmed: the note says so and what to do" ($killed -and $third.Status -ne "checked" -and $third.Note -match 'has ended again' -and $third.Note -match 'Restart All Servers') $third),
        (New-ProblemCheck "the call after that says the same, and starts none" ($fourth.Note -match 'has ended again' -and -not $left.Count) $fourth))
}

function Invoke-ServerToolsGroup {
    $rust = "$guestHome\Documents\Feather t57 rs"
    $typeScript = "$guestHome\Documents\Feather t57 ts"
    $python = "$guestHome\Documents\Feather t57 py"
    $report = "$rust\a\src\report.rs"
    $library = "$rust\b\src\lib.rs"
    $worktree = "$rust\.claude\worktrees\other"
    $pythonHome = "$guestHome\AppData\Local\Programs\Python\Python314"
    $cargo = "$guestHome\.cargo\bin"
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $lockFile = "& '$cargo\cargo.exe' generate-lockfile --offline -q; if (`$LASTEXITCODE) { throw 'cargo made no lock file' }"
    $clean = "pub fn describe(values: &[u32]) -> String {`n    format!(`"total {}`", b::sum_all(values))`n}`n"
    $script:t57 = $null
    $script:toolEvidence = [System.Collections.Generic.List[string]]::new()
    $script:toolCalls = "t57-calls.log"
    $expected = $app.ExpectedErrors
    # A server that is not there yet is logged as an error before it is downloaded, and the editor
    # logs a worktree that appears inside a project before its scan has listed it. The guest lacks the
    # Visual C++ Redistributable, without which the server of npm versions does not start.
    $app.ExpectedErrors += 'missing executable in directory', 'no cached binary', 'working directory `\.claude\\worktrees\\other` not indexed', 'package\.json shows no versions'
    Start-PackageGroup -Minutes 100

    Invoke-Step -Id "T57.0" -Title "rustup with rust-analyzer and rustfmt, the made-up claude and the tray" -Expect "the components are installed" -LimitSec 900 -Setup {
        $script:toolEvidence.Clear()
        Install-GuestRust
        $code = @'
& "$env:USERPROFILE\.cargo\bin\rustup.exe" component add rust-analyzer rustfmt rust-src
if ($LASTEXITCODE) { throw 'rustup did not add the components' }
"version=$(& "$env:USERPROFILE\.cargo\bin\rust-analyzer.exe" --version)"
$global:LASTEXITCODE = 0
'@
        $said = Invoke-GuestCode -Code $code -TimeoutSec 500
        Install-MadeUpClaude
        $script:guestExtraPath = "$($script:claudeFolder);$cargo"
        Set-GuestFile $keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        Set-GuestSettings @{ enable_language_server = $true }
        Restart-GuestTray
        Set-Check ($said -match 'version=rust-analyzer') $said.Trim()
    }

    Invoke-Step -Id "T57.1" -Title "Rust: a file with a type error, never opened in the editor" -Expect "checked, with the error" -LimitSec 2400 {
        $script:toolEvidence.Clear()
        New-ServerProject $rust (Get-WorkspaceFiles) $lockFile
        $script:t57 = Start-ToolSession $rust "s57 rust"
        $first = Get-Problems -Agent $script:t57.Agent -File $report -Wait 900
        Add-Picture "rust-first-check"
        Set-Checks @(New-ProblemCheck "checked with 'mismatched types'" ($first.Status -eq "checked" -and $first.Errors -match 'mismatched types') $first) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.2" -Title "Rust: edits from outside, clean and with a new error" -Expect "each call is about the text that is on the disk now" -LimitSec 900 {
        $script:toolEvidence.Clear()
        $agent = $script:t57.Agent
        Set-OutsideFile $report $clean
        $fixed = Get-Problems -Agent $agent -File $report
        Set-OutsideFile $report "pub fn describe(values: &[u32]) -> String {`n    format!(`"total {} {}`", b::sum_all(values), nonsense)`n}`n"
        $broken = Get-Problems -Agent $agent -File $report
        Set-Checks @(
            (New-ProblemCheck "clean: checked with an empty list" ($fixed.Status -eq "checked" -and $fixed.HasList -and -not $fixed.Problems.Count) $fixed),
            (New-ProblemCheck "the new error at once" ($broken.Status -eq "checked" -and $broken.Errors -match 'nonsense') $broken)) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.3" -Title "Rust: a borrow error, which only cargo finds" -Expect "checked, with the error of rustc" -LimitSec 600 {
        $script:toolEvidence.Clear()
        Set-OutsideFile $report "pub fn describe(values: &[u32]) -> String {`n    let mut all = values.to_vec();`n    let first = &all[0];`n    all.push(1);`n    format!(`"total {} {}`", b::sum_all(&all), first)`n}`n"
        $borrow = Get-Problems -Agent $script:t57.Agent -File $report
        Set-Checks @(New-ProblemCheck "checked with E0502" ($borrow.Status -eq "checked" -and ($borrow.Errors -match 'E0502|cannot borrow')) $borrow) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.4" -Title "Rust: a broken dependency, and a file that no mod line names" -Expect "incomplete, with the reason" -LimitSec 900 {
        $script:toolEvidence.Clear()
        $agent = $script:t57.Agent
        Set-OutsideFile $report $clean
        Set-OutsideFile $library "/// Adds up all values.`npub fn sum_all(values: &[u32]) -> u32 {`n    values.len()`n}`n"
        $blocked = Get-Problems -Agent $agent -File $report
        Set-OutsideFile $library (Get-WorkspaceFiles)["b/src/lib.rs"]
        Set-OutsideFile "$rust\a\src\stray.rs" "pub fn stray() {}`n"
        $stray = Get-Problems -Agent $agent -File "$rust\a\src\stray.rs"
        Remove-GuestFile "$rust\a\src\stray.rs"
        Set-Checks @(
            (New-ProblemCheck "incomplete, and the note names the file of b" ($blocked.Status -eq "incomplete" -and $blocked.Note -match 'b[\\/]src[\\/]lib\.rs') $blocked),
            (New-ProblemCheck "incomplete for a file without a mod line" ($stray.Status -eq "incomplete" -and $stray.Note -match 'no module or crate') $stray)) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.5" -Title "Rust: reformat_file and rename_refactoring over both crates" -Expect "formatted as rustfmt does; renamed in a and b, and cargo check passes" -LimitSec 900 {
        $script:toolEvidence.Clear()
        $agent = $script:t57.Agent
        Set-OutsideFile $report "pub fn   describe( values:&[u32] )->String{format!(`"total {}`",b::sum_all( values ))}`n"
        $formatted = Invoke-CodeTool -Agent $agent -Tool "reformat_file" -Arguments @{ files = @($report) } -Within 300
        $said = Invoke-GuestCode -Code "& '$cargo\rustfmt.exe' --check --edition 2024 '$report' | Out-Null; `"rustfmt=`$LASTEXITCODE`"; `$global:LASTEXITCODE = 0"
        $renamed = Invoke-CodeTool -Agent $agent -Tool "rename_refactoring" -Arguments @{ file = $library; line = 2; symbol = "sum_all"; new_name = "sum_values" } -Within 300
        $changed = @((Get-ToolJson $renamed).changed_files | ForEach-Object { $_.file })
        $text = (Get-GuestText $library) + (Get-GuestText "$rust\a\src\lib.rs") + (Get-GuestText $report)
        $check = Invoke-GuestCode -Code "Set-Location -LiteralPath '$rust'`n& '$cargo\cargo.exe' check -q 2>&1`n`"cargo=`$LASTEXITCODE`"`n`$global:LASTEXITCODE = 0" -TimeoutSec 400
        Add-CodeToolEvidence "rustfmt --check: $($said.Trim())`ncargo check: $check"
        Set-Checks @(
            (New-Check "formatted, and rustfmt agrees" ($formatted.Text -match '"formatted"' -and $said -match 'rustfmt=0') "$($formatted.Seconds) s: $($formatted.Text) $said"),
            (New-Check "three files changed, in a and in b" ($changed.Count -eq 3 -and @($changed -match 'b[\\/]src').Count -eq 1) "$($renamed.Seconds) s: $($renamed.Text)"),
            (New-Check "no old name left" ($text -notmatch '\bsum_all\b' -and [regex]::Matches($text, '\bsum_values\b').Count -ge 3) $text),
            (New-Check "cargo check passes" ($check -match 'cargo=0') $check)) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.6" -Title "Rust: search_symbol and get_symbol_info" -Expect "the function in b, with its documentation" -LimitSec 600 {
        $script:toolEvidence.Clear()
        $agent = $script:t57.Agent
        $file = "$rust\a\src\lib.rs"
        $found = Invoke-CodeTool -Agent $agent -Tool "search_symbol" -Arguments @{ query = "sum_values#"; file = $file } -Within 300
        $symbol = @((Get-ToolJson $found).symbols | Where-Object { $_.name -eq "sum_values" })[0]
        $info = Invoke-CodeTool -Agent $agent -Tool "get_symbol_info" -Arguments @{ file = $file; line = 6; symbol = "sum_values" } -Within 300
        $answer = Get-ToolJson $info
        Set-Checks @(
            (New-Check "search_symbol finds it in b" ($symbol.path -match 'b[\\/]src[\\/]lib\.rs') "$($found.Seconds) s: $($found.Text)"),
            (New-Check "its definition in b and its documentation" (@($answer.definitions)[0].path -match 'b[\\/]src[\\/]lib\.rs' -and $answer.documentation -match 'Adds up all values') "$($info.Seconds) s: $($info.Text)")) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.7" -Title "Rust: a worktree that Feather has not opened, and its removal" -Expect "it answers from its own files; git worktree remove does what the guide says" -LimitSec 2400 {
        $script:toolEvidence.Clear()
        $agent = $script:t57.Agent
        [void](Get-GuestGit $rust "worktree add -q -b vm/other .claude/worktrees/other")
        Set-OutsideFile "$worktree\a\src\report.rs" "pub fn describe(values: &[u32]) -> String {`n    format!(`"total {}`", b::sum_all(values) + only_in_the_worktree)`n}`n"
        $own = Get-Problems -Agent $agent -File "$worktree\a\src\report.rs" -Wait 900
        $main = Get-Problems -Agent $agent -File $report
        $before = Get-ServerCount
        Show-SessionList
        Add-Picture "worktree-not-listed"
        $code = @'
$env:Path = '__GIT__;' + $env:Path
Set-Location -LiteralPath '__PROJECT__'
# Clean, so that Git removes it without force.
git -C '.claude/worktrees/other' checkout -q -- .
$said = git worktree remove '.claude/worktrees/other' 2>&1 | Out-String
"remove=$LASTEXITCODE"
"said=$($said -replace '\s+', ' ')"
Start-Sleep -Seconds 10
$folder = '__WORKTREE__'
"there=$(Test-Path -LiteralPath $folder)"
"files=$(@(Get-ChildItem -LiteralPath $folder -Recurse -Force -File -ErrorAction SilentlyContinue).Count)"
if (Test-Path -LiteralPath $folder) { try { Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction Stop; 'deleted=True' } catch { "deleted=False $($_.Exception.Message)" } }
"listed=$([bool]((git worktree list) -match 'worktrees/other'))"
$global:LASTEXITCODE = 0
'@.Replace('__GIT__', $script:guestGit).Replace('__PROJECT__', $rust).Replace('__WORKTREE__', $worktree)
        $removed = Invoke-GuestCode -Code $code -TimeoutSec 120
        $after = Get-ServerCount
        Add-CodeToolEvidence "git worktree remove: $removed`nrust-analyzer processes: $before before, $after after"
        Set-Checks @(
            (New-ProblemCheck "the worktree answers from its own file" ($own.Status -eq "checked" -and $own.Errors -match 'only_in_the_worktree') $own),
            (New-ProblemCheck "the checkout does not have that error" ($main.Status -eq "checked" -and $main.Errors -notmatch 'only_in_the_worktree') $main),
            (New-Check "removed, or an empty folder that can be deleted then" ($removed -match 'remove=0' -or ($removed -match 'files=0' -and $removed -match 'deleted=True')) $removed),
            (New-Check "Git no longer lists it" ($removed -match 'listed=False') $removed),
            (New-Check "its language server is gone" ($after -lt $before) "$before before, $after after")) `
            -Look "no project for the worktree in 'worktree-not-listed'" -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.12" -Title "Rust: the language server ends between two calls, then before it has confirmed" -Expect "started again by itself; then the note says that it ended and what to do" -LimitSec 2400 {
        $script:toolEvidence.Clear()
        $checks = Test-ServerCrash -Agent $script:t57.Agent -File $report -Name "rust-analyzer" -Filter "Name like 'rust-analyzer%'" -After 3000
        Set-Checks $checks -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.8" -Title "TypeScript (vtsls): the servers stay over files of other languages; edits from outside, two files, rename" -Expect "each checked without the whole wait, by the same vtsls; no server stopped; renamed in both" -LimitSec 2400 {
        $script:toolEvidence.Clear()
        $main = "$typeScript\src\main.ts"
        $shapes = "$typeScript\src\shapes.ts"
        $wrongFile = "$typeScript\src\wrong.ts"
        $good = "import { totalArea } from `"./shapes`";`n`nconsole.log(totalArea([1, 2]));`n"
        New-ServerProject $typeScript ([ordered]@{
                "package.json"  = "{`n  `"name`": `"shapes`",`n  `"version`": `"1.0.0`",`n  `"private`": true`n}`n"
                "tsconfig.json" = "{`n  `"compilerOptions`": { `"strict`": true, `"target`": `"es2022`", `"module`": `"es2022`", `"moduleResolution`": `"bundler`" },`n  `"include`": [`"src`"]`n}`n"
                "src/shapes.ts" = "export function totalArea(sides: number[]): number {`n  return sides.reduce((sum, side) => sum + side * side, 0);`n}`n"
                "src/main.ts"   = $good
                "src/wrong.ts"  = "export const label: string = 3;`n"
                "src/style.css" = "body {`n  margin: 0;`n}`n"
            })
        $agent = (Start-ToolSession $typeScript "s57 ts").Agent
        $script:t57TypeScript = $agent
        $vtsls = @'
"ids=$(@(Get-CimInstance Win32_Process -Filter "Name = 'node.exe'" | Where-Object { $_.CommandLine -like '*language-server*bin*vtsls.js*' } | ForEach-Object { $_.ProcessId }) -join ',')"
'@
        $note = { param($Name, $Answer) Add-CodeToolEvidence "$Name : $($Answer.Status) after $($Answer.Seconds) s; checked_by: $($Answer.CheckedBy); errors: $($Answer.Errors); note: $($Answer.Note)" }
        # The first call also downloads Node and the servers, which takes about a minute. A clean file
        # that waits to the end of these limits is what the step looks for.
        $first = Get-Problems -Agent $agent -File $main -Wait 240
        & $note "main.ts, clean" $first
        $serversBefore = (Invoke-GuestCode -Code $vtsls -InProcess).Trim()
        $appLog = "$guestHome\AppData\Local\FeatherCode\logs\FeatherCode.log"
        $stopsBefore = [regex]::Matches("$(Get-GuestText $appLog)", 'stopping language server [\w-]+').Count
        $package = Get-Problems -Agent $agent -File "$typeScript\package.json" -Wait 120
        & $note "package.json" $package
        $style = Get-Problems -Agent $agent -File "$typeScript\src\style.css" -Wait 120
        & $note "style.css" $style
        $back = Get-Problems -Agent $agent -File $main -Wait 90
        & $note "main.ts again" $back
        $stopped = @([regex]::Matches("$(Get-GuestText $appLog)", 'stopping language server [\w-]+') | Select-Object -Skip $stopsBefore | ForEach-Object { $_.Value })
        $serversBetween = (Invoke-GuestCode -Code $vtsls -InProcess).Trim()
        Add-CodeToolEvidence "stopped between the two checks of main.ts: $($stopped.Count) $($stopped -join ', '); vtsls $serversBefore then $serversBetween"
        $second = Get-Problems -Agent $agent -File $wrongFile -Wait 90
        & $note "wrong.ts, with a type error" $second
        Set-OutsideFile $main "$($good)const wrong: number = `"text`";`nconsole.log(wrong);`n"
        $broken = Get-Problems -Agent $agent -File $main -Wait 90
        & $note "main.ts, broken from outside" $broken
        Set-OutsideFile $main $good
        $again = Get-Problems -Agent $agent -File $main -Wait 90
        & $note "main.ts, mended from outside" $again
        $both = Invoke-CodeTool -Agent $agent -Tool "get_file_problems" -Arguments @{ files = @($main, $wrongFile); wait_seconds = 90 } -Within 270
        Add-CodeToolEvidence "both in one call: $($both.Seconds) s: $($both.Text)"
        $entries = @((Get-ToolJson $both).files)
        $renamed = Invoke-CodeTool -Agent $agent -Tool "rename_refactoring" -Arguments @{ file = $shapes; line = 1; symbol = "totalArea"; new_name = "sumOfAreas" } -Within 300
        $text = (Get-GuestText $shapes) + (Get-GuestText $main)
        $last = Get-Problems -Agent $agent -File $main -Wait 90
        & $note "main.ts after the rename" $last
        $serversAfter = (Invoke-GuestCode -Code $vtsls -InProcess).Trim()
        Add-CodeToolEvidence "vtsls processes: $serversBefore before, $serversAfter at the end; rename $($renamed.Seconds) s"
        Set-Checks @(
            (New-ProblemCheck "clean: checked with [] by vtsls and eslint, the note names Tailwind" ($first.Status -eq "checked" -and $first.HasList -and -not $first.Problems.Count -and $first.CheckedBy -match 'vtsls' -and $first.CheckedBy -match '(?i)eslint' -and $first.Note -match '(?i)tailwind' -and $first.Last -lt 230) $first),
            (New-ProblemCheck "the type error of the second file, within 80 s" ($second.Status -eq "checked" -and $second.Errors -match 'not assignable' -and $second.Last -lt 80) $second),
            (New-ProblemCheck "the type error of an edit from outside" ($broken.Status -eq "checked" -and $broken.Errors -match 'not assignable' -and $broken.Last -lt 80) $broken),
            (New-ProblemCheck "clean again after the next edit" ($again.Status -eq "checked" -and -not $again.Problems.Count -and $again.Last -lt 80) $again),
            (New-Check "both files in one call, each with its own answer" ($entries.Count -eq 2 -and @($entries | Where-Object { $_.status -eq "checked" }).Count -eq 2 -and -not @($entries[0].problems | Where-Object { $_ }).Count -and @($entries[1].problems | Where-Object { $_.message -match 'not assignable' }).Count) "$($both.Seconds) s: $($both.Text)"),
            (New-ProblemCheck "package.json checked, and the note names package-version-server with its reason" ($package.Status -eq "checked" -and -not $package.Errors -and $package.Note -match 'package-version-server could not start' -and $package.Note -match 'Visual C\+\+') $package),
            (New-ProblemCheck "style.css checked, the note names Tailwind" ($style.Status -eq "checked" -and -not $style.Errors -and $style.Note -match '(?i)tailwind') $style),
            (New-ProblemCheck "main.ts again within seconds" ($back.Status -eq "checked" -and -not $back.Problems.Count -and $back.Last -lt 10) $back),
            (New-Check "no server stopped in between, and the same vtsls" (-not $stopped.Count -and $serversBetween -eq $serversBefore) "$($stopped -join ', ') ; $serversBefore then $serversBetween"),
            (New-Check "renamed in both files" ($text -notmatch 'totalArea' -and [regex]::Matches($text, 'sumOfAreas').Count -ge 3) "$($renamed.Seconds) s: $($renamed.Text) $text"),
            (New-ProblemCheck "clean after the rename" ($last.Status -eq "checked" -and -not $last.Problems.Count) $last),
            (New-Check "the same one vtsls at the end" ($serversBefore -match '^ids=\d+$' -and $serversBefore -eq $serversAfter) "$serversBefore, then $serversAfter")) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.13" -Title "TypeScript: vtsls ends between two calls, then before it has confirmed" -Expect "started again by itself; then the note says that it ended and what to do" -LimitSec 1500 {
        $script:toolEvidence.Clear()
        $checks = Test-ServerCrash -Agent $script:t57TypeScript -File "$typeScript\src\main.ts" -Name "vtsls" -Filter "Name = 'node.exe'" -Like '*language-server*bin*vtsls.js*' -After 1200
        Set-Checks $checks -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.14" -Title "A project that uses Tailwind: two classes that contradict each other, clean files, a broken entry file" -Expect "checked with Tailwind in seconds; without it after about 10 s while the entry file has an error, and with it again" -LimitSec 1800 {
        $script:toolEvidence.Clear()
        # Node comes with the first server that needs it, and npm with Node.
        New-ServerProject "$guestHome\Documents\Feather t57 node" ([ordered]@{ "main.ts" = "export const one = 1;`n" })
        $warm = Get-Problems -Agent (Start-ToolSession "$guestHome\Documents\Feather t57 node" "s57 node").Agent -File "$guestHome\Documents\Feather t57 node\main.ts" -Wait 600
        Add-CodeToolEvidence "warm-up: $($warm.Status) after $($warm.Seconds) s"
        $tailwind = "$guestHome\Documents\Feather t57 tw"
        $entry = "@import `"tailwindcss`";`n"
        New-ServerProject $tailwind ([ordered]@{
                "package.json"  = "{`n  `"name`": `"cards`",`n  `"version`": `"1.0.0`",`n  `"private`": true,`n  `"devDependencies`": { `"tailwindcss`": `"^4`" }`n}`n"
                "tsconfig.json" = "{`n  `"compilerOptions`": { `"strict`": true, `"target`": `"es2022`", `"module`": `"es2022`", `"moduleResolution`": `"bundler`" },`n  `"include`": [`"src`"]`n}`n"
                ".gitignore"    = "node_modules/`n"
                "src/app.css"   = $entry
                "src/card.css"  = ".card {`n  @apply flex block;`n}`n"
                "src/box.css"   = ".box {`n  margin: 0;`n}`n"
                "src/clean.ts"  = "export const answer: number = 42;`n"
            })
        $code = @'
$node = (Get-ChildItem '__HOME__\AppData\Local\FeatherCode\node' -Directory -Filter 'node-v*' | Select-Object -First 1).FullName
Set-Location -LiteralPath '__PROJECT__'
$env:Path = "$node;" + $env:Path
$ErrorActionPreference = 'Continue'
$said = & "$node\node.exe" "$node\node_modules\npm\bin\npm-cli.js" install --no-audit --no-fund 2>&1 | Out-String
"npm=$LASTEXITCODE"
"installed=$((Get-Content -Raw 'node_modules\tailwindcss\package.json' -ErrorAction SilentlyContinue | ConvertFrom-Json).version)"
$global:LASTEXITCODE = 0
'@.Replace('__HOME__', $guestHome).Replace('__PROJECT__', $tailwind)
        $installed = (Invoke-GuestCode -Code $code -TimeoutSec 400).Trim()
        Add-CodeToolEvidence "npm install: $installed"
        $agent = (Start-ToolSession $tailwind "s57 tw").Agent
        $check = {
            param([string]$Label, [string[]]$Names)
            $files = @($Names | ForEach-Object { "$tailwind\src\$_" })
            $call = Invoke-CodeTool -Agent $agent -Tool "get_file_problems" -Arguments @{ files = $files; wait_seconds = 120 } -Within 320
            Add-CodeToolEvidence "$Label after $($call.Seconds) s: $($call.Text)"
            [pscustomobject]@{ Seconds = $call.Seconds; Text = $call.Text; Files = @((Get-ToolJson $call).files) }
        }
        $isFull = { param($File) $File.status -eq "checked" -and @($File.checked_by) -contains "tailwindcss-language-server" }
        $warnings = { param($File) @($File.problems | Where-Object { $_.severity -eq "warning" -and $_.source -match 'tailwind' }).Count }
        $card = & $check "card.css" "card.css"
        $typed = & $check "clean.ts" "clean.ts"
        $box = & $check "box.css" "box.css"
        $all = & $check "all three" "card.css", "clean.ts", "box.css"
        Set-OutsideFile "$tailwind\src\app.css" "$entry`n.wrong {`n  @apply no-such-utility;`n}`n"
        $without = & $check "clean.ts, the entry file has an error" "clean.ts"
        Set-OutsideFile "$tailwind\src\app.css" $entry
        $again = & $check "clean.ts, the entry file is mended" "clean.ts"
        $cardAgain = & $check "card.css, the entry file is mended" "card.css"
        Set-Checks @(
            (New-Check "tailwindcss is installed by the guest's npm" ($installed -match 'installed=4') $installed),
            (New-Check "card.css: checked with Tailwind, its two warnings, without the full wait" ((& $isFull $card.Files[0]) -and (& $warnings $card.Files[0]) -eq 2 -and $card.Seconds -lt 100) "$($card.Seconds) s: $($card.Text)"),
            (New-Check "clean.ts: checked with Tailwind in a few seconds" ((& $isFull $typed.Files[0]) -and -not @($typed.Files[0].problems | Where-Object { $_ }).Count -and $typed.Seconds -lt 10) "$($typed.Seconds) s: $($typed.Text)"),
            (New-Check "box.css: checked with Tailwind in a few seconds" ((& $isFull $box.Files[0]) -and -not @($box.Files[0].problems | Where-Object { $_ }).Count -and $box.Seconds -lt 10) "$($box.Seconds) s: $($box.Text)"),
            (New-Check "all three in one call, each with its answer" ($all.Files.Count -eq 3 -and @($all.Files | Where-Object { & $isFull $_ }).Count -eq 3 -and (& $warnings $all.Files[0]) -eq 2) "$($all.Seconds) s: $($all.Text)"),
            (New-Check "entry file with an error: clean.ts checked by the others after about 10 s, the note says what can be missing" ($without.Files[0].status -eq "checked" -and @($without.Files[0].checked_by) -notcontains "tailwindcss-language-server" -and $without.Files[0].note -match 'can be missing' -and $without.Seconds -lt 45) "$($without.Seconds) s: $($without.Text)"),
            (New-Check "entry file mended: Tailwind confirms clean.ts again" (& $isFull $again.Files[0]) "$($again.Seconds) s: $($again.Text)"),
            (New-Check "and card.css with its two warnings" ((& $isFull $cardAgain.Files[0]) -and (& $warnings $cardAgain.Files[0]) -eq 2) "$($cardAgain.Seconds) s: $($cardAgain.Text)")) -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.9" -Title "Python in the guest" -Expect "python.org's installer runs without questions" -LimitSec 600 {
        $said = Install-GuestPython
        Set-Check ($said -match 'exit=0') $said.Trim()
    }

    Invoke-Step -Id "T57.10" -Title "Python (basedpyright and ruff): a clean file and one with errors" -Expect "both servers confirm; the errors of the second" -LimitSec 1800 {
        $script:toolEvidence.Clear()
        $script:guestExtraPath = "$($script:claudeFolder);$pythonHome;$pythonHome\Scripts"
        New-ServerProject $python ([ordered]@{
                "clean.py" = "`"`"`"Doubles a number.`"`"`"`n`n`ndef double(value: int) -> int:`n    `"`"`"Twice the value.`"`"`"`n    return value * 2`n`n`nprint(double(2))`n"
                "wrong.py" = "import os`n`n`ndef double(value: int) -> int:`n    return value * 2`n`n`nprint(double(`"two`") + missing_name)`n"
            })
        $agent = (Start-ToolSession $python "s57 py").Agent
        $good = Get-Problems -Agent $agent -File "$python\clean.py" -Wait 600
        $bad = Get-Problems -Agent $agent -File "$python\wrong.py" -Wait 600
        Set-Checks @(
            (New-ProblemCheck "clean: checked by basedpyright and ruff, no error" ($good.Status -eq "checked" -and $good.CheckedBy -match 'basedpyright' -and $good.CheckedBy -match '(?i)ruff' -and -not $good.Errors) $good),
            (New-ProblemCheck "the undefined name and both sources" ($bad.Status -eq "checked" -and $bad.Errors -match 'missing_name' -and $bad.Sources -match '(?i)pyright' -and $bad.Sources -match '(?i)ruff') $bad)) `
            -Output ($script:toolEvidence -join "`n")
    }

    Invoke-Step -Id "T57.11" -Title "Rust after the window of a kept session is closed" -Expect "still checked; the language server ends about 10 minutes after the last call" -LimitSec 2700 {
        $script:toolEvidence.Clear()
        $script:guestExtraPath = "$($script:claudeFolder);$cargo"
        $files = Get-WorkspaceFiles
        $files["a/src/report.rs"] = $clean
        New-ServerProject $rust $files $lockFile
        $agent = (Start-ToolSession $rust "s57 closed").Agent
        $open = Get-Problems -Agent $agent -File $report -Wait 900
        $kept = Invoke-CodeTool -Agent $agent -Tool "keep_session_running" -Arguments @{ reason = "waits for the vm language server"; minutes = 45 }
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        $closed = Close-AgentWindow
        Hold-For 90 -Reason "T57.11: past the quiet minute, with the window closed"
        $asleep = Get-ServerCount
        $after = Get-Problems -Agent $agent -File $report -Wait 900
        $clock = [System.Diagnostics.Stopwatch]::StartNew()
        $awake = Get-ServerCount
        # The ten minutes are Feather's own, whatever -Pace says.
        do {
            Start-Sleep -Seconds 20
            $count = Get-ServerCount
        } while ($count -and $clock.Elapsed.TotalSeconds -lt 900)
        $seconds = [int]$clock.Elapsed.TotalSeconds
        Add-CodeToolEvidence "rust-analyzer processes: $asleep with the window closed, $awake after the call, $count after $seconds s"
        Set-Checks @(
            (New-ProblemCheck "checked with the window open" ($open.Status -eq "checked") $open),
            (New-Check "kept, and the window closed" ($kept.Answered -and -not $kept.Refused -and $closed) "$($kept.Text)"),
            (New-Check "the language server ended with the window" ($asleep -eq 0) "$asleep processes"),
            (New-ProblemCheck "still checked with the window closed" ($after.Status -eq "checked" -and $awake -gt 0) $after),
            (New-Check "gone about 10 minutes after the last call (9 to 13)" ($count -eq 0 -and $seconds -ge 540 -and $seconds -le 780) "$count processes after $seconds s")) -Output ($script:toolEvidence -join "`n")
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    $script:guestExtraPath = ""
    $app.ExpectedErrors = $expected
    $numbers = @(Get-ClaudeProcesses | ForEach-Object { $_.Id }) -join ","
    if ($numbers) { [void](Invoke-GuestCode -Code "Stop-Process -Id $numbers -Force -ErrorAction SilentlyContinue" -InProcess) }
    [void](Invoke-GuestCode -Code "Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item '$keymap' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- T59, one entry in the Start menu, and the icon that comes back

# The names of every entry of Feather in the Start menu, of the user and of the computer.
function Get-StartEntries {
    $code = @'
foreach ($menu in [Environment]::GetFolderPath('Programs'), [Environment]::GetFolderPath('CommonPrograms')) {
    Get-ChildItem $menu -Recurse -Filter 'Feather*.lnk' -ErrorAction SilentlyContinue | ForEach-Object { "entry=$($_.BaseName)" }
}
'listed'
'@
    $said = Invoke-GuestCode -Code $code -InProcess
    if ($said -notmatch '(?m)^listed') { throw "the guest did not list the Start menu: $said" }
    @([regex]::Matches($said, '(?m)^entry=(.*?)\s*$') | ForEach-Object { $_.Groups[1].Value } | Sort-Object)
}

function New-OneEntryCheck {
    param([string]$When)
    $entries = @(Get-StartEntries)
    New-Check "only the entry 'Feather' $When" ($entries.Count -eq 1 -and $entries[0] -ceq "Feather") "entries: $($entries -join ', ')"
}

function Stop-GuestTray {
    [void](Invoke-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit" -TimeoutSec 20)
    if (@(Get-TrayProcesses).Count) { throw "the tray program did not end" }
}

# "Start with Windows" of the tray's settings.
function Set-TrayLoginStart {
    param([bool]$On)
    $key = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    $code = if ($On) { "Set-ItemProperty '$key' FeatherCodeTray '`"$($app.Target)\tools\feathercode-tray.exe`"'" }
    else { "Remove-ItemProperty '$key' FeatherCodeTray -ErrorAction SilentlyContinue" }
    [void](Invoke-GuestCode -Code $code -InProcess)
}

function Test-TrayLoginStart {
    (Invoke-GuestCode -Code "`"on=`$([bool](Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -ErrorAction SilentlyContinue).FeatherCodeTray)`"" -InProcess) -match "on=True"
}

# What the update helper leaves for the next sign-in.
function Get-SignInCommand {
    $code = @'
$values = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce' -ErrorAction SilentlyContinue
"command=$($values.'!FeatherCodeUpdate')"
'@
    $said = Invoke-GuestCode -Code $code -InProcess
    if ($said -notmatch '(?m)^command=(.*?)\s*$') { throw "the guest did not read the registry: $said" }
    $Matches[1]
}

# The icon runs, without its window, and the app has kept the front.
function Get-IconChecks {
    $tray = @(Get-TrayProcesses)
    $front = Get-ForegroundName
    @((New-Check "one tray process, without its window" ($tray.Count -eq 1 -and -not $tray[0].Popup) "$($tray.Count) processes, with a window: $(@($tray | Where-Object { $_.Popup }).Count)"),
        (New-Check "Feather in front" ($front -eq "feathercode") $front))
}

# The app on the project with the icon beside the clock.
function Start-WithIcon {
    param([string]$Project)
    Set-TrayLoginStart $true
    Start-Feather $Project
    if (-not (Wait-Step "the tray program" 20 { @(Get-TrayProcesses).Count })) { throw "Feather brought no icon" }
}

function Invoke-OneEntryGroup {
    $project = "$guestHome\Documents\Feather t59"
    $oldSetup = "$guestHome\Downloads\FeatherCode-before.exe"
    Start-PackageGroup -Minutes 35

    Invoke-Step -Id "T59.0" -Title "A project, and the installer of the version before" -Expect "the installer is given with -UpdateFrom" -LimitSec 150 -Setup {
        [void](Invoke-GuestCode -Code "New-Item -ItemType Directory -Force '$project' | Out-Null; [IO.File]::WriteAllText('$project\notes.txt', 'notes')")
        Set-GuestSettings
        if ($UpdateFrom) {
            New-Item -ItemType Directory -Force (Join-Path $logs "before") | Out-Null
            $copy = Join-Path $logs "before\FeatherCode-before.exe"
            Copy-Item -LiteralPath $UpdateFrom -Destination $copy -Force
            Copy-ToGuest -Path $copy -GuestDirectory "$guestHome\Downloads"
            Remove-Item -LiteralPath $copy -Force
        }
        Set-Check $true "version before: $(if ($UpdateFrom) { (Get-Item $UpdateFrom).VersionInfo.ProductVersion } else { 'none' })"
    }

    Invoke-Step -Id "T59.1" -Title "A new installation has one entry" -Expect "only 'Feather' in the Start menu" -LimitSec 300 {
        Stop-App
        $script:openProject = ""
        $removed = Invoke-GuestSetup -Exe "$($app.Target)\unins000.exe" -LogName "uninstall-t59"
        [void](Wait-Step "the program is uninstalled" 60 { -not (Test-GuestPath "$($app.Target)\unins000.exe") })
        $left = @(Get-StartEntries)
        $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-t59-new"
        Set-Checks @((New-Check "no entry after uninstalling" (-not $left.Count) ($left -join ', ')),
            (New-Check "the setup ends well" ($run.Output -match 'setup exit: 0') $run.Output),
            (New-OneEntryCheck "after a new installation")) -Output $removed.Output
    }

    Invoke-Step -Id "T59.2" -Title "'Start with Windows' on, no icon: Feather brings it back" -Expect "the tray program runs a moment after the window is there, and Feather keeps the front" -LimitSec 150 {
        Set-TrayLoginStart $true
        Stop-App
        $script:openProject = ""
        Stop-GuestTray
        Start-Feather $project
        [void](Wait-Step "the tray program" 20 { @(Get-TrayProcesses).Count })
        Set-Checks (Get-IconChecks)
        Add-Picture "icon-with-feather"
    }

    Invoke-Step -Id "T59.3" -Title "The icon runs already: Feather starts again, and Windows starts the tray program late" -Expect "the same tray process, and no tray window" -LimitSec 150 {
        Start-WithIcon $project
        $before = @(Get-TrayProcesses)
        Stop-App
        $script:openProject = ""
        Start-Feather $project
        Hold-For 8 -Reason "T59.3: a second tray program, or its window, would show"
        # As Windows does it after the sign-in, when Feather was quicker.
        Start-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe"
        Hold-For 8 -Reason "T59.3: the tray window would show over Feather"
        $after = @(Get-TrayProcesses)
        Set-Checks (@(New-Check "the same process" ($before.Count -eq 1 -and $after.Count -eq 1 -and $before[0].Id -eq $after[0].Id) "before $($before.Id -join ', '), after $($after.Id -join ', ')") + (Get-IconChecks))
    }

    Invoke-Step -Id "T59.4" -Title "Exit in the tray, then Feather again" -Expect "both end and stay away; the next start of Feather brings the icon back" -LimitSec 240 {
        Start-WithIcon $project
        Select-TrayMenu "Exit"
        $gone = Wait-FeatherAndTrayGone 40
        Hold-For 15 -Reason "T59.4: an icon that comes back by itself would show"
        $away = @(Get-TrayProcesses).Count
        $script:openProject = ""
        Start-Feather $project
        [void](Wait-Step "the tray program" 20 { @(Get-TrayProcesses).Count })
        Set-Checks (@((New-Check "Feather and the icon end" ($gone.App -ge 0 -and $gone.Tray -ge 0) "app $($gone.App) ms, tray $($gone.Tray) ms"),
                (New-Check "no icon until Feather starts" ($away -eq 0) "$away processes")) + (Get-IconChecks))
    }

    Invoke-Step -Id "T59.5" -Title "'Start with Windows' off: only the command brings the icon" -Expect "no icon after a start; Show Tray Icon in the palette and under Help shows it and leaves the option off" -LimitSec 300 {
        Set-TrayLoginStart $false
        Stop-App
        $script:openProject = ""
        Stop-GuestTray
        Start-Feather $project
        Hold-For 15 -Reason "T59.5: an icon that Feather brings back would show"
        $checks = @(New-Check "no icon after the start" (-not @(Get-TrayProcesses).Count) "a tray process")
        Invoke-Palette "feather shell: show tray icon"
        Add-Picture "icon-by-command"
        [void](Wait-Step "the tray program" 15 { @(Get-TrayProcesses).Count })
        $checks += Get-IconChecks
        Stop-GuestTray
        Send-Keys "f10", "left"
        Wait-Settled "the menu Help" 2
        Add-Picture "menu-help"
        Select-MenuEntry "Show Tray Icon"
        [void](Wait-Step "the tray program" 15 { @(Get-TrayProcesses).Count })
        $checks += Get-IconChecks
        $checks += New-Check "the option is still off" (-not (Test-TrayLoginStart)) "on"
        Set-Checks $checks -Look "'Show Tray Icon' beside 'Check for Updates' in 'menu-help'; the note says where the icon is in 'icon-by-command'"
        Set-TrayLoginStart $true
    }

    Invoke-Step -Id "T59.6" -Title "An update from the version before deletes the second entry" -Expect "two entries before; one after a silent setup, and one after the setup that Feather starts itself" -LimitSec 900 {
        if (-not $UpdateFrom) { Set-Verdict -Status inconclusive -Observed "no -UpdateFrom installer"; return }
        Stop-App
        $script:openProject = ""
        $old = Invoke-GuestSetup -Exe $oldSetup -LogName "setup-t59-old"
        $before = @(Get-StartEntries)
        $new = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-t59-over-old"
        $checks = @((New-Check "two entries of the version before" ($before.Count -eq 2) ($before -join ', ')),
            (New-Check "both setups end well" ($old.Output -match 'setup exit: 0' -and $new.Output -match 'setup exit: 0') "$($old.Output) $($new.Output)"),
            (New-OneEntryCheck "after a silent setup"))
        $staged = Start-StagedUpdate $oldSetup
        $checks += New-OneEntryCheck "after the setup of Feather's own update"
        Set-Checks $checks -Output $staged
    }

    # The tray program does not run and does not start with Windows. The helper is ended while it waits for the program. That Windows refuses to
    # replace the program in one move cannot be forced here, so the step makes the two moves itself.
    Invoke-Step -Id "T59.7" -Title "An update that a shutdown ends while the program is moved away" -Expect "after the next sign-in Feather is there in the new version, without the tray program" -LimitSec 1200 {
        if (-not $UpdateFrom) { Set-Verdict -Status inconclusive -Observed "no -UpdateFrom installer"; return }
        [void](Start-StagedUpdate $oldSetup)
        Set-TrayLoginStart $false
        Stop-GuestTray
        $holder = Start-FileLock "$($app.Target)\feathercode.exe" 900
        $helper = Start-UpdateHelper
        # Within the 10 seconds in which it retries the locked file.
        Start-Sleep -Seconds 4
        $alive = Stop-GuestProcess $helper
        [void](Stop-GuestProcess $holder)
        $command = Get-SignInCommand
        $code = @'
if (Test-Path '__TARGET__\old\feathercode.exe') { Remove-Item '__TARGET__\feathercode.exe' -Force }
else { New-Item -ItemType Directory -Force '__TARGET__\old' | Out-Null; Move-Item '__TARGET__\feathercode.exe' '__TARGET__\old\feathercode.exe' }
"program=$(Test-Path '__TARGET__\feathercode.exe')"
'@.Replace('__TARGET__', $app.Target)
        $moved = Invoke-GuestCode -Code $code -InProcess
        $middle = Get-UpdateFiles
        Restart-Guest
        Wait-Guest -TimeoutSec 900
        $back = Wait-Step "the program is back and the helper has ended" 180 {
            (Test-GuestPath "$($app.Target)\feathercode.exe") -and -not (Test-GuestProcess "auto_update_helper")
        }
        $version = if ($back) { Get-ProgramVersion } else { "" }
        $newVersion = "$((Get-Item $Installer).VersionInfo.ProductVersion)".Trim()
        $tray = @(Get-TrayProcesses).Count
        $left = Get-SignInCommand
        $search = Start-FromStartMenu
        Add-Picture "update-finished-at-sign-in"
        $log = (Get-GuestText "$($app.Target)\tools\auto_update_helper.log") -split "`r?`n" | Select-Object -Last 40
        Set-Checks @((New-Check "the helper was ended half way" $alive "it had ended before"),
            (New-Check "the program is missing before the restart" ($moved -match 'program=False') $moved),
            (New-Check "Windows was asked to finish it" ($command -like '*auto_update_helper.exe" --launch false --finish-update') $command),
            (New-Check "no tray program took part" ($tray -eq 0) "$tray processes"),
            (New-Check "version $newVersion" ($version -like "$newVersion*") "'$version'"),
            (New-Check "nothing is left for the next sign-in" (-not $left) $left),
            (New-Check "'Feather' in the Start menu starts it" $script:startSeen $script:startText)) -Look "$search" `
            -Output "files before the restart: $middle`n$($log -join "`n")"
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    # Also when a step above stopped half way.
    $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-t59-end"
    if ($run.Output -notmatch 'setup exit: 0') { Write-Warning "the release under test was not installed again: $($run.Output)" }
    Set-TrayLoginStart $true
    Set-GuestSettings
}

# ---------------------------------------------------------------- T60, Feather after a rest, and when the screens change
# T60.1 to T60.4 also run with the installer of 1.0.1 as -Installer, which has the faults they look for.

# Every process of the app with its priority class.
function Get-PriorityClasses {
    param([string]$Name = "feathercode")
    $said = Invoke-GuestCode -Code "Get-Process '$Name' -ErrorAction SilentlyContinue | ForEach-Object { `"class=`$(`$_.PriorityClass)`" }; 'listed'" -InProcess
    if ($said -notmatch '(?m)^listed') { throw "the guest did not list the processes: $said" }
    @([regex]::Matches($said, '(?m)^class=(\S*)') | ForEach-Object { $_.Groups[1].Value })
}

function New-PriorityCheck {
    param([string]$When)
    $classes = @(Get-PriorityClasses)
    New-Check "priority class Normal $When" ($classes.Count -and -not @($classes -ne "Normal").Count) "$($classes.Count) processes: $($classes -join ', ')"
}

# Minimizes the window of the app and lets the screens change, as -Changes says:
#   screen  another resolution and back, twice, then the screen off and on. Needs -ScreenChanges.
#   told    the message with which Windows tells a minimized window again that it is minimized.
# -Close closes the window while it is minimized, and lets the same happen once more.
function Invoke-MinimizedRound {
    param([ValidateSet("screen", "told")][string[]]$Changes, [switch]$Close)
    $code = $script:GuestTypes + "`n" + $script:GuestWindowOf + "`n" + @'
Add-Type -Namespace VmTest -Name Screens -MemberDefinition '
[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Ansi)] public struct Mode {
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Device;
    public short SpecVersion, DriverVersion, Size, DriverExtra;
    public int Fields, PositionX, PositionY, Orientation, FixedOutput;
    public short Color, Duplex, YResolution, TrueType, Collate;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Form;
    public short LogPixels;
    public int Bits, Width, Height, Flags, Frequency, IcmMethod, IcmIntent, MediaType, DitherType, ReservedOne, ReservedTwo, PanningWidth, PanningHeight;
}
[DllImport("user32.dll", CharSet = CharSet.Ansi)] public static extern bool EnumDisplaySettingsA(string device, int number, ref Mode mode);
[DllImport("user32.dll", CharSet = CharSet.Ansi)] public static extern int ChangeDisplaySettingsA(ref Mode mode, int flags);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr first, IntPtr second);
[DllImport("user32.dll")] public static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr first, IntPtr second, uint flags, uint milliseconds, out IntPtr result);
[DllImport("user32.dll")] public static extern void mouse_event(uint flags, int x, int y, uint data, IntPtr extra);'
[void][VmTest.Windows]::SetProcessDPIAware()
function New-Mode { $mode = New-Object VmTest.Screens+Mode; $mode.Size = [System.Runtime.InteropServices.Marshal]::SizeOf([type][VmTest.Screens+Mode]); $mode }
function Update-Screens($window) {
    if (__SCREEN__) {
        $now = New-Mode
        # -1 is the mode in use.
        [void][VmTest.Screens]::EnumDisplaySettingsA([NullString]::Value, -1, [ref]$now)
        $other = $null
        for ($number = 0; ; $number++) {
            $mode = New-Mode
            if (-not [VmTest.Screens]::EnumDisplaySettingsA([NullString]::Value, $number, [ref]$mode)) { break }
            if ($mode.Bits -eq $now.Bits -and $mode.Width -ge 800 -and $mode.Height -ge 600 -and $mode.Width -ne $now.Width -and $mode.Height -ne $now.Height) { $other = $mode }
        }
        if (-not $other) { "changes=0 of $number modes"; return }
        $done = 0
        foreach ($round in 1, 2) {
            foreach ($target in $other, $now) {
                if ([VmTest.Screens]::ChangeDisplaySettingsA([ref]$target, 0) -eq 0) { $done++ }
                Start-Sleep -Seconds 2
            }
        }
        "changes=$done"
        "other=$($other.Width)x$($other.Height)"
        # SC_MONITORPOWER: 2 is off. A move of the pointer turns it on again.
        $result = [IntPtr]::Zero
        [void][VmTest.Screens]::SendMessageTimeout([IntPtr]0xffff, 0x0112, [IntPtr]0xF170, [IntPtr]2, 2, 2000, [ref]$result)
        Start-Sleep -Seconds 4
        [VmTest.Screens]::mouse_event(1, 5, 5, 0, [IntPtr]::Zero)
        Start-Sleep -Seconds 3
    }
    if (__TOLD__) {
        # WM_SIZE with SIZE_MINIMIZED.
        foreach ($time in 1, 2) { [void][VmTest.Screens]::PostMessage($window, 5, [IntPtr]1, [IntPtr]::Zero); Start-Sleep -Milliseconds 300 }
    }
}
$window = Get-MainWindow 'feathercode'
if ($window -eq [IntPtr]::Zero) { throw 'no window of the app' }
[void][VmTest.Windows]::ShowWindow($window, 6)
Start-Sleep -Seconds 2
"minimized=$([VmTest.Windows]::IsIconic($window))"
Update-Screens $window
if (__CLOSE__) {
    # WM_CLOSE
    [void][VmTest.Screens]::PostMessage($window, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)
    Start-Sleep -Seconds 4
    "visible=$([VmTest.Windows]::IsWindowVisible($window))"
    Update-Screens $window
} else {
    [void][VmTest.Windows]::ShowWindow($window, 9)
    Start-Sleep -Seconds 1
}
'done'
'@
    $code = $code.Replace('__SCREEN__', "`$$($Changes -contains 'screen')").Replace('__TOLD__', "`$$($Changes -contains 'told')").Replace('__CLOSE__', "`$$($Close.IsPresent)")
    $said = Invoke-GuestCode -Code $code -TimeoutSec 120
    if ($said -notmatch '(?m)^done') { throw "the guest did not finish the round: $said" }
    New-Check "the window was minimized" ($said -match 'minimized=True') $said
    if ($Changes -contains "screen") {
        New-Check "the screen changed four times" ($said -match 'changes=4' -and $said -notmatch 'changes=[0-3]') $said
    }
    if ($Close) { New-Check "no window after it was closed" ($said -match 'visible=False') $said }
    else { Show-GuestWindow -ProcessName $app.Process | Out-Null; Wait-Settled "the restored window" 2 }
}

function Invoke-RestGroup {
    $oldSetup = "$guestHome\Downloads\FeatherCode-rest.exe"
    Start-PackageGroup -Minutes 35

    Invoke-Step -Id "T60.0" -Title "The made-up claude, the tray, and the installer of the version before" -Expect "all is there" -LimitSec 200 -Setup {
        Stop-App
        $script:openProject = ""
        Install-MadeUpClaude
        Set-GuestSettings
        Restart-GuestTray
        if ($UpdateFrom) {
            New-Item -ItemType Directory -Force (Join-Path $logs "rest") | Out-Null
            $copy = Join-Path $logs "rest\FeatherCode-rest.exe"
            Copy-Item -LiteralPath $UpdateFrom -Destination $copy -Force
            Copy-ToGuest -Path $copy -GuestDirectory "$guestHome\Downloads"
            Remove-Item -LiteralPath $copy -Force
        }
        Set-Check $true "program under test: $(Get-ProgramVersion)"
    }

    Invoke-Step -Id "T60.1" -Title "Over a minute in the background, and every core busy" -Expect "the priority class stays Normal, and a click is answered within a second" -LimitSec 300 {
        $project = New-T53Folder "load"
        [void](Invoke-GuestCode -Code "[IO.File]::WriteAllText('$project\long.txt', ((1..80 | ForEach-Object { `"line `$_ of a long file`" }) -join `"``n`"))" -InProcess)
        Start-T53App $project
        Show-Maximized
        Open-InApp "$project\long.txt"
        # The tabs of the editor have no name for UI Automation. This button changes the whole dock.
        $button = Get-ControlPoint "Commit" 10
        $dock = Get-ControlPoint "Left dock" 5
        if (-not $button -or -not $dock) { throw "no button 'Commit' or no dock; saw: $($script:seenNames -join ', ')" }
        $checks = @(Start-Notepad)
        # In the corner, away from the button and from what the watcher looks at.
        $screen = Get-GuestScreenSize
        $place = $script:GuestTypes + "`n" + $script:GuestWindowOf + "`n[void][VmTest.Windows]::SetWindowPos((Get-MainWindow 'notepad'), [IntPtr]::Zero, $($screen.Width - 430), $($screen.Height - 370), 400, 300, 0x14)"
        [void](Invoke-GuestScript -InProcess -TimeoutSec 60 -Script $place)
        # Looks at the first rows of the dock, above the tooltip of the button: how long after the click it changes. Above the load, or it would measure itself.
        $watch = @'
(Get-Process -Id $PID).PriorityClass = 'High'
Add-Type -Namespace VmTest -Name Click -MemberDefinition '
[DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();'
[void][VmTest.Click]::SetProcessDPIAware()
Add-Type -AssemblyName System.Drawing
$area = New-Object System.Drawing.Rectangle __LEFT__, __TOP__, 160, 32
$picture = New-Object System.Drawing.Bitmap $area.Width, $area.Height
$canvas = [System.Drawing.Graphics]::FromImage($picture)
function Get-Look {
    $canvas.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $stream = New-Object IO.MemoryStream
    $picture.Save($stream, [System.Drawing.Imaging.ImageFormat]::Bmp)
    [BitConverter]::ToString([System.Security.Cryptography.MD5]::Create().ComputeHash($stream.ToArray()))
}
$before = Get-Look
Start-Sleep -Milliseconds 1500
$still = (Get-Look) -eq $before
[void][VmTest.Click]::GetAsyncKeyState(1)
Set-Content C:\vmtest\click-ready.txt "still=$still"
$end = (Get-Date).AddSeconds(40)
while (-not ([VmTest.Click]::GetAsyncKeyState(1) -band 0x8001) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 5 }
$clock = [System.Diagnostics.Stopwatch]::StartNew()
$changed = -1
while ($clock.Elapsed.TotalSeconds -lt 20) {
    if ((Get-Look) -ne $before) { $changed = $clock.ElapsedMilliseconds; break }
    Start-Sleep -Milliseconds 10
}
Set-Content C:\vmtest\click.txt "ms=$changed"
'@.Replace('__LEFT__', "$($dock.X - 80)").Replace('__TOP__', "82")
        Set-GuestFile "C:\vmtest\click.ps1" $watch
        Hold-For 75 -Reason "T60.1: Feather is without the focus for over a minute"
        $checks += New-PriorityCheck "after 75 s without the focus"
        [void](Invoke-GuestCode -Code "Remove-Item C:\vmtest\click.txt, C:\vmtest\click-ready.txt -Force -ErrorAction SilentlyContinue; foreach (`$i in 1..[Environment]::ProcessorCount) { Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-Command','`$end=(Get-Date).AddSeconds(50); while((Get-Date) -lt `$end){}' }; Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','C:\vmtest\click.ps1'")
        $ready = Wait-GuestFile "C:\vmtest\click-ready.txt" 'still=\w+' 40
        $checks += New-Check "the dock stands still before the click" ($ready.Value -match 'still=True') $ready.Value
        Send-Click -X $button.X -Y $button.Y
        $timed = Wait-GuestFile "C:\vmtest\click.txt" 'ms=-?\d+' 40
        $milliseconds = if ($timed.Value -match 'ms=(-?\d+)') { [int]$Matches[1] } else { -1 }
        Add-Picture "click-under-load"
        $checks += New-Check "the click on 'Commit' is answered within 1 s" ($milliseconds -ge 0 -and $milliseconds -le 1000) "$milliseconds ms"
        $checks += New-PriorityCheck "with every core busy"
        Set-Checks $checks -Look "'click-under-load' shows the Commit window, and Notepad in the corner"
        [void](Invoke-GuestCode -Code "Get-Process notepad -ErrorAction SilentlyContinue | Stop-Process -Force" -InProcess)
        Hold-For 25 -Reason "T60.1: the load has ended"
    }

    Invoke-Step -Id "T60.2" -Title "Minimized while the screens change" -Expect "the restored window draws: what is typed shows" -LimitSec 240 {
        $project = New-T53Folder "screens"
        Start-T53App $project
        Show-Maximized
        $checks = @(Invoke-MinimizedRound -Changes screen)
        Set-Checks ($checks + @(Test-ReturnTyping "screens" $project)) -Look "the typed words in 'screens-typing-2'"
    }

    Invoke-Step -Id "T60.3" -Title "Told twice that it is minimized" -Expect "the restored window draws: what is typed shows" -LimitSec 240 {
        $project = New-T53Folder "told"
        Start-T53App $project
        Show-Maximized
        $checks = @(Invoke-MinimizedRound -Changes told)
        Set-Checks ($checks + @(Test-ReturnTyping "told" $project)) -Look "the typed words in 'told-typing-2'"
    }

    Invoke-Step -Id "T60.4" -Title "Closed while minimized, with an agent at work, and the screens change" -Expect "the tray brings the window back, and it draws" -LimitSec 400 {
        $project = New-T53Folder "closed"
        Start-T53App $project -Line "wait"
        $checks = @(Invoke-MinimizedRound -Changes screen, told -Close)
        $back = Invoke-TrayReturn "Open *Claude Code in *" "closed-minimized"
        $checks += @(Get-ReturnChecks "closed-minimized" $back $project)
        Set-Checks ($checks + @(Test-ReturnTyping "closed-minimized" $project)) -Look "the typed words in 'closed-minimized-typing-2'"
    }

    # The program that starts another one at the priority class Idle hands it on.
    Invoke-Step -Id "T60.5" -Title "An update that an idle Feather of the version before applies" -Expect "the new version starts and runs at the priority class Normal" -LimitSec 700 {
        if (-not $UpdateFrom) { Set-Verdict -Status inconclusive -Observed "no -UpdateFrom installer"; return }
        Stop-T53Programs
        $staged = Start-StagedUpdate $oldSetup
        $code = @'
$env:ZED_EXPERIMENTAL_A11Y = '1'
$helper = '__TARGET__\tools\auto_update_helper.exe'
# As an idle Feather starts it: the new process takes over the class.
(Get-Process -Id $PID).PriorityClass = 'Idle'
Start-Process $helper
foreach ($attempt in 1..40) {
    $process = Get-Process auto_update_helper -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($process) { "helper=$($process.PriorityClass)"; break }
    Start-Sleep -Milliseconds 100
}
'started'
'@.Replace('__TARGET__', $app.Target)
        $said = Invoke-GuestCode -Code $code
        $newVersion = "$((Get-Item $Installer).VersionInfo.ProductVersion)".Trim()
        $runs = Wait-Step "the new version has a window" 180 { -not (Test-GuestProcess "auto_update_helper") -and @(Get-AppWindows).Count }
        Wait-Settled "the updated app" 4
        $version = Get-ProgramVersion
        Add-Picture "updated-from-idle"
        Set-Checks @((New-Check "the helper ran at Idle" ($said -match 'helper=Idle') $said),
            (New-Check "Feather runs after the update" $runs "no window"),
            (New-Check "version $newVersion" ($version -like "$newVersion*") $version),
            (New-PriorityCheck "after the update")) -Output $staged
    }

    Stop-T53Programs
    $script:stepProject = ""
    $script:guestExtraPath = $null
    if ((Get-ProgramVersion) -notlike "$("$((Get-Item $Installer).VersionInfo.ProductVersion)".Trim())*") {
        $run = Invoke-GuestSetup -Exe $guestSetup -LogName "setup-t60-end"
        if ($run.Output -notmatch 'setup exit: 0') { Write-Warning "the release under test was not installed again: $($run.Output)" }
    }
    Set-GuestSettings
}

# ---------------------------------------------------------------- T61, before and after pictures of small UI changes

# The group runs once with the installer without the changes and once with the new one, so a
# control that one of them lacks is noted and its picture is taken all the same. A step has the
# number of its picture. The pictures have no number of the run, so that both runs name them alike.

# A language server that only reports made-up problems, so that the Problems window has rows
# without a download. Windows PowerShell 5.1.
function Get-MadeUpLanguageServer {
    @'
$ErrorActionPreference = 'Stop'
$received = [Console]::OpenStandardInput()
$sent = [Console]::OpenStandardOutput()
$utf8 = New-Object System.Text.UTF8Encoding $false

function Send-Message($message) {
    $body = $utf8.GetBytes((ConvertTo-Json -InputObject $message -Depth 10 -Compress))
    $head = [Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
    $sent.Write($head, 0, $head.Length)
    $sent.Write($body, 0, $body.Length)
    $sent.Flush()
}

function Read-Message {
    $head = ''
    while (-not $head.EndsWith("`r`n`r`n")) {
        $byte = $received.ReadByte()
        if ($byte -lt 0) { return $null }
        $head += [char]$byte
    }
    $body = New-Object byte[] ([int][regex]::Match($head, 'Content-Length: (\d+)').Groups[1].Value)
    $read = 0
    while ($read -lt $body.Length) {
        $count = $received.Read($body, $read, $body.Length - $read)
        if ($count -le 0) { return $null }
        $read += $count
    }
    $utf8.GetString($body) | ConvertFrom-Json
}

function New-Problem([int]$line, [int]$severity, [string]$text) {
    @{ range = @{ start = @{ line = $line; character = 4 }; end = @{ line = $line; character = 12 } }; severity = $severity; source = 'made-up'; message = $text }
}

while ($true) {
    $message = Read-Message
    if ($null -eq $message -or $message.method -eq 'exit') { break }
    if ($message.method -eq 'textDocument/didOpen') {
        $opened = [string]$message.params.textDocument.uri
        foreach ($uri in @($opened, ($opened -replace 'main\.rs$', 'shapes.rs') | Select-Object -Unique)) {
            $problems = @((New-Problem 6 1 'made-up: the type is not known'), (New-Problem 9 2 'made-up: the value is never read'))
            Send-Message @{ jsonrpc = '2.0'; method = 'textDocument/publishDiagnostics'; params = @{ uri = $uri; diagnostics = $problems } }
        }
    }
    if ($null -ne $message.id -and $message.method) {
        $result = $null
        if ($message.method -eq 'initialize') { $result = @{ capabilities = @{ textDocumentSync = 1 } } }
        Send-Message @{ jsonrpc = '2.0'; id = $message.id; result = $result }
    }
}
'@
}

# The settings of the step in one of the two default themes.
function Set-LookTheme {
    param([string]$Mode = "dark")
    if ($script:lookMode -eq $Mode) { return }
    $settings = @{ theme = @{ mode = $Mode; light = "Material Lighter Contrast"; dark = "Material Oceanic Contrast" } }
    Set-GuestSettings ($settings + $script:lookSettings)
    $script:lookMode = $Mode
    Wait-Settled "the $Mode theme and the settings" 3
}

# Where no control is, so that no hover and no tooltip is in the picture.
function Move-LookAway {
    $size = Get-GuestScreenSize
    Move-Pointer -X ([int]($size.Width * 0.75)) -Y ([int]($size.Height * 0.38))
    Start-Sleep -Milliseconds 400
}

# "<name>-dark" and "<name>-light". -Before puts back what a change of the theme takes away.
function Add-ThemePictures {
    param([string]$Name, [scriptblock]$Before = { Move-LookAway })
    foreach ($mode in "dark", "light") {
        Set-LookTheme $mode
        & $Before
        Add-GuidePicture "$Name-$mode"
    }
}

function Start-LookStep { $script:lookNotes = [System.Collections.Generic.List[string]]::new() }

function Add-LookNote([string]$Text) { $script:lookNotes.Add($Text) }

# A step fails only by a check of what a control that is there does.
function Set-LookVerdict {
    param([string]$Look, [object[]]$Checks = @())
    $failed = @($Checks | Where-Object { -not $_.Ok })
    $text = "read the pictures: $Look"
    if ($Checks -and -not $failed) { $text += ". Seen as expected: $(@($Checks | ForEach-Object { $_.Expected }) -join '; ')" }
    if ($script:lookNotes.Count) { $text += ". Notes: $($script:lookNotes -join '; ')" }
    if ($failed) { $text = "$(@($failed | ForEach-Object { "expected $($_.Expected); saw: $($_.Saw)" }) -join ' || '). $text" }
    Set-Verdict -Status $(if ($failed) { "fail" } else { "note" }) -Observed $text
}

# The controls once -Marker is among them; -Show brings the tool window back, which draws it again.
function Get-DrawnElements {
    param([string]$Marker, [scriptblock]$Show)
    foreach ($attempt in 1..3) {
        $elements = @(Get-AppElements -Until $Marker -TimeoutSec 3)
        if (@($elements | Where-Object { $_.Name -like $Marker }).Count) { break }
        if ($attempt -lt 3) {
            & $Show | Out-Null
            Wait-Settled "the tool window" 1
        }
    }
    $elements
}

# Closes and opens a row by its arrow, a control of its own named "Collapse" or "Expand" at the left
# on the line of the row. -Child is a row that is there only while the row is open.
function Test-RowArrow {
    param([string]$What, [string]$Row, [string]$Child, [string]$Marker, [scriptblock]$Show, [string]$Picture)
    $find = {
        param($arrowName)
        $elements = @(Get-DrawnElements $Marker $Show)
        $arrow = $null
        foreach ($candidate in @($elements | Where-Object { $_.Name -like $Row })) {
            $arrow = $elements | Where-Object { $_.Name -ceq $arrowName -and $_.X -lt $candidate.X -and [math]::Abs($_.Y - $candidate.Y) -le 8 } |
                Select-Object -First 1
            if ($arrow) { break }
        }
        [pscustomobject]@{
            Arrow = $arrow
            Child = [bool]@($elements | Where-Object { $_.Name -like $Child }).Count
            Saw   = @($elements | ForEach-Object { $_.Name } | Select-Object -Unique) -join ', '
        }
    }
    $open = & $find "Collapse"
    if (-not $open.Arrow) {
        Add-LookNote "no arrow 'Collapse' beside $What, so it was not clicked; saw: $($open.Saw)"
        return
    }
    Send-Click -X $open.Arrow.X -Y $open.Arrow.Y
    Wait-Settled "the row closes" 2
    Move-LookAway
    $closed = & $find "Expand"
    Add-ThemePictures "$Picture-arrow-closed"
    $again = $null
    if ($closed.Arrow) {
        Send-Click -X $closed.Arrow.X -Y $closed.Arrow.Y
        Wait-Settled "the row opens" 2
        Move-LookAway
        $again = & $find "Collapse"
    }
    New-Check "the rows below $What are there before the click" $open.Child $open.Saw
    New-Check "the arrow of $What closes it" ($closed.Arrow -and -not $closed.Child) $closed.Saw
    New-Check "the arrow of $What opens it again" ($again -and $again.Child) $(if ($again) { $again.Saw } else { "it did not close" })
}

# Three sessions of the made-up claude in tabs behind the current one: one works, one asks, one is done.
function Start-LookSessions {
    param([string]$Project)
    if ($script:lookSessions) { return }
    foreach ($session in @(
            @{ Name = "vm builds"; Line = "work 7200"; Reached = ' read work 7200$' },
            @{ Name = "vm asks"; Line = "ask"; Reached = ' hook PermissionRequest ' },
            @{ Name = "vm done"; Line = "work 1"; Reached = ' hook Stop ' })) {
        Skip-ClaudeLines
        $run = Invoke-SessionCommand "--new-session `"$Project`" --name `"$($session.Name)`" --prompt -" $session.Line
        if ($run.Exit -ne 0) { throw "the session '$($session.Name)' did not start: exit $($run.Exit): $($run.Problem) $($run.Output)" }
        [void](Wait-ClaudeLine $session.Reached 40 "the state of '$($session.Name)'")
    }
    $script:lookSessions = $true
    Hold-For 10 -Reason "the notifications of the sessions are gone"
}

# The folders of the Project window that stand open in its pictures.
function Open-LookFolders {
    foreach ($folder in "src", "geometry", "docs") {
        Select-ProjectEntry $folder
        Send-Keys "right"
        Wait-Settled "'$folder' is open" 1
    }
}

# A button of the three views of a Markdown file, at the right of the tab row.
function Select-LookView {
    param([string]$Label)
    $elements = @(Get-AppElements -Until $Label -TimeoutSec 5)
    $split = $elements | Where-Object { $_.Name -ceq "Editor and Preview" } | Select-Object -First 1
    $button = $elements | Where-Object { $_.Name -ceq $Label -and (-not $split -or [math]::Abs($_.Y - $split.Y) -le 6) } |
        Sort-Object Y, @{ Expression = "X"; Descending = $true } | Select-Object -First 1
    if (-not $button) {
        Add-LookNote "no button '$Label'"
        return
    }
    Send-Click -X $button.X -Y $button.Y
    Wait-Settled "the view '$Label'" 2
}

# Which of the three buttons is on. Nothing when the app does not say.
function Get-LookView {
    $code = @'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$automation = [System.Windows.Automation.AutomationElement]
$everything = [System.Windows.Automation.Condition]::TrueCondition
$ids = @(Get-Process -Name '__PROCESS__' -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
foreach ($window in $automation::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $everything)) {
    if ($ids -notcontains $window.Current.ProcessId) { continue }
    foreach ($element in $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $everything)) {
        $name = $element.Current.Name
        if (@('Editor', 'Editor and Preview', 'Preview') -cnotcontains $name) { continue }
        $pattern = $null
        if ($element.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pattern)) { "state=$name=$($pattern.Current.ToggleState)" }
    }
}
'listed'
'@.Replace('__PROCESS__', $app.Process)
    $output = Invoke-GuestCode -Code $code -InProcess
    if ($output -notmatch '(?m)^listed') { throw "the guest did not read the view buttons: $output" }
    @([regex]::Matches($output, '(?m)^state=([^=]+)=(\w+)') | ForEach-Object { [pscustomobject]@{ Label = $_.Groups[1].Value; On = $_.Groups[2].Value -eq "On" } })
}

function Test-LookView {
    param([string]$Label, [string]$After)
    $states = @(Get-LookView)
    if (-not $states) {
        Add-LookNote "the buttons give no state, so only the picture tells the view after $After"
        return
    }
    $on = @($states | Where-Object { $_.On } | ForEach-Object { $_.Label }) -join ", "
    New-Check "'$Label' on after $After" ($on -ceq $Label) "on: $on"
}

function Invoke-BeforeAfterGroup {
    $project = "$guestHome\Documents\Feather looks"
    $python = "$guestHome\Documents\Feather looks py"
    $main = "$project\src\main.rs"
    $shapes = "$project\src\shapes.rs"
    $notes = "$project\notes.md"
    $wide = "$project\docs\wide.md"
    $server = "C:\vmtest\made-up-lsp\made-up-lsp.ps1"
    $keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    $expected = $app.ExpectedErrors
    $script:lookSettings = @{}
    $script:lookMode = ""
    $script:lookSessions = $false
    Start-LookStep
    Start-PackageGroup -Minutes 45

    Invoke-Step -Id "T61.0" -Title "A repository with comments, changed lines, folders and a wide Markdown file; the made-up claude" -Expect "the app opens it" -LimitSec 180 -Setup {
        Stop-App
        $script:openProject = ""
        Install-MadeUpClaude
        $code = @'
// Greets every visitor of the made-up shop.
// TODO: read the names from a file
mod shapes;

/// What one visitor bought.
struct Visit {
    name: &'static str,
    total: u32,
}

// The visits of one day, made up.
fn visits() -> Vec<Visit> {
    vec![
        Visit { name: "Anna", total: 12 },
        Visit { name: "Bob", total: 30 },
    ]
}

fn main() {
    // Adds up what was spent.
    let spent: u32 = visits().iter().map(|visit| visit.total).sum();
    println!("{spent}");
}
'@
        # The added lines end in LF alone, and one file must not have both.
        $code = $code -replace "`r", ""
        $changed = $code.Replace('// Adds up what was spent.', '// Adds up what was spent today, in whole coins.').
            Replace('total: 30 },', "total: 35 },`n        // A visitor who came late.`n        Visit { name: `"Cara`", total: 7 },")
        $paragraph = "This made-up paragraph is long on purpose, so that a preview shows how wide its lines are. " * 8
        $files = [ordered]@{
            "src\main.rs"            = $code
            "src\shapes.rs"          = "// Shapes of the made-up shop.`n// TODO: round shapes`npub struct Square {`n    pub side: u32,`n}`n`nimpl Square {`n    // The area is the side times itself.`n    pub fn total_area(&self) -> u32 {`n        self.side * self.side`n    }`n}`n"
            "src\geometry\circle.rs" = "// A circle, by its radius.`npub struct Circle {`n    pub radius: u32,`n}`n"
            "web\view.ts"            = "// The page of the shop.`nexport const title = `"shop`";`n"
            "docs\wide.md"           = "# A wide paragraph`n`n$paragraph`n`n- one point`n- another point`n`n## Code`n`n``````rust`nfn main() {}`n```````n"
            "notes.md"               = "# Notes`n`nA made-up project.`n"
        }
        $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Files $files `
            -Script "Invoke-Git init -q -b main; Set-Identity; Invoke-Git add -A; Invoke-Git commit -q -m 'vm looks'"
        Start-PackageProject $project $fixture -Keymap '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
        Set-GuestFile $main $changed
        Set-GuestFile $server (Get-MadeUpLanguageServer)
        Set-LookTheme "dark"
        Open-InApp $main
        Set-Check $true "project opened"
    }

    Invoke-Step -Id "T61.2" -Title "Tabs of sessions that work, ask and are done (pictures 02 and 06)" -Expect "the state on each tab, and the names while the editor has the focus" -LimitSec 300 {
        Start-LookStep
        Open-InApp $notes
        Start-LookSessions $project
        Add-ThemePictures "02-session-tabs"
        Show-SessionList
        Select-SessionRow "vm done*"
        Open-InApp $main
        Close-ZoomDocks
        Add-ThemePictures "06-session-tab-names-editor-focus"
        Set-LookVerdict "02: tabs 'vm builds' working, 'vm asks' waiting for an answer, 'vm done' done and not looked at; 06: their names with the caret in main.rs"
    }

    Invoke-Step -Id "T61.3" -Title "A code file with comments, changed lines and the caret line (picture 03)" -Expect "unchanged, added and changed lines, and the line of the caret" -LimitSec 120 {
        Start-LookStep
        Open-InApp $main
        Close-ZoomDocks
        # A comment that git has unchanged.
        Set-Caret "11"
        Add-ThemePictures "03-code-comments-and-changes"
        Set-LookVerdict "marks in the gutter beside the changed and the added lines, none beside the others; the caret on line 11"
    }

    Invoke-Step -Id "T61.9" -Title "Open groups of the tool windows with the mouse elsewhere (picture 09)" -Expect "Find, Problems, TODO, Bookmarks, Agent Sessions; an arrow closes and opens its row" -LimitSec 600 {
        Start-LookStep
        $checks = @()
        Open-InApp $main
        Close-ZoomDocks

        Send-Keys "ctrl+shift+f"
        Wait-Settled "Find in Files" 2
        Send-Keys "ctrl+a"
        Send-Text "total"
        Wait-ScreenSettled -TimeoutSec 6 -QuietMs 1200 -What "the matches"
        Send-Keys "ctrl+enter"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 2 -QuietMs 1200 -What "the Find window"
        Add-ThemePictures "09-find-results"

        Open-InApp $main
        Close-ZoomDocks
        $script:lookSettings = @{
            enable_language_server = $true
            lsp                    = @{ "rust-analyzer" = @{ binary = @{ path = $script:guestPowershell
                        arguments = @("-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", $server) } } }
        }
        $script:lookMode = ""
        Set-LookTheme "dark"
        Open-InApp $shapes
        Open-InApp $main
        $marked = Wait-Name "Project diagnostics: [1-9]*" 40
        if (-not $marked.Ok) { Add-LookNote "the made-up language server gave no problems" }
        Send-Keys "alt+6"
        Wait-Settled "the Problems window" 3
        Add-ThemePictures "09-problems"
        Close-ZoomDocks
        $script:lookSettings = @{}
        $script:lookMode = ""
        Set-LookTheme "dark"

        Open-InApp $main
        $showTodo = { Invoke-Palette "feather todo: toggle focus" }
        & $showTodo
        [void](Get-DrawnElements "Filter TODO Items" $showTodo)
        Add-ThemePictures "09-todo"
        $checks += @(Test-RowArrow -What "the file row main.rs in TODO" -Row "main.rs" -Child "*: *read the names*" -Marker "Filter TODO Items" -Show $showTodo -Picture "09-todo")

        Open-InApp $main
        Close-ZoomDocks
        # F11 takes a bookmark away again, so the marks are set once.
        if (-not $script:lookBookmarks) {
            Set-Caret "2"
            Send-Keys "f11"
            Set-Caret "21"
            Send-Keys "f11"
            Open-InApp $shapes
            Set-Caret "3"
            Send-Keys "f11"
            $script:lookBookmarks = $true
        }
        Open-InApp $main
        Send-Keys "alt+2"
        Wait-Settled "the Bookmarks window" 2
        [void](Get-DrawnElements "Create Bookmark List" { Send-Keys "alt+2" })
        Add-ThemePictures "09-bookmarks"

        Open-InApp $main
        Close-ZoomDocks
        Start-LookSessions $project
        Show-SessionList
        Add-ThemePictures "09-agent-sessions"
        $checks += @(Test-RowArrow -What "the project row in Agent Sessions" -Row "Project Feather looks*" -Child "vm *, *, *" -Marker "Add Folder" -Show { Show-SessionList } -Picture "09-agent-sessions")

        Open-InApp $main
        Close-ZoomDocks
        Set-LookVerdict "each window with its groups open and no hover; Problems with rows of main.rs and shapes.rs; the closed rows" -Checks $checks
    }

    Invoke-Step -Id "T61.10" -Title "The Project window: hover, folders and the selected file (pictures 10, 19, 26)" -Expect "a row and a button under the mouse; folders; the selection with and without the focus" -LimitSec 400 {
        Start-LookStep
        Open-InApp $main
        Close-ZoomDocks
        Open-LookFolders
        Open-InApp $main
        Add-ThemePictures "19-project-folders"

        # The rows of files and folders may have no names: the header of the window then says where they are.
        $row = Get-ControlPoint "web" 4
        if (-not $row) {
            $header = @(Get-AppElements -Until "Options" -TimeoutSec 5 | Where-Object { @("Options", "Collapse All", "Select Opened File") -ccontains $_.Name } | Sort-Object Y, X)[0]
            if ($header) {
                $row = [pscustomobject]@{ X = [math]::Max(60, $header.X - 120); Y = $header.Y + 62 }
                Add-LookNote "the rows of the Project window have no names; the mouse is below '$($header.Name)' of its header"
            }
        }
        if (-not $row) { Add-LookNote "neither a row 'web' nor a button of the header was found" }
        Add-ThemePictures "10-hover-row" -Before {
            Move-LookAway
            if ($row) { Move-Pointer -X $row.X -Y $row.Y }
            Hold-For 2 -Reason "the row under the mouse is drawn"
        }
        $button = Get-ControlPoint "Agents and Presets" 4
        if (-not $button) { Add-LookNote "no button 'Agents and Presets'" }
        Add-ThemePictures "10-hover-button" -Before {
            Move-LookAway
            if ($button) { Move-Pointer -X $button.X -Y $button.Y }
            Hold-For 2 -Reason "the button under the mouse and its tooltip are drawn"
        }

        Select-ProjectEntry "main"
        Add-ThemePictures "26-project-selection-panel-focus"
        Send-Keys "esc"
        Wait-Settled "the editor has the focus" 2
        Add-ThemePictures "26-project-selection-editor-focus"
        Set-LookVerdict "10: the row and the button under the mouse; 19: open folders src, geometry and docs, a closed web; 26: main.rs selected, first with the focus in the Project window, then in the editor"
    }

    Invoke-Step -Id "T61.29" -Title "The Terminal window while the editor has the focus (picture 29)" -Expect "plus and the list of shells in its header" -LimitSec 150 {
        Start-LookStep
        Open-InApp $main
        Close-ZoomDocks
        Send-Keys "alt+f12"
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 3 -QuietMs 1500 -What "the prompt"
        Open-InApp $notes
        Wait-Settled "the editor has the focus" 2
        foreach ($label in "New Terminal", "New Predefined Session") {
            if (-not (Get-ControlPoint $label 4)) { Add-LookNote "no button '$label' without the focus" }
        }
        Add-ThemePictures "29-terminal-editor-focus"
        Set-LookVerdict "the caret in notes.md, and the Terminal window below with plus and the arrow of the shells"
        Close-ZoomDocks
    }

    Invoke-Step -Id "T61.30" -Title "A wide Markdown paragraph in the three views (picture 30-markdown)" -Expect "the buttons and the keys switch the view" -LimitSec 400 {
        Start-LookStep
        Open-InApp $wide
        Close-ZoomDocks
        $checks = @()
        foreach ($view in @(
                @{ Label = "Editor"; Picture = "editor" },
                @{ Label = "Editor and Preview"; Picture = "split" },
                @{ Label = "Preview"; Picture = "preview" })) {
            Select-LookView $view.Label
            $checks += @(Test-LookView $view.Label "its button")
            Add-ThemePictures "30-markdown-$($view.Picture)"
        }
        Select-LookView "Editor"
        Send-Keys "ctrl+shift+v"
        Wait-Settled "Ctrl+Shift+V" 2
        $checks += @(Test-LookView "Preview" "Ctrl+Shift+V")
        Add-ThemePictures "30-markdown-key-ctrl-shift-v"
        Send-Keys "ctrl+k", "v"
        Wait-Settled "Ctrl+K V" 2
        $checks += @(Test-LookView "Editor and Preview" "Ctrl+K V")
        Add-ThemePictures "30-markdown-key-ctrl-k-v"
        Select-LookView "Editor"
        Set-LookVerdict "the code alone, the code beside the preview, the preview alone; then the preview after Ctrl+Shift+V and both after Ctrl+K V" -Checks $checks
    }

    Invoke-Step -Id "T61.31" -Title "The Project window and the preview with a user's own settings (picture 31)" -Expect "folders with icons and no arrows; a narrow preview" -LimitSec 300 {
        Start-LookStep
        Open-InApp $main
        Close-ZoomDocks
        $script:lookSettings = @{
            project_panel    = @{ folder_indicator = "icon" }
            markdown_preview = @{ limit_content_width = $true }
        }
        $script:lookMode = ""
        Set-LookTheme "dark"
        Open-LookFolders
        Open-InApp $main
        Add-ThemePictures "31-user-settings-project"
        Close-ZoomDocks
        Open-InApp $wide
        Select-LookView "Preview"
        Add-ThemePictures "31-user-settings-preview"
        Select-LookView "Editor"
        $script:lookSettings = @{}
        $script:lookMode = ""
        Set-LookTheme "dark"
        Set-LookVerdict "against 19 and 30-markdown-preview: no arrows at the folders, and a narrow column in the preview"
    }

    # Last, and on a project of its own: Python and its debug adapter come from the internet.
    Invoke-Step -Id "T61.4" -Title "The line where the debugger stands (picture 04; needs the internet)" -Expect "a stop with comments, inline values and the gutter" -LimitSec 900 {
        Start-LookStep
        # A server and a debug adapter that are not there yet are logged as errors before the download.
        $app.ExpectedErrors = @($expected) + 'missing executable in directory', 'no cached binary', 'No selection history for undone transaction'
        Stop-App
        $script:openProject = ""
        $said = Install-GuestPython
        if ($said -notmatch 'exit=0') { throw "Python was not installed: $said" }
        $pythonHome = "$guestHome\AppData\Local\Programs\Python\Python314"
        $script:guestExtraPath = "$pythonHome;$pythonHome\Scripts"
        $code = "# Adds up what the visitors of one day spent.`n`n`ndef total_spent(visits):`n    # Every visit is a name and an amount.`n    total = 0`n    for name, amount in visits:`n        total += amount  # the running sum`n    # The debugger stops on the next line.`n    count = len(visits)`n    return total, count`n`n`nvisits = [(`"Anna`", 12), (`"Bob`", 30)]`nprint(total_spent(visits))`n"
        $mark = Get-LogMark
        Start-LanguageProject $python ([ordered]@{ "main.py" = $code })
        $script:stepProject = $python
        $script:lookSettings = @{ enable_language_server = $true }
        $script:lookMode = ""
        Set-LookTheme "dark"
        Open-InApp "$python\main.py"
        $started = Wait-LogLine 'starting language server process.*basedpyright' $mark 180
        if (-not $started.Ok) { Add-LookNote "the Python server did not start within 180 s" }
        Wait-ScreenSettled -TimeoutSec 30 -MinSec 8 -QuietMs 3000 -What "the server has read the project"
        Set-Caret "11"
        Send-Keys "ctrl+f8", "shift+f9"
        $stopped = Wait-Name "Add to Watches" 200
        Wait-ScreenSettled -TimeoutSec 10 -MinSec 3 -QuietMs 1500 -What "the variables and the inline values"
        Add-ThemePictures "04-debugger-stop"
        Send-Keys "ctrl+f2"
        Wait-Settled "the session is stopped" 3
        $script:lookSettings = @{}
        Set-LookVerdict "line 11 marked in the code and in the gutter with its breakpoint; the values of total and count beside the code; the comments readable" `
            -Checks @(New-Check "a stop at the breakpoint within 200 s" $stopped.Ok $stopped.Names)
    }

    Stop-App
    $script:openProject = ""
    $script:stepProject = ""
    $script:guestExtraPath = ""
    $script:lookBookmarks = $false
    $app.ExpectedErrors = $expected
    $numbers = @(Get-ClaudeProcesses | ForEach-Object { $_.Id }) -join ","
    if ($numbers) { [void](Invoke-GuestCode -Code "Stop-Process -Id $numbers -Force -ErrorAction SilentlyContinue" -InProcess) }
    [void](Invoke-GuestCode -Code "Remove-Item '$keymap' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings
}

# ---------------------------------------------------------------- T62, another project while a window is hidden
# Fails with the installer of 1.1.0: where bin\feathercode.exe is what opens the project, it asks
# "this window or a new one" in a console that nobody sees, and waits for ever.

# What the guest scripts of this group know of the window in front.
$script:t62Guest = @'
if (-not ('VmTest.Wait62' -as [type])) {
Add-Type -Namespace VmTest -Name Wait62 -MemberDefinition '
[DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr window, System.Text.StringBuilder text, int count);'
}
function Get-Front {
    $window = [VmTest.Wait62]::GetForegroundWindow()
    $id = [uint32]0
    [void][VmTest.Wait62]::GetWindowThreadProcessId($window, [ref]$id)
    $text = New-Object System.Text.StringBuilder 512
    [void][VmTest.Wait62]::GetWindowText($window, $text, 512)
    [pscustomobject]@{
        Window  = $window.ToInt64()
        Process = "$((Get-Process -Id $id -ErrorAction SilentlyContinue).ProcessName)"
        Title   = "$text"
        Shown   = [VmTest.Wait62]::IsWindowVisible($window) -and -not [VmTest.Wait62]::IsIconic($window)
    }
}
'@

function Get-T62Front {
    $said = Invoke-GuestCode -Code ($script:t62Guest + "`n'front=' + (Get-Front).Title") -InProcess
    if ($said -match '(?m)^front=(.*?)\s*$') { $Matches[1] } else { "" }
}

# Starts a watcher in the guest and returns once it waits. It counts from the left button (1) or
# Enter (13) until a window of Feather with -Name in its title is visible and in front, gives up
# after -Seconds, and 5 s later writes down which bin\feathercode.exe still run.
function Start-T62Watch {
    param([int]$Key, [string]$Name, [int]$Seconds = 20)
    $watch = $script:t62Guest + "`n" + @'
[void][VmTest.Wait62]::GetAsyncKeyState(__KEY__)
Set-Content C:\vmtest\t62-ready.txt 'ready'
$end = (Get-Date).AddSeconds(60)
$triggered = $false
while ((Get-Date) -lt $end) {
    # 1: pressed since the last look, also when it is up again.
    if ([VmTest.Wait62]::GetAsyncKeyState(__KEY__) -band 0x8001) { $triggered = $true; break }
    Start-Sleep -Milliseconds 10
}
$clock = [System.Diagnostics.Stopwatch]::StartNew()
$any = -1
$milliseconds = -1
while ($triggered -and $clock.Elapsed.TotalSeconds -lt __SECONDS__) {
    $front = Get-Front
    if ($front.Process -eq 'feathercode' -and $front.Shown) {
        if ($any -lt 0) { $any = $clock.ElapsedMilliseconds }
        if ($front.Title -like '*__NAME__*') { $milliseconds = $clock.ElapsedMilliseconds; break }
    }
    Start-Sleep -Milliseconds 30
}
$front = Get-Front
Start-Sleep -Seconds 5
$lines = @("trigger=$([int]$triggered) ms=$milliseconds any=$any window=$($front.Window)", "front=$($front.Process) '$($front.Title)'")
$lines += @(Get-CimInstance Win32_Process -Filter "Name='feathercode.exe'" | Where-Object { "$($_.ExecutablePath)" -like '*\bin\feathercode.exe' } |
        ForEach-Object { "left=$($_.ProcessId) $($_.CommandLine)" })
Set-Content C:\vmtest\t62.tmp ($lines + 'done') -Encoding UTF8
Move-Item C:\vmtest\t62.tmp C:\vmtest\t62.txt -Force
'@.Replace('__KEY__', "$Key").Replace('__SECONDS__', "$([int]($Seconds * $Pace))").Replace('__NAME__', $Name)
    Set-GuestFile "C:\vmtest\t62.ps1" $watch
    [void](Invoke-GuestCode -Code "Remove-Item C:\vmtest\t62.txt, C:\vmtest\t62-ready.txt -Force -ErrorAction SilentlyContinue; Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','C:\vmtest\t62.ps1'" -InProcess)
    if (-not (Wait-GuestFile "C:\vmtest\t62-ready.txt" 'ready' 30).Ok) { throw "the guest's watcher did not start" }
}

function Receive-T62Watch {
    param([int]$Seconds = 20)
    $read = Wait-GuestFile "C:\vmtest\t62.txt" '(?m)^done' ($Seconds + 30)
    $text = "$($read.Value)"
    if (-not $read.Ok -or $text -notmatch 'trigger=(\d) ms=(-?\d+) any=(-?\d+) window=(-?\d+)') { throw "the guest's watcher gave nothing: $text" }
    $seen = [pscustomobject]@{
        Triggered = $Matches[1] -eq '1'; Milliseconds = [int]$Matches[2]; Any = [int]$Matches[3]; Window = [long]$Matches[4]
        Front = ""; Left = @([regex]::Matches($text, '(?m)^left=(.*?)\s*$') | ForEach-Object { $_.Groups[1].Value })
    }
    if ($text -match '(?m)^front=(.*?)\s*$') { $seen.Front = $Matches[1] }
    $seen
}

# Only the popup: the icon of the tray stays.
function Close-T62Popup {
    [void](Invoke-GuestCode -Code @'
Get-CimInstance Win32_Process -Filter "Name='feathercode-tray.exe'" | Where-Object { "$($_.CommandLine)" -match '--popup' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
'@ -InProcess)
}

# Everything a step leaves behind, also after it hung. A bin\feathercode.exe that still waits has
# the process name of the app and ends with it.
function Stop-T62 {
    Stop-T53Programs
    Close-T62Popup
    [void](Invoke-GuestCode -Code @'
Get-CimInstance Win32_Process -Filter "Name='cmd.exe'" | Where-Object { "$($_.CommandLine)" -match 't62term' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
'@ -InProcess)
}

# A project of its own, so that no session of an earlier step is restored, with a working agent and
# the window closed. Leaves the closed window's handle in $script:t62Window.
function New-T62HiddenWindow {
    param([string]$Case)
    Stop-T62
    $documents = "$guestHome\Documents"
    $folder = "$documents\t62-home-$Case"
    # The tray leaves out projects whose folder is gone, so its list stays short.
    [void](Invoke-GuestCode -Code "Get-ChildItem -LiteralPath '$documents' -Directory -Filter 't62-home-*' | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$folder' | Out-Null; [IO.File]::WriteAllText('$folder\readme.txt', 't62')" -InProcess)
    Set-GuestSettings
    if (-not (Test-GuestProcess "feathercode-tray")) { Restart-GuestTray }
    Start-Feather $folder
    Close-OtherWindows $folder
    Open-InApp "$folder\readme.txt"
    Start-MadeUpSession
    Skip-ClaudeLines
    Send-Text "work 600"
    Send-Keys "enter"
    [void](Wait-ClaudeLine ' read work 600$' 15 "the typed line at the made-up claude")
    if (-not (Wait-Step "the report says working" 15 { (Get-ReportState) -eq "working" })) { throw "the made-up claude does not work: $(Get-ReportState)" }
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    $said = Invoke-GuestCode -Code ($script:GuestTypes + "`n" + $script:GuestWindowOf + "`n'window=' + (Get-MainWindow 'feathercode').ToInt64()")
    if ($said -notmatch 'window=([1-9]\d*)') { throw "the app has no window: $said" }
    $script:t62Window = [long]$Matches[1]
    Send-Keys "alt+f4"
    if (-not (Wait-Step "no window of Feather" 15 { -not @(Get-AppWindows).Count })) { throw "Alt+F4 left a window: $(@(Get-AppWindows) -join ' | ')" }
    Hold-For 6 -Reason "T62: the notification of a closed window can lie over the tray window"
}

function Show-T62EmptyWindow {
    Stop-T62
    Set-GuestSettings
    if (-not (Test-GuestProcess "feathercode-tray")) { Restart-GuestTray }
    Start-FeatherAgain
    if (-not (Wait-Step "a window without a project" 60 { @(Get-AppWindows).Count })) { throw "a start without a folder opened no window" }
    Wait-Settled "the empty window" 5
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    $windows = @(Get-AppWindows)
    if ($windows.Count -ne 1 -or $windows[0] -like "*t62*") { throw "expected one window without a project, saw: $($windows -join ' | ')" }
}

# The tray window on its page Projects, and where -Row is in it.
function Get-T62Row {
    param([string]$Row)
    Open-TrayByIcon
    Show-TrayProjects $script:popup
    if (-not (Invoke-NamedControl $Row -ProcessName "feathercode-tray" -NoClick -TimeoutSec 10)) {
        throw "the tray window has no '$Row': $(@($script:seenNames | Select-Object -Unique) -join ', ')"
    }
    $script:namedPoint
}

# The Run dialog is Explorer's: what it starts, it starts as Explorer starts a program or a link for
# the user, with the right to come to the front.
function Open-T62RunDialog {
    Send-Keys "win+r"
    if (-not (Wait-Step "the Run dialog" 10 { (Get-T62Front) -eq "Run" })) { throw "no Run dialog; in front: '$(Get-T62Front)'" }
}

# What Explorer's entry for a folder runs. On Windows 11 it is the package of the installer, whose
# command (crates\explorer_command_injector) is "feathercode.exe <folder>"; before, a registry key.
function Get-T62ExplorerEntry {
    param([string]$Folder)
    $said = Invoke-GuestCode -Code @'
"appx=$(@(Get-AppxPackage -Name 'FeatherCode*' | ForEach-Object { $_.PackageFullName }) -join ',')"
"key=$((Get-ItemProperty -LiteralPath 'HKCU:\Software\Classes\directory\shell\FeatherCode\command' -ErrorAction SilentlyContinue).'(default)')"
'@
    $appx = if ($said -match '(?m)^appx=(.*?)\s*$') { $Matches[1] } else { "" }
    $key = if ($said -match '(?m)^key=(.*?)\s*$') { $Matches[1] } else { "" }
    $command = if ($key) { $key.Replace('%V', $Folder).Replace('%1', $Folder) } else { "`"$($app.Target)\feathercode.exe`" `"$Folder`"" }
    [pscustomobject]@{ Command = $command; Note = "the guest has the package '$appx' and the key '$key'; ran: $command" }
}

function Get-T62AgentCheck {
    $state = Get-ReportState
    $processes = @(Get-ClaudeProcesses).Count
    New-Check "the agent of the closed window still works" ($state -eq "working" -and $processes) "state '$state', $processes processes of the made-up claude"
}

# The time comes first in what was observed, and each check says what it saw, also when it holds.
function Set-T62Verdict {
    param([string]$Time, [object[]]$Checks, [string]$Look)
    $said = @($Checks | ForEach-Object { "$(if ($_.Ok) { 'ok' } else { 'FAILED' }): expected $($_.Expected); saw $($_.Saw)" }) -join " || "
    Set-Verdict -Status $(if (@($Checks | Where-Object { -not $_.Ok })) { "fail" } else { "pass" }) -Observed "$Time || $said. Read the picture: $Look"
}

function Format-T62Time {
    param([string]$Project, [object]$Seen)
    if ($Seen.Milliseconds -ge 0) { "$($Seen.Milliseconds) ms until the window of $Project was in front" }
    else { "no window of $Project in front within $([int](20000 * $Pace)) ms" }
}

# One way of opening t62-shop. -Prepare goes up to the last move of the way: it sets
# $script:t62Point to click there, or leaves it empty for Enter.
function Invoke-T62Way {
    param([string]$Id, [string]$Title, [scriptblock]$Prepare, [string]$Look, [switch]$EmptyWindow)
    $expected = "a window of Feather with t62-shop visible and in front within 20 s, no bin\feathercode.exe left 5 s later$(if (-not $EmptyWindow) { ', and the agent still works' })"
    Invoke-Step -Id $Id -Title $Title -Expect $expected -LimitSec 220 {
        $number = $Id -replace '^.*\.', ''
        try {
            if ($EmptyWindow) { Show-T62EmptyWindow } else { New-T62HiddenWindow $number }
            $script:t62Point = $null
            $script:t62Note = ""
            & $Prepare
            $point = $script:t62Point
            Start-T62Watch -Key $(if ($point) { 1 } else { 13 }) -Name "t62-shop"
            if ($point) { Send-Click -X $point.X -Y $point.Y } else { Send-Keys "enter" }
            $seen = Receive-T62Watch
            Add-Picture "t62-$number"
            $windows = @(Get-AppWindows) -join ' | '
            $checks = @(
                (New-Check "the watcher saw the $(if ($point) { 'click' } else { 'Enter key' })" $seen.Triggered "$($seen.Triggered)"),
                (New-Check "a window of Feather with t62-shop visible and in front within 20 s" ($seen.Milliseconds -ge 0) "$($seen.Milliseconds) ms (-1: none); any window of Feather in front after $($seen.Any) ms; in front then: $($seen.Front)"),
                (New-Check "no bin\feathercode.exe left" (-not $seen.Left) $(if ($seen.Left) { $seen.Left -join ' | ' } else { "none" })),
                (New-Check "a window of the new project" ($windows -like "*t62-shop*") "windows: $windows"))
            if (-not $EmptyWindow) { $checks += Get-T62AgentCheck }
            $time = Format-T62Time "t62-shop" $seen
            if ($script:t62Note) { $time += " ($($script:t62Note))" }
            Set-T62Verdict $time $checks $Look
        } catch {
            Add-Picture "t62-$number-stopped"
            throw
        } finally {
            Stop-T62
        }
    }
}

function Invoke-HiddenWindowGroup {
    $script:t62Shop = "$guestHome\Documents\t62-shop"
    $notes = "$guestHome\Documents\t62-notes"
    Start-PackageGroup -Minutes 18

    Invoke-Step -Id "T62.0" -Title "The made-up claude, two projects that Feather opened once, and the tray" -Expect "the tray lists both" -LimitSec 240 -Setup {
        Stop-T62
        Install-MadeUpClaude
        [void](Invoke-GuestCode -Code "foreach (`$folder in '$($script:t62Shop)', '$notes') { New-Item -ItemType Directory -Force `$folder | Out-Null; [IO.File]::WriteAllText(`"`$folder\readme.txt`", 't62') }" -InProcess)
        Set-GuestSettings
        foreach ($folder in $notes, $script:t62Shop) {
            Start-Feather $folder
            Hold-For 3 -Reason "the opened project reaches the database"
            Stop-App
            $script:openProject = ""
        }
        $names = (Get-ToolboxProjects "t62-projects") -join " | "
        Set-Checks @((New-Check "t62-shop in the tray window" ($names -like "*t62-shop*") $names),
            (New-Check "t62-notes in the tray window" ($names -like "*t62-notes*") $names))
    }

    Invoke-T62Way -Id "T62.1" -Title "A click on the project's row in the tray window" -Look "'t62-1'" -Prepare {
        $script:t62Point = Get-T62Row "Open t62-shop, *"
    }

    Invoke-T62Way -Id "T62.2" -Title "Open in New Window in the menu of that row" -Look "'t62-2'" -Prepare {
        $more = Get-T62Row "More actions for t62-shop"
        Send-Click -X $more.X -Y $more.Y
        Wait-Settled "the menu of the row" 1
        if (-not (Invoke-NamedControl "Open in New Window" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 8)) {
            throw "the menu of the row has no 'Open in New Window': $(@($script:seenNames | Select-Object -Unique) -join ', ')"
        }
        $script:t62Point = $script:namedPoint
    }

    Invoke-T62Way -Id "T62.3" -Title "Explorer's entry for the folder" -Look "'t62-3'" -Prepare {
        $entry = Get-T62ExplorerEntry $script:t62Shop
        $script:t62Note = $entry.Note
        Open-T62RunDialog
        Send-Text $entry.Command
    }

    Invoke-T62Way -Id "T62.4" -Title "feathercode <folder> typed in a terminal" -Look "in 't62-4', no question in the terminal" -Prepare {
        Open-T62RunDialog
        Send-Text "cmd /k title t62term"
        Send-Keys "enter"
        if (-not (Wait-Step "the terminal" 15 { (Get-T62Front) -like "*t62term*" })) { throw "no terminal in front: '$(Get-T62Front)'" }
        # Explorer may not yet know the PATH that the installer set.
        Send-Text "set PATH=%PATH%;$($app.Target)\bin"
        Send-Keys "enter"
        Send-Text "feathercode `"$($script:t62Shop)`""
    }

    Invoke-T62Way -Id "T62.5" -Title "A feathercode://file link to the folder" -Look "'t62-5'" -Prepare {
        Open-T62RunDialog
        Send-Text "feathercode://file/$($script:t62Shop.Replace('\', '/').Replace(' ', '%20'))"
    }

    Invoke-T62Way -Id "T62.6" -Title "A click in the tray while the only window has no project" -EmptyWindow -Look "'t62-6'" -Prepare {
        $script:t62Point = Get-T62Row "Open t62-shop, *"
    }

    Invoke-Step -Id "T62.7" -Title "After a click on another project, hung or not, the click on the project itself" -Expect "its hidden window is in front within 20 s, the agent still works, and that click leaves no bin\feathercode.exe" -LimitSec 240 {
        try {
            New-T62HiddenWindow "7"
            $point = Get-T62Row "Open t62-shop, *"
            Start-T62Watch -Key 1 -Name "t62-shop" -Seconds 8
            Send-Click -X $point.X -Y $point.Y
            $other = Receive-T62Watch -Seconds 8
            Close-T62Popup
            $point = Get-T62Row "Open t62-home-7, *"
            Start-T62Watch -Key 1 -Name "t62-home-7"
            Send-Click -X $point.X -Y $point.Y
            $seen = Receive-T62Watch
            Add-Picture "t62-7"
            $own = @($seen.Left | Where-Object { $_ -like "*t62-home-7*" })
            $checks = @(
                (New-Check "a window of Feather with t62-home-7 visible and in front within 20 s" ($seen.Milliseconds -ge 0) "$($seen.Milliseconds) ms (-1: none); in front then: $($seen.Front)"),
                (New-Check "it is the window that was closed" ($seen.Window -eq $script:t62Window) "in front $($seen.Window), closed $($script:t62Window)"),
                (New-Check "no bin\feathercode.exe of this click left" (-not $own) $(if ($own) { $own -join ' | ' } else { "none" })),
                (Get-T62AgentCheck))
            $time = "$(Format-T62Time 't62-home-7' $seen); before it, the click on t62-shop: $($other.Milliseconds) ms (-1: no window within 8 s)"
            Set-T62Verdict $time $checks "'t62-7'"
        } catch {
            Add-Picture "t62-7-stopped"
            throw
        } finally {
            Stop-T62
        }
    }

    Stop-T62
    $script:stepProject = ""
    $script:guestExtraPath = $null
    if (Test-GuestProcess "feathercode-tray") { [void](Invoke-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit" -TimeoutSec 20) }
    Set-GuestSettings
}

# ---------------------------------------------------------------- T63, how fast a row lights up under the pointer
# Measured from outside, so that it also runs with the published 1.1.0: one program in the guest moves
# the pointer and reads the screen. A row is lit when its probe pixel, where the row has only its
# background, differs from its color at rest by 2 or more in a channel. The tray that is measured runs
# without ZED_EXPERIMENTAL_A11Y, as the user's does: building the controls for UI Automation costs time
# in each frame. The places of the rows come from one opened with it.

$script:t63Folder = "C:\vmtest\t63"

# C# 5, which is what Add-Type of Windows PowerShell compiles.
$script:t63Source = @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class Sampler
{
    [StructLayout(LayoutKind.Sequential)] struct MouseInput { public int X, Y; public uint Data, Flags, Time; public IntPtr Extra; }
    [StructLayout(LayoutKind.Sequential)] struct KeyInput { public ushort Key, Scan; public uint Flags, Time; public IntPtr Extra; }
    [StructLayout(LayoutKind.Explicit)] struct InputData { [FieldOffset(0)] public MouseInput Mouse; [FieldOffset(0)] public KeyInput Keyboard; }
    [StructLayout(LayoutKind.Sequential)] struct Input { public uint Type; public InputData Data; }
    [StructLayout(LayoutKind.Sequential)] struct BitmapHeader { public int Size, Width, Height; public short Planes, Bits; public int Compression, ImageSize, XPerMeter, YPerMeter, Used, Important; }
    [StructLayout(LayoutKind.Sequential)] struct Area { public int Left, Top, Right, Bottom; }
    delegate bool EachWindow(IntPtr window, IntPtr data);

    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern uint SendInput(uint count, Input[] inputs, int size);
    [DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr window);
    [DllImport("user32.dll")] static extern bool EnumWindows(EachWindow each, IntPtr data);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr window, out Area area);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleDC(IntPtr context);
    [DllImport("gdi32.dll")] static extern IntPtr CreateDIBSection(IntPtr context, ref BitmapHeader header, uint usage, out IntPtr bits, IntPtr section, uint offset);
    [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr context, IntPtr item);
    [DllImport("gdi32.dll")] static extern bool BitBlt(IntPtr to, int x, int y, int width, int height, IntPtr from, int fromX, int fromY, uint operation);
    [DllImport("gdi32.dll")] static extern bool GdiFlush();
    [DllImport("gdi32.dll")] static extern int GetDeviceCaps(IntPtr context, int index);
    [DllImport("kernel32.dll")] static extern bool QueryPerformanceCounter(out long count);
    [DllImport("kernel32.dll")] static extern bool QueryPerformanceFrequency(out long frequency);
    [DllImport("winmm.dll")] static extern uint timeBeginPeriod(uint milliseconds);
    [DllImport("dwmapi.dll")] static extern int DwmGetCompositionTimingInfo(IntPtr window, IntPtr timing);

    static long frequency, origin;
    static IntPtr screen;
    static readonly StringBuilder samples = new StringBuilder("set,trial,row,t_ms,capture_ms,pointer_y,pixels\r\n");
    static readonly StringBuilder trials = new StringBuilder("set,trial,row,name,latency_ms,at_ms,note\r\n");
    static readonly List<double> captures = new List<double>();
    static readonly List<string> info = new List<string>();
    static readonly Dictionary<string, string> job = new Dictionary<string, string>();
    static readonly List<Row> rows = new List<Row>();
    static readonly List<string[]> pairs = new List<string[]>();

    class Row { public string Name; public int Top, Bottom, Middle, Rest, Hover; }

    // A column one pixel wide, copied from the screen.
    class Strip
    {
        readonly int left, top, height;
        readonly IntPtr memory, bits;
        public int[] Pixels;
        public double Before, After;

        public Strip(int left, int top, int height)
        {
            this.left = left; this.top = top; this.height = height;
            var header = new BitmapHeader();
            header.Size = Marshal.SizeOf(typeof(BitmapHeader));
            header.Width = 1; header.Height = -height; header.Planes = 1; header.Bits = 32;
            memory = CreateCompatibleDC(screen);
            var bitmap = CreateDIBSection(screen, ref header, 0, out bits, IntPtr.Zero, 0);
            if (bitmap == IntPtr.Zero) throw new InvalidOperationException("no bitmap for the strip");
            SelectObject(memory, bitmap);
            Pixels = new int[height];
        }

        public void Capture()
        {
            Before = Now();
            if (!BitBlt(memory, 0, 0, 1, height, screen, left, top, 0x00CC0020)) throw new InvalidOperationException("BitBlt failed");
            GdiFlush();
            Marshal.Copy(bits, Pixels, 0, height);
            After = Now();
            captures.Add(After - Before);
        }

        public int At(int y) { return Pixels[y - top] & 0xFFFFFF; }
        public int Top { get { return top; } }
        public int Height { get { return height; } }
    }

    static double Now()
    {
        long count;
        QueryPerformanceCounter(out count);
        return (count - origin) * 1000.0 / frequency;
    }

    static string Number(double value) { return value.ToString("F2", CultureInfo.InvariantCulture); }
    static int Integer(string key) { return int.Parse(job[key], CultureInfo.InvariantCulture); }
    static int[] Integers(string text)
    {
        var parts = text.Split(',');
        var values = new int[parts.Length];
        for (var index = 0; index < parts.Length; index++) values[index] = int.Parse(parts[index], CultureInfo.InvariantCulture);
        return values;
    }

    static int Difference(int first, int second)
    {
        var red = Math.Abs(((first >> 16) & 255) - ((second >> 16) & 255));
        var green = Math.Abs(((first >> 8) & 255) - ((second >> 8) & 255));
        var blue = Math.Abs((first & 255) - (second & 255));
        return Math.Max(red, Math.Max(green, blue));
    }

    static void Send(Input input)
    {
        if (SendInput(1, new[] { input }, Marshal.SizeOf(typeof(Input))) != 1) throw new InvalidOperationException("Windows refused the input");
    }

    static void Mouse(int x, int y, uint flags)
    {
        var width = GetSystemMetrics(0);
        var height = GetSystemMetrics(1);
        var input = new Input();
        input.Data.Mouse.X = (int)(((long)x * 65535 + (width - 1) / 2) / (width - 1));
        input.Data.Mouse.Y = (int)(((long)y * 65535 + (height - 1) / 2) / (height - 1));
        input.Data.Mouse.Flags = flags;
        Send(input);
    }

    // Move and absolute: a real WM_MOUSEMOVE.
    static void Move(int x, int y) { Mouse(x, y, 0x8001); }

    static void Key(ushort key, bool up)
    {
        var input = new Input();
        input.Type = 1;
        input.Data.Keyboard.Key = key;
        input.Data.Keyboard.Flags = up ? 2u : 0u;
        Send(input);
    }

    static void MoveOutside()
    {
        var outside = Integers(job["outside"]);
        Move(outside[0], outside[1]);
    }

    static Strip RowStrip(int x)
    {
        var top = int.MaxValue;
        var bottom = int.MinValue;
        foreach (var row in rows) { top = Math.Min(top, row.Middle); bottom = Math.Max(bottom, row.Middle); }
        return new Strip(x, top, bottom - top + 1);
    }

    static void Record(string set, int trial, int row, double time, int pointer, Strip strip)
    {
        samples.Append(set).Append(',').Append(trial).Append(',').Append(row).Append(',').Append(Number(time)).Append(',')
            .Append(Number(strip.After - strip.Before)).Append(',').Append(pointer).Append(',');
        // One pixel of a row, beside its tip.
        if (strip.Height == 1) samples.Append(strip.At(strip.Top).ToString("X6"));
        else for (var index = 0; index < rows.Count; index++)
        {
            if (index > 0) samples.Append(' ');
            var y = rows[index].Middle;
            if (y >= strip.Top && y < strip.Top + strip.Height) samples.Append(strip.At(y).ToString("X6"));
        }
        samples.Append("\r\n");
    }

    static void Trial(string set, int trial, int row, string name, string latency, string at, string note)
    {
        trials.Append(set).Append(',').Append(trial).Append(',').Append(row).Append(",\"").Append(name.Replace("\"", "\"\""))
            .Append("\",").Append(latency).Append(',').Append(at).Append(',').Append(note).Append("\r\n");
    }

    static bool WaitRest(Strip strip, double limit)
    {
        var end = Now() + limit;
        while (true)
        {
            strip.Capture();
            var rest = true;
            foreach (var row in rows) if (Difference(strip.At(row.Middle), row.Rest) >= 2) rest = false;
            if (rest) return true;
            if (Now() >= end) return false;
            Thread.Sleep(5);
        }
    }

    // The color of each row at rest and under a pointer that stays, and how long that one took. It
    // also says whether the probe works: a row that never lights here is not measured.
    static void Calibrate(Strip strip, int pointer)
    {
        MoveOutside();
        Thread.Sleep(900);
        strip.Capture();
        foreach (var row in rows) row.Rest = strip.At(row.Middle);
        var measurable = 0;
        for (var index = 0; index < rows.Count; index++)
        {
            var row = rows[index];
            MoveOutside();
            Thread.Sleep(300);
            var start = Now();
            Move(pointer, row.Middle);
            var latency = -1.0;
            while (latency < 0 && Now() - start < 1500)
            {
                strip.Capture();
                Record("calibration", 1, index, strip.After - start, row.Middle, strip);
                if (Difference(strip.At(row.Middle), row.Rest) >= 2) latency = strip.After - start;
                Thread.Sleep(1);
            }
            if (latency >= 0)
            {
                measurable++;
                Thread.Sleep(100);
                strip.Capture();
                row.Hover = strip.At(row.Middle);
            }
            Trial("calibration", 1, index, row.Name, Number(latency), "", "");
            info.Add("color" + index + "=" + row.Rest + "," + row.Hover);
        }
        info.Add("rows_measurable=" + measurable);
        MoveOutside();
        Thread.Sleep(700);
    }

    // The pointer enters one row from outside and rests: 250 ms, and until 900 ms while the row is
    // not lit, before it is called never lit.
    static void Single(Strip strip, int pointer)
    {
        var set = job["set"];
        var repeats = job.ContainsKey("repeats") ? Integer("repeats") : 0;
        var seconds = job.ContainsKey("seconds") ? Integer("seconds") : 0;
        var random = new Random(7);
        var end = Now() + seconds * 1000.0;
        for (var trial = 1; seconds > 0 ? Now() < end : trial <= repeats; trial++)
        {
            for (var index = 0; index < rows.Count; index++)
            {
                if (seconds > 0 && Now() >= end) break;
                var row = rows[index];
                MoveOutside();
                var rested = WaitRest(strip, 600);
                // Not in step with the screen.
                Thread.Sleep(150 + random.Next(17));
                strip.Capture();
                if (Difference(strip.At(row.Middle), row.Rest) >= 2)
                {
                    Trial(set, trial, index, row.Name, "", "", "lit before the pointer came");
                    continue;
                }
                var start = Now();
                Move(pointer, row.Middle);
                var latency = -1.0;
                while (Now() - start < 250 || (latency < 0 && Now() - start < 900))
                {
                    strip.Capture();
                    Record(set, trial, index, strip.After - start, row.Middle, strip);
                    if (latency < 0 && Difference(strip.At(row.Middle), row.Rest) >= 2) latency = strip.After - start;
                    Thread.Sleep(1);
                }
                Trial(set, trial, index, row.Name, Number(latency), "", rested ? "" : "another row was still lit");
            }
        }
    }

    // Over the whole list in steps of 8 ms. The pointer is moved by a thread of its own, so that a
    // slow capture does not slow it.
    static void Sweep(Strip strip, int pointer)
    {
        var repeats = Integer("repeats");
        var top = rows[0].Top - 14;
        var bottom = rows[rows.Count - 1].Bottom + 14;
        foreach (var duration in Integers(job["durations"]))
        {
            var set = job["set"] + " " + duration + " ms";
            for (var trial = 1; trial <= repeats; trial++)
            {
                MoveOutside();
                WaitRest(strip, 800);
                Thread.Sleep(400);
                var moves = new List<double[]>();
                var begin = Now() + 30;
                var length = duration;
                var mover = new Thread(delegate ()
                {
                    var steps = (int)Math.Ceiling(length / 8.0);
                    for (var step = 0; step <= steps; step++)
                    {
                        var passed = Math.Min(step * 8.0, length);
                        while (Now() < begin + passed) { if (begin + passed - Now() > 2) Thread.Sleep(1); }
                        var y = top + (int)Math.Round((bottom - top) * passed / length);
                        var at = Now();
                        Move(pointer, y);
                        moves.Add(new[] { at, y });
                    }
                });
                mover.Priority = ThreadPriority.Highest;
                var lit = new double[rows.Count];
                for (var index = 0; index < lit.Length; index++) lit[index] = -1;
                mover.Start();
                var tail = 0.0;
                while (true)
                {
                    if (!mover.IsAlive)
                    {
                        if (tail == 0) tail = Now() + 300;
                        if (Now() > tail) break;
                    }
                    strip.Capture();
                    Record(set, trial, -1, strip.After - begin, -1, strip);
                    for (var index = 0; index < rows.Count; index++)
                        if (lit[index] < 0 && Difference(strip.At(rows[index].Middle), rows[index].Rest) >= 2) lit[index] = strip.After;
                    Thread.Sleep(1);
                }
                mover.Join();
                for (var index = 0; index < rows.Count; index++)
                {
                    var crossed = -1.0;
                    foreach (var move in moves)
                        if (move[1] >= rows[index].Top && move[1] < rows[index].Bottom) { crossed = move[0]; break; }
                    if (crossed < 0) { Trial(set, trial, index, rows[index].Name, "", "", "no move inside it"); continue; }
                    var latency = lit[index] >= crossed ? lit[index] - crossed : -1.0;
                    Trial(set, trial, index, rows[index].Name, Number(latency), Number(crossed - begin), "");
                }
            }
        }
        MoveOutside();
    }

    // Clicks the icon of the tray, waits for the window, shows the page Projects and then moves from
    // row to row.
    static void Cold(Strip strip, int pointer)
    {
        var name = job["process"];
        var before = new HashSet<int>();
        foreach (var process in Process.GetProcessesByName(name)) before.Add(process.Id);
        var icon = Integers(job["icon"]);
        Move(icon[0], icon[1]);
        Thread.Sleep(200);
        Mouse(icon[0], icon[1], 0x8003);
        Mouse(icon[0], icon[1], 0x8005);
        var clicked = Now();
        var window = IntPtr.Zero;
        var others = new HashSet<int>();
        EachWindow look = delegate (IntPtr candidate, IntPtr data)
        {
            Area area;
            uint owner;
            if (!IsWindowVisible(candidate) || !GetWindowRect(candidate, out area) || area.Right - area.Left <= 200) return true;
            GetWindowThreadProcessId(candidate, out owner);
            var id = (int)owner;
            if (before.Contains(id) || others.Contains(id)) return true;
            try
            {
                if (Process.GetProcessById(id).ProcessName != name) { others.Add(id); return true; }
            }
            catch (ArgumentException) { return true; }
            window = candidate;
            return false;
        };
        while (window == IntPtr.Zero && Now() - clicked < 15000) { EnumWindows(look, IntPtr.Zero); Thread.Sleep(1); }
        if (window == IntPtr.Zero) throw new InvalidOperationException("no tray window 15 s after the click");
        var visible = Now();
        info.Add("click_to_window_ms=" + Number(visible - clicked));
        while (GetForegroundWindow() != window && Now() - visible < 1000) Thread.Sleep(1);
        // Ctrl+2, the page Projects.
        Key(0x11, false); Key(0x32, false); Key(0x32, true); Key(0x11, true);
        var keyed = Now();
        info.Add("key_after_window_ms=" + Number(keyed - visible));

        var set = job["set"];
        var interval = Integer("interval");
        var end = visible + Integer("seconds") * 1000.0;
        var next = keyed;
        var drawn = -1.0;
        var first = -1.0;
        var moves = 0;
        var current = -1;
        var moved = 0.0;
        var latency = -1.0;
        var wasDrawn = false;
        while (Now() < end)
        {
            if (Now() >= next)
            {
                if (current >= 0)
                    Trial(set, moves, current, rows[current].Name, Number(latency), Number(moved - visible), wasDrawn ? "list drawn" : "list not yet drawn");
                current = moves % rows.Count;
                moves++;
                latency = -1;
                wasDrawn = drawn >= 0;
                moved = Now();
                Move(pointer, rows[current].Middle);
                next += interval;
            }
            strip.Capture();
            Record(set, moves, current, strip.After - visible, current < 0 ? -1 : rows[current].Middle, strip);
            var all = true;
            foreach (var row in rows)
            {
                var pixel = strip.At(row.Middle);
                var isLit = Difference(pixel, row.Hover) <= 2 && Difference(pixel, row.Rest) >= 2;
                if (!isLit && Difference(pixel, row.Rest) >= 2) all = false;
                if (isLit && first < 0) first = strip.After - visible;
            }
            if (all && drawn < 0) drawn = strip.After - visible;
            if (current >= 0 && latency < 0)
            {
                var pixel = strip.At(rows[current].Middle);
                if (Difference(pixel, rows[current].Hover) <= 2 && Difference(pixel, rows[current].Rest) >= 2) latency = strip.After - moved;
            }
            Thread.Sleep(1);
        }
        if (current >= 0)
            Trial(set, moves, current, rows[current].Name, Number(latency), Number(moved - visible), wasDrawn ? "list drawn" : "list not yet drawn");
        info.Add("list_drawn_ms=" + Number(drawn));
        info.Add("first_lit_ms=" + Number(first));
        MoveOutside();
    }

    static int[] Grab(Area area)
    {
        using (var picture = new Bitmap(area.Right - area.Left, area.Bottom - area.Top, PixelFormat.Format32bppRgb))
        {
            using (var canvas = Graphics.FromImage(picture))
                canvas.CopyFromScreen(area.Left, area.Top, 0, 0, picture.Size);
            var data = picture.LockBits(new Rectangle(0, 0, picture.Width, picture.Height), ImageLockMode.ReadOnly, PixelFormat.Format32bppRgb);
            var pixels = new int[picture.Width * picture.Height];
            Marshal.Copy(data.Scan0, pixels, 0, pixels.Length);
            picture.UnlockBits(data);
            return pixels;
        }
    }

    static void Save(Area area, int[] pixels, string file)
    {
        using (var picture = new Bitmap(area.Right - area.Left, area.Bottom - area.Top, PixelFormat.Format32bppRgb))
        {
            var data = picture.LockBits(new Rectangle(0, 0, picture.Width, picture.Height), ImageLockMode.WriteOnly, PixelFormat.Format32bppRgb);
            Marshal.Copy(pixels, 0, data.Scan0, pixels.Length);
            picture.UnlockBits(data);
            picture.Save(file, ImageFormat.Png);
        }
    }

    // What the hover of the row alone changes: a part of the way from its color at rest to the other.
    static bool Explained(int before, int after, Row row)
    {
        for (var shift = 0; shift <= 16; shift += 8)
        {
            var change = ((after >> shift) & 255) - ((before >> shift) & 255);
            var hover = ((row.Hover >> shift) & 255) - ((row.Rest >> shift) & 255);
            if (change < Math.Min(0, hover) - 2 || change > Math.Max(0, hover) + 2) return false;
        }
        return true;
    }

    // Where the tip is: what changed between the two pictures and is not the hover of its row.
    static bool FindTip(Area window, int[] early, int[] late, Row row, out Area tip)
    {
        tip = new Area { Left = int.MaxValue, Top = int.MaxValue, Right = int.MinValue, Bottom = int.MinValue };
        var width = window.Right - window.Left;
        for (var index = 0; index < late.Length; index++)
        {
            var before = early[index] & 0xFFFFFF;
            var after = late[index] & 0xFFFFFF;
            if (Difference(before, after) < 2) continue;
            var x = window.Left + index % width;
            var y = window.Top + index / width;
            if (y >= row.Top && y < row.Bottom && Explained(before, after, row)) continue;
            tip.Left = Math.Min(tip.Left, x); tip.Right = Math.Max(tip.Right, x + 1);
            tip.Top = Math.Min(tip.Top, y); tip.Bottom = Math.Max(tip.Bottom, y + 1);
        }
        return tip.Right - tip.Left > 40 && tip.Bottom - tip.Top > 14;
    }

    static bool Inside(Area area, int x, int y) { return x >= area.Left - 2 && x < area.Right + 2 && y >= area.Top - 2 && y < area.Bottom + 2; }

    // For a short and for a long name: rest until the tip shows, then go down to the next row,
    // through the place of the tip and beside it.
    static void Tip(int pointer)
    {
        var bounds = Integers(job["window"]);
        var window = new Area { Left = bounds[0], Top = bounds[1], Right = bounds[2], Bottom = bounds[3] };
        var repeats = Integer("repeats");
        foreach (var pair in pairs)
        {
            var label = pair[0];
            var above = rows[int.Parse(pair[1], CultureInfo.InvariantCulture)];
            var index = int.Parse(pair[2], CultureInfo.InvariantCulture);
            var target = rows[index];

            MoveOutside();
            Thread.Sleep(900);
            Move(pointer, above.Middle);
            Thread.Sleep(250);
            var early = Grab(window);
            Thread.Sleep(950);
            var late = Grab(window);
            Save(window, late, job["path"] + "." + label + ".png");
            Area tip;
            var shows = FindTip(window, early, late, above, out tip);
            var where = (tip.Top + tip.Bottom) / 2 >= above.Top && (tip.Top + tip.Bottom) / 2 < above.Bottom ? "over its own row" : "over another row";
            info.Add("tip_" + label + "=" + (shows ? where + " (" + tip.Left + "," + tip.Top + " to " + tip.Right + "," + tip.Bottom + "; its row is " + above.Top + " to " + above.Bottom + ")" : "none"));

            var ways = shows ? new[] { "through", "beside" } : new[] { "plain" };
            foreach (var way in ways)
            {
                var x = pointer;
                var y = target.Middle;
                if (way == "through")
                {
                    x = Math.Max(Integer("x") + 12, Math.Min((tip.Left + tip.Right) / 2, Integer("xright") - 40));
                    var from = Math.Max(tip.Top, target.Top);
                    var to = Math.Min(tip.Bottom, target.Bottom);
                    if (from < to) y = (from + to) / 2;
                }
                else if (way == "beside")
                {
                    if (tip.Left - Integer("x") > 24) x = (Integer("x") + tip.Left) / 2;
                    else if (Integer("xright") - tip.Right > 24) x = (tip.Right + Integer("xright")) / 2;
                    else { info.Add("skipped_" + label + "_beside=the tip covers the whole width"); continue; }
                }
                var probeX = Integer("x");
                var probeY = target.Middle;
                if (shows && Inside(tip, probeX, probeY)) probeX = Integer("xright");
                if (shows && Inside(tip, probeX, probeY))
                {
                    probeX = Integer("x");
                    probeY = (Math.Max(tip.Bottom + 3, target.Top) + target.Bottom - 4) / 2;
                    if (probeY <= tip.Bottom + 2 || probeY >= target.Bottom - 3)
                    {
                        info.Add("skipped_" + label + "_" + way + "=no background of the row is outside the tip");
                        continue;
                    }
                }
                var strip = new Strip(probeX, probeY, 1);
                var path = new List<int[]>();
                for (var step = 1; step <= 3; step++) path.Add(new[] { pointer + (x - pointer) * step / 3, above.Middle });
                for (var step = 1; step <= 6; step++) path.Add(new[] { x, above.Middle + (y - above.Middle) * step / 6 });
                for (var trial = 1; trial <= repeats; trial++)
                {
                    MoveOutside();
                    Thread.Sleep(900);
                    Move(pointer, above.Middle);
                    Thread.Sleep(1200);
                    strip.Capture();
                    var rest = strip.At(probeY);
                    var entered = -1.0;
                    var latency = -1.0;
                    var set = label + " " + way;
                    foreach (var point in path)
                    {
                        if (entered < 0 && point[1] >= target.Top && point[1] < target.Bottom) entered = Now();
                        Move(point[0], point[1]);
                        strip.Capture();
                        if (entered >= 0) Record(set, trial, index, strip.After - entered, point[1], strip);
                        if (entered >= 0 && latency < 0 && Difference(strip.At(probeY), rest) >= 2) latency = strip.After - entered;
                        Thread.Sleep(8);
                    }
                    while (entered >= 0 && latency < 0 && Now() - entered < 1200)
                    {
                        strip.Capture();
                        Record(set, trial, index, strip.After - entered, y, strip);
                        if (Difference(strip.At(probeY), rest) >= 2) latency = strip.After - entered;
                        Thread.Sleep(1);
                    }
                    Trial(set, trial, index, target.Name, entered < 0 ? "" : Number(latency), "", entered < 0 ? "the path did not reach the row" : "");
                }
            }
        }
        MoveOutside();
    }

    // Finds the rows of a list that gives UI Automation no names, by what lights under the pointer.
    static void Scan(int pointer)
    {
        var from = Integer("from");
        var to = Integer("to");
        var strip = new Strip(Integer("x"), from, to - from);
        MoveOutside();
        Thread.Sleep(900);
        strip.Capture();
        var rest = (int[])strip.Pixels.Clone();
        Func<int, bool> differs = y => Difference(strip.Pixels[y - from] & 0xFFFFFF, rest[y - from] & 0xFFFFFF) >= 2;
        var found = new List<int[]>();
        for (var y = from + 2; y < to && found.Count < 8; y += 5)
        {
            var start = Now();
            Move(pointer, y);
            strip.Capture();
            while (!differs(y) && Now() - start < 250) { Thread.Sleep(5); strip.Capture(); }
            if (!differs(y)) continue;
            Thread.Sleep(60);
            strip.Capture();
            if (!differs(y)) continue;
            var top = y;
            var bottom = y;
            while (top - 1 >= from && differs(top - 1)) top--;
            while (bottom + 1 < to && differs(bottom + 1)) bottom++;
            if (bottom - top < 10 || bottom - top > 80 || found.Exists(band => Math.Abs(band[0] - top) < 6)) continue;
            found.Add(new[] { top, bottom + 1 });
            info.Add("band" + (found.Count - 1) + "=" + top + "," + (bottom + 1));
        }
        MoveOutside();
    }

    static void Timing()
    {
        var timing = Marshal.AllocHGlobal(296);
        for (var offset = 0; offset < 296; offset += 4) Marshal.WriteInt32(timing, offset, 0);
        // The size of DWM_TIMING_INFO.
        Marshal.WriteInt32(timing, 0, 292);
        var result = DwmGetCompositionTimingInfo(IntPtr.Zero, timing);
        var caps = GetDeviceCaps(screen, 116);
        double rate = caps;
        if (result == 0)
        {
            var numerator = (uint)Marshal.ReadInt32(timing, 4);
            var denominator = (uint)Marshal.ReadInt32(timing, 8);
            if (denominator != 0) rate = (double)numerator / denominator;
        }
        info.Add("refresh_hz=" + Number(rate));
        info.Add("refresh_from=" + (result == 0 ? "DwmGetCompositionTimingInfo" : "GetDeviceCaps, DWM gave 0x" + result.ToString("X8")));
        info.Add("processors=" + Environment.ProcessorCount);
        Marshal.FreeHGlobal(timing);
    }

    static void Run()
    {
        var mode = job["mode"];
        Timing();
        var pointer = Integer("pointer");
        if (mode == "scan") { Scan(pointer); return; }
        var strip = RowStrip(Integer("x"));
        if (mode == "cold") { Cold(strip, pointer); return; }
        Calibrate(strip, pointer);
        if (mode == "single") Single(strip, pointer);
        else if (mode == "sweep") Sweep(strip, pointer);
        else if (mode == "tip") Tip(pointer);
    }

    public static void Main(string[] arguments)
    {
        var path = arguments[0];
        var status = "done";
        try
        {
            SetProcessDPIAware();
            timeBeginPeriod(1);
            QueryPerformanceFrequency(out frequency);
            QueryPerformanceCounter(out origin);
            screen = GetDC(IntPtr.Zero);
            job["path"] = path;
            foreach (var line in File.ReadAllLines(path))
            {
                var equals = line.IndexOf('=');
                if (equals < 0) continue;
                var key = line.Substring(0, equals);
                var value = line.Substring(equals + 1);
                if (key == "row")
                {
                    var parts = value.Split(new[] { ',' }, 6);
                    var row = new Row();
                    row.Top = int.Parse(parts[0]); row.Bottom = int.Parse(parts[1]); row.Middle = int.Parse(parts[2]);
                    row.Rest = int.Parse(parts[3]); row.Hover = int.Parse(parts[4]); row.Name = parts[5];
                    rows.Add(row);
                }
                else if (key == "pair") pairs.Add(value.Split(','));
                else job[key] = value;
            }
            Run();
        }
        catch (Exception error)
        {
            status = "error=" + error.Message.Replace("\r", " ").Replace("\n", " ");
        }
        captures.Sort();
        if (captures.Count > 0)
        {
            info.Add("captures=" + captures.Count);
            info.Add("capture_median_ms=" + Number(captures[(captures.Count - 1) / 2]));
            info.Add("capture_p95_ms=" + Number(captures[(int)Math.Ceiling(captures.Count * 0.95) - 1]));
            info.Add("capture_max_ms=" + Number(captures[captures.Count - 1]));
        }
        File.WriteAllText(path + ".samples.csv", samples.ToString());
        File.WriteAllText(path + ".trials.csv", trials.ToString());
        info.Add(status);
        File.WriteAllText(path + ".info.tmp", string.Join("\r\n", info.ToArray()) + "\r\n");
        File.Delete(path + ".info.txt");
        File.Move(path + ".info.tmp", path + ".info.txt");
    }
}
'@

function Install-T63Sampler {
    $source = "$($script:t63Folder)\sampler63.cs"
    $program = "$($script:t63Folder)\sampler63.exe"
    [void](Invoke-GuestCode -Code "Get-Process sampler63 -ErrorAction SilentlyContinue | Stop-Process -Force; New-Item -ItemType Directory -Force '$($script:t63Folder)' | Out-Null; Remove-Item '$program' -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestFile $source $script:t63Source
    # A windows application: a console would take the focus, and the tray window closes without it.
    $said = Invoke-GuestCode -Code "Add-Type -TypeDefinition ([IO.File]::ReadAllText('$source')) -ReferencedAssemblies System.Drawing -OutputType WindowsApplication -OutputAssembly '$program'; `"built=`$(Test-Path '$program')`"" -TimeoutSec 150
    if ($said -notmatch 'built=True') { throw "the sampler was not built: $said" }
}

# Runs the sampler on one job, and brings its samples and trials into the report's logs\t63.
function Invoke-T63Sampler {
    param([string]$Name, [string[]]$Job, [double]$Seconds, [switch]$Tray)
    $path = "$($script:t63Folder)\$Name.job"
    Set-GuestFile $path ($Job -join "`n")
    [void](Invoke-GuestCode -Code "Remove-Item '$path.info.txt' -Force -ErrorAction SilentlyContinue; Start-Process '$($script:t63Folder)\sampler63.exe' -ArgumentList '$path'" -InProcess)
    # Not asked about while it measures: each question takes processor time from the guest.
    Hold-For $Seconds -Reason "T63: the sampler measures"
    $read = Wait-GuestFile "$path.info.txt" '(?m)^(done|error=)' 90
    if (-not $read.Ok) { throw "the sampler did not end: $Name" }
    $info = @{}
    foreach ($line in "$($read.Value)" -split "`r?`n") { if ($line -match '^(\w+)=(.*)$') { $info[$Matches[1]] = $Matches[2] } }
    if ($info.ContainsKey("error")) { throw "the sampler of ${Name}: $($info.error)" }
    if ($Tray -and -not (Get-TrayPopupWindow)) { throw "the tray window closed while $Name measured it" }
    New-Item -ItemType Directory -Force (Join-Path $logs "t63") | Out-Null
    foreach ($kind in "samples", "trials") { Copy-FromGuest -GuestPath "$path.$kind.csv" -Destination (Join-Path $logs "t63\$Name-$kind.csv") }
    [pscustomobject]@{ Info = $info; Trials = @(Import-Csv (Join-Path $logs "t63\$Name-trials.csv")) }
}

function Format-T63Stats {
    param([object[]]$Trials, [string]$Label, [double]$Frame)
    $counted = @($Trials | Where-Object { $_.latency_ms -ne "" })
    $lit = @($counted | ForEach-Object { [double]$_.latency_ms } | Where-Object { $_ -ge 0 } | Sort-Object)
    $never = $counted.Count - $lit.Count
    if (-not $lit.Count) { return "$($Label): count $($counted.Count), never lit $never" }
    $median = $lit[[int][math]::Floor(($lit.Count - 1) / 2)]
    $high = $lit[[int][math]::Ceiling(0.95 * $lit.Count) - 1]
    "$($Label): count $($counted.Count), median $median ms ($([math]::Round($median / $Frame, 1)) frames), 95th percentile $high ms, maximum $($lit[-1]) ms, never lit $never"
}

# The numbers of a run, set by set. It passes when something was measured, whatever the times are.
function Set-T63Verdict {
    param([object]$Run, [string[]]$Sets, [string]$Note = "")
    $info = $Run.Info
    $rate = [double]"0$($info.refresh_hz)"
    if ($rate -le 0) { $rate = 60 }
    $lines = @()
    $table = @()
    foreach ($set in $Sets) {
        $trials = @($Run.Trials | Where-Object { $_.set -eq $set })
        $lines += Format-T63Stats $trials $set (1000 / $rate)
        $never = @($trials | Where-Object { $_.latency_ms -ne "" -and [double]$_.latency_ms -lt 0 } | ForEach-Object { $_.name } | Select-Object -Unique)
        if ($never) { $lines[-1] += " (rows: $(($never | ForEach-Object { ($_ -replace '^Open ', '') -replace ',.*$', '' }) -join ', '))" }
        foreach ($row in $trials | Group-Object name) { $table += "$set | $(Format-T63Stats $row.Group $row.Name (1000 / $rate))" }
    }
    $calibration = @($Run.Trials | Where-Object { $_.set -eq "calibration" })
    if ($calibration) { $lines += Format-T63Stats $calibration "a pointer that stays, once a row" (1000 / $rate) }
    $measured = @($Run.Trials | Where-Object { $_.set -ne "calibration" -and $_.latency_ms -ne "" })
    $ok = $measured.Count -and "$($info.rows_measurable)" -ne "0"
    $context = "one capture: median $($info.capture_median_ms) ms, 95th percentile $($info.capture_p95_ms) ms, maximum $($info.capture_max_ms) ms; refresh $rate Hz (from $($info.refresh_from)); $($info.processors) processors"
    Set-Verdict -Status $(if ($ok) { "pass" } else { "fail" }) -Observed "$($lines -join '; '). $context. $Note" -Output ($table -join "`n")
}

# The controls of a process with these names, with their edges in pixels of the screen.
function Get-T63Controls {
    param([string]$Process, [string[]]$Like, [int]$TimeoutSec = 10)
    $code = $script:GuestTypes + "`n" + @'
[void][VmTest.Windows]::SetProcessDPIAware()
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$automation = [System.Windows.Automation.AutomationElement]
$everything = [System.Windows.Automation.Condition]::TrueCondition
$patterns = @(__LIKE__)
$deadline = (Get-Date).AddSeconds(__TIMEOUT__)
do {
    $ids = @(Get-Process -Name '__PROCESS__' -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($window in $automation::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $everything)) {
        if ($ids -notcontains $window.Current.ProcessId) { continue }
        foreach ($element in $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $everything)) {
            $name = $element.Current.Name -replace '\s+', ' '
            if (-not @($patterns | Where-Object { $name -like $_ }).Count) { continue }
            $area = $element.Current.BoundingRectangle
            if (-not $area.IsEmpty) { $lines.Add("control=$([int]$area.Left)|$([int]$area.Top)|$([int]$area.Right)|$([int]$area.Bottom)|$name") }
        }
    }
    if (-not $lines.Count) { Start-Sleep -Milliseconds 400 }
} while (-not $lines.Count -and (Get-Date) -lt $deadline)
$lines
'listed'
'@.Replace('__LIKE__', (@($Like | ForEach-Object { "'$_'" }) -join ", ")).Replace('__TIMEOUT__', "$TimeoutSec").Replace('__PROCESS__', $Process)
    $said = Invoke-GuestCode -Code $code
    if ($said -notmatch '(?m)^listed') { throw "the guest did not list the controls: $said" }
    @([regex]::Matches($said, '(?m)^control=(-?\d+)\|(-?\d+)\|(-?\d+)\|(-?\d+)\|(.*?)\s*$') | ForEach-Object {
            [pscustomobject]@{ Left = [int]$_.Groups[1].Value; Top = [int]$_.Groups[2].Value; Right = [int]$_.Groups[3].Value; Bottom = [int]$_.Groups[4].Value; Name = $_.Groups[5].Value }
        })
}

# The tray program, without its popup. -Named: with the variable that gives UI Automation the
# controls.
function Restart-T63Tray {
    param([switch]$Named)
    Close-T62Popup
    if ($Named) { Restart-GuestTray; return }
    $tray = "$($app.Target)\tools\feathercode-tray.exe"
    if (Test-GuestProcess "feathercode-tray") {
        [void](Invoke-GuestExe -Exe $tray -Arguments "--quit" -TimeoutSec 20)
        [void](Wait-GuestProcessGone -Name "feathercode-tray" -TimeoutSec 20)
    }
    [void](Invoke-GuestCode -Code "Remove-Item Env:ZED_EXPERIMENTAL_A11Y -ErrorAction SilentlyContinue; Start-Process '$tray'")
    Wait-Settled "the icon" 3
    if (-not (Test-GuestProcess "feathercode-tray")) { throw "the tray program did not stay" }
}

function Open-T63Popup {
    param([switch]$Projects)
    Open-TrayByIcon
    if ($Projects) { Show-TrayProjects $script:popup }
}

# Where the rows of a page of the tray window are, from a popup that names its controls. It leaves
# the tray running without the names, and no popup.
function Get-T63Layout {
    param([ValidateSet("projects", "tools")][string]$Page)
    if ($script:t63Layouts.ContainsKey($Page)) { return $script:t63Layouts[$Page] }
    Restart-T63Tray -Named
    Open-T63Popup -Projects:($Page -eq "projects")
    $open = if ($Page -eq "projects") { @("Open t63-*, *") } else { @("Open Feather, *", "Open *Claude Code in *") }
    $side = if ($Page -eq "projects") { "More actions for t63-*" } else { "Stop *" }
    $controls = @(Get-T63Controls "feathercode-tray" (@($open) + $side))
    $popup = Get-TrayPopupWindow
    $rows = @($controls | Where-Object { $name = $_.Name; @($open | Where-Object { $name -like $_ }).Count -and $_.Bottom -le $popup.Bottom } | Sort-Object Top)
    Add-Picture "t63-rows-$Page"
    if (-not $rows) { throw "the tray window has no rows on the page ${Page}: $(@($controls.Name) -join ', ')" }
    $right = [int](@($controls | Where-Object { $_.Name -like $side } | ForEach-Object { $_.Right }) | Measure-Object -Maximum).Maximum
    if (-not $right) { $right = $rows[0].Right }
    $layout = [pscustomobject]@{
        Rows    = $rows
        Left    = $rows[0].Left
        Pointer = $rows[0].Left + [int](($rows[0].Right - $rows[0].Left) * 0.4)
        Right   = $right + 2
        Window  = $popup
        Outside = "$([int](($popup.Left + $popup.Right) / 2)),$($popup.Top + 28)"
    }
    Restart-T63Tray
    $script:t63Layouts[$Page] = $layout
    $layout
}

# A job of the sampler. -Colors: rest and hover of each row, which the mode cold is given.
function New-T63Job {
    param([string]$Mode, [object]$Layout, [string[]]$More = @(), [hashtable]$Colors = @{})
    $lines = @("mode=$Mode", "x=$($Layout.Left + 4)", "xright=$($Layout.Right)", "pointer=$($Layout.Pointer)", "outside=$($Layout.Outside)") + $More
    $index = 0
    foreach ($row in $Layout.Rows) {
        $color = if ($Colors.ContainsKey("color$index")) { $Colors["color$index"] } else { "0,0" }
        $lines += "row=$($row.Top),$($row.Bottom),$([int](($row.Top + $row.Bottom) / 2)),$color,$($row.Name)"
        $index++
    }
    $lines
}

function Get-T63Claudes {
    @(Get-ClaudeProcesses | Where-Object { $_.Name -like 'powershell*' } | ForEach-Object { $_.Id })
}

# A line for every made-up claude, which it takes when it waits for one.
function Send-T63Lines {
    param([string]$Line)
    $writes = @(Get-T63Claudes | ForEach-Object {
            "`$file = '$($script:claudeFolder)\message-$_.txt'; Set-Content `"`$file.new`" '$Line'; Move-Item `"`$file.new`" `$file -Force"
        }) -join "`n"
    [void](Invoke-GuestCode -Code $writes -InProcess)
}

# Ends what writes lines to the made-up claudes, and removes the ones that wait.
function Stop-T63Writer {
    [void](Invoke-GuestCode -Code @'
Get-CimInstance Win32_Process -Filter "Name='powershell.exe'" | Where-Object { "$($_.CommandLine)" -match 't63-writer' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Remove-Item C:\vmtest\made-up-claude\message-* -Force -ErrorAction SilentlyContinue
'@ -InProcess)
}

# Two sessions of the made-up claude in a window of Feather on t63-a, unless they are there.
function Start-T63Sessions {
    if (@(Get-T63Claudes).Count -ge 2 -and @(Get-AppWindows).Count) { return }
    Stop-T62
    Set-GuestSettings @{ agent = @{ notify_when_agent_waiting = "never" } }
    Start-Feather "$guestHome\Documents\t63-a"
    Close-OtherWindows "$guestHome\Documents\t63-a"
    Start-MadeUpSession
    Start-MadeUpSession
    if (@(Get-T63Claudes).Count -lt 2) { throw "two sessions of the made-up claude did not start" }
}

function Invoke-HoverGroup {
    $documents = "$guestHome\Documents"
    $long = "t63-long-folder-name-that-no-row-of-the-tray-window-can-show-in-full-0123456789"
    $panel = "$documents\t63-panel"
    $script:t63Layouts = @{}
    Start-PackageGroup -Minutes 14

    Invoke-Step -Id "T63.0" -Title "The sampler, six projects that Feather opened once, and their rows in the tray window" -Expect "the sampler compiles, and the page Projects has at least six rows" -LimitSec 300 -Setup {
        Stop-T62
        Install-T63Sampler
        Install-MadeUpClaude
        # The newest comes first in the tray: t63-a, t63-b, t63-c, the long name, t63-d, t63-panel.
        $names = @("t63-d", $long, "t63-c", "t63-b", "t63-a")
        $list = @($names | ForEach-Object { "'$documents\$_'" }) -join ", "
        [void](Invoke-GuestCode -Code "foreach (`$folder in @($list, '$panel')) { New-Item -ItemType Directory -Force `$folder | Out-Null; [IO.File]::WriteAllText(`"`$folder\readme.txt`", 't63') }; foreach (`$letter in 'abcdefghijklmn'.ToCharArray()) { [IO.File]::WriteAllText('$panel\' + `$letter + '.txt', 't63') }" -InProcess)
        Set-GuestSettings @{ agent = @{ notify_when_agent_waiting = "never" } }
        Start-Feather $panel
        [void](Invoke-GuestCode -Code "foreach (`$folder in @($list)) { Start-Process '$($app.Target)\bin\feathercode.exe' -ArgumentList '--new', ('`"' + `$folder + '`"') -WindowStyle Hidden; Start-Sleep -Seconds 3 }" -TimeoutSec 90)
        [void](Wait-Step "a window for each project" 40 { @(Get-AppWindows).Count -ge 6 })
        Hold-For 5 -Reason "the opened projects reach the database"
        Stop-App
        $script:openProject = ""
        $layout = Get-T63Layout "projects"
        $found = @($layout.Rows.Name)
        Set-Check ($found.Count -ge 6 -and @($found -like "*t63-long*").Count) "$($found.Count) rows on the page Projects: $($found -join ' | ')"
    }

    Invoke-Step -Id "T63.1" -Title "Warm: the pointer enters one row from outside the list, ten times each row" -Expect "the time from the move to the lit row" -LimitSec 240 {
        $layout = Get-T63Layout "projects"
        try {
            Open-T63Popup -Projects
            Hold-For 5 -Reason "T63.1: the tray window is warm"
            Add-Picture "t63-1"
            $run = Invoke-T63Sampler "t63-1" -Tray (New-T63Job "single" $layout @("set=warm", "repeats=10")) 55
            Set-T63Verdict $run @("warm") "$($layout.Rows.Count) rows"
        } finally { Close-T62Popup }
    }

    Invoke-Step -Id "T63.2" -Title "Warm: a sweep over all rows in 150, 300 and 600 ms" -Expect "per row, the time from crossing its edge to lit, and the rows that never light" -LimitSec 240 {
        $layout = Get-T63Layout "projects"
        try {
            Open-T63Popup -Projects
            Hold-For 5 -Reason "T63.2: the tray window is warm"
            $run = Invoke-T63Sampler "t63-2" -Tray (New-T63Job "sweep" $layout @("set=sweep", "repeats=5", "durations=150,300,600")) 35
            Set-T63Verdict $run @("sweep 150 ms", "sweep 300 ms", "sweep 600 ms") "$($layout.Rows.Count) rows, five sweeps each"
        } finally { Close-T62Popup }
    }

    Invoke-Step -Id "T63.3" -Title "Cold: from row to row every 100 ms as soon as the window is there, three times" -Expect "the time from the visible window to the first lit row, and the delay of each move" -LimitSec 240 {
        $layout = Get-T63Layout "projects"
        try {
            Open-T63Popup -Projects
            $calibration = Invoke-T63Sampler "t63-3-colors" -Tray (New-T63Job "calibrate" $layout) 12
        } finally { Close-T62Popup }
        $all = @()
        $starts = @()
        foreach ($number in 1..3) {
            Wait-Settled "the tray window is gone" 2
            $icon = Get-TrayIconPoint
            if (-not $icon) { throw "there is no tray icon" }
            $more = @("set=cold", "icon=$($icon.X),$($icon.Y)", "process=feathercode-tray", "seconds=3", "interval=100")
            try { $run = Invoke-T63Sampler "t63-3-cold$number" -Tray (New-T63Job "cold" $layout $more $calibration.Info) 6 }
            finally { Close-T62Popup }
            $all += $run.Trials
            $starts += "run ${number}: window $($run.Info.click_to_window_ms) ms after the click, list drawn $($run.Info.list_drawn_ms) ms and first row lit $($run.Info.first_lit_ms) ms after the window (-1: never)"
        }
        $byTime = foreach ($from in 0, 500, 1000, 1500, 2000, 2500) {
            $moves = @($all | Where-Object { [double]$_.at_ms -ge $from -and [double]$_.at_ms -lt $from + 500 })
            if ($moves) { Format-T63Stats $moves "moves from $from ms" (1000 / [math]::Max(1, [double]"0$($run.Info.refresh_hz)")) }
        }
        Set-T63Verdict ([pscustomobject]@{ Info = $run.Info; Trials = $all }) @("cold") "$($starts -join '; '). By the time since the window: $($byTime -join '; ')"
        $script:verdict.Output += "`n" + (@($all | ForEach-Object { "at $($_.at_ms) ms | $($_.name) | $($_.latency_ms) | $($_.note)" }) -join "`n")
    }

    Invoke-Step -Id "T63.4" -Title "With the tip: rest 1.2 s, then to the row below, through the place of the tip and beside it" -Expect "the time to lit, and where a tip showed, for a short and for a long name" -LimitSec 240 {
        $layout = Get-T63Layout "projects"
        $found = @($layout.Rows.Name)
        $count = $found.Count
        $short = @(1..($count - 2) + 0 | Where-Object { $found[$_] -notlike "*t63-long*" -and $found[$_ + 1] -notlike "*t63-long*" })[0]
        $longRow = @(0..($count - 1) | Where-Object { $found[$_] -like "*t63-long*" })[0]
        $pairs = @("pair=short,$short,$($short + 1)")
        $note = ""
        if ($null -ne $longRow) {
            $below = if ($longRow -lt $count - 1) { $longRow + 1 } else { $longRow - 1 }
            $pairs += "pair=long,$longRow,$below"
        } else { $note = "the long name has no row in view. " }
        try {
            Open-T63Popup -Projects
            Hold-For 2 -Reason "T63.4: the tray window is warm"
            $window = "window=$($layout.Window.Left),$($layout.Window.Top),$($layout.Window.Right),$($layout.Window.Bottom)"
            $run = Invoke-T63Sampler "t63-4" -Tray (New-T63Job "tip" $layout (@($window, "repeats=3") + $pairs)) 45
            foreach ($label in "short", "long") {
                if (-not $run.Info.ContainsKey("tip_$label")) { continue }
                $script:shotCount += 1
                $file = "{0:d2}-t63-4-tip-{1}.png" -f $script:shotCount, $label
                Copy-FromGuest -GuestPath "$($script:t63Folder)\t63-4.job.$label.png" -Destination (Join-Path $shots $file)
                $script:pictures.Add($file)
                $note += "tip on the $label name: $($run.Info["tip_$label"]). "
            }
            $skipped = @($run.Info.Keys | Where-Object { $_ -like "skipped_*" } | ForEach-Object { "$($_): $($run.Info[$_])" })
            if ($skipped) { $note += "Not measured: $($skipped -join ', '). " }
            $sets = @($run.Trials | Where-Object { $_.set -ne "calibration" } | ForEach-Object { $_.set } | Select-Object -Unique)
            Set-T63Verdict $run $sets "$note Read the pictures t63-4-tip-*."
        } finally { Close-T62Popup }
    }

    Invoke-Step -Id "T63.6" -Title "Comparison: the rows of the Project window of the main window" -Expect "the same numbers as T63.1 and T63.2 for a list of the main window" -LimitSec 300 {
        Stop-T62
        Set-GuestSettings @{ agent = @{ notify_when_agent_waiting = "never" } }
        Start-Feather $panel
        Show-Maximized
        $buttons = "Options", "Collapse All", "Select Opened File"
        $header = @(Get-T63Controls "feathercode" $buttons 5)
        if (-not $header) { Send-Keys "alt+1"; Wait-Settled "the Project window" 2; $header = @(Get-T63Controls "feathercode" $buttons) }
        if (-not $header) { throw "the Project window has no header buttons" }
        $right = [int]($header | Measure-Object Right -Maximum).Maximum
        $top = [int]($header | Measure-Object Top -Minimum).Minimum
        $bottom = [int]($header | Measure-Object Bottom -Maximum).Maximum
        # Again as the user has it, without the variable.
        Stop-App
        $script:openProject = ""
        [void](Invoke-GuestCode -Code "Remove-Item Env:ZED_EXPERIMENTAL_A11Y -ErrorAction SilentlyContinue; Start-Process '$($app.Target)\feathercode.exe' -ArgumentList '`"$panel`"'")
        if (-not (Wait-Step "the window of the app" 60 { @(Get-AppWindows).Count })) { throw "no window of the app" }
        Wait-Settled "the project is drawn" 5
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-Maximized
        $list = [pscustomobject]@{ Rows = @(); Left = $right - 44; Right = $right - 40; Pointer = $right - 140; Outside = "$($right - 150),$([int](($top + $bottom) / 2))" }
        $scan = Invoke-T63Sampler "t63-6-scan" (New-T63Job "scan" $list @("from=$($bottom + 2)", "to=$($bottom + 360)")) 8
        $list.Rows = @(0..7 | Where-Object { $scan.Info.ContainsKey("band$_") } | ForEach-Object {
                $edges = $scan.Info["band$_"] -split ","
                [pscustomobject]@{ Top = [int]$edges[0]; Bottom = [int]$edges[1]; Name = "row $($_ + 1)" }
            })
        Add-Picture "t63-6"
        if (-not $list.Rows) { throw "no row of the Project window lit under the pointer" }
        $single = Invoke-T63Sampler "t63-6-single" (New-T63Job "single" $list @("set=main window warm", "repeats=10")) 45
        $sweep = Invoke-T63Sampler "t63-6-sweep" (New-T63Job "sweep" $list @("set=main window", "repeats=3", "durations=150,300,600")) 20
        $run = [pscustomobject]@{ Info = $single.Info; Trials = @($single.Trials) + @($sweep.Trials | Where-Object { $_.set -ne "calibration" }) }
        Set-T63Verdict $run @("main window warm", "main window 150 ms", "main window 300 ms", "main window 600 ms") "$($list.Rows.Count) rows, each $($list.Rows[0].Bottom - $list.Rows[0].Top) px high"
        Stop-App
        $script:openProject = ""
    }

    Invoke-Step -Id "T63.5" -Title "As T63.1 for 20 s while two sessions start and end their work" -Expect "the time from the move to the lit row while the tray's lists refresh" -LimitSec 300 {
        Start-T63Sessions
        Stop-T63Writer
        $script:t63Layouts.Remove("projects")
        $layout = Get-T63Layout "projects"
        $ids = @(Get-T63Claudes) -join ", "
        $writer = @'
$end = (Get-Date).AddSeconds(60)
while ((Get-Date) -lt $end) {
    foreach ($id in __IDS__) {
        $file = "__FOLDER__\message-$id.txt"
        if (-not (Test-Path $file)) { Set-Content "$file.new" 'work 2'; Move-Item "$file.new" $file -Force -ErrorAction SilentlyContinue }
    }
    Start-Sleep -Seconds 3
}
'@.Replace('__IDS__', $ids).Replace('__FOLDER__', $script:claudeFolder)
        Set-GuestFile "$($script:t63Folder)\t63-writer.ps1" $writer
        try {
            Open-T63Popup -Projects
            Skip-ClaudeLines
            [void](Invoke-GuestCode -Code "Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','$($script:t63Folder)\t63-writer.ps1'" -InProcess)
            $run = Invoke-T63Sampler "t63-5" -Tray (New-T63Job "single" $layout @("set=while agents work", "seconds=20")) 35
            $turns = @(Get-ClaudeLines | Where-Object { $_ -like "* read work 2" }).Count
            Set-T63Verdict $run @("while agents work") "the two made-up claudes started work $turns times meanwhile"
        } finally {
            Stop-T63Writer
            Close-T62Popup
        }
    }

    Invoke-Step -Id "T63.7" -Title "The page Tools with two sessions, as T63.1" -Expect "the time from the move to the lit row" -LimitSec 300 {
        Start-T63Sessions
        Stop-T63Writer
        Skip-ClaudeLines
        Send-T63Lines "work 600"
        if (-not (Wait-Step "both work" 30 { @(Get-ClaudeLines | Where-Object { $_ -like "* read work 600" }).Count -ge 2 })) { throw "the made-up claudes did not take their line" }
        $script:t63Layouts.Remove("tools")
        $layout = Get-T63Layout "tools"
        try {
            Open-T63Popup
            Hold-For 5 -Reason "T63.7: the tray window is warm"
            Add-Picture "t63-7"
            $run = Invoke-T63Sampler "t63-7" -Tray (New-T63Job "single" $layout @("set=tools", "repeats=10")) 30
            Set-T63Verdict $run @("tools") "$($layout.Rows.Count) rows (Feather and two sessions are expected)"
        } finally { Close-T62Popup }
    }

    Stop-T63Writer
    Stop-T62
    $script:stepProject = ""
    $script:guestExtraPath = $null
    if (Test-GuestProcess "feathercode-tray") { [void](Invoke-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit" -TimeoutSec 20) }
    Set-GuestSettings
}

# ---------------------------------------------------------------- T64, a working agent is never ended without a question
# Fails at T64.1 to T64.3 with the installer of 1.1.0, which ends the agent without asking. Each way
# starts from one window with one project t64-home, in a folder of its own, so that no session of an
# earlier way is restored.

function Test-T64Alive {
    param([int]$Id)
    (Invoke-GuestCode -Code "`"alive=`$([bool](Get-Process -Id $Id -ErrorAction SilentlyContinue))`"" -InProcess) -match 'alive=True'
}

# Whether the process still runs after 10 seconds, in words and as a value.
function Wait-T64Later {
    param([int]$Id)
    Hold-For 10 -Reason "T64: 10 seconds later"
    $alive = Test-T64Alive $Id
    [pscustomobject]@{ Alive = $alive; Text = "the agent's process $Id $(if ($alive) { 'still lived' } else { 'was gone' }) 10 s later" }
}

function Stop-T64 {
    Stop-T62
    [void](Invoke-GuestCode -Code @'
Get-CimInstance Win32_Process -Filter "Name='powershell.exe'" | Where-Object { "$($_.CommandLine)" -match 'made-up-agent\.ps1' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
'@ -InProcess)
}

# One window on t64-home, a repository with a worktree t64-wt beside it, and an editor tab.
function New-T64State {
    param([string]$Case, [switch]$Chat)
    Stop-T64
    $base = "$guestHome\Documents\t64-$Case"
    $script:t64Project = "$base\t64-home"
    $script:t64Other = "$base\t64-other"
    $fixture = Get-Fixture -Project $script:t64Project -GitFolder $script:guestGit -Clear $base -Files @{ "readme.txt" = "home`n" } -Script @'
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm t64'
Invoke-Git worktree add -q -b t64-wt ..\t64-wt
New-Item -ItemType Directory -Force ..\t64-other | Out-Null
[IO.File]::WriteAllText((Join-Path (Get-Location).ProviderPath '..\t64-other\other.txt'), 'other')
'@
    $made = Invoke-GuestCode -Code $fixture -TimeoutSec 120
    if ($made -notmatch 'fixture=ready') { throw "the projects were not made: $made" }
    if ($Chat) { Set-AgentSettings } else { Set-GuestSettings }
    if (-not (Test-GuestProcess "feathercode-tray")) { Restart-GuestTray }
    Start-Feather $script:t64Project
    Close-OtherWindows $script:t64Project
    Open-InApp "$($script:t64Project)\readme.txt"
}

# A session of the made-up claude in a terminal tab that takes -Line. Without -Working it is waited
# until the turn has ended, so that the session is idle.
function Start-T64Agent {
    param([string]$Line, [switch]$Working)
    Start-MadeUpSession
    $start = Wait-ClaudeLine ' start arguments=' 10 "the start of the made-up claude"
    $script:t64Agent = [int][regex]::Match($start, ' pid=(\d+) ').Groups[1].Value
    Skip-ClaudeLines
    Send-Text $Line
    Send-Keys "enter"
    [void](Wait-ClaudeLine " read $Line`$" 15 "the typed line at the made-up claude")
    if ($Working) {
        if (-not (Wait-Step "the report says working" 15 { (Get-ReportState) -eq "working" })) { throw "the made-up claude does not work: $(Get-ReportState)" }
    } else {
        [void](Wait-ClaudeLine ' hook Stop ' 30 "the end of the turn")
        if (-not (Wait-Step "the report says no longer working" 15 { (Get-ReportState) -ne "working" })) { throw "the made-up claude still works" }
    }
}

# The user's way to another folder: it is opened, and the question which window is answered.
function Open-T64ThisWindow {
    Open-InApp $script:t64Other
    Select-Named "This Window"
}

# File, Close Project, from the menu with the editor in front, or by its command.
function Close-T64Project {
    Open-InApp "$($script:t64Project)\readme.txt"
    Send-Keys "f10"
    Wait-Settled "the main menu" 2
    if (Invoke-NamedControl "Close Project" -TimeoutSec 5) { Wait-Settled "'Close Project' was clicked" 2; return "File, Close Project" }
    Send-Keys "esc", "esc"
    Invoke-Palette "workspace: close project"
    "the command 'workspace: close project', as the menu had no entry"
}

function Open-T64Worktrees {
    param([string]$Name)
    Invoke-Palette "git: worktree"
    Send-Text $Name
    Wait-Settled "the worktree is listed" 2
}

# The small buttons without a name, as the picker draws them on the row under the pointer.
function Get-T64Buttons {
    $code = $script:GuestTypes + "`n" + @'
[void][VmTest.Windows]::SetProcessDPIAware()
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$automation = [System.Windows.Automation.AutomationElement]
$buttons = New-Object System.Windows.Automation.PropertyCondition($automation::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
$ids = @(Get-Process feathercode -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
foreach ($window in $automation::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
    if ($ids -notcontains $window.Current.ProcessId) { continue }
    foreach ($button in $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $buttons)) {
        $area = $button.Current.BoundingRectangle
        if (-not $button.Current.Name -and -not $area.IsEmpty -and $area.Width -le 40) { "button=$([int]$area.Left)|$([int]$area.Top)|$([int]$area.Right)|$([int]$area.Bottom)" }
    }
}
'listed'
'@
    $said = Invoke-GuestCode -Code $code
    if ($said -notmatch '(?m)^listed') { throw "the guest did not list the buttons: $said" }
    @([regex]::Matches($said, '(?m)^button=(-?\d+)\|(-?\d+)\|(-?\d+)\|(-?\d+)') | ForEach-Object {
            [pscustomobject]@{ Left = [int]$_.Groups[1].Value; Top = [int]$_.Groups[2].Value; Right = [int]$_.Groups[3].Value; Bottom = [int]$_.Groups[4].Value }
        })
}

# "Remove Worktree from Window" on the row of the worktree. 1.1.0 gives that button no name: it is
# the second of the buttons that the row shows under the pointer, after "Open in New Window".
function Remove-T64FromWindow {
    if (Invoke-NamedControl "Remove Worktree from Window" -TimeoutSec 3) { return }
    $footer = @(Get-T63Controls "feathercode" "Open in New Window" 5) | Sort-Object Top | Select-Object -Last 1
    if (-not $footer) { throw "the worktree picker has no 'Open in New Window' below its list" }
    $x = $footer.Left - 80
    foreach ($step in 1..10) {
        $y = $footer.Top - 20 * $step
        Move-Pointer -X $x -Y $y
        Wait-ScreenSettled -TimeoutSec 2 -MinSec 0.5 -What "the row under the pointer"
        $row = @(Get-T64Buttons | Where-Object { [math]::Abs(($_.Top + $_.Bottom) / 2 - $y) -le 24 -and $_.Left -gt $x -and $_.Right -lt $footer.Right + 80 } | Sort-Object Left)
        if ($row.Count -ge 2) {
            Send-Click -X ([int](($row[1].Left + $row[1].Right) / 2)) -Y ([int](($row[1].Top + $row[1].Bottom) / 2))
            return
        }
    }
    throw "no row of the worktree picker showed its buttons"
}

# Waits 8 s for the question. Without one, the check says whether the agent lived on.
function Wait-T64Question {
    $question = Wait-Question "still working" 8
    if ($question.Asked) {
        $script:t64Checks = @(
            (New-Check "the question '1 agent is still working.'" ($question.Text -like "*1 agent is still working.*") $question.Text),
            (New-Check "the name of the session in it" ($question.Text -like "*Claude Code*t64-*") $question.Text),
            (New-Check "Finish in Background, Stop Agents and Close, Cancel" ($question.Text -like "*Finish in Background*" -and $question.Text -like "*Stop Agents and Close*" -and $question.Text -like "*Cancel*") $question.Text))
    } else {
        $later = Wait-T64Later $script:t64Agent
        $script:t64Checks = @(New-Check "the question '1 agent is still working.' within 8 s" $false "no question; $($later.Text)")
    }
    Add-Picture "t64-question"
    $question.Asked
}

# Nothing of the project and the agent has changed, as after Cancel.
function Get-T64Unchanged {
    param([string]$When, [string]$Project = "t64-home")
    $later = Wait-T64Later $script:t64Agent
    $windows = @(Get-AppWindows) -join " | "
    New-Check "${When}: the window still shows $Project" ($windows -like "*$Project*") $windows
    New-Check "${When}: the same agent works on" ($later.Alive -and (Get-ReportState) -eq "working" -and -not @(Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' }).Count) "$($later.Text), report '$(Get-ReportState)'"
}

# An idle session closes with its project: no question, and its process ends.
function Get-T64Ends {
    param([string]$How)
    $question = Wait-Question "still working|kept running" 5
    $gone = Wait-Step "the process of the idle agent ends" 15 { -not (Test-T64Alive $script:t64Agent) }
    New-Check "${How}: no question" (-not $question.Asked) $question.Text
    New-Check "${How}: the process of the idle agent ends within 15 s" $gone "process $($script:t64Agent) $(if ($gone) { 'gone' } else { 'still runs' })"
}

# A step that leaves nothing behind.
function Invoke-T64Step {
    param([string]$Id, [string]$Title, [string]$Expect, [int]$LimitSec, [scriptblock]$Way)
    Invoke-Step -Id $Id -Title $Title -Expect $Expect -LimitSec $LimitSec {
        try { & $Way }
        catch {
            Add-Picture "$Id-stopped"
            throw
        } finally { Stop-T64 }
    }
}

function Invoke-UnaskedEndGroup {
    Start-PackageGroup -Minutes 22

    Invoke-Step -Id "T64.0" -Title "The made-up claude, the made-up chat agent, the keys and the tray" -Expect "all is there" -LimitSec 200 -Setup {
        Stop-T64
        Install-MadeUpClaude
        [void](Invoke-GuestCode -Code "Remove-Item '$($script:agentFolder)' -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force '$($script:agentFolder)' | Out-Null" -InProcess)
        Copy-ToGuest -Path (Join-Path $PSScriptRoot "made-up-agent.ps1") -GuestDirectory $script:agentFolder
        Set-GuestFile "$guestHome\AppData\Roaming\FeatherCode\keymap.json" '[{"context":"Workspace","bindings":{"ctrl-alt-shift-g":["agent::NewExternalAgentThread",{"agent":"made-up"}]}},{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus","ctrl-alt-shift-i":"agent::ToggleOptionsMenu"}}]'
        Restart-GuestTray
        Set-Check $true "the made-up agents are in the guest"
    }

    Invoke-T64Step "T64.1" "This Window with an agent at work, then Finish in Background" "the question; the project closes, the same agent works on, the tray lists it, and t64-home shows it again" 300 {
        New-T64State "1"
        Start-T64Agent "work 600" -Working
        Open-T64ThisWindow
        if (-not (Wait-T64Question)) { Set-Checks $script:t64Checks; return }
        $checks = $script:t64Checks
        Send-Answer "Finish in Background"
        $closed = Wait-Value "the window shows t64-other" { @(Get-AppWindows) -join " | " } { param($titles) $titles -like "*t64-other*" -and $titles -notlike "*t64-home*" } 20
        $later = Wait-T64Later $script:t64Agent
        $checks += New-Check "the window shows t64-other, t64-home is closed" $closed.Ok $closed.Value
        $checks += New-Check "the agent works on" ($later.Alive -and (Get-ReportState) -eq "working") "$($later.Text), report '$(Get-ReportState)'"
        [void](Open-TrayPopup)
        $listed = Invoke-NamedControl "Open *Claude Code in t64-home*" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 10
        Add-Picture "t64-1-tray"
        $checks += New-Check "the tray window lists the session" $listed (@($script:seenNames | Where-Object { $_ -like "Open *" }) -join " | ")
        Send-Keys "esc"
        [void](Wait-Step "the tray window closes" 6 { -not (Get-TrayPopupWindow) })
        Skip-ClaudeLines
        Open-InApp $script:t64Project
        $asked = Invoke-NamedControl "This Window" -NoClick -TimeoutSec 3
        $back = Wait-Value "the window shows t64-home again" { @(Get-AppWindows) -join " | " } { param($titles) $titles -like "*t64-home*" } 20
        Add-Picture "t64-1-back"
        $checks += New-Check "t64-home opens again without a question" ($back.Ok -and -not $asked) "$($back.Value); asked which window: $asked"
        $checks += New-Check "the same session is still at work" ((Test-T64Alive $script:t64Agent) -and (Get-ReportState) -eq "working" -and -not @(Get-ClaudeLines | Where-Object { $_ -match ' start arguments=' }).Count) "process $($script:t64Agent) runs: $(Test-T64Alive $script:t64Agent), report '$(Get-ReportState)'"
        Set-Checks $checks -Look "the terminal of the session in 't64-1-back'"
    }

    Invoke-T64Step "T64.2" "Close Project with an agent at work, then Cancel" "the question; Cancel leaves project and agent as they are" 240 {
        New-T64State "2"
        Start-T64Agent "work 600" -Working
        Skip-ClaudeLines
        $by = Close-T64Project
        if (-not (Wait-T64Question)) { Set-Checks $script:t64Checks -Output "closed by $by"; return }
        $checks = $script:t64Checks
        Send-Answer "Cancel"
        $checks += @(Get-T64Unchanged "after Cancel")
        Add-Picture "t64-2-cancelled"
        Set-Checks $checks -Output "closed by $by"
    }

    Invoke-T64Step "T64.3" "A worktree with an agent at work, removed from the window in the worktree picker, then Stop Agents and Close" "the question; the agent's process ends, the worktree leaves the window and stays on disk" 300 {
        New-T64State "3"
        Open-T64Worktrees "t64-wt"
        Send-Keys "enter"
        $there = Wait-Value "the window shows the worktree" { @(Get-AppWindows) -join " | " } { param($titles) $titles -like "*t64-wt*" } 30
        if (-not $there.Ok) { throw "the picker did not open the worktree: $($there.Value)" }
        Wait-Settled "the worktree is drawn" 4
        Start-T64Agent "work 600" -Working
        Open-T64Worktrees "t64-home"
        Send-Keys "enter"
        $home3 = Wait-Value "the window shows t64-home again" { @(Get-AppWindows) -join " | " } { param($titles) $titles -like "*t64-home*" } 30
        Wait-Settled "t64-home is drawn" 3
        if (-not $home3.Ok) { throw "the picker did not go back to t64-home: $($home3.Value)" }
        if (-not (Test-T64Alive $script:t64Agent)) { throw "the agent of the worktree ended when the window went back to t64-home" }
        Open-T64Worktrees "t64-wt"
        Remove-T64FromWindow
        if (-not (Wait-T64Question)) { Set-Checks $script:t64Checks; return }
        $checks = $script:t64Checks
        Send-Answer "Stop Agents and Close"
        $gone = Wait-Step "the process of the agent ends" 30 { -not (Test-T64Alive $script:t64Agent) }
        Send-Keys "esc", "esc"
        Wait-Settled "the picker closes" 2
        Add-Picture "t64-3-stopped"
        $list = Get-GuestGit $script:t64Project "worktree list"
        $checks += New-Check "the agent's process ends" $gone "process $($script:t64Agent) $(if ($gone) { 'gone' } else { 'still runs' })"
        $checks += New-Check "the worktree stays on disk" ($list -match 't64-wt') $list
        Set-Checks $checks
    }

    Invoke-T64Step "T64.4" "Alt+F4 with an agent at work" "no question and no window; the agent works on" 200 {
        New-T64State "4"
        Start-T64Agent "work 600" -Working
        $closed = Close-AgentWindow
        $question = Wait-Question "still working" 3
        $later = Wait-T64Later $script:t64Agent
        Add-Picture "t64-4"
        Set-Checks @((New-Check "no window and no question" ($closed -and -not $question.Asked) "window closed: $closed; $($question.Text)"),
            (New-Check "the agent works on" ($later.Alive -and (Get-ReportState) -eq "working") "$($later.Text), report '$(Get-ReportState)'"))
    }

    Invoke-T64Step "T64.5" "Exit with an agent at work, then Cancel" "the question of Exit; Cancel leaves all as it is" 220 {
        New-T64State "5"
        Start-T64Agent "work 600" -Working
        Skip-ClaudeLines
        Invoke-Palette "feather: quit"
        $question = Wait-Question "still working" 8
        Add-Picture "t64-5-question"
        $checks = @(New-Check "Exit asks with Finish in Background, Stop Agents and Exit, Cancel" ($question.Text -like "*1 agent is still working.*" -and $question.Text -like "*Finish in Background*" -and $question.Text -like "*Stop Agents and Exit*" -and $question.Text -like "*Cancel*") $question.Text)
        if ($question.Asked) { Send-Answer "Cancel" }
        $checks += @(Get-T64Unchanged "after Cancel")
        Set-Checks $checks
    }

    Invoke-T64Step "T64.6" "This Window with an idle agent that is kept running, three times" "each time no question, and its process lives 10 s later" 600 {
        $checks = @()
        $runs = @()
        foreach ($number in 1..3) {
            New-T64State "6-$number"
            Start-T64Agent "work 2"
            Send-Keys "ctrl+alt+shift+i"
            Wait-Settled "the menu of the session" 2
            Select-Named "Keep Running When Closed"
            Wait-Settled "the switch" 3
            Open-T64ThisWindow
            $question = Wait-Question "still working|kept running" 5
            $later = Wait-T64Later $script:t64Agent
            Add-Picture "t64-6-$number"
            $runs += "run ${number}: $($later.Text)$(if ($question.Asked) { ', after a question' })"
            $checks += New-Check "run ${number}: no question, and the process lives 10 s later" ($later.Alive -and -not $question.Asked) "$($later.Text); $($question.Text)"
        }
        Set-Checks $checks
        $script:verdict.Observed = "$($runs -join '; '). $($script:verdict.Observed)"
    }

    Invoke-T64Step "T64.7" "This Window, and Close Project, with an idle agent that is not kept" "no question, and its process ends" 400 {
        New-T64State "7-window"
        Start-T64Agent "work 2"
        Open-T64ThisWindow
        $checks = @(Get-T64Ends "This Window")
        Add-Picture "t64-7-this-window"
        New-T64State "7-close"
        Start-T64Agent "work 2"
        $by = Close-T64Project
        $checks += @(Get-T64Ends "Close Project")
        Add-Picture "t64-7-close-project"
        Set-Checks $checks -Output "closed by $by"
    }

    Invoke-T64Step "T64.8" "This Window with a chat of the made-up agent at work, then Finish in Background" "the question; the same agent works on" 300 {
        New-T64State "8" -Chat
        $script:agentLogStart = 0
        $script:agentLogStart = @(Get-AgentLines).Count
        Send-Keys "ctrl+alt+shift+g"
        [void](Wait-AgentLine ' out \{.*"result":\{"sessionId"' 40 "a new session of the made-up agent")
        Wait-ScreenSettled -TimeoutSec 4 -What "the session's tab takes text"
        Send-Text "work 600"
        Send-Keys "enter"
        $prompt = Wait-AgentLine ' in \{.*"method":"session/prompt"' 20 "the prompt at the agent"
        $script:t64Agent = [int][regex]::Match($prompt, ' pid=(\d+) ').Groups[1].Value
        Open-T64ThisWindow
        $question = Wait-Question "still working" 8
        Add-Picture "t64-8-question"
        if (-not $question.Asked) {
            $later = Wait-T64Later $script:t64Agent
            Set-Checks @(New-Check "the question '1 agent is still working.' within 8 s" $false "no question; $($later.Text)")
            return
        }
        $checks = @(New-Check "the question with its three buttons" ($question.Text -like "*1 agent is still working.*" -and $question.Text -like "*Finish in Background*" -and $question.Text -like "*Stop Agents and Close*" -and $question.Text -like "*Cancel*") $question.Text)
        Send-Answer "Finish in Background"
        $before = @(Get-AgentLines | Where-Object { $_ -match 'session/update' }).Count
        $later = Wait-T64Later $script:t64Agent
        $after = @(Get-AgentLines | Where-Object { $_ -match 'session/update' }).Count
        $cancelled = @(Get-AgentLines | Where-Object { $_ -match 'session/cancel' }).Count
        Add-Picture "t64-8-after"
        $checks += New-Check "the same agent works on" ($later.Alive -and $after -gt $before -and -not $cancelled) "$($later.Text); parts of the answer went from $before to $after; cancels: $cancelled"
        Set-Checks $checks
    }

    Stop-T64
    $script:stepProject = ""
    $script:guestExtraPath = $null
    if (Test-GuestProcess "feathercode-tray") { [void](Invoke-GuestExe -Exe "$($app.Target)\tools\feathercode-tray.exe" -Arguments "--quit" -TimeoutSec 20) }
    Remove-GuestFile "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
    Set-GuestSettings
}

$script:packageGroups = @(
    @{ Id = "T15"; Title = "Saving, stopping runs, status bar and tabs"; Body = { Invoke-QuickGroup } }
    @{ Id = "T16"; Title = "Commit window"; Body = { Invoke-CommitGroup } }
    @{ Id = "T17"; Title = "Find, Replace and the Problems window"; Body = { Invoke-FindGroup } }
    @{ Id = "T18"; Title = "Conflicts and the merge window"; Body = { Invoke-MergeGroup } }
    @{ Id = "T19"; Title = "Run window and test results"; Body = { Invoke-RunGroup } }
    @{ Id = "T20"; Title = "HTTP client and terminal tabs"; Body = { Invoke-HttpPackageGroup } }
    @{ Id = "T21"; Title = "Database tables and trees"; Body = { Invoke-DataGroup } }
    @{ Id = "T22"; Title = "Branches, push and Update Project"; Body = { Invoke-BranchGroup } }
    @{ Id = "T23"; Title = "Editor"; Body = { Invoke-EditorPackageGroup } }
    @{ Id = "T24"; Title = "Settings pages"; Body = { Invoke-SettingsGroup } }
    @{ Id = "T25"; Title = "Project window"; Body = { Invoke-ProjectGroup } }
    @{ Id = "T26"; Title = "Search and navigation"; Body = { Invoke-SearchGroup } }
    @{ Id = "T27"; Title = "History, rebase and stashes"; Body = { Invoke-HistoryGroup } }
    @{ Id = "T28"; Title = "Welcome screen and window"; Body = { Invoke-FrameGroup } }
    @{ Id = "T29"; Title = "Debugger and breakpoints"; Body = { Invoke-DebugGroup } }
    @{ Id = "T30"; Title = "Agent sessions"; Body = { Invoke-SessionPackageGroup } }
    @{ Id = "T31"; Title = "Run window, results and Modify options"; Body = { Invoke-RunWaveGroup } }
    @{ Id = "T32"; Title = "Table copies, diagrams and table updates"; Body = { Invoke-DataWaveGroup } }
    @{ Id = "T33"; Title = "Terminal completion and OpenAPI icons"; Body = { Invoke-CompletionGroup } }
    @{ Id = "T34"; Title = "Undock, Float and Maximize"; Body = { Invoke-OverlayGroup } }
    @{ Id = "T35"; Title = "Git, the second package"; Body = { Invoke-GitWaveGroup } }
    @{ Id = "T36"; Title = "Toolbar, navigation bar and project groups"; Body = { Invoke-ChromeGroup } }
    @{ Id = "T37"; Title = "Switcher, color scheme, abbreviations and long names"; Body = { Invoke-ChromeRestGroup } }
    @{ Id = "T38"; Title = "Bookmarks, TODO filters and popups"; Body = { Invoke-SearchWaveGroup } }
    @{ Id = "T39"; Title = "One log of several repositories"; Body = { Invoke-ReposGroup } }
    @{ Id = "T40"; Title = "Sessions of other programs"; Body = { Invoke-OutsideGroup } }
    @{ Id = "T41"; Title = "Tabs and tool windows in windows of their own"; Body = { Invoke-WindowsGroup } }
    @{ Id = "T42"; Title = "Repairs that a user notices"; Body = { Invoke-LooksGroup } }
    @{ Id = "T43"; Title = "Scheduled jobs of agents"; Body = { Invoke-ScheduleGroup } }
    @{ Id = "T44"; Title = "Projects on other computers are off"; Body = { Invoke-RemoteOffGroup } }
    @{ Id = "T45"; Title = "Language servers and debugger"; Body = { Invoke-LanguageGroup } }
    @{ Id = "T46"; Title = "1.0.1: zoom, dialog keys, file questions"; Body = { Invoke-NewZoomGroup } }
    @{ Id = "T47"; Title = "1.0.1: background image"; Body = { Invoke-NewBackdropGroup } }
    @{ Id = "T48"; Title = "1.0.1: settings search, encodings, status bar, Vim, sessions"; Body = { Invoke-NewRepairGroup } }
    @{ Id = "T49"; Title = "1.0.1: the update helpers hard cases"; Body = { Invoke-NewUpdateGroup } }
    @{ Id = "T50"; Title = "1.0.1, later builds: View, languages, bubble, trailing spaces"; Body = { Invoke-NextBuildGroup } }
    @{ Id = "T51"; Title = "1.0.1, last repairs"; Body = { Invoke-LastRepairGroup } }
    @{ Id = "T52"; Title = "The candidate over the published version, and the way back"; Body = { Invoke-OverOldGroup } }
    @{ Id = "T53"; Title = "1.0.1, the tray, the way back, jobs and Tab"; Body = { Invoke-TrayReturnGroup } }
    @{ Id = "T54"; Title = "A script starts agent sessions"; Body = { Invoke-ScriptSessionGroup } }
    @{ Id = "T55"; Title = "The projects and the size of the toolbox, and the zoom keys"; Body = { Invoke-ToolboxGroup } }
    @{ Id = "T56"; Title = "The code tools of agents and kept sessions"; Body = { Invoke-AgentToolsGroup } }
    @{ Id = "T57"; Title = "The code tools with real language servers"; Body = { Invoke-ServerToolsGroup } }
    @{ Id = "T58"; Title = "The usage limit of an agent, and no sleep while agents work"; Body = { Invoke-LimitGroup } }
    @{ Id = "T59"; Title = "One entry in the Start menu, and the icon that comes back"; Body = { Invoke-OneEntryGroup } }
    @{ Id = "T60"; Title = "Feather after a rest, and when the screens change"; Body = { Invoke-RestGroup } }
    @{ Id = "T61"; Title = "Before and after pictures of ten small UI changes"; Body = { Invoke-BeforeAfterGroup } }
    @{ Id = "T62"; Title = "Another project while a window is hidden"; Body = { Invoke-HiddenWindowGroup } }
    @{ Id = "T63"; Title = "How fast a row lights up under the pointer"; Body = { Invoke-HoverGroup } }
    @{ Id = "T64"; Title = "A working agent is never ended without a question"; Body = { Invoke-UnaskedEndGroup } }
)
