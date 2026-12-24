//! Shared single-snapshot reader admission, `daily-reader/v1` projection, and
//! atomic read-only credential reissue transactions (SQLite v14).

use std::time::Duration;

use mnemosyne_protocol::{
    daily_reader::{
        DEFAULT_READER_TTL_SECONDS, DailyReaderCredentialKind, DailyReaderFacts, DailyReaderStatus,
        MAX_READER_TTL_SECONDS, ReissueDbState,
    },
    identity::{CredentialId, PrincipalId, ProjectId, Scope, WorkspaceId},
    overview::{
        OverviewPermitState, OverviewProtectionState, encode_workspace_proof_input,
        is_lowercase_hex_64,
    },
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::{
    overview::{read_permit_summary, resume_head, sha256_lower_hex},
    protection_time,
};
use crate::{
    RequestOptions, StorageError, StorageHandle,
    clock::{DisclosureTime, SecurityClock},
    identity::{audit, db, insert_agent_credential_with_kind},
};

const MAX_SAFE_VERSION: i64 = 9_007_199_254_740_991;
const READER_QUEUE_BUDGET: Duration = Duration::from_millis(500);
const READER_EXECUTION_BUDGET: Duration = Duration::from_millis(1000);

pub(crate) const OPEN_CANDIDATES_BY_EXPIRY_SQL: &str = "
    SELECT credential_id
    FROM identity_agent_credentials INDEXED BY identity_open_by_expiry
    WHERE revoked_at_ms IS NULL AND expires_at_ms > ?1
    ORDER BY expires_at_ms, credential_id
    LIMIT 2";

pub(crate) const ISSUANCE_CHECK_SQL: &str = "
    SELECT
        EXISTS(
            SELECT 1 FROM identity_agent_issuances
            WHERE state IN ('incomplete', 'cleanup_pending')
              AND (?2 IS NULL OR NOT (state = 'incomplete' AND credential_id = ?2))
        ),
        EXISTS(
            SELECT 1 FROM identity_agent_issuances
            WHERE credential_id = ?1
        )";

fn integrity(message: &'static str) -> StorageError {
    StorageError::IntegrityFailure(message.to_owned())
}

/// Computes the hex-encoded domain-separated workspace proof using storage's SHA-256.
pub fn workspace_proof_hex(
    request_id: Uuid,
    project_id: Uuid,
    workspace_id: Uuid,
    canonical_path: &str,
    object_key: &str,
) -> Option<String> {
    let input = encode_workspace_proof_input(
        request_id,
        project_id,
        workspace_id,
        canonical_path,
        object_key,
    )?;
    let bytes = sha256_lower_hex(&input);
    std::str::from_utf8(&bytes).ok().map(str::to_owned)
}

#[derive(Debug, Clone)]
pub struct ReaderTarget {
    pub project_id: ProjectId,
    pub workspace_id: WorkspaceId,
    pub principal_id: PrincipalId,
    pub credential_id: CredentialId,
    pub delivery_binding: String,
}

#[derive(Debug, Clone)]
pub enum WorkspaceCheck<'a> {
    Proof {
        request_id: Uuid,
        workspace_proof: &'a str,
    },
    Direct {
        canonical_path: &'a str,
        object_key: &'a str,
    },
}

#[derive(Debug, Clone)]
pub struct ReaderEvaluation {
    pub facts: DailyReaderFacts,
    pub grant_auth_version: Option<i64>,
    pub old_issued_at_ms: Option<i64>,
    pub old_expires_at_ms: Option<i64>,
    pub prior_approved_ttl_seconds: Option<u32>,
    pub prior_auth_deadline_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PreparedReissueInfo {
    pub auth_version: i64,
    pub approved_ttl_seconds: u32,
    pub auth_deadline_ms: Option<i64>,
    pub credential_kind: DailyReaderCredentialKind,
    pub status: DailyReaderStatus,
}

#[derive(Debug, Clone)]
pub struct CommitReaderReissue {
    pub admin: PrincipalId,
    pub operation_id: Uuid,
    pub target: ReaderTarget,
    pub request_id: Uuid,
    pub workspace_proof: String,
    pub old_verifier: [u8; 32],
    pub new_credential_id: CredentialId,
    pub new_verifier: [u8; 32],
    pub expected_auth_version: i64,
    pub requested_ttl_seconds: Option<u32>,
    pub auth_deadline_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct CommittedReissueInfo {
    pub auth_version: i64,
    pub approved_ttl_seconds: u32,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct ReissueStatusInfo {
    pub state: ReissueDbState,
    pub auth_version: Option<i64>,
    pub approved_ttl_seconds: Option<u32>,
    pub expires_at_ms: Option<i64>,
    pub new_status: Option<DailyReaderStatus>,
    pub old_revoked: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct OfflinePrecheckOutcome {
    pub admin: PrincipalId,
    pub facts: DailyReaderFacts,
    pub schema_version: u32,
    pub boot_control_version: String,
}

/// Evaluates the exact single-reader admission state inside one SQLite snapshot.
///
/// Used identically by `daily-reader/v1`, `verify_resume`, offline precheck, and
/// reader reissue prepare/commit. Never counts full credential history, never
/// truncates before filtering, and never deletes history.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_reader_snapshot(
    conn: &Connection,
    clock: &SecurityClock,
    instance: Uuid,
    target: &ReaderTarget,
    workspace_check: WorkspaceCheck<'_>,
    expected_verifier: Option<[u8; 32]>,
    allowed_incomplete: Option<CredentialId>,
    sample: Option<DisclosureTime>,
    authoritative_now: Option<i64>,
) -> Result<ReaderEvaluation, StorageError> {
    evaluate_member(
        conn,
        clock,
        instance,
        target,
        workspace_check,
        expected_verifier,
        allowed_incomplete,
        sample,
        authoritative_now,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_member(
    conn: &Connection,
    clock: &SecurityClock,
    instance: Uuid,
    target: &ReaderTarget,
    workspace_check: WorkspaceCheck<'_>,
    expected_verifier: Option<[u8; 32]>,
    allowed_incomplete: Option<CredentialId>,
    sample: Option<DisclosureTime>,
    authoritative_now: Option<i64>,
    singleton: bool,
) -> Result<ReaderEvaluation, StorageError> {
    let project_str = target.project_id.0.to_string();
    let workspace_str = target.workspace_id.0.to_string();
    let principal_str = target.principal_id.0.to_string();
    let cred_str = target.credential_id.0.to_string();

    let mut reasons: Vec<String> = Vec::new();
    let mut push_reason = |code: &str| {
        if !reasons.iter().any(|r| r == code) {
            reasons.push(code.to_owned());
        }
    };

    let project_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_projects WHERE project_id = ?1)",
            [&project_str],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !project_exists {
        push_reason("project_missing");
    }

    if project_exists {
        let ws_row = conn
            .query_row(
                "SELECT canonical_path, object_key, environment
                 FROM identity_workspaces
                 WHERE workspace_id = ?1 AND project_id = ?2",
                params![workspace_str, project_str],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(db)?;
        let ws_ok = match ws_row {
            Some((canonical_path, object_key, env)) if env == "native" => match workspace_check {
                WorkspaceCheck::Proof {
                    request_id,
                    workspace_proof,
                } => {
                    let proof_input = encode_workspace_proof_input(
                        request_id,
                        target.project_id.0,
                        target.workspace_id.0,
                        &canonical_path,
                        &object_key,
                    )
                    .ok_or_else(|| integrity("workspace record exceeds proof bounds"))?;
                    let expected = sha256_lower_hex(&proof_input);
                    bool::from(expected.ct_eq(workspace_proof.as_bytes()))
                }
                WorkspaceCheck::Direct {
                    canonical_path: exp_path,
                    object_key: exp_key,
                } => canonical_path == exp_path && object_key == exp_key,
            },
            _ => false,
        };
        if !ws_ok {
            push_reason("workspace_mismatch");
        }
    } else {
        push_reason("workspace_mismatch");
    }

    let subject_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_agents WHERE principal_id = ?1)",
            [&principal_str],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !subject_exists {
        push_reason("subject_missing");
    }

    let mut grant_info: Option<(Scope, i64)> = None;
    let mut grant_auth_version: Option<i64> = None;
    if project_exists && subject_exists {
        let grant_row = conn
            .query_row(
                "SELECT scope, auth_version
                 FROM identity_project_grants
                 WHERE principal_id = ?1 AND project_id = ?2",
                params![principal_str, project_str],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(db)?;
        match grant_row {
            Some((scope_raw, auth_version)) => {
                if !(1..=MAX_SAFE_VERSION).contains(&auth_version) {
                    return Err(integrity("grant auth_version out of bounds"));
                }
                match scope_raw.as_str() {
                    "read" => {
                        grant_info = Some((Scope::Read, auth_version));
                        grant_auth_version = Some(auth_version);
                    }
                    "write" => {
                        grant_info = Some((Scope::Write, auth_version));
                        push_reason("scope_mismatch");
                    }
                    _ => return Err(integrity("unknown project grant scope")),
                }
            }
            None => push_reason("scope_mismatch"),
        }

        let has_other_grants: bool = conn
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM identity_project_grants
                     WHERE principal_id = ?1 AND project_id <> ?2
                 )",
                params![principal_str, project_str],
                |row| row.get(0),
            )
            .map_err(db)?;
        if has_other_grants {
            push_reason("other_grants");
        }

        let enabled_at_ms = protection_time(conn, &project_str)?;
        if enabled_at_ms.is_some_and(|ms| ms <= 0) {
            return Err(integrity("invalid project write protection timestamp"));
        }
        let (_, current_generation) = clock.floor(conn)?;
        if !(0..=MAX_SAFE_VERSION).contains(&current_generation) {
            return Err(integrity("invalid security_clock generation"));
        }
        let permit = read_permit_summary(
            conn,
            clock,
            instance,
            &project_str,
            &principal_str,
            grant_info,
            enabled_at_ms,
            current_generation,
            sample,
        )?;
        let protection = if enabled_at_ms.is_some() {
            OverviewProtectionState::Enabled
        } else {
            OverviewProtectionState::Disabled
        };
        if !matches!(
            (protection, permit.state),
            (
                OverviewProtectionState::Disabled,
                OverviewPermitState::NotApplicable
            ) | (
                OverviewProtectionState::Enabled,
                OverviewPermitState::NoneVisible
            )
        ) {
            push_reason("permit_mismatch");
        }
    }

    if sample.is_none() {
        push_reason("clock_unknown");
    }

    // Point lookup of target credential by PRIMARY KEY.
    let cred_row = conn
        .query_row(
            "SELECT principal_id, backend, verifier, issued_at_ms, expires_at_ms, revoked_at_ms, credential_kind
             FROM identity_agent_credentials
             WHERE credential_id = ?1",
            [&cred_str],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;

    let mut credential_kind = DailyReaderCredentialKind::Unknown;
    let mut old_issued_at_ms = None;
    let mut old_expires_at_ms = None;
    let mut prior_approved_ttl_seconds = None;
    let mut prior_auth_deadline_ms = None;
    let mut target_is_active = false;
    let mut target_is_expired = false;
    let mut remaining_ms_at_sample = None;

    match cred_row {
        None => {
            push_reason("reader_missing");
        }
        Some((
            row_principal,
            row_backend,
            row_verifier,
            issued_at_ms,
            expires_at_ms,
            revoked_at_ms,
            row_kind,
        )) => {
            if expires_at_ms <= issued_at_ms {
                return Err(integrity("credential expiry does not exceed issue time"));
            }
            old_issued_at_ms = Some(issued_at_ms);
            old_expires_at_ms = Some(expires_at_ms);

            if row_principal != principal_str {
                push_reason("binding_mismatch");
            }
            if row_backend != "protected_file" {
                push_reason("credential_backend_mismatch");
            }
            if let Some(exp_verifier) = expected_verifier
                && !bool::from(exp_verifier.as_slice().ct_eq(row_verifier.as_slice()))
            {
                push_reason("verifier_mismatch");
            }

            match row_kind.as_str() {
                "legacy" => {
                    credential_kind = DailyReaderCredentialKind::Legacy;
                }
                "scoped_reader" => {
                    credential_kind = DailyReaderCredentialKind::ScopedReader;
                    let binding = conn
                        .query_row(
                            "SELECT principal_id, project_id, workspace_id, delivery_binding,
                                    auth_version, approved_ttl_seconds, auth_deadline_ms
                             FROM identity_reader_bindings
                             WHERE credential_id = ?1",
                            [&cred_str],
                            |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, String>(2)?,
                                    row.get::<_, String>(3)?,
                                    row.get::<_, i64>(4)?,
                                    row.get::<_, u32>(5)?,
                                    row.get::<_, Option<i64>>(6)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(db)?;
                    match binding {
                        None => push_reason("binding_mismatch"),
                        Some((
                            b_principal,
                            b_project,
                            b_workspace,
                            b_delivery,
                            b_auth_version,
                            b_ttl,
                            b_deadline,
                        )) => {
                            prior_approved_ttl_seconds = Some(b_ttl);
                            prior_auth_deadline_ms = b_deadline;
                            if b_principal != principal_str
                                || b_project != project_str
                                || b_workspace != workspace_str
                                || (!target.delivery_binding.is_empty()
                                    && b_delivery != target.delivery_binding)
                                || ((singleton || revoked_at_ms.is_none())
                                    && grant_auth_version != Some(b_auth_version))
                            {
                                push_reason("binding_mismatch");
                            }
                        }
                    }
                }
                _ => return Err(integrity("unknown credential kind")),
            }

            if revoked_at_ms.is_some() {
                push_reason("reader_revoked");
            } else if let Some(time) = sample {
                let effective_now = authoritative_now.unwrap_or(time.wall_ms);
                if issued_at_ms > effective_now || issued_at_ms > time.wall_ms {
                    push_reason("credential_time_anomaly");
                } else {
                    if let Some(deadline) = prior_auth_deadline_ms
                        && deadline <= time.upper_wall_ms
                    {
                        push_reason("auth_deadline_exceeded");
                    }
                    if expires_at_ms <= time.wall_ms {
                        target_is_expired = true;
                    } else if expires_at_ms <= time.upper_wall_ms {
                        push_reason("reader_time_ambiguous");
                    } else {
                        let eff_exp =
                            prior_auth_deadline_ms.map_or(expires_at_ms, |d| expires_at_ms.min(d));
                        if eff_exp > time.upper_wall_ms {
                            let rem = u64::try_from(eff_exp - time.upper_wall_ms)
                                .map_err(|_| integrity("remaining ms underflow"))?;
                            target_is_active = true;
                            remaining_ms_at_sample = Some(rem);
                        } else {
                            push_reason("auth_deadline_exceeded");
                        }
                    }
                }
            }
        }
    }

    if singleton {
        // Global open candidates via v14 partial index `identity_open_by_expiry`, bound to `sample.wall_ms`.
        if let Some(time) = sample {
            let mut stmt = conn.prepare(OPEN_CANDIDATES_BY_EXPIRY_SQL).map_err(db)?;
            let candidates = stmt
                .query_map([time.wall_ms], |row| row.get::<_, String>(0))
                .map_err(db)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db)?;
            if target_is_active {
                if candidates.len() != 1 || candidates[0] != cred_str {
                    push_reason("other_active_credential");
                }
            } else if target_is_expired {
                if !candidates.is_empty() {
                    push_reason("other_active_credential");
                }
            } else {
                // Even when blocked for another reason, report if another open candidate exists.
                if candidates.iter().any(|c| c != &cred_str) {
                    push_reason("other_active_credential");
                }
            }
        }

        // Global issuance journal checks: cleaned rows do NOT block; any pending (other than
        // the exact allowed_incomplete during final reissue commit) or selector collision blocks.
        let allowed_str = allowed_incomplete.map(|c| c.0.to_string());
        let (has_pending, has_collision): (bool, bool) = conn
            .query_row(ISSUANCE_CHECK_SQL, params![cred_str, allowed_str], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(db)?;
        if has_pending {
            push_reason("pending_issuance");
        }
        if has_collision {
            push_reason("issuance_collision");
        }
    }
    let (status, reissue_eligible, final_remaining) = if reasons.is_empty() && target_is_active {
        (DailyReaderStatus::Active, true, remaining_ms_at_sample)
    } else if reasons.is_empty() && target_is_expired {
        reasons.push("reader_expired".to_owned());
        (DailyReaderStatus::Expired, true, None)
    } else {
        if target_is_expired && !reasons.iter().any(|r| r == "reader_expired") {
            reasons.push("reader_expired".to_owned());
        }
        (DailyReaderStatus::Blocked, false, None)
    };

    reasons.sort_unstable();
    reasons.dedup();

    let facts = DailyReaderFacts {
        status,
        credential_kind,
        reissue_eligible,
        remaining_ms_at_sample: final_remaining,
        reasons,
    };
    facts.validate().map_err(integrity)?;

    Ok(ReaderEvaluation {
        facts,
        grant_auth_version,
        old_issued_at_ms,
        old_expires_at_ms,
        prior_approved_ttl_seconds,
        prior_auth_deadline_ms,
    })
}

pub(crate) fn compute_reissue_ttl_and_expiry(
    eval: &ReaderEvaluation,
    now: i64,
    sample: DisclosureTime,
    requested_ttl_seconds: Option<u32>,
    requested_auth_deadline_ms: Option<i64>,
) -> Result<(u32, i64, Option<i64>), StorageError> {
    let (Some(old_issued), Some(old_expires)) = (eval.old_issued_at_ms, eval.old_expires_at_ms)
    else {
        return Err(StorageError::Conflict(
            "reader credential missing timestamps".into(),
        ));
    };
    let orig_span_ms = old_expires
        .checked_sub(old_issued)
        .filter(|&ms| ms >= 1000)
        .ok_or_else(|| StorageError::Conflict("original credential span too short".into()))?;
    let orig_span_secs =
        u32::try_from((orig_span_ms / 1000).min(i64::from(MAX_READER_TTL_SECONDS)))
            .map_err(|_| StorageError::Conflict("original credential span invalid".into()))?;

    let prior_cap = eval
        .prior_approved_ttl_seconds
        .unwrap_or(DEFAULT_READER_TTL_SECONDS)
        .min(MAX_READER_TTL_SECONDS);
    let req_cap = requested_ttl_seconds
        .unwrap_or(DEFAULT_READER_TTL_SECONDS)
        .min(MAX_READER_TTL_SECONDS);
    if req_cap == 0 {
        return Err(StorageError::InvalidArgument(
            "requested TTL must be at least 1 second".into(),
        ));
    }

    let approved_ttl_seconds = DEFAULT_READER_TTL_SECONDS
        .min(orig_span_secs)
        .min(prior_cap)
        .min(req_cap);
    if approved_ttl_seconds == 0 {
        return Err(StorageError::Conflict(
            "effective reissue TTL is zero".into(),
        ));
    }

    // Never relax an existing authorization deadline.
    let effective_deadline = match (eval.prior_auth_deadline_ms, requested_auth_deadline_ms) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let raw_expires = now
        .checked_add(i64::from(approved_ttl_seconds) * 1000)
        .ok_or(StorageError::ClockUnavailable)?;
    let new_expires_at_ms = effective_deadline.map_or(raw_expires, |d| raw_expires.min(d));

    // Must strictly exceed upper_wall_ms so the new credential is immediately unambiguous
    // and leaves conservative margin to finish the switch.
    if new_expires_at_ms <= sample.upper_wall_ms {
        return Err(StorageError::Conflict(
            "remaining authorization window insufficient for reader reissue".into(),
        ));
    }
    let effective_span_secs = u32::try_from(
        (new_expires_at_ms - now)
            .checked_div(1000)
            .unwrap_or(0)
            .min(i64::from(MAX_READER_TTL_SECONDS)),
    )
    .unwrap_or(0);
    let final_ttl_seconds = approved_ttl_seconds.min(effective_span_secs);
    if final_ttl_seconds == 0 {
        return Err(StorageError::Conflict(
            "remaining authorization window insufficient for reader reissue".into(),
        ));
    }

    Ok((final_ttl_seconds, new_expires_at_ms, effective_deadline))
}

/// Core atomic single-transaction reader reissue commit.
pub(crate) fn commit_reader_reissue_tx(
    tx: &Transaction<'_>,
    clock: &SecurityClock,
    instance: Uuid,
    input: &CommitReaderReissue,
    now: i64,
    check: &dyn Fn() -> bool,
) -> Result<CommittedReissueInfo, StorageError> {
    if !check() {
        return Err(StorageError::Cancelled);
    }
    if input.operation_id.is_nil()
        || input.new_credential_id == input.target.credential_id
        || input.new_credential_id.0.is_nil()
        || !is_lowercase_hex_64(&input.target.delivery_binding)
    {
        return Err(StorageError::InvalidArgument(
            "invalid reader reissue parameters".into(),
        ));
    }
    let sample = clock
        .disclosure_time(now)
        .ok_or(StorageError::ClockUnavailable)?;

    let eval = evaluate_reader_snapshot(
        tx,
        clock,
        instance,
        &input.target,
        WorkspaceCheck::Proof {
            request_id: input.request_id,
            workspace_proof: &input.workspace_proof,
        },
        Some(input.old_verifier),
        Some(input.new_credential_id),
        Some(sample),
        Some(now),
    )?;
    if !eval.facts.reissue_eligible
        || !matches!(
            eval.facts.status,
            DailyReaderStatus::Active | DailyReaderStatus::Expired
        )
        || eval.grant_auth_version != Some(input.expected_auth_version)
    {
        return Err(StorageError::Conflict(
            "reader credential is not eligible for reissue".into(),
        ));
    }

    apply_successor(tx, input, now, sample, &eval, check)
}

fn apply_successor(
    tx: &Transaction<'_>,
    input: &CommitReaderReissue,
    now: i64,
    sample: DisclosureTime,
    eval: &ReaderEvaluation,
    check: &dyn Fn() -> bool,
) -> Result<CommittedReissueInfo, StorageError> {
    let new_sel = input.new_credential_id.0.to_string();
    let old_sel = input.target.credential_id.0.to_string();
    let principal_str = input.target.principal_id.0.to_string();
    let admin_str = input.admin.0.to_string();

    // Verify our v12 incomplete journal entry matches this exact operation target.
    let journal_ok: bool = tx
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM identity_agent_issuances
                 WHERE credential_id = ?1 AND principal_id = ?2 AND admin_id = ?3
                   AND backend = 'protected_file' AND state = 'incomplete'
             )",
            params![new_sel, principal_str, admin_str],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !journal_ok {
        return Err(StorageError::Conflict(
            "reissue issuance intent is not open for commit".into(),
        ));
    }

    let (approved_ttl_seconds, new_expires_at_ms, effective_deadline) =
        compute_reissue_ttl_and_expiry(
            eval,
            now,
            sample,
            input.requested_ttl_seconds,
            input.auth_deadline_ms,
        )?;

    // CAS revoke old credential (fails if concurrently revoked!).
    let revoked = tx
        .execute(
            "UPDATE identity_agent_credentials SET revoked_at_ms = ?1
             WHERE credential_id = ?2 AND principal_id = ?3 AND revoked_at_ms IS NULL",
            params![now, old_sel, principal_str],
        )
        .map_err(db)?;
    if revoked != 1 {
        return Err(StorageError::Conflict(
            "predecessor reader credential was already revoked".into(),
        ));
    }

    // Insert new scoped_reader credential.
    insert_agent_credential_with_kind(
        tx,
        input.target.principal_id,
        input.new_credential_id,
        input.new_verifier,
        "protected_file",
        now,
        new_expires_at_ms,
        "scoped_reader",
    )?;

    // Insert unique reader binding receipt (unique operation_id, unique predecessor, unique successor).
    tx.execute(
        "INSERT INTO identity_reader_bindings(
             credential_id, principal_id, predecessor_credential_id, operation_id,
             project_id, workspace_id, delivery_binding, auth_version,
             approved_ttl_seconds, auth_deadline_ms, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            new_sel,
            principal_str,
            old_sel,
            input.operation_id.to_string(),
            input.target.project_id.0.to_string(),
            input.target.workspace_id.0.to_string(),
            input.target.delivery_binding,
            input.expected_auth_version,
            approved_ttl_seconds,
            effective_deadline,
            now,
        ],
    )
    .map_err(db)?;

    // Record both revoke and issue admin audits in the same transaction.
    audit(
        tx,
        input.admin,
        "revoke_credential",
        input.target.credential_id.0,
        None,
    )?;
    audit(
        tx,
        input.admin,
        "issue_credential",
        input.new_credential_id.0,
        None,
    )?;

    // Remove this operation's incomplete issuance row.
    let deleted = tx
        .execute(
            "DELETE FROM identity_agent_issuances
             WHERE credential_id = ?1 AND state = 'incomplete'",
            [&new_sel],
        )
        .map_err(db)?;
    if deleted != 1 {
        return Err(StorageError::Conflict(
            "reissue issuance intent changed concurrently".into(),
        ));
    }

    if !check() {
        return Err(StorageError::Cancelled);
    }

    Ok(CommittedReissueInfo {
        auth_version: input.expected_auth_version,
        approved_ttl_seconds,
        expires_at_ms: new_expires_at_ms,
    })
}

impl StorageHandle {
    /// Projects single-reader admission facts (`daily-reader/v1`) inside a single
    /// worker `DEFERRED` read-only transaction with zero persistent mutations.
    pub async fn daily_reader_facts(
        &self,
        request_id: Uuid,
        target: ReaderTarget,
        workspace_proof: String,
    ) -> Result<DailyReaderFacts, StorageError> {
        if request_id.is_nil()
            || target.project_id.0.is_nil()
            || target.workspace_id.0.is_nil()
            || target.principal_id.0.is_nil()
            || target.credential_id.0.is_nil()
            || !is_lowercase_hex_64(&workspace_proof)
            || !is_lowercase_hex_64(&target.delivery_binding)
        {
            return Err(StorageError::InvalidArgument(
                "invalid daily reader query parameters".to_owned(),
            ));
        }

        let defaults = self.default_options();
        let options = RequestOptions::immediate_backpressure(
            defaults.queue_timeout.min(READER_QUEUE_BUDGET),
            defaults.execution_timeout.min(READER_EXECUTION_BUDGET),
        );
        let clock = self.security_clock.clone();
        let instance = self.instance_id;

        self.read_with_options(options, move |conn| {
            if !conn.is_autocommit() {
                return Err(integrity("worker connection was not in autocommit mode"));
            }
            let tx = conn.unchecked_transaction().map_err(db)?;
            let (floor, _) = clock.floor(&tx)?;
            if floor < 0 {
                return Err(integrity("invalid security_clock floor"));
            }
            let sample = clock.disclosure_time(floor);
            let eval = evaluate_reader_snapshot(
                &tx,
                &clock,
                instance,
                &target,
                WorkspaceCheck::Proof {
                    request_id,
                    workspace_proof: &workspace_proof,
                },
                None,
                None,
                sample,
                None,
            )?;
            tx.commit().map_err(db)?;
            Ok(eval.facts)
        })
        .await
    }

    /// Evaluates eligibility for reader reissue and computes the approved TTL cap without
    /// mutating any state or advancing `security_clock`.
    pub async fn prepare_reader_reissue(
        &self,
        request_id: Uuid,
        target: ReaderTarget,
        workspace_proof: String,
        old_verifier: [u8; 32],
        requested_ttl_seconds: Option<u32>,
        auth_deadline_ms: Option<i64>,
    ) -> Result<PreparedReissueInfo, StorageError> {
        if request_id.is_nil()
            || target.project_id.0.is_nil()
            || target.workspace_id.0.is_nil()
            || target.principal_id.0.is_nil()
            || target.credential_id.0.is_nil()
            || !is_lowercase_hex_64(&workspace_proof)
            || !is_lowercase_hex_64(&target.delivery_binding)
        {
            return Err(StorageError::InvalidArgument(
                "invalid reissue prepare parameters".into(),
            ));
        }
        let clock = self.security_clock.clone();
        let instance = self.instance_id;
        self.read_at_security_time(self.default_options(), move |conn, now| {
            let sample = clock
                .disclosure_time(now)
                .ok_or(StorageError::ClockUnavailable)?;
            let eval = evaluate_reader_snapshot(
                conn,
                &clock,
                instance,
                &target,
                WorkspaceCheck::Proof {
                    request_id,
                    workspace_proof: &workspace_proof,
                },
                Some(old_verifier),
                None,
                Some(sample),
                Some(now),
            )?;
            if !eval.facts.reissue_eligible
                || !matches!(
                    eval.facts.status,
                    DailyReaderStatus::Active | DailyReaderStatus::Expired
                )
            {
                return Err(StorageError::Conflict(
                    "reader credential is not eligible for reissue".into(),
                ));
            }
            let auth_version = eval
                .grant_auth_version
                .ok_or_else(|| StorageError::Conflict("missing reader grant version".into()))?;
            let (approved_ttl_seconds, _, effective_deadline) = compute_reissue_ttl_and_expiry(
                &eval,
                now,
                sample,
                requested_ttl_seconds,
                auth_deadline_ms,
            )?;
            Ok(PreparedReissueInfo {
                auth_version,
                approved_ttl_seconds,
                auth_deadline_ms: effective_deadline,
                credential_kind: eval.facts.credential_kind,
                status: eval.facts.status,
            })
        })
        .await
    }

    /// Commits a prepared reader reissue atomically in one SQLite write transaction:
    /// re-verifies snapshot, CAS revokes old, inserts new `scoped_reader` + binding + audits,
    /// and deletes the operation's `incomplete` issuance row.
    pub async fn commit_reader_reissue(
        &self,
        input: CommitReaderReissue,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<CommittedReissueInfo, StorageError> {
        let clock = self.security_clock.clone();
        let pre = clock.clone();
        let instance = self.instance_id;
        let check = std::sync::Arc::new(check);
        let before = check.clone();
        let commit_gate = check.clone();
        self.write_tx_after_preflight(
            self.default_options(),
            move |conn| {
                if !before() {
                    return Err(StorageError::Cancelled);
                }
                pre.observe_checked(conn, &*before)
            },
            move |tx, now, _| commit_reader_reissue_tx(tx, &clock, instance, &input, now, &*check),
            Some(commit_gate),
            None,
        )
        .await
    }

    /// Read-only reconciliation query for a recorded `reissue-pending-v1` operation.
    /// Zero persistent mutations; never advances `security_clock`.
    pub async fn reissue_operation_status(
        &self,
        operation_id: Uuid,
        target: ReaderTarget,
        new_credential_id: CredentialId,
        expected_data_dir_id: String,
        request_id: Uuid,
        workspace_proof: String,
    ) -> Result<ReissueStatusInfo, StorageError> {
        if operation_id.is_nil()
            || new_credential_id.0.is_nil()
            || new_credential_id == target.credential_id
            || request_id.is_nil()
            || !is_lowercase_hex_64(&expected_data_dir_id)
            || !is_lowercase_hex_64(&workspace_proof)
            || !is_lowercase_hex_64(&target.delivery_binding)
        {
            return Err(StorageError::InvalidArgument(
                "invalid reissue status parameters".into(),
            ));
        }
        let clock = self.security_clock.clone();
        let instance = self.instance_id;
        self.read(move |conn| {
            let tx = conn.unchecked_transaction().map_err(db)?;
            let op_str = operation_id.to_string();
            let old_str = target.credential_id.0.to_string();
            let new_str = new_credential_id.0.to_string();
            let principal_str = target.principal_id.0.to_string();
            let project_str = target.project_id.0.to_string();
            let ws_str = target.workspace_id.0.to_string();

            let binding = tx
                .query_row(
                    "SELECT credential_id, principal_id, predecessor_credential_id, project_id,
                            workspace_id, delivery_binding, auth_version, approved_ttl_seconds
                     FROM identity_reader_bindings
                     WHERE operation_id = ?1",
                    [&op_str],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, i64>(6)?,
                            row.get::<_, u32>(7)?,
                        ))
                    },
                )
                .optional()
                .map_err(db)?;

            let result = if let Some((
                b_cred,
                b_principal,
                b_pred,
                b_project,
                b_ws,
                b_delivery,
                b_auth_version,
                b_ttl,
            )) = binding
            {
                if b_cred != new_str
                    || b_principal != principal_str
                    || b_pred != old_str
                    || b_project != project_str
                    || b_ws != ws_str
                    || b_delivery != target.delivery_binding
                {
                    ReissueStatusInfo {
                        state: ReissueDbState::Conflict,
                        auth_version: None,
                        approved_ttl_seconds: None,
                        expires_at_ms: None,
                        new_status: None,
                        old_revoked: None,
                    }
                } else {
                    let new_exp: Option<i64> = tx
                        .query_row(
                            "SELECT expires_at_ms FROM identity_agent_credentials WHERE credential_id = ?1",
                            [&new_str],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(db)?;
                    let old_revoked: bool = tx
                        .query_row(
                            "SELECT revoked_at_ms IS NOT NULL FROM identity_agent_credentials WHERE credential_id = ?1",
                            [&old_str],
                            |row| row.get(0),
                        )
                        .optional()
                        .map_err(db)?
                        .unwrap_or(false);
                    let (floor, _) = clock.floor(&tx)?;
                    let sample = clock.disclosure_time(floor).or_else(|| {
                        // Offline reconciliation may not have anchored `latest` yet.
                        clock.offline_readonly_sample(floor)
                    });
                    let new_target = ReaderTarget {
                        credential_id: new_credential_id,
                        ..target.clone()
                    };
                    let eval = evaluate_reader_snapshot(
                        &tx,
                        &clock,
                        instance,
                        &new_target,
                        WorkspaceCheck::Proof {
                            request_id,
                            workspace_proof: &workspace_proof,
                        },
                        None,
                        None,
                        sample,
                        None,
                    )?;
                    ReissueStatusInfo {
                        state: ReissueDbState::Committed,
                        auth_version: Some(b_auth_version),
                        approved_ttl_seconds: Some(b_ttl),
                        expires_at_ms: new_exp,
                        new_status: Some(eval.facts.status),
                        old_revoked: Some(old_revoked),
                    }
                }
            } else {
                let new_cred_exists: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM identity_agent_credentials WHERE credential_id = ?1)",
                        [&new_str],
                        |row| row.get(0),
                    )
                    .map_err(db)?;
                if new_cred_exists {
                    ReissueStatusInfo {
                        state: ReissueDbState::Conflict,
                        auth_version: None,
                        approved_ttl_seconds: None,
                        expires_at_ms: None,
                        new_status: None,
                        old_revoked: None,
                    }
                } else {
                    let issuance_row = tx
                        .query_row(
                            "SELECT principal_id, data_dir_id, backend, state
                             FROM identity_agent_issuances
                             WHERE credential_id = ?1",
                            [&new_str],
                            |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, String>(2)?,
                                    row.get::<_, String>(3)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(db)?;
                    let state = match issuance_row {
                        None => ReissueDbState::NotStarted,
                        Some((i_principal, i_data_dir_id, i_backend, i_state)) => {
                            // Strictly enforce ownership: never claim or clean an issuance
                            // belonging to another principal, another data_dir_id, or another backend!
                            if i_principal != principal_str
                                || i_data_dir_id != expected_data_dir_id
                                || i_backend != "protected_file"
                            {
                                ReissueDbState::Conflict
                            } else {
                                match i_state.as_str() {
                                    "incomplete" => ReissueDbState::UncommittedIncomplete,
                                    "cleanup_pending" => ReissueDbState::UncommittedCleanupPending,
                                    "cleaned" => ReissueDbState::UncommittedCleaned,
                                    _ => ReissueDbState::Conflict,
                                }
                            }
                        }
                    };
                    ReissueStatusInfo {
                        state,
                        auth_version: None,
                        approved_ttl_seconds: None,
                        expires_at_ms: None,
                        new_status: None,
                        old_revoked: None,
                    }
                }
            };
            tx.commit().map_err(db)?;
            Ok(result)
        })
        .await
    }
}

/// Offline read-only pre-promotion check executed by the Daemon child while holding
/// `ResumeLock` BEFORE `lock.promote(b)`.
///
/// Opens the existing database strictly `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NOFOLLOW`
/// with `PRAGMA query_only = ON`, creates zero `-wal`/`-shm` sidecars, and performs
/// zero persistent mutations.
#[allow(clippy::too_many_arguments)]
pub fn precheck_offline_resume_readonly(
    db_path: &std::path::Path,
    previous: Uuid,
    target: &ReaderTarget,
    canonical_path: &str,
    workspace_object_key: &str,
    expected_verifier: [u8; 32],
    allow_previous_control_head: bool,
    allow_v13_for_upgrade: bool,
) -> Result<OfflinePrecheckOutcome, StorageError> {
    precheck_offline_resume_readonly_with_clock(
        db_path,
        previous,
        target,
        canonical_path,
        workspace_object_key,
        expected_verifier,
        allow_previous_control_head,
        allow_v13_for_upgrade,
        crate::clock::SystemClock::new(),
    )
}

fn sqlite_immutable_ro_uri(path: &std::path::Path) -> Result<String, StorageError> {
    let raw = path
        .to_str()
        .ok_or_else(|| StorageError::InvalidArgument("database path must be valid UTF-8".into()))?;
    #[cfg(windows)]
    let normalized = {
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
        if stripped.starts_with(r"UNC\") || stripped.starts_with(r"\\") {
            return Err(StorageError::InvalidArgument(
                "UNC database path is not allowed".into(),
            ));
        }
        stripped.replace('\\', "/")
    };
    #[cfg(not(windows))]
    let normalized = raw.to_owned();

    let mut encoded = String::with_capacity(normalized.len() + 32);
    #[cfg(windows)]
    encoded.push_str("file:///");
    #[cfg(not(windows))]
    encoded.push_str("file:");
    for ch in normalized.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            ' ' => encoded.push_str("%20"),
            _ => encoded.push(ch),
        }
    }
    encoded.push_str("?mode=ro&immutable=1");
    Ok(encoded)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn precheck_offline_resume_readonly_with_clock(
    db_path: &std::path::Path,
    previous: Uuid,
    target: &ReaderTarget,
    canonical_path: &str,
    workspace_object_key: &str,
    expected_verifier: [u8; 32],
    allow_previous_control_head: bool,
    allow_v13_for_upgrade: bool,
    clock_source: impl crate::clock::ClockSource,
) -> Result<OfflinePrecheckOutcome, StorageError> {
    let (conn, admin, boot_control_version, schema_version) = offline_database(
        db_path,
        previous,
        allow_previous_control_head,
        allow_v13_for_upgrade,
    )?;
    let clock = SecurityClock::new(clock_source);
    let (floor, _) = clock.floor(&conn)?;
    let sample = clock.offline_readonly_sample(floor);

    let facts = if schema_version == crate::migration::CURRENT_DAEMON_SCHEMA_VERSION {
        evaluate_reader_snapshot(
            &conn,
            &clock,
            previous,
            target,
            WorkspaceCheck::Direct {
                canonical_path,
                object_key: workspace_object_key,
            },
            Some(expected_verifier),
            None,
            sample,
            None,
        )?
        .facts
    } else {
        // v13 upgrade precheck: evaluate using v13 columns (no `credential_kind` / `identity_reader_bindings` yet).
        evaluate_v13_reader_for_upgrade(
            &conn,
            &clock,
            previous,
            target,
            canonical_path,
            workspace_object_key,
            expected_verifier,
            sample,
        )?
    };

    Ok(OfflinePrecheckOutcome {
        admin,
        facts,
        schema_version,
        boot_control_version,
    })
}

/// Evaluates a v13 legacy reader strictly for the explicit `--upgrade --reissue` precheck
/// BEFORE applying v14 migration. Never runs on normal resume.
#[allow(clippy::too_many_arguments)]
fn evaluate_v13_reader_for_upgrade(
    conn: &Connection,
    clock: &SecurityClock,
    instance: Uuid,
    target: &ReaderTarget,
    canonical_path: &str,
    workspace_object_key: &str,
    expected_verifier: [u8; 32],
    sample: Option<DisclosureTime>,
) -> Result<DailyReaderFacts, StorageError> {
    let project_str = target.project_id.0.to_string();
    let workspace_str = target.workspace_id.0.to_string();
    let principal_str = target.principal_id.0.to_string();
    let cred_str = target.credential_id.0.to_string();

    let mut reasons: Vec<String> = Vec::new();
    let mut push_reason = |code: &str| {
        if !reasons.iter().any(|r| r == code) {
            reasons.push(code.to_owned());
        }
    };

    let project_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_projects WHERE project_id = ?1)",
            [&project_str],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !project_exists {
        push_reason("project_missing");
    }

    let ws_ok: bool = if project_exists {
        conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM identity_workspaces
                 WHERE workspace_id = ?1 AND project_id = ?2
                   AND canonical_path = ?3 AND object_key = ?4 AND environment = 'native'
             )",
            params![
                workspace_str,
                project_str,
                canonical_path,
                workspace_object_key
            ],
            |row| row.get(0),
        )
        .map_err(db)?
    } else {
        false
    };
    if !ws_ok {
        push_reason("workspace_mismatch");
    }

    let subject_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_agents WHERE principal_id = ?1)",
            [&principal_str],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !subject_exists {
        push_reason("subject_missing");
    }

    if project_exists && subject_exists {
        let grant = conn
            .query_row(
                "SELECT scope, auth_version FROM identity_project_grants WHERE principal_id = ?1 AND project_id = ?2",
                params![principal_str, project_str],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(db)?;
        let grant_info = match grant {
            Some((s, v)) if s == "read" && (1..=MAX_SAFE_VERSION).contains(&v) => {
                Some((Scope::Read, v))
            }
            Some((s, v)) if s == "write" && (1..=MAX_SAFE_VERSION).contains(&v) => {
                push_reason("scope_mismatch");
                Some((Scope::Write, v))
            }
            _ => {
                push_reason("scope_mismatch");
                None
            }
        };
        let other: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_project_grants WHERE principal_id = ?1 AND project_id <> ?2)",
                params![principal_str, project_str],
                |row| row.get(0),
            )
            .map_err(db)?;
        if other {
            push_reason("other_grants");
        }
        let enabled_at = protection_time(conn, &project_str)?;
        let (_, write_gen) = clock.floor(conn)?;
        let permit = read_permit_summary(
            conn,
            clock,
            instance,
            &project_str,
            &principal_str,
            grant_info,
            enabled_at,
            write_gen,
            sample,
        )?;
        let prot = if enabled_at.is_some() {
            OverviewProtectionState::Enabled
        } else {
            OverviewProtectionState::Disabled
        };
        if !matches!(
            (prot, permit.state),
            (
                OverviewProtectionState::Disabled,
                OverviewPermitState::NotApplicable
            ) | (
                OverviewProtectionState::Enabled,
                OverviewPermitState::NoneVisible
            )
        ) {
            push_reason("permit_mismatch");
        }
    }

    if sample.is_none() {
        push_reason("clock_unknown");
    }

    let cred = conn
        .query_row(
            "SELECT principal_id, backend, verifier, issued_at_ms, expires_at_ms, revoked_at_ms
             FROM identity_agent_credentials WHERE credential_id = ?1",
            [&cred_str],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;

    let mut kind = DailyReaderCredentialKind::Unknown;
    let mut is_active = false;
    let mut is_expired = false;
    let mut rem_ms = None;

    match cred {
        None => push_reason("reader_missing"),
        Some((p, b, v, issued, expires, revoked)) => {
            if expires <= issued {
                return Err(integrity("credential expiry does not exceed issue time"));
            }
            kind = DailyReaderCredentialKind::Legacy;
            if p != principal_str {
                push_reason("binding_mismatch");
            }
            if b != "protected_file" {
                push_reason("credential_backend_mismatch");
            }
            if !bool::from(expected_verifier.as_slice().ct_eq(v.as_slice())) {
                push_reason("verifier_mismatch");
            }
            if revoked.is_some() {
                push_reason("reader_revoked");
            } else if let Some(time) = sample {
                if issued > time.wall_ms {
                    push_reason("credential_time_anomaly");
                } else if expires <= time.wall_ms {
                    is_expired = true;
                } else if expires <= time.upper_wall_ms {
                    push_reason("reader_time_ambiguous");
                } else {
                    is_active = true;
                    rem_ms = u64::try_from(expires - time.upper_wall_ms).ok();
                }
            }
        }
    }

    if let Some(time) = sample {
        // v13 has `write_permit_credentials_expiry` index on (expires_at_ms, credential_id).
        let mut stmt = conn
            .prepare(
                "SELECT credential_id FROM identity_agent_credentials
                 WHERE revoked_at_ms IS NULL AND expires_at_ms > ?1
                 ORDER BY expires_at_ms, credential_id LIMIT 2",
            )
            .map_err(db)?;
        let candidates = stmt
            .query_map([time.wall_ms], |row| row.get::<_, String>(0))
            .map_err(db)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db)?;
        if is_active {
            if candidates.len() != 1 || candidates[0] != cred_str {
                push_reason("other_active_credential");
            }
        } else if is_expired {
            if !candidates.is_empty() {
                push_reason("other_active_credential");
            }
        } else if candidates.iter().any(|c| c != &cred_str) {
            push_reason("other_active_credential");
        }
    }

    let (has_pending, has_collision): (bool, bool) = conn
        .query_row(
            ISSUANCE_CHECK_SQL,
            params![cred_str, Option::<String>::None],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(db)?;
    if has_pending {
        push_reason("pending_issuance");
    }
    if has_collision {
        push_reason("issuance_collision");
    }

    let (status, reissue_eligible, final_rem) = if reasons.is_empty() && is_active {
        (DailyReaderStatus::Active, true, rem_ms)
    } else if reasons.is_empty() && is_expired {
        reasons.push("reader_expired".to_owned());
        (DailyReaderStatus::Expired, true, None)
    } else {
        if is_expired && !reasons.iter().any(|r| r == "reader_expired") {
            reasons.push("reader_expired".to_owned());
        }
        (DailyReaderStatus::Blocked, false, None)
    };
    reasons.sort_unstable();
    reasons.dedup();

    let facts = DailyReaderFacts {
        status,
        credential_kind: kind,
        reissue_eligible,
        remaining_ms_at_sample: final_rem,
        reasons,
    };
    facts.validate().map_err(integrity)?;
    Ok(facts)
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod reader_tests;

fn offline_database(
    db_path: &std::path::Path,
    previous: Uuid,
    allow_previous_control_head: bool,
    allow_v13_for_upgrade: bool,
) -> Result<(Connection, PrincipalId, String, u32), StorageError> {
    use rusqlite::OpenFlags as Flags;
    let invalid = || StorageError::Conflict("existing database required".into());
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = db_path.as_os_str().to_owned();
        name.push(suffix);
        if !std::fs::symlink_metadata(name).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(invalid());
        }
    }
    // Verify the database path itself is not a symlink before opening with URI `immutable=1`,
    // which prevents SQLite from creating `-wal`/`-shm` sidecars on a cleanly checkpointed
    // WAL-mode database while the caller holds the exclusive `ResumeLock`.
    let db_meta = std::fs::symlink_metadata(db_path).map_err(|_| invalid())?;
    if db_meta.file_type().is_symlink() || !db_meta.is_file() {
        return Err(invalid());
    }
    let uri = sqlite_immutable_ro_uri(db_path)?;
    let conn = Connection::open_with_flags(
        uri,
        Flags::SQLITE_OPEN_READ_ONLY | Flags::SQLITE_OPEN_NOFOLLOW | Flags::SQLITE_OPEN_URI,
    )
    .map_err(StorageError::from_rusqlite)?;
    conn.pragma_update(None, "query_only", true)
        .map_err(StorageError::from_rusqlite)?;
    if crate::migration::application_id(&conn)? != crate::migration::DAEMON_APPLICATION_ID {
        return Err(invalid());
    }
    let schema_version =
        crate::migration::validate_migration_ledger(&conn, crate::DAEMON_BOOTSTRAP_MIGRATIONS)?;
    let expected_schema_ok = schema_version == crate::migration::CURRENT_DAEMON_SCHEMA_VERSION
        || (allow_v13_for_upgrade
            && schema_version == crate::migration::PREVIOUS_DAEMON_SCHEMA_VERSION);
    if !expected_schema_ok {
        return Err(invalid());
    }
    let (admin, boot_control_version) = resume_head(
        &conn,
        previous,
        allow_previous_control_head || allow_v13_for_upgrade,
    )?;
    if conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))
        .map_err(StorageError::from_rusqlite)?
        != "ok"
        || conn
            .prepare("PRAGMA foreign_key_check")
            .map_err(StorageError::from_rusqlite)?
            .exists([])
            .map_err(StorageError::from_rusqlite)?
    {
        return Err(invalid());
    }

    Ok((conn, admin, boot_control_version, schema_version))
}

#[path = "readers.rs"]
pub mod readers;
