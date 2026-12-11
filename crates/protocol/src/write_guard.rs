use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::identity::{CredentialId, PrincipalId, ProjectId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteOperation {
    MemoryWrite,
    SessionCheckpoint,
    MemoryUpdate,
    MemoryArchive,
    MemoryDelete,
    MemoryReactivate,
}

impl WriteOperation {
    pub const fn code(self) -> u8 {
        match self {
            Self::MemoryWrite => 1,
            Self::SessionCheckpoint => 2,
            Self::MemoryUpdate => 3,
            Self::MemoryArchive => 4,
            Self::MemoryDelete => 5,
            Self::MemoryReactivate => 6,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MemoryWrite => "memory_write",
            Self::SessionCheckpoint => "session_checkpoint",
            Self::MemoryUpdate => "memory_update",
            Self::MemoryArchive => "memory_archive",
            Self::MemoryDelete => "memory_delete",
            Self::MemoryReactivate => "memory_reactivate",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationLimit {
    pub operation: WriteOperation,
    pub max_writes: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueWritePermit {
    pub project_id: ProjectId,
    pub principal_id: PrincipalId,
    pub credential_id: CredentialId,
    pub issue_request_id: Uuid,
    pub expected_auth_version: i64,
    pub expected_write_generation: i64,
    pub ttl_ms: i64,
    pub run_deadline_ms: i64,
    pub max_writes: u32,
    pub max_bytes_per_write: u32,
    pub max_total_bytes: u32,
    pub operations: Vec<OperationLimit>,
}
