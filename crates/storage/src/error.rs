use std::{error::Error, fmt, path::PathBuf, time::Duration};

use mnemosyne_protocol::identity::Revision;
use rusqlite::ErrorCode;

/// Canonical error categories for the Phase 1A storage validation layer.
///
/// Underlying driver types (`rusqlite::Error`) are mapped at the storage boundary
/// so upper layers depend only on domain-level semantics (ADR-003, PLAN §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    InvalidArgument(String),
    NotFound,
    Unauthenticated,
    ClockUnavailable,
    WritePermitRequired,
    WriteOperationDenied,
    WriteBudgetExceeded,
    CommitOutcomeUnknown,
    Forbidden,
    RevisionConflict {
        current_revision: Revision,
    },
    DatabaseAlreadyOwned(PathBuf),
    Backpressure {
        queue_capacity: usize,
    },
    ProjectRevisionCapacity {
        limit: u32,
    },
    QueueTimeout {
        waited: Duration,
    },
    ExecutionTimeout {
        limit: Duration,
    },
    Cancelled,
    WorkerClosed,
    WorkerPanicked,
    CheckpointIncomplete(crate::pragma::WalCheckpointStats),
    CheckpointFailed(Box<StorageError>),
    ShutdownFailures(Vec<StorageError>),
    RestoreCommittedButVerificationFailed(Box<StorageError>),
    Busy(String),
    ConstraintViolation(String),
    Conflict(String),
    MigrationFailed {
        version: u32,
        name: String,
        detail: String,
    },
    UnsupportedSchemaVersion {
        found: u32,
        max_supported: u32,
    },
    IntegrityFailure(String),
    Io(String),
    Engine {
        extended_code: Option<i32>,
        detail: String,
    },
}

impl StorageError {
    /// Maps storage errors to the unified Mnemosyne protocol error code vocabulary.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "INVALID_ARGUMENT",
            Self::NotFound => "NOT_FOUND",
            Self::Unauthenticated => "UNAUTHENTICATED",
            Self::Forbidden | Self::WritePermitRequired | Self::WriteOperationDenied => "FORBIDDEN",
            Self::RevisionConflict { .. } => "CONFLICT",
            Self::DatabaseAlreadyOwned(_) | Self::ConstraintViolation(_) | Self::Conflict(_) => {
                "CONFLICT"
            }
            Self::Backpressure { .. }
            | Self::ProjectRevisionCapacity { .. }
            | Self::WriteBudgetExceeded => "RATE_LIMITED",
            Self::QueueTimeout { .. }
            | Self::ExecutionTimeout { .. }
            | Self::ClockUnavailable
            | Self::CommitOutcomeUnknown
            | Self::WorkerClosed
            | Self::CheckpointIncomplete(_)
            | Self::Busy(_) => "UNAVAILABLE",
            Self::Cancelled => "CANCELLED",
            Self::UnsupportedSchemaVersion { .. } => "UNSUPPORTED",
            Self::MigrationFailed { .. }
            | Self::WorkerPanicked
            | Self::CheckpointFailed(_)
            | Self::ShutdownFailures(_)
            | Self::RestoreCommittedButVerificationFailed(_)
            | Self::IntegrityFailure(_)
            | Self::Io(_)
            | Self::Engine { .. } => "INTERNAL",
        }
    }

    pub(crate) fn from_rusqlite(err: rusqlite::Error) -> Self {
        match err {
            rusqlite::Error::SqliteFailure(ffi_err, message) => {
                let detail = message.unwrap_or_else(|| ffi_err.to_string());
                match ffi_err.code {
                    ErrorCode::ConstraintViolation => Self::ConstraintViolation(detail),
                    ErrorCode::OperationInterrupted => Self::Cancelled,
                    ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => Self::Busy(detail),
                    ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => {
                        Self::IntegrityFailure(detail)
                    }
                    _ => Self::Engine {
                        extended_code: Some(ffi_err.extended_code),
                        detail,
                    },
                }
            }
            other => Self::Engine {
                extended_code: None,
                detail: other.to_string(),
            },
        }
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => write!(f, "invalid storage argument: {msg}"),
            Self::NotFound => write!(f, "storage record does not exist"),
            Self::Unauthenticated => write!(f, "agent credential is no longer active"),
            Self::ClockUnavailable => write!(
                f,
                "trusted local time unavailable; check the host clock before reconciliation"
            ),
            Self::Forbidden => write!(f, "project scope denied"),
            Self::WritePermitRequired => write!(f, "active write permit required"),
            Self::WriteOperationDenied => write!(f, "operation is outside the write permit"),
            Self::WriteBudgetExceeded => write!(f, "write permit budget exceeded"),
            Self::CommitOutcomeUnknown => write!(f, "commit outcome unknown; reconcile read-only"),
            Self::RevisionConflict { current_revision } => {
                write!(f, "revision conflict (current revision {current_revision})")
            }
            Self::DatabaseAlreadyOwned(path) => {
                write!(
                    f,
                    "database is already owned by an active worker in this process: {}",
                    path.display()
                )
            }
            Self::Backpressure { queue_capacity } => {
                write!(
                    f,
                    "storage request rejected by bounded queue backpressure (capacity={queue_capacity})"
                )
            }
            Self::ProjectRevisionCapacity { limit } => {
                write!(f, "retained project revision limit reached (limit={limit})")
            }
            Self::QueueTimeout { waited } => {
                write!(
                    f,
                    "storage request expired while waiting in queue ({} ms)",
                    waited.as_millis()
                )
            }
            Self::ExecutionTimeout { limit } => {
                write!(
                    f,
                    "storage statement exceeded execution timeout ({} ms) and rolled back",
                    limit.as_millis()
                )
            }
            Self::Cancelled => write!(f, "storage request cancelled before commit"),
            Self::WorkerClosed => write!(f, "storage worker channel is closed"),
            Self::WorkerPanicked => write!(f, "storage worker failed to join cleanly"),
            Self::CheckpointIncomplete(stats) => write!(
                f,
                "WAL checkpoint incomplete (busy={}, frames={}/{})",
                stats.busy, stats.checkpointed_frames, stats.log_frames
            ),
            Self::CheckpointFailed(err) => write!(f, "WAL checkpoint failed: {err}"),
            Self::ShutdownFailures(errors) => {
                write!(f, "storage shutdown failed")?;
                for error in errors {
                    write!(f, ". {error}")?;
                }
                Ok(())
            }
            Self::RestoreCommittedButVerificationFailed(err) => write!(
                f,
                "restore committed, but destination verification failed: {err}"
            ),
            Self::Busy(detail) => write!(f, "sqlite database busy/locked: {detail}"),
            Self::ConstraintViolation(detail) => {
                write!(f, "sqlite constraint violation: {detail}")
            }
            Self::Conflict(detail) => {
                write!(f, "storage concurrency/idempotency conflict: {detail}")
            }
            Self::MigrationFailed {
                version,
                name,
                detail,
            } => write!(
                f,
                "schema migration v{version} ({name}) failed and rolled back: {detail}"
            ),
            Self::UnsupportedSchemaVersion {
                found,
                max_supported,
            } => write!(
                f,
                "database schema version {found} exceeds maximum supported version {max_supported}"
            ),
            Self::IntegrityFailure(detail) => write!(f, "sqlite integrity check failed: {detail}"),
            Self::Io(detail) => write!(f, "storage I/O error: {detail}"),
            Self::Engine {
                extended_code: Some(code),
                detail,
            } => write!(f, "sqlite engine error (code {code}): {detail}"),
            Self::Engine {
                extended_code: None,
                detail,
            } => write!(f, "sqlite engine error: {detail}"),
        }
    }
}

impl Error for StorageError {}
