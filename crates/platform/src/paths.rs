use std::{
    env, fs,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::{
    error::PlatformError,
    fs_sec::{ensure_private_dir, verify_private_dir},
};

/// Canonical filesystem layout and credential identifiers for a single Mnemosyne data directory.
#[derive(Debug, Clone)]
pub struct ResolvedPaths {
    pub data_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub lock_file: PathBuf,
    pub db_file: PathBuf,
    pub endpoint_file: PathBuf,
    pub secret_file: PathBuf,
    pub data_dir_id: String,
    pub keyring_service: String,
    pub keyring_account: String,
}

fn compute_data_dir_id(canonical_data_dir: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_data_dir.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Resolves and initializes `data_dir` and the protected `runtime_dir` according to ADR-002 §3.
///
/// - If `explicit_data_dir` is `None`, uses the OS user-local application data directory.
/// - If `explicit_runtime_dir` is `Some`, strictly verifies/initializes that directory (failing closed
///   with `PermissionTooBroad` if it already exists with insecure permissions/ACL).
/// - Otherwise:
///   - When `explicit_data_dir` is `None` on Unix, prefers `$XDG_RUNTIME_DIR/mnemosyne/<id>` if
///     `$XDG_RUNTIME_DIR` exists and passes `verify_private_dir`, falling back to `<data_dir>/runtime`.
///   - Otherwise uses `<data_dir>/runtime` with owner-only `0700` / Protected User-Only DACL.
pub fn resolve_and_prepare_paths(
    explicit_data_dir: Option<&Path>,
    explicit_runtime_dir: Option<&Path>,
) -> Result<ResolvedPaths, PlatformError> {
    let raw_data_dir = match explicit_data_dir {
        Some(p) => {
            if p.as_os_str().is_empty() {
                return Err(PlatformError::InvalidArgument(
                    "data_dir must not be empty".to_owned(),
                ));
            }
            p.to_path_buf()
        }
        None => default_os_user_data_dir()?,
    };

    ensure_private_dir(&raw_data_dir)?;
    let canonical_data = fs::canonicalize(&raw_data_dir).map_err(|e| PlatformError::Io {
        context: format!("canonicalize data_dir {}", raw_data_dir.display()),
        detail: e.to_string(),
    })?;
    let data_dir_id = compute_data_dir_id(&canonical_data);

    let runtime_dir = match explicit_runtime_dir {
        Some(rt) => {
            if rt.as_os_str().is_empty() {
                return Err(PlatformError::InvalidArgument(
                    "runtime_dir must not be empty".to_owned(),
                ));
            }
            ensure_private_dir(rt)?;
            rt.to_path_buf()
        }
        None => {
            resolve_default_runtime_dir(&raw_data_dir, explicit_data_dir.is_some(), &data_dir_id)?
        }
    };

    let lock_file = raw_data_dir.join("daemon.lock");
    let db_file = raw_data_dir.join("mnemosyne.db");
    let endpoint_file = runtime_dir.join("endpoint.json");
    let secret_file = runtime_dir.join("auth.token");
    let keyring_service = "mnemosyne-local-daemon".to_owned();
    let keyring_account = format!("instance-{data_dir_id}");

    Ok(ResolvedPaths {
        data_dir: raw_data_dir,
        runtime_dir,
        lock_file,
        db_file,
        endpoint_file,
        secret_file,
        data_dir_id,
        keyring_service,
        keyring_account,
    })
}

fn resolve_default_runtime_dir(
    data_dir: &Path,
    has_explicit_data_dir: bool,
    data_dir_id: &str,
) -> Result<PathBuf, PlatformError> {
    #[cfg(unix)]
    if !has_explicit_data_dir && let Some(xdg) = env::var_os("XDG_RUNTIME_DIR") {
        let xdg_path = PathBuf::from(xdg);
        if !xdg_path.as_os_str().is_empty() && verify_private_dir(&xdg_path).is_ok() {
            let base = xdg_path.join("mnemosyne");
            if ensure_private_dir(&base).is_ok() {
                let scoped = base.join(data_dir_id);
                if ensure_private_dir(&scoped).is_ok() {
                    return Ok(scoped);
                }
            }
        }
    }

    let _ = (has_explicit_data_dir, data_dir_id, env::consts::OS);
    #[cfg(not(unix))]
    let _ = verify_private_dir;

    let fallback = data_dir.join("runtime");
    ensure_private_dir(&fallback)?;
    Ok(fallback)
}

fn default_os_user_data_dir() -> Result<PathBuf, PlatformError> {
    #[cfg(windows)]
    {
        let base = env::var_os("LOCALAPPDATA")
            .or_else(|| env::var_os("APPDATA"))
            .filter(|v| !v.is_empty())
            .ok_or_else(|| PlatformError::Io {
                context: "resolve Windows LOCALAPPDATA directory".to_owned(),
                detail: "LOCALAPPDATA and APPDATA are unset".to_owned(),
            })?;
        Ok(PathBuf::from(base).join("mnemosyne"))
    }

    #[cfg(target_os = "macos")]
    {
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| PlatformError::Io {
                context: "resolve macOS HOME directory".to_owned(),
                detail: "HOME is unset".to_owned(),
            })?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("mnemosyne"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg_data) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(xdg_data).join("mnemosyne"));
        }
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| PlatformError::Io {
                context: "resolve Unix HOME directory".to_owned(),
                detail: "XDG_DATA_HOME and HOME are unset".to_owned(),
            })?;
        Ok(PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("mnemosyne"))
    }
}
