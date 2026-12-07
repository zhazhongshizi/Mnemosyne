use std::{
    future::Future,
    task::{Context, Waker},
};

use mnemosyne_protocol::{CredentialBackendKind, identity::CredentialId, memory::MemoryPatch};
use tokio::sync::oneshot;

use super::*;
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
        let directory = IsolatedTempDir::new(label).unwrap();
        let config = StorageConfig::new(directory.path().join("memory.db"));
        let (worker, _) = StorageWorker::open(config.clone()).unwrap();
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
        patch: MemoryPatch {
            body: Some(body.to_owned()),
            ..MemoryPatch::default()
        },
        reason: "synthetic edit".to_owned(),
    }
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
    for (table, trigger) in [
        ("memory_revisions", "before_revision"),
        ("memory_audit_events", "before_audit"),
        ("memory_write_receipts", "before_receipt"),
    ] {
        f.storage.write_tx(move |tx| {
            tx.execute_batch(&format!("CREATE TEMP TRIGGER {trigger} BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END")).map_err(db)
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
    let f = Fixture::new("memory-lost-response").await;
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
    let mut request = Box::pin(f.storage.write_tx_with_post_commit_observer(
        MEMORY_OPTIONS,
        move |tx| apply_mutation(tx, agent, mutation, digest),
        move || {
            committed.send(()).unwrap();
            waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        },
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

    let (worker, _) = StorageWorker::open(f.config).unwrap();
    let storage = worker.handle();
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
    assert_eq!(report.applied_versions, [4]);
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
