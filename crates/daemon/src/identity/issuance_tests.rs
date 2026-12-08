use std::sync::atomic::{AtomicBool, AtomicUsize};

use mnemosyne_platform::PlatformError;
use mnemosyne_protocol::identity::AgentIssuanceState;
use mnemosyne_storage::{
    DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir, StorageConfig, StorageWorker,
};

use super::*;

const BACKEND: CredentialBackendKind = CredentialBackendKind::OsKeyring;
const FILE_BACKEND: CredentialBackendKind = CredentialBackendKind::ProtectedSecretFile;

async fn init_storage(label: &str) -> (IsolatedTempDir, StorageConfig, StorageWorker) {
    let dir = IsolatedTempDir::new(label).unwrap();
    let config = StorageConfig::new(dir.path().join("identity.db"));
    let (worker, _) = StorageWorker::open(config.clone()).unwrap();
    worker
        .handle()
        .migrate(DAEMON_BOOTSTRAP_MIGRATIONS)
        .await
        .unwrap();
    (dir, config, worker)
}

async fn plan(storage: &StorageHandle, token: &SecretToken) -> AgentIssuancePlan {
    let admin = storage.initialize_admin_principal().await.unwrap();
    let (principal, _) = storage.create_agent(admin).await.unwrap();
    AgentIssuancePlan {
        admin,
        principal,
        credential: agent_credential_id(&token.agent_verifier()),
        data_dir_id: "a".repeat(64),
        backend: BACKEND,
        ttl_seconds: 600,
    }
}

#[tokio::test]
async fn uncertain_delivery_is_locatable_after_restart_and_cleanup_can_be_reconciled() {
    let (_dir, config, worker) = init_storage("agent-issuance-partial").await;
    let storage = worker.handle();
    let token = SecretToken::generate_agent().unwrap();
    let verifier = token.agent_verifier();
    let plan = plan(&storage, &token).await;
    let (admin, principal, credential, namespace) = (
        plan.admin,
        plan.principal,
        plan.credential,
        plan.data_dir_id.clone(),
    );

    let provider_slot = Arc::new(AtomicBool::new(false));
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let wrote = Arc::clone(&provider_slot);
    let calls = Arc::clone(&provider_calls);
    let witness = storage.clone();
    let rt = tokio::runtime::Handle::current();
    assert!(
        issue_with_journal(
            &storage,
            plan,
            token,
            Some(FILE_BACKEND),
            move |backend, _| {
                let status = rt
                    .block_on(witness.agent_issuance_status(credential))
                    .unwrap();
                assert_eq!(backend, BACKEND);
                assert_eq!(status.state, AgentIssuanceState::Incomplete);
                assert_eq!(status.credential_backend, Some(BACKEND));
                calls.fetch_add(1, Ordering::SeqCst);
                wrote.store(true, Ordering::SeqCst);
                Err(AgentBackendWriteError::Uncertain)
            }
        )
        .await
        .is_err()
    );
    assert_eq!(
        provider_calls.load(Ordering::SeqCst),
        1,
        "ambiguous write never falls back"
    );
    assert!(provider_slot.load(Ordering::SeqCst));
    assert!(
        storage
            .authenticate_agent(credential, verifier)
            .await
            .unwrap()
            .is_none()
    );
    worker.shutdown().await.unwrap();

    let (worker, _) = StorageWorker::open(config.clone()).unwrap();
    let storage = worker.handle();
    let pending = storage.list_agent_issuances(principal, None).await.unwrap();
    assert_eq!(pending.items.len(), 1);
    assert_eq!(pending.items[0].credential_id, credential);
    assert_eq!(pending.items[0].state, AgentIssuanceState::Incomplete);
    assert!(
        cleanup_with_journal(&storage, admin, credential, "b".repeat(64), |_| panic!(
            "another data directory must not address a provider slot"
        ),)
        .await
        .is_err()
    );
    assert!(
        cleanup_with_journal(&storage, admin, credential, namespace.clone(), |backend| {
            assert_eq!(backend, BACKEND);
            Err(PlatformError::InsecureCredentialStorage(
                "synthetic delete failure".into(),
            ))
        },)
        .await
        .is_err()
    );
    assert_eq!(
        storage
            .agent_issuance_status(credential)
            .await
            .unwrap()
            .state,
        AgentIssuanceState::CleanupPending
    );
    // Once the no-authorization fence commits, a late or mistaken finalize fails.
    assert!(
        storage
            .commit_agent_issuance(admin, credential, verifier, BACKEND)
            .await
            .is_err()
    );
    worker.shutdown().await.unwrap();

    let (worker, _) = StorageWorker::open(config).unwrap();
    let storage = worker.handle();
    assert_eq!(
        storage
            .agent_issuance_status(credential)
            .await
            .unwrap()
            .state,
        AgentIssuanceState::CleanupPending
    );
    let removed = Arc::clone(&provider_slot);
    assert!(
        cleanup_with_journal(
            &storage,
            admin,
            credential,
            namespace.clone(),
            move |backend| {
                assert_eq!(backend, BACKEND);
                assert!(removed.swap(false, Ordering::SeqCst));
                Ok(())
            }
        )
        .await
        .is_ok()
    );
    assert!(!provider_slot.load(Ordering::SeqCst));
    assert_eq!(
        storage
            .agent_issuance_status(credential)
            .await
            .unwrap()
            .state,
        AgentIssuanceState::Cleaned
    );
    assert!(
        cleanup_with_journal(&storage, admin, credential, namespace, |_| panic!(
            "a completed cleanup must not call the provider again"
        ),)
        .await
        .is_ok()
    );
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn verified_delivery_with_database_failure_stays_unissued_and_read_only_reconciliation_preserves_commit()
 {
    let (_dir, config, worker) = init_storage("agent-issuance-db-result").await;
    let storage = worker.handle();
    let token = SecretToken::generate_agent().unwrap();
    let verifier = token.agent_verifier();
    let attempt = plan(&storage, &token).await;
    let (admin, credential, namespace) = (
        attempt.admin,
        attempt.credential,
        attempt.data_dir_id.clone(),
    );
    storage.write_tx(|tx| {
        tx.execute_batch("CREATE TEMP TRIGGER synthetic_issue_audit_failure BEFORE INSERT ON identity_admin_events
            WHEN NEW.action = 'issue_credential' BEGIN SELECT RAISE(ABORT, 'synthetic audit failure'); END;")
            .map_err(|err| StorageError::Io(err.to_string()))
    }).await.unwrap();
    assert!(
        issue_with_journal(&storage, attempt, token, None, |backend, _| {
            assert_eq!(backend, BACKEND);
            Ok(())
        })
        .await
        .is_err()
    );
    assert_eq!(
        storage
            .agent_issuance_status(credential)
            .await
            .unwrap()
            .state,
        AgentIssuanceState::Incomplete
    );
    assert!(
        storage
            .authenticate_agent(credential, verifier)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        cleanup_with_journal(&storage, admin, credential, namespace, |_| Ok(()))
            .await
            .is_ok()
    );
    storage
        .write_tx(|tx| {
            tx.execute_batch("DROP TRIGGER synthetic_issue_audit_failure")
                .map_err(|err| StorageError::Io(err.to_string()))
        })
        .await
        .unwrap();

    let token = SecretToken::generate_agent().unwrap();
    let verifier = token.agent_verifier();
    let attempt = plan(&storage, &token).await;
    let (admin, principal, credential, namespace) = (
        attempt.admin,
        attempt.principal,
        attempt.credential,
        attempt.data_dir_id.clone(),
    );
    let witness = storage.clone();
    let rt = tokio::runtime::Handle::current();
    // Observe verified delivery followed by a commit, then discard the
    // operation result as an operator would after receiving no business reply.
    let issued = issue_with_journal(
        &storage,
        attempt,
        token,
        Some(FILE_BACKEND),
        move |backend, _| {
            let status = rt
                .block_on(witness.agent_issuance_status(credential))
                .unwrap();
            assert_eq!(status.credential_backend, Some(backend));
            if backend == BACKEND {
                Err(AgentBackendWriteError::UnavailableBeforeWrite)
            } else {
                Ok(())
            }
        },
    )
    .await;
    assert!(issued.is_ok());
    worker.shutdown().await.unwrap();

    let (worker, _) = StorageWorker::open(config).unwrap();
    let storage = worker.handle();
    let status = storage.agent_issuance_status(credential).await.unwrap();
    assert_eq!(status.state, AgentIssuanceState::Committed);
    assert_eq!(status.credential_backend, Some(FILE_BACKEND));
    assert_eq!(status.principal_id, Some(principal));
    assert!(
        storage
            .authenticate_agent(credential, verifier)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        storage
            .list_agent_issuances(principal, None)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        cleanup_with_journal(&storage, admin, credential, namespace, |_| panic!(
            "committed selector must never be removed by issuance cleanup"
        ),)
        .await
        .is_err()
    );
    assert_eq!(
        storage
            .agent_issuance_status(CredentialId(Uuid::new_v4()))
            .await
            .unwrap()
            .state,
        AgentIssuanceState::Unknown
    );
    worker.shutdown().await.unwrap();
}
