use std::io::Read;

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
    /// Enable the write-permit gate for this project.
    EnableProjectWriteProtection {
        project_id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
    /// Read an explicit IssueWritePermit JSON object from standard input.
    IssueProjectWritePermit,
    RevokeProjectWritePermit {
        project_id: Uuid,
        permit_id: Uuid,
    },
    ProjectWriteProtectionStatus {
        project_id: Uuid,
        #[arg(long)]
        principal_id: Option<Uuid>,
        #[arg(long, conflicts_with = "issue_request_id")]
        permit_id: Option<Uuid>,
        #[arg(long)]
        issue_request_id: Option<Uuid>,
    },
    /// Check the original idempotency key supplied on standard input.
    ProtectedWriteOutcome {
        project_id: Uuid,
        principal_id: Uuid,
        write_operation: String,
    },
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

fn read_control_input(max_bytes: u64) -> Result<String, &'static str> {
    let mut input = String::new();
    std::io::stdin()
        .lock()
        .take(max_bytes + 1)
        .read_to_string(&mut input)
        .map_err(|_| "invalid UTF-8 control input")?;
    if input.len() as u64 > max_bytes {
        return Err("control input is too large");
    }
    Ok(input)
}

impl TryFrom<IdentityAction> for AdminIdentityRequest {
    type Error = &'static str;

    fn try_from(value: IdentityAction) -> Result<Self, Self::Error> {
        Ok(match value {
            IdentityAction::EnableProjectWriteProtection {
                project_id,
                confirm,
            } => Self::EnableProjectWriteProtection {
                project_id: ProjectId(project_id),
                confirm,
            },
            IdentityAction::IssueProjectWritePermit => Self::IssueProjectWritePermit {
                permit: serde_json::from_str(&read_control_input(8192)?)
                    .map_err(|_| "invalid write permit JSON")?,
            },
            IdentityAction::RevokeProjectWritePermit {
                project_id,
                permit_id,
            } => Self::RevokeProjectWritePermit {
                project_id: ProjectId(project_id),
                permit_id,
            },
            IdentityAction::ProjectWriteProtectionStatus {
                project_id,
                principal_id,
                permit_id,
                issue_request_id,
            } => Self::ProjectWriteProtectionStatus {
                project_id: ProjectId(project_id),
                principal_id: principal_id.map(PrincipalId),
                permit_id,
                issue_request_id,
            },
            IdentityAction::ProtectedWriteOutcome {
                project_id,
                principal_id,
                write_operation,
            } => Self::ProtectedWriteOutcome {
                project_id: ProjectId(project_id),
                principal_id: PrincipalId(principal_id),
                write_operation: serde_json::from_value(serde_json::Value::String(write_operation))
                    .map_err(|_| "invalid canonical write operation")?,
                idempotency_key: read_control_input(
                    (mnemosyne_protocol::memory::MAX_KEY_BYTES + 2) as u64,
                )?
                .trim_end_matches(['\r', '\n'])
                .to_owned(),
            },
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
        })
    }
}
