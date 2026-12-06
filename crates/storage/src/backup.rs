use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    error::StorageError,
    pragma::{HealthReport, canonical_db_identity, inspect_health},
};

const MAX_BACKUP_BUSY_RETRIES: usize = 64;

/// Execution metrics for an online SQLite backup operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BackupStats {
    pub pagecount: i32,
    pub steps_executed: usize,
    pub busy_retries: usize,
    pub elapsed_us: u64,
    pub bytes_on_disk: u64,
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Performs an online SQLite backup from `src_conn` into `dst_path` using SQLite's Online Backup API.
///
/// Writes to a sibling temporary file first, validates `integrity_check` and `foreign_key_check`
/// on the completed snapshot, closes the handle, and atomically renames into `dst_path`.
pub(crate) fn backup_connection_to_file(
    src_conn: &Connection,
    src_canonical: &Path,
    dst_path: &Path,
    pages_per_step: i32,
    step_pause: Duration,
) -> Result<BackupStats, StorageError> {
    if pages_per_step < 1 {
        return Err(StorageError::InvalidArgument(
            "pages_per_step must be >= 1".to_owned(),
        ));
    }

    let dst_canonical = canonical_db_identity(dst_path)?;
    if dst_canonical == src_canonical {
        return Err(StorageError::InvalidArgument(
            "backup destination must not be the active source database".to_owned(),
        ));
    }

    let dst_parent = dst_path.parent().unwrap_or_else(|| Path::new("."));
    let dst_name = dst_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "backup.db".to_owned());
    let temp_dst = dst_parent.join(format!(".{dst_name}.part-{}", Uuid::new_v4()));
    let mut cleanup = TempFileGuard::new(temp_dst.clone());

    let started = Instant::now();
    let mut steps_executed = 0_usize;
    let mut busy_retries = 0_usize;
    let pagecount: i32;

    {
        let mut dst_conn = Connection::open(&temp_dst).map_err(StorageError::from_rusqlite)?;
        dst_conn
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(StorageError::from_rusqlite)?;

        {
            let backup =
                Backup::new(src_conn, &mut dst_conn).map_err(StorageError::from_rusqlite)?;
            loop {
                match backup
                    .step(pages_per_step)
                    .map_err(StorageError::from_rusqlite)?
                {
                    StepResult::More => {
                        steps_executed += 1;
                        if !step_pause.is_zero() {
                            thread::sleep(step_pause);
                        }
                    }
                    StepResult::Done => {
                        steps_executed += 1;
                        pagecount = backup.progress().pagecount;
                        break;
                    }
                    StepResult::Busy | StepResult::Locked => {
                        busy_retries += 1;
                        if busy_retries > MAX_BACKUP_BUSY_RETRIES {
                            return Err(StorageError::Busy(
                                "online backup exceeded busy/locked retry budget".to_owned(),
                            ));
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    _ => {
                        return Err(StorageError::Engine {
                            extended_code: None,
                            detail: "unexpected StepResult from SQLite Backup::step".to_owned(),
                        });
                    }
                }
            }
        }

        inspect_health(&dst_conn)?;
    }

    fs::rename(&temp_dst, dst_path).map_err(|e| StorageError::Io(e.to_string()))?;
    cleanup.disarm();

    let bytes_on_disk = fs::metadata(dst_path)
        .map_err(|e| StorageError::Io(e.to_string()))?
        .len();
    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);

    Ok(BackupStats {
        pagecount,
        steps_executed,
        busy_retries,
        elapsed_us,
        bytes_on_disk,
    })
}

/// Runs a multi-step Online Backup using a managed read-only SQLite connection so active
/// WAL write transactions on the dedicated worker thread can interleave between page chunks.
pub(crate) fn backup_readonly_concurrent(
    src_db_path: &Path,
    src_canonical: &Path,
    dst_path: &Path,
    pages_per_step: i32,
    step_pause: Duration,
    busy_timeout: Duration,
) -> Result<BackupStats, StorageError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let src_conn =
        Connection::open_with_flags(src_db_path, flags).map_err(StorageError::from_rusqlite)?;
    src_conn
        .busy_timeout(busy_timeout)
        .map_err(StorageError::from_rusqlite)?;
    src_conn
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(StorageError::from_rusqlite)?;
    src_conn
        .pragma_update(None, "temp_store", "MEMORY")
        .map_err(StorageError::from_rusqlite)?;

    backup_connection_to_file(
        &src_conn,
        src_canonical,
        dst_path,
        pages_per_step,
        step_pause,
    )
}

/// Validates a backup file first, then atomically restores its pages into the live connection
/// via SQLite's Online Backup API and re-enforces WAL + foreign-key invariants.
pub(crate) fn restore_connection_from_file(
    dst_conn: &mut Connection,
    dst_canonical: &Path,
    backup_path: &Path,
) -> Result<HealthReport, StorageError> {
    if !backup_path.is_file() {
        return Err(StorageError::InvalidArgument(format!(
            "backup file does not exist: {}",
            backup_path.display()
        )));
    }
    let backup_canonical = canonical_db_identity(backup_path)?;
    if backup_canonical == dst_canonical {
        return Err(StorageError::InvalidArgument(
            "cannot restore a database from its own active file".to_owned(),
        ));
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let src_conn =
        Connection::open_with_flags(backup_path, flags).map_err(StorageError::from_rusqlite)?;
    src_conn
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(StorageError::from_rusqlite)?;
    inspect_health(&src_conn)?;

    {
        let restore = Backup::new(&src_conn, dst_conn).map_err(StorageError::from_rusqlite)?;
        let mut busy_retries = 0_usize;
        loop {
            match restore.step(256).map_err(StorageError::from_rusqlite)? {
                StepResult::More => {}
                StepResult::Done => break,
                StepResult::Busy | StepResult::Locked => {
                    busy_retries += 1;
                    if busy_retries > MAX_BACKUP_BUSY_RETRIES {
                        return Err(StorageError::Busy(
                            "restore exceeded busy/locked retry budget".to_owned(),
                        ));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    return Err(StorageError::Engine {
                        extended_code: None,
                        detail: "unexpected StepResult during restore".to_owned(),
                    });
                }
            }
        }
    }

    let journal_mode: String = dst_conn
        .query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::IntegrityFailure(format!(
            "failed to re-enable WAL after restore, got '{journal_mode}'"
        )));
    }
    dst_conn
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(StorageError::from_rusqlite)?;

    inspect_health(dst_conn)
}
