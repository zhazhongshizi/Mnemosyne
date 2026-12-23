use mnemosyne_protocol::{
    CredentialBackendKind,
    identity::{AgentIssuanceState, CredentialId},
};
use mnemosyne_storage::{
    AgentIssuancePlan, DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir, Migration, StorageConfig,
    StorageError, StorageWorker,
};
use uuid::Uuid;

#[tokio::test]
async fn agent_issuance_upgrade_and_budget_do_not_lose_unresolved_selectors() {
    let fixture = IsolatedTempDir::new("agent-issuance-journal").unwrap();
    let config = StorageConfig::new(fixture.path().join("identity.db"));
    let (worker, _) = StorageWorker::open(config).unwrap();
    let storage = worker.handle();
    let previous = &DAEMON_BOOTSTRAP_MIGRATIONS[..11];
    storage.migrate(previous).await.unwrap();
    let admin = storage.initialize_admin_principal().await.unwrap();
    let (principal, _) = storage.create_agent(admin).await.unwrap();

    const BROKEN: &[Migration] = &{
        let mut steps = [DAEMON_BOOTSTRAP_MIGRATIONS[0]; 12];
        let mut i = 0;
        while i < steps.len() {
            steps[i] = DAEMON_BOOTSTRAP_MIGRATIONS[i];
            i += 1;
        }
        steps[11].sql = concat!(
            include_str!("../src/agent_issuance_v12.sql"),
            "CREATE TABLE identity_agent_issuances (duplicate INT);",
        );
        steps
    };
    assert!(matches!(
        storage.migrate(BROKEN).await,
        Err(StorageError::MigrationFailed { version: 12, .. })
    ));
    assert_eq!(storage.health_check().await.unwrap().user_version, 11);
    assert_eq!(
        storage
            .migrate(DAEMON_BOOTSTRAP_MIGRATIONS)
            .await
            .unwrap()
            .applied_versions,
        [12, 13, 14],
    );
    assert_eq!(storage.initialize_admin_principal().await.unwrap(), admin);
    let plan = |credential| AgentIssuancePlan {
        admin,
        principal,
        credential,
        data_dir_id: "1".repeat(64),
        backend: CredentialBackendKind::OsKeyring,
        ttl_seconds: 600,
    };
    let mut expected = Vec::new();
    for _ in 0..128 {
        let credential = CredentialId(Uuid::new_v4());
        storage
            .begin_agent_issuance(plan(credential))
            .await
            .unwrap();
        expected.push(credential);
    }
    assert!(matches!(
        storage
            .begin_agent_issuance(plan(CredentialId(Uuid::new_v4())))
            .await,
        Err(StorageError::Conflict(_))
    ));
    let mut observed = Vec::new();
    let mut after = None;
    loop {
        let page = storage
            .list_agent_issuances(principal, after)
            .await
            .unwrap();
        assert!(page.items.len() <= 32);
        for row in page.items {
            assert_eq!(row.state, AgentIssuanceState::Incomplete);
            observed.push(row.credential_id);
        }
        after = page.next_after_credential_id;
        if after.is_none() {
            break;
        }
        assert!(observed.len() < 128);
    }
    let oldest_pending = expected[0];
    expected.sort_unstable_by_key(|id| id.0);
    assert_eq!(observed, expected);
    let first = expected[0];
    assert!(matches!(
        storage
            .record_agent_credential(
                admin,
                principal,
                first,
                [7; 32],
                CredentialBackendKind::OsKeyring,
                600
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    for slot in expected.into_iter().filter(|id| *id != oldest_pending) {
        assert_eq!(
            storage
                .begin_unissued_agent_cleanup(admin, slot, "1".repeat(64))
                .await
                .unwrap(),
            Some(CredentialBackendKind::OsKeyring),
        );
        // A successful provider-absence result is simulated here. No OS
        // credential store is accessed by this Storage-only budget test.
        storage
            .finish_unissued_agent_cleanup(admin, slot)
            .await
            .unwrap();
    }
    let fresh = CredentialId(Uuid::new_v4());
    storage.begin_agent_issuance(plan(fresh)).await.unwrap();
    for slot in [fresh, oldest_pending] {
        storage
            .begin_unissued_agent_cleanup(admin, slot, "1".repeat(64))
            .await
            .unwrap();
        storage
            .finish_unissued_agent_cleanup(admin, slot)
            .await
            .unwrap();
    }
    assert_eq!(
        storage
            .agent_issuance_status(oldest_pending)
            .await
            .unwrap()
            .state,
        AgentIssuanceState::Cleaned
    );
    let cleaned = storage
        .read(|conn| {
            conn.query_row(
                "SELECT count(*) FROM identity_agent_issuances WHERE state = 'cleaned'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|err| StorageError::Io(err.to_string()))
        })
        .await
        .unwrap();
    assert_eq!(cleaned, 128);
    storage
        .begin_agent_issuance(plan(CredentialId(Uuid::new_v4())))
        .await
        .unwrap();
    worker.shutdown().await.unwrap();
}
