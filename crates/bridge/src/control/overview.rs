use std::{
    fs,
    io::ErrorKind,
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use http::Method;
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, DataDirLock, ENV_AUTH_TOKEN_VAR, PlatformError,
    ResolvedPaths, SecretToken,
    endpoint::publication_is_live,
    lock::LockObservation,
    paths::{existing_explicit_paths, observation_paths},
    read_endpoint_checked, verify_private_dir,
    workspace::{CanonicalWorkspace, canonical_workspace, managed_key, validate_local_path},
};
use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, CredentialBackendKind, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH,
    EndpointMetadata, ErrorCode, ErrorEnvelope, PREVIOUS_CONTROL_PROTOCOL_VERSION, ProtocolError,
    daily_reader::{
        DAILY_READER_VERSION, DailyReaderFacts, DailyReaderRequest, DailyReaderResponse,
        MAX_DAILY_READER_REQUEST_BYTES,
    },
    identity::WorkspaceLocation,
    overview::{
        MAX_OVERVIEW_PATH_BYTES, MAX_OVERVIEW_REQUEST_BYTES, OVERVIEW_LEGACY_SCHEMA_VERSION,
        OVERVIEW_SCHEMA_VERSION, OVERVIEW_VERSION, OverviewBackend, OverviewFatalReason,
        OverviewInstanceMatch, OverviewRequest, OverviewResponse, OverviewServerSection,
        OverviewStorageSection, OverviewStorageState,
    },
};
use tokio::time::Instant;
use uuid::Uuid;

use super::targeted::{target_keys, verify_live_publication};
use crate::http_client::{
    LoopbackHttpResponse, LoopbackRequest, UpstreamCallError, send_checked_loopback_http_once,
};

pub(super) const MAX_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

struct OverviewHopParams {
    request_id: Uuid,
    project_id: Uuid,
    workspace_id: Uuid,
    principal_id: Uuid,
    workspace_proof: String,
}

use mnemosyne_platform::endpoint::PublicationPin;
pub(super) struct OverviewTarget {
    pin: Option<PublicationPin>,
    pub(super) raw_data_dir: PathBuf,
    pub(super) raw_runtime_base: PathBuf,
    pub(super) raw_workspace_root: PathBuf,
    pub(super) canonical_workspace_root: PathBuf,
    pub(super) paths: ResolvedPaths,
    pub(super) backend: OverviewBackend,
    pub(super) policy: CredentialPolicy,
    pub(super) original: EndpointMetadata,
    pub(super) keys: [String; 4],
    pub(super) workspace_canonical_path: String,
    pub(super) workspace_object_key: String,
    #[cfg(test)]
    pub(super) loads: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(super) connects: std::sync::atomic::AtomicUsize,
}

/// Dedicated read-only targeted transport for `mnemosyne [--json] overview --stdin`.
/// Exposes only `overview`; provides no mutating control actions and no conversion to `TargetedControl`.
pub struct OverviewControl {
    inner: Arc<OverviewTarget>,
}

fn verify_local_workspace_dir(path: &Path) -> Result<CanonicalWorkspace, OverviewFatalReason> {
    let text = path.to_str().ok_or(OverviewFatalReason::UnsafeTarget)?;
    if text.is_empty()
        || text.len() > MAX_OVERVIEW_PATH_BYTES
        || text.chars().any(char::is_control)
        || validate_local_path(path).is_err()
    {
        return Err(OverviewFatalReason::UnsafeTarget);
    }
    let info = canonical_workspace(&WorkspaceLocation {
        path: text.to_owned(),
        wsl: None,
    })
    .map_err(|_| OverviewFatalReason::UnsafeTarget)?;
    let input_key = managed_key(path, true).map_err(|_| OverviewFatalReason::UnsafeTarget)?;
    if input_key != info.object_key {
        return Err(OverviewFatalReason::UnsafeTarget);
    }
    Ok(info)
}

fn verify_private_non_git_root(path: &Path) -> Result<(PathBuf, String), OverviewFatalReason> {
    let info = verify_local_workspace_dir(path)?;
    let canonical = PathBuf::from(&info.path);
    verify_private_dir(&canonical).map_err(|_| OverviewFatalReason::UnsafeTarget)?;
    for ancestor in canonical.ancestors() {
        let git_entry = ancestor.join(".git");
        let missing = matches!(
            fs::symlink_metadata(&git_entry),
            Err(err) if err.kind() == ErrorKind::NotFound
        );
        if !missing {
            return Err(OverviewFatalReason::UnsafeTarget);
        }
    }
    Ok((canonical, info.object_key))
}

pub(super) fn remaining_budget(deadline: Instant) -> Result<Duration, OverviewFatalReason> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(OverviewFatalReason::Timeout)
}

pub(super) fn map_upstream_error(err: UpstreamCallError, deadline: Instant) -> OverviewFatalReason {
    if Instant::now() >= deadline {
        return OverviewFatalReason::Timeout;
    }
    match err {
        UpstreamCallError::PreConnect(msg) => {
            if msg.contains("timed out") {
                OverviewFatalReason::Timeout
            } else {
                OverviewFatalReason::Unreachable
            }
        }
        UpstreamCallError::PostSend(msg) => {
            if msg.contains("timed out") {
                OverviewFatalReason::Timeout
            } else {
                OverviewFatalReason::InvalidResponse
            }
        }
    }
}

pub(super) fn map_error_status(
    resp: &LoopbackHttpResponse,
    allow_unsupported_400: bool,
) -> OverviewFatalReason {
    match resp.status {
        401 => OverviewFatalReason::AuthenticationFailed,
        403 => OverviewFatalReason::Forbidden,
        408 => OverviewFatalReason::Timeout,
        409 => OverviewFatalReason::Conflict,
        429 => OverviewFatalReason::Busy,
        500 => OverviewFatalReason::StorageUnavailable,
        400 | 501 if allow_unsupported_400 => {
            if serde_json::from_slice::<ErrorEnvelope>(&resp.body)
                .is_ok_and(|env| env.code == ErrorCode::Unsupported)
            {
                OverviewFatalReason::Unsupported
            } else {
                OverviewFatalReason::InvalidResponse
            }
        }
        _ => OverviewFatalReason::InvalidResponse,
    }
}

impl OverviewControl {
    /// Pins `[D, R_base, R_instance, daemon.lock]`, `Root`, and the exact live endpoint publication.
    /// Fails closed before any credential load if any directory, lock, or publication check fails.
    pub fn open(
        data_dir: &Path,
        runtime_base: &Path,
        workspace_root: &Path,
        expected_instance: Uuid,
        backend: OverviewBackend,
    ) -> Result<Self, OverviewFatalReason> {
        Self::open_inner(
            data_dir,
            runtime_base,
            workspace_root,
            expected_instance,
            backend,
            false,
        )
    }

    fn open_inner(
        data_dir: &Path,
        runtime_base: &Path,
        workspace_root: &Path,
        expected_instance: Uuid,
        backend: OverviewBackend,
        binding: bool,
    ) -> Result<Self, OverviewFatalReason> {
        if expected_instance.is_nil() {
            return Err(OverviewFatalReason::UnsafeTarget);
        }
        if std::env::var_os(ENV_AUTH_TOKEN_VAR).is_some() {
            return Err(OverviewFatalReason::EnvironmentOverride);
        }

        let ws = verify_local_workspace_dir(workspace_root)?;
        let canonical_ws_root = PathBuf::from(&ws.path);
        let (canonical_data, data_key) = verify_private_non_git_root(data_dir)?;
        let (canonical_runtime_base, runtime_base_key) = verify_private_non_git_root(runtime_base)?;

        if canonical_ws_root.starts_with(&canonical_data)
            || canonical_ws_root.starts_with(&canonical_runtime_base)
            || canonical_data.starts_with(&canonical_ws_root)
            || canonical_runtime_base.starts_with(&canonical_ws_root)
            || ws.object_key == data_key
            || ws.object_key == runtime_base_key
            || canonical_data == canonical_runtime_base
            || canonical_data.starts_with(&canonical_runtime_base)
            || data_key == runtime_base_key
        {
            return Err(OverviewFatalReason::UnsafeTarget);
        }

        let observed = observation_paths(&canonical_data, &canonical_runtime_base)
            .map_err(|_| OverviewFatalReason::UnsafeTarget)?;
        let lock_obs = DataDirLock::observe(&observed.lock_file)
            .map_err(|_| OverviewFatalReason::UnsafeTarget)?;

        if matches!(
            fs::symlink_metadata(&observed.runtime_dir),
            Err(err) if err.kind() == ErrorKind::NotFound
        ) {
            return Err(OverviewFatalReason::PublicationUnverified);
        }
        let paths = existing_explicit_paths(&canonical_data, &canonical_runtime_base)
            .map_err(|_| OverviewFatalReason::UnsafeTarget)?;

        let ep = match read_endpoint_checked(&paths) {
            Ok(ep) => ep,
            Err(PlatformError::EndpointNotFound(_)) => {
                return Err(OverviewFatalReason::PublicationUnverified);
            }
            Err(PlatformError::Protocol(
                ProtocolError::IncompatibleEndpointSchema { .. }
                | ProtocolError::IncompatibleMajorVersion { .. },
            )) => {
                return Err(OverviewFatalReason::Unsupported);
            }
            Err(_) => return Err(OverviewFatalReason::UnsafeTarget),
        };

        if ep.control_path != DEFAULT_CONTROL_PATH
            || ep.mcp_path != DEFAULT_MCP_PATH
            || ep.credential_generation == 0
        {
            return Err(OverviewFatalReason::UnsafeTarget);
        }
        if (ep.control_protocol_version != CONTROL_PROTOCOL_VERSION
            && ep.control_protocol_version != PREVIOUS_CONTROL_PROTOCOL_VERSION)
            || ep.credential_backend == CredentialBackendKind::EnvOverride
        {
            return Err(OverviewFatalReason::Unsupported);
        }
        if lock_obs != LockObservation::Busy {
            return Err(OverviewFatalReason::PublicationUnverified);
        }

        let expected_backend_kind = backend.to_backend_kind();
        if ep.credential_revoked {
            if ep.instance_id == expected_instance && ep.credential_backend == expected_backend_kind
            {
                return Err(OverviewFatalReason::CredentialUnavailable);
            }
            return Err(OverviewFatalReason::PublicationUnverified);
        }

        if !publication_is_live(&paths, &ep) {
            return Err(OverviewFatalReason::PublicationUnverified);
        }
        let mismatch =
            ep.instance_id != expected_instance || ep.credential_backend != expected_backend_kind;
        if mismatch && !binding {
            return Err(OverviewFatalReason::TargetChanged);
        }
        let keys = target_keys(&paths).map_err(|_| OverviewFatalReason::UnsafeTarget)?;
        if keys[0] != data_key || keys[1] != runtime_base_key {
            return Err(if binding {
                OverviewFatalReason::PublicationUnverified
            } else {
                OverviewFatalReason::TargetChanged
            });
        }
        verify_live_publication(&paths, &keys, &ep)
            .map_err(|_| OverviewFatalReason::PublicationUnverified)?;

        let policy = match backend {
            OverviewBackend::File => CredentialPolicy::ProtectedFileOnly,
            OverviewBackend::OsKeyring => CredentialPolicy::OsKeyringOnly,
        };

        let control = Self {
            inner: Arc::new(OverviewTarget {
                pin: None,
                raw_data_dir: data_dir.to_path_buf(),
                raw_runtime_base: runtime_base.to_path_buf(),
                raw_workspace_root: workspace_root.to_path_buf(),
                canonical_workspace_root: canonical_ws_root,
                paths,
                backend,
                policy,
                original: ep,
                keys,
                workspace_canonical_path: ws.path,
                workspace_object_key: ws.object_key,
                #[cfg(test)]
                loads: Default::default(),
                #[cfg(test)]
                connects: Default::default(),
            }),
        };
        if mismatch {
            // Only a stable, independently verified publication mismatch
            // can be classified as a binding conflict before credential load.
            control
                .verify_unchanged()
                .map_err(|_| OverviewFatalReason::PublicationUnverified)?;
            return Err(OverviewFatalReason::TargetChanged);
        }
        Ok(control)
    }

    /// Runs `OverviewControl::open` in an isolated blocking task bounded by `deadline`.
    pub async fn open_before(
        data_dir: PathBuf,
        runtime_base: PathBuf,
        workspace_root: PathBuf,
        expected_instance: Uuid,
        backend: OverviewBackend,
        deadline: Instant,
    ) -> Result<Self, OverviewFatalReason> {
        Self::open_before_inner(
            [data_dir, runtime_base, workspace_root],
            expected_instance,
            backend,
            deadline,
            false,
        )
        .await
    }

    /// Same opening pipeline, but distinguishes a stable pre-load binding
    /// conflict from an object changing during verification. No extra request.
    pub async fn open_binding_before(
        query: &mnemosyne_protocol::overview::OverviewStdinInput,
        expected: Option<[&str; 5]>,
        deadline: Instant,
    ) -> Result<Self, OverviewFatalReason> {
        let control = Self::open_before_inner(
            [
                (&query.data_dir).into(),
                (&query.runtime_dir).into(),
                (&query.workspace_root).into(),
            ],
            query.expected_instance,
            query.backend,
            deadline,
            true,
        )
        .await?;
        control.check_binding(expected, deadline).await?;
        Ok(control)
    }

    async fn check_binding(
        &self,
        expected: Option<[&str; 5]>,
        deadline: Instant,
    ) -> Result<(), OverviewFatalReason> {
        self.verify_unchanged_before(deadline)
            .await
            .map_err(|_| OverviewFatalReason::PublicationUnverified)?;
        remaining_budget(deadline)?;
        if expected.is_some_and(|keys| keys != self.pinned_objects()) {
            return Err(OverviewFatalReason::TargetChanged);
        }
        Ok(())
    }

    async fn open_before_inner(
        [data_dir, runtime_base, workspace_root]: [PathBuf; 3],
        expected_instance: Uuid,
        backend: OverviewBackend,
        deadline: Instant,
        binding: bool,
    ) -> Result<Self, OverviewFatalReason> {
        let _ = remaining_budget(deadline)?;
        let handle = tokio::task::spawn_blocking(move || {
            Self::open_inner(
                &data_dir,
                &runtime_base,
                &workspace_root,
                expected_instance,
                backend,
                binding,
            )
        });
        match tokio::time::timeout_at(deadline, handle).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(OverviewFatalReason::RuntimeUnavailable),
            Err(_) => Err(OverviewFatalReason::Timeout),
        }
    }

    /// Local comparison only. Never include these identities in an operator report.
    pub fn bind_publication(&mut self, pin: PublicationPin) -> Result<(), OverviewFatalReason> {
        let target = Arc::get_mut(&mut self.inner).ok_or(OverviewFatalReason::TargetChanged)?;
        if target.pin.is_some() {
            return Err(OverviewFatalReason::TargetChanged);
        }
        target.pin = Some(pin);
        self.verify_unchanged()
    }

    fn publication_current(&self, deadline: Instant) -> bool {
        self.inner.publication_current(deadline)
    }

    pub fn control_protocol_version(&self) -> &str {
        &self.inner.original.control_protocol_version
    }

    pub(super) fn share_target(&self) -> Arc<OverviewTarget> {
        Arc::clone(&self.inner)
    }

    /// Queries the versioned `daily-reader/v1` admin projection (`GET /control/v1/status`
    /// followed by `POST /control/v1/daily-reader`). Returns `Unsupported` on 1.4/v13 daemons.
    #[allow(clippy::too_many_arguments)]
    pub async fn daily_reader(
        &self,
        request_id: Uuid,
        project_id: Uuid,
        workspace_id: Uuid,
        principal_id: Uuid,
        credential_id: Uuid,
        workspace_proof: String,
        delivery_binding: String,
        deadline: Instant,
    ) -> Result<DailyReaderFacts, OverviewFatalReason> {
        if self.inner.original.control_protocol_version != CONTROL_PROTOCOL_VERSION {
            return Err(OverviewFatalReason::Unsupported);
        }
        let _ = remaining_budget(deadline)?;
        let load_target = Arc::clone(&self.inner);
        let load_handle = tokio::task::spawn_blocking(move || {
            verify_target_unchanged(&load_target)?;
            let expected_kind = load_target.original.credential_backend;
            let (token, actual_kind) =
                CredentialManager::new(&load_target.paths, load_target.policy)
                    .load(Some(expected_kind))
                    .map_err(|_| OverviewFatalReason::CredentialUnavailable)?;
            if actual_kind != expected_kind {
                return Err(OverviewFatalReason::CredentialUnavailable);
            }
            verify_target_unchanged(&load_target)?;
            Ok(token)
        });
        let token = match tokio::time::timeout_at(deadline, load_handle).await {
            Ok(Ok(Ok(token))) => token,
            Ok(Ok(Err(reason))) => return Err(reason),
            Ok(Err(_)) => return Err(OverviewFatalReason::RuntimeUnavailable),
            Err(_) => return Err(OverviewFatalReason::Timeout),
        };
        if self.inner.pin.is_some() {
            self.verify_unchanged()?;
        }

        // Hop 1: GET /control/v1/status
        let rem1 = remaining_budget(deadline)?;
        let status_path = format!("{}/status", self.inner.original.control_path);
        let hop1 = match tokio::time::timeout_at(
            deadline,
            send_checked_loopback_http_once(
                LoopbackRequest {
                    addr: self.inner.original.http_addr,
                    method: Method::GET,
                    path: &status_path,
                    token: &token,
                    mcp_protocol_version: None,
                    body: None,
                    connect_timeout: rem1.min(MAX_CONNECT_TIMEOUT),
                    request_timeout: rem1,
                },
                Some(self.inner.original.instance_id),
                None,
                || self.publication_current(deadline),
            ),
        )
        .await
        {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => return Err(map_upstream_error(err, deadline)),
            Err(_) => return Err(OverviewFatalReason::Timeout),
        };
        self.verify_unchanged_before(deadline).await?;
        if hop1.status != 200 {
            return Err(map_error_status(&hop1, false));
        }
        mnemosyne_protocol::overview::validate_overview_status(&hop1.body, &self.inner.original)?;

        // Hop 2: POST /control/v1/daily-reader
        self.verify_unchanged_before(deadline).await?;
        let expected_generation = NonZeroU64::new(self.inner.original.credential_generation)
            .ok_or(OverviewFatalReason::UnsafeTarget)?;
        let req = DailyReaderRequest {
            version: DAILY_READER_VERSION,
            request_id,
            expected_instance: self.inner.original.instance_id,
            expected_generation,
            project_id,
            workspace_id,
            principal_id,
            credential_id,
            workspace_proof,
            delivery_binding,
        };
        let req_bytes =
            serde_json::to_vec(&req).map_err(|_| OverviewFatalReason::InvalidResponse)?;
        if req_bytes.len() > MAX_DAILY_READER_REQUEST_BYTES {
            return Err(OverviewFatalReason::InvalidResponse);
        }
        let rem2 = remaining_budget(deadline)?;
        let reader_path = format!("{}/daily-reader", self.inner.original.control_path);
        let hop2 = match tokio::time::timeout_at(
            deadline,
            send_checked_loopback_http_once(
                LoopbackRequest {
                    addr: self.inner.original.http_addr,
                    method: Method::POST,
                    path: &reader_path,
                    token: &token,
                    mcp_protocol_version: None,
                    body: Some(Bytes::from(req_bytes)),
                    connect_timeout: rem2.min(MAX_CONNECT_TIMEOUT),
                    request_timeout: rem2,
                },
                Some(self.inner.original.instance_id),
                None,
                || self.publication_current(deadline),
            ),
        )
        .await
        {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => return Err(map_upstream_error(err, deadline)),
            Err(_) => return Err(OverviewFatalReason::Timeout),
        };
        self.verify_unchanged_before(deadline).await?;
        if hop2.status != 200 {
            return Err(map_error_status(&hop2, true));
        }
        let decoded = DailyReaderResponse::decode_and_validate(
            &hop2.body,
            request_id,
            self.inner.original.instance_id,
            self.inner.original.credential_generation,
        )
        .map_err(|_| OverviewFatalReason::InvalidResponse)?;
        self.verify_unchanged_before(deadline).await?;
        Ok(decoded.facts)
    }

    /// Confirms an ordinary reader credential is live for both `daemon_health` and unique
    /// `project_list` visibility of `project_id` on the pinned publication.
    pub async fn confirm_active_reader_project(
        &self,
        selector: Uuid,
        project_id: Uuid,
        deadline: Instant,
        slot_matches: impl Fn() -> bool,
    ) -> Result<(), OverviewFatalReason> {
        self.confirm_active_reader(selector, deadline, &slot_matches)
            .await?;
        let t = &self.inner;
        let bad = OverviewFatalReason::InvalidResponse;
        let id = mnemosyne_protocol::identity::CredentialId(selector);
        let token = CredentialManager::for_agent(&t.paths, CredentialPolicy::ProtectedFileOnly, id)
            .load_agent(id)
            .map_err(|_| OverviewFatalReason::CredentialUnavailable)?;
        self.verify_unchanged_before(deadline).await?;
        if !slot_matches() {
            return Err(OverviewFatalReason::TargetChanged);
        }
        let nonce = Uuid::new_v4();
        let body = serde_json::json!({"id":nonce,"jsonrpc":"2.0","method":"tools/call","params":{"name":"project_list","arguments":{"limit":2}}});
        let rem = remaining_budget(deadline)?;
        let reply = tokio::time::timeout_at(
            deadline,
            send_checked_loopback_http_once(
                LoopbackRequest {
                    addr: t.original.http_addr,
                    method: Method::POST,
                    path: DEFAULT_MCP_PATH,
                    token: &token,
                    mcp_protocol_version: Some("2025-11-25"),
                    body: Some(Bytes::from(body.to_string())),
                    connect_timeout: rem.min(MAX_CONNECT_TIMEOUT),
                    request_timeout: rem,
                },
                Some(t.original.instance_id),
                None,
                || slot_matches() && self.publication_current(deadline),
            ),
        )
        .await
        .map_err(|_| OverviewFatalReason::Timeout)?
        .map_err(|_| bad)?;
        self.verify_unchanged_before(deadline).await?;
        if !slot_matches()
            || reply.status != 200
            || !active_project_list_reply(&reply.body, nonce, project_id)
        {
            return Err(bad);
        }
        Ok(())
    }

    /// Only a normal agent can supply this proof. The prepared gate rejects all MCP.
    pub async fn confirm_active_reader(
        &self,
        selector: Uuid,
        deadline: Instant,
        slot_matches: impl Fn() -> bool,
    ) -> Result<(), OverviewFatalReason> {
        let t = &self.inner;
        let bad = OverviewFatalReason::InvalidResponse;
        if t.pin.is_none() || t.backend != OverviewBackend::File {
            return Err(bad);
        }
        self.verify_unchanged_before(deadline).await?;
        if !slot_matches() {
            return Err(OverviewFatalReason::TargetChanged);
        }
        let id = mnemosyne_protocol::identity::CredentialId(selector);
        let token = CredentialManager::for_agent(&t.paths, CredentialPolicy::ProtectedFileOnly, id)
            .load_agent(id)
            .map_err(|_| OverviewFatalReason::CredentialUnavailable)?;
        self.verify_unchanged_before(deadline).await?;
        if !slot_matches() {
            return Err(OverviewFatalReason::TargetChanged);
        }
        let nonce = Uuid::new_v4();
        let body = serde_json::json!({"id":nonce,"jsonrpc":"2.0","method":"tools/call","params":{"name":"daemon_health","arguments":{}}});
        let rem = remaining_budget(deadline)?;
        let reply = tokio::time::timeout_at(
            deadline,
            send_checked_loopback_http_once(
                LoopbackRequest {
                    addr: t.original.http_addr,
                    method: Method::POST,
                    path: DEFAULT_MCP_PATH,
                    token: &token,
                    mcp_protocol_version: Some("2025-11-25"),
                    body: Some(Bytes::from(body.to_string())),
                    connect_timeout: rem.min(MAX_CONNECT_TIMEOUT),
                    request_timeout: rem,
                },
                Some(t.original.instance_id),
                None,
                || slot_matches() && self.publication_current(deadline),
            ),
        )
        .await
        .map_err(|_| OverviewFatalReason::Timeout)?
        .map_err(|_| bad)?;
        self.verify_unchanged_before(deadline).await?;
        if !slot_matches()
            || reply.status != 200
            || !active_reply(
                &reply.body,
                nonce,
                t.original.instance_id,
                &t.original.control_protocol_version,
            )
        {
            return Err(bad);
        }
        Ok(())
    }

    pub fn pinned_objects(&self) -> [&str; 5] {
        let [data, base, runtime, lock] = self.inner.keys.each_ref().map(String::as_str);
        [data, base, runtime, lock, self.workspace_object_key()]
    }

    pub fn paths(&self) -> &ResolvedPaths {
        &self.inner.paths
    }

    pub fn workspace_root(&self) -> &Path {
        &self.inner.canonical_workspace_root
    }

    pub fn workspace_canonical_path(&self) -> &str {
        &self.inner.workspace_canonical_path
    }

    pub(super) fn into_target(self) -> Arc<OverviewTarget> {
        self.inner
    }

    pub fn workspace_object_key(&self) -> &str {
        &self.inner.workspace_object_key
    }

    /// Re-verifies all five pinned objects, environment absence, busy data lock, live publication
    /// lock, and exact full `EndpointMetadata` equality (including `credential_generation`).
    pub fn verify_unchanged(&self) -> Result<(), OverviewFatalReason> {
        verify_target_unchanged(&self.inner)
    }

    pub async fn verify_unchanged_before(
        &self,
        deadline: Instant,
    ) -> Result<(), OverviewFatalReason> {
        let _ = remaining_budget(deadline)?;
        let inner = Arc::clone(&self.inner);
        let handle = tokio::task::spawn_blocking(move || verify_target_unchanged(&inner));
        match tokio::time::timeout_at(deadline, handle).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(OverviewFatalReason::RuntimeUnavailable),
            Err(_) => Err(OverviewFatalReason::Timeout),
        }
    }

    /// Executes the two-hop read-only overview query against the verified target within `deadline`.
    pub async fn overview(
        &self,
        request_id: Uuid,
        project_id: Uuid,
        workspace_id: Uuid,
        principal_id: Uuid,
        workspace_proof: String,
        deadline: Instant,
    ) -> Result<OverviewServerSection, OverviewFatalReason> {
        self.overview_with_loader(
            OverviewHopParams {
                request_id,
                project_id,
                workspace_id,
                principal_id,
                workspace_proof,
            },
            deadline,
            |paths, policy, expected_kind| {
                CredentialManager::new(paths, policy).load(Some(expected_kind))
            },
        )
        .await
    }

    async fn overview_with_loader<F>(
        &self,
        params: OverviewHopParams,
        deadline: Instant,
        loader: F,
    ) -> Result<OverviewServerSection, OverviewFatalReason>
    where
        F: FnOnce(
                &ResolvedPaths,
                CredentialPolicy,
                CredentialBackendKind,
            ) -> Result<(SecretToken, CredentialBackendKind), PlatformError>
            + Send
            + 'static,
    {
        let OverviewHopParams {
            request_id,
            project_id,
            workspace_id,
            principal_id,
            workspace_proof,
        } = params;
        let _ = remaining_budget(deadline)?;

        // Step 1: Isolate blocking target re-check + single admin credential load + post-load re-check.
        let load_target = Arc::clone(&self.inner);
        let load_handle = tokio::task::spawn_blocking(move || {
            verify_target_unchanged(&load_target)?;
            #[cfg(test)]
            load_target
                .loads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let expected_kind = load_target.original.credential_backend;
            let (token, actual_kind) =
                loader(&load_target.paths, load_target.policy, expected_kind)
                    .map_err(|_| OverviewFatalReason::CredentialUnavailable)?;
            if actual_kind != expected_kind {
                return Err(OverviewFatalReason::CredentialUnavailable);
            }
            verify_target_unchanged(&load_target)?;
            Ok(token)
        });

        let token = match tokio::time::timeout_at(deadline, load_handle).await {
            Ok(Ok(Ok(token))) => token,
            Ok(Ok(Err(reason))) => return Err(reason),
            Ok(Err(_)) => return Err(OverviewFatalReason::RuntimeUnavailable),
            Err(_) => return Err(OverviewFatalReason::Timeout),
        };

        // The caller can resume long after the blocking loader's final check.
        if self.inner.pin.is_some() {
            self.verify_unchanged()?;
        }

        // Step 2: Hop 1 — `GET /control/v1/status` (bounded by remaining total deadline; 0 retries).
        let rem1 = remaining_budget(deadline)?;
        let status_path = format!("{}/status", self.inner.original.control_path);
        #[cfg(test)]
        self.inner
            .connects
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let hop1_call = send_checked_loopback_http_once(
            LoopbackRequest {
                addr: self.inner.original.http_addr,
                method: Method::GET,
                path: &status_path,
                token: &token,
                mcp_protocol_version: None,
                body: None,
                connect_timeout: rem1.min(MAX_CONNECT_TIMEOUT),
                request_timeout: rem1,
            },
            Some(self.inner.original.instance_id),
            None,
            || self.publication_current(deadline),
        );

        let hop1 = match tokio::time::timeout_at(deadline, hop1_call).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => return Err(map_upstream_error(err, deadline)),
            Err(_) => return Err(OverviewFatalReason::Timeout),
        };

        self.verify_unchanged_before(deadline).await?;
        if hop1.status != 200 {
            return Err(map_error_status(&hop1, false));
        }
        mnemosyne_protocol::overview::validate_overview_status(&hop1.body, &self.inner.original)?;

        // Step 3: Re-verify target before dispatching Hop 2.
        self.verify_unchanged_before(deadline).await?;

        // Step 4: Hop 2 — `POST /control/v1/overview` (<= 2048 B request, <= 8192 B response; 0 retries).
        let expected_generation = NonZeroU64::new(self.inner.original.credential_generation)
            .ok_or(OverviewFatalReason::UnsafeTarget)?;
        let overview_req = OverviewRequest {
            version: OVERVIEW_VERSION,
            request_id,
            expected_instance: self.inner.original.instance_id,
            expected_generation,
            project_id,
            workspace_id,
            principal_id,
            workspace_proof,
        };
        let req_bytes =
            serde_json::to_vec(&overview_req).map_err(|_| OverviewFatalReason::InvalidResponse)?;
        if req_bytes.len() > MAX_OVERVIEW_REQUEST_BYTES {
            return Err(OverviewFatalReason::InvalidResponse);
        }

        let rem2 = remaining_budget(deadline)?;
        let overview_path = format!("{}/overview", self.inner.original.control_path);
        #[cfg(test)]
        self.inner
            .connects
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let hop2_call = send_checked_loopback_http_once(
            LoopbackRequest {
                addr: self.inner.original.http_addr,
                method: Method::POST,
                path: &overview_path,
                token: &token,
                mcp_protocol_version: None,
                body: Some(Bytes::from(req_bytes)),
                connect_timeout: rem2.min(MAX_CONNECT_TIMEOUT),
                request_timeout: rem2,
            },
            Some(self.inner.original.instance_id),
            None,
            || self.publication_current(deadline),
        );

        let hop2 = match tokio::time::timeout_at(deadline, hop2_call).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => return Err(map_upstream_error(err, deadline)),
            Err(_) => return Err(OverviewFatalReason::Timeout),
        };

        self.verify_unchanged_before(deadline).await?;
        if hop2.status != 200 {
            return Err(map_error_status(&hop2, true));
        }
        let decoded = OverviewResponse::decode_and_validate(
            &hop2.body,
            request_id,
            self.inner.original.instance_id,
            self.inner.original.credential_generation,
        )
        .map_err(|_| OverviewFatalReason::InvalidResponse)?;

        // Step 5: Re-verify target after receiving Hop 2 response.
        self.verify_unchanged_before(deadline).await?;

        let schema = if self.inner.original.control_protocol_version == CONTROL_PROTOCOL_VERSION {
            OVERVIEW_SCHEMA_VERSION
        } else {
            OVERVIEW_LEGACY_SCHEMA_VERSION
        };
        Ok(OverviewServerSection {
            instance: OverviewInstanceMatch::Matched,
            control: self.inner.original.control_protocol_version.clone(),
            backend: self.inner.backend,
            storage: OverviewStorageSection {
                state: OverviewStorageState::Healthy,
                schema,
                integrity: true,
                foreign_keys: true,
                wal: true,
            },
            facts: decoded.facts,
        })
    }
}

impl OverviewTarget {
    pub(super) fn has_publication_pin(&self) -> bool {
        self.pin.is_some()
    }

    pub(super) fn publication_current(&self, deadline: Instant) -> bool {
        self.pin
            .as_ref()
            .is_none_or(|pin| pin.matches(&self.paths, &self.original) && Instant::now() < deadline)
    }
}

fn active_project_list_reply(bytes: &[u8], nonce: Uuid, project_id: Uuid) -> bool {
    if bytes.len() > 8192 || bytes.first() != Some(&b'{') {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    if v["jsonrpc"] != "2.0"
        || v["id"] != nonce.to_string()
        || v.get("error").is_some()
        || v["result"]["isError"] == true
    {
        return false;
    }
    let Some(text) = v["result"]["content"][0]["text"].as_str() else {
        return false;
    };
    let Ok(page) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    page.get("next_after_project_id") == Some(&serde_json::Value::Null)
        && page["items"].as_array().is_some_and(|items| {
            items.len() == 1 && items[0]["project_id"] == project_id.to_string()
        })
}

fn active_reply(bytes: &[u8], nonce: Uuid, instance: Uuid, expected_control: &str) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Response {
        jsonrpc: String,
        id: String,
        result: Tool,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Tool {
        content: [Text; 1],
        #[serde(default, rename = "isError")]
        error: bool,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Text {
        r#type: String,
        text: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Health {
        instance_id: String,
        control_protocol_version: String,
    }
    if bytes.len() > 4096 || bytes.first() != Some(&b'{') {
        return false;
    }
    // Serde also accepts positional arrays for structs. Require JSON objects
    // and retain the typed pass to reject duplicate and unknown fields.
    if !serde_json::from_slice::<serde_json::Value>(bytes)
        .is_ok_and(|v| v["result"]["content"][0].is_object())
    {
        return false;
    }
    let Ok(r) = serde_json::from_slice::<Response>(bytes) else {
        return false;
    };
    let item = &r.result.content[0];
    r.jsonrpc == "2.0"
        && r.id == nonce.to_string()
        && !r.result.error
        && item.r#type == "text"
        && item.text.starts_with('{')
        && serde_json::from_str::<Health>(&item.text).is_ok_and(|h| {
            h.instance_id == instance.to_string() && h.control_protocol_version == expected_control
        })
}

pub(super) fn verify_target_unchanged(target: &OverviewTarget) -> Result<(), OverviewFatalReason> {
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
    let ws = verify_local_workspace_dir(&target.raw_workspace_root)
        .map_err(|_| OverviewFatalReason::TargetChanged)?;
    if ws.path != target.workspace_canonical_path || ws.object_key != target.workspace_object_key {
        return Err(OverviewFatalReason::TargetChanged);
    }
    if target
        .pin
        .as_ref()
        .is_some_and(|pin| !pin.matches(&target.paths, &target.original))
    {
        return Err(OverviewFatalReason::TargetChanged);
    }
    verify_live_publication(&target.paths, &target.keys, &target.original)
        .map_err(|_| OverviewFatalReason::TargetChanged)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use mnemosyne_platform::{
        endpoint::publish_endpoint_atomic, ensure_private_dir, resolve_and_prepare_paths,
        write_endpoint_atomic,
    };
    use mnemosyne_protocol::{
        ENDPOINT_SCHEMA_VERSION, PhaseCapabilities, StorageHealthSummary,
        overview::{
            OverviewClockState, OverviewCountState, OverviewCredentials, OverviewGrantState,
            OverviewOtherGrants, OverviewPermit, OverviewPermitState, OverviewProjectState,
            OverviewProtectionState, OverviewSubjectState, OverviewWorkspaceState, ServerFacts,
        },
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

    struct TransportFixture {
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

    impl TransportFixture {
        async fn new(backend: OverviewBackend) -> Self {
            let scratch =
                Scratch(std::env::temp_dir().join(format!("mnem-ov-ctrl-{}", Uuid::new_v4())));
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
    }

    async fn read_http_request(sock: &mut TcpStream) -> String {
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

    async fn write_http_reply(mut sock: TcpStream, status: u16, headers: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status} Test\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(head.as_bytes()).await.unwrap();
        sock.write_all(body).await.unwrap();
    }

    use mnemosyne_protocol::DaemonStatusPayload;
    fn status_payload(ep: &EndpointMetadata, overview_v1: bool) -> Vec<u8> {
        let is_v15 = ep.control_protocol_version == CONTROL_PROTOCOL_VERSION;
        serde_json::to_vec(&DaemonStatusPayload {
            instance_id: ep.instance_id,
            control_protocol_version: ep.control_protocol_version.clone(),
            http_addr: ep.http_addr,
            credential_backend: ep.credential_backend,
            credential_generation: ep.credential_generation,
            recovered_stale_instance: None,
            rejected_connections: 0,
            storage: StorageHealthSummary {
                sqlite_version: "3.54.1".into(),
                journal_mode: "wal".into(),
                foreign_keys_enabled: true,
                integrity_ok: true,
                schema_version: if is_v15 { 14 } else { 13 },
            },
            capabilities: PhaseCapabilities {
                daily_reader_v1: is_v15,
                daily_reissue_v1: is_v15,
                overview_v1,
                project_write_permits_v1: true,
                singleton_daemon: true,
                streamable_http_mcp: true,
                stdio_bridge: true,
                credential_rotation: true,
                project_memory_crud: false,
                memory_transactions: true,
                clock_recovery_write_generation: true,
            },
        })
        .unwrap()
    }

    #[tokio::test]
    async fn strict_status_rejects_malformed_and_contradictory_fields() {
        let f = TransportFixture::new(OverviewBackend::File).await;
        let raw = status_payload(&f.endpoint, true);
        for (path, key, value) in [
            ("/storage", "extra", serde_json::json!(false)),
            (
                "/capabilities",
                "credential_rotation",
                serde_json::json!(false),
            ),
            ("/capabilities", "extra", serde_json::json!(true)),
            (
                "",
                "instance_id",
                serde_json::json!(f.instance.simple().to_string()),
            ),
            (
                "",
                "recovered_stale_instance",
                serde_json::json!(f.instance),
            ),
        ] {
            let mut wire: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            wire.pointer_mut(path).unwrap()[key] = value;
            assert_eq!(
                mnemosyne_protocol::overview::validate_overview_status(
                    &serde_json::to_vec(&wire).unwrap(),
                    &f.endpoint
                ),
                Err(OverviewFatalReason::InvalidResponse)
            );
        }
    }

    fn minimal_facts() -> ServerFacts {
        ServerFacts {
            project: OverviewProjectState::Registered,
            workspace: OverviewWorkspaceState::Matched,
            subject: OverviewSubjectState::Agent,
            grant: OverviewGrantState::Read,
            other_grants: OverviewOtherGrants::No,
            credentials: Some(OverviewCredentials {
                state: OverviewCountState::Known,
                active: Some(1),
                expired: Some(0),
                revoked: Some(0),
                undetermined: Some(0),
                pending: Some(0),
            }),
            protection: OverviewProtectionState::Disabled,
            clock: OverviewClockState::Available,
            permit: Some(OverviewPermit::state_only(
                OverviewPermitState::NotApplicable,
            )),
        }
    }

    #[tokio::test]
    async fn reader_set_requires_pin_and_exact_echo_without_singleton_fallback() {
        use crate::control::BoundReaders;
        use mnemosyne_protocol::daily_readers::{ReaderMember, ReaderSet};
        let f = TransportFixture::new(OverviewBackend::File).await;
        let mut ctrl = OverviewControl::open(
            &f.data,
            &f.runtime,
            &f.workspace,
            f.instance,
            OverviewBackend::File,
        )
        .unwrap();
        assert!(matches!(
            BoundReaders::from_overview(&ctrl),
            Err(OverviewFatalReason::PublicationUnverified)
        ));
        ctrl.bind_publication(PublicationPin::capture(&f.paths, &f.endpoint).unwrap())
            .unwrap();
        let bound = BoundReaders::from_overview(&ctrl).unwrap();
        let readers = ReaderSet {
            project_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            members: vec![ReaderMember {
                principal_id: Uuid::new_v4(),
                credential_id: Uuid::new_v4(),
                delivery_binding: "b".repeat(64),
            }],
        };
        for code in [404, 200] {
            let request_id = Uuid::new_v4();
            let end = Instant::now() + Duration::from_secs(4);
            let serve = async {
                let (mut sock, _) = tokio::time::timeout_at(end, f.listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let raw = read_http_request(&mut sock).await;
                assert!(raw.starts_with("POST /control/v1/daily-readers "));
                let mut request: serde_json::Value =
                    serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_eq!(request["request_id"], request_id.to_string());
                request["expected_generation"] = 2.into();
                let response = serde_json::json!({"request":request,"result":{"admitted":true,"members":[{
                    "member":readers.members[0],"auth_version":1,
                    "facts":{"status":"active","credential_kind":"scoped_reader","reissue_eligible":true,"remaining_ms_at_sample":60000,"reasons":[]}
                }]}});
                write_http_reply(sock, code, "", &serde_json::to_vec(&response).unwrap()).await;
            };
            let (result, ()) = tokio::join!(
                bound.query(request_id, "a".repeat(64), readers.clone(), end),
                serve
            );
            assert_eq!(
                result.unwrap_err(),
                if code == 404 {
                    OverviewFatalReason::Unsupported
                } else {
                    OverviewFatalReason::InvalidResponse
                }
            );
        }
        let _new = publish_endpoint_atomic(&f.paths, &f.endpoint)
            .unwrap()
            .unwrap();
        assert_eq!(
            bound
                .create_agent(Instant::now() + Duration::from_secs(2))
                .await,
            Err(OverviewFatalReason::TargetChanged)
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(60), f.listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn reconcile_rejects_identical_republication() {
        let f = TransportFixture::new(OverviewBackend::File).await;
        let mut ctrl = OverviewControl::open(
            &f.data,
            &f.runtime,
            &f.workspace,
            f.instance,
            OverviewBackend::File,
        )
        .unwrap();
        ctrl.bind_publication(PublicationPin::capture(&f.paths, &f.endpoint).unwrap())
            .unwrap();
        let _new = publish_endpoint_atomic(&f.paths, &f.endpoint)
            .unwrap()
            .unwrap();
        assert!(publication_is_live(&f.paths, &f.endpoint));
        assert!(ctrl.verify_unchanged().is_err());
    }

    #[test]
    fn reconcile_health_is_bound_to_request_and_agent_shape() {
        let id = Uuid::new_v4();
        let b = Uuid::new_v4();
        let health = serde_json::json!({"instance_id":b,"control_protocol_version":CONTROL_PROTOCOL_VERSION});
        let mut r = serde_json::json!({"id":id,"jsonrpc":"2.0","result":{"content":[{"type":"text","text":health.to_string()}]}});
        let ok = |r: &serde_json::Value| {
            active_reply(r.to_string().as_bytes(), id, b, CONTROL_PROTOCOL_VERSION)
        };
        assert!(ok(&r));
        let mut array = r.clone();
        array["result"]["content"][0] = serde_json::json!(["text", health.to_string()]);
        assert!(!ok(&array));
        assert!(!active_reply(
            r.to_string().as_bytes(),
            id,
            Uuid::new_v4(),
            CONTROL_PROTOCOL_VERSION
        ));
        assert!(!active_reply(
            r.to_string().as_bytes(),
            Uuid::new_v4(),
            b,
            CONTROL_PROTOCOL_VERSION
        ));
        r["result"]["isError"] = true.into();
        assert!(!ok(&r));
        r["result"]["isError"] = false.into();
        r["result"]["content"][0]["text"]=serde_json::json!({"instance_id":b,"control_protocol_version":CONTROL_PROTOCOL_VERSION,"storage":{}}).to_string().into();
        assert!(!ok(&r));
    }

    #[tokio::test]
    async fn reconcile_health_and_commit_boundaries_reject_republication() {
        for boundary in [
            "before_load",
            "slot_before_send",
            "timeout",
            "after_health",
            "between_steps",
        ] {
            let f = TransportFixture::new(OverviewBackend::File).await;
            let mut ctrl = OverviewControl::open(
                &f.data,
                &f.runtime,
                &f.workspace,
                f.instance,
                OverviewBackend::File,
            )
            .unwrap();
            ctrl.bind_publication(PublicationPin::capture(&f.paths, &f.endpoint).unwrap())
                .unwrap();
            let token = SecretToken::generate_agent().unwrap();
            let id = mnemosyne_platform::credentials::agent_credential_id(&token.agent_verifier());
            let replace = || {
                publish_endpoint_atomic(&f.paths, &f.endpoint)
                    .unwrap()
                    .unwrap()
            };
            let end = Instant::now() + Duration::from_secs(3);
            if boundary == "before_load" {
                let _new = replace();
                // No agent slot exists. Target drift must win before loading it.
                assert_eq!(
                    ctrl.confirm_active_reader(id.0, end, || true).await,
                    Err(OverviewFatalReason::TargetChanged)
                );
                continue;
            }
            CredentialManager::for_agent(&f.paths, CredentialPolicy::ProtectedFileOnly, id)
                .store_agent(&token)
                .unwrap();
            if boundary == "slot_before_send" {
                use tokio::io::AsyncReadExt;
                let checks = std::cell::Cell::new(0);
                let client = ctrl.confirm_active_reader(id.0, end, || {
                    checks.set(checks.get() + 1);
                    checks.get() <= 2 // valid around loading, changed during connect
                });
                let peer = async {
                    let (mut socket, _) = f.listener.accept().await.unwrap();
                    socket.read(&mut [0; 1]).await.unwrap()
                };
                let (result, bytes) =
                    tokio::time::timeout_at(end, async { tokio::join!(client, peer) })
                        .await
                        .unwrap();
                assert!(result.is_err());
                assert_eq!(bytes, 0);
                continue;
            }
            let server = async {
                let (mut sock, _) = f.listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                let body: serde_json::Value =
                    serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_eq!(body["params"]["name"], "daemon_health");
                if boundary == "timeout" {
                    return Some(sock);
                }
                let health = serde_json::json!({"instance_id":f.instance,"control_protocol_version":CONTROL_PROTOCOL_VERSION});
                let reply = serde_json::json!({"id":body["id"],"jsonrpc":"2.0","result":{"content":[{"type":"text","text":health.to_string()}]}});
                write_http_reply(sock, 200, "", reply.to_string().as_bytes()).await;
                None
            };
            let client = ctrl.confirm_active_reader(id.0, end, || true);
            let (_held, result) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(server, client)
            })
            .await
            .unwrap();
            if boundary == "timeout" {
                assert!(result.is_err());
                continue;
            }
            result.unwrap();
            if boundary == "between_steps" {
                ctrl.verify_unchanged().unwrap();
            }
            let _new = replace();
            assert_eq!(
                ctrl.verify_unchanged(),
                Err(OverviewFatalReason::TargetChanged)
            );
        }
    }

    #[tokio::test]
    async fn reconcile_same_bytes_between_hops_stops_dispatch() {
        let mut f = TransportFixture::new(OverviewBackend::File).await;
        let mut ctrl = OverviewControl::open(
            &f.data,
            &f.runtime,
            &f.workspace,
            f.instance,
            OverviewBackend::File,
        )
        .unwrap();
        ctrl.bind_publication(PublicationPin::capture(&f.paths, &f.endpoint).unwrap())
            .unwrap();
        let server = async {
            let (mut socket, _) = f.listener.accept().await.unwrap();
            read_http_request(&mut socket).await;
            f.publication = publish_endpoint_atomic(&f.paths, &f.endpoint).unwrap();
            write_http_reply(socket, 200, "", &status_payload(&f.endpoint, true)).await;
        };
        let client = ctrl.overview(
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            "a".repeat(64),
            Instant::now() + Duration::from_secs(4),
        );
        let (_, result) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
        assert_eq!(result, Err(OverviewFatalReason::TargetChanged));
        assert_eq!(ctrl.inner.connects.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn replaced_publication_after_handshake_sends_no_http_bytes() {
        use tokio::io::AsyncReadExt;
        let f = TransportFixture::new(OverviewBackend::File).await;
        let mut ctrl = OverviewControl::open(
            &f.data,
            &f.runtime,
            &f.workspace,
            f.instance,
            OverviewBackend::File,
        )
        .unwrap();
        ctrl.bind_publication(PublicationPin::capture(&f.paths, &f.endpoint).unwrap())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let request = send_checked_loopback_http_once(
            LoopbackRequest {
                addr: f.endpoint.http_addr,
                method: Method::GET,
                path: "/control/v1/status",
                token: &f.token,
                mcp_protocol_version: None,
                body: None,
                connect_timeout: MAX_CONNECT_TIMEOUT,
                request_timeout: Duration::from_secs(1),
            },
            Some(f.instance),
            None,
            || {
                assert!(ctrl.publication_current(deadline));
                let _replacement = publish_endpoint_atomic(&f.paths, &f.endpoint)
                    .unwrap()
                    .unwrap();
                ctrl.publication_current(deadline)
            },
        );
        let peer = async {
            let (mut socket, _) = f.listener.accept().await.unwrap();
            socket.read(&mut [0; 1]).await.unwrap()
        };
        let (result, bytes) =
            tokio::time::timeout_at(deadline, async { tokio::join!(request, peer) })
                .await
                .unwrap();
        assert_eq!(bytes, 0);
        assert!(matches!(result, Err(UpstreamCallError::PreConnect(_))));
    }
    #[tokio::test]
    async fn publication_changed_after_loader_wakes_never_dispatches_status() {
        use std::task::{Context, Wake, Waker};
        struct Loaded(std::sync::mpsc::Sender<()>);
        impl Wake for Loaded {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }

        let f = TransportFixture::new(OverviewBackend::File).await;
        let mut ctrl = OverviewControl::open(
            &f.data,
            &f.runtime,
            &f.workspace,
            f.instance,
            OverviewBackend::File,
        )
        .unwrap();
        ctrl.bind_publication(PublicationPin::capture(&f.paths, &f.endpoint).unwrap())
            .unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        let (signal, loaded) = std::sync::mpsc::channel();
        let token = f.token.clone();
        let mut request = Box::pin(ctrl.overview_with_loader(
            OverviewHopParams {
                request_id: Uuid::new_v4(),
                project_id: Uuid::new_v4(),
                workspace_id: Uuid::new_v4(),
                principal_id: Uuid::new_v4(),
                workspace_proof: "d".repeat(64),
            },
            Instant::now() + Duration::from_secs(5),
            move |_, _, kind| {
                wait.recv_timeout(Duration::from_secs(2)).unwrap();
                Ok((token, kind))
            },
        ));
        // Pause the caller until the blocking task has finished its post-load check.
        let waker = Waker::from(Arc::new(Loaded(signal)));
        assert!(
            request
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        release.send(()).unwrap();
        loaded.recv_timeout(Duration::from_secs(3)).unwrap();
        let _replacement = publish_endpoint_atomic(&f.paths, &f.endpoint)
            .unwrap()
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(1), request).await;
        assert_eq!(ctrl.inner.connects.load(Ordering::Relaxed), 0);
        assert_eq!(result.unwrap(), Err(OverviewFatalReason::TargetChanged));
    }
    #[tokio::test]
    async fn rotation_after_dispatch_discards_an_otherwise_valid_snapshot() {
        let mut f = TransportFixture::new(OverviewBackend::File).await;
        let ctrl = OverviewControl::open(
            &f.data,
            &f.runtime,
            &f.workspace,
            f.instance,
            OverviewBackend::File,
        )
        .unwrap();
        let request_id = Uuid::new_v4();
        let server = async {
            let (mut s1, _) = f.listener.accept().await.unwrap();
            read_http_request(&mut s1).await;
            write_http_reply(s1, 200, "", &status_payload(&f.endpoint, true)).await;
            let (mut s2, _) = f.listener.accept().await.unwrap();
            assert!(
                read_http_request(&mut s2)
                    .await
                    .starts_with("POST /control/v1/overview ")
            );
            let old = OverviewResponse {
                version: 1,
                request_id,
                instance_id: f.instance,
                credential_generation: f.endpoint.credential_generation,
                facts: minimal_facts(),
            };
            CredentialManager::new(&f.paths, CredentialPolicy::ProtectedFileOnly)
                .rotate(CredentialBackendKind::ProtectedSecretFile)
                .unwrap();
            f.endpoint.credential_generation += 1;
            f.publication = publish_endpoint_atomic(&f.paths, &f.endpoint).unwrap();
            write_http_reply(s2, 200, "", &serde_json::to_vec(&old).unwrap()).await;
        };
        let client = ctrl.overview(
            request_id,
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            "a".repeat(64),
            Instant::now() + Duration::from_secs(3),
        );
        let ((), result) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
        assert_eq!(result, Err(OverviewFatalReason::TargetChanged));
        assert_eq!(ctrl.inner.connects.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn controlled_os_keyring_and_file_two_hop_succeed_while_targeted_control_rejects_keyring()
    {
        for backend in [OverviewBackend::File, OverviewBackend::OsKeyring] {
            let f = TransportFixture::new(backend).await;
            if backend == OverviewBackend::OsKeyring {
                // E.1 TargetedControl must continue rejecting os-keyring endpoints before loading/connecting!
                let legacy = super::super::TargetedControl::new(
                    f.paths.clone(),
                    f.instance,
                    f.endpoint.clone(),
                )
                .unwrap();
                assert!(legacy.status().await.is_err());
            }

            let ctrl =
                OverviewControl::open(&f.data, &f.runtime, &f.workspace, f.instance, backend)
                    .unwrap();

            let req_id = Uuid::new_v4();
            let proj = Uuid::new_v4();
            let ws = Uuid::new_v4();
            let subj = Uuid::new_v4();
            let proof = "a".repeat(64);
            let ep = f.endpoint.clone();
            let tok = f.token.clone();

            let server = async {
                let (mut s1, _) = f.listener.accept().await.unwrap();
                let raw1 = read_http_request(&mut s1).await;
                assert!(raw1.starts_with("GET /control/v1/status HTTP/1.1\r\n"));
                assert!(
                    raw1.to_ascii_lowercase()
                        .contains(&format!("x-mnemosyne-instance: {}", ep.instance_id))
                );
                write_http_reply(s1, 200, "", &status_payload(&ep, true)).await;

                let (mut s2, _) = f.listener.accept().await.unwrap();
                let raw2 = read_http_request(&mut s2).await;
                assert!(raw2.starts_with("POST /control/v1/overview HTTP/1.1\r\n"));
                let resp = OverviewResponse {
                    version: 1,
                    request_id: req_id,
                    instance_id: ep.instance_id,
                    credential_generation: ep.credential_generation,
                    facts: minimal_facts(),
                };
                write_http_reply(s2, 200, "", &serde_json::to_vec(&resp).unwrap()).await;
            };

            let deadline = Instant::now() + Duration::from_secs(3);
            let client = ctrl.overview_with_loader(
                OverviewHopParams {
                    request_id: req_id,
                    project_id: proj,
                    workspace_id: ws,
                    principal_id: subj,
                    workspace_proof: proof,
                },
                deadline,
                move |paths, policy, kind| {
                    if backend == OverviewBackend::File {
                        CredentialManager::new(paths, policy).load(Some(kind))
                    } else {
                        Ok((tok, CredentialBackendKind::OsKeyring))
                    }
                },
            );
            let ((), section) = tokio::join!(server, client);
            let section = section.unwrap();
            assert_eq!(section.backend, backend);
            assert_eq!(ctrl.inner.loads.load(Ordering::Relaxed), 1);
            assert_eq!(ctrl.inner.connects.load(Ordering::Relaxed), 2);
        }
    }

    #[tokio::test]
    async fn preload_failures_never_load_or_connect_and_marked_401_or_old_daemon_never_send_hop2() {
        // 1. Missing publication lock -> PublicationUnverified, 0 loads, 0 connects
        let mut f = TransportFixture::new(OverviewBackend::OsKeyring).await;
        drop(f.publication.take());
        write_endpoint_atomic(&f.paths, &f.endpoint).unwrap();
        assert_eq!(
            OverviewControl::open(
                &f.data,
                &f.runtime,
                &f.workspace,
                f.instance,
                OverviewBackend::OsKeyring
            )
            .err(),
            Some(OverviewFatalReason::PublicationUnverified)
        );

        // 2. Backend mismatch and wrong UUID -> TargetChanged before load
        let f2 = TransportFixture::new(OverviewBackend::File).await;
        assert_eq!(
            OverviewControl::open(
                &f2.data,
                &f2.runtime,
                &f2.workspace,
                f2.instance,
                OverviewBackend::OsKeyring
            )
            .err(),
            Some(OverviewFatalReason::TargetChanged)
        );
        assert_eq!(
            OverviewControl::open(
                &f2.data,
                &f2.runtime,
                &f2.workspace,
                Uuid::new_v4(),
                OverviewBackend::File
            )
            .err(),
            Some(OverviewFatalReason::TargetChanged)
        );

        // 3. Marked 401 on Hop 1 must NOT reload or retry (loads=1, connects=1)
        let ctrl = OverviewControl::open(
            &f2.data,
            &f2.runtime,
            &f2.workspace,
            f2.instance,
            OverviewBackend::File,
        )
        .unwrap();
        let id = f2.instance;
        let server_401 = async {
            let (mut s1, _) = f2.listener.accept().await.unwrap();
            let _ = read_http_request(&mut s1).await;
            let marker = format!("x-mnemosyne-instance: {id}\r\n");
            write_http_reply(s1, 401, &marker, b"{}").await;
        };
        let ((), res_401) = tokio::join!(
            server_401,
            ctrl.overview(
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                "b".repeat(64),
                Instant::now() + Duration::from_secs(2),
            )
        );
        assert_eq!(res_401, Err(OverviewFatalReason::AuthenticationFailed));
        assert_eq!(ctrl.inner.loads.load(Ordering::Relaxed), 1);
        assert_eq!(ctrl.inner.connects.load(Ordering::Relaxed), 1);

        // 4. Old daemon without `overview_v1` returns Unsupported and never sends Hop 2 (connects=1)
        let f3 = TransportFixture::new(OverviewBackend::File).await;
        let ctrl3 = OverviewControl::open(
            &f3.data,
            &f3.runtime,
            &f3.workspace,
            f3.instance,
            OverviewBackend::File,
        )
        .unwrap();
        let ep3 = f3.endpoint.clone();
        let server_old = async {
            let (mut s1, _) = f3.listener.accept().await.unwrap();
            let _ = read_http_request(&mut s1).await;
            write_http_reply(s1, 200, "", &status_payload(&ep3, false)).await;
        };
        let ((), res_old) = tokio::join!(
            server_old,
            ctrl3.overview(
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                "c".repeat(64),
                Instant::now() + Duration::from_secs(2),
            )
        );
        assert_eq!(res_old, Err(OverviewFatalReason::Unsupported));
        assert_eq!(ctrl3.inner.connects.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn timed_out_blocking_loader_never_dispatches_network_and_midflight_rotation_aborts() {
        // 1. Slow blocking loader exceeding deadline must never connect (connects == 0)!
        let f = TransportFixture::new(OverviewBackend::OsKeyring).await;
        let ctrl = OverviewControl::open(
            &f.data,
            &f.runtime,
            &f.workspace,
            f.instance,
            OverviewBackend::OsKeyring,
        )
        .unwrap();
        let tok = f.token.clone();
        let res = ctrl
            .overview_with_loader(
                OverviewHopParams {
                    request_id: Uuid::new_v4(),
                    project_id: Uuid::new_v4(),
                    workspace_id: Uuid::new_v4(),
                    principal_id: Uuid::new_v4(),
                    workspace_proof: "d".repeat(64),
                },
                Instant::now() + Duration::from_millis(40),
                move |_, _, _| {
                    std::thread::sleep(Duration::from_millis(150));
                    Ok((tok, CredentialBackendKind::OsKeyring))
                },
            )
            .await;
        assert_eq!(res, Err(OverviewFatalReason::Timeout));
        std::thread::sleep(Duration::from_millis(160));
        assert_eq!(ctrl.inner.connects.load(Ordering::Relaxed), 0);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), f.listener.accept())
                .await
                .is_err()
        );

        // 2. Credential generation advancing during loader aborts before connect (connects == 0)!
        let mut f2 = TransportFixture::new(OverviewBackend::File).await;
        let ctrl2 = OverviewControl::open(
            &f2.data,
            &f2.runtime,
            &f2.workspace,
            f2.instance,
            OverviewBackend::File,
        )
        .unwrap();
        let paths2 = f2.paths.clone();
        let mut rotated_ep = f2.endpoint.clone();
        rotated_ep.credential_generation = 2;
        let holder = Arc::new(std::sync::Mutex::new(f2.publication.take()));
        let holder_clone = Arc::clone(&holder);
        let res2 = ctrl2
            .overview_with_loader(
                OverviewHopParams {
                    request_id: Uuid::new_v4(),
                    project_id: Uuid::new_v4(),
                    workspace_id: Uuid::new_v4(),
                    principal_id: Uuid::new_v4(),
                    workspace_proof: "e".repeat(64),
                },
                Instant::now() + Duration::from_secs(2),
                move |paths, policy, kind| {
                    let loaded = CredentialManager::new(paths, policy).load(Some(kind))?;
                    let next_guard = publish_endpoint_atomic(&paths2, &rotated_ep).unwrap();
                    *holder_clone.lock().unwrap() = next_guard;
                    Ok(loaded)
                },
            )
            .await;
        assert_eq!(res2, Err(OverviewFatalReason::TargetChanged));
        assert_eq!(ctrl2.inner.loads.load(Ordering::Relaxed), 1);
        assert_eq!(ctrl2.inner.connects.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn daily_preload_conflict_or_lost_publication_never_loads_or_connects() {
        let mut f = TransportFixture::new(OverviewBackend::OsKeyring).await;
        let ctrl = OverviewControl::open(
            &f.data,
            &f.runtime,
            &f.workspace,
            f.instance,
            OverviewBackend::OsKeyring,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        for i in 0..5 {
            let mut keys = ctrl.pinned_objects();
            keys[i] = "different";
            assert_eq!(
                ctrl.check_binding(Some(keys), deadline).await,
                Err(OverviewFatalReason::TargetChanged)
            );
        }
        drop(f.publication.take());
        assert_eq!(
            ctrl.check_binding(Some(["different"; 5]), deadline).await,
            Err(OverviewFatalReason::PublicationUnverified)
        );
        assert_eq!(ctrl.inner.loads.load(Ordering::Relaxed), 0);
        assert_eq!(ctrl.inner.connects.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn daily_controlled_locked_or_missing_store_does_not_fallback() {
        let f = TransportFixture::new(OverviewBackend::OsKeyring).await;
        for error in [
            PlatformError::CredentialNotFound("missing".into()),
            PlatformError::InsecureCredentialStorage("locked".into()),
        ] {
            let ctrl = OverviewControl::open(
                &f.data,
                &f.runtime,
                &f.workspace,
                f.instance,
                OverviewBackend::OsKeyring,
            )
            .unwrap();
            let res = ctrl
                .overview_with_loader(
                    OverviewHopParams {
                        request_id: Uuid::new_v4(),
                        project_id: Uuid::new_v4(),
                        workspace_id: Uuid::new_v4(),
                        principal_id: Uuid::new_v4(),
                        workspace_proof: "d".repeat(64),
                    },
                    Instant::now() + Duration::from_secs(5),
                    move |_, _, _| Err(error),
                )
                .await;
            assert_eq!(res, Err(OverviewFatalReason::CredentialUnavailable));
            assert_eq!(ctrl.inner.loads.load(Ordering::Relaxed), 1);
            assert_eq!(ctrl.inner.connects.load(Ordering::Relaxed), 0);
        }
    }
}
