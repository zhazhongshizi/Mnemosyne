use std::{error::Error, fmt};

use mnemosyne_platform::PlatformError;
use mnemosyne_protocol::ErrorCode;
use mnemosyne_storage::StorageError;

/// Typed errors returned during Daemon initialization, serving, and shutdown.
#[derive(Debug)]
pub enum DaemonError {
    Platform(PlatformError),
    Storage(StorageError),
    InvalidConfig(String),
    Io(String),
}

impl DaemonError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Platform(p) => p.code(),
            Self::Storage(s) => match s.code() {
                "INVALID_ARGUMENT" => ErrorCode::InvalidArgument,
                "CONFLICT" => ErrorCode::Conflict,
                "RATE_LIMITED" => ErrorCode::RateLimited,
                "UNSUPPORTED" => ErrorCode::Unsupported,
                "UNAVAILABLE" | "CANCELLED" => ErrorCode::Unavailable,
                _ => ErrorCode::Internal,
            },
            Self::InvalidConfig(_) => ErrorCode::InvalidArgument,
            Self::Io(_) => ErrorCode::Internal,
        }
    }
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Platform(p) => fmt::Display::fmt(p, f),
            Self::Storage(s) => fmt::Display::fmt(s, f),
            Self::InvalidConfig(msg) => write!(f, "invalid daemon configuration: {msg}"),
            Self::Io(msg) => write!(f, "daemon I/O error: {msg}"),
        }
    }
}

impl Error for DaemonError {}

impl From<PlatformError> for DaemonError {
    fn from(value: PlatformError) -> Self {
        Self::Platform(value)
    }
}

impl From<StorageError> for DaemonError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}
