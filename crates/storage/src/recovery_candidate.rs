//! Isolated candidate transform, compiled only for synthetic verification until
//! the offline platform wrapper can supply a locked, witnessed shadow image.
//! No existing daemon command can select this path.
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    StorageError,
    migration::{
        DAEMON_APPLICATION_ID, DAEMON_BOOTSTRAP_MIGRATIONS, application_id,
        validate_migration_ledger,
    },
    replay_guard::fingerprint,
};

const MAX_GENERATION: i64 = 9_007_199_254_740_991;
const SAFETY_WINDOW_MS: i64 = 86_400_000;
const MAX_TRANSFORM_ROWS: i64 = 50_000;
const MAX_DATABASE_BYTES: i64 = 256 * 1024 * 1024;
const PREPARATION_BUDGET: Duration = Duration::from_secs(15);
fn db(err: rusqlite::Error) -> StorageError {
    StorageError::from_rusqlite(err)
}

fn safe_count(n: usize) -> Result<i64, StorageError> {
    i64::try_from(n)
        .map_err(|_| StorageError::IntegrityFailure("invalid recovery row count".into()))
}

#[derive(Clone, Copy)]
pub(crate) struct SealedState {
    pub(crate) operation_id: Uuid,
    pub(crate) floor: i64,
    pub(crate) generation: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CandidateReceipt {
    pub(crate) operation_id: Uuid,
    pub(crate) floor: i64,
    pub(crate) generation: i64,
    pub(crate) revoked: i64,
    pub(crate) grants_removed: i64,
    pub(crate) receipts_reserved: i64,
}

pub(crate) fn prepare(
    shadow: &mut Connection,
    sealed: SealedState,
    confirmed_floor: i64,
    before_commit: impl FnOnce() -> Result<(), StorageError>,
) -> Result<CandidateReceipt, StorageError> {
    let started = Instant::now();
    shadow
        .progress_handler(1000, Some(move || started.elapsed() >= PREPARATION_BUDGET))
        .map_err(db)?;
    let result = prepare_inner(shadow, sealed, confirmed_floor, || {
        before_commit()?;
        if started.elapsed() >= PREPARATION_BUDGET {
            return Err(StorageError::ExecutionTimeout {
                limit: PREPARATION_BUDGET,
            });
        }
        Ok(())
    });
    shadow
        .progress_handler(0, None::<fn() -> bool>)
        .map_err(db)?;
    result
}

fn prepare_inner(
    shadow: &mut Connection,
    sealed: SealedState,
    confirmed_floor: i64,
    before_commit: impl FnOnce() -> Result<(), StorageError>,
) -> Result<CandidateReceipt, StorageError> {
    let pages: i64 = shadow
        .pragma_query_value(None, "page_count", |r| r.get(0))
        .map_err(db)?;
    let page_size: i64 = shadow
        .pragma_query_value(None, "page_size", |r| r.get(0))
        .map_err(db)?;
    if pages
        .checked_mul(page_size)
        .is_none_or(|size| !(1..=MAX_DATABASE_BYTES).contains(&size))
    {
        return Err(StorageError::InvalidArgument(
            "offline candidate exceeds the database size budget".into(),
        ));
    }
    if confirmed_floor <= 0 || confirmed_floor < sealed.floor || sealed.generation < 0 {
        return Err(StorageError::ClockUnavailable);
    }
    let new_generation = sealed
        .generation
        .checked_add(1)
        .filter(|n| *n <= MAX_GENERATION)
        .ok_or_else(|| StorageError::Conflict("restore generation exhausted".into()))?;
    let until = confirmed_floor
        .checked_add(SAFETY_WINDOW_MS)
        .ok_or(StorageError::ClockUnavailable)?;
    if application_id(shadow)? != DAEMON_APPLICATION_ID
        || validate_migration_ledger(shadow, DAEMON_BOOTSTRAP_MIGRATIONS)?
            != DAEMON_BOOTSTRAP_MIGRATIONS.last().map_or(0, |m| m.version)
        || !crate::inspect_health(shadow)?.foreign_keys_enabled
    {
        return Err(StorageError::IntegrityFailure(
            "invalid daemon recovery candidate".into(),
        ));
    }
    let reference = &mut Connection::open_in_memory().map_err(db)?;
    crate::apply_migrations(reference, DAEMON_BOOTSTRAP_MIGRATIONS)?;
    let schema = crate::backup::schema_objects(reference, -1)?;
    let limit = i64::try_from(schema.len().saturating_add(1)).unwrap_or(i64::MAX);
    if crate::backup::schema_objects(shadow, limit)? != schema {
        return Err(StorageError::IntegrityFailure(
            "candidate schema differs from the validated ledger".into(),
        ));
    }
    let tx = shadow
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db)?;
    let (floor, generation) = tx
        .query_row(
            "SELECT last_accepted_ms, write_generation FROM security_clock WHERE singleton = 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .map_err(db)?;
    if (floor, generation) != (sealed.floor, sealed.generation) {
        return Err(StorageError::Conflict(
            "candidate security state does not match seal".into(),
        ));
    }

    // Check row limits before any updates. Each individual subquery stops at
    // the limit, and a full transformation remains indivisible.
    let rows = tx
        .query_row(
            "SELECT (SELECT count(*) FROM (SELECT 1 FROM identity_agent_credentials LIMIT ?1)) +
                (SELECT count(*) FROM (SELECT 1 FROM identity_project_grants LIMIT ?1)) +
                (SELECT count(*) FROM (SELECT 1 FROM memory_write_receipts LIMIT ?1)) +
                (SELECT count(*) FROM (SELECT 1 FROM memory_replay_blocks LIMIT ?1)) +
                (SELECT count(*) FROM (SELECT 1 FROM offline_recovery_outcomes LIMIT ?1))",
            [MAX_TRANSFORM_ROWS + 1],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db)?;
    if rows > MAX_TRANSFORM_ROWS {
        return Err(StorageError::InvalidArgument(
            "offline candidate exceeds the row budget".into(),
        ));
    }

    tx.execute(
        "UPDATE memory_replay_blocks SET expires_at_ms = max(expires_at_ms, ?1)
         WHERE expires_at_ms > ?2",
        params![until, floor],
    )
    .map_err(db)?;
    tx.execute(
        "DELETE FROM offline_recovery_outcomes WHERE expires_at_ms <= ?1",
        [confirmed_floor],
    )
    .map_err(db)?;
    {
        let mut statement = tx
            .prepare(
                "SELECT r.project_id, r.principal_id, r.operation, r.idempotency_key, r.memory_id,
                        r.revision, r.committed_at_ms, r.expires_at_ms, m.status
                   FROM memory_write_receipts AS r JOIN memories AS m USING(project_id, memory_id)",
            )
            .map_err(db)?;
        let mut cursor = statement.query([]).map_err(db)?;
        while let Some(row) = cursor.next().map_err(db)? {
            let project: String = row.get(0).map_err(db)?;
            let principal: String = row.get(1).map_err(db)?;
            let operation: String = row.get(2).map_err(db)?;
            let key: String = row.get(3).map_err(db)?;
            let key_mac = fingerprint(&tx, &project, &principal, &operation, &key)?;
            let memory_id: String = row.get(4).map_err(db)?;
            let revision: i64 = row.get(5).map_err(db)?;
            let committed_at_ms: i64 = row.get(6).map_err(db)?;
            let expires_at_ms: i64 = row.get(7).map_err(db)?;
            let status: String = row.get(8).map_err(db)?;
            if status == "active" && expires_at_ms > floor {
                tx.execute(
                    "INSERT INTO offline_recovery_outcomes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    params![
                        project,
                        principal,
                        operation,
                        key_mac.as_slice(),
                        generation,
                        memory_id,
                        revision,
                        committed_at_ms,
                        until
                    ],
                )
                .map_err(db)?;
            }
            tx.execute(
                "INSERT INTO memory_replay_blocks VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(project_id, principal_id, operation, key_mac)
                 DO UPDATE SET expires_at_ms = max(expires_at_ms, excluded.expires_at_ms)",
                params![project, principal, operation, key_mac.as_slice(), until],
            )
            .map_err(db)?;
        }
    }
    let receipts_reserved = tx
        .execute("DELETE FROM memory_write_receipts", [])
        .map_err(db)?;
    let revoked = tx
        .execute(
            "UPDATE identity_agent_credentials SET revoked_at_ms = ?1 WHERE revoked_at_ms IS NULL",
            [confirmed_floor],
        )
        .map_err(db)?;
    let grants_removed = tx
        .execute("DELETE FROM identity_project_grants", [])
        .map_err(db)?;
    let changed = tx
        .execute(
            "UPDATE security_clock SET last_accepted_ms = ?1, write_generation = ?2
         WHERE singleton = 1 AND last_accepted_ms = ?3 AND write_generation = ?4",
            params![confirmed_floor, new_generation, floor, generation],
        )
        .map_err(db)?;
    if changed != 1 {
        return Err(StorageError::Conflict(
            "candidate security state changed".into(),
        ));
    }
    // Rebuild from authoritative current rows inside the isolated transaction:
    // membership and an internally consistent FTS tree alone prove no term parity.
    tx.execute_batch(
        "DELETE FROM memory_fts;
         DELETE FROM memory_search_rows;
         INSERT INTO memory_search_rows(project_id, memory_id, revision)
         SELECT project_id, memory_id, current_revision FROM memories WHERE status = 'active';
         INSERT INTO memory_fts(rowid, project_token, title, body)
         SELECT s.index_id, s.project_id, r.title, r.body FROM memory_search_rows AS s
           JOIN memory_revisions AS r USING(project_id, memory_id, revision);",
    )
    .map_err(db)?;
    tx.execute(
        "INSERT INTO memory_fts(memory_fts) VALUES ('integrity-check')",
        [],
    )
    .map_err(db)?;
    let index_agrees = tx.query_row(
        "SELECT NOT EXISTS (
            SELECT 1 FROM memories AS m LEFT JOIN memory_search_rows AS s USING(project_id, memory_id)
            WHERE (m.status = 'active' AND (s.index_id IS NULL OR m.current_revision != s.revision))
               OR (m.status != 'active' AND s.index_id IS NOT NULL)
        ) AND NOT EXISTS (
            SELECT 1 FROM memory_search_rows AS s LEFT JOIN memories AS m USING(project_id, memory_id)
            WHERE m.memory_id IS NULL OR NOT EXISTS (SELECT 1 FROM memory_fts AS f WHERE f.rowid = s.index_id)
        ) AND NOT EXISTS (
            SELECT 1 FROM memory_fts AS f LEFT JOIN memory_search_rows AS s ON f.rowid = s.index_id
            WHERE s.index_id IS NULL
        )", [], |r| r.get::<_, bool>(0),
    ).map_err(db)?;
    if !index_agrees {
        return Err(StorageError::IntegrityFailure(
            "candidate search index disagrees with current records".into(),
        ));
    }
    crate::inspect_health(&tx)?;
    // This row is durable in the candidate, not a claim about the filesystem
    // cutover. The activation layer must compare it to its independent intent.
    let receipt = CandidateReceipt {
        operation_id: sealed.operation_id,
        floor: confirmed_floor,
        generation: new_generation,
        revoked: safe_count(revoked)?,
        grants_removed: safe_count(grants_removed)?,
        receipts_reserved: safe_count(receipts_reserved)?,
    };
    tx.execute(
        "INSERT INTO offline_recovery_candidate VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
          ON CONFLICT(singleton) DO UPDATE SET operation_id = excluded.operation_id,
          floor = excluded.floor, generation = excluded.generation, revoked = excluded.revoked,
          grants_removed = excluded.grants_removed, receipts_reserved = excluded.receipts_reserved",
        params![
            receipt.operation_id.to_string(),
            receipt.floor,
            receipt.generation,
            receipt.revoked,
            receipt.grants_removed,
            receipt.receipts_reserved
        ],
    )
    .map_err(db)?;
    before_commit()?;
    tx.commit().map_err(db)?;
    Ok(receipt)
}

pub(crate) fn status(
    shadow: &Connection,
    operation_id: Uuid,
) -> Result<Option<CandidateReceipt>, StorageError> {
    shadow
        .query_row(
            "SELECT floor, generation, revoked, grants_removed, receipts_reserved
           FROM offline_recovery_candidate WHERE singleton = 1 AND operation_id = ?1",
            [operation_id.to_string()],
            |r| {
                Ok(CandidateReceipt {
                    operation_id,
                    floor: r.get(0)?,
                    generation: r.get(1)?,
                    revoked: r.get(2)?,
                    grants_removed: r.get(3)?,
                    receipts_reserved: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(db)
}

/// This low-level isolated query is not an authorization boundary. A future
/// caller must resolve the authenticated principal and current project access
/// before constructing the scope, and use the trusted security floor.
pub(crate) struct OutcomeScope<'a> {
    pub(crate) project: &'a str,
    pub(crate) principal: &'a str,
    pub(crate) operation: &'a str,
    pub(crate) key: &'a str,
    pub(crate) sealed_generation: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OldOutcome {
    Committed {
        memory_id: String,
        revision: i64,
        committed_at_ms: i64,
    },
    UnknownOrUnavailable,
}

pub(crate) fn lookup_outcome(
    shadow: &Connection,
    scope: OutcomeScope<'_>,
    trusted_floor: i64,
) -> Result<OldOutcome, StorageError> {
    let key_mac = fingerprint(
        shadow,
        scope.project,
        scope.principal,
        scope.operation,
        scope.key,
    )?;
    Ok(shadow
        .query_row(
            "SELECT o.memory_id, o.revision, o.committed_at_ms FROM offline_recovery_outcomes AS o
           JOIN memories AS m USING(project_id, memory_id)
         WHERE o.project_id = ?1 AND o.principal_id = ?2 AND o.operation = ?3 AND o.key_mac = ?4
           AND o.sealed_generation = ?5 AND o.expires_at_ms > ?6 AND m.status = 'active'",
            params![
                scope.project,
                scope.principal,
                scope.operation,
                key_mac.as_slice(),
                scope.sealed_generation,
                trusted_floor
            ],
            |r| {
                Ok(OldOutcome::Committed {
                    memory_id: r.get(0)?,
                    revision: r.get(1)?,
                    committed_at_ms: r.get(2)?,
                })
            },
        )
        .optional()
        .map_err(db)?
        .unwrap_or(OldOutcome::UnknownOrUnavailable))
}

#[test]
fn versioned_outcome_migration_rollback_does_not_leave_a_partial_store() {
    use crate::{Migration, apply_migrations};
    let mut conn = Connection::open_in_memory().unwrap();
    let mut steps = DAEMON_BOOTSTRAP_MIGRATIONS[..11].to_vec();
    let last = steps.pop().unwrap();
    apply_migrations(&mut conn, &steps).unwrap();
    let invalid = Migration {
        sql: concat!(
            include_str!("offline_recovery_v11.sql"),
            "
CREATE TABLE offline_recovery_candidate (fault INT);"
        ),
        ..last
    };
    steps.push(invalid);
    assert!(matches!(
        apply_migrations(&mut conn, &steps),
        Err(StorageError::MigrationFailed { version: 11, .. })
    ));
    assert_eq!(
        validate_migration_ledger(&conn, DAEMON_BOOTSTRAP_MIGRATIONS).unwrap(),
        10
    );
    let changed: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('offline_recovery_candidate', 'offline_recovery_outcomes')",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(changed, 0);
    assert_eq!(
        apply_migrations(&mut conn, DAEMON_BOOTSTRAP_MIGRATIONS)
            .unwrap()
            .applied_versions,
        [11, 12, 13, 14]
    );
    assert_eq!(status(&conn, Uuid::new_v4()).unwrap(), None);
}
