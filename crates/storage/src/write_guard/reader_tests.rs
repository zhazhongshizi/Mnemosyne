use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mnemosyne_protocol::{
    CONTROL_PROTOCOL_VERSION, CredentialBackendKind, PREVIOUS_CONTROL_PROTOCOL_VERSION,
    daily_reader::{
        DailyReaderCredentialKind, DailyReaderStatus, ReissueDbState, encode_delivery_binding_input,
    },
    identity::{CredentialId, ListProjects, PrincipalId, ProjectId, Scope, WorkspaceId},
    memory::{CreateMemory, GetMemory, MemoryContent, MemoryKind, SearchMemory, WriteCheckpoint},
    overview::{OverviewCountState, encode_workspace_proof_input},
    write_guard::{IssueWritePermit, OperationLimit, WriteOperation},
};
use rusqlite::{Connection, OpenFlags, params};
use uuid::Uuid;

use super::{
    CommitReaderReissue, OPEN_CANDIDATES_BY_EXPIRY_SQL, ReaderTarget,
    precheck_offline_resume_readonly_with_clock,
};
use crate::{
    AgentIssuancePlan, CURRENT_DAEMON_SCHEMA_VERSION, DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir,
    Migration, PREVIOUS_DAEMON_SCHEMA_VERSION, ResumeReader, StorageConfig, StorageError,
    StorageWorker,
    clock::{ClockSource, SecurityClock},
    identity::{AuthenticatedAgent, ProjectAccess, WorkspaceBinding},
    write_guard::overview::sha256_lower_hex,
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

    fn mono(&self) -> Duration {
        self.0.lock().unwrap().1
    }

    fn advance(&self, delta: Duration) {
        let mut guard = self.0.lock().unwrap();
        guard.0 += delta;
        guard.1 += delta;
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

fn sha_hex(input: &[u8]) -> String {
    std::str::from_utf8(&sha256_lower_hex(input))
        .unwrap()
        .to_owned()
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
    sha_hex(&input)
}

fn make_delivery_binding(
    project_id: ProjectId,
    workspace_id: WorkspaceId,
    principal_id: PrincipalId,
    workspace_object_key: &str,
) -> String {
    let input = encode_delivery_binding_input(
        project_id.0,
        workspace_id.0,
        principal_id.0,
        workspace_object_key,
    )
    .unwrap();
    sha_hex(&input)
}

fn count_candidate_query_steps(
    db_path: &std::path::Path,
    wall_ms: i64,
    shared: bool,
) -> (Vec<String>, u64) {
    let mut conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let steps = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&steps);
    conn.progress_handler(
        1,
        Some(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            false
        }),
    )
    .unwrap();
    let rows = {
        let sql = if shared {
            crate::readers::CANDIDATES
        } else {
            OPEN_CANDIDATES_BY_EXPIRY_SQL
        };
        let args = if shared {
            vec![wall_ms, 3]
        } else {
            vec![wall_ms]
        };
        let mut stmt = conn.prepare(sql).unwrap();
        stmt.query_map(rusqlite::params_from_iter(args), |row| {
            row.get::<_, String>(0)
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    conn.progress_handler(0, None::<fn() -> bool>).unwrap();
    (rows, steps.load(Ordering::Relaxed))
}

#[tokio::test]
async fn group_a_capacity_10k_history_query_plan_step_invariance_and_e2_preservation() {
    let dir = IsolatedTempDir::new("e3c-group-a").unwrap();
    let db_path = dir.path().join("mnemosyne.db");
    let clock = ControlledClock::new();
    let boot_a = Uuid::new_v4();
    let boot_b = Uuid::new_v4();
    let mut cfg = StorageConfig::new(&db_path);
    cfg.instance_id = Some(boot_b);
    let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
    let s = worker.handle();
    s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    let admin = s.initialize_admin_principal().await.unwrap();
    s.record_daemon_boot(boot_a.to_string(), CONTROL_PROTOCOL_VERSION, None, 1)
        .await
        .unwrap();

    let project = s
        .create_project(admin, "capacity-project".into())
        .await
        .unwrap()
        .project_id;
    let ws_path = "/synthetic/capacity-ws";
    let ws_key = "1:200";
    let workspace = s
        .register_workspace(
            admin,
            project,
            WorkspaceBinding {
                canonical_path: ws_path.into(),
                object_key: ws_key.into(),
                environment: "native".into(),
            },
        )
        .await
        .unwrap()
        .workspace_id;
    let (principal, _) = s.create_agent(admin).await.unwrap();
    let (other_principal, _) = s.create_agent(admin).await.unwrap();
    s.set_project_grant(admin, principal, project, Some(Scope::Read))
        .await
        .unwrap();

    let live_cred = CredentialId(Uuid::new_v4());
    let live_verifier = [0x42_u8; 32];
    s.record_agent_credential(
        admin,
        principal,
        live_cred,
        live_verifier,
        CredentialBackendKind::ProtectedSecretFile,
        3600,
    )
    .await
    .unwrap();

    let binding = make_delivery_binding(project, workspace, principal, ws_key);
    let target = ReaderTarget {
        project_id: project,
        workspace_id: workspace,
        principal_id: principal,
        credential_id: live_cred,
        delivery_binding: binding.clone(),
    };

    // Insert 33 `cleaned` issuance rows — must NOT block exact reader admission.
    for _ in 0..33 {
        let cleaned_id = CredentialId(Uuid::new_v4());
        s.begin_agent_issuance(AgentIssuancePlan {
            admin,
            principal: other_principal,
            credential: cleaned_id,
            data_dir_id: "c".repeat(64),
            backend: CredentialBackendKind::ProtectedSecretFile,
            ttl_seconds: 600,
        })
        .await
        .unwrap();
        s.begin_unissued_agent_cleanup(admin, cleaned_id, "c".repeat(64))
            .await
            .unwrap();
        s.finish_unissued_agent_cleanup(admin, cleaned_id)
            .await
            .unwrap();
    }

    let now_ms = clock.wall().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;

    // Verify EXPLAIN QUERY PLAN uses partial index `identity_open_by_expiry` without full table scan
    // or temporary B-tree sort.
    let plan_lines: Vec<String> = s
        .read(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "EXPLAIN QUERY PLAN {OPEN_CANDIDATES_BY_EXPIRY_SQL}"
                ))
                .map_err(StorageError::from_rusqlite)?;
            let details = stmt
                .query_map([now_ms], |row| row.get::<_, String>(3))
                .map_err(StorageError::from_rusqlite)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(StorageError::from_rusqlite)?;
            Ok(details)
        })
        .await
        .unwrap();
    let plan_joined = plan_lines.join(" | ");
    assert!(
        plan_joined.contains("identity_open_by_expiry"),
        "expected partial index in query plan: {plan_joined}"
    );
    assert!(
        !plan_joined.contains("SCAN identity_agent_credentials"),
        "must not full-scan identity_agent_credentials: {plan_joined}"
    );
    assert!(
        !plan_joined.contains("USE TEMP B-TREE FOR ORDER BY"),
        "must not use temp B-tree sort: {plan_joined}"
    );

    let set_plan = s
        .read(move |conn| {
            let sql = format!("EXPLAIN QUERY PLAN {}", crate::readers::CANDIDATES);
            let mut stmt = conn.prepare(&sql).map_err(StorageError::from_rusqlite)?;
            let lines = stmt
                .query_map([now_ms, 3], |r| r.get::<_, String>(3))
                .map_err(StorageError::from_rusqlite)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(StorageError::from_rusqlite)?;
            Ok(lines.join(" | "))
        })
        .await
        .unwrap();
    assert!(
        set_plan.contains("identity_open_by_expiry")
            && !set_plan.contains("SCAN ")
            && !set_plan.contains("TEMP B-TREE"),
        "{set_plan}"
    );
    let mut set_steps = Vec::new();
    let mut inserted_history = 0usize;
    let mut step_counts = Vec::new();
    for target_total in [0usize, 1, 31, 32, 33, 128, 10_000] {
        let to_add = target_total - inserted_history;
        if to_add > 0 {
            let same_p = principal.0.to_string();
            let other_p = other_principal.0.to_string();
            let base_idx = inserted_history;
            s.write_tx(move |tx| {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO identity_agent_credentials(
                             credential_id, principal_id, backend, verifier,
                             issued_at_ms, expires_at_ms, revoked_at_ms, credential_kind
                         ) VALUES (?1, ?2, 'protected_file', ?3, ?4, ?5, ?6, 'legacy')",
                    )
                    .map_err(StorageError::from_rusqlite)?;
                for i in 0..to_add {
                    let idx = base_idx + i;
                    let cid = Uuid::new_v4().to_string();
                    let owner = if idx.is_multiple_of(2) {
                        &same_p
                    } else {
                        &other_p
                    };
                    let (exp, rev) = if idx.is_multiple_of(3) {
                        (now_ms - 10_000 - (idx as i64), None)
                    } else {
                        (now_ms + 86_400_000 + (idx as i64), Some(now_ms - 5_000))
                    };
                    let mut verifier = [0x11_u8; 32];
                    verifier[0..8].copy_from_slice(&(idx as u64).to_le_bytes());
                    stmt.execute(params![
                        cid,
                        owner,
                        verifier.as_slice(),
                        now_ms - 100_000,
                        exp,
                        rev
                    ])
                    .map_err(StorageError::from_rusqlite)?;
                }
                Ok(())
            })
            .await
            .unwrap();
            inserted_history = target_total;
        }

        // Measure VM steps on the candidate query directly via read-only connection.
        let (cands, steps) = count_candidate_query_steps(&db_path, now_ms, false);
        let (set_cands, v2_steps) = count_candidate_query_steps(&db_path, now_ms, true);
        assert_eq!(set_cands, cands);
        set_steps.push(v2_steps);
        assert_eq!(cands, vec![live_cred.0.to_string()]);
        step_counts.push((target_total, steps));

        // Verify `daily_reader_facts` succeeds at every history size including 10,000!
        let req_id = Uuid::new_v4();
        let proof = make_proof(req_id, project, workspace, ws_path, ws_key);
        let facts = s
            .daily_reader_facts(req_id, target.clone(), proof)
            .await
            .unwrap();
        assert_eq!(
            facts.status,
            DailyReaderStatus::Active,
            "failed at history={target_total}: {facts:?}"
        );
        assert!(facts.reissue_eligible);
        assert!(facts.remaining_ms_at_sample.is_some());
    }

    // Step count at 10,000 rows MUST stay O(1) — invariant vs 1 row (no scan-then-filter!).
    let steps_at_1 = step_counts
        .iter()
        .find(|(n, _)| *n == 1)
        .map(|(_, st)| *st)
        .unwrap();
    let steps_at_10k = step_counts
        .iter()
        .find(|(n, _)| *n == 10_000)
        .map(|(_, st)| *st)
        .unwrap();
    assert!(
        steps_at_10k <= steps_at_1 * 2 + 50,
        "candidate query steps grew with history! steps={step_counts:?}"
    );
    eprintln!("GROUP_A_QUERY_PLAN: {plan_joined}");
    eprintln!("GROUP_A_STEPS: {step_counts:?}");
    assert!(set_steps[6] <= set_steps[1] * 2 + 50);
    eprintln!("E3D_INDEX_PLAN: {set_plan}, steps={set_steps:?}");

    // E.2 preservation: `overview_facts` MUST still report Unknown / credential_limit for >32 rows!
    let ov_req = Uuid::new_v4();
    let ov_proof = make_proof(ov_req, project, workspace, ws_path, ws_key);
    let ov = s
        .overview_facts(ov_req, project, workspace, principal, ov_proof)
        .await
        .unwrap();
    let creds = ov.credentials.unwrap();
    assert_eq!(creds.state, OverviewCountState::Unknown);
    assert_eq!(creds.active, None);
    assert_eq!(creds.expired, None);
    assert_eq!(creds.revoked, None);
    assert_eq!(creds.undetermined, None);
    assert_eq!(creds.pending, None);

    // Pagination preservation: list_agent_credentials pages in chunks of 32 without duplicates.
    let page1 = s.list_agent_credentials(principal, None).await.unwrap();
    assert_eq!(page1.items.len(), 32);
    let page2 = s
        .list_agent_credentials(principal, page1.next_after_credential_id)
        .await
        .unwrap();
    assert_eq!(page2.items.len(), 32);
    assert!(page2.items[0].credential_id.0 > page1.items[31].credential_id.0);

    // Resume admission still succeeds at 10,000+ historical rows!
    let resume_reader = ResumeReader {
        project: project.0,
        workspace: workspace.0,
        principal: principal.0,
        path: ws_path.into(),
        key: ws_key.into(),
        selector: live_cred.0,
        verifier: live_verifier,
        delivery_binding: binding.clone(),
    };
    assert_eq!(
        s.verify_resume(resume_reader.clone(), boot_a, Some(10), || true)
            .await
            .unwrap(),
        admin
    );

    // Negative cases at 10,000+ rows:
    // 1) Hidden second active credential (other principal) -> MUST be rejected!
    let other_active = CredentialId(Uuid::new_v4());
    s.record_agent_credential(
        admin,
        other_principal,
        other_active,
        [0x55_u8; 32],
        CredentialBackendKind::ProtectedSecretFile,
        3600,
    )
    .await
    .unwrap();
    let req_id = Uuid::new_v4();
    let facts = s
        .daily_reader_facts(
            req_id,
            target.clone(),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(facts.status, DailyReaderStatus::Blocked);
    assert!(facts.reasons.iter().any(|r| r == "other_active_credential"));
    assert!(
        s.verify_resume(resume_reader.clone(), boot_b, None, || true)
            .await
            .is_err()
    );
    s.revoke_agent_credential(admin, other_active)
        .await
        .unwrap();

    // Declaring an arbitrary second credential can never upgrade legacy rows to members.
    let set = mnemosyne_protocol::daily_readers::ReaderSet {
        project_id: project.0,
        workspace_id: workspace.0,
        members: vec![mnemosyne_protocol::daily_readers::ReaderMember {
            principal_id: principal.0,
            credential_id: live_cred.0,
            delivery_binding: binding.clone(),
        }],
    };
    assert!(
        !s.reader_set_facts(
            req_id,
            set,
            make_proof(req_id, project, workspace, ws_path, ws_key)
        )
        .await
        .unwrap()
        .admitted
    );

    // 2) Second active credential on SAME principal -> MUST be rejected!
    let same_second = CredentialId(Uuid::new_v4());
    s.record_agent_credential(
        admin,
        principal,
        same_second,
        [0x66_u8; 32],
        CredentialBackendKind::ProtectedSecretFile,
        3600,
    )
    .await
    .unwrap();
    assert!(
        s.verify_resume(resume_reader.clone(), boot_b, None, || true)
            .await
            .is_err()
    );
    s.revoke_agent_credential(admin, same_second).await.unwrap();

    // 3) Pending issuance (`incomplete` and `cleanup_pending`) -> MUST be rejected!
    let pending_id = CredentialId(Uuid::new_v4());
    s.begin_agent_issuance(AgentIssuancePlan {
        admin,
        principal: other_principal,
        credential: pending_id,
        data_dir_id: "d".repeat(64),
        backend: CredentialBackendKind::ProtectedSecretFile,
        ttl_seconds: 600,
    })
    .await
    .unwrap();
    let req_id = Uuid::new_v4();
    let facts = s
        .daily_reader_facts(
            req_id,
            target.clone(),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(facts.status, DailyReaderStatus::Blocked);
    assert!(facts.reasons.iter().any(|r| r == "pending_issuance"));
    s.begin_unissued_agent_cleanup(admin, pending_id, "d".repeat(64))
        .await
        .unwrap();
    let req_id = Uuid::new_v4();
    let facts = s
        .daily_reader_facts(
            req_id,
            target.clone(),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(facts.status, DailyReaderStatus::Blocked);
    assert!(facts.reasons.iter().any(|r| r == "pending_issuance"));
    s.finish_unissued_agent_cleanup(admin, pending_id)
        .await
        .unwrap();

    // 4) Issuance selector collision -> MUST be rejected!
    let live_str = live_cred.0.to_string();
    let p_str = principal.0.to_string();
    let a_str = admin.0.to_string();
    s.write_tx(move |tx| {
        tx.execute(
            "INSERT INTO identity_agent_issuances(
                 credential_id, principal_id, admin_id, data_dir_id, backend,
                 ttl_seconds, started_at_ms, state
             ) VALUES (?1, ?2, ?3, ?4, 'protected_file', 600, ?5, 'cleaned')",
            params![live_str, p_str, a_str, "e".repeat(64), now_ms],
        )
        .map_err(StorageError::from_rusqlite)?;
        Ok(())
    })
    .await
    .unwrap();
    let req_id = Uuid::new_v4();
    let facts = s
        .daily_reader_facts(
            req_id,
            target.clone(),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(facts.status, DailyReaderStatus::Blocked);
    assert!(facts.reasons.iter().any(|r| r == "issuance_collision"));

    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn group_b_controlled_clock_boundaries_and_45_reissue_rounds() {
    let dir = IsolatedTempDir::new("e3c-group-b").unwrap();
    let db_path = dir.path().join("mnemosyne.db");
    let clock = ControlledClock::new();
    let boot_a = Uuid::new_v4();
    let mut cfg = StorageConfig::new(&db_path);
    cfg.instance_id = Some(boot_a);
    let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
    let s = worker.handle();
    s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    let admin = s.initialize_admin_principal().await.unwrap();
    s.record_daemon_boot(boot_a.to_string(), CONTROL_PROTOCOL_VERSION, None, 1)
        .await
        .unwrap();

    let project = s
        .create_project(admin, "time-project".into())
        .await
        .unwrap()
        .project_id;
    let ws_path = "/synthetic/time-ws";
    let ws_key = "1:300";
    let workspace = s
        .register_workspace(
            admin,
            project,
            WorkspaceBinding {
                canonical_path: ws_path.into(),
                object_key: ws_key.into(),
                environment: "native".into(),
            },
        )
        .await
        .unwrap()
        .workspace_id;
    let (principal, _) = s.create_agent(admin).await.unwrap();
    s.set_project_grant(admin, principal, project, Some(Scope::Read))
        .await
        .unwrap();

    // Start with a short-trial 1800s legacy credential — reissue MUST NOT expand this to 86,400s!
    let mut current_cred = CredentialId(Uuid::new_v4());
    let mut current_verifier = [0x10_u8; 32];
    s.record_agent_credential(
        admin,
        principal,
        current_cred,
        current_verifier,
        CredentialBackendKind::ProtectedSecretFile,
        1800,
    )
    .await
    .unwrap();
    let binding = make_delivery_binding(project, workspace, principal, ws_key);
    let make_target = |cid: CredentialId| ReaderTarget {
        project_id: project,
        workspace_id: workspace,
        principal_id: principal,
        credential_id: cid,
        delivery_binding: binding.clone(),
    };

    // 1) Cross-midnight / clean restarts add 0 credential rows!
    let creds_before: i64 = s
        .read(|c| {
            c.query_row("SELECT COUNT(*) FROM identity_agent_credentials", [], |r| {
                r.get(0)
            })
            .map_err(StorageError::from_rusqlite)
        })
        .await
        .unwrap();
    assert_eq!(creds_before, 1);
    clock.advance(Duration::from_secs(600));
    let req_id = Uuid::new_v4();
    let f = s
        .daily_reader_facts(
            req_id,
            make_target(current_cred),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(f.status, DailyReaderStatus::Active);
    let creds_after_restart: i64 = s
        .read(|c| {
            c.query_row("SELECT COUNT(*) FROM identity_agent_credentials", [], |r| {
                r.get(0)
            })
            .map_err(StorageError::from_rusqlite)
        })
        .await
        .unwrap();
    assert_eq!(creds_after_restart, 1);

    // 2) Exact expiry boundaries:
    let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    // expiry == upper_wall -> Blocked (`reader_time_ambiguous`)
    clock.set(t0 + Duration::from_secs(1795), Duration::from_secs(1795));
    let req_id = Uuid::new_v4();
    let f = s
        .daily_reader_facts(
            req_id,
            make_target(current_cred),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(f.status, DailyReaderStatus::Blocked);
    assert!(f.reasons.iter().any(|r| r == "reader_time_ambiguous"));

    // wall < expiry < upper_wall -> Blocked (`reader_time_ambiguous`)
    clock.set(t0 + Duration::from_secs(1798), Duration::from_secs(1798));
    let req_id = Uuid::new_v4();
    let f = s
        .daily_reader_facts(
            req_id,
            make_target(current_cred),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(f.status, DailyReaderStatus::Blocked);
    assert!(f.reasons.iter().any(|r| r == "reader_time_ambiguous"));

    // expiry == wall -> Expired & reissue_eligible!
    clock.set(t0 + Duration::from_secs(1800), Duration::from_secs(1800));
    let req_id = Uuid::new_v4();
    let f = s
        .daily_reader_facts(
            req_id,
            make_target(current_cred),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(f.status, DailyReaderStatus::Expired);
    assert!(f.reissue_eligible);

    // 3) 45 consecutive synthetic reissue rounds crossing the old 32-row limit!
    let mut retired_tokens: Vec<(CredentialId, [u8; 32])> = Vec::new();
    for round in 0..45u32 {
        if round.is_multiple_of(2) {
            clock.advance(Duration::from_secs(1801));
        } else {
            clock.advance(Duration::from_secs(60));
        }

        let req_id = Uuid::new_v4();
        let proof = make_proof(req_id, project, workspace, ws_path, ws_key);
        let prep = s
            .prepare_reader_reissue(
                req_id,
                make_target(current_cred),
                proof,
                current_verifier,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(prep.approved_ttl_seconds, 1800, "round {round}");

        let new_cred = CredentialId(Uuid::new_v4());
        let mut new_verifier = [0u8; 32];
        new_verifier[0..4].copy_from_slice(&(round + 100).to_le_bytes());
        new_verifier[4..20].copy_from_slice(new_cred.0.as_bytes());

        s.begin_agent_issuance(AgentIssuancePlan {
            admin,
            principal,
            credential: new_cred,
            data_dir_id: "f".repeat(64),
            backend: CredentialBackendKind::ProtectedSecretFile,
            ttl_seconds: prep.approved_ttl_seconds,
        })
        .await
        .unwrap();

        let op_id = Uuid::new_v4();
        let commit_req = Uuid::new_v4();
        let commit_proof = make_proof(commit_req, project, workspace, ws_path, ws_key);
        let committed = s
            .commit_reader_reissue(
                CommitReaderReissue {
                    admin,
                    operation_id: op_id,
                    request_id: commit_req,
                    workspace_proof: commit_proof,
                    target: make_target(current_cred),
                    old_verifier: current_verifier,
                    new_credential_id: new_cred,
                    new_verifier,
                    expected_auth_version: prep.auth_version,
                    requested_ttl_seconds: None,
                    auth_deadline_ms: None,
                },
                || true,
            )
            .await
            .unwrap();
        assert_eq!(committed.approved_ttl_seconds, 1800);

        let st_req = Uuid::new_v4();
        let status_info = s
            .reissue_operation_status(
                op_id,
                make_target(current_cred),
                new_cred,
                "f".repeat(64),
                st_req,
                make_proof(st_req, project, workspace, ws_path, ws_key),
            )
            .await
            .unwrap();
        assert_eq!(status_info.state, ReissueDbState::Committed);
        assert_eq!(status_info.old_revoked, Some(true));
        assert_eq!(status_info.new_status, Some(DailyReaderStatus::Active));

        retired_tokens.push((current_cred, current_verifier));
        current_cred = new_cred;
        current_verifier = new_verifier;

        // Every previously retired token MUST be rejected immediately!
        for &(old_id, old_v) in &retired_tokens {
            assert!(
                s.authenticate_agent(old_id, old_v).await.unwrap().is_none(),
                "retired token {old_id:?} still authenticated at round {round}!"
            );
        }
        // Current scoped_reader authenticates cleanly and discovers ONLY `project`!
        let agent = s
            .authenticate_agent(current_cred, current_verifier)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(agent.credential_id, current_cred);
        let listed = s
            .list_projects(
                agent,
                ListProjects {
                    limit: 8,
                    after_project_id: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(listed.items.len(), 1);
        assert_eq!(listed.items[0].project_id, project);
    }

    // Verify exact counts after 45 rounds.
    let (cred_count, binding_count, revoke_audits, incomplete_count): (i64, i64, i64, i64) = s
        .read(|c| {
            let cc = c
                .query_row("SELECT COUNT(*) FROM identity_agent_credentials", [], |r| {
                    r.get(0)
                })
                .map_err(StorageError::from_rusqlite)?;
            let bc = c
                .query_row("SELECT COUNT(*) FROM identity_reader_bindings", [], |r| {
                    r.get(0)
                })
                .map_err(StorageError::from_rusqlite)?;
            let ra = c
                .query_row(
                    "SELECT COUNT(*) FROM identity_admin_events WHERE action = 'revoke_credential'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StorageError::from_rusqlite)?;
            let inc = c
                .query_row(
                    "SELECT COUNT(*) FROM identity_agent_issuances WHERE state != 'cleaned'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StorageError::from_rusqlite)?;
            Ok((cc, bc, ra, inc))
        })
        .await
        .unwrap();
    assert_eq!(cred_count, 46);
    assert_eq!(binding_count, 45);
    assert_eq!(revoke_audits, 45);
    assert_eq!(incomplete_count, 0);

    // 4) Auth deadline truncation & insufficient remaining window rejection!
    let now_ms = clock.wall().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
    let req_id = Uuid::new_v4();
    let short_deadline = now_ms + 300_000;
    let prep = s
        .prepare_reader_reissue(
            req_id,
            make_target(current_cred),
            make_proof(req_id, project, workspace, ws_path, ws_key),
            current_verifier,
            None,
            Some(short_deadline),
        )
        .await
        .unwrap();
    assert!(prep.approved_ttl_seconds <= 300);

    let req_id = Uuid::new_v4();
    assert!(
        s.prepare_reader_reissue(
            req_id,
            make_target(current_cred),
            make_proof(req_id, project, workspace, ws_path, ws_key),
            current_verifier,
            None,
            Some(now_ms + 5_000),
        )
        .await
        .is_err()
    );

    // 5) Offline clock boundaries: backward clock, 7-day boundary, and >7 days!
    let floor_ms = now_ms;
    let exact_7d = ControlledClock::new();
    exact_7d.set(
        UNIX_EPOCH + Duration::from_millis(floor_ms as u64 + 7 * 86_400_000),
        Duration::from_secs(10),
    );
    assert!(
        SecurityClock::new(exact_7d)
            .offline_readonly_sample(floor_ms)
            .is_some()
    );

    let over_7d = ControlledClock::new();
    over_7d.set(
        UNIX_EPOCH + Duration::from_millis(floor_ms as u64 + 7 * 86_400_000 + 1),
        Duration::from_secs(10),
    );
    assert!(
        SecurityClock::new(over_7d)
            .offline_readonly_sample(floor_ms)
            .is_none()
    );

    let backward = ControlledClock::new();
    backward.set(
        UNIX_EPOCH + Duration::from_millis(floor_ms as u64 - 6_000),
        Duration::from_secs(10),
    );
    assert!(
        SecurityClock::new(backward)
            .offline_readonly_sample(floor_ms)
            .is_none()
    );

    // Runtime backward clock jump causes `clock_unknown` in `daily_reader_facts`!
    let saved_mono = clock.mono();
    clock.set(clock.wall() - Duration::from_secs(30), saved_mono);
    let req_id = Uuid::new_v4();
    let f = s
        .daily_reader_facts(
            req_id,
            make_target(current_cred),
            make_proof(req_id, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(f.status, DailyReaderStatus::Blocked);
    assert!(f.reasons.iter().any(|r| r == "clock_unknown"));

    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn group_c_scoped_reader_permissions_and_non_revival() {
    let dir = IsolatedTempDir::new("e3c-group-c").unwrap();
    let db_path = dir.path().join("mnemosyne.db");
    let clock = ControlledClock::new();
    let boot = Uuid::new_v4();
    let mut cfg = StorageConfig::new(&db_path);
    cfg.instance_id = Some(boot);
    let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
    let s = worker.handle();
    s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    let admin = s.initialize_admin_principal().await.unwrap();
    s.record_daemon_boot(boot.to_string(), CONTROL_PROTOCOL_VERSION, None, 1)
        .await
        .unwrap();

    // Two projects, two principals, two workspaces in P1.
    let p1 = s
        .create_project(admin, "proj-1".into())
        .await
        .unwrap()
        .project_id;
    let p2 = s
        .create_project(admin, "proj-2".into())
        .await
        .unwrap()
        .project_id;
    let w1_path = "/synthetic/p1-w1";
    let w1_key = "1:401";
    let w1 = s
        .register_workspace(
            admin,
            p1,
            WorkspaceBinding {
                canonical_path: w1_path.into(),
                object_key: w1_key.into(),
                environment: "native".into(),
            },
        )
        .await
        .unwrap()
        .workspace_id;
    let w2 = s
        .register_workspace(
            admin,
            p1,
            WorkspaceBinding {
                canonical_path: "/synthetic/p1-w2".into(),
                object_key: "1:402".into(),
                environment: "native".into(),
            },
        )
        .await
        .unwrap()
        .workspace_id;
    let (s1, _) = s.create_agent(admin).await.unwrap();
    let (s2, _) = s.create_agent(admin).await.unwrap();
    s.set_project_grant(admin, s1, p1, Some(Scope::Read))
        .await
        .unwrap();
    s.set_project_grant(admin, s2, p2, Some(Scope::Write))
        .await
        .unwrap();

    let binding = make_delivery_binding(p1, w1, s1, w1_key);
    let issue_scoped = |seed_v: [u8; 32], scoped_v: [u8; 32]| {
        let s = s.clone();
        let binding = binding.clone();
        async move {
            let legacy_id = CredentialId(Uuid::new_v4());
            s.record_agent_credential(
                admin,
                s1,
                legacy_id,
                seed_v,
                CredentialBackendKind::ProtectedSecretFile,
                3600,
            )
            .await
            .unwrap();
            let target = ReaderTarget {
                project_id: p1,
                workspace_id: w1,
                principal_id: s1,
                credential_id: legacy_id,
                delivery_binding: binding.clone(),
            };
            let req = Uuid::new_v4();
            let prep = s
                .prepare_reader_reissue(
                    req,
                    target.clone(),
                    make_proof(req, p1, w1, w1_path, w1_key),
                    seed_v,
                    None,
                    None,
                )
                .await
                .unwrap();
            let scoped_id = CredentialId(Uuid::new_v4());
            s.begin_agent_issuance(AgentIssuancePlan {
                admin,
                principal: s1,
                credential: scoped_id,
                data_dir_id: "a".repeat(64),
                backend: CredentialBackendKind::ProtectedSecretFile,
                ttl_seconds: prep.approved_ttl_seconds,
            })
            .await
            .unwrap();
            let creq = Uuid::new_v4();
            s.commit_reader_reissue(
                CommitReaderReissue {
                    admin,
                    operation_id: Uuid::new_v4(),
                    request_id: creq,
                    workspace_proof: make_proof(creq, p1, w1, w1_path, w1_key),
                    target,
                    old_verifier: seed_v,
                    new_credential_id: scoped_id,
                    new_verifier: scoped_v,
                    expected_auth_version: prep.auth_version,
                    requested_ttl_seconds: None,
                    auth_deadline_ms: None,
                },
                || true,
            )
            .await
            .unwrap();
            scoped_id
        }
    };

    let v1 = [0xA1_u8; 32];
    let scoped1 = issue_scoped([0x91_u8; 32], v1).await;
    let agent = s.authenticate_agent(scoped1, v1).await.unwrap().unwrap();
    assert_eq!(agent.credential_id, scoped1);
    assert_eq!(agent.principal_id, s1);

    // 1) Read access allowed ONLY for P1, denied for P2; write & permit issuance denied!
    assert!(matches!(
        s.authorized_project(agent, p1, Scope::Read).await.unwrap(),
        ProjectAccess::Granted(_)
    ));
    assert!(matches!(
        s.authorized_project(agent, p1, Scope::Write).await.unwrap(),
        ProjectAccess::Forbidden
    ));
    assert!(matches!(
        s.authorized_project(agent, p2, Scope::Read).await.unwrap(),
        ProjectAccess::Forbidden
    ));
    let listed = s
        .list_projects(
            agent,
            ListProjects {
                limit: 8,
                after_project_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].project_id, p1);

    // Enable write protection on P1 and try to issue a write permit for scoped_reader -> MUST FAIL!
    s.enable_project_write_protection(admin, p1, true)
        .await
        .unwrap();
    let wp_status = s
        .project_write_protection_status(p1, Some(s1), None, None)
        .await
        .unwrap();
    assert!(
        s.issue_project_write_permit(
            admin,
            IssueWritePermit {
                project_id: p1,
                principal_id: s1,
                credential_id: scoped1,
                issue_request_id: Uuid::new_v4(),
                expected_auth_version: wp_status["grant"]["auth_version"].as_i64().unwrap(),
                expected_write_generation: wp_status["write_generation"].as_i64().unwrap(),
                ttl_ms: 60_000,
                run_deadline_ms: wp_status["last_accepted_ms"].as_i64().unwrap() + 120_000,
                max_writes: 1,
                max_bytes_per_write: 1024,
                max_total_bytes: 1024,
                operations: vec![OperationLimit {
                    operation: WriteOperation::MemoryWrite,
                    max_writes: 1,
                }],
            },
        )
        .await
        .is_err()
    );
    // Attempt create_memory with scoped_reader -> MUST FAIL and leave 0 memories!
    assert!(
        s.create_memory(
            agent,
            CreateMemory {
                project_id: p1,
                idempotency_key: "scoped-fail-1".into(),
                write_generation: None,
                kind: MemoryKind::Working,
                content: MemoryContent {
                    title: "should fail".into(),
                    body: "nope".into(),
                    tags: vec![],
                    evidence_ref: None,
                },
            },
        )
        .await
        .is_err()
    );
    let mem_count: i64 = s
        .read(|c| {
            c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))
                .map_err(StorageError::from_rusqlite)
        })
        .await
        .unwrap();
    assert_eq!(mem_count, 0);

    // 2) Unbinding unrelated workspace W2 in same project P1 does NOT revoke W1's scoped_reader!
    s.unbind_workspace(admin, w2).await.unwrap();
    assert!(s.authenticate_agent(scoped1, v1).await.unwrap().is_some());

    // 3) Granting extra project P2 to S1 atomically revokes scoped1; removing P2 NEVER revives it!
    s.set_project_grant(admin, s1, p2, Some(Scope::Read))
        .await
        .unwrap();
    assert!(s.authenticate_agent(scoped1, v1).await.unwrap().is_none());
    s.set_project_grant(admin, s1, p2, None).await.unwrap();
    assert!(
        s.authenticate_agent(scoped1, v1).await.unwrap().is_none(),
        "removing extra grant MUST NOT revive revoked scoped_reader"
    );

    // 4) Upgrading P1 grant Read -> Write revokes scoped_reader; downgrading back to Read NEVER revives it!
    let v2 = [0xA2_u8; 32];
    let scoped2 = issue_scoped([0x92_u8; 32], v2).await;
    assert!(s.authenticate_agent(scoped2, v2).await.unwrap().is_some());
    s.set_project_grant(admin, s1, p1, Some(Scope::Write))
        .await
        .unwrap();
    assert!(s.authenticate_agent(scoped2, v2).await.unwrap().is_none());
    s.set_project_grant(admin, s1, p1, Some(Scope::Read))
        .await
        .unwrap();
    assert!(
        s.authenticate_agent(scoped2, v2).await.unwrap().is_none(),
        "downgrading back to Read MUST NOT revive revoked scoped_reader"
    );

    // 5) Unbinding bound workspace W1 revokes scoped_reader; re-registering W1 NEVER revives it!
    let v3 = [0xA3_u8; 32];
    let scoped3 = issue_scoped([0x93_u8; 32], v3).await;
    assert!(s.authenticate_agent(scoped3, v3).await.unwrap().is_some());
    s.unbind_workspace(admin, w1).await.unwrap();
    assert!(s.authenticate_agent(scoped3, v3).await.unwrap().is_none());
    let w1_new = s
        .register_workspace(
            admin,
            p1,
            WorkspaceBinding {
                canonical_path: w1_path.into(),
                object_key: w1_key.into(),
                environment: "native".into(),
            },
        )
        .await
        .unwrap()
        .workspace_id;
    assert_ne!(w1_new, w1);
    assert!(
        s.authenticate_agent(scoped3, v3).await.unwrap().is_none(),
        "re-registering workspace MUST NOT revive revoked scoped_reader"
    );

    // 6) Corrupted scoped_reader lacking binding row NEVER falls back to legacy!
    let orphan_scoped = CredentialId(Uuid::new_v4());
    let orphan_v = [0xA4_u8; 32];
    let now_ms = clock.wall().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
    let s1_str = s1.0.to_string();
    s.write_tx(move |tx| {
        tx.execute(
            "INSERT INTO identity_agent_credentials(
                 credential_id, principal_id, backend, verifier,
                 issued_at_ms, expires_at_ms, revoked_at_ms, credential_kind
             ) VALUES (?1, ?2, 'protected_file', ?3, ?4, ?5, NULL, 'scoped_reader')",
            params![
                orphan_scoped.0.to_string(),
                s1_str,
                orphan_v.as_slice(),
                now_ms,
                now_ms + 3_600_000
            ],
        )
        .map_err(StorageError::from_rusqlite)?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        s.authenticate_agent(orphan_scoped, orphan_v)
            .await
            .unwrap()
            .is_none(),
        "scoped_reader without binding row MUST NOT fall back to legacy"
    );
    s.revoke_agent_credential(admin, orphan_scoped)
        .await
        .unwrap();

    // 7) Concurrent revoke before commit_reader_reissue -> CAS fails cleanly without inserting new cred!
    let legacy_race = CredentialId(Uuid::new_v4());
    let legacy_race_v = [0xA5_u8; 32];
    s.record_agent_credential(
        admin,
        s1,
        legacy_race,
        legacy_race_v,
        CredentialBackendKind::ProtectedSecretFile,
        3600,
    )
    .await
    .unwrap();
    let new_binding = make_delivery_binding(p1, w1_new, s1, w1_key);
    let race_target = ReaderTarget {
        project_id: p1,
        workspace_id: w1_new,
        principal_id: s1,
        credential_id: legacy_race,
        delivery_binding: new_binding,
    };
    let req = Uuid::new_v4();
    let prep = s
        .prepare_reader_reissue(
            req,
            race_target.clone(),
            make_proof(req, p1, w1_new, w1_path, w1_key),
            legacy_race_v,
            None,
            None,
        )
        .await
        .unwrap();
    let cand_id = CredentialId(Uuid::new_v4());
    s.begin_agent_issuance(AgentIssuancePlan {
        admin,
        principal: s1,
        credential: cand_id,
        data_dir_id: "b".repeat(64),
        backend: CredentialBackendKind::ProtectedSecretFile,
        ttl_seconds: prep.approved_ttl_seconds,
    })
    .await
    .unwrap();
    s.revoke_agent_credential(admin, legacy_race).await.unwrap();
    let creq = Uuid::new_v4();
    assert!(matches!(
        s.commit_reader_reissue(
            CommitReaderReissue {
                admin,
                operation_id: Uuid::new_v4(),
                request_id: creq,
                workspace_proof: make_proof(creq, p1, w1_new, w1_path, w1_key),
                target: race_target,
                old_verifier: legacy_race_v,
                new_credential_id: cand_id,
                new_verifier: [0xA6_u8; 32],
                expected_auth_version: prep.auth_version,
                requested_ttl_seconds: None,
                auth_deadline_ms: None,
            },
            || true,
        )
        .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(
        s.authenticate_agent(cand_id, [0xA6_u8; 32])
            .await
            .unwrap()
            .is_none()
    );

    // S2 (other principal) cannot access P1 using P2's credentials.
    let s2_cred = CredentialId(Uuid::new_v4());
    let s2_v = [0xB2_u8; 32];
    s.record_agent_credential(
        admin,
        s2,
        s2_cred,
        s2_v,
        CredentialBackendKind::ProtectedSecretFile,
        3600,
    )
    .await
    .unwrap();
    let a2 = s.authenticate_agent(s2_cred, s2_v).await.unwrap().unwrap();
    assert!(matches!(
        s.authorized_project(a2, p1, Scope::Read).await.unwrap(),
        ProjectAccess::Forbidden
    ));
    assert!(matches!(
        s.authorized_project(a2, p2, Scope::Write).await.unwrap(),
        ProjectAccess::Granted(_)
    ));

    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn group_f_v13_to_v14_inplace_upgrade_rollback_future_version_and_readonly_precheck() {
    let dir = IsolatedTempDir::new("e3c-group-f").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let db_path = root.join("mnemosyne.db");
    let clock = ControlledClock::new();
    // Anchor fixture slightly before real wall clock so `open_maintenance_upgrade_v13`
    // (which uses SystemClock) sees a valid monotonic forward progression within 7 days.
    clock.set(
        SystemTime::now() - Duration::from_secs(60),
        Duration::from_secs(10),
    );
    let boot_v13 = Uuid::new_v4();

    // 1) Construct a genuine v13 database with real business data, Chinese FTS, checkpoint,
    // idempotency receipts, audits, and 35 historical credentials (>32).
    let (project, workspace, principal, live_cred, live_verifier, mem_id) = {
        let mut cfg = StorageConfig::new(&db_path);
        cfg.durable_wal = true;
        cfg.instance_id = Some(boot_v13);
        let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
        let s = worker.handle();
        let report = s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        assert_eq!(report.current_version, CURRENT_DAEMON_SCHEMA_VERSION);
        let admin = s.initialize_admin_principal().await.unwrap();
        s.record_daemon_boot(
            boot_v13.to_string(),
            PREVIOUS_CONTROL_PROTOCOL_VERSION,
            None,
            1,
        )
        .await
        .unwrap();

        let project = s
            .create_project(admin, "v13-upgrade-proj".into())
            .await
            .unwrap()
            .project_id;
        let ws_path = "/synthetic/v13-ws";
        let ws_key = "1:501";
        let workspace = s
            .register_workspace(
                admin,
                project,
                WorkspaceBinding {
                    canonical_path: ws_path.into(),
                    object_key: ws_key.into(),
                    environment: "native".into(),
                },
            )
            .await
            .unwrap()
            .workspace_id;
        let (writer, _) = s.create_agent(admin).await.unwrap();
        s.set_project_grant(admin, writer, project, Some(Scope::Write))
            .await
            .unwrap();
        let w_cred = CredentialId(Uuid::new_v4());
        let w_ver = [0xC1_u8; 32];
        s.record_agent_credential(
            admin,
            writer,
            w_cred,
            w_ver,
            CredentialBackendKind::ProtectedSecretFile,
            3600,
        )
        .await
        .unwrap();
        let w_agent = AuthenticatedAgent {
            principal_id: writer,
            credential_id: w_cred,
        };
        let created = s
            .create_memory(
                w_agent,
                CreateMemory {
                    project_id: project,
                    idempotency_key: "v13-idem-key-1".into(),
                    write_generation: None,
                    kind: MemoryKind::Decision,
                    content: MemoryContent {
                        title: "v13原位升级决策".into(),
                        body: "保留所有中文检索正文与修订历史".into(),
                        tags: vec!["v13".into()],
                        evidence_ref: Some("v13-fixture".into()),
                    },
                },
            )
            .await
            .unwrap();
        let _ckpt = s
            .write_checkpoint(
                w_agent,
                WriteCheckpoint {
                    project_id: project,
                    idempotency_key: "v13-ckpt-1".into(),
                    write_generation: None,
                    title: "v13检查点".into(),
                    completed: vec!["完成迁移前写入".into()],
                    remaining: vec![],
                    blockers: vec![],
                    evidence_ref: Some("v13-ckpt-ref".into()),
                    git_sha: Some("eb1c5a4073a50f03798db4f32b77cf08fbe7ab2e".into()),
                    references: vec![],
                },
            )
            .await
            .unwrap();
        s.revoke_agent_credential(admin, w_cred).await.unwrap();

        let (principal, _) = s.create_agent(admin).await.unwrap();
        s.set_project_grant(admin, principal, project, Some(Scope::Read))
            .await
            .unwrap();

        // Populate 35 revoked legacy historical credentials for the reader (>32!).
        for i in 0..35u8 {
            let old = CredentialId(Uuid::new_v4());
            s.record_agent_credential(
                admin,
                principal,
                old,
                [i + 1; 32],
                CredentialBackendKind::ProtectedSecretFile,
                3600,
            )
            .await
            .unwrap();
            s.revoke_agent_credential(admin, old).await.unwrap();
        }
        let live_cred = CredentialId(Uuid::new_v4());
        let live_verifier = [0xD9_u8; 32];
        s.record_agent_credential(
            admin,
            principal,
            live_cred,
            live_verifier,
            CredentialBackendKind::ProtectedSecretFile,
            3600,
        )
        .await
        .unwrap();

        // Convert the fixture cleanly back to an exact v13 schema before closing.
        s.write_tx(|tx| {
            tx.execute_batch(
                "DROP TABLE identity_reader_bindings;
                 DROP INDEX identity_open_by_expiry;
                 ALTER TABLE identity_agent_credentials DROP COLUMN credential_kind;
                 DELETE FROM schema_migrations WHERE version = 14;
                 PRAGMA user_version = 13;",
            )
            .map_err(StorageError::from_rusqlite)
        })
        .await
        .unwrap();

        worker.shutdown().await.unwrap();
        (
            project,
            workspace,
            principal,
            live_cred,
            live_verifier,
            created.memory_id,
        )
    };

    assert!(!root.join("mnemosyne.db-wal").exists());
    assert!(!root.join("mnemosyne.db-shm").exists());

    let ws_path = "/synthetic/v13-ws";
    let ws_key = "1:501";
    let target = ReaderTarget {
        project_id: project,
        workspace_id: workspace,
        principal_id: principal,
        credential_id: live_cred,
        delivery_binding: make_delivery_binding(project, workspace, principal, ws_key),
    };

    // 2) Normal resume read-only precheck MUST reject v13 AND create ZERO sidecars!
    assert!(
        precheck_offline_resume_readonly_with_clock(
            &db_path,
            boot_v13,
            &target,
            ws_path,
            ws_key,
            live_verifier,
            false,
            false,
            clock.clone(),
        )
        .is_err()
    );
    assert!(!root.join("mnemosyne.db-wal").exists());
    assert!(!root.join("mnemosyne.db-shm").exists());

    // 3) Explicit v13 upgrade read-only precheck MUST succeed with ZERO sidecars!
    let pre = precheck_offline_resume_readonly_with_clock(
        &db_path,
        boot_v13,
        &target,
        ws_path,
        ws_key,
        live_verifier,
        true,
        true,
        clock.clone(),
    )
    .unwrap();
    assert_eq!(pre.schema_version, PREVIOUS_DAEMON_SCHEMA_VERSION);
    assert_eq!(pre.boot_control_version, PREVIOUS_CONTROL_PROTOCOL_VERSION);
    assert_eq!(pre.facts.status, DailyReaderStatus::Active);
    assert_eq!(pre.facts.credential_kind, DailyReaderCredentialKind::Legacy);
    assert!(!root.join("mnemosyne.db-wal").exists());
    assert!(!root.join("mnemosyne.db-shm").exists());

    // 4) Failed v14 migration MUST roll back cleanly, leaving intact v13!
    const BROKEN_V14: &[Migration] = &{
        let mut steps = [DAEMON_BOOTSTRAP_MIGRATIONS[0]; 14];
        let mut i = 0;
        while i < steps.len() {
            steps[i] = DAEMON_BOOTSTRAP_MIGRATIONS[i];
            i += 1;
        }
        steps[13].sql = concat!(
            include_str!("../reader_lifecycle_v14.sql"),
            "CREATE TABLE identity_reader_bindings (duplicate INT);",
        );
        steps
    };
    {
        let mut cfg = StorageConfig::new(&db_path);
        cfg.durable_wal = true;
        let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
        let s = worker.handle();
        assert!(matches!(
            s.migrate(BROKEN_V14).await,
            Err(StorageError::MigrationFailed { version: 14, .. })
        ));
        let health = s.health_check().await.unwrap();
        assert_eq!(health.user_version, PREVIOUS_DAEMON_SCHEMA_VERSION);
        assert!(health.integrity_ok && health.foreign_keys_enabled);
        worker.shutdown().await.unwrap();
    }

    // 5) Successful v13 -> v14 in-place upgrade preserves 100% of business data, FTS, checkpoints, receipts, and audits!
    {
        let mut cfg = StorageConfig::new(&db_path);
        cfg.durable_wal = true;
        cfg.instance_id = Some(boot_v13);
        let (worker, _) =
            StorageWorker::open_maintenance_upgrade_v13(cfg, (), boot_v13, || true).unwrap();
        let s = worker.handle();
        let report = s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        assert_eq!(report.initial_version, PREVIOUS_DAEMON_SCHEMA_VERSION);
        assert_eq!(report.current_version, CURRENT_DAEMON_SCHEMA_VERSION);
        assert_eq!(report.applied_versions, [CURRENT_DAEMON_SCHEMA_VERSION]);

        let (legacy_cnt, scoped_cnt): (i64, i64) = s
            .read(|c| {
                let l = c
                    .query_row(
                        "SELECT COUNT(*) FROM identity_agent_credentials WHERE credential_kind = 'legacy'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(StorageError::from_rusqlite)?;
                let sc = c
                    .query_row(
                        "SELECT COUNT(*) FROM identity_agent_credentials WHERE credential_kind = 'scoped_reader'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(StorageError::from_rusqlite)?;
                Ok((l, sc))
            })
            .await
            .unwrap();
        assert_eq!(legacy_cnt, 37);
        assert_eq!(scoped_cnt, 0);

        let reader_agent = s
            .authenticate_agent(live_cred, live_verifier)
            .await
            .unwrap()
            .unwrap();
        let hits = s
            .search_memories(
                reader_agent,
                SearchMemory {
                    project_id: project,
                    query: "中文检索".into(),
                    cursor: None,
                    limit: Some(10),
                },
            )
            .await
            .unwrap();
        assert_eq!(hits.items.len(), 1);
        assert_eq!(hits.items[0].memory_id, mem_id);
        let full = s
            .get_memory(
                reader_agent,
                GetMemory {
                    project_id: project,
                    memory_id: mem_id,
                    revision: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(full.content.title, "v13原位升级决策");
        assert_eq!(full.content.body, "保留所有中文检索正文与修订历史");

        let health = s.health_check().await.unwrap();
        assert_eq!(health.user_version, CURRENT_DAEMON_SCHEMA_VERSION);
        assert!(health.integrity_ok && health.foreign_keys_enabled);
        worker.shutdown().await.unwrap();
    }

    // 6) Future version v15 MUST be rejected!
    {
        let conn =
            Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        conn.pragma_update(None, "user_version", 15u32).unwrap();
        drop(conn);
        assert!(
            precheck_offline_resume_readonly_with_clock(
                &db_path,
                boot_v13,
                &target,
                ws_path,
                ws_key,
                live_verifier,
                true,
                true,
                clock,
            )
            .is_err()
        );
    }
}

#[tokio::test]
async fn e3c_reissue_operation_status_rejects_foreign_issuance_ownership() {
    let dir = IsolatedTempDir::new("e3c-reissue-ownership").unwrap();
    let db_path = dir.path().join("mnemosyne.db");
    let clock = ControlledClock::new();
    let (worker, _) =
        StorageWorker::open_with_clock(StorageConfig::new(&db_path), (), clock).unwrap();
    let s = worker.handle();
    s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    let admin = s.initialize_admin_principal().await.unwrap();
    let project = s
        .create_project(admin, "reissue-ownership".into())
        .await
        .unwrap()
        .project_id;
    let ws_path = "/synthetic/e3c/ownership";
    let ws_key = "1111111111111111:2222222222222222";
    let workspace = s
        .register_workspace(
            admin,
            project,
            WorkspaceBinding {
                canonical_path: ws_path.into(),
                object_key: ws_key.into(),
                environment: "native".into(),
            },
        )
        .await
        .unwrap()
        .workspace_id;
    let (principal, _) = s.create_agent(admin).await.unwrap();
    let (other_principal, _) = s.create_agent(admin).await.unwrap();
    s.set_project_grant(admin, principal, project, Some(Scope::Read))
        .await
        .unwrap();
    let old_cred = CredentialId(Uuid::new_v4());
    s.record_agent_credential(
        admin,
        principal,
        old_cred,
        [0x41_u8; 32],
        CredentialBackendKind::ProtectedSecretFile,
        3600,
    )
    .await
    .unwrap();
    let target = ReaderTarget {
        project_id: project,
        workspace_id: workspace,
        principal_id: principal,
        credential_id: old_cred,
        delivery_binding: "d".repeat(64),
    };
    let expected_data_dir = "a".repeat(64);
    let other_data_dir = "b".repeat(64);

    // 1) Matching owner + data_dir_id + protected_file -> UncommittedIncomplete
    let owned_new = CredentialId(Uuid::new_v4());
    s.begin_agent_issuance(AgentIssuancePlan {
        admin,
        principal,
        credential: owned_new,
        backend: CredentialBackendKind::ProtectedSecretFile,
        data_dir_id: expected_data_dir.clone(),
        ttl_seconds: 1200,
    })
    .await
    .unwrap();
    let req1 = Uuid::new_v4();
    let st_ok = s
        .reissue_operation_status(
            Uuid::new_v4(),
            target.clone(),
            owned_new,
            expected_data_dir.clone(),
            req1,
            make_proof(req1, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(st_ok.state, ReissueDbState::UncommittedIncomplete);

    // 2) Different principal -> Conflict!
    let other_p_new = CredentialId(Uuid::new_v4());
    s.begin_agent_issuance(AgentIssuancePlan {
        admin,
        principal: other_principal,
        credential: other_p_new,
        backend: CredentialBackendKind::ProtectedSecretFile,
        data_dir_id: expected_data_dir.clone(),
        ttl_seconds: 1200,
    })
    .await
    .unwrap();
    let req2 = Uuid::new_v4();
    let st_other_p = s
        .reissue_operation_status(
            Uuid::new_v4(),
            target.clone(),
            other_p_new,
            expected_data_dir.clone(),
            req2,
            make_proof(req2, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(st_other_p.state, ReissueDbState::Conflict);

    // 3) Different data_dir_id -> Conflict!
    let other_dir_new = CredentialId(Uuid::new_v4());
    s.begin_agent_issuance(AgentIssuancePlan {
        admin,
        principal,
        credential: other_dir_new,
        backend: CredentialBackendKind::ProtectedSecretFile,
        data_dir_id: other_data_dir,
        ttl_seconds: 1200,
    })
    .await
    .unwrap();
    let req3 = Uuid::new_v4();
    let st_other_dir = s
        .reissue_operation_status(
            Uuid::new_v4(),
            target.clone(),
            other_dir_new,
            expected_data_dir.clone(),
            req3,
            make_proof(req3, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(st_other_dir.state, ReissueDbState::Conflict);

    // 4) Non-file backend (`os_keyring`) -> Conflict!
    let keyring_new = CredentialId(Uuid::new_v4());
    s.begin_agent_issuance(AgentIssuancePlan {
        admin,
        principal,
        credential: keyring_new,
        backend: CredentialBackendKind::OsKeyring,
        data_dir_id: expected_data_dir.clone(),
        ttl_seconds: 1200,
    })
    .await
    .unwrap();
    let req4 = Uuid::new_v4();
    let st_keyring = s
        .reissue_operation_status(
            Uuid::new_v4(),
            target,
            keyring_new,
            expected_data_dir.clone(),
            req4,
            make_proof(req4, project, workspace, ws_path, ws_key),
        )
        .await
        .unwrap();
    assert_eq!(st_keyring.state, ReissueDbState::Conflict);

    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn e3d_credential_set_exactness_atomic_add_and_versioned_remove() {
    use crate::readers::{ChangeCommit, ResumeReaders};
    use mnemosyne_protocol::{daily_reader::DailyReissuePhase as Phase, daily_readers::*};
    let dir = IsolatedTempDir::new("e3d-readers").unwrap();
    let db_path = dir.path().join("mnemosyne.db");
    let clock = ControlledClock::new();
    let boot_a = Uuid::new_v4();
    let mut cfg = StorageConfig::new(&db_path);
    cfg.instance_id = Some(boot_a);
    let (worker, _) = StorageWorker::open_with_clock(cfg, (), clock.clone()).unwrap();
    let s = worker.handle();
    s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    let admin = s.initialize_admin_principal().await.unwrap();
    s.record_daemon_boot(boot_a.to_string(), CONTROL_PROTOCOL_VERSION, None, 1)
        .await
        .unwrap();

    let project = s
        .create_project(admin, "time-project".into())
        .await
        .unwrap()
        .project_id;
    let ws_path = "/synthetic/time-ws";
    let ws_key = "1:300";
    let workspace = s
        .register_workspace(
            admin,
            project,
            WorkspaceBinding {
                canonical_path: ws_path.into(),
                object_key: ws_key.into(),
                environment: "native".into(),
            },
        )
        .await
        .unwrap()
        .workspace_id;
    let (principal, _) = s.create_agent(admin).await.unwrap();
    s.set_project_grant(admin, principal, project, Some(Scope::Read))
        .await
        .unwrap();

    // Start with a short-trial 1800s legacy credential — reissue MUST NOT expand this to 86,400s!
    let current_cred = CredentialId(Uuid::new_v4());
    let current_verifier = [0x10_u8; 32];
    s.record_agent_credential(
        admin,
        principal,
        current_cred,
        current_verifier,
        CredentialBackendKind::ProtectedSecretFile,
        1800,
    )
    .await
    .unwrap();
    let binding = make_delivery_binding(project, workspace, principal, ws_key);
    let make_target = |cid: CredentialId| ReaderTarget {
        project_id: project,
        workspace_id: workspace,
        principal_id: principal,
        credential_id: cid,
        delivery_binding: binding.clone(),
    };

    let req = Uuid::new_v4();
    let proof = || make_proof(req, project, workspace, ws_path, ws_key);
    let dir_id = || "f".repeat(64);
    let plan = |who, cred, ttl| AgentIssuancePlan {
        admin,
        principal: who,
        credential: CredentialId(cred),
        data_dir_id: dir_id(),
        backend: CredentialBackendKind::ProtectedSecretFile,
        ttl_seconds: ttl,
    };
    let a = Uuid::new_v4();
    s.begin_agent_issuance(plan(principal, a, 1800))
        .await
        .unwrap();
    let auth = s
        .prepare_reader_reissue(
            req,
            make_target(current_cred),
            proof(),
            current_verifier,
            None,
            None,
        )
        .await;
    assert!(
        auth.is_err(),
        "an existing incomplete journal blocks prepare"
    );
    s.commit_reader_reissue(
        CommitReaderReissue {
            admin,
            operation_id: Uuid::new_v4(),
            request_id: req,
            workspace_proof: proof(),
            target: make_target(current_cred),
            old_verifier: current_verifier,
            new_credential_id: CredentialId(a),
            new_verifier: [11; 32],
            expected_auth_version: 1,
            requested_ttl_seconds: None,
            auth_deadline_ms: None,
        },
        || true,
    )
    .await
    .unwrap();
    let (other, _) = s.create_agent(admin).await.unwrap();
    let mut set = ReaderSet {
        project_id: project.0,
        workspace_id: workspace.0,
        members: vec![ReaderMember {
            principal_id: principal.0,
            credential_id: a,
            delivery_binding: binding.clone(),
        }],
    };
    let binding_b = make_delivery_binding(project, workspace, other, ws_key);
    let mut add = ReaderChange {
        readers: set.clone(),
        operation_id: Uuid::new_v4(),
        principal_id: other.0,
        phase: Phase::Prepare,
        action: ReaderAction::Add {
            delivery_binding: binding_b.clone(),
            requested_ttl_seconds: 300,
        },
        old_credential_id: None,
        new_credential_id: None,
        confirm: false,
    };
    assert_eq!(
        s.prepare_reader_change(req, proof(), add.clone(), None)
            .await
            .unwrap(),
        Some(300)
    );
    let first = Uuid::new_v4();
    let b = Uuid::new_v4();
    add.phase = Phase::Commit;
    add.confirm = true;
    add.old_credential_id = Some(first);
    add.new_credential_id = Some(b);
    let commit = |q: &ReaderChange, old, new, ttl| ChangeCommit {
        admin,
        request_id: req,
        workspace_proof: proof(),
        change: q.clone(),
        data_dir_id: dir_id(),
        old_verifier: old,
        new_verifier: new,
        approved_ttl_seconds: ttl,
    };
    let status = |q: &ReaderChange| ReaderChange {
        phase: Phase::Status,
        confirm: false,
        ..q.clone()
    };
    s.begin_agent_issuance(plan(other, first, 300))
        .await
        .unwrap();
    let partial = s
        .reader_change_status(req, proof(), status(&add), dir_id(), false)
        .await
        .unwrap();
    assert_eq!(partial.state, ReissueDbState::UncommittedIncomplete);
    s.begin_agent_issuance(plan(other, b, 300)).await.unwrap();
    assert!(
        !s.reader_set_facts(req, set.clone(), proof())
            .await
            .unwrap()
            .admitted
    );
    let fail = commit(&add, Some([12; 32]), Some([11; 32]), Some(300));
    assert!(
        s.commit_reader_change(fail, || true).await.is_err(),
        "late verifier collision rolls back the grant and predecessor"
    );
    assert_eq!(
        s.reader_change_status(req, proof(), status(&add), dir_id(), false)
            .await
            .unwrap(),
        partial
    );
    let add_tx = || commit(&add, Some([12; 32]), Some([13; 32]), Some(300));
    let out = s.commit_reader_change(add_tx(), || true).await.unwrap();
    assert!(out.matches(&add));
    assert!(s.commit_reader_change(add_tx(), || true).await.is_err());
    assert_eq!(
        s.reader_change_status(req, proof(), status(&add), dir_id(), false)
            .await
            .unwrap(),
        out
    );
    assert!(
        s.authenticate_agent(CredentialId(first), [12; 32])
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        s.authenticate_agent(CredentialId(b), [13; 32])
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        !s.reader_set_facts(req, set.clone(), proof())
            .await
            .unwrap()
            .admitted
    );
    let v1 = s
        .daily_reader_facts(req, make_target(CredentialId(a)), proof())
        .await
        .unwrap();
    assert!(v1.reasons.contains(&"other_active_credential".into()));
    set.members.push(ReaderMember {
        principal_id: other.0,
        credential_id: b,
        delivery_binding: binding_b,
    });
    let f = s.reader_set_facts(req, set.clone(), proof()).await.unwrap();
    assert!(f.admitted && f.matches(&set));
    let mut bad = set.clone();
    bad.members.swap(0, 1);
    bad.members[0].principal_id = Uuid::new_v4();
    assert!(
        !s.reader_set_facts(req, bad, proof())
            .await
            .unwrap()
            .admitted
    );
    let third = CredentialId(Uuid::new_v4());
    s.record_agent_credential(
        admin,
        principal,
        third,
        [14; 32],
        CredentialBackendKind::ProtectedSecretFile,
        1200,
    )
    .await
    .unwrap();
    assert!(
        !s.reader_set_facts(req, set.clone(), proof())
            .await
            .unwrap()
            .admitted
    );
    s.revoke_agent_credential(admin, third).await.unwrap();
    let verify = |slots| ResumeReaders {
        readers: set.clone(),
        path: ws_path.into(),
        key: ws_key.into(),
        verifiers: slots,
    };
    let deadline = || std::time::Instant::now() + Duration::from_secs(2);
    assert!(
        s.verify_resume_readers(
            verify(vec![(a, [11; 32]), (b, [13; 32])]),
            boot_a,
            None,
            deadline(),
            || true
        )
        .await
        .is_ok()
    );
    clock.advance(Duration::from_secs(297));
    let amb = s.reader_set_facts(req, set.clone(), proof()).await.unwrap();
    assert!(amb.admitted);
    assert_eq!(amb.members[1].facts.reasons, ["reader_time_ambiguous"]);
    assert!(!amb.members[1].facts.reissue_eligible);
    assert!(
        s.verify_resume_readers(
            verify(vec![(a, [11; 32]), (b, [13; 32])]),
            boot_a,
            None,
            deadline(),
            || true
        )
        .await
        .is_err()
    );
    assert!(
        s.verify_resume_readers(
            verify(vec![(a, [11; 32])]),
            boot_a,
            None,
            deadline(),
            || true
        )
        .await
        .is_ok()
    );
    clock.advance(Duration::from_secs(3));
    let expired = s.reader_set_facts(req, set.clone(), proof()).await.unwrap();
    assert!(expired.admitted && expired.members[1].facts.reissue_eligible);
    assert_eq!(expired.members[1].facts.status, DailyReaderStatus::Expired);
    let version = out.auth_version.unwrap();
    let next = Uuid::new_v4();
    let mut renew = ReaderChange {
        readers: set.clone(),
        operation_id: Uuid::new_v4(),
        principal_id: other.0,
        phase: Phase::Prepare,
        action: ReaderAction::Reissue {
            expected_auth_version: version,
            requested_ttl_seconds: 86400,
        },
        old_credential_id: None,
        new_credential_id: None,
        confirm: false,
    };
    assert_eq!(
        s.prepare_reader_change(req, proof(), renew.clone(), Some([13; 32]))
            .await
            .unwrap(),
        Some(300)
    );
    renew.phase = Phase::Commit;
    renew.confirm = true;
    renew.old_credential_id = Some(b);
    renew.new_credential_id = Some(next);
    s.begin_agent_issuance(plan(other, next, 300))
        .await
        .unwrap();
    let renewed = s
        .commit_reader_change(
            commit(&renew, Some([13; 32]), Some([15; 32]), Some(300)),
            || true,
        )
        .await
        .unwrap();
    assert!(renewed.matches(&renew));
    set.members[1].credential_id = next;
    let remove = ReaderChange {
        readers: set.clone(),
        operation_id: Uuid::new_v4(),
        principal_id: other.0,
        phase: Phase::Commit,
        action: ReaderAction::Remove {
            expected_auth_version: version,
        },
        old_credential_id: Some(next),
        new_credential_id: None,
        confirm: true,
    };
    s.prepare_reader_change(req, proof(), remove.prepared(), None)
        .await
        .unwrap();
    let wrong = ReaderChange {
        action: ReaderAction::Remove {
            expected_auth_version: version + 1,
        },
        ..remove.clone()
    };
    assert!(
        s.commit_reader_change(commit(&wrong, None, None, None), || true)
            .await
            .is_err()
    );
    let removed = s
        .commit_reader_change(commit(&remove, None, None, None), || true)
        .await
        .unwrap();
    assert_eq!(
        s.reader_change_status(req, proof(), status(&remove), dir_id(), false)
            .await
            .unwrap(),
        removed
    );
    assert!(
        s.authenticate_agent(CredentialId(next), [15; 32])
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        s.authenticate_agent(CredentialId(a), [11; 32])
            .await
            .unwrap()
            .is_some()
    );
    s.set_project_grant(admin, other, project, Some(Scope::Read))
        .await
        .unwrap();
    assert!(
        s.commit_reader_change(commit(&remove, None, None, None), || true)
            .await
            .is_err()
    );
    assert!(
        s.reader_change_status(req, proof(), status(&remove), dir_id(), false)
            .await
            .is_err()
    );
    clock.advance(Duration::from_secs(1801));
    let none = s.reader_set_facts(req, set, proof()).await.unwrap();
    assert!(
        none.admitted
            && none
                .members
                .iter()
                .all(|m| m.facts.status != DailyReaderStatus::Active)
    );
    worker.shutdown().await.unwrap();
}
