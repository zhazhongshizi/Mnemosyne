//! Isolated candidate transform, compiled only for synthetic verification until
//! the offline platform wrapper can supply a locked, witnessed shadow image.
//! No existing daemon command can select this path.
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
                (SELECT count(*) FROM (SELECT 1 FROM memory_replay_blocks LIMIT ?1))",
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
    {
        let mut statement = tx.prepare(
            "SELECT project_id, principal_id, operation, idempotency_key FROM memory_write_receipts",
        ).map_err(db)?;
        let mut cursor = statement.query([]).map_err(db)?;
        while let Some(row) = cursor.next().map_err(db)? {
            let project: String = row.get(0).map_err(db)?;
            let principal: String = row.get(1).map_err(db)?;
            let operation: String = row.get(2).map_err(db)?;
            let key: String = row.get(3).map_err(db)?;
            let key_mac = fingerprint(&tx, &project, &principal, &operation, &key)?;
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
    // FTS5 internal integrity plus the domain's index/current-row agreement.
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
    tx.execute_batch(
        "CREATE TABLE offline_recovery_candidate (
            singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
            operation_id TEXT NOT NULL UNIQUE,
            floor INTEGER NOT NULL CHECK(floor > 0),
            generation INTEGER NOT NULL CHECK(generation > 0),
            revoked INTEGER NOT NULL CHECK(revoked >= 0),
            grants_removed INTEGER NOT NULL CHECK(grants_removed >= 0),
            receipts_reserved INTEGER NOT NULL CHECK(receipts_reserved >= 0)
        ) STRICT;",
    )
    .map_err(db)?;
    tx.execute(
        "INSERT INTO offline_recovery_candidate VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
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
    let has_table = shadow.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'offline_recovery_candidate')",
        [], |r| r.get::<_, bool>(0),
    ).map_err(db)?;
    if !has_table {
        return Ok(None);
    }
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
