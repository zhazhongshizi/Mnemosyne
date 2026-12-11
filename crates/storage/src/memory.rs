use std::time::Duration;

use mnemosyne_protocol::{
    identity::{
        AgentId, AgentProject, MemoryId, PrincipalId, ProjectId, Revision, Scope, SessionId,
    },
    memory::{
        ChangeMemoryState, CreateMemory, GetMemory, ListMemories, ListRevisions, MAX_BODY_BYTES,
        MAX_EVIDENCE_BYTES, MAX_KEY_BYTES, MAX_PAGE_SIZE, MAX_REASON_BYTES, MAX_TAG_BYTES,
        MAX_TAGS, MAX_TITLE_BYTES, MemoryContent, MemoryKind, MemoryPage, MemoryReceipt,
        MemoryRecord, MemorySummary, RevisionPage, RevisionSummary, UpdateMemory, WriteCheckpoint,
    },
    write_guard::WriteOperation,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::{
    RequestOptions, StorageError, StorageHandle,
    clock::{PermitDeadline, SecurityClock},
    identity::{AuthenticatedAgent, ProjectAccess, id, project_access},
    write_guard::{self, WriteKey},
};

const MEMORY_OPTIONS: RequestOptions = RequestOptions {
    enqueue_wait: Duration::ZERO,
    queue_timeout: Duration::from_secs(2),
    execution_timeout: Duration::from_secs(2),
};
const RECEIPT_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_REVISION: u64 = 9_007_199_254_740_991;
const INITIAL_REVISION: Revision = Revision::MIN;
// A soft admission ceiling on retained project revisions, not a byte quota.
// Leave data-reducing transitions and admin maintenance eligible at capacity.
const PROJECT_REVISION_LIMIT: u32 = 8192;

mod billing;
mod checkpoint;
mod evidence;
mod purge;
mod search;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Serialize)]
enum Transition {
    Archive,
    Delete,
    Reactivate,
}

impl Transition {
    fn operation(self) -> WriteOperation {
        match self {
            Self::Archive => WriteOperation::MemoryArchive,
            Self::Delete => WriteOperation::MemoryDelete,
            Self::Reactivate => WriteOperation::MemoryReactivate,
        }
    }

    fn target(self) -> &'static str {
        match self {
            Self::Archive => "archived",
            Self::Delete => "deleted",
            Self::Reactivate => "active",
        }
    }

    fn allows(self, status: &str) -> bool {
        matches!(
            (self, status),
            (Self::Archive, "active")
                | (Self::Delete, "active" | "archived")
                | (Self::Reactivate, "archived")
        )
    }
}

#[derive(Serialize)]
enum Mutation {
    Create(CreateMemory),
    Update(UpdateMemory),
    Transition(Transition, ChangeMemoryState),
    Checkpoint(WriteCheckpoint),
}

impl Mutation {
    fn key(&self) -> (ProjectId, WriteOperation, &str) {
        match self {
            Self::Create(request) => (
                request.project_id,
                WriteOperation::MemoryWrite,
                &request.idempotency_key,
            ),
            Self::Update(request) => (
                request.project_id,
                WriteOperation::MemoryUpdate,
                &request.idempotency_key,
            ),
            Self::Transition(action, request) => (
                request.project_id,
                action.operation(),
                &request.idempotency_key,
            ),
            Self::Checkpoint(request) => (
                request.project_id,
                WriteOperation::SessionCheckpoint,
                &request.idempotency_key,
            ),
        }
    }

    fn generation(&self) -> Option<i64> {
        match self {
            Self::Create(request) => request.write_generation,
            Self::Update(request) => request.write_generation,
            Self::Transition(_, request) => request.write_generation,
            Self::Checkpoint(request) => request.write_generation,
        }
    }

    fn prepare(&mut self) -> Result<[u8; 32], StorageError> {
        // Absent is wire-compatible with explicit epoch zero and preserves the
        // exact v6 canonical form for existing idempotency receipts.
        match self {
            Self::Create(request) if request.write_generation == Some(0) => {
                request.write_generation = None
            }
            Self::Update(request) if request.write_generation == Some(0) => {
                request.write_generation = None
            }
            Self::Transition(_, request) if request.write_generation == Some(0) => {
                request.write_generation = None
            }
            Self::Checkpoint(request) if request.write_generation == Some(0) => {
                request.write_generation = None
            }
            _ => {}
        }
        let (_, _, key) = self.key();
        validate_idempotency_key(key)?;
        match self {
            Self::Create(request) => {
                check_text(&request.content.title, MAX_TITLE_BYTES, false)?;
                check_text(&request.content.body, MAX_BODY_BYTES, true)?;
                check_evidence(request.content.evidence_ref.as_deref())?;
                normalize_tags(&mut request.content.tags)?;
            }
            Self::Update(request) => {
                check_revision(request.expected_revision)?;
                check_text(&request.reason, MAX_REASON_BYTES, false)?;
                let patch = &mut request.patch;
                if let Some(title) = &patch.title {
                    check_text(title, MAX_TITLE_BYTES, false)?;
                }
                if let Some(body) = &patch.body {
                    check_text(body, MAX_BODY_BYTES, true)?;
                }
                if let Some(tags) = &mut patch.tags {
                    normalize_tags(tags)?;
                }
                if let Some(evidence) = &patch.evidence_ref {
                    check_evidence(evidence.as_deref())?;
                }
            }
            Self::Transition(_, request) => {
                check_revision(request.expected_revision)?;
                check_text(&request.reason, MAX_REASON_BYTES, false)?;
            }
            Self::Checkpoint(request) => checkpoint::prepare(request)?,
        }
        let mut hash = Sha256::new();
        hash.update(b"mnemosyne memory request v1\0");
        hash.update(serde_json::to_vec(self).map_err(|_| invalid("invalid memory request"))?);
        Ok(hash.finalize().into())
    }
}

pub(crate) fn validate_idempotency_key(key: &str) -> Result<(), StorageError> {
    if key.is_empty()
        || key.len() > MAX_KEY_BYTES
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
    {
        return Err(invalid("invalid idempotency key"));
    }
    Ok(())
}

fn invalid(message: &str) -> StorageError {
    StorageError::InvalidArgument(message.to_owned())
}

fn db(error: rusqlite::Error) -> StorageError {
    StorageError::from_rusqlite(error)
}

fn check_text(value: &str, limit: usize, multiline: bool) -> Result<(), StorageError> {
    if value.trim().is_empty()
        || value.len() > limit
        || value
            .chars()
            .any(|c| c.is_control() && !(multiline && matches!(c, '\n' | '\r' | '\t')))
    {
        return Err(invalid(
            "memory text is empty, oversized or contains disallowed control characters",
        ));
    }
    Ok(())
}

fn check_evidence(value: Option<&str>) -> Result<(), StorageError> {
    if let Some(value) = value {
        check_text(value, MAX_EVIDENCE_BYTES, false)?;
    }
    Ok(())
}

fn normalize_tags(tags: &mut [String]) -> Result<(), StorageError> {
    if tags.len() > MAX_TAGS {
        return Err(invalid("too many tags"));
    }
    for tag in tags.iter() {
        check_text(tag, MAX_TAG_BYTES, false)?;
    }
    tags.sort_unstable();
    if tags.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("tags must be distinct"));
    }
    Ok(())
}

fn check_revision(revision: Revision) -> Result<Revision, StorageError> {
    if revision.get() > MAX_REVISION {
        return Err(invalid("revision exceeds the supported integer range"));
    }
    Ok(revision)
}

fn sqlite_revision(revision: Revision) -> Result<i64, StorageError> {
    i64::try_from(check_revision(revision)?.get())
        .map_err(|_| invalid("revision exceeds the supported integer range"))
}

fn row_revision(row: &Row<'_>, column: usize) -> rusqlite::Result<Revision> {
    let value: i64 = row.get(column)?;
    u64::try_from(value)
        .ok()
        .and_then(Revision::new)
        .filter(|revision| revision.get() <= MAX_REVISION)
        .ok_or(rusqlite::Error::IntegralValueOutOfRange(column, value))
}

fn page_limit(limit: Option<u16>) -> Result<u16, StorageError> {
    let limit = limit.unwrap_or(8);
    if !(1..=MAX_PAGE_SIZE).contains(&limit) {
        return Err(invalid("page limit must be between 1 and 16"));
    }
    Ok(limit)
}

fn authorize(
    conn: &Connection,
    agent: AuthenticatedAgent,
    project: ProjectId,
    scope: Scope,
    now: i64,
) -> Result<AgentProject, StorageError> {
    match project_access(conn, agent, project, scope, now)? {
        ProjectAccess::Granted(grant) => Ok(grant),
        ProjectAccess::Unauthenticated => Err(StorageError::Unauthenticated),
        ProjectAccess::Forbidden => Err(StorageError::Forbidden),
    }
}

fn kind(row: &Row<'_>, column: usize) -> rusqlite::Result<MemoryKind> {
    match row.get::<_, String>(column)?.as_str() {
        "working" => Ok(MemoryKind::Working),
        "project" => Ok(MemoryKind::Project),
        "decision" => Ok(MemoryKind::Decision),
        "experience" => Ok(MemoryKind::Experience),
        "preference" => Ok(MemoryKind::Preference),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn revision_summary(row: &Row<'_>, offset: usize) -> rusqlite::Result<RevisionSummary> {
    Ok(RevisionSummary {
        revision: row_revision(row, offset)?,
        principal_id: PrincipalId(id(row, offset + 1)?),
        agent_id: AgentId(id(row, offset + 2)?),
        session_id: SessionId(id(row, offset + 3)?),
        source_kind: row.get(offset + 4)?,
        verification_status: row.get(offset + 5)?,
        committed_at_ms: row.get(offset + 6)?,
    })
}

fn read_memory(conn: &Connection, request: &GetMemory) -> Result<MemoryRecord, StorageError> {
    conn.query_row(
        "SELECT m.kind, m.status, m.current_revision,
            r.revision, r.principal_id, r.agent_id, r.session_id, r.source_kind, r.verification_status, r.committed_at_ms,
            r.title, r.body, r.tags_json, r.evidence_ref, r.reason
         FROM memories m JOIN memory_revision_views r ON (r.project_id, r.memory_id) = (m.project_id, m.memory_id)
         AND r.revision = coalesce(?3, m.current_revision)
         WHERE m.project_id = ?1 AND m.memory_id = ?2 AND m.status IN ('active','archived')",
        params![request.project_id.0.to_string(), request.memory_id.0.to_string(), request.revision.map(sqlite_revision).transpose()?],
        |row| {
            let tags: String = row.get(12)?;
            let tags = serde_json::from_str(&tags).map_err(|err|
                rusqlite::Error::FromSqlConversionFailure(12, rusqlite::types::Type::Text, Box::new(err)))?;
            Ok(MemoryRecord {
                project_id: request.project_id, memory_id: request.memory_id,
                kind: kind(row, 0)?, status: row.get(1)?, current_revision: row_revision(row, 2)?,
                source: revision_summary(row, 3)?,
                content: MemoryContent { title: row.get(10)?, body: row.get(11)?, tags, evidence_ref: row.get(13)? },
                reason: row.get(14)?,
            })
        },
    ).optional().map_err(db)?.ok_or(StorageError::NotFound)
}

fn write_revision(
    tx: &Transaction<'_>,
    grant: &AgentProject,
    receipt: &MemoryReceipt,
    content: MemoryContent,
    reason: Option<String>,
    lifecycle_status: &str,
) -> Result<(), StorageError> {
    let tags = serde_json::to_string(&content.tags).map_err(|_| invalid("invalid memory tags"))?;
    tx.execute(
        "INSERT INTO memory_revisions(project_id, memory_id, revision, title, body, tags_json, evidence_ref,
             reason, principal_id, agent_id, session_id, source_kind, verification_status, committed_at_ms, lifecycle_status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'agent_report', 'unverified', ?12, ?13)",
        params![grant.project.project_id.0.to_string(), receipt.memory_id.0.to_string(), sqlite_revision(receipt.revision)?,
            content.title, content.body, tags, content.evidence_ref, reason, grant.principal_id.0.to_string(),
            grant.agent_id.0.to_string(), grant.session_id.0.to_string(), receipt.committed_at_ms, lifecycle_status],
    ).map_err(db)?;
    Ok(())
}

fn ensure_project_revision_capacity(
    tx: &Transaction<'_>,
    project: &str,
) -> Result<(), StorageError> {
    // The primary key begins with project_id. Probe the Nth retained row
    // via that index instead of scanning/counting all projects or history.
    let full: bool = tx
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM memory_revisions WHERE project_id = ?1 LIMIT 1 OFFSET ?2
            )",
            params![project, PROJECT_REVISION_LIMIT - 1],
            |row| row.get(0),
        )
        .map_err(db)?;
    if full {
        return Err(StorageError::ProjectRevisionCapacity {
            limit: PROJECT_REVISION_LIMIT,
        });
    }
    Ok(())
}

struct WriteAdmission<'a> {
    clock: &'a SecurityClock,
    instance: Uuid,
    commit_check: &'a mut Option<PermitDeadline>,
}

fn apply_mutation(
    tx: &Transaction<'_>,
    agent: AuthenticatedAgent,
    mutation: Mutation,
    digest: [u8; 32],
    now: i64,
    admission: WriteAdmission<'_>,
) -> Result<MemoryReceipt, StorageError> {
    let (project_id, operation, key) = mutation.key();
    // The authenticated transport identity is never a capability to write. This
    // check runs after BEGIN IMMEDIATE and precedes all resource and replay reads.
    let grant = authorize(tx, agent, project_id, Scope::Write, now)?;
    crate::clock_recovery::check_generation(mutation.generation(), grant.write_generation)?;
    let permit = write_guard::authorize(
        tx,
        admission.clock,
        admission.instance,
        project_id,
        agent,
        operation,
    )?;
    *admission.commit_check = permit.as_ref().map(|permit| permit.deadline);
    let project = project_id.0.to_string();
    let principal = grant.principal_id.0.to_string();
    let operation_name = operation.as_str();
    let key = key.to_owned();
    let write_key = WriteKey {
        project: &project,
        principal: &principal,
        operation: operation_name,
        raw: &key,
    };
    crate::replay_guard::block_if_reserved(tx, &project, &principal, operation_name, &key, now)?;
    let stored = tx.query_row(
        "SELECT request_digest, memory_id, revision, committed_at_ms, expires_at_ms, permit_id
         FROM memory_write_receipts WHERE project_id=?1 AND principal_id=?2 AND operation=?3 AND idempotency_key=?4",
        params![project, principal, operation_name, key],
        |row| Ok((row.get::<_, [u8; 32]>(0)?, MemoryReceipt {
            memory_id: MemoryId(id(row, 1)?), revision: row_revision(row, 2)?, committed_at_ms: row.get(3)?,
        }, row.get::<_,i64>(4)?, row.get::<_,Option<String>>(5)?)),
    ).optional().map_err(db)?;
    if let Some(permit) = &permit {
        let evidence = write_key.evidence(tx)?;
        match (&stored, evidence) {
            (None, None) => {}
            (Some((_, receipt, expires, Some(id))), Some(evidence))
                if id == &permit.id && *expires > now =>
            {
                if evidence.permit_id.as_ref() != Some(id)
                    || evidence.committed_at_ms != Some(receipt.committed_at_ms)
                    || evidence.charged_bytes.is_none()
                    || now >= receipt.committed_at_ms.saturating_add(RECEIPT_TTL_MS)
                {
                    return Err(StorageError::IntegrityFailure(
                        "protected write receipt is inconsistent".into(),
                    ));
                }
            }
            (Some(_), None) => {
                return Err(StorageError::IntegrityFailure(
                    "protected write replay marker is missing".into(),
                ));
            }
            _ => return Err(StorageError::Conflict("idempotency key is reserved".into())),
        }
    }
    if let Some((stored_digest, receipt, _, _)) = stored.filter(|stored| stored.2 > now) {
        if !bool::from(stored_digest.ct_eq(&digest)) {
            return Err(StorageError::Conflict(
                "idempotency key already used for a different request".to_owned(),
            ));
        }
        let required_state = match &mutation {
            Mutation::Transition(action, _) => action.target(),
            _ => "active",
        };
        let valid_state: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM memories m JOIN memory_revisions r USING(project_id,memory_id)
             WHERE m.project_id=?1 AND m.memory_id=?2 AND m.status=?3 AND r.revision=?4)",
            params![project, receipt.memory_id.0.to_string(), required_state, sqlite_revision(receipt.revision)?],
            |row| row.get(0),
        ).map_err(db)?;
        if !valid_state {
            return Err(StorageError::Conflict(
                "memory is not in the receipt's applicable state".to_owned(),
            ));
        }
        return Ok(receipt);
    }
    let mut charged = 0;
    let mut bill = |cost| {
        if let Some(permit) = &permit {
            charged = cost;
            write_guard::charge(tx, permit, operation, charged)?;
        }
        Ok::<_, StorageError>(())
    };
    let receipt = match mutation {
        Mutation::Create(request) => {
            ensure_project_revision_capacity(tx, &project)?;
            bill(billing::logical_bytes(&request.content, None, 0, false))?;
            let receipt = MemoryReceipt {
                memory_id: MemoryId(Uuid::new_v4()),
                revision: INITIAL_REVISION,
                committed_at_ms: now,
            };
            tx.execute(
                "INSERT INTO memories(project_id, memory_id, kind, current_revision) VALUES (?1, ?2, ?3, ?4)",
                params![project, receipt.memory_id.0.to_string(), request.kind.as_str(), sqlite_revision(receipt.revision)?],
            ).map_err(db)?;
            write_revision(tx, &grant, &receipt, request.content, None, "active")?;
            receipt
        }
        Mutation::Update(request) => {
            let record = read_memory(
                tx,
                &GetMemory {
                    project_id,
                    memory_id: request.memory_id,
                    revision: None,
                },
            )?;
            if record.status != "active" {
                return Err(StorageError::Conflict(
                    "only active memory may be updated".to_owned(),
                ));
            }
            let is_checkpoint: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_checkpoints WHERE project_id = ?1 AND memory_id = ?2)",
                params![project, request.memory_id.0.to_string()], |row| row.get(0),
            ).map_err(db)?;
            if is_checkpoint {
                return Err(StorageError::Conflict(
                    "create a new manual checkpoint instead of rewriting a checkpoint".to_owned(),
                ));
            }
            if record.current_revision != request.expected_revision {
                return Err(StorageError::RevisionConflict {
                    current_revision: record.current_revision,
                });
            }
            let revision = record
                .current_revision
                .checked_add(1)
                .filter(|revision| revision.get() <= MAX_REVISION)
                .ok_or_else(|| StorageError::Conflict("revision sequence exhausted".to_owned()))?;
            let patch = request.patch;
            let mut content = record.content.clone();
            if let Some(title) = patch.title {
                content.title = title;
            }
            if let Some(body) = patch.body {
                content.body = body;
            }
            if let Some(tags) = patch.tags {
                content.tags = tags;
            }
            if let Some(evidence) = patch.evidence_ref {
                content.evidence_ref = evidence;
            }
            if content == record.content {
                return Err(invalid("memory patch does not change content"));
            }
            ensure_project_revision_capacity(tx, &project)?;
            bill(billing::logical_bytes(
                &content,
                Some(&request.reason),
                0,
                true,
            ))?;
            let receipt = MemoryReceipt {
                memory_id: request.memory_id,
                revision,
                committed_at_ms: now,
            };
            write_revision(
                tx,
                &grant,
                &receipt,
                content,
                Some(request.reason),
                "active",
            )?;
            let changed = tx.execute(
                "UPDATE memories SET current_revision = ?3 WHERE project_id = ?1 AND memory_id = ?2 AND current_revision = ?4",
                params![project, receipt.memory_id.0.to_string(), sqlite_revision(receipt.revision)?, sqlite_revision(request.expected_revision)?],
            ).map_err(db)?;
            if changed != 1 {
                return Err(StorageError::Conflict("memory revision changed".to_owned()));
            }
            receipt
        }
        Mutation::Checkpoint(request) => {
            ensure_project_revision_capacity(tx, &project)?;
            let content = checkpoint::content(&request)?;
            bill(billing::logical_bytes(
                &content,
                None,
                request.references.len(),
                false,
            ))?;
            checkpoint::save(tx, &grant, request, content, now)?
        }
        Mutation::Transition(action, request) => {
            let record = read_memory(
                tx,
                &GetMemory {
                    project_id,
                    memory_id: request.memory_id,
                    revision: None,
                },
            )?;
            if !action.allows(&record.status) {
                return Err(StorageError::Conflict(
                    "memory is not in the required source state".to_owned(),
                ));
            }
            if record.current_revision != request.expected_revision {
                return Err(StorageError::RevisionConflict {
                    current_revision: record.current_revision,
                });
            }
            let revision = record
                .current_revision
                .checked_add(1)
                .filter(|revision| revision.get() <= MAX_REVISION)
                .ok_or_else(|| StorageError::Conflict("revision sequence exhausted".to_owned()))?;
            if matches!(action, Transition::Reactivate) {
                ensure_project_revision_capacity(tx, &project)?;
            }
            bill(billing::logical_bytes(
                &record.content,
                Some(&request.reason),
                0,
                true,
            ))?;
            let receipt = MemoryReceipt {
                memory_id: request.memory_id,
                revision,
                committed_at_ms: now,
            };
            write_revision(
                tx,
                &grant,
                &receipt,
                record.content,
                Some(request.reason),
                action.target(),
            )?;
            let changed = tx.execute(
                "UPDATE memories SET status = ?3, current_revision = ?4
                 WHERE project_id = ?1 AND memory_id = ?2 AND status = ?5 AND current_revision = ?6",
                params![project, receipt.memory_id.0.to_string(), action.target(),
                    sqlite_revision(revision)?, record.status, sqlite_revision(request.expected_revision)?],
            ).map_err(db)?;
            if changed != 1 {
                return Err(StorageError::Conflict(
                    "memory changed during state transition".to_owned(),
                ));
            }
            receipt
        }
    };
    let revision = sqlite_revision(receipt.revision)?;
    search::maintain(tx, &project, &receipt.memory_id.0.to_string())?;
    tx.execute(
        "DELETE FROM memory_replay_blocks WHERE rowid IN
         (SELECT rowid FROM memory_replay_blocks WHERE expires_at_ms <= ?1 ORDER BY expires_at_ms LIMIT 32)",
        [now],
    ).map_err(db)?;
    tx.execute(
        "INSERT INTO memory_audit_events(project_id, memory_id, revision, actor_id, operation, occurred_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![project, receipt.memory_id.0.to_string(), revision, principal, operation_name, now],
    ).map_err(db)?;
    tx.execute(
        "DELETE FROM memory_write_receipts WHERE project_id = ?1 AND principal_id = ?2 AND operation = ?3
         AND idempotency_key = ?4 AND expires_at_ms <= ?5",
        params![project, principal, operation_name, key, now],
    ).map_err(db)?;
    tx.execute(
        "DELETE FROM memory_write_receipts WHERE rowid IN
         (SELECT rowid FROM memory_write_receipts WHERE expires_at_ms <= ?1 ORDER BY expires_at_ms LIMIT 32)",
        [now],
    ).map_err(db)?;
    tx.execute(
        "INSERT INTO memory_write_receipts(project_id, principal_id, operation, idempotency_key, request_digest,
            memory_id, revision, committed_at_ms, expires_at_ms, permit_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![project, principal, operation_name, key, digest.as_slice(), receipt.memory_id.0.to_string(),
            revision, now, now.saturating_add(RECEIPT_TTL_MS), permit.as_ref().map(|permit| &permit.id)],
    ).map_err(db)?;
    if let Some(permit) = &permit {
        write_key.record(tx, permit, charged, now)?;
        write_guard::cleanup(tx, now, admission.instance)?;
    }
    Ok(receipt)
}

impl StorageHandle {
    pub async fn create_memory(
        &self,
        agent: AuthenticatedAgent,
        request: CreateMemory,
    ) -> Result<MemoryReceipt, StorageError> {
        self.mutate_memory(agent, Mutation::Create(request)).await
    }

    pub async fn update_memory(
        &self,
        agent: AuthenticatedAgent,
        request: UpdateMemory,
    ) -> Result<MemoryReceipt, StorageError> {
        self.mutate_memory(agent, Mutation::Update(request)).await
    }

    pub async fn archive_memory(
        &self,
        agent: AuthenticatedAgent,
        request: ChangeMemoryState,
    ) -> Result<MemoryReceipt, StorageError> {
        self.mutate_memory(agent, Mutation::Transition(Transition::Archive, request))
            .await
    }

    pub async fn delete_memory(
        &self,
        agent: AuthenticatedAgent,
        request: ChangeMemoryState,
    ) -> Result<MemoryReceipt, StorageError> {
        self.mutate_memory(agent, Mutation::Transition(Transition::Delete, request))
            .await
    }

    pub async fn reactivate_memory(
        &self,
        agent: AuthenticatedAgent,
        request: ChangeMemoryState,
    ) -> Result<MemoryReceipt, StorageError> {
        self.mutate_memory(agent, Mutation::Transition(Transition::Reactivate, request))
            .await
    }

    async fn mutate_memory(
        &self,
        agent: AuthenticatedAgent,
        mut mutation: Mutation,
    ) -> Result<MemoryReceipt, StorageError> {
        let digest = mutation.prepare()?;
        let clock = self.security_clock.clone();
        let instance = self.instance_id;
        self.write_with_permit_check(MEMORY_OPTIONS, move |tx, now, commit_check| {
            apply_mutation(
                tx,
                agent,
                mutation,
                digest,
                now,
                WriteAdmission {
                    clock: &clock,
                    instance,
                    commit_check,
                },
            )
        })
        .await
    }

    pub async fn get_memory(
        &self,
        agent: AuthenticatedAgent,
        request: GetMemory,
    ) -> Result<MemoryRecord, StorageError> {
        self.read_at_security_time(MEMORY_OPTIONS, move |conn, now| {
            authorize(conn, agent, request.project_id, Scope::Read, now)?;
            read_memory(conn, &request)
        })
        .await
    }

    pub async fn list_memories(
        &self,
        agent: AuthenticatedAgent,
        request: ListMemories,
    ) -> Result<MemoryPage, StorageError> {
        let limit = page_limit(request.limit)?;
        self.read_at_security_time(MEMORY_OPTIONS, move |conn, now| {
            authorize(conn, agent, request.project_id, Scope::Read, now)?;
            let mut stmt = conn.prepare_cached(
                "SELECT m.memory_id, m.kind, r.title, m.status, r.revision, r.committed_at_ms
                 FROM memories m JOIN memory_revisions r ON
                    (r.project_id, r.memory_id, r.revision) = (m.project_id, m.memory_id, m.current_revision)
                 WHERE m.project_id = ?1 AND m.memory_id > ?2 AND m.status = 'active'
                 ORDER BY m.memory_id LIMIT ?3",
            ).map_err(db)?;
            let cursor = request.after_memory_id.map(|id| id.0.to_string()).unwrap_or_default();
            let mut items = stmt.query_map(params![request.project_id.0.to_string(), cursor, limit + 1], |row| {
                Ok(MemorySummary {
                    memory_id: MemoryId(id(row, 0)?), kind: kind(row, 1)?, title: row.get(2)?,
                    status: row.get(3)?, revision: row_revision(row, 4)?, committed_at_ms: row.get(5)?,
                })
            }).map_err(db)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?;
            let more = items.len() > usize::from(limit);
            items.truncate(usize::from(limit));
            let next_after_memory_id = items.last().filter(|_| more).map(|item| item.memory_id);
            Ok(MemoryPage { items, next_after_memory_id })
        }).await
    }

    pub async fn list_revisions(
        &self,
        agent: AuthenticatedAgent,
        request: ListRevisions,
    ) -> Result<RevisionPage, StorageError> {
        let limit = page_limit(request.limit)?;
        let before = request
            .before_revision
            .map(sqlite_revision)
            .transpose()?
            .unwrap_or(i64::MAX);
        self.read_at_security_time(MEMORY_OPTIONS, move |conn, now| {
            authorize(conn, agent, request.project_id, Scope::Read, now)?;
            let project = request.project_id.0.to_string();
            let memory = request.memory_id.0.to_string();
            conn.query_row(
                "SELECT 1 FROM memories WHERE project_id = ?1 AND memory_id = ?2 AND status IN ('active','archived')",
                params![project, memory], |_| Ok(()),
            ).optional().map_err(db)?.ok_or(StorageError::NotFound)?;
            let mut stmt = conn.prepare_cached(
                "SELECT revision, principal_id, agent_id, session_id, source_kind, verification_status, committed_at_ms
                 FROM memory_revision_views WHERE project_id = ?1 AND memory_id = ?2 AND revision < ?3
                 ORDER BY revision DESC LIMIT ?4",
            ).map_err(db)?;
            let mut items = stmt.query_map(params![project, memory, before, limit + 1], |row| revision_summary(row, 0))
                .map_err(db)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?;
            let more = items.len() > usize::from(limit);
            items.truncate(usize::from(limit));
            let next_before_revision = items.last().filter(|_| more).map(|item| item.revision);
            Ok(RevisionPage { items, next_before_revision })
        }).await
    }
}
