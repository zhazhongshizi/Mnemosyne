use std::time::Duration;

use mnemosyne_protocol::{
    identity::{PrincipalId, ProjectId, Scope, WorkspaceId},
    overview::{
        OVERVIEW_CREDENTIAL_COUNT_MAX, OVERVIEW_CREDENTIAL_SCAN_LIMIT, OverviewClockState,
        OverviewCountState, OverviewCredentials, OverviewGrantState, OverviewOtherGrants,
        OverviewPermit, OverviewPermitOperation, OverviewPermitState, OverviewProjectState,
        OverviewProtectionState, OverviewSubjectState, OverviewWorkspaceState, ServerFacts,
        encode_workspace_proof_input, is_lowercase_hex_64,
    },
    write_guard::WriteOperation,
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::{
    admin::{OpenPermitEvaluation, evaluate_open_permit, within_permit_disclosure_window},
    protection_time,
};
use crate::{
    RequestOptions, StorageError, StorageHandle,
    clock::{DisclosureTime, SecurityClock},
    identity::db,
};

const MAX_SAFE_VERSION: i64 = 9_007_199_254_740_991;
const OVERVIEW_QUEUE_BUDGET: Duration = Duration::from_millis(500);
const OVERVIEW_EXECUTION_BUDGET: Duration = Duration::from_millis(1000);

const CREDENTIALS_BY_PRINCIPAL_SQL: &str = "
    SELECT issued_at_ms, expires_at_ms, revoked_at_ms
    FROM identity_agent_credentials INDEXED BY identity_credentials_principal_id
    WHERE principal_id = ?1
    LIMIT ?2";

const PENDING_ISSUANCES_BY_PRINCIPAL_SQL: &str = "
    SELECT 1
    FROM identity_agent_issuances INDEXED BY identity_issuances_principal
    WHERE principal_id = ?1 AND state IN ('incomplete', 'cleanup_pending')
    LIMIT ?2";

const OPEN_PROJECT_PERMIT_SQL: &str = "
    SELECT permit_id, principal_id, credential_id, auth_version, write_generation,
           daemon_instance_id, issued_at_ms, expires_at_ms, run_deadline_ms,
           monotonic_cutoff_ms, billing_version, max_writes, max_bytes_per_write,
           max_total_bytes, used_writes, used_bytes
    FROM project_write_permits INDEXED BY write_permit_open_project
    WHERE project_id = ?1 AND closed_reason IS NULL";

fn integrity(message: &'static str) -> StorageError {
    StorageError::IntegrityFailure(message.to_owned())
}

fn sha256_lower_hex(input: &[u8]) -> [u8; 64] {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(input);
    let mut out = [0_u8; 64];
    for (i, byte) in digest.iter().copied().enumerate() {
        out[i * 2] = LUT[(byte >> 4) as usize];
        out[i * 2 + 1] = LUT[(byte & 0x0f) as usize];
    }
    out
}

fn parse_write_operation(raw: &str) -> Result<WriteOperation, StorageError> {
    match raw {
        "memory_write" => Ok(WriteOperation::MemoryWrite),
        "session_checkpoint" => Ok(WriteOperation::SessionCheckpoint),
        "memory_update" => Ok(WriteOperation::MemoryUpdate),
        "memory_archive" => Ok(WriteOperation::MemoryArchive),
        "memory_delete" => Ok(WriteOperation::MemoryDelete),
        "memory_reactivate" => Ok(WriteOperation::MemoryReactivate),
        _ => Err(integrity("unknown write permit operation")),
    }
}

struct OpenPermitRow {
    permit_id: String,
    principal_id: String,
    credential_id: String,
    auth_version: i64,
    write_generation: i64,
    daemon_instance_id: String,
    issued_at_ms: i64,
    expires_at_ms: i64,
    run_deadline_ms: i64,
    monotonic_cutoff_ms: i64,
    billing_version: i64,
    max_writes: u32,
    max_bytes_per_write: u32,
    max_total_bytes: u32,
    used_writes: u32,
    used_bytes: u32,
}

impl StorageHandle {
    /// Projects server-authoritative facts for one target `(project, workspace, principal)`
    /// inside a single worker `DEFERRED` read-only transaction with zero persistent mutations.
    pub async fn overview_facts(
        &self,
        request_id: Uuid,
        project_id: ProjectId,
        workspace_id: WorkspaceId,
        principal_id: PrincipalId,
        workspace_proof: String,
    ) -> Result<ServerFacts, StorageError> {
        if request_id.is_nil()
            || project_id.0.is_nil()
            || workspace_id.0.is_nil()
            || principal_id.0.is_nil()
            || !is_lowercase_hex_64(&workspace_proof)
        {
            return Err(StorageError::InvalidArgument(
                "invalid overview query parameters".to_owned(),
            ));
        }

        let defaults = self.default_options();
        let options = RequestOptions::immediate_backpressure(
            defaults.queue_timeout.min(OVERVIEW_QUEUE_BUDGET),
            defaults.execution_timeout.min(OVERVIEW_EXECUTION_BUDGET),
        );
        let clock = self.security_clock.clone();
        let instance = self.instance_id;

        self.read_with_options(options, move |conn| {
            if !conn.is_autocommit() {
                return Err(integrity("worker connection was not in autocommit mode"));
            }
            let tx = conn.unchecked_transaction().map_err(db)?;
            let facts = read_overview_snapshot(
                &tx,
                &clock,
                instance,
                request_id,
                project_id,
                workspace_id,
                principal_id,
                &workspace_proof,
            )?;
            facts.validate().map_err(integrity)?;
            tx.commit().map_err(db)?;
            Ok(facts)
        })
        .await
    }
}

#[allow(clippy::too_many_arguments)]
fn read_overview_snapshot(
    conn: &Connection,
    clock: &SecurityClock,
    instance: Uuid,
    request_id: Uuid,
    project_id: ProjectId,
    workspace_id: WorkspaceId,
    principal_id: PrincipalId,
    workspace_proof: &str,
) -> Result<ServerFacts, StorageError> {
    let project_str = project_id.0.to_string();
    let workspace_str = workspace_id.0.to_string();
    let principal_str = principal_id.0.to_string();

    let project_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_projects WHERE project_id = ?1)",
            [&project_str],
            |row| row.get(0),
        )
        .map_err(db)?;
    let project_state = if project_exists {
        OverviewProjectState::Registered
    } else {
        OverviewProjectState::Missing
    };

    let workspace_state = if !project_exists {
        OverviewWorkspaceState::Absent
    } else {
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
        match ws_row {
            None => OverviewWorkspaceState::Absent,
            Some((_, _, env)) if env != "native" => OverviewWorkspaceState::Unsupported,
            Some((canonical_path, object_key, _)) => {
                let proof_input = encode_workspace_proof_input(
                    request_id,
                    project_id.0,
                    workspace_id.0,
                    &canonical_path,
                    &object_key,
                )
                .ok_or_else(|| integrity("workspace record exceeds proof bounds"))?;
                let expected = sha256_lower_hex(&proof_input);
                if bool::from(expected.ct_eq(workspace_proof.as_bytes())) {
                    OverviewWorkspaceState::Matched
                } else {
                    OverviewWorkspaceState::Mismatch
                }
            }
        }
    };

    let subject_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_agents WHERE principal_id = ?1)",
            [&principal_str],
            |row| row.get(0),
        )
        .map_err(db)?;
    let subject_state = if subject_exists {
        OverviewSubjectState::Agent
    } else {
        OverviewSubjectState::Missing
    };

    if !project_exists || !subject_exists {
        return Ok(ServerFacts::missing_target(
            project_state,
            workspace_state,
            subject_state,
        ));
    }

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
    let (grant_state, grant_info) = match grant_row {
        None => (OverviewGrantState::None, None),
        Some((scope_raw, auth_version)) => {
            if !(1..=MAX_SAFE_VERSION).contains(&auth_version) {
                return Err(integrity("grant auth_version out of bounds"));
            }
            match scope_raw.as_str() {
                "read" => (OverviewGrantState::Read, Some((Scope::Read, auth_version))),
                "write" => (
                    OverviewGrantState::Write,
                    Some((Scope::Write, auth_version)),
                ),
                _ => return Err(integrity("unknown project grant scope")),
            }
        }
    };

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
    let other_grants = if has_other_grants {
        OverviewOtherGrants::Yes
    } else {
        OverviewOtherGrants::No
    };

    let enabled_at_ms = protection_time(conn, &project_str)?;
    if enabled_at_ms.is_some_and(|ms| ms <= 0) {
        return Err(integrity("invalid project write protection timestamp"));
    }
    let protection_state = if enabled_at_ms.is_some() {
        OverviewProtectionState::Enabled
    } else {
        OverviewProtectionState::Disabled
    };

    let (floor, current_generation) = clock.floor(conn)?;
    if floor < 0 || !(0..=MAX_SAFE_VERSION).contains(&current_generation) {
        return Err(integrity("invalid security_clock state"));
    }
    let sample = clock.disclosure_time(floor);
    let clock_state = if sample.is_some() {
        OverviewClockState::Available
    } else {
        OverviewClockState::Unknown
    };

    let credentials = read_credentials_summary(conn, &principal_str, sample)?;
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

    Ok(ServerFacts {
        project: project_state,
        workspace: workspace_state,
        subject: subject_state,
        grant: grant_state,
        other_grants,
        credentials: Some(credentials),
        protection: protection_state,
        clock: clock_state,
        permit: Some(permit),
    })
}

pub struct ResumeReader {
    pub project: Uuid,
    pub workspace: Uuid,
    pub principal: Uuid,
    pub path: String,
    pub key: String,
    pub selector: Uuid,
    pub verifier: [u8; 32],
}
pub(crate) fn resume_head(conn: &Connection, expected: Uuid) -> Result<PrincipalId, StorageError> {
    let valid:bool=conn.query_row(
        "SELECT instance_id=?1 AND control_protocol_version=?2 AND recovered_stale_instance IS NULL
           FROM daemon_lifecycle_ledger ORDER BY boot_seq DESC LIMIT 1",
        params![expected.to_string(),mnemosyne_protocol::CONTROL_PROTOCOL_VERSION],|r|r.get(0)).map_err(db)?;
    let admin: String = conn
        .query_row(
            "SELECT min(principal_id) FROM identity_principals
         WHERE kind='admin' HAVING count(*)=1",
            [],
            |r| r.get(0),
        )
        .map_err(db)?;
    let id = Uuid::parse_str(&admin).map_err(|_| integrity("admin"))?;
    if !valid || id.is_nil() || id.to_string() != admin {
        return Err(integrity("resume head"));
    }
    Ok(PrincipalId(id))
}
impl StorageHandle {
    pub async fn verify_resume(
        &self,
        reader: ResumeReader,
        expected: Uuid,
        boot: Option<u64>,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<PrincipalId, StorageError> {
        let clock = self.security_clock.clone();
        let pre = clock.clone();
        let instance = self.instance_id;
        let check = std::sync::Arc::new(check);
        let before = check.clone();
        let commit = check.clone();
        self.write_tx_after_preflight(
            self.default_options(),
            move |conn| {
                if !before() {
                    return Err(integrity("resume expired"));
                }
                pre.observe_checked(conn, &*before)
            },
            move |tx, now, _| {
                verify_reader_snapshot(tx, &clock, instance, reader, expected, now, boot, &*check)
            },
            Some(commit),
            None,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_reader_snapshot(
    tx: &Connection,
    clock: &SecurityClock,
    instance: Uuid,
    reader: ResumeReader,
    expected: Uuid,
    now: i64,
    boot: Option<u64>,
    check: &dyn Fn() -> bool,
) -> Result<PrincipalId, StorageError> {
    let admin = resume_head(tx, expected)?;
    let q = reader;
    let request = Uuid::new_v4();
    let proof = encode_workspace_proof_input(request, q.project, q.workspace, &q.path, &q.key)
        .ok_or_else(|| integrity("workspace"))?;
    let hash = sha256_lower_hex(&proof);
    let facts = read_overview_snapshot(
        tx,
        clock,
        instance,
        request,
        ProjectId(q.project),
        WorkspaceId(q.workspace),
        PrincipalId(q.principal),
        std::str::from_utf8(&hash).map_err(|_| integrity("proof"))?,
    )?;
    facts.validate().map_err(integrity)?;
    if facts.project != OverviewProjectState::Registered
        || facts.workspace != OverviewWorkspaceState::Matched
        || facts.subject != OverviewSubjectState::Agent
        || facts.grant != OverviewGrantState::Read
        || facts.other_grants != OverviewOtherGrants::No
        || facts.clock != OverviewClockState::Available
        || !facts.credentials.is_some_and(|c| {
            c.state == OverviewCountState::Known
                && c.active == Some(1)
                && c.pending == Some(0)
                && c.undetermined == Some(0)
        })
        || !matches!(
            (facts.protection, facts.permit.map(|p| p.state)),
            (
                OverviewProtectionState::Disabled,
                Some(OverviewPermitState::NotApplicable)
            ) | (
                OverviewProtectionState::Enabled,
                Some(OverviewPermitState::NoneVisible)
            )
        )
    {
        return Err(integrity("reader scope"));
    }
    let sample = clock
        .disclosure_time(now)
        .ok_or(StorageError::ClockUnavailable)?;
    // The overview is per principal. Additionally rule out other usable
    // credentials globally, including ambiguous expiry, in this same snapshot.
    let mut stmt=tx.prepare(
    "SELECT credential_id,principal_id,backend,verifier,issued_at_ms,expires_at_ms,revoked_at_ms
       FROM identity_agent_credentials LIMIT 33").map_err(db)?;
    let mut rows = stmt.query([]).map_err(db)?;
    let mut found = false;
    let mut count = 0;
    while let Some(r) = rows.next().map_err(db)? {
        count += 1;
        let expires: i64 = r.get(5).map_err(db)?;
        let issued: i64 = r.get(4).map_err(db)?;
        if count > 32 || expires <= issued {
            return Err(integrity("credential bounds"));
        }
        if r.get::<_, Option<i64>>(6).map_err(db)?.is_some() || expires <= sample.wall_ms {
            continue;
        }
        if found
            || issued > now
            || expires <= sample.upper_wall_ms
            || r.get::<_, String>(0).map_err(db)? != q.selector.to_string()
            || r.get::<_, String>(1).map_err(db)? != q.principal.to_string()
            || r.get::<_, String>(2).map_err(db)? != "protected_file"
            || !bool::from(
                q.verifier
                    .as_slice()
                    .ct_eq(&r.get::<_, Vec<u8>>(3).map_err(db)?),
            )
        {
            return Err(integrity("reader mismatch"));
        }
        found = true;
    }
    let clear: bool = tx
        .query_row(
            "SELECT count(*)<=32 AND count(CASE WHEN state IN ('incomplete','cleanup_pending')
             OR credential_id=?1 THEN 1 END)=0
           FROM (SELECT credential_id,state FROM identity_agent_issuances LIMIT 33)",
            [q.selector.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if !found || !clear || !check() {
        return Err(integrity("reader unavailable"));
    }
    if let Some(start) = boot {
        let started = i64::try_from(start).map_err(|_| integrity("start"))?;
        tx.execute(
            "INSERT INTO daemon_lifecycle_ledger
                (instance_id,control_protocol_version,started_at_unix_ms,recovered_stale_instance)
             VALUES(?1,?2,?3,NULL)",
            params![
                instance.to_string(),
                mnemosyne_protocol::CONTROL_PROTOCOL_VERSION,
                started
            ],
        )
        .map_err(db)?;
    }
    if !check() {
        return Err(integrity("expired"));
    }

    Ok(admin)
}
fn read_credentials_summary(
    conn: &Connection,
    principal: &str,
    sample: Option<DisclosureTime>,
) -> Result<OverviewCredentials, StorageError> {
    let limit = i64::try_from(OVERVIEW_CREDENTIAL_SCAN_LIMIT)
        .map_err(|_| integrity("invalid credential scan limit"))?;

    let mut cred_stmt = conn.prepare(CREDENTIALS_BY_PRINCIPAL_SQL).map_err(db)?;
    let cred_rows = cred_stmt
        .query_map(params![principal, limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db)?;

    let mut pending_stmt = conn
        .prepare(PENDING_ISSUANCES_BY_PRINCIPAL_SQL)
        .map_err(db)?;
    let pending_rows = pending_stmt
        .query_map(params![principal, limit], |_| Ok(()))
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db)?;

    if cred_rows.len() > OVERVIEW_CREDENTIAL_COUNT_MAX as usize
        || pending_rows.len() > OVERVIEW_CREDENTIAL_COUNT_MAX as usize
    {
        return Ok(OverviewCredentials::unknown());
    }

    let mut active = 0_u32;
    let mut expired = 0_u32;
    let mut revoked = 0_u32;
    let mut undetermined = 0_u32;

    for (issued_at_ms, expires_at_ms, revoked_at_ms) in cred_rows {
        if expires_at_ms <= issued_at_ms {
            return Err(integrity("credential expiry does not exceed issue time"));
        }
        if revoked_at_ms.is_some() {
            revoked += 1;
        } else if let Some(time) = sample {
            if expires_at_ms <= time.wall_ms {
                expired += 1;
            } else if expires_at_ms > time.upper_wall_ms {
                active += 1;
            } else {
                undetermined += 1;
            }
        } else {
            undetermined += 1;
        }
    }

    let pending =
        u32::try_from(pending_rows.len()).map_err(|_| integrity("pending count overflow"))?;

    Ok(OverviewCredentials {
        state: OverviewCountState::Known,
        active: Some(active),
        expired: Some(expired),
        revoked: Some(revoked),
        undetermined: Some(undetermined),
        pending: Some(pending),
    })
}

#[allow(clippy::too_many_arguments)]
fn read_permit_summary(
    conn: &Connection,
    clock: &SecurityClock,
    instance: Uuid,
    project: &str,
    principal: &str,
    grant_info: Option<(Scope, i64)>,
    enabled_at_ms: Option<i64>,
    current_generation: i64,
    sample: Option<DisclosureTime>,
) -> Result<OverviewPermit, StorageError> {
    let Some(enabled_at_ms) = enabled_at_ms else {
        return Ok(OverviewPermit::state_only(
            OverviewPermitState::NotApplicable,
        ));
    };
    let Some(time) = sample else {
        return Ok(OverviewPermit::state_only(OverviewPermitState::Unknown));
    };

    let open_row = conn
        .query_row(OPEN_PROJECT_PERMIT_SQL, [project], |r| {
            Ok(OpenPermitRow {
                permit_id: r.get(0)?,
                principal_id: r.get(1)?,
                credential_id: r.get(2)?,
                auth_version: r.get(3)?,
                write_generation: r.get(4)?,
                daemon_instance_id: r.get(5)?,
                issued_at_ms: r.get(6)?,
                expires_at_ms: r.get(7)?,
                run_deadline_ms: r.get(8)?,
                monotonic_cutoff_ms: r.get(9)?,
                billing_version: r.get(10)?,
                max_writes: r.get(11)?,
                max_bytes_per_write: r.get(12)?,
                max_total_bytes: r.get(13)?,
                used_writes: r.get(14)?,
                used_bytes: r.get(15)?,
            })
        })
        .optional()
        .map_err(db)?;

    let Some(row) = open_row else {
        return Ok(OverviewPermit::state_only(OverviewPermitState::NoneVisible));
    };
    if row.principal_id != principal {
        return Ok(OverviewPermit::state_only(OverviewPermitState::NoneVisible));
    }
    let Some(time) = within_permit_disclosure_window(row.issued_at_ms, Some(time)) else {
        return Ok(OverviewPermit::state_only(OverviewPermitState::NoneVisible));
    };

    // Disclosable open row for `(project, principal)`: strictly verify all v13 invariants.
    let Some((Scope::Write, grant_version)) = grant_info else {
        return Err(integrity("open write permit lacks matching write grant"));
    };
    if !(1..=MAX_SAFE_VERSION).contains(&row.auth_version)
        || grant_version != row.auth_version
        || !(0..=MAX_SAFE_VERSION).contains(&row.write_generation)
    {
        return Err(integrity("open write permit auth/generation invalid"));
    }

    let (cred_issued_at_ms, cred_expires_at_ms, cred_revoked_at_ms) = conn
        .query_row(
            "SELECT issued_at_ms, expires_at_ms, revoked_at_ms
             FROM identity_agent_credentials
             WHERE credential_id = ?1 AND principal_id = ?2",
            params![row.credential_id, principal],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or_else(|| integrity("open write permit references missing credential"))?;

    if cred_revoked_at_ms.is_some()
        || cred_issued_at_ms <= enabled_at_ms
        || cred_expires_at_ms <= cred_issued_at_ms
        || row.issued_at_ms <= 0
        || row.expires_at_ms <= row.issued_at_ms
        || !matches!(
            row.expires_at_ms.checked_sub(row.issued_at_ms),
            Some(1..=1_800_000)
        )
        || row.expires_at_ms > cred_expires_at_ms
        || row.expires_at_ms > row.run_deadline_ms
        || row.monotonic_cutoff_ms <= 0
    {
        return Err(integrity(
            "open write permit violates credential or deadline invariant",
        ));
    }

    let max_total_cap = 262_144.min(
        row.max_writes
            .checked_mul(row.max_bytes_per_write)
            .ok_or_else(|| integrity("permit byte cap overflow"))?,
    );
    if row.billing_version != 1
        || !(1..=32).contains(&row.max_writes)
        || !(1..=16_384).contains(&row.max_bytes_per_write)
        || !(row.max_bytes_per_write..=max_total_cap).contains(&row.max_total_bytes)
        || row.used_writes > row.max_writes
        || row.used_bytes > row.max_total_bytes
    {
        return Err(integrity("open write permit budget bounds invalid"));
    }

    let mut ops_stmt = conn
        .prepare(
            "SELECT operation, max_writes, used_writes
             FROM project_write_permit_ops
             WHERE permit_id = ?1",
        )
        .map_err(db)?;
    let mut raw_ops = ops_stmt
        .query_map([&row.permit_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, u32>(2)?,
            ))
        })
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db)?;

    if !(1..=6).contains(&raw_ops.len()) {
        return Err(integrity("open write permit has invalid operation count"));
    }

    let mut parsed_ops = Vec::with_capacity(raw_ops.len());
    for (name, max_w, used_w) in raw_ops.drain(..) {
        let op = parse_write_operation(&name)?;
        if !(1..=row.max_writes).contains(&max_w) || used_w > max_w {
            return Err(integrity("open write permit operation limit invalid"));
        }
        let left = max_w
            .checked_sub(used_w)
            .ok_or_else(|| integrity("operation remaining underflow"))?;
        parsed_ops.push((op, max_w, used_w, left));
    }
    parsed_ops.sort_unstable_by_key(|item| item.0.code());
    if parsed_ops
        .windows(2)
        .any(|pair| pair[0].0.code() >= pair[1].0.code())
    {
        return Err(integrity("duplicate write permit operation"));
    }

    let sum_max = parsed_ops
        .iter()
        .try_fold(0_u32, |acc, item| acc.checked_add(item.1))
        .ok_or_else(|| integrity("operation max sum overflow"))?;
    let sum_used = parsed_ops
        .iter()
        .try_fold(0_u32, |acc, item| acc.checked_add(item.2))
        .ok_or_else(|| integrity("operation used sum overflow"))?;
    if sum_max < row.max_writes || sum_used != row.used_writes {
        return Err(integrity("operation totals contradict permit totals"));
    }

    let instance_str = instance.to_string();
    let eval = evaluate_open_permit(
        row.write_generation,
        current_generation,
        &row.daemon_instance_id,
        &instance_str,
        clock.permit_fault(),
        row.expires_at_ms,
        row.monotonic_cutoff_ms,
        time,
    )?;

    match eval {
        OpenPermitEvaluation::GenerationChanged | OpenPermitEvaluation::DaemonRestarted => {
            Ok(OverviewPermit::state_only(OverviewPermitState::Inactive))
        }
        OpenPermitEvaluation::Expired => {
            Ok(OverviewPermit::state_only(OverviewPermitState::Expired))
        }
        OpenPermitEvaluation::ClockFault | OpenPermitEvaluation::EligibilityUnknown => {
            Ok(OverviewPermit::state_only(OverviewPermitState::Unknown))
        }
        OpenPermitEvaluation::Active {
            remaining_ms_at_sample,
        } => {
            if !(1..=1_800_000).contains(&remaining_ms_at_sample) {
                return Err(integrity(
                    "active permit remaining_ms_at_sample out of bounds",
                ));
            }
            let writes_left = row
                .max_writes
                .checked_sub(row.used_writes)
                .ok_or_else(|| integrity("permit writes_left underflow"))?;
            let logical_bytes_left = row
                .max_total_bytes
                .checked_sub(row.used_bytes)
                .ok_or_else(|| integrity("permit logical_bytes_left underflow"))?;
            let operations = parsed_ops
                .into_iter()
                .map(|(op, _, _, left)| OverviewPermitOperation { op, left })
                .collect();

            Ok(OverviewPermit {
                state: OverviewPermitState::Active,
                writes_left: Some(writes_left),
                logical_bytes_left: Some(logical_bytes_left),
                per_write_limit: Some(row.max_bytes_per_write),
                remaining_ms_at_sample: Some(remaining_ms_at_sample),
                operations: Some(operations),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use mnemosyne_protocol::{
        CredentialBackendKind,
        identity::CredentialId,
        memory::{CreateMemory, MemoryContent, MemoryKind},
        write_guard::{IssueWritePermit, OperationLimit},
    };

    use super::*;
    use crate::{
        AgentIssuancePlan, DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir, StorageConfig,
        StorageWorker, apply_migrations,
        clock::ClockSource,
        identity::{AuthenticatedAgent, WorkspaceBinding},
    };

    #[derive(Clone)]
    struct ControlledClock(Arc<Mutex<(SystemTime, Duration)>>);

    impl ControlledClock {
        fn new() -> Self {
            Self(Arc::new(Mutex::new((
                UNIX_EPOCH + Duration::from_secs(1_800_000_000),
                Duration::ZERO,
            ))))
        }

        fn wall(&self) -> SystemTime {
            self.0.lock().unwrap().0
        }

        fn set(&self, wall: SystemTime, monotonic: Duration) {
            *self.0.lock().unwrap() = (wall, monotonic);
        }
    }

    impl ClockSource for ControlledClock {
        fn read(&self) -> (SystemTime, Duration) {
            *self.0.lock().unwrap()
        }
    }

    fn make_proof(
        request_id: Uuid,
        project_id: ProjectId,
        workspace_id: WorkspaceId,
        canonical_path: &str,
        object_key: &str,
    ) -> String {
        let input = encode_workspace_proof_input(
            request_id,
            project_id.0,
            workspace_id.0,
            canonical_path,
            object_key,
        )
        .unwrap();
        std::str::from_utf8(&sha256_lower_hex(&input))
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn resume_reader_requires_exact_live_slot_and_one_clean_boot() {
        check_resume_reader(false).await;
    }

    #[tokio::test]
    async fn resume_reader_expires_between_boot_and_activation() {
        check_resume_reader(true).await;
    }

    async fn check_resume_reader(expire_at_activation: bool) {
        let dir = IsolatedTempDir::new("resume-reader").unwrap();
        let clock = ControlledClock::new();
        let start = clock.wall();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let mut cfg = StorageConfig::new(dir.path().join("mnemosyne.db"));
        cfg.instance_id = Some(b);
        let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
        let s = worker.handle();
        s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        let admin = s.initialize_admin_principal().await.unwrap();
        s.record_daemon_boot(
            a.to_string(),
            mnemosyne_protocol::CONTROL_PROTOCOL_VERSION,
            None,
            1,
        )
        .await
        .unwrap();
        let project = s
            .create_project(admin, "synthetic".into())
            .await
            .unwrap()
            .project_id;
        let path = dir.path().to_str().unwrap().to_owned();
        let workspace = s
            .register_workspace(
                admin,
                project,
                WorkspaceBinding {
                    canonical_path: path.clone(),
                    object_key: "1a:100".into(),
                    environment: "native".into(),
                },
            )
            .await
            .unwrap()
            .workspace_id;
        let (agent, _) = s.create_agent(admin).await.unwrap();
        let cred = CredentialId(Uuid::new_v4());
        let backend = CredentialBackendKind::ProtectedSecretFile;
        s.record_agent_credential(admin, agent, cred, [1; 32], backend, 60)
            .await
            .unwrap();
        let reader = || ResumeReader {
            project: project.0,
            workspace: workspace.0,
            principal: agent.0,
            path: path.clone(),
            key: "1a:100".into(),
            selector: cred.0,
            verifier: [1; 32],
        };
        s.set_project_grant(admin, agent, project, Some(Scope::Write))
            .await
            .unwrap();
        assert!(
            s.verify_resume(reader(), a, Some(2), || true)
                .await
                .is_err()
        );
        s.set_project_grant(admin, agent, project, Some(Scope::Read))
            .await
            .unwrap();
        let another = s
            .create_project(admin, "second".into())
            .await
            .unwrap()
            .project_id;
        s.set_project_grant(admin, agent, another, Some(Scope::Read))
            .await
            .unwrap();
        assert!(
            s.verify_resume(reader(), a, Some(2), || true)
                .await
                .is_err()
        );
        s.set_project_grant(admin, agent, another, None)
            .await
            .unwrap();
        let mut wrong = reader();
        wrong.verifier = [2; 32];
        assert!(s.verify_resume(wrong, a, Some(2), || true).await.is_err());
        let mut wrong = reader();
        wrong.selector = Uuid::new_v4();
        assert!(s.verify_resume(wrong, a, Some(2), || true).await.is_err());
        assert!(
            s.verify_resume(reader(), a, Some(2), || false)
                .await
                .is_err()
        );
        let (other, _) = s.create_agent(admin).await.unwrap();
        let second = CredentialId(Uuid::new_v4());
        s.record_agent_credential(admin, other, second, [2; 32], backend, 60)
            .await
            .unwrap();
        assert!(
            s.verify_resume(reader(), a, Some(2), || true)
                .await
                .is_err()
        );
        s.revoke_agent_credential(admin, second).await.unwrap();
        // Cancel after the INSERT, before the worker enters COMMIT.
        let calls = std::sync::atomic::AtomicUsize::new(0);
        assert!(
            s.verify_resume(reader(), a, Some(2), move || calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                < 2)
                .await
                .is_err()
        );
        // Fixed wall time skips UPDATE. Preflight, pre-INSERT and post-INSERT
        // pass. Only the worker's final COMMIT gate sees the fault.
        for (ms, cancelled) in [(15_000, false), (15_001, false), (14_999, true)] {
            let calls = std::sync::atomic::AtomicUsize::new(0);
            let result = s
                .verify_resume(reader(), a, Some(2), move || {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 3
                        || (ms < 15_000 && !cancelled)
                })
                .await;
            assert!(matches!(result, Err(StorageError::Cancelled)));
            let boots: i64 = s
                .read(|db_conn| {
                    db_conn
                        .query_row("SELECT count(*) FROM daemon_lifecycle_ledger", [], |r| {
                            r.get(0)
                        })
                        .map_err(db)
                })
                .await
                .unwrap();
            assert_eq!(boots, 1);
        }
        // With wall time fixed, a successful admission must change exactly
        // one row (the boot). No business, grant, receipt or budget writes.
        let changes = || s.read(|db| Ok(db.total_changes()));
        let initial_changes = changes().await.unwrap();
        assert_eq!(
            s.verify_resume(reader(), a, Some(2), || true)
                .await
                .unwrap(),
            admin
        );
        assert_eq!(changes().await.unwrap(), initial_changes + 1);
        if expire_at_activation {
            s.verify_resume(reader(), b, None, || true).await.unwrap();
            let elapsed = Duration::from_secs(60);
            clock.set(start + elapsed, elapsed);
            assert!(s.verify_resume(reader(), b, None, || true).await.is_err());
            let boots: i64 = s
                .read(|conn| {
                    conn.query_row("SELECT count(*) FROM daemon_lifecycle_ledger", [], |r| {
                        r.get(0)
                    })
                    .map_err(db)
                })
                .await
                .unwrap();
            assert_eq!(boots, 2);
            worker.shutdown().await.unwrap();
            return;
        }
        assert!(
            s.verify_resume(reader(), a, Some(3), || true)
                .await
                .is_err()
        );
        s.enable_project_write_protection(admin, project, true)
            .await
            .unwrap();
        s.verify_resume(reader(), b, None, || true).await.unwrap();
        let pending = CredentialId(Uuid::new_v4());
        s.begin_agent_issuance(AgentIssuancePlan {
            admin,
            principal: other,
            credential: pending,
            data_dir_id: "a".repeat(64),
            backend,
            ttl_seconds: 600,
        })
        .await
        .unwrap();
        assert!(s.verify_resume(reader(), b, None, || true).await.is_err());
        s.commit_agent_issuance(admin, pending, [3; 32], backend)
            .await
            .unwrap();
        s.revoke_agent_credential(admin, pending).await.unwrap();
        let initial_changes = changes().await.unwrap();
        s.verify_resume(reader(), b, None, || true).await.unwrap();
        assert_eq!(changes().await.unwrap(), initial_changes);
        // The global cap includes revoked credentials from other principals.
        for n in 4..=32 {
            let id = CredentialId(Uuid::new_v4());
            s.record_agent_credential(admin, other, id, [n; 32], backend, 60)
                .await
                .unwrap();
            s.revoke_agent_credential(admin, id).await.unwrap();
        }
        s.verify_resume(reader(), b, None, || true).await.unwrap();
        for seconds in [55, 60] {
            clock.set(
                start + Duration::from_secs(seconds),
                Duration::from_secs(seconds),
            );
            assert!(s.verify_resume(reader(), b, None, || true).await.is_err());
        }
        let replacement = CredentialId(Uuid::new_v4());
        s.record_agent_credential(admin, agent, replacement, [33; 32], backend, 600)
            .await
            .unwrap();
        assert!(s.verify_resume(reader(), b, None, || true).await.is_err());
        let mut fresh = reader();
        fresh.selector = replacement.0;
        fresh.verifier = [33; 32];
        assert!(s.verify_resume(fresh, b, None, || true).await.is_err());
        // Advance the sample so preflight must update the persistent floor.
        // A fault after sampling must leave even the autocommit write untouched.
        let floor = || {
            s.read(|conn| {
                conn.query_row(
                    "SELECT last_accepted_ms FROM security_clock WHERE singleton = 1",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(db)
            })
        };
        let prior = floor().await.unwrap();
        let elapsed = Duration::from_secs(61);
        clock.set(start + elapsed, elapsed);
        for (ms, cancelled) in [(15_000, false), (15_001, false), (14_999, true)] {
            let calls = std::sync::atomic::AtomicUsize::new(0);
            let result = s
                .verify_resume(reader(), b, None, move || {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
                        || (ms < 15_000 && !cancelled)
                })
                .await;
            assert!(matches!(result, Err(StorageError::Cancelled)));
            assert_eq!(floor().await.unwrap(), prior);
        }
        // A timely observation persists even if the credential is rejected.
        assert!(s.verify_resume(reader(), b, None, || true).await.is_err());
        assert_eq!(floor().await.unwrap(), prior + 1000);
        clock.set(start, Duration::from_secs(61));
        assert!(s.verify_resume(reader(), b, None, || true).await.is_err());
        let boots: i64 = s
            .read(|conn| {
                conn.query_row("SELECT count(*) FROM daemon_lifecycle_ledger", [], |r| {
                    r.get(0)
                })
                .map_err(db)
            })
            .await
            .unwrap();
        assert_eq!(boots, 2);
        worker.shutdown().await.unwrap();
    }
    #[test]
    fn credential_and_permit_queries_use_bounded_indexes_without_full_scans() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_migrations(&mut conn, DAEMON_BOOTSTRAP_MIGRATIONS).unwrap();

        for (sql, expected_idx) in [
            (
                CREDENTIALS_BY_PRINCIPAL_SQL,
                "USING INDEX identity_credentials_principal_id",
            ),
            (
                PENDING_ISSUANCES_BY_PRINCIPAL_SQL,
                "USING INDEX identity_issuances_principal",
            ),
            (
                OPEN_PROJECT_PERMIT_SQL,
                "USING INDEX write_permit_open_project",
            ),
        ] {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let plan = if sql == OPEN_PROJECT_PERMIT_SQL {
                stmt.query_map(["proj"], |r| r.get::<_, String>(3))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap()
                    .join("\n")
            } else {
                stmt.query_map(params!["principal", 33_i64], |r| r.get::<_, String>(3))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap()
                    .join("\n")
            };
            assert!(plan.contains(expected_idx), "unexpected plan:\n{plan}");
            assert!(!plan.contains("SCAN"), "unexpected full scan:\n{plan}");
            assert!(!plan.contains("TEMP B-TREE"), "unexpected sort:\n{plan}");
        }
    }

    #[tokio::test]
    async fn target_isolation_credential_32_33_bounds_and_zero_persistent_changes() {
        let dir = IsolatedTempDir::new("overview-storage-targets").unwrap();
        let clock = ControlledClock::new();
        let t0 = clock.wall();
        let mut cfg = StorageConfig::new(dir.path().join("overview.db"));
        let instance = Uuid::new_v4();
        cfg.instance_id = Some(instance);
        let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
        let storage = worker.handle();
        storage.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        let admin = storage.initialize_admin_principal().await.unwrap();

        // Two distinct projects sharing the same display name; project name must never appear.
        let p_a = storage
            .create_project(admin, "SameSecretName".into())
            .await
            .unwrap()
            .project_id;
        let p_b = storage
            .create_project(admin, "SameSecretName".into())
            .await
            .unwrap()
            .project_id;

        let ws_a = storage
            .register_workspace(
                admin,
                p_a,
                WorkspaceBinding {
                    canonical_path: "/synthetic/ws-a".into(),
                    object_key: "1a:100".into(),
                    environment: "native".into(),
                },
            )
            .await
            .unwrap()
            .workspace_id;
        let ws_b = storage
            .register_workspace(
                admin,
                p_b,
                WorkspaceBinding {
                    canonical_path: "/synthetic/ws-b".into(),
                    object_key: "1a:200".into(),
                    environment: "native".into(),
                },
            )
            .await
            .unwrap()
            .workspace_id;
        let ws_wsl = storage
            .register_workspace(
                admin,
                p_a,
                WorkspaceBinding {
                    canonical_path: "/synthetic/ws-a".into(),
                    object_key: "1a:100".into(),
                    environment: "wsl:arch".into(),
                },
            )
            .await
            .unwrap()
            .workspace_id;

        let (subject, _) = storage.create_agent(admin).await.unwrap();
        let (other_subject, _) = storage.create_agent(admin).await.unwrap();

        // Before any anchor observation, clock is Unknown.
        let req1 = Uuid::new_v4();
        let proof1 = make_proof(req1, p_a, ws_a, "/synthetic/ws-a", "1a:100");
        let unanchored = storage
            .overview_facts(req1, p_a, ws_a, subject, proof1)
            .await
            .unwrap();
        assert_eq!(unanchored.clock, OverviewClockState::Unknown);
        assert_eq!(unanchored.grant, OverviewGrantState::None);
        assert_eq!(
            unanchored.permit.unwrap().state,
            OverviewPermitState::NotApplicable
        );

        // Anchor clock via a fixture credential issue at t0 + 10s.
        clock.set(t0 + Duration::from_secs(10), Duration::from_secs(10));
        let mut ver = [0_u8; 32];
        ver[0] = 1;
        let c_short = CredentialId(Uuid::new_v4());
        storage
            .record_agent_credential(
                admin,
                subject,
                c_short,
                ver,
                CredentialBackendKind::ProtectedSecretFile,
                5, // expires at t0 + 15s
            )
            .await
            .unwrap();

        ver[0] = 2;
        let c_mid = CredentialId(Uuid::new_v4());
        storage
            .record_agent_credential(
                admin,
                subject,
                c_mid,
                ver,
                CredentialBackendKind::ProtectedSecretFile,
                18, // expires at t0 + 28s (inside upper_wall_ms when sampled at t0 + 25s -> upper 30s)
            )
            .await
            .unwrap();

        ver[0] = 3;
        let c_long = CredentialId(Uuid::new_v4());
        storage
            .record_agent_credential(
                admin,
                subject,
                c_long,
                ver,
                CredentialBackendKind::ProtectedSecretFile,
                600,
            )
            .await
            .unwrap();

        ver[0] = 4;
        let c_revoked = CredentialId(Uuid::new_v4());
        storage
            .record_agent_credential(
                admin,
                subject,
                c_revoked,
                ver,
                CredentialBackendKind::ProtectedSecretFile,
                600,
            )
            .await
            .unwrap();
        storage
            .revoke_agent_credential(admin, c_revoked)
            .await
            .unwrap();

        // Add 1 incomplete, 1 cleanup_pending, and 1 cleaned issuance (cleaned must NOT count as pending).
        let iss_inc = CredentialId(Uuid::new_v4());
        storage
            .begin_agent_issuance(AgentIssuancePlan {
                admin,
                principal: subject,
                credential: iss_inc,
                data_dir_id: "a".repeat(64),
                backend: CredentialBackendKind::ProtectedSecretFile,
                ttl_seconds: 600,
            })
            .await
            .unwrap();
        let iss_pend = CredentialId(Uuid::new_v4());
        storage
            .begin_agent_issuance(AgentIssuancePlan {
                admin,
                principal: subject,
                credential: iss_pend,
                data_dir_id: "a".repeat(64),
                backend: CredentialBackendKind::ProtectedSecretFile,
                ttl_seconds: 600,
            })
            .await
            .unwrap();
        storage
            .begin_unissued_agent_cleanup(admin, iss_pend, "a".repeat(64))
            .await
            .unwrap();
        let iss_clean = CredentialId(Uuid::new_v4());
        storage
            .begin_agent_issuance(AgentIssuancePlan {
                admin,
                principal: subject,
                credential: iss_clean,
                data_dir_id: "a".repeat(64),
                backend: CredentialBackendKind::ProtectedSecretFile,
                ttl_seconds: 600,
            })
            .await
            .unwrap();
        storage
            .begin_unissued_agent_cleanup(admin, iss_clean, "a".repeat(64))
            .await
            .unwrap();
        storage
            .finish_unissued_agent_cleanup(admin, iss_clean)
            .await
            .unwrap();

        // Grant read on p_a and write on p_b (other_grants = Yes).
        storage
            .set_project_grant(admin, subject, p_a, Some(Scope::Read))
            .await
            .unwrap();
        storage
            .set_project_grant(admin, subject, p_b, Some(Scope::Write))
            .await
            .unwrap();

        // Advance clock to t0 + 25s (15s after anchor -> wall=25s, upper_wall=30s).
        clock.set(t0 + Duration::from_secs(25), Duration::from_secs(25));

        // Capture full DB snapshot metrics BEFORE overview_facts to prove 0 persistent changes.
        let snapshot_metrics = |s: StorageHandle| async move {
            s.read(|conn| {
                let total_changes = conn.total_changes();
                let clock_row: (i64, i64) = conn
                    .query_row(
                        "SELECT last_accepted_ms, write_generation FROM security_clock WHERE singleton = 1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(db)?;
                let counts: (i64, i64, i64, i64) = conn
                    .query_row(
                        "SELECT
                            (SELECT count(*) FROM identity_admin_events),
                            (SELECT count(*) FROM write_guard_admin_events),
                            (SELECT count(*) FROM memory_audit_events),
                            (SELECT count(*) FROM daemon_lifecycle_ledger)",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .map_err(db)?;
                Ok((total_changes, clock_row, counts))
            })
            .await
            .unwrap()
        };

        let before = snapshot_metrics(storage.clone()).await;

        // 1. Valid matched target on p_a
        let r_ok = Uuid::new_v4();
        let facts = storage
            .overview_facts(
                r_ok,
                p_a,
                ws_a,
                subject,
                make_proof(r_ok, p_a, ws_a, "/synthetic/ws-a", "1a:100"),
            )
            .await
            .unwrap();
        assert_eq!(facts.project, OverviewProjectState::Registered);
        assert_eq!(facts.workspace, OverviewWorkspaceState::Matched);
        assert_eq!(facts.subject, OverviewSubjectState::Agent);
        assert_eq!(facts.grant, OverviewGrantState::Read);
        assert_eq!(facts.other_grants, OverviewOtherGrants::Yes);
        assert_eq!(
            facts.credentials,
            Some(OverviewCredentials {
                state: OverviewCountState::Known,
                active: Some(1),
                expired: Some(1),
                revoked: Some(1),
                undetermined: Some(1),
                pending: Some(2),
            })
        );
        let serialized = serde_json::to_string(&facts).unwrap();
        assert!(!serialized.contains("SameSecretName"));
        assert!(!serialized.contains("/synthetic/ws-a"));

        // 2. Same path different object / moved directory -> Mismatch
        let r_moved = Uuid::new_v4();
        let moved = storage
            .overview_facts(
                r_moved,
                p_a,
                ws_a,
                subject,
                make_proof(r_moved, p_a, ws_a, "/synthetic/ws-a", "1a:999"),
            )
            .await
            .unwrap();
        assert_eq!(moved.workspace, OverviewWorkspaceState::Mismatch);

        // 3. Other project's workspace queried under p_a -> Absent (never reveals p_b!)
        let r_cross = Uuid::new_v4();
        let cross = storage
            .overview_facts(
                r_cross,
                p_a,
                ws_b,
                subject,
                make_proof(r_cross, p_a, ws_b, "/synthetic/ws-b", "1a:200"),
            )
            .await
            .unwrap();
        assert_eq!(cross.workspace, OverviewWorkspaceState::Absent);

        // 4. WSL workspace -> Unsupported
        let r_wsl = Uuid::new_v4();
        let wsl_facts = storage
            .overview_facts(
                r_wsl,
                p_a,
                ws_wsl,
                subject,
                make_proof(r_wsl, p_a, ws_wsl, "/synthetic/ws-a", "1a:100"),
            )
            .await
            .unwrap();
        assert_eq!(wsl_facts.workspace, OverviewWorkspaceState::Unsupported);

        // 5. Admin principal queried as subject -> Missing (never exposes admin!)
        let r_admin = Uuid::new_v4();
        let admin_facts = storage
            .overview_facts(
                r_admin,
                p_a,
                ws_a,
                admin,
                make_proof(r_admin, p_a, ws_a, "/synthetic/ws-a", "1a:100"),
            )
            .await
            .unwrap();
        assert_eq!(admin_facts.subject, OverviewSubjectState::Missing);
        assert!(admin_facts.credentials.is_none() && admin_facts.permit.is_none());

        // 6. Missing project with valid ws_a -> project Missing, workspace Absent
        let missing_proj = ProjectId(Uuid::new_v4());
        let r_mp = Uuid::new_v4();
        let mp_facts = storage
            .overview_facts(
                r_mp,
                missing_proj,
                ws_a,
                subject,
                make_proof(r_mp, missing_proj, ws_a, "/synthetic/ws-a", "1a:100"),
            )
            .await
            .unwrap();
        assert_eq!(mp_facts.project, OverviewProjectState::Missing);
        assert_eq!(mp_facts.workspace, OverviewWorkspaceState::Absent);

        let after = snapshot_metrics(storage.clone()).await;
        assert_eq!(
            before, after,
            "overview_facts must have zero SQLite total_changes, clock, audit, or ledger impact"
        );

        // 7. 32 vs 33 committed credentials boundary on other_subject
        storage
            .set_project_grant(admin, other_subject, p_a, Some(Scope::Read))
            .await
            .unwrap();
        for i in 0..32_u8 {
            let mut v = [7_u8; 32];
            v[0] = i;
            storage
                .record_agent_credential(
                    admin,
                    other_subject,
                    CredentialId(Uuid::new_v4()),
                    v,
                    CredentialBackendKind::ProtectedSecretFile,
                    600,
                )
                .await
                .unwrap();
        }
        let r_32 = Uuid::new_v4();
        let facts_32 = storage
            .overview_facts(
                r_32,
                p_a,
                ws_a,
                other_subject,
                make_proof(r_32, p_a, ws_a, "/synthetic/ws-a", "1a:100"),
            )
            .await
            .unwrap();
        assert_eq!(
            facts_32.credentials.as_ref().unwrap().state,
            OverviewCountState::Known
        );
        assert_eq!(facts_32.credentials.as_ref().unwrap().active, Some(32));

        let mut v33 = [8_u8; 32];
        v33[0] = 33;
        storage
            .record_agent_credential(
                admin,
                other_subject,
                CredentialId(Uuid::new_v4()),
                v33,
                CredentialBackendKind::ProtectedSecretFile,
                600,
            )
            .await
            .unwrap();
        let r_33 = Uuid::new_v4();
        let facts_33 = storage
            .overview_facts(
                r_33,
                p_a,
                ws_a,
                other_subject,
                make_proof(r_33, p_a, ws_a, "/synthetic/ws-a", "1a:100"),
            )
            .await
            .unwrap();
        assert_eq!(facts_33.credentials, Some(OverviewCredentials::unknown()));

        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn permit_accounting_clock_edges_retention_hiding_and_tamper_fail_closed() {
        let dir = IsolatedTempDir::new("overview-storage-permits").unwrap();
        let clock = ControlledClock::new();
        let t0 = clock.wall();
        let mut cfg = StorageConfig::new(dir.path().join("permits.db"));
        let instance = Uuid::new_v4();
        cfg.instance_id = Some(instance);
        let (worker, _) = StorageWorker::open_with_clock(cfg.clone(), (), clock.clone()).unwrap();
        let storage = worker.handle();
        storage.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        let admin = storage.initialize_admin_principal().await.unwrap();
        let project = storage
            .create_project(admin, "Protected".into())
            .await
            .unwrap()
            .project_id;
        let ws = storage
            .register_workspace(
                admin,
                project,
                WorkspaceBinding {
                    canonical_path: "/synthetic/protected".into(),
                    object_key: "2b:1".into(),
                    environment: "native".into(),
                },
            )
            .await
            .unwrap()
            .workspace_id;
        let (writer, _) = storage.create_agent(admin).await.unwrap();
        let (other, _) = storage.create_agent(admin).await.unwrap();
        storage
            .set_project_grant(admin, writer, project, Some(Scope::Write))
            .await
            .unwrap();
        storage
            .set_project_grant(admin, other, project, Some(Scope::Write))
            .await
            .unwrap();

        clock.set(t0 + Duration::from_secs(1), Duration::from_secs(1));
        storage
            .enable_project_write_protection(admin, project, true)
            .await
            .unwrap();

        let query = |s: StorageHandle, who: PrincipalId| async move {
            let rid = Uuid::new_v4();
            s.overview_facts(
                rid,
                project,
                ws,
                who,
                make_proof(rid, project, ws, "/synthetic/protected", "2b:1"),
            )
            .await
        };

        // Enabled with no permit -> NoneVisible
        assert_eq!(
            query(storage.clone(), writer)
                .await
                .unwrap()
                .permit
                .unwrap()
                .state,
            OverviewPermitState::NoneVisible
        );

        // Issue post-enable credential and active permit for `writer`
        clock.set(t0 + Duration::from_secs(2), Duration::from_secs(2));
        let verifier = [42_u8; 32];
        let cred = CredentialId(Uuid::new_v4());
        let cred_exp = storage
            .record_agent_credential(
                admin,
                writer,
                cred,
                verifier,
                CredentialBackendKind::ProtectedSecretFile,
                1800,
            )
            .await
            .unwrap();
        let status = storage
            .project_write_protection_status(project, Some(writer), None, None)
            .await
            .unwrap();
        storage
            .issue_project_write_permit(
                admin,
                IssueWritePermit {
                    project_id: project,
                    principal_id: writer,
                    credential_id: cred,
                    issue_request_id: Uuid::new_v4(),
                    expected_auth_version: status["grant"]["auth_version"].as_i64().unwrap(),
                    expected_write_generation: status["write_generation"].as_i64().unwrap(),
                    ttl_ms: 100_000, // expires at t0 + 102s
                    run_deadline_ms: cred_exp,
                    max_writes: 2,
                    max_bytes_per_write: 8192,
                    max_total_bytes: 12_288,
                    operations: vec![
                        OperationLimit {
                            operation: WriteOperation::SessionCheckpoint,
                            max_writes: 1,
                        },
                        OperationLimit {
                            operation: WriteOperation::MemoryWrite,
                            max_writes: 1,
                        },
                    ],
                },
            )
            .await
            .unwrap();

        // Another principal querying the same project sees NoneVisible (never leaks writer's permit!)
        assert_eq!(
            query(storage.clone(), other)
                .await
                .unwrap()
                .permit
                .unwrap()
                .state,
            OverviewPermitState::NoneVisible
        );

        // Writer consumes memory_write (1 of 2 total writes, exhausting memory_write while checkpoint has 1 left).
        let agent = AuthenticatedAgent {
            principal_id: writer,
            credential_id: cred,
        };
        storage
            .create_memory(
                agent,
                CreateMemory {
                    project_id: project,
                    idempotency_key: "k1".into(),
                    write_generation: None,
                    kind: MemoryKind::Working,
                    content: MemoryContent {
                        title: "T".into(),
                        body: "B".into(),
                        tags: vec![],
                        evidence_ref: None,
                    },
                },
            )
            .await
            .unwrap();

        // Sample at t0 + 10s (wall = t0+10s, upper_wall = t0+15s, expires = t0+102s -> wall_rem = 87_000ms, mono_rem = 92_000ms -> 87_000ms).
        clock.set(t0 + Duration::from_secs(10), Duration::from_secs(10));
        let active = query(storage.clone(), writer)
            .await
            .unwrap()
            .permit
            .unwrap();
        assert_eq!(active.state, OverviewPermitState::Active);
        assert_eq!(active.writes_left, Some(1));
        assert_eq!(active.per_write_limit, Some(8192));
        assert_eq!(active.remaining_ms_at_sample, Some(87_000));
        assert_eq!(
            active.operations,
            Some(vec![
                OverviewPermitOperation {
                    op: WriteOperation::MemoryWrite,
                    left: 0,
                },
                OverviewPermitOperation {
                    op: WriteOperation::SessionCheckpoint,
                    left: 1,
                },
            ])
        );

        // Conservative upper_wall_ms boundary: at t0 + 97s, wall = t0+97s < t0+102s, upper_wall = t0+102s == expires -> Unknown!
        clock.set(t0 + Duration::from_secs(97), Duration::from_secs(97));
        let edge = query(storage.clone(), writer)
            .await
            .unwrap()
            .permit
            .unwrap();
        assert_eq!(edge.state, OverviewPermitState::Unknown);
        assert!(edge.writes_left.is_none() && edge.operations.is_none());

        // Exact deadline: at t0 + 102s -> Expired!
        clock.set(t0 + Duration::from_secs(102), Duration::from_secs(102));
        let exp = query(storage.clone(), writer)
            .await
            .unwrap()
            .permit
            .unwrap();
        assert_eq!(exp.state, OverviewPermitState::Expired);
        assert!(exp.writes_left.is_none());

        // Past 24h retention cutoff (issued at t0+2s; at t0+2s+24h, upper_wall >= cutoff): hidden as NoneVisible!
        let day = Duration::from_secs(24 * 60 * 60 + 2);
        clock.set(t0 + day, day);
        let retained_hidden = query(storage.clone(), writer)
            .await
            .unwrap()
            .permit
            .unwrap();
        assert_eq!(retained_hidden.state, OverviewPermitState::NoneVisible);

        // Clock rollback latches permit_fault -> clock Unknown, permit Unknown, and subsequent continuous read does NOT clear fault!
        clock.set(t0 + Duration::from_secs(50), Duration::from_secs(100));
        let faulted = query(storage.clone(), writer).await.unwrap();
        assert_eq!(faulted.clock, OverviewClockState::Unknown);
        assert_eq!(faulted.permit.unwrap().state, OverviewPermitState::Unknown);

        worker.shutdown().await.unwrap();

        // Restart with a new instance UUID while open row still exists in DB (before cleanup): must report Inactive!
        let clock2 = ControlledClock::new();
        let next_start = t0 + Duration::from_secs(20);
        clock2.set(next_start, Duration::from_secs(1));
        cfg.instance_id = Some(Uuid::new_v4());
        let (worker2, _) = StorageWorker::open_with_clock(cfg, (), clock2).unwrap();
        let storage2 = worker2.handle();
        // Anchor clock2 without running permit cleanup (via agent authentication).
        storage2
            .authenticate_agent(cred, verifier)
            .await
            .unwrap()
            .unwrap();
        let restarted = query(storage2.clone(), writer)
            .await
            .unwrap()
            .permit
            .unwrap();
        assert_eq!(restarted.state, OverviewPermitState::Inactive);

        // Tamper internal invariant (e.g. corrupt open permit auth_version bypassing trigger): must fail closed with IntegrityFailure!
        storage2
            .write_tx(move |tx| {
                tx.execute(
                    "UPDATE project_write_permits SET auth_version = 999999 WHERE project_id = ?1",
                    [project.0.to_string()],
                )
                .map_err(db)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(matches!(
            query(storage2.clone(), writer).await,
            Err(StorageError::IntegrityFailure(_))
        ));

        worker2.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interleaved_last_write_charge_and_grant_removal_never_produce_mixed_snapshots() {
        let dir = IsolatedTempDir::new("overview-storage-interleave").unwrap();
        let clock = ControlledClock::new();
        let t0 = clock.wall();
        let mut cfg = StorageConfig::new(dir.path().join("interleave.db"));
        let instance = Uuid::new_v4();
        cfg.instance_id = Some(instance);
        let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
        let storage = worker.handle();
        storage.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        let admin = storage.initialize_admin_principal().await.unwrap();
        let project = storage
            .create_project(admin, "Interleave".into())
            .await
            .unwrap()
            .project_id;
        let ws = storage
            .register_workspace(
                admin,
                project,
                WorkspaceBinding {
                    canonical_path: "/synthetic/interleave".into(),
                    object_key: "3c:1".into(),
                    environment: "native".into(),
                },
            )
            .await
            .unwrap()
            .workspace_id;
        let (writer, _) = storage.create_agent(admin).await.unwrap();
        storage
            .set_project_grant(admin, writer, project, Some(Scope::Write))
            .await
            .unwrap();

        clock.set(t0 + Duration::from_secs(1), Duration::from_secs(1));
        storage
            .enable_project_write_protection(admin, project, true)
            .await
            .unwrap();

        clock.set(t0 + Duration::from_secs(2), Duration::from_secs(2));
        let verifier = [55_u8; 32];
        let cred = CredentialId(Uuid::new_v4());
        let cred_exp = storage
            .record_agent_credential(
                admin,
                writer,
                cred,
                verifier,
                CredentialBackendKind::ProtectedSecretFile,
                1800,
            )
            .await
            .unwrap();
        let st = storage
            .project_write_protection_status(project, Some(writer), None, None)
            .await
            .unwrap();
        storage
            .issue_project_write_permit(
                admin,
                IssueWritePermit {
                    project_id: project,
                    principal_id: writer,
                    credential_id: cred,
                    issue_request_id: Uuid::new_v4(),
                    expected_auth_version: st["grant"]["auth_version"].as_i64().unwrap(),
                    expected_write_generation: st["write_generation"].as_i64().unwrap(),
                    ttl_ms: 120_000,
                    run_deadline_ms: cred_exp,
                    max_writes: 1,
                    max_bytes_per_write: 4096,
                    max_total_bytes: 4096,
                    operations: vec![OperationLimit {
                        operation: WriteOperation::MemoryWrite,
                        max_writes: 1,
                    }],
                },
            )
            .await
            .unwrap();

        clock.set(t0 + Duration::from_secs(5), Duration::from_secs(5));
        let agent = AuthenticatedAgent {
            principal_id: writer,
            credential_id: cred,
        };

        // Phase 1 barrier: interleave concurrent overview reads with the final write charge.
        let (hold1_tx, hold1_rx) = std::sync::mpsc::channel::<()>();
        let (entered1_tx, entered1_rx) = tokio::sync::oneshot::channel::<()>();
        let blocker_storage = storage.clone();
        let blocker1 = tokio::spawn(async move {
            blocker_storage
                .read(move |_| {
                    let _ = entered1_tx.send(());
                    let _ = hold1_rx.recv();
                    Ok(())
                })
                .await
                .unwrap();
        });
        entered1_rx.await.unwrap();

        let s_obs1 = storage.clone();
        let r1 = Uuid::new_v4();
        let p1 = make_proof(r1, project, ws, "/synthetic/interleave", "3c:1");
        let obs1 = tokio::spawn(async move {
            s_obs1
                .overview_facts(r1, project, ws, writer, p1)
                .await
                .unwrap()
        });

        let s_charge = storage.clone();
        let charge_task = tokio::spawn(async move {
            s_charge
                .create_memory(
                    agent,
                    CreateMemory {
                        project_id: project,
                        idempotency_key: "final-slot".into(),
                        write_generation: None,
                        kind: MemoryKind::Working,
                        content: MemoryContent {
                            title: "Final".into(),
                            body: "Payload".into(),
                            tags: vec![],
                            evidence_ref: None,
                        },
                    },
                )
                .await
                .unwrap()
        });

        let s_obs2 = storage.clone();
        let r2 = Uuid::new_v4();
        let p2 = make_proof(r2, project, ws, "/synthetic/interleave", "3c:1");
        let obs2 = tokio::spawn(async move {
            s_obs2
                .overview_facts(r2, project, ws, writer, p2)
                .await
                .unwrap()
        });

        let _ = hold1_tx.send(());
        blocker1.await.unwrap();
        let _ = charge_task.await.unwrap();
        let snap1 = obs1.await.unwrap();
        let snap2 = obs2.await.unwrap();

        // Phase 2 barrier: interleave concurrent overview reads with grant removal.
        let (hold2_tx, hold2_rx) = std::sync::mpsc::channel::<()>();
        let (entered2_tx, entered2_rx) = tokio::sync::oneshot::channel::<()>();
        let blocker_storage2 = storage.clone();
        let blocker2 = tokio::spawn(async move {
            blocker_storage2
                .read(move |_| {
                    let _ = entered2_tx.send(());
                    let _ = hold2_rx.recv();
                    Ok(())
                })
                .await
                .unwrap();
        });
        entered2_rx.await.unwrap();

        let s_obs3 = storage.clone();
        let r3 = Uuid::new_v4();
        let p3 = make_proof(r3, project, ws, "/synthetic/interleave", "3c:1");
        let obs3 = tokio::spawn(async move {
            s_obs3
                .overview_facts(r3, project, ws, writer, p3)
                .await
                .unwrap()
        });

        let s_revoke_grant = storage.clone();
        let revoke_task = tokio::spawn(async move {
            s_revoke_grant
                .set_project_grant(admin, writer, project, None)
                .await
                .unwrap()
        });

        let s_obs4 = storage.clone();
        let r4 = Uuid::new_v4();
        let p4 = make_proof(r4, project, ws, "/synthetic/interleave", "3c:1");
        let obs4 = tokio::spawn(async move {
            s_obs4
                .overview_facts(r4, project, ws, writer, p4)
                .await
                .unwrap()
        });

        let _ = hold2_tx.send(());
        blocker2.await.unwrap();
        let _ = revoke_task.await.unwrap();

        for snap in [snap1, snap2, obs3.await.unwrap(), obs4.await.unwrap()] {
            snap.validate().unwrap();
            let p = snap.permit.unwrap();
            match (snap.grant, p.state) {
                // Before charge: write grant, 1 write left, 4096 bytes left
                (OverviewGrantState::Write, OverviewPermitState::Active)
                    if p.writes_left == Some(1)
                        && p.logical_bytes_left == Some(4096)
                        && p.operations.as_ref().unwrap()[0].left == 1 => {}
                // After charge, before grant removal: write grant, 0 writes left, <4096 bytes left
                (OverviewGrantState::Write, OverviewPermitState::Active)
                    if p.writes_left == Some(0)
                        && p.logical_bytes_left.unwrap() < 4096
                        && p.operations.as_ref().unwrap()[0].left == 0 => {}
                // After grant removal: trigger closed permit -> grant=None, permit=NoneVisible
                (OverviewGrantState::None, OverviewPermitState::NoneVisible) => {}
                other => panic!("observed mixed or inconsistent snapshot: {other:?}"),
            }
        }

        // Verify zero mutations across all tables when running a follow-up overview read.
        let snapshot_all = |s: StorageHandle| async move {
            s.read(|conn| {
                Ok((
                    conn.total_changes(),
                    conn.query_row(
                        "SELECT last_accepted_ms, write_generation FROM security_clock WHERE singleton = 1",
                        [],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                    )
                    .map_err(db)?,
                    conn.query_row(
                        "SELECT
                            (SELECT count(*) FROM identity_admin_events),
                            (SELECT count(*) FROM write_guard_admin_events),
                            (SELECT count(*) FROM memory_audit_events),
                            (SELECT count(*) FROM daemon_lifecycle_ledger),
                            (SELECT count(*) FROM memory_write_receipts),
                            (SELECT count(*) FROM protected_write_keys),
                            (SELECT count(*) FROM protected_write_outcomes),
                            (SELECT count(*) FROM memory_search_rows),
                            (SELECT count(*) FROM schema_migrations)",
                        [],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, i64>(2)?,
                                r.get::<_, i64>(3)?,
                                r.get::<_, i64>(4)?,
                                r.get::<_, i64>(5)?,
                                r.get::<_, i64>(6)?,
                                r.get::<_, i64>(7)?,
                                r.get::<_, i64>(8)?,
                            ))
                        },
                    )
                    .map_err(db)?,
                ))
            })
            .await
            .unwrap()
        };
        let pre = snapshot_all(storage.clone()).await;
        let r_check = Uuid::new_v4();
        let _ = storage
            .overview_facts(
                r_check,
                project,
                ws,
                writer,
                make_proof(r_check, project, ws, "/synthetic/interleave", "3c:1"),
            )
            .await
            .unwrap();
        let post = snapshot_all(storage.clone()).await;
        assert_eq!(pre, post);

        worker.shutdown().await.unwrap();
    }
}
