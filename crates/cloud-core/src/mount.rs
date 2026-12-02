//! Windows virtual drive mounting via `rclone mount` + `rclone union` (WinFsp).
//!
//! Each mounted cloud account exposes a hybrid `rclone union` drive (e.g.
//! `OneDrive (Z:)`, `Google Drive (E:)`):
//! - Upstream 1: the account's physical `local_dir` (pinned offline folders & root files).
//! - Upstream 2: the cloud remote `<account_id>:`.
//!
//! Policies:
//! - `search_policy = "ff"` (First Found): reads pinned files straight from the
//!   physical drive with 0 latency and works even while offline.
//! - `create_policy = "epff"` (Existing Path, First Found): new files in pinned
//!   folders or root are written directly to `local_dir` (and auto-synced by
//!   `LocalWatcher`), while new files in online-only folders stream to Cloud.
//! - `action_policy = "epall"` (Existing Path, All): edits/renames/deletes apply
//!   cleanly across existing copies without stale ghosts.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::json;

use crate::rclone::Rclone;
use crate::settings::Account;

/// Download page for WinFsp (the Windows user-mode filesystem driver required by `rclone mount`).
pub const WINFSP_URL: &str = "https://winfsp.dev/rel/";

/// Live mount state for one cloud account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountInfo {
    /// Assigned drive letter (e.g. `'Z'`), if mounted or reserved.
    pub letter: Option<char>,
    /// Mount point string (e.g. `"Z:"`), when mounted.
    pub mount_point: Option<String>,
    /// Sanitized Windows volume label (e.g. `"OneDrive"` -> `OneDrive (Z:)`).
    pub volume_name: String,
    /// True when the virtual drive is actively mounted.
    pub mounted: bool,
    /// Last mount error message, if mounting failed.
    pub error: Option<String>,
}

/// Internal hidden rclone remote name for an account's union mount.
pub fn union_remote_name(account_id: &str) -> String {
    format!("__skylark_union_{account_id}")
}

/// True when `c` is a valid Windows virtual drive letter (`D..=Z`).
pub fn is_valid_drive_letter(c: char) -> bool {
    matches!(c.to_ascii_uppercase(), 'D'..='Z')
}

/// Sanitizes an account name into a valid Windows volume label (max 32 chars,
/// no forbidden characters `\ / : * ? " < > |` or control characters).
pub fn sanitize_volume_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "Cloud".to_string();
    }
    trimmed.chars().take(32).collect()
}

/// Formats the `rclone union` `upstreams` value: physical `local_dir` first,
/// followed by `<account_id>:`.
///
/// Strips Windows verbatim `\\?\` prefix and normalizes backslashes to forward
/// slashes so rclone's upstream parser never misinterprets escape sequences.
pub fn union_upstreams(local_dir: &Path, account_id: &str) -> String {
    let raw = local_dir.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let normalized = stripped.replace('\\', "/");
    let local_part = if normalized.contains([' ', '"']) {
        format!("\"{}\"", normalized.replace('"', "\\\""))
    } else {
        normalized
    };
    format!("{local_part} {account_id}:")
}

/// True when WinFsp is installed on this Windows machine.
pub fn is_winfsp_installed() -> bool {
    #[cfg(windows)]
    {
        for key_path in [r"SOFTWARE\WinFsp", r"SOFTWARE\WOW6432Node\WinFsp"] {
            if let Ok(key) = windows_registry::LOCAL_MACHINE.open(key_path)
                && let Ok(dir) = key.get_string("InstallDir")
            {
                let bin = Path::new(&dir).join("bin");
                if bin.join("winfsp-x64.dll").is_file()
                    || bin.join("winfsp-a64.dll").is_file()
                    || bin.join("winfsp-x86.dll").is_file()
                {
                    return true;
                }
            }
        }
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(root) = std::env::var_os(var) {
                let bin = Path::new(&root).join("WinFsp").join("bin");
                if bin.join("winfsp-x64.dll").is_file()
                    || bin.join("winfsp-a64.dll").is_file()
                    || bin.join("winfsp-x86.dll").is_file()
                {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Free Windows drive letters ordered from `Z` down to `D`.
pub fn free_drive_letters() -> Vec<char> {
    #[cfg(windows)]
    {
        ('D'..='Z')
            .rev()
            .filter(|c| !Path::new(&format!("{c}:\\")).exists())
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Chooses a drive letter from `free` (ordered `Z..=D`), preferring `preferred`
/// when it is valid, free, and not already reserved by another account.
pub fn pick_drive_letter(
    preferred: Option<char>,
    reserved: &HashSet<char>,
    free: &[char],
) -> Option<char> {
    if let Some(pref) = preferred.map(|c| c.to_ascii_uppercase())
        && is_valid_drive_letter(pref)
        && !reserved.contains(&pref)
        && free.contains(&pref)
    {
        return Some(pref);
    }
    free.iter()
        .copied()
        .find(|c| is_valid_drive_letter(*c) && !reserved.contains(c))
}

/// Creates/updates the internal `rclone union` remote for `account` and mounts
/// it at `<letter>:` with volume label `sanitize_volume_name(&account.name)`.
pub fn mount_union(rc: &Rclone, account: &Account, letter: char) -> Result<String> {
    let letter = letter.to_ascii_uppercase();
    fs::create_dir_all(&account.local_dir).with_context(|| {
        format!(
            "cannot create local folder {}",
            account.local_dir.display()
        )
    })?;

    let union_name = union_remote_name(&account.id);
    let upstreams = union_upstreams(&account.local_dir, &account.id);
    rc.call(
        "config/create",
        json!({
            "name": union_name,
            "type": "union",
            "parameters": {
                "upstreams": upstreams,
                "search_policy": "ff",
                "create_policy": "epff",
                "action_policy": "epall",
            },
            "opt": { "nonInteractive": true },
        }),
    )
    .with_context(|| format!("cannot configure union remote for {}", account.name))?;

    let mount_point = format!("{letter}:");
    let volume_name = sanitize_volume_name(&account.name);
    rc.call(
        "mount/mount",
        json!({
            "fs": format!("{union_name}:"),
            "mountPoint": mount_point,
            "mountOpt": {
                "VolumeName": volume_name,
                "AllowOther": false,
            },
            "vfsOpt": {
                // CacheMode 2 = writes (low RAM, full app compatibility for Office/editors)
                "CacheMode": 2,
                // 30s dir cache TTL (nanoseconds)
                "DirCacheTime": 30_000_000_000_i64,
                // 1 GiB disk VFS cache cap
                "CacheMaxSize": 1_073_741_824_i64,
                // 8 MiB read chunk size for streaming online-only files
                "ReadChunkSize": 8_388_608_i64,
            },
        }),
    )
    .with_context(|| format!("cannot mount {} at {mount_point}", account.name))?;

    Ok(mount_point)
}

/// Unmounts a previously mounted virtual drive and removes its internal union remote.
pub fn unmount_union(rc: &Rclone, account_id: &str, mount_point: &str) {
    let _ = rc.call("mount/unmount", json!({ "mountPoint": mount_point }));
    let _ = rc.call(
        "config/delete",
        json!({ "name": union_remote_name(account_id) }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_names_are_sanitized_and_bounded() {
        assert_eq!(sanitize_volume_name("OneDrive"), "OneDrive");
        assert_eq!(sanitize_volume_name("Google Drive"), "Google Drive");
        assert_eq!(sanitize_volume_name("Work: / OneDrive*"), "Work  OneDrive");
        assert_eq!(sanitize_volume_name("   :::   "), "Cloud");
        let long = "A".repeat(48);
        assert_eq!(sanitize_volume_name(&long).len(), 32);
    }

    #[test]
    fn union_upstreams_puts_local_dir_first_and_quotes_spaces() {
        assert_eq!(
            union_upstreams(Path::new(r"C:\Users\me\DriveCraft\OneDrive"), "onedrive"),
            "C:/Users/me/DriveCraft/OneDrive onedrive:"
        );
        assert_eq!(
            union_upstreams(
                Path::new(r"\\?\C:\Users\me\My Cloud\Google Drive"),
                "drive"
            ),
            "\"C:/Users/me/My Cloud/Google Drive\" drive:"
        );
    }

    #[test]
    fn pick_drive_letter_honors_preferred_and_skips_reserved() {
        let free = vec!['Z', 'Y', 'X', 'E'];
        let mut reserved = HashSet::new();
        assert_eq!(pick_drive_letter(None, &reserved, &free), Some('Z'));
        assert_eq!(pick_drive_letter(Some('e'), &reserved, &free), Some('E'));
        // Invalid letter (C:) falls back to highest free letter.
        assert_eq!(pick_drive_letter(Some('C'), &reserved, &free), Some('Z'));
        reserved.insert('Z');
        assert_eq!(pick_drive_letter(Some('Z'), &reserved, &free), Some('Y'));
        assert_eq!(pick_drive_letter(None, &reserved, &free), Some('Y'));
    }

    #[test]
    fn union_remote_name_is_namespaced() {
        assert_eq!(union_remote_name("onedrive"), "__skylark_union_onedrive");
        assert!(is_valid_drive_letter('Z'));
        assert!(is_valid_drive_letter('e'));
        assert!(!is_valid_drive_letter('C'));
        assert!(!is_valid_drive_letter('1'));
    }
}
