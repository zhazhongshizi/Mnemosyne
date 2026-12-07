use std::{error::Error, fmt, time::Duration};

use bytes::Bytes;
use http::Method;
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, PlatformError, ResolvedPaths, read_endpoint_checked,
};
use mnemosyne_protocol::{
    ControlAckResponse, DaemonStatusPayload, EndpointMetadata, ErrorCode, ErrorEnvelope,
    RotateTokenResponse, identity::AdminIdentityRequest,
};

use crate::http_client::{LoopbackRequest, UpstreamCallError, send_bound_loopback_http_once};

/// Client errors returned by `ControlClient` and `StdioMcpBridge`.
#[derive(Debug)]
pub enum BridgeError {
    Platform(PlatformError),
    HttpStatus {
        status: u16,
        code: ErrorCode,
        message: String,
    },
    Unreachable(String),
    PostSendFailure(String),
    InvalidResponse(String),
}

impl BridgeError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Platform(p) => p.code(),
            Self::HttpStatus { code, .. } => *code,
            Self::Unreachable(_) | Self::PostSendFailure(_) => ErrorCode::Unavailable,
            Self::InvalidResponse(_) => ErrorCode::Internal,
        }
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Platform(p) => fmt::Display::fmt(p, f),
            Self::HttpStatus {
                status,
                code,
                message,
            } => write!(f, "daemon HTTP {status} ({}): {message}", code.as_str()),
            Self::Unreachable(msg) => write!(f, "daemon unreachable: {msg}"),
            Self::PostSendFailure(msg) => write!(f, "daemon connection interrupted: {msg}"),
            Self::InvalidResponse(msg) => write!(f, "invalid daemon response: {msg}"),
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
        let mut reloaded_once = false;
        loop {
            let endpoint = self.discover_endpoint()?;
            if endpoint.credential_revoked {
                return Err(PlatformError::CredentialNotFound(
                    "daemon credential is revoked".to_owned(),
                )
                .into());
            }
            let (token, _) = self.credentials.load(Some(endpoint.credential_backend))?;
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
        let (_, response) = self
            .call_control(Method::POST, "/identity", Some(Bytes::from(body)))
            .await?;
        Ok(response)
    }
}
