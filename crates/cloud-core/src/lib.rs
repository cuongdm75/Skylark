//! The DriveCraft core. It controls rclone and contains all sync logic.
//! It has no UI code, so other front ends can use it too.

pub mod engine;
pub mod flatpak;
pub mod icloud;
pub mod mount;
pub mod nextcloud;
pub mod other_clients;
pub mod providers;
pub mod rclone;
pub mod settings;
pub mod signin;
pub mod snapshot;
pub mod update;
pub mod watcher;

pub use engine::{Command, EngineHandle, Event, Notify, Prefs, Transfer, spawn};
pub use mount::{
    MountInfo, WINFSP_URL, free_drive_letters, is_valid_drive_letter, is_winfsp_installed,
    sanitize_volume_name,
};
pub use providers::{
    Field, PROVIDERS, Provider, SignIn, available_providers, is_valid_oauth_credential, provider,
    provider_label,
};
pub use rclone::{RcloneEndpoint, SharedRcloneEndpoint};
pub use settings::{Account, KeepState, Settings};
pub use signin::SignInStep;
pub use snapshot::{ChangeKind, FileChange};

/// Path to the bundled rclone binary downloaded at build time, if any.
pub const BUILD_RCLONE: Option<&str> = option_env!("DRIVECRAFT_BUILD_RCLONE");

/// Pinned rclone version bundled at build time, if any.
pub const RCLONE_VERSION: Option<&str> = option_env!("DRIVECRAFT_RCLONE_VERSION");
