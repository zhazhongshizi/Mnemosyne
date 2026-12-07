CREATE TABLE memory_checkpoints (
    checkpoint_order INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    UNIQUE (project_id, memory_id),
    FOREIGN KEY (project_id, memory_id) REFERENCES memories(project_id, memory_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX checkpoints_by_project ON memory_checkpoints(project_id, checkpoint_order DESC);

-- Only stable references: no embedded copies of any referenced title/body.
CREATE TABLE memory_checkpoint_refs (
    project_id TEXT NOT NULL,
    checkpoint_memory_id TEXT NOT NULL,
    target_memory_id TEXT NOT NULL,
    target_revision INTEGER NOT NULL,
    PRIMARY KEY (project_id, checkpoint_memory_id, target_memory_id, target_revision),
    FOREIGN KEY (project_id, checkpoint_memory_id) REFERENCES memory_checkpoints(project_id, memory_id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, target_memory_id, target_revision)
        REFERENCES memory_revisions(project_id, memory_id, revision) ON DELETE CASCADE
) STRICT;
CREATE INDEX checkpoint_reverse_refs ON memory_checkpoint_refs(project_id, target_memory_id, target_revision);

-- An explicit administrator attestation is independent of origin and is
-- versioned per immutable content revision, never copied to a new revision.
CREATE TABLE memory_evidence_reviews (
    event_id INTEGER PRIMARY KEY REFERENCES memory_audit_events(event_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    review_id TEXT NOT NULL,
    previous_event_id INTEGER,
    admin_id TEXT NOT NULL,
    actor_kind TEXT NOT NULL DEFAULT 'admin' CHECK(actor_kind = 'admin'),
    verification_status TEXT NOT NULL CHECK(verification_status IN ('verified', 'stale', 'retracted')),
    evidence_ref TEXT NOT NULL CHECK(length(CAST(evidence_ref AS BLOB)) BETWEEN 1 AND 256),
    UNIQUE (project_id, memory_id, review_id),
    FOREIGN KEY (admin_id, actor_kind) REFERENCES identity_principals(principal_id, kind),
    FOREIGN KEY (project_id, memory_id, revision)
        REFERENCES memory_revisions(project_id, memory_id, revision) ON DELETE CASCADE
) STRICT;
CREATE INDEX evidence_reviews_latest ON memory_evidence_reviews(project_id, memory_id, revision, event_id DESC);

CREATE VIEW memory_revision_views AS
SELECT r.project_id, r.memory_id, r.revision, r.title, r.body, r.tags_json, r.evidence_ref, r.reason,
       r.principal_id, r.agent_id, r.session_id, r.source_kind,
       coalesce((SELECT e.verification_status FROM memory_evidence_reviews e
           WHERE e.project_id = r.project_id AND e.memory_id = r.memory_id AND e.revision = r.revision
           ORDER BY e.event_id DESC LIMIT 1), r.verification_status) AS verification_status,
       r.committed_at_ms, r.lifecycle_status
FROM memory_revisions r;
