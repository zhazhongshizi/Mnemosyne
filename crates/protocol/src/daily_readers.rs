//! Explicit v2 reader-set management. No implicit fallback to the singleton API.
//!
//! Both routes echo the typed request, including its workspace proof,
//! ordered member list, expected instance and administrator generation.
//! Prepare has no selectors for the operation. Subsequent phases must carry
//! the assigned pair (old selector only for remove). Only Commit and
//! CleanupUncommitted set confirm.

use crate::daily_reader::{DailyReaderFacts, DailyReaderStatus, DailyReissuePhase, ReissueDbState};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const QUERY_PATH: &str = "/control/v1/daily-readers";
pub const MANAGE_PATH: &str = "/control/v1/daily-readers/manage";
pub const VERSION: u64 = 1;
pub const MAX_REQUEST_BYTES: usize = 4096;
pub const MAX_RESPONSE_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderMember {
    pub principal_id: Uuid,
    pub credential_id: Uuid,
    pub delivery_binding: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderSet {
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub members: Vec<ReaderMember>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderMemberFacts {
    pub member: ReaderMember,
    pub facts: DailyReaderFacts,
    /// Original binding version, including for a revoked credential.
    pub auth_version: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderSetFacts {
    pub admitted: bool,
    pub members: Vec<ReaderMemberFacts>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReaderAction {
    Add {
        delivery_binding: String,
        requested_ttl_seconds: u32,
    },
    Reissue {
        expected_auth_version: i64,
        requested_ttl_seconds: u32,
    },
    Remove {
        expected_auth_version: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderChange {
    pub readers: ReaderSet,
    pub principal_id: Uuid,
    pub operation_id: Uuid,
    pub action: ReaderAction,
    pub phase: DailyReissuePhase,
    pub old_credential_id: Option<Uuid>,
    pub new_credential_id: Option<Uuid>,
    pub confirm: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderChangeResult {
    pub state: ReissueDbState,
    pub old_credential_id: Uuid,
    pub new_credential_id: Option<Uuid>,
    pub auth_version: Option<i64>,
    pub approved_ttl_seconds: Option<u32>,
    pub expires_at_ms: Option<i64>,
    pub new_status: Option<DailyReaderStatus>,
    pub old_revoked: Option<bool>,
}

use crate::overview::is_lowercase_hex_64;
use serde::de::DeserializeOwned;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderRequest<T> {
    pub version: u64,
    pub request_id: Uuid,
    pub expected_instance: Uuid,
    pub expected_generation: u64,
    pub workspace_proof: String,
    pub input: T,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderResponse<T, R> {
    pub request: ReaderRequest<T>,
    pub result: R,
}

/// Round-trip comparison rejects noncanonical UUIDs, absent nullable fields and
/// positional struct arrays. Typed deserialization rejects duplicate fields.
pub fn decode<T: DeserializeOwned + Serialize>(raw: &[u8], limit: usize) -> Option<T> {
    if raw.len() > limit {
        return None;
    }
    let value: T = serde_json::from_slice(raw).ok()?;
    let wire: serde_json::Value = serde_json::from_slice(raw).ok()?;
    (serde_json::to_value(&value).ok()? == wire).then_some(value)
}

impl ReaderSet {
    pub fn valid(&self) -> bool {
        !self.project_id.is_nil()
            && !self.workspace_id.is_nil()
            && (1..=2).contains(&self.members.len())
            && self.members.iter().all(|m| {
                !m.credential_id.is_nil()
                    && !m.principal_id.is_nil()
                    && is_lowercase_hex_64(&m.delivery_binding)
            })
            && self.members.windows(2).all(|m| {
                m[0].principal_id != m[1].principal_id
                    && m[0].credential_id != m[1].credential_id
                    && m[0].delivery_binding != m[1].delivery_binding
            })
    }
}

impl ReaderSetFacts {
    pub fn matches(&self, set: &ReaderSet) -> bool {
        set.valid()
            && self.members.len() == set.members.len()
            && self.members.iter().zip(&set.members).all(|(f, m)| {
                &f.member == m
                    && f.facts.validate().is_ok()
                    && f.auth_version.is_none_or(valid_version)
                    && (!self.admitted
                        || (f.auth_version.is_some()
                            && f.facts.credential_kind
                                == crate::daily_reader::DailyReaderCredentialKind::ScopedReader))
            })
    }
}
fn valid_version(v: i64) -> bool {
    (1..=9_007_199_254_740_991).contains(&v)
}
impl ReaderChange {
    pub fn valid(&self) -> bool {
        if !self.readers.valid()
            || self.operation_id.is_nil()
            || self.principal_id.is_nil()
            || self.confirm
                != matches!(
                    self.phase,
                    DailyReissuePhase::Commit | DailyReissuePhase::CleanupUncommitted
                )
        {
            return false;
        }
        let target = self
            .readers
            .members
            .iter()
            .find(|m| m.principal_id == self.principal_id);
        let ttl = |t| (1..=crate::daily_reader::MAX_READER_TTL_SECONDS).contains(&t);
        let action = match &self.action {
            ReaderAction::Add {
                delivery_binding,
                requested_ttl_seconds,
            } => {
                target.is_none()
                    && self.readers.members.len() == 1
                    && is_lowercase_hex_64(delivery_binding)
                    && ttl(*requested_ttl_seconds)
            }
            ReaderAction::Reissue {
                expected_auth_version,
                requested_ttl_seconds,
            } => {
                target.is_some()
                    && valid_version(*expected_auth_version)
                    && ttl(*requested_ttl_seconds)
            }
            ReaderAction::Remove {
                expected_auth_version,
            } => {
                target.is_some()
                    && self.readers.members.len() == 2
                    && valid_version(*expected_auth_version)
            }
        };
        action
            && if self.phase == DailyReissuePhase::Prepare {
                self.old_credential_id.is_none() && self.new_credential_id.is_none()
            } else {
                self.old_credential_id
                    .is_some_and(|id| self.ids_valid(id, self.new_credential_id))
            }
    }
    fn ids_valid(&self, old: Uuid, new: Option<Uuid>) -> bool {
        let fresh =
            |id: Uuid| !id.is_nil() && !self.readers.members.iter().any(|m| m.credential_id == id);
        !old.is_nil()
            && self
                .readers
                .members
                .iter()
                .find(|m| m.principal_id == self.principal_id)
                .map_or_else(|| fresh(old), |m| m.credential_id == old)
            && if matches!(self.action, ReaderAction::Remove { .. }) {
                new.is_none()
            } else {
                new.is_some_and(|n| n != old && fresh(n))
            }
    }
    pub fn prepared(&self) -> Self {
        Self {
            phase: DailyReissuePhase::Prepare,
            confirm: false,
            old_credential_id: None,
            new_credential_id: None,
            ..self.clone()
        }
    }
}
impl ReaderChangeResult {
    pub fn matches(&self, q: &ReaderChange) -> bool {
        use ReissueDbState::*;
        if !q.valid()
            || !q.ids_valid(self.old_credential_id, self.new_credential_id)
            || (q.phase != DailyReissuePhase::Prepare
                && (q.old_credential_id != Some(self.old_credential_id)
                    || q.new_credential_id != self.new_credential_id))
            || self.auth_version.is_some_and(|v| !valid_version(v))
        {
            return false;
        }
        let valid = match q.phase {
            DailyReissuePhase::Prepare => self.state == Prepared,
            DailyReissuePhase::Commit => self.state == Committed,
            DailyReissuePhase::CleanupUncommitted => {
                matches!(self.state, NotStarted | UncommittedCleaned)
            }
            DailyReissuePhase::Status => true,
        };
        let (auth, ttl) = match q.action {
            ReaderAction::Add {
                requested_ttl_seconds,
                ..
            } => (None, Some(requested_ttl_seconds)),
            ReaderAction::Reissue {
                expected_auth_version,
                requested_ttl_seconds,
            } => (Some(expected_auth_version), Some(requested_ttl_seconds)),
            ReaderAction::Remove {
                expected_auth_version,
            } => (Some(expected_auth_version), None),
        };
        valid
            && match self.state {
                Prepared | Committed => {
                    let committed = self.state == Committed;
                    let issued = committed && ttl.is_some();
                    auth.map_or_else(
                        || self.auth_version.is_some() == committed,
                        |v| self.auth_version == Some(v),
                    ) && ttl.map_or_else(
                        || self.approved_ttl_seconds.is_none(),
                        |t| {
                            self.approved_ttl_seconds
                                .is_some_and(|a| (1..=t).contains(&a))
                        },
                    ) && self.expires_at_ms.is_some() == issued
                        && self.expires_at_ms.is_none_or(|e| e > 0)
                        && self.new_status.is_some() == issued
                        && self.old_revoked == committed.then_some(true)
                }
                _ => {
                    self.auth_version.is_none()
                        && self.approved_ttl_seconds.is_none()
                        && self.expires_at_ms.is_none()
                        && self.new_status.is_none()
                        && self.old_revoked.is_none()
                }
            }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reader_set_requires_distinct_members_and_exact_projection() {
        let member = ReaderMember {
            principal_id: Uuid::new_v4(),
            credential_id: Uuid::new_v4(),
            delivery_binding: "b".repeat(64),
        };
        let mut set = ReaderSet {
            project_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            members: vec![member.clone()],
        };
        assert!(set.valid());
        set.members.push(member.clone());
        assert!(!set.valid());
        set.members[1].principal_id = Uuid::new_v4();
        assert!(!set.valid());
        set.members[1].credential_id = Uuid::new_v4();
        set.members[1].delivery_binding = "c".repeat(64);
        assert!(set.valid());
        let mut facts = ReaderSetFacts {
            admitted: true,
            members: set
                .members
                .iter()
                .map(|m| ReaderMemberFacts {
                    member: m.clone(),
                    auth_version: Some(1),
                    facts: DailyReaderFacts {
                        status: DailyReaderStatus::Active,
                        credential_kind:
                            crate::daily_reader::DailyReaderCredentialKind::ScopedReader,
                        reissue_eligible: true,
                        remaining_ms_at_sample: Some(100),
                        reasons: vec![],
                    },
                })
                .collect(),
        };
        assert!(facts.matches(&set));
        facts.members.reverse();
        assert!(!facts.matches(&set));
        set.members.push(member);
        assert!(!set.valid());
    }
}
