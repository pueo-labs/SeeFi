# One-command installer for SeeFi on Windows (PowerShell 5.1+ / 7+).
# Usage:
#   irm https://raw.githubusercontent.com/pueo-labs/SeeFi/main/scripts/install.ps1 | iex
#   pwsh -NoProfile -File scripts/install.ps1 -SelfTest
# Optional environment variables:
#   $env:SEEFI_INSTALL_DIR   Destination. Default: %LOCALAPPDATA%\SeeFi\bin
#   $env:SEEFI_FROM_SOURCE=1 Build with cargo instead of installing a release
#   $env:SEEFI_RELEASE_BASE  Local directory or base URL of the release assets
# A downloaded release that cannot start is not installed and does not fall
# back to a source build. seefi verify replays a synthetic fixture. It does
# not qualify a radio or a room.
param(
    [switch]$SelfTest
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Repo = "pueo-labs/SeeFi"
$BinName = "seefi.exe"
$UiName = "seefi-ui.exe"
$script:FailUiReplace = $false
$script:UserPathEdits = 0

function Write-ErrLine {
    param([string]$Message)
    [Console]::Error.WriteLine($Message)
}

function Get-InstallDir {
    if ($env:SEEFI_INSTALL_DIR) { return $env:SEEFI_INSTALL_DIR }
    return (Join-Path $env:LOCALAPPDATA "SeeFi\bin")
}

function Add-ToUserPath {
    param([string]$Dir)
    $script:UserPathEdits++
    if ($SelfTest) { return }
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    $entries = if ($current) { $current -split ';' } else { @() }
    if ($entries -notcontains $Dir) {
        $newPath = if ($current) { "$current;$Dir" } else { $Dir }
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        Write-Host "Added $Dir to User PATH (restart your shell if needed)."
    }
    if (($env:Path -split ';') -notcontains $Dir) {
        $env:Path = "$Dir;$env:Path"
    }
}

function Test-ReleaseExecutable {
    param([string]$Path, [string]$Label)
    try {
        & $Path --version *> $null
        if ($LASTEXITCODE -ne 0) {
            Write-ErrLine "$Label from this release cannot start on this machine (exit $LASTEXITCODE)."
            Write-ErrLine "Existing binaries and PATH were not changed."
            return $false
        }
        return $true
    }
    catch {
        Write-ErrLine "$Label from this release cannot start on this machine."
        Write-ErrLine $_.Exception.Message
        Write-ErrLine "Existing binaries and PATH were not changed."
        return $false
    }
}

function Restore-PreviousBinaries {
    param([string]$Backup, [string]$DestDir, [bool]$HadCli, [bool]$HadUi)
    $cliDest = Join-Path $DestDir $BinName
    $uiDest = Join-Path $DestDir $UiName
    if ($HadCli) {
        Copy-Item -LiteralPath (Join-Path $Backup $BinName) -Destination $cliDest -Force
    }
    else {
        Remove-Item -LiteralPath $cliDest -Force -ErrorAction SilentlyContinue
    }
    if ($HadUi) {
        Copy-Item -LiteralPath (Join-Path $Backup $UiName) -Destination $uiDest -Force
    }
    else {
        Remove-Item -LiteralPath $uiDest -Force -ErrorAction SilentlyContinue
    }
}

function Move-StagedFile {
    param([string]$Source, [string]$Destination)
    if ($script:FailUiReplace -and ([IO.Path]::GetFileName($Destination) -eq $UiName)) {
        throw "Could not replace $UiName."
    }
    Move-Item -LiteralPath $Source -Destination $Destination -Force
}

function Publish-ReleaseBinaries {
    param([string]$SourceDir, [string]$DestDir)
    New-Item -ItemType Directory -Force -Path $DestDir | Out-Null
    $backup = Join-Path $DestDir (".seefi-backup-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $backup | Out-Null
    $cliDest = Join-Path $DestDir $BinName
    $uiDest = Join-Path $DestDir $UiName
    $hadCli = Test-Path -LiteralPath $cliDest
    $hadUi = Test-Path -LiteralPath $uiDest
    if ($hadCli) { Copy-Item -LiteralPath $cliDest -Destination (Join-Path $backup $BinName) -Force }
    if ($hadUi) { Copy-Item -LiteralPath $uiDest -Destination (Join-Path $backup $UiName) -Force }
    $stagedCli = Join-Path $DestDir (".seefi-cli-" + [guid]::NewGuid().ToString("N"))
    $stagedUi = Join-Path $DestDir (".seefi-ui-" + [guid]::NewGuid().ToString("N"))
    $replaced = $false
    try {
        Copy-Item -LiteralPath (Join-Path $SourceDir $BinName) -Destination $stagedCli -Force
        Copy-Item -LiteralPath (Join-Path $SourceDir $UiName) -Destination $stagedUi -Force
        if (-not (Test-ReleaseExecutable $stagedCli $BinName)) { return $false }
        if (-not (Test-ReleaseExecutable $stagedUi $UiName)) { return $false }
        Move-StagedFile $stagedCli $cliDest
        $replaced = $true
        try {
            Move-StagedFile $stagedUi $uiDest
        }
        catch {
            Write-ErrLine "Could not replace $UiName. Restoring the previous binaries."
            Restore-PreviousBinaries $backup $DestDir $hadCli $hadUi
            Write-ErrLine "Existing binaries and PATH were not changed."
            return $false
        }
        if (-not (Test-ReleaseExecutable $cliDest $BinName)) {
            Restore-PreviousBinaries $backup $DestDir $hadCli $hadUi
            return $false
        }
        if (-not (Test-ReleaseExecutable $uiDest $UiName)) {
            Restore-PreviousBinaries $backup $DestDir $hadCli $hadUi
            return $false
        }
        return $true
    }
    catch {
        if ($replaced) { Restore-PreviousBinaries $backup $DestDir $hadCli $hadUi }
        Write-ErrLine $_.Exception.Message
        Write-ErrLine "Existing binaries and PATH were not changed."
        return $false
    }
    finally {
        Remove-Item -LiteralPath $stagedCli -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $stagedUi -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $backup -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Copy-ReleaseAsset {
    param([string]$Base, [string]$Name, [string]$Dest)
    if ($Base -match '^(?i)https?://') {
        $uri = $Base.TrimEnd("/") + "/" + $Name
        Invoke-WebRequest -Uri $uri -OutFile $Dest -UseBasicParsing
    }
    else {
        Copy-Item -LiteralPath (Join-Path $Base $Name) -Destination $Dest -Force
    }
}

function Invoke-ReleaseInstall {
    $explicit = -not [string]::IsNullOrWhiteSpace($env:SEEFI_RELEASE_BASE)
    $base = if ($explicit) { $env:SEEFI_RELEASE_BASE } else { "https://github.com/$Repo/releases/latest/download" }
    $asset = "seefi-windows-x86_64.zip"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("seefi-install-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    try {
        $zipPath = Join-Path $tmp $asset
        $shaPath = Join-Path $tmp "$asset.sha256"
        try {
            Copy-ReleaseAsset $base $asset $zipPath
            Copy-ReleaseAsset $base "$asset.sha256" $shaPath
        }
        catch {
            if ($explicit) {
                Write-ErrLine "error: could not read $asset from $base"
                return 2
            }
            return 1
        }

        $expected = ((Get-Content -LiteralPath $shaPath -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
        if (-not $expected -or $expected.Length -ne 64) {
            Write-ErrLine "error: invalid SHA-256 checksum file for $asset"
            Write-ErrLine "Existing binaries and PATH were not changed."
            return 2
        }
        $actual = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            Write-ErrLine "error: SHA-256 checksum mismatch for $asset (expected $expected, got $actual)"
            Write-ErrLine "Existing binaries and PATH were not changed."
            return 2
        }
        if (-not (Test-ReleaseAttestation -ArchivePath $zipPath -AssetName $asset -ExplicitBase $explicit)) {
            return 2
        }

        Expand-Archive -LiteralPath $zipPath -DestinationPath $tmp -Force
        $cliSrc = Join-Path $tmp $BinName
        $uiSrc = Join-Path $tmp $UiName
        if (-not (Test-Path -LiteralPath $cliSrc) -or -not (Test-Path -LiteralPath $uiSrc)) {
            Write-ErrLine "error: release archive must contain $BinName and $UiName"
            Write-ErrLine "Existing binaries and PATH were not changed."
            return 2
        }
        if (-not (Test-ReleaseExecutable $cliSrc $BinName)) { return 2 }
        if (-not (Test-ReleaseExecutable $uiSrc $UiName)) { return 2 }
        if (-not (Publish-ReleaseBinaries $tmp (Get-InstallDir))) { return 2 }

        $dest = Get-InstallDir
        Write-Host "Installed $BinName and $UiName (windows-x86_64 release) to $dest"
        $entries = ($env:Path -split ';')
        if ($entries -notcontains $dest) {
            Write-Host "Note: add $dest to your PATH if this shell cannot find seefi."
        }
        return 0
    }
    finally {
        if (Test-Path -LiteralPath $tmp) {
            Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

function Install-FromSource {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "cargo is not installed. Install Rust (>= 1.88) from https://rustup.rs and re-run with SEEFI_FROM_SOURCE=1."
    }
    Write-Host "Building seefi (0 external crates) and seefi-ui (winit + softbuffer) from source..."
    & cargo install --git "https://github.com/$Repo.git" --locked --force seefi-cli seefi-ui
    if ($LASTEXITCODE -ne 0) {
        throw "cargo install failed with exit code $LASTEXITCODE"
    }
}

function New-ProbeStub {
    param([string]$Path, [int]$ExitCode, [string]$ClassName)
    $csc = Join-Path $env:WINDIR "Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    if (-not (Test-Path -LiteralPath $csc)) {
        throw "csc.exe is required to build installer probe stubs"
    }
    $cs = [IO.Path]::ChangeExtension($Path, ".cs")
    Set-Content -LiteralPath $cs -Encoding ascii -Value @"
using System;
public class $ClassName {
    public static int Main(string[] args) {
        Console.WriteLine("seefi stub");
        return $ExitCode;
    }
}
"@
    & $csc /nologo /target:exe "/out:$Path" $cs
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $Path)) {
        throw "failed to compile probe stub $Path"
    }
}

function Test-ReleaseAttestation {
    param([string]$ArchivePath, [string]$AssetName, [bool]$ExplicitBase)
    if ($ExplicitBase) {
        Write-Host "Note: SEEFI_RELEASE_BASE is set; verified SHA-256 checksum only (GitHub build provenance attestation was not checked)."
        return $true
    }
    $ghCmd = Get-Command gh -ErrorAction SilentlyContinue
    if ($ghCmd) {
        $hasAuth = [bool]($env:GH_TOKEN -or $env:GITHUB_TOKEN)
        if (-not $hasAuth) {
            & $ghCmd.Source auth status *> $null
            if ($LASTEXITCODE -eq 0) { $hasAuth = $true }
        }
        if (-not $hasAuth) {
            Write-Host "Note: gh CLI is not authenticated (set GH_TOKEN or run gh auth login); verified SHA-256 checksum only (GitHub build provenance attestation was not checked)."
            return $true
        }
        $prevToken = $env:GH_TOKEN
        if (-not $env:GH_TOKEN -and $env:GITHUB_TOKEN) { $env:GH_TOKEN = $env:GITHUB_TOKEN }
        try {
            & $ghCmd.Source attestation verify $ArchivePath --repo $Repo --signer-workflow "pueo-labs/SeeFi/.github/workflows/release.yml" *> $null
            if ($LASTEXITCODE -ne 0) {
                Write-ErrLine "error: GitHub build provenance attestation failed for $AssetName"
                Write-ErrLine "Existing binaries and PATH were not changed."
                return $false
            }
            return $true
        }
        finally {
            $env:GH_TOKEN = $prevToken
        }
    }
    Write-Host "Note: gh CLI not found; verified SHA-256 checksum only (GitHub build provenance attestation was not checked)."
    return $true
}

function New-ReleaseCase {
    param([string]$CliStub, [string]$UiStub)
    $root = Join-Path ([IO.Path]::GetTempPath()) ("seefi-ps-case-" + [guid]::NewGuid().ToString("N"))
    $payload = Join-Path $root "payload"
    $base = Join-Path $root "release"
    $install = Join-Path $root "install"
    New-Item -ItemType Directory -Force -Path $payload, $base, $install | Out-Null
    Set-Content -LiteralPath (Join-Path $install $BinName) -Value "OLD-CLI" -NoNewline
    Set-Content -LiteralPath (Join-Path $install $UiName) -Value "OLD-UI" -NoNewline
    Copy-Item -LiteralPath $CliStub -Destination (Join-Path $payload $BinName) -Force
    Copy-Item -LiteralPath $UiStub -Destination (Join-Path $payload $UiName) -Force
    $zip = Join-Path $base "seefi-windows-x86_64.zip"
    Compress-Archive -Path @((Join-Path $payload $BinName), (Join-Path $payload $UiName)) -DestinationPath $zip -Force
    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$zip.sha256" -Value "$hash  seefi-windows-x86_64.zip" -Encoding ascii
    return @{ Root = $root; Base = $base; Install = $install }
}

function Assert-Sentinels {
    param($Case)
    $cli = Get-Content -LiteralPath (Join-Path $Case.Install $BinName) -Raw
    $ui = Get-Content -LiteralPath (Join-Path $Case.Install $UiName) -Raw
    if ($cli -ne "OLD-CLI" -or $ui -ne "OLD-UI") {
        throw "install changed binaries: cli=[$cli] ui=[$ui]"
    }
}

function Invoke-InstallerSelfTest {
    $stubDir = Join-Path ([IO.Path]::GetTempPath()) ("seefi-ps-stubs-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $stubDir | Out-Null
    $ok = Join-Path $stubDir "ok.exe"
    $bad = Join-Path $stubDir "bad.exe"
    New-ProbeStub $ok 0 "SeeFiProbeOk"
    New-ProbeStub $bad 2 "SeeFiProbeBad"
    $userPathBefore = [Environment]::GetEnvironmentVariable("Path", "User")
    $cases = @()
    try {
        $script:FailUiReplace = $false
        $negative = New-ReleaseCase $ok $bad
        $cases += $negative.Root
        $env:SEEFI_INSTALL_DIR = $negative.Install
        $env:SEEFI_RELEASE_BASE = $negative.Base
        $script:UserPathEdits = 0
        $status = Invoke-ReleaseInstall
        if ($status -ne 2) { throw "negative UI case returned $status, expected 2" }
        Assert-Sentinels $negative
        if ($script:UserPathEdits -ne 0) { throw "negative UI case edited PATH" }

        $rollback = New-ReleaseCase $ok $ok
        $cases += $rollback.Root
        $env:SEEFI_INSTALL_DIR = $rollback.Install
        $env:SEEFI_RELEASE_BASE = $rollback.Base
        $script:FailUiReplace = $true
        $script:UserPathEdits = 0
        $status = Invoke-ReleaseInstall
        $script:FailUiReplace = $false
        if ($status -ne 2) { throw "rollback case returned $status, expected 2" }
        Assert-Sentinels $rollback
        if ($script:UserPathEdits -ne 0) { throw "rollback case edited PATH" }

        $fresh = New-ReleaseCase $ok $ok
        $cases += $fresh.Root
        $env:SEEFI_INSTALL_DIR = $fresh.Install
        $env:SEEFI_RELEASE_BASE = $fresh.Base
        $script:UserPathEdits = 0
        $status = Invoke-ReleaseInstall
        if ($status -ne 0) { throw "fresh install returned $status, expected 0" }
        & (Join-Path $fresh.Install $BinName) --version *> $null
        if ($LASTEXITCODE -ne 0) { throw "installed seefi.exe did not start" }
        & (Join-Path $fresh.Install $UiName) --version *> $null
        if ($LASTEXITCODE -ne 0) { throw "installed seefi-ui.exe did not start" }
        if ($script:UserPathEdits -ne 0) { throw "release install edited PATH before the caller asked" }

        $badSum = New-ReleaseCase $ok $ok
        $cases += $badSum.Root
        $zip = Join-Path $badSum.Base "seefi-windows-x86_64.zip"
        Set-Content -LiteralPath "$zip.sha256" -Value ("11" * 32 + "  seefi-windows-x86_64.zip") -Encoding ascii
        $env:SEEFI_INSTALL_DIR = $badSum.Install
        $env:SEEFI_RELEASE_BASE = $badSum.Base
        $script:UserPathEdits = 0
        $status = Invoke-ReleaseInstall
        if ($status -ne 2) { throw "bad checksum returned $status, expected 2" }
        Assert-Sentinels $badSum
        if ($script:UserPathEdits -ne 0) { throw "bad checksum edited PATH" }

        $attDir = Join-Path $stubDir "att"
        $attBin = Join-Path $attDir "bin"
        New-Item -ItemType Directory -Force -Path $attBin | Out-Null
        $attArchive = Join-Path $attDir "sample.zip"
        Set-Content -LiteralPath $attArchive -Value "zip" -Encoding ascii
        $prevPath = $env:Path
        $prevGhToken = $env:GH_TOKEN
        $prevGithubToken = $env:GITHUB_TOKEN
        try {
            $env:GH_TOKEN = ""
            $env:GITHUB_TOKEN = ""
            Set-Content -LiteralPath (Join-Path $attBin "gh.cmd") -Value "@echo off`r`nif `"%1`"==`"auth`" exit /b 0`r`necho %* > `"$attDir\gh.args`"`r`nexit /b 1`r`n" -Encoding ascii
            $env:Path = $attBin
            if (Test-ReleaseAttestation -ArchivePath $attArchive -AssetName "sample.zip" -ExplicitBase $false) {
                throw "failing gh attestation verify was not rejected"
            }
            Set-Content -LiteralPath (Join-Path $attBin "gh.cmd") -Value "@echo off`r`nif `"%1`"==`"auth`" exit /b 0`r`necho %* > `"$attDir\gh.args`"`r`nexit /b 0`r`n" -Encoding ascii
            if (-not (Test-ReleaseAttestation -ArchivePath $attArchive -AssetName "sample.zip" -ExplicitBase $false)) {
                throw "passing gh attestation verify failed"
            }
            $ghArgs = Get-Content -LiteralPath (Join-Path $attDir "gh.args") -Raw
            if ($ghArgs -notmatch '--signer-workflow\s+pueo-labs/SeeFi/\.github/workflows/release\.yml') {
                throw "gh attestation verify did not pin signer workflow: $ghArgs"
            }
            Set-Content -LiteralPath (Join-Path $attBin "gh.cmd") -Value "@echo off`r`nif `"%1`"==`"auth`" exit /b 1`r`nexit /b 9`r`n" -Encoding ascii
            if (-not (Test-ReleaseAttestation -ArchivePath $attArchive -AssetName "sample.zip" -ExplicitBase $false)) {
                throw "unauthenticated gh fallback failed"
            }
        }
        finally {
            $env:Path = $prevPath
            $env:GH_TOKEN = $prevGhToken
            $env:GITHUB_TOKEN = $prevGithubToken
        }

        $userPathAfter = [Environment]::GetEnvironmentVariable("Path", "User")
        if ($userPathBefore -ne $userPathAfter) { throw "User PATH changed during the self-test" }
        Write-Host "install.ps1 self-test passed (negative UI, rollback, fresh install, bad checksum)"
        return 0
    }
    finally {
        $script:FailUiReplace = $false
        Remove-Item Env:SEEFI_INSTALL_DIR -ErrorAction SilentlyContinue
        Remove-Item Env:SEEFI_RELEASE_BASE -ErrorAction SilentlyContinue
        foreach ($dir in $cases) {
            if ($dir -and (Test-Path -LiteralPath $dir)) {
                Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
        if (Test-Path -LiteralPath $stubDir) {
            Remove-Item -LiteralPath $stubDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

if ($SelfTest) {
    $code = Invoke-InstallerSelfTest
    exit $code
}

if ($env:SEEFI_FROM_SOURCE -eq "1") {
    Install-FromSource
    if (Get-Command seefi -ErrorAction SilentlyContinue) {
        & seefi --version
        Write-Host "Try: seefi verify"
        Write-Host "seefi verify replays a synthetic fixture. It does not qualify a physical radio or a room."
    }
    else {
        Write-Host "Installed via cargo. Ensure %USERPROFILE%\.cargo\bin is on PATH, then run: seefi verify"
    }
    exit 0
}

$status = Invoke-ReleaseInstall
if ($status -eq 0) {
    $dest = Get-InstallDir
    Add-ToUserPath $dest
    & (Join-Path $dest $BinName) --version
    & (Join-Path $dest $UiName) --version
    Write-Host "Try: seefi verify"
    Write-Host "seefi verify replays a synthetic fixture. It does not qualify a physical radio or a room."
    exit 0
}
if ($status -eq 2) {
    Write-ErrLine "The prebuilt release was not installed."
    Write-ErrLine "To build against this machine's libraries instead, re-run with SEEFI_FROM_SOURCE=1."
    exit 1
}
Write-Host "No prebuilt Windows release found."
Write-Host "Build from source with SEEFI_FROM_SOURCE=1, or:"
Write-Host "  cargo install --git https://github.com/$Repo.git --locked --force seefi-cli seefi-ui"
exit 1
