-- Preserve extant event keys and their immutable evidence references, then
-- record a durable high-water mark for allocation from this version forward.
CREATE TABLE memory_audit_events_v10 (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    memory_id TEXT NOT NULL,
    revision INTEGER CHECK(revision BETWEEN 1 AND 9007199254740991),
    actor_id TEXT NOT NULL REFERENCES identity_principals(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write', 'memory_update',
        'memory_archive', 'memory_delete', 'memory_reactivate', 'memory_purge',
        'session_checkpoint', 'memory_verify')),
    occurred_at_ms INTEGER NOT NULL,
    CHECK((operation = 'memory_purge') = (revision IS NULL))
) STRICT;

CREATE TABLE memory_evidence_reviews_v10 (
    event_id INTEGER PRIMARY KEY REFERENCES memory_audit_events_v10(event_id) ON DELETE CASCADE,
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

INSERT INTO memory_audit_events_v10 SELECT * FROM memory_audit_events ORDER BY event_id;
INSERT INTO memory_evidence_reviews_v10 SELECT * FROM memory_evidence_reviews ORDER BY event_id;
DROP VIEW memory_revision_views;
DROP TABLE memory_evidence_reviews;
DROP TABLE memory_audit_events;
ALTER TABLE memory_audit_events_v10 RENAME TO memory_audit_events;
ALTER TABLE memory_evidence_reviews_v10 RENAME TO memory_evidence_reviews;
CREATE INDEX memory_audit_target ON memory_audit_events(project_id, memory_id, event_id);
CREATE INDEX evidence_reviews_latest ON memory_evidence_reviews(project_id, memory_id, revision, event_id DESC);
CREATE INDEX memory_receipts_by_target ON memory_write_receipts(project_id, memory_id);

CREATE VIEW memory_revision_views AS
SELECT r.project_id, r.memory_id, r.revision, r.title, r.body, r.tags_json, r.evidence_ref, r.reason,
       r.principal_id, r.agent_id, r.session_id, r.source_kind,
       coalesce((SELECT e.verification_status FROM memory_evidence_reviews e
           WHERE e.project_id = r.project_id AND e.memory_id = r.memory_id AND e.revision = r.revision
           ORDER BY e.event_id DESC LIMIT 1), r.verification_status) AS verification_status,
       r.committed_at_ms, r.lifecycle_status
FROM memory_revisions r;
