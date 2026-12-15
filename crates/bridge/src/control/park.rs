//! Strictly-bound single-shot administrator shutdown for `daily park --confirm`.
//!
//! Consumes a verified file-backed `OverviewControl` without adding write capability to
//! `OverviewControl`. Performs zero rediscovery, zero 401 token-reload retries, zero legacy
//! fallback, and zero follow-up management requests after dispatch.

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use http::{
    HeaderMap, HeaderValue, Method, Request,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, DataDirLock, ENV_AUTH_TOKEN_VAR, PlatformError,
    ResolvedPaths, SecretToken, endpoint::publication_is_live, lock::LockObservation,
    read_endpoint_checked, workspace::managed_key,
};
use mnemosyne_protocol::{
    CredentialBackendKind, DAEMON_INSTANCE_HEADER, ErrorCode,
    overview::{OverviewBackend, OverviewFatalReason},
};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::{net::TcpStream, time::Instant};

use super::{
    overview::{MAX_CONNECT_TIMEOUT, OverviewControl, OverviewTarget, verify_target_unchanged},
    targeted::target_keys,
};

const MAX_SHUTDOWN_ACK_BYTES: usize = 1024;
const MAX_SHUTDOWN_RESPONSE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundShutdownOutcome {
    /// Confirmed 200 OK with strict JSON object `{ instance_id == canonical A, status == "shutting_down" }`.
    Acknowledged,
    /// Failed before any request byte was transmitted.
    NotSent(OverviewFatalReason),
    /// Trusted pre-execution rejection proving shutdown was NOT executed on instance A.
    Rejected,
    /// Request may have been transmitted and outcome is unproven; never retry.
    Unknown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictShutdownAck {
    instance_id: String,
    status: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictErrorEnvelope {
    code: ErrorCode,
    #[allow(dead_code)]
    message: String,
}

struct ConnectionTask(tokio::task::JoinHandle<()>);

impl Drop for ConnectionTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(CONTENT_TYPE).iter();
    let Some(value) = values.next().filter(|_| values.next().is_none()) else {
        return false;
    };
    let Ok(raw) = value.to_str() else {
        return false;
    };
    raw.split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

fn parse_strict_json_object<T: DeserializeOwned>(body: &[u8], max_bytes: usize) -> Option<T> {
    if body.is_empty() || body.len() > max_bytes {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    if !text.trim_ascii_start().starts_with('{') {
        return None;
    }
    serde_json::from_slice(body).ok()
}

fn has_exact_instance_header(headers: &HeaderMap, expected_instance: &str) -> bool {
    let mut markers = headers.get_all(DAEMON_INSTANCE_HEADER).iter();
    markers
        .next()
        .is_some_and(|header| header.as_bytes() == expected_instance.as_bytes())
        && markers.next().is_none()
}

fn pre_send_remaining(
    cancelled: &AtomicBool,
    dispatch_deadline: Instant,
    total_deadline: Instant,
) -> Result<Duration, OverviewFatalReason> {
    if cancelled.load(Ordering::Acquire) {
        return Err(OverviewFatalReason::Interrupted);
    }
    let now = Instant::now();
    let limit = dispatch_deadline.min(total_deadline);
    limit
        .checked_duration_since(now)
        .filter(|d| !d.is_zero())
        .ok_or(OverviewFatalReason::Timeout)
}

/// Single-use, strictly-bound shutdown handle pinned to one file-backed live publication.
pub struct BoundShutdown {
    inner: Arc<OverviewTarget>,
}

impl BoundShutdown {
    /// Consumes a verified file-backed `OverviewControl` to bind one single-shot shutdown.
    pub fn from_overview(control: OverviewControl) -> Result<Self, OverviewFatalReason> {
        let inner = control.into_target();
        if inner.backend != OverviewBackend::File
            || inner.policy != CredentialPolicy::ProtectedFileOnly
            || inner.original.credential_backend != CredentialBackendKind::ProtectedSecretFile
        {
            return Err(OverviewFatalReason::Unsupported);
        }
        if inner.original.credential_revoked || inner.original.credential_generation == 0 {
            return Err(OverviewFatalReason::CredentialUnavailable);
        }
        Ok(Self { inner })
    }

    /// Dispatches `POST /control/v1/shutdown` at most once against the exact bound publication.
    ///
    /// - `pre_dispatch_check` runs both before and after loading the administrator credential.
    /// - `cancelled` and `dispatch_deadline` are checked again immediately before `send_request`
    ///   (after TCP connect, HTTP/1.1 handshake, and `sender.ready()`), with zero `.await` points
    ///   between that final gate and request transmission.
    /// - `dispatched` is set to `true` ONLY at that synchronous send point, so any failure,
    ///   timeout, or cancellation prior to `send_request` is accurately classified as `NotSent`.
    pub async fn shutdown_once<P>(
        self,
        pre_dispatch_check: P,
        cancelled: Arc<AtomicBool>,
        dispatched: Arc<AtomicBool>,
        dispatch_deadline: Instant,
        total_deadline: Instant,
    ) -> BoundShutdownOutcome
    where
        P: Fn() -> Result<(), OverviewFatalReason> + Send + Sync + 'static,
    {
        self.shutdown_once_inner(
            pre_dispatch_check,
            cancelled,
            dispatched,
            dispatch_deadline,
            total_deadline,
            |paths, policy, expected_kind| {
                CredentialManager::new(paths, policy).load(Some(expected_kind))
            },
            async {},
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn shutdown_once_inner<P, F, H>(
        self,
        pre_dispatch_check: P,
        cancelled: Arc<AtomicBool>,
        dispatched: Arc<AtomicBool>,
        dispatch_deadline: Instant,
        total_deadline: Instant,
        loader: F,
        after_handshake: H,
    ) -> BoundShutdownOutcome
    where
        P: Fn() -> Result<(), OverviewFatalReason> + Send + Sync + 'static,
        F: FnOnce(
                &ResolvedPaths,
                CredentialPolicy,
                CredentialBackendKind,
            ) -> Result<(SecretToken, CredentialBackendKind), PlatformError>
            + Send
            + 'static,
        H: Future<Output = ()>,
    {
        if let Err(reason) = pre_send_remaining(&cancelled, dispatch_deadline, total_deadline) {
            return BoundShutdownOutcome::NotSent(reason);
        }
        let effective_dispatch_deadline = dispatch_deadline.min(total_deadline);

        // Step 1: Pre-load verify + single file-backend credential load + post-load verify.
        let load_target = Arc::clone(&self.inner);
        let load_cancel = Arc::clone(&cancelled);
        let precheck = Arc::new(pre_dispatch_check);
        let load_precheck = Arc::clone(&precheck);
        let load_handle = tokio::task::spawn_blocking(move || {
            if load_cancel.load(Ordering::Acquire) {
                return Err(OverviewFatalReason::Interrupted);
            }
            verify_target_unchanged(&load_target)?;
            load_precheck()?;
            if load_cancel.load(Ordering::Acquire) {
                return Err(OverviewFatalReason::Interrupted);
            }
            #[cfg(test)]
            load_target.loads.fetch_add(1, Ordering::Relaxed);
            let expected_kind = CredentialBackendKind::ProtectedSecretFile;
            let (token, actual_kind) = loader(
                &load_target.paths,
                CredentialPolicy::ProtectedFileOnly,
                expected_kind,
            )
            .map_err(|_| OverviewFatalReason::CredentialUnavailable)?;
            if actual_kind != expected_kind {
                return Err(OverviewFatalReason::CredentialUnavailable);
            }
            if load_cancel.load(Ordering::Acquire) {
                return Err(OverviewFatalReason::Interrupted);
            }
            verify_target_unchanged(&load_target)?;
            load_precheck()?;
            Ok(token)
        });

        let token = match tokio::time::timeout_at(effective_dispatch_deadline, load_handle).await {
            Ok(Ok(Ok(token))) => token,
            Ok(Ok(Err(reason))) => return BoundShutdownOutcome::NotSent(reason),
            Ok(Err(_)) => {
                return BoundShutdownOutcome::NotSent(OverviewFatalReason::RuntimeUnavailable);
            }
            Err(_) => {
                let reason = if cancelled.load(Ordering::Acquire) {
                    OverviewFatalReason::Interrupted
                } else {
                    OverviewFatalReason::Timeout
                };
                return BoundShutdownOutcome::NotSent(reason);
            }
        };

        // Step 2: Establish loopback TCP connection and HTTP/1.1 client handshake strictly
        // before `effective_dispatch_deadline`. Zero request bytes are sent during this phase.
        let conn_rem = match pre_send_remaining(&cancelled, dispatch_deadline, total_deadline) {
            Ok(rem) => rem,
            Err(reason) => return BoundShutdownOutcome::NotSent(reason),
        };
        let addr = self.inner.original.http_addr;
        let stream =
            match tokio::time::timeout(conn_rem.min(MAX_CONNECT_TIMEOUT), TcpStream::connect(addr))
                .await
            {
                Ok(Ok(s)) => s,
                Ok(Err(_)) => {
                    return BoundShutdownOutcome::NotSent(OverviewFatalReason::Unreachable);
                }
                Err(_) => {
                    let reason = if cancelled.load(Ordering::Acquire) {
                        OverviewFatalReason::Interrupted
                    } else {
                        OverviewFatalReason::Timeout
                    };
                    return BoundShutdownOutcome::NotSent(reason);
                }
            };
        let _ = stream.set_nodelay(true);

        let hs_rem = match pre_send_remaining(&cancelled, dispatch_deadline, total_deadline) {
            Ok(rem) => rem,
            Err(reason) => return BoundShutdownOutcome::NotSent(reason),
        };
        let (mut sender, conn) = match tokio::time::timeout(
            hs_rem.min(MAX_CONNECT_TIMEOUT),
            http1::handshake(TokioIo::new(stream)),
        )
        .await
        {
            Ok(Ok(pair)) => pair,
            Ok(Err(_)) => return BoundShutdownOutcome::NotSent(OverviewFatalReason::Unreachable),
            Err(_) => {
                let reason = if cancelled.load(Ordering::Acquire) {
                    OverviewFatalReason::Interrupted
                } else {
                    OverviewFatalReason::Timeout
                };
                return BoundShutdownOutcome::NotSent(reason);
            }
        };
        let _connection = ConnectionTask(tokio::spawn(async move {
            let _ = conn.await;
        }));

        let ready_rem = match pre_send_remaining(&cancelled, dispatch_deadline, total_deadline) {
            Ok(rem) => rem,
            Err(reason) => return BoundShutdownOutcome::NotSent(reason),
        };
        match tokio::time::timeout(ready_rem.min(MAX_CONNECT_TIMEOUT), sender.ready()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return BoundShutdownOutcome::NotSent(OverviewFatalReason::Unreachable),
            Err(_) => {
                let reason = if cancelled.load(Ordering::Acquire) {
                    OverviewFatalReason::Interrupted
                } else {
                    OverviewFatalReason::Timeout
                };
                return BoundShutdownOutcome::NotSent(reason);
            }
        }

        // Build the request fully before the final synchronous pre-send gate.
        let shutdown_path = format!("{}/shutdown", self.inner.original.control_path);
        let expected_instance = self.inner.original.instance_id.to_string();
        let Ok(mut authorization) = token.with_bearer_header(HeaderValue::from_bytes) else {
            return BoundShutdownOutcome::NotSent(OverviewFatalReason::CredentialUnavailable);
        };
        authorization.set_sensitive(true);
        let Ok(req) = Request::builder()
            .method(Method::POST)
            .uri(&shutdown_path)
            .header(HOST, addr.to_string())
            .header(AUTHORIZATION, authorization)
            .header(ACCEPT, "application/json, text/event-stream")
            .header(CONTENT_TYPE, "application/json")
            .header(DAEMON_INSTANCE_HEADER, &expected_instance)
            .body(Full::new(Bytes::from_static(b"{}")))
        else {
            return BoundShutdownOutcome::NotSent(OverviewFatalReason::UnsafeTarget);
        };

        // Test seam for slow handshake / pre-send delay; compiles to a no-op in production.
        after_handshake.await;

        // Step 3: Final synchronous gate immediately before `send_request` (zero `.await` gap).
        if let Err(reason) = pre_send_remaining(&cancelled, dispatch_deadline, total_deadline) {
            return BoundShutdownOutcome::NotSent(reason);
        }
        let Some(req_rem) = total_deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            return BoundShutdownOutcome::NotSent(OverviewFatalReason::Timeout);
        };

        // Point of no return: mark dispatched synchronously right before transmitting the request.
        dispatched.store(true, Ordering::Release);
        #[cfg(test)]
        self.inner.connects.fetch_add(1, Ordering::Relaxed);
        let sent = sender.send_request(req);

        // Step 4: Wait for response within `total_deadline`. Any error/timeout from here is Unknown.
        let (status, headers, body) = match tokio::time::timeout(req_rem, async {
            let resp = sent.await.map_err(|_| ())?;
            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            let limited = Limited::new(resp.into_body(), MAX_SHUTDOWN_RESPONSE_BYTES);
            let collected = limited.collect().await.map_err(|_| ())?;
            Ok::<(u16, HeaderMap, Vec<u8>), ()>((status, headers, collected.to_bytes().to_vec()))
        })
        .await
        {
            Ok(Ok(triple)) => triple,
            _ => return BoundShutdownOutcome::Unknown,
        };

        // Step 5: Strict response classification (zero follow-up network requests).
        if !is_json_content_type(&headers) {
            return BoundShutdownOutcome::Unknown;
        }
        match status {
            200 => {
                if let Some(ack) =
                    parse_strict_json_object::<StrictShutdownAck>(&body, MAX_SHUTDOWN_ACK_BYTES)
                    && ack.instance_id == expected_instance
                    && ack.status == "shutting_down"
                {
                    BoundShutdownOutcome::Acknowledged
                } else {
                    BoundShutdownOutcome::Unknown
                }
            }
            401 => {
                if !has_exact_instance_header(&headers, &expected_instance)
                    || !parse_strict_json_object::<StrictErrorEnvelope>(
                        &body,
                        MAX_SHUTDOWN_RESPONSE_BYTES,
                    )
                    .is_some_and(|env| env.code == ErrorCode::Unauthenticated)
                {
                    return BoundShutdownOutcome::Unknown;
                }
                let verify_target = Arc::clone(&self.inner);
                let handle = tokio::task::spawn_blocking(move || {
                    verify_same_instance_still_live_after_401(&verify_target)
                });
                match tokio::time::timeout_at(total_deadline, handle).await {
                    Ok(Ok(Ok(()))) if Instant::now() < total_deadline => {
                        BoundShutdownOutcome::Rejected
                    }
                    _ => BoundShutdownOutcome::Unknown,
                }
            }
            409 => {
                if !parse_strict_json_object::<StrictErrorEnvelope>(
                    &body,
                    MAX_SHUTDOWN_RESPONSE_BYTES,
                )
                .is_some_and(|env| env.code == ErrorCode::Conflict)
                {
                    return BoundShutdownOutcome::Unknown;
                }
                let verify_target = Arc::clone(&self.inner);
                let handle =
                    tokio::task::spawn_blocking(move || verify_target_unchanged(&verify_target));
                match tokio::time::timeout_at(total_deadline, handle).await {
                    Ok(Ok(Ok(()))) if Instant::now() < total_deadline => {
                        BoundShutdownOutcome::Rejected
                    }
                    _ => BoundShutdownOutcome::Unknown,
                }
            }
            // 403 (`stale_management_request`) can indicate `shutdown_token.is_cancelled()`, and
            // 408/429/5xx/other statuses cannot prove shutdown did not execute.
            _ => BoundShutdownOutcome::Unknown,
        }
    }
}

/// Corroborates a 401 with `X-Mnemosyne-Instance: A`: instance A must still hold its data lock,
/// exact loopback `http_addr`, and live publication lock (with non-revoked file credential,
/// allowing `credential_generation >= original.credential_generation` for admin token rotation).
fn verify_same_instance_still_live_after_401(
    target: &OverviewTarget,
) -> Result<(), OverviewFatalReason> {
    if std::env::var_os(ENV_AUTH_TOKEN_VAR).is_some() {
        return Err(OverviewFatalReason::EnvironmentOverride);
    }
    if managed_key(&target.raw_data_dir, true).ok().as_deref() != Some(&target.keys[0])
        || managed_key(&target.raw_runtime_base, true).ok().as_deref() != Some(&target.keys[1])
        || managed_key(&target.raw_workspace_root, true)
            .ok()
            .as_deref()
            != Some(&target.workspace_object_key)
        || managed_key(&target.canonical_workspace_root, true)
            .ok()
            .as_deref()
            != Some(&target.workspace_object_key)
    {
        return Err(OverviewFatalReason::TargetChanged);
    }
    if target_keys(&target.paths).ok().as_ref() != Some(&target.keys) {
        return Err(OverviewFatalReason::TargetChanged);
    }
    if DataDirLock::observe(&target.paths.lock_file).ok() != Some(LockObservation::Busy) {
        return Err(OverviewFatalReason::TargetChanged);
    }
    let current =
        read_endpoint_checked(&target.paths).map_err(|_| OverviewFatalReason::TargetChanged)?;
    if current.instance_id != target.original.instance_id
        || current.data_dir_id != target.original.data_dir_id
        || current.http_addr != target.original.http_addr
        || current.control_path != target.original.control_path
        || current.mcp_path != target.original.mcp_path
        || current.control_protocol_version != target.original.control_protocol_version
        || current.credential_backend != CredentialBackendKind::ProtectedSecretFile
        || current.credential_revoked
        || current.credential_generation < target.original.credential_generation
        || !publication_is_live(&target.paths, &current)
    {
        return Err(OverviewFatalReason::TargetChanged);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, time::Duration};

    use mnemosyne_platform::{
        endpoint::publish_endpoint_atomic, ensure_private_dir, resolve_and_prepare_paths,
    };
    use mnemosyne_protocol::{
        CONTROL_PROTOCOL_VERSION, DAEMON_INSTANCE_HEADER, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH,
        ENDPOINT_SCHEMA_VERSION, EndpointMetadata, ErrorEnvelope,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    use uuid::Uuid;

    use super::*;

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct ParkFixture {
        _scratch: Scratch,
        data: PathBuf,
        runtime: PathBuf,
        workspace: PathBuf,
        paths: ResolvedPaths,
        instance: Uuid,
        listener: TcpListener,
        endpoint: EndpointMetadata,
        publication: Option<fs::File>,
        _lock: DataDirLock,
        token: SecretToken,
    }

    impl ParkFixture {
        async fn new(backend: OverviewBackend) -> Self {
            let scratch =
                Scratch(std::env::temp_dir().join(format!("mnem-park-ctrl-{}", Uuid::new_v4())));
            ensure_private_dir(&scratch.0).unwrap();
            let root = fs::canonicalize(&scratch.0).unwrap();
            let data = root.join("data");
            let runtime = root.join("runtime");
            let workspace = root.join("workspace");
            ensure_private_dir(&data).unwrap();
            ensure_private_dir(&runtime).unwrap();
            fs::create_dir(&workspace).unwrap();

            let paths = resolve_and_prepare_paths(Some(&data), Some(&runtime)).unwrap();
            let instance = Uuid::new_v4();
            let lock = DataDirLock::try_acquire(&paths.lock_file, instance).unwrap();
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();

            let token = if backend == OverviewBackend::File {
                CredentialManager::new(&paths, CredentialPolicy::ProtectedFileOnly)
                    .initialize_or_rotate(true)
                    .unwrap()
                    .0
            } else {
                SecretToken::generate().unwrap()
            };

            let endpoint = EndpointMetadata {
                schema_version: ENDPOINT_SCHEMA_VERSION,
                control_protocol_version: CONTROL_PROTOCOL_VERSION.to_owned(),
                instance_id: instance,
                data_dir_id: paths.data_dir_id.clone(),
                pid: std::process::id(),
                http_addr: listener.local_addr().unwrap(),
                mcp_path: DEFAULT_MCP_PATH.to_owned(),
                control_path: DEFAULT_CONTROL_PATH.to_owned(),
                started_at_unix_ms: 100,
                credential_backend: backend.to_backend_kind(),
                credential_generation: 1,
                credential_revoked: false,
            };
            let publication = publish_endpoint_atomic(&paths, &endpoint).unwrap();
            assert!(publication.is_some());

            Self {
                _scratch: scratch,
                data,
                runtime,
                workspace,
                paths,
                instance,
                listener,
                endpoint,
                publication,
                _lock: lock,
                token,
            }
        }

        fn open(&self, backend: OverviewBackend) -> OverviewControl {
            OverviewControl::open(
                &self.data,
                &self.runtime,
                &self.workspace,
                self.instance,
                backend,
            )
            .unwrap()
        }
    }

    async fn read_request(sock: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        loop {
            buf.push(sock.read_u8().await.unwrap());
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let header_end = pos + 4;
                let headers = std::str::from_utf8(&buf[..header_end]).unwrap().to_owned();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + content_len {
                    buf.push(sock.read_u8().await.unwrap());
                }
                return String::from_utf8(buf).unwrap();
            }
        }
    }

    async fn write_reply(sock: TcpStream, status: u16, headers: &str, body: &[u8]) {
        write_reply_ct(sock, status, headers, "application/json", body).await;
    }

    async fn write_reply_ct(
        mut sock: TcpStream,
        status: u16,
        headers: &str,
        content_type: &str,
        body: &[u8],
    ) {
        let head = format!(
            "HTTP/1.1 {status} Test\r\n{headers}Content-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(head.as_bytes()).await.unwrap();
        sock.write_all(body).await.unwrap();
    }

    #[tokio::test]
    async fn rejects_os_keyring_before_credential_load_or_connect() {
        let f = ParkFixture::new(OverviewBackend::OsKeyring).await;
        let ctrl = f.open(OverviewBackend::OsKeyring);
        assert_eq!(
            BoundShutdown::from_overview(ctrl).err(),
            Some(OverviewFatalReason::Unsupported)
        );
    }

    #[tokio::test]
    async fn pre_dispatch_cancel_and_expired_deadline_send_zero_requests() {
        let f = ParkFixture::new(OverviewBackend::File).await;
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        let cancelled = Arc::new(AtomicBool::new(true));
        let dispatched = Arc::new(AtomicBool::new(false));
        let dl = Instant::now() + Duration::from_secs(5);
        let out = bound
            .shutdown_once(|| Ok(()), cancelled, Arc::clone(&dispatched), dl, dl)
            .await;
        assert_eq!(
            out,
            BoundShutdownOutcome::NotSent(OverviewFatalReason::Interrupted)
        );
        assert!(!dispatched.load(Ordering::Acquire));
        assert_eq!(target.loads.load(Ordering::Relaxed), 0);
        assert_eq!(target.connects.load(Ordering::Relaxed), 0);

        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        let dispatched = Arc::new(AtomicBool::new(false));
        let now = Instant::now();
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::clone(&dispatched),
                now,
                now,
            )
            .await;
        assert_eq!(
            out,
            BoundShutdownOutcome::NotSent(OverviewFatalReason::Timeout)
        );
        assert!(!dispatched.load(Ordering::Acquire));
        assert_eq!(target.loads.load(Ordering::Relaxed), 0);
        assert_eq!(target.connects.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn slow_handshake_past_deadline_or_cancel_never_sends_and_reports_not_sent() {
        let mut f = ParkFixture::new(OverviewBackend::File).await;

        // 1. Handshake completes AFTER dispatch_deadline -> final gate aborts with 0 bytes sent
        //    and returns NotSent(Timeout) (NEVER Unknown!).
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        let dispatched = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let entered_hook = Arc::clone(&entered);
        let dispatch_dl = Instant::now() + Duration::from_millis(500);
        let total_dl = Instant::now() + Duration::from_secs(5);
        let server = tokio::spawn(async move {
            let (mut sock, _) = tokio::time::timeout(Duration::from_secs(3), f.listener.accept())
                .await
                .expect("accept should not hang")
                .unwrap();
            let mut buf = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(3), sock.read_to_end(&mut buf))
                .await
                .expect("read_to_end should see EOF");
            (f.listener, buf)
        });
        let out = bound
            .shutdown_once_inner(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::clone(&dispatched),
                dispatch_dl,
                total_dl,
                |paths, policy, kind| CredentialManager::new(paths, policy).load(Some(kind)),
                async move {
                    entered_hook.store(true, Ordering::Release);
                    tokio::time::sleep_until(dispatch_dl + Duration::from_millis(20)).await;
                },
            )
            .await;
        let (listener, received) = server.await.unwrap();
        f.listener = listener;
        assert!(entered.load(Ordering::Acquire));
        assert_eq!(
            out,
            BoundShutdownOutcome::NotSent(OverviewFatalReason::Timeout)
        );
        assert!(!dispatched.load(Ordering::Acquire));
        assert_eq!(target.connects.load(Ordering::Relaxed), 0);
        assert!(
            received.is_empty(),
            "zero request bytes may be transmitted after dispatch_deadline"
        );

        // 2. Cancellation arrives during slow handshake -> final gate aborts with 0 bytes sent
        //    and returns NotSent(Interrupted) (NEVER Unknown!).
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancelled);
        let dispatched = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let entered_hook = Arc::clone(&entered);
        let dl = Instant::now() + Duration::from_secs(5);
        let server = tokio::spawn(async move {
            let (mut sock, _) = tokio::time::timeout(Duration::from_secs(3), f.listener.accept())
                .await
                .expect("accept should not hang")
                .unwrap();
            let mut buf = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(3), sock.read_to_end(&mut buf))
                .await
                .expect("read_to_end should see EOF");
            (f.listener, buf)
        });
        let out = bound
            .shutdown_once_inner(
                || Ok(()),
                cancelled,
                Arc::clone(&dispatched),
                dl,
                dl,
                |paths, policy, kind| CredentialManager::new(paths, policy).load(Some(kind)),
                async move {
                    entered_hook.store(true, Ordering::Release);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    cancel_trigger.store(true, Ordering::Release);
                },
            )
            .await;
        let (listener, received) = server.await.unwrap();
        f.listener = listener;
        assert!(entered.load(Ordering::Acquire));
        assert_eq!(
            out,
            BoundShutdownOutcome::NotSent(OverviewFatalReason::Interrupted)
        );
        assert!(!dispatched.load(Ordering::Acquire));
        assert_eq!(target.connects.load(Ordering::Relaxed), 0);
        assert!(
            received.is_empty(),
            "zero request bytes may be transmitted after pre-send cancel"
        );
    }

    #[tokio::test]
    async fn publication_drop_before_dispatch_aborts_with_zero_connects() {
        let mut f = ParkFixture::new(OverviewBackend::File).await;
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        f.publication.take();
        let dispatched = Arc::new(AtomicBool::new(false));
        let dl = Instant::now() + Duration::from_secs(5);
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::clone(&dispatched),
                dl,
                dl,
            )
            .await;
        assert_eq!(
            out,
            BoundShutdownOutcome::NotSent(OverviewFatalReason::TargetChanged)
        );
        assert!(!dispatched.load(Ordering::Acquire));
        assert_eq!(target.loads.load(Ordering::Relaxed), 0);
        assert_eq!(target.connects.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn malformed_200_ack_variants_never_confirm_shutdown() {
        let mut f = ParkFixture::new(OverviewBackend::File).await;
        let id = f.instance.to_string();
        let upper_id = id.to_ascii_uppercase();
        let bad_cases: Vec<(&str, String)> = vec![
            // JSON array form would deserialize into a struct without object-start check!
            ("application/json", format!(r#"["{id}","shutting_down"]"#)),
            // Non-canonical uppercase UUID
            (
                "application/json",
                format!(r#"{{"instance_id":"{upper_id}","status":"shutting_down"}}"#),
            ),
            // Duplicate key
            (
                "application/json",
                format!(
                    r#"{{"instance_id":"{id}","status":"shutting_down","status":"shutting_down"}}"#
                ),
            ),
            // Unknown field
            (
                "application/json",
                format!(r#"{{"instance_id":"{id}","status":"shutting_down","extra":1}}"#),
            ),
            // Trailing JSON garbage
            (
                "application/json",
                format!(r#"{{"instance_id":"{id}","status":"shutting_down"}}{{}}"#),
            ),
            // Wrong status
            (
                "application/json",
                format!(r#"{{"instance_id":"{id}","status":"ok"}}"#),
            ),
            // Wrong content-type
            (
                "text/plain",
                format!(r#"{{"instance_id":"{id}","status":"shutting_down"}}"#),
            ),
        ];

        for (ct, body) in bad_cases {
            let ctrl = f.open(OverviewBackend::File);
            let bound = BoundShutdown::from_overview(ctrl).unwrap();
            let dispatched = Arc::new(AtomicBool::new(false));
            let ct = ct.to_owned();
            let body_bytes = body.clone().into_bytes();
            let server = tokio::spawn(async move {
                let (mut sock, _) = f.listener.accept().await.unwrap();
                let _ = read_request(&mut sock).await;
                write_reply_ct(sock, 200, "", &ct, &body_bytes).await;
                f.listener
            });
            let dl = Instant::now() + Duration::from_secs(5);
            let out = bound
                .shutdown_once(
                    || Ok(()),
                    Arc::new(AtomicBool::new(false)),
                    Arc::clone(&dispatched),
                    dl,
                    dl,
                )
                .await;
            f.listener = server.await.unwrap();
            assert!(dispatched.load(Ordering::Acquire));
            assert_eq!(
                out,
                BoundShutdownOutcome::Unknown,
                "malformed 200 ACK must be Unknown: {body}"
            );
        }
    }

    #[tokio::test]
    async fn controlled_401_409_403_and_lost_ack_classify_strictly_with_zero_retry() {
        let mut f = ParkFixture::new(OverviewBackend::File).await;

        // 1. Controlled 401 with matching X-Mnemosyne-Instance and live publication (even after rotation) -> Rejected, 1 connect.
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        let instance = f.instance;
        let paths = f.paths.clone();
        let mut rotated_ep = f.endpoint.clone();
        rotated_ep.credential_generation = 2;
        let server = tokio::spawn(async move {
            let (mut sock, _) = f.listener.accept().await.unwrap();
            let req = read_request(&mut sock).await;
            assert!(req.starts_with("POST /control/v1/shutdown HTTP/1.1"));
            assert!(req.contains(&format!("{DAEMON_INSTANCE_HEADER}: {instance}")));
            let new_pub = publish_endpoint_atomic(&paths, &rotated_ep).unwrap();
            let body = serde_json::to_vec(&ErrorEnvelope {
                code: ErrorCode::Unauthenticated,
                message: "rotated".into(),
            })
            .unwrap();
            write_reply(
                sock,
                401,
                &format!("{DAEMON_INSTANCE_HEADER}: {instance}\r\n"),
                &body,
            )
            .await;
            (f.listener, new_pub)
        });
        let dl = Instant::now() + Duration::from_secs(5);
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                dl,
                dl,
            )
            .await;
        let (listener, new_pub) = server.await.unwrap();
        f.listener = listener;
        f.publication = new_pub;
        f.endpoint.credential_generation = 2;
        assert_eq!(out, BoundShutdownOutcome::Rejected);
        assert_eq!(target.loads.load(Ordering::Relaxed), 1);
        assert_eq!(target.connects.load(Ordering::Relaxed), 1);

        // 2. Unbound 401 (missing instance header) -> Unknown, 0 retries.
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        let server = tokio::spawn(async move {
            let (mut sock, _) = f.listener.accept().await.unwrap();
            let _ = read_request(&mut sock).await;
            let body = serde_json::to_vec(&ErrorEnvelope {
                code: ErrorCode::Unauthenticated,
                message: "untrusted".into(),
            })
            .unwrap();
            write_reply(sock, 401, "", &body).await;
            f.listener
        });
        let dl = Instant::now() + Duration::from_secs(5);
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                dl,
                dl,
            )
            .await;
        f.listener = server.await.unwrap();
        assert_eq!(out, BoundShutdownOutcome::Unknown);
        assert_eq!(target.connects.load(Ordering::Relaxed), 1);

        // 3. Controlled 409 Conflict with exact unchanged publication -> Rejected.
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = f.listener.accept().await.unwrap();
            let _ = read_request(&mut sock).await;
            let body = serde_json::to_vec(&ErrorEnvelope {
                code: ErrorCode::Conflict,
                message: "busy".into(),
            })
            .unwrap();
            write_reply(sock, 409, "", &body).await;
            f.listener
        });
        let dl = Instant::now() + Duration::from_secs(5);
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                dl,
                dl,
            )
            .await;
        f.listener = server.await.unwrap();
        assert_eq!(out, BoundShutdownOutcome::Rejected);

        // 4. 403 Forbidden (could mean daemon already stopping) -> Unknown.
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = f.listener.accept().await.unwrap();
            let _ = read_request(&mut sock).await;
            let body = serde_json::to_vec(&ErrorEnvelope {
                code: ErrorCode::Forbidden,
                message: "stopping".into(),
            })
            .unwrap();
            write_reply(sock, 403, "", &body).await;
            f.listener
        });
        let dl = Instant::now() + Duration::from_secs(5);
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                dl,
                dl,
            )
            .await;
        f.listener = server.await.unwrap();
        assert_eq!(out, BoundShutdownOutcome::Unknown);

        // 5. Connection closed after send (lost ACK) -> Unknown.
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = f.listener.accept().await.unwrap();
            let _ = read_request(&mut sock).await;
            drop(sock);
            f.listener
        });
        let dl = Instant::now() + Duration::from_secs(5);
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                dl,
                dl,
            )
            .await;
        f.listener = server.await.unwrap();
        assert_eq!(out, BoundShutdownOutcome::Unknown);

        // 6. Strict 200 ACK with canonical lowercase UUID -> Acknowledged.
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = f.listener.accept().await.unwrap();
            let _ = read_request(&mut sock).await;
            let body = serde_json::json!({
                "instance_id": instance,
                "status": "shutting_down"
            })
            .to_string();
            write_reply(sock, 200, "", body.as_bytes()).await;
            f.listener
        });
        let dl = Instant::now() + Duration::from_secs(5);
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                dl,
                dl,
            )
            .await;
        let _ = server.await.unwrap();
        assert_eq!(out, BoundShutdownOutcome::Acknowledged);
        let _ = &f.token;
    }
}
