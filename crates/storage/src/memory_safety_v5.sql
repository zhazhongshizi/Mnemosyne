-- The audit rows survive independently of retained content and revision history.
CREATE TABLE memory_audit_events_v5 (
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision BETWEEN 1 AND 9007199254740991),
    actor_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write', 'memory_update')),
    occurred_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, memory_id, revision)
) STRICT;
INSERT INTO memory_audit_events_v5 SELECT * FROM memory_audit_events;
DROP TABLE memory_audit_events;
ALTER TABLE memory_audit_events_v5 RENAME TO memory_audit_events;

-- No source, body, revision, reason, evidence, receipt, or copied response.
CREATE TABLE memory_erasure_tombstones (
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    memory_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    actor_kind TEXT NOT NULL DEFAULT 'admin' CHECK(actor_kind = 'admin'),
    operation TEXT NOT NULL DEFAULT 'purge' CHECK(operation = 'purge'),
    occurred_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, memory_id),
    FOREIGN KEY (actor_id, actor_kind) REFERENCES identity_principals(principal_id, kind)
) STRICT;

-- The per-database MAC key is not protection against disclosure of the whole database.
CREATE TABLE memory_replay_mac_key (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    value BLOB NOT NULL CHECK(length(value) = 32)
) STRICT;
INSERT INTO memory_replay_mac_key VALUES (1, randomblob(32));

CREATE TABLE memory_replay_blocks (
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    operation TEXT NOT NULL CHECK(operation IN ('memory_write', 'memory_update')),
    key_mac BLOB NOT NULL CHECK(length(key_mac) = 32),
    expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms > 0),
    PRIMARY KEY (project_id, principal_id, operation, key_mac)
) STRICT;
CREATE INDEX memory_replay_blocks_expiration ON memory_replay_blocks(expires_at_ms);

-- Step 5 cannot infer elapsed time while the daemon was stopped. Preserve
-- a floor from historical credential issuance and committed revisions.
CREATE TABLE security_clock (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    last_accepted_ms INTEGER NOT NULL CHECK(last_accepted_ms >= 0)
) STRICT;
INSERT INTO security_clock
SELECT 1, max(0,
    coalesce((SELECT max(issued_at_ms) FROM identity_agent_credentials), 0),
    coalesce((SELECT max(committed_at_ms) FROM memory_revisions), 0));
