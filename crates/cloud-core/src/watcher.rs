//! Real-time OS-native watcher for local synced cloud folders.
//!
//! Uses `notify::RecommendedWatcher` (`ReadDirectoryChangesW` on Windows, zero
//! polling) with a 5-second debounce and a 3-second post-sync cooldown so local
//! edits sync promptly without feedback loops or CPU waste.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::settings::Account;
use crate::snapshot::is_junk;

/// Quiet window after the last local write before triggering a targeted sync.
pub const DEBOUNCE: Duration = Duration::from_secs(5);

/// Post-sync grace period during which local filesystem events are ignored so
/// bisync's own downloads/deletes do not trigger a follow-up sync loop.
pub const COOLDOWN: Duration = Duration::from_secs(3);

/// Pure debounce, filtering, and feedback-loop suppression state.
#[derive(Default)]
pub struct DebounceState {
    pending: HashMap<String, Instant>,
    syncing: Option<String>,
    cooldown_until: HashMap<String, Instant>,
}

impl DebounceState {
    /// Updates which account is currently syncing. When an account finishes
    /// syncing, clears its pending flag and starts its post-sync cooldown.
    pub fn set_syncing(&mut self, account: Option<String>, now: Instant) {
        if let Some(prev) = self.syncing.take()
            && account.as_deref() != Some(prev.as_str())
        {
            self.pending.remove(&prev);
            self.cooldown_until.insert(prev, now + COOLDOWN);
        }
        if let Some(id) = account {
            self.pending.remove(&id);
            self.syncing = Some(id);
        }
    }

    /// Records a local filesystem change for `account` if the path is synced,
    /// non-junk, and outside syncing/cooldown windows. Returns `true` if queued.
    pub fn record_event(&mut self, account: &Account, path: &Path, now: Instant) -> bool {
        if account.awaiting_selection || account.needs_sign_in {
            return false;
        }
        if self.syncing.as_deref() == Some(account.id.as_str()) {
            return false;
        }
        if self
            .cooldown_until
            .get(&account.id)
            .is_some_and(|&until| now < until)
        {
            return false;
        }
        let Some(rel) = relative_posix(&account.local_dir, path) else {
            return false;
        };
        if rel.is_empty() || has_ignored_component(&rel) {
            return false;
        }
        let synced = account.is_synced_path(&rel) || account.keep_state(&rel).is_on();
        if !synced {
            return false;
        }
        self.pending.insert(account.id.clone(), now);
        true
    }

    /// Returns account IDs whose quiet debounce window has elapsed and removes
    /// them from the pending map.
    pub fn take_due(&mut self, now: Instant) -> Vec<String> {
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(id, last)| {
                self.syncing.as_deref() != Some(id.as_str())
                    && !self
                        .cooldown_until
                        .get(*id)
                        .is_some_and(|&until| now < until)
                    && now.saturating_duration_since(**last) >= DEBOUNCE
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &due {
            self.pending.remove(id);
        }
        due
    }
}

/// Converts `path` under `root` to a `/`-separated relative string.
fn relative_posix(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        if let std::path::Component::Normal(os) = comp {
            parts.push(os.to_string_lossy().into_owned());
        }
    }
    Some(parts.join("/"))
}

/// True when any segment of `rel` is a junk/temporary file that should never
/// trigger a sync.
fn has_ignored_component(rel: &str) -> bool {
    rel.split('/').any(|name| {
        is_junk(name)
            || name.starts_with(".rclone")
            || name.ends_with(".tmp")
            || name.ends_with(".part")
            || name.ends_with(".partial")
    })
}

/// OS-native recursive directory watcher for all active synced accounts.
pub struct LocalWatcher {
    watcher: RecommendedWatcher,
    rx: Receiver<Vec<PathBuf>>,
    watched: HashMap<String, PathBuf>,
}

impl LocalWatcher {
    /// Creates a new watcher; returns `None` if the OS refuses to create one.
    pub fn new() -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else {
                return;
            };
            // Ignore pure read/access notifications so opening a file never triggers sync.
            if matches!(event.kind, EventKind::Access(_)) || event.paths.is_empty() {
                return;
            }
            let _ = tx.send(event.paths);
        })
        .ok()?;
        Some(Self {
            watcher,
            rx,
            watched: HashMap::new(),
        })
    }

    /// Reconciles the watched directories with the current settings/accounts.
    pub fn sync_watches(&mut self, enabled: bool, accounts: &[Account]) {
        let desired: HashMap<String, PathBuf> = if enabled {
            accounts
                .iter()
                .filter(|a| !a.awaiting_selection && !a.needs_sign_in && a.local_dir.is_dir())
                .map(|a| (a.id.clone(), a.local_dir.clone()))
                .collect()
        } else {
            HashMap::new()
        };

        let to_remove: Vec<String> = self
            .watched
            .iter()
            .filter(|(id, dir)| desired.get(*id) != Some(*dir))
            .map(|(id, _)| id.clone())
            .collect();
        for id in to_remove {
            if let Some(old_dir) = self.watched.remove(&id) {
                let _ = self.watcher.unwatch(&old_dir);
            }
        }

        for (id, dir) in desired {
            if self.watched.contains_key(&id) {
                continue;
            }
            if self.watcher.watch(&dir, RecursiveMode::Recursive).is_ok() {
                self.watched.insert(id, dir);
            }
        }
    }

    /// Drains all queued changed paths without blocking.
    pub fn drain_paths(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        while let Ok(paths) = self.rx.try_recv() {
            out.extend(paths);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_account() -> Account {
        Account {
            id: "onedrive".into(),
            name: "OneDrive".into(),
            provider: "onedrive".into(),
            local_dir: PathBuf::from(r"C:\Users\me\DriveCraft\OneDrive"),
            pinned: ["Docs".to_string()].into(),
            awaiting_selection: false,
            needs_sign_in: false,
            ..Account::default()
        }
    }

    #[test]
    fn debounces_five_seconds_and_resets_on_new_write() {
        let acc = test_account();
        let mut state = DebounceState::default();
        let t0 = Instant::now();

        assert!(state.record_event(&acc, &acc.local_dir.join("Docs/report.docx"), t0));
        assert!(state.take_due(t0 + Duration::from_secs(4)).is_empty());

        // Another edit at t+3s pushes the debounce deadline to t+8s.
        assert!(state.record_event(
            &acc,
            &acc.local_dir.join("root.txt"),
            t0 + Duration::from_secs(3)
        ));
        assert!(state.take_due(t0 + Duration::from_secs(7)).is_empty());
        assert_eq!(
            state.take_due(t0 + Duration::from_secs(8)),
            vec!["onedrive".to_string()]
        );
        // Consumed: second call is empty.
        assert!(state.take_due(t0 + Duration::from_secs(9)).is_empty());
    }

    #[test]
    fn ignores_junk_temp_and_unsynced_paths() {
        let acc = test_account();
        let mut state = DebounceState::default();
        let t0 = Instant::now();

        for ignored in [
            "Docs/Thumbs.db",
            "Docs/.DS_Store",
            "Docs/~$report.docx",
            "Docs/.~lock.a.odt#",
            "Docs/file.tmp",
            "Docs/file.part",
            "Unpinned/movie.mp4",
        ] {
            assert!(
                !state.record_event(&acc, &acc.local_dir.join(ignored), t0),
                "should ignore {ignored}"
            );
        }
        assert!(state.take_due(t0 + Duration::from_secs(10)).is_empty());
    }

    #[test]
    fn suppresses_events_while_syncing_and_during_post_sync_cooldown() {
        let acc = test_account();
        let mut state = DebounceState::default();
        let t0 = Instant::now();

        state.set_syncing(Some("onedrive".into()), t0);
        assert!(!state.record_event(
            &acc,
            &acc.local_dir.join("Docs/downloaded.pdf"),
            t0 + Duration::from_secs(1)
        ));

        // Sync finishes at t+2s -> cooldown runs until t+5s.
        state.set_syncing(None, t0 + Duration::from_secs(2));
        assert!(!state.record_event(
            &acc,
            &acc.local_dir.join("Docs/downloaded.pdf"),
            t0 + Duration::from_secs(4)
        ));

        // After cooldown (t+5s), local edits are recorded again.
        assert!(state.record_event(
            &acc,
            &acc.local_dir.join("Docs/edited.pdf"),
            t0 + Duration::from_secs(5)
        ));
        assert_eq!(
            state.take_due(t0 + Duration::from_secs(10)),
            vec!["onedrive".to_string()]
        );
    }
}
