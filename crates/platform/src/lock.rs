use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::PlatformError;

/// Diagnostic metadata written inside `daemon.lock` AFTER the OS kernel exclusive lock is held.
///
/// Authority invariant (ADR-002 §1): PID and instance metadata are purely diagnostic; singleton
/// exclusion relies 100% on OS kernel file locking (`File::try_lock`: `LockFileEx` / `flock`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockDiagnosticMetadata {
    pub pid: u32,
    pub instance_id: Uuid,
    pub locked_at_unix_ms: u64,
}

/// Exclusive OS-kernel file lock guarding a single Mnemosyne data directory.
#[derive(Debug)]
pub struct DataDirLock {
    file: File,
    path: PathBuf,
}

impl DataDirLock {
    /// Attempts a non-blocking exclusive OS lock on `lock_path`.
    /// Returns `Err(PlatformError::AlreadyLocked)` immediately if another live process holds it.
    pub fn try_acquire(lock_path: &Path, instance_id: Uuid) -> Result<Self, PlatformError> {
        if let Ok(sym) = fs::symlink_metadata(lock_path)
            && sym.file_type().is_symlink()
        {
            return Err(PlatformError::SymlinkRejected(lock_path.to_path_buf()));
        }

        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let mut file = opts.open(lock_path).map_err(|e| PlatformError::Io {
            context: format!("open daemon lock file {}", lock_path.display()),
            detail: e.to_string(),
        })?;

        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(PlatformError::AlreadyLocked(lock_path.to_path_buf()));
            }
            Err(TryLockError::Error(e)) => {
                return Err(PlatformError::Io {
                    context: format!("acquire OS exclusive lock on {}", lock_path.display()),
                    detail: e.to_string(),
                });
            }
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0);

        let diag = LockDiagnosticMetadata {
            pid: std::process::id(),
            instance_id,
            locked_at_unix_ms: now_ms,
        };
        if let Ok(bytes) = serde_json::to_vec(&diag) {
            let _ = file.set_len(0);
            let _ = file.seek(SeekFrom::Start(0));
            let _ = file.write_all(&bytes);
            let _ = file.sync_data();
        }

        Ok(Self {
            file,
            path: lock_path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Non-destructively probes whether the OS exclusive lock on `lock_path` has been released,
    /// without mutating diagnostic contents. Used by `mnemosyne stop` to wait until WAL checkpoint
    /// and process exit have fully released the lock.
    pub fn is_unlocked(lock_path: &Path) -> bool {
        if !lock_path.exists() {
            return true;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(lock_path) else {
            return false;
        };
        match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                true
            }
            Err(_) => false,
        }
    }
}

impl Drop for DataDirLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}
