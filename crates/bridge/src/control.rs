use std::{error::Error, fmt, time::Duration};

use bytes::Bytes;
use http::Method;
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, PlatformError, ResolvedPaths, read_endpoint_checked,
};
use mnemosyne_protocol::{
    ControlAckResponse, DaemonStatusPayload, EndpointMetadata, ErrorCode, ErrorEnvelope,
    RotateTokenResponse, check_version_compatibility, identity::AdminIdentityRequest,
};

use crate::http_client::{LoopbackRequest, UpstreamCallError, send_bound_loopback_http_once};

mod overview;
mod park;
mod reissue;
mod targeted;
pub use overview::OverviewControl;
pub use park::{BoundShutdown, BoundShutdownOutcome};
pub use reissue::{BoundReaders, BoundReissue, BoundReissueParams};
pub use targeted::TargetedControl;

/// Client errors returned by `ControlClient` and `StdioMcpBridge`.
#[derive(Debug)]
pub enum BridgeError {
    UnverifiedTarget,
    InstanceChanged,
    Platform(PlatformError),
    HttpStatus {
        status: u16,
        code: ErrorCode,
        message: String,
    },
    Unreachable(String),
    PostSendFailure(String),
    InvalidResponse(String),
    OutcomeUnknown(String),
}

impl BridgeError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::UnverifiedTarget => ErrorCode::Unavailable,
            Self::InstanceChanged => ErrorCode::Conflict,
            Self::Platform(p) => p.code(),
            Self::HttpStatus { code, .. } => *code,
            Self::Unreachable(_) | Self::PostSendFailure(_) | Self::OutcomeUnknown(_) => {
                ErrorCode::Unavailable
            }
            Self::InvalidResponse(_) => ErrorCode::Internal,
        }
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnverifiedTarget => f.write_str("cannot verify daemon target"),
            Self::InstanceChanged => f.write_str("daemon instance changed"),
            Self::Platform(p) => fmt::Display::fmt(p, f),
            Self::HttpStatus {
                status,
                code,
                message,
            } => write!(f, "daemon HTTP {status} ({}): {message}", code.as_str()),
            Self::Unreachable(msg) => write!(f, "daemon unreachable: {msg}"),
            Self::PostSendFailure(msg) => write!(f, "daemon connection interrupted: {msg}"),
            Self::InvalidResponse(msg) => write!(f, "invalid daemon response: {msg}"),
            Self::OutcomeUnknown(hint) => write!(f, "outcome_unknown: {hint}"),
        }
    }
}

impl Error for BridgeError {}

impl From<PlatformError> for BridgeError {
    fn from(value: PlatformError) -> Self {
        Self::Platform(value)
    }
}

/// Authenticated control-plane client for CLI commands (`status`, `stop`, `token rotate/revoke`).
#[derive(Debug, Clone)]
pub struct ControlClient {
    paths: ResolvedPaths,
    credentials: CredentialManager,
    connect_timeout: Duration,
    request_timeout: Duration,
}

impl ControlClient {
    pub fn new(paths: ResolvedPaths, policy: CredentialPolicy) -> Self {
        let credentials = CredentialManager::new(&paths, policy);
        Self {
            paths,
            credentials,
            connect_timeout: Duration::from_millis(500),
            request_timeout: Duration::from_secs(5),
        }
    }

    pub fn paths(&self) -> &ResolvedPaths {
        &self.paths
    }

    pub fn discover_endpoint(&self) -> Result<EndpointMetadata, BridgeError> {
        Ok(read_endpoint_checked(&self.paths)?)
    }

    async fn call_control<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        suffix: &str,
        body: Option<Bytes>,
    ) -> Result<(EndpointMetadata, T), BridgeError> {
        self.call_control_for_instance(method, suffix, body, None, None)
            .await
    }

    async fn call_control_for_instance<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        suffix: &str,
        body: Option<Bytes>,
        required_instance: Option<uuid::Uuid>,
        target: Option<&TargetedControl>,
    ) -> Result<(EndpointMetadata, T), BridgeError> {
        let mut reloaded_once = false;
        loop {
            let endpoint = self.discover_endpoint()?;
            if required_instance.is_some_and(|id| id != endpoint.instance_id) {
                if target.is_some() {
                    return Err(BridgeError::InstanceChanged);
                }
                return Err(BridgeError::HttpStatus {
                    status: 409,
                    code: ErrorCode::Conflict,
                    message: "daemon changed after capability check; recheck status".into(),
                });
            }
            if endpoint.credential_revoked {
                return Err(PlatformError::CredentialNotFound(
                    "daemon credential is revoked".to_owned(),
                )
                .into());
            }
            if let Some(target) = target {
                target.verify(&endpoint)?;
                #[cfg(test)]
                target
                    .loads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let (token, _) = self.credentials.load(Some(endpoint.credential_backend))?;
            if let Some(target) = target {
                target.verify(&endpoint)?;
                #[cfg(test)]
                target
                    .connects
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let uri_path = format!("{}{}", endpoint.control_path, suffix);

            let resp = send_bound_loopback_http_once(
                LoopbackRequest {
                    addr: endpoint.http_addr,
                    method: method.clone(),
                    path: &uri_path,
                    token: &token,
                    mcp_protocol_version: None,
                    body: body.clone(),
                    connect_timeout: self.connect_timeout,
                    request_timeout: self.request_timeout,
                },
                Some(endpoint.instance_id),
            )
            .await
            .map_err(|e| match e {
                UpstreamCallError::PreConnect(d) => BridgeError::Unreachable(d),
                UpstreamCallError::PostSend(d) => BridgeError::PostSendFailure(d),
            })?;

            if resp.authentication_rejected && !reloaded_once {
                reloaded_once = true;
                continue;
            }

            if (200..300).contains(&resp.status) {
                let parsed: T = serde_json::from_slice(&resp.body)
                    .map_err(|e| BridgeError::InvalidResponse(e.to_string()))?;
                return Ok((endpoint, parsed));
            }

            if let Ok(env) = serde_json::from_slice::<ErrorEnvelope>(&resp.body) {
                return Err(BridgeError::HttpStatus {
                    status: resp.status,
                    code: env.code,
                    message: env.message,
                });
            }

            let fallback_code = match resp.status {
                401 => ErrorCode::Unauthenticated,
                403 => ErrorCode::Forbidden,
                404 => ErrorCode::NotFound,
                408 => ErrorCode::Unavailable,
                429 => ErrorCode::RateLimited,
                _ => ErrorCode::Internal,
            };
            return Err(BridgeError::HttpStatus {
                status: resp.status,
                code: fallback_code,
                message: "unexpected control response".to_owned(),
            });
        }
    }

    /// Authenticate through the ordinary MCP route, never with the admin token.
    /// No workspace inference, pagination or logging of project names.
    pub async fn is_only_agent_project(
        &self,
        instance: uuid::Uuid,
        policy: CredentialPolicy,
        credential: mnemosyne_protocol::identity::CredentialId,
        project: mnemosyne_protocol::identity::ProjectId,
    ) -> Result<bool, BridgeError> {
        let endpoint = self.discover_endpoint()?;
        if endpoint.instance_id != instance {
            return Ok(false);
        }
        let token =
            CredentialManager::for_agent(&self.paths, policy, credential).load_agent(credential)?;
        let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"project_list","arguments":{"limit":2}}});
        let res = send_bound_loopback_http_once(
            LoopbackRequest {
                addr: endpoint.http_addr,
                method: Method::POST,
                path: &endpoint.mcp_path,
                token: &token,
                mcp_protocol_version: Some("2025-11-25"),
                body: Some(Bytes::from(body.to_string())),
                connect_timeout: self.connect_timeout,
                request_timeout: self.request_timeout,
            },
            Some(instance),
        )
        .await
        .map_err(|_| BridgeError::Unreachable("agent check failed".into()))?;
        let invalid = || BridgeError::InvalidResponse("invalid project page".into());
        if res.status != 200 {
            return Ok(false);
        }
        let msg: serde_json::Value = serde_json::from_slice(&res.body).map_err(|_| invalid())?;
        let result = &msg["result"];
        if msg["id"] != 1 || msg.get("error").is_some() || result["isError"] == true {
            return Ok(false);
        }
        let page: serde_json::Value =
            serde_json::from_str(result["content"][0]["text"].as_str().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
        Ok(
            page.get("next_after_project_id") == Some(&serde_json::Value::Null)
                && page["items"]
                    .as_array()
                    .is_some_and(|v| v.len() == 1 && v[0]["project_id"] == project.0.to_string()),
        )
    }

    pub async fn status(&self) -> Result<(EndpointMetadata, DaemonStatusPayload), BridgeError> {
        self.call_control(Method::GET, "/status", None).await
    }

    pub async fn rotate_token(&self) -> Result<RotateTokenResponse, BridgeError> {
        let (_, res) = self
            .call_control(
                Method::POST,
                "/token/rotate",
                Some(Bytes::from_static(b"{}")),
            )
            .await?;
        Ok(res)
    }

    pub async fn revoke_token(&self) -> Result<ControlAckResponse, BridgeError> {
        let (_, res) = self
            .call_control(
                Method::POST,
                "/token/revoke",
                Some(Bytes::from_static(b"{}")),
            )
            .await?;
        Ok(res)
    }

    pub async fn shutdown(&self) -> Result<ControlAckResponse, BridgeError> {
        let (_, res) = self
            .call_control(Method::POST, "/shutdown", Some(Bytes::from_static(b"{}")))
            .await?;
        Ok(res)
    }

    pub async fn identity(
        &self,
        request: &AdminIdentityRequest,
    ) -> Result<serde_json::Value, BridgeError> {
        let body = serde_json::to_vec(request)
            .map_err(|_| BridgeError::InvalidResponse("invalid identity request".to_owned()))?;
        let reconciliation = match request {
            AdminIdentityRequest::EnableProjectWriteProtection { project_id, .. } => Some(format!(
                "query project-write-protection-status {}",
                project_id.0
            )),
            AdminIdentityRequest::IssueProjectWritePermit { permit } => Some(format!(
                "query project-write-protection-status {} --issue-request-id {}",
                permit.project_id.0, permit.issue_request_id
            )),
            AdminIdentityRequest::RevokeProjectWritePermit {
                project_id,
                permit_id,
            } => Some(format!(
                "query project-write-protection-status {} --permit-id {}",
                project_id.0, permit_id
            )),
            _ => None,
        };
        let requires_capability = reconciliation.is_some()
            || matches!(
                request,
                AdminIdentityRequest::ProjectWriteProtectionStatus { .. }
                    | AdminIdentityRequest::ProtectedWriteOutcome { .. }
            );
        let required_instance = if requires_capability {
            let (endpoint, status) = self.status().await?;
            let supported = check_version_compatibility(&status.control_protocol_version)
                .is_ok_and(|version| version.peer_minor >= 4);
            if !supported
                || !status.capabilities.project_write_permits_v1
                || endpoint.instance_id != status.instance_id
                || endpoint.control_protocol_version != status.control_protocol_version
            {
                return Err(BridgeError::HttpStatus {
                    status: 501,
                    code: ErrorCode::Unsupported,
                    message: "daemon does not confirm project_write_permits_v1".into(),
                });
            }
            Some(endpoint.instance_id)
        } else {
            None
        };
        match self
            .call_control_for_instance(
                Method::POST,
                "/identity",
                Some(Bytes::from(body)),
                required_instance,
                None,
            )
            .await
        {
            Ok((_, response)) => Ok(response),
            Err(err) => {
                let may_have_committed = matches!(
                    &err,
                    BridgeError::PostSendFailure(_)
                        | BridgeError::InvalidResponse(_)
                        | BridgeError::HttpStatus {
                            status: 408 | 500..=599,
                            ..
                        }
                );
                if let Some(hint) = reconciliation
                    && may_have_committed
                {
                    return Err(BridgeError::OutcomeUnknown(hint));
                }
                Err(err)
            }
        }
    }
}
