CREATE UNIQUE INDEX identity_agent_actor ON identity_agents (principal_id, agent_id);
DROP INDEX identity_credentials_principal;
CREATE INDEX identity_credentials_principal_id ON identity_agent_credentials (principal_id, credential_id);

CREATE TABLE memories (
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    memory_id TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK(kind IN ('working', 'project', 'decision', 'experience', 'preference')),
    status TEXT NOT NULL DEFAULT 'active' CHECK(status = 'active'),
    current_revision INTEGER NOT NULL CHECK(current_revision BETWEEN 1 AND 9007199254740991),
    PRIMARY KEY (project_id, memory_id),
    FOREIGN KEY (project_id, memory_id, current_revision)
        REFERENCES memory_revisions(project_id, memory_id, revision) DEFERRABLE INITIALLY DEFERRED
) STRICT;

CREATE TABLE memory_revisions (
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
    PRIMARY KEY (project_id, memory_id, revision),
    FOREIGN KEY (project_id, memory_id) REFERENCES memories(project_id, memory_id),
    FOREIGN KEY (principal_id, agent_id) REFERENCES identity_agents(principal_id, agent_id),
    CHECK(source_kind <> 'agent_report' OR verification_status <> 'verified'),
    CHECK((revision = 1 AND reason IS NULL) OR (revision > 1 AND reason IS NOT NULL))
) STRICT;

CREATE TABLE memory_write_receipts (
    project_id TEXT NOT NULL,
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write', 'memory_update')),
    idempotency_key TEXT NOT NULL CHECK(length(idempotency_key) BETWEEN 1 AND 128),
    request_digest BLOB NOT NULL CHECK(length(request_digest) = 32),
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    committed_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms > committed_at_ms),
    PRIMARY KEY (project_id, principal_id, operation, idempotency_key),
    FOREIGN KEY (project_id, memory_id, revision) REFERENCES memory_revisions(project_id, memory_id, revision)
) STRICT;
CREATE INDEX memory_receipts_expiration ON memory_write_receipts(expires_at_ms);

CREATE TABLE memory_audit_events (
    project_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    actor_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write', 'memory_update')),
    occurred_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, memory_id, revision),
    FOREIGN KEY (project_id, memory_id, revision) REFERENCES memory_revisions(project_id, memory_id, revision)
) STRICT;
