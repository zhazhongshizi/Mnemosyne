-- Rebuild the mutually referencing parent/revision tables with FKs on.
-- Empty the old pair before dropping it, so SQLite accounts for deferred
-- composite pointer references through ordinary row changes.
CREATE TABLE memories_v8 (
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    memory_id TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK(kind IN ('working', 'project', 'decision', 'experience', 'preference')),
    status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active', 'archived', 'deleted')),
    current_revision INTEGER NOT NULL CHECK(current_revision BETWEEN 1 AND 9007199254740991),
    PRIMARY KEY (project_id, memory_id),
    FOREIGN KEY (project_id, memory_id, current_revision)
        REFERENCES memory_revisions_v8(project_id, memory_id, revision) DEFERRABLE INITIALLY DEFERRED
) STRICT;

CREATE TABLE memory_revisions_v8 (
    project_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision BETWEEN 1 AND 9007199254740991),
    title TEXT NOT NULL CHECK(length(CAST(title AS BLOB)) BETWEEN 1 AND 128),
    body TEXT NOT NULL CHECK(length(CAST(body AS BLOB)) BETWEEN 1 AND 4096),
    tags_json TEXT NOT NULL CHECK(json_valid(tags_json) AND json_type(tags_json) = 'array'
        AND json_array_length(tags_json) <= 8 AND length(CAST(tags_json AS BLOB)) <= 537),
    evidence_ref TEXT CHECK(length(CAST(evidence_ref AS BLOB)) BETWEEN 1 AND 256),
    reason TEXT CHECK(length(CAST(reason AS BLOB)) BETWEEN 1 AND 256),
    principal_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    source_kind TEXT NOT NULL CHECK(source_kind IN ('agent_report', 'user', 'tool_evidence')),
    verification_status TEXT NOT NULL CHECK(verification_status IN ('unverified', 'verified', 'stale', 'retracted')),
    committed_at_ms INTEGER NOT NULL,
    lifecycle_status TEXT NOT NULL DEFAULT 'active' CHECK(lifecycle_status IN ('active', 'archived', 'deleted')),
    PRIMARY KEY (project_id, memory_id, revision),
    FOREIGN KEY (project_id, memory_id) REFERENCES memories_v8(project_id, memory_id),
    FOREIGN KEY (principal_id, agent_id) REFERENCES identity_agents(principal_id, agent_id),
    CHECK(source_kind <> 'agent_report' OR verification_status <> 'verified'),
    CHECK((revision = 1 AND reason IS NULL) OR (revision > 1 AND reason IS NOT NULL))
) STRICT;

CREATE TABLE memory_write_receipts_v8 (
    project_id TEXT NOT NULL,
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write', 'memory_update', 'memory_archive', 'memory_delete', 'memory_reactivate', 'session_checkpoint')),
    idempotency_key TEXT NOT NULL CHECK(length(idempotency_key) BETWEEN 1 AND 128),
    request_digest BLOB NOT NULL CHECK(length(request_digest) = 32),
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    committed_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms > committed_at_ms),
    PRIMARY KEY (project_id, principal_id, operation, idempotency_key),
    FOREIGN KEY (project_id, memory_id, revision) REFERENCES memory_revisions_v8(project_id, memory_id, revision)
) STRICT;

INSERT INTO memories_v8 SELECT * FROM memories;
INSERT INTO memory_revisions_v8 SELECT *, 'active' FROM memory_revisions;
INSERT INTO memory_write_receipts_v8 SELECT * FROM memory_write_receipts;

DROP TABLE memory_write_receipts;
DELETE FROM memory_revisions;
DELETE FROM memories;
DROP TABLE memory_revisions;
DROP TABLE memories;
ALTER TABLE memories_v8 RENAME TO memories;
ALTER TABLE memory_revisions_v8 RENAME TO memory_revisions;
ALTER TABLE memory_write_receipts_v8 RENAME TO memory_write_receipts;
CREATE INDEX memory_receipts_expiration ON memory_write_receipts(expires_at_ms);

CREATE TABLE memory_audit_events_v8 (
    event_id INTEGER PRIMARY KEY,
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
INSERT INTO memory_audit_events_v8(project_id, memory_id, revision, actor_id, operation, occurred_at_ms)
SELECT project_id, memory_id, revision, actor_id, operation, occurred_at_ms
FROM memory_audit_events ORDER BY project_id, memory_id, revision;
DROP TABLE memory_audit_events;
ALTER TABLE memory_audit_events_v8 RENAME TO memory_audit_events;
CREATE INDEX memory_audit_target ON memory_audit_events(project_id, memory_id, event_id);

CREATE TABLE memory_replay_blocks_v8 (
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write', 'memory_update', 'memory_archive',
        'memory_delete', 'memory_reactivate', 'session_checkpoint')),
    key_mac BLOB NOT NULL CHECK(length(key_mac) = 32),
    expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms > 0),
    PRIMARY KEY (project_id, principal_id, operation, key_mac)
) STRICT;
INSERT INTO memory_replay_blocks_v8 SELECT * FROM memory_replay_blocks;
DROP TABLE memory_replay_blocks;
ALTER TABLE memory_replay_blocks_v8 RENAME TO memory_replay_blocks;
CREATE INDEX memory_replay_blocks_expiration ON memory_replay_blocks(expires_at_ms);
