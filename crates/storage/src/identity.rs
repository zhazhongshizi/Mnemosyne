use mnemosyne_protocol::identity::{AgentCredentialInfo, AgentCredentialPage, CredentialStatus};
use mnemosyne_protocol::{
    CredentialBackendKind,
    identity::{
        AgentId, AgentProject, CredentialId, ListProjects, PrincipalId, ProjectId, ProjectInfo,
        ProjectPage, Scope, SessionId, WorkspaceId, WorkspaceInfo,
    },
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::{StorageError, StorageHandle, migration::now_unix_ms};

#[derive(Clone, Copy)]
pub struct AuthenticatedAgent {
    pub(crate) principal_id: PrincipalId,
    pub(crate) credential_id: CredentialId,
}

pub enum ProjectAccess {
    Unauthenticated,
    Forbidden,
    Granted(AgentProject),
}

pub struct WorkspaceBinding {
    pub canonical_path: String,
    pub object_key: String,
    pub environment: String,
}

pub(crate) fn id(row: &Row<'_>, column: usize) -> rusqlite::Result<Uuid> {
    let value: String = row.get(column)?;
    Uuid::parse_str(&value).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(err),
        )
    })
}

fn query_workspace(row: &Row<'_>) -> rusqlite::Result<WorkspaceInfo> {
    Ok(WorkspaceInfo {
        workspace_id: WorkspaceId(id(row, 0)?),
        project_id: ProjectId(id(row, 1)?),
        canonical_path: row.get(2)?,
        environment: row.get(3)?,
    })
}

pub(crate) fn db(err: rusqlite::Error) -> StorageError {
    StorageError::from_rusqlite(err)
}

fn require_record(changed: usize) -> Result<(), StorageError> {
    if changed == 0 {
        Err(StorageError::NotFound)
    } else {
        Ok(())
    }
}

pub(crate) fn set_project_grant_tx(
    tx: &Transaction<'_>,
    admin: PrincipalId,
    principal: PrincipalId,
    project: ProjectId,
    scope: Option<Scope>,
) -> Result<Option<SessionId>, StorageError> {
    let principal_text = principal.0.to_string();
    let project_text = project.0.to_string();
    if let Some(scope) = scope {
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_agents WHERE principal_id = ?1)
                        AND EXISTS(SELECT 1 FROM identity_projects WHERE project_id = ?2)",
                params![principal_text, project_text],
                |row| row.get(0),
            )
            .map_err(db)?;
        if !exists {
            return Err(StorageError::NotFound);
        }
        let existing = tx.query_row(
                    "SELECT session_id, scope FROM identity_project_grants WHERE principal_id=?1 AND project_id=?2",
                    params![principal_text, project_text],
                    |row| Ok((SessionId(id(row, 0)?), row.get::<_, String>(1)?)),
                ).optional().map_err(db)?;
        if let Some((session, current)) = &existing
            && current == scope.as_str()
        {
            return Ok(Some(*session));
        }
        let version = tx
            .query_row(
                "UPDATE identity_grant_version SET allocated=allocated+1
                     WHERE singleton=1 AND allocated<9007199254740991 RETURNING allocated",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(db)?
            .ok_or_else(|| StorageError::Conflict("grant version exhausted".into()))?;
        let changed = tx.execute(
                    "INSERT INTO identity_project_grants(principal_id,project_id,scope,session_id,auth_version)
                     VALUES (?1,?2,?3,?4,?5)
                     ON CONFLICT(principal_id,project_id) DO UPDATE SET scope=excluded.scope, auth_version=excluded.auth_version",
                    params![principal_text, project_text, scope.as_str(), Uuid::new_v4().to_string(), version],
                ).map_err(db)?;
        if changed != 0 {
            let action = match scope {
                Scope::Read => "grant_read",
                Scope::Write => "grant_write",
            };
            audit(tx, admin, action, principal.0, Some(project))?;
            // Revoke any active scoped_reader for this principal: either its bound
            // project grant changed, or an additional project grant was added.
            let bound_creds: Vec<String> = {
                let mut stmt = tx
                            .prepare(
                                "SELECT b.credential_id
                                 FROM identity_reader_bindings b
                                 JOIN identity_agent_credentials c ON c.credential_id = b.credential_id
                                 WHERE b.principal_id = ?1 AND c.revoked_at_ms IS NULL",
                            )
                            .map_err(db)?;
                let rows = stmt
                    .query_map([&principal_text], |row| row.get::<_, String>(0))
                    .map_err(db)?;
                rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
            };
            revoke_scoped_readers_for_ids(tx, admin, &bound_creds)?;
        }
        tx.query_row(
                    "SELECT session_id FROM identity_project_grants WHERE principal_id = ?1 AND project_id = ?2",
                    params![principal_text, project_text], |row| id(row, 0).map(|id| Some(SessionId(id))),
                ).map_err(db)
    } else {
        let changed = tx
            .execute(
                "DELETE FROM identity_project_grants WHERE principal_id = ?1 AND project_id = ?2",
                params![principal_text, project_text],
            )
            .map_err(db)?;
        if changed != 0 {
            audit(tx, admin, "remove_grant", principal.0, Some(project))?;
            let bound_creds: Vec<String> = {
                let mut stmt = tx
                            .prepare(
                                "SELECT b.credential_id
                                 FROM identity_reader_bindings b
                                 JOIN identity_agent_credentials c ON c.credential_id = b.credential_id
                                 WHERE b.principal_id = ?1 AND b.project_id = ?2 AND c.revoked_at_ms IS NULL",
                            )
                            .map_err(db)?;
                let rows = stmt
                    .query_map(params![principal_text, project_text], |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(db)?;
                rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
            };
            revoke_scoped_readers_for_ids(tx, admin, &bound_creds)?;
        }
        Ok(None)
    }
}

pub(crate) fn audit(
    tx: &Transaction<'_>,
    admin: PrincipalId,
    action: &str,
    target: Uuid,
    project: Option<ProjectId>,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO identity_admin_events(occurred_at_ms, actor_id, action, target_id, project_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            now_unix_ms(),
            admin.0.to_string(),
            action,
            target.to_string(),
            project.map(|p| p.0.to_string())
        ],
    )
    .map_err(db)?;
    Ok(())
}

pub(crate) fn insert_agent_credential(
    tx: &Transaction<'_>,
    principal: PrincipalId,
    credential: CredentialId,
    verifier: [u8; 32],
    backend: &str,
    issued: i64,
    expires: i64,
) -> Result<(), StorageError> {
    insert_agent_credential_with_kind(
        tx, principal, credential, verifier, backend, issued, expires, "legacy",
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_agent_credential_with_kind(
    tx: &Transaction<'_>,
    principal: PrincipalId,
    credential: CredentialId,
    verifier: [u8; 32],
    backend: &str,
    issued: i64,
    expires: i64,
    credential_kind: &str,
) -> Result<(), StorageError> {
    require_record(tx.execute(
        "INSERT INTO identity_agent_credentials(credential_id, principal_id, verifier, backend, issued_at_ms, expires_at_ms, credential_kind)
         SELECT ?1, principal_id, ?3, ?4, ?5, ?6, ?7 FROM identity_agents WHERE principal_id = ?2",
        params![credential.0.to_string(), principal.0.to_string(), verifier.as_slice(), backend, issued, expires, credential_kind],
    ).map_err(db)?)
}

/// Validates that a `scoped_reader` credential has a complete, intact binding matching
/// the exact project, native workspace, single read grant at its bound auth_version,
/// and optional absolute auth deadline. Never falls back to legacy authorization.
pub(crate) fn scoped_reader_bound_project(
    conn: &Connection,
    credential_id: &str,
    principal_id: &str,
    now: i64,
) -> Result<Option<(String, String, i64)>, StorageError> {
    let binding = conn
        .query_row(
            "SELECT b.project_id, b.workspace_id, b.auth_version, b.auth_deadline_ms
             FROM identity_reader_bindings b
             WHERE b.credential_id = ?1 AND b.principal_id = ?2",
            params![credential_id, principal_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    let Some((project_id, workspace_id, auth_version, auth_deadline_ms)) = binding else {
        return Ok(None);
    };
    if auth_deadline_ms.is_some_and(|deadline| now >= deadline) {
        return Ok(None);
    }
    let valid: bool = conn
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM identity_workspaces w
                 WHERE w.workspace_id = ?1 AND w.project_id = ?2 AND w.environment = 'native'
             ) AND EXISTS(
                 SELECT 1 FROM identity_project_grants g
                 WHERE g.principal_id = ?3 AND g.project_id = ?2
                   AND g.scope = 'read' AND g.auth_version = ?4
             ) AND NOT EXISTS(
                 SELECT 1 FROM identity_project_grants g2
                 WHERE g2.principal_id = ?3 AND g2.project_id <> ?2
             )",
            params![workspace_id, project_id, principal_id, auth_version],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !valid {
        return Ok(None);
    }
    Ok(Some((project_id, workspace_id, auth_version)))
}

fn revoke_scoped_readers_for_ids(
    tx: &Transaction<'_>,
    admin: PrincipalId,
    cred_ids: &[String],
) -> Result<(), StorageError> {
    if cred_ids.is_empty() {
        return Ok(());
    }
    let revoked_at = now_unix_ms().max(1);
    for raw_id in cred_ids {
        let changed = tx
            .execute(
                "UPDATE identity_agent_credentials SET revoked_at_ms = ?2
                 WHERE credential_id = ?1 AND credential_kind = 'scoped_reader' AND revoked_at_ms IS NULL",
                params![raw_id, revoked_at],
            )
            .map_err(db)?;
        if changed != 0 {
            let parsed = Uuid::parse_str(raw_id).map_err(|_| {
                StorageError::IntegrityFailure("invalid bound credential id".into())
            })?;
            audit(tx, admin, "revoke_credential", parsed, None)?;
        }
    }
    Ok(())
}

fn lookup_workspace(
    conn: &Connection,
    location: &WorkspaceBinding,
) -> Result<Option<WorkspaceInfo>, StorageError> {
    let found = conn.query_row(
        "SELECT workspace_id, project_id, canonical_path, environment, object_key
         FROM identity_workspaces WHERE environment = ?1 AND (canonical_path = ?2 OR object_key = ?3)
         ORDER BY (object_key = ?3) ASC LIMIT 1",
        params![location.environment, location.canonical_path, location.object_key],
        |row| Ok((query_workspace(row)?, row.get::<_, String>(4)?)),
    ).optional().map_err(db)?;
    match found {
        Some((_, key)) if key != location.object_key => Err(StorageError::Conflict(
            "workspace path now names a different directory; unbind it before registration"
                .to_owned(),
        )),
        Some((workspace, _)) if workspace.canonical_path != location.canonical_path => {
            Err(StorageError::Conflict(
                "workspace directory moved; unbind the old registration and bind the current path"
                    .to_owned(),
            ))
        }
        _ => Ok(found.map(|(workspace, _)| workspace)),
    }
}

// Keep the cursor on the grant join: a live credential with no matching grant
// yields one NULL row, whereas a revoked or expired credential yields no row.
const LIST_PROJECTS: &str = "
    SELECT g.project_id, p.name
    FROM identity_agent_credentials c
    LEFT JOIN identity_project_grants g ON g.principal_id = c.principal_id
        AND g.project_id > ?4 AND g.scope IN ('read', 'write')
    LEFT JOIN identity_projects p ON p.project_id = g.project_id
    WHERE c.credential_id = ?1 AND c.principal_id = ?2
        AND c.revoked_at_ms IS NULL AND c.expires_at_ms > ?3
    ORDER BY g.project_id LIMIT ?5";

impl StorageHandle {
    pub async fn list_projects(
        &self,
        agent: AuthenticatedAgent,
        request: ListProjects,
    ) -> Result<ProjectPage, StorageError> {
        let limit = request.limit;
        if !(1..=mnemosyne_protocol::memory::MAX_PAGE_SIZE).contains(&limit) {
            return Err(StorageError::InvalidArgument(
                "page limit must be between 1 and 16".into(),
            ));
        }
        let after = request
            .after_project_id
            .map(|id| id.0.to_string())
            .unwrap_or_default();
        self.read_at_security_time(self.default_options(), move |conn, now| {
            let cred_str = agent.credential_id.0.to_string();
            let principal_str = agent.principal_id.0.to_string();
            let kind: String = conn
                .query_row(
                    "SELECT credential_kind FROM identity_agent_credentials
                     WHERE credential_id = ?1 AND principal_id = ?2
                       AND revoked_at_ms IS NULL AND expires_at_ms > ?3",
                    params![cred_str, principal_str, now],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db)?
                .ok_or(StorageError::Unauthenticated)?;
            if kind == "scoped_reader" {
                let Some((bound_project, _, _)) =
                    scoped_reader_bound_project(conn, &cred_str, &principal_str, now)?
                else {
                    return Err(StorageError::Unauthenticated);
                };
                if bound_project <= after {
                    return Ok(ProjectPage {
                        items: Vec::new(),
                        next_after_project_id: None,
                    });
                }
                let name: String = conn
                    .query_row(
                        "SELECT name FROM identity_projects WHERE project_id = ?1",
                        [&bound_project],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(db)?
                    .ok_or(StorageError::Unauthenticated)?;
                let project_id =
                    ProjectId(Uuid::parse_str(&bound_project).map_err(|_| {
                        StorageError::IntegrityFailure("invalid project id".into())
                    })?);
                return Ok(ProjectPage {
                    items: vec![ProjectInfo { project_id, name }],
                    next_after_project_id: None,
                });
            }
            if kind != "legacy" {
                return Err(StorageError::IntegrityFailure(
                    "unknown credential kind".into(),
                ));
            }
            let mut stmt = conn.prepare_cached(LIST_PROJECTS).map_err(db)?;
            let mut rows = stmt
                .query(params![cred_str, principal_str, now, after, limit + 1])
                .map_err(db)?;
            let mut row = rows
                .next()
                .map_err(db)?
                .ok_or(StorageError::Unauthenticated)?;
            let mut items = Vec::new();
            while !matches!(row.get_ref(0).map_err(db)?, rusqlite::types::ValueRef::Null) {
                items.push(ProjectInfo {
                    project_id: ProjectId(id(row, 0).map_err(db)?),
                    name: row.get(1).map_err(db)?,
                });
                let Some(next) = rows.next().map_err(db)? else {
                    break;
                };
                row = next;
            }
            let more = items.len() > usize::from(limit);
            items.truncate(usize::from(limit));
            let next_after_project_id = items.last().filter(|_| more).map(|p| p.project_id);
            Ok(ProjectPage {
                items,
                next_after_project_id,
            })
        })
        .await
    }

    pub async fn list_agent_credentials(
        &self,
        principal_id: PrincipalId,
        after: Option<CredentialId>,
    ) -> Result<AgentCredentialPage, StorageError> {
        const PAGE_SIZE: u16 = 32;
        self.read_at_security_time(self.default_options(), move |conn, now| {
            let principal = principal_id.0.to_string();
            conn.query_row(
                "SELECT 1 FROM identity_agents WHERE principal_id = ?1",
                [&principal],
                |_| Ok(()),
            )
            .optional()
            .map_err(db)?
            .ok_or(StorageError::NotFound)?;
            let cursor = after.map(|id| id.0.to_string()).unwrap_or_default();
            let mut statement = conn
                .prepare_cached(
                    "SELECT credential_id, backend, issued_at_ms, expires_at_ms, revoked_at_ms
                 FROM identity_agent_credentials WHERE principal_id = ?1 AND credential_id > ?2
                 ORDER BY credential_id LIMIT ?3",
                )
                .map_err(db)?;
            let mut items = statement
                .query_map(params![principal, cursor, PAGE_SIZE + 1], |row| {
                    let credential_backend = match row.get::<_, String>(1)?.as_str() {
                        "os_keyring" => CredentialBackendKind::OsKeyring,
                        "protected_file" => CredentialBackendKind::ProtectedSecretFile,
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    };
                    let expires_at_ms = row.get(3)?;
                    let revoked_at_ms: Option<i64> = row.get(4)?;
                    let status = if revoked_at_ms.is_some() {
                        CredentialStatus::Revoked
                    } else if expires_at_ms <= now {
                        CredentialStatus::Expired
                    } else {
                        CredentialStatus::Active
                    };
                    Ok(AgentCredentialInfo {
                        credential_id: CredentialId(id(row, 0)?),
                        principal_id,
                        credential_backend,
                        issued_at_ms: row.get(2)?,
                        expires_at_ms,
                        revoked_at_ms,
                        status,
                    })
                })
                .map_err(db)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db)?;
            let more = items.len() > usize::from(PAGE_SIZE);
            items.truncate(usize::from(PAGE_SIZE));
            let next_after_credential_id =
                items.last().filter(|_| more).map(|item| item.credential_id);
            Ok(AgentCredentialPage {
                items,
                next_after_credential_id,
            })
        })
        .await
    }

    pub async fn initialize_admin_principal(&self) -> Result<PrincipalId, StorageError> {
        self.write_tx(|tx| {
            tx.execute(
                "INSERT INTO identity_principals(principal_id, kind, created_at_ms)
                 VALUES (?1, 'admin', ?2) ON CONFLICT(kind) WHERE kind = 'admin' DO NOTHING",
                params![Uuid::new_v4().to_string(), now_unix_ms()],
            )
            .map_err(db)?;
            tx.query_row(
                "SELECT principal_id FROM identity_principals WHERE kind = 'admin'",
                [],
                |row| id(row, 0).map(PrincipalId),
            )
            .map_err(db)
        })
        .await
    }

    pub async fn create_project(
        &self,
        admin: PrincipalId,
        name: String,
    ) -> Result<ProjectInfo, StorageError> {
        let name = name.trim().to_owned();
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            return Err(StorageError::InvalidArgument(
                "invalid project name".to_owned(),
            ));
        }
        self.write_tx(move |tx| {
            let project_id = ProjectId(Uuid::new_v4());
            tx.execute(
                "INSERT INTO identity_projects VALUES (?1, ?2, ?3)",
                params![project_id.0.to_string(), name, now_unix_ms()],
            )
            .map_err(db)?;
            audit(tx, admin, "create_project", project_id.0, Some(project_id))?;
            Ok(ProjectInfo { project_id, name })
        })
        .await
    }

    pub async fn get_project(&self, project_id: ProjectId) -> Result<ProjectInfo, StorageError> {
        self.read(move |conn| {
            conn.query_row(
                "SELECT name FROM identity_projects WHERE project_id = ?1",
                [project_id.0.to_string()],
                |row| {
                    Ok(ProjectInfo {
                        project_id,
                        name: row.get(0)?,
                    })
                },
            )
            .optional()
            .map_err(db)?
            .ok_or(StorageError::NotFound)
        })
        .await
    }

    pub async fn register_workspace(
        &self,
        admin: PrincipalId,
        project_id: ProjectId,
        location: WorkspaceBinding,
    ) -> Result<WorkspaceInfo, StorageError> {
        self.write_tx(move |tx| {
            let other_project: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_workspaces
                 WHERE project_id <> ?1 AND (canonical_path = ?2 OR object_key = ?3))",
                params![project_id.0.to_string(), location.canonical_path, location.object_key],
                |row| row.get(0),
            ).map_err(db)?;
            if other_project {
                return Err(StorageError::Conflict("workspace already belongs to another project".to_owned()));
            }
            if let Some(existing) = lookup_workspace(tx, &location)? {
                return Ok(existing);
            }
            let workspace_id = WorkspaceId(Uuid::new_v4());
            require_record(tx.execute(
                "INSERT INTO identity_workspaces(workspace_id, project_id, canonical_path, object_key, environment)
                 SELECT ?1, project_id, ?3, ?4, ?5 FROM identity_projects WHERE project_id = ?2",
                params![workspace_id.0.to_string(), project_id.0.to_string(), location.canonical_path, location.object_key, location.environment],
            ).map_err(db)?)?;
            audit(tx, admin, "bind_workspace", workspace_id.0, Some(project_id))?;
            Ok(WorkspaceInfo { workspace_id, project_id, canonical_path: location.canonical_path, environment: location.environment })
        }).await
    }

    pub async fn lookup_workspace(
        &self,
        location: WorkspaceBinding,
    ) -> Result<WorkspaceInfo, StorageError> {
        self.read(move |conn| lookup_workspace(conn, &location)?.ok_or(StorageError::NotFound))
            .await
    }

    pub async fn unbind_workspace(
        &self,
        admin: PrincipalId,
        workspace_id: WorkspaceId,
    ) -> Result<(), StorageError> {
        self.write_tx(move |tx| {
            let ws_str = workspace_id.0.to_string();
            let bound_creds: Vec<String> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT b.credential_id
                         FROM identity_reader_bindings b
                         JOIN identity_agent_credentials c ON c.credential_id = b.credential_id
                         WHERE b.workspace_id = ?1 AND c.revoked_at_ms IS NULL",
                    )
                    .map_err(db)?;
                let rows = stmt
                    .query_map([&ws_str], |row| row.get::<_, String>(0))
                    .map_err(db)?;
                rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
            };
            let project = tx
                .query_row(
                    "DELETE FROM identity_workspaces WHERE workspace_id = ?1 RETURNING project_id",
                    [&ws_str],
                    |row| id(row, 0).map(ProjectId),
                )
                .optional()
                .map_err(db)?
                .ok_or(StorageError::NotFound)?;
            revoke_scoped_readers_for_ids(tx, admin, &bound_creds)?;
            audit(tx, admin, "unbind_workspace", workspace_id.0, Some(project))
        })
        .await
    }

    pub async fn create_agent(
        &self,
        admin: PrincipalId,
    ) -> Result<(PrincipalId, AgentId), StorageError> {
        self.write_tx(move |tx| {
            let principal = PrincipalId(Uuid::new_v4());
            let agent = AgentId(Uuid::new_v4());
            tx.execute(
                "INSERT INTO identity_principals VALUES (?1, 'agent', ?2)",
                params![principal.0.to_string(), now_unix_ms()],
            )
            .map_err(db)?;
            tx.execute(
                "INSERT INTO identity_agents(principal_id, agent_id) VALUES (?1, ?2)",
                params![principal.0.to_string(), agent.0.to_string()],
            )
            .map_err(db)?;
            audit(tx, admin, "create_agent", principal.0, None)?;
            Ok((principal, agent))
        })
        .await
    }

    pub async fn record_agent_credential(
        &self,
        admin: PrincipalId,
        principal: PrincipalId,
        credential: CredentialId,
        verifier: [u8; 32],
        backend: CredentialBackendKind,
        ttl_seconds: u32,
    ) -> Result<i64, StorageError> {
        let backend = match backend {
            CredentialBackendKind::OsKeyring => "os_keyring",
            CredentialBackendKind::ProtectedSecretFile => "protected_file",
            CredentialBackendKind::EnvOverride => {
                return Err(StorageError::InvalidArgument(
                    "invalid agent backend".to_owned(),
                ));
            }
        };
        self.write_at_security_time(
            self.default_options(),
            move |tx, issued| {
                let expires = issued
                    .checked_add(i64::from(ttl_seconds) * 1000)
                    .ok_or(StorageError::ClockUnavailable)?;
                let tracked: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_agent_issuances WHERE credential_id = ?1)",
                [credential.0.to_string()], |row| row.get(0),
            ).map_err(db)?;
                if tracked {
                    return Err(StorageError::Conflict(
                        "agent credential requires its issuance transaction".into(),
                    ));
                }
                insert_agent_credential(
                    tx, principal, credential, verifier, backend, issued, expires,
                )?;
                audit(tx, admin, "issue_credential", credential.0, None)?;
                Ok(expires)
            },
            None,
        )
        .await
    }

    pub async fn revoke_agent_credential(
        &self,
        admin: PrincipalId,
        credential: CredentialId,
    ) -> Result<CredentialBackendKind, StorageError> {
        self.write_tx(move |tx| {
            let changed = tx.execute(
                "UPDATE identity_agent_credentials SET revoked_at_ms = ?2 WHERE credential_id = ?1 AND revoked_at_ms IS NULL",
                params![credential.0.to_string(), now_unix_ms()],
            ).map_err(db)?;
            let backend: String = tx.query_row(
                "SELECT backend FROM identity_agent_credentials WHERE credential_id = ?1",
                [credential.0.to_string()], |row| row.get(0),
            ).optional().map_err(db)?.ok_or(StorageError::NotFound)?;
            if changed != 0 {
                audit(tx, admin, "revoke_credential", credential.0, None)?;
            }
            match backend.as_str() {
                "os_keyring" => Ok(CredentialBackendKind::OsKeyring),
                "protected_file" => Ok(CredentialBackendKind::ProtectedSecretFile),
                _ => Err(StorageError::IntegrityFailure("unknown agent backend".to_owned())),
            }
        }).await
    }

    pub async fn set_project_grant(
        &self,
        admin: PrincipalId,
        principal: PrincipalId,
        project: ProjectId,
        scope: Option<Scope>,
    ) -> Result<Option<SessionId>, StorageError> {
        self.write_tx(move |tx| set_project_grant_tx(tx, admin, principal, project, scope))
            .await
    }

    pub async fn authenticate_agent(
        &self,
        credential_id: CredentialId,
        verifier: [u8; 32],
    ) -> Result<Option<AuthenticatedAgent>, StorageError> {
        self.read_at_security_time(self.default_options(), move |conn, now| {
            let cred_str = credential_id.0.to_string();
            let record = conn
                .query_row(
                    "SELECT principal_id, verifier, credential_kind FROM identity_agent_credentials
                 WHERE credential_id = ?1 AND revoked_at_ms IS NULL AND expires_at_ms > ?2",
                    params![cred_str, now],
                    |row| {
                        Ok((
                            PrincipalId(id(row, 0)?),
                            row.get::<_, [u8; 32]>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(db)?;
            let Some((principal_id, stored, kind)) = record else {
                return Ok(None);
            };
            if !bool::from(stored.ct_eq(&verifier)) {
                return Ok(None);
            }
            if kind == "scoped_reader" {
                let principal_str = principal_id.0.to_string();
                if scoped_reader_bound_project(conn, &cred_str, &principal_str, now)?.is_none() {
                    return Ok(None);
                }
            } else if kind != "legacy" {
                return Err(StorageError::IntegrityFailure(
                    "unknown credential kind".into(),
                ));
            }
            Ok(Some(AuthenticatedAgent {
                principal_id,
                credential_id,
            }))
        })
        .await
    }

    /// Credential liveness, grant, scope and project data share one SQLite statement.
    /// This is the authorization point, ordered with revocations and grant edits on the worker.
    pub async fn authorized_project(
        &self,
        agent: AuthenticatedAgent,
        project_id: ProjectId,
        required: Scope,
    ) -> Result<ProjectAccess, StorageError> {
        self.read_at_security_time(self.default_options(), move |conn, now| {
            project_access(conn, agent, project_id, required, now)
        })
        .await
    }
}

/// May run inside the caller's transaction. The transport authentication result
/// identifies the credential and principal, while this query checks present authority.
pub(crate) fn project_access(
    conn: &Connection,
    agent: AuthenticatedAgent,
    project_id: ProjectId,
    required: Scope,
    now: i64,
) -> Result<ProjectAccess, StorageError> {
    let cred_str = agent.credential_id.0.to_string();
    let principal_str = agent.principal_id.0.to_string();
    let project_str = project_id.0.to_string();
    let kind: Option<String> = conn
        .query_row(
            "SELECT credential_kind FROM identity_agent_credentials
             WHERE credential_id = ?1 AND principal_id = ?2
               AND revoked_at_ms IS NULL AND expires_at_ms > ?3",
            params![cred_str, principal_str, now],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    let Some(kind) = kind else {
        return Ok(ProjectAccess::Unauthenticated);
    };
    if kind == "scoped_reader" {
        let Some((bound_project, _, _)) =
            scoped_reader_bound_project(conn, &cred_str, &principal_str, now)?
        else {
            return Ok(ProjectAccess::Unauthenticated);
        };
        if required != Scope::Read || bound_project != project_str {
            return Ok(ProjectAccess::Forbidden);
        }
    } else if kind != "legacy" {
        return Err(StorageError::IntegrityFailure(
            "unknown credential kind".into(),
        ));
    }
    let record = conn.query_row(
                "SELECT p.name, a.agent_id, g.session_id, g.scope, t.write_generation
                 FROM identity_agent_credentials c JOIN identity_agents a ON a.principal_id = c.principal_id
                 LEFT JOIN identity_project_grants g ON g.principal_id = c.principal_id
                    AND g.project_id = ?3 AND (?4 = 'read' OR g.scope = 'write')
                 LEFT JOIN identity_projects p ON p.project_id = g.project_id
                 CROSS JOIN security_clock t
                 WHERE c.credential_id = ?1 AND c.principal_id = ?2 AND c.revoked_at_ms IS NULL AND c.expires_at_ms > ?5",
                params![cred_str, principal_str, project_str, required.as_str(), now],
                |row| {
                    let Some(name) = row.get::<_, Option<String>>(0)? else {
                        return Ok(ProjectAccess::Forbidden);
                    };
                    let scope: String = row.get(3)?;
                    Ok(ProjectAccess::Granted(AgentProject {
                        write_generation: row.get(4)?,
                        project: ProjectInfo { project_id, name },
                        principal_id: agent.principal_id,
                        agent_id: AgentId(id(row, 1)?),
                        session_id: SessionId(id(row, 2)?),
                        scope: if scope == "write" { Scope::Write } else { Scope::Read },
                    }))
                },
            ).optional().map_err(db)?;
    Ok(record.unwrap_or(ProjectAccess::Unauthenticated))
}

#[cfg(test)]
#[test]
fn project_list_seeks_authorized_range_without_sorting() {
    let mut conn = Connection::open_in_memory().unwrap();
    crate::apply_migrations(&mut conn, crate::DAEMON_BOOTSTRAP_MIGRATIONS).unwrap();
    let mut stmt = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {LIST_PROJECTS}"))
        .unwrap();
    let plan = stmt
        .query_map(params!["credential", "principal", 1, "bound", 9], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n");
    assert!(
        plan.contains("SEARCH c ") && plan.contains("SEARCH g ") && plan.contains("SEARCH p "),
        "{plan}"
    );
    assert!(plan.contains("(principal_id=? AND project_id>?)"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
}
