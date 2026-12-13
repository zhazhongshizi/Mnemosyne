use std::{
    env, fs,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

pub mod checked;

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

pub(crate) fn compute_data_dir_id(canonical_data_dir: &Path) -> String {
    let mut hasher = Sha256::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hasher.update(canonical_data_dir.as_os_str().as_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        for unit in canonical_data_dir.as_os_str().encode_wide() {
            hasher.update(unit.to_le_bytes());
        }
    }
    digest_hex(&hasher.finalize())
}

fn digest_hex(digest: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Resolves and initializes `data_dir` and the protected `runtime_dir` according to ADR-002 §3.
///
/// - If `explicit_data_dir` is `None`, uses the OS user-local application data directory.
/// - If `explicit_runtime_dir` is `Some`, uses it as a private runtime base.
/// - Otherwise:
///   - When `explicit_data_dir` is `None` on Unix, prefers `$XDG_RUNTIME_DIR/mnemosyne/<id>` if
///     `$XDG_RUNTIME_DIR` exists and passes `verify_private_dir`, falling back to `<data_dir>/runtime`.
///   - Otherwise uses `<data_dir>/runtime` as the private base.
///
/// The effective runtime directory is always the data identity's child of that base.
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

    let runtime_base = match explicit_runtime_dir {
        Some(rt) => {
            if rt.as_os_str().is_empty() {
                return Err(PlatformError::InvalidArgument(
                    "runtime_dir must not be empty".to_owned(),
                ));
            }
            rt.to_path_buf()
        }
        None => resolve_default_runtime_base(&canonical_data, explicit_data_dir.is_some()),
    };

    ensure_private_dir(&runtime_base)?;
    let runtime_dir = runtime_base.join(&data_dir_id);
    ensure_private_dir(&runtime_dir)?;
    Ok(layout(canonical_data, data_dir_id, runtime_dir))
}

/// Read-only configuration preflight must not create a missing runtime tree.
pub fn existing_explicit_paths(
    data: &Path,
    runtime_base: &Path,
) -> Result<ResolvedPaths, PlatformError> {
    let paths = observation_paths(data, runtime_base)?;
    verify_private_dir(runtime_base)?;
    verify_private_dir(&paths.runtime_dir)?;
    Ok(paths)
}

/// Compute discovery locations without creating a missing runtime tree.
pub fn observation_paths(data: &Path, runtime_base: &Path) -> Result<ResolvedPaths, PlatformError> {
    verify_private_dir(data)?;
    let canonical = fs::canonicalize(data)
        .map_err(|_| PlatformError::InvalidArgument("invalid private data root".into()))?;
    let id = compute_data_dir_id(&canonical);
    let runtime = runtime_base.join(&id);
    Ok(layout(canonical, id, runtime))
}

fn layout(canonical_data: PathBuf, data_dir_id: String, runtime_dir: PathBuf) -> ResolvedPaths {
    let lock_file = canonical_data.join("daemon.lock");
    let db_file = canonical_data.join("mnemosyne.db");
    let endpoint_file = runtime_dir.join("endpoint.json");
    let secret_file = runtime_dir.join("auth.token");
    let keyring_service = "mnemosyne-local-daemon".to_owned();
    let keyring_account = format!("instance-{data_dir_id}");

    ResolvedPaths {
        data_dir: canonical_data,
        runtime_dir,
        lock_file,
        db_file,
        endpoint_file,
        secret_file,
        data_dir_id,
        keyring_service,
        keyring_account,
    }
}

fn resolve_default_runtime_base(data_dir: &Path, has_explicit_data_dir: bool) -> PathBuf {
    #[cfg(unix)]
    if !has_explicit_data_dir && let Some(xdg) = env::var_os("XDG_RUNTIME_DIR") {
        let xdg_path = PathBuf::from(xdg);
        if !xdg_path.as_os_str().is_empty() && verify_private_dir(&xdg_path).is_ok() {
            let base = xdg_path.join("mnemosyne");
            if ensure_private_dir(&base).is_ok() {
                return base;
            }
        }
    }

    let _ = has_explicit_data_dir;
    #[cfg(not(unix))]
    let _ = verify_private_dir;

    data_dir.join("runtime")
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
