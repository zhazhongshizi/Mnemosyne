use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use mnemosyne_storage::{
    IsolatedTempDir, Migration, RequestOptions, StorageConfig, StorageError, StorageWorker,
    VALIDATION_MIGRATIONS,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capabilities_wal_and_foreign_keys_enforced() {
    let temp = IsolatedTempDir::new("caps-wal-fk").expect("temp dir");

    // Reject invalid non-file paths
    for invalid in ["", ":memory:", "file:test?mode=memory"] {
        let res = StorageWorker::open(StorageConfig::new(invalid));
        assert!(matches!(res, Err(StorageError::InvalidArgument(_))));
    }
    assert!(matches!(
        StorageWorker::open(StorageConfig::new(temp.path())),
        Err(StorageError::InvalidArgument(_))
    ));

    let db_path = temp.path().join("validation.db");
    let (worker, caps) = StorageWorker::open(StorageConfig::new(&db_path)).expect("open worker");
    assert!(caps.has_fts5, "bundled SQLite must enable FTS5");
    assert!(caps.has_json, "bundled SQLite must support JSON");
    assert!(caps.has_dbstat, "bundled SQLite must enable dbstat vtab");
    assert_eq!(caps.threadsafe_option.as_deref(), Some("THREADSAFE=1"));
    assert_eq!(caps.journal_mode, "wal");
    assert!(caps.foreign_keys_enabled);
    assert!(caps.sqlite_version_number >= 3_045_000);

    let handle = worker.handle();
    let mig = handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("apply validation migrations");
    assert_eq!(mig.initial_version, 0);
    assert_eq!(mig.current_version, 3);
    assert_eq!(mig.applied_versions, vec![1, 2, 3]);

    // Inserting child row referencing missing scope_id must fail with ConstraintViolation
    let fk_err = handle
        .write_tx(|tx| {
            tx.execute(
                "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                 VALUES ('rec-orphan', 'missing-scope', 'orphan', 'body', 1, 100);",
                [],
            )
            .map_err(|e| {
                if let rusqlite::Error::SqliteFailure(ffi, ref msg) = e
                    && ffi.code == rusqlite::ErrorCode::ConstraintViolation
                {
                    return StorageError::ConstraintViolation(msg.clone().unwrap_or_default());
                }
                StorageError::InvalidArgument(e.to_string())
            })?;
            Ok(())
        })
        .await
        .expect_err("foreign key violation must reject orphan record");
    assert_eq!(fk_err.code(), "CONFLICT");
    assert!(matches!(fk_err, StorageError::ConstraintViolation(_)));

    // Insert valid scope + child, then verify ON DELETE RESTRICT prevents parent deletion
    handle
        .write_tx(|tx| {
            tx.execute(
                "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('s1', 'alpha', 1);",
                [],
            )
            .expect("insert scope");
            tx.execute(
                "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                 VALUES ('r1', 's1', 'title', 'body', 1, 2);",
                [],
            )
            .expect("insert record");
            Ok(())
        })
        .await
        .expect("insert valid parent and child");

    let restrict_err = handle
        .read::<(), _>(|conn| {
            let err = conn
                .execute("DELETE FROM validation_scopes WHERE scope_id = 's1';", [])
                .expect_err("ON DELETE RESTRICT must reject parent deletion");
            match err {
                rusqlite::Error::SqliteFailure(ffi, msg)
                    if ffi.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    Err(StorageError::ConstraintViolation(msg.unwrap_or_default()))
                }
                other => panic!("unexpected sqlite error: {other}"),
            }
        })
        .await
        .expect_err("parent delete must fail");
    assert!(matches!(restrict_err, StorageError::ConstraintViolation(_)));

    let health = handle.health_check().await.expect("health check");
    assert!(health.integrity_ok);
    assert_eq!(health.foreign_key_violations, 0);
    assert_eq!(health.journal_mode, "wal");
    assert!(health.foreign_keys_enabled);

    worker.shutdown().await.expect("clean shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_database_ownership_enforced_within_process() {
    let temp = IsolatedTempDir::new("single-owner").expect("temp dir");
    let sub = temp.path().join("nested");
    fs::create_dir_all(&sub).expect("create nested dir");

    let db_path = sub.join("owned.db");
    let alias_path = temp.path().join("nested").join(".").join("owned.db");

    let (worker1, _) = StorageWorker::open(StorageConfig::new(&db_path)).expect("first owner");
    let second = StorageWorker::open(StorageConfig::new(&alias_path));
    match second {
        Err(StorageError::DatabaseAlreadyOwned(_)) => {}
        other => panic!("expected DatabaseAlreadyOwned, got {:?}", other.err()),
    }

    worker1.shutdown().await.expect("shutdown first owner");

    let (worker2, _) =
        StorageWorker::open(StorageConfig::new(&alias_path)).expect("reopen after shutdown");
    worker2.shutdown().await.expect("shutdown second owner");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dedicated_worker_thread_executes_all_requests() {
    let temp = IsolatedTempDir::new("worker-thread").expect("temp dir");
    let db_path = temp.path().join("threads.db");
    let (worker, _) = StorageWorker::open(StorageConfig::new(&db_path)).expect("open worker");
    let handle = worker.handle();
    handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("migrate");

    let caller_tid = thread::current().id();
    let expected_worker_tid = handle.worker_thread_id().await.expect("worker tid");
    assert_ne!(caller_tid, expected_worker_tid);

    let mut tasks = Vec::new();
    for i in 0..8_u32 {
        let h = handle.clone();
        tasks.push(tokio::spawn(async move {
            let task_caller_tid = thread::current().id();
            let observed_tid = h
                .write_tx(move |tx| {
                    let scope_id = format!("s-{i}");
                    tx.execute(
                        "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES (?1, 'lbl', 1);",
                        [&scope_id],
                    )
                    .expect("insert scope");
                    Ok(thread::current().id())
                })
                .await
                .expect("write_tx");
            assert_ne!(task_caller_tid, observed_tid);
            observed_tid
        }));
    }

    for t in tasks {
        let tid = t.await.expect("join task");
        assert_eq!(tid, expected_worker_tid);
    }

    worker.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bounded_channel_enforces_immediate_backpressure() {
    let temp = IsolatedTempDir::new("backpressure").expect("temp dir");
    let mut cfg = StorageConfig::new(temp.path().join("bp.db"));
    cfg.queue_capacity = 2;

    let (worker, _) = StorageWorker::open(cfg).expect("open worker");
    let handle = worker.handle();

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);

    // Request 1 occupies the worker thread
    let h1 = handle.clone();
    let req1 = tokio::spawn(async move {
        h1.read(move |_| {
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok(1_u32)
        })
        .await
    });

    started_rx.await.expect("worker entered req1");

    // Fill the 2 bounded channel slots
    let fast_opts =
        RequestOptions::immediate_backpressure(Duration::from_secs(5), Duration::from_secs(5));
    let h2 = handle.clone();
    let req2 = tokio::spawn(async move { h2.read_with_options(fast_opts, |_| Ok(2_u32)).await });
    let h3 = handle.clone();
    let req3 = tokio::spawn(async move { h3.read_with_options(fast_opts, |_| Ok(3_u32)).await });

    // Give tasks a moment to enqueue into the 2 bounded slots
    tokio::time::sleep(Duration::from_millis(25)).await;

    // 4th request must fail immediately with Backpressure
    let bp_err = handle
        .read_with_options(fast_opts, |_| Ok(4_u32))
        .await
        .expect_err("bounded queue should reject overflow request");
    assert_eq!(bp_err, StorageError::Backpressure { queue_capacity: 2 });
    assert_eq!(bp_err.code(), "RATE_LIMITED");

    let _ = release_tx.send(());
    assert_eq!(req1.await.expect("join 1").expect("res 1"), 1);
    assert_eq!(req2.await.expect("join 2").expect("res 2"), 2);
    assert_eq!(req3.await.expect("join 3").expect("res 3"), 3);

    worker.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_timeout_skips_expired_request_without_executing_sql() {
    let temp = IsolatedTempDir::new("queue-timeout").expect("temp dir");
    let (worker, _) =
        StorageWorker::open(StorageConfig::new(temp.path().join("qtimeout.db"))).expect("open");
    let handle = worker.handle();
    handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("migrate");

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);

    let h1 = handle.clone();
    let blocker = tokio::spawn(async move {
        h1.read(move |_| {
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
        .await
    });
    started_rx.await.expect("blocker active");

    let executed = Arc::new(AtomicBool::new(false));
    let executed_clone = Arc::clone(&executed);
    let short_queue_opts = RequestOptions {
        enqueue_wait: Duration::from_millis(50),
        queue_timeout: Duration::from_millis(25),
        execution_timeout: Duration::from_secs(2),
    };

    let h2 = handle.clone();
    let expiring = tokio::spawn(async move {
        h2.write_tx_with_options(short_queue_opts, move |tx| {
            executed_clone.store(true, Ordering::Release);
            tx.execute(
                "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('should-not-exist', 'x', 1);",
                [],
            )
            .expect("insert");
            Ok(())
        })
        .await
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    let _ = release_tx.send(());
    blocker.await.expect("join blocker").expect("blocker ok");

    let err = expiring
        .await
        .expect("join expiring")
        .expect_err("queued request must time out");
    assert!(matches!(err, StorageError::QueueTimeout { .. }));
    assert_eq!(err.code(), "UNAVAILABLE");
    assert!(
        !executed.load(Ordering::Acquire),
        "expired queued closure must never execute"
    );

    let count: i64 = handle
        .read(|conn| {
            Ok(conn
                .query_row("SELECT COUNT(*) FROM validation_scopes;", [], |r| r.get(0))
                .expect("count"))
        })
        .await
        .expect("read count");
    assert_eq!(count, 0);

    worker.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn execution_timeout_interrupts_long_query_and_rolls_back_atomically() {
    let temp = IsolatedTempDir::new("exec-timeout").expect("temp dir");
    let mut cfg = StorageConfig::new(temp.path().join("etimeout.db"));
    cfg.progress_handler_ops = 128;

    let (worker, _) = StorageWorker::open(cfg).expect("open");
    let handle = worker.handle();
    handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("migrate");

    let opts = RequestOptions {
        enqueue_wait: Duration::from_millis(200),
        queue_timeout: Duration::from_secs(2),
        execution_timeout: Duration::from_millis(40),
    };

    let err = handle
        .write_tx_with_options(opts, |tx| {
            tx.execute(
                "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('s-rollback', 'temp', 1);",
                [],
            )
            .expect("insert uncommitted row");

            // Heavy recursive CTE guaranteed to exceed 40ms and trigger progress_handler interrupt
            let res: Result<i64, rusqlite::Error> = tx.query_row(
                "WITH RECURSIVE spin(n) AS (
                    SELECT 1
                    UNION ALL
                    SELECT n + 1 FROM spin WHERE n < 500000000
                 )
                 SELECT SUM(n) FROM spin;",
                [],
                |row| row.get(0),
            );
            match res {
                Ok(v) => Ok(v),
                Err(rusqlite::Error::SqliteFailure(ffi, _))
                    if ffi.code == rusqlite::ErrorCode::OperationInterrupted =>
                {
                    Err(StorageError::Cancelled)
                }
                Err(other) => Err(StorageError::InvalidArgument(other.to_string())),
            }
        })
        .await
        .expect_err("runaway query must time out");

    assert!(
        matches!(err, StorageError::ExecutionTimeout { .. }),
        "expected ExecutionTimeout, got {err:?}"
    );
    assert_eq!(err.code(), "UNAVAILABLE");

    // Verify complete atomic rollback and healthy worker connection afterwards
    let health = handle.health_check().await.expect("health after timeout");
    assert!(health.is_autocommit);
    assert!(health.integrity_ok);

    let count: i64 = handle
        .read(|conn| {
            Ok(conn
                .query_row("SELECT COUNT(*) FROM validation_scopes;", [], |r| r.get(0))
                .expect("count"))
        })
        .await
        .expect("read count");
    assert_eq!(count, 0, "uncommitted row before timeout must roll back");

    worker.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn caller_cancellation_rolls_back_pre_commit_and_skips_queued_work() {
    let temp = IsolatedTempDir::new("cancel-precommit").expect("temp dir");
    let mut cfg = StorageConfig::new(temp.path().join("cancel.db"));
    cfg.progress_handler_ops = 128;

    let (worker, _) = StorageWorker::open(cfg).expect("open");
    let handle = worker.handle();
    handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("migrate");

    let (in_tx_send, in_tx_recv) = tokio::sync::oneshot::channel();
    let h_cancel = handle.clone();
    let task = tokio::spawn(async move {
        h_cancel
            .write_tx::<(), _>(|tx| {
                tx.execute(
                    "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('cancelled-scope', 'x', 1);",
                    [],
                )
                .expect("insert inside uncommitted tx");
                let _ = in_tx_send.send(());

                let _: Result<i64, rusqlite::Error> = tx.query_row(
                    "WITH RECURSIVE spin(n) AS (
                        SELECT 1
                        UNION ALL
                        SELECT n + 1 FROM spin WHERE n < 500000000
                     )
                     SELECT SUM(n) FROM spin;",
                    [],
                    |row| row.get(0),
                );
                Err(StorageError::Cancelled)
            })
            .await
    });

    in_tx_recv
        .await
        .expect("transaction inserted row and entered query");
    // Abort caller task mid-transaction before COMMIT
    task.abort();
    let _ = task.await;

    // Subsequent request waits behind worker cleanup and verifies 0 rows were committed
    let count: i64 = handle
        .read(|conn| {
            Ok(conn
                .query_row("SELECT COUNT(*) FROM validation_scopes;", [], |r| r.get(0))
                .expect("count"))
        })
        .await
        .expect("verify rollback after caller abort");
    assert_eq!(
        count, 0,
        "aborted pre-commit write must roll back completely"
    );

    let health = handle.health_check().await.expect("health");
    assert!(health.is_autocommit);
    assert!(health.integrity_ok);

    worker.shutdown().await.expect("shutdown");
}

async fn write_record_idempotent(
    handle: &mnemosyne_storage::StorageHandle,
    scope_id: &'static str,
    idem_key: &'static str,
    payload_hash: &'static str,
    record_id: &'static str,
    body: &'static str,
    post_commit_hook: Option<Box<dyn FnOnce() + Send>>,
) -> Result<(String, i64), StorageError> {
    let opts = handle.default_options();
    let closure = move |tx: &rusqlite::Transaction<'_>| -> Result<(String, i64), StorageError> {
        let existing: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT payload_hash, result_record_id, result_revision
                 FROM validation_idempotency
                 WHERE scope_id = ?1 AND operation = 'record_create' AND idempotency_key = ?2;",
                rusqlite::params![scope_id, idem_key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .ok();

        if let Some((stored_hash, stored_id, stored_rev)) = existing {
            if stored_hash != payload_hash {
                return Err(StorageError::Conflict(
                    "idempotency key reused with mismatched payload hash".to_owned(),
                ));
            }
            return Ok((stored_id, stored_rev));
        }

        tx.execute(
            "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
             VALUES (?1, ?2, 'idem-title', ?3, 1, 1000);",
            rusqlite::params![record_id, scope_id, body],
        )
        .expect("insert record");

        tx.execute(
            "INSERT INTO validation_revisions (record_id, revision, body, created_at_ms)
             VALUES (?1, 1, ?2, 1000);",
            rusqlite::params![record_id, body],
        )
        .expect("insert revision");

        tx.execute(
            "INSERT INTO validation_fts (record_id, scope_id, title, body)
             VALUES (?1, ?2, 'idem-title', ?3);",
            rusqlite::params![record_id, scope_id, body],
        )
        .expect("insert fts");

        tx.execute(
            "INSERT INTO validation_idempotency
                (scope_id, operation, idempotency_key, payload_hash, result_record_id, result_revision, created_at_ms)
             VALUES (?1, 'record_create', ?2, ?3, ?4, 1, 1000);",
            rusqlite::params![scope_id, idem_key, payload_hash, record_id],
        )
        .expect("insert idempotency");

        Ok((record_id.to_owned(), 1))
    };

    if let Some(hook) = post_commit_hook {
        handle
            .write_tx_with_post_commit_observer(opts, closure, hook)
            .await
    } else {
        handle.write_tx_with_options(opts, closure).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_commit_cancellation_preserves_commit_and_supports_idempotent_replay() {
    let temp = IsolatedTempDir::new("post-commit").expect("temp dir");
    let (worker, _) =
        StorageWorker::open(StorageConfig::new(temp.path().join("postcommit.db"))).expect("open");
    let handle = worker.handle();
    handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("migrate");

    handle
        .write_tx(|tx| {
            tx.execute(
                "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('p1', 'project-1', 1);",
                [],
            )
            .expect("insert scope");
            Ok(())
        })
        .await
        .expect("seed scope");

    let (committed_tx, committed_rx) = tokio::sync::oneshot::channel();
    let (caller_dropped_tx, caller_dropped_rx) = std::sync::mpsc::sync_channel::<()>(1);

    let h_first = handle.clone();
    let first_attempt = tokio::spawn(async move {
        write_record_idempotent(
            &h_first,
            "p1",
            "idem-001",
            "sha256:aaa111",
            "rec-100",
            "committed before disconnect",
            Some(Box::new(move || {
                let _ = committed_tx.send(());
                let _ = caller_dropped_rx.recv_timeout(Duration::from_secs(5));
            })),
        )
        .await
    });

    // Wait until SQLite COMMIT has genuinely finished on disk
    committed_rx.await.expect("commit point reached");
    // Cancel/abort caller task BEFORE response is delivered!
    first_attempt.abort();
    let _ = first_attempt.await;
    // Allow worker thread to attempt sending response to the now-closed receiver
    let _ = caller_dropped_tx.send(());

    // 1) Committed data MUST still exist in SQLite (never rolled back after COMMIT!)
    let persisted_count: i64 = handle
        .read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT COUNT(*) FROM validation_records WHERE record_id = 'rec-100';",
                    [],
                    |r| r.get(0),
                )
                .expect("count"))
        })
        .await
        .expect("check persisted record");
    assert_eq!(persisted_count, 1);

    // 2) Client retry with identical idempotency key + payload hash returns exact first result without duplicating
    let replayed = write_record_idempotent(
        &handle,
        "p1",
        "idem-001",
        "sha256:aaa111",
        "rec-999-unused",
        "committed before disconnect",
        None,
    )
    .await
    .expect("idempotent replay must succeed");
    assert_eq!(replayed, ("rec-100".to_owned(), 1));

    let total_records: i64 = handle
        .read(|conn| {
            Ok(conn
                .query_row("SELECT COUNT(*) FROM validation_records;", [], |r| r.get(0))
                .expect("count"))
        })
        .await
        .expect("count after replay");
    assert_eq!(
        total_records, 1,
        "idempotent replay must not duplicate records"
    );

    // 3) Reusing same idempotency key with DIFFERENT payload hash must fail with Conflict
    let conflict = write_record_idempotent(
        &handle,
        "p1",
        "idem-001",
        "sha256:different-payload",
        "rec-999",
        "mutated payload",
        None,
    )
    .await
    .expect_err("mismatched payload on same idempotency key must conflict");
    assert!(matches!(conflict, StorageError::Conflict(_)));
    assert_eq!(conflict.code(), "CONFLICT");

    worker.shutdown().await.expect("shutdown");
}

static BROKEN_V4_MIGRATIONS: &[Migration] = &[
    VALIDATION_MIGRATIONS[0],
    VALIDATION_MIGRATIONS[1],
    VALIDATION_MIGRATIONS[2],
    Migration {
        version: 4,
        name: "broken_ddl_and_dml_step",
        sql: "
            CREATE TABLE transient_v4_table (
                id TEXT PRIMARY KEY
            ) STRICT;

            UPDATE validation_records SET title = 'corrupted-by-failed-v4';

            -- Intentional invalid SQL statement after DDL + DML to verify full atomic rollback
            INSERT INTO nonexistent_table_triggering_rollback VALUES (1);
        ",
    },
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schema_migrations_rollback_on_failure_and_reject_future_versions() {
    let temp = IsolatedTempDir::new("migrations").expect("temp dir");
    let db_path = temp.path().join("mig.db");

    let (worker, _) = StorageWorker::open(StorageConfig::new(&db_path)).expect("open");
    let handle = worker.handle();

    // Seed the pre-identity schema and then upgrade it in-place.
    handle
        .migrate(&VALIDATION_MIGRATIONS[..2])
        .await
        .expect("legacy schema");
    let r1 = handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("initial migrate");
    assert_eq!(r1.current_version, 3);
    assert_eq!(r1.applied_versions, [3]);

    // Re-running the current migration sequence is a clean no-op.
    let r_idem = handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("idempotent migrate");
    assert_eq!(r_idem.initial_version, 3);
    assert_eq!(r_idem.current_version, 3);
    assert!(r_idem.applied_versions.is_empty());

    handle
        .write_tx(|tx| {
            tx.execute(
                "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('s1', 'safe', 1);",
                [],
            )
            .expect("scope");
            tx.execute(
                "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                 VALUES ('r1', 's1', 'original-title', 'historical-body', 1, 10);",
                [],
            )
            .expect("record");
            Ok(())
        })
        .await
        .expect("seed user data");

    // Verify that the failing migration rolls back its DDL and update.
    let mig_err = handle
        .migrate(BROKEN_V4_MIGRATIONS)
        .await
        .expect_err("broken v4 must fail");
    assert!(matches!(
        mig_err,
        StorageError::MigrationFailed { version: 4, .. }
    ));

    let (title, has_transient_table, ledger_max): (String, bool, u32) = handle
        .read(|conn| {
            let title: String = conn
                .query_row(
                    "SELECT title FROM validation_records WHERE record_id = 'r1';",
                    [],
                    |r| r.get(0),
                )
                .expect("read title");
            let has_table: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'transient_v4_table');",
                    [],
                    |r| r.get(0),
                )
                .expect("check table");
            let v: u32 = conn
                .query_row("SELECT MAX(version) FROM schema_migrations;", [], |r| {
                    r.get(0)
                })
                .expect("ledger max");
            Ok((title, has_table, v))
        })
        .await
        .expect("inspect state after failed migration");

    assert_eq!(
        title, "original-title",
        "DML inside failed migration must roll back"
    );
    assert!(
        !has_transient_table,
        "DDL inside failed migration must roll back"
    );
    assert_eq!(ledger_max, 3);

    let health = handle.health_check().await.expect("health after rollback");
    assert_eq!(health.user_version, 3);
    assert!(health.integrity_ok);

    // Simulate future schema version (e.g. database written by newer release v99)
    handle
        .write_tx(|tx| {
            tx.pragma_update(None, "user_version", 99)
                .expect("set future user_version");
            Ok(())
        })
        .await
        .expect("bump user_version");

    let unsupported = handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect_err("future user_version must fail fast");
    assert_eq!(
        unsupported,
        StorageError::UnsupportedSchemaVersion {
            found: 99,
            max_supported: 3
        }
    );
    assert_eq!(unsupported.code(), "UNSUPPORTED");

    worker.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn online_backup_and_restore_consistency_under_wal_and_concurrent_writes() {
    let temp = IsolatedTempDir::new("backup-restore").expect("temp dir");
    let live_path = temp.path().join("live.db");
    let raw_copy_path = temp.path().join("unsafe_raw_copy.db");
    let baseline_backup_path = temp.path().join("baseline_backup.db");
    let concurrent_backup_path = temp.path().join("concurrent_backup.db");
    let bogus_backup_path = temp.path().join("corrupt_backup.db");

    // Disable automatic WAL checkpointing so committed writes remain exclusively in live.db-wal
    let mut cfg = StorageConfig::new(&live_path);
    cfg.wal_autocheckpoint_pages = 0;

    let (worker, _) = StorageWorker::open(cfg).expect("open live worker");
    let handle = worker.handle();
    handle
        .migrate(VALIDATION_MIGRATIONS)
        .await
        .expect("migrate");

    handle
        .write_tx(|tx| {
            tx.execute(
                "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('s1', 'main', 1);",
                [],
            )
            .expect("scope");
            for i in 0..25_u32 {
                let rec_id = format!("base-{i:03}");
                let body = format!("baseline uncheckpointed WAL payload #{i:03} 在线备份一致性");
                tx.execute(
                    "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                     VALUES (?1, 's1', 'base', ?2, 1, ?3);",
                    rusqlite::params![rec_id, body, i],
                )
                .expect("record");
                tx.execute(
                    "INSERT INTO validation_revisions (record_id, revision, body, created_at_ms)
                     VALUES (?1, 1, ?2, ?3);",
                    rusqlite::params![rec_id, body, i],
                )
                .expect("revision");
                tx.execute(
                    "INSERT INTO validation_fts (record_id, scope_id, title, body)
                     VALUES (?1, 's1', 'base', ?2);",
                    rusqlite::params![rec_id, body],
                )
                .expect("fts");
            }
            Ok(())
        })
        .await
        .expect("insert 25 uncheckpointed records");

    // Empirically verify ADR-003 warning: copying ONLY live.db without -wal misses uncheckpointed data,
    // whereas Online Backup API captures 100% of committed WAL state into a standalone file.
    fs::copy(&live_path, &raw_copy_path).expect("copy main db file only");
    let raw_conn = rusqlite::Connection::open(&raw_copy_path).expect("open raw copy");
    let raw_has_records_table: bool = raw_conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='validation_records');",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let raw_count: i64 = if raw_has_records_table {
        raw_conn
            .query_row("SELECT COUNT(*) FROM validation_records;", [], |r| r.get(0))
            .unwrap_or(0)
    } else {
        0
    };
    drop(raw_conn);
    assert!(
        raw_count < 25,
        "uncheckpointed WAL frames should not all be present in raw main-file copy"
    );

    let bstats = handle
        .online_backup(&baseline_backup_path, 16)
        .await
        .expect("online backup of uncheckpointed WAL db");
    assert!(bstats.pagecount > 0);
    assert!(bstats.bytes_on_disk > 0);

    // Concurrent multi-step online backup while active multi-table + FTS5 writes are committing
    let writer_handle = handle.clone();
    let writer_task = tokio::spawn(async move {
        for i in 0..40_u32 {
            let rec_id = format!("live-concurrent-{i:03}");
            let body = format!("concurrent write transaction #{i:03} with FTS5 and revision");
            writer_handle
                .write_tx(move |tx| {
                    tx.execute(
                        "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                         VALUES (?1, 's1', 'concurrent', ?2, 1, 5000);",
                        rusqlite::params![rec_id, body],
                    )
                    .expect("rec");
                    tx.execute(
                        "INSERT INTO validation_revisions (record_id, revision, body, created_at_ms)
                         VALUES (?1, 1, ?2, 5000);",
                        rusqlite::params![rec_id, body],
                    )
                    .expect("rev");
                    tx.execute(
                        "INSERT INTO validation_fts (record_id, scope_id, title, body)
                         VALUES (?1, 's1', 'concurrent', ?2);",
                        rusqlite::params![rec_id, body],
                    )
                    .expect("fts");
                    Ok(())
                })
                .await
                .expect("concurrent write_tx");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });

    let concurrent_stats = handle
        .online_backup_concurrent(&concurrent_backup_path, 2, Duration::from_millis(2))
        .await
        .expect("concurrent chunked online backup");
    writer_task.await.expect("writer task completed");
    assert!(concurrent_stats.steps_executed >= 1);

    // Verify concurrent backup snapshot has zero torn multi-table transactions and valid FTS5 index
    let (snap_worker, _) =
        StorageWorker::open(StorageConfig::new(&concurrent_backup_path)).expect("open snapshot");
    let snap_handle = snap_worker.handle();
    let snap_health = snap_handle.health_check().await.expect("snapshot health");
    assert!(snap_health.integrity_ok);
    assert_eq!(snap_health.foreign_key_violations, 0);

    let (rec_cnt, rev_cnt, fts_cnt): (i64, i64, i64) = snap_handle
        .read(|conn| {
            conn.execute(
                "INSERT INTO validation_fts(validation_fts) VALUES('integrity-check');",
                [],
            )
            .expect("FTS5 integrity-check must pass on concurrent backup");
            let r1: i64 = conn
                .query_row("SELECT COUNT(*) FROM validation_records;", [], |r| r.get(0))
                .expect("rec_cnt");
            let r2: i64 = conn
                .query_row("SELECT COUNT(*) FROM validation_revisions;", [], |r| {
                    r.get(0)
                })
                .expect("rev_cnt");
            let r3: i64 = conn
                .query_row("SELECT COUNT(*) FROM validation_fts;", [], |r| r.get(0))
                .expect("fts_cnt");
            Ok((r1, r2, r3))
        })
        .await
        .expect("verify cross-table consistency");
    assert_eq!(rec_cnt, rev_cnt, "no torn record/revision transactions");
    assert_eq!(rec_cnt, fts_cnt, "no torn record/FTS5 transactions");
    assert!((25..=65).contains(&rec_cnt));
    snap_worker.shutdown().await.expect("shutdown snap worker");

    // Reject corrupt backup file BEFORE modifying live DB
    fs::write(&bogus_backup_path, b"not a valid sqlite3 file header").expect("write bogus file");
    let bad_restore = handle.restore_from_backup(&bogus_backup_path).await;
    assert!(bad_restore.is_err(), "corrupt backup must be rejected");

    // Live DB still has all 65 rows untouched after rejected restore
    let before_restore_cnt: i64 = handle
        .read(|conn| {
            Ok(conn
                .query_row("SELECT COUNT(*) FROM validation_records;", [], |r| r.get(0))
                .expect("cnt"))
        })
        .await
        .expect("cnt");
    assert_eq!(before_restore_cnt, 65);

    // Restore baseline_backup_path (25 rows) into live DB and verify consistency + WAL continuity
    let restored_health = handle
        .restore_from_backup(&baseline_backup_path)
        .await
        .expect("restore baseline backup");
    assert!(restored_health.integrity_ok);
    assert_eq!(restored_health.journal_mode, "wal");
    assert!(restored_health.foreign_keys_enabled);

    let after_restore_hits: i64 = handle
        .read(|conn| {
            conn.execute(
                "INSERT INTO validation_fts(validation_fts) VALUES('integrity-check');",
                [],
            )
            .expect("fts integrity after restore");
            Ok(conn
                .query_row(
                    "SELECT COUNT(*) FROM validation_fts WHERE validation_fts MATCH '\"在线备份一致性\"';",
                    [],
                    |r| r.get(0),
                )
                .expect("fts query after restore"))
        })
        .await
        .expect("query restored fts");
    assert_eq!(after_restore_hits, 25);

    worker.shutdown().await.expect("shutdown live worker");
}
