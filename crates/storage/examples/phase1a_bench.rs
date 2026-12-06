use std::time::{Duration, Instant};

use mnemosyne_storage::{
    BackupStats, IsolatedTempDir, SqliteCapabilities, StorageConfig, StorageWorker,
    VALIDATION_MIGRATIONS,
    fts_eval::{FullTextValidationReport, run_full_text_validation},
};
use serde::Serialize;

#[derive(Serialize)]
struct WorkerBenchSummary {
    sequential_write_count: usize,
    sequential_write_mean_us: f64,
    sequential_write_p50_us: u64,
    sequential_write_p95_us: u64,
    concurrent_read_count: usize,
    concurrent_read_elapsed_us: u64,
    online_backup: BackupStats,
    restore_elapsed_us: u64,
}

#[derive(Serialize)]
struct Phase1ABenchOutput {
    target_os: &'static str,
    target_arch: &'static str,
    capabilities: SqliteCapabilities,
    worker: WorkerBenchSummary,
    fts: FullTextValidationReport,
}

fn percentile_us(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() * pct).saturating_sub(1)) / 100;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let temp = IsolatedTempDir::new("phase1a-bench")?;

    // 1. Worker + WAL + Online Backup + Restore micro-benchmark
    let worker_db = temp.path().join("worker_bench.db");
    let backup_db = temp.path().join("worker_bench_backup.db");
    let (worker, capabilities) = StorageWorker::open(StorageConfig::new(&worker_db))?;
    let handle = worker.handle();
    handle.migrate(VALIDATION_MIGRATIONS).await?;

    handle
        .write_tx(|tx| {
            tx.execute(
                "INSERT INTO validation_scopes (scope_id, label, created_at_ms) VALUES ('bench', 'Phase 1A', 1);",
                [],
            )
            .map_err(|e| mnemosyne_storage::StorageError::InvalidArgument(e.to_string()))?;
            Ok(())
        })
        .await?;

    let write_count = 200_usize;
    let mut write_samples = Vec::with_capacity(write_count);
    for i in 0..write_count {
        let rec_id = format!("w-{i:04}");
        let body =
            format!("Phase 1A worker write sample #{i:04} 验证专用线程事务延迟与 FTS5 同步更新");
        let t0 = Instant::now();
        handle
            .write_tx(move |tx| {
                tx.execute(
                    "INSERT INTO validation_records (record_id, scope_id, title, body, current_revision, updated_at_ms)
                     VALUES (?1, 'bench', 'bench-title', ?2, 1, 1000);",
                    rusqlite::params![rec_id, body],
                )
                .map_err(|e| mnemosyne_storage::StorageError::InvalidArgument(e.to_string()))?;
                tx.execute(
                    "INSERT INTO validation_revisions (record_id, revision, body, created_at_ms)
                     VALUES (?1, 1, ?2, 1000);",
                    rusqlite::params![rec_id, body],
                )
                .map_err(|e| mnemosyne_storage::StorageError::InvalidArgument(e.to_string()))?;
                tx.execute(
                    "INSERT INTO validation_fts (record_id, scope_id, title, body)
                     VALUES (?1, 'bench', 'bench-title', ?2);",
                    rusqlite::params![rec_id, body],
                )
                .map_err(|e| mnemosyne_storage::StorageError::InvalidArgument(e.to_string()))?;
                Ok(())
            })
            .await?;
        write_samples.push(u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    write_samples.sort_unstable();
    let write_sum: u128 = write_samples.iter().copied().map(u128::from).sum();
    let sequential_write_mean_us = (write_sum as f64) / (write_samples.len() as f64);
    let sequential_write_p50_us = percentile_us(&write_samples, 50);
    let sequential_write_p95_us = percentile_us(&write_samples, 95);

    // 8 concurrent readers x 50 point/FTS reads = 400 bounded-channel read operations
    let read_t0 = Instant::now();
    let mut readers = Vec::with_capacity(8);
    for task_idx in 0..8_usize {
        let h = handle.clone();
        readers.push(tokio::spawn(async move {
            for step in 0..50_usize {
                let target_id = format!("w-{:04}", (task_idx * 17 + step) % write_count);
                let found: i64 = h
                    .read(move |conn| {
                        conn.query_row(
                            "SELECT current_revision FROM validation_records WHERE record_id = ?1;",
                            [target_id],
                            |r| r.get(0),
                        )
                        .map_err(|e| {
                            mnemosyne_storage::StorageError::InvalidArgument(e.to_string())
                        })
                    })
                    .await?;
                assert_eq!(found, 1);
            }
            Ok::<(), mnemosyne_storage::StorageError>(())
        }));
    }
    for r in readers {
        r.await??;
    }
    let concurrent_read_elapsed_us =
        u64::try_from(read_t0.elapsed().as_micros()).unwrap_or(u64::MAX);

    let online_backup = handle.online_backup(&backup_db, 128).await?;
    let restore_t0 = Instant::now();
    let restored_health = handle.restore_from_backup(&backup_db).await?;
    let restore_elapsed_us = u64::try_from(restore_t0.elapsed().as_micros()).unwrap_or(u64::MAX);
    assert!(restored_health.integrity_ok);
    worker.shutdown().await?;

    // 2. Full-text evaluation: 36 curated docs + 1,224 scaled docs (36 + 33 * 36) x 15 timed iterations
    let fts_dir = temp.path().join("fts");
    std::fs::create_dir_all(&fts_dir)?;
    let fts = run_full_text_validation(&fts_dir, 33, 15)?;

    // Enforce deterministic cross-platform retrieval invariants in --release CI too
    let hybrid = fts
        .overall_metrics
        .iter()
        .find(|m| m.strategy.slug() == "hybrid_trigram_fallback")
        .ok_or("missing hybrid metrics")?;
    assert_eq!(hybrid.exact_match_queries, 33);
    assert_eq!(hybrid.micro_recall, 1.0);
    assert_eq!(hybrid.micro_precision, 1.0);

    let _ = Duration::from_secs(0);
    let out = Phase1ABenchOutput {
        target_os: std::env::consts::OS,
        target_arch: std::env::consts::ARCH,
        capabilities,
        worker: WorkerBenchSummary {
            sequential_write_count: write_count,
            sequential_write_mean_us,
            sequential_write_p50_us,
            sequential_write_p95_us,
            concurrent_read_count: 400,
            concurrent_read_elapsed_us,
            online_backup,
            restore_elapsed_us,
        },
        fts,
    };

    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}
