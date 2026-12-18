#requires -Version 5.1
<#
.SYNOPSIS
Build the Windows installer (.msi) for nimbus-gui.

.DESCRIPTION
Finds the repository from this script's location, builds the release binary with the
workspace's Rust 1.100.1 toolchain (or reuses one), stages the installer with WiX
Toolset v3.14.1, verifies the MSI's tables, and prints the artifact path, size and
SHA-256. The WiX toolset is downloaded once into a cache directory and checked against
its pinned SHA-256.

The MSI is unsigned; signing is the owner's release step.

.PARAMETER SkipBuild
Reuse <target-dir>\release\nimbus-gui.exe instead of running cargo.

.PARAMETER Binary
Package this x64 nimbus-gui.exe (implies -SkipBuild).

.PARAMETER TargetDir
Cargo target directory. Defaults to $env:CARGO_TARGET_DIR or <repo>\target.

.PARAMETER OutDir
Where to write the MSI. Defaults to <repo>\dist\windows.

.PARAMETER Help
Show usage and exit.

.EXAMPLE
packaging\windows\build.ps1
Build the release binary and dist\windows\nimbus-gui-<version>-x64.msi.

.EXAMPLE
packaging\windows\build.ps1 -SkipBuild
Package the already-built target\release\nimbus-gui.exe.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [string]$Binary = '',
    [string]$TargetDir = '',
    [string]$OutDir = '',
    [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Pinned to the workspace's GUI toolchain (see HANDOFF.md / AGENTS.md).
$RustToolchain = '1.100.1'

# WiX Toolset v3.14.1 binaries from the official release (MS-RL, build-time only). The
# zip's SHA-256 keeps the download reproducible and lets cached copies be checked.
$WixVersion = '3.14.1'
$WixDownloadUrl = 'https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip'
$WixSha256 = '6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31'
$WixZipName = 'wix314-binaries.zip'
$WixRequiredFiles = @('candle.exe', 'light.exe', 'wix.dll', 'Microsoft.Deployment.WindowsInstaller.dll', 'darice.cub')

# Shared script state, filled in by Invoke-Main so helpers do not depend on the caller's
# working directory.
$script:PackagingDir = $PSScriptRoot
$script:RepoRoot = ''
$script:TargetDirectory = ''
$script:BinaryPath = ''
$script:OutputDirectory = ''
$script:SkipBuildRequested = $false
$script:Version = ''
$script:Scratch = $null

function Write-Log {
    param([string]$Message)
    Write-Host "==> $Message"
}

# Every failure is thrown so the top-level handler prints one plain "error:" line and
# exits non-zero; finally blocks still clean up the scratch directory.
function Fail {
    param([string]$Message)
    throw (New-Object System.Exception $Message)
}

function Show-Usage {
    @"
Build the Windows installer for nimbus-gui (unsigned .msi).

Usage: packaging\windows\build.ps1 [options]

Options:
  -SkipBuild         Reuse <target-dir>\release\nimbus-gui.exe instead of running cargo.
  -Binary PATH       Package this x64 executable (implies -SkipBuild).
  -TargetDir DIR     Cargo target directory (default: `$env:CARGO_TARGET_DIR or
                     <repo>\target).
  -OutDir DIR        Where to write the .msi (default: <repo>\dist\windows).
  -Help              Show this help.

Outputs:
  <out-dir>\nimbus-gui-<version>-x64.msi

The release binary is built with: cargo +$RustToolchain build --release -p nimbus-gui --locked
Building nimbus-gui needs the Windows SDK with fxc.exe (set GPUI_FXC_PATH if gpui
cannot find it). WiX Toolset $WixVersion is downloaded once into
%NIMBUS_PACKAGING_CACHE% or %LOCALAPPDATA%\nimbus-packaging and verified by SHA-256.
WiX is MS-RL licensed and used only at build time; it is not bundled in the MSI.
The installer is not signed.
"@ | Write-Host
}

function Assert-WindowsHost {
    if ([System.IO.Path]::DirectorySeparatorChar -ne '\') {
        Fail 'packaging/windows/build.ps1 must run on Windows (use packaging/linux/build.sh on Linux)'
    }
}

function Resolve-FullPath {
    param([string]$Path)
    if ([System.IO.Path]::IsPathRooted($Path)) {
        $full = [System.IO.Path]::GetFullPath($Path)
    } else {
        $full = [System.IO.Path]::GetFullPath((Join-Path (Get-Location).Path $Path))
    }
    # GetFullPath keeps a trailing separator, but Windows PowerShell 5.1 native argument
    # quoting turns C:\big target\ into "C:\big target\", so cargo sees an escaped quote
    # inside the path. Drop trailing separators except on a root such as C:\ or /.
    $root = [System.IO.Path]::GetPathRoot($full)
    while ($full.Length -gt $root.Length -and ($full.EndsWith('\') -or $full.EndsWith('/'))) {
        $full = $full.Substring(0, $full.Length - 1)
    }
    return $full
}

function Require-Command {
    param([string]$Name, [string]$Purpose)
    if (-not (Get-Command -Name $Name -ErrorAction SilentlyContinue)) {
        Fail "missing required tool '$Name' ($Purpose)"
    }
}

function Get-Sha256 {
    param([string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-CacheRoot {
    $override = [Environment]::GetEnvironmentVariable('NIMBUS_PACKAGING_CACHE')
    if (-not [string]::IsNullOrEmpty($override)) {
        return [System.IO.Path]::GetFullPath($override)
    }
    $localAppData = [Environment]::GetEnvironmentVariable('LOCALAPPDATA')
    if (-not [string]::IsNullOrEmpty($localAppData)) {
        return (Join-Path $localAppData 'nimbus-packaging')
    }
    return (Join-Path $HOME '.cache\nimbus-packaging')
}

function Get-WorkspaceVersion {
    $cargoToml = Join-Path $script:RepoRoot 'Cargo.toml'
    if (-not (Test-Path -LiteralPath $cargoToml -PathType Leaf)) {
        Fail "missing workspace manifest at $cargoToml"
    }
    $inSection = $false
    foreach ($line in (Get-Content -LiteralPath $cargoToml)) {
        if ($line -match '^\s*\[workspace\.package\]\s*$') {
            $inSection = $true
            continue
        }
        if ($inSection -and $line -match '^\s*\[') {
            $inSection = $false
        }
        if ($inSection -and $line -match '^\s*version\s*=\s*"([^"]+)"\s*(#.*)?$') {
            return $Matches[1]
        }
    }
    Fail "couldn't read the workspace version from $cargoToml"
}

# MSI product versions are numeric: up to four dot-separated parts, each at most 65535.
# A prerelease suffix such as 0.4.0-rc1 would otherwise make light.exe fail with a less
# obvious message.
function Assert-MsiVersion {
    param([string]$Version)
    if ($Version -notmatch '^[0-9]+(\.[0-9]+){1,3}$') {
        Fail "workspace version '$Version' is not a numeric MSI product version (expected x.y, x.y.z or x.y.z.w)"
    }
    foreach ($part in $Version.Split('.')) {
        $number = 0
        if (-not [int]::TryParse($part, [ref]$number) -or $number -gt 65535) {
            Fail "workspace version '$Version' has a part outside 0..65535"
        }
    }
}

# Reads only the PE headers rather than loading a release binary (tens of megabytes) into
# memory. The installer targets x64, so an ARM64 or 32-bit binary must be rejected here.
function Test-Pe64 {
    param([string]$Path)
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        $dos = New-Object byte[] 64
        if ($stream.Read($dos, 0, $dos.Length) -lt $dos.Length) {
            return $false
        }
        if ($dos[0] -ne 0x4D -or $dos[1] -ne 0x5A) {
            return $false
        }
        $peOffset = [BitConverter]::ToInt32($dos, 0x3C)
        if ($peOffset -lt 0 -or $peOffset -gt ($stream.Length - 6)) {
            return $false
        }
        [void]$stream.Seek($peOffset, [System.IO.SeekOrigin]::Begin)
        $pe = New-Object byte[] 6
        if ($stream.Read($pe, 0, $pe.Length) -lt $pe.Length) {
            return $false
        }
        if ([BitConverter]::ToUInt32($pe, 0) -ne 0x00004550) {
            return $false
        }
        return ([BitConverter]::ToUInt16($pe, 4) -eq 0x8664)
    } finally {
        $stream.Dispose()
    }
}

function Test-PackagingInputs {
    $inputs = @(
        (Join-Path $script:PackagingDir 'nimbus-gui.wxs'),
        (Join-Path $script:PackagingDir 'nimbus-gui.ico'),
        (Join-Path $script:RepoRoot 'LICENSE-APACHE'),
        (Join-Path $script:RepoRoot 'LICENSE-MIT')
    )
    foreach ($required in $inputs) {
        if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
            Fail "missing packaging input: $required"
        }
    }
}

# Returns the tools directory containing candle.exe, light.exe and wix.dll. A cached
# extraction is reused only when its marker matches the pinned archive hash and the
# required files are present; a fresh download always verifies the SHA-256 first.
function Get-WixTools {
    $cacheRoot = Get-CacheRoot
    $versionDir = Join-Path (Join-Path $cacheRoot 'wix') $WixVersion
    $zipPath = Join-Path $versionDir $WixZipName
    $toolsDir = Join-Path $versionDir 'tools'
    $markerPath = Join-Path $toolsDir '.sha256'

    if ((Test-Path -LiteralPath $markerPath -PathType Leaf) -and (Test-Path -LiteralPath $toolsDir -PathType Container)) {
        $marker = ([string](Get-Content -LiteralPath $markerPath -Raw)).Trim()
        if ($marker -eq $WixSha256) {
            $complete = $true
            foreach ($file in $WixRequiredFiles) {
                if (-not (Test-Path -LiteralPath (Join-Path $toolsDir $file) -PathType Leaf)) {
                    $complete = $false
                }
            }
            if ($complete) {
                return $toolsDir
            }
        }
    }

    if (-not (Test-Path -LiteralPath $versionDir -PathType Container)) {
        [void](New-Item -ItemType Directory -Path $versionDir -Force)
    }

    if (-not (Test-Path -LiteralPath $zipPath -PathType Leaf) -or ((Get-Sha256 $zipPath) -ne $WixSha256)) {
        $partial = "$zipPath.part.$PID"
        try {
            Write-Log "Downloading WiX Toolset $WixVersion"
            $ProgressPreference = 'SilentlyContinue'
            try {
                Invoke-WebRequest -UseBasicParsing -Uri $WixDownloadUrl -OutFile $partial
            } catch {
                Fail "failed to download WiX Toolset $WixVersion from $WixDownloadUrl ($($_.Exception.Message)). Check network access or put the verified archive at $zipPath"
            }
            $actual = Get-Sha256 $partial
            if ($actual -ne $WixSha256) {
                Fail "sha256 mismatch for $WixDownloadUrl`: expected $WixSha256, got $actual"
            }
            Move-Item -LiteralPath $partial -Destination $zipPath -Force
        } catch {
            if (Test-Path -LiteralPath $partial -PathType Leaf) {
                Remove-Item -LiteralPath $partial -Force -ErrorAction SilentlyContinue
            }
            throw
        }
    }

    $extractDir = "$toolsDir.tmp.$PID"
    if (Test-Path -LiteralPath $extractDir) {
        Remove-Item -LiteralPath $extractDir -Recurse -Force
    }
    try {
        Write-Log "Extracting WiX Toolset $WixVersion"
        Expand-Archive -LiteralPath $zipPath -DestinationPath $extractDir -Force
        foreach ($file in $WixRequiredFiles) {
            if (-not (Test-Path -LiteralPath (Join-Path $extractDir $file) -PathType Leaf)) {
                Fail "WiX archive $zipPath is missing $file"
            }
        }
        if (Test-Path -LiteralPath $toolsDir) {
            Remove-Item -LiteralPath $toolsDir -Recurse -Force
        }
        Move-Item -LiteralPath $extractDir -Destination $toolsDir
        Set-Content -LiteralPath $markerPath -Value $WixSha256 -Encoding ASCII
    } catch {
        if (Test-Path -LiteralPath $extractDir) {
            Remove-Item -LiteralPath $extractDir -Recurse -Force -ErrorAction SilentlyContinue
        }
        throw
    }
    return $toolsDir
}

function Build-Binary {
    if ($script:SkipBuildRequested) {
        if (-not (Test-Path -LiteralPath $script:BinaryPath -PathType Leaf)) {
            Fail "no built binary at $($script:BinaryPath); build it first or omit -SkipBuild"
        }
        if (-not (Test-Pe64 $script:BinaryPath)) {
            Fail "$($script:BinaryPath) is not an x64 Windows executable (PE32+ AMD64)"
        }
        Write-Log "Reusing $($script:BinaryPath)"
        return
    }

    Require-Command -Name 'cargo' -Purpose 'used to build nimbus-gui'
    $null = & cargo "+$RustToolchain" --version
    if ($LASTEXITCODE -ne 0) {
        Fail "Rust $RustToolchain toolchain not found; install it with: rustup toolchain install $RustToolchain"
    }

    Write-Log "Building nimbus-gui (release) with Rust $RustToolchain"
    Push-Location -LiteralPath $script:RepoRoot
    try {
        & cargo "+$RustToolchain" build --release -p nimbus-gui --locked --target-dir $script:TargetDirectory
        if ($LASTEXITCODE -ne 0) {
            Fail "cargo build failed with exit code $LASTEXITCODE. nimbus-gui needs Rust $RustToolchain and the Windows SDK with fxc.exe; if gpui cannot find fxc.exe, set GPUI_FXC_PATH to its full path"
        }
    } finally {
        Pop-Location
    }

    if (-not (Test-Path -LiteralPath $script:BinaryPath -PathType Leaf)) {
        Fail "cargo finished without producing $($script:BinaryPath)"
    }
    if (-not (Test-Pe64 $script:BinaryPath)) {
        Fail "$($script:BinaryPath) is not an x64 Windows executable (PE32+ AMD64); this installer is x64 only"
    }
}

function Invoke-WixBuild {
    $toolsDir = Get-WixTools
    $candle = Join-Path $toolsDir 'candle.exe'
    $light = Join-Path $toolsDir 'light.exe'
    $wxsPath = Join-Path $script:PackagingDir 'nimbus-gui.wxs'
    $iconPath = Join-Path $script:PackagingDir 'nimbus-gui.ico'
    $wixObj = Join-Path $script:Scratch 'nimbus-gui.wixobj'
    $wixPdb = Join-Path $script:Scratch 'nimbus-gui.wixpdb'
    $stagedMsi = Join-Path $script:Scratch "nimbus-gui-$($script:Version)-x64.msi"

    # Run from the scratch directory so any temporary file WiX writes relative to the
    # current directory stays out of the checkout.
    Push-Location -LiteralPath $script:Scratch
    try {
        Write-Log "Compiling $wxsPath"
        # WiX writes status lines to the success stream (candle prints the .wxs name even
        # with -nologo), which would become part of this function's return value and turn
        # $stagedMsi into an array. Send the output to the host so only the path returns.
        & $candle -nologo -arch x64 `
            "-dVersion=$($script:Version)" `
            "-dBinaryPath=$($script:BinaryPath)" `
            "-dRepoRoot=$($script:RepoRoot)" `
            "-dIconFile=$iconPath" `
            -out $wixObj $wxsPath | Out-Host
        if ($LASTEXITCODE -ne 0) {
            Fail "candle.exe failed with exit code $LASTEXITCODE"
        }

        Write-Log "Linking $stagedMsi"
        & $light -nologo -pdbout $wixPdb -out $stagedMsi $wixObj | Out-Host
        if ($LASTEXITCODE -ne 0) {
            Fail "light.exe failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
    if (-not (Test-Path -LiteralPath $stagedMsi -PathType Leaf)) {
        Fail "light.exe finished without producing $stagedMsi"
    }
    return $stagedMsi
}

# Windows Installer's COM objects are dispinterface-only: PowerShell 5.1 does not expose
# their members directly, so call them through InvokeMember with the argument array.
function Invoke-ComMethod {
    param([Parameter(Mandatory = $true)]$Object, [Parameter(Mandatory = $true)][string]$Name, [object[]]$Arguments = @())
    if ($null -eq $Arguments) {
        $Arguments = @()
    }
    return $Object.GetType().InvokeMember($Name, 'InvokeMethod', $null, $Object, $Arguments)
}

function Get-ComProperty {
    param([Parameter(Mandatory = $true)]$Object, [Parameter(Mandatory = $true)][string]$Name, [object[]]$Arguments = @())
    if ($null -eq $Arguments) {
        $Arguments = @()
    }
    return $Object.GetType().InvokeMember($Name, 'GetProperty', $null, $Object, $Arguments)
}

function Release-ComObject {
    param($Object)
    if ($null -ne $Object) {
        [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($Object)
    }
}

function Get-MsiRows {
    param(
        [Parameter(Mandatory = $true)]$Database,
        [Parameter(Mandatory = $true)][string]$Query,
        [Parameter(Mandatory = $true)][int]$ColumnCount
    )
    $rows = New-Object System.Collections.ArrayList
    $view = Invoke-ComMethod -Object $Database -Name 'OpenView' -Arguments @($Query)
    try {
        [void](Invoke-ComMethod -Object $view -Name 'Execute')
        while ($true) {
            $record = Invoke-ComMethod -Object $view -Name 'Fetch'
            if ($null -eq $record) {
                break
            }
            try {
                $values = @{}
                for ($index = 1; $index -le $ColumnCount; $index++) {
                    $values[$index] = [string](Get-ComProperty -Object $record -Name 'StringData' -Arguments @($index))
                }
            } finally {
                Release-ComObject $record
            }
            [void]$rows.Add($values)
        }
    } finally {
        try {
            [void](Invoke-ComMethod -Object $view -Name 'Close')
        } finally {
            Release-ComObject $view
        }
    }
    return ,$rows
}

# Opens the built MSI read-only through the Windows Installer COM API and checks the
# tables the installer is supposed to contain, rather than only relying on the file
# existing. (light.exe's ICE validation has already run on Windows.)
function Assert-MsiContents {
    param([string]$MsiPath)

    $installer = New-Object -ComObject WindowsInstaller.Installer
    $database = $null
    try {
        $database = Invoke-ComMethod -Object $installer -Name 'OpenDatabase' -Arguments @($MsiPath, 0)

        # ICE50 matches the icon ID's extension to the shortcut's nimbus-gui.exe key file.
        $expectedIcon = 'NimbusIcon.exe'

        $properties = @{}
        foreach ($row in (Get-MsiRows -Database $database -Query 'SELECT `Property`, `Value` FROM `Property`' -ColumnCount 2)) {
            $properties[$row[1]] = $row[2]
        }
        $expectedProperties = @{
            ProductName = 'Nimbus'
            ProductVersion = $script:Version
            Manufacturer = 'PeachGB'
            ARPPRODUCTICON = $expectedIcon
        }
        foreach ($name in $expectedProperties.Keys) {
            if (-not $properties.ContainsKey($name)) {
                Fail "MSI Property table is missing $name"
            }
            if ($properties[$name] -ne $expectedProperties[$name]) {
                Fail "MSI $name is '$($properties[$name])', expected '$($expectedProperties[$name])'"
            }
        }

        $packagedFiles = New-Object System.Collections.ArrayList
        foreach ($row in (Get-MsiRows -Database $database -Query 'SELECT `FileName` FROM `File`' -ColumnCount 1)) {
            $parts = $row[1] -split '\|'
            [void]$packagedFiles.Add($parts[$parts.Length - 1])
        }
        foreach ($wanted in @('nimbus-gui.exe', 'LICENSE-APACHE', 'LICENSE-MIT')) {
            $found = $false
            foreach ($packaged in $packagedFiles) {
                if ($packaged -ieq $wanted) {
                    $found = $true
                }
            }
            if (-not $found) {
                Fail "MSI File table is missing $wanted"
            }
        }

        $shortcutFound = $false
        foreach ($row in (Get-MsiRows -Database $database -Query 'SELECT `Name`, `Component_`, `Target`, `Icon_` FROM `Shortcut`' -ColumnCount 4)) {
            if ($row[1] -eq 'Nimbus') {
                $shortcutFound = $true
                if ([string]::IsNullOrEmpty($row[4])) {
                    Fail 'MSI Start Menu shortcut has no icon'
                }
                if ($row[4] -ne $expectedIcon) {
                    Fail "MSI Start Menu shortcut icon is '$($row[4])', expected '$expectedIcon'"
                }
                # The shortcut is authored advertised (and turned into a normal
                # shortcut by DISABLEADVTSHORTCUTS), so it names a component (and the
                # feature in Target) instead of a direct nimbus-gui.exe path; the File
                # table check above covers the executable.
                if ([string]::IsNullOrEmpty($row[2]) -and $row[3] -notmatch 'nimbus-gui\.exe') {
                    Fail 'MSI Start Menu shortcut does not target the nimbus-gui component'
                }
            }
        }
        if (-not $shortcutFound) {
            Fail 'MSI Shortcut table is missing the Nimbus shortcut'
        }

        $iconFound = $false
        foreach ($row in (Get-MsiRows -Database $database -Query 'SELECT `Name` FROM `Icon`' -ColumnCount 1)) {
            if ($row[1] -eq $expectedIcon) {
                $iconFound = $true
            }
        }
        if (-not $iconFound) {
            Fail "MSI Icon table is missing $expectedIcon"
        }

        # MediaTemplate writes the embedded cabinet as #cab1.cab in Media; the matching
        # _Streams row is named without the leading '#'. Other rows (icon and
        # SummaryInformation streams) must not satisfy this check.
        $cabinetStream = ''
        foreach ($row in (Get-MsiRows -Database $database -Query 'SELECT `Cabinet` FROM `Media`' -ColumnCount 1)) {
            if ($row[1].StartsWith('#')) {
                $cabinetStream = $row[1].Substring(1)
                break
            }
        }
        if ([string]::IsNullOrEmpty($cabinetStream)) {
            Fail 'MSI Media table has no embedded cabinet'
        }
        $cabinetFound = $false
        foreach ($row in (Get-MsiRows -Database $database -Query 'SELECT `Name` FROM `_Streams`' -ColumnCount 1)) {
            if ($row[1] -eq $cabinetStream) {
                $cabinetFound = $true
                break
            }
        }
        if (-not $cabinetFound) {
            Fail "MSI _Streams table is missing the embedded cabinet stream '$cabinetStream'"
        }

        Write-Log 'Verified MSI properties, files, shortcut, icon and embedded cabinet'
    } finally {
        Release-ComObject $database
        Release-ComObject $installer
    }
}

function Publish-Msi {
    param([string]$StagedMsi)
    if (-not (Test-Path -LiteralPath $script:OutputDirectory -PathType Container)) {
        [void](New-Item -ItemType Directory -Path $script:OutputDirectory -Force)
    }
    $finalPath = Join-Path $script:OutputDirectory "nimbus-gui-$($script:Version)-x64.msi"
    Move-Item -LiteralPath $StagedMsi -Destination $finalPath -Force
    return $finalPath
}

function Write-Artifact {
    param([string]$Path)
    $size = (Get-Item -LiteralPath $Path).Length
    $hash = Get-Sha256 $Path
    Write-Host $Path
    Write-Host ("  size: {0} bytes" -f $size)
    Write-Host ("  sha256: {0}" -f $hash)
}

function Resolve-Paths {
    $script:RepoRoot = [System.IO.Path]::GetFullPath((Join-Path $script:PackagingDir '..\..'))

    if (-not [string]::IsNullOrEmpty($TargetDir)) {
        $script:TargetDirectory = Resolve-FullPath $TargetDir
    } else {
        $envTarget = [Environment]::GetEnvironmentVariable('CARGO_TARGET_DIR')
        if (-not [string]::IsNullOrEmpty($envTarget)) {
            $script:TargetDirectory = Resolve-FullPath $envTarget
        } else {
            $script:TargetDirectory = Join-Path $script:RepoRoot 'target'
        }
    }

    $script:SkipBuildRequested = $SkipBuild.IsPresent -or (-not [string]::IsNullOrEmpty($Binary))
    if (-not [string]::IsNullOrEmpty($Binary)) {
        $script:BinaryPath = Resolve-FullPath $Binary
    } else {
        $script:BinaryPath = Join-Path $script:TargetDirectory 'release\nimbus-gui.exe'
    }

    if (-not [string]::IsNullOrEmpty($OutDir)) {
        $script:OutputDirectory = Resolve-FullPath $OutDir
    } else {
        $script:OutputDirectory = Join-Path $script:RepoRoot 'dist\windows'
    }
}

function Invoke-Main {
    if ($Help.IsPresent) {
        Show-Usage
        return
    }
    Assert-WindowsHost
    Resolve-Paths
    $script:Version = Get-WorkspaceVersion
    Assert-MsiVersion -Version $script:Version
    Test-PackagingInputs

    Write-Log "Workspace version $($script:Version)"
    Build-Binary

    $script:Scratch = Join-Path ([System.IO.Path]::GetTempPath()) ("nimbus-pkg-" + [Guid]::NewGuid().ToString('N'))
    [void](New-Item -ItemType Directory -Path $script:Scratch -Force)
    $stagedMsi = Invoke-WixBuild
    Assert-MsiContents -MsiPath $stagedMsi
    $finalPath = Publish-Msi -StagedMsi $stagedMsi

    Write-Host ''
    Write-Host 'Artifacts:'
    Write-Artifact -Path $finalPath
}

$exitCode = 0
try {
    Invoke-Main
} catch {
    [Console]::Error.WriteLine("error: $($_.Exception.Message)")
    $exitCode = 1
} finally {
    if ($null -ne $script:Scratch -and (Test-Path -LiteralPath $script:Scratch)) {
        Remove-Item -LiteralPath $script:Scratch -Recurse -Force -ErrorAction SilentlyContinue
    }
}
if ($exitCode -ne 0) {
    exit $exitCode
}
