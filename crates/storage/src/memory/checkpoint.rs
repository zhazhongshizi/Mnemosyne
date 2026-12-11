use mnemosyne_protocol::memory::{CheckpointReference, CheckpointSummary, WriteCheckpoint};
use serde::Serialize;

use super::*;

const MAX_REFERENCES: usize = 8;
const MAX_LINES: usize = 6;

pub(super) fn content(request: &WriteCheckpoint) -> Result<MemoryContent, StorageError> {
    #[derive(Serialize)]
    struct Body<'a> {
        blockers: &'a [String],
        completed: &'a [String],
        git_sha: Option<&'a str>,
        remaining: &'a [String],
    }
    let body = serde_json::to_string(&Body {
        blockers: &request.blockers,
        completed: &request.completed,
        git_sha: request.git_sha.as_deref(),
        remaining: &request.remaining,
    })
    .map_err(|_| invalid("invalid checkpoint body"))?;
    check_text(&body, MAX_BODY_BYTES, true)?;
    Ok(MemoryContent {
        title: request.title.clone(),
        body,
        tags: Vec::new(),
        evidence_ref: request.evidence_ref.clone(),
    })
}

pub(super) fn prepare(request: &mut WriteCheckpoint) -> Result<(), StorageError> {
    check_text(&request.title, MAX_TITLE_BYTES, false)?;
    check_evidence(request.evidence_ref.as_deref())?;
    if request.completed.is_empty() && request.remaining.is_empty() && request.blockers.is_empty() {
        return Err(invalid("checkpoint requires explicit handoff text"));
    }
    for list in [&request.completed, &request.remaining, &request.blockers] {
        if list.len() > MAX_LINES {
            return Err(invalid("checkpoint section exceeds its item budget"));
        }
        for line in list {
            check_text(line, 256, false)?;
        }
    }
    if request.git_sha.as_ref().is_some_and(|sha| {
        !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    }) {
        return Err(invalid(
            "checkpoint Git SHA must be 40 or 64 hexadecimal digits",
        ));
    }
    if request.references.len() > MAX_REFERENCES {
        return Err(invalid("checkpoint reference budget exceeded"));
    }
    for reference in &request.references {
        check_revision(reference.revision)?;
    }
    request
        .references
        .sort_unstable_by_key(|r| (r.memory_id.0, r.revision));
    if request.references.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("checkpoint contains duplicate revision references"));
    }
    content(request).map(|_| ())
}

pub(super) fn save(
    tx: &Transaction<'_>,
    grant: &AgentProject,
    request: WriteCheckpoint,
    content: MemoryContent,
    now: i64,
) -> Result<MemoryReceipt, StorageError> {
    let project = grant.project.project_id.0.to_string();
    let receipt = MemoryReceipt {
        memory_id: MemoryId(Uuid::new_v4()),
        revision: INITIAL_REVISION,
        committed_at_ms: now,
    };
    let memory = receipt.memory_id.0.to_string();
    tx.execute(
        "INSERT INTO memories(project_id, memory_id, kind, current_revision) VALUES (?1, ?2, 'working', 1)",
        params![project, memory],
    ).map_err(db)?;
    write_revision(tx, grant, &receipt, content, None, "active")?;
    tx.execute(
        "INSERT INTO memory_checkpoints(project_id, memory_id) VALUES (?1, ?2)",
        params![project, memory],
    )
    .map_err(db)?;
    for reference in request.references {
        let written = tx.execute(
            "INSERT INTO memory_checkpoint_refs(project_id, checkpoint_memory_id, target_memory_id, target_revision)
             SELECT m.project_id, ?2, m.memory_id, r.revision FROM memories m JOIN memory_revisions r
             USING(project_id, memory_id)
             WHERE m.project_id = ?1 AND m.memory_id = ?3 AND r.revision = ?4 AND m.status = 'active'",
            params![project, memory, reference.memory_id.0.to_string(), sqlite_revision(reference.revision)?],
        ).map_err(db)?;
        if written != 1 {
            return Err(StorageError::NotFound);
        }
    }
    Ok(receipt)
}

fn latest(
    conn: &Connection,
    project: ProjectId,
) -> Result<Option<CheckpointSummary>, StorageError> {
    let project = project.0.to_string();
    let mut item = conn.query_row(
        "SELECT m.memory_id, r.title, r.revision, r.principal_id, r.agent_id, r.session_id,
                r.source_kind, r.verification_status, r.committed_at_ms
         FROM memory_checkpoints c JOIN memories m USING(project_id, memory_id)
         JOIN memory_revision_views r ON (r.project_id,r.memory_id,r.revision) = (m.project_id,m.memory_id,m.current_revision)
         WHERE c.project_id = ?1 AND m.status = 'active'
         ORDER BY c.checkpoint_order DESC LIMIT 1",
        [&project],
        |row| Ok(CheckpointSummary {
            memory_id: MemoryId(id(row, 0)?), title: row.get(1)?,
            source: revision_summary(row, 2)?, references: Vec::new(),
        }),
    ).optional().map_err(db)?;
    if let Some(checkpoint) = &mut item {
        let mut stmt = conn.prepare_cached(
            "SELECT refs.target_memory_id, refs.target_revision FROM memory_checkpoint_refs refs
             JOIN memories m ON (m.project_id,m.memory_id) = (refs.project_id,refs.target_memory_id)
             WHERE refs.project_id = ?1 AND refs.checkpoint_memory_id = ?2 AND m.status = 'active'
             ORDER BY refs.target_memory_id, refs.target_revision LIMIT ?3",
        ).map_err(db)?;
        checkpoint.references = stmt
            .query_map(
                params![
                    project,
                    checkpoint.memory_id.0.to_string(),
                    MAX_REFERENCES as i64
                ],
                |row| {
                    Ok(CheckpointReference {
                        memory_id: MemoryId(id(row, 0)?),
                        revision: row_revision(row, 1)?,
                    })
                },
            )
            .map_err(db)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db)?;
    }
    Ok(item)
}

impl StorageHandle {
    pub async fn write_checkpoint(
        &self,
        agent: AuthenticatedAgent,
        request: WriteCheckpoint,
    ) -> Result<MemoryReceipt, StorageError> {
        self.mutate_memory(agent, Mutation::Checkpoint(request))
            .await
    }

    pub async fn authorized_checkpoint_context(
        &self,
        agent: AuthenticatedAgent,
        project: ProjectId,
    ) -> Result<(ProjectAccess, Option<CheckpointSummary>), StorageError> {
        self.read_at_security_time(MEMORY_OPTIONS, move |conn, now| {
            let access = project_access(conn, agent, project, Scope::Read, now)?;
            let item = if matches!(access, ProjectAccess::Granted(_)) {
                latest(conn, project)?
            } else {
                None
            };
            Ok((access, item))
        })
        .await
    }
}
