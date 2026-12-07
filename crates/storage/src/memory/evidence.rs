use mnemosyne_protocol::identity::{
    EvidenceReviewReceipt, EvidenceVerification, ReviewMemoryEvidence,
};

use super::*;

fn decode(value: &str) -> rusqlite::Result<EvidenceVerification> {
    match value {
        "verified" => Ok(EvidenceVerification::Verified),
        "stale" => Ok(EvidenceVerification::Stale),
        "retracted" => Ok(EvidenceVerification::Retracted),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn read_review(
    conn: &Connection,
    project: &str,
    memory: MemoryId,
    revision: i64,
    review_id: Option<Uuid>,
) -> Result<Option<(EvidenceReviewReceipt, Option<i64>)>, StorageError> {
    conn.query_row(
        "SELECT e.event_id, e.review_id, e.revision, e.admin_id, e.verification_status, e.evidence_ref,
                e.previous_event_id
         FROM memory_evidence_reviews e JOIN memories m USING(project_id,memory_id)
         WHERE e.project_id = ?1 AND e.memory_id = ?2 AND e.revision = ?3
             AND m.status IN ('active','archived') AND (?4 IS NULL OR e.review_id = ?4)
         ORDER BY e.event_id DESC LIMIT 1",
        params![project, memory.0.to_string(), revision, review_id.map(|r| r.to_string())],
        |row| Ok((EvidenceReviewReceipt {
            event_id: row.get(0)?, review_id: id(row, 1)?, memory_id: memory,
            revision: row_revision(row, 2)?, administrator: PrincipalId(id(row, 3)?),
            verification_status: decode(&row.get::<_, String>(4)?)?, evidence_ref: row.get(5)?,
        }, row.get(6)?)),
    ).optional().map_err(db)
}

impl StorageHandle {
    pub async fn review_memory_evidence(
        &self,
        admin: PrincipalId,
        request: ReviewMemoryEvidence,
    ) -> Result<EvidenceReviewReceipt, StorageError> {
        if !request.confirm {
            return Err(invalid(
                "explicit administrator evidence confirmation required",
            ));
        }
        check_text(&request.evidence_ref, MAX_EVIDENCE_BYTES, false)?;
        let expected = sqlite_revision(request.expected_revision)?;
        self.write_at_security_time(MEMORY_OPTIONS, move |tx, now| {
            let project = request.project_id.0.to_string();
            let memory = request.memory_id.0.to_string();
            let generation: i64 = tx.query_row("SELECT write_generation FROM security_clock WHERE singleton = 1",
                [], |r| r.get(0)).map_err(db)?;
            crate::clock_recovery::check_generation(Some(request.write_generation), generation)?;
            let current = tx.query_row(
                "SELECT current_revision FROM memories WHERE project_id = ?1 AND memory_id = ?2
                 AND status = 'active'",
                params![project, memory], |row| row_revision(row, 0),
            ).optional().map_err(db)?.ok_or(StorageError::NotFound)?;
            if current != request.expected_revision {
                return Err(StorageError::RevisionConflict { current_revision: current });
            }
            if let Some((receipt, previous)) = read_review(tx, &project, request.memory_id, expected, Some(request.review_id))? {
                if previous == request.expected_review_event
                    && receipt.administrator == admin
                    && receipt.verification_status == request.verification_status
                    && receipt.evidence_ref == request.evidence_ref
                {
                    return Ok(receipt);
                }
                return Err(StorageError::Conflict("review ID already binds a different attestation".to_owned()));
            }
            let prior = read_review(tx, &project, request.memory_id, expected, None)?
                .map(|(receipt, _)| receipt.event_id);
            if prior != request.expected_review_event {
                return Err(StorageError::Conflict("evidence review changed; read current status before reviewing".to_owned()));
            }
            let event_id = tx.query_row(
                "INSERT INTO memory_audit_events(project_id, memory_id, revision, actor_id, operation, occurred_at_ms)
                 VALUES (?1, ?2, ?3, ?4, 'memory_verify', ?5) RETURNING event_id",
                params![project, memory, expected, admin.0.to_string(), now], |r| r.get(0),
            ).map_err(db)?;
            tx.execute(
                "INSERT INTO memory_evidence_reviews(event_id, project_id, memory_id, revision, review_id,
                     previous_event_id, admin_id, verification_status, evidence_ref)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![event_id, project, memory, expected, request.review_id.to_string(),
                    prior, admin.0.to_string(), request.verification_status.as_str(), request.evidence_ref],
            ).map_err(db)?;
            Ok(EvidenceReviewReceipt {
                event_id, review_id: request.review_id, memory_id: request.memory_id,
                revision: request.expected_revision, administrator: admin,
                verification_status: request.verification_status, evidence_ref: request.evidence_ref,
            })
        }, None).await
    }

    pub async fn memory_evidence_status(
        &self,
        project_id: ProjectId,
        memory_id: MemoryId,
        revision: Revision,
    ) -> Result<Option<EvidenceReviewReceipt>, StorageError> {
        let revision = sqlite_revision(revision)?;
        self.read(move |conn| {
            read_review(conn, &project_id.0.to_string(), memory_id, revision, None)
                .map(|value| value.map(|(receipt, _)| receipt))
        })
        .await
    }
}
