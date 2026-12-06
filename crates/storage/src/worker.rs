use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle, ThreadId},
    time::{Duration, Instant},
};

use rusqlite::{Connection, Transaction, TransactionBehavior};
use tokio::sync::{mpsc, oneshot};

use crate::{
    backup::{
        BackupStats, backup_connection_to_file, backup_readonly_concurrent,
        restore_connection_from_file,
    },
    error::StorageError,
    migration::{Migration, MigrationReport, apply_migrations},
    pragma::{
        HealthReport, SqliteCapabilities, WalCheckpointStats, canonical_db_identity,
        configure_connection, inspect_health, wal_checkpoint_truncate,
    },
};

static ACTIVE_DB_OWNERS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct DbOwnershipGuard {
    canonical_path: PathBuf,
}

impl DbOwnershipGuard {
    fn acquire(canonical_path: PathBuf) -> Result<Self, StorageError> {
        let mut set = ACTIVE_DB_OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !set.insert(canonical_path.clone()) {
            return Err(StorageError::DatabaseAlreadyOwned(canonical_path));
        }
        Ok(Self { canonical_path })
    }
}

impl Drop for DbOwnershipGuard {
    fn drop(&mut self) {
        let mut set = ACTIVE_DB_OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        set.remove(&self.canonical_path);
    }
}

/// Configuration for the dedicated single-writer SQLite worker thread (ADR-003).
#[derive(Debug, Clone)]
pub struct StorageConfig {
    pub db_path: PathBuf,
    pub queue_capacity: usize,
    pub busy_timeout: Duration,
    pub default_queue_timeout: Duration,
    pub default_execution_timeout: Duration,
    pub wal_autocheckpoint_pages: u32,
    pub progress_handler_ops: i32,
}

impl StorageConfig {
    pub fn new(db_path: impl Into<PathBuf>) -> Self {
        Self {
            db_path: db_path.into(),
            queue_capacity: 32,
            busy_timeout: Duration::from_secs(5),
            default_queue_timeout: Duration::from_secs(2),
            default_execution_timeout: Duration::from_secs(5),
            wal_autocheckpoint_pages: 1_000,
            progress_handler_ops: 256,
        }
    }
}

/// Per-request queueing, backpressure, and execution deadline controls.
#[derive(Debug, Clone, Copy)]
pub struct RequestOptions {
    /// Maximum duration to wait for a free channel slot (`Duration::ZERO` = fail fast with `Backpressure`).
    pub enqueue_wait: Duration,
    /// Maximum total duration a request may wait in the bounded queue before execution starts.
    pub queue_timeout: Duration,
    /// Maximum wall-clock duration allowed for SQLite statement execution once dequeued.
    pub execution_timeout: Duration,
}

impl RequestOptions {
    pub fn immediate_backpressure(queue_timeout: Duration, execution_timeout: Duration) -> Self {
        Self {
            enqueue_wait: Duration::ZERO,
            queue_timeout,
            execution_timeout,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbortReason {
    Cancelled,
    Timeout,
}

struct ActiveExecution {
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    in_commit: bool,
    abort_reason: Option<AbortReason>,
}

struct ExecutionGate {
    slot: Mutex<Option<ActiveExecution>>,
}

impl ExecutionGate {
    fn new() -> Self {
        Self {
            slot: Mutex::new(None),
        }
    }

    fn activate(&self, cancelled: Arc<AtomicBool>, deadline: Instant) {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(ActiveExecution {
            cancelled,
            deadline,
            in_commit: false,
            abort_reason: None,
        });
    }

    /// Invoked synchronously by SQLite's `progress_handler` on the worker thread.
    fn should_interrupt(&self) -> bool {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(active) = guard.as_mut() else {
            return false;
        };
        if active.in_commit {
            return false;
        }
        if active.cancelled.load(Ordering::Acquire) {
            active.abort_reason = Some(AbortReason::Cancelled);
            return true;
        }
        if Instant::now() >= active.deadline {
            active.abort_reason = Some(AbortReason::Timeout);
            return true;
        }
        false
    }

    /// Transitions atomically into the commit phase so `COMMIT` itself is never mid-interrupted,
    /// or returns the pre-commit abort reason if cancellation/timeout already occurred.
    fn try_enter_commit(&self) -> Result<(), AbortReason> {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = guard.as_mut() {
            if let Some(reason) = active.abort_reason {
                return Err(reason);
            }
            if active.cancelled.load(Ordering::Acquire) {
                active.abort_reason = Some(AbortReason::Cancelled);
                return Err(AbortReason::Cancelled);
            }
            if Instant::now() >= active.deadline {
                active.abort_reason = Some(AbortReason::Timeout);
                return Err(AbortReason::Timeout);
            }
            active.in_commit = true;
        }
        Ok(())
    }

    fn deactivate(&self) -> Option<AbortReason> {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.take().and_then(|s| s.abort_reason)
    }
}

struct RequestMeta {
    enqueued_at: Instant,
    queue_deadline: Instant,
    execution_timeout: Duration,
    cancelled: Arc<AtomicBool>,
}

type WorkerTask = Box<dyn FnOnce(&mut Connection, &ExecutionGate, RequestMeta) + Send>;

enum WorkerCommand {
    Execute {
        meta: RequestMeta,
        is_closed: Box<dyn Fn() -> bool + Send>,
        on_pre_abort: Box<dyn FnOnce(StorageError) + Send>,
        task: WorkerTask,
    },
    Shutdown {
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
}

struct CancelOnDrop {
    flag: Arc<AtomicBool>,
    armed: bool,
}

impl CancelOnDrop {
    fn new(flag: Arc<AtomicBool>) -> Self {
        Self { flag, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, Ordering::Release);
        }
    }
}

/// Cloneable client handle submitting bounded requests to the dedicated SQLite worker thread.
#[derive(Clone)]
pub struct StorageHandle {
    sender: mpsc::Sender<WorkerCommand>,
    db_path: PathBuf,
    canonical_path: PathBuf,
    queue_capacity: usize,
    busy_timeout: Duration,
    default_options: RequestOptions,
    alive: Arc<AtomicBool>,
}

/// Lifecycle owner for the dedicated single-writer SQLite OS thread.
pub struct StorageWorker {
    handle: StorageHandle,
    join_handle: Option<JoinHandle<()>>,
}

impl StorageWorker {
    /// Opens the file-backed SQLite database on a dedicated named OS thread, configures WAL + FK,
    /// registers `progress_handler`, and returns the worker lifecycle owner.
    pub fn open(config: StorageConfig) -> Result<(Self, SqliteCapabilities), StorageError> {
        if config.queue_capacity == 0 {
            return Err(StorageError::InvalidArgument(
                "queue_capacity must be >= 1".to_owned(),
            ));
        }
        if config.progress_handler_ops < 1 {
            return Err(StorageError::InvalidArgument(
                "progress_handler_ops must be >= 1".to_owned(),
            ));
        }

        let canonical_path = canonical_db_identity(&config.db_path)?;
        let ownership_guard = DbOwnershipGuard::acquire(canonical_path.clone())?;

        let (tx, mut rx) = mpsc::channel::<WorkerCommand>(config.queue_capacity);
        let (init_tx, init_rx) =
            std::sync::mpsc::sync_channel::<Result<SqliteCapabilities, StorageError>>(1);
        let alive = Arc::new(AtomicBool::new(true));
        let worker_alive = Arc::clone(&alive);

        let open_path = config.db_path.clone();
        let busy_timeout = config.busy_timeout;
        let autocheckpoint = config.wal_autocheckpoint_pages;
        let progress_ops = config.progress_handler_ops;

        let join_handle = thread::Builder::new()
            .name("mnemosyne-sqlite-worker".to_owned())
            .spawn(move || {
                let _owned = ownership_guard;
                let init_outcome = (|| -> Result<(Connection, Arc<ExecutionGate>, SqliteCapabilities), StorageError> {
                    let mut conn = Connection::open(&open_path).map_err(StorageError::from_rusqlite)?;
                    let caps = configure_connection(&conn, busy_timeout, autocheckpoint)?;
                    let gate = Arc::new(ExecutionGate::new());
                    let handler_gate = Arc::clone(&gate);
                    conn.progress_handler(
                        progress_ops,
                        Some(move || handler_gate.should_interrupt()),
                    )
                    .map_err(StorageError::from_rusqlite)?;
                    Ok((conn, gate, caps))
                })();

                let (mut conn, gate, caps) = match init_outcome {
                    Ok(tuple) => tuple,
                    Err(err) => {
                        worker_alive.store(false, Ordering::Release);
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };

                if init_tx.send(Ok(caps)).is_err() {
                    worker_alive.store(false, Ordering::Release);
                    return;
                }

                while let Some(cmd) = rx.blocking_recv() {
                    match cmd {
                        WorkerCommand::Execute {
                            meta,
                            is_closed,
                            on_pre_abort,
                            task,
                        } => {
                            let now = Instant::now();
                            if meta.cancelled.load(Ordering::Acquire) || is_closed() {
                                on_pre_abort(StorageError::Cancelled);
                                continue;
                            }
                            if now >= meta.queue_deadline {
                                on_pre_abort(StorageError::QueueTimeout {
                                    waited: now.saturating_duration_since(meta.enqueued_at),
                                });
                                continue;
                            }
                            task(&mut conn, &gate, meta);
                        }
                        WorkerCommand::Shutdown { reply } => {
                            let res = if autocheckpoint > 0 {
                                wal_checkpoint_truncate(&conn).map(|_| ())
                            } else {
                                Ok(())
                            };
                            worker_alive.store(false, Ordering::Release);
                            let _ = reply.send(res);
                            break;
                        }
                    }
                }

                worker_alive.store(false, Ordering::Release);
                drop(conn);
            })
            .map_err(|e| StorageError::Io(format!("failed to spawn sqlite worker thread: {e}")))?;

        let capabilities = match init_rx.recv() {
            Ok(Ok(caps)) => caps,
            Ok(Err(err)) => {
                let _ = join_handle.join();
                return Err(err);
            }
            Err(_) => {
                let _ = join_handle.join();
                return Err(StorageError::WorkerClosed);
            }
        };

        let handle = StorageHandle {
            sender: tx,
            db_path: config.db_path,
            canonical_path,
            queue_capacity: config.queue_capacity,
            busy_timeout: config.busy_timeout,
            default_options: RequestOptions {
                enqueue_wait: Duration::from_millis(250),
                queue_timeout: config.default_queue_timeout,
                execution_timeout: config.default_execution_timeout,
            },
            alive,
        };

        Ok((
            Self {
                handle,
                join_handle: Some(join_handle),
            },
            capabilities,
        ))
    }

    pub fn handle(&self) -> StorageHandle {
        self.handle.clone()
    }

    /// Gracefully checkpoints (unless disabled by config), closes SQLite, and joins the OS thread.
    pub async fn shutdown(mut self) -> Result<(), StorageError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .handle
            .sender
            .send(WorkerCommand::Shutdown { reply: reply_tx })
            .await
            .is_ok()
        {
            let _ = reply_rx.await;
        }
        if let Some(join) = self.join_handle.take() {
            let _ = tokio::task::spawn_blocking(move || join.join()).await;
        }
        Ok(())
    }
}

impl Drop for StorageWorker {
    fn drop(&mut self) {
        if let Some(join) = self.join_handle.take() {
            let (reply_tx, _reply_rx) = oneshot::channel();
            let _ = self
                .handle
                .sender
                .try_send(WorkerCommand::Shutdown { reply: reply_tx });
            // Only block-join if we are not already on the worker thread.
            if join.thread().id() != thread::current().id() {
                // Drop handle sender clone first so channel closes if Shutdown could not fit.
                let (dummy_tx, _) = mpsc::channel(1);
                self.handle.sender = dummy_tx;
                let _ = join.join();
            }
        }
    }
}

impl StorageHandle {
    pub fn default_options(&self) -> RequestOptions {
        self.default_options
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    async fn enqueue(&self, cmd: WorkerCommand, opts: RequestOptions) -> Result<(), StorageError> {
        if opts.enqueue_wait.is_zero() {
            self.sender.try_send(cmd).map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => StorageError::Backpressure {
                    queue_capacity: self.queue_capacity,
                },
                mpsc::error::TrySendError::Closed(_) => StorageError::WorkerClosed,
            })
        } else {
            let wait = opts.enqueue_wait.min(opts.queue_timeout);
            match tokio::time::timeout(wait, self.sender.send(cmd)).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(_)) => Err(StorageError::WorkerClosed),
                Err(_) => Err(StorageError::Backpressure {
                    queue_capacity: self.queue_capacity,
                }),
            }
        }
    }

    /// Executes a read closure on the dedicated SQLite worker thread with default timeouts.
    pub async fn read<T, F>(&self, f: F) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StorageError> + Send + 'static,
    {
        self.read_with_options(self.default_options, f).await
    }

    /// Executes a read closure with explicit backpressure, queue timeout, and execution timeout controls.
    pub async fn read_with_options<T, F>(
        &self,
        options: RequestOptions,
        f: F,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StorageError> + Send + 'static,
    {
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut cancel_guard = CancelOnDrop::new(Arc::clone(&cancelled));
        let now = Instant::now();
        let meta = RequestMeta {
            enqueued_at: now,
            queue_deadline: now + options.queue_timeout,
            execution_timeout: options.execution_timeout,
            cancelled: Arc::clone(&cancelled),
        };

        let (reply_tx, reply_rx) = oneshot::channel::<Result<T, StorageError>>();
        let reply_slot = Arc::new(Mutex::new(Some(reply_tx)));
        let closed_slot = Arc::clone(&reply_slot);
        let abort_slot = Arc::clone(&reply_slot);

        let cmd = WorkerCommand::Execute {
            meta,
            is_closed: Box::new(move || {
                closed_slot
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .is_none_or(oneshot::Sender::is_closed)
            }),
            on_pre_abort: Box::new(move |err| {
                if let Some(tx) = abort_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(Err(err));
                }
            }),
            task: Box::new(move |conn, gate, req_meta| {
                let exec_deadline = Instant::now() + req_meta.execution_timeout;
                gate.activate(Arc::clone(&req_meta.cancelled), exec_deadline);
                let outcome = f(conn);
                let abort_reason = gate.deactivate();
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK;");
                }
                let final_res = match outcome {
                    Ok(val) => match abort_reason {
                        Some(AbortReason::Timeout) => Err(StorageError::ExecutionTimeout {
                            limit: req_meta.execution_timeout,
                        }),
                        Some(AbortReason::Cancelled) => Err(StorageError::Cancelled),
                        None => Ok(val),
                    },
                    Err(err) => match abort_reason {
                        Some(AbortReason::Timeout) => Err(StorageError::ExecutionTimeout {
                            limit: req_meta.execution_timeout,
                        }),
                        Some(AbortReason::Cancelled) => Err(StorageError::Cancelled),
                        None => Err(err),
                    },
                };
                if let Some(tx) = reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(final_res);
                }
            }),
        };

        self.enqueue(cmd, options).await?;
        let res = reply_rx.await.map_err(|_| StorageError::WorkerClosed)?;
        cancel_guard.disarm();
        res
    }

    /// Executes an atomic `BEGIN IMMEDIATE` write transaction with default timeouts.
    pub async fn write_tx<T, F>(&self, f: F) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, StorageError> + Send + 'static,
    {
        self.write_tx_with_options(self.default_options, f).await
    }

    /// Executes an atomic `BEGIN IMMEDIATE` write transaction with explicit timeout/backpressure options.
    pub async fn write_tx_with_options<T, F>(
        &self,
        options: RequestOptions,
        f: F,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, StorageError> + Send + 'static,
    {
        self.write_tx_internal(options, f, None).await
    }

    /// Executes an atomic write transaction and invokes `after_commit_observer` right after `COMMIT`
    /// completes on disk and before sending the reply over the response channel.
    ///
    /// Used to verify ADR-003 post-COMMIT cancellation semantics deterministically without timing races.
    pub async fn write_tx_with_post_commit_observer<T, F, H>(
        &self,
        options: RequestOptions,
        f: F,
        after_commit_observer: H,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, StorageError> + Send + 'static,
        H: FnOnce() + Send + 'static,
    {
        self.write_tx_internal(options, f, Some(Box::new(after_commit_observer)))
            .await
    }

    async fn write_tx_internal<T, F>(
        &self,
        options: RequestOptions,
        f: F,
        after_commit: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, StorageError> + Send + 'static,
    {
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut cancel_guard = CancelOnDrop::new(Arc::clone(&cancelled));
        let now = Instant::now();
        let meta = RequestMeta {
            enqueued_at: now,
            queue_deadline: now + options.queue_timeout,
            execution_timeout: options.execution_timeout,
            cancelled: Arc::clone(&cancelled),
        };

        let (reply_tx, reply_rx) = oneshot::channel::<Result<T, StorageError>>();
        let reply_slot = Arc::new(Mutex::new(Some(reply_tx)));
        let closed_slot = Arc::clone(&reply_slot);
        let abort_slot = Arc::clone(&reply_slot);

        let cmd = WorkerCommand::Execute {
            meta,
            is_closed: Box::new(move || {
                closed_slot
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .is_none_or(oneshot::Sender::is_closed)
            }),
            on_pre_abort: Box::new(move |err| {
                if let Some(tx) = abort_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(Err(err));
                }
            }),
            task: Box::new(move |conn, gate, req_meta| {
                let exec_deadline = Instant::now() + req_meta.execution_timeout;
                gate.activate(Arc::clone(&req_meta.cancelled), exec_deadline);

                let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                    Ok(tx) => tx,
                    Err(err) => {
                        let abort = gate.deactivate();
                        let mapped = match abort {
                            Some(AbortReason::Timeout) => StorageError::ExecutionTimeout {
                                limit: req_meta.execution_timeout,
                            },
                            Some(AbortReason::Cancelled) => StorageError::Cancelled,
                            None => StorageError::from_rusqlite(err),
                        };
                        if let Some(reply) =
                            reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take()
                        {
                            let _ = reply.send(Err(mapped));
                        }
                        return;
                    }
                };

                match f(&tx) {
                    Ok(val) => match gate.try_enter_commit() {
                        Ok(()) => {
                            let commit_res = tx.commit();
                            let _ = gate.deactivate();
                            match commit_res {
                                Ok(()) => {
                                    // ADR-003 Post-Commit Invariant:
                                    // Once COMMIT succeeds, the write is durable even if the caller
                                    // cancels or drops its receiver before receiving the response.
                                    if let Some(observer) = after_commit {
                                        observer();
                                    }
                                    if let Some(reply) =
                                        reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take()
                                    {
                                        let _ = reply.send(Ok(val));
                                    }
                                }
                                Err(err) => {
                                    if !conn.is_autocommit() {
                                        let _ = conn.execute_batch("ROLLBACK;");
                                    }
                                    if let Some(reply) =
                                        reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take()
                                    {
                                        let _ = reply.send(Err(StorageError::from_rusqlite(err)));
                                    }
                                }
                            }
                        }
                        Err(reason) => {
                            let _ = gate.deactivate();
                            let _ = tx.rollback();
                            let err = match reason {
                                AbortReason::Timeout => StorageError::ExecutionTimeout {
                                    limit: req_meta.execution_timeout,
                                },
                                AbortReason::Cancelled => StorageError::Cancelled,
                            };
                            if let Some(reply) =
                                reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take()
                            {
                                let _ = reply.send(Err(err));
                            }
                        }
                    },
                    Err(err) => {
                        let abort = gate.deactivate();
                        let _ = tx.rollback();
                        let mapped = match abort {
                            Some(AbortReason::Timeout) => StorageError::ExecutionTimeout {
                                limit: req_meta.execution_timeout,
                            },
                            Some(AbortReason::Cancelled) => StorageError::Cancelled,
                            None => err,
                        };
                        if let Some(reply) =
                            reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take()
                        {
                            let _ = reply.send(Err(mapped));
                        }
                    }
                }
            }),
        };

        self.enqueue(cmd, options).await?;
        let res = reply_rx.await.map_err(|_| StorageError::WorkerClosed)?;
        cancel_guard.disarm();
        res
    }

    /// Returns the OS `ThreadId` of the dedicated SQLite worker thread.
    pub async fn worker_thread_id(&self) -> Result<ThreadId, StorageError> {
        self.read(|_| Ok(thread::current().id())).await
    }

    /// Runs integrity, foreign-key, and page health checks on the worker connection.
    pub async fn health_check(&self) -> Result<HealthReport, StorageError> {
        self.read(inspect_health).await
    }

    /// Forces a `PRAGMA wal_checkpoint(TRUNCATE)` on the worker connection.
    pub async fn checkpoint_truncate(&self) -> Result<WalCheckpointStats, StorageError> {
        self.read(wal_checkpoint_truncate).await
    }

    /// Records a daemon boot/recovery lifecycle event inside an atomic write transaction.
    pub async fn record_daemon_boot(
        &self,
        instance_id: String,
        control_protocol_version: &'static str,
        recovered_stale_instance: Option<String>,
        started_at_unix_ms: u64,
    ) -> Result<(), StorageError> {
        let started_i64 = i64::try_from(started_at_unix_ms).unwrap_or(0);
        self.write_tx(move |tx| {
            tx.execute(
                "INSERT INTO daemon_lifecycle_ledger
                    (instance_id, control_protocol_version, recovered_stale_instance, started_at_unix_ms)
                 VALUES (?1, ?2, ?3, ?4);",
                rusqlite::params![
                    instance_id,
                    control_protocol_version,
                    recovered_stale_instance,
                    started_i64
                ],
            )
            .map_err(StorageError::from_rusqlite)?;
            Ok(())
        })
        .await
    }

    /// Applies versioned migrations atomically on the dedicated worker connection.
    pub async fn migrate(
        &self,
        migrations: &'static [Migration],
    ) -> Result<MigrationReport, StorageError> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut cancel_guard = CancelOnDrop::new(Arc::clone(&cancelled));
        let now = Instant::now();
        let opts = self.default_options;
        let meta = RequestMeta {
            enqueued_at: now,
            queue_deadline: now + opts.queue_timeout,
            execution_timeout: opts.execution_timeout,
            cancelled,
        };

        let (reply_tx, reply_rx) = oneshot::channel::<Result<MigrationReport, StorageError>>();
        let reply_slot = Arc::new(Mutex::new(Some(reply_tx)));
        let closed_slot = Arc::clone(&reply_slot);
        let abort_slot = Arc::clone(&reply_slot);

        let cmd = WorkerCommand::Execute {
            meta,
            is_closed: Box::new(move || {
                closed_slot
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .is_none_or(oneshot::Sender::is_closed)
            }),
            on_pre_abort: Box::new(move |err| {
                if let Some(tx) = abort_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(Err(err));
                }
            }),
            task: Box::new(move |conn, gate, req_meta| {
                gate.activate(
                    Arc::clone(&req_meta.cancelled),
                    Instant::now() + req_meta.execution_timeout,
                );
                let out = apply_migrations(conn, migrations);
                let _ = gate.deactivate();
                if let Some(tx) = reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(out);
                }
            }),
        };

        self.enqueue(cmd, opts).await?;
        let res = reply_rx.await.map_err(|_| StorageError::WorkerClosed)?;
        cancel_guard.disarm();
        res
    }

    /// Performs an Online Backup directly on the worker connection.
    pub async fn online_backup(
        &self,
        dst_path: impl Into<PathBuf>,
        pages_per_step: i32,
    ) -> Result<BackupStats, StorageError> {
        let dst = dst_path.into();
        let src_canonical = self.canonical_path.clone();
        self.read(move |conn| {
            backup_connection_to_file(conn, &src_canonical, &dst, pages_per_step, Duration::ZERO)
        })
        .await
    }

    /// Performs a chunked Online Backup via a managed read-only WAL connection so concurrent
    /// write transactions on the worker thread can interleave between `pages_per_step` chunks.
    pub async fn online_backup_concurrent(
        &self,
        dst_path: impl Into<PathBuf>,
        pages_per_step: i32,
        step_pause: Duration,
    ) -> Result<BackupStats, StorageError> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(StorageError::WorkerClosed);
        }
        let src_db = self.db_path.clone();
        let src_canonical = self.canonical_path.clone();
        let dst = dst_path.into();
        let busy = self.busy_timeout;
        tokio::task::spawn_blocking(move || {
            backup_readonly_concurrent(
                &src_db,
                &src_canonical,
                &dst,
                pages_per_step,
                step_pause,
                busy,
            )
        })
        .await
        .map_err(|e| StorageError::Io(format!("concurrent backup task join error: {e}")))?
    }

    /// Validates `backup_path` and restores its contents into the live database on the worker thread.
    pub async fn restore_from_backup(
        &self,
        backup_path: impl Into<PathBuf>,
    ) -> Result<HealthReport, StorageError> {
        let src = backup_path.into();
        let dst_canonical = self.canonical_path.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut cancel_guard = CancelOnDrop::new(Arc::clone(&cancelled));
        let now = Instant::now();
        let opts = self.default_options;
        let meta = RequestMeta {
            enqueued_at: now,
            queue_deadline: now + opts.queue_timeout,
            execution_timeout: opts.execution_timeout,
            cancelled,
        };

        let (reply_tx, reply_rx) = oneshot::channel::<Result<HealthReport, StorageError>>();
        let reply_slot = Arc::new(Mutex::new(Some(reply_tx)));
        let closed_slot = Arc::clone(&reply_slot);
        let abort_slot = Arc::clone(&reply_slot);

        let cmd = WorkerCommand::Execute {
            meta,
            is_closed: Box::new(move || {
                closed_slot
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .is_none_or(oneshot::Sender::is_closed)
            }),
            on_pre_abort: Box::new(move |err| {
                if let Some(tx) = abort_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(Err(err));
                }
            }),
            task: Box::new(move |conn, _gate, _meta| {
                let out = restore_connection_from_file(conn, &dst_canonical, &src);
                if let Some(tx) = reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(out);
                }
            }),
        };

        self.enqueue(cmd, opts).await?;
        let res = reply_rx.await.map_err(|_| StorageError::WorkerClosed)?;
        cancel_guard.disarm();
        res
    }
}
