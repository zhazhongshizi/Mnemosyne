use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::Connection;
use serde::Serialize;

use crate::error::StorageError;

/// Runtime and compile-time SQLite capabilities observed on the active connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SqliteCapabilities {
    pub sqlite_version: String,
    pub sqlite_version_number: i32,
    pub compile_options: Vec<String>,
    pub has_fts5: bool,
    pub has_json: bool,
    pub has_dbstat: bool,
    pub threadsafe_option: Option<String>,
    pub journal_mode: String,
    pub foreign_keys_enabled: bool,
    pub busy_timeout_ms: u64,
    pub synchronous: i64,
    pub page_size: i64,
}

/// Database structural and transactional health snapshot.
///
/// Note on deletion boundaries (ADR-004 & Security §2): logical deletion, FTS5 shadow-row
/// deletion, or SQLite free-page reclamation (`freelist_count` / `VACUUM` / `secure_delete`)
/// apply strictly to the active SQLite file and do NOT guarantee physical media sanitization
/// across SSD wear-leveling, filesystem journals, or pre-existing offline backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HealthReport {
    pub is_autocommit: bool,
    pub integrity_ok: bool,
    pub foreign_key_violations: usize,
    pub journal_mode: String,
    pub foreign_keys_enabled: bool,
    pub user_version: u32,
    pub page_count: i64,
    pub page_size: i64,
    pub freelist_count: i64,
}

/// Result of an explicit `PRAGMA wal_checkpoint(...)` operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WalCheckpointStats {
    pub busy: i64,
    pub log_frames: i64,
    pub checkpointed_frames: i64,
}

/// Validates a file-backed SQLite path and resolves a canonical identity key via its parent directory.
pub(crate) fn canonical_db_identity(db_path: &Path) -> Result<PathBuf, StorageError> {
    let raw = db_path.as_os_str();
    if raw.is_empty() {
        return Err(StorageError::InvalidArgument(
            "database path must not be empty".to_owned(),
        ));
    }
    if let Some(s) = raw.to_str()
        && (s == ":memory:" || s.starts_with("file:"))
    {
        return Err(StorageError::InvalidArgument(
            "file-backed WAL validation requires a regular filesystem path, not ':memory:' or 'file:' URI"
                .to_owned(),
        ));
    }
    if db_path.is_dir() {
        return Err(StorageError::InvalidArgument(format!(
            "database path points to a directory: {}",
            db_path.display()
        )));
    }
    let file_name = db_path.file_name().ok_or_else(|| {
        StorageError::InvalidArgument(format!(
            "database path has no file name: {}",
            db_path.display()
        ))
    })?;
    let parent = match db_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if !parent.exists() {
        return Err(StorageError::InvalidArgument(format!(
            "database parent directory does not exist: {}",
            parent.display()
        )));
    }
    let canonical_parent = fs::canonicalize(parent).map_err(|e| StorageError::Io(e.to_string()))?;
    Ok(canonical_parent.join(file_name))
}

/// Applies required WAL, foreign-key, timeout, and memory-temp settings and verifies capabilities.
pub fn configure_connection(
    conn: &Connection,
    busy_timeout: Duration,
    wal_autocheckpoint_pages: u32,
) -> Result<SqliteCapabilities, StorageError> {
    configure_connection_for_worker(conn, busy_timeout, wal_autocheckpoint_pages, false)
}

pub(crate) fn configure_connection_for_worker(
    conn: &Connection,
    busy_timeout: Duration,
    wal_autocheckpoint_pages: u32,
    durable_wal: bool,
) -> Result<SqliteCapabilities, StorageError> {
    configure_existing(
        conn,
        busy_timeout,
        wal_autocheckpoint_pages,
        durable_wal,
        false,
    )
}
pub(crate) fn configure_existing(
    conn: &Connection,
    busy_timeout: Duration,
    wal_autocheckpoint_pages: u32,
    durable_wal: bool,
    existing: bool,
) -> Result<SqliteCapabilities, StorageError> {
    conn.busy_timeout(busy_timeout)
        .map_err(StorageError::from_rusqlite)?;

    let journal_mode: String = conn
        .query_row(
            if existing {
                "PRAGMA journal_mode"
            } else {
                "PRAGMA journal_mode = WAL;"
            },
            [],
            |row| row.get(0),
        )
        .map_err(StorageError::from_rusqlite)?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::IntegrityFailure(format!(
            "expected SQLite journal_mode 'wal', got '{journal_mode}'"
        )));
    }

    conn.pragma_update(
        None,
        "synchronous",
        if durable_wal { "FULL" } else { "NORMAL" },
    )
    .map_err(StorageError::from_rusqlite)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(StorageError::from_rusqlite)?;
    conn.pragma_update(None, "secure_delete", "ON")
        .map_err(StorageError::from_rusqlite)?;
    conn.pragma_update(None, "temp_store", "MEMORY")
        .map_err(StorageError::from_rusqlite)?;
    conn.pragma_update(None, "wal_autocheckpoint", wal_autocheckpoint_pages)
        .map_err(StorageError::from_rusqlite)?;

    let fk_enabled: i64 = conn
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    if fk_enabled != 1 {
        return Err(StorageError::IntegrityFailure(
            "failed to enforce PRAGMA foreign_keys = ON".to_owned(),
        ));
    }

    let observed_busy_ms: i64 = conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    let synchronous: i64 = conn
        .pragma_query_value(None, "synchronous", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    if durable_wal && synchronous != 2 {
        return Err(StorageError::IntegrityFailure(
            "SQLite WAL FULL synchronization was not enabled".into(),
        ));
    }
    let page_size: i64 = conn
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;

    let sqlite_version: String = conn
        .query_row("SELECT sqlite_version();", [], |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;

    let mut stmt = conn
        .prepare("PRAGMA compile_options;")
        .map_err(StorageError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(StorageError::from_rusqlite)?;
    let mut compile_options = Vec::new();
    for opt in rows {
        compile_options.push(opt.map_err(StorageError::from_rusqlite)?);
    }

    let has_fts5 = compile_options.iter().any(|opt| opt == "ENABLE_FTS5");
    if !has_fts5 {
        return Err(StorageError::IntegrityFailure(
            "bundled SQLite is missing ENABLE_FTS5 compile option".to_owned(),
        ));
    }
    let has_dbstat = compile_options
        .iter()
        .any(|opt| opt == "ENABLE_DBSTAT_VTAB");
    let threadsafe_option = compile_options
        .iter()
        .find(|opt| opt.starts_with("THREADSAFE="))
        .cloned();

    let json_probe: Option<i64> = conn
        .query_row("SELECT json_valid('{\"ok\":true}');", [], |row| row.get(0))
        .ok();
    let has_json = json_probe == Some(1) || compile_options.iter().any(|opt| opt == "ENABLE_JSON1");

    Ok(SqliteCapabilities {
        sqlite_version,
        sqlite_version_number: rusqlite::version_number(),
        compile_options,
        has_fts5,
        has_json,
        has_dbstat,
        threadsafe_option,
        journal_mode: journal_mode.to_ascii_lowercase(),
        foreign_keys_enabled: fk_enabled == 1,
        busy_timeout_ms: u64::try_from(observed_busy_ms).unwrap_or(0),
        synchronous,
        page_size,
    })
}

/// Runs `PRAGMA integrity_check` and `PRAGMA foreign_key_check` and collects page metadata.
pub fn inspect_health(conn: &Connection) -> Result<HealthReport, StorageError> {
    let is_autocommit = conn.is_autocommit();

    let mut ic_stmt = conn
        .prepare("PRAGMA integrity_check(10);")
        .map_err(StorageError::from_rusqlite)?;
    let ic_rows = ic_stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(StorageError::from_rusqlite)?;
    let mut messages = Vec::new();
    for row in ic_rows {
        messages.push(row.map_err(StorageError::from_rusqlite)?);
    }
    let integrity_ok = messages.len() == 1 && messages[0].eq_ignore_ascii_case("ok");
    if !integrity_ok {
        return Err(StorageError::IntegrityFailure(messages.join("; ")));
    }

    let mut fk_stmt = conn
        .prepare("PRAGMA foreign_key_check;")
        .map_err(StorageError::from_rusqlite)?;
    let fk_rows = fk_stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(StorageError::from_rusqlite)?;
    let mut violations = Vec::new();
    for row in fk_rows {
        violations.push(row.map_err(StorageError::from_rusqlite)?);
    }
    if !violations.is_empty() {
        return Err(StorageError::ConstraintViolation(format!(
            "foreign_key_check detected {} violation(s) starting at table '{}'",
            violations.len(),
            violations[0].0
        )));
    }

    let journal_mode: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    let fk_flag: i64 = conn
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    let user_version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    let page_count: i64 = conn
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    let page_size: i64 = conn
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    let freelist_count: i64 = conn
        .pragma_query_value(None, "freelist_count", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;

    Ok(HealthReport {
        is_autocommit,
        integrity_ok,
        foreign_key_violations: 0,
        journal_mode: journal_mode.to_ascii_lowercase(),
        foreign_keys_enabled: fk_flag == 1,
        user_version,
        page_count,
        page_size,
        freelist_count,
    })
}

/// Runs `PRAGMA wal_checkpoint(TRUNCATE)` and returns frame statistics.
pub fn wal_checkpoint_truncate(conn: &Connection) -> Result<WalCheckpointStats, StorageError> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |row| {
        Ok(WalCheckpointStats {
            busy: row.get(0)?,
            log_frames: row.get(1)?,
            checkpointed_frames: row.get(2)?,
        })
    })
    .map_err(StorageError::from_rusqlite)
}
