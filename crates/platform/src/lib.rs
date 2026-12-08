#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod credentials;
pub mod endpoint;
pub mod error;
pub mod fs_sec;
pub mod lock;
pub mod paths;
pub mod process;
#[cfg(all(test, target_os = "linux"))]
mod recovery_witness;
pub mod workspace;
pub mod wsl;

pub use credentials::{CredentialManager, CredentialPolicy, ENV_AUTH_TOKEN_VAR, SecretToken};
pub use endpoint::{
    read_endpoint_checked, read_shutdown_outcome, recover_endpoint_after_lock,
    remove_endpoint_if_exists, write_endpoint_atomic, write_shutdown_outcome,
};
pub use error::PlatformError;
pub use fs_sec::{
    ensure_private_dir, loosen_permissions_for_testing, read_private_file_checked,
    verify_private_dir, verify_private_file, write_private_file_atomic,
};
pub use lock::{DataDirLock, LockDiagnosticMetadata};
pub use paths::{ResolvedPaths, resolve_and_prepare_paths};
pub use process::spawn_detached_background;
pub use wsl::{
    WslEnvironmentInfo, detect_wsl_environment, windows_path_to_wsl, wsl_path_to_windows,
};
