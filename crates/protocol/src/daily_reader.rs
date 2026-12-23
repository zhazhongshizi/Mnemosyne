use std::num::NonZeroU64;

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::overview::{is_lowercase_hex_64, parse_nonzero_canonical_uuid};

pub const DAILY_READER_VERSION: u64 = 1;
pub const DAILY_REISSUE_VERSION: u64 = 1;
pub const DAILY_READER_CONTROL_PATH: &str = "/control/v1/daily-reader";
pub const DAILY_REISSUE_CONTROL_PATH: &str = "/control/v1/daily-reissue";
pub const MAX_DAILY_READER_REQUEST_BYTES: usize = 2048;
pub const MAX_DAILY_READER_RESPONSE_BYTES: usize = 4096;
pub const MAX_DAILY_REISSUE_REQUEST_BYTES: usize = 2048;
pub const MAX_DAILY_REISSUE_RESPONSE_BYTES: usize = 4096;
pub const DEFAULT_READER_TTL_SECONDS: u32 = 86_400;
pub const MAX_READER_TTL_SECONDS: u32 = 86_400;
pub const DELIVERY_BINDING_DOMAIN: &[u8] = b"mnemosyne/reader-delivery/v1\0";

fn deserialize_nonzero_canonical_uuid<'de, D: Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
    let text = String::deserialize(d)?;
    parse_nonzero_canonical_uuid(&text)
        .ok_or_else(|| serde::de::Error::custom("expected non-zero lowercase hyphenated UUID"))
}

fn deserialize_optional_nonzero_canonical_uuid<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Uuid>, D::Error> {
    let opt = Option::<String>::deserialize(d)?;
    match opt {
        None => Ok(None),
        Some(text) => parse_nonzero_canonical_uuid(&text)
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("expected non-zero lowercase hyphenated UUID")),
    }
}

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

/// Builds the domain-separated input bytes hashed with SHA-256 to produce an opaque
/// internal read-only delivery binding (client label is kept strictly at delivery layer).
pub fn encode_delivery_binding_input(
    project_id: Uuid,
    workspace_id: Uuid,
    principal_id: Uuid,
    workspace_object_key: &str,
) -> Option<Vec<u8>> {
    let key_len = u32::try_from(workspace_object_key.len()).ok()?;
    let total = DELIVERY_BINDING_DOMAIN
        .len()
        .checked_add(16 * 3)?
        .checked_add(4)?
        .checked_add(workspace_object_key.len())?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(DELIVERY_BINDING_DOMAIN);
    out.extend_from_slice(project_id.as_bytes());
    out.extend_from_slice(workspace_id.as_bytes());
    out.extend_from_slice(principal_id.as_bytes());
    out.extend_from_slice(&key_len.to_be_bytes());
    out.extend_from_slice(workspace_object_key.as_bytes());
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyReaderRequest {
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
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub credential_id: Uuid,
    #[serde(deserialize_with = "deserialize_hex_64")]
    pub workspace_proof: String,
    #[serde(deserialize_with = "deserialize_hex_64")]
    pub delivery_binding: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DailyReaderStatus {
    Active,
    Expired,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DailyReaderCredentialKind {
    Legacy,
    ScopedReader,
    Unknown,
}

pub const DAILY_READER_REASONS: &[&str] = &[
    "auth_deadline_exceeded",
    "binding_mismatch",
    "clock_unknown",
    "credential_backend_mismatch",
    "credential_time_anomaly",
    "issuance_collision",
    "other_active_credential",
    "other_grants",
    "pending_issuance",
    "permit_mismatch",
    "project_missing",
    "reader_expired",
    "reader_missing",
    "reader_revoked",
    "reader_time_ambiguous",
    "scope_mismatch",
    "subject_missing",
    "verifier_mismatch",
    "workspace_mismatch",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyReaderFacts {
    pub status: DailyReaderStatus,
    pub credential_kind: DailyReaderCredentialKind,
    pub reissue_eligible: bool,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub remaining_ms_at_sample: Option<u64>,
    pub reasons: Vec<String>,
}

impl DailyReaderFacts {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.reasons.len() > DAILY_READER_REASONS.len() {
            return Err("too many daily reader reasons");
        }
        for r in &self.reasons {
            if !DAILY_READER_REASONS.contains(&r.as_str()) {
                return Err("unknown daily reader reason");
            }
        }
        if self.reasons.windows(2).any(|w| w[0] >= w[1]) {
            return Err("daily reader reasons must be strictly sorted and unique");
        }
        match self.status {
            DailyReaderStatus::Active => {
                if self.credential_kind == DailyReaderCredentialKind::Unknown
                    || self.remaining_ms_at_sample.is_none_or(|ms| ms == 0)
                    || !self.reasons.is_empty()
                {
                    return Err("active daily reader facts inconsistent");
                }
            }
            DailyReaderStatus::Expired => {
                if self.credential_kind == DailyReaderCredentialKind::Unknown
                    || self.remaining_ms_at_sample.is_some()
                    || self.reasons != ["reader_expired"]
                {
                    return Err("expired daily reader facts inconsistent");
                }
            }
            DailyReaderStatus::Blocked => {
                if self.reissue_eligible
                    || self.remaining_ms_at_sample.is_some()
                    || self.reasons.is_empty()
                {
                    return Err("blocked daily reader facts inconsistent");
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyReaderResponse {
    pub version: u64,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub request_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub instance_id: Uuid,
    pub credential_generation: u64,
    pub facts: DailyReaderFacts,
}

impl DailyReaderResponse {
    pub fn decode_and_validate(
        raw: &[u8],
        expected_request_id: Uuid,
        expected_instance: Uuid,
        expected_generation: u64,
    ) -> Result<Self, &'static str> {
        if raw.len() > MAX_DAILY_READER_RESPONSE_BYTES {
            return Err("daily reader response exceeds limit");
        }
        let text =
            std::str::from_utf8(raw).map_err(|_| "daily reader response is not valid UTF-8")?;
        if !text.trim_start().starts_with('{') {
            return Err("daily reader response must be a JSON object");
        }
        let resp: Self =
            serde_json::from_str(text).map_err(|_| "invalid daily reader response JSON")?;
        let wire: serde_json::Value = serde_json::from_str(text).map_err(|_| "invalid JSON")?;
        if serde_json::to_value(&resp).map_err(|_| "invalid JSON")? != wire {
            return Err("noncanonical daily reader response shape");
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
        if self.version != DAILY_READER_VERSION
            || self.credential_generation == 0
            || self.request_id != expected_request_id
            || self.instance_id != expected_instance
            || self.credential_generation != expected_generation
        {
            return Err("daily reader response correlation mismatch");
        }
        self.facts.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DailyReissuePhase {
    Prepare,
    Commit,
    Status,
    CleanupUncommitted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyReissueRequest {
    pub version: u64,
    pub phase: DailyReissuePhase,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub request_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub operation_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub expected_instance: Uuid,
    pub expected_generation: NonZeroU64,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub project_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub workspace_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub principal_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub old_credential_id: Uuid,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_nonzero_canonical_uuid"
    )]
    pub new_credential_id: Option<Uuid>,
    #[serde(deserialize_with = "deserialize_hex_64")]
    pub workspace_proof: String,
    #[serde(deserialize_with = "deserialize_hex_64")]
    pub delivery_binding: String,
    #[serde(default)]
    pub requested_ttl_seconds: Option<u32>,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReissueDbState {
    Prepared,
    Committed,
    NotStarted,
    UncommittedIncomplete,
    UncommittedCleanupPending,
    UncommittedCleaned,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyReissueResponse {
    pub version: u64,
    pub phase: DailyReissuePhase,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub request_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub operation_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub instance_id: Uuid,
    pub credential_generation: u64,
    pub state: ReissueDbState,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub old_credential_id: Uuid,
    #[serde(deserialize_with = "deserialize_nonzero_canonical_uuid")]
    pub new_credential_id: Uuid,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub auth_version: Option<i64>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub approved_ttl_seconds: Option<u32>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub expires_at_ms: Option<i64>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub new_status: Option<DailyReaderStatus>,
    #[serde(deserialize_with = "deserialize_explicit_option")]
    pub old_revoked: Option<bool>,
}

impl DailyReissueResponse {
    pub fn decode_and_validate(
        raw: &[u8],
        expected_request_id: Uuid,
        expected_operation_id: Uuid,
        expected_instance: Uuid,
        expected_generation: u64,
        expected_phase: DailyReissuePhase,
    ) -> Result<Self, &'static str> {
        if raw.len() > MAX_DAILY_REISSUE_RESPONSE_BYTES {
            return Err("daily reissue response exceeds limit");
        }
        let text =
            std::str::from_utf8(raw).map_err(|_| "daily reissue response is not valid UTF-8")?;
        if !text.trim_start().starts_with('{') {
            return Err("daily reissue response must be a JSON object");
        }
        let resp: Self =
            serde_json::from_str(text).map_err(|_| "invalid daily reissue response JSON")?;
        let wire: serde_json::Value = serde_json::from_str(text).map_err(|_| "invalid JSON")?;
        if serde_json::to_value(&resp).map_err(|_| "invalid JSON")? != wire {
            return Err("noncanonical daily reissue response shape");
        }
        if resp.version != DAILY_REISSUE_VERSION
            || resp.phase != expected_phase
            || resp.request_id != expected_request_id
            || resp.operation_id != expected_operation_id
            || resp.instance_id != expected_instance
            || resp.credential_generation == 0
            || resp.credential_generation != expected_generation
            || resp.old_credential_id == resp.new_credential_id
        {
            return Err("daily reissue response correlation mismatch");
        }
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_reader_facts_validate_enforces_invariants() {
        let active = DailyReaderFacts {
            status: DailyReaderStatus::Active,
            credential_kind: DailyReaderCredentialKind::ScopedReader,
            reissue_eligible: true,
            remaining_ms_at_sample: Some(60_000),
            reasons: vec![],
        };
        assert!(active.validate().is_ok());

        let expired = DailyReaderFacts {
            status: DailyReaderStatus::Expired,
            credential_kind: DailyReaderCredentialKind::Legacy,
            reissue_eligible: true,
            remaining_ms_at_sample: None,
            reasons: vec!["reader_expired".to_owned()],
        };
        assert!(expired.validate().is_ok());

        let blocked = DailyReaderFacts {
            status: DailyReaderStatus::Blocked,
            credential_kind: DailyReaderCredentialKind::ScopedReader,
            reissue_eligible: false,
            remaining_ms_at_sample: None,
            reasons: vec!["reader_revoked".to_owned()],
        };
        assert!(blocked.validate().is_ok());

        let mut bad = blocked.clone();
        bad.reissue_eligible = true;
        assert!(bad.validate().is_err());

        let mut bad_unsorted = blocked;
        bad_unsorted.reasons = vec!["scope_mismatch".to_owned(), "clock_unknown".to_owned()];
        assert!(bad_unsorted.validate().is_err());
    }
}
