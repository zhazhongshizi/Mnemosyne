use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, TransactionBehavior};
use serde::Serialize;

use crate::error::StorageError;

/// Versioned SQLite migration step executed atomically inside an explicit write transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

/// Summary returned after checking or applying versioned schema migrations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MigrationReport {
    pub initial_version: u32,
    pub current_version: u32,
    pub applied_versions: Vec<u32>,
}

/// Minimal Phase 1B daemon lifecycle bootstrap schema (no Phase 1C CRUD tables).
pub const DAEMON_BOOTSTRAP_MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "create_daemon_lifecycle_ledger",
    sql: "
        CREATE TABLE daemon_lifecycle_ledger (
            boot_seq INTEGER PRIMARY KEY AUTOINCREMENT,
            instance_id TEXT NOT NULL,
            control_protocol_version TEXT NOT NULL,
            recovered_stale_instance TEXT,
            started_at_unix_ms INTEGER NOT NULL
        ) STRICT;
    ",
}];

/// Minimal Phase 1A validation schema exercising foreign keys, revisions, idempotency, and FTS5.
///
/// Scoped strictly to storage feasibility verification; production memory tables are deferred to Phase 1B.
pub const VALIDATION_MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "create_validation_core_tables",
        sql: "
            CREATE TABLE validation_scopes (
                scope_id TEXT PRIMARY KEY,
                label TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL
            ) STRICT;

            CREATE TABLE validation_records (
                record_id TEXT PRIMARY KEY,
                scope_id TEXT NOT NULL REFERENCES validation_scopes(scope_id) ON DELETE RESTRICT,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                current_revision INTEGER NOT NULL CHECK (current_revision >= 1),
                updated_at_ms INTEGER NOT NULL
            ) STRICT;

            CREATE INDEX idx_validation_records_scope
                ON validation_records(scope_id, updated_at_ms DESC);

            CREATE TABLE validation_idempotency (
                scope_id TEXT NOT NULL REFERENCES validation_scopes(scope_id) ON DELETE CASCADE,
                operation TEXT NOT NULL,
                idempotency_key TEXT NOT NULL,
                payload_hash TEXT NOT NULL,
                result_record_id TEXT NOT NULL,
                result_revision INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                PRIMARY KEY (scope_id, operation, idempotency_key)
            ) STRICT;
        ",
    },
    Migration {
        version: 2,
        name: "add_validation_revisions_and_fts5",
        sql: "
            CREATE TABLE validation_revisions (
                record_id TEXT NOT NULL REFERENCES validation_records(record_id) ON DELETE CASCADE,
                revision INTEGER NOT NULL CHECK (revision >= 1),
                body TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                PRIMARY KEY (record_id, revision)
            ) STRICT;

            CREATE VIRTUAL TABLE validation_fts USING fts5(
                record_id UNINDEXED,
                scope_id UNINDEXED,
                title,
                body,
                tokenize = 'trigram'
            );
        ",
    },
];

fn validate_migration_slice(migrations: &[Migration]) -> Result<u32, StorageError> {
    for (idx, step) in migrations.iter().enumerate() {
        let expected = u32::try_from(idx + 1).map_err(|_| {
            StorageError::InvalidArgument("migration count overflows u32".to_owned())
        })?;
        if step.version != expected {
            return Err(StorageError::InvalidArgument(format!(
                "migrations must be contiguous starting at 1; expected v{expected}, found v{}",
                step.version
            )));
        }
        if step.name.trim().is_empty() || step.sql.trim().is_empty() {
            return Err(StorageError::InvalidArgument(format!(
                "migration v{} must have non-empty name and SQL",
                step.version
            )));
        }
    }
    Ok(migrations.last().map_or(0, |m| m.version))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Applies all pending migrations sequentially, running each step inside an atomic `BEGIN IMMEDIATE` transaction.
///
/// Guarantees:
/// - Refuses databases whose `PRAGMA user_version` exceeds `migrations.last().version` (`UNSUPPORTED`).
/// - Verifies `schema_migrations` consistency with `PRAGMA user_version`.
/// - Executes DDL + DML + `PRAGMA foreign_key_check` + `schema_migrations` + `PRAGMA user_version`
///   inside a single transaction per version; any failure rolls back that version completely without
///   damaging prior versions or user data.
pub fn apply_migrations(
    conn: &mut Connection,
    migrations: &[Migration],
) -> Result<MigrationReport, StorageError> {
    let max_supported = validate_migration_slice(migrations)?;

    let initial_version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;

    if initial_version > max_supported {
        return Err(StorageError::UnsupportedSchemaVersion {
            found: initial_version,
            max_supported,
        });
    }

    let has_ledger: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations');",
            [],
            |row| row.get(0),
        )
        .map_err(StorageError::from_rusqlite)?;

    if has_ledger {
        let ledger_max: u32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations;",
                [],
                |row| row.get(0),
            )
            .map_err(StorageError::from_rusqlite)?;
        if ledger_max != initial_version {
            return Err(StorageError::IntegrityFailure(format!(
                "schema_migrations max version ({ledger_max}) diverges from PRAGMA user_version ({initial_version})"
            )));
        }
    } else if initial_version != 0 {
        return Err(StorageError::IntegrityFailure(format!(
            "PRAGMA user_version is {initial_version} but schema_migrations table is missing"
        )));
    }

    let mut current_version = initial_version;
    let mut applied_versions = Vec::new();

    for step in migrations.iter().filter(|m| m.version > initial_version) {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| StorageError::MigrationFailed {
                version: step.version,
                name: step.name.to_owned(),
                detail: e.to_string(),
            })?;

        let step_result: Result<(), String> = (|| {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    applied_at_unix_ms INTEGER NOT NULL
                ) STRICT;",
            )
            .map_err(|e| e.to_string())?;

            tx.execute_batch(step.sql).map_err(|e| e.to_string())?;

            let has_fk_violation: bool = {
                let mut fk_stmt = tx
                    .prepare("PRAGMA foreign_key_check;")
                    .map_err(|e| e.to_string())?;
                let mut rows = fk_stmt.query([]).map_err(|e| e.to_string())?;
                rows.next().map_err(|e| e.to_string())?.is_some()
            };
            if has_fk_violation {
                return Err(
                    "PRAGMA foreign_key_check reported violation during migration".to_owned(),
                );
            }

            tx.execute(
                "INSERT INTO schema_migrations (version, name, applied_at_unix_ms) VALUES (?1, ?2, ?3);",
                rusqlite::params![step.version, step.name, now_unix_ms()],
            )
            .map_err(|e| e.to_string())?;

            tx.pragma_update(None, "user_version", step.version)
                .map_err(|e| e.to_string())?;

            Ok(())
        })();

        match step_result {
            Ok(()) => {
                tx.commit().map_err(|e| StorageError::MigrationFailed {
                    version: step.version,
                    name: step.name.to_owned(),
                    detail: e.to_string(),
                })?;
                current_version = step.version;
                applied_versions.push(step.version);
            }
            Err(detail) => {
                let _ = tx.rollback();
                return Err(StorageError::MigrationFailed {
                    version: step.version,
                    name: step.name.to_owned(),
                    detail,
                });
            }
        }
    }

    Ok(MigrationReport {
        initial_version,
        current_version,
        applied_versions,
    })
}
