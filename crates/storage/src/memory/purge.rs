use mnemosyne_protocol::identity::MemoryPurgeTombstone;

use super::*;

const MAX_PURGE_RECEIPTS: u32 = 4096;

impl StorageHandle {
    /// Clear a scoped, reviewed soft-deleted revision via the local admin path.
    /// The tombstone also enforces the database admin actor foreign key.
    pub async fn purge_deleted_memory(
        &self,
        admin: PrincipalId,
        project_id: ProjectId,
        memory_id: MemoryId,
        expected_revision: Revision,
        write_generation: i64,
    ) -> Result<MemoryPurgeTombstone, StorageError> {
        let expected = sqlite_revision(expected_revision)?;
        self.write_at_security_time(MEMORY_OPTIONS, move |tx, now| {
            let project = project_id.0.to_string();
            let memory = memory_id.0.to_string();
            let generation: i64 = tx.query_row(
                "SELECT write_generation FROM security_clock WHERE singleton = 1",
                [], |row| row.get(0),
            ).map_err(db)?;
            crate::clock_recovery::check_generation(Some(write_generation), generation)?;
            let (state, current) = tx.query_row(
                "SELECT status, current_revision FROM memories WHERE project_id = ?1 AND memory_id = ?2",
                params![project, memory],
                |row| Ok((row.get::<_, String>(0)?, row_revision(row, 1)?)),
            ).optional().map_err(db)?.ok_or(StorageError::NotFound)?;
            if state != "deleted" {
                return Err(StorageError::Conflict("Purge requires soft-deleted memory".to_owned()));
            }
            if current != expected_revision {
                return Err(StorageError::RevisionConflict { current_revision: current });
            }
            let safe: bool = tx.query_row(
                "SELECT (SELECT secure_delete FROM pragma_secure_delete) = 1
                 AND coalesce((SELECT v FROM memory_fts_config WHERE k = 'secure-delete'), 0) = 1",
                [], |row| row.get(0),
            ).map_err(db)?;
            if !safe {
                return Err(StorageError::IntegrityFailure("SQLite or index secure deletion is disabled".to_owned()));
            }
            let retained = {
                let mut statement = tx.prepare(
                    "SELECT principal_id, operation, idempotency_key FROM memory_write_receipts
                     WHERE project_id = ?1 AND memory_id = ?2 LIMIT ?3",
                ).map_err(db)?;
                statement.query_map(params![project, memory, MAX_PURGE_RECEIPTS + 1], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                }).map_err(db)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
            };
            if retained.len() > MAX_PURGE_RECEIPTS as usize {
                return Err(StorageError::Conflict("Purge retention budget exceeded".to_owned()));
            }
            let until = now.checked_add(RECEIPT_TTL_MS).ok_or(StorageError::ClockUnavailable)?;
            for (principal, operation, key) in retained {
                let key_mac = crate::replay_guard::fingerprint(tx, &project, &principal, &operation, &key)?;
                tx.execute(
                    "INSERT INTO memory_replay_blocks VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(project_id, principal_id, operation, key_mac)
                     DO UPDATE SET expires_at_ms = max(expires_at_ms, excluded.expires_at_ms)",
                    params![project, principal, operation, key_mac.as_slice(), until],
                ).map_err(db)?;
            }
            search::remove(tx, &project, &memory)?;
            tx.execute("DELETE FROM memory_write_receipts WHERE project_id = ?1 AND memory_id = ?2",
                params![project, memory]).map_err(db)?;
            tx.execute("DELETE FROM memory_revisions WHERE project_id = ?1 AND memory_id = ?2",
                params![project, memory]).map_err(db)?;
            let deleted = tx.execute(
                "DELETE FROM memories WHERE project_id = ?1 AND memory_id = ?2
                 AND status = 'deleted' AND current_revision = ?3",
                params![project, memory, expected],
            ).map_err(db)?;
            if deleted != 1 {
                return Err(StorageError::Conflict("memory changed during Purge".to_owned()));
            }
            tx.execute("DELETE FROM memory_audit_events WHERE project_id = ?1 AND memory_id = ?2",
                params![project, memory]).map_err(db)?;
            tx.execute(
                "INSERT INTO memory_audit_events(project_id, memory_id, actor_id, operation, occurred_at_ms)
                 VALUES (?1, ?2, ?3, 'memory_purge', ?4)",
                params![project, memory, admin.0.to_string(), now],
            ).map_err(db)?;
            tx.execute(
                "INSERT INTO memory_erasure_tombstones(project_id, memory_id, actor_id, occurred_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![project, memory, admin.0.to_string(), now],
            ).map_err(db)?;
            Ok(MemoryPurgeTombstone { project_id, memory_id, actor_id: admin, occurred_at_ms: now })
        }, None).await
    }

    pub async fn memory_purge_status(
        &self,
        project_id: ProjectId,
        memory_id: MemoryId,
    ) -> Result<Option<MemoryPurgeTombstone>, StorageError> {
        self.read(move |conn| {
            conn.query_row(
                "SELECT actor_id, occurred_at_ms FROM memory_erasure_tombstones
                 WHERE project_id = ?1 AND memory_id = ?2",
                params![project_id.0.to_string(), memory_id.0.to_string()],
                |row| {
                    Ok(MemoryPurgeTombstone {
                        project_id,
                        memory_id,
                        actor_id: PrincipalId(id(row, 0)?),
                        occurred_at_ms: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(db)
        })
        .await
    }
}
