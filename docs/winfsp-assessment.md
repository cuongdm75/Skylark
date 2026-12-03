# WinFsp Integration Feasibility Assessment & Windows `.msi` Architecture

**Date:** 2026-12-03  
**Workspace Version:** DriveCraft `0.12.0` (`MIT OR Apache-2.0`)  
**Decisions:**
- **R1 (Virtual Drive Backend):** **Retain bundled `rclone v1.76.0` (`cmount`)** in `crates/core/src/mount.rs` & `crates/core/src/rclone.rs`; **do NOT integrate the `winfsp` Rust crate**.
- **R2 (Production `.msi` Installer):** Package a **single per-user `.msi`** (`dist/DriveCraft-0.12.0-x64.msi`) using **WiX Toolset v7.0.1 CLI (`wix build`)**, bundling `drivecraft.exe` and `rclone.exe`, performing a **non-blocking WinFsp `RegistrySearch`** paired with runtime `mount::detect_winfsp()` guidance and WinFsp FLOSS-exception attribution.

---

## 1. R1: `winfsp` Rust Crate Feasibility Assessment

### 1.1 Existing Architecture (`rclone` `cmount`)

DriveCraft (`crates/core`, `crates/app`) manages cloud accounts and virtual drive mounting through an out-of-process `rclone rcd` daemon (`crates/core/src/rclone.rs`) controlled exclusively over `127.0.0.1` HTTP Remote Control (RC) with a per-session 256-bit random password:

- **Pinned Binary (`crates/app/build.rs`):** Downloads `rclone v1.76.0` (`windows-amd64` SHA-256 verified: `8b4fd2737ade4e70c057ef4a49deb7cffe94b0fb9d7587c189d149823f21a1dc`), compiled with static Go linking and `go/tags: cmount`.
- **Mount Support Detection (`crates/core/src/mount.rs`):** `detect_support` queries RC `mount/types` (`cmount`) and on Windows runs `detect_winfsp()`, which checks `HKLM\SOFTWARE\WOW6432Node\WinFsp` and `HKLM\SOFTWARE\WinFsp` (`InstallDir`, `SxsDir`) plus standard install paths for `winfsp-x64.dll` (or `-a64` / `-x86`).
- **Mount Lifecycle (`crates/core/src/mount.rs`, `crates/core/src/engine.rs`):** Supports auto-selecting free drive letters (`"*"` -> `D:`..=`Z:`) or physical empty/new local folders, VFS cache modes (`off`, `minimal`, `writes`, `full`), `auto_mount` at startup, overlap checks against synced `local_dir` paths, and graceful unmount on exit (`Rclone::stop` calls `mount/unmountall` + `core/quit`).

### 1.2 Verified Technical Blockers for the `winfsp` Crate

Inspecting the local Windows 11 x64 environment and the published crates (`winfsp = "0.13.2+winfsp-2.1"`, `winfsp-sys = "0.12.1+winfsp-2.1"`) surfaced four concrete blockers:

1. **Host Rust Toolchain Incompatibility (`x86_64-pc-windows-gnu`):**
   - `rustc --print cfg` on this host reports `target_env="gnu"`, `target_abi=""`, `target_arch="x86_64"`, `target_os="windows"`.
   - `winfsp-sys/build.rs` (`LinkEnv::detect`) matches only `("msvc", _)` and `("gnu", "llvm")`, panicking unconditionally with `unsupported triple` on `x86_64-pc-windows-gnu`.
   - Meanwhile, DriveCraft's `x86_64-pc-windows-gnu` build produces a standalone `drivecraft.exe` with zero MinGW or VC++ redistributable DLL dependencies (verified via `objdump -p`: only standard Windows system DLLs are imported).

2. **Missing `bindgen` / LLVM & WinFsp SDK Build Prerequisites:**
   - `winfsp-sys/Cargo.toml` unconditionally depends on `bindgen = "0.72.0"` at build time, which requires `libclang.dll` (LLVM) — not installed on this host (nor are Visual Studio / `cl.exe` / `clang`).
   - The local WinFsp installation (`C:\Program Files (x86)\WinFsp`, WinFsp 2025 `2.1.25156`) is a **runtime-only** install (`bin/`, `SxS/`, `License.txt`) with **no `inc/` or `lib/` SDK directories**. Consequently `winfsp-sys` with `features = ["system"]` also fails to compile. (Default non-`system` bundles headers/libs inside the `.crate`, but still fails on `gnu` triple and missing `libclang.dll`.)

3. **Licensing Conflict (`GPL-3.0` vs. `MIT OR Apache-2.0`):**
   - DriveCraft is dual-licensed `MIT OR Apache-2.0` (`Cargo.toml`).
   - Both `winfsp` and `winfsp-sys` crates are licensed under **`GPL-3.0`** without a FLOSS linking exception. Linking `winfsp` directly into `drivecraft` would force `GPL-3.0` compliance on the combined binary.
   - By contrast, invoking `rclone.exe` out-of-process over `127.0.0.1` HTTP RC preserves `MIT OR Apache-2.0` for DriveCraft. WinFsp's own `License.txt` contains a **FLOSS Special Exception** permitting OSI/FSF-approved open-source software to link/use `winfsp-x64.dll` and distribute unmodified WinFsp installers provided the software includes the copyright notice (`WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos`) and repository link (`https://github.com/winfsp/winfsp`) in UI and user-facing documentation.

4. **Architectural & Feature Mismatch:**
   - `winfsp` is a Windows-only low-level NT filesystem driver binding (`FileSystemContext` callbacks). It provides **no cloud storage protocol clients** (DriveCraft supports 11 providers in `crates/core/src/providers.rs` with OAuth, password/2FA, and Nextcloud LoginFlow) and **no VFS caching layer**.
   - Replacing `rclone cmount` with `winfsp` would require either re-implementing 10+ cloud backends and a VFS cache in Rust (breaking macOS `macFUSE`/`FUSE-T` and Linux `FUSE` parity) or writing a WinFsp C/Rust shim that proxies file I/O over HTTP back to `rclone rcd` (adding serialization overhead and inferior locking/caching compared to `rclone cmount` + Go VFS).

### 1.3 Trade-off Summary & R1 Decision

| Criterion | `winfsp` Rust Crate (`0.13.2+winfsp-2.1`) | Bundled `rclone` (`v1.76.0` `cmount`) |
|---|---|---|
| **Host Toolchain (`x86_64-pc-windows-gnu`)** | **Fails**: `winfsp-sys/build.rs` panics on `gnu` triple | **Works natively**: pure Rust + prebuilt static `rclone.exe` |
| **Build Prerequisites** | Requires `msvc`/`gnullvm` + `libclang.dll` (LLVM); `system` feature also fails without `inc/`/`lib/` | **Zero extra SDKs**: `build.rs` fetches & verifies pinned `rclone.exe` |
| **Runtime Dependency** | Requires WinFsp kernel driver (`winfsp-x64.sys`) + `winfsp-x64.dll` + `WinFsp.Launcher` | Requires WinFsp runtime (`detect_winfsp()` checks `WOW6432Node\WinFsp` + SxS) |
| **License Compatibility** | **`GPL-3.0`** crate conflicts with `MIT OR Apache-2.0` | Separate `rclone.exe` process; WinFsp FLOSS exception covers `winfsp-x64.dll` with attribution |
| **Cloud Backends & VFS Cache** | **None** (FS callbacks only) | **All 11 providers** + VFS cache (`off`/`minimal`/`writes`/`full`) |
| **Cross-Platform Parity** | Windows-only | Unified RC API for WinFsp, macFUSE/FUSE-T, and Linux FUSE |

**R1 Decision:** Retain bundled `rclone v1.76.0` (`cmount`) in `crates/core/src/mount.rs` and do not integrate the `winfsp` crate. Integrating WinFsp directly in Rust would only make sense in a future Phase 3 Explorer Files On-Demand / local placeholder filesystem (where `rclone cmount` is not applicable), and even then would require switching to `msvc`/`gnullvm` + LLVM and using WinFsp's C API under its FLOSS exception rather than the `GPL-3.0` `winfsp` crate.

---

## 2. R2: Production `.msi` Installer Architecture

### 2.1 Packaging Tooling Selection

- No MSI/installer tools were preinstalled on the build host, and `.NET Framework 3.5` (`NetFx3`) is absent (blocking legacy WiX 3.14 / `cargo-wix`).
- **Selected Tooling:** `WiXToolset.WiXCLI` v`7.0.1.0` (`wix-cli-x64.msi`, SHA-256 `93673c89ab33b1fd3f07ad5e609b7cae694bd716b2914259b61a41c02303b64c`), unpacked cleanly into `%LOCALAPPDATA%\Programs\WiXCLI` without polluting the source repository.
- Declarative installer source lives at `packaging/windows/DriveCraft.wxs`, built into `dist/DriveCraft-0.12.0-x64.msi` by `packaging/windows/build-msi.ps1`.

### 2.2 Installer Scope & Payload

- **Per-User Scope (`Scope="perUser"`):** Installs to `[LocalAppDataFolder]Programs\DriveCraft\` (`%LocalAppData%\Programs\DriveCraft\`) without requiring UAC elevation, matching `README.md` and `crates/core/src/update.rs`.
- **Bundled Payload:**
  - `drivecraft.exe` (release binary from `target\release\drivecraft.exe`)
  - `rclone.exe` (pinned v1.76.0 binary emitted alongside the build in `target\release\build\drivecraft-*\out\v1.76.0\rclone.exe`, required in `<exe_dir>\rclone.exe` by `rclone::find_binary`)
  - `LICENSE-MIT` and `LICENSE-APACHE`
- **Desktop Integration & Upgrade/Uninstall Hygiene:**
  - Start Menu shortcut (`DriveCraft` -> `[INSTALLFOLDER]drivecraft.exe`) with `DriveCraft.ico` (`ARPPRODUCTICON` in Add/Remove Programs).
  - Deterministic `UpgradeCode` with `<MajorUpgrade DowngradeErrorMessage="..." />` for clean in-place upgrades.
  - Uninstall removes all installed files, Start Menu shortcut, install directories, and `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DriveCraft` if it points to the installed `drivecraft.exe` (preserving non-matching entries such as development builds, user config in `%APPDATA%\drivecraft`, and synced data in `%USERPROFILE%\DriveCraft`).

### 2.3 WinFsp Runtime Handling in the `.msi`

1. **Why `winfsp.msi` is not nested and `winfsp-x64.dll` is not copied loose:**
   - Windows Installer enforces the global `_MSIExecute` mutex during `InstallExecuteSequence`; spawning a nested `msiexec /i winfsp.msi` custom action fails with **Error 1618 (`ERROR_INSTALL_ALREADY_RUNNING`)**.
   - A WiX Burn bootstrapper chains multiple MSIs cleanly, but outputs a `.exe` bundle rather than a single `.msi`.
   - Copying a loose `winfsp-x64.dll` into DriveCraft's folder cannot mount virtual drives because WinFsp requires its signed kernel-mode filesystem driver (`winfsp-x64.sys`), SxS driver/service registration (`WinFsp.Launcher`), Network Provider registration, and `HKLM\SOFTWARE\WOW6432Node\WinFsp` (all requiring Administrator privileges).
2. **Chosen Strategy (Non-blocking `RegistrySearch` + Runtime Detection + Attribution):**
   - `DriveCraft.wxs` performs a `RegistrySearch` on `HKLM\SOFTWARE\WOW6432Node\WinFsp` (and `HKLM\SOFTWARE\WinFsp`) into property `WINFSP_INSTALLED`.
   - Installation remains **non-blocking** (allowing unattended `/qn` per-user installs and full two-way folder sync even on machines without WinFsp).
   - At runtime, `mount::detect_winfsp()` detects WinFsp immediately when present and guides users to `https://winfsp.dev` when absent.
   - WinFsp FLOSS-exception attribution is included in `README.md`, `docs/winfsp-assessment.md`, and the Settings footer on Windows (`crates/app/src/pages.rs`).

---

## 3. E2E Testability & Automated Verification

To safely verify the installed `.msi` end-to-end without touching live `%APPDATA%\drivecraft` or unrelated processes:

- **`DRIVECRAFT_CONFIG_DIR` (`crates/core/src/settings.rs`):** Overrides `Settings::dir()` when non-empty, isolating `settings.toml`, `rclone.conf`, `rclone-session.json`, `rclone.log`, `gpu.txt`, and `instance.lock` (and disabling `autostart` registry writes during isolated runs).
- **`--quit` / `QuitRequest` (`crates/app/src/instance.rs`, `crates/app/src/main.rs`):** Signals a running instance via `quit-app` to close cleanly through `App::on_exit()` -> `EngineHandle::shutdown()` -> `Rclone::stop()` (unmounting virtual drives and stopping its child `rclone.exe`).
- **Build & E2E Scripts:**
  - `packaging/windows/build-msi.ps1`: Builds `--release` and produces `dist/DriveCraft-0.12.0-x64.msi`.
  - `packaging/windows/verify-msi-e2e.ps1`: Performs silent install (`msiexec /i ... /qn`), launches the installed `drivecraft.exe` in an isolated config directory with an `alias` remote, verifies live WinFsp virtual drive mount, file read/write I/O on the mounted drive letter, `mount/unmount`, `--quit` clean shutdown of both `drivecraft.exe` and its child `rclone.exe`, and clean silent uninstall (`msiexec /x ... /qn`).
