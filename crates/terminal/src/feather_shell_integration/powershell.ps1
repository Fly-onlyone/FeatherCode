# The marks that tell Feather where the prompt ends and what ran (OSC 133). The text goes to
# PowerShell as an argument, so that no execution policy stops it and no file is needed. It must
# have no double quote. A line that starts with a number sign is left out.
#
# The profile ran before this. Its prompt stays as it is, between the marks.
# Without PSReadLine nobody would say when a command starts, so there are no marks then.
if ($ExecutionContext.SessionState.LanguageMode -eq 'FullLanguage' -and (Test-Path Function:PSConsoleHostReadLine) -and -not (Test-Path Variable:Global:__Feather)) {
    $Global:__Feather = @{
        Prompt = $Function:prompt
        ReadLine = $Function:PSConsoleHostReadLine
        Path = ''
        Start = [string][char]27 + ']133;'
        End = ';aid=FEATHER_ID' + [string][char]7
    }
    function Global:__FeatherMark([string]$Kind, [string]$Name, [string]$Value) {
        $Mark = $Global:__Feather.Start + $Kind
        if ($Value.Length -gt 0 -and $Value.Length -lt 16000) {
            try { $Mark += ';' + $Name + '=' + [Uri]::EscapeDataString($Value) } catch {}
        }
        $Mark + $Global:__Feather.End
    }
    function Global:prompt {
        $Succeeded = $Global:?
        $Code = $Global:LASTEXITCODE
        Set-StrictMode -Off
        $Location = $ExecutionContext.SessionState.Path.CurrentLocation
        $Folder = if ($Location.Provider.Name -eq 'FileSystem') { $Location.ProviderPath } else { '' }
        $Marks = (__FeatherMark 'D') + (__FeatherMark 'A' 'cwd' $Folder)
        if ($env:PATH -cne $Global:__Feather.Path) {
            $Global:__Feather.Path = $env:PATH
            $Marks += __FeatherMark 'P' 'path' $env:PATH
        }
        [Console]::Write($Marks)
        # The prompt of the user may show how the last command ended.
        if ($null -ne $Code) { $Global:LASTEXITCODE = $Code }
        if (-not $Succeeded) { Write-Error 'failed' -ErrorAction Ignore }
        $Text = [string]@(& $Global:__Feather.Prompt)[0]
        # What PowerShell shows for an empty prompt.
        if ($Text.Length -eq 0) { $Text = 'PS>' }
        $Text + (__FeatherMark 'B')
    }
    function Global:PSConsoleHostReadLine {
        $Line = & $Global:__Feather.ReadLine
        [Console]::Write((__FeatherMark 'C' 'cmdline_url' $Line))
        $Line
    }
}
