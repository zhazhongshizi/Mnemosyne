use clap::{Args, Subcommand, ValueEnum};
use mnemosyne_protocol::identity::{
    AdminIdentityRequest, CredentialId, EvidenceVerification, MemoryId, PrincipalId, ProjectId,
    ReviewMemoryEvidence, Revision, Scope, WorkspaceId, WorkspaceLocation, WslMount,
};
use uuid::Uuid;

#[derive(Debug, Args)]
pub struct Location {
    /// Absolute path of the directory approved for registration or lookup.
    path: String,
    /// Distribution label for an explicit Windows-host WSL drive-mount mapping.
    #[arg(long, requires = "wsl_mount_root")]
    wsl_distro: Option<String>,
    #[arg(long, requires = "wsl_distro")]
    wsl_mount_root: Option<String>,
}

impl From<Location> for WorkspaceLocation {
    fn from(value: Location) -> Self {
        Self {
            path: value.path,
            wsl: value
                .wsl_distro
                .zip(value.wsl_mount_root)
                .map(|(distro, mount_root)| WslMount { distro, mount_root }),
        }
    }
}

#[derive(Debug, Clone, ValueEnum)]
pub enum ScopeArg {
    Read,
    Write,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ReviewStatus {
    Verified,
    Stale,
    Retracted,
}

#[derive(Debug, Subcommand)]
pub enum IdentityAction {
    CreateProject {
        name: String,
    },
    GetProject {
        project_id: Uuid,
    },
    RegisterWorkspace {
        project_id: Uuid,
        #[command(flatten)]
        location: Location,
    },
    LookupWorkspace {
        #[command(flatten)]
        location: Location,
    },
    UnbindWorkspace {
        workspace_id: Uuid,
    },
    /// Clear one confirmed, soft-deleted target in an isolated synthetic test database.
    PurgeMemory {
        project_id: Uuid,
        memory_id: Uuid,
        expected_revision: Revision,
        #[arg(long)]
        write_generation: i64,
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        synthetic_data: bool,
    },
    /// Read the committed logical tombstone without retrying deletion.
    MemoryPurgeStatus {
        project_id: Uuid,
        memory_id: Uuid,
    },
    ReviewMemoryEvidence {
        project_id: Uuid,
        memory_id: Uuid,
        expected_revision: Revision,
        review_id: Uuid,
        #[arg(value_enum)]
        verification_status: ReviewStatus,
        evidence_ref: String,
        #[arg(long)]
        expected_review_event: Option<i64>,
        #[arg(long)]
        write_generation: i64,
        #[arg(long)]
        confirm: bool,
    },
    MemoryEvidenceStatus {
        project_id: Uuid,
        memory_id: Uuid,
        revision: Revision,
    },
    CreateAgent,
    /// Preview the server-observed UTC and credential impact. Read it before confirming.
    ClockRecoveryPreview,
    /// Apply a reviewed preview once. On uncertain outcome use clock-recovery-status.
    ClockRecoveryCommit {
        recovery_id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
    /// Read the committed recovery event without attempting recovery again.
    ClockRecoveryStatus {
        #[arg(long)]
        recovery_id: Option<Uuid>,
    },
    IssueCredential {
        principal_id: Uuid,
        #[arg(long, default_value_t = 86_400)]
        ttl_seconds: u32,
    },
    /// Inspect one issuance without accessing or changing the provider.
    AgentIssuanceStatus {
        credential_id: Uuid,
    },
    /// Page outstanding issuances and retained cleanup receipts for an Agent.
    ListAgentIssuances {
        principal_id: Uuid,
        #[arg(long)]
        after_credential_id: Option<Uuid>,
    },
    /// Explicitly clean a recorded, unissued ordinary Agent credential slot.
    CleanupAgentIssuance {
        credential_id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
    RevokeCredential {
        credential_id: Uuid,
    },
    ListAgentCredentials {
        principal_id: Uuid,
        #[arg(long)]
        after_credential_id: Option<Uuid>,
    },
    Grant {
        principal_id: Uuid,
        project_id: Uuid,
        #[arg(value_enum)]
        scope: ScopeArg,
    },
    RemoveGrant {
        principal_id: Uuid,
        project_id: Uuid,
    },
}

impl From<IdentityAction> for AdminIdentityRequest {
    fn from(value: IdentityAction) -> Self {
        match value {
            IdentityAction::CreateProject { name } => Self::CreateProject { name },
            IdentityAction::GetProject { project_id } => Self::GetProject {
                project_id: ProjectId(project_id),
            },
            IdentityAction::RegisterWorkspace {
                project_id,
                location,
            } => Self::RegisterWorkspace {
                project_id: ProjectId(project_id),
                location: location.into(),
            },
            IdentityAction::LookupWorkspace { location } => Self::LookupWorkspace {
                location: location.into(),
            },
            IdentityAction::UnbindWorkspace { workspace_id } => Self::UnbindWorkspace {
                workspace_id: WorkspaceId(workspace_id),
            },
            IdentityAction::PurgeMemory {
                project_id,
                memory_id,
                expected_revision,
                write_generation,
                confirm,
                synthetic_data,
            } => Self::PurgeMemory {
                project_id: ProjectId(project_id),
                memory_id: MemoryId(memory_id),
                expected_revision,
                write_generation,
                confirm,
                synthetic_data,
            },
            IdentityAction::MemoryPurgeStatus {
                project_id,
                memory_id,
            } => Self::MemoryPurgeStatus {
                project_id: ProjectId(project_id),
                memory_id: MemoryId(memory_id),
            },
            IdentityAction::ReviewMemoryEvidence {
                project_id,
                memory_id,
                expected_revision,
                review_id,
                verification_status,
                evidence_ref,
                expected_review_event,
                write_generation,
                confirm,
            } => Self::ReviewMemoryEvidence {
                review: ReviewMemoryEvidence {
                    project_id: ProjectId(project_id),
                    memory_id: MemoryId(memory_id),
                    expected_revision,
                    review_id,
                    verification_status: match verification_status {
                        ReviewStatus::Verified => EvidenceVerification::Verified,
                        ReviewStatus::Stale => EvidenceVerification::Stale,
                        ReviewStatus::Retracted => EvidenceVerification::Retracted,
                    },
                    evidence_ref,
                    expected_review_event,
                    write_generation,
                    confirm,
                },
            },
            IdentityAction::MemoryEvidenceStatus {
                project_id,
                memory_id,
                revision,
            } => Self::MemoryEvidenceStatus {
                project_id: ProjectId(project_id),
                memory_id: MemoryId(memory_id),
                revision,
            },
            IdentityAction::CreateAgent => Self::CreateAgent,
            IdentityAction::ClockRecoveryPreview => Self::ClockRecoveryPreview,
            IdentityAction::ClockRecoveryCommit {
                recovery_id,
                confirm,
            } => Self::ClockRecoveryCommit {
                recovery_id,
                confirm,
            },
            IdentityAction::ClockRecoveryStatus { recovery_id } => {
                Self::ClockRecoveryStatus { recovery_id }
            }
            IdentityAction::IssueCredential {
                principal_id,
                ttl_seconds,
            } => Self::IssueCredential {
                principal_id: PrincipalId(principal_id),
                ttl_seconds,
            },
            IdentityAction::AgentIssuanceStatus { credential_id } => Self::AgentIssuanceStatus {
                credential_id: CredentialId(credential_id),
            },
            IdentityAction::ListAgentIssuances {
                principal_id,
                after_credential_id,
            } => Self::ListAgentIssuances {
                principal_id: PrincipalId(principal_id),
                after_credential_id: after_credential_id.map(CredentialId),
            },
            IdentityAction::CleanupAgentIssuance {
                credential_id,
                confirm,
            } => Self::CleanupAgentIssuance {
                credential_id: CredentialId(credential_id),
                confirm,
            },
            IdentityAction::RevokeCredential { credential_id } => Self::RevokeCredential {
                credential_id: CredentialId(credential_id),
            },
            IdentityAction::ListAgentCredentials {
                principal_id,
                after_credential_id,
            } => Self::ListAgentCredentials {
                principal_id: PrincipalId(principal_id),
                after_credential_id: after_credential_id.map(CredentialId),
            },
            IdentityAction::Grant {
                principal_id,
                project_id,
                scope,
            } => Self::SetGrant {
                principal_id: PrincipalId(principal_id),
                project_id: ProjectId(project_id),
                scope: Some(match scope {
                    ScopeArg::Read => Scope::Read,
                    ScopeArg::Write => Scope::Write,
                }),
            },
            IdentityAction::RemoveGrant {
                principal_id,
                project_id,
            } => Self::SetGrant {
                principal_id: PrincipalId(principal_id),
                project_id: ProjectId(project_id),
                scope: None,
            },
        }
    }
}
