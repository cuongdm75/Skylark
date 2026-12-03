<#
.SYNOPSIS
    Builds DriveCraft in release mode and packages a single per-user Windows .msi installer.
.DESCRIPTION
    1. Runs `cargo build --workspace --release`
    2. Locates `target\release\drivecraft.exe` and the matching bundled `rclone.exe`
    3. Invokes WiX v7 CLI (`wix build`) to output `dist\DriveCraft-<version>-x64.msi`
#>
[CmdletBinding()]
param(
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Push-Location $RepoRoot
try {
    # Read workspace version from Cargo.toml
    $cargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not determine workspace version from Cargo.toml."
    }

    # Locate WiX v7 CLI
    $wixCmd = Get-Command wix -ErrorAction SilentlyContinue
    if ($wixCmd) {
        $WixExe = $wixCmd.Source
    } else {
        $candidates = @(
            (Join-Path $env:LOCALAPPDATA "Programs\WiXCLI\PFiles64\WiX Toolset v7.0\bin\wix.exe"),
            (Join-Path $env:LOCALAPPDATA "Programs\WiXCLI\bin\wix.exe"),
            (Join-Path ${env:ProgramFiles} "WiX Toolset v7.0\bin\wix.exe")
        )
        $WixExe = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
        if (-not $WixExe) {
            throw "WiX v7 CLI (wix.exe) not found on PATH or in %LOCALAPPDATA%\Programs\WiXCLI."
        }
    }
    Write-Host "Using WiX CLI: $WixExe"

    if (-not $SkipCargoBuild) {
        Write-Host "Building DriveCraft workspace (release)..."
        & cargo build --workspace --release
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --workspace --release failed with exit code $LASTEXITCODE"
        }
    }

    $AppExe = Join-Path $RepoRoot "target\release\drivecraft.exe"
    if (-not (Test-Path $AppExe)) {
        throw "Release binary not found at $AppExe"
    }

    # Resolve the matching release-build rclone.exe
    $overrideRclone = $env:DRIVECRAFT_RCLONE_BIN
    if (-not [string]::IsNullOrWhiteSpace($overrideRclone)) {
        $overrideRclone = $overrideRclone.Trim()
        if (-not (Test-Path $overrideRclone -PathType Leaf)) {
            throw "DRIVECRAFT_RCLONE_BIN is set but file does not exist: $overrideRclone"
        }
        $RcloneExe = (Resolve-Path $overrideRclone).Path
    } else {
        $buildRsPath = Join-Path $RepoRoot "crates\app\build.rs"
        $buildRs = Get-Content $buildRsPath -Raw
        if ($buildRs -match '(?m)^const\s+RCLONE_VERSION\s*:\s*&str\s*=\s*"([^"]+)"\s*;') {
            $RcloneVersion = $Matches[1]
        } else {
            throw "Could not determine RCLONE_VERSION from $buildRsPath."
        }
        $escapedVersion = [regex]::Escape($RcloneVersion)
        $RcloneExe = Get-ChildItem -Path (Join-Path $RepoRoot "target\release\build") -Filter "rclone.exe" -Recurse -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match "\\drivecraft[-\\][^\\]+\\out\\$escapedVersion\\rclone\.exe$" } |
            Sort-Object LastWriteTimeUtc -Descending |
            Select-Object -First 1 -ExpandProperty FullName
        if (-not $RcloneExe -or -not (Test-Path $RcloneExe)) {
            throw "Bundled release rclone.exe ($RcloneVersion) not found under target\release\build\drivecraft."
        }
    }

    $IconPath = Join-Path $RepoRoot "crates\app\assets\DriveCraft.ico"
    $LicenseMit = Join-Path $RepoRoot "LICENSE-MIT"
    $LicenseApache = Join-Path $RepoRoot "LICENSE-APACHE"
    $WxsPath = Join-Path $PSScriptRoot "DriveCraft.wxs"

    foreach ($req in @($IconPath, $LicenseMit, $LicenseApache, $WxsPath)) {
        if (-not (Test-Path $req)) {
            throw "Required packaging input missing: $req"
        }
    }

    $DistDir = Join-Path $RepoRoot "dist"
    New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
    $OutMsi = Join-Path $DistDir "DriveCraft-$Version-x64.msi"
    if (Test-Path $OutMsi) {
        Remove-Item -Force $OutMsi
    }

    Write-Host "Packaging $OutMsi..."
    Write-Host "  AppExe:    $AppExe"
    Write-Host "  RcloneExe: $RcloneExe"

    & $WixExe build `
        --acceptEula wix7 `
        -arch x64 `
        -pdbtype none `
        -d "Version=$Version" `
        -d "AppExePath=$AppExe" `
        -d "RcloneExePath=$RcloneExe" `
        -d "IconPath=$IconPath" `
        -d "LicenseMitPath=$LicenseMit" `
        -d "LicenseApachePath=$LicenseApache" `
        -out $OutMsi `
        $WxsPath
    if ($LASTEXITCODE -ne 0) {
        throw "wix build failed with exit code $LASTEXITCODE"
    }

    $info = Get-Item $OutMsi
    $sha256 = (Get-FileHash $OutMsi -Algorithm SHA256).Hash.ToLower()
    Write-Host "Built MSI: $($info.FullName)"
    Write-Host "  Size:   $($info.Length) bytes"
    Write-Host "  SHA256: $sha256"
} finally {
    Pop-Location
}
