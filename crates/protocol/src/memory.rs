use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::identity::{AgentId, MemoryId, PrincipalId, ProjectId, Revision, SessionId};

pub const MAX_TITLE_BYTES: usize = 128;
pub const MAX_BODY_BYTES: usize = 4096;
pub const MAX_TAGS: usize = 8;
pub const MAX_TAG_BYTES: usize = 32;
pub const MAX_EVIDENCE_BYTES: usize = 256;
pub const MAX_REASON_BYTES: usize = 256;
pub const MAX_KEY_BYTES: usize = 128;
pub const MAX_PAGE_SIZE: u16 = 16;
pub const MAX_RESULT_JSON_BYTES: usize = 12 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Working,
    Project,
    Decision,
    Experience,
    Preference,
}

impl MemoryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Project => "project",
            Self::Decision => "decision",
            Self::Experience => "experience",
            Self::Preference => "preference",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryContent {
    /// Nonblank title, at most 128 UTF-8 bytes.
    pub title: String,
    /// Nonblank body, at most 4096 UTF-8 bytes.
    pub body: String,
    /// At most eight distinct tags, each at most 32 UTF-8 bytes.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Opaque untrusted reference, at most 256 UTF-8 bytes.
    pub evidence_ref: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMemory {
    #[schemars(with = "String")]
    pub project_id: ProjectId,
    pub idempotency_key: String,
    /// Bind this request before sending; after clock recovery it is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_generation: Option<i64>,
    pub kind: MemoryKind,
    pub content: MemoryContent,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Omit to keep, null to clear, or use a string to replace the reference.
    #[serde(
        default,
        deserialize_with = "present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub evidence_ref: Option<Option<String>>,
}

fn present_nullable<'de, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(value).map(Some)
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMemory {
    #[schemars(with = "String")]
    pub project_id: ProjectId,
    #[schemars(with = "String")]
    pub memory_id: MemoryId,
    pub expected_revision: Revision,
    pub idempotency_key: String,
    /// Bind this request before sending; after clock recovery it is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_generation: Option<i64>,
    pub patch: MemoryPatch,
    /// Nonblank edit reason, at most 256 UTF-8 bytes.
    pub reason: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetMemory {
    #[schemars(with = "String")]
    pub project_id: ProjectId,
    #[schemars(with = "String")]
    pub memory_id: MemoryId,
    pub revision: Option<Revision>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMemories {
    #[schemars(with = "String")]
    pub project_id: ProjectId,
    #[schemars(with = "Option<String>")]
    pub after_memory_id: Option<MemoryId>,
    /// Defaults to eight and allows up to sixteen.
    pub limit: Option<u16>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListRevisions {
    #[schemars(with = "String")]
    pub project_id: ProjectId,
    #[schemars(with = "String")]
    pub memory_id: MemoryId,
    pub before_revision: Option<Revision>,
    /// Defaults to eight and allows up to sixteen.
    pub limit: Option<u16>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryReceipt {
    pub memory_id: MemoryId,
    pub revision: Revision,
    pub committed_at_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RevisionSummary {
    pub revision: Revision,
    pub principal_id: PrincipalId,
    pub agent_id: AgentId,
    pub session_id: SessionId,
    pub source_kind: String,
    pub verification_status: String,
    pub committed_at_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub project_id: ProjectId,
    pub memory_id: MemoryId,
    pub kind: MemoryKind,
    pub status: String,
    pub current_revision: Revision,
    pub source: RevisionSummary,
    pub content: MemoryContent,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MemorySummary {
    pub memory_id: MemoryId,
    pub kind: MemoryKind,
    pub title: String,
    pub status: String,
    pub revision: Revision,
    pub committed_at_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MemoryPage {
    pub items: Vec<MemorySummary>,
    pub next_after_memory_id: Option<MemoryId>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RevisionPage {
    pub items: Vec<RevisionSummary>,
    pub next_before_revision: Option<Revision>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchMemory {
    #[schemars(with = "String")]
    pub project_id: ProjectId,
    /// One to eight literal terms, separated by whitespace, at most 128 UTF-8 bytes.
    pub query: String,
    /// Opaque next cursor for this project and query. Pages are not a long-lived snapshot.
    pub cursor: Option<String>,
    /// Defaults to eight and allows up to sixteen.
    pub limit: Option<u16>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MemorySearchHit {
    pub memory_id: MemoryId,
    pub kind: MemoryKind,
    pub title: String,
    pub source: RevisionSummary,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MemorySearchPage {
    pub items: Vec<MemorySearchHit>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeMemoryState {
    #[schemars(with = "String")]
    pub project_id: ProjectId,
    #[schemars(with = "String")]
    pub memory_id: MemoryId,
    pub expected_revision: Revision,
    pub idempotency_key: String,
    /// Bind the value discovered before sending; required after clock recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_generation: Option<i64>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckpointReference {
    #[schemars(with = "String")]
    pub memory_id: MemoryId,
    pub revision: Revision,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteCheckpoint {
    #[schemars(with = "String")]
    pub project_id: ProjectId,
    pub idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_generation: Option<i64>,
    pub title: String,
    #[serde(default)]
    pub completed: Vec<String>,
    #[serde(default)]
    pub remaining: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    pub evidence_ref: Option<String>,
    pub git_sha: Option<String>,
    #[serde(default)]
    pub references: Vec<CheckpointReference>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CheckpointSummary {
    pub memory_id: MemoryId,
    pub title: String,
    pub source: RevisionSummary,
    pub references: Vec<CheckpointReference>,
}
