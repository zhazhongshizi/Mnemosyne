#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod error;
pub mod mcp_server;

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
    extract::{DefaultBodyLimit, Request, State},
    http::{
        Method, StatusCode,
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
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, DataDirLock, ResolvedPaths, SecretToken,
    read_endpoint_checked, remove_endpoint_if_exists, resolve_and_prepare_paths,
    write_endpoint_atomic,
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, ControlAckResponse, CredentialBackendKind, DEFAULT_CONTROL_PATH,
    DEFAULT_MCP_PATH, DaemonStatusPayload, ENDPOINT_SCHEMA_VERSION, EndpointMetadata, ErrorCode,
    ErrorEnvelope, PhaseCapabilities, RotateTokenResponse, StorageHealthSummary,
};
use mnemosyne_storage::{
    DAEMON_BOOTSTRAP_MIGRATIONS, SqliteCapabilities, StorageConfig, StorageHandle, StorageWorker,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use error::DaemonError;
use mcp_server::DaemonMcpHandler;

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
    pub request_timeout: Duration,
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
            request_timeout: Duration::from_secs(5),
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
    instance_id: Uuid,
    bound_addr: SocketAddr,
    allowed_host: String,
    started_at_unix_ms: u64,
    recovered_stale_instance: Option<Uuid>,
    paths: ResolvedPaths,
    credentials: CredentialManager,
    active_auth: RwLock<ActiveCredential>,
    in_flight: Semaphore,
    request_timeout: Duration,
    rejected_connections: AtomicU64,
    storage_handle: StorageHandle,
    sqlite_caps: SqliteCapabilities,
    shutdown_token: CancellationToken,
}

impl SharedDaemonState {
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
                singleton_daemon: true,
                streamable_http_mcp: true,
                stdio_bridge: true,
                credential_rotation: true,
                project_memory_crud: false,
            },
        })
    }

    fn verify_bearer_header(&self, raw_header: &[u8]) -> bool {
        let guard = self
            .active_auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.token.as_ref() {
            Some(active) => active.matches_authorization_header(raw_header),
            None => false,
        }
    }

    fn build_endpoint_metadata(
        &self,
        backend: CredentialBackendKind,
        generation: u64,
    ) -> EndpointMetadata {
        EndpointMetadata {
            schema_version: ENDPOINT_SCHEMA_VERSION,
            control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
            instance_id: self.instance_id,
            pid: std::process::id(),
            http_addr: self.bound_addr,
            mcp_path: DEFAULT_MCP_PATH.to_owned(),
            control_path: DEFAULT_CONTROL_PATH.to_owned(),
            started_at_unix_ms: self.started_at_unix_ms,
            credential_backend: backend,
            credential_generation: generation,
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
    request: Request,
    next: Next,
) -> Response {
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

    let mut auth_headers = request.headers().get_all(AUTHORIZATION).iter();
    let Some(supplied) = auth_headers.next() else {
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            ErrorCode::Unauthenticated,
            "missing Authorization header",
        );
    };
    if auth_headers.next().is_some() || !state.verify_bearer_header(supplied.as_bytes()) {
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            ErrorCode::Unauthenticated,
            "invalid, rotated, or revoked bearer token",
        );
    }

    let Ok(_permit) = state.in_flight.try_acquire() else {
        return json_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::RateLimited,
            "daemon in-flight request limit reached",
        );
    };

    // Enforce POST-only on /mcp at outer layer as well
    if request.uri().path() == DEFAULT_MCP_PATH && request.method() != Method::POST {
        return json_error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            ErrorCode::InvalidArgument,
            "only POST is permitted on /mcp",
        );
    }

    match tokio::time::timeout(state.request_timeout, next.run(request)).await {
        Ok(resp) => resp,
        Err(_) => json_error_response(
            StatusCode::REQUEST_TIMEOUT,
            ErrorCode::Unavailable,
            "request timed out",
        ),
    }
}

async fn handle_status(State(state): State<Arc<SharedDaemonState>>) -> Response {
    match state.collect_status().await {
        Ok(payload) => (StatusCode::OK, Json(payload)).into_response(),
        Err(err) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            err.code(),
            err.to_string(),
        ),
    }
}

async fn handle_rotate_token(State(state): State<Arc<SharedDaemonState>>) -> Response {
    // ADR-002 §4.4: Persist new token to secure credential store FIRST, then switch active verifier
    // and update endpoint discovery metadata generation.
    let (new_token, backend) = match state.credentials.initialize_or_rotate(true) {
        Ok(pair) => pair,
        Err(err) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                err.code(),
                err.to_string(),
            );
        }
    };

    let next_gen = {
        let mut guard = state
            .active_auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.generation = guard.generation.saturating_add(1);
        guard.token = Some(new_token);
        guard.backend = backend;
        guard.generation
    };

    let updated_meta = state.build_endpoint_metadata(backend, next_gen);
    if let Err(err) = write_endpoint_atomic(&state.paths.endpoint_file, &updated_meta) {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            err.code(),
            err.to_string(),
        );
    }

    (
        StatusCode::OK,
        Json(RotateTokenResponse {
            instance_id: state.instance_id,
            credential_backend: backend,
            credential_generation: next_gen,
        }),
    )
        .into_response()
}

async fn handle_revoke_token(State(state): State<Arc<SharedDaemonState>>) -> Response {
    if let Err(err) = state.credentials.revoke() {
        return json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            err.code(),
            err.to_string(),
        );
    }
    {
        let mut guard = state
            .active_auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.token = None;
        guard.generation = guard.generation.saturating_add(1);
    }

    (
        StatusCode::OK,
        Json(ControlAckResponse {
            instance_id: state.instance_id,
            status: "revoked".to_owned(),
        }),
    )
        .into_response()
}

async fn handle_shutdown(State(state): State<Arc<SharedDaemonState>>) -> Response {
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
    accept_task: JoinHandle<()>,
    storage_worker: Option<StorageWorker>,
    data_dir_lock: Option<DataDirLock>,
    drain_timeout: Duration,
}

impl RunningDaemon {
    /// Starts a single local Daemon instance for `config`:
    /// 1. Validates config and prepares private `data_dir` & `runtime_dir` (refusing overly broad permissions/ACLs).
    /// 2. Acquires the OS-kernel exclusive `DataDirLock` BEFORE touching SQLite or `endpoint.json`.
    /// 3. Detects any stale `endpoint.json` left by an abnormally terminated prior process.
    /// 4. Opens `StorageWorker`, runs WAL recovery & bootstrap migration, and verifies health.
    /// 5. Generates/stores the 256-bit Bearer credential via `CredentialManager`.
    /// 6. Binds `127.0.0.1:<port>`, publishes `endpoint.json` atomically (without secrets), and spawns the HTTP loop.
    pub async fn start(config: DaemonConfig) -> Result<Self, DaemonError> {
        if config.max_connections == 0
            || config.max_in_flight_requests == 0
            || config.max_request_body_bytes < 1024
            || config.storage_queue_capacity == 0
        {
            return Err(DaemonError::InvalidConfig(
                "connection, concurrency, body size, and storage queue limits must be positive"
                    .to_owned(),
            ));
        }

        let paths =
            resolve_and_prepare_paths(config.data_dir.as_deref(), config.runtime_dir.as_deref())?;

        let instance_id = Uuid::new_v4();
        // Step 1: Acquire OS exclusive lock FIRST! Losers in a concurrent startup race exit here
        // without touching SQLite, credentials, or endpoint.json.
        let lock = DataDirLock::try_acquire(&paths.lock_file, instance_id)?;

        // Step 2: Detect stale endpoint discovery metadata left behind by a SIGKILL/crash.
        let recovered_stale_instance = if paths.endpoint_file.exists() {
            let stale_uuid = read_endpoint_checked(&paths.endpoint_file)
                .ok()
                .map(|m| m.instance_id);
            let _ = remove_endpoint_if_exists(&paths.endpoint_file);
            stale_uuid
        } else {
            None
        };

        // Step 3: Initialize sole-owner SQLite StorageWorker and record lifecycle boot entry.
        let mut storage_cfg = StorageConfig::new(&paths.db_file);
        storage_cfg.queue_capacity = config.storage_queue_capacity;
        let (storage_worker, sqlite_caps) = StorageWorker::open(storage_cfg)?;
        let storage_handle = storage_worker.handle();
        storage_handle.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await?;

        let started_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0);
        storage_handle
            .record_daemon_boot(
                instance_id.to_string(),
                CONTROL_PROTOCOL_VERSION,
                recovered_stale_instance.map(|u| u.to_string()),
                started_at_unix_ms,
            )
            .await?;
        storage_handle.health_check().await?;

        // Step 4: Initialize authentication credential in secure store BEFORE publishing endpoint.json.
        let credentials = CredentialManager::new(&paths, config.credential_policy);
        let (initial_token, credential_backend) = credentials.initialize_or_rotate(false)?;

        // Step 5: Bind strictly to IPv4 loopback 127.0.0.1.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port))
            .await
            .map_err(|e| DaemonError::Io(format!("bind 127.0.0.1:{} failed: {e}", config.port)))?;
        let bound_addr = listener
            .local_addr()
            .map_err(|e| DaemonError::Io(format!("query bound address failed: {e}")))?;

        let shutdown_token = CancellationToken::new();
        let state = Arc::new(SharedDaemonState {
            instance_id,
            bound_addr,
            allowed_host: bound_addr.to_string(),
            started_at_unix_ms,
            recovered_stale_instance,
            paths: paths.clone(),
            credentials,
            active_auth: RwLock::new(ActiveCredential {
                token: Some(initial_token),
                backend: credential_backend,
                generation: 1,
            }),
            in_flight: Semaphore::new(config.max_in_flight_requests),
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
            .layer(DefaultBodyLimit::max(config.max_request_body_bytes))
            .layer(middleware::from_fn_with_state(
                Arc::clone(&state),
                security_guard,
            ))
            .with_state(Arc::clone(&state));

        // Step 6: Atomically publish endpoint discovery file (never containing secrets).
        let endpoint = state.build_endpoint_metadata(credential_backend, 1);
        write_endpoint_atomic(&paths.endpoint_file, &endpoint)?;

        let max_conn_permits = u32::try_from(config.max_connections).unwrap_or(u32::MAX);
        let conn_semaphore = Arc::new(Semaphore::new(max_conn_permits as usize));
        let header_timeout = config.header_read_timeout;
        let drain_timeout = config.drain_timeout;
        let accept_state = Arc::clone(&state);

        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = shutdown_token.cancelled() => {
                        break;
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            continue;
                        };
                        let Ok(conn_permit) = Arc::clone(&conn_semaphore).try_acquire_owned() else {
                            accept_state.rejected_connections.fetch_add(1, Ordering::Release);
                            drop(stream);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let router_svc = app.clone();
                        let conn_shutdown = shutdown_token.clone();

                        tokio::spawn(async move {
                            let _permit = conn_permit;
                            let io = TokioIo::new(stream);
                            let hyper_svc = TowerToHyperService::new(router_svc);
                            let mut builder = http1::Builder::new();
                            builder
                                .timer(TokioTimer::new())
                                .header_read_timeout(header_timeout)
                                .max_buf_size(16 * 1024)
                                .keep_alive(true);

                            let conn = builder.serve_connection(io, hyper_svc);
                            tokio::pin!(conn);

                            tokio::select! {
                                _ = conn.as_mut() => {}
                                () = conn_shutdown.cancelled() => {
                                    conn.as_mut().graceful_shutdown();
                                    let _ = tokio::time::timeout(drain_timeout, conn).await;
                                }
                            }
                        });
                    }
                }
            }
            // Wait up to drain_timeout for all active connection permits to be returned.
            let _ =
                tokio::time::timeout(drain_timeout, conn_semaphore.acquire_many(max_conn_permits))
                    .await;
        });

        Ok(Self {
            endpoint,
            paths,
            state,
            accept_task,
            storage_worker: Some(storage_worker),
            data_dir_lock: Some(lock),
            drain_timeout,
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

    /// Waits until either OS termination signal (`SIGINT` / `SIGTERM`) or `/control/v1/shutdown` fires,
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

    /// Stops HTTP acceptance, removes `endpoint.json` while holding `DataDirLock`,
    /// checkpoints & closes SQLite `StorageWorker`, and releases the OS singleton lock.
    pub async fn shutdown(mut self) -> Result<(), DaemonError> {
        self.state.shutdown_token.cancel();
        let _ = tokio::time::timeout(
            self.drain_timeout + Duration::from_secs(2),
            &mut self.accept_task,
        )
        .await;

        let _ = remove_endpoint_if_exists(&self.paths.endpoint_file);

        if let Some(worker) = self.storage_worker.take() {
            worker.shutdown().await?;
        }

        drop(self.data_dir_lock.take());
        Ok(())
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
