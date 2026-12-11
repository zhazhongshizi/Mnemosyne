
CREATE TABLE identity_project_grants_v13 (
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    scope TEXT NOT NULL CHECK(scope IN ('read', 'write')),
    session_id TEXT NOT NULL UNIQUE,
    auth_version INTEGER NOT NULL UNIQUE CHECK(auth_version BETWEEN 1 AND 9007199254740991),
    PRIMARY KEY (principal_id, project_id)
) STRICT;
INSERT INTO identity_project_grants_v13
SELECT principal_id, project_id, scope, session_id,
       row_number() OVER (ORDER BY principal_id, project_id)
FROM identity_project_grants;
DROP TABLE identity_project_grants;
ALTER TABLE identity_project_grants_v13 RENAME TO identity_project_grants;
CREATE INDEX identity_grants_project ON identity_project_grants(project_id);
CREATE TABLE identity_grant_version (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    allocated INTEGER NOT NULL CHECK(allocated BETWEEN 0 AND 9007199254740991)
) STRICT;
INSERT INTO identity_grant_version SELECT 1, coalesce(max(auth_version), 0) FROM identity_project_grants;

CREATE TABLE project_write_protection (
    project_id TEXT PRIMARY KEY REFERENCES identity_projects(project_id),
    enabled_at_ms INTEGER NOT NULL CHECK(enabled_at_ms > 0)
) STRICT;
CREATE UNIQUE INDEX identity_credential_owner
ON identity_agent_credentials(credential_id, principal_id);
CREATE TABLE project_write_permits (
    permit_id TEXT PRIMARY KEY,
    issue_request_id TEXT NOT NULL UNIQUE,
    issue_digest BLOB NOT NULL CHECK(length(issue_digest) = 32),
    project_id TEXT NOT NULL REFERENCES project_write_protection(project_id),
    principal_id TEXT NOT NULL,
    credential_id TEXT NOT NULL,
    auth_version INTEGER NOT NULL CHECK(auth_version BETWEEN 1 AND 9007199254740991),
    write_generation INTEGER NOT NULL CHECK(write_generation >= 0),
    daemon_instance_id TEXT NOT NULL,
    issued_at_ms INTEGER NOT NULL CHECK(issued_at_ms > 0),
    expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms > issued_at_ms),
    run_deadline_ms INTEGER NOT NULL CHECK(run_deadline_ms >= expires_at_ms),
    monotonic_cutoff_ms INTEGER NOT NULL CHECK(monotonic_cutoff_ms > 0),
    billing_version INTEGER NOT NULL CHECK(billing_version = 1),
    max_writes INTEGER NOT NULL CHECK(max_writes BETWEEN 1 AND 32),
    max_bytes_per_write INTEGER NOT NULL CHECK(max_bytes_per_write BETWEEN 1 AND 16384),
    max_total_bytes INTEGER NOT NULL CHECK(max_total_bytes BETWEEN max_bytes_per_write AND min(262144, max_writes * max_bytes_per_write)),
    used_writes INTEGER NOT NULL DEFAULT 0 CHECK(used_writes BETWEEN 0 AND max_writes),
    used_bytes INTEGER NOT NULL DEFAULT 0 CHECK(used_bytes BETWEEN 0 AND max_total_bytes),
    closed_reason TEXT CHECK(closed_reason IN ('revoked','grant_changed','credential_revoked','expired','daemon_restarted','clock_fault','generation_changed')),
    closed_at_ms INTEGER CHECK(closed_at_ms IS NULL OR (closed_reason IS NOT NULL AND closed_at_ms >= issued_at_ms)),
    FOREIGN KEY (credential_id, principal_id) REFERENCES identity_agent_credentials(credential_id, principal_id),
    UNIQUE(permit_id, project_id, principal_id)
) STRICT;
CREATE UNIQUE INDEX write_permit_open_project ON project_write_permits(project_id) WHERE closed_reason IS NULL;
CREATE INDEX write_permit_open_credential ON project_write_permits(credential_id) WHERE closed_reason IS NULL;
CREATE INDEX write_permit_closed ON project_write_permits(closed_at_ms) WHERE closed_reason IS NOT NULL;
CREATE TABLE project_write_permit_ops (
    permit_id TEXT NOT NULL REFERENCES project_write_permits(permit_id) ON DELETE CASCADE,
    operation TEXT NOT NULL CHECK(operation IN ('memory_write','session_checkpoint','memory_update','memory_archive','memory_delete','memory_reactivate')),
    max_writes INTEGER NOT NULL CHECK(max_writes BETWEEN 1 AND 32),
    used_writes INTEGER NOT NULL DEFAULT 0 CHECK(used_writes BETWEEN 0 AND max_writes),
    PRIMARY KEY(permit_id, operation)
) STRICT;
CREATE TABLE write_permit_credential_uses (
    credential_id TEXT PRIMARY KEY REFERENCES identity_agent_credentials(credential_id)
) STRICT;

CREATE TABLE memory_write_receipts_v13 (
    project_id TEXT NOT NULL,
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write','session_checkpoint','memory_update','memory_archive','memory_delete','memory_reactivate')),
    idempotency_key TEXT NOT NULL CHECK(length(idempotency_key) BETWEEN 1 AND 128),
    request_digest BLOB NOT NULL CHECK(length(request_digest) = 32),
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    committed_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms > committed_at_ms),
    permit_id TEXT,
    PRIMARY KEY(project_id, principal_id, operation, idempotency_key),
    FOREIGN KEY(project_id, memory_id, revision) REFERENCES memory_revisions(project_id,memory_id,revision),
    FOREIGN KEY(permit_id, project_id, principal_id) REFERENCES project_write_permits(permit_id,project_id,principal_id),
    FOREIGN KEY(permit_id, operation) REFERENCES project_write_permit_ops(permit_id,operation)
) STRICT;
INSERT INTO memory_write_receipts_v13 SELECT *, NULL FROM memory_write_receipts;
DROP TABLE memory_write_receipts;
ALTER TABLE memory_write_receipts_v13 RENAME TO memory_write_receipts;
CREATE INDEX memory_receipts_expiration ON memory_write_receipts(expires_at_ms);
CREATE INDEX memory_receipts_by_target ON memory_write_receipts(project_id, memory_id);
CREATE INDEX memory_receipts_by_permit ON memory_write_receipts(permit_id);

CREATE TABLE protected_write_keys (
    project_id TEXT NOT NULL REFERENCES project_write_protection(project_id),
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write','session_checkpoint','memory_update','memory_archive','memory_delete','memory_reactivate')),
    key_mac BLOB NOT NULL CHECK(length(key_mac) = 32),
    PRIMARY KEY(project_id, principal_id, operation, key_mac)
) STRICT;
CREATE TABLE protected_write_outcomes (
    project_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    operation TEXT NOT NULL,
    key_mac BLOB NOT NULL,
    permit_id TEXT NOT NULL,
    charged_bytes INTEGER NOT NULL CHECK(charged_bytes BETWEEN 1 AND 16384),
    committed_at_ms INTEGER NOT NULL CHECK(committed_at_ms > 0),
    PRIMARY KEY(project_id, principal_id, operation, key_mac),
    FOREIGN KEY(project_id, principal_id, operation, key_mac) REFERENCES protected_write_keys(project_id,principal_id,operation,key_mac),
    FOREIGN KEY(permit_id, project_id, principal_id) REFERENCES project_write_permits(permit_id,project_id,principal_id),
    FOREIGN KEY(permit_id, operation) REFERENCES project_write_permit_ops(permit_id,operation)
) STRICT;
CREATE INDEX protected_write_outcomes_retention ON protected_write_outcomes(committed_at_ms);
CREATE INDEX protected_write_outcomes_permit ON protected_write_outcomes(permit_id);
CREATE TABLE write_guard_admin_events (
    event_id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES project_write_protection(project_id),
    actor_id TEXT NOT NULL,
    actor_kind TEXT NOT NULL DEFAULT 'admin' CHECK(actor_kind = 'admin'),
    action TEXT NOT NULL CHECK(action IN ('enable','issue','revoke')),
    permit_id TEXT REFERENCES project_write_permits(permit_id),
    occurred_at_ms INTEGER CHECK(occurred_at_ms > 0),
    FOREIGN KEY(actor_id,actor_kind) REFERENCES identity_principals(principal_id,kind),
    CHECK((action = 'enable') = (permit_id IS NULL))
) STRICT;
CREATE INDEX write_guard_admin_events_retention ON write_guard_admin_events(occurred_at_ms);
CREATE INDEX write_guard_admin_events_permit ON write_guard_admin_events(permit_id);
CREATE INDEX write_permit_credentials_expiry ON identity_agent_credentials(expires_at_ms, credential_id);
CREATE INDEX write_permit_credentials_revoked ON identity_agent_credentials(credential_id) WHERE revoked_at_ms IS NOT NULL;

CREATE TRIGGER write_permit_grant_update AFTER UPDATE OF auth_version ON identity_project_grants
WHEN OLD.auth_version <> NEW.auth_version
BEGIN
    UPDATE project_write_permits SET closed_reason = 'grant_changed'
    WHERE project_id = OLD.project_id AND principal_id = OLD.principal_id AND closed_reason IS NULL;
END;
CREATE TRIGGER write_permit_grant_removed AFTER DELETE ON identity_project_grants
BEGIN
    UPDATE project_write_permits SET closed_reason = 'grant_changed'
    WHERE project_id = OLD.project_id AND principal_id = OLD.principal_id AND closed_reason IS NULL;
END;
CREATE TRIGGER write_permit_credential_revoked AFTER UPDATE OF revoked_at_ms ON identity_agent_credentials
WHEN OLD.revoked_at_ms IS NULL AND NEW.revoked_at_ms IS NOT NULL
BEGIN
    UPDATE project_write_permits SET closed_reason = 'credential_revoked'
    WHERE credential_id = OLD.credential_id AND closed_reason IS NULL;
END;
