use mnemosyne_protocol::{
    CredentialBackendKind,
    identity::{
        AgentIssuanceInfo, AgentIssuancePage, AgentIssuanceState, CredentialId, PrincipalId,
    },
};
use rusqlite::{OptionalExtension, Row, params};

use crate::{
    StorageError, StorageHandle,
    identity::{audit, db, id, insert_agent_credential},
};

const MAX_UNRESOLVED: u32 = 128;
const MAX_CLEANED: u32 = 128;
const PAGE_SIZE: u16 = 32;

pub struct AgentIssuancePlan {
    pub admin: PrincipalId,
    pub principal: PrincipalId,
    pub credential: CredentialId,
    pub data_dir_id: String,
    pub backend: CredentialBackendKind,
    pub ttl_seconds: u32,
}

fn backend_name(backend: CredentialBackendKind) -> Result<&'static str, StorageError> {
    match backend {
        CredentialBackendKind::OsKeyring => Ok("os_keyring"),
        CredentialBackendKind::ProtectedSecretFile => Ok("protected_file"),
        CredentialBackendKind::EnvOverride => Err(StorageError::InvalidArgument(
            "invalid agent backend".into(),
        )),
    }
}

fn decode_backend(backend: &str) -> rusqlite::Result<CredentialBackendKind> {
    match backend {
        "os_keyring" => Ok(CredentialBackendKind::OsKeyring),
        "protected_file" => Ok(CredentialBackendKind::ProtectedSecretFile),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn intent_info(row: &Row<'_>) -> rusqlite::Result<AgentIssuanceInfo> {
    let state = match row.get::<_, String>(5)?.as_str() {
        "incomplete" => AgentIssuanceState::Incomplete,
        "cleanup_pending" => AgentIssuanceState::CleanupPending,
        "cleaned" => AgentIssuanceState::Cleaned,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(AgentIssuanceInfo {
        credential_id: CredentialId(id(row, 0)?),
        principal_id: Some(PrincipalId(id(row, 1)?)),
        credential_backend: Some(decode_backend(&row.get::<_, String>(2)?)?),
        data_dir_id: Some(row.get(3)?),
        started_at_ms: Some(row.get(4)?),
        issued_at_ms: None,
        expires_at_ms: None,
        revoked_at_ms: None,
        state,
    })
}

impl StorageHandle {
    /// Must complete before any provider call that could write this selector.
    pub async fn begin_agent_issuance(&self, plan: AgentIssuancePlan) -> Result<(), StorageError> {
        let backend = backend_name(plan.backend)?;
        if !(1..=2_592_000).contains(&plan.ttl_seconds) {
            return Err(StorageError::InvalidArgument(
                "invalid agent credential lifetime".into(),
            ));
        }
        self.write_at_security_time(self.default_options(), move |tx, now| {
            let at_capacity: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_agent_issuances
                  WHERE state <> 'cleaned' LIMIT 1 OFFSET ?1)",
                [MAX_UNRESOLVED - 1],
                |row| row.get(0),
            ).map_err(db)?;
            if at_capacity {
                return Err(StorageError::Conflict("resolve outstanding agent credential issuances first".into()));
            }
            let selector = plan.credential.0.to_string();
            let already_issued: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_agent_credentials WHERE credential_id = ?1)",
                [&selector], |row| row.get(0),
            ).map_err(db)?;
            if already_issued {
                return Err(StorageError::Conflict("agent credential selector already issued".into()));
            }
            let written = tx.execute(
                "INSERT INTO identity_agent_issuances(credential_id, principal_id, admin_id,
                     data_dir_id, backend, ttl_seconds, started_at_ms, state)
                 SELECT ?1, agent.principal_id, admin.principal_id, ?4, ?5, ?6, ?7, 'incomplete'
                   FROM identity_agents agent, identity_principals admin
                   WHERE agent.principal_id = ?2 AND admin.principal_id = ?3 AND admin.kind = 'admin'",
                params![selector, plan.principal.0.to_string(), plan.admin.0.to_string(),
                     plan.data_dir_id, backend, plan.ttl_seconds, now],
            ).map_err(db)?;
            if written != 1 { return Err(StorageError::NotFound); }
            Ok(())
        }, None).await
    }

    /// The caller must have definitive evidence that no write was attempted in
    /// the former backend. The replacement write is not allowed until this commits.
    pub async fn retarget_prewrite_unavailable_agent_issuance(
        &self,
        admin: PrincipalId,
        credential: CredentialId,
    ) -> Result<(), StorageError> {
        self.write_tx(move |tx| {
            let changed = tx
                .execute(
                    "UPDATE identity_agent_issuances SET backend = 'protected_file'
                 WHERE credential_id = ?1 AND admin_id = ?2
                   AND backend = 'os_keyring' AND state = 'incomplete'",
                    params![credential.0.to_string(), admin.0.to_string()],
                )
                .map_err(db)?;
            if changed != 1 {
                return Err(StorageError::Conflict(
                    "agent issuance cannot change backend".into(),
                ));
            }
            Ok(())
        })
        .await
    }

    /// A verified provider delivery is recorded with the verifier and original
    /// admin audit in the same transaction. A fenced operation cannot authorize.
    pub async fn commit_agent_issuance(
        &self,
        admin: PrincipalId,
        credential: CredentialId,
        verifier: [u8; 32],
        backend: CredentialBackendKind,
    ) -> Result<i64, StorageError> {
        let backend = backend_name(backend)?;
        self.write_at_security_time(
            self.default_options(),
            move |tx, issued| {
                let selector = credential.0.to_string();
                let (principal, ttl): (PrincipalId, u32) = tx
                    .query_row(
                        "SELECT principal_id, ttl_seconds FROM identity_agent_issuances
                  WHERE credential_id = ?1 AND admin_id = ?2 AND backend = ?3
                    AND state = 'incomplete'",
                        params![selector, admin.0.to_string(), backend],
                        |row| Ok((PrincipalId(id(row, 0)?), row.get(1)?)),
                    )
                    .optional()
                    .map_err(db)?
                    .ok_or_else(|| {
                        StorageError::Conflict("agent issuance is not open for commit".into())
                    })?;
                let expires = issued
                    .checked_add(i64::from(ttl) * 1000)
                    .ok_or(StorageError::ClockUnavailable)?;
                insert_agent_credential(
                    tx, principal, credential, verifier, backend, issued, expires,
                )?;
                audit(tx, admin, "issue_credential", credential.0, None)?;
                tx.execute(
                    "DELETE FROM identity_agent_issuances WHERE credential_id = ?1",
                    [&selector],
                )
                .map_err(db)?;
                Ok(expires)
            },
            None,
        )
        .await
    }

    /// Historical commit status, deliberately not a liveness/provider query.
    pub async fn agent_issuance_status(
        &self,
        credential: CredentialId,
    ) -> Result<AgentIssuanceInfo, StorageError> {
        self.read(move |conn| {
            let selector = credential.0.to_string();
            if let Some(row) = conn
                .query_row(
                    "SELECT principal_id, backend, issued_at_ms, expires_at_ms, revoked_at_ms
                   FROM identity_agent_credentials WHERE credential_id = ?1",
                    [&selector],
                    |row| {
                        Ok(AgentIssuanceInfo {
                            credential_id: credential,
                            principal_id: Some(PrincipalId(id(row, 0)?)),
                            credential_backend: Some(decode_backend(&row.get::<_, String>(1)?)?),
                            data_dir_id: None,
                            started_at_ms: None,
                            issued_at_ms: Some(row.get(2)?),
                            expires_at_ms: Some(row.get(3)?),
                            revoked_at_ms: row.get(4)?,
                            state: AgentIssuanceState::Committed,
                        })
                    },
                )
                .optional()
                .map_err(db)?
            {
                return Ok(row);
            }
            Ok(conn
                .query_row(
                    "SELECT credential_id, principal_id, backend, data_dir_id, started_at_ms, state
                   FROM identity_agent_issuances WHERE credential_id = ?1",
                    [&selector],
                    intent_info,
                )
                .optional()
                .map_err(db)?
                .unwrap_or(AgentIssuanceInfo {
                    credential_id: credential,
                    principal_id: None,
                    credential_backend: None,
                    data_dir_id: None,
                    started_at_ms: None,
                    issued_at_ms: None,
                    expires_at_ms: None,
                    revoked_at_ms: None,
                    state: AgentIssuanceState::Unknown,
                }))
        })
        .await
    }

    /// Only outstanding operations and retained cleanup receipts; existing
    /// list-agent-credentials already pages committed issues for the principal.
    pub async fn list_agent_issuances(
        &self,
        principal: PrincipalId,
        after: Option<CredentialId>,
    ) -> Result<AgentIssuancePage, StorageError> {
        self.read(move |conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT credential_id, principal_id, backend, data_dir_id, started_at_ms, state
                   FROM identity_agent_issuances WHERE principal_id = ?1 AND credential_id > ?2
                 ORDER BY credential_id LIMIT ?3",
                )
                .map_err(db)?;
            let mut items = stmt
                .query_map(
                    params![
                        principal.0.to_string(),
                        after.map(|id| id.0.to_string()).unwrap_or_default(),
                        PAGE_SIZE + 1
                    ],
                    intent_info,
                )
                .map_err(db)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db)?;
            let more = items.len() > usize::from(PAGE_SIZE);
            items.truncate(usize::from(PAGE_SIZE));
            Ok(AgentIssuancePage {
                next_after_credential_id: items
                    .last()
                    .filter(|_| more)
                    .map(|row| row.credential_id),
                items,
            })
        })
        .await
    }

    /// A confirmed administrator action fences the previously recorded slot.
    /// No provider removal may be requested before this transaction succeeds.
    /// A credential row (even expired/revoked) protects its legitimate history.
    pub async fn begin_unissued_agent_cleanup(
        &self,
        admin: PrincipalId,
        credential: CredentialId,
        data_dir_id: String,
    ) -> Result<Option<CredentialBackendKind>, StorageError> {
        self.write_tx(move |tx| {
            let selector = credential.0.to_string();
            let committed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_agent_credentials WHERE credential_id = ?1)",
                [&selector], |row| row.get(0),
            ).map_err(db)?;
            if committed {
                return Err(StorageError::Conflict(
                    "issued credentials require normal revocation".into(),
                ));
            }
            let (backend, state) = tx
                .query_row(
                    "SELECT backend, state FROM identity_agent_issuances
                   WHERE credential_id = ?1 AND admin_id = ?2 AND data_dir_id = ?3",
                    params![selector, admin.0.to_string(), data_dir_id],
                    |row| {
                        Ok((
                            decode_backend(&row.get::<_, String>(0)?)?,
                            row.get::<_, String>(1)?,
                        ))
                    },
                )
                .optional()
                .map_err(db)?
                .ok_or(StorageError::NotFound)?;
            if state == "cleaned" {
                return Ok(None);
            }
            tx.execute(
                "UPDATE identity_agent_issuances SET state = 'cleanup_pending'
                            WHERE credential_id = ?1",
                [&selector],
            )
            .map_err(db)?;
            Ok(Some(backend))
        })
        .await
    }

    pub async fn finish_unissued_agent_cleanup(
        &self,
        admin: PrincipalId,
        credential: CredentialId,
    ) -> Result<(), StorageError> {
        self.write_tx(move |tx| {
            let changed = tx
                .execute(
                    // Retain this just-completed receipt even if its issuance
                    // was older than the entire cleaned-receipt window.
                    "UPDATE identity_agent_issuances SET state = 'cleaned',
                       issue_seq = (SELECT max(issue_seq) + 1 FROM identity_agent_issuances)
                   WHERE credential_id = ?1 AND admin_id = ?2 AND state = 'cleanup_pending'",
                    params![credential.0.to_string(), admin.0.to_string()],
                )
                .map_err(db)?;
            if changed != 1 {
                return Err(StorageError::Conflict(
                    "agent issuance cleanup is not pending".into(),
                ));
            }
            tx.execute(
                "DELETE FROM identity_agent_issuances WHERE issue_seq IN (
                   SELECT issue_seq FROM identity_agent_issuances WHERE state = 'cleaned'
                   ORDER BY issue_seq DESC LIMIT -1 OFFSET ?1)",
                [MAX_CLEANED],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
    }
}
