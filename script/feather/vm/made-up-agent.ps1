# A made-up agent for the test of the installed app (group T13): the guest has no
# node, no Python and no login for a real agent. It speaks the Agent Client
# Protocol, version 1, over stdin and stdout, one JSON message per line, in UTF-8
# without a byte order mark. It runs in Windows PowerShell 5.1 as a custom agent
# of the guest's settings, and reacts to words of the prompt:
#   work N  a text part every second for N seconds, then the turn ends
#   ask     asks for a permission and waits for the answer
#   leave   leaves a command running and ends the turn
# Every message is written to agent.log with the process id, and a left
# command's process id to left.pid, both in -Folder.
# Keep this file ASCII: Windows PowerShell reads a script without a mark as ANSI.
param([string]$Folder = 'C:\vmtest\made-up-agent')
$ErrorActionPreference = 'Stop'

$utf8 = New-Object System.Text.UTF8Encoding $false
$sessionFolder = Join-Path $Folder 'sessions'
New-Item -ItemType Directory -Force $sessionFolder | Out-Null
$logFile = Join-Path $Folder 'agent.log'

# Shared for writing: a second agent process may write the same log.
function Add-Line([string]$File, [string]$Text) {
    $bytes = $utf8.GetBytes($Text + "`n")
    for ($attempt = 0; $attempt -lt 20; $attempt++) {
        try {
            $stream = New-Object IO.FileStream($File, [IO.FileMode]::Append, [IO.FileAccess]::Write, [IO.FileShare]'ReadWrite, Delete')
            try { $stream.Write($bytes, 0, $bytes.Length) } finally { $stream.Dispose() }
            return
        } catch [IO.IOException] {
            Start-Sleep -Milliseconds 20
        }
    }
}

function Write-Log([string]$Direction, [string]$Text) {
    Add-Line $logFile ('{0} pid={1} {2} {3}' -f (Get-Date).ToString('o'), $PID, $Direction, $Text)
}

$output = [Console]::OpenStandardOutput()

function Send-Message($Message) {
    $Message['jsonrpc'] = '2.0'
    $text = ConvertTo-Json -InputObject $Message -Depth 20 -Compress
    Write-Log 'out' $text
    $bytes = $utf8.GetBytes($text + "`n")
    $output.Write($bytes, 0, $bytes.Length)
    $output.Flush()
}

function Send-Result($Id, $Result) { Send-Message @{ id = $Id; result = $Result } }

function Send-Failure($Id, [int]$Code, [string]$Message) {
    Send-Message @{ id = $Id; error = @{ code = $Code; message = $Message } }
}

function Get-HistoryFile([string]$Session) {
    Join-Path $sessionFolder (($Session -replace '[^\w-]', '_') + '.jsonl')
}

# What a session/load replays later.
function Save-Update([string]$Session, $Update) {
    Add-Line (Get-HistoryFile $Session) (ConvertTo-Json -InputObject $Update -Depth 20 -Compress)
}

function Send-Update([string]$Session, $Update) {
    Send-Message @{ method = 'session/update'; params = @{ sessionId = $Session; update = $Update } }
}

function Send-Text([string]$Session, [string]$Text) {
    $update = @{ sessionUpdate = 'agent_message_chunk'; content = @{ type = 'text'; text = $Text } }
    Save-Update $Session $update
    Send-Update $Session $update
}

# The turns that have not ended, by session.
$turns = @{}
$script:sessionCount = 0
$script:permissionCount = 0

function Stop-Turn([string]$Session, [string]$Reason) {
    $turn = $turns[$Session]
    if (-not $turn) { return }
    $turns.Remove($Session)
    Send-Result $turn.Id @{ stopReason = $Reason }
}

# The command is started through the shell, so that it gets none of this
# process's pipes: the client must see them close when this process ends.
function Start-LeftCommand {
    $command = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\cmd.exe') `
        -ArgumentList '/c', 'powershell -NoProfile -NonInteractive -Command "Start-Sleep 600"' -WindowStyle Hidden -PassThru
    [IO.File]::WriteAllText((Join-Path $Folder 'left.pid'), "$($command.Id)")
    Write-Log 'note' "left a command running, cmd.exe process $($command.Id)"
}

function Start-Turn($Id, [string]$Session, [string]$Prompt) {
    if ($turns[$Session]) {
        Send-Failure $Id -32600 'a turn of this session is running'
        return
    }
    Save-Update $Session @{ sessionUpdate = 'user_message_chunk'; content = @{ type = 'text'; text = $Prompt } }
    if ($Prompt -match '\bwork\s+(\d{1,4})\b') {
        $turns[$Session] = @{ Id = $Id; Kind = 'work'; Done = 0; Parts = [int]$Matches[1]; Clock = [Diagnostics.Stopwatch]::StartNew() }
    } elseif ($Prompt -match '\bask\b') {
        $script:permissionCount++
        $request = "made-up-permission-$($script:permissionCount)"
        $turns[$Session] = @{ Id = $Id; Kind = 'ask'; Request = $request }
        $call = @{ toolCallId = "made-up-call-$($script:permissionCount)"; title = 'Run a made-up command'; kind = 'execute'; status = 'pending' }
        Send-Message @{
            id     = $request
            method = 'session/request_permission'
            params = @{
                sessionId = $Session
                toolCall  = $call
                options   = @(
                    @{ optionId = 'allow'; name = 'Allow'; kind = 'allow_once' },
                    @{ optionId = 'reject'; name = 'Reject'; kind = 'reject_once' }
                )
            }
        }
    } elseif ($Prompt -match '\bleave\b') {
        Start-LeftCommand
        Send-Text $Session 'A command is left running.'
        Send-Result $Id @{ stopReason = 'end_turn' }
    } else {
        Send-Text $Session 'Nothing to do.'
        Send-Result $Id @{ stopReason = 'end_turn' }
    }
}

function Complete-Permission($Message) {
    $session = @($turns.Keys | Where-Object { $turns[$_].Request -eq $Message.id }) | Select-Object -First 1
    if (-not $session) { return }
    $outcome = $Message.result.outcome
    if ($outcome.outcome -ne 'selected') {
        Stop-Turn $session 'cancelled'
        return
    }
    Send-Text $session "The permission was answered with $($outcome.optionId)."
    Stop-Turn $session 'end_turn'
}

function Step-Turns {
    foreach ($session in @($turns.Keys)) {
        $turn = $turns[$session]
        if ($turn.Kind -ne 'work') { continue }
        while ($turn.Done -lt $turn.Parts -and $turn.Clock.Elapsed.TotalSeconds -ge $turn.Done + 1) {
            $turn.Done++
            Send-Text $session "part $($turn.Done) of $($turn.Parts). "
        }
        if ($turn.Done -ge $turn.Parts) { Stop-Turn $session 'end_turn' }
    }
}

function Receive-Message($Message) {
    if (-not $Message.method) {
        Complete-Permission $Message
        return
    }
    $id = $Message.id
    $parameters = $Message.params
    $session = "$($parameters.sessionId)"
    switch -CaseSensitive ($Message.method) {
        'initialize' {
            Send-Result $id @{
                protocolVersion   = 1
                agentCapabilities = @{ loadSession = $true; sessionCapabilities = @{ resume = @{} } }
                agentInfo         = @{ name = 'made-up'; title = 'Made-up agent'; version = '1.0.0' }
                authMethods       = @()
            }
        }
        'session/new' {
            $script:sessionCount++
            Send-Result $id @{ sessionId = "made-up-$PID-$($script:sessionCount)" }
        }
        'session/load' {
            $history = Get-HistoryFile $session
            if (-not (Test-Path -LiteralPath $history)) {
                # A session without a prompt has no file yet.
                Write-Log 'note' "no history of the session $session"
            } else {
                foreach ($line in [IO.File]::ReadAllLines($history, $utf8)) {
                    Send-Update $session (ConvertFrom-Json $line)
                }
            }
            Send-Result $id @{}
        }
        'session/resume' { Send-Result $id @{} }
        'session/prompt' {
            $prompt = @($parameters.prompt | Where-Object { $_.type -eq 'text' } | ForEach-Object { $_.text }) -join ' '
            Start-Turn $id $session $prompt
        }
        'session/cancel' { Stop-Turn $session 'cancelled' }
        default {
            # A notification has no id and gets no answer.
            if ($null -ne $id) { Send-Failure $id -32601 "unknown method $($Message.method)" }
        }
    }
}

Write-Log 'note' 'started'
$reader = New-Object IO.StreamReader([Console]::OpenStandardInput(), $utf8)
$pending = $reader.ReadLineAsync()
try {
    while ($true) {
        if ($pending.Wait(100)) {
            $line = $pending.Result
            if ($null -eq $line) { break }
            $pending = $reader.ReadLineAsync()
            if ($line.Trim()) {
                Write-Log 'in' $line
                $message = $null
                try {
                    $message = ConvertFrom-Json $line
                    Receive-Message $message
                } catch {
                    Write-Log 'note' "failed: $($_.Exception.Message)"
                    if ($message.method -and $null -ne $message.id) { Send-Failure $message.id -32603 "$($_.Exception.Message)" }
                }
            }
        }
        Step-Turns
    }
    Write-Log 'note' 'stdin closed'
} catch {
    Write-Log 'note' "ended by an error: $($_.Exception.Message)"
    exit 1
}
