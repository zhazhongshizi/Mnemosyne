use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, TransactionBehavior};
use serde::Serialize;

use crate::error::StorageError;

pub(crate) const DAEMON_APPLICATION_ID: i32 = 0x4d4e454d; // MNEM
pub(crate) const VALIDATION_APPLICATION_ID: i32 = 0x4d4e4554; // MNET
pub const CURRENT_DAEMON_SCHEMA_VERSION: u32 = 14;
pub const PREVIOUS_DAEMON_SCHEMA_VERSION: u32 = 13;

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

/// Daemon lifecycle, identity, and memory schema migrations.
pub const DAEMON_BOOTSTRAP_MIGRATIONS: &[Migration] = &[
    Migration {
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
    },
    Migration {
        version: 2,
        name: "identify_daemon_database",
        sql: "PRAGMA application_id = 0x4d4e454d;",
    },
    Migration {
        version: 3,
        name: "create_identity_and_authorization",
        sql: include_str!("identity_v3.sql"),
    },
    Migration {
        version: 4,
        name: "create_memory_transactions",
        sql: include_str!("memory_v4.sql"),
    },
    Migration {
        version: 5,
        name: "add_memory_safety_state",
        sql: include_str!("memory_safety_v5.sql"),
    },
    Migration {
        version: 6,
        name: "create_project_memory_search",
        sql: include_str!("memory_search_v6.sql"),
    },
    Migration {
        version: 7,
        name: "add_audited_clock_recovery",
        sql: include_str!("clock_recovery_v7.sql"),
    },
    Migration {
        version: 8,
        name: "add_memory_lifecycle",
        sql: include_str!("memory_lifecycle_v8.sql"),
    },
    Migration {
        version: 9,
        name: "add_manual_checkpoints_and_evidence_reviews",
        sql: include_str!("memory_evidence_checkpoint_v9.sql"),
    },
    Migration {
        version: 10,
        name: "preserve_audit_event_sequence",
        sql: include_str!("memory_audit_sequence_v10.sql"),
    },
    Migration {
        version: 11,
        name: "version_offline_recovery_evidence",
        sql: include_str!("offline_recovery_v11.sql"),
    },
    Migration {
        version: 12,
        name: "add_agent_credential_issuance_reconciliation",
        sql: include_str!("agent_issuance_v12.sql"),
    },
    Migration {
        version: 13,
        name: "add_project_write_permits",
        sql: include_str!("write_guard_v13.sql"),
    },
    Migration {
        version: 14,
        name: "add_readonly_credential_lifecycle",
        sql: include_str!("reader_lifecycle_v14.sql"),
    },
];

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
    Migration {
        version: 3,
        name: "identify_validation_database",
        sql: "PRAGMA application_id = 0x4d4e4554;",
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

pub(crate) fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

pub(crate) fn validate_migration_ledger(
    conn: &Connection,
    migrations: &[Migration],
) -> Result<u32, StorageError> {
    let max_supported = validate_migration_slice(migrations)?;
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)?;
    if version > max_supported {
        return Err(StorageError::UnsupportedSchemaVersion {
            found: version,
            max_supported,
        });
    }
    let has_ledger: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'schema_migrations')",
        [], |row| row.get(0),
    ).map_err(StorageError::from_rusqlite)?;
    let invalid = || {
        StorageError::IntegrityFailure(
            "schema_migrations does not match the expected migration sequence".to_owned(),
        )
    };
    if !has_ledger {
        return if version == 0 {
            Ok(version)
        } else {
            Err(invalid())
        };
    }
    let mut stmt = conn
        .prepare("SELECT version, name FROM schema_migrations ORDER BY version")
        .map_err(StorageError::from_rusqlite)?;
    let mut rows = stmt.query([]).map_err(StorageError::from_rusqlite)?;
    for expected in migrations.iter().filter(|m| m.version <= version) {
        let row = rows
            .next()
            .map_err(StorageError::from_rusqlite)?
            .ok_or_else(invalid)?;
        if row.get::<_, u32>(0).map_err(StorageError::from_rusqlite)? != expected.version
            || row
                .get::<_, String>(1)
                .map_err(StorageError::from_rusqlite)?
                != expected.name
        {
            return Err(invalid());
        }
    }
    if rows.next().map_err(StorageError::from_rusqlite)?.is_some() {
        return Err(invalid());
    }
    Ok(version)
}

pub(crate) fn application_id(conn: &Connection) -> Result<i32, StorageError> {
    conn.pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(StorageError::from_rusqlite)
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
    let initial_version = validate_migration_ledger(conn, migrations)?;
    let identity = match migrations.first() {
        Some(first) if first == &DAEMON_BOOTSTRAP_MIGRATIONS[0] => Some((2, DAEMON_APPLICATION_ID)),
        Some(first) if first == &VALIDATION_MIGRATIONS[0] => Some((3, VALIDATION_APPLICATION_ID)),
        _ => None,
    };
    if let Some((identity_version, id)) = identity {
        let expected = if initial_version >= identity_version {
            id
        } else {
            0
        };
        if application_id(conn)? != expected {
            return Err(StorageError::IntegrityFailure(
                "SQLite application identity does not match the migration lineage".to_owned(),
            ));
        }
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
