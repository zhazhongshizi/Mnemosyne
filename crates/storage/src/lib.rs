#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod backup;
mod clock;
pub mod clock_recovery;
pub mod error;
pub mod fts_eval;
pub mod memory;
pub mod migration;
pub mod pragma;
#[cfg(test)]
mod recovery_candidate;
mod recovery_header;
mod replay_guard;
pub mod temp_dir;
pub mod worker;
mod write_guard;

pub use backup::BackupStats;
pub use error::StorageError;
pub use migration::{
    CURRENT_DAEMON_SCHEMA_VERSION, DAEMON_BOOTSTRAP_MIGRATIONS, Migration, MigrationReport,
    PREVIOUS_DAEMON_SCHEMA_VERSION, VALIDATION_MIGRATIONS, apply_migrations,
};
pub use pragma::{
    HealthReport, SqliteCapabilities, WalCheckpointStats, configure_connection, inspect_health,
    wal_checkpoint_truncate,
};
pub use recovery_header::is_managed_recovery_database;
pub use temp_dir::IsolatedTempDir;
pub use worker::{RequestOptions, StorageConfig, StorageHandle, StorageWorker};
mod agent_issuance;
pub mod identity;
pub use agent_issuance::AgentIssuancePlan;
pub use write_guard::overview::ResumeReader;
pub use write_guard::reader::readers;
pub use write_guard::reader::{
    CommitReaderReissue, CommittedReissueInfo, OfflinePrecheckOutcome, PreparedReissueInfo,
    ReaderTarget, ReissueStatusInfo, precheck_offline_resume_readonly, workspace_proof_hex,
};
