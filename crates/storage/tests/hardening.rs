use std::{
    future::Future,
    task::{Context, Waker},
    time::Duration,
};

use mnemosyne_storage::{
    IsolatedTempDir, StorageConfig, StorageError, StorageWorker, VALIDATION_MIGRATIONS,
};
use rusqlite::Connection;
use tokio::sync::oneshot;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_queue_shutdown_closes_admission_and_drains_accepted_transactions() {
    let temp = IsolatedTempDir::new("worker-shutdown").unwrap();
    let mut config = StorageConfig::new(temp.path().join("live.db"));
    config.queue_capacity = 1;
    let (worker, _) = StorageWorker::open(config.clone()).unwrap();
    let handle = worker.handle();
    handle
        .write_tx(|tx| {
            tx.execute_batch("CREATE TABLE samples (n INTEGER);")
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let (entered, started) = oneshot::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let first = {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle
                .write_tx(move |tx| {
                    tx.execute("INSERT INTO samples VALUES (1)", []).unwrap();
                    entered.send(()).unwrap();
                    waiting.recv().unwrap();
                    Ok(())
                })
                .await
        })
    };
    started.await.unwrap();

    let mut queued = Box::pin(handle.write_tx(|tx| {
        tx.execute("INSERT INTO samples VALUES (2)", []).unwrap();
        Ok(())
    }));
    assert!(
        queued
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let mut shutdown = Box::pin(worker.shutdown());
    assert!(
        shutdown
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert_eq!(
        handle.read(|_| Ok(())).await,
        Err(StorageError::WorkerClosed)
    );
    assert!(matches!(
        StorageWorker::open(config.clone()),
        Err(StorageError::DatabaseAlreadyOwned(_))
    ));
    release.send(()).unwrap();

    first.await.unwrap().unwrap();
    queued.await.unwrap();
    shutdown.await.unwrap();
    let (worker, _) = StorageWorker::open(config).unwrap();
    let sum = worker
        .handle()
        .read(|conn| {
            Ok(conn
                .query_row("SELECT sum(n) FROM samples", [], |r| r.get::<_, i64>(0))
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(sum, 3);
    worker.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn restore_allows_a_canonicalized_parent_alias_and_rejects_a_symlink_leaf() {
    use std::os::unix::fs::symlink;

    let temp = IsolatedTempDir::new("restore-parent-alias").unwrap();
    let (worker, _) = StorageWorker::open(StorageConfig::new(temp.path().join("live.db"))).unwrap();
    let handle = worker.handle();
    handle.migrate(VALIDATION_MIGRATIONS).await.unwrap();

    let backups = temp.path().join("backups");
    std::fs::create_dir(&backups).unwrap();
    let backup = backups.join("snapshot.db");
    handle.online_backup(&backup, 256).await.unwrap();
    let alias = temp.path().join("backup-directory-alias");
    symlink(&backups, &alias).unwrap();
    handle
        .restore_from_backup(alias.join("snapshot.db"))
        .await
        .unwrap();

    let leaf = backups.join("backup-file-link.db");
    symlink(&backup, &leaf).unwrap();
    assert!(matches!(
        handle.restore_from_backup(leaf).await,
        Err(StorageError::InvalidArgument(_))
    ));
    worker.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_worker_retains_ownership_until_accepted_transaction_finishes() {
    let temp = IsolatedTempDir::new("worker-drop").unwrap();
    let config = StorageConfig::new(temp.path().join("live.db"));
    let (exit_tx, exit_rx) = oneshot::channel();
    struct Guard(Option<oneshot::Sender<()>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    let (worker, _) = StorageWorker::open_with_guard(config.clone(), Guard(Some(exit_tx))).unwrap();
    let handle = worker.handle();
    let (entered, started) = oneshot::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    let request = tokio::spawn(async move {
        handle
            .write_tx(move |_| {
                entered.send(()).unwrap();
                waiting.recv().unwrap();
                Ok(())
            })
            .await
    });
    started.await.unwrap();
    let dropping = tokio::task::spawn_blocking(move || drop(worker));
    tokio::time::timeout(Duration::from_secs(1), dropping)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        StorageWorker::open(config.clone()),
        Err(StorageError::DatabaseAlreadyOwned(_))
    ));
    release.send(()).unwrap();
    request.await.unwrap().unwrap();
    exit_rx.await.unwrap();
    let (worker, _) = StorageWorker::open(config).unwrap();
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn busy_checkpoint_is_reported_and_committed_wal_survives_reopen() {
    let temp = IsolatedTempDir::new("checkpoint-busy").unwrap();
    let mut config = StorageConfig::new(temp.path().join("live.db"));
    config.busy_timeout = Duration::from_millis(25);
    config.wal_autocheckpoint_pages = 0;
    let (worker, _) = StorageWorker::open(config.clone()).unwrap();
    let handle = worker.handle();
    handle
        .write_tx(|tx| {
            tx.execute_batch("CREATE TABLE samples (n INTEGER); INSERT INTO samples VALUES (1);")
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let external = Connection::open(&config.db_path).unwrap();
    external
        .execute_batch("BEGIN; SELECT * FROM samples;")
        .unwrap();
    handle
        .write_tx(|tx| {
            tx.execute("INSERT INTO samples VALUES (2)", []).unwrap();
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        worker.shutdown().await,
        Err(StorageError::CheckpointIncomplete(_))
    ));
    external.execute_batch("ROLLBACK").unwrap();
    drop(external);

    let (worker, _) = StorageWorker::open(config).unwrap();
    let count = worker
        .handle()
        .read(|conn| {
            Ok(conn
                .query_row("SELECT count(*) FROM samples", [], |r| r.get::<_, i64>(0))
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(count, 2);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn worker_join_reports_panic_after_rolling_back_the_open_transaction() {
    let temp = IsolatedTempDir::new("worker-panic").unwrap();
    let config = StorageConfig::new(temp.path().join("live.db"));
    let (worker, _) = StorageWorker::open(config.clone()).unwrap();
    let handle = worker.handle();
    handle
        .write_tx(|tx| {
            tx.execute_batch("CREATE TABLE samples (n INTEGER);")
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let aborted = handle
        .write_tx::<(), _>(|tx| {
            tx.execute("INSERT INTO samples VALUES (2)", []).unwrap();
            panic!("synthetic storage worker failure");
        })
        .await;
    assert_eq!(aborted, Err(StorageError::WorkerClosed));
    assert_eq!(worker.shutdown().await, Err(StorageError::WorkerPanicked));
    let (worker, _) = StorageWorker::open(config).unwrap();
    let count = worker
        .handle()
        .read(|conn| {
            Ok(conn
                .query_row("SELECT count(*) FROM samples", [], |r| r.get::<_, i64>(0))
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn incompatible_restore_inputs_and_copy_failure_leave_live_data_untouched() {
    let temp = IsolatedTempDir::new("restore-preflight").unwrap();
    let mut config = StorageConfig::new(temp.path().join("live.db"));
    config.busy_timeout = Duration::ZERO;
    let (worker, _) = StorageWorker::open(config.clone()).unwrap();
    let handle = worker.handle();
    handle.migrate(VALIDATION_MIGRATIONS).await.unwrap();
    handle
        .write_tx(|tx| {
            tx.execute_batch("INSERT INTO validation_scopes VALUES ('a', 'backup', 1);")
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let good = temp.path().join("good.db");
    handle.online_backup(&good, 256).await.unwrap();
    handle
        .write_tx(|tx| {
            tx.execute("UPDATE validation_scopes SET label = 'current'", [])
                .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let current_label = || {
        handle.read(|conn| {
            Ok(conn
                .query_row("SELECT label FROM validation_scopes", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap())
        })
    };

    for (fixture, sql, message) in [
        (
            "foreign",
            "PRAGMA application_id = 1;",
            "application identity",
        ),
        ("future", "PRAGMA user_version = 100;", "exceeds maximum"),
        (
            "gap",
            "DELETE FROM schema_migrations WHERE version = 1;",
            "migration sequence",
        ),
        (
            "divergent",
            "UPDATE schema_migrations SET name = 'foreign' WHERE version = 2;",
            "migration sequence",
        ),
        ("extra", "CREATE TABLE alien (n INTEGER);", "schema objects"),
        (
            "foreign-key",
            "PRAGMA foreign_keys = OFF; INSERT INTO validation_revisions VALUES ('orphan', 1, 'test', 1);",
            "foreign_key_check",
        ),
    ] {
        let bad = temp.path().join(format!("{fixture}.db"));
        std::fs::copy(&good, &bad).unwrap();
        Connection::open(&bad).unwrap().execute_batch(sql).unwrap();
        let err = handle.restore_from_backup(&bad).await.unwrap_err();
        assert!(err.to_string().contains(message), "{fixture}: {err}");
        assert_eq!(current_label().await.unwrap(), "current");
    }

    let external = Connection::open(&config.db_path).unwrap();
    external.execute_batch("BEGIN IMMEDIATE;").unwrap();
    assert!(matches!(
        handle.restore_from_backup(&good).await,
        Err(StorageError::Busy(_))
    ));
    external.execute_batch("ROLLBACK;").unwrap();
    assert_eq!(current_label().await.unwrap(), "current");
    handle.restore_from_backup(&good).await.unwrap();
    assert_eq!(current_label().await.unwrap(), "backup");
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn raw_snapshot_restore_rejects_daemon_database() {
    use mnemosyne_storage::DAEMON_BOOTSTRAP_MIGRATIONS;

    let temp = IsolatedTempDir::new("daemon-restore-policy").unwrap();
    let (worker, _) =
        StorageWorker::open(StorageConfig::new(temp.path().join("daemon.db"))).unwrap();
    let handle = worker.handle();
    handle.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    let snapshot = temp.path().join("snapshot.db");
    handle.online_backup(&snapshot, 256).await.unwrap();

    let before = handle.health_check().await.unwrap();
    let error = handle.restore_from_backup(&snapshot).await.unwrap_err();
    assert!(
        matches!(error, StorageError::InvalidArgument(ref message)
            if message.contains("synthetic validation databases")),
        "{error}"
    );
    let after = handle.health_check().await.unwrap();
    assert_eq!(after.user_version, before.user_version);
    assert!(after.integrity_ok && after.foreign_keys_enabled);
    worker.shutdown().await.unwrap();
}
