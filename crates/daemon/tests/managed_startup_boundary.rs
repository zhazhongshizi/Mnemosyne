use std::fs;

use mnemosyne_daemon::{DaemonConfig, DaemonError, RunningDaemon};
use mnemosyne_platform::{CredentialPolicy, resolve_and_prepare_paths, write_private_file_atomic};
use mnemosyne_storage::{
    DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir, StorageConfig, StorageError, StorageWorker,
};

#[tokio::test]
async fn managed_header_survives_relocation_and_requires_admission() {
    let fixture = IsolatedTempDir::new("managed-header-boundary").unwrap();
    let old = fixture.path().join("old-name");
    let new = fixture.path().join("new-name");
    let paths = resolve_and_prepare_paths(Some(&old), None).unwrap();
    let (worker, _) = StorageWorker::open(StorageConfig::new(&paths.db_file)).unwrap();
    worker
        .handle()
        .migrate(DAEMON_BOOTSTRAP_MIGRATIONS)
        .await
        .unwrap();
    worker
        .handle()
        .write_tx(|tx| {
            // Only this newly created synthetic DB is tagged. No real enrollment
            // path or caller-supplied application ID is enabled by this test.
            tx.pragma_update(None, "application_id", 0x4d4e5256i32)
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    worker.shutdown().await.unwrap();
    let sealed = fs::read(&paths.db_file).unwrap();
    fs::rename(&old, &new).unwrap();

    let config = DaemonConfig {
        data_dir: Some(new.clone()),
        runtime_dir: Some(fixture.path().join("rt")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    assert!(matches!(RunningDaemon::start(config).await,
        Err(DaemonError::Storage(StorageError::Conflict(ref detail)))
            if detail.contains("verified offline admission")));
    assert_eq!(fs::read(new.join("mnemosyne.db")).unwrap(), sealed);
    assert!(!new.join("mnemosyne.db-wal").exists());
    assert!(!new.join(".offline-recovery-witness-v1").exists());
    assert!(matches!(
        StorageWorker::open(StorageConfig::new(new.join("mnemosyne.db"))),
        Err(StorageError::Conflict(ref detail)) if detail.contains("verified offline admission")
    ));
}

#[tokio::test]
async fn lone_recovery_witness_does_not_bootstrap_a_missing_database() {
    let fixture = IsolatedTempDir::new("managed-missing-db-boundary").unwrap();
    // Let PAL create a new protected child (the generic temp root can
    // inherit a non-protected DACL on a Windows runner).
    let data = fixture.path().join("data");
    let paths = resolve_and_prepare_paths(Some(&data), None).unwrap();
    let witness = paths.data_dir.join(".offline-recovery-witness-v1");
    write_private_file_atomic(&witness, b"synthetic incomplete witness").unwrap();
    let config = DaemonConfig {
        data_dir: Some(paths.data_dir.clone()),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    assert!(matches!(RunningDaemon::start(config).await,
        Err(DaemonError::Storage(StorageError::Conflict(ref detail)))
            if detail.contains("verified offline admission")));
    assert!(matches!(
        StorageWorker::open(StorageConfig::new(&paths.db_file)),
        Err(StorageError::Conflict(ref detail)) if detail.contains("verified offline admission")
    ));
    let alternate_spelling = paths.data_dir.join("MNEMOSYNE.DB");
    assert!(matches!(
        StorageWorker::open(StorageConfig::new(&alternate_spelling)),
        Err(StorageError::Conflict(ref detail)) if detail.contains("verified offline admission")
    ));
    assert!(!alternate_spelling.exists());
    assert!(!paths.db_file.exists());
    assert!(!paths.endpoint_file.exists());
    assert!(!paths.secret_file.exists());
    assert_eq!(fs::read(witness).unwrap(), b"synthetic incomplete witness");
}

#[tokio::test]
async fn ordinary_daemon_reopens_without_recovery_enrollment() {
    let fixture = IsolatedTempDir::new("ordinary-header-legacy").unwrap();
    let config = DaemonConfig {
        data_dir: Some(fixture.path().join("legacy-data")),
        credential_policy: CredentialPolicy::ProtectedFileOnly,
        ..DaemonConfig::default()
    };
    let daemon = RunningDaemon::start(config.clone()).await.unwrap();
    let prior = daemon.endpoint().instance_id;
    daemon.shutdown().await.unwrap();
    let daemon = RunningDaemon::start(config).await.unwrap();
    assert_ne!(daemon.endpoint().instance_id, prior);
    assert!(daemon.paths().db_file.is_file());
    daemon.shutdown().await.unwrap();
}
