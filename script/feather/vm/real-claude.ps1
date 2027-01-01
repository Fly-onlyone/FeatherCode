# The checks of the code tools with the real Claude Code, in the Hyper-V test guest.
# Every other run restores the guest's checkpoint, which would lose a sign-in, so
# all of these checks happen in one running guest after one sign-in by the user.
# Each phase is run by itself:
#   $env:FEATHER_VM_USER = '<guest account>'
#   pwsh script\feather\vm\real-claude.ps1 -Prepare -Installer target\FeatherCode-x86_64.exe
#   (the user signs in, as -Prepare says)
#   pwsh script\feather\vm\real-claude.ps1 -Check [-Part tools,worktrees,closing]
#   pwsh script\feather\vm\real-claude.ps1 -Install <another setup>
#   pwsh script\feather\vm\real-claude.ps1 -Finish
# -Prepare restores the checkpoint, installs Feather, MinGit, rustup with
# rust-analyzer and rustfmt, and Claude Code by its native installer
# (https://code.claude.com/docs/en/setup). It starts Claude Code's sign-in in the
# guest, which it leaves running. -LoginLink puts the sign-in address on this
# computer's clipboard. Run it only when the user is ready, because it replaces
# what they have there. -SignedIn only says whether the sign-in worked.
# -Check uses the user's subscription, with the small model and short prompts.
# -Finish signs out, shuts the guest down and restores the checkpoint.
#
# The sign-in stays in the running guest only. No checkpoint is taken, and this
# script reads no file of the sign-in: the guest says only whether there is one.
# The reports, in target\vm-reports\real-claude, keep of each session the tool
# calls with their answers. Look at the pictures before you pass them on.
param(
    [Parameter(Mandatory, ParameterSetName = "Prepare")][switch]$Prepare,
    # The setup program of Feather that -Prepare installs.
    [Parameter(Mandatory, ParameterSetName = "Prepare")][string]$Installer,
    [Parameter(Mandatory, ParameterSetName = "LoginLink")][switch]$LoginLink,
    [Parameter(Mandatory, ParameterSetName = "SignedIn")][switch]$SignedIn,
    [Parameter(Mandatory, ParameterSetName = "Check")][switch]$Check,
    # What -Check does: tools, worktrees, closing.
    [Parameter(ParameterSetName = "Check")][string[]]$Part = @("tools", "worktrees", "closing"),
    # Another setup program, installed over the one in the running guest.
    [Parameter(Mandatory, ParameterSetName = "Install")][string]$Install,
    [Parameter(Mandatory, ParameterSetName = "Finish")][switch]$Finish,
    # What the guest gets, fixed. Claude Code asks for 4 GB, and Feather, two
    # rust-analyzers and cargo run beside it; 6144 is comfortable.
    [Parameter(ParameterSetName = "Prepare")][ValidateRange(3072, 16384)][int]$MemoryMb = 4096,
    [Parameter(ParameterSetName = "Prepare")][ValidatePattern('^\d+x\d+$')][string]$Screen = "1440x900",
    [Parameter(ParameterSetName = "Prepare")][string]$GitZip,
    [string]$Model = "haiku",
    [string]$VmName = "Tiny 11",
    [string]$Snapshot = "Clean",
    [string]$Report
)
$ErrorActionPreference = "Stop"
$phase = $PSCmdlet.ParameterSetName
# "pwsh -File ... -Part tools,closing" hands the list over as one text.
$Part = @($Part | ForEach-Object { $_ -split "," } | Where-Object { $_ })
$unknown = @($Part | Where-Object { $_ -notin "tools", "worktrees", "closing" })
if ($unknown) { throw "-Part knows tools, worktrees and closing, not $($unknown -join ', ')" }

$guestUser = $env:FEATHER_VM_USER
if (-not $guestUser) { throw "set FEATHER_VM_USER to the guest's account (and FEATHER_VM_PASSWORD, unless the account has none)" }
. (Join-Path $PSScriptRoot "Vm.ps1")
Initialize-Vm -Name $VmName -User $guestUser -Password "$env:FEATHER_VM_PASSWORD"

$root = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
if (-not $Report) { $Report = Join-Path $root "target\vm-reports\real-claude" }
$shots = Join-Path $Report "screenshots"
$logs = Join-Path $Report "logs"
$transcripts = Join-Path $Report "transcripts"
New-Item -ItemType Directory -Force $shots, $logs, $transcripts | Out-Null
$stateFile = Join-Path $Report "state.json"
$Pace = 1.0
$Only = $null
$Skip = $null
$Gpu = $false
Initialize-Timing -Path (Join-Path $logs "timing.jsonl") -Pace $Pace
$results = [System.Collections.Generic.List[object]]::new()
$shotCount = @(Get-ChildItem $shots -Filter "*.png").Count
$starved = $false
$script:errorMark = $null

# The functions of a script, without what it does when it runs.
function Get-ScriptFunctions {
    param([string]$Path)
    $tree = [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$null, [ref]$null)
    $found = $tree.FindAll({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $false)
    [scriptblock]::Create((@($found | ForEach-Object { $_.Extent.Text }) -join "`n"))
}
. (Get-ScriptFunctions (Join-Path $PSScriptRoot "test-feather.ps1"))
. (Join-Path $PSScriptRoot "feature-groups.ps1")
. (Join-Path $PSScriptRoot "package-groups.ps1")

$guestHome = "C:\Users\$guestUser"
$app = New-AppSettings $guestHome
$project = "$guestHome\Documents\Feather claude\shop"
$entered = "$project\.claude\worktrees\vm-entered"
$claude = "$guestHome\.local\bin\claude.exe"
$toolPath = "$guestHome\.local\bin;$guestHome\.cargo\bin"
$keys = '[{"bindings":{"ctrl-alt-shift-j":"feather_agent_sessions::ToggleFocus"}}]'
$keymap = "$guestHome\AppData\Roaming\FeatherCode\keymap.json"
$script:guestExtraPath = $toolPath
# Tools for which Claude Code asks before they run.
$script:asking = "mcp__feather__reformat_file", "mcp__feather__rename_refactoring", "EnterWorktree"

# ---------------------------------------------------------------- the state between the phases

function Read-State {
    if (-not (Test-Path $stateFile)) {
        throw "nothing was prepared from $Report, and a running guest may belong to another run. Start with -Prepare."
    }
    Get-Content -Raw $stateFile | ConvertFrom-Json
}

function Save-State {
    param([object]$State)
    $State | ConvertTo-Json -Depth 5 | Set-Content $stateFile
}

function Assert-Running {
    if ((Get-VmState) -ne "Running") { throw "the guest '$VmName' is $(Get-VmState), not Running; start with -Prepare" }
}

# ---------------------------------------------------------------- the guest

# A text of the guest's script, so that it needs no quoting there.
function ConvertTo-GuestText {
    param([string]$Text)
    [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($Text))
}

# What a guest script gave as base64 in lines "data=", which the guest's output does not break.
function ConvertFrom-GuestData {
    param([string]$Said)
    if ($Said -notmatch '(?m)^done') { throw "the guest's script did not end: $Said" }
    $data = @($Said -split "`r?`n" | Where-Object { $_ -like "data=*" } | ForEach-Object { $_.Substring(5) }) -join ""
    [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($data))
}

# The end of a guest script whose result is $text.
$giveData = @'
$data = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($text))
for ($at = 0; $at -lt $data.Length; $at += 4000) { 'data=' + $data.Substring($at, [Math]::Min(4000, $data.Length - $at)) }
'done'
'@

# Only whether the sign-in is there leaves the guest.
function Test-SignedIn {
    $code = "& '$claude' auth status *> `$null`n`"signedin=`$(`$LASTEXITCODE -eq 0)`"`n`$global:LASTEXITCODE = 0"
    (Invoke-GuestCode -Code $code -TimeoutSec 120) -match 'signedin=True'
}

# The shop: a file with a type error, a badly formatted one, and a function that two files use.
function New-ShopProject {
    $files = [ordered]@{
        "Cargo.toml"    = "[package]`nname = `"vmshop`"`nversion = `"0.1.0`"`nedition = `"2021`"`n`n[dependencies]`n"
        ".gitignore"    = "target/`n.claude/`n"
        "src/main.rs"   = "mod broken;`nmod messy;`nmod report;`nmod shapes;`n`nfn main() {`n    let circles = [shapes::Circle { radius: 1.0 }];`n    println!(`"{} {}`", shapes::total_area(&circles), report::summary(&circles));`n    messy::shout(`"hi`");`n    broken::count();`n}`n"
        "src/shapes.rs" = "pub struct Circle {`n    pub radius: f64,`n}`n`npub fn total_area(circles: &[Circle]) -> f64 {`n    circles.iter().map(|circle| 3.0 * circle.radius * circle.radius).sum()`n}`n"
        "src/report.rs" = "use crate::shapes::{Circle, total_area};`n`npub fn summary(circles: &[Circle]) -> String {`n    format!(`"{} circles, area {}`", circles.len(), total_area(circles))`n}`n"
        "src/messy.rs"  = "pub fn   shout( word:&str ){`n        println!( `"{}!`",word.to_uppercase( ) ) ;`n    }`n"
        "src/broken.rs" = "pub fn count() -> u32 {`n    `"three`"`n}`n"
    }
    $commit = @"
& '$guestHome\.cargo\bin\cargo.exe' generate-lockfile --offline -q
if (`$LASTEXITCODE) { throw 'cargo made no lock file' }
Invoke-Git init -q -b main
Set-Identity
Invoke-Git add -A
Invoke-Git commit -q -m 'vm shop'
"@
    Stop-App
    $script:openProject = ""
    $fixture = Get-Fixture -Project $project -GitFolder $script:guestGit -Clear "$guestHome\Documents\Feather claude\worktrees" -Files $files -Script $commit
    $made = Invoke-GuestCode -Code $fixture -TimeoutSec 150
    if ($made -notmatch 'fixture=ready') { throw "the project was not made: $made" }
}

# Whether the badly formatted file is formatted, and how often each name of the function stands
# in the three files that have it.
function Get-ShopState {
    param([string]$Folder)
    $code = @'
Set-Location -LiteralPath '__FOLDER__'
& "$env:USERPROFILE\.cargo\bin\rustfmt.exe" --check --edition 2021 src\messy.rs | Out-Null
"formatted=$($LASTEXITCODE -eq 0)"
$text = (Get-Content -Raw src\shapes.rs, src\report.rs, src\main.rs) -join "`n"
"old=$([regex]::Matches($text, '\btotal_area\b').Count)"
"new=$([regex]::Matches($text, '\bsum_of_areas\b').Count)"
$global:LASTEXITCODE = 0
'@.Replace('__FOLDER__', $Folder)
    $said = Invoke-GuestCode -Code $code -TimeoutSec 90
    if ($said -notmatch '(?s)formatted=(\w+).*old=(\d+).*new=(\d+)') { throw "the guest did not look at $Folder : $said" }
    [pscustomobject]@{ Formatted = $Matches[1] -eq "True"; Old = [int]$Matches[2]; New = [int]$Matches[3]; Text = ($said -replace '\s+', ' ') }
}

# ---------------------------------------------------------------- the sessions

# Of a conversation only the tool calls, their answers and what Claude wrote: cut in the guest,
# so that nothing else of the file reaches this computer.
function Get-Transcript {
    param([Parameter(Mandatory)][string]$SessionId)
    $code = @'
function Get-Short($value) { $short = "$value"; if ($short.Length -gt 4000) { $short.Substring(0, 4000) + '...' } else { $short } }
$found = New-Object System.Collections.Generic.List[object]
$file = Get-ChildItem "$env:USERPROFILE\.claude\projects" -Recurse -Filter '__ID__.jsonl' -ErrorAction SilentlyContinue | Select-Object -First 1
if ($file) {
    $stream = [IO.File]::Open($file.FullName, 'Open', 'Read', 'ReadWrite, Delete')
    $reader = New-Object IO.StreamReader $stream, ([Text.Encoding]::UTF8)
    try {
        while ($null -ne ($line = $reader.ReadLine())) {
            try { $entry = $line | ConvertFrom-Json } catch { continue }
            if ($entry.isSidechain) { continue }
            foreach ($block in @($entry.message.content)) {
                if ($entry.type -eq 'assistant' -and $block.type -eq 'tool_use') {
                    $found.Add(@{ kind = 'use'; id = $block.id; name = $block.name; text = (Get-Short (ConvertTo-Json -InputObject $block.input -Depth 6 -Compress)) })
                } elseif ($entry.type -eq 'assistant' -and $block.type -eq 'text') {
                    $found.Add(@{ kind = 'text'; text = (Get-Short $block.text) })
                } elseif ($entry.type -eq 'user' -and $block.type -eq 'tool_result') {
                    $answer = if ($block.content -is [string]) { $block.content } else { @($block.content | ForEach-Object { $_.text }) -join "`n" }
                    $found.Add(@{ kind = 'result'; id = $block.tool_use_id; error = [bool]$block.is_error; text = (Get-Short $answer) })
                }
            }
        }
    } finally { $reader.Dispose() }
}
$text = ConvertTo-Json -InputObject @($found.ToArray()) -Depth 3 -Compress
'@.Replace('__ID__', $SessionId) + "`n" + $giveData
    ConvertFrom-GuestData (Invoke-GuestCode -Code $code -TimeoutSec 90) | ConvertFrom-Json
}

# The calls of one code tool with their answers.
function Get-ToolAnswers {
    param([object[]]$Entries, [string]$Tool)
    $ids = @($Entries | Where-Object { $_.kind -eq "use" -and $_.name -eq "mcp__feather__$Tool" } | ForEach-Object { $_.id })
    @($Entries | Where-Object { $_.kind -eq "result" -and $ids -contains $_.id } | ForEach-Object { $_.text })
}

function Save-Transcript {
    param([string]$Name, [object[]]$Entries)
    $lines = foreach ($entry in $Entries) {
        if ($entry.kind -eq "use") { "> $($entry.name) $($entry.text)" }
        elseif ($entry.kind -eq "result") { "< $(if ($entry.error) { 'error: ' })$($entry.text)" }
    }
    $last = $Entries | Where-Object { $_.kind -eq "text" } | Select-Object -Last 1
    $text = (@($lines) + "claude: $($last.text)") -join "`n"
    # In case a tool gave back a key or an address of the account.
    $text = $text -replace 'sk-ant-[\w-]+', '[removed]' -replace '[\w.+-]+@[\w-]+(\.[\w-]+)+', '[removed]'
    Set-Content (Join-Path $transcripts "$Name.txt") $text
}

function Show-RealSession {
    param([string]$Name)
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    Show-SessionList
    Select-SessionRow "$Name*"
}

# Waits until Claude has written -Marker. A question of Claude Code is seen as a call without an
# answer; it is pictured and answered with Enter, which is "Yes". -Closed says that there is no
# window to answer in.
function Wait-RealTurn {
    param([Parameter(Mandatory)][string]$SessionId, [Parameter(Mandatory)][string]$Marker, [string]$Name, [int]$Minutes = 20, [switch]$Closed)
    $deadline = (Get-Date).AddMinutes($Minutes)
    $since = @{}
    $count = -1
    $changed = Get-Date
    $nudges = 0
    while ($true) {
        $entries = @(Get-Transcript $SessionId)
        # A text that only announces the marker is followed by a call, so the end must hold
        # for one look more.
        if ($entries.Count -and $entries.Count -eq $count -and $entries[-1].kind -eq "text" -and $entries[-1].text -cmatch $Marker) {
            Save-Transcript $Name $entries
            return $entries
        }
        if ($entries.Count -ne $count) { $count = $entries.Count; $changed = Get-Date }
        $answered = @($entries | Where-Object { $_.kind -eq "result" } | ForEach-Object { $_.id })
        $open = @($entries | Where-Object { $_.kind -eq "use" -and $answered -notcontains $_.id })
        foreach ($use in $open) {
            if (-not $since.ContainsKey($use.id)) { $since[$use.id] = Get-Date; continue }
            if (-not $Closed -and $script:asking -contains $use.name -and $since[$use.id] -and ((Get-Date) - $since[$use.id]).TotalSeconds -ge 15) {
                Show-RealSession $Name
                Add-Picture "question-$Name-$($use.name -replace '^mcp__feather__', '')"
                Send-Keys "enter"
                $script:asked.Add("$($use.name)")
                $since[$use.id] = $null
                $changed = Get-Date
            }
        }
        # A question before anything was written, as about a folder, or for a tool not listed above.
        $working = @($open | Where-Object { $_.name -like "mcp__feather__get_*" })
        if (-not $Closed -and -not $working -and $nudges -lt 3 -and ((Get-Date) - $changed).TotalSeconds -ge 120) {
            $nudges++
            Show-RealSession $Name
            Add-Picture "stalled-$Name-$nudges"
            Send-Keys "enter"
            $changed = Get-Date
        }
        if ((Get-Date) -ge $deadline) {
            Save-Transcript $Name $entries
            if (-not $Closed) { Show-RealSession $Name }
            throw "no '$Marker' from the session '$Name' after $Minutes minutes; open calls: $(@($open | ForEach-Object { $_.name }) -join ', ')"
        }
        Start-Sleep -Seconds 5
    }
}

# A session of the real Claude Code, started through Feather's command line with its first prompt.
function Start-RealSession {
    param([string]$Name, [string]$Prompt, [string]$Options = "")
    $run = Invoke-SessionCommand "--new-session `"$project`" $Options --name `"$Name`" --model $Model --prompt -" $Prompt
    # 3: the agent asks something first, as whether it may trust the folder.
    if ($run.Exit -eq 3) {
        Show-RealSession $Name
        Add-Picture "asks-first-$Name"
        Send-Keys "enter"
    } elseif ($run.Exit -ne 0) {
        throw "the session '$Name' did not start: exit $($run.Exit): $($run.Problem) $($run.Output)"
    }
    $run.Session
}

# One step with its result, without the keys that a step of a group presses first: two times Esc
# opens a list of Claude Code.
function Invoke-RealStep {
    param([string]$Id, [string]$Title, [string]$Expect, [scriptblock]$Body)
    $script:stepEnd = (Get-AwakeSeconds) + 3600
    $script:pictures = [System.Collections.Generic.List[string]]::new()
    $script:verdict = $null
    $script:asked = [System.Collections.Generic.List[string]]::new()
    $script:Timing.Case = $Id
    try {
        & $Body
        if (-not $script:verdict) { throw "the step gave no verdict" }
        Add-Result -Id $Id -Title $Title -Expect $Expect -Status $script:verdict.Status -Observed $script:verdict.Observed `
            -Output $script:verdict.Output -Shots @($script:pictures)
    } catch {
        $problem = $_.Exception.Message
        try { Add-Picture "$Id-error" } catch { Write-Host "no picture: $($_.Exception.Message)" }
        Add-Result -Id $Id -Title $Title -Expect $Expect -Status error -Observed "the harness failed: $problem" -Shots @($script:pictures)
    } finally {
        $script:Timing.Case = ""
    }
}

# The three tools on one working copy, in words that cost little.
function Get-ToolPrompt {
    param([string]$Where, [string]$Marker)
    "Use the tools of the MCP server feather, with absolute paths $Where. " +
    "First write one line with the names of all tools that begin with mcp__feather__. " +
    "Then call get_file_problems for src\broken.rs with wait_seconds 600, and while its status is not checked call it again, at most 4 times. " +
    "Then call reformat_file for src\messy.rs. " +
    "Then call rename_refactoring on line 5 of src\shapes.rs to rename total_area to sum_of_areas. " +
    "Do not edit any file yourself and fix nothing. End your last reply with the word $Marker."
}

# What the three tools did in one working copy.
function Get-ToolChecks {
    param([object[]]$Entries, [string]$Folder)
    $problems = (Get-ToolAnswers $Entries "get_file_problems") -join "`n"
    $formatted = (Get-ToolAnswers $Entries "reformat_file") -join "`n"
    $renamed = (Get-ToolAnswers $Entries "rename_refactoring") -join "`n"
    $state = Get-ShopState $Folder
    @(
        (New-Check "the type error, from a checked file" ($problems -match '"checked"|status\W+checked' -and $problems -match 'mismatched types|E0308') $problems),
        (New-Check "reformat_file formatted the file" ($formatted -match 'formatted' -and $state.Formatted) "$formatted; on disk: $($state.Text)"),
        (New-Check "rename_refactoring renamed in all files and saved" ($state.Old -eq 0 -and $state.New -ge 3) "$renamed; on disk: $($state.Text)")
    )
}

# The terminal of the sign-in is maximized; a click on its title bar gives it the keyboard.
function Set-SignInFocus {
    $size = Get-GuestScreenSize
    Send-Click -X ([int]($size.Width / 2)) -Y 10
    Wait-ScreenSettled -TimeoutSec 3 -What "the terminal has the keyboard"
}

# Presses c at Claude Code's sign-in, which copies the address in the guest. $false when the guest's
# clipboard got no address. The address is never printed, and only -ToUser puts it on this
# computer's clipboard.
function Copy-SignInAddress {
    param([switch]$ToUser)
    Set-SignInFocus
    [void](Invoke-GuestCode -Code "Set-Clipboard -Value 'nothing'")
    Send-Text "c"
    $code = '$text = "$(Get-Clipboard -Raw)".Trim()' + "`n" + $giveData
    foreach ($attempt in 1..5) {
        Start-Sleep -Seconds 2
        $address = ConvertFrom-GuestData (Invoke-GuestCode -Code $code -TimeoutSec 90)
        if ($address -match '^https://(claude\.ai|claude\.com|platform\.claude\.com|console\.anthropic\.com)/\S+$') {
            if ($ToUser) { Set-Clipboard -Value $address }
            return $true
        }
    }
    $false
}

# /login and the first way to sign in, which is the subscription. A second try covers a question
# about the folder, which takes the first Enter.
function Start-SignIn {
    param([switch]$ToUser)
    foreach ($attempt in 1..2) {
        Set-SignInFocus
        Send-Keys (@("backspace") * 12)
        Send-Text "/login"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 8 -MinSec 4 -What "the ways to sign in"
        Send-Keys "enter"
        Wait-ScreenSettled -TimeoutSec 20 -MinSec 8 -What "the sign-in"
        if (Copy-SignInAddress -ToUser:$ToUser) { return $true }
    }
    $false
}

# The file that Claude Code was started with, and the socket of its run beside its folder.
function Get-ToolsLayout {
    param([string]$Name)
    $code = @'
$line = "$((Get-CimInstance Win32_Process -Filter "Name='claude.exe'" | Where-Object { "$($_.CommandLine)" -match '__NAME__' } | Select-Object -First 1).CommandLine)"
$config = [regex]::Match($line, '--mcp-config\s+"?([^"]+?mcp\.json)').Groups[1].Value
"config=$config"
if ($config) { "socket=$(@(Get-ChildItem -LiteralPath (Join-Path (Split-Path -Parent (Split-Path -Parent $config)) 's') -Force -ErrorAction SilentlyContinue | ForEach-Object { $_.Name }) -contains 's')" }
'@.Replace('__NAME__', $Name)
    (Invoke-GuestCode -Code $code -TimeoutSec 90).Trim()
}

# The claude.exe of the session with this name.
function Test-RealRuns {
    param([string]$Name)
    $code = "`"claude=`$(@(Get-CimInstance Win32_Process -Filter `"Name='claude.exe'`" | Where-Object { `$_.CommandLine -match '$Name' }).Count)`""
    [pscustomobject]@{
        Feather = @(Get-AppProcesses | Where-Object { $_.Main }).Count -ge 1
        Claude  = (Invoke-GuestCode -Code $code -InProcess) -match 'claude=[1-9]'
    }
}

# A second Claude Code session, which Feather did not start, sends the message and ends.
function Send-PeerMessage {
    param([string]$Name, [string]$Message)
    $prompt = "Send the Claude Code session named $Name exactly this message with SendMessage, once: $Message " +
    "Then tell in one line what the tool answered."
    $code = @'
$prompt = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__PROMPT__'))
$env:Path = '__PATH__;' + $env:Path
Set-Location -LiteralPath '__PROJECT__'
$text = $prompt | & '__CLAUDE__' -p --model __MODEL__ --allowedTools 'SendMessage,ListAgents' 2>&1 | Out-String
$global:LASTEXITCODE = 0
'@.Replace('__PROMPT__', (ConvertTo-GuestText $prompt)).Replace('__PATH__', "$toolPath;$($script:guestGit)").
        Replace('__PROJECT__', $project).Replace('__CLAUDE__', $claude).Replace('__MODEL__', $Model) + "`n" + $giveData
    (ConvertFrom-GuestData (Invoke-GuestCode -Code $code -TimeoutSec 240)).Trim()
}

# One of the three ways of closing the window with an idle session: "none", "claude" or "user".
function Test-RealClosing {
    param([string]$Keep, [int]$Number)
    $name = "vm-$Keep-$Number"
    Stop-App
    $script:openProject = ""
    Start-Feather $project
    $first = if ($Keep -eq "claude") {
        "Call mcp__feather__keep_session_running with the reason waits for the vm sender and 30 minutes. Then reply with the word READY."
    } else { "Reply with the word READY and do nothing else." }
    $session = Start-RealSession $name $first
    $before = @(Wait-RealTurn -SessionId $session.session_id -Marker "READY" -Name $name -Minutes 5)
    if ($Keep -eq "user") {
        Show-GuestWindow -ProcessName $app.Process | Out-Null
        Show-SessionList
        Select-SessionRow "$name*" -Button right
        Add-Picture "$name-menu"
        Select-Named "Keep Running When Closed"
        Wait-Settled "the switch" 2
        Add-Picture "$name-list"
    }
    $earlier = @(Get-ToolAnswers $before "get_file_problems").Count
    Show-GuestWindow -ProcessName $app.Process | Out-Null
    $closed = Close-AgentWindow
    Add-ToastPicture "$name-toast"
    # An idle session that nobody keeps ends with the window; a kept one must outlive the quiet minute.
    Hold-For 100 -Reason "past the quiet minute that follows a session's work"
    $runs = Test-RealRuns $name
    $checks = @(New-Check "no window after Alt+F4" $closed "a window stayed")
    if ($Keep -ne "none") {
        $checks += New-Check "Feather and Claude Code still run after 100 s" ($runs.Feather -and $runs.Claude) "Feather $($runs.Feather), claude $($runs.Claude)"
        $text = if ($Keep -eq "user") { "*Kept running by you*" } else { "*Kept running by Claude Code until *: waits for the vm sender*" }
        $names = Get-TrayWindowNames "$name-tray" "Stop $name*"
        $checks += New-Check "the tray shows $text" (@($names | Where-Object { $_ -like $text }).Count -ge 1) ($names -join " | ")
        Close-TrayWindow
    } else {
        $checks += New-Check "Feather and Claude Code are gone after 100 s" (-not $runs.Feather -and -not $runs.Claude) "Feather $($runs.Feather), claude $($runs.Claude)"
    }
    $message = "Call mcp__feather__get_file_problems for $project\src\broken.rs, again while its status is not checked, at most 3 times. Do not reply to the sender. End your own reply with the word WOKE."
    $sent = Send-PeerMessage $name $message
    Set-Content (Join-Path $transcripts "$name-sender.txt") $sent
    if ($Keep -ne "none") {
        $after = @(Wait-RealTurn -SessionId $session.session_id -Marker "WOKE" -Name $name -Minutes 8 -Closed)
        $answers = @(Get-ToolAnswers $after "get_file_problems" | Select-Object -Skip $earlier)
        $checks += New-Check "the message woke the session, and its code tool checked the file with the window closed" (($answers -join "`n") -match 'checked') "$($answers -join ' ') / sender: $sent"
        $processes = @(Get-AppProcesses)
        $names = Get-TrayWindowNames "$name-tray-before-stop" "Stop $name*"
        $stopped = Invoke-NamedControl "Stop $name*" -ProcessName "feathercode-tray" -TimeoutSec 8
        $checks += New-Check "Stop in the tray" $stopped ($names -join " | ")
        $gone = Wait-ProcessesGone $processes 60
        $checks += New-Check "everything ended after Stop" ($gone.Left.Count -eq 0) ($gone.Left -join " ; ")
        # The tray reads the sessions every 2 s.
        $dropped = Wait-Step "the tray no longer lists the session" 15 {
            (Get-TrayPopupWindow) -and -not (Invoke-NamedControl "Stop $name*" -ProcessName "feathercode-tray" -NoClick -TimeoutSec 1)
        }
        $checks += New-Check "the tray no longer lists it" $dropped "it still does, or its window closed"
        Add-Picture "$name-stopped"
        # Closes the tray's window.
        Send-Keys "esc"
    } else {
        Start-Sleep -Seconds 20
        $after = @(Get-Transcript $session.session_id)
        Save-Transcript $name $after
        $woke = @($after | Where-Object { $_.kind -eq "text" -and $_.text -cmatch "WOKE" }).Count
        $checks += New-Check "the message reaches no session" ($woke -eq 0 -and -not (Test-RealRuns $name).Claude) "sender: $sent"
    }
    Set-Checks $checks -Look "the pictures '$name-*'" -Output "the sender said: $sent`n$(Get-Content -Raw (Join-Path $transcripts "$name.txt"))"
}

# ---------------------------------------------------------------- the phases

function Invoke-Prepare {
    if ((Get-VmState) -ne "Off") { throw "the guest '$VmName' is $(Get-VmState), not Off; another run may be using it. If it is yours, run -Finish first" }
    $setup = (Resolve-Path -LiteralPath $Installer).Path
    $cache = Join-Path $root "target\vm-cache"
    Initialize-FeatureGroups -GitZip $GitZip -Cache $cache
    if ($script:gitProblem) { throw "there is no git for the guest: $($script:gitProblem)" }
    $rustup = Get-CachedDownload "https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-gnu/rustup-init.exe" $cache
    $video = Get-VMVideo -VMName $VmName
    Get-ChildItem $shots -Filter "*.png" | Remove-Item -Force
    $script:shotCount = 0
    # Written first, so that -Finish can end a run that stops half way.
    Save-State ([pscustomobject]@{
            setup = $setup; checks = 0; snapshot = $Snapshot
            checkpoints = @(Get-VMSnapshot -VMName $VmName | ForEach-Object { $_.Id.ToString() })
            video = @{ type = "$($video.ResolutionType)"; width = $video.HorizontalResolution; height = $video.VerticalResolution }
        })
    Restore-Guest -Snapshot $Snapshot
    $width, $height = $Screen -split "x"
    Set-VMVideo -VMName $VmName -ResolutionType Single -HorizontalResolution $width -VerticalResolution $height
    if (-not (Get-VMNetworkAdapter -VMName $VmName).SwitchName) { Connect-VMNetworkAdapter -VMName $VmName -SwitchName "Default Switch" }
    try {
        Start-Guest -MemoryMb $MemoryMb -MinMemoryMb $MemoryMb -WaitMin 5
    } catch {
        Remove-Item $stateFile -Force
        throw "The session with the real Claude Code needs $MemoryMb MB for the guest, and this computer could not give it. Close what holds memory and run -Prepare again, or try -MemoryMb 3072, below what Claude Code asks for. $($_.Exception.Message)"
    }
    Wait-Guest -TimeoutSec 900
    $said = Invoke-GuestCode -Code @'
$ok = $false
foreach ($attempt in 1..30) {
    try { foreach ($name in 'claude.ai', 'api.anthropic.com', 'static.rust-lang.org') { [void][Net.Dns]::GetHostAddresses($name) }; $ok = $true; break }
    catch { Start-Sleep -Seconds 3 }
}
"network=$ok"
'@ -TimeoutSec 180
    if ($said -notmatch 'network=True') { throw "the guest has no network. Check the switch of the virtual machine, then run -Finish and -Prepare again." }

    "installing Feather and Git"
    Copy-ToGuest -Path $setup -GuestDirectory "$guestHome\Downloads"
    # Install-IfMissing reads this name.
    $guestSetup = "$guestHome\Downloads\$(Split-Path -Leaf $setup)"
    Install-IfMissing
    Install-GuestGit

    "installing rustup, rust-analyzer and rustfmt"
    Copy-ToGuest -Path $rustup -GuestDirectory "C:\vmtest\download"
    $code = @'
$process = Start-Process 'C:\vmtest\download\rustup-init.exe' -ArgumentList '-y', '--default-host', 'x86_64-pc-windows-gnu', '--default-toolchain', 'stable', '--profile', 'minimal' -PassThru -WindowStyle Hidden
$null = $process.Handle
if (-not $process.WaitForExit(480000)) { throw 'rustup still installs' }
if ($process.ExitCode) { throw "rustup-init ended with $($process.ExitCode)" }
& "$env:USERPROFILE\.cargo\bin\rustup.exe" component add rust-analyzer rustfmt rust-src
if ($LASTEXITCODE) { throw 'rustup did not add the components' }
'rust=ready'
'@
    if ((Invoke-GuestCode -Code $code -TimeoutSec 590) -notmatch 'rust=ready') { throw "rustup was not installed" }

    "installing Claude Code"
    $code = @'
& powershell.exe -NoProfile -ExecutionPolicy Bypass -Command 'irm https://claude.ai/install.ps1 | iex'
if ($LASTEXITCODE) { throw "the installer of Claude Code ended with $LASTEXITCODE" }
$folder = "$env:USERPROFILE\.local\bin"
if (-not (Test-Path "$folder\claude.exe")) { throw 'the installer left no claude.exe' }
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
if (";$path;" -notlike "*;$folder;*") { [Environment]::SetEnvironmentVariable('Path', ("$path".TrimEnd(';') + ";$folder"), 'User') }
"version=$(& "$folder\claude.exe" --version)"
$global:LASTEXITCODE = 0
'@
    $said = Invoke-GuestCode -Code $code -TimeoutSec 590
    if ($said -notmatch 'version=(.+)') { throw "Claude Code was not installed: $said" }
    "Claude Code $($Matches[1].Trim())"

    # So that the first start asks only about the folder. The permission mode is the one that
    # asks, since in the others nothing shows which tools ask. IS_DEMO keeps the address of the
    # account out of the terminal and so out of the pictures.
    $settings = @{
        model               = $Model
        theme               = "dark"
        crossSessionInbound = "accept"
        permissions         = @{ defaultMode = "default" }
        env                 = @{
            DISABLE_AUTOUPDATER                                = "1"
            IS_DEMO                                            = "1"
            ENABLE_TOOL_SEARCH                                 = "false"
            CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY                = "1"
            CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN               = "1"
            CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL = "1"
        }
    } | ConvertTo-Json -Depth 5
    $code = @'
New-Item -ItemType Directory -Force "$env:USERPROFILE\.claude" | Out-Null
$utf8 = New-Object System.Text.UTF8Encoding $false
[IO.File]::WriteAllText("$env:USERPROFILE\.claude\settings.json", [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__SETTINGS__')), $utf8)
$file = "$env:USERPROFILE\.claude.json"
$data = if (Test-Path $file) { [IO.File]::ReadAllText($file) | ConvertFrom-Json } else { New-Object psobject }
$data | Add-Member -NotePropertyName hasCompletedOnboarding -NotePropertyValue $true -Force
# The folder of the project is trusted already, so that the user is asked nothing but to sign in.
$projects = if ($data.projects) { $data.projects } else { New-Object psobject }
foreach ($key in '__PROJECT__', '__SLASHES__') { $projects | Add-Member -NotePropertyName $key -NotePropertyValue ([pscustomobject]@{ hasTrustDialogAccepted = $true }) -Force }
$data | Add-Member -NotePropertyName projects -NotePropertyValue $projects -Force
[IO.File]::WriteAllText($file, (ConvertTo-Json -InputObject $data -Depth 20), $utf8)
'@.Replace('__SETTINGS__', (ConvertTo-GuestText $settings)).Replace('__PROJECT__', $project).Replace('__SLASHES__', $project.Replace('\', '/'))
    [void](Invoke-GuestCode -Code $code -TimeoutSec 90)

    New-ShopProject
    Set-GuestSettings @{ enable_language_server = $true }
    Set-GuestFile $keymap $keys

    $open = "`$env:Path = '$toolPath;$($script:guestGit);' + `$env:Path`nSet-Location -LiteralPath '$project'`nclaude"
    Start-GuestExe -Exe $script:guestPowershell -Arguments "-NoLogo", "-NoExit", "-WindowStyle", "Maximized", "-ExecutionPolicy", "Bypass", "-EncodedCommand",
        ([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($open)))
    Wait-ScreenSettled -TimeoutSec 40 -MinSec 15 -What "Claude Code has started"
    $hasAddress = Start-SignIn
    Shot "sign-in-waits" | Out-Null

    if ($hasAddress) {
        @"

The sign-in waits in the guest. When the user is ready, run -LoginLink: it puts a fresh address on their
clipboard. Then the user only does this:
1. Paste the address into a browser here, sign in, and copy the code that the page shows.
2. Open the guest's window (vmconnect.exe localhost "$VmName"; the basic session is enough),
   choose Clipboard > Type clipboard text, and press Enter.
3. Tell the director: signed in.
Then run -Check. The sign-in stays in the running guest until -Finish. Take no checkpoint of the guest.
"@
    } else {
        @"

The guest runs, and the sign-in gave no address. Read the screenshot 'sign-in-waits' and repair that first.
"@
    }
}

# The sign-in address from the guest's clipboard to this computer's, without printing it.
function Invoke-LoginLink {
    [void](Read-State)
    Assert-Running
    # Always a new sign-in: the page refuses the address of one that has waited long, and a code
    # fits only the sign-in that its address came from. Escape leaves the old one, or its error.
    Set-SignInFocus
    foreach ($press in 1..2) {
        Send-Keys "esc"
        Start-Sleep -Milliseconds 700
    }
    if (-not (Start-SignIn -ToUser)) {
        Shot "sign-in-missing" | Out-Null
        throw "the guest gave no sign-in address; read the screenshot 'sign-in-missing'"
    }
    Shot "sign-in-new" | Out-Null
    "The sign-in address is on your clipboard."
}

function Invoke-Check {
    $state = Read-State
    Assert-Running
    Wait-Guest -TimeoutSec 300
    if (-not (Test-SignedIn)) { throw "Claude Code in the guest is not signed in. Sign in as -Prepare said, then run -Check again." }
    $number = [int]$state.checks + 1
    $state.checks = $number
    Save-State $state

    # A clean start: no session of an earlier check, and none of its switches.
    Stop-App
    $script:openProject = ""
    [void](Invoke-GuestCode -Code "Get-Process claude -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item `"`$env:LOCALAPPDATA\FeatherCode\db`", `"`$env:LOCALAPPDATA\FeatherCode\background_agents.json`" -Recurse -Force -ErrorAction SilentlyContinue" -InProcess)
    Set-GuestSettings @{ enable_language_server = $true }
    Set-GuestFile $keymap $keys
    New-ShopProject
    Restart-GuestTray
    Start-Feather $project
    Open-InApp "$project\src\main.rs"

    if ($Part -contains "tools") {
        Invoke-RealStep -Id "R1" -Title "The server is listed; problems, format and rename" -Expect "eight tools; the type error; the file formatted; the function renamed" {
            $name = "vm-main-$number"
            $session = Start-RealSession $name (Get-ToolPrompt "below $project" "FINISHED")
            $entries = @(Wait-RealTurn -SessionId $session.session_id -Marker "FINISHED" -Name $name -Minutes 30)
            Show-RealSession $name
            Add-Picture "main-done"
            $said = @($entries | Where-Object { $_.kind -eq "text" } | ForEach-Object { $_.text }) -join "`n"
            $checks = @(New-Check "the server's eight tools are listed" (@("get_file_problems", "reformat_file", "rename_refactoring", "search_symbol", "get_symbol_info", "get_run_configurations", "keep_session_running", "release_session" | Where-Object { $said -notmatch $_ }).Count -eq 0) $said)
            $checks += Get-ToolChecks $entries $project
            $layout = Get-ToolsLayout $name
            $checks += New-Check "Claude Code got agent_tools\<run>\<id>\mcp.json, and the run has its socket s\s" `
                ($layout -match 'config=.*\\agent_tools\\[0-9a-f]{8}\\[0-9a-f-]{36}\\mcp\.json' -and $layout -match 'socket=True') $layout
            Set-Checks $checks -Look "'question-*': Claude Code asks before reformat_file and rename_refactoring, and for no other code tool; asked: $($script:asked -join ', ')" `
                -Output (Get-Content -Raw (Join-Path $transcripts "$name.txt"))
        }
        [void](Get-GuestGit $project "checkout -q -- .")
    }

    if ($Part -contains "worktrees") {
        Invoke-RealStep -Id "R2" -Title "The same in a session with a worktree of its own" -Expect "the answers and the changes are the worktree's; the checkout stays" {
            $name = "vm-tree-$number"
            $session = Start-RealSession $name (Get-ToolPrompt "below your current working folder" "FINISHED") "--worktree=vm/tree-$number"
            $entries = @(Wait-RealTurn -SessionId $session.session_id -Marker "FINISHED" -Name $name -Minutes 30)
            Show-RealSession $name
            Add-Picture "tree-done"
            $checks = @(New-Check "the session is in a worktree" ($session.folder -and $session.folder -ne $project) "$($session.folder)")
            $checks += Get-ToolChecks $entries $session.folder
            $main = Get-ShopState $project
            $checks += New-Check "the checkout is as before" ($main.New -eq 0 -and -not $main.Formatted) $main.Text
            Set-Checks $checks -Look "'question-*'; asked: $($script:asked -join ', ')" -Output (Get-Content -Raw (Join-Path $transcripts "$name.txt"))
        }
        Invoke-RealStep -Id "R3" -Title "The same after EnterWorktree" -Expect "the new worktree answers, which Feather has not opened; the checkout stays" {
            $name = "vm-enter-$number"
            [void](Get-GuestGit $project "worktree prune")
            $prompt = "First call EnterWorktree with the name vm-entered. " + (Get-ToolPrompt "below the new worktree" "FINISHED")
            $session = Start-RealSession $name $prompt
            $entries = @(Wait-RealTurn -SessionId $session.session_id -Marker "FINISHED" -Name $name -Minutes 30)
            Show-RealSession $name
            Add-Picture "entered-done"
            $checks = Get-ToolChecks $entries $entered
            $main = Get-ShopState $project
            $checks += New-Check "the checkout is as before" ($main.New -eq 0 -and -not $main.Formatted) $main.Text
            $checks += New-Check "still one window" (@(Get-AppWindows).Count -eq 1) "$(@(Get-AppWindows) -join ', ')"
            Set-Checks $checks -Look "no project for 'vm-entered' in the list of sessions; asked: $($script:asked -join ', ')" -Output (Get-Content -Raw (Join-Path $transcripts "$name.txt"))
        }
    }

    if ($Part -contains "closing") {
        # The kept one by the user comes last: its switch is saved with its session.
        Invoke-RealStep -Id "R4" -Title "Closing, not kept" -Expect "the idle session ends with the window, and a message reaches nothing" { Test-RealClosing -Keep "none" -Number $number }
        Invoke-RealStep -Id "R5" -Title "Closing, kept by Claude" -Expect "a message from another session starts a turn whose code tool works; Stop ends it" { Test-RealClosing -Keep "claude" -Number $number }
        Invoke-RealStep -Id "R6" -Title "Closing, kept by the user" -Expect "the same with Keep Running When Closed" { Test-RealClosing -Keep "user" -Number $number }
    }

    Copy-GuestLogs $logs
    Copy-Item (Join-Path $logs "results.json") (Join-Path $logs "results-check-$number.json") -Force
    $counts = $results | Group-Object status | ForEach-Object { "$($_.Count) $($_.Name)" }
    "done: $($counts -join ', '); evidence in $Report"
    "next: read every screenshot and every transcript, then write the report. The guest runs on; end with -Finish."
}

function Invoke-Install {
    $state = Read-State
    Assert-Running
    $setup = (Resolve-Path -LiteralPath $Install).Path
    Stop-App
    $script:openProject = ""
    # The setup program starts the tray again.
    [void](Invoke-GuestCode -Code "Get-Process feathercode-tray -ErrorAction SilentlyContinue | Stop-Process -Force" -InProcess)
    Copy-ToGuest -Path $setup -GuestDirectory "$guestHome\Downloads"
    $run = Invoke-GuestSetup -Exe "$guestHome\Downloads\$(Split-Path -Leaf $setup)" -LogName "setup-over"
    if ($run.Output -notmatch 'setup exit: 0') { throw "the install over the running guest failed: $($run.Output)" }
    $state.setup = $setup
    Save-State $state
    "installed $(Split-Path -Leaf $setup); the sign-in stays"
}

function Invoke-Finish {
    $state = Read-State
    try {
        if ((Get-VmState) -eq "Running") {
            $code = "& '$claude' auth logout *> `$null`n`"loggedout=`$(`$LASTEXITCODE -eq 0)`"`n`$global:LASTEXITCODE = 0"
            try {
                if ((Invoke-GuestCode -Code $code -TimeoutSec 120) -notmatch 'loggedout=True') { throw "Claude Code did not sign out" }
                "signed out"
            } catch {
                Write-Warning "$($_.Exception.Message). The restore removes the sign-in from the guest; you can also end it in the settings of your Claude account."
            }
            Stop-Guest
        }
    } finally {
        Restore-Guest -Snapshot $state.snapshot
        Set-VMVideo -VMName $VmName -ResolutionType $state.video.type -HorizontalResolution $state.video.width -VerticalResolution $state.video.height
    }
    $new = @(Get-VMSnapshot -VMName $VmName | Where-Object { $state.checkpoints -notcontains $_.Id.ToString() })
    if ($new) { Write-Warning "the guest has checkpoints that were not there before, which may hold the sign-in: $(@($new | ForEach-Object { $_.Name }) -join ', '). Delete them." }
    Remove-Item $stateFile -Force
    "the guest is $(Get-VmState), restored to '$($state.snapshot)'"
}

try {
    switch ($phase) {
        "Prepare" { Invoke-Prepare }
        "LoginLink" { Invoke-LoginLink }
        "SignedIn" {
            Assert-Running
            if (-not (Test-SignedIn)) { throw "Claude Code in the guest is not signed in." }
            "Claude Code in the guest is signed in."
        }
        "Check" { Invoke-Check }
        "Install" { Invoke-Install }
        "Finish" { Invoke-Finish }
    }
} finally {
    # The helper in the guest belongs to this process.
    if ((Get-VmState) -eq "Running") { Stop-GuestAgent }
}
