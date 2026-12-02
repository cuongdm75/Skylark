//! Reactive GPUI store bridging `drivecraft-core` to Skylark's UI without polling loops.
//!
//! A single `CloudStore` entity lives in GPUI global state, owns the single `EngineHandle`
//! (and its shared `rclone rcd` daemon), and drains `drivecraft_core::Event` messages only when
//! the engine fires its wakeup callback.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use drivecraft_core::{
    Account, ChangeKind, Command, EngineHandle, Event, FileChange, KeepState, MountInfo, Prefs,
    Settings, SharedRcloneEndpoint, SignInStep, Transfer,
};
use gpui::{App, AppContext as _, Context, Entity, Global, Task};

/// Maximum number of file entries added to the activity feed from a single sync report.
const MAX_FILES_PER_SYNC: usize = 200;
/// Maximum number of activity entries retained in memory.
const MAX_ACTIVITY_ENTRIES: usize = 1000;

/// Global wrapper holding the singleton [`CloudStore`] entity.
struct CloudStoreGlobal(Entity<CloudStore>);

impl Global for CloudStoreGlobal {}

/// High-level sync status for an account or the overall cloud subsystem.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CloudStatus {
    /// Engine is starting up and reading settings.
    Starting,
    /// A sync is actively running.
    Syncing {
        /// Human-readable progress text.
        text: String,
        /// Determinate fraction in `0.0..=1.0`, or `None` when indeterminate.
        fraction: Option<f32>,
    },
    /// The last sync failed with an error message.
    Error(String),
    /// Newly signed-in account waiting for initial folder selection.
    ChooseFolders,
    /// Provider invalidated credentials; user must sign in again.
    SignIn,
    /// Everything is up to date.
    UpToDate,
}

/// Classification of an entry in the cloud activity feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloudEntryKind {
    /// Sync succeeded.
    Success,
    /// Informational message.
    Info,
    /// Sync or engine error.
    Error,
    /// Individual file change reported by a sync.
    File(ChangeKind),
}

/// One row in the cloud activity feed.
#[derive(Clone, Debug)]
pub(crate) struct CloudEntry {
    /// Entry classification.
    pub(crate) kind: CloudEntryKind,
    /// Account id, or `None` for app-wide messages.
    pub(crate) account: Option<String>,
    /// Message text or file name.
    pub(crate) text: String,
    /// Relative parent folder for file entries.
    pub(crate) folder: Option<String>,
    /// Local `HH:MM` timestamp when recorded.
    pub(crate) time: String,
}

/// Lazy-loaded directory node for the selective-sync folder tree.
#[derive(Clone, Debug)]
pub(crate) enum DirNode {
    /// Directory listing is in flight.
    Loading,
    /// Child folder names loaded from rclone.
    Loaded(Vec<String>),
    /// Listing failed with an error message.
    Failed(String),
}

/// Selective-sync folder tree for one account (evicted when the Cloud page closes).
#[derive(Default)]
pub(crate) struct FolderTree {
    /// Loaded or loading nodes keyed by relative POSIX path (`""` for root).
    pub(crate) nodes: HashMap<String, DirNode>,
    /// Expanded relative POSIX paths.
    pub(crate) expanded: HashSet<String>,
}

/// Active sync progress for one account.
#[derive(Clone, Debug)]
pub(crate) struct SyncingState {
    /// Account currently syncing.
    pub(crate) account: String,
    /// Human-readable status text.
    pub(crate) text: String,
    /// Progress fraction (`0.0..=1.0`) if known.
    pub(crate) fraction: Option<f32>,
    /// Files currently transferring.
    pub(crate) current: Vec<Transfer>,
}

/// Callback invoked when cloud files change so `arke-remote` can invalidate its metadata LRU.
pub(crate) type CacheInvalidator = Arc<dyn Fn(&str, Option<&str>) + Send + Sync>;

/// Thread-safe snapshot of configured cloud accounts for background shell operations
/// (e.g. `RemoteShell::open` resolving locally synced `cloud://` files without touching the UI).
pub(crate) type SharedCloudAccounts = Arc<parking_lot::RwLock<Vec<Account>>>;

/// Reactive GPUI store for all DriveCraft cloud accounts, sync status, and activity.
pub(crate) struct CloudStore {
    engine: Option<EngineHandle>,
    _event_task: Option<Task<()>>,
    cache_invalidator: Option<CacheInvalidator>,
    shared_accounts: SharedCloudAccounts,
    /// Fatal engine startup error (e.g. missing rclone binary).
    pub(crate) fatal: Option<String>,
    /// Running rclone version and binary path once started.
    pub(crate) rclone: Option<(String, PathBuf)>,
    /// Persisted cloud settings and configured accounts.
    pub(crate) settings: Option<Settings>,
    /// Active sign-in state machine step.
    pub(crate) sign_in: SignInStep,
    /// Available cloud engine update, if any.
    pub(crate) update: Option<drivecraft_core::update::Update>,
    /// Per-account selective-sync folder trees (evicted on page close).
    pub(crate) trees: HashMap<String, FolderTree>,
    /// Per-account `(used_bytes, total_bytes)` quota.
    pub(crate) storage: HashMap<String, (u64, u64)>,
    /// Accounts whose provider does not report storage quota.
    pub(crate) no_storage: HashSet<String>,
    /// Top-level local folders detected that do not sync yet.
    pub(crate) new_folders: HashMap<String, Vec<String>>,
    /// Per-account last sync error.
    pub(crate) errors: HashMap<String, String>,
    /// Per-account last successful sync time (`HH:MM`).
    pub(crate) last_sync: HashMap<String, String>,
    /// Currently running sync, if any.
    pub(crate) syncing: Option<SyncingState>,
    /// Bounded recent activity log (newest first).
    pub(crate) activity: VecDeque<CloudEntry>,
    /// Preferred sidebar view mode per account: `true` = local folder, `false` = online `cloud://`.
    pub(crate) prefer_local: HashSet<String>,
    /// Most recent sign-in or engine error (shown in `CloudDialog` until cleared).
    pub(crate) last_sign_in_error: Option<String>,
    /// Account id most recently added by a completed sign-in.
    pub(crate) last_added_account: Option<String>,
    /// True when WinFsp is detected on Windows for `rclone mount`.
    pub(crate) winfsp_installed: bool,
    /// Active / configured virtual drive mount info per account id.
    pub(crate) mounts: BTreeMap<String, MountInfo>,
}

impl CloudStore {
    /// Starts the background `drivecraft-core` engine and registers the global [`CloudStore`].
    ///
    /// Returns the created entity. Safe to call once during app startup.
    pub(crate) fn init(cx: &mut App) -> Entity<Self> {
        if let Some(existing) = Self::global(cx) {
            return existing;
        }
        let (wake_tx, wake_rx) = flume::unbounded::<()>();
        let notify: drivecraft_core::Notify = Arc::new(move || {
            let _ = wake_tx.send(());
        });
        let bundled = drivecraft_core::BUILD_RCLONE
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let engine = drivecraft_core::spawn(notify, bundled);

        let entity = cx.new(|cx| {
            let task = cx.spawn(async move |this, cx| {
                while wake_rx.recv_async().await.is_ok() {
                    // Drain any coalesced wakeups before updating UI once.
                    while wake_rx.try_recv().is_ok() {}
                    let updated = this.update(cx, |store: &mut Self, cx| {
                        store.drain_events(cx);
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            });
            let mut store = Self {
                engine: Some(engine),
                _event_task: Some(task),
                cache_invalidator: None,
                shared_accounts: Arc::new(parking_lot::RwLock::new(Vec::new())),
                fatal: None,
                rclone: None,
                settings: None,
                sign_in: SignInStep::Idle,
                update: None,
                trees: HashMap::new(),
                storage: HashMap::new(),
                no_storage: HashSet::new(),
                new_folders: HashMap::new(),
                errors: HashMap::new(),
                last_sync: HashMap::new(),
                syncing: None,
                activity: VecDeque::new(),
                prefer_local: HashSet::new(),
                last_sign_in_error: None,
                last_added_account: None,
                winfsp_installed: drivecraft_core::is_winfsp_installed(),
                mounts: BTreeMap::new(),
            };
            // Drain any initial events emitted before the async task started.
            store.drain_events(cx);
            store
        });
        cx.set_global(CloudStoreGlobal(entity.clone()));
        entity
    }

    /// Returns the global [`CloudStore`] entity if initialized.
    pub(crate) fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<CloudStoreGlobal>().map(|g| g.0.clone())
    }

    /// Returns the shared `rclone rcd` endpoint handle for `arke-remote`.
    pub(crate) fn rclone_endpoint(&self) -> Option<SharedRcloneEndpoint> {
        self.engine.as_ref().map(EngineHandle::rclone_endpoint)
    }

    /// Returns the mounted virtual drive root path (e.g. `Z:\`) for an account, if mounted.
    pub(crate) fn mount_root(&self, id: &str) -> Option<PathBuf> {
        self.mounts
            .get(id)
            .filter(|m| m.mounted)
            .and_then(|m| m.letter)
            .map(|c| PathBuf::from(format!("{c}:\\")))
    }

    /// Updates virtual drive mount settings for an account.
    pub(crate) fn set_mount(&self, account: String, enabled: bool, letter: Option<char>) {
        self.send(Command::SetMount {
            account,
            enabled,
            letter,
        });
    }

    /// Registers a callback invoked when cloud files change so `arke-remote` can evict its cache.
    pub(crate) fn set_cache_invalidator(&mut self, invalidator: CacheInvalidator) {
        self.cache_invalidator = Some(invalidator);
    }

    /// Returns a thread-safe handle to the configured cloud accounts snapshot.
    pub(crate) fn shared_accounts(&self) -> SharedCloudAccounts {
        Arc::clone(&self.shared_accounts)
    }

    /// Sends a command to `drivecraft-core`.
    pub(crate) fn send(&self, cmd: Command) {
        if let Some(engine) = &self.engine {
            engine.send(cmd);
        }
    }

    /// Cleanly shuts down the background engine and its single `rclone rcd` daemon.
    pub(crate) fn shutdown(&mut self) {
        self._event_task = None;
        if let Some(mut engine) = self.engine.take() {
            engine.shutdown();
        }
    }

    /// Evicts cached selective-sync folder trees when the Cloud page is closed.
    pub(crate) fn evict_trees(&mut self) {
        self.trees.clear();
    }

    /// All configured cloud accounts.
    pub(crate) fn accounts(&self) -> &[Account] {
        self.settings
            .as_ref()
            .map_or(&[], |s| s.accounts.as_slice())
    }

    /// Looks up a configured account by id.
    pub(crate) fn account(&self, id: &str) -> Option<&Account> {
        self.accounts().iter().find(|a| a.id == id)
    }

    /// Returns the display name of an account, falling back to its id.
    pub(crate) fn account_name(&self, id: &str) -> String {
        self.account(id)
            .map_or_else(|| id.to_owned(), |a| a.name.clone())
    }

    /// Total number of blocked files across all configured accounts.
    pub(crate) fn blocked_files_count(&self) -> usize {
        self.accounts().iter().map(|a| a.blocked_files.len()).sum()
    }

    /// Toggles whether clicking `account_id` in the sidebar opens the local folder or `cloud://`.
    pub(crate) fn toggle_prefer_local(&mut self, account_id: &str, cx: &mut Context<Self>) {
        if !self.prefer_local.remove(account_id) {
            self.prefer_local.insert(account_id.to_owned());
        }
        cx.notify();
    }

    /// Whether `account_id` is currently toggled to prefer its local synced folder.
    pub(crate) fn prefers_local(&self, account_id: &str) -> bool {
        self.prefer_local.contains(account_id)
    }

    /// Constructs the virtual `cloud://<account-id>/<rel>` path for Arke's explorer.
    pub(crate) fn cloud_url(account_id: &str, rel_path: &str) -> PathBuf {
        let trimmed = rel_path.trim_matches('/');
        if trimmed.is_empty() {
            PathBuf::from(format!("cloud://{account_id}/"))
        } else {
            PathBuf::from(format!("cloud://{account_id}/{trimmed}"))
        }
    }

    /// Parses a `cloud://<account-id>/...` path into `(account_id, relative_posix_path)`.
    pub(crate) fn parse_cloud_path(path: &Path) -> Option<(String, String)> {
        let raw = path.to_str()?;
        let rest = raw.strip_prefix("cloud://")?;
        let (account, rel) = match rest.split_once('/') {
            Some((a, r)) => (a, r.trim_matches('/')),
            None => (rest, ""),
        };
        if account.is_empty() {
            return None;
        }
        Some((account.to_owned(), rel.replace('\\', "/")))
    }

    /// If `path` lies inside any configured account's `local_dir`, returns `(account, rel_posix)`.
    pub(crate) fn account_for_local_path(&self, path: &Path) -> Option<(&Account, String)> {
        for account in self.accounts() {
            if let Ok(rel) = path.strip_prefix(&account.local_dir) {
                let posix = rel
                    .to_string_lossy()
                    .replace('\\', "/")
                    .trim_matches('/')
                    .to_owned();
                return Some((account, posix));
            }
        }
        None
    }

    /// Resolves either a `cloud://` virtual path or a local synced path to `(account_id, rel_posix)`.
    pub(crate) fn resolve_cloud_or_local(&self, path: &Path) -> Option<(String, String)> {
        if let Some((account_id, rel)) = Self::parse_cloud_path(path) {
            if self.account(&account_id).is_some() {
                return Some((account_id, rel));
            }
            return None;
        }
        self.account_for_local_path(path)
            .map(|(a, rel)| (a.id.clone(), rel))
    }

    /// Returns the keep state of `rel_path` in `account_id`, if the account exists.
    pub(crate) fn keep_state(&self, account_id: &str, rel_path: &str) -> Option<KeepState> {
        let account = self.account(account_id)?;
        Some(account.keep_state(rel_path))
    }

    /// The root folder opened by "Open Cloud folder" in the tray menu.
    pub(crate) fn drive_folder(&self) -> Option<PathBuf> {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)?;
        let root = drivecraft_core::settings::accounts_root(&home);
        match self.accounts() {
            [] => None,
            [only] if !only.local_dir.starts_with(&root) => Some(only.local_dir.clone()),
            _ => Some(root),
        }
    }

    /// Status of one account.
    pub(crate) fn account_status(&self, id: &str) -> CloudStatus {
        if let Some(s) = self.syncing.as_ref().filter(|s| s.account == id) {
            return CloudStatus::Syncing {
                text: s.text.clone(),
                fraction: s.fraction,
            };
        }
        if self.account(id).is_some_and(|a| a.needs_sign_in) {
            return CloudStatus::SignIn;
        }
        if let Some(err) = self.errors.get(id) {
            return CloudStatus::Error(err.clone());
        }
        if self.account(id).is_some_and(|a| a.awaiting_selection) {
            return CloudStatus::ChooseFolders;
        }
        CloudStatus::UpToDate
    }

    /// Overall status across all accounts (syncing > sign-in > error > choose folders > up to date).
    pub(crate) fn overall_status(&self) -> CloudStatus {
        if self.settings.is_none() {
            return CloudStatus::Starting;
        }
        let all: Vec<CloudStatus> = self
            .accounts()
            .iter()
            .map(|a| self.account_status(&a.id))
            .collect();
        all.iter()
            .find(|s| matches!(s, CloudStatus::Syncing { .. }))
            .or_else(|| all.iter().find(|s| matches!(s, CloudStatus::SignIn)))
            .or_else(|| all.iter().find(|s| matches!(s, CloudStatus::Error(_))))
            .or_else(|| all.iter().find(|s| matches!(s, CloudStatus::ChooseFolders)))
            .cloned()
            .unwrap_or(CloudStatus::UpToDate)
    }

    /// Updates global cloud preferences via `Command::UpdatePrefs`.
    pub(crate) fn update_prefs(&self, mutate: impl FnOnce(&mut Prefs)) {
        let Some(settings) = &self.settings else {
            return;
        };
        let mut prefs = Prefs::from_settings(settings);
        mutate(&mut prefs);
        self.send(Command::UpdatePrefs(prefs));
    }

    /// Requests a lazy directory listing for selective sync if not already loaded/loading.
    pub(crate) fn ensure_dir_loaded(&mut self, account_id: &str, path: &str, cx: &mut Context<Self>) {
        let tree = self.trees.entry(account_id.to_owned()).or_default();
        if tree.nodes.contains_key(path) {
            return;
        }
        tree.nodes.insert(path.to_owned(), DirNode::Loading);
        self.send(Command::ListDir {
            account: account_id.to_owned(),
            path: path.to_owned(),
        });
        cx.notify();
    }

    /// Expands or collapses a folder in the selective-sync tree.
    pub(crate) fn toggle_tree_expand(
        &mut self,
        account_id: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        let tree = self.trees.entry(account_id.to_owned()).or_default();
        if !tree.expanded.remove(path) {
            tree.expanded.insert(path.to_owned());
            if !tree.nodes.contains_key(path) {
                tree.nodes.insert(path.to_owned(), DirNode::Loading);
                self.send(Command::ListDir {
                    account: account_id.to_owned(),
                    path: path.to_owned(),
                });
            }
        }
        cx.notify();
    }

    /// Clears cached tree nodes for `account_id` so the next render reloads from rclone.
    pub(crate) fn reload_tree(&mut self, account_id: &str, cx: &mut Context<Self>) {
        self.trees.remove(account_id);
        cx.notify();
    }

    /// Dismisses the available cloud update banner.
    pub(crate) fn dismiss_update(&mut self, cx: &mut Context<Self>) {
        self.update = None;
        cx.notify();
    }

    /// Clears the last sign-in error displayed in `CloudDialog`.
    pub(crate) fn clear_sign_in_error(&mut self) {
        self.last_sign_in_error = None;
    }

    /// Consumes the most recently added account id (used by `CloudDialog` to open its Folders tab).
    pub(crate) fn take_last_added_account(&mut self) -> Option<String> {
        self.last_added_account.take()
    }

    /// Drains all pending events from `drivecraft-core` and notifies GPUI once.
    fn drain_events(&mut self, cx: &mut Context<Self>) {
        let mut events = Vec::new();
        if let Some(engine) = &self.engine {
            while let Ok(ev) = engine.rx.try_recv() {
                events.push(ev);
            }
        }
        if events.is_empty() {
            return;
        }
        for ev in events {
            self.handle_event(ev);
        }
        cx.notify();
    }

    fn handle_event(&mut self, ev: Event) {
        match ev {
            Event::Started {
                rclone_version,
                rclone_path,
            } => {
                self.rclone = Some((rclone_version, rclone_path));
            }
            Event::Fatal(err) => {
                self.fatal = Some(err);
            }
            Event::Settings(s) => {
                let had_settings = self.settings.is_some();
                let old_ids: HashSet<String> =
                    self.accounts().iter().map(|a| a.id.clone()).collect();
                if had_settings
                    && let Some(added) = s.accounts.iter().find(|a| !old_ids.contains(&a.id))
                {
                    self.last_added_account = Some(added.id.clone());
                }
                let ids: HashSet<String> = s.accounts.iter().map(|a| a.id.clone()).collect();
                self.trees.retain(|k, _| ids.contains(k));
                self.storage.retain(|k, _| ids.contains(k));
                self.no_storage.retain(|k| ids.contains(k));
                self.new_folders.retain(|k, _| ids.contains(k));
                self.errors.retain(|k, _| ids.contains(k));
                self.prefer_local.retain(|k| ids.contains(k));
                *self.shared_accounts.write() = s.accounts.clone();
                self.settings = Some(s);
            }
            Event::SignIn(step) => {
                if !step.is_idle() {
                    self.last_sign_in_error = None;
                }
                if let SignInStep::Browser { url: Some(url), .. } = &step {
                    open_web_url(url);
                }
                self.sign_in = step;
            }
            Event::Dir {
                account,
                path,
                result,
            } => {
                let node = match result {
                    Ok(children) => DirNode::Loaded(children),
                    Err(err) => DirNode::Failed(err),
                };
                self.trees
                    .entry(account)
                    .or_default()
                    .nodes
                    .insert(path, node);
            }
            Event::About {
                account,
                used,
                total,
            } => match used.zip(total) {
                Some(pair) => {
                    self.no_storage.remove(&account);
                    self.storage.insert(account, pair);
                }
                None => {
                    self.storage.remove(&account);
                    self.no_storage.insert(account);
                }
            },
            Event::SyncProgress {
                account,
                text,
                fraction,
                current,
            } => {
                self.syncing = Some(SyncingState {
                    account,
                    text,
                    fraction,
                    current,
                });
            }
            Event::SyncFinished {
                account,
                ok,
                message,
            } => {
                if self.syncing.as_ref().is_some_and(|s| s.account == account) {
                    self.syncing = None;
                }
                if let Some(inv) = &self.cache_invalidator {
                    inv(&account, None);
                }
                if ok {
                    self.errors.remove(&account);
                    self.last_sync.insert(account.clone(), now_hhmm());
                    self.push_entry(CloudEntryKind::Success, Some(account), message, None);
                } else {
                    self.errors.insert(account.clone(), message.clone());
                    self.push_entry(CloudEntryKind::Error, Some(account), message, None);
                }
            }
            Event::FilesChanged { account, changes } => {
                if let Some(inv) = &self.cache_invalidator {
                    inv(&account, None);
                }
                self.add_files(&account, changes);
            }
            Event::NewLocalFolders { account, names } => {
                self.new_folders.insert(account, names);
            }
            Event::Log { account, text } => {
                self.push_entry(CloudEntryKind::Info, account, text, None);
            }
            Event::UpdateAvailable(update) => {
                self.update = Some(update);
            }
            Event::Error { account, text } => {
                self.last_sign_in_error = Some(text.clone());
                self.push_entry(CloudEntryKind::Error, account, text, None);
            }
            Event::MountStatus {
                winfsp_installed,
                mounts,
            } => {
                self.winfsp_installed = winfsp_installed;
                self.mounts = mounts;
            }
        }
    }

    fn push_entry(
        &mut self,
        kind: CloudEntryKind,
        account: Option<String>,
        text: String,
        folder: Option<String>,
    ) {
        let time = now_hhmm();
        if let Some(last) = self.activity.front_mut()
            && last.kind == kind
            && last.account == account
            && last.text == text
            && last.folder == folder
        {
            last.time = time;
            return;
        }
        self.activity.push_front(CloudEntry {
            kind,
            account,
            text,
            folder,
            time,
        });
        self.activity.truncate(MAX_ACTIVITY_ENTRIES);
    }

    fn add_files(&mut self, account: &str, changes: Vec<FileChange>) {
        let extra = changes.len().saturating_sub(MAX_FILES_PER_SYNC);
        if extra > 0 {
            self.push_entry(
                CloudEntryKind::Info,
                Some(account.to_owned()),
                format!("{extra} more files changed."),
                None,
            );
        }
        for change in changes.into_iter().take(MAX_FILES_PER_SYNC).rev() {
            let (folder, name) = match change.path.rsplit_once('/') {
                Some((folder, name)) => (folder.to_owned(), name.to_owned()),
                None => (String::new(), change.path),
            };
            self.push_entry(
                CloudEntryKind::File(change.kind),
                Some(account.to_owned()),
                name,
                Some(folder),
            );
        }
    }
}

/// Resolves `cloud://<account_id>/<rel_path>` to its local synced file on disk if the account
/// keeps that path synced and the file already exists locally.
///
/// Rejects unsafe relative paths (`..`, leading `/`, drive letters, backslashes, NUL).
pub(crate) fn resolve_synced_local_file(
    accounts: &[Account],
    account_id: &str,
    rel_path: &str,
) -> Option<PathBuf> {
    let rel = rel_path.trim_matches('/');
    if rel.is_empty() || !drivecraft_core::settings::is_safe_relative(rel) {
        return None;
    }
    let account = accounts.iter().find(|a| a.id == account_id)?;
    if account.awaiting_selection || !account.is_synced_path(rel) {
        return None;
    }
    let mut local = account.local_dir.clone();
    for seg in rel.split('/') {
        local.push(seg);
    }
    local.is_file().then_some(local)
}

/// Returns the web portal URL for a cloud provider id (for "Open in browser").
pub(crate) fn provider_web_url(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "onedrive" => Some("https://onedrive.live.com/"),
        "drive" => Some("https://drive.google.com/"),
        "dropbox" => Some("https://www.dropbox.com/home"),
        "box" => Some("https://app.box.com/"),
        "pcloud" => Some("https://my.pcloud.com/"),
        "protondrive" => Some("https://drive.proton.me/"),
        "iclouddrive" => Some("https://www.icloud.com/iclouddrive/"),
        "mega" => Some("https://mega.nz/fm"),
        "kdrive" => Some("https://kdrive.infomaniak.com/"),
        _ => None,
    }
}

/// True only for a web URL that is safe to hand to the OS URL launcher:
/// `https://` with a non-empty host, or `http://localhost` / `http://127.0.0.1`
/// (with optional port/path), and no whitespace or control characters.
pub(crate) fn is_safe_web_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        return !rest.is_empty();
    }
    for prefix in ["http://localhost", "http://127.0.0.1"] {
        if let Some(rest) = url.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with('/') || rest.starts_with(':'))
        {
            return true;
        }
    }
    false
}

/// Opens a validated web URL in the default browser.
///
/// Silently refuses unsafe schemes (`file://`, `javascript:`, `cmd:`, etc.).
pub(crate) fn open_web_url(url: &str) {
    if !is_safe_web_url(url) {
        log::warn!("refused to open unsafe web URL");
        return;
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(url).spawn();
}

/// Formats a byte count into a short human-readable string (`12.4 GB`).
pub(crate) fn format_cloud_bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Formats the current UTC `HH:MM` timestamp without pulling in extra timezone tables.
fn now_hhmm() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let minutes_today = (secs / 60) % (24 * 60);
    let hours = minutes_today / 60;
    let mins = minutes_today % 60;
    format!("{hours:02}:{mins:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_web_url_allows_https_and_loopback_http() {
        assert!(is_safe_web_url("https://cloud.example.com/login/v2"));
        assert!(is_safe_web_url("https://onedrive.live.com/"));
        assert!(is_safe_web_url("https://console.cloud.google.com/apis/credentials"));
        assert!(is_safe_web_url("http://localhost:53682/auth"));
        assert!(is_safe_web_url("http://127.0.0.1:8080/callback"));
        assert!(is_safe_web_url("http://localhost"));
    }

    #[test]
    fn safe_web_url_rejects_unsafe_schemes_and_injection() {
        assert!(!is_safe_web_url(""));
        assert!(!is_safe_web_url("https://"));
        assert!(!is_safe_web_url("http://example.com/phish"));
        assert!(!is_safe_web_url("http://localhost.evil.com/auth"));
        assert!(!is_safe_web_url("http://127.0.0.1.evil.com/auth"));
        assert!(!is_safe_web_url("file:///C:/Windows/System32/calc.exe"));
        assert!(!is_safe_web_url("javascript:alert(1)"));
        assert!(!is_safe_web_url("https://example.com/a b"));
        assert!(!is_safe_web_url("https://example.com/\ncmd"));
        assert!(!is_safe_web_url("ms-msdt:/id"));
    }

    #[test]
    fn parse_cloud_path_extracts_account_and_relative_path() {
        assert_eq!(
            CloudStore::parse_cloud_path(Path::new("cloud://onedrive/")),
            Some(("onedrive".to_owned(), String::new()))
        );
        assert_eq!(
            CloudStore::parse_cloud_path(Path::new("cloud://gdrive-2/Docs/Report.pdf")),
            Some(("gdrive-2".to_owned(), "Docs/Report.pdf".to_owned()))
        );
        assert_eq!(CloudStore::parse_cloud_path(Path::new("cloud:///")), None);
        assert_eq!(CloudStore::parse_cloud_path(Path::new(r"C:\Users\me")), None);
    }

    #[test]
    fn resolve_synced_local_file_fast_path_and_safety() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("Docs");
        std::fs::create_dir_all(&docs).unwrap();
        let report = docs.join("report.txt");
        std::fs::write(&report, b"ok").unwrap();
        let root_file = dir.path().join("budget.xlsx");
        std::fs::write(&root_file, b"root").unwrap();

        let mut account = Account {
            id: "onedrive".to_owned(),
            provider: "onedrive".to_owned(),
            name: "OneDrive".to_owned(),
            local_dir: dir.path().to_path_buf(),
            pinned: std::collections::BTreeSet::from(["Docs".to_owned()]),
            pending_pin: std::collections::BTreeSet::new(),
            pending_unpin: std::collections::BTreeSet::new(),
            local_only: std::collections::BTreeSet::new(),
            blocked_files: std::collections::BTreeSet::new(),
            skipped_files: std::collections::BTreeSet::new(),
            needs_resync: false,
            awaiting_selection: false,
            needs_sign_in: false,
            mount_enabled: true,
            mount_letter: None,
        };

        assert_eq!(
            resolve_synced_local_file(std::slice::from_ref(&account), "onedrive", "/Docs/report.txt"),
            Some(report)
        );
        // Root-level synced files fast-path locally too.
        assert_eq!(
            resolve_synced_local_file(std::slice::from_ref(&account), "onedrive", "/budget.xlsx"),
            Some(root_file)
        );
        // Unsynced path returns None -> falls back to online-only fetch.
        assert_eq!(
            resolve_synced_local_file(std::slice::from_ref(&account), "onedrive", "Other/file.txt"),
            None
        );
        // Traversal rejected.
        assert_eq!(
            resolve_synced_local_file(std::slice::from_ref(&account), "onedrive", "../secret.txt"),
            None
        );
        // While awaiting_selection, never fast-path locally.
        account.awaiting_selection = true;
        assert_eq!(
            resolve_synced_local_file(&[account], "onedrive", "Docs/report.txt"),
            None
        );
    }
}
