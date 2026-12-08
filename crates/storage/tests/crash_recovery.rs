use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use mnemosyne_protocol::{
    CredentialBackendKind,
    identity::{CredentialId, MemoryId, PrincipalId, ProjectId, Scope},
    memory::{ChangeMemoryState, CreateMemory, MemoryContent, MemoryKind, SearchMemory},
};
use mnemosyne_storage::{
    DAEMON_BOOTSTRAP_MIGRATIONS, IsolatedTempDir, StorageConfig, StorageError, StorageWorker,
    VALIDATION_MIGRATIONS, apply_migrations, configure_connection,
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const CRASH_CHILD_ENV_DB: &str = "MNEMOSYNE_PHASE1A_CRASH_DB";

struct KillChildGuard(Option<Child>);

impl Drop for KillChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Child helper invoked in a separate OS process via `std::env::current_exe()` with argv (no shell).
/// When `cargo test` runs normally without `MNEMOSYNE_PHASE1A_CRASH_DB`, this test is a fast no-op.
#[test]
fn crash_child_helper_entrypoint() {
    let Some(db_os) = env::var_os(CRASH_CHILD_ENV_DB) else {
        return;
    };
    let db_path = PathBuf::from(db_os);

    let mut conn = Connection::open(&db_path).expect("child open db");
    // Disable WAL autocheckpoint so committed transactions reside ONLY in the -wal file!
    configure_connection(&conn, Duration::from_secs(5), 0).expect("child configure");
    apply_migrations(&mut conn, VALIDATION_MIGRATIONS).expect("child migrate");

    // Commit 20 valid baseline rows + revisions + FTS5 entries into -wal
    {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin committed tx");
        tx.execute(
            "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('crash-scope', 'wal-test', 1);",
            [],
        )
        .expect("insert scope");
        for i in 0..20_u32 {
            let rec_id = format!("committed-{i:02}");
            let body = format!("durable committed WAL payload #{i:02} 崩溃恢复已提交记录");
            tx.execute(
                "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                 VALUES (?1, 'crash-scope', 'ok', ?2, 1, ?3);",
                rusqlite::params![rec_id, body, i],
            )
            .expect("insert committed record");
            tx.execute(
                "INSERT INTO validation_revisions (record_id, revision, body, created_at_ms)
                 VALUES (?1, 1, ?2, ?3);",
                rusqlite::params![rec_id, body, i],
            )
            .expect("insert committed revision");
            tx.execute(
                "INSERT INTO validation_fts (record_id, scope_id, title, body)
                 VALUES (?1, 'crash-scope', 'ok', ?2);",
                rusqlite::params![rec_id, body],
            )
            .expect("insert committed fts");
        }
        tx.commit().expect("commit baseline WAL frames");
    }

    // Force small page cache and start an UNCOMMITTED write transaction, flushing dirty pages
    // into -wal before forcible OS process termination (SIGKILL / TerminateProcess).
    conn.pragma_update(None, "cache_size", 1)
        .expect("shrink cache_size");
    let uncommitted_tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin uncommitted tx");
    let large_blob = "X".repeat(2048);
    for i in 0..60_u32 {
        let rec_id = format!("uncommitted-spilled-{i:02}");
        let body = format!("uncommitted dirty frame #{i:02} {large_blob}");
        uncommitted_tx
            .execute(
                "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                 VALUES (?1, 'crash-scope', 'dirty', ?2, 1, 9999);",
                rusqlite::params![rec_id, body],
            )
            .expect("insert uncommitted row");
    }
    let _ = uncommitted_tx.cache_flush();

    println!("MNEMOSYNE_CRASH_CHILD_READY");
    std::io::stdout().flush().expect("flush ready line");

    // Hold uncommitted_tx open without running Drop while parent kills this OS process.
    // Bounded 15s fallback prevents orphan processes if the parent test runner dies unexpectedly.
    thread::sleep(Duration::from_secs(15));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn database_recovers_cleanly_after_forcible_process_termination() {
    let temp = IsolatedTempDir::new("crash-recovery").expect("temp dir");
    let db_path = temp.path().join("crash_target.db");
    let wal_path = temp.path().join("crash_target.db-wal");

    let exe = env::current_exe().expect("resolve current test executable");
    let mut child = Command::new(exe)
        .args(["--exact", "crash_child_helper_entrypoint", "--nocapture"])
        .env(CRASH_CHILD_ENV_DB, &db_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn crash helper child process");

    let stdout = child.stdout.take().expect("capture child stdout");
    let mut guard = KillChildGuard(Some(child));

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut saw_ready = false;
    while reader.read_line(&mut line).expect("read child stdout") > 0 {
        if line.contains("MNEMOSYNE_CRASH_CHILD_READY") {
            saw_ready = true;
            break;
        }
        line.clear();
    }
    assert!(
        saw_ready,
        "child process did not reach uncommitted WAL state"
    );

    // Forcibly terminate child process (TerminateProcess on Windows, SIGKILL on Unix/macOS)
    // so neither Rust Drop nor sqlite3_close runs!
    let mut killed_child = guard.0.take().expect("take child");
    killed_child.kill().expect("forcibly kill child process");
    let exit_status = killed_child.wait().expect("wait for killed child");
    assert!(
        !exit_status.success(),
        "killed child process must exit abnormally"
    );

    let wal_bytes_before_recovery = fs::metadata(&wal_path)
        .expect("active -wal file must exist after abnormal termination")
        .len();
    assert!(
        wal_bytes_before_recovery > 0,
        "-wal must contain uncheckpointed and spilled frames before recovery"
    );

    // Open fresh StorageWorker on the crashed database and verify automatic WAL recovery
    let (worker, _) =
        StorageWorker::open(StorageConfig::new(&db_path)).expect("open worker for recovery");
    let handle = worker.handle();

    let health = handle
        .health_check()
        .await
        .expect("post-crash integrity & FK check");
    assert!(health.integrity_ok);
    assert_eq!(health.foreign_key_violations, 0);
    assert!(health.is_autocommit);

    let (committed_count, spilled_count, fts_count): (i64, i64, i64) = handle
        .read(|conn| {
            conn.execute(
                "INSERT INTO validation_fts(validation_fts) VALUES('integrity-check');",
                [],
            )
            .expect("FTS5 integrity check after crash recovery");

            let c_ok: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM validation_records WHERE record_id LIKE 'committed-%';",
                    [],
                    |r| r.get(0),
                )
                .expect("count committed");
            let c_dirty: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM validation_records WHERE record_id LIKE 'uncommitted-spilled-%';",
                    [],
                    |r| r.get(0),
                )
                .expect("count spilled");
            let c_fts: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM validation_fts WHERE validation_fts MATCH '\"崩溃恢复已提交记录\"';",
                    [],
                    |r| r.get(0),
                )
                .expect("count fts");
            Ok((c_ok, c_dirty, c_fts))
        })
        .await
        .expect("inspect recovered rows");

    assert_eq!(
        committed_count, 20,
        "all 20 uncheckpointed committed WAL records must survive process crash"
    );
    assert_eq!(
        spilled_count, 0,
        "all 60 uncommitted spilled WAL records must roll back on recovery"
    );
    assert_eq!(fts_count, 20);

    // Confirm database accepts subsequent writes cleanly after crash recovery
    handle
        .write_tx(|tx| {
            tx.execute(
                "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                 VALUES ('post-recovery-01', 'crash-scope', 'recovered', 'fresh write after crash', 1, 10000);",
                [],
            )
            .expect("insert post-recovery row");
            Ok(())
        })
        .await
        .expect("write after crash recovery");

    worker.shutdown().await.expect("clean shutdown");
}

const PURGE_FIXTURE_ENV: &str = "MNEMOSYNE_SYNTHETIC_PENDING_PURGE_DIR";
const PURGE_DB: &str = "pending-purge.db";
const PURGE_SETUP: &str = "pending-purge-setup.json";
const PURGE_COMMITTED_WITH_PENDING_WAL: i32 = 74;
const FIXTURE_VERIFIER: [u8; 32] = [31; 32];

#[derive(Deserialize, Serialize)]
struct PendingPurgeSetup {
    admin: PrincipalId,
    project: ProjectId,
    target: MemoryId,
    control: MemoryId,
    credential: CredentialId,
}

fn synthetic_memory(project_id: ProjectId, key: &str, body: &str) -> CreateMemory {
    CreateMemory {
        project_id,
        idempotency_key: key.to_owned(),
        write_generation: None,
        kind: MemoryKind::Project,
        content: MemoryContent {
            title: "Process interruption fixture".to_owned(),
            body: body.to_owned(),
            tags: vec![],
            evidence_ref: None,
        },
    }
}

#[tokio::test]
#[ignore = "child of committed_purge_remains_reconcilable_after_process_exit"]
async fn pending_purge_child_entrypoint() {
    let dir = PathBuf::from(env::var_os(PURGE_FIXTURE_ENV).expect("fixture directory"));
    let name = dir.file_name().and_then(|leaf| leaf.to_str()).unwrap();
    assert!(Uuid::parse_str(name.strip_prefix("mnemosyne-purge-restart-").unwrap()).is_ok());
    assert_eq!(
        dir.parent().unwrap().canonicalize().unwrap(),
        env::temp_dir().canonicalize().unwrap()
    );
    assert!(fs::symlink_metadata(&dir).unwrap().file_type().is_dir());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    let db_path = dir.join(PURGE_DB);
    fs::File::create_new(&db_path).unwrap();

    let (worker, _) = StorageWorker::open(StorageConfig::new(&db_path)).unwrap();
    let storage = worker.handle();
    storage.migrate(DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
    let admin = storage.initialize_admin_principal().await.unwrap();
    let project = storage
        .create_project(admin, "Synthetic".to_owned())
        .await
        .unwrap()
        .project_id;
    let (principal, _) = storage.create_agent(admin).await.unwrap();
    storage
        .set_project_grant(admin, principal, project, Some(Scope::Write))
        .await
        .unwrap();
    let credential = CredentialId(Uuid::new_v4());
    storage
        .record_agent_credential(
            admin,
            principal,
            credential,
            FIXTURE_VERIFIER,
            CredentialBackendKind::ProtectedSecretFile,
            600,
        )
        .await
        .unwrap();
    let agent = storage
        .authenticate_agent(credential, FIXTURE_VERIFIER)
        .await
        .unwrap()
        .unwrap();
    let target = storage
        .create_memory(
            agent,
            synthetic_memory(project, "purge-target", "uniquepurgemarker"),
        )
        .await
        .unwrap();
    let control = storage
        .create_memory(
            agent,
            synthetic_memory(project, "purge-control", "survivingcontrolmarker"),
        )
        .await
        .unwrap();
    let deleted = storage
        .delete_memory(
            agent,
            ChangeMemoryState {
                project_id: project,
                memory_id: target.memory_id,
                expected_revision: target.revision,
                idempotency_key: "delete-target".to_owned(),
                write_generation: None,
                reason: "Explicit synthetic cleanup".to_owned(),
            },
        )
        .await
        .unwrap();

    // Save only pre-call lookup inputs, not a success receipt or returned tombstone.
    let setup = serde_json::to_vec(&PendingPurgeSetup {
        admin,
        project,
        target: target.memory_id,
        control: control.memory_id,
        credential,
    })
    .unwrap();
    fs::write(dir.join(PURGE_SETUP), setup).unwrap();
    let before = storage.checkpoint_truncate().await.unwrap();
    assert_eq!((before.busy, before.log_frames), (0, 0));
    storage
        .read(|conn| {
            conn.busy_timeout(Duration::from_millis(25))
                .map_err(|e| StorageError::Io(e.to_string()))
        })
        .await
        .unwrap();
    let reader = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .unwrap();
    reader.execute_batch("BEGIN DEFERRED;").unwrap();
    let rows = reader
        .query_row("SELECT count(*) FROM memories", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(rows, 2);

    storage
        .purge_deleted_memory(admin, project, target.memory_id, deleted.revision, 0)
        .await
        .unwrap();
    let pending = storage.checkpoint_truncate().await.unwrap();
    assert_ne!(
        pending.busy, 0,
        "ordinary reader should leave WAL maintenance pending"
    );
    assert!(pending.log_frames > 0);
    // Do not stop gracefully, return the business result, or drop either handle.
    // The process exit models interruption, not power loss or filesystem failure.
    std::process::exit(PURGE_COMMITTED_WITH_PENDING_WAL);
}

#[tokio::test]
async fn committed_purge_remains_reconcilable_after_process_exit() {
    let temp = IsolatedTempDir::new("purge-restart").unwrap();
    // Resolve only the directory just created by this fixture before appending
    // any leaf. Some systems expose their temp root through an ancestor alias.
    let fixture_dir = temp.path().canonicalize().unwrap();
    let child = Command::new(env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "pending_purge_child_entrypoint",
            "--nocapture",
        ])
        .env(PURGE_FIXTURE_ENV, &fixture_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut guard = KillChildGuard(Some(child));
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = guard.0.as_mut().unwrap().try_wait().unwrap() {
            let _ = guard.0.take();
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "synthetic Purge child did not exit"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(PURGE_COMMITTED_WITH_PENDING_WAL));
    assert!(
        fs::metadata(fixture_dir.join(format!("{PURGE_DB}-wal")))
            .unwrap()
            .len()
            > 0
    );

    let setup: PendingPurgeSetup =
        serde_json::from_slice(&fs::read(fixture_dir.join(PURGE_SETUP)).unwrap()).unwrap();
    let (worker, _) = StorageWorker::open(StorageConfig::new(fixture_dir.join(PURGE_DB))).unwrap();
    let store = worker.handle();
    let health = store.health_check().await.unwrap();
    assert!(health.integrity_ok);
    assert_eq!(health.foreign_key_violations, 0);
    let tombstone = store
        .memory_purge_status(setup.project, setup.target)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            tombstone.project_id,
            tombstone.memory_id,
            tombstone.actor_id
        ),
        (setup.project, setup.target, setup.admin)
    );
    let agent = store
        .authenticate_agent(setup.credential, FIXTURE_VERIFIER)
        .await
        .unwrap()
        .unwrap();
    for (query, expected) in [
        ("uniquepurgemarker", vec![]),
        ("survivingcontrolmarker", vec![setup.control]),
    ] {
        let found = store
            .search_memories(
                agent,
                SearchMemory {
                    project_id: setup.project,
                    query: query.to_owned(),
                    limit: None,
                    cursor: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            found
                .items
                .iter()
                .map(|item| item.memory_id)
                .collect::<Vec<_>>(),
            expected
        );
    }
    let state = store.read(move |conn| {
        conn.query_row(
            "SELECT (SELECT count(*) FROM memories WHERE project_id = ?1 AND memory_id = ?2),
                    (SELECT count(*) FROM memory_revisions WHERE project_id = ?1 AND memory_id = ?2),
                    (SELECT count(*) FROM memory_search_rows WHERE project_id = ?1 AND memory_id = ?2),
                    (SELECT count(*) FROM memory_write_receipts WHERE project_id = ?1 AND memory_id = ?2),
                    (SELECT count(*) FROM memory_audit_events WHERE project_id = ?1 AND memory_id = ?2
                      AND operation = 'memory_purge')",
            params![setup.project.0.to_string(), setup.target.0.to_string()],
            |row| Ok([row.get::<_, i64>(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?]),
        ).map_err(|e| StorageError::Io(e.to_string()))
    }).await.unwrap();
    assert_eq!(state, [0, 0, 0, 0, 1]);
    assert!(matches!(
        store
            .create_memory(
                agent,
                synthetic_memory(setup.project, "purge-target", "uniquepurgemarker")
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    let after = store.checkpoint_truncate().await.unwrap();
    assert_eq!(
        (after.busy, after.log_frames, after.checkpointed_frames),
        (0, 0, 0)
    );
    assert_eq!(
        store
            .memory_purge_status(setup.project, setup.target)
            .await
            .unwrap(),
        Some(tombstone)
    );
    worker.shutdown().await.unwrap();
}
