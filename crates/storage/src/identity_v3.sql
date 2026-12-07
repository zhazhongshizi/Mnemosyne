CREATE TABLE identity_projects (
    project_id TEXT PRIMARY KEY,
    name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 128),
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE identity_workspaces (
    workspace_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    canonical_path TEXT NOT NULL,
    object_key TEXT NOT NULL,
    environment TEXT NOT NULL,
    UNIQUE (environment, canonical_path),
    UNIQUE (environment, object_key)
) STRICT;
CREATE INDEX identity_workspace_path ON identity_workspaces (canonical_path);
CREATE INDEX identity_workspace_object ON identity_workspaces (object_key);
CREATE INDEX identity_workspace_project ON identity_workspaces (project_id);

CREATE TABLE identity_principals (
    principal_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('admin', 'agent')),
    created_at_ms INTEGER NOT NULL,
    UNIQUE (principal_id, kind)
) STRICT;
CREATE UNIQUE INDEX identity_single_admin ON identity_principals (kind) WHERE kind = 'admin';

CREATE TABLE identity_agents (
    principal_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL DEFAULT 'agent' CHECK(kind = 'agent'),
    agent_id TEXT NOT NULL UNIQUE,
    FOREIGN KEY (principal_id, kind) REFERENCES identity_principals(principal_id, kind)
) STRICT;

CREATE TABLE identity_agent_credentials (
    credential_id TEXT PRIMARY KEY,
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    verifier BLOB NOT NULL UNIQUE CHECK(length(verifier) = 32),
    backend TEXT NOT NULL CHECK(backend IN ('os_keyring', 'protected_file')),
    issued_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms > issued_at_ms),
    revoked_at_ms INTEGER
) STRICT;
CREATE INDEX identity_credentials_principal ON identity_agent_credentials (principal_id);

CREATE TABLE identity_project_grants (
    principal_id TEXT NOT NULL REFERENCES identity_agents(principal_id),
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    scope TEXT NOT NULL CHECK(scope IN ('read', 'write')),
    session_id TEXT NOT NULL UNIQUE,
    PRIMARY KEY (principal_id, project_id)
) STRICT;
CREATE INDEX identity_grants_project ON identity_project_grants (project_id);

CREATE TABLE identity_admin_events (
    event_id INTEGER PRIMARY KEY,
    occurred_at_ms INTEGER NOT NULL,
    actor_id TEXT NOT NULL REFERENCES identity_principals(principal_id),
    action TEXT NOT NULL CHECK(action IN ('create_project', 'bind_workspace', 'unbind_workspace',
        'create_agent', 'issue_credential', 'revoke_credential', 'grant_read', 'grant_write', 'remove_grant')),
    target_id TEXT NOT NULL,
    project_id TEXT REFERENCES identity_projects(project_id)
) STRICT;
