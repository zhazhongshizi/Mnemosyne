use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! uuid_id {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);
    )+};
}

uuid_id!(
    ProjectId,
    WorkspaceId,
    PrincipalId,
    AgentId,
    SessionId,
    CredentialId,
    MemoryId
);

/// Starts at 1 for each memory and advances strictly on each committed revision.
pub type Revision = std::num::NonZeroU64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Read,
    Write,
}

impl Scope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceLocation {
    pub path: String,
    pub wsl: Option<WslMount>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WslMount {
    pub distro: String,
    pub mount_root: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdminIdentityRequest {
    EnableProjectWriteProtection {
        project_id: ProjectId,
        confirm: bool,
    },
    IssueProjectWritePermit {
        permit: crate::write_guard::IssueWritePermit,
    },
    RevokeProjectWritePermit {
        project_id: ProjectId,
        permit_id: Uuid,
    },
    ProjectWriteProtectionStatus {
        project_id: ProjectId,
        principal_id: Option<PrincipalId>,
        permit_id: Option<Uuid>,
        issue_request_id: Option<Uuid>,
    },
    ProtectedWriteOutcome {
        project_id: ProjectId,
        principal_id: PrincipalId,
        write_operation: crate::write_guard::WriteOperation,
        idempotency_key: String,
    },
    CreateProject {
        name: String,
    },
    GetProject {
        project_id: ProjectId,
    },
    RegisterWorkspace {
        project_id: ProjectId,
        location: WorkspaceLocation,
    },
    LookupWorkspace {
        location: WorkspaceLocation,
    },
    UnbindWorkspace {
        workspace_id: WorkspaceId,
    },
    CreateAgent,
    ReviewMemoryEvidence {
        review: ReviewMemoryEvidence,
    },
    MemoryEvidenceStatus {
        project_id: ProjectId,
        memory_id: MemoryId,
        revision: Revision,
    },
    PurgeMemory {
        project_id: ProjectId,
        memory_id: MemoryId,
        expected_revision: Revision,
        write_generation: i64,
        confirm: bool,
        #[serde(default)]
        synthetic_data: bool,
    },
    MemoryPurgeStatus {
        project_id: ProjectId,
        memory_id: MemoryId,
    },
    ClockRecoveryPreview,
    ClockRecoveryCommit {
        recovery_id: Uuid,
        confirm: bool,
    },
    ClockRecoveryStatus {
        recovery_id: Option<Uuid>,
    },
    IssueCredential {
        principal_id: PrincipalId,
        ttl_seconds: u32,
    },
    AgentIssuanceStatus {
        credential_id: CredentialId,
    },
    ListAgentIssuances {
        principal_id: PrincipalId,
        after_credential_id: Option<CredentialId>,
    },
    CleanupAgentIssuance {
        credential_id: CredentialId,
        confirm: bool,
    },
    ListAgentCredentials {
        principal_id: PrincipalId,
        after_credential_id: Option<CredentialId>,
    },
    RevokeCredential {
        credential_id: CredentialId,
    },
    SetGrant {
        principal_id: PrincipalId,
        project_id: ProjectId,
        scope: Option<Scope>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub project_id: ProjectId,
    pub name: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListProjects {
    /// Maximum number of readable projects to return (default 8).
    #[serde(default = "default_project_limit")]
    #[schemars(range(min = 1, max = 16))]
    pub limit: u16,
    /// Exclusive lower bound from the preceding page, in canonical UUID form.
    #[serde(
        default,
        deserialize_with = "project_cursor",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(
        with = "String",
        regex(pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
    )]
    pub after_project_id: Option<ProjectId>,
}

fn default_project_limit() -> u16 {
    8
}

fn project_cursor<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<ProjectId>, D::Error> {
    let text = String::deserialize(d)?;
    let id = Uuid::parse_str(&text)
        .ok()
        .filter(|id| id.to_string() == text)
        .ok_or_else(|| serde::de::Error::custom("expected a canonical project UUID"))?;
    Ok(Some(ProjectId(id)))
}

#[derive(Debug, Serialize)]
pub struct ProjectPage {
    pub items: Vec<ProjectInfo>,
    pub next_after_project_id: Option<ProjectId>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub workspace_id: WorkspaceId,
    pub project_id: ProjectId,
    pub canonical_path: String,
    pub environment: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentProject {
    pub project: ProjectInfo,
    pub principal_id: PrincipalId,
    pub agent_id: AgentId,
    pub session_id: SessionId,
    pub scope: Scope,
    #[serde(default)]
    pub write_generation: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialStatus {
    Active,
    Expired,
    Revoked,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentCredentialInfo {
    pub credential_id: CredentialId,
    pub principal_id: PrincipalId,
    pub credential_backend: crate::CredentialBackendKind,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub revoked_at_ms: Option<i64>,
    pub status: CredentialStatus,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentCredentialPage {
    pub items: Vec<AgentCredentialInfo>,
    pub next_after_credential_id: Option<CredentialId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentIssuanceState {
    Unknown,
    Incomplete,
    Committed,
    CleanupPending,
    Cleaned,
}

/// Admin-only, non-secret metadata. Committed is an issuance outcome, not a
/// statement that the credential is currently active or that a provider is available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentIssuanceInfo {
    pub credential_id: CredentialId,
    pub principal_id: Option<PrincipalId>,
    pub credential_backend: Option<crate::CredentialBackendKind>,
    pub data_dir_id: Option<String>,
    pub state: AgentIssuanceState,
    pub started_at_ms: Option<i64>,
    pub issued_at_ms: Option<i64>,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentIssuancePage {
    pub items: Vec<AgentIssuanceInfo>,
    pub next_after_credential_id: Option<CredentialId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockRecoveryReceipt {
    pub recovery_id: Uuid,
    pub previous_floor_ms: i64,
    pub accepted_wall_ms: i64,
    pub write_generation: i64,
    pub revoked_agents: i64,
    pub quarantined_receipts: i64,
    pub extended_blocks: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryPurgeTombstone {
    pub project_id: ProjectId,
    pub memory_id: MemoryId,
    pub actor_id: PrincipalId,
    pub occurred_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceVerification {
    Verified,
    Stale,
    Retracted,
}

impl EvidenceVerification {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Stale => "stale",
            Self::Retracted => "retracted",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewMemoryEvidence {
    pub project_id: ProjectId,
    pub memory_id: MemoryId,
    pub expected_revision: Revision,
    pub expected_review_event: Option<i64>,
    pub review_id: Uuid,
    pub verification_status: EvidenceVerification,
    pub evidence_ref: String,
    pub write_generation: i64,
    pub confirm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceReviewReceipt {
    pub event_id: i64,
    pub review_id: Uuid,
    pub memory_id: MemoryId,
    pub revision: Revision,
    pub administrator: PrincipalId,
    pub verification_status: EvidenceVerification,
    pub evidence_ref: String,
}
