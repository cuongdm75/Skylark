//! Virtual filesystem mounting via rclone (`mount/mount`, `mount/unmount`,
//! `mount/listmounts`, `mount/types`) and platform driver detection (WinFsp on
//! Windows, FUSE/macFUSE on Unix).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::rclone::Rclone;
use crate::settings::{Settings, accounts_root, resolve};

/// Whether this machine can mount cloud accounts as local drives/folders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MountSupport {
    pub available: bool,
    /// Name of the detected driver, e.g. `"WinFsp"` or `"FUSE"`.
    pub driver: Option<String>,
    /// Driver installation directory, if detected (e.g. `C:\Program Files (x86)\WinFsp\`).
    pub install_dir: Option<PathBuf>,
    /// Human-readable reason when `available` is false.
    pub reason: Option<String>,
}

/// An active rclone mount reported by `mount/listmounts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveMount {
    pub fs: String,
    pub mount_point: String,
}

/// Detects whether mounting is available on this machine using both rclone's
/// `mount/types` endpoint and platform driver checks (WinFsp on Windows).
pub fn detect_support(rc: &Rclone) -> MountSupport {
    let types = rclone_mount_types(rc);
    if types.is_empty() {
        return MountSupport {
            available: false,
            driver: None,
            install_dir: None,
            reason: Some("The bundled rclone binary does not support mounting.".into()),
        };
    }

    #[cfg(windows)]
    {
        detect_winfsp()
    }

    #[cfg(target_os = "macos")]
    {
        let candidates = [
            PathBuf::from("/Library/Filesystems/macfuse.fs"),
            PathBuf::from("/Library/Filesystems/fuse-t.fs"),
        ];
        if let Some(dir) = candidates.into_iter().find(|p| p.exists()) {
            let driver = if dir.to_string_lossy().contains("fuse-t") {
                "FUSE-T"
            } else {
                "macFUSE"
            };
            MountSupport {
                available: true,
                driver: Some(driver.into()),
                install_dir: Some(dir),
                reason: None,
            }
        } else {
            MountSupport {
                available: false,
                driver: None,
                install_dir: None,
                reason: Some(
                    "macFUSE or FUSE-T is not installed. Install macFUSE to mount cloud drives."
                        .into(),
                ),
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if Path::new("/dev/fuse").exists() {
            MountSupport {
                available: true,
                driver: Some("FUSE".into()),
                install_dir: None,
                reason: None,
            }
        } else {
            MountSupport {
                available: false,
                driver: None,
                install_dir: None,
                reason: Some(
                    "FUSE (/dev/fuse) is not available on this system. Install fuse3 to mount cloud drives."
                        .into(),
                ),
            }
        }
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        MountSupport {
            available: false,
            driver: None,
            install_dir: None,
            reason: Some("Mounting is not supported on this platform.".into()),
        }
    }
}

/// Queries rclone's `mount/types` RC endpoint.
fn rclone_mount_types(rc: &Rclone) -> Vec<String> {
    let Ok(v) = rc.call("mount/types", json!({})) else {
        return Vec::new();
    };
    v["mountTypes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Detects WinFsp on Windows.
///
/// Checks `HKLM\SOFTWARE\WOW6432Node\WinFsp` first, then `HKLM\SOFTWARE\WinFsp`
/// (WinFsp 2025 writes only to `WOW6432Node` on 64-bit Windows), and verifies
/// the WinFsp DLL in `<InstallDir>\bin` or `<SxsDir>\bin`. Does NOT require a
/// plain `WinFsp` service name (SxS installs use versioned service names).
#[cfg(windows)]
pub fn detect_winfsp() -> MountSupport {
    let mut candidates: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for subkey in [r"SOFTWARE\WOW6432Node\WinFsp", r"SOFTWARE\WinFsp"] {
        if let Ok(key) = windows_registry::LOCAL_MACHINE.open(subkey) {
            let install_dir = key
                .get_string("InstallDir")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from);
            let sxs_dir = key
                .get_string("SxsDir")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from);
            if let Some(dir) = install_dir {
                candidates.push((dir, sxs_dir));
            } else if let Some(sxs) = sxs_dir {
                candidates.push((sxs.clone(), Some(sxs)));
            }
        }
    }
    // Fallback to standard install locations if registry access was unavailable.
    for fallback in [r"C:\Program Files (x86)\WinFsp", r"C:\Program Files\WinFsp"] {
        let p = PathBuf::from(fallback);
        if p.is_dir() && !candidates.iter().any(|(d, _)| d == &p) {
            candidates.push((p, None));
        }
    }

    for (install_dir, sxs_dir) in candidates {
        if has_winfsp_dll(&install_dir, sxs_dir.as_deref()) {
            return MountSupport {
                available: true,
                driver: Some("WinFsp".into()),
                install_dir: Some(install_dir),
                reason: None,
            };
        }
    }

    MountSupport {
        available: false,
        driver: None,
        install_dir: None,
        reason: Some(
            "WinFsp is not installed. Install WinFsp (https://winfsp.dev) to mount cloud drives on Windows."
                .into(),
        ),
    }
}

#[cfg(windows)]
fn has_winfsp_dll(install_dir: &Path, sxs_dir: Option<&Path>) -> bool {
    let dll_names: &[&str] = if cfg!(target_arch = "aarch64") {
        &["winfsp-a64.dll", "winfsp-x64.dll"]
    } else if cfg!(target_arch = "x86") {
        &["winfsp-x86.dll"]
    } else {
        &["winfsp-x64.dll"]
    };
    let mut dirs = vec![install_dir.join("bin")];
    if let Some(sxs) = sxs_dir {
        dirs.push(sxs.join("bin"));
    }
    dirs.iter()
        .any(|bin| dll_names.iter().any(|dll| bin.join(dll).is_file()))
}

/// Unused Windows drive letters (`"Z:"` down to `"D:"`). Empty on non-Windows.
pub fn available_drive_letters() -> Vec<String> {
    #[cfg(windows)]
    {
        ('D'..='Z')
            .rev()
            .filter_map(|ch| {
                let root = format!("{ch}:\\");
                (!Path::new(&root).exists()).then(|| format!("{ch}:"))
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// True when `target` is a Windows drive letter such as `"Z:"`, `"z:\\"`, or `"Z:/"`.
pub fn is_drive_letter(target: &str) -> bool {
    let s = target.trim();
    let b = s.as_bytes();
    (b.len() == 2 || (b.len() == 3 && matches!(b[2], b'\\' | b'/')))
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
}

/// Normalizes a mount point string:
/// - `"*"` stays `"*"`
/// - Drive letters become uppercase `"X:"`
/// - Folder paths have trailing `/` or `\` trimmed (except root paths).
pub fn normalize_mount_point(target: &str) -> String {
    let s = target.trim();
    if s == "*" {
        return "*".into();
    }
    if is_drive_letter(s) {
        let ch = s.as_bytes()[0].to_ascii_uppercase() as char;
        return format!("{ch}:");
    }
    let trimmed = s.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || is_drive_letter(trimmed) {
        s.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Validates a mount target (`"*"`, a Windows drive letter like `"Z:"`, or a
/// physical local folder path).
///
/// `other_dirs` should include all account `local_dir` paths (including the
/// account being mounted, since mounting onto a synced local folder would cause
/// bisync recursion). `other_mounts` should include all other accounts'
/// configured or active mount points.
pub fn check_mount_point(
    target: &str,
    other_dirs: &[PathBuf],
    other_mounts: &[String],
) -> std::result::Result<(), String> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    check_mount_point_with(target, &home, other_dirs, other_mounts, false)
}

/// Like `check_mount_point`, with `already_mounted_here` set to `true` when
/// re-validating the exact mount point currently held by the same account.
pub(crate) fn check_mount_point_with(
    target: &str,
    home: &Path,
    other_dirs: &[PathBuf],
    other_mounts: &[String],
    already_mounted_here: bool,
) -> std::result::Result<(), String> {
    let norm = normalize_mount_point(target);
    if norm.is_empty() {
        return Err("Select a drive letter or a local folder for the mount.".into());
    }

    if norm == "*" {
        if cfg!(windows) {
            if !already_mounted_here && available_drive_letters().is_empty() {
                return Err("No unused drive letters are available on this computer.".into());
            }
            return Ok(());
        }
        return Err("Automatic drive letters are only supported on Windows.".into());
    }

    if is_drive_letter(&norm) {
        if !cfg!(windows) {
            return Err("Drive letters are only supported on Windows.".into());
        }
        let letter = norm.as_bytes()[0].to_ascii_uppercase() as char;
        if matches!(letter, 'A' | 'B' | 'C') {
            return Err(format!("Drive {norm} is reserved by Windows. Choose D: through Z:."));
        }
        if other_mounts
            .iter()
            .any(|m| normalize_mount_point(m).eq_ignore_ascii_case(&norm))
        {
            return Err(format!("Another account already uses drive {norm}."));
        }
        if !already_mounted_here && Path::new(&format!("{norm}\\")).exists() {
            return Err(format!(
                "Drive {norm} is already in use. Choose an unused drive letter."
            ));
        }
        return Ok(());
    }

    let path = Path::new(&norm);
    if !path.is_absolute() {
        return Err("Select a full folder path or a drive letter (for example Z:).".into());
    }
    let real = resolve(path);
    let real_home = resolve(home);
    if real.parent().is_none() || real == real_home {
        return Err(format!(
            "Select a subfolder for the mount, not {}.",
            path.display()
        ));
    }
    if real == resolve(&accounts_root(home)) {
        return Err(format!(
            "{} holds the account folders. Select a subfolder inside it or another folder.",
            path.display()
        ));
    }
    if real.starts_with(resolve(&Settings::dir())) {
        return Err("Select a folder outside the DriveCraft settings folder.".into());
    }
    for dir in other_dirs {
        let other_real = resolve(dir);
        if real.starts_with(&other_real) || other_real.starts_with(&real) {
            return Err(format!(
                "{} overlaps with synced folder {}. Choose a separate folder for mounting.",
                path.display(),
                dir.display()
            ));
        }
    }
    for other in other_mounts {
        let o_norm = normalize_mount_point(other);
        if o_norm.is_empty() || o_norm == "*" || is_drive_letter(&o_norm) {
            continue;
        }
        let other_real = resolve(Path::new(&o_norm));
        if real.starts_with(&other_real) || other_real.starts_with(&real) {
            return Err(format!(
                "Another account already mounts at {}. Choose a different folder.",
                o_norm
            ));
        }
    }

    let Some(parent) = path.parent() else {
        return Err(format!("{} has no parent folder.", path.display()));
    };
    if !parent.is_dir() {
        return Err(format!(
            "The parent folder {} does not exist.",
            parent.display()
        ));
    }

    if !already_mounted_here {
        match fs::symlink_metadata(path) {
            Err(_) => {
                // Non-existent leaf under an existing parent: ideal for WinFsp,
                // and on Unix we can create it before mounting.
            }
            Ok(meta) => {
                if !meta.is_dir() || meta.file_type().is_symlink() {
                    return Err(format!(
                        "{} already exists and is not an empty folder.",
                        path.display()
                    ));
                }
                let is_empty = fs::read_dir(path)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false);
                if !is_empty {
                    return Err(format!(
                        "{} is not empty. Choose an empty folder or a new folder name.",
                        path.display()
                    ));
                }
            }
        }
    }

    Ok(())
}

/// Mounts `remote_fs` (e.g. `"onedrive:"`) at `target` via rclone `mount/mount`.
/// Returns the actual mounted path (resolving `"*"` to a concrete drive letter).
pub fn mount(
    rc: &Rclone,
    remote_fs: &str,
    target: &str,
    volume_name: &str,
    vfs_cache_mode: &str,
) -> Result<String> {
    let norm = normalize_mount_point(target);
    let actual = if norm == "*" {
        available_drive_letters()
            .into_iter()
            .next()
            .context("No unused drive letters are available on this computer.")?
    } else {
        norm
    };

    let mut removed_empty_dir = false;
    let mut created_dir = false;

    if !is_drive_letter(&actual) {
        let path = Path::new(&actual);
        if cfg!(windows) {
            // WinFsp requires the directory mountpoint NOT to exist before mount.
            // If the user selected an existing *empty* directory, remove it right
            // before mounting and restore it if mount/mount fails.
            if let Ok(meta) = fs::symlink_metadata(path) {
                if !meta.is_dir() || meta.file_type().is_symlink() {
                    bail!("{} already exists and is not an empty folder.", path.display());
                }
                let is_empty = fs::read_dir(path)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false);
                if !is_empty {
                    bail!(
                        "{} is not empty. Choose an empty folder or a new folder name.",
                        path.display()
                    );
                }
                fs::remove_dir(path).with_context(|| {
                    format!(
                        "Cannot prepare empty mount folder {} for WinFsp",
                        path.display()
                    )
                })?;
                removed_empty_dir = true;
            }
        } else if !path.exists() {
            fs::create_dir(path)
                .with_context(|| format!("Cannot create mount folder {}", path.display()))?;
            created_dir = true;
        }
    }

    let cache_mode = if vfs_cache_mode.trim().is_empty() {
        "writes"
    } else {
        vfs_cache_mode.trim()
    };

    let mut params = json!({
        "fs": remote_fs,
        "mountPoint": actual,
        "vfs_cache_mode": cache_mode,
    });
    if !volume_name.trim().is_empty() {
        params["volname"] = json!(volume_name.trim());
    }

    let result = rc.call("mount/mount", params);
    match result {
        Ok(v) => {
            let mounted = v["mountPoint"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(normalize_mount_point)
                .unwrap_or(actual);
            Ok(mounted)
        }
        Err(e) => {
            if removed_empty_dir {
                let _ = fs::create_dir(&actual);
            } else if created_dir {
                let _ = fs::remove_dir(&actual);
            }
            Err(e)
        }
    }
}

/// Unmounts an active mount point via rclone `mount/unmount`.
pub fn unmount(rc: &Rclone, mount_point: &str) -> Result<()> {
    rc.call("mount/unmount", json!({ "mountPoint": mount_point }))?;
    Ok(())
}

/// Lists active mounts via rclone `mount/listmounts`.
pub fn list_mounts(rc: &Rclone) -> Result<Vec<ActiveMount>> {
    let v = rc.call("mount/listmounts", json!({}))?;
    let mounts = v["mountPoints"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let mount_point = m["MountPoint"].as_str()?.to_string();
                    let fs = m["Fs"].as_str().unwrap_or_default().to_string();
                    Some(ActiveMount { fs, mount_point })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(mounts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_and_detect_drive_letters() {
        assert!(is_drive_letter("Z:"));
        assert!(is_drive_letter("z:\\"));
        assert!(is_drive_letter("d:/"));
        assert!(!is_drive_letter(""));
        assert!(!is_drive_letter("Z:\\folder"));
        assert!(!is_drive_letter("*"));

        assert_eq!(normalize_mount_point(" z:\\ "), "Z:");
        assert_eq!(normalize_mount_point(" * "), "*");
        assert_eq!(normalize_mount_point(r"D:\Cloud\OneDrive\"), r"D:\Cloud\OneDrive");
        assert_eq!(normalize_mount_point("/mnt/cloud/"), "/mnt/cloud");
    }

    #[test]
    fn check_mount_point_rejects_overlap_and_non_empty_dirs() {
        let base = std::env::temp_dir().join("drivecraft-mount-check-test");
        let _ = fs::remove_dir_all(&base);
        let home = base.join("home");
        let parent = base.join("mounts");
        let empty = parent.join("empty");
        let nonempty = parent.join("nonempty");
        let synced = home.join("DriveCraft/OneDrive");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(&nonempty).unwrap();
        fs::create_dir_all(&synced).unwrap();
        fs::write(nonempty.join("file.txt"), "hi").unwrap();

        let dirs = [synced.clone()];
        let other_mounts = vec![parent.join("taken").display().to_string()];

        // Non-existent leaf under existing parent is valid.
        let fresh = parent.join("OneDrive");
        assert!(check_mount_point_with(&fresh.display().to_string(), &home, &dirs, &other_mounts, false).is_ok());

        // Existing empty directory under existing parent is valid.
        assert!(check_mount_point_with(&empty.display().to_string(), &home, &dirs, &other_mounts, false).is_ok());

        // Non-empty directory is rejected.
        assert!(check_mount_point_with(&nonempty.display().to_string(), &home, &dirs, &other_mounts, false).is_err());

        // Overlapping synced local_dir is rejected.
        assert!(check_mount_point_with(&synced.display().to_string(), &home, &dirs, &other_mounts, false).is_err());
        assert!(check_mount_point_with(&synced.join("Sub").display().to_string(), &home, &dirs, &other_mounts, false).is_err());

        // Overlapping another mount is rejected.
        assert!(check_mount_point_with(&parent.join("taken").display().to_string(), &home, &dirs, &other_mounts, false).is_err());

        // Missing parent is rejected.
        let missing_parent = base.join("nope/OneDrive");
        assert!(check_mount_point_with(&missing_parent.display().to_string(), &home, &dirs, &other_mounts, false).is_err());

        // Home directory itself is rejected.
        assert!(check_mount_point_with(&home.display().to_string(), &home, &dirs, &other_mounts, false).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn check_mount_point_drive_letter_rules_on_windows() {
        let home = std::env::temp_dir().join("drivecraft-mount-win-test");
        assert!(check_mount_point_with("C:", &home, &[], &[], false).is_err());
        assert!(check_mount_point_with("a:", &home, &[], &[], false).is_err());
        let letters = available_drive_letters();
        assert!(!letters.is_empty(), "at least one drive letter should be free");
        let free = &letters[0];
        assert!(check_mount_point_with(free, &home, &[], &[], false).is_ok());
        assert!(
            check_mount_point_with(free, &home, &[], std::slice::from_ref(free), false).is_err(),
            "already claimed by another account"
        );
        assert!(check_mount_point_with("*", &home, &[], &[], false).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn detect_winfsp_runs_without_panicking() {
        let support = detect_winfsp();
        if support.available {
            assert_eq!(support.driver.as_deref(), Some("WinFsp"));
            assert!(support.install_dir.is_some());
            assert!(support.reason.is_none());
        } else {
            assert!(support.reason.is_some());
        }
    }
}
