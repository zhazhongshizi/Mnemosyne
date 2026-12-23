use std::time::Duration;

use mnemosyne_protocol::{identity::ProjectId, write_guard::WriteOperation};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use uuid::Uuid;

use crate::{
    StorageError,
    clock::{PermitDeadline, SecurityClock},
    identity::{AuthenticatedAgent, db},
    replay_guard::fingerprint,
};

mod admin;
pub(crate) mod overview;
pub(crate) mod reader;

const RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

pub(crate) fn protection_time(
    conn: &Connection,
    project: &str,
) -> Result<Option<i64>, StorageError> {
    conn.query_row(
        "SELECT enabled_at_ms FROM project_write_protection WHERE project_id = ?1",
        [project],
        |row| row.get(0),
    )
    .optional()
    .map_err(db)
}

pub(crate) struct ActivePermit {
    pub(crate) id: String,
    pub(crate) deadline: PermitDeadline,
}

pub(crate) fn authorize(
    tx: &Transaction<'_>,
    clock: &SecurityClock,
    instance: Uuid,
    project: ProjectId,
    agent: AuthenticatedAgent,
    operation: WriteOperation,
) -> Result<Option<ActivePermit>, StorageError> {
    let project = project.0.to_string();
    if protection_time(tx, &project)?.is_none() {
        return Ok(None);
    }
    if clock.permit_fault() {
        return Err(StorageError::ClockUnavailable);
    }
    let permit = tx.query_row(
        "SELECT p.permit_id, p.expires_at_ms, p.monotonic_cutoff_ms, ops.max_writes
         FROM project_write_permits p
         JOIN identity_agent_credentials c ON c.credential_id = p.credential_id
           AND c.principal_id = p.principal_id AND c.credential_kind = 'legacy'
         JOIN identity_project_grants g USING(project_id, principal_id, auth_version)
         JOIN security_clock t ON t.write_generation = p.write_generation
         LEFT JOIN project_write_permit_ops ops ON ops.permit_id = p.permit_id AND ops.operation = ?5
         WHERE p.project_id = ?1 AND p.principal_id = ?2 AND p.credential_id = ?3
           AND p.daemon_instance_id = ?4 AND p.closed_reason IS NULL AND g.scope = 'write'",
        params![project, agent.principal_id.0.to_string(), agent.credential_id.0.to_string(), instance.to_string(), operation.as_str()],
        |row| Ok((row.get::<_, String>(0)?, PermitDeadline {
            wall_ms: row.get(1)?, monotonic_ms: row.get(2)?,
        }, row.get::<_, Option<u32>>(3)?)),
    ).optional().map_err(db)?.ok_or(StorageError::WritePermitRequired)?;
    clock.check_permit_deadline(permit.1)?;
    if permit.2.is_none() {
        return Err(StorageError::WriteOperationDenied);
    }
    Ok(Some(ActivePermit {
        id: permit.0,
        deadline: permit.1,
    }))
}

pub(crate) fn charge(
    tx: &Transaction<'_>,
    permit: &ActivePermit,
    operation: WriteOperation,
    cost: u32,
) -> Result<(), StorageError> {
    let changed = tx.execute(
        "UPDATE project_write_permits SET used_writes = used_writes + 1, used_bytes = used_bytes + ?2
         WHERE permit_id = ?1 AND closed_reason IS NULL AND used_writes < max_writes
           AND ?2 <= max_bytes_per_write AND ?2 <= max_total_bytes - used_bytes",
        params![permit.id, cost],
    ).map_err(db)?;
    if changed != 1 {
        return Err(StorageError::WriteBudgetExceeded);
    }
    let changed = tx
        .execute(
            "UPDATE project_write_permit_ops SET used_writes = used_writes + 1
         WHERE permit_id = ?1 AND operation = ?2 AND used_writes < max_writes",
            params![permit.id, operation.as_str()],
        )
        .map_err(db)?;
    if changed == 1 {
        Ok(())
    } else {
        Err(StorageError::WriteBudgetExceeded)
    }
}

pub(crate) struct WriteKey<'a> {
    pub(crate) project: &'a str,
    pub(crate) principal: &'a str,
    pub(crate) operation: &'a str,
    pub(crate) raw: &'a str,
}

pub(crate) struct KeyEvidence {
    pub(crate) permit_id: Option<String>,
    pub(crate) charged_bytes: Option<u32>,
    pub(crate) committed_at_ms: Option<i64>,
    pub(crate) instance: Option<String>,
}

impl WriteKey<'_> {
    fn mac(&self, conn: &Connection) -> Result<[u8; 32], StorageError> {
        fingerprint(conn, self.project, self.principal, self.operation, self.raw)
    }

    pub(crate) fn evidence(&self, conn: &Connection) -> Result<Option<KeyEvidence>, StorageError> {
        let stored = conn.query_row(
            "SELECT o.permit_id, o.charged_bytes, o.committed_at_ms, p.daemon_instance_id,
                    r.idempotency_key IS NOT NULL AND o.permit_id IS NOT NULL
                    AND (r.permit_id IS NOT o.permit_id OR r.committed_at_ms <> o.committed_at_ms)
             FROM protected_write_keys k
             LEFT JOIN protected_write_outcomes o USING(project_id, principal_id, operation, key_mac)
             LEFT JOIN project_write_permits p ON p.permit_id = o.permit_id
             LEFT JOIN memory_write_receipts r ON (r.project_id,r.principal_id,r.operation,r.idempotency_key)
                  = (k.project_id,k.principal_id,k.operation,?5)
             WHERE k.project_id=?1 AND k.principal_id=?2 AND k.operation=?3 AND k.key_mac=?4",
            params![self.project, self.principal, self.operation, self.mac(conn)?.as_slice(), self.raw],
            |row| Ok((KeyEvidence {permit_id: row.get(0)?, charged_bytes: row.get(1)?,
                committed_at_ms: row.get(2)?, instance: row.get(3)?}, row.get::<_,bool>(4)?)),
        ).optional().map_err(db)?;
        match stored {
            Some((_, true)) => Err(StorageError::IntegrityFailure(
                "protected write evidence is inconsistent".into(),
            )),
            Some((value, false)) => Ok(Some(value)),
            None => Ok(None),
        }
    }

    pub(crate) fn record(
        &self,
        tx: &Transaction<'_>,
        permit: &ActivePermit,
        cost: u32,
        now: i64,
    ) -> Result<(), StorageError> {
        let mac = self.mac(tx)?;
        tx.execute(
            "INSERT INTO protected_write_keys VALUES (?1,?2,?3,?4)",
            params![self.project, self.principal, self.operation, mac.as_slice()],
        )
        .map_err(db)?;
        tx.execute(
            "INSERT INTO protected_write_outcomes VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                self.project,
                self.principal,
                self.operation,
                mac.as_slice(),
                permit.id,
                cost,
                now
            ],
        )
        .map_err(db)?;
        Ok(())
    }
}

pub(crate) fn cleanup(tx: &Transaction<'_>, now: i64, boot: Uuid) -> Result<(), StorageError> {
    let cutoff = now.saturating_sub(RETENTION_MS);
    let boot = boot.to_string();
    let statements = [
        ("UPDATE project_write_permits SET closed_reason='daemon_restarted',closed_at_ms=?1
            WHERE rowid IN (SELECT rowid FROM project_write_permits WHERE closed_reason IS NULL
            AND daemon_instance_id<>?2 LIMIT 32)", params![now, boot]),
        ("UPDATE project_write_permits SET closed_reason='expired',closed_at_ms=?1
            WHERE rowid IN (SELECT rowid FROM project_write_permits WHERE closed_reason IS NULL
             AND expires_at_ms<=?1 LIMIT 32)", params![now]),
        ("UPDATE project_write_permits SET closed_at_ms=?1 WHERE rowid IN
            (SELECT rowid FROM project_write_permits WHERE closed_reason IS NOT NULL AND closed_at_ms IS NULL LIMIT 32)", params![now]),
        ("UPDATE write_guard_admin_events SET occurred_at_ms=?1 WHERE event_id IN
            (SELECT event_id FROM write_guard_admin_events WHERE occurred_at_ms IS NULL LIMIT 32)", params![now]),
        ("DELETE FROM protected_write_outcomes WHERE rowid IN
            (SELECT rowid FROM protected_write_outcomes WHERE committed_at_ms<=?1 ORDER BY committed_at_ms LIMIT 32)", params![cutoff]),
        ("DELETE FROM write_guard_admin_events WHERE event_id IN
            (SELECT event_id FROM write_guard_admin_events WHERE occurred_at_ms<=?1 ORDER BY occurred_at_ms LIMIT 32)", params![cutoff]),
        ("DELETE FROM project_write_permits WHERE permit_id IN (
            SELECT p.permit_id FROM project_write_permits p WHERE p.closed_reason IS NOT NULL AND p.closed_at_ms<=?1
              AND NOT EXISTS (SELECT 1 FROM protected_write_outcomes o WHERE o.permit_id=p.permit_id)
              AND NOT EXISTS (SELECT 1 FROM memory_write_receipts r WHERE r.permit_id=p.permit_id)
              AND NOT EXISTS (SELECT 1 FROM write_guard_admin_events e WHERE e.permit_id=p.permit_id)
            ORDER BY closed_at_ms LIMIT 32)", params![cutoff]),
        ("DELETE FROM write_permit_credential_uses WHERE credential_id IN (
            SELECT credential_id FROM identity_agent_credentials INDEXED BY write_permit_credentials_expiry
            WHERE expires_at_ms<=?1 AND credential_id IN (SELECT credential_id FROM write_permit_credential_uses)
            ORDER BY expires_at_ms LIMIT 32)", params![now]),
        ("DELETE FROM write_permit_credential_uses WHERE credential_id IN (
            SELECT credential_id FROM identity_agent_credentials WHERE revoked_at_ms IS NOT NULL
            AND credential_id IN (SELECT credential_id FROM write_permit_credential_uses) LIMIT 32)", params![]),
    ];
    for (sql, args) in statements {
        tx.execute(sql, args).map_err(db)?;
    }
    Ok(())
}

const ENABLE_OPTIONS: crate::RequestOptions =
    crate::RequestOptions::immediate_backpressure(Duration::from_secs(2), Duration::from_secs(15));
