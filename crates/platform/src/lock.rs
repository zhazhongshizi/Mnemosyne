use std::{
    fs::{self, File, TryLockError},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{error::PlatformError, fs_sec::open_private_lock};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockObservation {
    Missing,
    Busy,
    Free,
}

impl DataDirLock {
    /// Attempts a non-blocking exclusive OS lock on `lock_path`.
    /// Returns `Err(PlatformError::AlreadyLocked)` immediately if another live process holds it.
    pub fn try_acquire(lock_path: &Path, instance_id: Uuid) -> Result<Self, PlatformError> {
        let mut lock = Self::lock_exclusive(lock_path, true)?;
        // Legacy startup treats the owner record as best-effort diagnostics.
        let _ = lock.persist_identity(instance_id);
        Ok(lock)
    }

    pub(crate) fn acquire_checked(
        lock_path: &Path,
        instance_id: Uuid,
        create: bool,
        check: impl FnOnce(&File) -> Result<(), PlatformError>,
    ) -> Result<Self, PlatformError> {
        let mut lock = Self::lock_exclusive(lock_path, create)?;
        // Check the previous receipt before overwriting its matching identity.
        // A later restart must never mistake that receipt for this launch.
        check(&lock.file)?;
        lock.persist_identity(instance_id)
            .map_err(|e| PlatformError::Io {
                context: "persist checked daemon identity".into(),
                detail: e.to_string(),
            })?;
        Ok(lock)
    }

    fn lock_exclusive(lock_path: &Path, create: bool) -> Result<Self, PlatformError> {
        let file = open_private_lock(lock_path, create)?;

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

        Ok(Self {
            file,
            path: lock_path.to_path_buf(),
        })
    }

    fn persist_identity(&mut self, instance_id: Uuid) -> std::io::Result<()> {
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
        let bytes = serde_json::to_vec(&diag).map_err(std::io::Error::other)?;
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        #[cfg(test)]
        tests::fail_at(tests::Step::Write)?;
        self.file.write_all(&bytes)?;
        #[cfg(test)]
        tests::fail_at(tests::Step::Sync)?;
        self.file.sync_data()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Non-destructively probes whether the OS exclusive lock on `lock_path` has been released,
    /// without mutating diagnostic contents. Used by `mnemosyne stop` to wait until WAL checkpoint
    /// and process exit have fully released the lock.
    pub fn is_unlocked(lock_path: &Path) -> bool {
        matches!(
            Self::observe(lock_path),
            Ok(LockObservation::Missing | LockObservation::Free)
        )
    }

    /// Never create the lock file or overwrite owner diagnostics.
    pub fn observe(lock_path: &Path) -> Result<LockObservation, PlatformError> {
        if fs::symlink_metadata(lock_path)
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(LockObservation::Missing);
        }
        let file = open_private_lock(lock_path, false)?;
        let error = |e: std::io::Error| PlatformError::Io {
            context: "probe data lock".into(),
            detail: e.to_string(),
        };
        match file.try_lock() {
            Ok(()) => {
                file.unlock().map_err(error)?;
                Ok(LockObservation::Free)
            }
            Err(TryLockError::WouldBlock) => Ok(LockObservation::Busy),
            Err(TryLockError::Error(e)) => Err(error(e)),
        }
    }
}

impl Drop for DataDirLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ensure_private_dir, paths::checked, resolve_and_prepare_paths, write_private_file_atomic,
        write_shutdown_outcome,
    };
    use mnemosyne_protocol::ShutdownOutcome;
    use std::cell::Cell;

    #[derive(Clone, Copy, PartialEq)]
    pub(super) enum Step {
        Write,
        Sync,
    }
    thread_local! {
        static FAILURE: Cell<Option<Step>> = const { Cell::new(None) };
    }

    pub(super) fn fail_at(step: Step) -> std::io::Result<()> {
        if FAILURE.get() == Some(step) {
            FAILURE.set(None);
            return Err(std::io::Error::other("synthetic identity I/O failure"));
        }
        Ok(())
    }

    #[test]
    fn checked_identity_failure_stops_before_startup_and_invalidates_old_receipt() {
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!("mnem-checked-lock-{}", Uuid::new_v4()));
        ensure_private_dir(&root).unwrap();
        let _fixture = Fixture(root.clone());
        let root = fs::canonicalize(root).unwrap();
        let d = root.join("data");
        let r = root.join("runtime");
        ensure_private_dir(&d).unwrap();
        ensure_private_dir(&r).unwrap();
        let key = checked::preflight(&d, &r, None).unwrap();
        FAILURE.set(Some(Step::Sync));
        let first = checked::acquire(&d, &r, None, &key, Uuid::new_v4());
        assert!(matches!(first, Err(PlatformError::Io { .. })));
        assert!(FAILURE.get().is_none());
        assert_eq!(fs::read_dir(&r).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
        assert_eq!(
            DataDirLock::observe(&d.join("daemon.lock")).unwrap(),
            LockObservation::Free
        );

        let p = resolve_and_prepare_paths(Some(&d), Some(&r)).unwrap();
        let old = Uuid::new_v4();
        write_private_file_atomic(&p.db_file, &[42; 100]).unwrap();
        write_private_file_atomic(&p.secret_file, b"synthetic").unwrap();
        write_shutdown_outcome(
            &p,
            &ShutdownOutcome {
                data_dir_id: p.data_dir_id.clone(),
                instance_id: old,
                failures: vec![],
            },
        )
        .unwrap();
        let receipt = p.runtime_dir.join("shutdown.json");
        let original = fs::read(&receipt).unwrap();
        for step in [Step::Write, Step::Sync] {
            drop(DataDirLock::try_acquire(&p.lock_file, old).unwrap());
            let key = checked::preflight(&d, &r, Some(old)).unwrap();
            FAILURE.set(Some(step));
            let result = checked::acquire(&d, &r, Some(old), &key, Uuid::new_v4());
            assert!(FAILURE.get().is_none());
            assert!(matches!(result, Err(PlatformError::Io { .. })));
            assert_eq!(
                DataDirLock::observe(&p.lock_file).unwrap(),
                LockObservation::Free
            );
            assert_eq!(fs::read(&receipt).unwrap(), original);
            assert!(checked::preflight(&d, &r, Some(old)).is_err());
            assert_eq!(fs::read(&p.db_file).unwrap(), [42; 100]);
            assert_eq!(fs::read(&p.secret_file).unwrap(), b"synthetic");
            assert!(!p.endpoint_file.exists());
        }
        FAILURE.set(Some(Step::Sync));
        drop(DataDirLock::try_acquire(&p.lock_file, Uuid::new_v4()).unwrap());
        assert!(FAILURE.get().is_none());
    }
}
