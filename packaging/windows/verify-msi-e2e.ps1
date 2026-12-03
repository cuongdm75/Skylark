<#
.SYNOPSIS
    End-to-end verification of the DriveCraft Windows .msi installer.
.DESCRIPTION
    Tests the full production lifecycle without touching live user data (%APPDATA%\drivecraft)
    or unrelated processes:
      1. Silent .msi install (`msiexec /i ... /qn`)
      2. Verification of installed binaries, license files, Start Menu shortcut, and ARP entry
      3. Launch of installed drivecraft.exe using isolated DRIVECRAFT_CONFIG_DIR
      4. Live WinFsp + rclone cmount virtual drive mount, read/write I/O, and unmount
      5. Graceful shutdown via `drivecraft.exe --quit` (verifying both GUI and child rclone.exe exit)
      6. Silent .msi uninstall (`msiexec /x ... /qn`) and removal verification
#>
[CmdletBinding()]
param(
    [string]$MsiPath,
    [string]$WorkDir
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $MsiPath) {
    $cargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not determine workspace version from Cargo.toml."
    }
    $MsiPath = Join-Path $RepoRoot "dist\DriveCraft-$Version-x64.msi"
}
$MsiPath = (Resolve-Path $MsiPath).Path

if (-not $WorkDir) {
    $WorkDir = Join-Path $env:LOCALAPPDATA "DriveCraft-MSI-E2E-$PID"
}

$InstallRoot = Join-Path $env:LOCALAPPDATA "Programs\DriveCraft"
$ShortcutPath = Join-Path ([Environment]::GetFolderPath("Programs")) "DriveCraft.lnk"
$UninstallRegPaths = @(
    "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*",
    "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*"
)

function Write-Utf8NoBom {
    param([string]$Path, [string]$Text)
    [System.IO.File]::WriteAllText($Path, $Text, [System.Text.UTF8Encoding]::new($false))
}

function Invoke-RcloneRc {
    param(
        [int]$Port,
        [string]$Password,
        [string]$Method,
        [hashtable]$Body = @{}
    )
    $uri = "http://127.0.0.1:$Port/$Method"
    $pair = "drivecraft:$Password"
    $token = [Convert]::ToBase64String([System.Text.Encoding]::ASCII.GetBytes($pair))
    $headers = @{ Authorization = "Basic $token" }
    $json = ($Body | ConvertTo-Json -Compress)
    if (-not $json) { $json = "{}" }
    Invoke-RestMethod -Uri $uri -Method Post -Headers $headers -ContentType "application/json" -Body $json -TimeoutSec 10
}

function Get-DriveCraftArpEntry {
    Get-ItemProperty $UninstallRegPaths -ErrorAction SilentlyContinue |
        Where-Object { $_.DisplayName -eq "DriveCraft" }
}

if (Test-Path (Join-Path $InstallRoot "drivecraft.exe")) {
    throw "DriveCraft is already installed at $InstallRoot. Uninstall it before running E2E verification."
}

$winfspKey = @("HKLM:\SOFTWARE\WOW6432Node\WinFsp", "HKLM:\SOFTWARE\WinFsp") |
    Where-Object { Test-Path $_ } |
    Select-Object -First 1
if (-not $winfspKey) {
    throw "WinFsp registry key not found. WinFsp runtime must be installed to run mount E2E verification."
}
Write-Host "Detected WinFsp registry key: $winfspKey"

New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
$installLog = Join-Path $WorkDir "msi-install.log"
$uninstallLog = Join-Path $WorkDir "msi-uninstall.log"
$runKeyPath = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$preRunEntry = (Get-ItemProperty -Path $runKeyPath -Name "DriveCraft" -ErrorAction SilentlyContinue).DriveCraft
$prevConfigDir = $env:DRIVECRAFT_CONFIG_DIR
$installed = $false
$appProc = $null
$childRclonePid = $null

try {
    # 1. Silent MSI Install
    Write-Host "1. Installing $MsiPath..."
    $inst = Start-Process -FilePath "msiexec.exe" -ArgumentList "/i `"$MsiPath`" /qn /l*v `"$installLog`"" -Wait -PassThru
    if ($inst.ExitCode -ne 0) {
        throw "msiexec install failed with exit code $($inst.ExitCode). See $installLog"
    }
    $installed = $true

    foreach ($file in @("drivecraft.exe", "rclone.exe", "LICENSE-MIT", "LICENSE-APACHE")) {
        $p = Join-Path $InstallRoot $file
        if (-not (Test-Path $p)) {
            throw "Expected installed file missing: $p"
        }
    }
    if (-not (Test-Path $ShortcutPath)) {
        throw "Expected Start Menu shortcut missing: $ShortcutPath"
    }
    $arp = Get-DriveCraftArpEntry
    if (-not $arp) {
        throw "Expected Add/Remove Programs registry entry for DriveCraft not found."
    }
    Write-Host "   Install verified at $InstallRoot (ARP key: $($arp.PSChildName))."

    # 2. Prepare isolated config & local alias remote
    Write-Host "2. Preparing isolated DRIVECRAFT_CONFIG_DIR..."
    $cfgDir = Join-Path $WorkDir "config"
    $srcDir = Join-Path $WorkDir "remote-src"
    $syncDir = Join-Path $WorkDir "local-sync"
    New-Item -ItemType Directory -Force -Path $cfgDir, $srcDir, $syncDir | Out-Null

    $expectedText = "Hello from DriveCraft WinFsp E2E!"
    Write-Utf8NoBom -Path (Join-Path $srcDir "hello.txt") -Text $expectedText

    $rcloneConf = @"
[e2etest]
type = alias
remote = $srcDir
"@
    Write-Utf8NoBom -Path (Join-Path $cfgDir "rclone.conf") -Text $rcloneConf

    $escapedSyncDir = $syncDir.Replace("\", "\\")
    $settingsToml = @"
sync_interval_minutes = 60
download_blocked_files = false
start_at_login = false
check_updates = false

[[accounts]]
id = "e2etest"
name = "E2E Test"
provider = "alias"
local_dir = "$escapedSyncDir"
needs_resync = false
awaiting_selection = true
mount_point = "*"
auto_mount = true
mount_vfs_cache = "writes"
"@
    Write-Utf8NoBom -Path (Join-Path $cfgDir "settings.toml") -Text $settingsToml

    # 3. Launch installed drivecraft.exe and verify WinFsp mount
    Write-Host "3. Launching installed drivecraft.exe and waiting for virtual mount..."
    $env:DRIVECRAFT_CONFIG_DIR = $cfgDir
    $installedExe = Join-Path $InstallRoot "drivecraft.exe"
    $appProc = Start-Process -FilePath $installedExe -PassThru

    $sessionFile = Join-Path $cfgDir "rclone-session.json"
    $deadline = (Get-Date).AddSeconds(30)
    while (-not (Test-Path $sessionFile) -and (Get-Date) -lt $deadline) {
        if ($appProc.HasExited) {
            throw "drivecraft.exe exited prematurely with code $($appProc.ExitCode)."
        }
        Start-Sleep -Milliseconds 250
    }
    if (-not (Test-Path $sessionFile)) {
        throw "Timed out waiting for $sessionFile."
    }

    # Track the exact child rclone.exe spawned by our drivecraft.exe instance
    $childProc = Get-CimInstance Win32_Process -Filter "ParentProcessId = $($appProc.Id) AND Name = 'rclone.exe'" |
        Select-Object -First 1
    if ($childProc) {
        $childRclonePid = [int]$childProc.ProcessId
        Write-Host "   drivecraft.exe PID=$($appProc.Id), child rclone.exe PID=$childRclonePid"
    }

    $session = Get-Content $sessionFile -Raw | ConvertFrom-Json
    $rcPort = [int]$session.port
    $rcPass = [string]$session.pass

    $srcSlash = $srcDir.Replace("\", "/")
    $mountedDrive = $null
    $mountDeadline = (Get-Date).AddSeconds(30)
    while (-not $mountedDrive -and (Get-Date) -lt $mountDeadline) {
        try {
            $resp = Invoke-RcloneRc -Port $rcPort -Password $rcPass -Method "mount/listmounts"
            $match = $resp.mountPoints |
                Where-Object { $_.Fs -eq "e2etest:" -or $_.Fs.Replace("\", "/") -like "*$srcSlash*" } |
                Select-Object -First 1
            if ($match) {
                $mountedDrive = $match.MountPoint
                break
            }
        } catch {
            # rclone RC may still be initializing
        }
        Start-Sleep -Milliseconds 300
    }
    if (-not $mountedDrive) {
        $rcloneLog = Join-Path $cfgDir "rclone.log"
        if (Test-Path $rcloneLog) {
            Write-Host "=== rclone.log tail ==="
            Get-Content $rcloneLog -Tail 40 | ForEach-Object { Write-Host $_ }
        }
        try {
            $types = Invoke-RcloneRc -Port $rcPort -Password $rcPass -Method "mount/types"
            Write-Host "mount/types: $($types | ConvertTo-Json -Compress)"
            $curMounts = Invoke-RcloneRc -Port $rcPort -Password $rcPass -Method "mount/listmounts"
            Write-Host "mount/listmounts: $($curMounts | ConvertTo-Json -Compress)"
        } catch {
            Write-Host "RC diagnostic error: $_"
        }
        throw "Timed out waiting for WinFsp mount of e2etest: in mount/listmounts."
    }
    Write-Host "   Mounted e2etest: at $mountedDrive"

    $mountRoot = if ($mountedDrive.EndsWith("\")) { $mountedDrive } else { "$mountedDrive\" }
    $mountedHello = Join-Path $mountRoot "hello.txt"
    $ioDeadline = (Get-Date).AddSeconds(15)
    while (-not (Test-Path $mountedHello) -and (Get-Date) -lt $ioDeadline) {
        Start-Sleep -Milliseconds 200
    }
    if (-not (Test-Path $mountedHello)) {
        throw "Mounted file not accessible: $mountedHello"
    }
    $readBack = [System.IO.File]::ReadAllText($mountedHello)
    if ($readBack -ne $expectedText) {
        throw "Mounted file content mismatch. Expected '$expectedText', got '$readBack'."
    }

    $writeViaMount = Join-Path $mountRoot "written-via-mount.txt"
    $writePayload = "WinFsp write test $(Get-Date -Format o)"
    Write-Utf8NoBom -Path $writeViaMount -Text $writePayload
    $backedFile = Join-Path $srcDir "written-via-mount.txt"
    $writeDeadline = (Get-Date).AddSeconds(15)
    while ((-not (Test-Path $backedFile) -or ([System.IO.File]::ReadAllText($backedFile) -ne $writePayload)) -and (Get-Date) -lt $writeDeadline) {
        Start-Sleep -Milliseconds 250
    }
    if (-not (Test-Path $backedFile) -or ([System.IO.File]::ReadAllText($backedFile) -ne $writePayload)) {
        throw "Write through mounted drive did not flush to backing folder $backedFile."
    }
    Write-Host "   Verified read & write I/O on mounted drive $mountedDrive."

    # 4. Unmount and clean quit
    Write-Host "4. Exercising unmount and graceful --quit..."
    $null = Invoke-RcloneRc -Port $rcPort -Password $rcPass -Method "mount/unmount" -Body @{ mountPoint = $mountedDrive }
    $unmountDeadline = (Get-Date).AddSeconds(15)
    while ((Test-Path $mountedHello) -and (Get-Date) -lt $unmountDeadline) {
        Start-Sleep -Milliseconds 250
    }
    if (Test-Path $mountedHello) {
        throw "Mount point $mountedDrive still accessible after mount/unmount."
    }
    $afterList = Invoke-RcloneRc -Port $rcPort -Password $rcPass -Method "mount/listmounts"
    if ($afterList.mountPoints | Where-Object { $_.MountPoint -eq $mountedDrive }) {
        throw "Mount $mountedDrive still present in mount/listmounts after unmount."
    }
    Write-Host "   Unmount verified."

    $quitProc = Start-Process -FilePath $installedExe -ArgumentList "--quit" -Wait -PassThru
    if ($quitProc.ExitCode -ne 0) {
        throw "--quit helper exited with code $($quitProc.ExitCode)."
    }

    $exitDeadline = (Get-Date).AddSeconds(20)
    while (-not $appProc.HasExited -and (Get-Date) -lt $exitDeadline) {
        Start-Sleep -Milliseconds 250
    }
    if (-not $appProc.HasExited) {
        throw "drivecraft.exe (PID=$($appProc.Id)) did not exit cleanly after --quit."
    }
    if ($childRclonePid) {
        $rcloneDeadline = (Get-Date).AddSeconds(10)
        while ((Get-Process -Id $childRclonePid -ErrorAction SilentlyContinue) -and (Get-Date) -lt $rcloneDeadline) {
            Start-Sleep -Milliseconds 250
        }
        if (Get-Process -Id $childRclonePid -ErrorAction SilentlyContinue) {
            throw "Child rclone.exe (PID=$childRclonePid) remained running after drivecraft.exe exited."
        }
    }
    Write-Host "   Clean shutdown verified (drivecraft.exe & child rclone.exe exited)."

    # 5. Silent MSI Uninstall
    Write-Host "5. Uninstalling $MsiPath..."
    $uninst = Start-Process -FilePath "msiexec.exe" -ArgumentList "/x `"$MsiPath`" /qn /l*v `"$uninstallLog`"" -Wait -PassThru
    if ($uninst.ExitCode -ne 0) {
        throw "msiexec uninstall failed with exit code $($uninst.ExitCode). See $uninstallLog"
    }
    $installed = $false

    if (Test-Path $InstallRoot) {
        throw "Install folder still exists after uninstall: $InstallRoot"
    }
    if (Test-Path $ShortcutPath) {
        throw "Start Menu shortcut still exists after uninstall: $ShortcutPath"
    }
    if (Get-DriveCraftArpEntry) {
        throw "Add/Remove Programs registry entry still exists after uninstall."
    }
    $postRunEntry = (Get-ItemProperty -Path $runKeyPath -Name "DriveCraft" -ErrorAction SilentlyContinue).DriveCraft
    if ($preRunEntry -ne $postRunEntry) {
        throw "Pre-existing HKCU\...\Run\DriveCraft entry changed across install/uninstall. Before='$preRunEntry' After='$postRunEntry'"
    }
    Write-Host "   Clean uninstall verified (live Run\DriveCraft preserved)."
    Write-Host "E2E VERIFICATION PASSED."
} finally {
    if ($null -eq $prevConfigDir) {
        Remove-Item Env:DRIVECRAFT_CONFIG_DIR -ErrorAction SilentlyContinue
    } else {
        $env:DRIVECRAFT_CONFIG_DIR = $prevConfigDir
    }
    if ($appProc) {
        if (-not $childRclonePid) {
            $earlyChildren = Get-CimInstance Win32_Process -Filter "ParentProcessId = $($appProc.Id) AND Name = 'rclone.exe'" -ErrorAction SilentlyContinue
            foreach ($child in $earlyChildren) {
                Stop-Process -Id $child.ProcessId -Force -ErrorAction SilentlyContinue
            }
        }
        if (-not $appProc.HasExited) {
            Stop-Process -Id $appProc.Id -Force -ErrorAction SilentlyContinue
        }
    }
    if ($childRclonePid) {
        Stop-Process -Id $childRclonePid -Force -ErrorAction SilentlyContinue
    }
    if ($installed) {
        Start-Process -FilePath "msiexec.exe" -ArgumentList "/x `"$MsiPath`" /qn" -Wait -ErrorAction SilentlyContinue | Out-Null
    }
    if (Test-Path $WorkDir) {
        Remove-Item -Path $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
