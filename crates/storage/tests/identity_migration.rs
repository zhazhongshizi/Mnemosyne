use mnemosyne_protocol::{
    CredentialBackendKind,
    identity::{CredentialId, PrincipalId, Scope},
};
use mnemosyne_storage::{
    DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir, StorageConfig, StorageError, StorageWorker,
    identity::ProjectAccess,
};
use uuid::Uuid;

#[tokio::test]
async fn daemon_v2_upgrade_preserves_ledger_and_identity_writes_are_atomic() {
    let temp = IsolatedTempDir::new("identity-migration").unwrap();
    let config = StorageConfig::new(temp.path().join("live.db"));
    let old_backup = temp.path().join("v2.db");
    let (worker, _) = StorageWorker::open(config.clone()).unwrap();
    let storage = worker.handle();
    storage
        .migrate(&DAEMON_BOOTSTRAP_MIGRATIONS[..2])
        .await
        .unwrap();
    storage
        .record_daemon_boot("synthetic-v2-boot".to_owned(), "1.0", None, 123)
        .await
        .unwrap();
    storage.online_backup(&old_backup, 256).await.unwrap();
    worker.shutdown().await.unwrap();

    let (worker, _) = StorageWorker::open(config.clone()).unwrap();
    let storage = worker.handle();
    let migration = storage.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    assert_eq!(migration.initial_version, 2);
    assert_eq!(
        migration.applied_versions,
        [3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]
    );
    let admin = storage.initialize_admin_principal().await.unwrap();
    assert_eq!(admin, storage.initialize_admin_principal().await.unwrap());
    // Failing the audit foreign key must roll back the project insert as well.
    assert!(matches!(
        storage
            .create_project(PrincipalId(Uuid::new_v4()), "rollback".to_owned())
            .await,
        Err(StorageError::ConstraintViolation(_))
    ));
    let project = storage
        .create_project(admin, "synthetic".to_owned())
        .await
        .unwrap();
    let (principal, _) = storage.create_agent(admin).await.unwrap();
    let session = storage
        .set_project_grant(admin, principal, project.project_id, Some(Scope::Read))
        .await
        .unwrap();
    let credential = CredentialId(Uuid::new_v4());
    let verifier = [7; 32];
    storage
        .record_agent_credential(
            admin,
            principal,
            credential,
            verifier,
            CredentialBackendKind::ProtectedSecretFile,
            600,
        )
        .await
        .unwrap();
    assert!(
        storage
            .authenticate_agent(credential, [8; 32])
            .await
            .unwrap()
            .is_none()
    );
    let agent = storage
        .authenticate_agent(credential, verifier)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        storage
            .authorized_project(agent, project.project_id, Scope::Write)
            .await
            .unwrap(),
        ProjectAccess::Forbidden
    ));
    assert_eq!(
        storage
            .set_project_grant(admin, principal, project.project_id, Some(Scope::Write))
            .await
            .unwrap(),
        session
    );
    assert!(matches!(
        storage
            .authorized_project(agent, project.project_id, Scope::Write)
            .await
            .unwrap(),
        ProjectAccess::Granted(_)
    ));
    storage
        .set_project_grant(admin, principal, project.project_id, None)
        .await
        .unwrap();
    assert!(matches!(
        storage
            .authorized_project(agent, project.project_id, Scope::Read)
            .await
            .unwrap(),
        ProjectAccess::Forbidden
    ));
    assert_ne!(
        storage
            .set_project_grant(admin, principal, project.project_id, Some(Scope::Read))
            .await
            .unwrap(),
        session
    );
    storage
        .revoke_agent_credential(admin, credential)
        .await
        .unwrap();
    assert!(matches!(
        storage
            .authorized_project(agent, project.project_id, Scope::Read)
            .await
            .unwrap(),
        ProjectAccess::Unauthenticated
    ));

    let current_backup = temp.path().join("current.db");
    storage.online_backup(&current_backup, 256).await.unwrap();
    for snapshot in [old_backup, current_backup] {
        let error = storage.restore_from_backup(snapshot).await.unwrap_err();
        assert!(
            matches!(error, StorageError::InvalidArgument(ref message)
                if message.contains("synthetic validation databases")),
            "{error}"
        );
    }
    worker.shutdown().await.unwrap();

    let (worker, _) = StorageWorker::open(config).unwrap();
    let storage = worker.handle();
    assert_eq!(storage.initialize_admin_principal().await.unwrap(), admin);
    assert!(
        storage
            .authenticate_agent(credential, verifier)
            .await
            .unwrap()
            .is_none()
    );
    storage
        .read(move |conn| {
            let ledger: String = conn
                .query_row(
                    "SELECT instance_id FROM daemon_lifecycle_ledger",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(ledger, "synthetic-v2-boot");
            let app_id: i64 = conn
                .pragma_query_value(None, "application_id", |row| row.get(0))
                .unwrap();
            assert_eq!(app_id, 0x4d4e454d);
            let projects: i64 = conn
                .query_row("SELECT count(*) FROM identity_projects", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(projects, 1);
            let audit: (i64, i64) = conn
                .query_row(
                    "SELECT count(*), count(DISTINCT actor_id) FROM identity_admin_events",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(audit, (8, 1));
            Ok(())
        })
        .await
        .unwrap();
    worker.shutdown().await.unwrap();
}
