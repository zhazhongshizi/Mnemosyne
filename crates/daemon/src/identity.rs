use std::sync::{
    Arc,
    atomic::{AtomicU16, Ordering},
};

use axum::{
    Json,
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mnemosyne_platform::{
    CredentialManager, SecretToken,
    credentials::{AgentBackendWriteError, agent_credential_id},
    workspace::canonical_workspace,
};
use mnemosyne_protocol::{
    CredentialBackendKind, ErrorCode,
    identity::{AdminIdentityRequest, CredentialId, PrincipalId, WorkspaceLocation},
};
use mnemosyne_storage::{
    AgentIssuancePlan, StorageError, StorageHandle,
    clock_recovery::ClockRecoveryCandidate,
    identity::{AuthenticatedAgent, WorkspaceBinding},
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    AuthenticatedGeneration, DaemonError, SharedDaemonState, json_error_response, management_busy,
    stale_management_request,
};

#[derive(Clone)]
pub(crate) struct McpAuth {
    pub agent: Option<AuthenticatedAgent>,
    status: Arc<AtomicU16>,
}

impl McpAuth {
    pub fn new(agent: Option<AuthenticatedAgent>) -> Self {
        Self {
            agent,
            status: Arc::new(AtomicU16::new(0)),
        }
    }

    pub fn reject(&self, status: StatusCode) {
        self.status.store(status.as_u16(), Ordering::Release);
    }

    pub fn rejection(&self) -> Option<StatusCode> {
        StatusCode::from_u16(self.status.load(Ordering::Acquire)).ok()
    }
}

pub(crate) fn storage_error(error: StorageError) -> Response {
    if error == StorageError::CommitOutcomeUnknown {
        return json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Unavailable,
            "outcome_unknown: query the committed state before continuing",
        );
    }
    let code = DaemonError::Storage(error).code();
    let (status, message) = match code {
        ErrorCode::InvalidArgument => (StatusCode::BAD_REQUEST, "invalid identity argument"),
        ErrorCode::NotFound => (StatusCode::NOT_FOUND, "identity record does not exist"),
        ErrorCode::Conflict => (
            StatusCode::CONFLICT,
            "identity or workspace binding conflicts with existing state",
        ),
        ErrorCode::RateLimited => (StatusCode::TOO_MANY_REQUESTS, "storage queue is full"),
        ErrorCode::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "identity storage temporarily unavailable",
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "identity storage operation failed",
        ),
    };
    json_error_response(status, code, message)
}

pub(crate) async fn admin_identity(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
    Json(request): Json<AdminIdentityRequest>,
) -> Response {
    let Ok(operation) = state.management.clone().try_lock_owned() else {
        return management_busy();
    };
    if state.management_backend(generation).is_none() {
        return stale_management_request();
    }
    match tokio::spawn(async move {
        let _operation = operation;
        match execute_admin(&state, generation, request).await {
            Ok(value) => Json(value).into_response(),
            Err(AdminError::Storage(err)) => storage_error(err),
            Err(AdminError::Rejected(status, code, message)) => {
                json_error_response(status, code, message)
            }
        }
    })
    .await
    {
        Ok(response) => response,
        Err(_) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "identity operation interrupted; outcome unknown",
        ),
    }
}

pub(crate) struct ClockRecoveryPending {
    recovery_id: Uuid,
    auth_generation: u64,
    candidate: ClockRecoveryCandidate,
}

enum AdminError {
    Storage(StorageError),
    Rejected(StatusCode, ErrorCode, &'static str),
}

impl From<StorageError> for AdminError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

async fn normalize(location: WorkspaceLocation) -> Result<WorkspaceBinding, AdminError> {
    let result = tokio::task::spawn_blocking(move || canonical_workspace(&location))
        .await
        .map_err(|_| {
            AdminError::Rejected(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                "workspace validation interrupted",
            )
        })?;
    let path = result.map_err(|_| {
        AdminError::Rejected(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidArgument,
            "workspace must be an existing trusted local directory or an explicit mounted WSL path",
        )
    })?;
    Ok(WorkspaceBinding {
        canonical_path: path.path,
        object_key: path.object_key,
        environment: path.environment,
    })
}

async fn execute_admin(
    state: &SharedDaemonState,
    auth_generation: AuthenticatedGeneration,
    request: AdminIdentityRequest,
) -> Result<Value, AdminError> {
    let storage = &state.storage_handle;
    let admin = state.admin_principal;
    let response = match request {
        AdminIdentityRequest::EnableProjectWriteProtection {
            project_id,
            confirm,
        } => {
            storage
                .enable_project_write_protection(admin, project_id, confirm)
                .await?
        }
        AdminIdentityRequest::IssueProjectWritePermit { permit } => {
            storage.issue_project_write_permit(admin, permit).await?
        }
        AdminIdentityRequest::RevokeProjectWritePermit {
            project_id,
            permit_id,
        } => {
            storage
                .revoke_project_write_permit(admin, project_id, permit_id)
                .await?
        }
        AdminIdentityRequest::ProjectWriteProtectionStatus {
            project_id,
            principal_id,
            permit_id,
            issue_request_id,
        } => {
            storage
                .project_write_protection_status(
                    project_id,
                    principal_id,
                    permit_id,
                    issue_request_id,
                )
                .await?
        }
        AdminIdentityRequest::ProtectedWriteOutcome {
            project_id,
            principal_id,
            write_operation,
            idempotency_key,
        } => {
            storage
                .protected_write_outcome(project_id, principal_id, write_operation, idempotency_key)
                .await?
        }
        AdminIdentityRequest::ReviewMemoryEvidence { review } => {
            json!(storage.review_memory_evidence(admin, review).await?)
        }
        AdminIdentityRequest::MemoryEvidenceStatus {
            project_id,
            memory_id,
            revision,
        } => {
            json!({"review":storage.memory_evidence_status(project_id, memory_id, revision).await?})
        }
        AdminIdentityRequest::PurgeMemory {
            project_id,
            memory_id,
            expected_revision,
            write_generation,
            confirm,
            synthetic_data,
        } => {
            if !confirm || !synthetic_data {
                return Err(AdminError::Rejected(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "explicit confirmation of the soft-deleted target revision and synthetic-data use is required",
                ));
            }
            let erased = storage
                .purge_deleted_memory(
                    admin,
                    project_id,
                    memory_id,
                    expected_revision,
                    write_generation,
                )
                .await?;
            // This may fail independently after the logical transaction committed.
            let checkpoint = storage.checkpoint_truncate().await;
            let truncated = matches!(&checkpoint, Ok(stats) if stats.busy == 0 && stats.log_frames == 0 && stats.checkpointed_frames == 0);
            json!({
                "logical_state": "purged",
                "tombstone": erased,
                "wal": if truncated { "truncated" } else { "maintenance_pending" },
                "external_backup_or_device_erasure": "not_guaranteed",
            })
        }
        AdminIdentityRequest::MemoryPurgeStatus {
            project_id,
            memory_id,
        } => {
            let tombstone = storage.memory_purge_status(project_id, memory_id).await?;
            json!({"tombstone": tombstone, "wal": "not_checked"})
        }
        AdminIdentityRequest::ClockRecoveryPreview => {
            let mut pending = state.pending_clock_recovery.lock().await;
            *pending = None;
            let candidate = storage.clock_recovery_preview().await?;
            let recovery_id = Uuid::new_v4();
            let value = json!({
                "instance_id": state.instance_id,
                "recovery_id": recovery_id,
                "previous_floor_utc": candidate.previous_floor_utc,
                "proposed_utc": candidate.proposed_utc,
                "expires_in_seconds": 120,
                "retained_receipts": candidate.retained_receipts,
                "verification_budget_seconds": 15,
                "if_reply_is_lost": "Use clock-recovery-status with this recovery_id before preparing another request.",
                "impact": "Only confirm for a reviewed correct local clock. All existing Agent credentials will be revoked; issue fresh credentials. Pending old requests must be reconciled, never automatically replayed."
            });
            *pending = Some(ClockRecoveryPending {
                recovery_id,
                auth_generation: auth_generation.0,
                candidate,
            });
            value
        }
        AdminIdentityRequest::ClockRecoveryCommit {
            recovery_id,
            confirm,
        } => {
            if !confirm {
                return Err(AdminError::Rejected(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "explicit confirmation is required",
                ));
            }
            let candidate = state.pending_clock_recovery.lock().await.take()
                .filter(|preview| preview.recovery_id == recovery_id
                    && preview.auth_generation == auth_generation.0)
                .ok_or_else(|| StorageError::Conflict(
                    "no matching current clock recovery preview; use read-only status if outcome is unknown".to_owned()
                ))?;
            let result = storage.confirm_clock_recovery(admin, recovery_id, candidate.candidate)
                .await.map_err(|error| match error {
                    StorageError::ExecutionTimeout { .. } | StorageError::QueueTimeout { .. }
                    | StorageError::Cancelled | StorageError::WorkerClosed => AdminError::Rejected(
                        StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Unavailable,
                        "clock recovery timed out or did not confirm; use read-only status before any follow-up",
                    ),
                    StorageError::Conflict(_) => AdminError::Rejected(
                        StatusCode::CONFLICT, ErrorCode::Conflict,
                        "clock recovery preview is no longer valid; check status and review a fresh preview if needed",
                    ),
                    other => AdminError::Storage(other),
                })?;
            json!(result)
        }
        AdminIdentityRequest::ClockRecoveryStatus { recovery_id } => {
            let (write_generation, recovery) = storage.clock_recovery_status(recovery_id).await?;
            json!({"write_generation": write_generation, "recovery": recovery})
        }
        AdminIdentityRequest::CreateProject { name } => {
            json!(storage.create_project(admin, name).await?)
        }
        AdminIdentityRequest::GetProject { project_id } => {
            json!(storage.get_project(project_id).await?)
        }
        AdminIdentityRequest::RegisterWorkspace {
            project_id,
            location,
        } => json!(
            storage
                .register_workspace(admin, project_id, normalize(location).await?)
                .await?
        ),
        AdminIdentityRequest::LookupWorkspace { location } => {
            json!(storage.lookup_workspace(normalize(location).await?).await?)
        }
        AdminIdentityRequest::UnbindWorkspace { workspace_id } => {
            storage.unbind_workspace(admin, workspace_id).await?;
            json!({"workspace_id": workspace_id, "status": "unbound"})
        }
        AdminIdentityRequest::CreateAgent => {
            let (principal_id, agent_id) = storage.create_agent(admin).await?;
            json!({"principal_id": principal_id, "agent_id": agent_id})
        }
        AdminIdentityRequest::IssueCredential {
            principal_id,
            ttl_seconds,
        } => {
            if !(1..=2_592_000).contains(&ttl_seconds) {
                return Err(AdminError::Rejected(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "agent credential lifetime must be between 1 second and 30 days",
                ));
            }
            let token = SecretToken::generate_agent()
                .map_err(|_| credential_error("agent credential generation failed"))?;
            let credential_id = agent_credential_id(&token.agent_verifier());
            let (backend, fallback) =
                CredentialManager::agent_delivery_backends(state.credentials.policy());
            let delivery = CredentialManager::for_agent(
                &state.paths,
                state.credentials.policy(),
                credential_id,
            );
            let (backend, expires_at_ms) = issue_with_journal(
                storage,
                AgentIssuancePlan {
                    admin,
                    principal: principal_id,
                    credential: credential_id,
                    data_dir_id: state.paths.data_dir_id.clone(),
                    backend,
                    ttl_seconds,
                },
                token,
                fallback,
                move |backend, token| delivery.store_agent_at(token, backend),
            )
            .await?;
            json!({"credential_id": credential_id, "principal_id": principal_id,
                "credential_backend": backend, "expires_at_ms": expires_at_ms})
        }
        AdminIdentityRequest::AgentIssuanceStatus { credential_id } => {
            json!(storage.agent_issuance_status(credential_id).await?)
        }
        AdminIdentityRequest::ListAgentIssuances {
            principal_id,
            after_credential_id,
        } => {
            json!(
                storage
                    .list_agent_issuances(principal_id, after_credential_id)
                    .await?
            )
        }
        AdminIdentityRequest::CleanupAgentIssuance {
            credential_id,
            confirm,
        } => {
            if !confirm {
                return Err(AdminError::Rejected(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "unissued agent slot cleanup requires explicit confirmation",
                ));
            }
            let paths = state.paths.clone();
            cleanup_with_journal(
                storage,
                admin,
                credential_id,
                paths.data_dir_id.clone(),
                move |backend| {
                    CredentialManager::cleanup_unissued_agent(&paths, credential_id, backend)
                },
            )
            .await?;
            json!(storage.agent_issuance_status(credential_id).await?)
        }
        AdminIdentityRequest::RevokeCredential { credential_id } => {
            let backend = storage
                .revoke_agent_credential(admin, credential_id)
                .await?;
            let delivery = CredentialManager::for_agent(
                &state.paths,
                state.credentials.policy(),
                credential_id,
            );
            if !matches!(
                tokio::task::spawn_blocking(move || delivery.revoke(backend)).await,
                Ok(Ok(()))
            ) {
                return Err(credential_error(
                    "agent credential revoked; local secret cleanup did not complete",
                ));
            }
            json!({"credential_id": credential_id, "status": "revoked"})
        }
        AdminIdentityRequest::ListAgentCredentials {
            principal_id,
            after_credential_id,
        } => json!(
            storage
                .list_agent_credentials(principal_id, after_credential_id)
                .await?
        ),
        AdminIdentityRequest::SetGrant {
            principal_id,
            project_id,
            scope,
        } => {
            let session_id = storage
                .set_project_grant(admin, principal_id, project_id, scope)
                .await?;
            json!({"principal_id": principal_id, "project_id": project_id, "scope": scope, "session_id": session_id})
        }
    };
    Ok(response)
}

fn credential_error(message: &'static str) -> AdminError {
    AdminError::Rejected(
        StatusCode::INTERNAL_SERVER_ERROR,
        ErrorCode::Internal,
        message,
    )
}

/// Held under the existing management lock by the admin route. The closure
/// addresses only this ordinary credential's exact pre-recorded backend slot.
async fn issue_with_journal(
    storage: &StorageHandle,
    plan: AgentIssuancePlan,
    token: SecretToken,
    fallback: Option<CredentialBackendKind>,
    deliver: impl Fn(CredentialBackendKind, &SecretToken) -> Result<(), AgentBackendWriteError>
    + Send
    + 'static,
) -> Result<(CredentialBackendKind, i64), AdminError> {
    let mut backend = plan.backend;
    let admin = plan.admin;
    let credential = plan.credential;
    let verifier = token.agent_verifier();
    storage.begin_agent_issuance(plan).await?;

    let interrupted = || {
        credential_error(
            "agent credential delivery interrupted; reconcile issuance before retrying",
        )
    };
    let (result, deliver, token) =
        tokio::task::spawn_blocking(move || (deliver(backend, &token), deliver, token))
            .await
            .map_err(|_| interrupted())?;
    let delivered = match (result, fallback) {
        (Err(AgentBackendWriteError::UnavailableBeforeWrite), Some(alternative)) => {
            storage
                .retarget_prewrite_unavailable_agent_issuance(admin, credential)
                .await?;
            backend = alternative;
            tokio::task::spawn_blocking(move || deliver(backend, &token))
                .await
                .map_err(|_| interrupted())?
        }
        (result, _) => result,
    };
    delivered.map_err(|_| {
        credential_error("agent credential delivery unresolved; reconcile issuance before retrying")
    })?;
    // Never compensate a failed/unknown SQLite response with blind deletion.
    // The status route can find either the committed row or the journal.
    let expires_at_ms = storage
        .commit_agent_issuance(admin, credential, verifier, backend)
        .await?;
    Ok((backend, expires_at_ms))
}

async fn cleanup_with_journal(
    storage: &StorageHandle,
    admin: PrincipalId,
    credential: CredentialId,
    data_dir_id: String,
    cleanup: impl FnOnce(CredentialBackendKind) -> Result<(), mnemosyne_platform::PlatformError>
    + Send
    + 'static,
) -> Result<(), AdminError> {
    let Some(backend) = storage
        .begin_unissued_agent_cleanup(admin, credential, data_dir_id)
        .await?
    else {
        return Ok(());
    };
    if !matches!(
        tokio::task::spawn_blocking(move || cleanup(backend)).await,
        Ok(Ok(()))
    ) {
        return Err(credential_error(
            "unissued agent slot cleanup is still pending; reconcile before retrying",
        ));
    }
    storage
        .finish_unissued_agent_cleanup(admin, credential)
        .await?;
    Ok(())
}

#[cfg(test)]
mod issuance_tests;
