//! Explicit online (`POST /control/v1/daily-reissue`) and offline Daemon-only
//! read-only credential reissue and v13->v14 maintenance helpers.

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    body::Bytes,
    extract::{Extension, State},
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, ResolvedPaths, SecretToken,
    credentials::agent_credential_id,
};
use mnemosyne_protocol::daily_readers::{ReaderAction, ReaderChange, ReaderSet, ReaderSetFacts};
use mnemosyne_protocol::{
    CredentialBackendKind, ErrorCode,
    daily_reader::{
        DAILY_REISSUE_VERSION, DailyReaderStatus, DailyReissuePhase, DailyReissueRequest,
        DailyReissueResponse, MAX_DAILY_REISSUE_REQUEST_BYTES, MAX_DAILY_REISSUE_RESPONSE_BYTES,
        ReissueDbState,
    },
    identity::{CredentialId, PrincipalId, ProjectId, WorkspaceId},
};
use mnemosyne_storage::readers::{
    ChangeCommit, ResumeReaders, precheck_readers, target as member_target,
};
use mnemosyne_storage::{
    AgentIssuancePlan, CommitReaderReissue, CommittedReissueInfo, DAEMON_BOOTSTRAP_MIGRATIONS,
    OfflinePrecheckOutcome, ReissueStatusInfo, StorageConfig, StorageError, StorageWorker,
    precheck_offline_resume_readonly, workspace_proof_hex,
};
pub use mnemosyne_storage::{PREVIOUS_DAEMON_SCHEMA_VERSION, ReaderTarget};
use uuid::Uuid;

use crate::{
    AuthenticatedGeneration, DaemonError, SharedDaemonState, json_error_response, management_busy,
    overview::has_unsupported_future_version_above, stale_management_request,
};

const PREPARE_TTL: Duration = Duration::from_secs(30);
const MAX_ABORTED_REISSUE_HISTORY: usize = 256;

pub(super) fn record_aborted_reissue(aborted: &mut std::collections::VecDeque<Uuid>, op_id: Uuid) {
    if !aborted.contains(&op_id) {
        if aborted.len() >= MAX_ABORTED_REISSUE_HISTORY {
            aborted.pop_front();
        }
        aborted.push_back(op_id);
    }
}

pub(crate) struct PendingOnlineReissue {
    operation_id: Uuid,
    auth_generation: u64,
    project_id: ProjectId,
    workspace_id: WorkspaceId,
    principal_id: PrincipalId,
    old_credential_id: CredentialId,
    old_verifier: [u8; 32],
    new_credential_id: CredentialId,
    new_token: SecretToken,
    delivery_binding: String,
    auth_version: i64,
    approved_ttl_seconds: u32,
    auth_deadline_ms: Option<i64>,
    created_at: Instant,
}

fn encode_reissue_response(resp: &DailyReissueResponse) -> Response {
    let Ok(bytes) = serde_json::to_vec(resp) else {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "daily reissue response serialization failed",
        );
    };
    if bytes.len() > MAX_DAILY_REISSUE_RESPONSE_BYTES {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "daily reissue response exceeded size limit",
        );
    }
    (StatusCode::OK, [(CONTENT_TYPE, "application/json")], bytes).into_response()
}

pub(super) fn map_reissue_storage_error(err: StorageError) -> Response {
    match err {
        StorageError::Backpressure { .. } => json_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::RateLimited,
            "storage queue is full",
        ),
        StorageError::QueueTimeout { .. }
        | StorageError::ExecutionTimeout { .. }
        | StorageError::Cancelled => json_error_response(
            StatusCode::REQUEST_TIMEOUT,
            ErrorCode::Unavailable,
            "daily reissue storage operation timed out",
        ),
        StorageError::ClockUnavailable | StorageError::CommitOutcomeUnknown => json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Unavailable,
            "daily reissue unavailable or outcome unknown",
        ),
        StorageError::Conflict(_) => json_error_response(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "reader credential state conflicts with reissue",
        ),
        StorageError::InvalidArgument(_) => json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidArgument,
            "invalid daily reissue request",
        ),
        _ => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "daily reissue storage operation failed",
        ),
    }
}

pub(crate) async fn handle_daily_reissue(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_DAILY_REISSUE_REQUEST_BYTES {
        return json_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::InvalidArgument,
            "invalid or oversized request body",
        );
    }
    let Some(text) = std::str::from_utf8(&body)
        .ok()
        .filter(|text| text.trim_start().starts_with('{'))
    else {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidArgument,
            "invalid daily reissue request",
        );
    };
    let req = match serde_json::from_str::<DailyReissueRequest>(text) {
        Ok(req) if req.version == DAILY_REISSUE_VERSION => req,
        Ok(req) if req.version > DAILY_REISSUE_VERSION => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::Unsupported,
                "unsupported daily reissue request version",
            );
        }
        Ok(_) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidArgument,
                "invalid daily reissue request",
            );
        }
        Err(_) if has_unsupported_future_version_above(text, DAILY_REISSUE_VERSION) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::Unsupported,
                "unsupported daily reissue request version",
            );
        }
        Err(_) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidArgument,
                "invalid daily reissue request",
            );
        }
    };

    let Ok(_operation) = state.management.clone().try_lock_owned() else {
        return management_busy();
    };
    let Some(backend) = state.management_backend(generation) else {
        return stale_management_request();
    };
    if backend != CredentialBackendKind::ProtectedSecretFile {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::Unsupported,
            "daily reissue requires protected file backend",
        );
    }
    if req.expected_instance != state.instance_id || req.expected_generation.get() != generation.0 {
        return json_error_response(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "daemon instance or credential generation changed",
        );
    }

    let target = ReaderTarget {
        project_id: ProjectId(req.project_id),
        workspace_id: WorkspaceId(req.workspace_id),
        principal_id: PrincipalId(req.principal_id),
        credential_id: CredentialId(req.old_credential_id),
        delivery_binding: req.delivery_binding.clone(),
    };

    match req.phase {
        DailyReissuePhase::Prepare => {
            if !req.confirm || req.new_credential_id.is_some() {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "reissue prepare requires explicit confirmation and no preselected credential",
                );
            }
            if state
                .aborted_reissues
                .lock()
                .await
                .contains(&req.operation_id)
            {
                return json_error_response(
                    StatusCode::CONFLICT,
                    ErrorCode::Conflict,
                    "reissue operation was already fenced or aborted",
                );
            }
            let old_id = target.credential_id;
            let paths = state.paths.clone();
            let old_token = match tokio::task::spawn_blocking(move || {
                CredentialManager::for_agent(&paths, CredentialPolicy::ProtectedFileOnly, old_id)
                    .load_agent(old_id)
            })
            .await
            {
                Ok(Ok(tok)) => tok,
                _ => {
                    return json_error_response(
                        StatusCode::CONFLICT,
                        ErrorCode::Conflict,
                        "existing reader credential slot unavailable",
                    );
                }
            };
            let old_verifier = old_token.agent_verifier();
            let prepared = match state
                .storage_handle
                .prepare_reader_reissue(
                    req.request_id,
                    target.clone(),
                    req.workspace_proof.clone(),
                    old_verifier,
                    req.requested_ttl_seconds,
                    None,
                )
                .await
            {
                Ok(p) => p,
                Err(err) => return map_reissue_storage_error(err),
            };
            let Ok(new_token) = SecretToken::generate_agent() else {
                return json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    "failed to generate replacement credential",
                );
            };
            let new_credential_id = agent_credential_id(&new_token.agent_verifier());
            if new_credential_id == old_id {
                return json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    "replacement selector collided",
                );
            }
            if state.management_backend(generation) != Some(backend) {
                return stale_management_request();
            }
            let mut slot = state.pending_reissue.lock().await;
            *slot = Some(PendingOnlineReissue {
                operation_id: req.operation_id,
                auth_generation: generation.0,
                project_id: target.project_id,
                workspace_id: target.workspace_id,
                principal_id: target.principal_id,
                old_credential_id: old_id,
                old_verifier,
                new_credential_id,
                new_token,
                delivery_binding: target.delivery_binding,
                auth_version: prepared.auth_version,
                approved_ttl_seconds: prepared.approved_ttl_seconds,
                auth_deadline_ms: prepared.auth_deadline_ms,
                created_at: Instant::now(),
            });
            drop(slot);
            encode_reissue_response(&DailyReissueResponse {
                version: DAILY_REISSUE_VERSION,
                phase: DailyReissuePhase::Prepare,
                request_id: req.request_id,
                operation_id: req.operation_id,
                instance_id: state.instance_id,
                credential_generation: generation.0,
                state: ReissueDbState::Prepared,
                old_credential_id: old_id.0,
                new_credential_id: new_credential_id.0,
                auth_version: Some(prepared.auth_version),
                approved_ttl_seconds: Some(prepared.approved_ttl_seconds),
                expires_at_ms: None,
                new_status: None,
                old_revoked: None,
            })
        }
        DailyReissuePhase::Commit => {
            let Some(new_id_raw) = req.new_credential_id else {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "reissue commit requires prepared new_credential_id",
                );
            };
            if !req.confirm || new_id_raw == req.old_credential_id {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "reissue commit requires explicit confirmation",
                );
            }
            if state
                .aborted_reissues
                .lock()
                .await
                .contains(&req.operation_id)
            {
                return json_error_response(
                    StatusCode::CONFLICT,
                    ErrorCode::Conflict,
                    "reissue operation was already fenced or aborted",
                );
            }
            let new_id = CredentialId(new_id_raw);
            let pending = {
                let mut slot = state.pending_reissue.lock().await;
                slot.take_if(|p| {
                    p.operation_id == req.operation_id
                        && p.auth_generation == generation.0
                        && p.old_credential_id == target.credential_id
                        && p.new_credential_id == new_id
                        && p.project_id == target.project_id
                        && p.workspace_id == target.workspace_id
                        && p.principal_id == target.principal_id
                        && p.delivery_binding == target.delivery_binding
                        && p.created_at.elapsed() <= PREPARE_TTL
                })
            };
            let Some(pending) = pending else {
                return json_error_response(
                    StatusCode::CONFLICT,
                    ErrorCode::Conflict,
                    "no matching prepared reader reissue operation",
                );
            };

            // Step 1: Record durable v12 incomplete issuance BEFORE touching the filesystem slot.
            let plan = AgentIssuancePlan {
                admin: state.admin_principal,
                principal: pending.principal_id,
                credential: pending.new_credential_id,
                data_dir_id: state.paths.data_dir_id.clone(),
                backend: CredentialBackendKind::ProtectedSecretFile,
                ttl_seconds: pending.approved_ttl_seconds,
            };
            if let Err(err) = state.storage_handle.begin_agent_issuance(plan).await {
                return map_reissue_storage_error(err);
            }

            // Step 2: Deliver and read-back verify the protected file slot.
            let delivery = CredentialManager::for_agent(
                &state.paths,
                CredentialPolicy::ProtectedFileOnly,
                pending.new_credential_id,
            );
            let new_verifier = pending.new_token.agent_verifier();
            let token_for_write = pending.new_token;
            let delivered = tokio::task::spawn_blocking(move || {
                delivery
                    .store_agent_at(&token_for_write, CredentialBackendKind::ProtectedSecretFile)
            })
            .await;
            if !matches!(delivered, Ok(Ok(()))) {
                return json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    "replacement reader slot delivery unresolved; reconcile before retrying",
                );
            }

            // Step 3: Single atomic SQLite transaction (CAS revoke old + insert scoped_reader + binding + audits + delete incomplete).
            let shutdown = state.shutdown_token.clone();
            let committed = match state
                .storage_handle
                .commit_reader_reissue(
                    CommitReaderReissue {
                        admin: state.admin_principal,
                        operation_id: pending.operation_id,
                        target,
                        request_id: req.request_id,
                        workspace_proof: req.workspace_proof,
                        old_verifier: pending.old_verifier,
                        new_credential_id: pending.new_credential_id,
                        new_verifier,
                        expected_auth_version: pending.auth_version,
                        requested_ttl_seconds: Some(pending.approved_ttl_seconds),
                        auth_deadline_ms: pending.auth_deadline_ms,
                    },
                    move || !shutdown.is_cancelled(),
                )
                .await
            {
                Ok(c) => c,
                Err(err) => return map_reissue_storage_error(err),
            };

            encode_reissue_response(&DailyReissueResponse {
                version: DAILY_REISSUE_VERSION,
                phase: DailyReissuePhase::Commit,
                request_id: req.request_id,
                operation_id: req.operation_id,
                instance_id: state.instance_id,
                credential_generation: generation.0,
                state: ReissueDbState::Committed,
                old_credential_id: pending.old_credential_id.0,
                new_credential_id: pending.new_credential_id.0,
                auth_version: Some(committed.auth_version),
                approved_ttl_seconds: Some(committed.approved_ttl_seconds),
                expires_at_ms: Some(committed.expires_at_ms),
                new_status: Some(DailyReaderStatus::Active),
                old_revoked: Some(true),
            })
        }
        DailyReissuePhase::Status => {
            let Some(new_id_raw) = req.new_credential_id else {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "reissue status requires new_credential_id",
                );
            };
            if new_id_raw == req.old_credential_id {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "old and new credential ids must differ",
                );
            }
            let new_id = CredentialId(new_id_raw);
            let status = match state
                .storage_handle
                .reissue_operation_status(
                    req.operation_id,
                    target.clone(),
                    new_id,
                    state.paths.data_dir_id.clone(),
                    req.request_id,
                    req.workspace_proof,
                )
                .await
            {
                Ok(s) => s,
                Err(err) => return map_reissue_storage_error(err),
            };
            if state.management_backend(generation) != Some(backend) {
                return stale_management_request();
            }
            // Read-only inspection of in-memory prepared state (zero mutation; never
            // touches unrelated prepared operations!).
            let (effective_state, effective_auth_version, effective_ttl) =
                if status.state == ReissueDbState::NotStarted {
                    let slot = state.pending_reissue.lock().await;
                    let matches_prepared = slot.as_ref().filter(|p| {
                        p.operation_id == req.operation_id
                            && p.auth_generation == generation.0
                            && p.old_credential_id == target.credential_id
                            && p.new_credential_id == new_id
                            && p.project_id == target.project_id
                            && p.workspace_id == target.workspace_id
                            && p.principal_id == target.principal_id
                            && p.delivery_binding == target.delivery_binding
                            && p.created_at.elapsed() <= PREPARE_TTL
                    });
                    if let Some(p) = matches_prepared {
                        (
                            ReissueDbState::Prepared,
                            Some(p.auth_version),
                            Some(p.approved_ttl_seconds),
                        )
                    } else {
                        (
                            status.state,
                            status.auth_version,
                            status.approved_ttl_seconds,
                        )
                    }
                } else {
                    (
                        status.state,
                        status.auth_version,
                        status.approved_ttl_seconds,
                    )
                };
            encode_reissue_response(&DailyReissueResponse {
                version: DAILY_REISSUE_VERSION,
                phase: DailyReissuePhase::Status,
                request_id: req.request_id,
                operation_id: req.operation_id,
                instance_id: state.instance_id,
                credential_generation: generation.0,
                state: effective_state,
                old_credential_id: req.old_credential_id,
                new_credential_id: new_id_raw,
                auth_version: effective_auth_version,
                approved_ttl_seconds: effective_ttl,
                expires_at_ms: status.expires_at_ms,
                new_status: status.new_status,
                old_revoked: status.old_revoked,
            })
        }
        DailyReissuePhase::CleanupUncommitted => {
            let Some(new_id_raw) = req.new_credential_id else {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "reissue cleanup requires new_credential_id",
                );
            };
            if !req.confirm || new_id_raw == req.old_credential_id {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidArgument,
                    "reissue cleanup requires explicit confirmation",
                );
            }
            let new_id = CredentialId(new_id_raw);
            let status = match state
                .storage_handle
                .reissue_operation_status(
                    req.operation_id,
                    target.clone(),
                    new_id,
                    state.paths.data_dir_id.clone(),
                    req.request_id,
                    req.workspace_proof,
                )
                .await
            {
                Ok(s) => s,
                Err(err) => return map_reissue_storage_error(err),
            };
            match status.state {
                ReissueDbState::UncommittedIncomplete
                | ReissueDbState::UncommittedCleanupPending => {
                    // Fence matching in-memory prepare (never disturbing unrelated operations)
                    // and record this operation_id as aborted so no late Commit can succeed.
                    {
                        let mut slot = state.pending_reissue.lock().await;
                        if slot.as_ref().is_some_and(|p| {
                            p.operation_id == req.operation_id
                                || (p.new_credential_id == new_id
                                    && p.principal_id == target.principal_id
                                    && p.old_credential_id == target.credential_id
                                    && p.project_id == target.project_id
                                    && p.workspace_id == target.workspace_id
                                    && p.delivery_binding == target.delivery_binding)
                        }) {
                            slot.take();
                        }
                        let mut aborted = state.aborted_reissues.lock().await;
                        record_aborted_reissue(&mut aborted, req.operation_id);
                    }
                    let cleanup_backend = match state
                        .storage_handle
                        .begin_unissued_agent_cleanup(
                            state.admin_principal,
                            new_id,
                            state.paths.data_dir_id.clone(),
                        )
                        .await
                    {
                        Ok(b) => b,
                        Err(err) => return map_reissue_storage_error(err),
                    };
                    if let Some(cb) = cleanup_backend {
                        if cb != CredentialBackendKind::ProtectedSecretFile {
                            return json_error_response(
                                StatusCode::CONFLICT,
                                ErrorCode::Conflict,
                                "unissued replacement slot belongs to another backend",
                            );
                        }
                        let paths = state.paths.clone();
                        let removed = tokio::task::spawn_blocking(move || {
                            CredentialManager::cleanup_unissued_agent(&paths, new_id, cb)
                        })
                        .await;
                        if !matches!(removed, Ok(Ok(()))) {
                            return json_error_response(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                ErrorCode::Internal,
                                "unissued replacement slot cleanup still pending",
                            );
                        }
                        if let Err(err) = state
                            .storage_handle
                            .finish_unissued_agent_cleanup(state.admin_principal, new_id)
                            .await
                        {
                            return map_reissue_storage_error(err);
                        }
                    }
                    encode_reissue_response(&DailyReissueResponse {
                        version: DAILY_REISSUE_VERSION,
                        phase: DailyReissuePhase::CleanupUncommitted,
                        request_id: req.request_id,
                        operation_id: req.operation_id,
                        instance_id: state.instance_id,
                        credential_generation: generation.0,
                        state: ReissueDbState::UncommittedCleaned,
                        old_credential_id: req.old_credential_id,
                        new_credential_id: new_id_raw,
                        auth_version: None,
                        approved_ttl_seconds: None,
                        expires_at_ms: None,
                        new_status: None,
                        old_revoked: None,
                    })
                }
                ReissueDbState::UncommittedCleaned | ReissueDbState::NotStarted => {
                    // Fence any matching in-memory prepare for this exact operation (leaving
                    // any unrelated operation's prepare completely untouched!) so a late Commit
                    // for an aborted operation is guaranteed to fail with 409 Conflict.
                    {
                        let mut slot = state.pending_reissue.lock().await;
                        if slot.as_ref().is_some_and(|p| {
                            p.operation_id == req.operation_id
                                || (p.new_credential_id == new_id
                                    && p.principal_id == target.principal_id
                                    && p.old_credential_id == target.credential_id
                                    && p.project_id == target.project_id
                                    && p.workspace_id == target.workspace_id
                                    && p.delivery_binding == target.delivery_binding)
                        }) {
                            slot.take();
                        }
                        let mut aborted = state.aborted_reissues.lock().await;
                        record_aborted_reissue(&mut aborted, req.operation_id);
                    }
                    encode_reissue_response(&DailyReissueResponse {
                        version: DAILY_REISSUE_VERSION,
                        phase: DailyReissuePhase::CleanupUncommitted,
                        request_id: req.request_id,
                        operation_id: req.operation_id,
                        instance_id: state.instance_id,
                        credential_generation: generation.0,
                        state: status.state,
                        old_credential_id: req.old_credential_id,
                        new_credential_id: new_id_raw,
                        auth_version: None,
                        approved_ttl_seconds: None,
                        expires_at_ms: None,
                        new_status: None,
                        old_revoked: None,
                    })
                }
                ReissueDbState::Committed | ReissueDbState::Conflict | ReissueDbState::Prepared => {
                    json_error_response(
                        StatusCode::CONFLICT,
                        ErrorCode::Conflict,
                        "cannot run uncommitted cleanup on committed or conflicting reissue",
                    )
                }
            }
        }
    }
}

/// Verifies offline administrator slot possession (exact key + readable valid private secret file)
/// without reviving the stopped instance's network token.
fn verify_offline_admin_possession(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
) -> Result<(), DaemonError> {
    let actual_key =
        mnemosyne_platform::fs_sec::daily::inspect_private_single_link_key(&paths.secret_file)
            .map_err(|_| DaemonError::InvalidConfig("offline admin slot invalid".into()))?;
    if actual_key != expected_auth_key {
        return Err(DaemonError::InvalidConfig(
            "offline admin slot object changed".into(),
        ));
    }
    let _token = CredentialManager::new(paths, CredentialPolicy::ProtectedFileOnly)
        .load(Some(CredentialBackendKind::ProtectedSecretFile))?;
    Ok(())
}

fn ensure_no_sqlite_sidecars(db_file: &Path) -> Result<(), DaemonError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = db_file.as_os_str().to_owned();
        name.push(suffix);
        if !std::fs::symlink_metadata(name).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(DaemonError::InvalidConfig(
                "unexpected sqlite sidecar after offline maintenance".into(),
            ));
        }
    }
    Ok(())
}

/// Read-only offline pre-promotion check executed by the Daemon child while holding `ResumeLock`
/// BEFORE `lock.promote(b)`. Creates zero sidecars and performs zero DB mutations.
#[allow(clippy::too_many_arguments)]
pub fn offline_precheck_resume(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
    previous: Uuid,
    target: &ReaderTarget,
    canonical_path: &str,
    workspace_object_key: &str,
    allow_previous_control_head: bool,
    allow_v13_for_upgrade: bool,
) -> Result<OfflinePrecheckOutcome, DaemonError> {
    verify_offline_admin_possession(paths, expected_auth_key)?;
    let token = CredentialManager::for_agent(
        paths,
        CredentialPolicy::ProtectedFileOnly,
        target.credential_id,
    )
    .load_agent(target.credential_id)?;
    let outcome = precheck_offline_resume_readonly(
        &paths.db_file,
        previous,
        target,
        canonical_path,
        workspace_object_key,
        token.agent_verifier(),
        allow_previous_control_head,
        allow_v13_for_upgrade,
    )?;
    ensure_no_sqlite_sidecars(&paths.db_file)?;
    Ok(outcome)
}

/// Offline in-place v13 -> v14 schema upgrade executed by the Daemon child under exclusive
/// `ResumeLock` (WITHOUT promoting `daemon.lock`, rotating admin token, binding TCP, or
/// appending to `daemon_lifecycle_ledger`).
pub async fn offline_upgrade_v13_to_v14(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
    previous: Uuid,
    check: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<(), DaemonError> {
    verify_offline_admin_possession(paths, expected_auth_key)?;
    if !check() {
        return Err(DaemonError::InvalidConfig("upgrade aborted".into()));
    }
    let mut cfg = StorageConfig::new(&paths.db_file);
    cfg.durable_wal = true;
    cfg.instance_id = Some(previous);
    let check_arc = Arc::new(check);
    let open_check = check_arc.clone();
    let (worker, _) =
        StorageWorker::open_maintenance_upgrade_v13(cfg, (), previous, move || open_check())?;
    let handle = worker.handle();
    let migration_res = handle.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await;
    let shutdown_res = worker.shutdown().await;
    let report = migration_res?;
    shutdown_res?;
    if report.initial_version != mnemosyne_storage::PREVIOUS_DAEMON_SCHEMA_VERSION
        || report.current_version != mnemosyne_storage::CURRENT_DAEMON_SCHEMA_VERSION
        || report.applied_versions != [mnemosyne_storage::CURRENT_DAEMON_SCHEMA_VERSION]
    {
        return Err(DaemonError::InvalidConfig(
            "unexpected v13->v14 migration result".into(),
        ));
    }
    ensure_no_sqlite_sidecars(&paths.db_file)?;
    Ok(())
}

/// Exclusive offline maintenance session for pre-promotion reader reissue on a v14 DB.
/// Does NOT promote `daemon.lock`, rotate admin token, bind TCP, or append a boot entry.
pub struct OfflineReissueSession {
    readers: Option<ReaderSet>,
    worker: StorageWorker,
    paths: ResolvedPaths,
    admin: PrincipalId,
    target: ReaderTarget,
    canonical_path: String,
    workspace_object_key: String,
    old_verifier: [u8; 32],
    new_credential_id: CredentialId,
    new_token: SecretToken,
    auth_version: i64,
    approved_ttl_seconds: u32,
    auth_deadline_ms: Option<i64>,
}

impl OfflineReissueSession {
    #[allow(clippy::too_many_arguments)]
    pub async fn prepare(
        paths: ResolvedPaths,
        expected_auth_key: &str,
        previous: Uuid,
        target: ReaderTarget,
        canonical_path: String,
        workspace_object_key: String,
        allow_previous_control_head: bool,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(Self, CredentialId, i64, u32), DaemonError> {
        Self::prepare_inner(
            paths,
            expected_auth_key,
            previous,
            target,
            canonical_path,
            workspace_object_key,
            allow_previous_control_head,
            check,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn prepare_readers(
        paths: ResolvedPaths,
        expected_auth_key: &str,
        previous: Uuid,
        readers: ReaderSet,
        principal_id: Uuid,
        canonical_path: String,
        workspace_object_key: String,
        allow_previous_control_head: bool,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(Self, CredentialId, i64, u32), DaemonError> {
        if allow_previous_control_head {
            return Err(crate::rejected());
        }
        let target = member_target(&readers, principal_id)?;
        Self::prepare_inner(
            paths,
            expected_auth_key,
            previous,
            target,
            canonical_path,
            workspace_object_key,
            false,
            check,
            Some(readers),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_inner(
        paths: ResolvedPaths,
        expected_auth_key: &str,
        previous: Uuid,
        target: ReaderTarget,
        canonical_path: String,
        workspace_object_key: String,
        allow_previous_control_head: bool,
        check: impl Fn() -> bool + Send + Sync + 'static,
        readers: Option<ReaderSet>,
    ) -> Result<(Self, CredentialId, i64, u32), DaemonError> {
        verify_offline_admin_possession(&paths, expected_auth_key)?;
        let old_token = CredentialManager::for_agent(
            &paths,
            CredentialPolicy::ProtectedFileOnly,
            target.credential_id,
        )
        .load_agent(target.credential_id)?;
        let old_verifier = old_token.agent_verifier();

        let (admin, expected_auth) = if let Some(set) = &readers {
            let (admin, facts) = precheck_readers(
                &paths.db_file,
                previous,
                &ResumeReaders {
                    readers: set.clone(),
                    path: canonical_path.clone(),
                    key: workspace_object_key.clone(),
                    verifiers: vec![(target.credential_id.0, old_verifier)],
                },
            )?;
            let current = facts
                .members
                .iter()
                .find(|m| m.member.credential_id == target.credential_id.0)
                .ok_or_else(crate::rejected)?;
            if !facts.admitted || !current.facts.reissue_eligible {
                return Err(crate::rejected());
            }
            (
                admin,
                Some(current.auth_version.ok_or_else(crate::rejected)?),
            )
        } else {
            let precheck = precheck_offline_resume_readonly(
                &paths.db_file,
                previous,
                &target,
                &canonical_path,
                &workspace_object_key,
                old_verifier,
                allow_previous_control_head,
                false,
            )?;
            if !precheck.facts.reissue_eligible {
                return Err(DaemonError::InvalidConfig(
                    "offline reader credential is not eligible for reissue".into(),
                ));
            }

            (precheck.admin, None)
        };
        let mut cfg = StorageConfig::new(&paths.db_file);
        cfg.durable_wal = true;
        cfg.instance_id = Some(previous);
        let check_arc = Arc::new(check);
        let open_check = check_arc.clone();
        let (worker, _) = StorageWorker::open_resume_with_options(
            cfg,
            (),
            previous,
            allow_previous_control_head,
            move || open_check(),
        )?;
        let handle = worker.handle();
        let req_id = Uuid::new_v4();
        let proof = workspace_proof_hex(
            req_id,
            target.project_id.0,
            target.workspace_id.0,
            &canonical_path,
            &workspace_object_key,
        )
        .ok_or_else(|| DaemonError::InvalidConfig("workspace proof invalid".into()))?;
        let prepared = if let (Some(set), Some(version)) = (&readers, expected_auth) {
            let q = ReaderChange {
                readers: set.clone(),
                principal_id: target.principal_id.0,
                operation_id: Uuid::new_v4(),
                action: ReaderAction::Reissue {
                    expected_auth_version: version,
                    requested_ttl_seconds: mnemosyne_protocol::daily_reader::MAX_READER_TTL_SECONDS,
                },
                phase: DailyReissuePhase::Prepare,
                old_credential_id: None,
                new_credential_id: None,
                confirm: false,
            };
            handle
                .prepare_reader_change(req_id, proof, q, Some(old_verifier))
                .await
                .and_then(|ttl| {
                    ttl.map(|t| (version, t, None))
                        .ok_or(StorageError::Cancelled)
                })
        } else {
            handle
                .prepare_reader_reissue(req_id, target.clone(), proof, old_verifier, None, None)
                .await
                .map(|p| (p.auth_version, p.approved_ttl_seconds, p.auth_deadline_ms))
        };
        let (auth_version, approved_ttl_seconds, auth_deadline_ms) = match prepared {
            Ok(p) => p,
            Err(e) => {
                let _ = worker.shutdown().await;
                return Err(e.into());
            }
        };
        let new_token = SecretToken::generate_agent().map_err(|e| {
            DaemonError::InvalidConfig(format!("failed to generate replacement token: {e}"))
        })?;
        let new_credential_id = agent_credential_id(&new_token.agent_verifier());
        if new_credential_id == target.credential_id {
            let _ = worker.shutdown().await;
            return Err(DaemonError::InvalidConfig(
                "replacement selector collided".into(),
            ));
        }

        Ok((
            Self {
                worker,
                paths,
                admin,
                readers,
                target,
                canonical_path,
                workspace_object_key,
                old_verifier,
                new_credential_id,
                new_token,
                auth_version,
                approved_ttl_seconds,
                auth_deadline_ms,
            },
            new_credential_id,
            auth_version,
            approved_ttl_seconds,
        ))
    }

    pub async fn commit_and_close(
        self,
        operation_id: Uuid,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<CommittedReissueInfo, DaemonError> {
        let handle = self.worker.handle();
        let plan = AgentIssuancePlan {
            admin: self.admin,
            principal: self.target.principal_id,
            credential: self.new_credential_id,
            data_dir_id: self.paths.data_dir_id.clone(),
            backend: CredentialBackendKind::ProtectedSecretFile,
            ttl_seconds: self.approved_ttl_seconds,
        };
        let check = Arc::new(check);
        let result = async {
            if !check() {
                return Err(DaemonError::InvalidConfig("reissue aborted".into()));
            }
            handle.begin_agent_issuance(plan).await?;
            if !check() {
                return Err(DaemonError::InvalidConfig(
                    "reissue aborted before slot write".into(),
                ));
            }
            let delivery = CredentialManager::for_agent(
                &self.paths,
                CredentialPolicy::ProtectedFileOnly,
                self.new_credential_id,
            );
            let new_verifier = self.new_token.agent_verifier();
            let token_for_write = self.new_token;
            let delivered = tokio::task::spawn_blocking(move || {
                delivery
                    .store_agent_at(&token_for_write, CredentialBackendKind::ProtectedSecretFile)
            })
            .await;
            if !matches!(delivered, Ok(Ok(()))) {
                return Err(DaemonError::InvalidConfig(
                    "offline replacement reader slot delivery unresolved".into(),
                ));
            }
            if !check() {
                return Err(DaemonError::InvalidConfig(
                    "reissue aborted before DB commit".into(),
                ));
            }
            let req_id = Uuid::new_v4();
            let proof = workspace_proof_hex(
                req_id,
                self.target.project_id.0,
                self.target.workspace_id.0,
                &self.canonical_path,
                &self.workspace_object_key,
            )
            .ok_or_else(|| DaemonError::InvalidConfig("workspace proof invalid".into()))?;
            let commit_check = Arc::clone(&check);
            if let Some(readers) = self.readers {
                let change = ReaderChange {
                    readers,
                    principal_id: self.target.principal_id.0,
                    operation_id,
                    phase: DailyReissuePhase::Commit,
                    action: ReaderAction::Reissue {
                        expected_auth_version: self.auth_version,
                        requested_ttl_seconds: self.approved_ttl_seconds,
                    },
                    old_credential_id: Some(self.target.credential_id.0),
                    new_credential_id: Some(self.new_credential_id.0),
                    confirm: true,
                };
                let result = handle
                    .commit_reader_change(
                        ChangeCommit {
                            admin: self.admin,
                            request_id: req_id,
                            workspace_proof: proof,
                            change,
                            data_dir_id: self.paths.data_dir_id.clone(),
                            old_verifier: Some(self.old_verifier),
                            new_verifier: Some(new_verifier),
                            approved_ttl_seconds: Some(self.approved_ttl_seconds),
                        },
                        move || commit_check(),
                    )
                    .await?;
                return Ok(CommittedReissueInfo {
                    auth_version: result.auth_version.ok_or_else(crate::rejected)?,
                    approved_ttl_seconds: result
                        .approved_ttl_seconds
                        .ok_or_else(crate::rejected)?,
                    expires_at_ms: result.expires_at_ms.ok_or_else(crate::rejected)?,
                });
            }
            let committed = handle
                .commit_reader_reissue(
                    CommitReaderReissue {
                        admin: self.admin,
                        operation_id,
                        target: self.target,
                        request_id: req_id,
                        workspace_proof: proof,
                        old_verifier: self.old_verifier,
                        new_credential_id: self.new_credential_id,
                        new_verifier,
                        expected_auth_version: self.auth_version,
                        requested_ttl_seconds: Some(self.approved_ttl_seconds),
                        auth_deadline_ms: self.auth_deadline_ms,
                    },
                    move || commit_check(),
                )
                .await?;
            Ok(committed)
        }
        .await;

        let shutdown = self.worker.shutdown().await;
        let committed = result?;
        shutdown?;
        ensure_no_sqlite_sidecars(&self.paths.db_file)?;
        Ok(committed)
    }

    pub async fn abort_and_close(self) {
        let _ = self.worker.shutdown().await;
    }
}

/// Offline read-only reconciliation query for `reissue-pending-v1.json` executed by the
/// Daemon child under exclusive `ResumeLock`.
#[allow(clippy::too_many_arguments)]
pub async fn offline_reconcile_reissue_status(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
    previous: Uuid,
    operation_id: Uuid,
    target: ReaderTarget,
    new_credential_id: CredentialId,
    canonical_path: &str,
    workspace_object_key: &str,
    allow_previous_control_head: bool,
) -> Result<ReissueStatusInfo, DaemonError> {
    verify_offline_admin_possession(paths, expected_auth_key)?;
    let mut cfg = StorageConfig::new(&paths.db_file);
    cfg.durable_wal = true;
    cfg.instance_id = Some(previous);
    let (worker, _) = StorageWorker::open_resume_with_options(
        cfg,
        (),
        previous,
        allow_previous_control_head,
        || true,
    )?;
    let handle = worker.handle();
    let req_id = Uuid::new_v4();
    let proof = workspace_proof_hex(
        req_id,
        target.project_id.0,
        target.workspace_id.0,
        canonical_path,
        workspace_object_key,
    )
    .ok_or_else(|| DaemonError::InvalidConfig("workspace proof invalid".into()))?;
    let status = handle
        .reissue_operation_status(
            operation_id,
            target,
            new_credential_id,
            paths.data_dir_id.clone(),
            req_id,
            proof,
        )
        .await;
    let shutdown = worker.shutdown().await;
    let status = status?;
    shutdown?;
    ensure_no_sqlite_sidecars(&paths.db_file)?;
    Ok(status)
}

/// Offline confirmed fence & cleanup for an uncommitted reissue slot executed by the
/// Daemon child under exclusive `ResumeLock`.
#[allow(clippy::too_many_arguments)]
pub async fn offline_reconcile_cleanup_uncommitted(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
    previous: Uuid,
    operation_id: Uuid,
    target: ReaderTarget,
    new_credential_id: CredentialId,
    canonical_path: &str,
    workspace_object_key: &str,
    allow_previous_control_head: bool,
) -> Result<ReissueDbState, DaemonError> {
    verify_offline_admin_possession(paths, expected_auth_key)?;
    let mut cfg = StorageConfig::new(&paths.db_file);
    cfg.durable_wal = true;
    cfg.instance_id = Some(previous);
    let (worker, _) = StorageWorker::open_resume_with_options(
        cfg,
        (),
        previous,
        allow_previous_control_head,
        || true,
    )?;
    let handle = worker.handle();
    let req_id = Uuid::new_v4();
    let proof = workspace_proof_hex(
        req_id,
        target.project_id.0,
        target.workspace_id.0,
        canonical_path,
        workspace_object_key,
    )
    .ok_or_else(|| DaemonError::InvalidConfig("workspace proof invalid".into()))?;
    let result = async {
        let status = handle
            .reissue_operation_status(
                operation_id,
                target,
                new_credential_id,
                paths.data_dir_id.clone(),
                req_id,
                proof,
            )
            .await?;
        match status.state {
            ReissueDbState::UncommittedIncomplete | ReissueDbState::UncommittedCleanupPending => {
                let admin = handle.initialize_admin_principal().await?;
                if let Some(cb) = handle
                    .begin_unissued_agent_cleanup(
                        admin,
                        new_credential_id,
                        paths.data_dir_id.clone(),
                    )
                    .await?
                {
                    if cb != CredentialBackendKind::ProtectedSecretFile {
                        return Err(DaemonError::InvalidConfig(
                            "offline uncommitted slot belongs to another backend".into(),
                        ));
                    }
                    let p = paths.clone();
                    let removed = tokio::task::spawn_blocking(move || {
                        CredentialManager::cleanup_unissued_agent(&p, new_credential_id, cb)
                    })
                    .await;
                    if !matches!(removed, Ok(Ok(()))) {
                        return Err(DaemonError::InvalidConfig(
                            "offline uncommitted slot cleanup still pending".into(),
                        ));
                    }
                    handle
                        .finish_unissued_agent_cleanup(admin, new_credential_id)
                        .await?;
                }
                Ok(ReissueDbState::UncommittedCleaned)
            }
            ReissueDbState::UncommittedCleaned | ReissueDbState::NotStarted => Ok(status.state),
            _ => Err(DaemonError::InvalidConfig(
                "cannot clean up committed or conflicting reissue".into(),
            )),
        }
    }
    .await;
    let shutdown = worker.shutdown().await;
    let state = result?;
    shutdown?;
    ensure_no_sqlite_sidecars(&paths.db_file)?;
    Ok(state)
}

pub(super) fn reader_verifier(paths: &ResolvedPaths, id: Uuid) -> Result<[u8; 32], DaemonError> {
    let credential = CredentialId(id);
    Ok(
        CredentialManager::for_agent(paths, CredentialPolicy::ProtectedFileOnly, credential)
            .load_agent(credential)?
            .agent_verifier(),
    )
}

pub fn offline_precheck_readers(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
    previous: Uuid,
    readers: &ReaderSet,
    canonical_path: &str,
    workspace_object_key: &str,
    deliverable: &[Uuid],
) -> Result<ReaderSetFacts, DaemonError> {
    verify_offline_admin_possession(paths, expected_auth_key)?;
    if !readers.valid()
        || deliverable.len() > readers.members.len()
        || deliverable.windows(2).any(|p| p[0] == p[1])
        || !deliverable
            .iter()
            .all(|id| readers.members.iter().any(|m| m.credential_id == *id))
    {
        return Err(crate::rejected());
    }
    let verifiers = deliverable
        .iter()
        .filter_map(|id| reader_verifier(paths, *id).ok().map(|v| (*id, v)))
        .collect();
    let (_, facts) = precheck_readers(
        &paths.db_file,
        previous,
        &ResumeReaders {
            readers: readers.clone(),
            path: canonical_path.into(),
            key: workspace_object_key.into(),
            verifiers,
        },
    )?;
    ensure_no_sqlite_sidecars(&paths.db_file)?;
    verify_offline_admin_possession(paths, expected_auth_key)?;
    Ok(facts)
}

#[allow(clippy::too_many_arguments)]
pub async fn offline_reconcile_readers_status(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
    previous: Uuid,
    operation_id: Uuid,
    readers: ReaderSet,
    principal_id: Uuid,
    new_credential_id: CredentialId,
    canonical_path: &str,
    workspace_object_key: &str,
    allow_previous_control_head: bool,
) -> Result<ReissueStatusInfo, DaemonError> {
    if allow_previous_control_head {
        return Err(crate::rejected());
    }
    reconcile_readers(
        paths,
        expected_auth_key,
        previous,
        operation_id,
        readers,
        principal_id,
        new_credential_id,
        canonical_path,
        workspace_object_key,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn offline_reconcile_readers_cleanup(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
    previous: Uuid,
    operation_id: Uuid,
    readers: ReaderSet,
    principal_id: Uuid,
    new_credential_id: CredentialId,
    canonical_path: &str,
    workspace_object_key: &str,
    allow_previous_control_head: bool,
) -> Result<ReissueDbState, DaemonError> {
    if allow_previous_control_head {
        return Err(crate::rejected());
    }
    Ok(reconcile_readers(
        paths,
        expected_auth_key,
        previous,
        operation_id,
        readers,
        principal_id,
        new_credential_id,
        canonical_path,
        workspace_object_key,
        true,
    )
    .await?
    .state)
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_readers(
    paths: &ResolvedPaths,
    expected_auth_key: &str,
    previous: Uuid,
    operation_id: Uuid,
    readers: ReaderSet,
    principal_id: Uuid,
    new_credential_id: CredentialId,
    canonical_path: &str,
    workspace_object_key: &str,
    cleanup: bool,
) -> Result<ReissueStatusInfo, DaemonError> {
    verify_offline_admin_possession(paths, expected_auth_key)?;
    ensure_no_sqlite_sidecars(&paths.db_file)?;
    let target = member_target(&readers, principal_id)?;
    let mut cfg = StorageConfig::new(&paths.db_file);
    cfg.durable_wal = true;
    cfg.instance_id = Some(previous);
    let (worker, _) = StorageWorker::open_resume(cfg, (), previous, || true)?;
    let handle = worker.handle();
    let result = async {
        let request_id = Uuid::new_v4();
        let proof = workspace_proof_hex(
            request_id,
            readers.project_id,
            readers.workspace_id,
            canonical_path,
            workspace_object_key,
        )
        .ok_or_else(crate::rejected)?;
        let version = handle.reader_binding_version(target.credential_id).await?;
        let q = ReaderChange {
            readers,
            principal_id,
            operation_id,
            phase: DailyReissuePhase::Status,
            action: ReaderAction::Reissue {
                expected_auth_version: version,
                requested_ttl_seconds: mnemosyne_protocol::daily_reader::MAX_READER_TTL_SECONDS,
            },
            old_credential_id: Some(target.credential_id.0),
            new_credential_id: Some(new_credential_id.0),
            confirm: false,
        };
        let mut r = handle
            .reader_change_status(request_id, proof, q, paths.data_dir_id.clone(), true)
            .await?;
        if cleanup {
            match r.state {
                ReissueDbState::UncommittedIncomplete
                | ReissueDbState::UncommittedCleanupPending => {
                    verify_offline_admin_possession(paths, expected_auth_key)?;
                    let admin = handle.initialize_admin_principal().await?;
                    crate::readers::cleanup(&handle, paths, admin, new_credential_id).await?;
                    r.state = ReissueDbState::UncommittedCleaned;
                }
                ReissueDbState::NotStarted | ReissueDbState::UncommittedCleaned => {}
                _ => return Err(crate::rejected()),
            }
        }
        Ok(ReissueStatusInfo {
            state: r.state,
            auth_version: r.auth_version,
            approved_ttl_seconds: r.approved_ttl_seconds,
            expires_at_ms: r.expires_at_ms,
            new_status: r.new_status,
            old_revoked: r.old_revoked,
        })
    }
    .await;
    worker.shutdown().await?;
    ensure_no_sqlite_sidecars(&paths.db_file)?;
    result
}
