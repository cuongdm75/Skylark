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

pub use engine::{Command, EngineHandle, Event, Notify, Prefs, Transfer, spawn};
pub use mount::{
    ActiveMount, MountSupport, available_drive_letters, check_mount_point, is_drive_letter,
    normalize_mount_point,
};
pub use providers::{
    Field, PROVIDERS, Provider, SignIn, available_providers, provider, provider_label,
    validate_oauth_credentials,
};
pub use settings::{Account, KeepState, Settings};
pub use signin::SignInStep;
pub use snapshot::{ChangeKind, FileChange};
