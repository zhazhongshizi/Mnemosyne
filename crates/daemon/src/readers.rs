//! Versioned file-only administrator paths. PREPARED admits only the projection.
use crate::{
    AuthenticatedGeneration, SharedDaemonState, json_error_response, management_busy,
    reissue::{map_reissue_storage_error, reader_verifier, record_aborted_reissue},
    stale_management_request,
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
use mnemosyne_protocol::{
    CredentialBackendKind, ErrorCode,
    daily_reader::{DailyReissuePhase, ReissueDbState},
    daily_readers::*,
    identity::{AgentIssuanceState, CredentialId, PrincipalId},
    overview::is_lowercase_hex_64,
};
use mnemosyne_storage::{
    AgentIssuancePlan, StorageError, StorageHandle,
    readers::{ChangeCommit, target},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const FILE: CredentialBackendKind = CredentialBackendKind::ProtectedSecretFile;
const PREPARE_TTL: Duration = Duration::from_secs(30);

pub(super) struct Prepared {
    request: ReaderChange,
    generation: u64,
    result: ReaderChangeResult,
    initial: Option<SecretToken>,
    successor: Option<SecretToken>,
    old_verifier: Option<[u8; 32]>,
    created: Instant,
}
impl Prepared {
    fn matches(&self, q: &ReaderChange, generation: u64) -> bool {
        self.generation == generation
            && self.request == q.prepared()
            && Some(self.result.old_credential_id) == q.old_credential_id
            && self.result.new_credential_id == q.new_credential_id
    }
}

fn conflict() -> StorageError {
    StorageError::Conflict("reader change conflicts with its preparation".into())
}
fn invalid() -> Response {
    json_error_response(
        StatusCode::BAD_REQUEST,
        ErrorCode::InvalidArgument,
        "invalid reader set request",
    )
}
fn parse<T: DeserializeOwned + Serialize>(
    state: &SharedDaemonState,
    generation: AuthenticatedGeneration,
    body: &Bytes,
) -> Result<ReaderRequest<T>, Response> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err(json_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::InvalidArgument,
            "oversized reader set request",
        ));
    }
    if std::str::from_utf8(body)
        .is_ok_and(|s| crate::overview::has_unsupported_future_version_above(s, VERSION))
    {
        return Err(json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::Unsupported,
            "unsupported reader set version",
        ));
    }
    let req: ReaderRequest<T> = decode(body, MAX_REQUEST_BYTES).ok_or_else(invalid)?;
    if req.version != VERSION {
        return Err(json_error_response(
            StatusCode::BAD_REQUEST,
            ErrorCode::Unsupported,
            "unsupported reader set version",
        ));
    }
    if req.request_id.is_nil() || !is_lowercase_hex_64(&req.workspace_proof) {
        return Err(invalid());
    }
    if req.expected_instance != state.instance_id
        || req.expected_generation != generation.0
        || state.management_backend(generation) != Some(FILE)
    {
        return Err(stale_management_request());
    }
    Ok(req)
}
fn encode<T: Serialize, R: Serialize>(request: ReaderRequest<T>, result: R) -> Response {
    if let Ok(body) = serde_json::to_vec(&ReaderResponse { request, result })
        && body.len() <= MAX_RESPONSE_BYTES
    {
        return (StatusCode::OK, [(CONTENT_TYPE, "application/json")], body).into_response();
    }
    json_error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        ErrorCode::Internal,
        "reader response unavailable",
    )
}
pub(super) async fn query(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
    body: Bytes,
) -> Response {
    let Ok(_guard) = state.management.clone().try_lock_owned() else {
        return management_busy();
    };
    let req = match parse::<ReaderSet>(&state, generation, &body) {
        Ok(q) if q.input.valid() => q,
        Ok(_) => return invalid(),
        Err(e) => return e,
    };
    match state
        .storage_handle
        .reader_set_facts(
            req.request_id,
            req.input.clone(),
            req.workspace_proof.clone(),
        )
        .await
    {
        Ok(f) if state.management_backend(generation) == Some(FILE) && f.matches(&req.input) => {
            encode(req, f)
        }
        Ok(_) => stale_management_request(),
        Err(e) => map_reissue_storage_error(e),
    }
}

pub(super) async fn manage(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
    body: Bytes,
) -> Response {
    let Ok(guard) = state.management.clone().try_lock_owned() else {
        return management_busy();
    };
    let req = match parse::<ReaderChange>(&state, generation, &body) {
        Ok(q) if q.input.valid() => q,
        Ok(_) => return invalid(),
        Err(e) => return e,
    };
    let deadline = Instant::now() + state.request_timeout.min(PREPARE_TTL);
    // Ownership of the gate follows the bounded operation, including blocking
    // slot writes. A disconnected HTTP future cannot allow cleanup to overtake it.
    match tokio::spawn(async move {
        let _guard = guard;
        let result = match req.input.phase {
            DailyReissuePhase::Prepare => prepare(&state, &req).await,
            DailyReissuePhase::Commit => commit(&state, &req, deadline).await,
            DailyReissuePhase::Status | DailyReissuePhase::CleanupUncommitted => {
                status(&state, &req).await
            }
        };
        match result {
            Ok(r)
                if r.matches(&req.input) && state.management_backend(generation) == Some(FILE) =>
            {
                encode(req, r)
            }
            Ok(_) => map_reissue_storage_error(conflict()),
            Err(e) => map_reissue_storage_error(e),
        }
    })
    .await
    {
        Ok(r) => r,
        Err(_) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            "reader operation interrupted; outcome unknown",
        ),
    }
}

async fn current_verifier(
    state: &SharedDaemonState,
    old: uuid::Uuid,
) -> Result<[u8; 32], StorageError> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || reader_verifier(&paths, old))
        .await
        .map_err(|_| conflict())?
        .map_err(|_| conflict())
}

async fn prepare(
    state: &SharedDaemonState,
    req: &ReaderRequest<ReaderChange>,
) -> Result<ReaderChangeResult, StorageError> {
    let q = &req.input;
    if state
        .aborted_reissues
        .lock()
        .await
        .contains(&q.operation_id)
    {
        return Err(conflict());
    }
    let mut slot = state.pending_readers.lock().await;
    if slot
        .as_ref()
        .is_some_and(|p| p.created.elapsed() <= PREPARE_TTL)
    {
        return Err(conflict());
    }
    let generate = || SecretToken::generate_agent().map_err(|_| conflict());
    let id = |token: &SecretToken| agent_credential_id(&token.agent_verifier()).0;
    let (initial, successor, old, auth_version, old_verifier) = match q.action {
        ReaderAction::Add { .. } => {
            let first = generate()?;
            let old = id(&first);
            let verifier = first.agent_verifier();
            (Some(first), Some(generate()?), old, None, Some(verifier))
        }
        ReaderAction::Reissue {
            expected_auth_version,
            ..
        } => {
            let old = target(&q.readers, q.principal_id)?.credential_id.0;
            let verifier = current_verifier(state, old).await?;
            (
                None,
                Some(generate()?),
                old,
                Some(expected_auth_version),
                Some(verifier),
            )
        }
        ReaderAction::Remove {
            expected_auth_version,
        } => (
            None,
            None,
            target(&q.readers, q.principal_id)?.credential_id.0,
            Some(expected_auth_version),
            None,
        ),
    };
    let ttl = state
        .storage_handle
        .prepare_reader_change(
            req.request_id,
            req.workspace_proof.clone(),
            q.clone(),
            old_verifier.filter(|_| initial.is_none()),
        )
        .await?;
    let result = ReaderChangeResult {
        old_credential_id: old,
        new_credential_id: successor.as_ref().map(id),
        auth_version,
        approved_ttl_seconds: ttl,
        state: ReissueDbState::Prepared,
        old_revoked: None,
        new_status: None,
        expires_at_ms: None,
    };
    if !result.matches(q) {
        return Err(conflict());
    }
    *slot = Some(Prepared {
        request: q.clone(),
        generation: req.expected_generation,
        result: result.clone(),
        initial,
        successor,
        old_verifier,
        created: Instant::now(),
    });
    Ok(result)
}

async fn commit(
    state: &Arc<SharedDaemonState>,
    req: &ReaderRequest<ReaderChange>,
    deadline: Instant,
) -> Result<ReaderChangeResult, StorageError> {
    let q = &req.input;
    if state
        .aborted_reissues
        .lock()
        .await
        .contains(&q.operation_id)
    {
        return Err(conflict());
    }
    let mut pending = state.pending_readers.lock().await;
    let prepared = pending
        .as_ref()
        .filter(|p| p.matches(q, req.expected_generation) && p.created.elapsed() <= PREPARE_TTL)
        .ok_or_else(conflict)?;
    // The management gate was released between Prepare and Commit. Recheck
    // the exact operation with this request's proof before consuming Prepare
    // or writing a journal. The final transaction still checks eligibility.
    let reissue = matches!(q.action, ReaderAction::Reissue { .. });
    let verifier = if reissue {
        let current = current_verifier(state, prepared.result.old_credential_id).await?;
        if Some(current) != prepared.old_verifier {
            return Err(conflict());
        }
        Some(current)
    } else {
        None
    };
    let ttl = state
        .storage_handle
        .prepare_reader_change(
            req.request_id,
            req.workspace_proof.clone(),
            prepared.request.clone(),
            verifier,
        )
        .await?;
    let generation = AuthenticatedGeneration(req.expected_generation);
    if ttl != prepared.result.approved_ttl_seconds
        || prepared.created.elapsed() > PREPARE_TTL
        || state.management_backend(generation) != Some(FILE)
        || Instant::now() >= deadline
    {
        return Err(conflict());
    }
    let p = pending.take().ok_or_else(conflict)?;
    drop(pending);
    // v12 journals have no operation_id. Keep the exact attempted operation
    // for this live publication. A second prepare cannot pass while any
    // incomplete journal remains, so one record covers both add selectors.
    *state.last_reader_commit.lock().await = Some(q.clone());
    let new_verifier = p.successor.as_ref().map(SecretToken::agent_verifier);
    let mut slots = Vec::new();
    for token in [p.initial, p.successor].into_iter().flatten() {
        let credential = agent_credential_id(&token.agent_verifier());
        if Instant::now() >= deadline || state.shutdown_token.is_cancelled() {
            return Err(StorageError::Cancelled);
        }
        state
            .storage_handle
            .begin_agent_issuance(AgentIssuancePlan {
                admin: state.admin_principal,
                principal: PrincipalId(q.principal_id),
                credential,
                data_dir_id: state.paths.data_dir_id.clone(),
                backend: FILE,
                ttl_seconds: ttl.ok_or_else(conflict)?,
            })
            .await?;
        slots.push((credential, token));
    }
    let paths = state.paths.clone();
    let shutdown = state.shutdown_token.clone();
    let old = p.result.old_credential_id;
    tokio::task::spawn_blocking(move || {
        for (credential, token) in slots {
            if Instant::now() >= deadline || shutdown.is_cancelled() {
                return Err(StorageError::Cancelled);
            }
            CredentialManager::for_agent(&paths, CredentialPolicy::ProtectedFileOnly, credential)
                .store_agent_at(&token, FILE)
                .map_err(|_| conflict())?;
        }
        if reissue && reader_verifier(&paths, old).ok() != p.old_verifier {
            return Err(conflict());
        }
        Ok(())
    })
    .await
    .map_err(|_| conflict())??;
    let gate = Arc::clone(state);
    state
        .storage_handle
        .commit_reader_change(
            ChangeCommit {
                admin: state.admin_principal,
                request_id: req.request_id,
                workspace_proof: req.workspace_proof.clone(),
                change: q.clone(),
                data_dir_id: state.paths.data_dir_id.clone(),
                old_verifier: p.old_verifier,
                new_verifier,
                approved_ttl_seconds: ttl,
            },
            move || Instant::now() < deadline && gate.management_backend(generation) == Some(FILE),
        )
        .await
}

async fn status(
    state: &SharedDaemonState,
    req: &ReaderRequest<ReaderChange>,
) -> Result<ReaderChangeResult, StorageError> {
    let q = &req.input;
    let mut slot = state.pending_readers.lock().await;
    let pending = slot
        .as_ref()
        .filter(|p| p.request.operation_id == q.operation_id);
    if pending.is_some_and(|p| !p.matches(q, req.expected_generation)) {
        return Err(conflict());
    }
    let mut result = state
        .storage_handle
        .reader_change_status(
            req.request_id,
            req.workspace_proof.clone(),
            q.clone(),
            state.paths.data_dir_id.clone(),
            false,
        )
        .await?;
    let attempted = state.last_reader_commit.lock().await;
    let exact = attempted.as_ref().is_some_and(|last| {
        last == &ReaderChange {
            phase: DailyReissuePhase::Commit,
            confirm: true,
            ..q.clone()
        }
    });
    if !exact
        && (attempted
            .as_ref()
            .is_some_and(|last| last.operation_id == q.operation_id)
            || matches!(
                result.state,
                ReissueDbState::UncommittedIncomplete | ReissueDbState::UncommittedCleanupPending
            ))
    {
        return Err(conflict());
    }
    drop(attempted);
    if q.phase == DailyReissuePhase::Status {
        if result.state == ReissueDbState::NotStarted
            && let Some(p) = pending.filter(|p| p.created.elapsed() <= PREPARE_TTL)
        {
            return Ok(p.result.clone());
        }
        return Ok(result);
    }
    if matches!(
        result.state,
        ReissueDbState::Committed | ReissueDbState::Conflict
    ) {
        return Err(conflict());
    }
    if pending.is_some() {
        *slot = None;
    }
    record_aborted_reissue(&mut *state.aborted_reissues.lock().await, q.operation_id);
    if result.state != ReissueDbState::NotStarted {
        if let Some(id) = q.new_credential_id {
            cleanup(
                &state.storage_handle,
                &state.paths,
                state.admin_principal,
                CredentialId(id),
            )
            .await?;
        }
        if matches!(q.action, ReaderAction::Add { .. }) {
            cleanup(
                &state.storage_handle,
                &state.paths,
                state.admin_principal,
                CredentialId(result.old_credential_id),
            )
            .await?;
        }
        result.state = ReissueDbState::UncommittedCleaned;
    }
    Ok(result)
}

pub(super) async fn cleanup(
    handle: &StorageHandle,
    paths: &ResolvedPaths,
    admin: PrincipalId,
    id: CredentialId,
) -> Result<(), StorageError> {
    if handle.agent_issuance_status(id).await?.state == AgentIssuanceState::Unknown {
        return Ok(());
    }
    if let Some(backend) = handle
        .begin_unissued_agent_cleanup(admin, id, paths.data_dir_id.clone())
        .await?
    {
        if backend != FILE {
            return Err(conflict());
        }
        let dir = paths.clone();
        tokio::task::spawn_blocking(move || {
            CredentialManager::cleanup_unissued_agent(&dir, id, FILE)
        })
        .await
        .map_err(|_| conflict())?
        .map_err(|_| conflict())?;
        handle.finish_unissued_agent_cleanup(admin, id).await?;
    }
    Ok(())
}
