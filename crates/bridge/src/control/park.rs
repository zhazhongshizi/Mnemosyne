//! Strictly-bound single-shot administrator shutdown for `daily park --confirm`.
//!
//! Consumes a verified file-backed `OverviewControl` without adding write capability to
//! `OverviewControl`. Performs zero rediscovery, zero 401 token-reload retries, zero legacy
//! fallback, and zero follow-up management requests after dispatch.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use bytes::Bytes;
use http::Method;
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, DataDirLock, ENV_AUTH_TOKEN_VAR, PlatformError,
    ResolvedPaths, SecretToken, endpoint::publication_is_live, lock::LockObservation,
    read_endpoint_checked, workspace::managed_key,
};
use mnemosyne_protocol::{
    CredentialBackendKind, ErrorCode, ErrorEnvelope,
    overview::{OverviewBackend, OverviewFatalReason},
};
use serde::Deserialize;
use tokio::time::Instant;
use uuid::Uuid;

use super::{
    overview::{
        MAX_CONNECT_TIMEOUT, OverviewControl, OverviewTarget, remaining_budget,
        verify_target_unchanged,
    },
    targeted::target_keys,
};
use crate::http_client::{LoopbackRequest, UpstreamCallError, send_bound_loopback_http_once};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundShutdownOutcome {
    /// Confirmed 200 OK with strict `ControlAckResponse { instance_id == A, status == "shutting_down" }`.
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
    instance_id: Uuid,
    status: String,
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
    /// `pre_dispatch_check` runs both before and after loading the administrator credential so
    /// caller-side locks, profile pins, database identity, config snapshot, and cancellation are
    /// re-verified immediately prior to TCP connect.
    pub async fn shutdown_once<P>(
        self,
        pre_dispatch_check: P,
        cancelled: Arc<AtomicBool>,
        deadline: Instant,
    ) -> BoundShutdownOutcome
    where
        P: Fn() -> Result<(), OverviewFatalReason> + Send + Sync + 'static,
    {
        self.shutdown_once_with_loader(
            pre_dispatch_check,
            cancelled,
            deadline,
            |paths, policy, expected_kind| {
                CredentialManager::new(paths, policy).load(Some(expected_kind))
            },
        )
        .await
    }

    async fn shutdown_once_with_loader<P, F>(
        self,
        pre_dispatch_check: P,
        cancelled: Arc<AtomicBool>,
        deadline: Instant,
        loader: F,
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
    {
        if cancelled.load(Ordering::Acquire) {
            return BoundShutdownOutcome::NotSent(OverviewFatalReason::Interrupted);
        }
        if let Err(reason) = remaining_budget(deadline) {
            return BoundShutdownOutcome::NotSent(reason);
        }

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

        let token = match tokio::time::timeout_at(deadline, load_handle).await {
            Ok(Ok(Ok(token))) => token,
            Ok(Ok(Err(reason))) => return BoundShutdownOutcome::NotSent(reason),
            Ok(Err(_)) => {
                return BoundShutdownOutcome::NotSent(OverviewFatalReason::RuntimeUnavailable);
            }
            Err(_) => return BoundShutdownOutcome::NotSent(OverviewFatalReason::Timeout),
        };

        // Final gate immediately before opening the loopback socket.
        if cancelled.load(Ordering::Acquire) {
            return BoundShutdownOutcome::NotSent(OverviewFatalReason::Interrupted);
        }
        let rem = match remaining_budget(deadline) {
            Ok(rem) => rem,
            Err(reason) => return BoundShutdownOutcome::NotSent(reason),
        };

        let shutdown_path = format!("{}/shutdown", self.inner.original.control_path);
        #[cfg(test)]
        self.inner.connects.fetch_add(1, Ordering::Relaxed);

        let call = send_bound_loopback_http_once(
            LoopbackRequest {
                addr: self.inner.original.http_addr,
                method: Method::POST,
                path: &shutdown_path,
                token: &token,
                mcp_protocol_version: None,
                body: Some(Bytes::from_static(b"{}")),
                connect_timeout: rem.min(MAX_CONNECT_TIMEOUT),
                request_timeout: rem,
            },
            Some(self.inner.original.instance_id),
        );

        let resp = match tokio::time::timeout_at(deadline, call).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(UpstreamCallError::PreConnect(msg))) => {
                let reason = if Instant::now() >= deadline || msg.contains("timed out") {
                    OverviewFatalReason::Timeout
                } else {
                    OverviewFatalReason::Unreachable
                };
                return BoundShutdownOutcome::NotSent(reason);
            }
            Ok(Err(UpstreamCallError::PostSend(_))) | Err(_) => {
                return BoundShutdownOutcome::Unknown;
            }
        };

        // Zero follow-up network requests after dispatch. Only strict ACK or locally corroborated
        // pre-execution rejection can exit Unknown.
        match resp.status {
            200 => {
                if let Ok(ack) = serde_json::from_slice::<StrictShutdownAck>(&resp.body)
                    && ack.instance_id == self.inner.original.instance_id
                    && ack.status == "shutting_down"
                {
                    BoundShutdownOutcome::Acknowledged
                } else {
                    BoundShutdownOutcome::Unknown
                }
            }
            401 => {
                if !resp.authentication_rejected
                    || !serde_json::from_slice::<ErrorEnvelope>(&resp.body)
                        .is_ok_and(|env| env.code == ErrorCode::Unauthenticated)
                {
                    return BoundShutdownOutcome::Unknown;
                }
                let verify_target = Arc::clone(&self.inner);
                let handle = tokio::task::spawn_blocking(move || {
                    verify_same_instance_still_live_after_401(&verify_target)
                });
                match tokio::time::timeout_at(deadline, handle).await {
                    Ok(Ok(Ok(()))) if Instant::now() < deadline => BoundShutdownOutcome::Rejected,
                    _ => BoundShutdownOutcome::Unknown,
                }
            }
            409 => {
                if !serde_json::from_slice::<ErrorEnvelope>(&resp.body)
                    .is_ok_and(|env| env.code == ErrorCode::Conflict)
                {
                    return BoundShutdownOutcome::Unknown;
                }
                let verify_target = Arc::clone(&self.inner);
                let handle =
                    tokio::task::spawn_blocking(move || verify_target_unchanged(&verify_target));
                match tokio::time::timeout_at(deadline, handle).await {
                    Ok(Ok(Ok(()))) if Instant::now() < deadline => BoundShutdownOutcome::Rejected,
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
        ENDPOINT_SCHEMA_VERSION, EndpointMetadata,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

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

    async fn write_reply(mut sock: TcpStream, status: u16, headers: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status} Test\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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
        let out = bound
            .shutdown_once(
                || Ok(()),
                cancelled,
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        assert_eq!(
            out,
            BoundShutdownOutcome::NotSent(OverviewFatalReason::Interrupted)
        );
        assert_eq!(target.loads.load(Ordering::Relaxed), 0);
        assert_eq!(target.connects.load(Ordering::Relaxed), 0);

        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        let out = bound
            .shutdown_once(|| Ok(()), Arc::new(AtomicBool::new(false)), Instant::now())
            .await;
        assert_eq!(
            out,
            BoundShutdownOutcome::NotSent(OverviewFatalReason::Timeout)
        );
        assert_eq!(target.loads.load(Ordering::Relaxed), 0);
        assert_eq!(target.connects.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn publication_drop_before_dispatch_aborts_with_zero_connects() {
        let mut f = ParkFixture::new(OverviewBackend::File).await;
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let target = Arc::clone(&bound.inner);
        f.publication.take();
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        assert_eq!(
            out,
            BoundShutdownOutcome::NotSent(OverviewFatalReason::TargetChanged)
        );
        assert_eq!(target.loads.load(Ordering::Relaxed), 0);
        assert_eq!(target.connects.load(Ordering::Relaxed), 0);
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
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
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
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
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
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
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
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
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
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        f.listener = server.await.unwrap();
        assert_eq!(out, BoundShutdownOutcome::Unknown);

        // 6. Strict 200 ACK with matching instance -> Acknowledged; wrong status/extra field -> Unknown.
        let ctrl = f.open(OverviewBackend::File);
        let bound = BoundShutdown::from_overview(ctrl).unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = f.listener.accept().await.unwrap();
            let _ = read_request(&mut sock).await;
            let body = serde_json::json!({
                "instance_id": instance,
                "status": "shutting_down",
                "extra": 1
            })
            .to_string();
            write_reply(sock, 200, "", body.as_bytes()).await;
            f.listener
        });
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        f.listener = server.await.unwrap();
        assert_eq!(out, BoundShutdownOutcome::Unknown);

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
        let out = bound
            .shutdown_once(
                || Ok(()),
                Arc::new(AtomicBool::new(false)),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        let _ = server.await.unwrap();
        assert_eq!(out, BoundShutdownOutcome::Acknowledged);
        let _ = &f.token;
    }
}
