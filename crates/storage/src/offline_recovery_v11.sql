-- Candidate preparation receipt; activation additionally requires the
-- independent witness. This row alone cannot confer service access.
CREATE TABLE offline_recovery_candidate (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    operation_id TEXT NOT NULL UNIQUE,
    floor INTEGER NOT NULL CHECK(floor > 0),
    generation INTEGER NOT NULL CHECK(generation > 0),
    revoked INTEGER NOT NULL CHECK(revoked >= 0),
    grants_removed INTEGER NOT NULL CHECK(grants_removed >= 0),
    receipts_reserved INTEGER NOT NULL CHECK(receipts_reserved >= 0)
) STRICT;

-- Body-free status only; absence is never evidence a write did not commit.
-- Purge deletes the matching revision and is guaranteed to remove its rows.
CREATE TABLE offline_recovery_outcomes (
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN
       ('memory_write', 'memory_update', 'memory_archive', 'memory_delete', 'memory_reactivate', 'session_checkpoint')),
    key_mac BLOB NOT NULL CHECK(length(key_mac) = 32),
    sealed_generation INTEGER NOT NULL CHECK(sealed_generation >= 0),
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    committed_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms > 0),
    PRIMARY KEY(project_id, principal_id, operation, key_mac, sealed_generation),
    FOREIGN KEY(project_id, memory_id, revision)
        REFERENCES memory_revisions(project_id, memory_id, revision) ON DELETE CASCADE
) STRICT;
CREATE INDEX offline_outcomes_target ON offline_recovery_outcomes(project_id, memory_id, revision);
CREATE INDEX offline_outcomes_expiry ON offline_recovery_outcomes(expires_at_ms);
