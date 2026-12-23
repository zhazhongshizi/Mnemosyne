use mnemosyne_protocol::{identity::PrincipalId, write_guard::IssueWritePermit};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::*;
use crate::clock::DisclosureTime;
use crate::{StorageHandle, memory::validate_idempotency_key};

fn invalid(message: &str) -> StorageError {
    StorageError::InvalidArgument(message.into())
}
fn conflict(message: &str) -> StorageError {
    StorageError::Conflict(message.into())
}

fn exists(conn: &Connection, project: &str) -> Result<(), StorageError> {
    let found: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_projects WHERE project_id=?1)",
            [project],
            |row| row.get(0),
        )
        .map_err(db)?;
    if found {
        Ok(())
    } else {
        Err(StorageError::NotFound)
    }
}

fn audit(
    tx: &Transaction<'_>,
    admin: PrincipalId,
    project: &str,
    action: &str,
    permit: Option<&str>,
    time: Option<i64>,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO write_guard_admin_events(project_id,actor_id,action,permit_id,occurred_at_ms)
                VALUES (?1,?2,?3,?4,?5)",
        params![project, admin.0.to_string(), action, permit, time],
    )
    .map_err(db)?;
    Ok(())
}

fn protection_result(project: &str, enabled_at: Option<i64>) -> Value {
    json!({"project_id":project,"state": if enabled_at.is_some() {"protected"} else {"unprotected"},
           "enabled_at_ms":enabled_at})
}

fn reserve_legacy(tx: &Transaction<'_>, project: &str) -> Result<(), StorageError> {
    const LIMIT: i64 = 16_384;
    let sources = [
        (
            "SELECT principal_id,operation,idempotency_key FROM memory_write_receipts WHERE project_id=?1 LIMIT ?2",
            true,
        ),
        (
            "SELECT principal_id,operation,key_mac FROM memory_replay_blocks WHERE project_id=?1 LIMIT ?2",
            false,
        ),
        (
            "SELECT principal_id,operation,key_mac FROM offline_recovery_outcomes WHERE project_id=?1 LIMIT ?2",
            false,
        ),
    ];
    let mut seen = 0;
    for (sql, raw_keys) in sources {
        let mut statement = tx.prepare(sql).map_err(db)?;
        let mut rows = statement
            .query(params![project, LIMIT + 1 - seen])
            .map_err(db)?;
        while let Some(row) = rows.next().map_err(db)? {
            seen += 1;
            if seen > LIMIT {
                return Err(conflict(
                    "too many existing write keys to enable protection",
                ));
            }
            let principal: String = row.get(0).map_err(db)?;
            let op: String = row.get(1).map_err(db)?;
            let mac: [u8; 32] = if raw_keys {
                fingerprint(
                    tx,
                    project,
                    &principal,
                    &op,
                    &row.get::<_, String>(2).map_err(db)?,
                )?
            } else {
                row.get(2).map_err(db)?
            };
            tx.execute(
                "INSERT INTO protected_write_keys VALUES (?1,?2,?3,?4)
                 ON CONFLICT(project_id,principal_id,operation,key_mac) DO NOTHING",
                params![project, principal, op, mac.as_slice()],
            )
            .map_err(db)?;
        }
    }
    Ok(())
}

fn prepare(input: &mut IssueWritePermit) -> Result<[u8; 32], StorageError> {
    const MAX_SAFE: i64 = 9_007_199_254_740_991;
    if !(1..=32).contains(&input.max_writes)
        || !(1..=16_384).contains(&input.max_bytes_per_write)
        || !(1..=1_800_000).contains(&input.ttl_ms)
        || !(1..=6).contains(&input.operations.len())
        || !(1..=MAX_SAFE).contains(&input.expected_auth_version)
        || !(0..=MAX_SAFE).contains(&input.expected_write_generation)
        || !(1..=MAX_SAFE).contains(&input.run_deadline_ms)
        || input.issue_request_id.is_nil()
        || !(input.max_bytes_per_write..=262_144.min(input.max_writes * input.max_bytes_per_write))
            .contains(&input.max_total_bytes)
        || input
            .operations
            .iter()
            .any(|op| !(1..=input.max_writes).contains(&op.max_writes))
    {
        return Err(invalid("invalid write permit parameters"));
    }
    input
        .operations
        .sort_unstable_by_key(|op| op.operation.code());
    if input
        .operations
        .windows(2)
        .any(|pair| pair[0].operation == pair[1].operation)
        || input.operations.iter().map(|op| op.max_writes).sum::<u32>() < input.max_writes
    {
        return Err(invalid("invalid write permit operation limits"));
    }
    let mut hash = Sha256::new();
    hash.update(b"mnemosyne write permit issue v1\0");
    hash.update(serde_json::to_vec(input).map_err(|_| invalid("invalid write permit parameters"))?);
    Ok(hash.finalize().into())
}

struct PermitStatus {
    id: String,
    closed: Option<String>,
    closed_at: Option<i64>,
    issued_at: i64,
    expires: i64,
    mono_ms: i64,
    boot: String,
    generation: i64,
    result: Value,
}

fn permit_retention_cutoff(issued_at: i64) -> i64 {
    // Closure can be stamped later by cleanup. Issue time is the immutable
    // lower bound on closure, so a late cleanup cannot reopen disclosure.
    issued_at.saturating_add(RETENTION_MS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenPermitEvaluation {
    GenerationChanged,
    DaemonRestarted,
    ClockFault,
    Expired,
    EligibilityUnknown,
    Active { remaining_ms_at_sample: u64 },
}

impl OpenPermitEvaluation {
    const fn admin_state_str(self) -> &'static str {
        match self {
            Self::GenerationChanged => "generation_changed",
            Self::DaemonRestarted => "daemon_restarted",
            Self::ClockFault => "clock_fault",
            Self::Expired => "expired",
            Self::EligibilityUnknown => "eligibility_unknown",
            Self::Active { .. } => "active",
        }
    }
}

pub(super) fn within_permit_disclosure_window(
    issued_at_ms: i64,
    time: Option<DisclosureTime>,
) -> Option<DisclosureTime> {
    let cutoff = permit_retention_cutoff(issued_at_ms);
    time.filter(|t| t.upper_wall_ms < cutoff)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_open_permit(
    permit_generation: i64,
    current_generation: i64,
    permit_boot: &str,
    current_instance: &str,
    permit_fault: bool,
    expires_at_ms: i64,
    monotonic_cutoff_ms: i64,
    time: DisclosureTime,
) -> Result<OpenPermitEvaluation, StorageError> {
    if permit_generation != current_generation {
        Ok(OpenPermitEvaluation::GenerationChanged)
    } else if permit_boot != current_instance {
        Ok(OpenPermitEvaluation::DaemonRestarted)
    } else if permit_fault {
        Ok(OpenPermitEvaluation::ClockFault)
    } else if expires_at_ms <= time.wall_ms || time.monotonic_ms >= monotonic_cutoff_ms {
        Ok(OpenPermitEvaluation::Expired)
    } else if time.upper_wall_ms >= expires_at_ms {
        Ok(OpenPermitEvaluation::EligibilityUnknown)
    } else {
        let wall_left = expires_at_ms
            .checked_sub(time.upper_wall_ms)
            .and_then(|v| u64::try_from(v).ok())
            .ok_or_else(|| StorageError::IntegrityFailure("invalid permit wall deadline".into()))?;
        let mono_left = monotonic_cutoff_ms
            .checked_sub(time.monotonic_ms)
            .and_then(|v| u64::try_from(v).ok())
            .ok_or_else(|| {
                StorageError::IntegrityFailure("invalid permit monotonic deadline".into())
            })?;
        Ok(OpenPermitEvaluation::Active {
            remaining_ms_at_sample: wall_left.min(mono_left),
        })
    }
}

fn read_status(
    conn: &Connection,
    clock: &SecurityClock,
    instance: Uuid,
    project: &str,
    permit: Option<Uuid>,
    issue: Option<Uuid>,
    time: Option<DisclosureTime>,
) -> Result<Option<Value>, StorageError> {
    let status = conn.query_row(
        "SELECT permit_id,closed_reason,closed_at_ms,expires_at_ms,monotonic_cutoff_ms,daemon_instance_id,
                write_generation,principal_id,credential_id,auth_version,issued_at_ms,run_deadline_ms,
                billing_version,max_writes,max_bytes_per_write,max_total_bytes,used_writes,used_bytes,issue_request_id
         FROM project_write_permits WHERE project_id=?1 AND (permit_id=?2 OR issue_request_id=?3
               OR (?2 IS NULL AND ?3 IS NULL AND closed_reason IS NULL))",
        params![project,permit.map(|id|id.to_string()),issue.map(|id|id.to_string())],
        |r| Ok(PermitStatus {
            id:r.get(0)?,closed:r.get(1)?,closed_at:r.get(2)?,issued_at:r.get(10)?,expires:r.get(3)?,mono_ms:r.get(4)?,
            boot:r.get(5)?,generation:r.get(6)?,result:json!({"project_id":project,
                "principal_id":r.get::<_,String>(7)?,"credential_id":r.get::<_,String>(8)?,
                "auth_version":r.get::<_,i64>(9)?,"issued_at_ms":r.get::<_,i64>(10)?,
                "run_deadline_ms":r.get::<_,i64>(11)?,"billing_version":r.get::<_,i64>(12)?,
                "max_writes":r.get::<_,u32>(13)?,"max_bytes_per_write":r.get::<_,u32>(14)?,
                "max_total_bytes":r.get::<_,u32>(15)?,"used_writes":r.get::<_,u32>(16)?,
                "used_bytes":r.get::<_,u32>(17)?,"issue_request_id":r.get::<_,String>(18)?}),
        }),
    ).optional().map_err(db)?;
    let Some(mut status) = status else {
        return Ok(None);
    };
    let Some(time) = within_permit_disclosure_window(status.issued_at, time) else {
        return Ok(None);
    };
    let (_, generation) = clock.floor(conn)?;
    let instance_text = instance.to_string();
    let state = if let Some(state) = &status.closed {
        state.as_str()
    } else {
        evaluate_open_permit(
            status.generation,
            generation,
            &status.boot,
            &instance_text,
            clock.permit_fault(),
            status.expires,
            status.mono_ms,
            time,
        )?
        .admin_state_str()
    };
    status.result["state"] = json!(state);
    status.result["permit_id"] = json!(status.id);
    status.result["write_generation"] = json!(status.generation);
    status.result["expires_at_ms"] = json!(status.expires);
    status.result["closed_at_ms"] = json!(status.closed_at);
    let mut stmt=conn.prepare("SELECT operation,max_writes,used_writes FROM project_write_permit_ops WHERE permit_id=?1 ORDER BY operation").map_err(db)?;
    let ops=stmt.query_map([&status.id], |r| Ok(json!({
        "operation":r.get::<_,String>(0)?,"max_writes":r.get::<_,u32>(1)?,"used_writes":r.get::<_,u32>(2)?
    }))).map_err(db)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?;
    status.result["operations"] = json!(ops);
    Ok(Some(status.result))
}

fn close_inactive(
    tx: &Transaction<'_>,
    clock: &SecurityClock,
    project: &str,
    instance: Uuid,
    generation: i64,
    now: i64,
) -> Result<(), StorageError> {
    let open = tx
        .query_row(
            "SELECT permit_id,daemon_instance_id,write_generation,expires_at_ms,monotonic_cutoff_ms
         FROM project_write_permits WHERE project_id=?1 AND closed_reason IS NULL",
            [project],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    if let Some((id, boot, epoch, wall, mono)) = open {
        let reason = if boot != instance.to_string() {
            "daemon_restarted"
        } else if epoch != generation {
            "generation_changed"
        } else {
            match clock.check_permit_deadline(PermitDeadline {
                wall_ms: wall,
                monotonic_ms: mono,
            }) {
                Err(StorageError::WritePermitRequired) => "expired",
                Err(err) => return Err(err),
                Ok(()) => return Err(conflict("project already has an active write permit")),
            }
        };
        tx.execute(
            "UPDATE project_write_permits SET closed_reason=?2,closed_at_ms=?3 WHERE permit_id=?1",
            params![id, reason, now],
        )
        .map_err(db)?;
    }
    Ok(())
}

impl StorageHandle {
    pub async fn enable_project_write_protection(
        &self,
        admin: PrincipalId,
        project: ProjectId,
        confirm: bool,
    ) -> Result<Value, StorageError> {
        if !confirm {
            return Err(invalid("explicit write protection confirmation required"));
        }
        let project = project.0.to_string();
        self.write_at_security_time(
            ENABLE_OPTIONS,
            move |tx, now| {
                if let Some(enabled) = protection_time(tx, &project)? {
                    return Ok(protection_result(&project, Some(enabled)));
                }
                exists(tx, &project)?;
                tx.execute(
                    "INSERT INTO project_write_protection VALUES (?1,?2)",
                    params![project, now],
                )
                .map_err(db)?;
                reserve_legacy(tx, &project)?;
                audit(tx, admin, &project, "enable", None, Some(now))?;
                Ok(protection_result(&project, Some(now)))
            },
            None,
        )
        .await
    }

    pub async fn issue_project_write_permit(
        &self,
        admin: PrincipalId,
        mut input: IssueWritePermit,
    ) -> Result<Value, StorageError> {
        let digest = prepare(&mut input)?;
        let clock = self.security_clock.clone();
        let instance = self.instance_id;
        self.write_with_permit_check(self.default_options(), move |tx,now,commit_check| {
            let project=input.project_id.0.to_string();
            let principal=input.principal_id.0.to_string();
            let credential=input.credential_id.0.to_string();
            let issue_id=input.issue_request_id.to_string();
            let existing=tx.query_row("SELECT permit_id,issue_digest FROM project_write_permits WHERE issue_request_id=?1",
                [&issue_id],|r|Ok((crate::identity::id(r,0)?,r.get::<_,[u8;32]>(1)?))).optional().map_err(db)?;
            if let Some((permit,stored))=existing {
                if !bool::from(stored.ct_eq(&digest)){return Err(conflict("write permit issuance request conflicts"));}
                return read_status(tx,&clock,instance,&project,Some(permit),None,clock.disclosure_time(now))?
                    .ok_or_else(||conflict("write permit issuance outcome is no longer visible"));
            }
            if clock.permit_fault(){return Err(StorageError::ClockUnavailable);}
            let enabled=protection_time(tx,&project)?.ok_or_else(||conflict("project write protection must be enabled first"))?;
            let (version,generation,cred_issue,cred_exp)=tx.query_row(
                "SELECT g.auth_version,t.write_generation,c.issued_at_ms,c.expires_at_ms
                 FROM identity_agent_credentials c JOIN identity_project_grants g USING(principal_id)
                 CROSS JOIN security_clock t WHERE c.credential_id=?1 AND c.principal_id=?2
                   AND c.credential_kind='legacy'
                   AND g.project_id=?3 AND g.scope='write' AND c.revoked_at_ms IS NULL AND c.expires_at_ms>?4",
                params![credential,principal,project,now],
                |r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?)),
            ).optional().map_err(db)?.ok_or_else(||conflict("active target write grant and credential required"))?;
            if version != input.expected_auth_version || generation != input.expected_write_generation || cred_issue <= enabled
            { return Err(conflict("write permit authorization or credential changed")); }
            let expires=now.checked_add(input.ttl_ms).ok_or(StorageError::ClockUnavailable)?
                .min(cred_exp).min(input.run_deadline_ms);
            if expires<=now{return Err(invalid("write permit deadline must be in the future"));}
            let deadline=clock.deadline_for(now,expires)?;
            cleanup(tx,now,instance)?;
            close_inactive(tx,&clock,&project,instance,generation,now)?;
            let used=tx.execute("INSERT INTO write_permit_credential_uses VALUES (?1) ON CONFLICT(credential_id) DO NOTHING",
                [&credential]).map_err(db)?;
            if used!=1{return Err(conflict("credential has already been issued a write permit"));}
            let permit=Uuid::new_v4();
            let id=permit.to_string();
            tx.execute("INSERT INTO project_write_permits(permit_id,issue_request_id,issue_digest,project_id,
                        principal_id,credential_id,auth_version,write_generation,daemon_instance_id,issued_at_ms,
                        expires_at_ms,run_deadline_ms,monotonic_cutoff_ms,billing_version,max_writes,max_bytes_per_write,max_total_bytes)
                        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,1,?14,?15,?16)",
                params![id,issue_id,digest.as_slice(),project,principal,credential,version,generation,instance.to_string(),
                    now,expires,input.run_deadline_ms,deadline.monotonic_ms,input.max_writes,input.max_bytes_per_write,input.max_total_bytes]).map_err(db)?;
            for op in input.operations {
                tx.execute("INSERT INTO project_write_permit_ops(permit_id,operation,max_writes) VALUES (?1,?2,?3)",
                    params![id,op.operation.as_str(),op.max_writes]).map_err(db)?;
            }
            audit(tx,admin,&project,"issue",Some(&id),Some(now))?;
            *commit_check=Some(deadline);
            read_status(tx,&clock,instance,&project,Some(permit),None,clock.disclosure_time(now))?
                .ok_or_else(||StorageError::IntegrityFailure("issued write permit is absent".into()))
        }).await
    }

    pub async fn revoke_project_write_permit(
        &self,
        admin: PrincipalId,
        project: ProjectId,
        permit: Uuid,
    ) -> Result<Value, StorageError> {
        let clock = self.security_clock.clone();
        self.write_tx(move |tx| {
            let project=project.0.to_string();
            let permit=permit.to_string();
            let (reason,time,issued)=tx.query_row(
                "SELECT closed_reason,closed_at_ms,issued_at_ms
                 FROM project_write_permits WHERE permit_id=?1 AND project_id=?2",
                params![permit,project], |r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<i64>>(1)?,
                    r.get::<_,i64>(2)?)))
                .optional().map_err(db)?.ok_or(StorageError::NotFound)?;
            if let Some(reason)=reason {
                let (floor, _) = clock.floor(tx)?;
                if within_permit_disclosure_window(issued, clock.disclosure_time(floor)).is_some() {
                    return Ok(json!({"project_id":project,"permit_id":permit,"state":reason,"closed_at_ms":time}));
                }
                return Ok(json!({"project_id":project,"permit_id":permit,"state":"inactive"}));
            }
            // Revocation stays available even without a trustworthy wall clock.
            tx.execute("UPDATE project_write_permits SET closed_reason='revoked' WHERE permit_id=?1 AND project_id=?2",
                params![permit,project]).map_err(db)?;
            audit(tx,admin,&project,"revoke",Some(&permit),None)?;
            Ok(json!({"project_id":project,"permit_id":permit,"state":"revoked","closed_at_ms":null}))
        }).await
    }

    pub async fn project_write_protection_status(
        &self,
        project: ProjectId,
        principal: Option<PrincipalId>,
        permit: Option<Uuid>,
        issue: Option<Uuid>,
    ) -> Result<Value, StorageError> {
        if permit.is_some() && issue.is_some() {
            return Err(invalid("choose one write permit selector"));
        }
        let instance = self.instance_id;
        let clock = self.security_clock.clone();
        self.read(move |conn| {
            let project=project.0.to_string();
            exists(conn,&project)?;
            let mut result=protection_result(&project,protection_time(conn,&project)?);
            let (floor,generation)=clock.floor(conn)?;
            result["last_accepted_ms"]=json!(floor);
            result["write_generation"]=json!(generation);
            let time = clock.disclosure_time(floor);
            result["clock_unavailable"]=json!(time.is_none());
            if let Some(principal)=principal {
                result["grant"]=conn.query_row(
                    "SELECT scope,auth_version FROM identity_project_grants WHERE project_id=?1 AND principal_id=?2",
                    params![project,principal.0.to_string()],|r|Ok(json!({"scope":r.get::<_,String>(0)?,"auth_version":r.get::<_,i64>(1)?})),
                ).optional().map_err(db)?.unwrap_or(Value::Null);
            }
            result["permit"]=read_status(conn,&clock,instance,&project,permit,issue,time)?.unwrap_or(Value::Null);
            Ok(result)
        }).await
    }

    pub async fn protected_write_outcome(
        &self,
        project: ProjectId,
        principal: PrincipalId,
        operation: WriteOperation,
        key: String,
    ) -> Result<Value, StorageError> {
        validate_idempotency_key(&key)?;
        let instance = self.instance_id.to_string();
        let clock = self.security_clock.clone();
        self.read(move |conn| {
            let project=project.0.to_string();
            exists(conn,&project)?;
            let key=WriteKey {project:&project,principal:&principal.0.to_string(),operation:operation.as_str(),raw:&key};
            let Some(e)=key.evidence(conn)? else {return Ok(json!({"state":"not_observed"}));};
            let (Some(permit), Some(bytes), Some(at), Some(boot)) =
                (e.permit_id, e.charged_bytes, e.committed_at_ms, e.instance)
            else {
                return Ok(json!({"state":"reserved"}));
            };
            let cutoff = at.saturating_add(RETENTION_MS);
            let (floor, _) = clock.floor(conn)?;
            if floor >= cutoff {
                return Ok(json!({"state":"reserved"}));
            }
            let Some(time) = clock.disclosure_time(floor) else {
                return Ok(json!({"state":"reserved","clock_unavailable":true}));
            };
            if time.wall_ms >= cutoff {
                return Ok(json!({"state":"reserved"}));
            }
            if boot != instance || !time.recent_admission || time.upper_wall_ms >= cutoff {
                return Ok(json!({"state":"reserved","clock_unavailable":true}));
            }
            Ok(json!({"state":"committed","permit_id":permit,"charged_bytes":bytes,"committed_at_ms":at}))
        }).await
    }
}
