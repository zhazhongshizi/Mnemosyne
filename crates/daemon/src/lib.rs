#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod error;
mod identity;
pub mod mcp_server;
mod overview;
mod readers;
pub mod reissue;
use mnemosyne_protocol::daily_readers::{MANAGE_PATH, QUERY_PATH};

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Extension, FromRequest, Request, State},
    http::{
        HeaderValue, Method, StatusCode,
        header::{AUTHORIZATION, HOST, ORIGIN},
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use mnemosyne_platform::credentials::agent_credential_id;
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, DataDirLock, ResolvedPaths, SecretToken,
    recover_endpoint_after_lock, remove_endpoint_if_exists, resolve_and_prepare_paths,
    write_shutdown_outcome,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, ControlAckResponse, CredentialBackendKind, DAEMON_INSTANCE_HEADER,
    DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH, DaemonStatusPayload, ENDPOINT_SCHEMA_VERSION,
    EndpointMetadata, ErrorCode, ErrorEnvelope, PhaseCapabilities, RotateTokenResponse,
    ShutdownFailure, ShutdownOutcome, StorageHealthSummary,
};
use mnemosyne_storage::{
    DAEMON_BOOTSTRAP_MIGRATIONS, SqliteCapabilities, StorageConfig, StorageError, StorageHandle,
    StorageWorker,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use tokio::{
    net::TcpListener,
    sync::{Mutex, Semaphore},
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use error::DaemonError;
use mcp_server::DaemonMcpHandler;
use mnemosyne_protocol::identity::PrincipalId;

const OVERVIEW_CONTROL_PATH: &str = "/control/v1/overview";
const DAILY_READER_CONTROL_PATH: &str = mnemosyne_protocol::daily_reader::DAILY_READER_CONTROL_PATH;
const DAILY_REISSUE_CONTROL_PATH: &str =
    mnemosyne_protocol::daily_reader::DAILY_REISSUE_CONTROL_PATH;

/// Configuration for starting a Mnemosyne local Daemon instance.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub data_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    /// Port on `127.0.0.1` (`0` = OS-assigned ephemeral port).
    pub port: u16,
    pub credential_policy: CredentialPolicy,
    pub max_connections: usize,
    pub max_in_flight_requests: usize,
    pub max_request_body_bytes: usize,
    pub header_read_timeout: Duration,
    pub body_read_timeout: Duration,
    pub request_timeout: Duration,
    /// Bounds the lifetime of one connection, including response writes to a slow reader.
    pub connection_timeout: Duration,
    pub drain_timeout: Duration,
    pub storage_queue_capacity: usize,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            data_dir: None,
            runtime_dir: None,
            port: 0,
            credential_policy: CredentialPolicy::AutoSafe,
            max_connections: 64,
            max_in_flight_requests: 32,
            max_request_body_bytes: 32 * 1024,
            header_read_timeout: Duration::from_secs(2),
            body_read_timeout: Duration::from_secs(2),
            request_timeout: Duration::from_secs(5),
            connection_timeout: Duration::from_secs(12),
            drain_timeout: Duration::from_secs(2),
            storage_queue_capacity: 32,
        }
    }
}

struct ActiveCredential {
    token: Option<SecretToken>,
    backend: CredentialBackendKind,
    generation: u64,
}

pub(crate) struct SharedDaemonState {
    prepared: std::sync::atomic::AtomicBool,
    publication: std::sync::Mutex<Option<std::fs::File>>,
    _data_dir_lock: Arc<DataDirLock>,
    instance_id: Uuid,
    bound_addr: SocketAddr,
    allowed_host: String,
    instance_header: HeaderValue,
    started_at_unix_ms: u64,
    recovered_stale_instance: Option<Uuid>,
    paths: ResolvedPaths,
    credentials: CredentialManager,
    active_auth: RwLock<ActiveCredential>,
    admin_principal: PrincipalId,
    management: Arc<Mutex<()>>,
    pending_clock_recovery: Mutex<Option<identity::ClockRecoveryPending>>,
    pending_reissue: Mutex<Option<reissue::PendingOnlineReissue>>,
    pending_readers: Mutex<Option<readers::Prepared>>,
    last_reader_commit: Mutex<Option<mnemosyne_protocol::daily_readers::ReaderChange>>,
    aborted_reissues: Mutex<std::collections::VecDeque<Uuid>>,
    in_flight: Semaphore,
    body_read_timeout: Duration,
    max_request_body_bytes: usize,
    request_timeout: Duration,
    rejected_connections: AtomicU64,
    storage_handle: StorageHandle,
    sqlite_caps: SqliteCapabilities,
    shutdown_token: CancellationToken,
}

impl SharedDaemonState {
    fn publish(
        &self,
        endpoint: &EndpointMetadata,
    ) -> Result<(), mnemosyne_platform::PlatformError> {
        let publication =
            mnemosyne_platform::endpoint::publish_endpoint_atomic(&self.paths, endpoint)?;
        *self.publication.lock().unwrap_or_else(|e| e.into_inner()) = publication;
        Ok(())
    }

    pub(crate) async fn collect_status(&self) -> Result<DaemonStatusPayload, DaemonError> {
        let health = self.storage_handle.health_check().await?;
        let (backend, generation) = {
            let guard = self
                .active_auth
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (guard.backend, guard.generation)
        };

        Ok(DaemonStatusPayload {
            instance_id: self.instance_id,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
            http_addr: self.bound_addr,
            credential_backend: backend,
            credential_generation: generation,
            recovered_stale_instance: self.recovered_stale_instance,
            rejected_connections: self.rejected_connections.load(Ordering::Acquire),
            storage: StorageHealthSummary {
                sqlite_version: self.sqlite_caps.sqlite_version.clone(),
                journal_mode: health.journal_mode,
                foreign_keys_enabled: health.foreign_keys_enabled,
                integrity_ok: health.integrity_ok,
                schema_version: health.user_version,
            },
            capabilities: PhaseCapabilities {
                daily_reader_v1: true,
                daily_reissue_v1: true,
                overview_v1: true,
                project_write_permits_v1: true,
                singleton_daemon: true,
                streamable_http_mcp: true,
                stdio_bridge: true,
                credential_rotation: backend != CredentialBackendKind::EnvOverride,
                project_memory_crud: false,
                memory_transactions: true,
                clock_recovery_write_generation: true,
            },
        })
    }

    fn verify_bearer_header(&self, raw_header: &[u8]) -> Option<AuthenticatedGeneration> {
        let guard = self
            .active_auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .token
            .as_ref()
            .filter(|active| active.matches_authorization_header(raw_header))
            .map(|_| AuthenticatedGeneration(guard.generation))
    }

    fn build_endpoint_metadata(
        &self,
        backend: CredentialBackendKind,
        generation: u64,
        credential_revoked: bool,
    ) -> EndpointMetadata {
        EndpointMetadata {
            schema_version: ENDPOINT_SCHEMA_VERSION,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
            instance_id: self.instance_id,
            data_dir_id: self.paths.data_dir_id.clone(),
            pid: std::process::id(),
            http_addr: self.bound_addr,
            mcp_path: DEFAULT_MCP_PATH.to_owned(),
            control_path: DEFAULT_CONTROL_PATH.to_owned(),
            started_at_unix_ms: self.started_at_unix_ms,
            credential_backend: backend,
            credential_generation: generation,
            credential_revoked,
        }
    }
}

fn json_error_response(
    status: StatusCode,
    code: ErrorCode,
    message: impl Into<String>,
) -> Response {
    (
        status,
        Json(ErrorEnvelope {
            code,
            message: message.into(),
        }),
    )
        .into_response()
}

/// Outer security middleware protecting BOTH `/mcp` and `/control/v1/*`:
/// 1. Rejects any `Origin` header (`403`) and enforces exact `Host == 127.0.0.1:<port>` (`403`).
/// 2. Enforces single constant-time `Authorization: Bearer <64-hex>` (`401`).
/// 3. Enforces bounded in-flight concurrency (`429`) and per-request wall-clock timeout (`408`).
async fn security_guard(
    State(state): State<Arc<SharedDaemonState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let prepared = state.prepared.load(Ordering::Acquire);
    if prepared
        && (request.uri().query().is_some()
            || !matches!(
                (request.method(), request.uri().path()),
                (&Method::GET, "/control/v1/status")
                    | (&Method::POST, OVERVIEW_CONTROL_PATH)
                    | (&Method::POST, DAILY_READER_CONTROL_PATH | QUERY_PATH)
            ))
    {
        return authentication_rejected(&state);
    }
    if request.headers().contains_key(ORIGIN) {
        return json_error_response(
            StatusCode::FORBIDDEN,
            ErrorCode::Forbidden,
            "Origin header is forbidden on local loopback daemon endpoints",
        );
    }

    let mut host_headers = request.headers().get_all(HOST).iter();
    let Some(host_val) = host_headers.next().and_then(|v| v.to_str().ok()) else {
        return json_error_response(
            StatusCode::FORBIDDEN,
            ErrorCode::Forbidden,
            "missing or non-ASCII Host header",
        );
    };
    if host_headers.next().is_some() || host_val != state.allowed_host {
        return json_error_response(
            StatusCode::FORBIDDEN,
            ErrorCode::Forbidden,
            "disallowed Host header",
        );
    }

    let is_overview = request.uri().path() == OVERVIEW_CONTROL_PATH;
    let is_daily_reader = request.uri().path() == DAILY_READER_CONTROL_PATH;
    let is_daily_reissue = request.uri().path() == DAILY_REISSUE_CONTROL_PATH;
    let is_bounded_admin_post = is_overview
        || is_daily_reader
        || is_daily_reissue
        || matches!(request.uri().path(), QUERY_PATH | MANAGE_PATH);

    let mut instance_headers = request.headers().get_all(DAEMON_INSTANCE_HEADER).iter();
    let first_instance_header = instance_headers.next();
    if let Some(target) = first_instance_header
        && (target != state.instance_header || instance_headers.next().is_some())
    {
        return json_error_response(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "daemon instance changed",
        );
    }
    let has_instance_header = first_instance_header.is_some();

    let mut auth_headers = request.headers().get_all(AUTHORIZATION).iter();
    let Some(supplied) = auth_headers
        .next()
        .filter(|_| auth_headers.next().is_none())
    else {
        return authentication_rejected(&state);
    };
    let generation = state.verify_bearer_header(supplied.as_bytes());
    if prepared && (!has_instance_header || generation.is_none()) {
        return authentication_rejected(&state);
    }
    let verifier = if generation.is_none() {
        let Some(verifier) = SecretToken::agent_verifier_from_header(supplied.as_bytes()) else {
            return authentication_rejected(&state);
        };
        if is_bounded_admin_post {
            return json_error_response(
                StatusCode::FORBIDDEN,
                ErrorCode::Forbidden,
                "instance administration requires an administrator",
            );
        }
        Some(verifier)
    } else {
        None
    };
    request.headers_mut().remove(AUTHORIZATION);

    let Ok(_permit) = state.in_flight.try_acquire() else {
        return json_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::RateLimited,
            "daemon in-flight request limit reached",
        );
    };

    if is_bounded_admin_post {
        if request.method() != Method::POST {
            return json_error_response(
                StatusCode::METHOD_NOT_ALLOWED,
                ErrorCode::InvalidArgument,
                "only POST is permitted on this control endpoint",
            );
        }
        if request.uri().query().is_some() || !has_instance_header {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidArgument,
                "invalid control request headers or URI",
            );
        }
    }

    let agent = if let Some(verifier) = verifier {
        match state
            .storage_handle
            .authenticate_agent(agent_credential_id(&verifier), verifier)
            .await
        {
            Ok(Some(agent)) => Some(agent),
            Ok(None) => return authentication_rejected(&state),
            Err(err) => return identity::storage_error(err),
        }
    } else {
        None
    };
    if let Some(generation) = generation {
        request.extensions_mut().insert(generation);
    } else if request.uri().path() != DEFAULT_MCP_PATH {
        return json_error_response(
            StatusCode::FORBIDDEN,
            ErrorCode::Forbidden,
            "instance administration requires an administrator",
        );
    }
    let mcp_auth = identity::McpAuth::new(agent);
    if request.uri().path() == DEFAULT_MCP_PATH {
        request.extensions_mut().insert(mcp_auth.clone());
    }

    // Enforce POST-only on /mcp at outer layer as well
    if request.uri().path() == DEFAULT_MCP_PATH && request.method() != Method::POST {
        return json_error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            ErrorCode::InvalidArgument,
            "only POST is permitted on /mcp",
        );
    }

    // Consume every authenticated body before dispatch, including control
    // routes whose handlers do not deserialize one.
    let body_limit = if is_bounded_admin_post {
        state
            .max_request_body_bytes
            .min(mnemosyne_protocol::overview::MAX_OVERVIEW_REQUEST_BYTES)
    } else {
        state.max_request_body_bytes
    };
    let mut read = Request::new(std::mem::replace(request.body_mut(), Body::empty()));
    DefaultBodyLimit::max(body_limit).apply(&mut read);
    let body =
        match tokio::time::timeout(state.body_read_timeout, Bytes::from_request(read, &())).await {
            Ok(Ok(body)) => body,
            Ok(Err(err)) => {
                return json_error_response(
                    err.status(),
                    ErrorCode::InvalidArgument,
                    "invalid or oversized request body",
                );
            }
            Err(_) => {
                return json_error_response(
                    StatusCode::REQUEST_TIMEOUT,
                    ErrorCode::Unavailable,
                    "request body timed out before dispatch",
                );
            }
        };
    *request.body_mut() = Body::from(body);
    match tokio::time::timeout(state.request_timeout, next.run(request)).await {
        Ok(mut resp) => {
            // The server-side MCP authorization decision is carried on the originating
            // request. Only the pre-dispatch 401 above has the retry marker.
            if resp.status().is_success()
                && let Some(status) = mcp_auth.rejection()
            {
                *resp.status_mut() = status;
            }
            resp
        }
        Err(_) => json_error_response(
            StatusCode::REQUEST_TIMEOUT,
            ErrorCode::Unavailable,
            "request handler timed out; result unknown",
        ),
    }
}

fn authentication_rejected(state: &SharedDaemonState) -> Response {
    let mut response = json_error_response(
        StatusCode::UNAUTHORIZED,
        ErrorCode::Unauthenticated,
        "missing, invalid, expired, rotated, or revoked bearer token",
    );
    response
        .headers_mut()
        .insert(DAEMON_INSTANCE_HEADER, state.instance_header.clone());
    response
}

async fn handle_status(State(state): State<Arc<SharedDaemonState>>) -> Response {
    match state.collect_status().await {
        Ok(payload) => (StatusCode::OK, Json(payload)).into_response(),
        Err(err) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            err.code(),
            "failed to read daemon storage status",
        ),
    }
}

#[derive(Clone, Copy)]
struct AuthenticatedGeneration(u64);

impl SharedDaemonState {
    fn management_backend(
        &self,
        generation: AuthenticatedGeneration,
    ) -> Option<CredentialBackendKind> {
        let active = self.active_auth.read().unwrap_or_else(|p| p.into_inner());
        (active.generation == generation.0
            && active.token.is_some()
            && !self.shutdown_token.is_cancelled())
        .then_some(active.backend)
    }
}

fn stale_management_request() -> Response {
    json_error_response(
        StatusCode::FORBIDDEN,
        ErrorCode::Forbidden,
        "credential changed or daemon is stopping",
    )
}

fn management_busy() -> Response {
    json_error_response(
        StatusCode::CONFLICT,
        ErrorCode::Conflict,
        "another management operation is in progress",
    )
}

async fn change_credential(
    state: Arc<SharedDaemonState>,
    generation: AuthenticatedGeneration,
    revoke: bool,
) -> Response {
    let Ok(operation) = state.management.clone().try_lock_owned() else {
        return management_busy();
    };
    let Some(backend) = state.management_backend(generation) else {
        return stale_management_request();
    };
    if backend == CredentialBackendKind::EnvOverride {
        return json_error_response(
            StatusCode::FORBIDDEN,
            ErrorCode::Forbidden,
            "environment credentials must be changed by the caller before restarting the daemon",
        );
    }
    let Some(next_generation) = generation.0.checked_add(1) else {
        return json_error_response(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "credential generation exhausted",
        );
    };
    // Once admitted, a timed-out/disconnected HTTP request cannot cancel the state transition.
    match tokio::task::spawn_blocking(move || {
        let _operation = operation;
        // Once the sole credential is invalidated, close the instance even if
        // backend deletion or endpoint publication fails.
        let _stop_after_revoke = revoke.then(|| state.shutdown_token.clone().drop_guard());
        let token = if revoke {
            None
        } else {
            match state.credentials.rotate(backend) {
                Ok(token) => Some(token),
                Err(_) => return json_error_response(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal,
                    "credential persistence failed; live generation unchanged; backend state may require restart"),
            }
        };
        {
            let mut active = state.active_auth.write().unwrap_or_else(|p| p.into_inner());
            active.token = token;
            active.generation = next_generation;
        }
        let deletion_failed = revoke && state.credentials.revoke(backend).is_err();
        let metadata = state.build_endpoint_metadata(backend, next_generation, revoke);
        let publication_failed = state.publish(&metadata).is_err();
        let partial_failure = match (deletion_failed, publication_failed, revoke) {
            (true, true, _) => Some("credential revoked in memory; backend deletion and endpoint publication failed"),
            (true, false, _) => Some("credential revoked in memory; backend deletion failed"),
            (false, true, true) => Some("credential revoked and deleted; endpoint publication failed"),
            (false, true, false) => Some("new credential persisted and active; endpoint publication failed"),
            (false, false, _) => None,
        };
        if let Some(message) = partial_failure {
            return json_error_response(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, message);
        }
        if revoke {
            Json(ControlAckResponse {
                instance_id: state.instance_id,
                status: "revoked".to_owned(),
            }).into_response()
        } else {
            Json(RotateTokenResponse {
                instance_id: state.instance_id,
                credential_backend: backend,
                credential_generation: next_generation,
            }).into_response()
        }
    }).await {
        Ok(response) => response,
        Err(_) => json_error_response(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal,
            "credential operation interrupted; outcome unknown"),
    }
}

async fn handle_rotate_token(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
) -> Response {
    change_credential(state, generation, false).await
}

async fn handle_revoke_token(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
) -> Response {
    change_credential(state, generation, true).await
}

async fn handle_shutdown(
    State(state): State<Arc<SharedDaemonState>>,
    Extension(generation): Extension<AuthenticatedGeneration>,
) -> Response {
    let Ok(_operation) = state.management.try_lock() else {
        return management_busy();
    };
    if state.management_backend(generation).is_none() {
        return stale_management_request();
    }
    state.shutdown_token.cancel();
    (
        StatusCode::OK,
        Json(ControlAckResponse {
            instance_id: state.instance_id,
            status: "shutting_down".to_owned(),
        }),
    )
        .into_response()
}

/// Running Daemon instance handle owning the OS singleton lock, dedicated SQLite worker, and HTTP loop.
pub struct RunningDaemon {
    endpoint: EndpointMetadata,
    paths: ResolvedPaths,
    state: Arc<SharedDaemonState>,
    accept_task: JoinHandle<Result<(), DaemonError>>,
    storage_worker: Option<StorageWorker>,
}

pub struct ResumeAdmission {
    pub readers: Option<(mnemosyne_protocol::daily_readers::ReaderSet, Vec<Uuid>)>,
    pub deadline: std::time::Instant,
    pub previous: Uuid,
    pub candidate: Uuid,
    pub selector: Uuid,
    pub project: Uuid,
    pub workspace: Uuid,
    pub principal: Uuid,
    pub path: String,
    pub key: String,
    pub delivery_binding: String,
    pub allow_previous_control_head: bool,
    pub check: Arc<dyn Fn() -> bool + Send + Sync>,
    pub auth_key: String,
}
fn rejected() -> DaemonError {
    DaemonError::InvalidConfig("resume admission failed".into())
}
impl ResumeAdmission {
    fn guard(&self) -> Result<(), DaemonError> {
        if !(self.check)() || std::time::Instant::now() >= self.deadline {
            return Err(rejected());
        }
        Ok(())
    }
    async fn verify(
        &self,
        paths: &ResolvedPaths,
        handle: &StorageHandle,
        boot: Option<u64>,
    ) -> Result<PrincipalId, DaemonError> {
        self.guard()?;
        if let Some((set, selected)) = &self.readers {
            if self.allow_previous_control_head
                || selected.first() != Some(&self.selector)
                || set.project_id != self.project
                || set.workspace_id != self.workspace
                || !set.members.iter().any(|m| {
                    m.credential_id == self.selector
                        && m.principal_id == self.principal
                        && m.delivery_binding == self.delivery_binding
                })
            {
                return Err(rejected());
            }
            let verifiers = selected
                .iter()
                .map(|id| reissue::reader_verifier(paths, *id).map(|v| (*id, v)))
                .collect::<Result<Vec<_>, _>>()?;
            let check = self.check.clone();
            let choice = mnemosyne_storage::readers::ResumeReaders {
                readers: set.clone(),
                path: self.path.clone(),
                key: self.key.clone(),
                verifiers,
            };
            return Ok(handle
                .verify_resume_readers(
                    choice,
                    if boot.is_some() {
                        self.previous
                    } else {
                        self.candidate
                    },
                    boot,
                    self.deadline,
                    move || check(),
                )
                .await?);
        }
        let id = mnemosyne_protocol::identity::CredentialId(self.selector);
        let token = CredentialManager::for_agent(paths, CredentialPolicy::ProtectedFileOnly, id)
            .load_agent(id)?;
        let reader = mnemosyne_storage::ResumeReader {
            project: self.project,
            workspace: self.workspace,
            principal: self.principal,
            path: self.path.clone(),
            key: self.key.clone(),
            selector: self.selector,
            verifier: token.agent_verifier(),
            delivery_binding: self.delivery_binding.clone(),
        };
        let check = self.check.clone();
        let deadline = self.deadline;
        Ok(handle
            .verify_resume_with_options(
                reader,
                if boot.is_some() {
                    self.previous
                } else {
                    self.candidate
                },
                boot,
                boot.is_some() && self.allow_previous_control_head,
                move || check() && std::time::Instant::now() < deadline,
            )
            .await?)
    }
}
impl RunningDaemon {
    pub async fn start_resume(
        paths: ResolvedPaths,
        lock: DataDirLock,
        a: &ResumeAdmission,
    ) -> Result<Self, DaemonError> {
        if a.candidate.is_nil() || a.previous == a.candidate || lock.path() != paths.lock_file {
            return Err(rejected());
        }
        Self::start_inner(
            DaemonConfig {
                credential_policy: CredentialPolicy::ProtectedFileOnly,
                ..Default::default()
            },
            None,
            Some((paths, lock, a)),
        )
        .await
    }
    pub async fn activate_resume(&self, a: &ResumeAdmission) -> Result<(), DaemonError> {
        if self.endpoint.instance_id != a.candidate || !self.state.prepared.load(Ordering::Acquire)
        {
            return Err(rejected());
        }
        a.verify(&self.paths, &self.state.storage_handle, None)
            .await?;
        if !mnemosyne_platform::endpoint::publication_is_live(&self.paths, &self.endpoint)
            || self.state.shutdown_token.is_cancelled()
        {
            return Err(rejected());
        }
        a.guard()?;
        if self.state.shutdown_token.is_cancelled() || std::time::Instant::now() >= a.deadline {
            return Err(rejected());
        }
        self.state
            .prepared
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| rejected())?;
        Ok(())
    }

    /// Starts a single local Daemon instance for `config`:
    /// 1. Validates config and prepares private `data_dir` & `runtime_dir` (refusing overly broad permissions/ACLs).
    /// 2. Acquires the OS-kernel exclusive `DataDirLock` BEFORE touching SQLite or `endpoint.json`.
    /// 3. Detects any stale `endpoint.json` left by an abnormally terminated prior process.
    /// 4. Opens `StorageWorker`, runs WAL recovery & bootstrap migration, and verifies health.
    /// 5. Generates/stores the 256-bit Bearer credential via `CredentialManager`.
    /// 6. Binds `127.0.0.1:<port>`, publishes `endpoint.json` atomically (without secrets), and spawns the HTTP loop.
    pub async fn start(config: DaemonConfig) -> Result<Self, DaemonError> {
        Self::start_inner(config, None, None).await
    }

    /// Explicit file-backed launch. Recheck the caller's layout before any
    /// SQLite access and never run stale endpoint recovery for this mode.
    pub async fn start_checked(
        config: DaemonConfig,
        previous: Option<Uuid>,
        fingerprint: &str,
    ) -> Result<Self, DaemonError> {
        Self::start_inner(config, Some((previous, fingerprint)), None).await
    }

    async fn start_inner(
        config: DaemonConfig,
        checked: Option<(Option<Uuid>, &str)>,
        resume: Option<(ResolvedPaths, DataDirLock, &ResumeAdmission)>,
    ) -> Result<Self, DaemonError> {
        if config.max_connections == 0
            || config.max_in_flight_requests == 0
            || config.max_request_body_bytes < 1024
            || config.storage_queue_capacity == 0
            || config.header_read_timeout.is_zero()
            || config.body_read_timeout.is_zero()
            || config.request_timeout.is_zero()
            || config.connection_timeout.is_zero()
            || config.drain_timeout.is_zero()
            || config.max_connections > Semaphore::MAX_PERMITS
            || config.max_in_flight_requests > Semaphore::MAX_PERMITS
        {
            return Err(DaemonError::InvalidConfig(
                "connection, concurrency, body size, and storage queue limits must be positive"
                    .to_owned(),
            ));
        }

        let admission = resume.as_ref().map(|v| v.2);
        let instance_id = admission.map_or_else(Uuid::new_v4, |a| a.candidate);
        // Step 1: Acquire OS exclusive lock FIRST! Losers in a concurrent startup race exit here
        // without touching SQLite, credentials, or endpoint.json.
        let (paths, lock) = if let Some((paths, lock, a)) = resume {
            a.guard()?;
            (paths, lock)
        } else if let Some((previous, key)) = checked {
            let (Some(data), Some(base), CredentialPolicy::ProtectedFileOnly) = (
                config.data_dir.as_deref(),
                config.runtime_dir.as_deref(),
                config.credential_policy,
            ) else {
                return Err(DaemonError::InvalidConfig(
                    "explicit file layout required".into(),
                ));
            };
            mnemosyne_platform::paths::checked::acquire(data, base, previous, key, instance_id)?
        } else {
            let paths = resolve_and_prepare_paths(
                config.data_dir.as_deref(),
                config.runtime_dir.as_deref(),
            )?;
            let lock = DataDirLock::try_acquire(&paths.lock_file, instance_id)?;
            (paths, lock)
        };
        let lock = Arc::new(lock);

        // A managed image or witness cannot fall back to legacy startup, even
        // after relocation or if only one form of its identity survives.
        // Until a verified admission token exists, this path is fail-closed.
        let witness =
            match std::fs::symlink_metadata(paths.data_dir.join(".offline-recovery-witness-v1")) {
                Ok(_) => true,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(err) => return Err(DaemonError::Io(err.to_string())),
            };
        if witness || mnemosyne_storage::is_managed_recovery_database(&paths.db_file)? {
            return Err(DaemonError::Storage(StorageError::Conflict(
                "managed recovery state requires verified offline admission".to_owned(),
            )));
        }

        // Step 2: Detect stale endpoint discovery metadata left behind by a SIGKILL/crash.
        let recovered_stale_instance = if checked.is_some() || admission.is_some() {
            None
        } else {
            recover_endpoint_after_lock(&paths, &lock)?
        };

        // Step 3: Initialize sole-owner SQLite StorageWorker and record lifecycle boot entry.
        let mut storage_cfg = StorageConfig::new(&paths.db_file);
        storage_cfg.queue_capacity = config.storage_queue_capacity;
        storage_cfg.durable_wal = true;
        storage_cfg.instance_id = Some(instance_id);
        let (storage_worker, sqlite_caps) = if let Some(a) = admission {
            let check = a.check.clone();
            StorageWorker::open_resume_with_options(
                storage_cfg,
                lock.clone(),
                a.previous,
                a.allow_previous_control_head,
                move || check(),
            )?
        } else {
            StorageWorker::open_with_guard(storage_cfg, lock.clone())?
        };
        let storage_handle = storage_worker.handle();

        let started_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0);
        let admin_principal = if let Some(a) = admission {
            a.verify(&paths, &storage_handle, Some(started_at_unix_ms))
                .await?
        } else {
            storage_handle.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await?;
            let admin = storage_handle.initialize_admin_principal().await?;
            storage_handle
                .record_daemon_boot(
                    instance_id.to_string(),
                    CONTROL_PROTOCOL_VERSION,
                    recovered_stale_instance.map(|u| u.to_string()),
                    started_at_unix_ms,
                )
                .await?;
            admin
        };
        storage_handle.health_check().await?;

        // Step 4: Initialize authentication credential in secure store BEFORE publishing endpoint.json.
        let credentials = CredentialManager::new(&paths, config.credential_policy);
        let auth_key = || {
            mnemosyne_platform::fs_sec::daily::inspect_private_single_link_key(&paths.secret_file)
                .map_err(|_| rejected())
        };
        if let Some(a) = admission {
            if auth_key()? != a.auth_key {
                return Err(rejected());
            }
            a.guard()?;
        }
        let (initial_token, credential_backend) = if let Some(a) = admission {
            let token = mnemosyne_platform::fs_sec::daily::rotate_resume_admin(
                &paths,
                &a.auth_key,
                || a.guard().is_ok(),
            )?;
            (token, CredentialBackendKind::ProtectedSecretFile)
        } else {
            credentials.initialize_or_rotate(false)?
        };
        if let Some(a) = admission
            && (auth_key()? == a.auth_key
                || credentials.load(Some(credential_backend))?.0 != initial_token)
        {
            return Err(rejected());
        }

        // Step 5: Bind strictly to IPv4 loopback 127.0.0.1.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port))
            .await
            .map_err(|e| DaemonError::Io(format!("bind 127.0.0.1:{} failed: {e}", config.port)))?;
        let bound_addr = listener
            .local_addr()
            .map_err(|e| DaemonError::Io(format!("query bound address failed: {e}")))?;

        let shutdown_token = CancellationToken::new();
        let state = Arc::new(SharedDaemonState {
            prepared: std::sync::atomic::AtomicBool::new(admission.is_some()),
            publication: std::sync::Mutex::new(None),
            _data_dir_lock: lock,
            instance_id,
            bound_addr,
            allowed_host: bound_addr.to_string(),
            instance_header: HeaderValue::from_str(&instance_id.to_string())
                .map_err(|_| DaemonError::InvalidConfig("invalid instance header".to_owned()))?,
            started_at_unix_ms,
            recovered_stale_instance,
            paths: paths.clone(),
            credentials,
            active_auth: RwLock::new(ActiveCredential {
                token: Some(initial_token),
                backend: credential_backend,
                generation: 1,
            }),
            admin_principal,
            management: Arc::new(Mutex::new(())),
            pending_clock_recovery: Mutex::new(None),
            pending_reissue: Mutex::new(None),
            pending_readers: Mutex::new(None),
            last_reader_commit: Mutex::new(None),
            aborted_reissues: Mutex::new(std::collections::VecDeque::new()),
            in_flight: Semaphore::new(config.max_in_flight_requests),
            body_read_timeout: config.body_read_timeout,
            max_request_body_bytes: config.max_request_body_bytes,
            request_timeout: config.request_timeout,
            rejected_connections: AtomicU64::new(0),
            storage_handle,
            sqlite_caps,
            shutdown_token: shutdown_token.clone(),
        });

        let mcp_config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_max_request_body_bytes(config.max_request_body_bytes)
            .with_allowed_hosts([bound_addr.to_string()])
            .enforce_origin_validation()
            .with_cancellation_token(shutdown_token.clone());

        let mcp_state = Arc::clone(&state);
        let mcp_service: StreamableHttpService<DaemonMcpHandler, NeverSessionManager> =
            StreamableHttpService::new(
                move || {
                    Ok(DaemonMcpHandler {
                        state: Arc::clone(&mcp_state),
                    })
                },
                Default::default(),
                mcp_config,
            );

        let app = Router::new()
            .route_service(DEFAULT_MCP_PATH, mcp_service)
            .route(
                &format!("{DEFAULT_CONTROL_PATH}/identity"),
                post(identity::admin_identity),
            )
            .route(OVERVIEW_CONTROL_PATH, post(overview::handle_overview))
            .route(QUERY_PATH, post(readers::query))
            .route(MANAGE_PATH, post(readers::manage))
            .route(
                DAILY_READER_CONTROL_PATH,
                post(overview::handle_daily_reader),
            )
            .route(
                DAILY_REISSUE_CONTROL_PATH,
                post(reissue::handle_daily_reissue),
            )
            .route(
                &format!("{DEFAULT_CONTROL_PATH}/status"),
                get(handle_status),
            )
            .route(
                &format!("{DEFAULT_CONTROL_PATH}/token/rotate"),
                post(handle_rotate_token),
            )
            .route(
                &format!("{DEFAULT_CONTROL_PATH}/token/revoke"),
                post(handle_revoke_token),
            )
            .route(
                &format!("{DEFAULT_CONTROL_PATH}/shutdown"),
                post(handle_shutdown),
            )
            .layer(middleware::from_fn_with_state(
                Arc::clone(&state),
                security_guard,
            ))
            .with_state(Arc::clone(&state));

        // Step 6: Atomically publish endpoint discovery file (never containing secrets).
        let endpoint = state.build_endpoint_metadata(credential_backend, 1, false);
        if let Some(a) = admission {
            a.verify(&paths, &state.storage_handle, None).await?;
            if !std::fs::symlink_metadata(&paths.endpoint_file)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(rejected());
            }
            a.guard()?;
            let guard =
                mnemosyne_platform::endpoint::publish_resume_endpoint(&paths, &endpoint, || {
                    a.guard().is_ok()
                })?;
            *state.publication.lock().unwrap_or_else(|e| e.into_inner()) = Some(guard);
        } else {
            state.publish(&endpoint)?;
        }

        let header_timeout = config.header_read_timeout;
        let drain_timeout = config.drain_timeout;
        let connection_timeout = config.connection_timeout;
        let max_connections = config.max_connections;
        let accept_state = Arc::clone(&state);

        let accept_task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            let mut connection_failed = false;
            loop {
                tokio::select! {
                    biased;
                    () = shutdown_token.cancelled() => {
                        break;
                    }
                    Some(result) = connections.join_next(), if !connections.is_empty() => {
                        connection_failed |= result.is_err();
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            continue;
                        };
                        if connections.len() >= max_connections {
                            accept_state.rejected_connections.fetch_add(1, Ordering::Release);
                            drop(stream);
                            continue;
                        }
                        let _ = stream.set_nodelay(true);
                        let router_svc = app.clone();
                        let conn_shutdown = shutdown_token.clone();

                        connections.spawn(async move {
                            let io = TokioIo::new(stream);
                            let hyper_svc = TowerToHyperService::new(router_svc);
                            let mut builder = http1::Builder::new();
                            builder
                                .timer(TokioTimer::new())
                                .header_read_timeout(header_timeout)
                                .max_buf_size(16 * 1024)
                                .keep_alive(false);

                            let conn = builder.serve_connection(io, hyper_svc);
                            tokio::pin!(conn);

                            tokio::select! {
                                _ = conn.as_mut() => {}
                                () = tokio::time::sleep(connection_timeout) => {}
                                () = conn_shutdown.cancelled() => {
                                    conn.as_mut().graceful_shutdown();
                                    let _ = conn.await;
                                }
                            }
                        });
                    }
                }
            }
            drop(listener);
            if tokio::time::timeout(drain_timeout, async {
                while let Some(result) = connections.join_next().await {
                    connection_failed |= result.is_err();
                }
            })
            .await
            .is_err()
            {
                connections.shutdown().await;
                return Err(DaemonError::Io(
                    "HTTP drain deadline expired; remaining connections closed".to_owned(),
                ));
            }
            if connection_failed {
                return Err(DaemonError::Io("HTTP connection task failed".to_owned()));
            }
            Ok(())
        });

        Ok(Self {
            endpoint,
            paths,
            state,
            accept_task,
            storage_worker: Some(storage_worker),
        })
    }

    pub fn endpoint(&self) -> &EndpointMetadata {
        &self.endpoint
    }

    pub fn paths(&self) -> &ResolvedPaths {
        &self.paths
    }

    pub fn rejected_connections(&self) -> u64 {
        self.state.rejected_connections.load(Ordering::Acquire)
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.state.shutdown_token.clone()
    }

    /// Waits for an OS termination signal or an authenticated shutdown or revoke,
    /// then performs full graceful shutdown.
    pub async fn run_until_shutdown(self) -> Result<(), DaemonError> {
        let token = self.state.shutdown_token.clone();
        tokio::select! {
            () = token.cancelled() => {}
            () = wait_for_os_shutdown_signal() => {
                token.cancel();
            }
        }
        self.shutdown().await
    }

    /// Stops HTTP, drains and joins storage, then publishes the shutdown outcome under the OS lock.
    pub async fn shutdown(mut self) -> Result<(), DaemonError> {
        self.state.shutdown_token.cancel();
        let accept_result = (&mut self.accept_task)
            .await
            .map_err(|e| DaemonError::Io(format!("HTTP accept task failed: {e}")))
            .and_then(std::convert::identity);

        let _management = self.state.management.lock().await;
        let storage_result = match self.storage_worker.take() {
            Some(worker) => worker.shutdown().await.map_err(DaemonError::from),
            None => Ok(()),
        };
        let storage_failure = if matches!(
            storage_result,
            Err(DaemonError::Storage(
                StorageError::CheckpointIncomplete(_) | StorageError::CheckpointFailed(_)
            ))
        ) {
            ShutdownFailure::WalCheckpoint
        } else {
            ShutdownFailure::StorageShutdown
        };
        self.state
            .publication
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let endpoint_result = remove_endpoint_if_exists(&self.paths, self.endpoint.instance_id)
            .map_err(DaemonError::from);
        let mut failures = Vec::new();
        let mut errors = Vec::new();
        for (category, result) in [
            (ShutdownFailure::HttpDrain, accept_result),
            (storage_failure, storage_result),
            (ShutdownFailure::EndpointCleanup, endpoint_result),
        ] {
            if let Err(err) = result {
                failures.push(category);
                errors.push(err);
            }
        }
        let outcome = ShutdownOutcome {
            instance_id: self.endpoint.instance_id,
            data_dir_id: self.paths.data_dir_id.clone(),
            failures,
        };
        if let Err(err) = write_shutdown_outcome(&self.paths, &outcome) {
            errors.push(err.into());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(DaemonError::Shutdown(errors))
        }
    }
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        self.state.shutdown_token.cancel();
    }
}

async fn wait_for_os_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let sigterm = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let sigterm = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = sigterm => {}
    }
}

#[cfg(test)]
mod resume_gate_tests {
    use super::*;
    use std::io::{BufRead, Write};
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prepared_gate_rejects_business_before_normal_authentication() {
        let root = mnemosyne_storage::IsolatedTempDir::new("resume-gate").unwrap();
        let daemon = RunningDaemon::start(DaemonConfig {
            data_dir: Some(root.path().join("data")),
            runtime_dir: Some(root.path().join("runtime")),
            credential_policy: CredentialPolicy::ProtectedFileOnly,
            ..Default::default()
        })
        .await
        .unwrap();
        daemon.state.prepared.store(true, Ordering::Release);
        let ep = daemon.endpoint();
        let admin = daemon
            .state
            .credentials
            .load(Some(CredentialBackendKind::ProtectedSecretFile))
            .unwrap()
            .0;
        let agent = SecretToken::generate_agent().unwrap();
        let probe = |method: &str, path: &str, token: &SecretToken, bound: bool| {
            let mut conn =
                std::net::TcpStream::connect_timeout(&ep.http_addr, Duration::from_secs(2))
                    .unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let instance = if bound {
                format!("{DAEMON_INSTANCE_HEADER}: {}\r\n", ep.instance_id)
            } else {
                String::new()
            };
            write!(conn,"{method} {path} HTTP/1.1\r\nHost: {}\r\n{instance}Authorization: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",ep.http_addr,token.to_bearer_header_value()).unwrap();
            let mut line = String::new();
            std::io::BufReader::new(conn).read_line(&mut line).unwrap();
            line.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap()
        };
        assert_eq!(probe("GET", "/control/v1/status", &admin, true), 200);
        assert_eq!(probe("GET", "/control/v1/status", &admin, false), 401);
        assert_eq!(probe("GET", "/control/v1/status?x=1", &admin, true), 401);
        for token in [&admin, &agent] {
            for path in [
                DEFAULT_MCP_PATH,
                "/control/v1/shutdown",
                "/control/v1/token/rotate",
                "/control/v1/identity",
            ] {
                assert_eq!(probe("POST", path, token, true), 401);
            }
        }
        assert_eq!(probe("POST", OVERVIEW_CONTROL_PATH, &agent, true), 401);
        assert_eq!(probe("POST", DAILY_READER_CONTROL_PATH, &agent, true), 401);
        assert_eq!(probe("POST", DAILY_REISSUE_CONTROL_PATH, &admin, true), 401);
        assert_eq!(probe("POST", DAILY_REISSUE_CONTROL_PATH, &agent, true), 401);
        assert_eq!(
            probe(
                "POST",
                mnemosyne_protocol::daily_readers::MANAGE_PATH,
                &admin,
                true
            ),
            401
        );
        assert_eq!(
            probe(
                "POST",
                mnemosyne_protocol::daily_readers::QUERY_PATH,
                &agent,
                true
            ),
            401
        );
        assert!(!daemon.cancellation_token().is_cancelled());
        daemon.shutdown().await.unwrap();
    }
}
