#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use std::{
    error::Error,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod daily_reader;
pub mod daily_readers;
pub mod identity;
pub mod memory;
pub mod overview;

/// Current schema version for `<runtime_dir>/endpoint.json` discovery metadata.
pub const ENDPOINT_SCHEMA_VERSION: u32 = 2;

/// Current major version of Mnemosyne's internal control & discovery protocol (ADR-002 §4.3).
pub const CONTROL_PROTOCOL_MAJOR: u32 = 1;

/// Current minor version of Mnemosyne's internal control & discovery protocol.
pub const CONTROL_PROTOCOL_MINOR: u32 = 5;
pub mod write_guard;

/// Canonical `"major.minor"` string of Mnemosyne's internal control protocol.
pub const CONTROL_PROTOCOL_VERSION: &str = "1.5";

/// Previous minor control protocol version accepted only on explicit compatibility paths.
pub const PREVIOUS_CONTROL_PROTOCOL_VERSION: &str = "1.4";

/// Default MCP Streamable HTTP mount path.
pub const DEFAULT_MCP_PATH: &str = "/mcp";

/// Default local control API prefix.
pub const DEFAULT_CONTROL_PATH: &str = "/control/v1";

/// Internal request binding and pre-dispatch authentication response header.
pub const DAEMON_INSTANCE_HEADER: &str = "x-mnemosyne-instance";

/// Unified protocol error codes (PLAN §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidArgument,
    Unauthenticated,
    Forbidden,
    NotFound,
    Conflict,
    Unsupported,
    Unavailable,
    RateLimited,
    Internal,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "INVALID_ARGUMENT",
            Self::Unauthenticated => "UNAUTHENTICATED",
            Self::Forbidden => "FORBIDDEN",
            Self::NotFound => "NOT_FOUND",
            Self::Conflict => "CONFLICT",
            Self::Unsupported => "UNSUPPORTED",
            Self::Unavailable => "UNAVAILABLE",
            Self::RateLimited => "RATE_LIMITED",
            Self::Internal => "INTERNAL",
        }
    }
}

/// Sanitized JSON error envelope returned by control endpoints and internal diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEnvelope {
    pub code: ErrorCode,
    pub message: String,
}

/// Credential storage backend identifier recorded in endpoint discovery metadata (no secret material).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialBackendKind {
    EnvOverride,
    OsKeyring,
    ProtectedSecretFile,
}

impl CredentialBackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EnvOverride => "env_override",
            Self::OsKeyring => "os_keyring",
            Self::ProtectedSecretFile => "protected_secret_file",
        }
    }
}

/// Discovery metadata stored in `<runtime_dir>/endpoint.json` (ADR-002 §3).
///
/// Security invariant: NEVER contains plaintext bearer tokens or secret material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointMetadata {
    pub schema_version: u32,
    pub control_protocol_version: String,
    pub instance_id: Uuid,
    /// Identity of the canonical local data directory, independent of the runtime base.
    pub data_dir_id: String,
    /// Diagnostic PID only; singleton authority is strictly OS file locking (`DataDirLock`).
    pub pid: u32,
    pub http_addr: SocketAddr,
    pub mcp_path: String,
    pub control_path: String,
    pub started_at_unix_ms: u64,
    pub credential_backend: CredentialBackendKind,
    pub credential_generation: u64,
    #[serde(default)]
    pub credential_revoked: bool,
}

impl EndpointMetadata {
    pub fn mcp_url(&self) -> String {
        format!("http://{}{}", self.http_addr, self.mcp_path)
    }

    pub fn control_url(&self, suffix: &str) -> String {
        format!("http://{}{}{}", self.http_addr, self.control_path, suffix)
    }

    /// Validates schema version, control protocol major compatibility, and loopback-only address.
    pub fn validate(&self) -> Result<VersionCompatibility, ProtocolError> {
        if self.schema_version != ENDPOINT_SCHEMA_VERSION {
            return Err(ProtocolError::IncompatibleEndpointSchema {
                found: self.schema_version,
                expected: ENDPOINT_SCHEMA_VERSION,
            });
        }
        let compat = check_version_compatibility(&self.control_protocol_version)?;
        if self.data_dir_id.len() != 64
            || !self
                .data_dir_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(ProtocolError::InvalidMetadata(
                "invalid data directory identity".to_owned(),
            ));
        }
        if self.http_addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return Err(ProtocolError::NonLoopbackEndpoint(self.http_addr));
        }
        if self.http_addr.port() == 0 {
            return Err(ProtocolError::InvalidMetadata(
                "endpoint port must be non-zero".to_owned(),
            ));
        }
        if !self.mcp_path.starts_with('/') || !self.control_path.starts_with('/') {
            return Err(ProtocolError::InvalidMetadata(
                "endpoint paths must begin with '/'".to_owned(),
            ));
        }
        Ok(compat)
    }
}

/// Outcome of checking `major.minor` compatibility between client/bridge and Daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionCompatibility {
    pub peer_major: u32,
    pub peer_minor: u32,
    pub exact_match: bool,
}

/// Protocol and metadata validation errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    MalformedVersion(String),
    IncompatibleMajorVersion {
        peer: String,
        peer_major: u32,
        supported_major: u32,
    },
    IncompatibleEndpointSchema {
        found: u32,
        expected: u32,
    },
    NonLoopbackEndpoint(SocketAddr),
    InvalidMetadata(String),
}

impl ProtocolError {
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::IncompatibleMajorVersion { .. } | Self::IncompatibleEndpointSchema { .. } => {
                ErrorCode::Unsupported
            }
            Self::MalformedVersion(_) | Self::NonLoopbackEndpoint(_) | Self::InvalidMetadata(_) => {
                ErrorCode::InvalidArgument
            }
        }
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedVersion(raw) => {
                write!(
                    f,
                    "malformed control protocol version '{raw}'; expected '<major>.<minor>'"
                )
            }
            Self::IncompatibleMajorVersion {
                peer,
                peer_major,
                supported_major,
            } => write!(
                f,
                "unsupported daemon control protocol version '{peer}' (major {peer_major} != local major {supported_major}); upgrade mnemosyne components to matching major version"
            ),
            Self::IncompatibleEndpointSchema { found, expected } => write!(
                f,
                "unsupported endpoint discovery schema v{found} (expected v{expected}); restart or upgrade mnemosyne"
            ),
            Self::NonLoopbackEndpoint(addr) => write!(
                f,
                "refusing non-IPv4-loopback endpoint address {addr}; default security boundary requires 127.0.0.1"
            ),
            Self::InvalidMetadata(msg) => write!(f, "invalid endpoint metadata: {msg}"),
        }
    }
}

impl Error for ProtocolError {}

/// Checks `major.minor` version compatibility per ADR-002 §4.3:
/// minor version differences within the same major version remain compatible;
/// major version mismatches fail fast with `UNSUPPORTED`.
pub fn check_version_compatibility(
    peer_version: &str,
) -> Result<VersionCompatibility, ProtocolError> {
    let Some((maj_str, min_str)) = peer_version.trim().split_once('.') else {
        return Err(ProtocolError::MalformedVersion(peer_version.to_owned()));
    };
    if min_str.contains('.') {
        return Err(ProtocolError::MalformedVersion(peer_version.to_owned()));
    }
    let peer_major: u32 = maj_str
        .parse()
        .map_err(|_| ProtocolError::MalformedVersion(peer_version.to_owned()))?;
    let peer_minor: u32 = min_str
        .parse()
        .map_err(|_| ProtocolError::MalformedVersion(peer_version.to_owned()))?;

    if peer_major != CONTROL_PROTOCOL_MAJOR {
        return Err(ProtocolError::IncompatibleMajorVersion {
            peer: peer_version.to_owned(),
            peer_major,
            supported_major: CONTROL_PROTOCOL_MAJOR,
        });
    }

    Ok(VersionCompatibility {
        peer_major,
        peer_minor,
        exact_match: peer_minor == CONTROL_PROTOCOL_MINOR,
    })
}

/// Storage health summary embedded in authenticated daemon status and MCP health responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageHealthSummary {
    pub sqlite_version: String,
    pub journal_mode: String,
    pub foreign_keys_enabled: bool,
    pub integrity_ok: bool,
    pub schema_version: u32,
}

/// Sanitized payload returned by `GET /control/v1/status` and MCP `daemon_health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatusPayload {
    pub instance_id: Uuid,
    pub control_protocol_version: String,
    pub http_addr: SocketAddr,
    pub credential_backend: CredentialBackendKind,
    pub credential_generation: u64,
    pub recovered_stale_instance: Option<Uuid>,
    pub rejected_connections: u64,
    pub storage: StorageHealthSummary,
    /// Explicit Phase 1B capability boundary disclosure (no unimplemented features claimed).
    pub capabilities: PhaseCapabilities,
}

/// Capabilities exposed by the running daemon. Newly added flags default to false.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseCapabilities {
    #[serde(default)]
    pub daily_reader_v1: bool,
    #[serde(default)]
    pub daily_reissue_v1: bool,
    #[serde(default)]
    pub overview_v1: bool,
    #[serde(default)]
    pub project_write_permits_v1: bool,
    pub singleton_daemon: bool,
    pub streamable_http_mcp: bool,
    pub stdio_bridge: bool,
    pub credential_rotation: bool,
    /// Reserved boundary for Phase 1C project-scoped memory & search isolation; false in Phase 1B.
    pub project_memory_crud: bool,
    #[serde(default)]
    pub memory_transactions: bool,
    #[serde(default)]
    pub clock_recovery_write_generation: bool,
}

/// Response returned by `POST /control/v1/token/rotate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotateTokenResponse {
    pub instance_id: Uuid,
    pub credential_backend: CredentialBackendKind,
    pub credential_generation: u64,
}

/// Response returned by `POST /control/v1/token/revoke` and `POST /control/v1/shutdown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlAckResponse {
    pub instance_id: Uuid,
    pub status: String,
}

/// Local receipt published after shutdown work finishes and before the singleton lock is released.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownOutcome {
    pub instance_id: Uuid,
    pub data_dir_id: String,
    pub failures: Vec<ShutdownFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownFailure {
    HttpDrain,
    EndpointCleanup,
    WalCheckpoint,
    StorageShutdown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compatibility_allows_minor_drift_and_rejects_major_mismatch() {
        let exact =
            check_version_compatibility(CONTROL_PROTOCOL_VERSION).expect("local version valid");
        assert!(exact.exact_match);

        let newer_minor = check_version_compatibility("1.6").expect("1.6 compatible");
        assert_eq!(newer_minor.peer_major, 1);
        assert_eq!(newer_minor.peer_minor, 6);
        assert!(!newer_minor.exact_match);
        let older_minor = check_version_compatibility("1.4").expect("1.4 compatible");
        assert_eq!(older_minor.peer_minor, 4);
        assert!(!older_minor.exact_match);

        let major_err = check_version_compatibility("2.0").expect_err("2.0 incompatible");
        assert_eq!(major_err.code(), ErrorCode::Unsupported);

        assert!(check_version_compatibility("0.9").is_err());
        assert!(check_version_compatibility("1").is_err());
        assert!(check_version_compatibility("1.0.0").is_err());
        assert!(check_version_compatibility("abc").is_err());
    }
}
