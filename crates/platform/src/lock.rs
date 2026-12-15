use std::{
    fs::{self, File, TryLockError},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    error::PlatformError,
    fs_sec::{
        daily::{
            ExistingLockOpenError, open_existing_readonly_lock_handle,
            verify_handle_matches_path_key,
        },
        open_private_lock,
    },
};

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

pub struct ResumeLock(DataDirLock, String);
impl ResumeLock {
    pub fn acquire(path: &Path, key: &str, previous: Uuid) -> Result<Self, ExistingLockError> {
        let mut file = open_private_lock(path, false).map_err(|_| ExistingLockError::Unsafe)?;
        crate::fs_sec::verify_single_link(&file, path).map_err(|_| ExistingLockError::Unsafe)?;
        file.try_lock().map_err(|_| ExistingLockError::Busy)?;
        if !verify_handle_matches_path_key(&file, path, key)
            || read_diagnostic_handle(&mut file, path, key)?.instance_id != previous
        {
            return Err(ExistingLockError::KeyMismatch);
        }
        Ok(Self(
            DataDirLock {
                file,
                path: path.into(),
            },
            key.into(),
        ))
    }
    pub fn verify(&self) -> bool {
        verify_handle_matches_path_key(&self.0.file, &self.0.path, &self.1)
    }
    pub fn promote(
        self,
        id: Uuid,
        check: impl FnOnce() -> bool,
    ) -> Result<DataDirLock, ExistingLockError> {
        if !self.verify() || !check() {
            return Err(ExistingLockError::Unsafe);
        }
        let mut lock = self.0;
        lock.persist_identity(id)
            .map_err(|_| ExistingLockError::Unsafe)?;
        if !verify_handle_matches_path_key(&lock.file, &lock.path, &self.1) {
            return Err(ExistingLockError::KeyMismatch);
        }
        Ok(lock)
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingLockError {
    Missing,
    Busy,
    KeyMismatch,
    Unsafe,
}

/// Non-creating, non-mutating OS lock held on an already-existing `daemon.lock` object.
/// Opens read-only (`write=false, create=false`), binds the exact PAL object key on the
/// opened handle, and keeps the OS lock until dropped. Never overwrites diagnostic metadata.
#[derive(Debug)]
pub struct HeldExistingLock {
    file: File,
    path: PathBuf,
    expected_key: String,
}

impl HeldExistingLock {
    /// Non-blocking exclusive lock on an existing `daemon.lock` matching `expected_key`.
    pub fn try_lock_exclusive(
        lock_path: &Path,
        expected_key: &str,
    ) -> Result<Self, ExistingLockError> {
        Self::try_lock_inner(lock_path, expected_key, true)
    }

    /// Non-blocking shared lock on an existing `daemon.lock` matching `expected_key`.
    pub fn try_lock_shared(
        lock_path: &Path,
        expected_key: &str,
    ) -> Result<Self, ExistingLockError> {
        Self::try_lock_inner(lock_path, expected_key, false)
    }

    fn try_lock_inner(
        lock_path: &Path,
        expected_key: &str,
        exclusive: bool,
    ) -> Result<Self, ExistingLockError> {
        let file =
            open_existing_readonly_lock_handle(lock_path, expected_key).map_err(|e| match e {
                ExistingLockOpenError::Missing => ExistingLockError::Missing,
                ExistingLockOpenError::KeyMismatch => ExistingLockError::KeyMismatch,
                ExistingLockOpenError::Unsafe => ExistingLockError::Unsafe,
            })?;
        let lock_res = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match lock_res {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(ExistingLockError::Busy),
            Err(TryLockError::Error(_)) => return Err(ExistingLockError::Unsafe),
        }
        if !verify_handle_matches_path_key(&file, lock_path, expected_key) {
            let _ = file.unlock();
            return Err(ExistingLockError::KeyMismatch);
        }
        Ok(Self {
            file,
            path: lock_path.to_path_buf(),
            expected_key: expected_key.to_owned(),
        })
    }

    /// Re-verifies that the held handle still corresponds to the path and expected object key.
    pub fn verify_unchanged(&self) -> bool {
        verify_handle_matches_path_key(&self.file, &self.path, &self.expected_key)
    }

    /// Reads the last diagnostic metadata from the held lock handle (veto check only).
    /// Never modifies or truncates the file.
    pub fn read_diagnostic(&mut self) -> Result<LockDiagnosticMetadata, ExistingLockError> {
        if !self.verify_unchanged() {
            return Err(ExistingLockError::KeyMismatch);
        }
        read_diagnostic_handle(&mut self.file, &self.path, &self.expected_key)
    }
}
fn read_diagnostic_handle(
    file: &mut File,
    path: &Path,
    key: &str,
) -> Result<LockDiagnosticMetadata, ExistingLockError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|_| ExistingLockError::Unsafe)?;
    let mut bytes = Vec::new();
    (&*file)
        .take(1025)
        .read_to_end(&mut bytes)
        .map_err(|_| ExistingLockError::Unsafe)?;
    if bytes.len() > 1024 {
        return Err(ExistingLockError::Unsafe);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| ExistingLockError::Unsafe)?;
    if !text.trim_ascii_start().starts_with('{') {
        return Err(ExistingLockError::Unsafe);
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictLockDiagnostic {
        pid: u32,
        instance_id: String,
        locked_at_unix_ms: u64,
    }
    let strict = serde_json::from_slice::<StrictLockDiagnostic>(&bytes)
        .map_err(|_| ExistingLockError::Unsafe)?;
    let instance_id = Uuid::parse_str(&strict.instance_id)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == strict.instance_id)
        .ok_or(ExistingLockError::Unsafe)?;
    if !verify_handle_matches_path_key(file, path, key) {
        return Err(ExistingLockError::KeyMismatch);
    }
    Ok(LockDiagnosticMetadata {
        pid: strict.pid,
        instance_id,
        locked_at_unix_ms: strict.locked_at_unix_ms,
    })
}

impl Drop for HeldExistingLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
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
    fn resume_diagnostic_sync_never_returns_a_guard_on_failure() {
        let root = std::env::temp_dir().join(format!("mnem-resume-lock-{}", Uuid::new_v4()));
        ensure_private_dir(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let path = root.join("daemon.lock");
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        drop(DataDirLock::try_acquire(&path, a).unwrap());
        let original = fs::read(&path).unwrap();
        let key = crate::workspace::managed_key(&path, false).unwrap();
        assert!(ResumeLock::acquire(&path, &key, b).is_err());
        let lock = ResumeLock::acquire(&path, &key, a).unwrap();
        assert!(ResumeLock::acquire(&path, &key, a).is_err());
        assert!(lock.promote(b, || false).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        let lock = ResumeLock::acquire(&path, &key, a).unwrap();
        FAILURE.set(Some(Step::Sync));
        assert!(lock.promote(b, || true).is_err());
        assert_eq!(DataDirLock::observe(&path).unwrap(), LockObservation::Free);
        assert!(ResumeLock::acquire(&path, &key, a).is_err());
        assert!(FAILURE.get().is_none());
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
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

    #[test]
    fn held_existing_lock_never_creates_or_mutates_and_binds_exact_object() {
        use crate::workspace::managed_key;
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!("mnem-held-lock-{}", Uuid::new_v4()));
        ensure_private_dir(&root).unwrap();
        let _fixture = Fixture(root.clone());
        let root = fs::canonicalize(root).unwrap();
        let lock_path = root.join("daemon.lock");

        // Missing file -> Missing, never created.
        assert_eq!(
            HeldExistingLock::try_lock_exclusive(&lock_path, "0:0").unwrap_err(),
            ExistingLockError::Missing
        );
        assert!(!lock_path.exists());

        // Acquire with daemon lock, verify busy on both exclusive & shared.
        let id = Uuid::new_v4();
        let daemon_lock = DataDirLock::try_acquire(&lock_path, id).unwrap();
        let key = managed_key(&lock_path, false).unwrap();
        assert_eq!(
            HeldExistingLock::try_lock_exclusive(&lock_path, &key).unwrap_err(),
            ExistingLockError::Busy
        );
        assert_eq!(
            HeldExistingLock::try_lock_shared(&lock_path, &key).unwrap_err(),
            ExistingLockError::Busy
        );
        assert_eq!(
            HeldExistingLock::try_lock_exclusive(&lock_path, "wrong:key").unwrap_err(),
            ExistingLockError::KeyMismatch
        );

        // Release daemon lock -> acquire exclusive non-mutating lock and verify diagnostics intact.
        drop(daemon_lock);
        let original = fs::read(&lock_path).unwrap();
        let mut held = HeldExistingLock::try_lock_exclusive(&lock_path, &key).unwrap();
        assert!(held.verify_unchanged());
        let diag = held.read_diagnostic().unwrap();
        assert_eq!(diag.instance_id, id);
        // While held exclusively, another daemon or shared reader must see Busy/AlreadyLocked.
        assert!(matches!(
            DataDirLock::try_acquire(&lock_path, Uuid::new_v4()),
            Err(PlatformError::AlreadyLocked(_))
        ));
        assert_eq!(
            HeldExistingLock::try_lock_shared(&lock_path, &key).unwrap_err(),
            ExistingLockError::Busy
        );
        drop(held);
        assert_eq!(fs::read(&lock_path).unwrap(), original);

        // Shared locks allow concurrent read-only readers and block exclusive writers.
        let mut s1 = HeldExistingLock::try_lock_shared(&lock_path, &key).unwrap();
        let mut s2 = HeldExistingLock::try_lock_shared(&lock_path, &key).unwrap();
        assert_eq!(s1.read_diagnostic().unwrap().instance_id, id);
        assert_eq!(s2.read_diagnostic().unwrap().instance_id, id);
        assert!(matches!(
            DataDirLock::try_acquire(&lock_path, Uuid::new_v4()),
            Err(PlatformError::AlreadyLocked(_))
        ));
        drop(s1);
        drop(s2);

        // Replacing lock object (even with identical bytes) fails with KeyMismatch.
        fs::rename(&lock_path, root.join("old-daemon.lock")).unwrap();
        write_private_file_atomic(&lock_path, &original).unwrap();
        assert_ne!(managed_key(&lock_path, false).unwrap(), key);
        assert_eq!(
            HeldExistingLock::try_lock_exclusive(&lock_path, &key).unwrap_err(),
            ExistingLockError::KeyMismatch
        );
    }
}
