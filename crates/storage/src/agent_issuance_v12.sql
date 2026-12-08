-- Non-secret recovery journal for ordinary Agent issuance only. Current
-- authentication still reads identity_agent_credentials, not this journal.
CREATE TABLE identity_agent_issuances (
    issue_seq INTEGER PRIMARY KEY,
    credential_id TEXT NOT NULL UNIQUE,
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    admin_id TEXT NOT NULL REFERENCES identity_principals(principal_id),
    data_dir_id TEXT NOT NULL CHECK(length(data_dir_id) = 64 AND data_dir_id NOT GLOB '*[^0-9a-f]*'),
    backend TEXT NOT NULL CHECK(backend IN ('os_keyring', 'protected_file')),
    ttl_seconds INTEGER NOT NULL CHECK(ttl_seconds BETWEEN 1 AND 2592000),
    started_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('incomplete', 'cleanup_pending', 'cleaned'))
) STRICT;
CREATE INDEX identity_issuances_principal ON identity_agent_issuances(principal_id, credential_id);
