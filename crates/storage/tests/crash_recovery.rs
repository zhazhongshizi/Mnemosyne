use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use mnemosyne_storage::{
    IsolatedTempDir, StorageConfig, StorageWorker, VALIDATION_MIGRATIONS, apply_migrations,
    configure_connection,
};
use rusqlite::{Connection, TransactionBehavior};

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
