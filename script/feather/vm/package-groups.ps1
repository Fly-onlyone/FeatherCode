# The groups T15 to T30, one for each package of the JetBrains behaviour.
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
    @'
$log = Join-Path $PSScriptRoot 'cargo.log'
[IO.File]::AppendAllText($log, "args=$($args -join ' ')`n")
function Say([string[]]$Lines) { foreach ($line in $Lines) { [Console]::Out.WriteLine($line) } }
if ($args[0] -eq 'run') {
    Say 'made-up cargo run'
    Start-Sleep -Seconds 600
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
'@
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
        Send-Click -X $menuOfGit.X -Y $menuOfGit.Y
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
        Send-Keys "esc", "esc", "esc"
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
            Select-DialogButton "Open in This Window"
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
            (New-Check "only base.txt changed" ($status -match '^\s*M base\.txt$') $status))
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
        Invoke-Palette "git: push"
        Hold-For 3 -Reason "T28.4: a push without a remote says so"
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
        Set-Checks @($kept,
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
        $hidden = -not (Invoke-NamedControl "Hide" -NoClick -TimeoutSec 2)
        Open-InApp "$project\alpha.txt"
        Send-Keys "alt+home"
        Wait-ScreenSettled -TimeoutSec 4 -What "the navigation bar"
        Add-Picture "navigation-bar"
        Send-Keys "down", "enter"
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

    Invoke-Step -Id "T29.4" -Title "The Debug window, and a debug start" -Expect "Alt+5 opens it; a start downloads what it needs and the window shows what became of it" -LimitSec 150 {
        Open-InApp $main
        Send-Keys "alt+5"
        Wait-ScreenSettled -TimeoutSec 5 -What "the Debug window"
        # "Start Debug Session" is the button of the header that a window with a session has.
        $names = New-NameCheck @("New Session", "Edit feather.xml") "the Debug window without a session"
        Add-Picture "debug-window-empty"
        Open-InApp $main
        $mark = (Get-GuestText $app.Log).Length
        Send-Keys "shift+f9"
        # The app downloads Node.js and the adapter. A session that is still starting when the
        # next group begins would leave its errors to that group.
        $adapter = Wait-Value "the debug adapter" {
            $text = Get-GuestText $app.Log
            $text.Substring([math]::Min($mark, $text.Length))
        } { param($added) $added -match 'Debug adapter has connected|debugger shutdown|(?i)failed to (start|download)' } 90
        Wait-ScreenSettled -TimeoutSec 20 -QuietMs 3000 -What "the debug session has come to rest"
        Add-Picture "debug-start"
        Send-Keys "ctrl+f2"
        Wait-ScreenSettled -TimeoutSec 8 -QuietMs 1500 -What "the debug session is stopped"
        $alive = @(Get-AppWindows).Count -ge 1
        Set-Checks @($names, (New-Check "the app still open" $alive "no window")) -Look "the Debug window after the start: a stop at line 4 with its variables, or a plain sentence about what is missing. The adapter answered in the log: $($adapter.Ok)"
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

# ---------------------------------------------------------------- the list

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
)
