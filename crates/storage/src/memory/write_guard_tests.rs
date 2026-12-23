use mnemosyne_protocol::write_guard::{IssueWritePermit, OperationLimit, WriteOperation};
use rusqlite::Connection;
use serde_json::Value;

use super::*;
use WriteOperation::{MemoryDelete, MemoryUpdate, MemoryWrite, SessionCheckpoint};

async fn enabled() -> (Fixture, TestClock, std::time::SystemTime) {
    let clock = TestClock::new();
    let start = clock.wall();
    let f = Fixture::new_with_clock("phase-1e-write-guard", clock.clone()).await;
    f.storage
        .enable_project_write_protection(f.admin, f.project, true)
        .await
        .unwrap();
    clock.at(start + Duration::from_millis(1), Duration::from_millis(1));
    (f, clock, start)
}

async fn plan(
    storage: &StorageHandle,
    f: &Fixture,
    credential: CredentialId,
    operations: &[(WriteOperation, u32)],
    limits: (u32, u32, u32),
) -> IssueWritePermit {
    let status = storage
        .project_write_protection_status(f.project, Some(f.principal), None, None)
        .await
        .unwrap();
    IssueWritePermit {
        project_id: f.project,
        principal_id: f.principal,
        credential_id: credential,
        issue_request_id: Uuid::new_v4(),
        expected_auth_version: status["grant"]["auth_version"].as_i64().unwrap(),
        expected_write_generation: status["write_generation"].as_i64().unwrap(),
        ttl_ms: 720_000,
        run_deadline_ms: status["last_accepted_ms"].as_i64().unwrap() + 1_000_000,
        max_writes: limits.0,
        max_bytes_per_write: limits.1,
        max_total_bytes: limits.2,
        operations: operations
            .iter()
            .map(|&(operation, max_writes)| OperationLimit {
                operation,
                max_writes,
            })
            .collect(),
    }
}

async fn permit(
    f: &Fixture,
    operations: &[(WriteOperation, u32)],
    limits: (u32, u32, u32),
) -> (AuthenticatedAgent, Uuid) {
    let mut verifier = [0; 32];
    verifier[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    verifier[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let credential = issue(&f.storage, f.admin, f.principal, verifier).await;
    let plan = plan(&f.storage, f, credential, operations, limits).await;
    let result = f
        .storage
        .issue_project_write_permit(f.admin, plan)
        .await
        .unwrap();
    let agent = f
        .storage
        .authenticate_agent(credential, verifier)
        .await
        .unwrap()
        .unwrap();
    (
        agent,
        Uuid::parse_str(result["permit_id"].as_str().unwrap()).unwrap(),
    )
}

fn checkpoint(project_id: ProjectId, key: &str) -> WriteCheckpoint {
    WriteCheckpoint {
        project_id,
        idempotency_key: key.into(),
        write_generation: None,
        title: "C".into(),
        completed: vec!["好".into()],
        remaining: vec![],
        blockers: vec![],
        evidence_ref: None,
        git_sha: None,
        references: vec![],
    }
}

fn change(
    project_id: ProjectId,
    memory_id: MemoryId,
    expected_revision: Revision,
    key: &str,
) -> ChangeMemoryState {
    ChangeMemoryState {
        project_id,
        memory_id,
        expected_revision,
        idempotency_key: key.into(),
        write_generation: None,
        reason: "synthetic review".into(),
    }
}

async fn outcome(storage: &StorageHandle, f: &Fixture, key: &str) -> Value {
    storage
        .protected_write_outcome(f.project, f.principal, MemoryWrite, key.into())
        .await
        .unwrap()
}

#[test]
fn logical_billing_v1_matches_published_vectors() {
    use super::super::billing::logical_bytes;
    let raw = MemoryContent {
        title: "蓝卡".into(),
        body: "a😀".into(),
        tags: vec!["x".into(), "音".into()],
        evidence_ref: None,
    };
    assert_eq!(logical_bytes(&raw, None, 0, false), 44);
    let cp = super::super::checkpoint::content(&checkpoint(ProjectId(Uuid::new_v4()), "sample"))
        .unwrap();
    assert_eq!(cp.body.len(), 65);
    assert_eq!(logical_bytes(&cp, None, 1, false), 111);
    assert_eq!(logical_bytes(&raw, Some("a"), 0, true), 73);
}

#[tokio::test]
async fn exact_credential_operation_bounds_and_idempotent_budget_race() {
    let (f, _, _) = enabled().await;
    assert_eq!(
        f.storage
            .create_memory(f.agent, create(f.project, "old", "old"))
            .await,
        Err(StorageError::WritePermitRequired)
    );
    let (agent, id) = permit(
        &f,
        &[(MemoryWrite, 1), (SessionCheckpoint, 1)],
        (2, 8192, 12288),
    )
    .await;
    assert_eq!(
        f.storage
            .create_memory(f.agent, create(f.project, "old", "old"))
            .await,
        Err(StorageError::WritePermitRequired)
    );
    let alternative = issue(&f.storage, f.admin, f.principal, [31; 32]).await;
    assert!(matches!(
        f.storage
            .issue_project_write_permit(
                f.admin,
                plan(
                    &f.storage,
                    &f,
                    alternative,
                    &[(MemoryWrite, 1)],
                    (1, 8192, 8192)
                )
                .await
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    let (a, b) = tokio::join!(
        f.storage
            .create_memory(agent, create(f.project, "race-a", "A")),
        f.storage
            .create_memory(agent, create(f.project, "race-b", "B")),
    );
    let (key, body, receipt) = match (a, b) {
        (Ok(r), Err(StorageError::WriteBudgetExceeded)) => ("race-a", "A", r),
        (Err(StorageError::WriteBudgetExceeded), Ok(r)) => ("race-b", "B", r),
        pair => panic!("unexpected race outcome: {pair:?}"),
    };
    assert_eq!(
        f.storage
            .create_memory(agent, create(f.project, key, body))
            .await
            .unwrap(),
        receipt
    );
    assert!(matches!(
        f.storage
            .create_memory(agent, create(f.project, key, "changed"))
            .await,
        Err(StorageError::Conflict(_))
    ));
    for result in [
        f.storage
            .update_memory(
                agent,
                edit(
                    f.project,
                    receipt.memory_id,
                    receipt.revision,
                    "update",
                    "patch",
                ),
            )
            .await,
        f.storage
            .archive_memory(
                agent,
                change(f.project, receipt.memory_id, receipt.revision, "archive"),
            )
            .await,
        f.storage
            .delete_memory(
                agent,
                change(f.project, receipt.memory_id, receipt.revision, "delete"),
            )
            .await,
        f.storage
            .reactivate_memory(
                agent,
                change(f.project, receipt.memory_id, receipt.revision, "reactivate"),
            )
            .await,
    ] {
        assert_eq!(result, Err(StorageError::WriteOperationDenied));
    }
    let cp = f
        .storage
        .write_checkpoint(agent, checkpoint(f.project, "checkpoint"))
        .await
        .unwrap();
    assert_eq!(
        f.storage
            .write_checkpoint(agent, checkpoint(f.project, "checkpoint"))
            .await
            .unwrap(),
        cp
    );
    let state = f
        .storage
        .project_write_protection_status(f.project, None, Some(id), None)
        .await
        .unwrap();
    assert_eq!(state["permit"]["used_writes"], 2);
    assert_eq!(outcome(&f.storage, &f, key).await["state"], "committed");
    assert_eq!(f.counts().await, (2, 2, 2, 2));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_cas_and_storage_failure_do_not_charge_and_byte_limits_are_exact() {
    let (f, _, _) = enabled().await;
    let input = create(f.project, "cost", "a😀");
    let bytes = billing::logical_bytes(&input.content, None, 0, false);
    let (agent, id) = permit(
        &f,
        &[(MemoryWrite, 2), (MemoryUpdate, 1)],
        (3, bytes, bytes),
    )
    .await;
    let too_large = create(f.project, "cost", "添加😀😀");
    assert_eq!(
        f.storage.create_memory(agent, too_large).await,
        Err(StorageError::WriteBudgetExceeded)
    );
    f.storage
        .write_tx(|tx| {
            tx.execute_batch(
                "CREATE TEMP TRIGGER guard_test_rollback BEFORE INSERT ON protected_write_outcomes
                          BEGIN SELECT RAISE(ABORT,'synthetic'); END;",
            )
            .map_err(db)
        })
        .await
        .unwrap();
    assert!(matches!(
        f.storage
            .create_memory(agent, create(f.project, "cost", "a😀"))
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    assert_eq!(f.counts().await, (0, 0, 0, 0));
    assert_eq!(
        outcome(&f.storage, &f, "cost").await["state"],
        "not_observed"
    );
    f.storage
        .write_tx(|tx| {
            tx.execute_batch("DROP TRIGGER guard_test_rollback")
                .map_err(db)
        })
        .await
        .unwrap();
    let r = f.storage.create_memory(agent, input).await.unwrap();
    assert_eq!(
        f.storage
            .create_memory(agent, create(f.project, "another", "a😀"))
            .await,
        Err(StorageError::WriteBudgetExceeded)
    );
    assert!(matches!(
        f.storage
            .update_memory(
                agent,
                edit(
                    f.project,
                    r.memory_id,
                    Revision::new(2).unwrap(),
                    "cas",
                    "change"
                )
            )
            .await,
        Err(StorageError::RevisionConflict { .. })
    ));
    let state = f
        .storage
        .project_write_protection_status(f.project, None, Some(id), None)
        .await
        .unwrap();
    assert_eq!(state["permit"]["used_bytes"], bytes);
    assert_eq!(state["permit"]["used_writes"], 1);
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn final_gate_expiry_and_shared_read_preflight_fault_latch() {
    let (f, clock, start) = enabled().await;
    let (agent, _) = permit(&f, &[(MemoryWrite, 2)], (2, 8192, 12288)).await;
    let ctx = f.storage.security_clock.clone();
    let instance = f.storage.instance_id;
    let later = clock.clone();
    let mut mutation = Mutation::Create(create(f.project, "precommit", "staged"));
    let digest = mutation.prepare().unwrap();
    let result = f
        .storage
        .write_with_permit_check(MEMORY_OPTIONS, move |tx, now, commit_check| {
            let written = apply_mutation(
                tx,
                agent,
                mutation,
                digest,
                now,
                WriteAdmission {
                    clock: &ctx,
                    instance,
                    commit_check,
                },
            )?;
            later.at(
                start + Duration::from_millis(600_001),
                Duration::from_millis(600_001),
            );
            Ok(written)
        })
        .await;
    assert_eq!(result, Err(StorageError::WritePermitRequired));
    assert_eq!(f.counts().await, (0, 0, 0, 0));
    // Returning to the previous clock value cannot revive the observed expiry.
    clock.at(start + Duration::from_millis(2), Duration::from_millis(2));
    assert!(matches!(
        f.storage
            .create_memory(agent, create(f.project, "precommit", "retry"))
            .await,
        Err(StorageError::ClockUnavailable | StorageError::WritePermitRequired)
    ));
    f.worker.shutdown().await.unwrap();

    let (f, clock, start) = enabled().await;
    let (agent, id) = permit(&f, &[(MemoryWrite, 1)], (1, 8192, 8192)).await;
    clock.at(start + Duration::from_secs(20), Duration::from_millis(2));
    assert!(matches!(
        f.storage
            .authorized_project(agent, f.project, Scope::Read)
            .await,
        Err(StorageError::ClockUnavailable)
    ));
    clock.at(start + Duration::from_millis(3), Duration::from_millis(3));
    assert_eq!(
        f.storage
            .create_memory(agent, create(f.project, "fault", "body"))
            .await,
        Err(StorageError::ClockUnavailable)
    );
    assert_eq!(
        f.storage
            .revoke_project_write_permit(f.admin, f.project, id)
            .await
            .unwrap()["state"],
        "revoked"
    );
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn protected_commit_loss_idle_and_restart_only_reserve_original_key() {
    let (f, clock, start) = enabled().await;
    let (agent, id) = permit(&f, &[(MemoryWrite, 1)], (1, 8192, 8192)).await;
    let (arrived, commit) = oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let ctx = f.storage.security_clock.clone();
    let instance = f.storage.instance_id;
    let mut mutation = Mutation::Create(create(f.project, "unknown", "sample"));
    let digest = mutation.prepare().unwrap();
    let mut request = Box::pin(f.storage.write_permit_transaction(
        MEMORY_OPTIONS,
        move |tx, now, commit_check| {
            apply_mutation(
                tx,
                agent,
                mutation,
                digest,
                now,
                WriteAdmission {
                    clock: &ctx,
                    instance,
                    commit_check,
                },
            )
        },
        Some(Box::new(move || {
            arrived.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
        })),
    ));
    tokio::select! {
        result=&mut request => panic!("response arrived across the commit barrier: {result:?}"),
        signal=commit => signal.unwrap(),
    }
    drop(request);
    release.send(()).unwrap();
    let known = outcome(&f.storage, &f, "unknown").await;
    assert_eq!(known["state"], "committed");
    assert!(known["charged_bytes"].is_u64());
    let reserved = serde_json::json!({"state":"reserved","clock_unavailable":true});
    clock.at(start + Duration::from_secs(10), Duration::from_secs(10));
    assert_eq!(outcome(&f.storage, &f, "unknown").await, reserved);
    // A fresh healthy dual-clock sample can still reconcile an active issuance
    // after the CLI response window, without reopening the old write-detail view.
    let active = f
        .storage
        .project_write_protection_status(f.project, None, Some(id), None)
        .await
        .unwrap();
    assert_eq!(active["permit"]["state"], "active");
    assert_eq!(outcome(&f.storage, &f, "unknown").await, reserved);
    clock.at(start + Duration::from_secs(3600), Duration::from_secs(3600));
    assert_eq!(outcome(&f.storage, &f, "unknown").await, reserved);

    let Fixture {
        _directory,
        config,
        worker,
        storage,
        admin,
        project,
        principal,
        ..
    } = f;
    worker.shutdown().await.unwrap();
    drop(storage);
    let (worker, _) = StorageWorker::open_with_clock(config, (), clock.clone()).unwrap();
    let storage = worker.handle();
    assert_eq!(
        storage
            .protected_write_outcome(project, principal, MemoryWrite, "unknown".into())
            .await
            .unwrap(),
        reserved
    );
    let cred = issue(&storage, admin, principal, [42; 32]).await;
    let fresh = storage
        .authenticate_agent(cred, [42; 32])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        storage
            .protected_write_outcome(project, principal, MemoryWrite, "unknown".into())
            .await
            .unwrap(),
        reserved
    );
    let state = storage
        .project_write_protection_status(project, Some(principal), None, None)
        .await
        .unwrap();
    storage
        .issue_project_write_permit(
            admin,
            IssueWritePermit {
                project_id: project,
                principal_id: principal,
                credential_id: cred,
                issue_request_id: Uuid::new_v4(),
                expected_auth_version: state["grant"]["auth_version"].as_i64().unwrap(),
                expected_write_generation: 0,
                ttl_ms: 1000,
                run_deadline_ms: 1_800_004_000_000,
                max_writes: 1,
                max_bytes_per_write: 1000,
                max_total_bytes: 1000,
                operations: vec![OperationLimit {
                    operation: MemoryWrite,
                    max_writes: 1,
                }],
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        storage
            .create_memory(fresh, create(project, "unknown", "sample"))
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert_eq!(
        storage
            .protected_write_outcome(project, principal, MemoryWrite, "unknown".into())
            .await
            .unwrap(),
        reserved
    );
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn grant_downgrade_purge_and_retention_are_independent_from_the_permanent_key() {
    let (f, clock, start) = enabled().await;
    let (agent, id) = permit(&f, &[(MemoryWrite, 1), (MemoryDelete, 1)], (2, 8192, 12288)).await;
    let created = f
        .storage
        .create_memory(agent, create(f.project, "purge", "to erase"))
        .await
        .unwrap();
    let deleted = f
        .storage
        .delete_memory(
            agent,
            change(f.project, created.memory_id, created.revision, "delete"),
        )
        .await
        .unwrap();
    f.storage
        .purge_deleted_memory(f.admin, f.project, deleted.memory_id, deleted.revision, 0)
        .await
        .unwrap();
    assert_eq!(outcome(&f.storage, &f, "purge").await["state"], "committed");
    assert!(matches!(
        f.storage
            .create_memory(agent, create(f.project, "purge", "to erase"))
            .await,
        Err(StorageError::Conflict(_))
    ));
    let before = f
        .storage
        .project_write_protection_status(f.project, Some(f.principal), Some(id), None)
        .await
        .unwrap();
    f.storage
        .set_project_grant(f.admin, f.principal, f.project, Some(Scope::Read))
        .await
        .unwrap();
    f.storage
        .set_project_grant(f.admin, f.principal, f.project, Some(Scope::Write))
        .await
        .unwrap();
    let after = f
        .storage
        .project_write_protection_status(f.project, Some(f.principal), Some(id), None)
        .await
        .unwrap();
    assert_eq!(after["permit"]["state"], "grant_changed");
    assert_ne!(
        before["grant"]["auth_version"],
        after["grant"]["auth_version"]
    );
    assert_eq!(
        f.storage
            .create_memory(agent, create(f.project, "second", "new"))
            .await,
        Err(StorageError::WritePermitRequired)
    );
    let same_credential = agent.credential_id;
    let new_plan = plan(
        &f.storage,
        &f,
        same_credential,
        &[(MemoryWrite, 1)],
        (1, 8192, 8192),
    )
    .await;
    assert!(matches!(
        f.storage
            .issue_project_write_permit(f.admin, new_plan)
            .await,
        Err(StorageError::Conflict(_))
    ));
    let late = Duration::from_secs(24 * 60 * 60 + 2);
    clock.at(start + late, late);
    let hidden = f
        .storage
        .project_write_protection_status(f.project, None, Some(id), None)
        .await
        .unwrap();
    assert!(hidden["permit"].is_null());
    let (fresh, _) = permit(&f, &[(MemoryWrite, 1)], (1, 8192, 8192)).await;
    // Late cleanup assigns a closing timestamp; it must not reopen disclosure.
    let after_cleanup = f
        .storage
        .project_write_protection_status(f.project, None, Some(id), None)
        .await
        .unwrap();
    assert!(after_cleanup["permit"].is_null());
    assert_eq!(
        f.storage
            .revoke_project_write_permit(f.admin, f.project, id)
            .await
            .unwrap()["state"],
        "inactive"
    );
    assert_eq!(
        outcome(&f.storage, &f, "purge").await,
        serde_json::json!({"state":"reserved"})
    );
    assert!(matches!(
        f.storage
            .create_memory(fresh, create(f.project, "purge", "to erase"))
            .await,
        Err(StorageError::Conflict(_))
    ));
    let (mark,details):(i64,i64)=f.storage.read(|c| c.query_row(
        "SELECT (SELECT count(*) FROM protected_write_keys),(SELECT count(*) FROM protected_write_outcomes)",
        [],|r|Ok((r.get(0)?,r.get(1)?))).map_err(db)).await.unwrap();
    assert_eq!((mark, details), (2, 0));
    f.worker.shutdown().await.unwrap();
}

#[test]
fn v13_transaction_rolls_back_and_old_ledger_cannot_open_it() {
    let conn = &mut Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    let old = &DAEMON_BOOTSTRAP_MIGRATIONS[..12];
    crate::apply_migrations(conn, old).unwrap();
    let mut broken = DAEMON_BOOTSTRAP_MIGRATIONS.to_vec();
    broken[12].sql = concat!(
        include_str!("../write_guard_v13.sql"),
        "CREATE TABLE project_write_protection(duplicate INT);"
    );
    assert!(matches!(
        crate::apply_migrations(conn, &broken),
        Err(StorageError::MigrationFailed { version: 13, .. })
    ));
    assert_eq!(
        crate::migration::validate_migration_ledger(conn, old).unwrap(),
        12
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='project_write_protection'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        crate::apply_migrations(conn, DAEMON_BOOTSTRAP_MIGRATIONS)
            .unwrap()
            .applied_versions,
        [13, 14]
    );
    assert!(matches!(
        crate::apply_migrations(conn, old),
        Err(StorageError::UnsupportedSchemaVersion {
            found: 14,
            max_supported: 12
        })
    ));
}

#[tokio::test]
async fn recovery_preview_faults_latch_the_current_permit() {
    for invalid_wall in [false, true] {
        let (f, clock, start) = enabled().await;
        let (agent, _) = permit(&f, &[(MemoryWrite, 1)], (1, 8192, 8192)).await;
        let anomalous = if invalid_wall {
            std::time::UNIX_EPOCH - Duration::from_secs(1)
        } else {
            start - Duration::from_secs(1)
        };
        clock.at(anomalous, Duration::from_millis(2));
        assert!(f.storage.clock_recovery_preview().await.is_err());
        clock.at(start + Duration::from_millis(3), Duration::from_millis(3));
        assert_eq!(
            f.storage
                .create_memory(agent, create(f.project, "preview-fault", "sample"))
                .await,
            Err(StorageError::ClockUnavailable)
        );
        assert_eq!(f.counts().await, (0, 0, 0, 0));
        f.worker.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn first_read_after_commit_rejects_rollback_below_the_commit_sample() {
    let (f, clock, start) = enabled().await;
    let (agent, _) = permit(&f, &[(MemoryWrite, 2)], (2, 8192, 12288)).await;
    let ctx = f.storage.security_clock.clone();
    let instance = f.storage.instance_id;
    let later = clock.clone();
    let mut mutation = Mutation::Create(create(f.project, "clock-first-commit", "sample"));
    let digest = mutation.prepare().unwrap();
    f.storage
        .write_with_permit_check(MEMORY_OPTIONS, move |tx, now, commit_check| {
            let saved = apply_mutation(
                tx,
                agent,
                mutation,
                digest,
                now,
                WriteAdmission {
                    clock: &ctx,
                    instance,
                    commit_check,
                },
            )?;
            later.at(
                start + Duration::from_millis(100),
                Duration::from_millis(100),
            );
            Ok(saved)
        })
        .await
        .unwrap();
    clock.at(
        start + Duration::from_millis(90),
        Duration::from_millis(101),
    );
    assert!(matches!(
        f.storage
            .authorized_project(agent, f.project, Scope::Read)
            .await,
        Err(StorageError::ClockUnavailable)
    ));
    clock.at(
        start + Duration::from_millis(102),
        Duration::from_millis(102),
    );
    assert_eq!(
        f.storage
            .create_memory(agent, create(f.project, "clock-second-commit", "sample"))
            .await,
        Err(StorageError::ClockUnavailable)
    );
    assert_eq!(f.counts().await, (1, 1, 1, 1));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn suspend_without_monotonic_progress_hides_outcome_and_historical_permit() {
    let (f, clock, start) = enabled().await;
    let (agent, id) = permit(&f, &[(MemoryWrite, 1)], (1, 8192, 8192)).await;
    f.storage
        .create_memory(agent, create(f.project, "suspended", "sample"))
        .await
        .unwrap();
    assert_eq!(
        outcome(&f.storage, &f, "suspended").await["state"],
        "committed"
    );
    f.storage
        .revoke_project_write_permit(f.admin, f.project, id)
        .await
        .unwrap();
    let trusted_ms = i64::try_from(
        (start + Duration::from_millis(1))
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    f.storage
        .write_tx(move |tx| {
            tx.execute(
                "UPDATE project_write_permits SET closed_at_ms=?1 WHERE permit_id=?2",
                params![trusted_ms, id.to_string()],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
        .unwrap();

    // The wall clock sees a long suspend, but the platform monotonic clock only moved one millisecond.
    clock.at(
        start + Duration::from_secs(25 * 3600),
        Duration::from_millis(2),
    );
    assert_eq!(
        outcome(&f.storage, &f, "suspended").await,
        serde_json::json!({"state":"reserved","clock_unavailable":true})
    );
    let history = f
        .storage
        .project_write_protection_status(f.project, None, Some(id), None)
        .await
        .unwrap();
    assert!(history["permit"].is_null());
    assert_eq!(history["last_accepted_ms"], trusted_ms);
    let closed = f
        .storage
        .revoke_project_write_permit(f.admin, f.project, id)
        .await
        .unwrap();
    assert_eq!(closed["state"], "inactive");
    assert!(closed.get("closed_at_ms").is_none());
    let retained: (i64, i64) = f
        .storage
        .read(|conn| {
            conn.query_row(
                "SELECT (SELECT count(*) FROM protected_write_keys),
                        (SELECT count(*) FROM protected_write_outcomes)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(retained, (1, 1));
    f.worker.shutdown().await.unwrap();
}

type ClockBarrier = (oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

#[derive(Clone)]
struct BlockingClock {
    time: TestClock,
    barrier: std::sync::Arc<std::sync::Mutex<Option<ClockBarrier>>>,
}

impl crate::clock::ClockSource for BlockingClock {
    fn read(&self) -> (std::time::SystemTime, Duration) {
        if let Some((entered, proceed)) = self.barrier.lock().unwrap().take() {
            entered.send(()).unwrap();
            proceed.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        self.time.read()
    }
}

#[tokio::test]
async fn cancellation_during_the_final_permit_check_rolls_back() {
    let time = TestClock::new();
    let start = time.wall();
    let barrier = std::sync::Arc::new(std::sync::Mutex::new(None));
    let clock = BlockingClock {
        time: time.clone(),
        barrier: barrier.clone(),
    };
    let f = Fixture::new_with_clock("cancel-during-permit-gate", clock).await;
    f.storage
        .enable_project_write_protection(f.admin, f.project, true)
        .await
        .unwrap();
    time.at(start + Duration::from_millis(1), Duration::from_millis(1));
    let (agent, id) = permit(&f, &[(MemoryWrite, 1)], (1, 8192, 8192)).await;
    let (entered, checking) = oneshot::channel();
    let (proceed, wait) = std::sync::mpsc::channel();
    let ctx = f.storage.security_clock.clone();
    let instance = f.storage.instance_id;
    let mut mutation = Mutation::Create(create(f.project, "cancel-final", "sample"));
    let digest = mutation.prepare().unwrap();
    let mut request = Box::pin(f.storage.write_with_permit_check(
        MEMORY_OPTIONS,
        move |tx, now, commit_check| {
            let saved = apply_mutation(
                tx,
                agent,
                mutation,
                digest,
                now,
                WriteAdmission {
                    clock: &ctx,
                    instance,
                    commit_check,
                },
            )?;
            *barrier.lock().unwrap() = Some((entered, wait));
            Ok(saved)
        },
    ));
    tokio::select! {
        result = &mut request => panic!("reply before final clock check: {result:?}"),
        reached = checking => reached.unwrap(),
    }
    drop(request);
    proceed.send(()).unwrap();
    assert_eq!(f.counts().await, (0, 0, 0, 0));
    assert_eq!(
        outcome(&f.storage, &f, "cancel-final").await["state"],
        "not_observed"
    );
    let status = f
        .storage
        .project_write_protection_status(f.project, None, Some(id), None)
        .await
        .unwrap();
    assert_eq!(status["permit"]["used_writes"], 0);
    f.worker.shutdown().await.unwrap();
}
