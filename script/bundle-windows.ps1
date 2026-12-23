[CmdletBinding()]
Param(
    [Parameter()][Alias('i')][switch]$Install,
    [Parameter()][Alias('h')][switch]$Help,
    [Parameter()][Alias('a')][string]$Architecture,
    [Parameter()][string]$Name
)

. "$PSScriptRoot/lib/workspace.ps1"

# https://stackoverflow.com/questions/57949031/powershell-script-stops-if-program-fails-like-bash-set-o-errexit
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$buildSuccess = $false
$canCodeSign = $false

$OSArchitecture = switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture) {
    "X64" { "x86_64" }
    "Arm64" { "aarch64" }
    default { throw "Unsupported architecture" }
}

$Architecture = if ($Architecture) {
    $Architecture
} else {
    $OSArchitecture
}

$CargoOutDir = "./target/$Architecture-pc-windows-msvc/release"

function Get-VSArch {
    param(
        [string]$Arch
    )

    switch ($Arch) {
        "x86_64" { "amd64" }
        "aarch64" { "arm64" }
    }
}

# Feather: locate Visual Studio with vswhere instead of a hard-coded 2022 Community path,
# so the script also works with Build Tools and on GitHub runners.
function Get-VSInstallPath {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (-not (Test-Path $vswhere)) {
        throw "vswhere.exe not found. Install Visual Studio or the Build Tools with the C++ workload."
    }
    $installPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ([string]::IsNullOrWhiteSpace($installPath)) {
        throw "No Visual Studio installation with the C++ build tools was found."
    }
    return ($installPath | Select-Object -First 1)
}

Push-Location
& "$(Get-VSInstallPath)\Common7\Tools\Launch-VsDevShell.ps1" -Arch (Get-VSArch -Arch $Architecture) -HostArch (Get-VSArch -Arch $OSArchitecture)
Pop-Location

$target = "$Architecture-pc-windows-msvc"

if ($Help) {
    Write-Output "Usage: test.ps1 [-Install] [-Help]"
    Write-Output "Build the installer for Windows.\n"
    Write-Output "Options:"
    Write-Output "  -Architecture, -a Which architecture to build (x86_64 or aarch64)"
    Write-Output "  -Install, -i      Run the installer after building."
    Write-Output "  -Help, -h         Show this help message."
    exit 0
}

Push-Location -Path crates/zed
$channel = Get-Content "RELEASE_CHANNEL"
$env:ZED_RELEASE_CHANNEL = $channel
$env:RELEASE_CHANNEL = $channel
Pop-Location

function CheckEnvironmentVariables {
    if(-not $env:CI) {
        return
    }

    $requiredVars = @('ZED_WORKSPACE', 'RELEASE_VERSION', 'ZED_RELEASE_CHANNEL')

    foreach ($var in $requiredVars) {
        if ([string]::IsNullOrWhiteSpace([Environment]::GetEnvironmentVariable($var))) {
            Write-Error "$var is not set"
            exit 1
        }
    }

    # On PRs from forks the signing secrets are not populated,
    # so skip code signing instead of failing, like bundle-mac does.
    $signingVars = @(
        'AZURE_TENANT_ID', 'AZURE_CLIENT_ID', 'AZURE_CLIENT_SECRET',
        'ACCOUNT_NAME', 'CERT_PROFILE_NAME', 'ENDPOINT',
        'FILE_DIGEST', 'TIMESTAMP_DIGEST', 'TIMESTAMP_SERVER'
    )

    $missingVars = @($signingVars | Where-Object { [string]::IsNullOrWhiteSpace([Environment]::GetEnvironmentVariable($_)) })
    if ($missingVars.Count -eq 0) {
        $script:canCodeSign = $true
    } else {
        Write-Host "====== WARNING ======"
        Write-Host "One or more of the following variables are missing: $($missingVars -join ', ')"
        Write-Host "This bundle will not be code signed"
        Write-Host "====== WARNING ======"
    }
}

function PrepareForBundle {
    if (Test-Path "$innoDir") {
        Remove-Item -Path "$innoDir" -Recurse -Force
    }
    New-Item -Path "$innoDir" -ItemType Directory -Force
    Copy-Item -Path "$env:ZED_WORKSPACE\crates\zed\resources\windows\*" -Destination "$innoDir" -Recurse -Force
    New-Item -Path "$innoDir\make_appx" -ItemType Directory -Force
    New-Item -Path "$innoDir\appx" -ItemType Directory -Force
    New-Item -Path "$innoDir\bin" -ItemType Directory -Force
    New-Item -Path "$innoDir\tools" -ItemType Directory -Force
    # Feather: the installer licence page shows the GPL-3.0 text (zed.iss reads it as a plain-text LicenseFile).
    Copy-Item -Path "$env:ZED_WORKSPACE\LICENSE-GPL" -Destination "$innoDir\LICENSE-GPL.txt" -Force

    rustup target add $target
}

function GenerateLicenses {
    . $PSScriptRoot/generate-licenses.ps1
}

function BuildZedAndItsFriends {
    Write-Output "Building Feather and its friends"
    # Build feathercode.exe, cli.exe, auto-update-helper.exe and feathercode-tray.exe
    cargo --config .cargo/bundle-config.toml build --release --package zed --package cli --package auto_update_helper --package feather_tray --target $target
    Copy-Item -Path ".\$CargoOutDir\feathercode.exe" -Destination "$innoDir\feathercode.exe" -Force
    Copy-Item -Path ".\$CargoOutDir\cli.exe" -Destination "$innoDir\cli.exe" -Force
    Copy-Item -Path ".\$CargoOutDir\auto-update-helper.exe" -Destination "$innoDir\auto_update_helper.exe" -Force
    Copy-Item -Path ".\$CargoOutDir\feathercode-tray.exe" -Destination "$innoDir\feathercode-tray.exe" -Force
    # Build explorer_command_injector.dll
    cargo --config .cargo/bundle-config.toml build --release --features stable --no-default-features --package explorer_command_injector --target $target
    Copy-Item -Path ".\$CargoOutDir\explorer_command_injector.dll" -Destination "$innoDir\feathercode_explorer_command_injector.dll" -Force
}

function ZipZedAndItsFriendsDebug {
    $items = @(
        ".\$CargoOutDir\feathercode.pdb",
        ".\$CargoOutDir\cli.pdb",
        ".\$CargoOutDir\auto_update_helper.pdb",
        ".\$CargoOutDir\feathercode_tray.pdb",
        ".\$CargoOutDir\explorer_command_injector.pdb"
    ) | Where-Object { Test-Path $_ }

    Compress-Archive -Path $items -DestinationPath ".\$CargoOutDir\feathercode-$env:RELEASE_VERSION.dbg.zip" -Force
}

function MakeAppx {
    $manifestFile = "$env:ZED_WORKSPACE\crates\explorer_command_injector\AppxManifest.xml"
    Copy-Item -Path "$manifestFile" -Destination "$innoDir\make_appx\AppxManifest.xml"
    # Feather: pick the newest installed Windows SDK instead of a hard-coded SDK version.
    $makeAppx = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\makeappx.exe" -ErrorAction SilentlyContinue |
        Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
        Select-Object -First 1
    if (-not $makeAppx) {
        throw "makeappx.exe not found. Install the Windows 10/11 SDK."
    }
    & $makeAppx.FullName pack /d "$innoDir\make_appx" /p "$innoDir\feathercode_explorer_command_injector.appx" /nv
}

function SignZedAndItsFriends {
    if (-not $canCodeSign) {
        return
    }

    $files = "$innoDir\feathercode.exe,$innoDir\cli.exe,$innoDir\auto_update_helper.exe,$innoDir\feathercode-tray.exe,$innoDir\feathercode_explorer_command_injector.dll,$innoDir\feathercode_explorer_command_injector.appx"
    & "$innoDir\sign.ps1" $files
}

function DownloadConpty {
    $url = "https://github.com/microsoft/terminal/releases/download/v1.25.3131.0/Microsoft.Windows.Console.ConPTY.1.25.261109001.nupkg"
    $zipPath = ".\Microsoft.Windows.Console.ConPTY.1.25.261109001.nupkg"
    Invoke-WebRequest -Uri $url -OutFile $zipPath
    Expand-Archive -Path $zipPath -DestinationPath ".\conpty" -Force
}

function CollectFiles {
    Move-Item -Path "$innoDir\feathercode_explorer_command_injector.appx" -Destination "$innoDir\appx\feathercode_explorer_command_injector.appx" -Force
    Move-Item -Path "$innoDir\feathercode_explorer_command_injector.dll" -Destination "$innoDir\appx\feathercode_explorer_command_injector.dll" -Force
    Move-Item -Path "$innoDir\cli.exe" -Destination "$innoDir\bin\feathercode.exe" -Force
    Move-Item -Path "$innoDir\zed.sh" -Destination "$innoDir\bin\feathercode" -Force
    Move-Item -Path "$innoDir\auto_update_helper.exe" -Destination "$innoDir\tools\auto_update_helper.exe" -Force
    Move-Item -Path "$innoDir\feathercode-tray.exe" -Destination "$innoDir\tools\feathercode-tray.exe" -Force
    # Feather: the icon of the notifications, which Windows takes from a file.
    Copy-Item -Path ".\crates\zed\resources\app-icon.png" -Destination "$innoDir\tools\feather.png" -Force
    if($Architecture -eq "aarch64") {
        New-Item -Type Directory -Path "$innoDir\arm64" -Force
        Move-Item -Path ".\conpty\build\native\runtimes\arm64\OpenConsole.exe" -Destination "$innoDir\arm64\OpenConsole.exe" -Force
        Move-Item -Path ".\conpty\runtimes\win-arm64\native\conpty.dll" -Destination "$innoDir\conpty.dll" -Force
    }
    else {
        New-Item -Type Directory -Path "$innoDir\x64" -Force
        New-Item -Type Directory -Path "$innoDir\arm64" -Force
        Move-Item -Path ".\conpty\build\native\runtimes\x64\OpenConsole.exe" -Destination "$innoDir\x64\OpenConsole.exe" -Force
        Move-Item -Path ".\conpty\build\native\runtimes\arm64\OpenConsole.exe" -Destination "$innoDir\arm64\OpenConsole.exe" -Force
        Move-Item -Path ".\conpty\runtimes\win-x64\native\conpty.dll" -Destination "$innoDir\conpty.dll" -Force
    }
}

# Feather: the preinstalled language support goes beside the program, so that a first start without a
# network has it. It comes from the release that feather_extensions.yml publishes.
function DownloadLanguageExtensions {
    $repository = "https://github.com/Fly-onlyone/FeatherCode"
    $assets = "$repository/releases/download/extensions-v1/"
    $folder = "$innoDir\extensions"
    New-Item -Path $folder -ItemType Directory -Force | Out-Null
    $ProgressPreference = 'SilentlyContinue'

    function Save-File([string]$Url, [string]$Path) {
        Invoke-WebRequest -Uri $Url -OutFile $Path -MaximumRetryCount 3 -RetryIntervalSec 5
    }

    function Test-Missing([string]$Url) {
        $response = Invoke-WebRequest -Uri $Url -Method Head -SkipHttpErrorCheck
        return [int]$response.StatusCode -eq 404
    }

    $indexPath = "$folder\index.json"
    try {
        Save-File "${assets}index.json" $indexPath
    }
    catch {
        # Only a release that does not exist yet may be passed over.
        if (-not (Test-Missing "$repository/releases/tag/extensions-v1")) {
            throw
        }
        Remove-Item -Path $folder -Recurse -Force
        $message = "There is no extensions-v1 release yet: this installer holds no language support."
        Write-Warning $message
        if ($env:GITHUB_ACTIONS) {
            Write-Host "::warning::$message"
        }
        return
    }

    $index = Get-Content -Raw $indexPath | ConvertFrom-Json
    if ($index.format -ne 1) {
        throw "Unknown format of the extension index: $($index.format)"
    }
    $preinstalled = @($index.extensions | Where-Object { $_.preinstalled })
    if ($preinstalled.Count -eq 0) {
        throw "The extension index lists no preinstalled extension."
    }
    foreach ($extension in $preinstalled) {
        $url = [string]$extension.archive.url
        $name = $url.Substring($url.LastIndexOf('/') + 1)
        if ($url -cne "$assets$name" -or $name -notmatch '^[A-Za-z0-9_][A-Za-z0-9._+-]*$') {
            throw "$($extension.id): the archive is not an asset of the release: $url"
        }
        $path = "$folder\$name"
        Save-File $url $path
        $size = (Get-Item $path).Length
        if ($size -ne $extension.archive.size) {
            throw "$($extension.id): $name has $size bytes, the index says $($extension.archive.size)"
        }
        $digest = (Get-FileHash -Path $path -Algorithm SHA256).Hash
        if ($digest -ne $extension.archive.sha256) {
            throw "$($extension.id): $name does not match the SHA-256 of the index"
        }
    }
    Write-Host "Bundled $($preinstalled.Count) language extensions"
}

function Get-AppIdentifier {
    # The installer mutex must equal release_channel::app_identifier(), which windows_only_instance.rs
    # turns into "<identifier>-Instance-Mutex". Read it from the source so the two cannot drift.
    $source = Get-Content -Raw "$env:ZED_WORKSPACE\crates\release_channel\src\lib.rs"
    if ($source -match '(?s)fn app_identifier\(\).*?ReleaseChannel::Stable => "([^"]+)"') {
        return $Matches[1]
    }
    throw "Could not read app_identifier() from crates/release_channel/src/lib.rs"
}

function Get-InnoSetupPath {
    $command = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
    if ($command) {
        return $command.Source
    }
    $candidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )
    $found = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if ($found) {
        return $found
    }
    # Feather: GitHub windows-latest runners do not always ship Inno Setup, but they do ship Chocolatey.
    if ($env:CI -and (Get-Command "choco" -ErrorAction SilentlyContinue)) {
        choco install innosetup --no-progress -y
        $installed = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
        if (Test-Path $installed) {
            return $installed
        }
    }
    throw "ISCC.exe not found. Install Inno Setup 6 (winget install JRSoftware.InnoSetup)."
}

function BuildInstaller {
    $issFilePath = "$innoDir\zed.iss"

    # One release channel: every channel builds the same Feather identity.
    $appId = "{{18B253E5-5973-497D-84B3-2B0987E8C157}"
    $appIconName = "app-icon"
    $appName = "Feather"
    $appDisplayName = "Feather"
    $appSetupName = "FeatherCode-$Architecture"
    $appMutex = "$(Get-AppIdentifier)-Instance-Mutex"
    $appExeName = "feathercode"
    $regValueName = "FeatherCode"
    $appUserId = "FeatherCode.Editor"
    $appShellNameShort = "&Feather"
    # Package full name = <Identity Name>_<Version>_<Architecture>__<publisher id>. The publisher id is
    # derived from the Publisher in AppxManifest.xml (CN=Fly).
    $appAppxFullName = "FeatherCode.Editor_1.0.0.0_neutral__dnyactqfm1ym4"

    $innoSetupPath = Get-InnoSetupPath

    # Feather: the shown version may carry a pre-release suffix (0.1.0-pre.1); Inno Setup's
    # VersionInfoVersion must be numeric, so it gets the four-part form (0.1.0.0).
    $appVersion = if ($env:RELEASE_VERSION) { $env:RELEASE_VERSION.TrimStart('v') } else {
        (Select-String -Path "$env:ZED_WORKSPACE\crates\zed\Cargo.toml" -Pattern '^version = "([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    }
    $numericParts = @((($appVersion -split '[-+]')[0] -split '\.') | Select-Object -First 4)
    while ($numericParts.Count -lt 4) { $numericParts += "0" }
    $versionInfoVersion = $numericParts -join "."

    $definitions = @{
        "AppId"          = $appId
        "AppIconName"    = $appIconName
        "OutputDir"      = "$env:ZED_WORKSPACE\target"
        "AppSetupName"   = $appSetupName
        "AppName"        = $appName
        "AppDisplayName" = $appDisplayName
        "RegValueName"   = $regValueName
        "AppMutex"       = $appMutex
        "AppExeName"     = $appExeName
        "ResourcesDir"   = "$innoDir"
        "ShellNameShort" = $appShellNameShort
        "AppUserId"      = $appUserId
        "Version"        = $appVersion
        "VersionInfoVersion" = $versionInfoVersion
        "SourceDir"      = "$env:ZED_WORKSPACE"
        "AppxFullName"   = $appAppxFullName
    }

    $defs = @()
    foreach ($key in $definitions.Keys) {
        $defs += "/d$key=`"$($definitions[$key])`""
    }

    $innoArgs = @($issFilePath) + $defs
    if($canCodeSign) {
        # Checked by zed.iss to decide whether to sign the installer.
        $env:ZED_SIGN_BUNDLE = "1"
        $signTool = "powershell.exe -ExecutionPolicy Bypass -File $innoDir\sign.ps1 `$f"
        $innoArgs += "/sDefaultsign=`"$signTool`""
    }

    # Execute Inno Setup
    Write-Host "Running Inno Setup: $innoSetupPath $innoArgs"
    $process = Start-Process -FilePath $innoSetupPath -ArgumentList $innoArgs -NoNewWindow -Wait -PassThru

    if ($process.ExitCode -eq 0) {
        Write-Host "Inno Setup successfully compiled the installer"
        $script:setupPath = "target/$appSetupName.exe"
        if ($env:GITHUB_ENV) {
            Write-Output "SETUP_PATH=$script:setupPath" >> $env:GITHUB_ENV
        }
        $script:buildSuccess = $true
    }
    else {
        Write-Host "Inno Setup failed: $($process.ExitCode)"
        $script:buildSuccess = $false
    }
}

ParseZedWorkspace
$innoDir = "$env:ZED_WORKSPACE\inno\$Architecture"

CheckEnvironmentVariables
PrepareForBundle
GenerateLicenses
BuildZedAndItsFriends
MakeAppx
SignZedAndItsFriends
ZipZedAndItsFriendsDebug
DownloadConpty
CollectFiles
DownloadLanguageExtensions
BuildInstaller

if ($buildSuccess) {
    Write-Output "Build successful"
    if ($Install) {
        Write-Output "Installing Feather..."
        Start-Process -FilePath "$env:ZED_WORKSPACE/$script:setupPath"
    }
    exit 0
}
else {
    Write-Output "Build failed"
    exit 1
}
