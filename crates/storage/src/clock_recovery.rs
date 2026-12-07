use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use mnemosyne_protocol::identity::{ClockRecoveryReceipt, PrincipalId};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::{StorageError, StorageHandle, identity::id, replay_guard::fingerprint};

const PREVIEW_LIFETIME: Duration = Duration::from_secs(120);
const PREVIEW_DRIFT: Duration = Duration::from_secs(5);
const PRESERVE_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_GENERATION: i64 = 9_007_199_254_740_991;
// Maintenance has a separate bounded worker budget, with no partial commit.
const RECOVERY_EXECUTION_BUDGET: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct ClockRecoveryCandidate {
    pub(crate) previous_floor_ms: i64,
    pub(crate) generation: i64,
    pub(crate) proposed_ms: i64,
    pub(crate) monotonic: Duration,
    pub previous_floor_utc: String,
    pub proposed_utc: String,
    pub retained_receipts: i64,
}

pub(crate) fn check_generation(proposed: Option<i64>, current: i64) -> Result<(), StorageError> {
    if proposed.unwrap_or_default() != current {
        return Err(StorageError::Conflict(
            "memory write generation changed; reconcile before preparing a new request".to_owned(),
        ));
    }
    Ok(())
}

impl StorageHandle {
    pub async fn clock_recovery_preview(&self) -> Result<ClockRecoveryCandidate, StorageError> {
        let clock = self.security_clock.clone();
        self.read(move |conn| {
            let (previous_floor_ms, generation, proposed_ms, monotonic) =
                clock.blocked_forward_sample(conn)?;
            Ok(ClockRecoveryCandidate {
                previous_floor_ms,
                generation,
                proposed_ms,
                monotonic,
                previous_floor_utc: date(conn, previous_floor_ms)?,
                proposed_utc: date(conn, proposed_ms)?,
                retained_receipts: conn
                    .query_row("SELECT count(*) FROM memory_write_receipts", [], |row| {
                        row.get(0)
                    })
                    .map_err(db)?,
            })
        })
        .await
    }

    /// Only the existing local admin control path holds a reviewed candidate.
    /// The candidate, credential revocations, replay reservations and audit
    /// commit as one worker transaction; no supplied wall timestamp is trusted.
    pub async fn confirm_clock_recovery(
        &self,
        admin: PrincipalId,
        recovery_id: Uuid,
        candidate: ClockRecoveryCandidate,
    ) -> Result<ClockRecoveryReceipt, StorageError> {
        self.confirm_clock_with_observer(admin, recovery_id, candidate, || {})
            .await
    }

    pub(crate) async fn confirm_clock_with_observer(
        &self,
        admin: PrincipalId,
        recovery_id: Uuid,
        candidate: ClockRecoveryCandidate,
        after_commit: impl FnOnce() + Send + 'static,
    ) -> Result<ClockRecoveryReceipt, StorageError> {
        let clock = self.security_clock.clone();
        let after = clock.clone();
        let observed = Arc::new(Mutex::new(None));
        let committed_observation = Arc::clone(&observed);
        let mut options = self.default_options();
        options.execution_timeout = RECOVERY_EXECUTION_BUDGET;
        self.write_tx_with_post_commit_observer(options, move |tx| {
            let (floor, generation, wall, monotonic) = clock.blocked_forward_sample(tx)?;
            if floor != candidate.previous_floor_ms || generation != candidate.generation {
                return Err(preview_changed());
            }
            let elapsed = monotonic.checked_sub(candidate.monotonic).ok_or_else(preview_changed)?;
            let wall_elapsed = u64::try_from(wall - candidate.proposed_ms)
                .map(Duration::from_millis)
                .map_err(|_| preview_changed())?;
            if elapsed > PREVIEW_LIFETIME || elapsed.abs_diff(wall_elapsed) > PREVIEW_DRIFT {
                return Err(preview_changed());
            }
            date(tx, wall)?;
            let generation = generation.checked_add(1).filter(|n| *n <= MAX_GENERATION)
                .ok_or_else(|| StorageError::Conflict("write generation exhausted".to_owned()))?;
            let until = wall.checked_add(PRESERVE_MS).ok_or(StorageError::ClockUnavailable)?;
            let extended_blocks = count(tx.execute(
                "UPDATE memory_replay_blocks SET expires_at_ms = max(expires_at_ms, ?1)
                 WHERE expires_at_ms > ?2",
                params![until, floor],
            ).map_err(db)?)?;
            {
                // Read one old receipt at a time. Write only to the separate
                // marker table while this cursor is open; the source receipts
                // are not removed until the entire scan succeeds.
                let mut statement = tx.prepare(
                    "SELECT project_id, principal_id, operation, idempotency_key FROM memory_write_receipts",
                ).map_err(db)?;
                let mut rows = statement.query([]).map_err(db)?;
                while let Some(row) = rows.next().map_err(db)? {
                    let project: String = row.get(0).map_err(db)?;
                    let principal: String = row.get(1).map_err(db)?;
                    let operation: String = row.get(2).map_err(db)?;
                    let key: String = row.get(3).map_err(db)?;
                    let key_mac = fingerprint(tx, &project, &principal, &operation, &key)?;
                    tx.execute(
                        "INSERT INTO memory_replay_blocks VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(project_id, principal_id, operation, key_mac)
                         DO UPDATE SET expires_at_ms = max(expires_at_ms, excluded.expires_at_ms)",
                        params![project, principal, operation, key_mac.as_slice(), until],
                    ).map_err(db)?;
                }
            }
            let quarantined_receipts = count(tx.execute("DELETE FROM memory_write_receipts", []).map_err(db)?)?;
            let revoked_agents = count(tx.execute(
                "UPDATE identity_agent_credentials SET revoked_at_ms = ?1 WHERE revoked_at_ms IS NULL",
                [wall],
            ).map_err(db)?)?;
            let changed = tx.execute(
                "UPDATE security_clock SET last_accepted_ms = ?1, write_generation = ?2
                 WHERE singleton = 1 AND last_accepted_ms = ?3 AND write_generation = ?4",
                params![wall, generation, floor, candidate.generation],
            ).map_err(db)?;
            if changed != 1 {
                return Err(preview_changed());
            }
            tx.execute(
                "INSERT INTO clock_recovery_events(write_generation, recovery_id, admin_id, previous_floor_ms,
                     accepted_wall_ms, revoked_agents, quarantined_receipts, extended_blocks)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![generation, recovery_id.to_string(), admin.0.to_string(), floor, wall,
                    revoked_agents, quarantined_receipts, extended_blocks],
            ).map_err(db)?;
            *observed.lock().unwrap_or_else(|e| e.into_inner()) = Some((wall, monotonic));
            Ok(ClockRecoveryReceipt {
                recovery_id, previous_floor_ms: floor, accepted_wall_ms: wall, write_generation: generation,
                revoked_agents, quarantined_receipts, extended_blocks,
            })
        }, move || {
            if let Some((wall, monotonic)) = committed_observation.lock().unwrap_or_else(|e| e.into_inner()).take() {
                after.set_anchor_after_commit(wall, monotonic);
            }
            after_commit();
        }).await
    }

    pub async fn clock_recovery_status(
        &self,
        recovery_id: Option<Uuid>,
    ) -> Result<(i64, Option<ClockRecoveryReceipt>), StorageError> {
        let clock = self.security_clock.clone();
        self.read(move |conn| {
            let (_, generation) = clock.floor(conn)?;
            let receipt = conn
                .query_row(
                    "SELECT recovery_id, previous_floor_ms, accepted_wall_ms, write_generation,
                        revoked_agents, quarantined_receipts, extended_blocks
                 FROM clock_recovery_events WHERE (?1 IS NULL OR recovery_id = ?1)
                 ORDER BY write_generation DESC LIMIT 1",
                    [recovery_id.map(|id| id.to_string())],
                    |row| {
                        Ok(ClockRecoveryReceipt {
                            recovery_id: id(row, 0)?,
                            previous_floor_ms: row.get(1)?,
                            accepted_wall_ms: row.get(2)?,
                            write_generation: row.get(3)?,
                            revoked_agents: row.get(4)?,
                            quarantined_receipts: row.get(5)?,
                            extended_blocks: row.get(6)?,
                        })
                    },
                )
                .optional()
                .map_err(db)?;
            Ok((generation, receipt))
        })
        .await
    }
}

fn date(conn: &Connection, millis: i64) -> Result<String, StorageError> {
    conn.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')",
        [millis],
        |row| row.get::<_, Option<String>>(0),
    )
    .map_err(db)?
    .ok_or(StorageError::ClockUnavailable)
}

fn db(error: rusqlite::Error) -> StorageError {
    StorageError::from_rusqlite(error)
}

fn preview_changed() -> StorageError {
    StorageError::Conflict("clock recovery preview is stale; review a new preview".to_owned())
}

fn count(affected: usize) -> Result<i64, StorageError> {
    i64::try_from(affected).map_err(|_| {
        StorageError::IntegrityFailure("clock recovery count exceeds storage range".to_owned())
    })
}
