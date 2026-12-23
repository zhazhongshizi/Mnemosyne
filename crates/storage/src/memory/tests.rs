use std::{
    future::Future,
    task::{Context, Waker},
};

use mnemosyne_protocol::{CredentialBackendKind, identity::CredentialId, memory::MemoryPatch};
use tokio::sync::oneshot;

use super::*;

#[path = "write_guard_tests.rs"]
mod write_guard_tests;
use crate::{
    DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir, Migration, StorageConfig, StorageWorker,
};

struct Fixture {
    _directory: IsolatedTempDir,
    config: StorageConfig,
    worker: StorageWorker,
    storage: StorageHandle,
    admin: PrincipalId,
    project: ProjectId,
    principal: PrincipalId,
    credential: CredentialId,
    agent: AuthenticatedAgent,
}

impl Fixture {
    async fn new(label: &str) -> Self {
        Self::new_with_clock(label, crate::clock::SystemClock::new()).await
    }

    async fn new_with_clock(label: &str, clock: impl crate::clock::ClockSource) -> Self {
        let directory = IsolatedTempDir::new(label).unwrap();
        let config = StorageConfig::new(directory.path().join("memory.db"));
        let (worker, _) = StorageWorker::open_with_clock(config.clone(), (), clock).unwrap();
        let storage = worker.handle();
        storage.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        let admin = storage.initialize_admin_principal().await.unwrap();
        let project = storage
            .create_project(admin, "A".to_owned())
            .await
            .unwrap()
            .project_id;
        let (principal, _) = storage.create_agent(admin).await.unwrap();
        storage
            .set_project_grant(admin, principal, project, Some(Scope::Write))
            .await
            .unwrap();
        let credential = issue(&storage, admin, principal, [9; 32]).await;
        let agent = storage
            .authenticate_agent(credential, [9; 32])
            .await
            .unwrap()
            .unwrap();
        Self {
            _directory: directory,
            config,
            worker,
            storage,
            admin,
            project,
            principal,
            credential,
            agent,
        }
    }

    async fn counts(&self) -> (i64, i64, i64, i64) {
        self.storage.read(|conn| {
            conn.query_row(
                "SELECT (SELECT count(*) FROM memories), (SELECT count(*) FROM memory_revisions),
                    (SELECT count(*) FROM memory_audit_events), (SELECT count(*) FROM memory_write_receipts)",
                [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            ).map_err(db)
        }).await.unwrap()
    }
}

async fn issue(
    storage: &StorageHandle,
    admin: PrincipalId,
    principal: PrincipalId,
    digest: [u8; 32],
) -> CredentialId {
    let credential = CredentialId(Uuid::new_v4());
    storage
        .record_agent_credential(
            admin,
            principal,
            credential,
            digest,
            CredentialBackendKind::ProtectedSecretFile,
            600,
        )
        .await
        .unwrap();
    credential
}

fn create(project_id: ProjectId, key: &str, body: &str) -> CreateMemory {
    CreateMemory {
        project_id,
        idempotency_key: key.to_owned(),
        write_generation: None,
        kind: MemoryKind::Working,
        content: MemoryContent {
            title: "合成测试".to_owned(),
            body: body.to_owned(),
            tags: vec!["test".to_owned(), "sample".to_owned()],
            evidence_ref: Some("opaque:test".to_owned()),
        },
    }
}

fn edit(
    project_id: ProjectId,
    memory_id: MemoryId,
    revision: Revision,
    key: &str,
    body: &str,
) -> UpdateMemory {
    UpdateMemory {
        project_id,
        memory_id,
        expected_revision: revision,
        idempotency_key: key.to_owned(),
        write_generation: None,
        patch: MemoryPatch {
            body: Some(body.to_owned()),
            ..MemoryPatch::default()
        },
        reason: "synthetic edit".to_owned(),
    }
}

#[tokio::test]
async fn retained_project_revision_capacity_preserves_replay_privacy_actions_and_other_projects() {
    let f = Fixture::new("revision-capacity").await;
    let first = f
        .storage
        .create_memory(f.agent, create(f.project, "history-seed", "original"))
        .await
        .unwrap();

    // Seed synthetic retained history beside the real writes below. The
    // fixture does not synthesize old audit/receipt rows or test their limits.
    // Advance the current pointer and index within the same seed transaction.
    let near_limit = PROJECT_REVISION_LIMIT - 1;
    f.storage.write_tx(move |tx| {
        let project = f.project.0.to_string();
        let target = first.memory_id.0.to_string();
        tx.execute(
            "WITH RECURSIVE revisions(n) AS (VALUES(2) UNION ALL SELECT n+1 FROM revisions WHERE n < ?3)
             INSERT INTO memory_revisions(project_id, memory_id, revision, title, body, tags_json,
                 evidence_ref, reason, principal_id, agent_id, session_id, source_kind,
                 verification_status, committed_at_ms, lifecycle_status)
             SELECT project_id, memory_id, n, title, body, tags_json, evidence_ref, 'Synthetic seed',
                 principal_id, agent_id, session_id, source_kind, verification_status, committed_at_ms,
                 lifecycle_status FROM memory_revisions JOIN revisions
                 WHERE project_id = ?1 AND memory_id = ?2 AND revision = 1",
            params![project, target, near_limit],
        ).map_err(db)?;
        tx.execute(
            "UPDATE memories SET current_revision = ?3 WHERE project_id = ?1 AND memory_id = ?2",
            params![project, target, near_limit],
        ).map_err(db)?;
        search::maintain(tx, &project, &target)
    }).await.unwrap();

    let at_limit = f
        .storage
        .create_memory(
            f.agent,
            create(f.project, "last-allowed", "last synthetic row"),
        )
        .await
        .unwrap();
    let deferred = || create(f.project, "available-after-maintenance", "new intent");
    let full = StorageError::ProjectRevisionCapacity {
        limit: PROJECT_REVISION_LIMIT,
    };
    let checkpoint_request = WriteCheckpoint {
        project_id: f.project,
        idempotency_key: "blocked-checkpoint".to_owned(),
        write_generation: None,
        title: "Synthetic handoff".to_owned(),
        completed: vec!["completed test step".to_owned()],
        remaining: vec![],
        blockers: vec![],
        evidence_ref: None,
        git_sha: None,
        references: vec![],
    };
    let before = f.counts().await;
    assert_eq!(before, (2, i64::from(PROJECT_REVISION_LIMIT), 2, 2));
    assert_eq!(
        f.storage
            .create_memory(f.agent, deferred())
            .await
            .unwrap_err(),
        full
    );
    assert_eq!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    at_limit.memory_id,
                    at_limit.revision,
                    "blocked-edit",
                    "changed"
                )
            )
            .await
            .unwrap_err(),
        full,
    );
    assert_eq!(
        f.storage
            .write_checkpoint(f.agent, checkpoint_request)
            .await
            .unwrap_err(),
        full,
    );
    assert_eq!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    first.memory_id,
                    Revision::MIN,
                    "stale-edit",
                    "wrong base"
                )
            )
            .await
            .unwrap_err(),
        StorageError::RevisionConflict {
            current_revision: Revision::new(u64::from(near_limit)).unwrap(),
        },
    );
    assert_eq!(
        f.storage
            .create_memory(
                f.agent,
                create(f.project, "last-allowed", "last synthetic row"),
            )
            .await
            .unwrap(),
        at_limit,
    );
    assert_eq!(f.counts().await, before);

    let (reader, _) = f.storage.create_agent(f.admin).await.unwrap();
    f.storage
        .set_project_grant(f.admin, reader, f.project, Some(Scope::Read))
        .await
        .unwrap();
    let reader_id = issue(&f.storage, f.admin, reader, [8; 32]).await;
    let reader_identity = f
        .storage
        .authenticate_agent(reader_id, [8; 32])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        f.storage
            .create_memory(reader_identity, deferred())
            .await
            .unwrap_err(),
        StorageError::Forbidden,
    );
    f.storage
        .revoke_agent_credential(f.admin, reader_id)
        .await
        .unwrap();
    assert!(
        f.storage
            .authenticate_agent(reader_id, [8; 32])
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.storage
            .create_memory(reader_identity, deferred())
            .await
            .unwrap_err(),
        StorageError::Unauthenticated,
    );

    let other = f
        .storage
        .create_project(f.admin, "B".to_owned())
        .await
        .unwrap()
        .project_id;
    f.storage
        .set_project_grant(f.admin, f.principal, other, Some(Scope::Write))
        .await
        .unwrap();
    assert_eq!(
        f.storage
            .create_memory(f.agent, create(other, "other-project", "unrelated"))
            .await
            .unwrap()
            .revision,
        Revision::MIN,
    );

    let archived = f
        .storage
        .archive_memory(f.agent, change(f.project, &at_limit, "quota-archive"))
        .await
        .unwrap();
    assert_eq!(
        f.storage
            .reactivate_memory(f.agent, change(f.project, &archived, "quota-reactivate"))
            .await
            .unwrap_err(),
        full,
    );
    let deleted = f
        .storage
        .delete_memory(f.agent, change(f.project, &archived, "quota-delete"))
        .await
        .unwrap();
    assert_eq!(f.counts().await.1, i64::from(PROJECT_REVISION_LIMIT) + 3);
    assert!(
        f.storage
            .memory_purge_status(f.project, at_limit.memory_id)
            .await
            .unwrap()
            .is_none()
    );
    let outcome = f
        .storage
        .purge_deleted_memory(f.admin, f.project, deleted.memory_id, deleted.revision, 0)
        .await
        .unwrap();
    assert_eq!(
        f.storage
            .memory_purge_status(f.project, at_limit.memory_id)
            .await
            .unwrap()
            .unwrap()
            .memory_id,
        outcome.memory_id,
    );
    assert!(matches!(
        f.storage
            .create_memory(
                f.agent,
                create(f.project, "last-allowed", "last synthetic row")
            )
            .await,
        Err(StorageError::Conflict(_)),
    ));
    assert_eq!(
        f.storage
            .create_memory(f.agent, deferred())
            .await
            .unwrap()
            .revision,
        Revision::MIN
    );
    assert_eq!(f.counts().await.1, i64::from(PROJECT_REVISION_LIMIT) + 1);
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn cas_competition_and_idempotent_replay_use_the_same_atomic_write() {
    let f = Fixture::new("memory-cas").await;
    let initial = f
        .storage
        .create_memory(f.agent, create(f.project, "key", "first \n '\" % _"))
        .await
        .unwrap();
    assert_eq!(initial.revision.get(), 1);
    let mut reordered = create(f.project, "key", "first \n '\" % _");
    reordered.content.tags.reverse();
    assert_eq!(
        f.storage.create_memory(f.agent, reordered).await.unwrap(),
        initial
    );
    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "key", "different"))
            .await,
        Err(StorageError::Conflict(_))
    ));

    // Hold the worker until both updates are queued against revision 1.
    let (entered, blocked) = oneshot::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let worker = f.storage.clone();
    let blocker = tokio::spawn(async move {
        worker
            .read(move |_| {
                entered.send(()).unwrap();
                waiting.recv_timeout(Duration::from_secs(2)).unwrap();
                Ok(())
            })
            .await
            .unwrap()
    });
    blocked.await.unwrap();
    let mut first = Box::pin(f.storage.update_memory(
        f.agent,
        edit(
            f.project,
            initial.memory_id,
            initial.revision,
            "key",
            "winning",
        ),
    ));
    let mut second = Box::pin(f.storage.update_memory(
        f.agent,
        edit(
            f.project,
            initial.memory_id,
            initial.revision,
            "loser",
            "losing",
        ),
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut context).is_pending());
    assert!(second.as_mut().poll(&mut context).is_pending());
    release.send(()).unwrap();
    blocker.await.unwrap();
    let winning = first.await.unwrap();
    assert_eq!(winning.revision.get(), 2);
    assert_eq!(
        second.await,
        Err(StorageError::RevisionConflict {
            current_revision: winning.revision
        })
    );
    let third = f
        .storage
        .update_memory(
            f.agent,
            edit(
                f.project,
                initial.memory_id,
                winning.revision,
                "third",
                "current",
            ),
        )
        .await
        .unwrap();
    assert_eq!(third.revision.get(), 3);
    assert_eq!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    initial.memory_id,
                    initial.revision,
                    "key",
                    "winning"
                )
            )
            .await
            .unwrap(),
        winning
    );
    assert!(matches!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    initial.memory_id,
                    initial.revision,
                    "key",
                    "different"
                )
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    let original = f
        .storage
        .get_memory(
            f.agent,
            GetMemory {
                project_id: f.project,
                memory_id: initial.memory_id,
                revision: Some(initial.revision),
            },
        )
        .await
        .unwrap();
    assert_eq!(original.content.body, "first \n '\" % _");
    assert_eq!(original.current_revision, third.revision);
    assert_eq!(original.source.revision, initial.revision);
    assert_eq!(original.source.principal_id, f.principal);
    assert_eq!(original.source.verification_status, "unverified");
    let history = f
        .storage
        .list_revisions(
            f.agent,
            ListRevisions {
                project_id: f.project,
                memory_id: initial.memory_id,
                before_revision: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        history
            .items
            .iter()
            .map(|item| item.revision.get())
            .collect::<Vec<_>>(),
        [3, 2]
    );
    let last = f
        .storage
        .list_revisions(
            f.agent,
            ListRevisions {
                project_id: f.project,
                memory_id: initial.memory_id,
                before_revision: history.next_before_revision,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(last.items.len(), 1);
    assert_eq!(last.items[0].revision, initial.revision);
    assert_eq!(f.counts().await, (1, 3, 3, 3));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn data_audit_pointer_and_receipt_rollback_after_partial_failures() {
    let f = Fixture::new("memory-rollback").await;
    let initial = f
        .storage
        .create_memory(f.agent, create(f.project, "initial", "before"))
        .await
        .unwrap();
    for (timing, table, trigger) in [
        ("BEFORE INSERT", "memory_revisions", "before_revision"),
        (
            "BEFORE UPDATE OF current_revision",
            "memories",
            "before_pointer",
        ),
        ("BEFORE INSERT", "memory_audit_events", "before_audit"),
        ("BEFORE INSERT", "memory_write_receipts", "before_receipt"),
    ] {
        f.storage.write_tx(move |tx| {
            tx.execute_batch(&format!("CREATE TEMP TRIGGER {trigger} {timing} ON {table} BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END")).map_err(db)
        }).await.unwrap();
        assert!(matches!(
            f.storage
                .update_memory(
                    f.agent,
                    edit(
                        f.project,
                        initial.memory_id,
                        initial.revision,
                        "update",
                        "after"
                    )
                )
                .await,
            Err(StorageError::ConstraintViolation(_))
        ));
        assert_eq!(f.counts().await, (1, 1, 1, 1));
        let before = f
            .storage
            .get_memory(
                f.agent,
                GetMemory {
                    project_id: f.project,
                    memory_id: initial.memory_id,
                    revision: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(before.content.body, "before");
        assert_eq!(before.current_revision, initial.revision);
        f.storage
            .write_tx(move |tx| {
                tx.execute_batch(&format!("DROP TRIGGER {trigger}"))
                    .map_err(db)
            })
            .await
            .unwrap();
    }
    let after = f
        .storage
        .update_memory(
            f.agent,
            edit(
                f.project,
                initial.memory_id,
                initial.revision,
                "update",
                "after",
            ),
        )
        .await
        .unwrap();
    assert_eq!(after.revision.get(), 2);
    assert_eq!(f.counts().await, (1, 2, 2, 2));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn authorization_precedes_receipts_and_resource_lookup() {
    let f = Fixture::new("memory-scope").await;
    let b = f
        .storage
        .create_project(f.admin, "B".to_owned())
        .await
        .unwrap()
        .project_id;
    let (bob, _) = f.storage.create_agent(f.admin).await.unwrap();
    let bob_credential = issue(&f.storage, f.admin, bob, [10; 32]).await;
    let bob_agent = f
        .storage
        .authenticate_agent(bob_credential, [10; 32])
        .await
        .unwrap()
        .unwrap();
    let receipt = f
        .storage
        .create_memory(f.agent, create(f.project, "shared", "A"))
        .await
        .unwrap();
    assert!(matches!(
        f.storage
            .create_memory(bob_agent, create(f.project, "shared", "A"))
            .await,
        Err(StorageError::Forbidden)
    ));
    f.storage
        .set_project_grant(f.admin, bob, f.project, Some(Scope::Write))
        .await
        .unwrap();
    f.storage
        .set_project_grant(f.admin, bob, b, Some(Scope::Write))
        .await
        .unwrap();
    let bob_a = f
        .storage
        .create_memory(bob_agent, create(f.project, "shared", "A"))
        .await
        .unwrap();
    let bob_b = f
        .storage
        .create_memory(bob_agent, create(b, "shared", "B"))
        .await
        .unwrap();
    assert_ne!(receipt.memory_id, bob_a.memory_id);
    assert_ne!(bob_a.memory_id, bob_b.memory_id);
    assert!(matches!(
        f.storage
            .update_memory(
                bob_agent,
                edit(
                    b,
                    receipt.memory_id,
                    receipt.revision,
                    "wrong-project",
                    "test"
                )
            )
            .await,
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        f.storage
            .get_memory(
                bob_agent,
                GetMemory {
                    project_id: b,
                    memory_id: receipt.memory_id,
                    revision: None
                }
            )
            .await,
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        f.storage
            .get_memory(
                f.agent,
                GetMemory {
                    project_id: b,
                    memory_id: bob_b.memory_id,
                    revision: None
                }
            )
            .await,
        Err(StorageError::Forbidden)
    ));

    // These transport authentication objects predate every authorization mutation.
    f.storage
        .set_project_grant(f.admin, f.principal, f.project, Some(Scope::Read))
        .await
        .unwrap();
    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "shared", "A"))
            .await,
        Err(StorageError::Forbidden)
    ));
    f.storage
        .set_project_grant(f.admin, bob, b, None)
        .await
        .unwrap();
    assert!(matches!(
        f.storage
            .create_memory(bob_agent, create(b, "shared", "B"))
            .await,
        Err(StorageError::Forbidden)
    ));
    f.storage
        .revoke_agent_credential(f.admin, f.credential)
        .await
        .unwrap();
    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "shared", "A"))
            .await,
        Err(StorageError::Unauthenticated)
    ));
    assert_eq!(f.counts().await, (3, 3, 3, 3));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn expired_keys_can_be_reused_and_pages_have_project_scoped_cursors() {
    let f = Fixture::new("memory-expiration").await;
    let old = f
        .storage
        .create_memory(f.agent, create(f.project, "expire", "old"))
        .await
        .unwrap();
    f.storage
        .create_memory(f.agent, create(f.project, "cleanup", "another"))
        .await
        .unwrap();
    f.storage
        .write_tx(|tx| {
            tx.execute(
                "UPDATE memory_write_receipts SET committed_at_ms = 0, expires_at_ms = 1",
                [],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
        .unwrap();
    let new = f
        .storage
        .create_memory(f.agent, create(f.project, "expire", "replacement"))
        .await
        .unwrap();
    assert_ne!(new.memory_id, old.memory_id);
    assert_eq!(f.counts().await, (3, 3, 3, 1));
    let b = f
        .storage
        .create_project(f.admin, "B".to_owned())
        .await
        .unwrap()
        .project_id;
    f.storage
        .set_project_grant(f.admin, f.principal, b, Some(Scope::Write))
        .await
        .unwrap();
    let other = f
        .storage
        .create_memory(f.agent, create(b, "expire", "B"))
        .await
        .unwrap();
    let first = f
        .storage
        .list_memories(
            f.agent,
            ListMemories {
                project_id: f.project,
                after_memory_id: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let last = f
        .storage
        .list_memories(
            f.agent,
            ListMemories {
                project_id: f.project,
                after_memory_id: first.next_after_memory_id,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(last.items.len(), 1);
    assert!(last.next_after_memory_id.is_none());
    let ids = first
        .items
        .iter()
        .chain(&last.items)
        .map(|item| item.memory_id.0)
        .collect::<Vec<_>>();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!ids.contains(&other.memory_id.0));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn committed_receipt_survives_response_timeout_cancellation_and_restart() {
    let clock = TestClock::new();
    let start = clock.wall();
    let f = Fixture::new_with_clock("memory-lost-response", clock.clone()).await;
    let initial = f
        .storage
        .create_memory(f.agent, create(f.project, "initial", "prior"))
        .await
        .unwrap();
    let mut mutation = Mutation::Update(edit(
        f.project,
        initial.memory_id,
        initial.revision,
        "lost",
        "committed",
    ));
    let digest = mutation.prepare().unwrap();
    let (committed, notice) = oneshot::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let agent = f.agent;
    let (clock_state, instance) = (f.storage.security_clock.clone(), f.storage.instance_id);
    let mut request = Box::pin(f.storage.write_at_security_time(
        MEMORY_OPTIONS,
        move |tx, now| {
            apply_mutation(
                tx,
                agent,
                mutation,
                digest,
                now,
                WriteAdmission {
                    clock: &clock_state,
                    instance,
                    commit_check: &mut None,
                },
            )
        },
        Some(Box::new(move || {
            committed.send(()).unwrap();
            waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        })),
    ));
    tokio::select! {
        result = &mut request => panic!("received a response before the post-commit barrier: {result:?}"),
        barrier = notice => barrier.unwrap(),
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(20), request.as_mut())
            .await
            .is_err()
    );
    drop(request);
    release.send(()).unwrap();
    f.worker.shutdown().await.unwrap();

    let (worker, _) = StorageWorker::open_with_clock(f.config, (), clock.clone()).unwrap();
    let storage = worker.handle();
    clock.at(
        start + crate::clock::RESTART_MAX_GAP + Duration::from_secs(1),
        Duration::ZERO,
    );
    assert!(matches!(
        storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    initial.memory_id,
                    initial.revision,
                    "lost",
                    "committed"
                )
            )
            .await,
        Err(StorageError::ClockUnavailable)
    ));
    clock.at(start + Duration::from_secs(1), Duration::ZERO);
    let fresh = storage
        .authenticate_agent(f.credential, [9; 32])
        .await
        .unwrap()
        .unwrap();
    let recovered = storage
        .update_memory(
            fresh,
            edit(
                f.project,
                initial.memory_id,
                initial.revision,
                "lost",
                "committed",
            ),
        )
        .await
        .unwrap();
    assert_eq!(recovered.revision.get(), 2);
    let record = storage
        .get_memory(
            fresh,
            GetMemory {
                project_id: f.project,
                memory_id: initial.memory_id,
                revision: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(record.content.body, "committed");
    assert_eq!(record.source.committed_at_ms, recovered.committed_at_ms);
    assert_eq!(record.current_revision, recovered.revision);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn v3_application_and_existing_identity_survive_failed_then_successful_v4_migration() {
    let tmp = IsolatedTempDir::new("memory-v4-migration").unwrap();
    let cfg = StorageConfig::new(tmp.path().join("upgrade.db"));
    let (worker, _) = StorageWorker::open(cfg.clone()).unwrap();
    let storage = worker.handle();
    storage
        .migrate(&DAEMON_BOOTSTRAP_MIGRATIONS[..3])
        .await
        .unwrap();
    let admin = storage.initialize_admin_principal().await.unwrap();
    let project = storage
        .create_project(admin, "legacy".to_owned())
        .await
        .unwrap()
        .project_id;
    storage
        .record_daemon_boot("v3-fixture".to_owned(), "1.1", None, 123)
        .await
        .unwrap();
    const BROKEN: &[Migration] = &[
        DAEMON_BOOTSTRAP_MIGRATIONS[0],
        DAEMON_BOOTSTRAP_MIGRATIONS[1],
        DAEMON_BOOTSTRAP_MIGRATIONS[2],
        Migration {
            version: 4,
            name: "create_memory_transactions",
            sql: concat!(
                include_str!("../memory_v4.sql"),
                "INSERT INTO nonexistent_fixture VALUES (1);"
            ),
        },
    ];
    assert!(matches!(
        storage.migrate(BROKEN).await,
        Err(StorageError::MigrationFailed { version: 4, .. })
    ));
    storage
        .read(|conn| {
            let version: u32 = conn
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .map_err(db)?;
            assert_eq!(version, 3);
            let tables: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE name = 'memories'",
                    [],
                    |row| row.get(0),
                )
                .map_err(db)?;
            assert_eq!(tables, 0);
            Ok(())
        })
        .await
        .unwrap();
    worker.shutdown().await.unwrap();
    let (worker, _) = StorageWorker::open(cfg).unwrap();
    let storage = worker.handle();
    let report = storage.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    assert_eq!(report.initial_version, 3);
    assert_eq!(
        report.applied_versions,
        [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]
    );
    assert_eq!(storage.initialize_admin_principal().await.unwrap(), admin);
    assert_eq!(storage.get_project(project).await.unwrap().name, "legacy");
    storage
        .read(|conn| {
            let app_id: i64 = conn
                .pragma_query_value(None, "application_id", |row| row.get(0))
                .map_err(db)?;
            assert_eq!(app_id, 0x4d4e454d);
            let boot: String = conn
                .query_row(
                    "SELECT instance_id FROM daemon_lifecycle_ledger",
                    [],
                    |row| row.get(0),
                )
                .map_err(db)?;
            assert_eq!(boot, "v3-fixture");
            Ok(())
        })
        .await
        .unwrap();
    worker.shutdown().await.unwrap();
}

#[derive(Clone)]
struct TestClock(std::sync::Arc<std::sync::Mutex<(std::time::SystemTime, Duration)>>);

impl TestClock {
    fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new((
            std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
            Duration::ZERO,
        ))))
    }

    fn at(&self, wall: std::time::SystemTime, elapsed: Duration) {
        *self.0.lock().unwrap() = (wall, elapsed);
    }

    fn wall(&self) -> std::time::SystemTime {
        self.0.lock().unwrap().0
    }
}

impl crate::clock::ClockSource for TestClock {
    fn read(&self) -> (std::time::SystemTime, Duration) {
        *self.0.lock().unwrap()
    }
}

#[tokio::test]
async fn confirmed_expiry_survives_restart_and_untrusted_clock_cannot_change_business_state() {
    let clock = TestClock::new();
    let start = clock.wall();
    let f = Fixture::new_with_clock("protected-time", clock.clone()).await;
    let original = f
        .storage
        .create_memory(f.agent, create(f.project, "clock-key", "sample"))
        .await
        .unwrap();

    // A stable process anchor does not keep accepting individually-small steps.
    clock.at(start + Duration::from_secs(4), Duration::ZERO);
    assert!(
        f.storage
            .authenticate_agent(f.credential, [9; 32])
            .await
            .unwrap()
            .is_some()
    );
    clock.at(start + Duration::from_secs(8), Duration::ZERO);
    assert!(matches!(
        f.storage.authenticate_agent(f.credential, [9; 32]).await,
        Err(StorageError::ClockUnavailable)
    ));

    // A jumped or invalid fake clock does not permit a new write or cleanup.
    clock.at(
        start + Duration::from_secs(25 * 3600),
        Duration::from_secs(1),
    );
    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "clock-key", "sample"))
            .await,
        Err(StorageError::ClockUnavailable)
    ));
    clock.at(
        std::time::UNIX_EPOCH - Duration::from_secs(1),
        Duration::from_secs(1),
    );
    assert!(matches!(
        f.storage.authenticate_agent(f.credential, [9; 32]).await,
        Err(StorageError::ClockUnavailable)
    ));
    assert_eq!(f.counts().await, (1, 1, 1, 1));

    // Monotonic progress confirms the expiry of the short-lived credential.
    clock.at(start + Duration::from_secs(601), Duration::from_secs(601));
    assert!(
        f.storage
            .authenticate_agent(f.credential, [9; 32])
            .await
            .unwrap()
            .is_none()
    );
    let replacement_id = issue(&f.storage, f.admin, f.principal, [7; 32]).await;
    let replacement = f
        .storage
        .authenticate_agent(replacement_id, [7; 32])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        f.storage
            .create_memory(replacement, create(f.project, "clock-key", "sample"))
            .await
            .unwrap(),
        original
    );
    f.worker.shutdown().await.unwrap();

    let restarted = TestClock::new();
    restarted.at(start + Duration::from_secs(300), Duration::ZERO);
    let (worker, _) = StorageWorker::open_with_clock(f.config, (), restarted.clone()).unwrap();
    let store = worker.handle();
    assert!(matches!(
        store.authenticate_agent(f.credential, [9; 32]).await,
        Err(StorageError::ClockUnavailable)
    ));
    restarted.at(
        start + crate::clock::RESTART_MAX_GAP + Duration::from_secs(1200),
        Duration::ZERO,
    );
    assert!(matches!(
        store.authenticate_agent(replacement_id, [7; 32]).await,
        Err(StorageError::ClockUnavailable)
    ));
    restarted.at(start + Duration::from_secs(602), Duration::ZERO);
    assert!(
        store
            .authenticate_agent(f.credential, [9; 32])
            .await
            .unwrap()
            .is_none()
    );
    let verified = store
        .authenticate_agent(replacement_id, [7; 32])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store
            .create_memory(verified, create(f.project, "clock-key", "sample"))
            .await
            .unwrap(),
        original
    );
    // Normal elapsed time exceeds the receipt policy window; a later accepted
    // unrelated mutation may clean the expired receipt. A backward wall sample
    // must not restore any time-sensitive admission, and revoke remains available.
    let late = Duration::from_secs(24 * 3600 + 1);
    restarted.at(start + late, late - Duration::from_secs(602));
    let latest_id = issue(&store, f.admin, f.principal, [6; 32]).await;
    let latest = store
        .authenticate_agent(latest_id, [6; 32])
        .await
        .unwrap()
        .unwrap();
    store
        .create_memory(latest, create(f.project, "unrelated", "sample"))
        .await
        .unwrap();
    let live_receipts: i64 = store
        .read(|conn| {
            conn.query_row("SELECT count(*) FROM memory_write_receipts", [], |row| {
                row.get(0)
            })
            .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(live_receipts, 1);
    restarted.at(
        start + late - Duration::from_secs(1),
        late - Duration::from_secs(602),
    );
    assert!(matches!(
        store
            .authorized_project(latest, f.project, Scope::Read)
            .await,
        Err(StorageError::ClockUnavailable)
    ));
    store
        .revoke_agent_credential(f.admin, latest_id)
        .await
        .unwrap();
    restarted.at(start + late, late - Duration::from_secs(602));
    assert!(
        store
            .authenticate_agent(latest_id, [6; 32])
            .await
            .unwrap()
            .is_none()
    );
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn internal_erasure_fixture_retains_only_scoped_replay_block_and_minimal_tombstone() {
    let clock = TestClock::new();
    let start = clock.wall();
    let f = Fixture::new_with_clock("erasure-fixture", clock.clone()).await;
    let saved = f
        .storage
        .create_memory(f.agent, create(f.project, "reserved-key", "sample"))
        .await
        .unwrap();
    let second = f
        .storage
        .update_memory(
            f.agent,
            edit(
                f.project,
                saved.memory_id,
                saved.revision,
                "reserved-update-key",
                "second revision",
            ),
        )
        .await
        .unwrap();
    assert_eq!(second.revision.get(), 2);
    let (project, principal, admin) = (f.project, f.principal, f.admin);
    // Fixture-only data teardown. There is no production erasure command or route.
    let failed_clear = f.storage.write_at_security_time(MEMORY_OPTIONS, move |tx, now| {
        let project = project.0.to_string();
        let principal = principal.0.to_string();
        let memory = saved.memory_id.0.to_string();
        for (operation, key) in [
            ("memory_write", "reserved-key"),
            ("memory_update", "reserved-update-key"),
        ] {
            let key_mac = crate::replay_guard::fingerprint(tx, &project, &principal, operation, key)?;
            tx.execute("INSERT INTO memory_replay_blocks VALUES (?1, ?2, ?3, ?4, ?5)",
                params![project, principal, operation, key_mac.as_slice(), now + RECEIPT_TTL_MS]).map_err(db)?;
        }
        tx.execute("INSERT INTO memory_erasure_tombstones(project_id, memory_id, actor_id, occurred_at_ms)
            VALUES (?1, ?2, ?3, ?4)", params![project, memory, admin.0.to_string(), now]).map_err(db)?;
        tx.execute("DELETE FROM memory_write_receipts WHERE project_id = ?1 AND memory_id = ?2",
            params![project, memory]).map_err(db)?;
        tx.execute("DELETE FROM memories WHERE project_id = ?1 AND memory_id = ?2",
            params![project, memory]).map_err(db)?;
        Ok(())
    }, None).await;
    assert!(matches!(
        failed_clear,
        Err(StorageError::ConstraintViolation(_))
    ));
    // A failed clear commits neither protection rows nor partial destructive work.
    assert_eq!(f.counts().await, (1, 2, 2, 2));
    assert_eq!(erasure_fixture_counts(&f.storage).await, (0, 0));

    f.storage.write_at_security_time(MEMORY_OPTIONS, move |tx, now| {
        let project = project.0.to_string();
        let principal = principal.0.to_string();
        let memory = saved.memory_id.0.to_string();
        for (operation, key) in [
            ("memory_write", "reserved-key"),
            ("memory_update", "reserved-update-key"),
        ] {
            let key_mac = crate::replay_guard::fingerprint(tx, &project, &principal, operation, key)?;
            tx.execute("INSERT INTO memory_replay_blocks VALUES (?1, ?2, ?3, ?4, ?5)",
                params![project, principal, operation, key_mac.as_slice(), now + RECEIPT_TTL_MS]).map_err(db)?;
        }
        tx.execute("INSERT INTO memory_erasure_tombstones(project_id, memory_id, actor_id, occurred_at_ms)
            VALUES (?1, ?2, ?3, ?4)", params![project, memory, admin.0.to_string(), now]).map_err(db)?;
        tx.execute("DELETE FROM memory_write_receipts WHERE project_id = ?1 AND memory_id = ?2",
            params![project, memory]).map_err(db)?;
        tx.execute("DELETE FROM memory_revisions WHERE project_id = ?1 AND memory_id = ?2",
            params![project, memory]).map_err(db)?;
        tx.execute("DELETE FROM memories WHERE project_id = ?1 AND memory_id = ?2",
            params![project, memory]).map_err(db)?;
        let retained: i64 = tx.query_row(
            "SELECT count(*) FROM memory_audit_events WHERE project_id = ?1 AND memory_id = ?2",
            params![project, memory], |r| r.get(0)).map_err(db)?;
        assert_eq!(retained, 2, "audit no longer blocks revision deletion");
        tx.execute("DELETE FROM memory_audit_events WHERE project_id = ?1 AND memory_id = ?2",
            params![project, memory]).map_err(db)?;
        Ok(())
    }, None).await.unwrap();
    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "reserved-key", "sample"))
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert_eq!(f.counts().await, (0, 0, 0, 0));
    assert_eq!(erasure_fixture_counts(&f.storage).await, (1, 2));

    // The protection is keyed to the operation, not permanent content dedupe.
    let recreated = f
        .storage
        .create_memory(f.agent, create(f.project, "fresh-key", "sample"))
        .await
        .unwrap();
    assert_ne!(saved.memory_id, recreated.memory_id);
    let edited = f
        .storage
        .update_memory(
            f.agent,
            edit(
                f.project,
                recreated.memory_id,
                recreated.revision,
                "reserved-key",
                "new revision",
            ),
        )
        .await
        .unwrap();
    assert_eq!(edited.revision.get(), 2);

    let (other_principal, _) = f.storage.create_agent(f.admin).await.unwrap();
    f.storage
        .set_project_grant(f.admin, other_principal, f.project, Some(Scope::Write))
        .await
        .unwrap();
    let other_credential = issue(&f.storage, f.admin, other_principal, [4; 32]).await;
    let other_agent = f
        .storage
        .authenticate_agent(other_credential, [4; 32])
        .await
        .unwrap()
        .unwrap();
    f.storage
        .create_memory(
            other_agent,
            create(f.project, "reserved-key", "other writer"),
        )
        .await
        .unwrap();

    // Same caller-selected key does not reserve operations of another authorized project.
    let other = f
        .storage
        .create_project(f.admin, "B".to_owned())
        .await
        .unwrap()
        .project_id;
    f.storage
        .set_project_grant(f.admin, f.principal, other, Some(Scope::Write))
        .await
        .unwrap();
    f.storage
        .create_memory(f.agent, create(other, "reserved-key", "different project"))
        .await
        .unwrap();

    let interval = Duration::from_secs(25 * 3600);
    clock.at(start + interval, interval);
    let fresh_id = issue(&f.storage, f.admin, f.principal, [8; 32]).await;
    let fresh = f
        .storage
        .authenticate_agent(fresh_id, [8; 32])
        .await
        .unwrap()
        .unwrap();
    let reused = f
        .storage
        .create_memory(fresh, create(f.project, "reserved-key", "new sample"))
        .await
        .unwrap();
    assert_ne!(saved.memory_id, reused.memory_id);
    f.worker.shutdown().await.unwrap();
}

async fn erasure_fixture_counts(storage: &StorageHandle) -> (i64, i64) {
    storage.read(|conn| {
        conn.query_row(
            "SELECT (SELECT count(*) FROM memory_erasure_tombstones), (SELECT count(*) FROM memory_replay_blocks)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(db)
    }).await.unwrap()
}

#[tokio::test]
async fn ordinary_create_failure_rolls_back_every_row_and_allows_same_key_recovery() {
    let f = Fixture::new("ordinary-create-failure").await;
    for (table, trigger) in [
        ("memory_audit_events", "prevent_create_audit"),
        ("memory_write_receipts", "prevent_create_receipt"),
    ] {
        f.storage
            .write_tx(move |tx| {
                tx.execute_batch(&format!(
                    "CREATE TEMP TRIGGER {trigger} BEFORE INSERT ON {table}
                BEGIN SELECT RAISE(ABORT, 'synthetic create failure'); END"
                ))
                .map_err(db)
            })
            .await
            .unwrap();
        assert!(matches!(
            f.storage
                .create_memory(f.agent, create(f.project, "ordinary-key", "sample"))
                .await,
            Err(StorageError::ConstraintViolation(_))
        ));
        assert_eq!(f.counts().await, (0, 0, 0, 0));
        f.storage
            .write_tx(move |tx| {
                tx.execute_batch(&format!("DROP TRIGGER {trigger}"))
                    .map_err(db)
            })
            .await
            .unwrap();
    }
    let receipt = f
        .storage
        .create_memory(f.agent, create(f.project, "ordinary-key", "sample"))
        .await
        .unwrap();
    assert_eq!(receipt.revision, INITIAL_REVISION);
    assert_eq!(f.counts().await, (1, 1, 1, 1));
    assert_eq!(
        f.storage
            .create_memory(f.agent, create(f.project, "ordinary-key", "sample"))
            .await
            .unwrap(),
        receipt
    );
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn create_commit_failure_from_deferred_pointer_constraint_rolls_back() {
    let f = Fixture::new("deferred-create-rollback").await;
    f.storage.write_tx(|tx| tx.execute_batch(
        "CREATE TEMP TRIGGER invalid_fixture_pointer AFTER INSERT ON memory_write_receipts BEGIN
           UPDATE memories SET current_revision = 2 WHERE project_id = NEW.project_id AND memory_id = NEW.memory_id;
         END;"
    ).map_err(db)).await.unwrap();
    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "pointer-check", "sample"))
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    assert_eq!(f.counts().await, (0, 0, 0, 0));
    f.storage
        .write_tx(|tx| {
            tx.execute_batch("DROP TRIGGER invalid_fixture_pointer")
                .map_err(db)
        })
        .await
        .unwrap();
    let confirmed = f
        .storage
        .create_memory(f.agent, create(f.project, "pointer-check", "sample"))
        .await
        .unwrap();
    assert_eq!(confirmed.revision, INITIAL_REVISION);
    assert_eq!(f.counts().await, (1, 1, 1, 1));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn populated_v4_migration_rolls_back_and_then_preserves_history_and_receipts() {
    let dir = IsolatedTempDir::new("memory-v5-upgrade").unwrap();
    let (worker, _) =
        StorageWorker::open(StorageConfig::new(dir.path().join("upgrade.db"))).unwrap();
    let store = worker.handle();
    store
        .migrate(&DAEMON_BOOTSTRAP_MIGRATIONS[..4])
        .await
        .unwrap();
    let admin = store.initialize_admin_principal().await.unwrap();
    let project = store
        .create_project(admin, "legacy".to_owned())
        .await
        .unwrap()
        .project_id;
    let (principal, agent) = store.create_agent(admin).await.unwrap();
    let session = SessionId(Uuid::new_v4());
    store
        .write_tx(move |tx| {
            tx.execute(
                "INSERT INTO identity_project_grants(principal_id, project_id, scope, session_id)
                    VALUES (?1, ?2, 'write', ?3)",
                params![
                    principal.0.to_string(),
                    project.0.to_string(),
                    session.0.to_string()
                ],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
        .unwrap();
    let memory = Uuid::new_v4();
    let legacy_time = crate::migration::now_unix_ms();
    let legacy_expiry = legacy_time + 600_000;
    const LEGACY: &str = "distinct-legacy-v4-content-Z9KMZ sample";
    store.write_tx(move |tx| {
        let project = project.0.to_string();
        let principal = principal.0.to_string();
        let memory = memory.to_string();
        let agent = agent.0.to_string();
        let session = session.0.to_string();
        tx.execute("INSERT INTO memories(project_id, memory_id, kind, current_revision)
            VALUES (?1, ?2, 'working', 1)", params![project, memory]).map_err(db)?;
        tx.execute("INSERT INTO memory_revisions(project_id, memory_id, revision, title, body,
            tags_json, principal_id, agent_id, session_id, source_kind, verification_status, committed_at_ms)
            VALUES (?1, ?2, 1, 'legacy', ?6, '[]', ?3, ?4, ?5, 'agent_report', 'unverified', ?7)",
            params![project, memory, principal, agent, session, LEGACY, legacy_time]).map_err(db)?;
        tx.execute("INSERT INTO memory_audit_events VALUES (?1, ?2, 1, ?3, 'memory_write', ?4)",
            params![project, memory, principal, legacy_time]).map_err(db)?;
        tx.execute("INSERT INTO memory_write_receipts VALUES (?1, ?2, 'memory_write', 'legacy-fixture',
            zeroblob(32), ?3, 1, ?4, ?5)", params![project, principal, memory, legacy_time, legacy_expiry]).map_err(db)?;
        Ok(())
    }).await.unwrap();

    const BROKEN: &[Migration] = &[
        DAEMON_BOOTSTRAP_MIGRATIONS[0],
        DAEMON_BOOTSTRAP_MIGRATIONS[1],
        DAEMON_BOOTSTRAP_MIGRATIONS[2],
        DAEMON_BOOTSTRAP_MIGRATIONS[3],
        Migration {
            version: 5,
            name: "add_memory_safety_state",
            sql: concat!(
                include_str!("../memory_safety_v5.sql"),
                "INSERT INTO nonexistent_fixture VALUES (1);"
            ),
        },
    ];
    assert!(matches!(
        store.migrate(BROKEN).await,
        Err(StorageError::MigrationFailed { version: 5, .. })
    ));
    store
        .read(move |conn| {
            let health = crate::inspect_health(conn)?;
            assert_eq!(health.user_version, 4);
            let count: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE name = 'memory_erasure_tombstones'",
                    [],
                    |r| r.get(0),
                )
                .map_err(db)?;
            assert_eq!(count, 0);
            let count: i64 = conn
                .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
                .map_err(db)?;
            assert_eq!(count, 4);
            Ok(())
        })
        .await
        .unwrap();

    assert_eq!(
        store
            .migrate(&DAEMON_BOOTSTRAP_MIGRATIONS[..5])
            .await
            .unwrap()
            .applied_versions,
        [5]
    );
    const BROKEN_SEARCH: &[Migration] = &[
        DAEMON_BOOTSTRAP_MIGRATIONS[0],
        DAEMON_BOOTSTRAP_MIGRATIONS[1],
        DAEMON_BOOTSTRAP_MIGRATIONS[2],
        DAEMON_BOOTSTRAP_MIGRATIONS[3],
        DAEMON_BOOTSTRAP_MIGRATIONS[4],
        Migration {
            version: 6,
            name: "create_project_memory_search",
            sql: concat!(
                include_str!("../memory_search_v6.sql"),
                "INSERT INTO nonexistent_fixture VALUES (1);",
            ),
        },
    ];
    assert!(matches!(
        store.migrate(BROKEN_SEARCH).await,
        Err(StorageError::MigrationFailed { version: 6, .. })
    ));
    store.read(move |conn| {
        assert_eq!(crate::inspect_health(conn)?.user_version, 5);
        let count: i64 = conn.query_row("SELECT count(*) FROM sqlite_schema WHERE name IN ('memory_search_rows', 'memory_fts')",
            [], |row| row.get(0)).map_err(db)?;
        assert_eq!(count, 0);
        Ok(())
    }).await.unwrap();
    assert_eq!(
        store
            .migrate(&DAEMON_BOOTSTRAP_MIGRATIONS[..6])
            .await
            .unwrap()
            .applied_versions,
        [6]
    );
    store
        .read(move |conn| {
            let health = crate::inspect_health(conn)?;
            assert_eq!(health.user_version, 6);
            let history: (i64, String, i64, i64) = conn
                .query_row(
                    "SELECT m.current_revision, r.body, e.occurred_at_ms, w.expires_at_ms
             FROM memories m JOIN memory_revisions r USING(project_id, memory_id)
             JOIN memory_audit_events e USING(project_id, memory_id, revision)
             JOIN memory_write_receipts w USING(project_id, memory_id, revision)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .map_err(db)?;
            assert_eq!(history, (1, LEGACY.to_owned(), legacy_time, legacy_expiry));
            let backfilled: (i64, i64) = conn.query_row(
                "SELECT count(*), max(revision) FROM memory_fts JOIN memory_search_rows
                 ON memory_fts.rowid = memory_search_rows.index_id WHERE memory_fts MATCH '{title body} : \"sample\"'",
                [], |row| Ok((row.get(0)?, row.get(1)?)),
            ).map_err(db)?;
            assert_eq!(backfilled, (1, 1));
            let floor: i64 = conn
                .query_row("SELECT last_accepted_ms FROM security_clock", [], |r| {
                    r.get(0)
                })
                .map_err(db)?;
            assert_eq!(floor, legacy_time);
            Ok(())
        })
        .await
        .unwrap();

    assert_eq!(
        store
            .migrate(&DAEMON_BOOTSTRAP_MIGRATIONS[..7])
            .await
            .unwrap()
            .applied_versions,
        [7]
    );
    const BROKEN_LIFECYCLE: &[Migration] = &[
        DAEMON_BOOTSTRAP_MIGRATIONS[0],
        DAEMON_BOOTSTRAP_MIGRATIONS[1],
        DAEMON_BOOTSTRAP_MIGRATIONS[2],
        DAEMON_BOOTSTRAP_MIGRATIONS[3],
        DAEMON_BOOTSTRAP_MIGRATIONS[4],
        DAEMON_BOOTSTRAP_MIGRATIONS[5],
        DAEMON_BOOTSTRAP_MIGRATIONS[6],
        Migration {
            version: 8,
            name: "add_memory_lifecycle",
            sql: concat!(
                include_str!("../memory_lifecycle_v8.sql"),
                "INSERT INTO nonexistent_fixture VALUES (1);",
            ),
        },
    ];
    assert!(matches!(
        store.migrate(BROKEN_LIFECYCLE).await,
        Err(StorageError::MigrationFailed { version: 8, .. })
    ));
    store
        .read(move |conn| {
            let health = crate::inspect_health(conn)?;
            assert_eq!(health.user_version, 7);
            assert_eq!(health.foreign_key_violations, 0);
            let bodies: i64 = conn
                .query_row(
                    "SELECT count(*) FROM memory_revisions WHERE body = ?1",
                    [LEGACY],
                    |row| row.get(0),
                )
                .map_err(db)?;
            assert_eq!(bodies, 1);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .migrate(&DAEMON_BOOTSTRAP_MIGRATIONS[..8])
            .await
            .unwrap()
            .applied_versions,
        [8]
    );
    store
        .read(move |conn| {
            let health = crate::inspect_health(conn)?;
            assert_eq!(health.user_version, 8);
            assert_eq!(health.foreign_key_violations, 0);
            let result: (i64, String, i64, i64) = conn
                .query_row(
                    "SELECT m.current_revision, r.lifecycle_status, e.event_id, w.expires_at_ms
             FROM memories m JOIN memory_revisions r USING(project_id, memory_id)
             JOIN memory_audit_events e USING(project_id, memory_id, revision)
             JOIN memory_write_receipts w USING(project_id, memory_id, revision)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .map_err(db)?;
            assert_eq!(result, (1, "active".to_owned(), 1, legacy_expiry));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .migrate(&DAEMON_BOOTSTRAP_MIGRATIONS[..9])
            .await
            .unwrap()
            .applied_versions,
        [9]
    );
    let evidence = store
        .review_memory_evidence(
            admin,
            mnemosyne_protocol::identity::ReviewMemoryEvidence {
                project_id: project,
                memory_id: MemoryId(memory),
                expected_revision: INITIAL_REVISION,
                expected_review_event: None,
                review_id: Uuid::new_v4(),
                verification_status: mnemosyne_protocol::identity::EvidenceVerification::Verified,
                evidence_ref: "opaque:legacy-fixture".to_owned(),
                write_generation: 0,
                confirm: true,
            },
        )
        .await
        .unwrap();
    const BROKEN_AUDIT_SEQUENCE: &[Migration] = &[
        DAEMON_BOOTSTRAP_MIGRATIONS[0],
        DAEMON_BOOTSTRAP_MIGRATIONS[1],
        DAEMON_BOOTSTRAP_MIGRATIONS[2],
        DAEMON_BOOTSTRAP_MIGRATIONS[3],
        DAEMON_BOOTSTRAP_MIGRATIONS[4],
        DAEMON_BOOTSTRAP_MIGRATIONS[5],
        DAEMON_BOOTSTRAP_MIGRATIONS[6],
        DAEMON_BOOTSTRAP_MIGRATIONS[7],
        DAEMON_BOOTSTRAP_MIGRATIONS[8],
        Migration {
            version: 10,
            name: "preserve_audit_event_sequence",
            sql: concat!(
                include_str!("../memory_audit_sequence_v10.sql"),
                "INSERT INTO nonexistent_fixture VALUES (1);"
            ),
        },
    ];
    assert!(matches!(
        store.migrate(BROKEN_AUDIT_SEQUENCE).await,
        Err(StorageError::MigrationFailed { version: 10, .. })
    ));
    assert_eq!(store.health_check().await.unwrap().user_version, 9);
    assert_eq!(
        store
            .memory_evidence_status(project, MemoryId(memory), INITIAL_REVISION)
            .await
            .unwrap(),
        Some(evidence.clone())
    );
    assert_eq!(
        store
            .migrate(DAEMON_BOOTSTRAP_MIGRATIONS)
            .await
            .unwrap()
            .applied_versions,
        [10, 11, 12, 13, 14]
    );
    assert_eq!(
        store
            .memory_evidence_status(project, MemoryId(memory), INITIAL_REVISION)
            .await
            .unwrap(),
        Some(evidence)
    );
    store
        .read(|conn| {
            let health = crate::inspect_health(conn)?;
            assert_eq!(health.user_version, 14);
            assert_eq!(health.foreign_key_violations, 0);
            let preserved: (i64, i64, i64) = conn
                .query_row(
                    "SELECT (SELECT count(*) FROM memory_audit_events),
                (SELECT count(*) FROM memory_evidence_reviews),
                (SELECT count(*) FROM memory_fts WHERE memory_fts MATCH 'sample')",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(db)?;
            assert_eq!(preserved, (2, 1, 1));
            Ok(())
        })
        .await
        .unwrap();
    let checkpoint = store.checkpoint_truncate().await.unwrap();
    assert_eq!(
        (
            checkpoint.busy,
            checkpoint.log_frames,
            checkpoint.checkpointed_frames
        ),
        (0, 0, 0)
    );
    let db_path = store.db_path();
    assert!(
        std::fs::read(db_path)
            .unwrap()
            .windows(LEGACY.len())
            .any(|bytes| bytes == LEGACY.as_bytes())
    );
    let credential = issue(&store, admin, principal, [5; 32]).await;
    let old_author = store
        .authenticate_agent(credential, [5; 32])
        .await
        .unwrap()
        .unwrap();
    let legacy_receipt = MemoryReceipt {
        memory_id: MemoryId(memory),
        revision: INITIAL_REVISION,
        committed_at_ms: legacy_time,
    };
    let removed = store
        .delete_memory(
            old_author,
            change(project, &legacy_receipt, "legacy-soft-delete"),
        )
        .await
        .unwrap();
    let max_old_event: i64 = store
        .read(|conn| {
            conn.query_row("SELECT max(event_id) FROM memory_audit_events", [], |r| {
                r.get(0)
            })
            .map_err(db)
        })
        .await
        .unwrap();
    store
        .purge_deleted_memory(
            admin,
            project,
            legacy_receipt.memory_id,
            removed.revision,
            0,
        )
        .await
        .unwrap();
    let new_event: i64 = store
        .read(|conn| {
            conn.query_row(
                "SELECT event_id FROM memory_audit_events WHERE operation = 'memory_purge'",
                [],
                |r| r.get(0),
            )
            .map_err(db)
        })
        .await
        .unwrap();
    assert!(new_event > max_old_event);
    assert!(
        store
            .memory_evidence_status(project, legacy_receipt.memory_id, INITIAL_REVISION)
            .await
            .unwrap()
            .is_none()
    );
    let checkpoint = store.checkpoint_truncate().await.unwrap();
    assert_eq!(
        (
            checkpoint.busy,
            checkpoint.log_frames,
            checkpoint.checkpointed_frames
        ),
        (0, 0, 0)
    );
    assert!(
        !std::fs::read(db_path)
            .unwrap()
            .windows(LEGACY.len())
            .any(|bytes| bytes == LEGACY.as_bytes())
    );
    worker.shutdown().await.unwrap();
}

fn search_for(
    project_id: ProjectId,
    query: &str,
    cursor: Option<String>,
) -> mnemosyne_protocol::memory::SearchMemory {
    mnemosyne_protocol::memory::SearchMemory {
        project_id,
        query: query.to_owned(),
        cursor,
        limit: Some(1),
    }
}

#[tokio::test]
async fn search_filters_project_candidates_and_scopes_cursor_before_rank_and_limit() {
    let f = Fixture::new("search-project-scope").await;
    let first = f
        .storage
        .create_memory(
            f.agent,
            create(f.project, "a-first", "合成索引 中文档 !% rust::main"),
        )
        .await
        .unwrap();
    let second = f
        .storage
        .create_memory(f.agent, create(f.project, "a-second", "另一个 中文档 !%"))
        .await
        .unwrap();
    let b = f
        .storage
        .create_project(f.admin, "B".to_owned())
        .await
        .unwrap()
        .project_id;
    let (bp, _) = f.storage.create_agent(f.admin).await.unwrap();
    f.storage
        .set_project_grant(f.admin, bp, b, Some(Scope::Write))
        .await
        .unwrap();
    let bc = issue(&f.storage, f.admin, bp, [8; 32]).await;
    let ba = f
        .storage
        .authenticate_agent(bc, [8; 32])
        .await
        .unwrap()
        .unwrap();
    for i in 0..18 {
        f.storage
            .create_memory(
                ba,
                create(
                    b,
                    &format!("decoy-{i}"),
                    "中文档 中文档 中文档 中文档 !% !%",
                ),
            )
            .await
            .unwrap();
    }
    for phrase in ["中文档", "!%", "中文档 !%"] {
        let page = f
            .storage
            .search_memories(f.agent, search_for(f.project, phrase, None))
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].source.source_kind, "agent_report");
        let cursor = page.next_cursor.clone().unwrap();
        let next = f
            .storage
            .search_memories(f.agent, search_for(f.project, phrase, Some(cursor.clone())))
            .await
            .unwrap();
        let mut ids = vec![page.items[0].memory_id.0, next.items[0].memory_id.0];
        ids.sort();
        let mut expected = vec![first.memory_id.0, second.memory_id.0];
        expected.sort();
        assert_eq!(ids, expected);
        assert!(next.next_cursor.is_none());
        assert!(matches!(
            f.storage
                .search_memories(f.agent, search_for(f.project, "合成索引", Some(cursor)))
                .await,
            Err(StorageError::InvalidArgument(_))
        ));
    }
    for project in [b, ProjectId(Uuid::new_v4())] {
        assert_eq!(
            f.storage
                .search_memories(f.agent, search_for(project, "中文档", None))
                .await
                .unwrap_err(),
            StorageError::Forbidden
        );
    }
    f.storage
        .set_project_grant(f.admin, f.principal, b, Some(Scope::Read))
        .await
        .unwrap();
    let cursor = f
        .storage
        .search_memories(f.agent, search_for(f.project, "中文档", None))
        .await
        .unwrap()
        .next_cursor
        .unwrap();
    assert!(matches!(
        f.storage
            .search_memories(f.agent, search_for(b, "中文档", Some(cursor)))
            .await,
        Err(StorageError::InvalidArgument(_))
    ));
    for term in ["_%", "rust::main", "中文", "\""] {
        let page = f
            .storage
            .search_memories(f.agent, search_for(f.project, term, None))
            .await
            .unwrap();
        assert_eq!(
            page.items.len(),
            usize::from(matches!(term, "rust::main" | "中文"))
        );
    }
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn current_search_index_and_memory_state_commit_or_rollback_together() {
    let f = Fixture::new("search-rollback").await;
    let initial = f
        .storage
        .create_memory(
            f.agent,
            create(f.project, "initial-index", "previous-token"),
        )
        .await
        .unwrap();
    f.storage
        .write_tx(|tx| {
            tx.execute_batch(
                "CREATE TEMP TRIGGER refuse_index_update BEFORE UPDATE ON memory_search_rows
            BEGIN SELECT RAISE(ABORT, 'synthetic index failure'); END;",
            )
            .map_err(db)
        })
        .await
        .unwrap();
    assert!(matches!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    initial.memory_id,
                    initial.revision,
                    "index-update",
                    "updated-token"
                )
            )
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    assert_eq!(f.counts().await, (1, 1, 1, 1));
    let old = f
        .storage
        .search_memories(f.agent, search_for(f.project, "previous-token", None))
        .await
        .unwrap();
    assert_eq!(old.items[0].source.revision, initial.revision);
    assert!(
        f.storage
            .search_memories(f.agent, search_for(f.project, "updated-token", None))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    f.storage
        .write_tx(|tx| {
            tx.execute_batch("DROP TRIGGER refuse_index_update")
                .map_err(db)
        })
        .await
        .unwrap();
    let updated = f
        .storage
        .update_memory(
            f.agent,
            edit(
                f.project,
                initial.memory_id,
                initial.revision,
                "index-update",
                "updated-token",
            ),
        )
        .await
        .unwrap();
    assert_eq!(f.counts().await, (1, 2, 2, 2));
    let fresh = f
        .storage
        .search_memories(f.agent, search_for(f.project, "updated-token", None))
        .await
        .unwrap();
    assert_eq!(fresh.items[0].source.revision, updated.revision);
    assert!(
        f.storage
            .search_memories(f.agent, search_for(f.project, "previous-token", None))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let counts = f
        .storage
        .read(|conn| {
            conn.query_row(
                "SELECT (SELECT count(*) FROM memories WHERE status = 'active'),
                (SELECT count(*) FROM memory_search_rows),
                (SELECT count(*) FROM memory_fts),
                (SELECT secure_delete FROM pragma_secure_delete)",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(counts, (1, 1, 1, 1));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn production_search_accepts_literal_terms_in_six_synthetic_corpora() {
    let f = Fixture::new("search-six-corpora").await;
    for (i, (body, query)) in [
        (
            "Architecture decisions keep the worker small",
            "Architecture",
        ),
        ("中文测试：查阅存储线程", "存储线程"),
        ("fn allocate_buffer(input: &[u8])", "allocate_buffer"),
        ("src/components/path-handling.rs", "components/path"),
        ("项目缓存 uses transactions", "缓存 transactions"),
        ("one literal !_ marker and \"quoted\" text", "!_ \"quoted\""),
    ]
    .into_iter()
    .enumerate()
    {
        let expected = f
            .storage
            .create_memory(f.agent, create(f.project, &format!("corpus-{i}"), body))
            .await
            .unwrap();
        let page = f
            .storage
            .search_memories(f.agent, search_for(f.project, query, None))
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].memory_id, expected.memory_id);
    }
    for invalid_query in ["", "  ", "one two three four five six seven eight nine"] {
        assert!(matches!(
            f.storage
                .search_memories(f.agent, search_for(f.project, invalid_query, None))
                .await,
            Err(StorageError::InvalidArgument(_))
        ));
    }
    let long = "字".repeat(43);
    assert!(matches!(
        f.storage
            .search_memories(f.agent, search_for(f.project, &long, None))
            .await,
        Err(StorageError::InvalidArgument(_))
    ));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn reviewed_clock_recovery_preserves_invariants_after_months_and_lost_reply() {
    let clock = TestClock::new();
    let start = clock.wall();
    let f = Fixture::new_with_clock("audited-clock-recovery", clock).await;
    assert!(matches!(
        f.storage.clock_recovery_preview().await,
        Err(StorageError::Conflict(_))
    ));
    let original = f
        .storage
        .create_memory(f.agent, create(f.project, "old-key", "sample"))
        .await
        .unwrap();
    let mut explicit_initial = create(f.project, "old-key", "sample");
    explicit_initial.write_generation = Some(0);
    assert_eq!(
        f.storage
            .create_memory(f.agent, explicit_initial)
            .await
            .unwrap(),
        original
    );
    let revoked = issue(&f.storage, f.admin, f.principal, [2; 32]).await;
    f.storage
        .revoke_agent_credential(f.admin, revoked)
        .await
        .unwrap();
    let project = f.project;
    let principal = f.principal;
    f.storage
        .write_at_security_time(
            MEMORY_OPTIONS,
            move |tx, now| {
                let project = project.0.to_string();
                let principal = principal.0.to_string();
                let tag = crate::replay_guard::fingerprint(
                    tx,
                    &project,
                    &principal,
                    "memory_write",
                    "prior-purge",
                )?;
                tx.execute(
                    "INSERT INTO memory_replay_blocks VALUES (?1, ?2, 'memory_write', ?3, ?4)",
                    params![project, principal, tag.as_slice(), now + RECEIPT_TTL_MS],
                )
                .map_err(db)?;
                Ok(())
            },
            None,
        )
        .await
        .unwrap();
    f.worker.shutdown().await.unwrap();

    let late = start + Duration::from_secs(90 * 24 * 3600);
    let resumed = TestClock::new();
    resumed.at(late, Duration::ZERO);
    let (worker, _) = StorageWorker::open_with_clock(f.config, (), resumed.clone()).unwrap();
    let store = worker.handle();
    assert!(matches!(
        store.authenticate_agent(f.credential, [9; 32]).await,
        Err(StorageError::ClockUnavailable)
    ));
    let plan = store.clock_recovery_preview().await.unwrap();
    assert_ne!(plan.previous_floor_utc, plan.proposed_utc);
    resumed.at(late + Duration::from_secs(3600), Duration::from_secs(1));
    assert!(matches!(
        store
            .confirm_clock_recovery(f.admin, Uuid::new_v4(), plan.clone())
            .await,
        Err(StorageError::Conflict(_))
    ));
    resumed.at(late + Duration::from_secs(1), Duration::from_secs(1));
    store
        .write_tx(|tx| {
            tx.execute_batch(
                "CREATE TEMP TRIGGER prevent_clock_audit BEFORE INSERT ON clock_recovery_events
         BEGIN SELECT RAISE(ABORT, 'synthetic recovery transaction failure'); END;",
            )
            .map_err(db)
        })
        .await
        .unwrap();
    assert!(matches!(
        store
            .confirm_clock_recovery(f.admin, Uuid::new_v4(), plan.clone())
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    assert_eq!(store.clock_recovery_status(None).await.unwrap(), (0, None));
    assert_eq!(erasure_fixture_counts(&store).await, (0, 1));
    let (receipt_count, revoked_count): (i64, i64) = store.read(|conn| conn.query_row(
        "SELECT (SELECT count(*) FROM memory_write_receipts), (SELECT count(*) FROM identity_agent_credentials WHERE revoked_at_ms IS NOT NULL)",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(db)).await.unwrap();
    assert_eq!((receipt_count, revoked_count), (1, 1));
    store
        .write_tx(|tx| {
            tx.execute_batch("DROP TRIGGER prevent_clock_audit")
                .map_err(db)
        })
        .await
        .unwrap();

    let recovery_id = Uuid::new_v4();
    let (entered, committed) = oneshot::channel();
    let (release, paused) = std::sync::mpsc::channel();
    let other = store.clone();
    let mut confirmation =
        Box::pin(
            other.confirm_clock_with_observer(f.admin, recovery_id, plan, move || {
                entered.send(()).unwrap();
                paused.recv_timeout(Duration::from_secs(2)).unwrap();
            }),
        );
    tokio::select! {
        result = &mut confirmation => panic!("received reply before recovery COMMIT barrier: {result:?}"),
        notice = committed => notice.unwrap(),
    }
    drop(confirmation);
    release.send(()).unwrap();
    let (generation, event) = store
        .clock_recovery_status(Some(recovery_id))
        .await
        .unwrap();
    let event = event.unwrap();
    assert_eq!((generation, event.write_generation), (1, 1));
    assert_eq!(
        (
            event.revoked_agents,
            event.quarantined_receipts,
            event.extended_blocks
        ),
        (1, 1, 1)
    );
    assert!(event.accepted_wall_ms > event.previous_floor_ms);
    resumed.at(late + Duration::from_secs(61), Duration::from_secs(1));
    assert!(matches!(
        store.authenticate_agent(f.credential, [9; 32]).await,
        Err(StorageError::ClockUnavailable)
    ));
    resumed.at(late + Duration::from_secs(1), Duration::from_secs(1));

    assert!(
        store
            .authenticate_agent(f.credential, [9; 32])
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .authenticate_agent(revoked, [2; 32])
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.clock_recovery_preview().await,
        Err(StorageError::Conflict(_))
    ));
    let fresh = issue(&store, f.admin, f.principal, [7; 32]).await;
    let auth = store
        .authenticate_agent(fresh, [7; 32])
        .await
        .unwrap()
        .unwrap();
    let crate::identity::ProjectAccess::Granted(project_info) = store
        .authorized_project(auth, f.project, Scope::Write)
        .await
        .unwrap()
    else {
        panic!("fresh credential should retain the existing grant")
    };
    assert_eq!(project_info.write_generation, 1);
    let mut old_epoch = create(f.project, "unrelated-old-epoch", "sample");
    old_epoch.write_generation = Some(0);
    assert!(matches!(
        store.create_memory(auth, old_epoch).await,
        Err(StorageError::Conflict(_))
    ));
    let mut update = edit(
        f.project,
        original.memory_id,
        original.revision,
        "prepared-before-recovery",
        "valid patch",
    );
    update.write_generation = Some(0);
    assert!(matches!(
        store.update_memory(auth, update).await,
        Err(StorageError::Conflict(_))
    ));
    for key in ["old-key", "prior-purge"] {
        let mut old = create(f.project, key, "sample");
        assert!(matches!(
            store
                .create_memory(auth, create(f.project, key, "sample"))
                .await,
            Err(StorageError::Conflict(_))
        ));
        old.write_generation = Some(generation);
        assert!(matches!(
            store.create_memory(auth, old).await,
            Err(StorageError::Conflict(_))
        ));
    }
    let mut new = create(f.project, "new-key", "sample");
    new.write_generation = Some(generation);
    let committed = store.create_memory(auth, new).await.unwrap();
    assert_ne!(committed.memory_id, original.memory_id);
    worker.shutdown().await.unwrap();
}

fn change(project_id: ProjectId, saved: &MemoryReceipt, key: &str) -> ChangeMemoryState {
    ChangeMemoryState {
        project_id,
        memory_id: saved.memory_id,
        expected_revision: saved.revision,
        idempotency_key: key.to_owned(),
        write_generation: None,
        reason: "synthetic state decision".to_owned(),
    }
}

#[tokio::test]
async fn lifecycle_scope_cas_and_receipts_respect_current_state() {
    let f = Fixture::new("lifecycle-state").await;
    let initial = f
        .storage
        .create_memory(
            f.agent,
            create(f.project, "original", "lifecycle synthetic state"),
        )
        .await
        .unwrap();
    let archive = f
        .storage
        .archive_memory(f.agent, change(f.project, &initial, "archive"))
        .await
        .unwrap();
    assert_eq!(archive.revision.get(), 2);
    assert_eq!(
        f.storage
            .archive_memory(f.agent, change(f.project, &initial, "archive"))
            .await
            .unwrap(),
        archive
    );
    assert!(
        f.storage
            .search_memories(f.agent, search_for(f.project, "lifecycle", None))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let archive_read = f
        .storage
        .get_memory(
            f.agent,
            GetMemory {
                project_id: f.project,
                memory_id: initial.memory_id,
                revision: Some(initial.revision),
            },
        )
        .await
        .unwrap();
    assert_eq!(archive_read.status, "archived");
    assert_eq!(archive_read.source.revision, initial.revision);
    assert!(matches!(
        f.storage
            .create_memory(
                f.agent,
                create(f.project, "original", "lifecycle synthetic state")
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    archive.memory_id,
                    archive.revision,
                    "edit-archived",
                    "changed"
                )
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    let read_only = f
        .storage
        .set_project_grant(f.admin, f.principal, f.project, Some(Scope::Read))
        .await
        .unwrap();
    assert!(read_only.is_some());
    assert_eq!(
        f.storage
            .reactivate_memory(f.agent, change(f.project, &archive, "reactivate"))
            .await
            .unwrap_err(),
        StorageError::Forbidden
    );
    f.storage
        .set_project_grant(f.admin, f.principal, f.project, Some(Scope::Write))
        .await
        .unwrap();
    let active = f
        .storage
        .reactivate_memory(f.agent, change(f.project, &archive, "reactivate"))
        .await
        .unwrap();
    assert_eq!(active.revision.get(), 3);
    assert_eq!(
        f.storage
            .search_memories(f.agent, search_for(f.project, "lifecycle", None))
            .await
            .unwrap()
            .items[0]
            .source
            .revision,
        active.revision
    );
    assert!(
        matches!(f.storage.delete_memory(f.agent, change(f.project, &archive, "wrong-cas"))
        .await, Err(StorageError::RevisionConflict { current_revision }) if current_revision == active.revision)
    );
    let deleted = f
        .storage
        .delete_memory(f.agent, change(f.project, &active, "delete"))
        .await
        .unwrap();
    assert_eq!(deleted.revision.get(), 4);
    assert_eq!(
        f.storage
            .delete_memory(f.agent, change(f.project, &active, "delete"))
            .await
            .unwrap(),
        deleted
    );
    let historical = f
        .storage
        .get_memory(
            f.agent,
            GetMemory {
                project_id: f.project,
                memory_id: initial.memory_id,
                revision: Some(initial.revision),
            },
        )
        .await;
    assert_eq!(historical.unwrap_err(), StorageError::NotFound);
    assert_eq!(
        f.storage
            .list_revisions(
                f.agent,
                ListRevisions {
                    project_id: f.project,
                    memory_id: initial.memory_id,
                    before_revision: None,
                    limit: None
                }
            )
            .await
            .unwrap_err(),
        StorageError::NotFound
    );
    assert!(
        f.storage
            .search_memories(f.agent, search_for(f.project, "lifecycle", None))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        f.storage
            .list_memories(
                f.agent,
                ListMemories {
                    project_id: f.project,
                    after_memory_id: None,
                    limit: None
                }
            )
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(matches!(
        f.storage
            .reactivate_memory(f.agent, change(f.project, &archive, "reactivate"))
            .await,
        Err(StorageError::Conflict(_))
    ));
    let states: Vec<String> = f
        .storage
        .read(|conn| {
            let mut sql = conn
                .prepare("SELECT lifecycle_status FROM memory_revisions ORDER BY revision")
                .map_err(db)?;
            sql.query_map([], |row| row.get(0))
                .map_err(db)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(states, ["active", "archived", "active", "deleted"]);
    assert_eq!(f.counts().await, (1, 4, 4, 4));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn post_index_audit_failure_recovers_old_fts_terms_and_active_pointer() {
    let f = Fixture::new("search-post-refresh-rollback").await;
    let first = f
        .storage
        .create_memory(f.agent, create(f.project, "old", "rollback-visible-marker"))
        .await
        .unwrap();
    f.storage
        .write_tx(|tx| {
            tx.execute_batch(
                "CREATE TEMP TRIGGER refuse_post_index_audit BEFORE INSERT ON memory_audit_events
         BEGIN SELECT RAISE(ABORT, 'synthetic audit failure after index mutation'); END;",
            )
            .map_err(db)
        })
        .await
        .unwrap();
    assert!(matches!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    first.memory_id,
                    first.revision,
                    "new",
                    "rollback-never-visible"
                )
            )
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    assert!(matches!(
        f.storage
            .archive_memory(f.agent, change(f.project, &first, "archive"))
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    assert_eq!(f.counts().await, (1, 1, 1, 1));
    assert_eq!(
        f.storage
            .search_memories(
                f.agent,
                search_for(f.project, "rollback-visible-marker", None)
            )
            .await
            .unwrap()
            .items[0]
            .source
            .revision,
        first.revision
    );
    assert!(
        f.storage
            .search_memories(
                f.agent,
                search_for(f.project, "rollback-never-visible", None)
            )
            .await
            .unwrap()
            .items
            .is_empty()
    );
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn synthetic_purge_clears_scoped_revisions_index_and_file_bytes_without_losing_guard() {
    let clock = TestClock::new();
    let start = clock.wall();
    let f = Fixture::new_with_clock("authenticated-purge-proof", clock.clone()).await;
    const OLD: &str = "zqvUniqueBodyMarkerV8A5NTT84";
    const NEW: &str = "zqxSecondBodyMarkerV8B2GQ58";
    let initial = f
        .storage
        .create_memory(f.agent, create(f.project, "purge-original", OLD))
        .await
        .unwrap();
    let updated = f
        .storage
        .update_memory(
            f.agent,
            edit(
                f.project,
                initial.memory_id,
                initial.revision,
                "purge-edited",
                NEW,
            ),
        )
        .await
        .unwrap();
    let vocab_count = |conn: &Connection| {
        conn.query_row(
            "SELECT count(*) FROM temp.purge_test_vocab WHERE term IN ('zqv', 'zqx')",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(db)
    };
    f.storage.read(move |conn| {
        conn.execute_batch("CREATE VIRTUAL TABLE temp.purge_test_vocab USING fts5vocab(main, memory_fts, 'row')")
            .map_err(db)?;
        assert_eq!(vocab_count(conn)?, 1);
        Ok(())
    }).await.unwrap();
    let pre = f.storage.checkpoint_truncate().await.unwrap();
    assert_eq!(
        (pre.busy, pre.log_frames, pre.checkpointed_frames),
        (0, 0, 0)
    );
    let db_file = f.storage.db_path();
    let initial_bytes = std::fs::read(db_file).unwrap();
    assert!(
        initial_bytes
            .windows(OLD.len())
            .any(|w| w == OLD.as_bytes())
    );
    assert!(
        initial_bytes
            .windows(NEW.len())
            .any(|w| w == NEW.as_bytes())
    );

    assert!(matches!(
        f.storage
            .purge_deleted_memory(f.admin, f.project, initial.memory_id, updated.revision, 0)
            .await,
        Err(StorageError::Conflict(_))
    ));
    let deleted = f
        .storage
        .delete_memory(f.agent, change(f.project, &updated, "purge-deleted"))
        .await
        .unwrap();
    assert!(
        matches!(f.storage.purge_deleted_memory(f.admin, f.project, initial.memory_id, updated.revision, 0)
        .await, Err(StorageError::RevisionConflict { current_revision }) if current_revision == deleted.revision)
    );

    // Fail the final audit/tombstone insert after all preceding changes; no partial clear is committed.
    f.storage
        .write_tx(|tx| {
            tx.execute_batch(
        "CREATE TEMP TRIGGER refuse_last_purge_step BEFORE INSERT ON memory_erasure_tombstones
         BEGIN SELECT RAISE(ABORT, 'synthetic Purge bookkeeping failure'); END;"
    ).map_err(db)
        })
        .await
        .unwrap();
    assert!(matches!(
        f.storage
            .purge_deleted_memory(f.admin, f.project, initial.memory_id, deleted.revision, 0)
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    assert_eq!(f.counts().await, (1, 3, 3, 3));
    assert_eq!(erasure_fixture_counts(&f.storage).await, (0, 0));
    f.storage
        .write_tx(|tx| {
            tx.execute_batch("DROP TRIGGER refuse_last_purge_step")
                .map_err(db)
        })
        .await
        .unwrap();

    let tombstone = f
        .storage
        .purge_deleted_memory(f.admin, f.project, initial.memory_id, deleted.revision, 0)
        .await
        .unwrap();
    assert_eq!(tombstone.actor_id, f.admin);
    assert_eq!(
        f.storage
            .memory_purge_status(f.project, initial.memory_id)
            .await
            .unwrap(),
        Some(tombstone)
    );
    assert_eq!(f.counts().await, (0, 0, 1, 0));
    assert_eq!(erasure_fixture_counts(&f.storage).await, (1, 3));
    assert_eq!(f.storage.read(vocab_count).await.unwrap(), 0);
    let checkpoint = f.storage.checkpoint_truncate().await.unwrap();
    assert_eq!(
        (
            checkpoint.busy,
            checkpoint.log_frames,
            checkpoint.checkpointed_frames
        ),
        (0, 0, 0)
    );
    let clean = std::fs::read(db_file).unwrap();
    for secret in [OLD, NEW] {
        assert!(!clean.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }
    let mut wal_file = db_file.as_os_str().to_os_string();
    wal_file.push("-wal");
    match std::fs::metadata(wal_file) {
        Ok(meta) => assert_eq!(meta.len(), 0),
        Err(err) => assert_eq!(err.kind(), std::io::ErrorKind::NotFound),
    }

    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "purge-original", OLD))
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    initial.memory_id,
                    initial.revision,
                    "purge-edited",
                    NEW
                )
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        f.storage
            .delete_memory(f.agent, change(f.project, &updated, "purge-deleted"))
            .await,
        Err(StorageError::Conflict(_))
    ));
    let separate = f
        .storage
        .create_memory(f.agent, create(f.project, "fresh-explicit", OLD))
        .await
        .unwrap();
    assert_ne!(separate.memory_id, initial.memory_id);
    let after = Duration::from_secs(25 * 3600);
    clock.at(start + after, after);
    let fresh_credential = issue(&f.storage, f.admin, f.principal, [7; 32]).await;
    let fresh = f
        .storage
        .authenticate_agent(fresh_credential, [7; 32])
        .await
        .unwrap()
        .unwrap();
    let reused = f
        .storage
        .create_memory(fresh, create(f.project, "purge-original", OLD))
        .await
        .unwrap();
    assert_ne!(reused.memory_id, initial.memory_id);
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn clock_recovery_streams_more_than_4096_ordinary_committed_receipts() {
    let clock = TestClock::new();
    let start = clock.wall();
    let f = Fixture::new_with_clock("large-ordinary-clock-recovery", clock).await;
    let mut pointer = f
        .storage
        .create_memory(f.agent, create(f.project, "root-key", "first"))
        .await
        .unwrap();
    for i in 1..4100 {
        pointer = f
            .storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    pointer.memory_id,
                    pointer.revision,
                    &format!("edit-{i}"),
                    &format!("content-{i}"),
                ),
            )
            .await
            .unwrap();
    }
    assert_eq!(f.counts().await, (1, 4100, 4100, 4100));
    f.worker.shutdown().await.unwrap();
    let resumed = TestClock::new();
    resumed.at(start + Duration::from_secs(90 * 24 * 3600), Duration::ZERO);
    let (worker, _) = StorageWorker::open_with_clock(f.config, (), resumed).unwrap();
    let store = worker.handle();
    let candidate = store.clock_recovery_preview().await.unwrap();
    assert_eq!(candidate.retained_receipts, 4100);
    let event = store
        .confirm_clock_recovery(f.admin, Uuid::new_v4(), candidate)
        .await
        .unwrap();
    assert_eq!(event.quarantined_receipts, 4100);
    assert_eq!(erasure_fixture_counts(&store).await, (0, 4100));
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn manual_checkpoint_keeps_only_scoped_version_references_and_follows_lifecycle() {
    use mnemosyne_protocol::memory::{CheckpointReference, WriteCheckpoint};
    let f = Fixture::new("manual-checkpoint").await;
    let target = f
        .storage
        .create_memory(
            f.agent,
            create(f.project, "source", "UniqueReferencedBodyV9A8"),
        )
        .await
        .unwrap();
    let other = f
        .storage
        .create_project(f.admin, "B".to_owned())
        .await
        .unwrap()
        .project_id;
    f.storage
        .set_project_grant(f.admin, f.principal, other, Some(Scope::Write))
        .await
        .unwrap();
    let foreign = f
        .storage
        .create_memory(f.agent, create(other, "source", "other project"))
        .await
        .unwrap();
    let request = |memory: &MemoryReceipt| WriteCheckpoint {
        project_id: f.project,
        idempotency_key: "handoff-one".to_owned(),
        write_generation: None,
        title: "Manual handoff".to_owned(),
        completed: vec!["synthetic checks passed".to_owned()],
        remaining: vec!["next person to review".to_owned()],
        blockers: Vec::new(),
        evidence_ref: Some("opaque:not-opened".to_owned()),
        git_sha: Some("a".repeat(40)),
        references: vec![CheckpointReference {
            memory_id: memory.memory_id,
            revision: memory.revision,
        }],
    };
    assert_eq!(
        f.storage
            .write_checkpoint(f.agent, request(&foreign))
            .await
            .unwrap_err(),
        StorageError::NotFound
    );
    assert_eq!(f.counts().await, (2, 2, 2, 2));
    let handoff = f
        .storage
        .write_checkpoint(f.agent, request(&target))
        .await
        .unwrap();
    assert_eq!(
        f.storage
            .write_checkpoint(f.agent, request(&target))
            .await
            .unwrap(),
        handoff
    );
    assert!(
        f.storage
            .authorized_checkpoint_context(f.agent, other)
            .await
            .unwrap()
            .1
            .is_none()
    );
    let found = f
        .storage
        .authorized_checkpoint_context(f.agent, f.project)
        .await
        .unwrap()
        .1
        .unwrap();
    assert_eq!(found.memory_id, handoff.memory_id);
    assert_eq!(found.references[0].memory_id, target.memory_id);
    let checkpoint_record = f
        .storage
        .get_memory(
            f.agent,
            GetMemory {
                project_id: f.project,
                memory_id: handoff.memory_id,
                revision: None,
            },
        )
        .await
        .unwrap();
    assert!(
        !checkpoint_record
            .content
            .body
            .contains("UniqueReferencedBodyV9A8")
    );
    assert!(
        checkpoint_record
            .content
            .body
            .contains("synthetic checks passed")
    );
    assert!(matches!(
        f.storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    handoff.memory_id,
                    handoff.revision,
                    "unsafe-edit",
                    "not allowed"
                )
            )
            .await,
        Err(StorageError::Conflict(_))
    ));

    let target_deleted = f
        .storage
        .delete_memory(f.agent, change(f.project, &target, "source-deleted"))
        .await
        .unwrap();
    let retained_edges: i64 = f
        .storage
        .read(|conn| {
            conn.query_row("SELECT count(*) FROM memory_checkpoint_refs", [], |r| {
                r.get(0)
            })
            .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(retained_edges, 1);
    assert!(
        f.storage
            .authorized_checkpoint_context(f.agent, f.project)
            .await
            .unwrap()
            .1
            .unwrap()
            .references
            .is_empty()
    );
    f.storage
        .purge_deleted_memory(
            f.admin,
            f.project,
            target.memory_id,
            target_deleted.revision,
            0,
        )
        .await
        .unwrap();
    let retained_edges: i64 = f
        .storage
        .read(|conn| {
            conn.query_row("SELECT count(*) FROM memory_checkpoint_refs", [], |r| {
                r.get(0)
            })
            .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(retained_edges, 0);
    assert_eq!(
        f.storage
            .authorized_checkpoint_context(f.agent, f.project)
            .await
            .unwrap()
            .1
            .unwrap()
            .memory_id,
        handoff.memory_id
    );
    let deleted_handoff = f
        .storage
        .delete_memory(f.agent, change(f.project, &handoff, "checkpoint-deleted"))
        .await
        .unwrap();
    f.storage
        .purge_deleted_memory(
            f.admin,
            f.project,
            handoff.memory_id,
            deleted_handoff.revision,
            0,
        )
        .await
        .unwrap();
    assert!(
        f.storage
            .authorized_checkpoint_context(f.agent, f.project)
            .await
            .unwrap()
            .1
            .is_none()
    );
    assert!(matches!(
        f.storage.write_checkpoint(f.agent, request(&target)).await,
        Err(StorageError::Conflict(_))
    ));
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_evidence_review_changes_projection_not_origin_and_purge_clears_reviews() {
    use mnemosyne_protocol::identity::{EvidenceVerification as State, ReviewMemoryEvidence};
    let f = Fixture::new("manual-evidence").await;
    let target = f
        .storage
        .create_memory(f.agent, create(f.project, "body-one", "verified synthetic"))
        .await
        .unwrap();
    let get = |revision| GetMemory {
        project_id: f.project,
        memory_id: target.memory_id,
        revision,
    };
    let original = f.storage.get_memory(f.agent, get(None)).await.unwrap();
    assert_eq!(original.source.verification_status, "unverified");
    let first = Uuid::new_v4();
    const OPAQUE: &str = "file:///this-is-a-synthetic-opaque-reference-not-a-file";
    let check = |review_id, state, previous, confirm| ReviewMemoryEvidence {
        project_id: f.project,
        memory_id: target.memory_id,
        expected_revision: target.revision,
        expected_review_event: previous,
        review_id,
        verification_status: state,
        evidence_ref: OPAQUE.to_owned(),
        write_generation: 0,
        confirm,
    };
    assert!(matches!(
        f.storage
            .review_memory_evidence(f.admin, check(first, State::Verified, None, false))
            .await,
        Err(StorageError::InvalidArgument(_))
    ));
    assert!(matches!(
        f.storage
            .review_memory_evidence(f.principal, check(first, State::Verified, None, true))
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    assert_eq!(f.counts().await, (1, 1, 1, 1));

    let first_review = f
        .storage
        .review_memory_evidence(f.admin, check(first, State::Verified, None, true))
        .await
        .unwrap();
    assert_eq!(
        f.storage
            .review_memory_evidence(f.admin, check(first, State::Verified, None, true))
            .await
            .unwrap(),
        first_review
    );
    assert_eq!(f.counts().await, (1, 1, 2, 1));
    let verified = f.storage.get_memory(f.agent, get(None)).await.unwrap();
    assert_eq!(verified.source.source_kind, "agent_report");
    assert_eq!(verified.source.verification_status, "verified");
    let raw: String = f
        .storage
        .read(|conn| {
            conn.query_row(
                "SELECT verification_status FROM memory_revisions",
                [],
                |r| r.get(0),
            )
            .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(raw, "unverified");
    assert!(matches!(
        f.storage
            .review_memory_evidence(f.admin, check(Uuid::new_v4(), State::Stale, None, true))
            .await,
        Err(StorageError::Conflict(_))
    ));
    let second = f
        .storage
        .review_memory_evidence(
            f.admin,
            check(
                Uuid::new_v4(),
                State::Stale,
                Some(first_review.event_id),
                true,
            ),
        )
        .await
        .unwrap();
    assert!(second.event_id > first_review.event_id);
    assert_eq!(
        f.storage
            .memory_evidence_status(f.project, target.memory_id, target.revision)
            .await
            .unwrap(),
        Some(second)
    );
    let updated = f
        .storage
        .update_memory(
            f.agent,
            edit(
                f.project,
                target.memory_id,
                target.revision,
                "new-version",
                "new synthetic",
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        f.storage
            .get_memory(f.agent, get(None))
            .await
            .unwrap()
            .source
            .verification_status,
        "unverified"
    );
    assert_eq!(
        f.storage
            .get_memory(f.agent, get(Some(target.revision)))
            .await
            .unwrap()
            .source
            .verification_status,
        "stale"
    );
    let deleted = f
        .storage
        .delete_memory(f.agent, change(f.project, &updated, "erase-evidence"))
        .await
        .unwrap();
    f.storage
        .purge_deleted_memory(f.admin, f.project, target.memory_id, deleted.revision, 0)
        .await
        .unwrap();
    assert!(
        f.storage
            .memory_evidence_status(f.project, target.memory_id, target.revision)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(f.counts().await, (0, 0, 1, 0));
    let evidence_rows: i64 = f
        .storage
        .read(|conn| {
            conn.query_row("SELECT count(*) FROM memory_evidence_reviews", [], |r| {
                r.get(0)
            })
            .map_err(db)
        })
        .await
        .unwrap();
    assert_eq!(evidence_rows, 0);
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn synthetic_purge_streams_a_large_target_history_and_reserves_each_writers_keys() {
    let clock = TestClock::new();
    let f = Fixture::new_with_clock("large-target-purge", clock).await;
    let first = f
        .storage
        .create_memory(f.agent, create(f.project, "large-first", "initial"))
        .await
        .unwrap();
    let mut head = first.revision;
    for i in 1..4100 {
        let next = f
            .storage
            .update_memory(
                f.agent,
                edit(
                    f.project,
                    first.memory_id,
                    head,
                    &format!("large-{i}"),
                    &format!("sample {i}"),
                ),
            )
            .await
            .unwrap();
        head = next.revision;
    }
    let (other, _) = f.storage.create_agent(f.admin).await.unwrap();
    f.storage
        .set_project_grant(f.admin, other, f.project, Some(Scope::Write))
        .await
        .unwrap();
    let selector = issue(&f.storage, f.admin, other, [8; 32]).await;
    let another = f
        .storage
        .authenticate_agent(selector, [8; 32])
        .await
        .unwrap()
        .unwrap();
    let last = f
        .storage
        .update_memory(
            another,
            edit(
                f.project,
                first.memory_id,
                head,
                "other-writer",
                "final synthetic",
            ),
        )
        .await
        .unwrap();
    let deleted = f
        .storage
        .delete_memory(f.agent, change(f.project, &last, "large-delete"))
        .await
        .unwrap();
    assert_eq!(f.counts().await, (1, 4102, 4102, 4102));
    f.storage
        .purge_deleted_memory(f.admin, f.project, first.memory_id, deleted.revision, 0)
        .await
        .unwrap();
    assert_eq!(erasure_fixture_counts(&f.storage).await, (1, 4102));
    assert_eq!(f.counts().await, (0, 0, 1, 0));
    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "large-first", "initial"))
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        f.storage
            .update_memory(
                another,
                edit(
                    f.project,
                    first.memory_id,
                    head,
                    "other-writer",
                    "final synthetic"
                )
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert_ne!(
        f.storage
            .create_memory(another, create(f.project, "large-first", "different actor"))
            .await
            .unwrap()
            .memory_id,
        first.memory_id
    );
    f.worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn ordinary_reader_delays_purge_checkpoint_without_undoing_logical_commit() {
    let f = Fixture::new("purge-busy-checkpoint").await;
    let first = f
        .storage
        .create_memory(f.agent, create(f.project, "busy-first", "sample"))
        .await
        .unwrap();
    let deleted = f
        .storage
        .delete_memory(f.agent, change(f.project, &first, "busy-delete"))
        .await
        .unwrap();
    assert_eq!(f.storage.checkpoint_truncate().await.unwrap().busy, 0);
    f.storage
        .read(|conn| conn.busy_timeout(Duration::from_millis(25)).map_err(db))
        .await
        .unwrap();
    let read_session = Connection::open(f.storage.db_path()).unwrap();
    read_session.execute_batch("BEGIN DEFERRED;").unwrap();
    let held: i64 = read_session
        .query_row("SELECT count(*) FROM memories", [], |r| r.get(0))
        .unwrap();
    assert_eq!(held, 1);
    let receipt = f
        .storage
        .purge_deleted_memory(f.admin, f.project, first.memory_id, deleted.revision, 0)
        .await
        .unwrap();
    let pending = f.storage.checkpoint_truncate().await.unwrap();
    assert_ne!(pending.busy, 0);
    assert_eq!(
        f.storage
            .memory_purge_status(f.project, first.memory_id)
            .await
            .unwrap(),
        Some(receipt.clone())
    );
    read_session.execute_batch("COMMIT;").unwrap();
    drop(read_session);
    f.worker.shutdown().await.unwrap();
    let (worker, _) = StorageWorker::open(f.config).unwrap();
    let store = worker.handle();
    assert_eq!(
        store
            .memory_purge_status(f.project, first.memory_id)
            .await
            .unwrap(),
        Some(receipt)
    );
    let after = store.checkpoint_truncate().await.unwrap();
    assert_eq!(
        (after.busy, after.log_frames, after.checkpointed_frames),
        (0, 0, 0)
    );
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn offline_candidate_transforms_only_the_shadow_and_preserves_purge() {
    use crate::recovery_candidate::{
        OldOutcome, OutcomeScope, SealedState, lookup_outcome, prepare, status,
    };

    let clock = TestClock::new();
    let start = clock.wall();
    let f = Fixture::new_with_clock("offline-candidate", clock.clone()).await;
    let project_b = f
        .storage
        .create_project(f.admin, "B".to_owned())
        .await
        .unwrap()
        .project_id;
    f.storage
        .set_project_grant(f.admin, f.principal, project_b, Some(Scope::Write))
        .await
        .unwrap();
    let keep = f
        .storage
        .create_memory(
            f.agent,
            create(f.project, "candidate-keep", "retained synth marker"),
        )
        .await
        .unwrap();
    use mnemosyne_protocol::memory::{CheckpointReference, WriteCheckpoint};
    let checkpoint = f
        .storage
        .write_checkpoint(
            f.agent,
            WriteCheckpoint {
                project_id: f.project,
                idempotency_key: "candidate-checkpoint".to_owned(),
                write_generation: None,
                title: "Synthetic handoff".to_owned(),
                completed: vec!["opaque task completed".to_owned()],
                remaining: Vec::new(),
                blockers: Vec::new(),
                evidence_ref: None,
                git_sha: Some("a".repeat(40)),
                references: vec![CheckpointReference {
                    memory_id: keep.memory_id,
                    revision: keep.revision,
                }],
            },
        )
        .await
        .unwrap();
    let erase = f
        .storage
        .create_memory(
            f.agent,
            create(project_b, "candidate-erase", "removed synth marker"),
        )
        .await
        .unwrap();
    let deleted = f
        .storage
        .delete_memory(f.agent, change(project_b, &erase, "candidate-delete"))
        .await
        .unwrap();
    f.storage
        .purge_deleted_memory(f.admin, project_b, erase.memory_id, deleted.revision, 0)
        .await
        .unwrap();
    let floor = f
        .storage
        .read(|conn| {
            conn.query_row("SELECT last_accepted_ms FROM security_clock", [], |r| {
                r.get(0)
            })
            .map_err(db)
        })
        .await
        .unwrap();
    let expected = SealedState {
        operation_id: Uuid::new_v4(),
        floor,
        generation: 0,
    };
    let snapshot = f._directory.path().join("synthetic-snapshot.db");
    f.storage.online_backup(&snapshot, 256).await.unwrap();
    f.worker.shutdown().await.unwrap();

    let candidate = f._directory.path().join("synthetic-candidate.db");
    std::fs::copy(&snapshot, &candidate).unwrap();
    let snapshot_before = std::fs::read(&snapshot).unwrap();
    let mut shadow = Connection::open(&candidate).unwrap();
    shadow.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    assert!(matches!(
        prepare(&mut shadow, expected, floor - 1, || Ok(())),
        Err(StorageError::ClockUnavailable)
    ));
    let different_generation = SealedState {
        generation: 1,
        ..expected
    };
    assert!(matches!(
        prepare(&mut shadow, different_generation, floor, || Ok(())),
        Err(StorageError::Conflict(ref msg)) if msg.contains("does not match seal")
    ));
    assert!(matches!(
        prepare(&mut shadow, expected, floor, || Err(
            StorageError::Cancelled
        )),
        Err(StorageError::Cancelled)
    ));
    assert!(status(&shadow, expected.operation_id).unwrap().is_none());
    let baseline: (i64, i64, i64) = shadow
        .query_row(
            "SELECT (SELECT count(*) FROM identity_project_grants),
                (SELECT count(*) FROM identity_agent_credentials WHERE revoked_at_ms IS NULL),
                (SELECT write_generation FROM security_clock)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(baseline, (2, 1, 0));
    let receipt = prepare(&mut shadow, expected, floor, || Ok(())).unwrap();
    assert_eq!(
        (receipt.grants_removed, receipt.revoked, receipt.generation),
        (2, 1, 1)
    );
    assert!(receipt.receipts_reserved >= 1);
    assert!(matches!(
        prepare(&mut shadow, expected, floor, || Ok(())),
        Err(StorageError::Conflict(_))
    ));
    assert!(status(&shadow, Uuid::new_v4()).unwrap().is_none());
    drop(shadow);
    let readonly =
        Connection::open_with_flags(&candidate, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    assert_eq!(
        status(&readonly, expected.operation_id).unwrap(),
        Some(receipt)
    );
    assert_eq!(std::fs::read(&snapshot).unwrap(), snapshot_before);
    let after: (i64, i64, i64) = readonly
        .query_row(
            "SELECT (SELECT count(*) FROM identity_project_grants),
                (SELECT count(*) FROM identity_agent_credentials WHERE revoked_at_ms IS NULL),
                (SELECT write_generation FROM security_clock)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(after, (0, 0, 1));

    assert_eq!(
        readonly
            .query_row(
                "SELECT body FROM memory_revisions WHERE memory_id = ?1",
                [keep.memory_id.0.to_string()],
                |r| r.get::<_, String>(0),
            )
            .unwrap(),
        "retained synth marker"
    );
    assert!(
        readonly
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_checkpoint_refs
                       WHERE checkpoint_memory_id = ?1 AND target_memory_id = ?2)",
                params![
                    checkpoint.memory_id.0.to_string(),
                    keep.memory_id.0.to_string()
                ],
                |r| r.get::<_, bool>(0),
            )
            .unwrap()
    );
    let purged = readonly
        .query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM memory_revisions WHERE memory_id = ?1)
            AND EXISTS (SELECT 1 FROM memory_erasure_tombstones WHERE memory_id = ?1)",
            [erase.memory_id.0.to_string()],
            |r| r.get::<_, bool>(0),
        )
        .unwrap();
    assert!(purged);
    let project_a_text = f.project.0.to_string();
    let project_b_text = project_b.0.to_string();
    let principal_text = f.principal.0.to_string();
    let lookup = |project, key, observed_at| {
        lookup_outcome(
            &readonly,
            OutcomeScope {
                project,
                principal: &principal_text,
                operation: "memory_write",
                key,
                sealed_generation: 0,
            },
            observed_at,
        )
        .unwrap()
    };
    assert!(matches!(lookup(&project_a_text, "candidate-keep", floor),
        OldOutcome::Committed { memory_id, revision: 1, .. } if memory_id == keep.memory_id.0.to_string()));
    assert_eq!(
        lookup(&project_b_text, "candidate-erase", floor),
        OldOutcome::UnknownOrUnavailable
    );
    assert_eq!(
        lookup(&project_b_text, "candidate-keep", floor),
        OldOutcome::UnknownOrUnavailable
    );
    assert_eq!(
        lookup(&project_a_text, "candidate-keep", floor + 86_400_000),
        OldOutcome::UnknownOrUnavailable
    );

    assert!(matches!(
        crate::replay_guard::block_if_reserved(
            &readonly,
            &f.project.0.to_string(),
            &f.principal.0.to_string(),
            "memory_write",
            "candidate-keep",
            floor,
        ),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        crate::replay_guard::block_if_reserved(
            &readonly,
            &project_b.0.to_string(),
            &f.principal.0.to_string(),
            "memory_write",
            "candidate-erase",
            floor,
        ),
        Err(StorageError::Conflict(_))
    ));
    drop(readonly);
    // Exercise the real lifecycle path on the isolated test candidate only.
    let later = Duration::from_secs(2 * 60 * 60);
    clock.at(start + later, later);
    let (worker, _) =
        StorageWorker::open_with_clock(StorageConfig::new(&candidate), (), clock).unwrap();
    let storage = worker.handle();
    storage
        .set_project_grant(f.admin, f.principal, f.project, Some(Scope::Write))
        .await
        .unwrap();
    let credential = issue(&storage, f.admin, f.principal, [5; 32]).await;
    let agent = storage
        .authenticate_agent(credential, [5; 32])
        .await
        .unwrap()
        .unwrap();
    let mut remove = change(f.project, &keep, "candidate-later-delete");
    remove.write_generation = Some(1);
    let deleted = storage.delete_memory(agent, remove).await.unwrap();
    storage
        .purge_deleted_memory(f.admin, f.project, keep.memory_id, deleted.revision, 1)
        .await
        .unwrap();
    storage
        .read(move |conn| {
            let stale: i64 = conn
                .query_row(
                    "SELECT count(*) FROM offline_recovery_outcomes WHERE memory_id = ?1",
                    [keep.memory_id.0.to_string()],
                    |r| r.get(0),
                )
                .map_err(db)?;
            assert_eq!(stale, 0);
            assert!(matches!(
                crate::replay_guard::block_if_reserved(
                    conn,
                    &f.project.0.to_string(),
                    &f.principal.0.to_string(),
                    "memory_write",
                    "candidate-keep",
                    floor + 86_400_001,
                ),
                Err(StorageError::Conflict(_))
            ));

            Ok(())
        })
        .await
        .unwrap();
    worker.shutdown().await.unwrap();
}

/// Child stages used only by the native Linux PAL integration fixture.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires a newly-created locked offline recovery fixture"]
async fn native_ext4_recovery_storage_child() {
    use mnemosyne_protocol::memory::{CheckpointReference, WriteCheckpoint};
    use sha2::{Digest, Sha256};
    use std::{
        env, fs,
        io::Read,
        path::{Path, PathBuf},
    };

    fn read_fixture(path: &Path, limit: u64) -> Vec<u8> {
        let f = fs::File::open(path).unwrap();
        let meta = f.metadata().unwrap();
        assert!(meta.is_file() && meta.len() < limit);
        let mut bytes = Vec::new();
        f.take(limit).read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len() as u64, meta.len());
        bytes
    }

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Proof {
        floor: i64,
        generation: i64,
        admin: PrincipalId,
        project: ProjectId,
        principal: PrincipalId,
        credential: CredentialId,
        keep: MemoryId,
        erase: MemoryId,
        checkpoint: MemoryId,
    }
    let root = PathBuf::from(env::var_os("MNEMOSYNE_RECOVERY_FIXTURE").unwrap());
    assert!(
        root.file_name()
            .and_then(|n| n.to_str())
            .unwrap()
            .starts_with("mnemosyne-e1-ext4-")
    );
    let external_id = env::var("MNEMOSYNE_RECOVERY_FIXTURE_ID").unwrap();
    assert_eq!(
        fs::read_to_string(root.join("fixture.id")).unwrap(),
        external_id
    );
    let active = root.join("mnemosyne.db");
    let model = root.join("synthetic-proof.json");
    let clock = TestClock::new();

    let phase = env::var("MNEMOSYNE_FIXTURE_PHASE").unwrap();
    if phase == "seed" {
        assert!(!active.exists());
        let (worker, _) =
            StorageWorker::open_with_clock(StorageConfig::new(&active), (), clock).unwrap();
        let s = worker.handle();
        s.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        let admin = s.initialize_admin_principal().await.unwrap();
        let project = s
            .create_project(admin, "synthetic A".to_owned())
            .await
            .unwrap()
            .project_id;
        let other = s
            .create_project(admin, "synthetic B".to_owned())
            .await
            .unwrap()
            .project_id;
        let (principal, _) = s.create_agent(admin).await.unwrap();
        s.set_project_grant(admin, principal, project, Some(Scope::Write))
            .await
            .unwrap();
        s.set_project_grant(admin, principal, other, Some(Scope::Write))
            .await
            .unwrap();
        let credential = issue(&s, admin, principal, [9; 32]).await;
        let agent = s
            .authenticate_agent(credential, [9; 32])
            .await
            .unwrap()
            .unwrap();
        let keep = s
            .create_memory(
                agent,
                create(
                    project,
                    "synthetic-sealed-keep",
                    "retained ext4 test marker",
                ),
            )
            .await
            .unwrap();
        let erase = s
            .create_memory(
                agent,
                create(other, "synthetic-sealed-erase", "erased ext4 test marker"),
            )
            .await
            .unwrap();
        let deleted = s
            .delete_memory(agent, change(other, &erase, "synthetic-sealed-delete"))
            .await
            .unwrap();
        s.purge_deleted_memory(admin, other, erase.memory_id, deleted.revision, 0)
            .await
            .unwrap();
        let handoff = s
            .write_checkpoint(
                agent,
                WriteCheckpoint {
                    project_id: project,
                    idempotency_key: "synthetic-sealed-checkpoint".to_owned(),
                    write_generation: None,
                    title: "Synthetic ext4".to_owned(),
                    completed: vec!["synthetic evidence".to_owned()],
                    remaining: Vec::new(),
                    blockers: Vec::new(),
                    evidence_ref: None,
                    git_sha: Some("a".repeat(40)),
                    references: vec![CheckpointReference {
                        memory_id: keep.memory_id,
                        revision: keep.revision,
                    }],
                },
            )
            .await
            .unwrap();
        let (floor, generation) = s.read(|conn| {
            conn.query_row("SELECT last_accepted_ms, write_generation FROM security_clock WHERE singleton = 1",
                [], |r| Ok((r.get(0)?,r.get(1)?))).map_err(db)
        }).await.unwrap();
        let proof = Proof {
            floor,
            generation,
            admin,
            project,
            principal,
            credential,
            keep: keep.memory_id,
            erase: erase.memory_id,
            checkpoint: handoff.memory_id,
        };
        worker.shutdown().await.unwrap();
        fs::write(&model, serde_json::to_vec(&proof).unwrap()).unwrap();
        return;
    }

    let proof: Proof = serde_json::from_slice(&read_fixture(&model, 16 * 1024)).unwrap();
    let op = Uuid::parse_str(&env::var("MNEMOSYNE_RECOVERY_OPERATION").unwrap()).unwrap();
    if phase == "prepare" {
        assert!(!active.exists());
        let donor = root.join("sealed.db");
        let bytes = read_fixture(&donor, 1024 * 1024);
        assert_eq!(
            Sha256::digest(&bytes)
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>(),
            env::var("MNEMOSYNE_RECOVERY_DIGEST").unwrap()
        );
        let candidate = root.join("candidate.db");
        use std::io::Write;
        {
            let mut out = fs::File::create_new(&candidate).unwrap();
            out.write_all(&bytes).unwrap();
            out.sync_all().unwrap();
        }
        let mut shadow = Connection::open(&candidate).unwrap();
        shadow
            .execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = DELETE;")
            .unwrap();
        let expected = crate::recovery_candidate::SealedState {
            operation_id: op,
            floor: proof.floor,
            generation: proof.generation,
        };
        let staged =
            crate::recovery_candidate::prepare(&mut shadow, expected, proof.floor, || Ok(()))
                .unwrap();
        assert_eq!(staged.generation, 1);
        drop(shadow);
        fs::File::open(&candidate).unwrap().sync_all().unwrap();
        return;
    }

    if matches!(phase.as_str(), "inspect_candidate" | "inspect_active") {
        let path = if phase == "inspect_candidate" {
            root.join("candidate.db")
        } else {
            active
        };
        let expected_digest = env::var("MNEMOSYNE_RECOVERY_DIGEST").unwrap();
        let digest = |path: &Path| {
            Sha256::digest(read_fixture(path, 1024 * 1024))
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>()
        };
        assert_eq!(digest(&path), expected_digest);
        let conn = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .unwrap();
        assert!(conn.is_readonly("main").unwrap());
        let receipt = crate::recovery_candidate::status(&conn, op)
            .unwrap()
            .unwrap();
        assert_eq!(
            (receipt.floor, receipt.generation),
            (proof.floor, proof.generation + 1)
        );
        let actual: (i64, i64) = conn
            .query_row(
                "SELECT last_accepted_ms,write_generation FROM security_clock WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(actual, (receipt.floor, receipt.generation));
        drop(conn);
        assert_eq!(digest(&path), expected_digest);
        return;
    }

    assert_eq!(phase, "verify");
    assert!(active.is_file());
    let (worker, _) =
        StorageWorker::open_with_clock(StorageConfig::new(&active), (), clock).unwrap();
    let store = worker.handle();
    assert!(
        store
            .authenticate_agent(proof.credential, [9; 32])
            .await
            .unwrap()
            .is_none()
    );
    let fresh = issue(&store, proof.admin, proof.principal, [5; 32]).await;
    let agent = store
        .authenticate_agent(fresh, [5; 32])
        .await
        .unwrap()
        .unwrap();
    let get = || GetMemory {
        project_id: proof.project,
        memory_id: proof.keep,
        revision: None,
    };
    assert!(matches!(
        store.get_memory(agent, get()).await,
        Err(StorageError::Forbidden)
    ));
    store
        .set_project_grant(
            proof.admin,
            proof.principal,
            proof.project,
            Some(Scope::Write),
        )
        .await
        .unwrap();
    assert_eq!(
        store.get_memory(agent, get()).await.unwrap().content.body,
        "retained ext4 test marker"
    );
    store.read(move |conn| {
        assert_eq!(crate::recovery_candidate::status(conn, op)?.unwrap().generation, 1);
        let found: (bool,bool) = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM memory_checkpoint_refs WHERE checkpoint_memory_id=?1 AND target_memory_id=?2),
             EXISTS (SELECT 1 FROM memory_revisions WHERE memory_id=?3)", params![
                 proof.checkpoint.0.to_string(), proof.keep.0.to_string(), proof.erase.0.to_string()],
            |r| Ok((r.get(0)?,r.get(1)?))).map_err(db)?;
        assert_eq!(found, (true,false));
        Ok(())
    }).await.unwrap();

    assert!(matches!(
        store
            .create_memory(
                agent,
                create(proof.project, "synthetic-sealed-keep", "stale call")
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    let mut retained_key = create(proof.project, "synthetic-sealed-keep", "stale call");
    retained_key.write_generation = Some(1);
    assert!(matches!(
        store.create_memory(agent, retained_key).await,
        Err(StorageError::Conflict(_))
    ));
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn utf8_request_budget_rejects_without_consuming_key_or_writing_history() {
    use mnemosyne_protocol::memory::SearchMemory;

    let f = Fixture::new("utf8-resource-budget").await;
    let before = f.counts().await;
    let too_many_bytes = "字".repeat(MAX_BODY_BYTES / "字".len() + 1);
    assert!(too_many_bytes.len() > MAX_BODY_BYTES);
    assert!(too_many_bytes.chars().count() < MAX_BODY_BYTES);
    assert!(matches!(
        f.storage
            .create_memory(f.agent, create(f.project, "budget-key", &too_many_bytes))
            .await,
        Err(StorageError::InvalidArgument(_))
    ));
    assert_eq!(f.counts().await, before);

    let bounded =
        "字".repeat(MAX_BODY_BYTES / "字".len()) + &"a".repeat(MAX_BODY_BYTES % "字".len());
    assert_eq!(bounded.len(), MAX_BODY_BYTES);
    let saved = f
        .storage
        .create_memory(f.agent, create(f.project, "budget-key", &bounded))
        .await
        .unwrap();
    let same = f
        .storage
        .create_memory(f.agent, create(f.project, "budget-key", &bounded))
        .await
        .unwrap();
    assert_eq!(same, saved);
    let after = f.counts().await;
    assert_eq!(
        after,
        (before.0 + 1, before.1 + 1, before.2 + 1, before.3 + 1)
    );

    for (query, limit) in [
        ("字".repeat(43), Some(1)),
        ("字".repeat(3), Some(MAX_PAGE_SIZE + 1)),
    ] {
        let search = f
            .storage
            .search_memories(
                f.agent,
                SearchMemory {
                    project_id: f.project,
                    query,
                    cursor: None,
                    limit,
                },
            )
            .await;
        assert!(matches!(search, Err(StorageError::InvalidArgument(_))));
    }
    let search = f
        .storage
        .search_memories(
            f.agent,
            SearchMemory {
                project_id: f.project,
                query: "字".repeat(3),
                cursor: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(search.items.len(), 1);
    assert_eq!(search.items[0].memory_id, saved.memory_id);
    assert_eq!(f.counts().await, after);
    f.worker.shutdown().await.unwrap();
}
