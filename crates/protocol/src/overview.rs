use std::num::NonZeroU64;

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::{
    CONTROL_PROTOCOL_VERSION, CredentialBackendKind, DaemonStatusPayload, EndpointMetadata,
    PREVIOUS_CONTROL_PROTOCOL_VERSION, write_guard::WriteOperation,
};

pub const OVERVIEW_VERSION: u64 = 1;
pub const OVERVIEW_SCHEMA_VERSION: u32 = 14;
pub const OVERVIEW_LEGACY_SCHEMA_VERSION: u32 = 13;
pub const MAX_OVERVIEW_STDIN_BYTES: usize = 32 * 1024;
pub const MAX_OVERVIEW_PATH_BYTES: usize = 4096;
pub const MAX_OVERVIEW_REQUEST_BYTES: usize = 2048;
pub const MAX_OVERVIEW_RESPONSE_BYTES: usize = 8192;
pub const MAX_OVERVIEW_OUTPUT_BYTES: usize = 12 * 1024;
pub const OVERVIEW_CREDENTIAL_SCAN_LIMIT: usize = 33;
pub const OVERVIEW_CREDENTIAL_COUNT_MAX: u32 = 32;
pub const MAX_PARTIAL_REASONS: usize = 12;
pub const WORKSPACE_PROOF_DOMAIN: &[u8] = b"mnemosyne/e2/native/v1\0";

/// Parses strictly canonical lowercase hyphenated non-nil UUID strings (`8-4-4-4-12`).
pub fn parse_nonzero_canonical_uuid(text: &str) -> Option<Uuid> {
    if text.len() != 36 {
        return None;
    }
    let id = Uuid::parse_str(text).ok()?;
    if id.is_nil() {
        return None;
    }
    let mut lower = [0_u8; 36];
    (id.hyphenated().encode_lower(&mut lower) == text).then_some(id)
}

pub fn is_lowercase_hex_64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn deserialize_nonzero_canonical_uuid<'de, D: Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
    let text = String::deserialize(d)?;
    parse_nonzero_canonical_uuid(&text)
        .ok_or_else(|| serde::de::Error::custom("expected non-zero lowercase hyphenated UUID"))
}

/// Requires an explicit JSON key (whose value may be `null` or `T`), rejecting omitted fields.
fn deserialize_explicit_option<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d)
}

fn deserialize_hex_64<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let text = String::deserialize(d)?;
    if !is_lowercase_hex_64(&text) {
        return Err(serde::de::Error::custom(
            "expected 64 lowercase hexadecimal characters",
        ));
    }
    Ok(text)
}

/// Builds the domain-separated input bytes hashed with SHA-256 to form `workspace_proof`.
pub fn encode_workspace_proof_input(
    request_id: Uuid,
    project_id: Uuid,
    workspace_id: Uuid,
    canonical_path: &str,
    object_key: &str,
) -> Option<Vec<u8>> {
    let path_len = u32::try_from(canonical_path.len()).ok()?;
    let key_len = u32::try_from(object_key.len()).ok()?;
    let total = WORKSPACE_PROOF_DOMAIN
        .len()
        .checked_add(16 * 3)?
        .checked_add(4 * 2)?
        .checked_add(canonical_path.len())?
        .checked_add(object_key.len())?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(WORKSPACE_PROOF_DOMAIN);
    out.extend_from_slice(request_id.as_bytes());
    out.extend_from_slice(project_id.as_bytes());
    out.extend_from_slice(workspace_id.as_bytes());
    out.extend_from_slice(&path_len.to_be_bytes());
    out.extend_from_slice(canonical_path.as_bytes());
    out.extend_from_slice(&key_len.to_be_bytes());
    out.extend_from_slice(object_key.as_bytes());
    Some(out)
}

/// Allowed backends for E.2 overview (`file` or `os_keyring` only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewBackend {
    File,
    OsKeyring,
}

impl OverviewBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::OsKeyring => "os_keyring",
        }
    }

    pub const fn to_backend_kind(self) -> CredentialBackendKind {
        match self {
            Self::File => CredentialBackendKind::ProtectedSecretFile,
            Self::OsKeyring => CredentialBackendKind::OsKeyring,
        }
    }

    pub const fn from_backend_kind(kind: CredentialBackendKind) -> Option<Self> {
        match kind {
            CredentialBackendKind::ProtectedSecretFile => Some(Self::File),
            CredentialBackendKind::OsKeyring => Some(Self::OsKeyring),
            CredentialBackendKind::EnvOverride => None,
        }
    }
}

/// Exact stdin input object for `mnemosyne [--json] overview --stdin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewStdinInput {
    pub version: u64,
    pub data_dir: String,
    pub runtime_dir: String,
    pub backend: OverviewBackend,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub expected_instance: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub project_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub workspace_id: Uuid,
    pub workspace_root: String,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub principal_id: Uuid,
}

impl OverviewStdinInput {
    pub fn parse_strict(raw: &[u8]) -> Result<Self, &'static str> {
        if raw.len() > MAX_OVERVIEW_STDIN_BYTES {
            return Err("stdin exceeds 32768 bytes");
        }
        let text = std::str::from_utf8(raw).map_err(|_| "stdin is not valid UTF-8")?;
        // Serde's derived struct decoder also accepts positional arrays.
        if !text.trim_start().starts_with('{') {
            return Err("invalid overview stdin JSON object");
        }
        let parsed: Self =
            serde_json::from_str(text).map_err(|_| "invalid overview stdin JSON object")?;
        parsed.validate_static()?;
        Ok(parsed)
    }

    pub fn validate_static(&self) -> Result<(), &'static str> {
        if self.version != OVERVIEW_VERSION {
            return Err("unsupported overview stdin version");
        }
        for path in [&self.data_dir, &self.runtime_dir, &self.workspace_root] {
            if path.is_empty()
                || path.len() > MAX_OVERVIEW_PATH_BYTES
                || path.chars().any(char::is_control)
            {
                return Err("invalid path string constraint");
            }
        }
        Ok(())
    }
}

/// Request payload for `POST /control/v1/overview` (<= 2048 bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewRequest {
    pub version: u64,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub request_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub expected_instance: Uuid,
    pub expected_generation: NonZeroU64,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub project_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub workspace_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub principal_id: Uuid,
    #[serde(deserialize_with = "deserialize_hex_64")]
    pub workspace_proof: String,
}

/// Response payload for `POST /control/v1/overview` (<= 8192 bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewResponse {
    pub version: u64,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub request_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub instance_id: Uuid,
    pub credential_generation: u64,
    pub facts: ServerFacts,
}

impl OverviewResponse {
    pub fn decode_and_validate(
        raw: &[u8],
        expected_request_id: Uuid,
        expected_instance: Uuid,
        expected_generation: u64,
    ) -> Result<Self, &'static str> {
        if raw.len() > MAX_OVERVIEW_RESPONSE_BYTES {
            return Err("overview response exceeds 8192 bytes");
        }
        let text = std::str::from_utf8(raw).map_err(|_| "overview response is not valid UTF-8")?;
        let resp: Self =
            serde_json::from_str(text).map_err(|_| "invalid overview response JSON")?;
        // Derived struct decoders also accept positional arrays. Require objects throughout.
        let wire: serde_json::Value = serde_json::from_str(text).map_err(|_| "invalid response")?;
        if serde_json::to_value(&resp).map_err(|_| "invalid response")? != wire {
            return Err("noncanonical overview response shape");
        }
        resp.validate(expected_request_id, expected_instance, expected_generation)?;
        Ok(resp)
    }

    pub fn validate(
        &self,
        expected_request_id: Uuid,
        expected_instance: Uuid,
        expected_generation: u64,
    ) -> Result<(), &'static str> {
        if self.version != OVERVIEW_VERSION
            || self.credential_generation == 0
            || self.request_id != expected_request_id
            || self.instance_id != expected_instance
            || self.credential_generation != expected_generation
        {
            return Err("overview response correlation mismatch");
        }
        self.facts.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewProjectState {
    Registered,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewWorkspaceState {
    Matched,
    Mismatch,
    Absent,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewSubjectState {
    Agent,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewGrantState {
    Read,
    Write,
    None,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewOtherGrants {
    Yes,
    No,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewCountState {
    Known,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewCredentials {
    pub state: OverviewCountState,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub active: Option<u32>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub expired: Option<u32>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub revoked: Option<u32>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub undetermined: Option<u32>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub pending: Option<u32>,
}

impl OverviewCredentials {
    pub const fn unknown() -> Self {
        Self {
            state: OverviewCountState::Unknown,
            active: None,
            expired: None,
            revoked: None,
            undetermined: None,
            pending: None,
        }
    }

    pub fn validate(&self, clock: OverviewClockState) -> Result<(), &'static str> {
        match self.state {
            OverviewCountState::Unknown => {
                if self.active.is_some()
                    || self.expired.is_some()
                    || self.revoked.is_some()
                    || self.undetermined.is_some()
                    || self.pending.is_some()
                {
                    return Err("unknown credentials state must have null counts");
                }
                Ok(())
            }
            OverviewCountState::Known => {
                let (Some(active), Some(expired), Some(revoked), Some(undetermined), Some(pending)) = (
                    self.active,
                    self.expired,
                    self.revoked,
                    self.undetermined,
                    self.pending,
                ) else {
                    return Err("known credentials state requires all five counts");
                };
                let committed = active
                    .checked_add(expired)
                    .and_then(|n| n.checked_add(revoked))
                    .and_then(|n| n.checked_add(undetermined))
                    .ok_or("credential count overflow")?;
                if committed > OVERVIEW_CREDENTIAL_COUNT_MAX
                    || pending > OVERVIEW_CREDENTIAL_COUNT_MAX
                {
                    return Err("credential counts exceed bounded scan limit");
                }
                if clock == OverviewClockState::Unknown && (active != 0 || expired != 0) {
                    return Err("unavailable clock cannot classify active or expired credentials");
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewProtectionState {
    Enabled,
    Disabled,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewClockState {
    Available,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewPermitState {
    NotApplicable,
    Unknown,
    NoneVisible,
    Inactive,
    Expired,
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewPermitOperation {
    pub op: WriteOperation,
    pub left: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewPermit {
    pub state: OverviewPermitState,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub writes_left: Option<u32>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub logical_bytes_left: Option<u32>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub per_write_limit: Option<u32>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub remaining_ms_at_sample: Option<u64>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub operations: Option<Vec<OverviewPermitOperation>>,
}

fn is_feasible_v13_active_permit_budget(
    writes_left: u32,
    logical_bytes_left: u32,
    per_write_limit: u32,
    operations: &[OverviewPermitOperation],
    sum_left: u32,
) -> bool {
    let Ok(op_count) = u32::try_from(operations.len()) else {
        return false;
    };
    let Ok(zero_ops) = u32::try_from(operations.iter().filter(|item| item.left == 0).count())
    else {
        return false;
    };

    for max_writes in 1_u32.max(writes_left)..=32 {
        if operations.iter().any(|item| item.left > max_writes) {
            continue;
        }
        let used_writes = max_writes - writes_left;
        let Some(total_capacity) = op_count.checked_mul(max_writes) else {
            continue;
        };
        let Some(max_possible_used) = total_capacity.checked_sub(sum_left) else {
            continue;
        };
        if used_writes < zero_ops || used_writes > max_possible_used {
            continue;
        }
        let Some(raw_byte_cap) = max_writes.checked_mul(per_write_limit) else {
            continue;
        };
        let max_total_cap = 262_144_u32.min(raw_byte_cap);
        if used_writes == 0 {
            if (per_write_limit..=max_total_cap).contains(&logical_bytes_left) {
                return true;
            }
        } else if let Some(max_remaining_bytes) = max_total_cap.checked_sub(used_writes)
            && logical_bytes_left <= max_remaining_bytes
        {
            return true;
        }
    }
    false
}

impl OverviewPermit {
    pub const fn state_only(state: OverviewPermitState) -> Self {
        Self {
            state,
            writes_left: None,
            logical_bytes_left: None,
            per_write_limit: None,
            remaining_ms_at_sample: None,
            operations: None,
        }
    }

    pub fn validate(
        &self,
        grant: OverviewGrantState,
        protection: OverviewProtectionState,
        clock: OverviewClockState,
        credentials: &OverviewCredentials,
    ) -> Result<(), &'static str> {
        match protection {
            OverviewProtectionState::Disabled => {
                if self.state != OverviewPermitState::NotApplicable {
                    return Err("disabled protection requires not_applicable permit state");
                }
            }
            OverviewProtectionState::Enabled => {
                if self.state == OverviewPermitState::NotApplicable {
                    return Err("enabled protection cannot report not_applicable permit state");
                }
                if clock == OverviewClockState::Unknown
                    && self.state != OverviewPermitState::Unknown
                {
                    return Err("enabled protection without clock requires unknown permit state");
                }
            }
            OverviewProtectionState::Unknown => {
                return Err("permit object must be null when protection is unknown");
            }
        }

        if self.state != OverviewPermitState::Active {
            if self.writes_left.is_some()
                || self.logical_bytes_left.is_some()
                || self.per_write_limit.is_some()
                || self.remaining_ms_at_sample.is_some()
                || self.operations.is_some()
            {
                return Err("non-active permit must have null budget fields");
            }
            let open_disclosable_row = matches!(
                self.state,
                OverviewPermitState::Inactive | OverviewPermitState::Expired
            ) || (self.state == OverviewPermitState::Unknown
                && clock == OverviewClockState::Available);
            if open_disclosable_row {
                if clock != OverviewClockState::Available || grant != OverviewGrantState::Write {
                    return Err("disclosable open permit requires available clock and write grant");
                }
                if credentials.state == OverviewCountState::Known {
                    let non_revoked = credentials
                        .active
                        .unwrap_or(0)
                        .saturating_add(credentials.expired.unwrap_or(0))
                        .saturating_add(credentials.undetermined.unwrap_or(0));
                    if non_revoked == 0 {
                        return Err(
                            "disclosable open permit contradicts zero non-revoked credentials",
                        );
                    }
                }
            }
            return Ok(());
        }

        if protection != OverviewProtectionState::Enabled
            || clock != OverviewClockState::Available
            || grant != OverviewGrantState::Write
        {
            return Err(
                "active permit requires enabled protection, available clock, and write grant",
            );
        }

        if credentials.state == OverviewCountState::Known && credentials.active.unwrap_or(0) == 0 {
            return Err("active permit contradicts zero active credentials");
        }

        let (
            Some(writes_left),
            Some(logical_bytes_left),
            Some(per_write_limit),
            Some(remaining_ms_at_sample),
            Some(operations),
        ) = (
            self.writes_left,
            self.logical_bytes_left,
            self.per_write_limit,
            self.remaining_ms_at_sample,
            self.operations.as_ref(),
        )
        else {
            return Err("active permit requires all five detail fields");
        };

        if writes_left > 32
            || !(1..=16_384).contains(&per_write_limit)
            || logical_bytes_left > 262_144.min(32 * per_write_limit)
            || !(1..=1_800_000).contains(&remaining_ms_at_sample)
            || !(1..=6).contains(&operations.len())
        {
            return Err("active permit budget field out of v13 bounds");
        }

        if operations
            .windows(2)
            .any(|pair| pair[0].op.code() >= pair[1].op.code())
        {
            return Err("active permit operations must be strictly ordered and unique");
        }

        let mut sum_left = 0_u32;
        for item in operations {
            if item.left > 32 {
                return Err("active permit operation remaining writes exceeds 32");
            }
            sum_left = sum_left
                .checked_add(item.left)
                .ok_or("operation left sum overflow")?;
        }
        if sum_left < writes_left
            || !is_feasible_v13_active_permit_budget(
                writes_left,
                logical_bytes_left,
                per_write_limit,
                operations,
                sum_left,
            )
        {
            return Err("active permit budget arithmetic contradicts v13 constraints");
        }

        Ok(())
    }
}

/// Sanitized server-authoritative facts returned inside `POST /control/v1/overview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerFacts {
    pub project: OverviewProjectState,
    pub workspace: OverviewWorkspaceState,
    pub subject: OverviewSubjectState,
    pub grant: OverviewGrantState,
    pub other_grants: OverviewOtherGrants,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub credentials: Option<OverviewCredentials>,
    pub protection: OverviewProtectionState,
    pub clock: OverviewClockState,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub permit: Option<OverviewPermit>,
}

impl ServerFacts {
    pub const fn missing_target(
        project: OverviewProjectState,
        workspace: OverviewWorkspaceState,
        subject: OverviewSubjectState,
    ) -> Self {
        Self {
            project,
            workspace,
            subject,
            grant: OverviewGrantState::Unknown,
            other_grants: OverviewOtherGrants::Unknown,
            credentials: None,
            protection: OverviewProtectionState::Unknown,
            clock: OverviewClockState::Unknown,
            permit: None,
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.project == OverviewProjectState::Missing
            && self.workspace != OverviewWorkspaceState::Absent
        {
            return Err("missing project must report absent workspace");
        }

        if self.project == OverviewProjectState::Missing
            || self.subject == OverviewSubjectState::Missing
        {
            if self.grant != OverviewGrantState::Unknown
                || self.other_grants != OverviewOtherGrants::Unknown
                || self.credentials.is_some()
                || self.protection != OverviewProtectionState::Unknown
                || self.clock != OverviewClockState::Unknown
                || self.permit.is_some()
            {
                return Err("missing project or subject must leave dependent fields unknown/null");
            }
            return Ok(());
        }

        if self.grant == OverviewGrantState::Unknown
            || self.other_grants == OverviewOtherGrants::Unknown
            || self.protection == OverviewProtectionState::Unknown
        {
            return Err("present project and subject require resolved grant and protection");
        }

        let Some(credentials) = &self.credentials else {
            return Err("present project and subject require credentials summary");
        };
        credentials.validate(self.clock)?;

        let Some(permit) = &self.permit else {
            return Err("present project and subject require permit summary");
        };
        permit.validate(self.grant, self.protection, self.clock, credentials)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewResultKind {
    Complete,
    Partial,
    Unavailable,
    Invalid,
}

impl OverviewResultKind {
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Complete => 0,
            Self::Unavailable => 1,
            Self::Invalid => 2,
            Self::Partial => 3,
        }
    }
}

/// Fatal unavailability reason codes (§5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewFatalReason {
    RuntimeUnavailable,
    Timeout,
    Interrupted,
    UnsafeTarget,
    EnvironmentOverride,
    PublicationUnverified,
    TargetChanged,
    CredentialUnavailable,
    AuthenticationFailed,
    Forbidden,
    Conflict,
    Busy,
    Unsupported,
    Unhealthy,
    Unreachable,
    StorageUnavailable,
    InvalidResponse,
}

impl OverviewFatalReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RuntimeUnavailable => "runtime_unavailable",
            Self::Timeout => "timeout",
            Self::Interrupted => "interrupted",
            Self::UnsafeTarget => "unsafe_target",
            Self::EnvironmentOverride => "environment_override",
            Self::PublicationUnverified => "publication_unverified",
            Self::TargetChanged => "target_changed",
            Self::CredentialUnavailable => "credential_unavailable",
            Self::AuthenticationFailed => "authentication_failed",
            Self::Forbidden => "forbidden",
            Self::Conflict => "conflict",
            Self::Busy => "busy",
            Self::Unsupported => "unsupported",
            Self::Unhealthy => "unhealthy",
            Self::Unreachable => "unreachable",
            Self::StorageUnavailable => "storage_unavailable",
            Self::InvalidResponse => "invalid_response",
        }
    }
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "runtime_unavailable" => Some(Self::RuntimeUnavailable),
            "timeout" => Some(Self::Timeout),
            "interrupted" => Some(Self::Interrupted),
            "unsafe_target" => Some(Self::UnsafeTarget),
            "environment_override" => Some(Self::EnvironmentOverride),
            "publication_unverified" => Some(Self::PublicationUnverified),
            "target_changed" => Some(Self::TargetChanged),
            "credential_unavailable" => Some(Self::CredentialUnavailable),
            "authentication_failed" => Some(Self::AuthenticationFailed),
            "forbidden" => Some(Self::Forbidden),
            "conflict" => Some(Self::Conflict),
            "busy" => Some(Self::Busy),
            "unsupported" => Some(Self::Unsupported),
            "unhealthy" => Some(Self::Unhealthy),
            "unreachable" => Some(Self::Unreachable),
            "storage_unavailable" => Some(Self::StorageUnavailable),
            "invalid_response" => Some(Self::InvalidResponse),
            _ => None,
        }
    }
}

/// Validate the pinned status without tightening the shared status DTO for older clients.
pub fn validate_overview_status(
    raw: &[u8],
    expected_endpoint: &EndpointMetadata,
) -> Result<(), OverviewFatalReason> {
    if raw.len() > MAX_OVERVIEW_RESPONSE_BYTES {
        return Err(OverviewFatalReason::InvalidResponse);
    }
    let text = std::str::from_utf8(raw).map_err(|_| OverviewFatalReason::InvalidResponse)?;
    let status: DaemonStatusPayload =
        serde_json::from_str(text).map_err(|_| OverviewFatalReason::InvalidResponse)?;

    if status.credential_generation == 0
        || status.instance_id != expected_endpoint.instance_id
        || status.http_addr != expected_endpoint.http_addr
        || status.credential_backend != expected_endpoint.credential_backend
        || status.credential_generation != expected_endpoint.credential_generation
        || status.control_protocol_version != expected_endpoint.control_protocol_version
        || status
            .recovered_stale_instance
            .is_some_and(|id| id.is_nil() || id == status.instance_id)
    {
        return Err(OverviewFatalReason::InvalidResponse);
    }

    let sqlite_ver = status.storage.sqlite_version.trim();
    let journal = status.storage.journal_mode.as_str();
    if sqlite_ver.is_empty()
        || status.storage.sqlite_version.len() > 64
        || status.storage.sqlite_version.chars().any(char::is_control)
        || journal.is_empty()
        || journal.len() > 32
        || journal.chars().any(char::is_control)
    {
        return Err(OverviewFatalReason::InvalidResponse);
    }

    let is_current = status.control_protocol_version == CONTROL_PROTOCOL_VERSION;
    let is_legacy = status.control_protocol_version == PREVIOUS_CONTROL_PROTOCOL_VERSION;
    if (!is_current && !is_legacy)
        || !status.capabilities.singleton_daemon
        || !status.capabilities.project_write_permits_v1
        || !status.capabilities.overview_v1
        || (is_current
            && (!status.capabilities.daily_reader_v1 || !status.capabilities.daily_reissue_v1))
        || (is_legacy
            && (status.capabilities.daily_reader_v1 || status.capabilities.daily_reissue_v1))
    {
        return Err(OverviewFatalReason::Unsupported);
    }

    // Typed parsing rejects duplicates. Round-tripping also catches ignored fields,
    // missing nullable keys, noncanonical UUIDs and positional arrays.
    let wire: serde_json::Value =
        serde_json::from_str(text).map_err(|_| OverviewFatalReason::InvalidResponse)?;
    let expected_wire =
        serde_json::to_value(&status).map_err(|_| OverviewFatalReason::InvalidResponse)?;
    // Legacy 1.4 servers omit the newly added 1.5 capability flags; strip them when comparing.
    let matches_wire = if is_legacy {
        let mut normalized = expected_wire;
        if let Some(caps) = normalized
            .get_mut("capabilities")
            .and_then(serde_json::Value::as_object_mut)
            && wire
                .get("capabilities")
                .and_then(serde_json::Value::as_object)
                .is_some_and(|w| {
                    !w.contains_key("daily_reader_v1") && !w.contains_key("daily_reissue_v1")
                })
        {
            caps.remove("daily_reader_v1");
            caps.remove("daily_reissue_v1");
        }
        normalized == wire
    } else {
        expected_wire == wire
    };
    if !matches_wire {
        return Err(OverviewFatalReason::InvalidResponse);
    }
    let expects_rotation = status.credential_backend != CredentialBackendKind::EnvOverride;
    if !status.capabilities.streamable_http_mcp
        || !status.capabilities.stdio_bridge
        || status.capabilities.credential_rotation != expects_rotation
        || status.capabilities.project_memory_crud
        || !status.capabilities.memory_transactions
        || !status.capabilities.clock_recovery_write_generation
    {
        return Err(OverviewFatalReason::InvalidResponse);
    }

    if !status.storage.integrity_ok
        || !status.storage.foreign_keys_enabled
        || !journal.eq_ignore_ascii_case("wal")
    {
        return Err(OverviewFatalReason::Unhealthy);
    }
    let expected_schema = if is_current {
        OVERVIEW_SCHEMA_VERSION
    } else {
        OVERVIEW_LEGACY_SCHEMA_VERSION
    };
    if status.storage.schema_version != expected_schema {
        return Err(OverviewFatalReason::Unsupported);
    }
    Ok(())
}

/// Partial observation reason codes (§5.1–5.2, 12 total).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewPartialReason {
    ClockUnknown,
    CredentialLimit,
    CredentialTimeUnknown,
    FilesUnverified,
    OtherGrants,
    PendingIssuance,
    PermitUnknown,
    ProjectMissing,
    ReceiptUnverified,
    RoleMismatch,
    SubjectMissing,
    WorkspaceUnverified,
}

impl OverviewPartialReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClockUnknown => "clock_unknown",
            Self::CredentialLimit => "credential_limit",
            Self::CredentialTimeUnknown => "credential_time_unknown",
            Self::FilesUnverified => "files_unverified",
            Self::OtherGrants => "other_grants",
            Self::PendingIssuance => "pending_issuance",
            Self::PermitUnknown => "permit_unknown",
            Self::ProjectMissing => "project_missing",
            Self::ReceiptUnverified => "receipt_unverified",
            Self::RoleMismatch => "role_mismatch",
            Self::SubjectMissing => "subject_missing",
            Self::WorkspaceUnverified => "workspace_unverified",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewInstanceMatch {
    Matched,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewStorageState {
    Healthy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewStorageSection {
    pub state: OverviewStorageState,
    pub schema: u32,
    pub integrity: bool,
    pub foreign_keys: bool,
    pub wal: bool,
}

impl OverviewStorageSection {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.state != OverviewStorageState::Healthy
            || (self.schema != OVERVIEW_SCHEMA_VERSION
                && self.schema != OVERVIEW_LEGACY_SCHEMA_VERSION)
            || !self.integrity
            || !self.foreign_keys
            || !self.wal
        {
            return Err("overview storage section must represent a healthy v13/v14 WAL database");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewServerSection {
    pub instance: OverviewInstanceMatch,
    pub control: String,
    pub backend: OverviewBackend,
    pub storage: OverviewStorageSection,
    pub facts: ServerFacts,
}

impl OverviewServerSection {
    pub fn validate(&self) -> Result<(), &'static str> {
        let valid_pair = (self.control == CONTROL_PROTOCOL_VERSION
            && self.storage.schema == OVERVIEW_SCHEMA_VERSION)
            || (self.control == PREVIOUS_CONTROL_PROTOCOL_VERSION
                && self.storage.schema == OVERVIEW_LEGACY_SCHEMA_VERSION);
        if self.instance != OverviewInstanceMatch::Matched || !valid_pair {
            return Err(
                "overview server section requires matched instance and paired control/schema",
            );
        }
        self.storage.validate()?;
        self.facts.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewReceiptState {
    Absent,
    Matched,
    Other,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewClientKind {
    Codex,
    Antigravity,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewRoleKind {
    Read,
    Write,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverviewFilesState {
    Matched,
    Drift,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewLocalSection {
    pub receipt: OverviewReceiptState,
    pub client: OverviewClientKind,
    pub role: OverviewRoleKind,
    pub files: OverviewFilesState,
}

impl OverviewLocalSection {
    pub const fn absent() -> Self {
        Self {
            receipt: OverviewReceiptState::Absent,
            client: OverviewClientKind::Unknown,
            role: OverviewRoleKind::Unknown,
            files: OverviewFilesState::Unknown,
        }
    }

    pub const fn other() -> Self {
        Self {
            receipt: OverviewReceiptState::Other,
            client: OverviewClientKind::Unknown,
            role: OverviewRoleKind::Unknown,
            files: OverviewFilesState::Unknown,
        }
    }

    pub const fn unknown() -> Self {
        Self {
            receipt: OverviewReceiptState::Unknown,
            client: OverviewClientKind::Unknown,
            role: OverviewRoleKind::Unknown,
            files: OverviewFilesState::Unknown,
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        match self.receipt {
            OverviewReceiptState::Matched => {
                if self.client == OverviewClientKind::Unknown
                    || self.role == OverviewRoleKind::Unknown
                {
                    return Err("matched receipt requires known client and role");
                }
                Ok(())
            }
            OverviewReceiptState::Absent
            | OverviewReceiptState::Other
            | OverviewReceiptState::Unknown => {
                if self.client != OverviewClientKind::Unknown
                    || self.role != OverviewRoleKind::Unknown
                    || self.files != OverviewFilesState::Unknown
                {
                    return Err("unmatched receipt must report unknown client, role, and files");
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlwaysUnknown {
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewUnobservedSection {
    pub app_loaded: AlwaysUnknown,
    pub approval: AlwaysUnknown,
    pub bridge: AlwaysUnknown,
    pub credential_possession: AlwaysUnknown,
}

impl OverviewUnobservedSection {
    pub const fn unknown() -> Self {
        Self {
            app_loaded: AlwaysUnknown::Unknown,
            approval: AlwaysUnknown::Unknown,
            bridge: AlwaysUnknown::Unknown,
            credential_possession: AlwaysUnknown::Unknown,
        }
    }
}

/// Frozen CLI output v1 for `mnemosyne [--json] overview --stdin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewCliReport {
    pub version: u64,
    pub result: OverviewResultKind,
    pub reasons: Vec<String>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub server: Option<OverviewServerSection>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub local: Option<OverviewLocalSection>,
    pub unobserved: OverviewUnobservedSection,
}

fn compute_partial_reasons(
    server: &OverviewServerSection,
    local: Option<&OverviewLocalSection>,
) -> Vec<&'static str> {
    let mut partial = Vec::new();
    if server.facts.project == OverviewProjectState::Missing {
        partial.push(OverviewPartialReason::ProjectMissing.as_str());
    } else if server.facts.workspace != OverviewWorkspaceState::Matched {
        partial.push(OverviewPartialReason::WorkspaceUnverified.as_str());
    }
    if server.facts.subject == OverviewSubjectState::Missing {
        partial.push(OverviewPartialReason::SubjectMissing.as_str());
    }
    if server.facts.project == OverviewProjectState::Registered
        && server.facts.subject == OverviewSubjectState::Agent
    {
        if server.facts.other_grants == OverviewOtherGrants::Yes {
            partial.push(OverviewPartialReason::OtherGrants.as_str());
        }
        if server.facts.clock == OverviewClockState::Unknown {
            partial.push(OverviewPartialReason::ClockUnknown.as_str());
        }
        if let Some(creds) = &server.facts.credentials {
            match creds.state {
                OverviewCountState::Unknown => {
                    partial.push(OverviewPartialReason::CredentialLimit.as_str());
                }
                OverviewCountState::Known => {
                    if creds.pending.unwrap_or(0) > 0 {
                        partial.push(OverviewPartialReason::PendingIssuance.as_str());
                    }
                    if creds.undetermined.unwrap_or(0) > 0 {
                        partial.push(OverviewPartialReason::CredentialTimeUnknown.as_str());
                    }
                }
            }
        }
        if let Some(permit) = &server.facts.permit
            && permit.state == OverviewPermitState::Unknown
        {
            partial.push(OverviewPartialReason::PermitUnknown.as_str());
        }
    }
    if let Some(local_section) = local {
        match local_section.receipt {
            OverviewReceiptState::Other | OverviewReceiptState::Unknown => {
                partial.push(OverviewPartialReason::ReceiptUnverified.as_str());
            }
            OverviewReceiptState::Matched => {
                if local_section.files != OverviewFilesState::Matched {
                    partial.push(OverviewPartialReason::FilesUnverified.as_str());
                }
                let role_matches = matches!(
                    (local_section.role, server.facts.grant),
                    (OverviewRoleKind::Read, OverviewGrantState::Read)
                        | (OverviewRoleKind::Write, OverviewGrantState::Write)
                );
                if !role_matches {
                    partial.push(OverviewPartialReason::RoleMismatch.as_str());
                }
            }
            OverviewReceiptState::Absent => {}
        }
    }

    partial.sort_unstable();
    partial.dedup();
    partial.truncate(MAX_PARTIAL_REASONS);
    partial
}

impl OverviewCliReport {
    pub fn invalid_input() -> Self {
        Self {
            version: OVERVIEW_VERSION,
            result: OverviewResultKind::Invalid,
            reasons: vec!["invalid_input".to_owned()],
            server: None,
            local: None,
            unobserved: OverviewUnobservedSection::unknown(),
        }
    }

    pub fn unavailable(reason: OverviewFatalReason) -> Self {
        Self {
            version: OVERVIEW_VERSION,
            result: OverviewResultKind::Unavailable,
            reasons: vec![reason.as_str().to_owned()],
            server: None,
            local: None,
            unobserved: OverviewUnobservedSection::unknown(),
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.version != OVERVIEW_VERSION {
            return Err("unsupported overview CLI report version");
        }
        match self.result {
            OverviewResultKind::Invalid => {
                if self.reasons.len() != 1
                    || self.reasons[0] != "invalid_input"
                    || self.server.is_some()
                    || self.local.is_some()
                {
                    return Err("invalid report shape mismatch");
                }
                Ok(())
            }
            OverviewResultKind::Unavailable => {
                if self.reasons.len() != 1
                    || OverviewFatalReason::parse(&self.reasons[0]).is_none()
                    || self.server.is_some()
                    || self.local.is_some()
                {
                    return Err("unavailable report shape mismatch");
                }
                Ok(())
            }
            OverviewResultKind::Complete | OverviewResultKind::Partial => {
                let Some(server) = &self.server else {
                    return Err("complete/partial report requires server section");
                };
                server.validate()?;
                let targets_matched = server.facts.project == OverviewProjectState::Registered
                    && server.facts.subject == OverviewSubjectState::Agent
                    && server.facts.workspace == OverviewWorkspaceState::Matched;
                if targets_matched != self.local.is_some() {
                    return Err("local section presence must match full server target match");
                }
                if let Some(local_section) = &self.local {
                    local_section.validate()?;
                }
                let expected = compute_partial_reasons(server, self.local.as_ref());
                let expected_result = if expected.is_empty() {
                    OverviewResultKind::Complete
                } else {
                    OverviewResultKind::Partial
                };
                if self.result != expected_result
                    || self.reasons.len() != expected.len()
                    || self
                        .reasons
                        .iter()
                        .zip(expected.iter())
                        .any(|(actual, exp)| actual != exp)
                {
                    return Err("report result or reasons contradict observed facts");
                }
                Ok(())
            }
        }
    }

    pub fn from_observations(
        server: OverviewServerSection,
        local: Option<OverviewLocalSection>,
    ) -> Result<Self, &'static str> {
        server.validate()?;
        let targets_matched = server.facts.project == OverviewProjectState::Registered
            && server.facts.subject == OverviewSubjectState::Agent
            && server.facts.workspace == OverviewWorkspaceState::Matched;
        if targets_matched != local.is_some() {
            return Err("local section presence must match full server target match");
        }
        if let Some(local_section) = &local {
            local_section.validate()?;
        }

        let partial = compute_partial_reasons(&server, local.as_ref());
        let result = if partial.is_empty() {
            OverviewResultKind::Complete
        } else {
            OverviewResultKind::Partial
        };

        let report = Self {
            version: OVERVIEW_VERSION,
            result,
            reasons: partial.into_iter().map(str::to_owned).collect(),
            server: Some(server),
            local,
            unobserved: OverviewUnobservedSection::unknown(),
        };
        report.validate()?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CONTROL_PROTOCOL_VERSION;
    use serde_json::json;

    fn sample_facts() -> ServerFacts {
        ServerFacts {
            project: OverviewProjectState::Registered,
            workspace: OverviewWorkspaceState::Matched,
            subject: OverviewSubjectState::Agent,
            grant: OverviewGrantState::Write,
            other_grants: OverviewOtherGrants::No,
            credentials: Some(OverviewCredentials {
                state: OverviewCountState::Known,
                active: Some(1),
                expired: Some(0),
                revoked: Some(0),
                undetermined: Some(0),
                pending: Some(0),
            }),
            protection: OverviewProtectionState::Enabled,
            clock: OverviewClockState::Available,
            permit: Some(OverviewPermit {
                state: OverviewPermitState::Active,
                writes_left: Some(1),
                logical_bytes_left: Some(11_537),
                per_write_limit: Some(8192),
                remaining_ms_at_sample: Some(96_000),
                operations: Some(vec![
                    OverviewPermitOperation {
                        op: WriteOperation::MemoryWrite,
                        left: 0,
                    },
                    OverviewPermitOperation {
                        op: WriteOperation::SessionCheckpoint,
                        left: 1,
                    },
                ]),
            }),
        }
    }

    #[test]
    fn golden_complete_report_matches_contract_key_set() {
        let report = OverviewCliReport::from_observations(
            OverviewServerSection {
                instance: OverviewInstanceMatch::Matched,
                control: CONTROL_PROTOCOL_VERSION.to_owned(),
                backend: OverviewBackend::File,
                storage: OverviewStorageSection {
                    state: OverviewStorageState::Healthy,
                    schema: OVERVIEW_SCHEMA_VERSION,
                    integrity: true,
                    foreign_keys: true,
                    wal: true,
                },
                facts: sample_facts(),
            },
            Some(OverviewLocalSection {
                receipt: OverviewReceiptState::Matched,
                client: OverviewClientKind::Codex,
                role: OverviewRoleKind::Write,
                files: OverviewFilesState::Matched,
            }),
        )
        .unwrap();

        assert_eq!(report.result.exit_code(), 0);
        let value = serde_json::to_value(&report).unwrap();
        let expected = json!({
            "version": 1,
            "result": "complete",
            "reasons": [],
            "server": {
                "instance": "matched",
                "control": "1.5",
                "backend": "file",
                "storage": {
                    "state": "healthy",
                    "schema": 14,
                    "integrity": true,
                    "foreign_keys": true,
                    "wal": true
                },
                "facts": {
                    "project": "registered",
                    "workspace": "matched",
                    "subject": "agent",
                    "grant": "write",
                    "other_grants": "no",
                    "credentials": {
                        "state": "known",
                        "active": 1,
                        "expired": 0,
                        "revoked": 0,
                        "undetermined": 0,
                        "pending": 0
                    },
                    "protection": "enabled",
                    "clock": "available",
                    "permit": {
                        "state": "active",
                        "writes_left": 1,
                        "logical_bytes_left": 11537,
                        "per_write_limit": 8192,
                        "remaining_ms_at_sample": 96000,
                        "operations": [
                            {"op": "memory_write", "left": 0},
                            {"op": "session_checkpoint", "left": 1}
                        ]
                    }
                }
            },
            "local": {"receipt": "matched", "client": "codex", "role": "write", "files": "matched"},
            "unobserved": {
                "app_loaded": "unknown",
                "approval": "unknown",
                "bridge": "unknown",
                "credential_possession": "unknown"
            }
        });
        assert_eq!(value, expected);
    }

    #[test]
    fn stdin_negative_fixtures_reject_duplicates_unknowns_nulls_trailing_and_bad_uuids() {
        let valid = r#"{"version":1,"data_dir":"/tmp/d","runtime_dir":"/tmp/r","backend":"file","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/tmp/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#;
        assert!(OverviewStdinInput::parse_strict(format!("  \n{valid}\t ").as_bytes()).is_ok());

        let oversized = vec![b' '; MAX_OVERVIEW_STDIN_BYTES + 1];
        let trailing = format!("{valid}{{}}");
        let invalid_cases: &[&[u8]] = &[
            // Oversized > 32768 B
            &oversized,
            // Invalid UTF-8
            b"\xff\xfe",
            // Duplicate key
            br#"{"version":1,"version":1,"data_dir":"/d","runtime_dir":"/r","backend":"file","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            // Unknown / selector / token fields
            br#"{"version":1,"data_dir":"/d","runtime_dir":"/r","backend":"file","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444","agent_credential":"55555555-5555-4555-8555-555555555555"}"#,
            // Trailing JSON object
            trailing.as_bytes(),
            // Null field
            br#"{"version":1,"data_dir":null,"runtime_dir":"/r","backend":"file","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            // Auto backend or hyphenated backend
            br#"{"version":1,"data_dir":"/d","runtime_dir":"/r","backend":"auto","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            br#"{"version":1,"data_dir":"/d","runtime_dir":"/r","backend":"os-keyring","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            // Nil UUID
            br#"{"version":1,"data_dir":"/d","runtime_dir":"/r","backend":"file","expected_instance":"00000000-0000-0000-0000-000000000000","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            // Uppercase UUID
            br#"{"version":1,"data_dir":"/d","runtime_dir":"/r","backend":"file","expected_instance":"AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            // Unhyphenated UUID
            br#"{"version":1,"data_dir":"/d","runtime_dir":"/r","backend":"file","expected_instance":"11111111111141118111111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            // Version != 1 or float version
            br#"{"version":2,"data_dir":"/d","runtime_dir":"/r","backend":"file","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            br#"{"version":1.0,"data_dir":"/d","runtime_dir":"/r","backend":"file","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
            // Control character in path
            br#"{"version":1,"data_dir":"/d\n","runtime_dir":"/r","backend":"file","expected_instance":"11111111-1111-4111-8111-111111111111","project_id":"22222222-2222-4222-8222-222222222222","workspace_id":"33333333-3333-4333-8333-333333333333","workspace_root":"/w","principal_id":"44444444-4444-4444-8444-444444444444"}"#,
        ];

        for (idx, raw) in invalid_cases.iter().enumerate() {
            assert!(
                OverviewStdinInput::parse_strict(raw).is_err(),
                "case {idx} must be rejected"
            );
        }
    }

    #[test]
    fn response_validation_rejects_contradictions_and_correlation_drift() {
        let req_id = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
        let inst_id = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
        let valid = OverviewResponse {
            version: 1,
            request_id: req_id,
            instance_id: inst_id,
            credential_generation: 3,
            facts: sample_facts(),
        };
        let encoded = serde_json::to_vec(&valid).unwrap();
        assert!(OverviewResponse::decode_and_validate(&encoded, req_id, inst_id, 3).is_ok());

        for (path, value) in [
            ("/facts/credentials/active", json!(0)),
            ("/facts/permit/logical_bytes_left", json!(262144)),
            ("/facts/permit/operations/0", json!(["memory_write", 0])),
            ("/facts/permit", json!({"state":"none_visible"})),
        ] {
            let mut wire = serde_json::to_value(&valid).unwrap();
            *wire.pointer_mut(path).unwrap() = value;
            assert!(
                OverviewResponse::decode_and_validate(
                    &serde_json::to_vec(&wire).unwrap(),
                    req_id,
                    inst_id,
                    3
                )
                .is_err(),
                "{path}"
            );
        }
        // Wrong correlation values
        assert!(
            OverviewResponse::decode_and_validate(&encoded, Uuid::new_v4(), inst_id, 3).is_err()
        );
        assert!(
            OverviewResponse::decode_and_validate(&encoded, req_id, Uuid::new_v4(), 3).is_err()
        );
        assert!(OverviewResponse::decode_and_validate(&encoded, req_id, inst_id, 4).is_err());

        // Oversized > 8192 B
        assert!(
            OverviewResponse::decode_and_validate(
                &vec![b' '; MAX_OVERVIEW_RESPONSE_BYTES + 1],
                req_id,
                inst_id,
                3
            )
            .is_err()
        );

        // Arithmetic contradiction: operation left sum < writes_left
        let mut bad_ops = valid.clone();
        bad_ops.facts.permit.as_mut().unwrap().writes_left = Some(2);
        assert!(bad_ops.validate(req_id, inst_id, 3).is_err());

        // Out-of-order or duplicate operations
        let mut unsorted = valid.clone();
        unsorted
            .facts
            .permit
            .as_mut()
            .unwrap()
            .operations
            .as_mut()
            .unwrap()
            .reverse();
        assert!(unsorted.validate(req_id, inst_id, 3).is_err());

        // Credential count > 32 under known state
        let mut overflow_creds = valid.clone();
        overflow_creds.facts.credentials.as_mut().unwrap().active = Some(33);
        assert!(overflow_creds.validate(req_id, inst_id, 3).is_err());

        // Non-active permit carrying residual numbers
        let mut non_active = valid.clone();
        non_active.facts.permit.as_mut().unwrap().state = OverviewPermitState::Expired;
        assert!(non_active.validate(req_id, inst_id, 3).is_err());

        // Missing project with non-absent workspace or residual permit
        let mut missing_leak = valid;
        missing_leak.facts.project = OverviewProjectState::Missing;
        assert!(missing_leak.validate(req_id, inst_id, 3).is_err());
    }

    #[test]
    fn partial_reasons_are_ascii_sorted_deduped_and_ignore_design_unobserved() {
        let mut facts = sample_facts();
        facts.other_grants = OverviewOtherGrants::Yes;
        facts.clock = OverviewClockState::Unknown;
        facts.credentials = Some(OverviewCredentials::unknown());
        facts.permit = Some(OverviewPermit::state_only(OverviewPermitState::Unknown));

        let report = OverviewCliReport::from_observations(
            OverviewServerSection {
                instance: OverviewInstanceMatch::Matched,
                control: CONTROL_PROTOCOL_VERSION.to_owned(),
                backend: OverviewBackend::OsKeyring,
                storage: OverviewStorageSection {
                    state: OverviewStorageState::Healthy,
                    schema: OVERVIEW_SCHEMA_VERSION,
                    integrity: true,
                    foreign_keys: true,
                    wal: true,
                },
                facts,
            },
            Some(OverviewLocalSection {
                receipt: OverviewReceiptState::Matched,
                client: OverviewClientKind::Antigravity,
                role: OverviewRoleKind::Read,
                files: OverviewFilesState::Drift,
            }),
        )
        .unwrap();

        assert!(report.validate().is_ok());
        let mut malformed = report.clone();
        malformed.reasons.clear();
        assert!(malformed.validate().is_err());
        malformed = report.clone();
        malformed.server.as_mut().unwrap().storage.wal = false;
        assert!(malformed.validate().is_err());
        assert_eq!(report.result, OverviewResultKind::Partial);
        assert_eq!(report.result.exit_code(), 3);
        assert_eq!(
            report.reasons,
            vec![
                "clock_unknown",
                "credential_limit",
                "files_unverified",
                "other_grants",
                "permit_unknown",
                "role_mismatch",
            ]
        );
    }
}
