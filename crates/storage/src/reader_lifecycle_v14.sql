-- v14: Readonly credential lifecycle, partial expiry index, and scoped reader bindings.
-- Existing rows default to 'legacy' and are never silently upgraded to scoped_reader.

ALTER TABLE identity_agent_credentials
    ADD COLUMN credential_kind TEXT NOT NULL DEFAULT 'legacy'
    CHECK(credential_kind IN ('legacy', 'scoped_reader'));

CREATE INDEX identity_open_by_expiry
    ON identity_agent_credentials(expires_at_ms, credential_id)
    WHERE revoked_at_ms IS NULL;

CREATE TABLE identity_reader_bindings (
    credential_id TEXT PRIMARY KEY,
    principal_id TEXT NOT NULL,
    predecessor_credential_id TEXT NOT NULL UNIQUE,
    operation_id TEXT NOT NULL UNIQUE,
    project_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    delivery_binding TEXT NOT NULL CHECK(length(delivery_binding) BETWEEN 1 AND 128),
    auth_version INTEGER NOT NULL CHECK(auth_version BETWEEN 1 AND 9007199254740991),
    approved_ttl_seconds INTEGER NOT NULL CHECK(approved_ttl_seconds BETWEEN 1 AND 86400),
    auth_deadline_ms INTEGER CHECK(auth_deadline_ms IS NULL OR auth_deadline_ms > 0),
    created_at_ms INTEGER NOT NULL CHECK(created_at_ms > 0),
    CHECK(credential_id <> predecessor_credential_id),
    FOREIGN KEY (credential_id, principal_id)
        REFERENCES identity_agent_credentials(credential_id, principal_id),
    FOREIGN KEY (predecessor_credential_id, principal_id)
        REFERENCES identity_agent_credentials(credential_id, principal_id)
) STRICT;

CREATE INDEX identity_reader_bindings_principal
    ON identity_reader_bindings(principal_id, project_id);

CREATE INDEX identity_reader_bindings_workspace
    ON identity_reader_bindings(workspace_id);
