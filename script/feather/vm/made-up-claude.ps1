# A made-up Claude Code for the test of the installed app (group T14): the guest
# has no node, no Python and no login for a real agent. It runs in Windows
# PowerShell 5.1 behind a claude.cmd that stands on the guest's PATH. It takes
# --settings and --resume, runs the hook commands of the settings file with the
# event as JSON on their input, and reacts to lines typed into its terminal:
#   work N  UserPromptSubmit, a line every second for N seconds, then Stop
#   sub N   the same as work N, and its Stop names a subagent that still runs
#   ask     PermissionRequest, waits for a line, then goes on and Stop
#   wait    UserPromptSubmit, waits for a line while it works, then Stop
#   plan    UserPromptSubmit, then Stop with a job every hour at :23
#   once    the same with a job that runs one time, three minutes from now
#   unplan  UserPromptSubmit, then Stop with no job
#   exit    ends
# Every step is written with its time and the process id to claude.log beside
# this file, so that the test reads no text off the screen.
# Keep this file ASCII: Windows PowerShell reads a script without a mark as ANSI.
# No param block: it would take --settings for the name of a parameter.
$ErrorActionPreference = 'Stop'

$utf8 = New-Object System.Text.UTF8Encoding $false
$logFile = Join-Path $PSScriptRoot 'claude.log'

function Write-Log([string]$Text) {
    [IO.File]::AppendAllText($logFile, ('{0} pid={1} {2}' -f (Get-Date).ToString('o'), $PID, $Text) + "`n", $utf8)
}

Write-Log "start arguments=$($args -join ' ')"
Write-Log "folder=$((Get-Location).ProviderPath)"
Write-Log "report=$env:FEATHER_AGENT_REPORT"

$settingsPath = $null
$resumed = $null
for ($index = 0; $index -lt $args.Count; $index++) {
    if ($args[$index] -eq '--settings') { $settingsPath = [string]$args[++$index] }
    elseif ($args[$index] -eq '--resume') { $resumed = [string]$args[++$index] }
}

# A hook's input must start with the JSON itself: a console in UTF-8 would put a
# byte order mark before it.
try { [Console]::InputEncoding = $utf8 } catch { Write-Log "the input encoding stays: $($_.Exception.Message)" }

$settings = $null
if ($settingsPath) {
    try {
        $settings = [IO.File]::ReadAllText($settingsPath, $utf8) | ConvertFrom-Json
    } catch {
        Write-Log "no settings: $($_.Exception.Message)"
    }
}
$session = if ($resumed) { $resumed } else { [guid]::NewGuid().ToString() }
Write-Log "session=$session"

# Every group of an event runs: the matchers only narrow events that this
# program does not send.
function Invoke-Hooks([string]$Name, [hashtable]$Extra = @{}) {
    $data = [ordered]@{ hook_event_name = $Name; session_id = $session; cwd = (Get-Location).ProviderPath }
    foreach ($key in $Extra.Keys) { $data[$key] = $Extra[$key] }
    $bytes = $utf8.GetBytes((ConvertTo-Json -InputObject $data -Depth 5 -Compress))
    $hooks = @($settings.hooks.$Name | ForEach-Object { $_.hooks } | Where-Object { $_ })
    if (-not $hooks.Count) {
        Write-Log "hook $Name none"
        return
    }
    foreach ($hook in $hooks) {
        try {
            $start = New-Object System.Diagnostics.ProcessStartInfo
            $start.FileName = $hook.command
            $start.Arguments = @($hook.args | Where-Object { $null -ne $_ } | ForEach-Object { '"' + ($_ -replace '"', '\"') + '"' }) -join ' '
            $start.UseShellExecute = $false
            $start.RedirectStandardInput = $true
            $start.RedirectStandardError = $true
            $process = [System.Diagnostics.Process]::Start($start)
            $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
            $process.StandardInput.Close()
            $problem = $process.StandardError.ReadToEndAsync()
            $seconds = if ($hook.timeout) { [int]$hook.timeout } else { 60 }
            if (-not $process.WaitForExit($seconds * 1000)) {
                $process.Kill()
                Write-Log "hook $Name timed out"
                continue
            }
            Write-Log "hook $Name exit=$($process.ExitCode) $(($problem.Result -replace '\s+', ' ').Trim())"
        } catch {
            Write-Log "hook $Name failed: $($_.Exception.Message)"
        }
    }
}

if ($resumed) {
    Write-Host "RESUMED $resumed"
    Write-Log "RESUMED $resumed"
}
Invoke-Hooks 'SessionStart' @{ source = $(if ($resumed) { 'resume' } else { 'startup' }) }
Write-Host "Made-up claude, session $session"
Write-Host 'work N, sub N, ask, wait, plan, once, unplan or exit'

while ($true) {
    Write-Host -NoNewline '> '
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    $line = $line.Trim()
    if (-not $line) { continue }
    Write-Log "read $line"
    if ($line -eq 'exit') { break }
    if ($line -match '^work\s+(\d{1,4})$') {
        $parts = [int]$Matches[1]
        Invoke-Hooks 'UserPromptSubmit' @{ prompt = $line }
        for ($part = 1; $part -le $parts; $part++) {
            Start-Sleep -Seconds 1
            Write-Host "part $part of $parts"
        }
        Invoke-Hooks 'Stop'
        Write-Host 'Done.'
    } elseif ($line -match '^sub\s+(\d{1,4})$') {
        Invoke-Hooks 'UserPromptSubmit' @{ prompt = $line }
        Start-Sleep -Seconds ([int]$Matches[1])
        Invoke-Hooks 'Stop' @{ background_tasks = @(@{ id = 'a1'; type = 'subagent'; status = 'running' }) }
        Write-Host 'Done, a subagent still runs.'
    } elseif ($line -eq 'wait') {
        Invoke-Hooks 'UserPromptSubmit' @{ prompt = $line }
        $answer = [Console]::In.ReadLine()
        if ($null -eq $answer) { break }
        Write-Log "answer $answer"
        Invoke-Hooks 'Stop'
        Write-Host 'Done.'
    } elseif ($line -eq 'ask') {
        Invoke-Hooks 'UserPromptSubmit' @{ prompt = $line }
        Invoke-Hooks 'PermissionRequest' @{ tool_name = 'Bash' }
        Write-Host 'May I run a made-up command? Type a line.'
        $answer = [Console]::In.ReadLine()
        if ($null -eq $answer) { break }
        Write-Log "answer $answer"
        Invoke-Hooks 'PostToolUse' @{ tool_name = 'Bash' }
        Invoke-Hooks 'Stop'
        Write-Host 'Done.'
    } elseif ($line -eq 'plan' -or $line -eq 'once' -or $line -eq 'unplan') {
        Invoke-Hooks 'UserPromptSubmit' @{ prompt = $line }
        $jobs = @()
        if ($line -eq 'plan') {
            $jobs = @(@{ id = '1a2b3c4d'; schedule = '23 * * * *'; recurring = $true; prompt = 'Check the build' })
        } elseif ($line -eq 'once') {
            $time = (Get-Date).AddMinutes(3)
            $jobs = @(@{ id = '1a2b3c4d'; schedule = ('{0} {1} * * *' -f $time.Minute, $time.Hour); recurring = $false; prompt = 'Look once' })
        }
        Invoke-Hooks 'Stop' @{ session_crons = $jobs }
        Write-Host 'Done.'
    } else {
        Write-Host 'Nothing to do.'
    }
}
Invoke-Hooks 'SessionEnd' @{ reason = 'other' }
Write-Log 'ended'
