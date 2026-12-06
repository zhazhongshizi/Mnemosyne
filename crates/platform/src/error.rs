use std::{error::Error, fmt, path::PathBuf};

use mnemosyne_protocol::{ErrorCode, ProtocolError};

/// Typed errors produced at the Platform Abstraction Layer (PAL) boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformError {
    InvalidArgument(String),
    AlreadyLocked(PathBuf),
    PermissionTooBroad { path: PathBuf, detail: String },
    SymlinkRejected(PathBuf),
    InsecureCredentialStorage(String),
    CredentialNotFound(String),
    InvalidCredentialFormat(String),
    EndpointNotFound(PathBuf),
    Protocol(ProtocolError),
    PathMapping(String),
    Io { context: String, detail: String },
}

impl PlatformError {
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidArgument(_) | Self::InvalidCredentialFormat(_) | Self::PathMapping(_) => {
                ErrorCode::InvalidArgument
            }
            Self::AlreadyLocked(_) => ErrorCode::Conflict,
            Self::PermissionTooBroad { .. }
            | Self::SymlinkRejected(_)
            | Self::InsecureCredentialStorage(_) => ErrorCode::Forbidden,
            Self::CredentialNotFound(_) => ErrorCode::Unauthenticated,
            Self::EndpointNotFound(_) => ErrorCode::Unavailable,
            Self::Protocol(p) => p.code(),
            Self::Io { .. } => ErrorCode::Internal,
        }
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => write!(f, "invalid platform argument: {msg}"),
            Self::AlreadyLocked(path) => write!(
                f,
                "another mnemosyne daemon already holds the exclusive OS lock on {}",
                path.display()
            ),
            Self::PermissionTooBroad { path, detail } => write!(
                f,
                "refusing path with overly permissive permissions/ACL ({}): {detail}",
                path.display()
            ),
            Self::SymlinkRejected(path) => write!(
                f,
                "refusing symbolic link or reparse point in protected path: {}",
                path.display()
            ),
            Self::InsecureCredentialStorage(detail) => {
                write!(
                    f,
                    "no secure credential storage backend available: {detail}"
                )
            }
            Self::CredentialNotFound(detail) => {
                write!(
                    f,
                    "authentication credential not found or revoked: {detail}"
                )
            }
            Self::InvalidCredentialFormat(detail) => {
                write!(f, "invalid credential format: {detail}")
            }
            Self::EndpointNotFound(path) => {
                write!(
                    f,
                    "daemon endpoint discovery file not found at {}",
                    path.display()
                )
            }
            Self::Protocol(err) => fmt::Display::fmt(err, f),
            Self::PathMapping(detail) => write!(f, "workspace path mapping failed: {detail}"),
            Self::Io { context, detail } => write!(f, "{context}: {detail}"),
        }
    }
}

impl Error for PlatformError {}

impl From<ProtocolError> for PlatformError {
    fn from(value: ProtocolError) -> Self {
        Self::Protocol(value)
    }
}
