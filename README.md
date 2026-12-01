<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Skylark logo"></p>

<h1 align="center">Skylark</h1>

<p align="center"><b>Unified Cloud File Explorer for Windows.</b><br>
GPU-rendered in Rust (<a href="https://github.com/Koimsurai/Arke">Arke</a> + GPUI) with integrated multi-cloud virtual browsing &amp; selective 2-way sync (DriveCraft + rclone).</p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/Rust-1.100-orange" alt="Rust 1.100">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-blue" alt="AGPL-3.0"></a>
</p>

## Overview

**Skylark** merges two Rust desktop projects into a single, native, low-RAM Windows application:

- **Arke** — a GPU-rendered (GPUI) Windows file explorer with dual-pane split view, vertical/top tabs, Quick Look previews, instant NTFS MFT search (`arke-indexd`), fast Recycle Bin & queued file operations, SFTP/WebDAV/SMB/MTP remotes, themes, and accessibility.
- **DriveCraft (`drivecraft-core`)** — an `rclone`-powered multi-cloud sync engine supporting selective two-way `bisync`, conflict handling, account quota reporting, and live transfer tracking.

Everything runs inside **one unified GPUI interface** and **one shared `rclone rcd` daemon** — with zero `egui`/`eframe` overhead and zero duplicate polling loops.

## Key Capabilities

### Unified GPUI Interface
- **Sidebar Cloud Section**: Collapsible Cloud accounts list with live status indicators, storage quota progress bars, right-click actions, and one-click switching between **Online Virtual** (`cloud://<account>/`) and **Local Synced** folders.
- **Cloud Hub (`CloudPage`)**: Built-in Overview (global status, new local folder prompts, recent activity), Activity (live transfers + deduplicated history + rclone log), and per-Account management (lazy selective-sync folder tree, Keep Offline / Online-only toggles, full resync, re-auth, sign-out).
- **Unified Auth & Account Dialogs**: Native GPUI modals for OAuth browser sign-in, Nextcloud LoginFlow v2, password + 2FA sign-in (iCloud Drive, MEGA), and Sign Out (keep local folder or move to Recycle Bin).
- **Explorer Context Menu & Status Bar**: *"Always keep on this device"*, *"Free up space"*, *"Sync now"*, and *"Open in browser"* directly on both `cloud://` virtual items and DriveCraft local folders (preserving native Windows CFAPI actions for OneDrive/Nutstore roots).
- **Single Resident Tray Icon**: Shared Windows system tray with EcoQoS background resident mode (`--background` / `--autostart`), quick *"Sync now"*, and *"Open Cloud folder"*.

### Dual Mode: Virtual Browsing + Selective 2-Way Sync
- **Virtual Online Browsing (`cloud://<account-id>/...`)**: Browse, preview (Quick Look / preview pane), copy, move, rename, upload, and download cloud files directly inside Arke tabs and split panes without syncing them to disk first.
- **Selective 2-Way Bisync**: Choose individual folders to keep offline on your PC; Skylark runs `rclone bisync` on your configured interval (or on demand per account), surfaces conflicts cleanly, and invalidates virtual directory caches automatically on sync completion.

### Resource & RAM Efficiency
- **Single Shared `rclone rcd` Daemon**: One loopback-bound (`127.0.0.1`) process serves both `drivecraft-core` bisync and `arke-remote` virtual browsing (`--rc-serve`), protected by a 256-bit ephemeral `RCLONE_RC_PASS` Basic auth token.
- **Bounded Memory Footprint**:
  - `rclone` launched with `GOMEMLIMIT=128MiB` and `--buffer-size=4M --transfers=2 --checkers=4`.
  - Bounded directory metadata LRU cache (**128 directories**, **30 s TTL**), automatically invalidated on mutations, daemon restarts, and sync events.
  - Streaming reads/downloads in **256 KiB** chunks, `CLOUD_PREVIEW_MAX = 16 MiB`, zero full-file buffering for local fast-path uploads (`copyfile`), and bounded UI activity history (1,000 entries max).
  - Event-driven UI updates via `flume` channels (zero idle repaint timers) and EcoQoS cache trimming when windows are closed.

### Security Hardening
- **Pinned `rclone` Binary Verification**: `crates/cloud-core/build.rs` verifies `rclone v1.76.0` against a hardcoded `RCLONE_SHA256` table (with `DRIVECRAFT_RCLONE_BIN` offline override); never fetches unpinned checksums or resolves from `PATH`.
- **Strict Path & Account Validation**: `cloud://` URLs reject `@user`, explicit `:port`, brackets, and non-`[A-Za-z0-9_-]` account IDs to prevent rclone connection-string injection; all relative paths are validated against traversal.
- **Safe External URL Opening**: `is_safe_web_url` restricts browser launches (Nextcloud LoginFlow v2, *"Open in browser"*, update links) to `https://` or loopback `http://localhost` / `http://127.0.0.1` without control characters or whitespace.

## Supported Cloud Providers & Remotes

### Cloud Accounts (via `drivecraft-core` + `rclone`)
- **OAuth (Browser)**: OneDrive, Dropbox, Box, pCloud, kDrive (with Drive ID), HiDrive, Yandex Disk *(existing Google Drive rclone accounts are also supported)*
- **Nextcloud**: LoginFlow v2 with server URL validation
- **Password / 2FA**: iCloud Drive (Apple ID + 2FA), MEGA (email/password + optional 2FA)

### Native Explorer Remotes (via `arke-remote`)
- **SFTP** (`russh` / `russh-sftp`), **WebDAV**, **SMB / UNC network shares**, and **MTP** devices.

## Workspace Architecture

| Crate | Path | Responsibility |
| --- | --- | --- |
| `drivecraft-core` | `crates/cloud-core` | Shared `rclone rcd` lifecycle (`SharedRcloneEndpoint`), bisync engine, selective sync, provider sign-in, pinned `rclone` build script |
| `arke-core` | `crates/core` | Core domain types, `Scheme::Cloud` (`cloud://`) URL parsing & validation, search & metadata |
| `arke-remote` | `crates/remote` | Remote filesystem hub (`CloudBackend`, `RcloneClient` with bounded LRU + streaming HTTP, SFTP, WebDAV, MTP) |
| `arke-ui` | `crates/ui` | GPUI design system, theme tokens, reusable components (`ProgressBar`, switches, lists, dialogs) |
| `arke-app` | `crates/app` | Unified GPUI desktop application (`CloudStore`, `CloudPage`, `CloudDialog`, explorer, sidebar, settings, tray) |
| `arke-platform` | `crates/platform` | Windows shell, WinHTTP transport, CFAPI cloud badges, native tray & EcoQoS |
| `arke-formats` | `crates/formats` | Archive & document preview decoders (zip, 7z, tar, Office, PDF, images) |
| `arke-indexd` | `crates/indexd` | Optional NTFS MFT background search indexing service |
| `arke-notes` | `crates/notes` | Markdown notes and preview helpers |

## Building & Testing

### Prerequisites
- **Rust `1.100.0`** (automatically selected by `rust-toolchain.toml`).
- **Windows Toolchain**:
  - **MSVC (recommended for release builds)**: Visual Studio 2022 C++ Build Tools + Windows 10/11 SDK (`x86_64-pc-windows-msvc`).
  - **GNU / MinGW (development checks & tests)**: `1.100.0-x86_64-pc-windows-gnu` with MinGW (`gcc.exe` + `dlltool.exe`, e.g. WinLibs) on `PATH`.
- Optional offline `rclone` override: set `DRIVECRAFT_RCLONE_BIN` to a local `rclone.exe` path to skip build-time download.

### Commands

```powershell
# Type-check core & remote crates
cargo check -p drivecraft-core -p arke-core -p arke-remote

# Type-check GPUI UI & main application
cargo check -p arke-ui -p arke-app

# Run unit tests across cloud-core, core, and remote
cargo test -p drivecraft-core -p arke-core -p arke-remote

# Run app source/locale/security tests
cargo test -p arke-app --lib -- ui_code_uses_theme_tokens ui_text_comes_from_locales cloud_store::tests

# Run Skylark (Arke + Cloud)
cargo arke
```

## Licensing & Attribution

- **Skylark** is licensed under the **GNU Affero General Public License v3.0 only (`AGPL-3.0-only`)**, inherited from [Arke](https://github.com/Koimsurai/Arke). See [LICENSE](LICENSE).
- **DriveCraft (`crates/cloud-core`)** is dual-licensed under **MIT OR Apache-2.0** (Copyright © 2026 Fabrizio Balliano and the DriveCraft contributors), which is compatible with AGPL-3.0.
- Full third-party attributions and license texts are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
