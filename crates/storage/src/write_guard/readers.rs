//! Administration of an explicitly declared set. All member lookups, the index
//! probe and the journal check share one transaction and one disclosure sample.
use super::*;
use crate::identity::{insert_agent_credential, set_project_grant_tx};
use mnemosyne_protocol::{
    daily_reader::{DailyReissuePhase, encode_delivery_binding_input},
    daily_readers::{
        ReaderAction, ReaderChange, ReaderChangeResult, ReaderMember, ReaderMemberFacts, ReaderSet,
        ReaderSetFacts,
    },
};

fn conflict() -> StorageError {
    StorageError::Conflict("reader set or operation changed".into())
}
pub(crate) const CANDIDATES: &str =
    "SELECT credential_id FROM identity_agent_credentials INDEXED BY identity_open_by_expiry
 WHERE revoked_at_ms IS NULL AND expires_at_ms > ?1 ORDER BY expires_at_ms, credential_id LIMIT ?2";

pub fn target(set: &ReaderSet, principal: Uuid) -> Result<ReaderTarget, StorageError> {
    let member = set
        .members
        .iter()
        .find(|m| m.principal_id == principal)
        .ok_or_else(conflict)?;
    Ok(ReaderTarget {
        project_id: ProjectId(set.project_id),
        workspace_id: WorkspaceId(set.workspace_id),
        principal_id: PrincipalId(principal),
        credential_id: CredentialId(member.credential_id),
        delivery_binding: member.delivery_binding.clone(),
    })
}

struct Snapshot<'a> {
    conn: &'a Connection,
    clock: &'a SecurityClock,
    instance: Uuid,
    workspace: WorkspaceCheck<'a>,
    sample: DisclosureTime,
    now: Option<i64>,
}

struct Evaluation {
    projection: ReaderSetFacts,
    members: Vec<ReaderEvaluation>,
}
impl Evaluation {
    fn require(self) -> Result<Self, StorageError> {
        if self.projection.admitted {
            Ok(self)
        } else {
            Err(conflict())
        }
    }
}

impl Snapshot<'_> {
    fn binding(&self, set: &ReaderSet, principal: Uuid) -> Result<String, StorageError> {
        let key: String = self
            .conn
            .query_row(
                "SELECT object_key FROM identity_workspaces
             WHERE workspace_id=?1 AND project_id=?2 AND environment='native'",
                params![set.workspace_id.to_string(), set.project_id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(db)?
            .ok_or_else(conflict)?;
        let input =
            encode_delivery_binding_input(set.project_id, set.workspace_id, principal, &key)
                .ok_or_else(conflict)?;
        String::from_utf8(sha256_lower_hex(&input).to_vec()).map_err(|_| conflict())
    }

    fn evaluate(
        &self,
        set: &ReaderSet,
        verifiers: &[(Uuid, [u8; 32])],
        allowed: &[Uuid],
    ) -> Result<Evaluation, StorageError> {
        if !set.valid() || allowed.len() > 2 {
            return Err(conflict());
        }
        let conn = self.conn;
        let mut projection = ReaderSetFacts {
            admitted: true,
            members: Vec::new(),
        };
        let mut members = Vec::new();
        let mut expected = Vec::new();
        for m in &set.members {
            let t = target(set, m.principal_id)?;
            let verify = verifiers
                .iter()
                .find(|(id, _)| *id == m.credential_id)
                .map(|(_, v)| *v);
            let eval = evaluate_member(
                conn,
                self.clock,
                self.instance,
                &t,
                self.workspace.clone(),
                verify,
                None,
                Some(self.sample),
                self.now,
                false,
            )?;
            let auth_version: Option<i64> = conn
                .query_row(
                    "SELECT auth_version FROM identity_reader_bindings WHERE credential_id=?1",
                    [m.credential_id.to_string()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db)?;
            let f = &eval.facts;
            let revoked = f.reasons.iter().any(|r| r == "reader_revoked");
            // Proven local slot failure and an ambiguous expiry cannot silently shrink the open set.
            let recognized = f.reasons.iter().all(|r| {
                matches!(
                    r.as_str(),
                    "reader_revoked"
                        | "reader_expired"
                        | "reader_time_ambiguous"
                        | "verifier_mismatch"
                        | "auth_deadline_exceeded"
                ) || (revoked && matches!(r.as_str(), "scope_mismatch" | "other_grants"))
            });
            if !recognized
                || f.credential_kind != DailyReaderCredentialKind::ScopedReader
                || auth_version.is_none()
                || self.binding(set, m.principal_id)? != m.delivery_binding
            {
                projection.admitted = false;
            }
            if !revoked
                && eval
                    .old_expires_at_ms
                    .is_some_and(|e| e > self.sample.wall_ms)
            {
                expected.push(m.credential_id.to_string());
            }
            projection.members.push(ReaderMemberFacts {
                member: m.clone(),
                facts: f.clone(),
                auth_version,
            });
            members.push(eval);
        }
        let mut stmt = conn.prepare(CANDIDATES).map_err(db)?;
        let actual = stmt
            .query_map(
                params![
                    self.sample.wall_ms,
                    if set.members.len() == 2 { 3 } else { 2 }
                ],
                |r| r.get::<_, String>(0),
            )
            .map_err(db)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db)?;
        let pending: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_agent_issuances
 WHERE state IN ('incomplete','cleanup_pending') AND credential_id NOT IN (?1,?2))
 OR EXISTS(SELECT 1 FROM identity_agent_issuances WHERE credential_id IN (?3,?4))",
                params![
                    allowed.first().map(Uuid::to_string).unwrap_or_default(),
                    allowed.get(1).map(Uuid::to_string).unwrap_or_default(),
                    set.members[0].credential_id.to_string(),
                    set.members.get(1).map(|m| m.credential_id.to_string())
                ],
                |r| r.get(0),
            )
            .map_err(db)?;
        projection.admitted &= !pending
            && actual.len() == expected.len()
            && expected.iter().all(|id| actual.contains(id));
        Ok(Evaluation {
            projection,
            members,
        })
    }

    fn check_ungranted_subject(&self, q: &ReaderChange) -> Result<(), StorageError> {
        let clean: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_agents WHERE principal_id=?1)
 AND NOT EXISTS(SELECT 1 FROM identity_project_grants WHERE principal_id=?1)",
                [q.principal_id.to_string()],
                |r| r.get(0),
            )
            .map_err(db)?;
        if !clean
            || self.binding(&q.readers, q.principal_id)?
                != q.delivery_binding().ok_or_else(conflict)?
        {
            return Err(conflict());
        }
        Ok(())
    }

    fn check_new_subject(&self, q: &ReaderChange) -> Result<(), StorageError> {
        self.check_ungranted_subject(q)?;
        let used: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_agent_credentials WHERE principal_id=?1)",
                [q.principal_id.to_string()],
                |r| r.get(0),
            )
            .map_err(db)?;
        if used {
            return Err(conflict());
        }
        Ok(())
    }

    fn check_remove(
        &self,
        q: &ReaderChange,
        version: i64,
        eval: &Evaluation,
    ) -> Result<bool, StorageError> {
        let i = q.index().ok_or_else(conflict)?;
        let current = &eval.members[i];
        let m = &eval.projection.members[i];
        if m.auth_version != Some(version)
            || current.facts.reasons.iter().any(|r| r == "other_grants")
        {
            return Err(conflict());
        }
        // A stale receipt must not remove a successor which shares the same grant.
        let superseded: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM identity_reader_bindings
             WHERE predecessor_credential_id=?1)",
                [m.member.credential_id.to_string()],
                |r| r.get(0),
            )
            .map_err(db)?;
        if superseded {
            return Err(conflict());
        }
        let grant: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT scope,auth_version FROM identity_project_grants
             WHERE project_id=?1 AND principal_id=?2",
                params![q.readers.project_id.to_string(), q.principal_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db)?;
        match grant {
            Some((scope, v)) if scope == "read" && v == version => Ok(false),
            None if current.facts.reasons.iter().any(|r| r == "reader_revoked") => Ok(true),
            _ => Err(conflict()),
        }
    }
}
trait ChangeTarget {
    fn index(&self) -> Option<usize>;
    fn delivery_binding(&self) -> Option<&str>;
}
impl ChangeTarget for ReaderChange {
    fn index(&self) -> Option<usize> {
        self.readers
            .members
            .iter()
            .position(|m| m.principal_id == self.principal_id)
    }
    fn delivery_binding(&self) -> Option<&str> {
        match &self.action {
            ReaderAction::Add {
                delivery_binding, ..
            } => Some(delivery_binding),
            _ => self
                .index()
                .map(|i| self.readers.members[i].delivery_binding.as_str()),
        }
    }
}

pub struct ChangeCommit {
    pub admin: PrincipalId,
    pub request_id: Uuid,
    pub workspace_proof: String,
    pub change: ReaderChange,
    pub data_dir_id: String,
    pub old_verifier: Option<[u8; 32]>,
    pub new_verifier: Option<[u8; 32]>,
    pub approved_ttl_seconds: Option<u32>,
}

fn require_journal(tx: &Connection, input: &ChangeCommit, id: Uuid) -> Result<(), StorageError> {
    let ok: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_agent_issuances
         WHERE credential_id=?1 AND principal_id=?2 AND admin_id=?3
           AND data_dir_id=?4 AND backend='protected_file'
           AND ttl_seconds=?5 AND state='incomplete')",
            params![
                id.to_string(),
                input.change.principal_id.to_string(),
                input.admin.0.to_string(),
                input.data_dir_id,
                input.approved_ttl_seconds
            ],
            |r| r.get(0),
        )
        .map_err(db)?;
    if !ok {
        return Err(conflict());
    }
    Ok(())
}

impl StorageHandle {
    pub async fn reader_set_facts(
        &self,
        request_id: Uuid,
        set: ReaderSet,
        workspace_proof: String,
    ) -> Result<ReaderSetFacts, StorageError> {
        let clock = self.security_clock.clone();
        let instance = self.instance_id;
        let defaults = self.default_options();
        self.read_with_options(
            RequestOptions::immediate_backpressure(
                defaults.queue_timeout.min(READER_QUEUE_BUDGET),
                defaults.execution_timeout.min(READER_EXECUTION_BUDGET),
            ),
            move |conn| {
                let tx = conn.unchecked_transaction().map_err(db)?;
                resume_head(&tx, instance, false)?;
                let sample = clock
                    .disclosure_time(clock.floor(&tx)?.0)
                    .ok_or(StorageError::ClockUnavailable)?;
                let eval = Snapshot {
                    conn: &tx,
                    clock: &clock,
                    instance,
                    workspace: WorkspaceCheck::Proof {
                        request_id,
                        workspace_proof: &workspace_proof,
                    },
                    sample,
                    now: None,
                }
                .evaluate(&set, &[], &[])?;
                tx.commit().map_err(db)?;
                Ok(eval.projection)
            },
        )
        .await
    }

    pub async fn prepare_reader_change(
        &self,
        request_id: Uuid,
        workspace_proof: String,
        q: ReaderChange,
        verifier: Option<[u8; 32]>,
    ) -> Result<Option<u32>, StorageError> {
        if !q.valid() || q.phase != DailyReissuePhase::Prepare {
            return Err(conflict());
        }
        let clock = self.security_clock.clone();
        let instance = self.instance_id;
        self.read_at_security_time(self.default_options(), move |conn, _| {
            let tx = conn.unchecked_transaction().map_err(db)?;
            resume_head(&tx, instance, false)?;
            let sample = clock
                .disclosure_time(clock.floor(&tx)?.0)
                .ok_or(StorageError::ClockUnavailable)?;
            let snap = Snapshot {
                conn: &tx,
                clock: &clock,
                instance,
                workspace: WorkspaceCheck::Proof {
                    request_id,
                    workspace_proof: &workspace_proof,
                },
                sample,
                now: None,
            };
            let verifiers = if let Some(v) = verifier {
                vec![(target(&q.readers, q.principal_id)?.credential_id.0, v)]
            } else {
                vec![]
            };
            let eval = snap.evaluate(&q.readers, &verifiers, &[])?.require()?;
            let used: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM identity_reader_bindings WHERE operation_id=?1)",
                    [q.operation_id.to_string()],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if used {
                return Err(conflict());
            }
            match q.action {
                ReaderAction::Add {
                    requested_ttl_seconds,
                    ..
                } => {
                    snap.check_new_subject(&q)?;
                    if eval.members[0].facts.status != DailyReaderStatus::Active
                        || sample
                            .wall_ms
                            .saturating_add(i64::from(requested_ttl_seconds) * 1000)
                            <= sample.upper_wall_ms
                    {
                        return Err(conflict());
                    }
                    Ok(Some(requested_ttl_seconds))
                }
                ReaderAction::Remove {
                    expected_auth_version,
                } => {
                    snap.check_remove(&q, expected_auth_version, &eval)?;
                    Ok(None)
                }
                ReaderAction::Reissue {
                    expected_auth_version,
                    requested_ttl_seconds,
                } => {
                    let m = &eval.members[q.index().ok_or_else(conflict)?];
                    if verifier.is_none()
                        || !m.facts.reissue_eligible
                        || m.grant_auth_version != Some(expected_auth_version)
                    {
                        return Err(conflict());
                    }
                    Ok(Some(
                        compute_reissue_ttl_and_expiry(
                            m,
                            sample.wall_ms,
                            sample,
                            Some(requested_ttl_seconds),
                            None,
                        )?
                        .0,
                    ))
                }
            }
        })
        .await
    }

    pub async fn commit_reader_change(
        &self,
        input: ChangeCommit,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<ReaderChangeResult, StorageError> {
        let clock = self.security_clock.clone();
        let pre = clock.clone();
        let instance = self.instance_id;
        let check = std::sync::Arc::new(check);
        let before = check.clone();
        let guard = check.clone();
        self.write_tx_after_preflight(
            self.default_options(),
            move |conn| {
                if !before() {
                    return Err(StorageError::Cancelled);
                }
                pre.observe_checked(conn, &*before)
            },
            move |tx, now, _| {
                if !check()
                    || !input.change.valid()
                    || input.change.phase != DailyReissuePhase::Commit
                    || resume_head(tx, instance, false)?.0 != input.admin
                {
                    return Err(conflict());
                }
                let sample = clock
                    .disclosure_time(now)
                    .ok_or(StorageError::ClockUnavailable)?;
                let snap = Snapshot {
                    conn: tx,
                    clock: &clock,
                    instance,
                    workspace: WorkspaceCheck::Proof {
                        request_id: input.request_id,
                        workspace_proof: &input.workspace_proof,
                    },
                    sample,
                    now: Some(now),
                };
                commit(tx, &snap, &input, now, &*check)
            },
            Some(guard),
            None,
        )
        .await
    }
}

fn result(q: &ReaderChange, state: ReissueDbState) -> Result<ReaderChangeResult, StorageError> {
    Ok(ReaderChangeResult {
        old_credential_id: q.old_credential_id.ok_or_else(conflict)?,
        new_credential_id: q.new_credential_id,
        state,
        auth_version: None,
        approved_ttl_seconds: None,
        expires_at_ms: None,
        new_status: None,
        old_revoked: None,
    })
}

fn post_set(q: &ReaderChange) -> Result<ReaderSet, StorageError> {
    let mut set = q.readers.clone();
    let replacement = || q.new_credential_id.ok_or_else(conflict);
    match &q.action {
        ReaderAction::Add {
            delivery_binding, ..
        } => set.members.push(ReaderMember {
            principal_id: q.principal_id,
            credential_id: replacement()?,
            delivery_binding: delivery_binding.clone(),
        }),
        ReaderAction::Reissue { .. } => {
            set.members[q.index().ok_or_else(conflict)?].credential_id = replacement()?
        }
        ReaderAction::Remove { .. } => set.members.retain(|m| m.principal_id != q.principal_id),
    }
    Ok(set)
}

fn commit(
    tx: &Transaction<'_>,
    snap: &Snapshot<'_>,
    input: &ChangeCommit,
    now: i64,
    check: &dyn Fn() -> bool,
) -> Result<ReaderChangeResult, StorageError> {
    let q = &input.change;
    let mut out = result(q, ReissueDbState::Committed)?;
    let old = out.old_credential_id;
    let project = ProjectId(q.readers.project_id);
    let principal = PrincipalId(q.principal_id);
    let mut allowed = Vec::new();
    if let Some(id) = q.new_credential_id {
        require_journal(tx, input, id)?;
        allowed.push(id);
    }
    if matches!(q.action, ReaderAction::Add { .. }) {
        require_journal(tx, input, old)?;
        allowed.push(old);
    }
    let verifiers: Vec<_> = input.old_verifier.map(|v| (old, v)).into_iter().collect();
    let eval = snap.evaluate(&q.readers, &verifiers, &allowed)?.require()?;
    let post = post_set(q)?;
    if let ReaderAction::Remove {
        expected_auth_version,
    } = q.action
    {
        if !snap.check_remove(q, expected_auth_version, &eval)? {
            set_project_grant_tx(tx, input.admin, principal, project, None)?;
        }
        let removed = snap.evaluate(&q.readers, &[], &[])?.require()?;
        if !snap.check_remove(q, expected_auth_version, &removed)? {
            return Err(conflict());
        }
        snap.evaluate(&post, &[], &[])?.require()?;
        out.auth_version = Some(expected_auth_version);
        out.old_revoked = Some(true);
        return Ok(out);
    }
    let old_verifier = input.old_verifier.ok_or_else(conflict)?;
    let new_verifier = input.new_verifier.ok_or_else(conflict)?;
    let approved = input.approved_ttl_seconds.ok_or_else(conflict)?;
    let mut target = target(&post, q.principal_id)?;
    let new = target.credential_id;
    target.credential_id = CredentialId(old);
    let initial;
    let (version, member) = match q.action {
        ReaderAction::Add {
            requested_ttl_seconds,
            ..
        } => {
            snap.check_new_subject(q)?;
            if eval.members[0].facts.status != DailyReaderStatus::Active
                || approved != requested_ttl_seconds
            {
                return Err(conflict());
            }
            let expires = now
                .checked_add(i64::from(approved) * 1000)
                .ok_or_else(conflict)?;
            // The predecessor and its audit are real, but uncommitted until revoked.
            // A concurrent grant can neither expose a live legacy token nor survive a rollback.
            insert_agent_credential(
                tx,
                principal,
                CredentialId(old),
                old_verifier,
                "protected_file",
                now,
                expires,
            )?;
            audit(tx, input.admin, "issue_credential", old, None)?;
            let deleted = tx
                .execute(
                    "DELETE FROM identity_agent_issuances
                 WHERE credential_id=?1 AND state='incomplete'",
                    [old.to_string()],
                )
                .map_err(db)?;
            if deleted != 1 {
                return Err(conflict());
            }
            set_project_grant_tx(tx, input.admin, principal, project, Some(Scope::Read))?;
            initial = evaluate_member(
                tx,
                snap.clock,
                snap.instance,
                &target,
                snap.workspace.clone(),
                Some(old_verifier),
                None,
                Some(snap.sample),
                Some(now),
                false,
            )?;
            if !initial.facts.reissue_eligible {
                return Err(conflict());
            }
            (initial.grant_auth_version.ok_or_else(conflict)?, &initial)
        }
        ReaderAction::Reissue {
            expected_auth_version,
            requested_ttl_seconds,
        } => {
            let m = &eval.members[q.index().ok_or_else(conflict)?];
            if approved > requested_ttl_seconds
                || !m.facts.reissue_eligible
                || m.grant_auth_version != Some(expected_auth_version)
            {
                return Err(conflict());
            }
            (expected_auth_version, m)
        }
        ReaderAction::Remove { .. } => return Err(conflict()),
    };
    let committed = apply_successor(
        tx,
        &CommitReaderReissue {
            admin: input.admin,
            operation_id: q.operation_id,
            target,
            request_id: input.request_id,
            workspace_proof: input.workspace_proof.clone(),
            old_verifier,
            new_credential_id: new,
            new_verifier,
            expected_auth_version: version,
            requested_ttl_seconds: Some(approved),
            auth_deadline_ms: member.prior_auth_deadline_ms,
        },
        now,
        snap.sample,
        member,
        check,
    )?;
    if committed.approved_ttl_seconds != approved {
        return Err(conflict());
    }
    let checked = snap
        .evaluate(&post, &[(new.0, new_verifier)], &[])?
        .require()?;
    if !checked
        .projection
        .members
        .iter()
        .any(|m| m.member.credential_id == new.0 && m.facts.status == DailyReaderStatus::Active)
    {
        return Err(conflict());
    }
    out.auth_version = Some(version);
    out.approved_ttl_seconds = Some(approved);
    out.expires_at_ms = Some(committed.expires_at_ms);
    out.old_revoked = Some(true);
    out.new_status = Some(DailyReaderStatus::Active);
    Ok(out)
}

/// Only the journal rows belonging to this declared target can be cleaned. Query
/// both selectors before allowing any cleanup, including a partial two-row add.
fn journal(
    conn: &Connection,
    q: &ReaderChange,
    admin: PrincipalId,
    dir: &str,
    id: Uuid,
) -> Result<ReissueDbState, StorageError> {
    let row = conn
        .query_row(
            "SELECT principal_id,admin_id,data_dir_id,backend,state
         FROM identity_agent_issuances WHERE credential_id=?1",
            [id.to_string()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    let issued: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_agent_credentials WHERE credential_id=?1)",
            [id.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if issued {
        return Err(conflict());
    }
    let Some((s, a, d, b, state)) = row else {
        return Ok(ReissueDbState::NotStarted);
    };
    if s != q.principal_id.to_string()
        || a != admin.0.to_string()
        || d != dir
        || b != "protected_file"
    {
        return Err(conflict());
    }
    match state.as_str() {
        "incomplete" => Ok(ReissueDbState::UncommittedIncomplete),
        "cleanup_pending" => Ok(ReissueDbState::UncommittedCleanupPending),
        "cleaned" => Ok(ReissueDbState::UncommittedCleaned),
        _ => Err(conflict()),
    }
}

impl StorageHandle {
    pub async fn reader_change_status(
        &self,
        request_id: Uuid,
        workspace_proof: String,
        q: ReaderChange,
        data_dir_id: String,
        offline: bool,
    ) -> Result<ReaderChangeResult, StorageError> {
        if !q.valid()
            || !matches!(
                q.phase,
                DailyReissuePhase::Status | DailyReissuePhase::CleanupUncommitted
            )
        {
            return Err(conflict());
        }
        let clock = self.security_clock.clone();
        let instance = self.instance_id;
        self.read(move |conn| {
            let tx = conn.unchecked_transaction().map_err(db)?;
            let (admin, _) = resume_head(&tx, instance, false)?;
            let floor = clock.floor(&tx)?.0;
            let sample = if offline {
                clock.offline_readonly_sample(floor)
            } else {
                clock.disclosure_time(floor)
            }
            .ok_or(StorageError::ClockUnavailable)?;
            let snap = Snapshot {
                conn: &tx,
                clock: &clock,
                instance,
                workspace: WorkspaceCheck::Proof {
                    request_id,
                    workspace_proof: &workspace_proof,
                },
                sample,
                now: None,
            };
            let mut out = result(&q, ReissueDbState::NotStarted)?;
            let binding = tx
                .query_row(
                    "SELECT b.credential_id, b.predecessor_credential_id, b.auth_version,
                        b.approved_ttl_seconds, c.expires_at_ms, p.revoked_at_ms IS NOT NULL,
                        p.credential_kind
                 FROM identity_reader_bindings b
                 JOIN identity_agent_credentials c ON c.credential_id=b.credential_id
                 JOIN identity_agent_credentials p ON p.credential_id=b.predecessor_credential_id
                 WHERE b.operation_id=?1",
                    [q.operation_id.to_string()],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, u32>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, bool>(5)?,
                            r.get::<_, String>(6)?,
                        ))
                    },
                )
                .optional()
                .map_err(db)?;
            if let Some((new, old, version, ttl, expires, revoked, kind)) = binding {
                if q.new_credential_id.map(|id| id.to_string()) != Some(new.clone())
                    || old != out.old_credential_id.to_string()
                    || !revoked
                    || (kind == "legacy") != matches!(q.action, ReaderAction::Add { .. })
                {
                    return Err(conflict());
                }
                let post = post_set(&q)?;
                let eval = snap.evaluate(&post, &[], &[])?.require()?;
                let m = eval
                    .projection
                    .members
                    .iter()
                    .find(|m| m.member.principal_id == q.principal_id)
                    .ok_or_else(conflict)?;
                out.state = ReissueDbState::Committed;
                out.auth_version = Some(version);
                out.approved_ttl_seconds = Some(ttl);
                out.expires_at_ms = Some(expires);
                out.new_status = Some(m.facts.status);
                out.old_revoked = Some(true);
                if !out.matches(&ReaderChange {
                    phase: DailyReissuePhase::Status,
                    confirm: false,
                    ..q
                }) {
                    return Err(conflict());
                }
                return Ok(out);
            }
            if let ReaderAction::Remove {
                expected_auth_version,
            } = q.action
            {
                let eval = snap.evaluate(&q.readers, &[], &[])?.require()?;
                if snap.check_remove(&q, expected_auth_version, &eval)? {
                    out.state = ReissueDbState::Committed;
                    out.auth_version = Some(expected_auth_version);
                    out.old_revoked = Some(true);
                }
                return Ok(out);
            }
            let mut ids = vec![q.new_credential_id.ok_or_else(conflict)?];
            if matches!(q.action, ReaderAction::Add { .. }) {
                ids.push(out.old_credential_id);
            }
            let mut states = Vec::new();
            for id in &ids {
                states.push(journal(&tx, &q, admin, &data_dir_id, *id)?);
            }
            if matches!(q.action, ReaderAction::Add { .. }) {
                // A separately issued and revoked credential prevents enrollment.
                // It must not prevent fencing an attempt with neither selector
                // issued nor journaled. Keep the full check for provider cleanup.
                if states.iter().all(|s| *s == ReissueDbState::NotStarted) {
                    snap.check_ungranted_subject(&q)?;
                } else {
                    snap.check_new_subject(&q)?;
                }
            }
            let eval = snap.evaluate(&q.readers, &[], &ids)?.require()?;
            if let ReaderAction::Reissue {
                expected_auth_version,
                ..
            } = q.action
                && eval.projection.members[q.index().ok_or_else(conflict)?].auth_version
                    != Some(expected_auth_version)
            {
                return Err(conflict());
            }
            use ReissueDbState::*;
            out.state = [
                UncommittedCleanupPending,
                UncommittedIncomplete,
                UncommittedCleaned,
            ]
            .into_iter()
            .find(|s| states.contains(s))
            .unwrap_or(NotStarted);
            Ok(out)
        })
        .await
    }
}

pub struct ResumeReaders {
    pub readers: ReaderSet,
    pub path: String,
    pub key: String,
    pub verifiers: Vec<(Uuid, [u8; 32])>,
}
pub fn precheck_readers(
    db: &std::path::Path,
    previous: Uuid,
    q: &ResumeReaders,
) -> Result<(PrincipalId, ReaderSetFacts), StorageError> {
    let (conn, admin, _, _) = offline_database(db, previous, false, false)?;
    let tx = conn.unchecked_transaction().map_err(crate::identity::db)?;
    let clock = SecurityClock::new(crate::clock::SystemClock::new());
    let sample = clock
        .offline_readonly_sample(clock.floor(&tx)?.0)
        .ok_or(StorageError::ClockUnavailable)?;
    let mut facts = Snapshot {
        conn: &tx,
        clock: &clock,
        instance: previous,
        workspace: WorkspaceCheck::Direct {
            canonical_path: &q.path,
            object_key: &q.key,
        },
        sample,
        now: None,
    }
    .evaluate(&q.readers, &q.verifiers, &[])?
    .projection;
    for m in &mut facts.members {
        if m.facts.reissue_eligible
            && !q
                .verifiers
                .iter()
                .any(|(id, _)| *id == m.member.credential_id)
        {
            m.facts.status = DailyReaderStatus::Blocked;
            m.facts.reissue_eligible = false;
            m.facts.remaining_ms_at_sample = None;
            m.facts.reasons.push("verifier_mismatch".to_owned());
        }
    }
    tx.commit().map_err(crate::identity::db)?;
    Ok((admin, facts))
}

impl StorageHandle {
    pub async fn verify_resume_readers(
        &self,
        q: ResumeReaders,
        expected: Uuid,
        boot: Option<u64>,
        deadline: std::time::Instant,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<PrincipalId, StorageError> {
        let clock = self.security_clock.clone();
        let pre = clock.clone();
        let instance = self.instance_id;
        let check = std::sync::Arc::new(move || check() && std::time::Instant::now() < deadline);
        let before = check.clone();
        let guard = check.clone();
        self.write_tx_after_preflight(
            self.default_options(),
            move |conn| {
                if !before() {
                    return Err(StorageError::Cancelled);
                }
                pre.observe_checked(conn, &*before)
            },
            move |tx, now, _| {
                let (admin, _) = resume_head(tx, expected, false)?;
                let sample = clock
                    .disclosure_time(now)
                    .ok_or(StorageError::ClockUnavailable)?;
                let snap = Snapshot {
                    conn: tx,
                    clock: &clock,
                    instance,
                    workspace: WorkspaceCheck::Direct {
                        canonical_path: &q.path,
                        object_key: &q.key,
                    },
                    sample,
                    now: Some(now),
                };
                let eval = snap.evaluate(&q.readers, &q.verifiers, &[])?.require()?;
                let needed = deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .as_millis();
                if q.verifiers.is_empty()
                    || q.verifiers.len() > q.readers.members.len()
                    || q.verifiers.windows(2).any(|m| m[0].0 == m[1].0)
                    || !q.verifiers.iter().all(|(id, _)| {
                        eval.projection.members.iter().any(|m| {
                            m.member.credential_id == *id
                                && m.facts.status == DailyReaderStatus::Active
                                && m.facts
                                    .remaining_ms_at_sample
                                    .is_some_and(|ms| u128::from(ms) > needed)
                        })
                    })
                    || !check()
                {
                    return Err(conflict());
                }
                if let Some(start) = boot {
                    tx.execute(
                        "INSERT INTO daemon_lifecycle_ledger
                 (instance_id,control_protocol_version,started_at_unix_ms,recovered_stale_instance)
                 VALUES(?1,?2,?3,NULL)",
                        params![
                            instance.to_string(),
                            mnemosyne_protocol::CONTROL_PROTOCOL_VERSION,
                            i64::try_from(start).map_err(|_| conflict())?
                        ],
                    )
                    .map_err(db)?;
                }
                Ok(admin)
            },
            Some(guard),
            None,
        )
        .await
    }
}

impl StorageHandle {
    pub async fn reader_binding_version(&self, id: CredentialId) -> Result<i64, StorageError> {
        self.read(move |conn| {
            conn.query_row(
                "SELECT auth_version FROM identity_reader_bindings WHERE credential_id=?1",
                [id.0.to_string()],
                |r| r.get(0),
            )
            .map_err(db)
        })
        .await
    }
}
