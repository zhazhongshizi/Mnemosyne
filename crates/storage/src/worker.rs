use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::{self, JoinHandle, ThreadId},
    time::{Duration, Instant},
};

use rusqlite::{Connection, Transaction, TransactionBehavior};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, mpsc, oneshot};

use crate::{
    backup::{
        BackupStats, backup_connection_to_file, backup_readonly_concurrent,
        restore_connection_from_file,
    },
    clock::PermitDeadline,
    error::StorageError,
    migration::{Migration, MigrationReport, apply_migrations},
    pragma::{
        HealthReport, SqliteCapabilities, WalCheckpointStats, canonical_db_identity,
        configure_connection_for_worker, inspect_health, wal_checkpoint_truncate,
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
    pub durable_wal: bool,
    pub instance_id: Option<uuid::Uuid>,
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
            durable_wal: false,
            instance_id: None,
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
    pub const fn immediate_backpressure(
        queue_timeout: Duration,
        execution_timeout: Duration,
    ) -> Self {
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

#[repr(u8)]
enum RequestState {
    Pending,
    Cancelled,
    Committing,
}

#[derive(Default)]
struct RequestCancellation(AtomicU8);

impl RequestCancellation {
    fn cancel(&self) {
        let _ = self.transition(RequestState::Cancelled);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire) == RequestState::Cancelled as u8
    }

    fn is_committing(&self) -> bool {
        self.0.load(Ordering::Acquire) == RequestState::Committing as u8
    }

    // Cancellation and acquiring commit ownership race on this single transition.
    fn transition(&self, state: RequestState) -> bool {
        self.0
            .compare_exchange(
                RequestState::Pending as u8,
                state as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

struct ActiveExecution {
    cancelled: Arc<RequestCancellation>,
    deadline: Instant,
    abort_reason: Option<AbortReason>,
}

struct ExecutionGate {
    slot: Mutex<Option<ActiveExecution>>,
    poisoned: AtomicBool,
}

impl ExecutionGate {
    fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            poisoned: AtomicBool::new(false),
        }
    }

    fn activate(&self, cancelled: Arc<RequestCancellation>, deadline: Instant) {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(ActiveExecution {
            cancelled,
            deadline,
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
        if active.cancelled.is_committing() {
            return false;
        }
        if active.cancelled.is_cancelled() {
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
    fn try_enter_commit(
        &self,
        timeout: Duration,
        verify: impl FnOnce() -> Result<(), StorageError>,
    ) -> Result<(), StorageError> {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = guard.as_mut() {
            if let Some(reason) = active.abort_reason {
                return Err(match reason {
                    AbortReason::Cancelled => StorageError::Cancelled,
                    AbortReason::Timeout => StorageError::ExecutionTimeout { limit: timeout },
                });
            }
            if active.cancelled.is_cancelled() {
                active.abort_reason = Some(AbortReason::Cancelled);
                return Err(StorageError::Cancelled);
            }
            if Instant::now() >= active.deadline {
                active.abort_reason = Some(AbortReason::Timeout);
                return Err(StorageError::ExecutionTimeout { limit: timeout });
            }
            verify()?;
            if Instant::now() >= active.deadline {
                active.abort_reason = Some(AbortReason::Timeout);
                return Err(StorageError::ExecutionTimeout { limit: timeout });
            }
            if !active.cancelled.transition(RequestState::Committing) {
                active.abort_reason = Some(AbortReason::Cancelled);
                return Err(StorageError::Cancelled);
            }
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
    cancelled: Arc<RequestCancellation>,
}

type WorkerTask = Box<dyn FnOnce(&mut Connection, &ExecutionGate, RequestMeta) + Send>;

struct WorkerCommand {
    meta: RequestMeta,
    is_closed: Box<dyn Fn() -> bool + Send>,
    on_pre_abort: Box<dyn FnOnce(StorageError) + Send>,
    task: WorkerTask,
}

struct AdmissionState {
    // No sender copies escape this mutex. Removing this sender is an
    // out-of-band close even when every channel slot is full.
    sender: Option<mpsc::Sender<(WorkerCommand, OwnedSemaphorePermit)>>,
    active_backups: usize,
}

struct Admission {
    state: Mutex<AdmissionState>,
    slots: Arc<Semaphore>,
    backups_finished: Condvar,
}

impl Admission {
    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.sender.take();
        self.slots.close();
    }

    fn wait_for_backups(&self) {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let _state = self
            .backups_finished
            .wait_while(state, |state| state.active_backups != 0)
            .unwrap_or_else(|p| p.into_inner());
    }
}

struct BackupActivity(Arc<Admission>);

impl Drop for BackupActivity {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        state.active_backups -= 1;
        self.0.backups_finished.notify_all();
    }
}

struct WorkerExit(Arc<Admission>);

impl Drop for WorkerExit {
    fn drop(&mut self) {
        self.0.close();
        self.0.wait_for_backups();
    }
}

struct CancelOnDrop {
    flag: Arc<RequestCancellation>,
    armed: bool,
}

impl CancelOnDrop {
    fn new(flag: Arc<RequestCancellation>) -> Self {
        Self { flag, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.flag.cancel();
        }
    }
}

/// Cloneable client handle submitting bounded requests to the dedicated SQLite worker thread.
#[derive(Clone)]
pub struct StorageHandle {
    pub(crate) security_clock: Arc<crate::clock::SecurityClock>,
    pub(crate) instance_id: uuid::Uuid,
    admission: Arc<Admission>,
    db_path: PathBuf,
    canonical_path: PathBuf,
    queue_capacity: usize,
    busy_timeout: Duration,
    default_options: RequestOptions,
}

/// Lifecycle owner for the dedicated single-writer SQLite OS thread.
pub struct StorageWorker {
    handle: StorageHandle,
    join_handle: Option<JoinHandle<Result<(), StorageError>>>,
}

fn open_resume_connection(
    open_path: &Path,
    previous: uuid::Uuid,
    expected_schema: u32,
    allow_previous_control: bool,
    check: Box<dyn Fn() -> bool + Send>,
    busy_timeout: Duration,
    autocheckpoint: u32,
) -> Result<(Connection, SqliteCapabilities), StorageError> {
    use rusqlite::OpenFlags as Flags;
    let invalid = || StorageError::Conflict("existing database required".into());
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = open_path.as_os_str().to_owned();
        name.push(suffix);
        if !std::fs::symlink_metadata(name).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(invalid());
        }
    }
    if !check() {
        return Err(invalid());
    }
    let conn = Connection::open_with_flags(
        open_path,
        Flags::SQLITE_OPEN_READ_WRITE | Flags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(StorageError::from_rusqlite)?;
    if !check()
        || conn
            .is_readonly("main")
            .map_err(StorageError::from_rusqlite)?
        || crate::migration::application_id(&conn)? != crate::migration::DAEMON_APPLICATION_ID
        || crate::migration::validate_migration_ledger(&conn, crate::DAEMON_BOOTSTRAP_MIGRATIONS)?
            != expected_schema
    {
        return Err(invalid());
    }
    crate::write_guard::overview::resume_head(&conn, previous, allow_previous_control)?;
    let caps = crate::pragma::configure_existing(&conn, busy_timeout, autocheckpoint, true, true)?;
    if conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))
        .map_err(StorageError::from_rusqlite)?
        != "ok"
        || conn
            .prepare("PRAGMA foreign_key_check")
            .map_err(StorageError::from_rusqlite)?
            .exists([])
            .map_err(StorageError::from_rusqlite)?
        || !check()
    {
        return Err(invalid());
    }

    Ok((conn, caps))
}
struct ResumeOpen {
    previous: uuid::Uuid,
    expected_schema: u32,
    allow_previous_control: bool,
    check: Box<dyn Fn() -> bool + Send>,
}
impl StorageWorker {
    /// Opens the file-backed SQLite database on a dedicated named OS thread, configures WAL + FK,
    /// registers `progress_handler`, and returns the worker lifecycle owner.
    pub fn open(config: StorageConfig) -> Result<(Self, SqliteCapabilities), StorageError> {
        Self::open_with_guard(config, ())
    }

    /// Keeps the daemon's OS lock alive until SQLite and all managed backup connections exit,
    /// including when startup or shutdown futures are dropped.
    pub fn open_with_guard(
        config: StorageConfig,
        lifetime_guard: impl Send + 'static,
    ) -> Result<(Self, SqliteCapabilities), StorageError> {
        Self::open_with_clock(config, lifetime_guard, crate::clock::SystemClock::new())
    }

    pub(crate) fn open_with_clock(
        config: StorageConfig,
        lifetime_guard: impl Send + 'static,
        clock: impl crate::clock::ClockSource,
    ) -> Result<(Self, SqliteCapabilities), StorageError> {
        Self::open_mode(config, lifetime_guard, clock, None)
    }
    pub fn open_resume(
        config: StorageConfig,
        lifetime_guard: impl Send + 'static,
        previous: uuid::Uuid,
        check: impl Fn() -> bool + Send + 'static,
    ) -> Result<(Self, SqliteCapabilities), StorageError> {
        Self::open_resume_with_options(config, lifetime_guard, previous, false, check)
    }

    pub fn open_resume_with_options(
        config: StorageConfig,
        lifetime_guard: impl Send + 'static,
        previous: uuid::Uuid,
        allow_previous_control: bool,
        check: impl Fn() -> bool + Send + 'static,
    ) -> Result<(Self, SqliteCapabilities), StorageError> {
        Self::open_mode(
            config,
            lifetime_guard,
            crate::clock::SystemClock::new(),
            Some(ResumeOpen {
                previous,
                expected_schema: crate::migration::CURRENT_DAEMON_SCHEMA_VERSION,
                allow_previous_control,
                check: Box::new(check),
            }),
        )
    }

    /// Opens an existing v13 database for explicit in-place v13 -> v14 upgrade maintenance.
    pub fn open_maintenance_upgrade_v13(
        config: StorageConfig,
        lifetime_guard: impl Send + 'static,
        previous: uuid::Uuid,
        check: impl Fn() -> bool + Send + 'static,
    ) -> Result<(Self, SqliteCapabilities), StorageError> {
        Self::open_mode(
            config,
            lifetime_guard,
            crate::clock::SystemClock::new(),
            Some(ResumeOpen {
                previous,
                expected_schema: crate::migration::PREVIOUS_DAEMON_SCHEMA_VERSION,
                allow_previous_control: true,
                check: Box::new(check),
            }),
        )
    }
    fn open_mode(
        config: StorageConfig,
        lifetime_guard: impl Send + 'static,
        clock: impl crate::clock::ClockSource,
        resume: Option<ResumeOpen>,
    ) -> Result<(Self, SqliteCapabilities), StorageError> {
        if config.queue_capacity == 0 || config.queue_capacity > Semaphore::MAX_PERMITS {
            return Err(StorageError::InvalidArgument(
                "queue_capacity is outside the supported semaphore range".to_owned(),
            ));
        }
        if config.progress_handler_ops < 1 {
            return Err(StorageError::InvalidArgument(
                "progress_handler_ops must be >= 1".to_owned(),
            ));
        }

        let canonical_path = canonical_db_identity(&config.db_path)?;
        let ownership_guard = DbOwnershipGuard::acquire(canonical_path.clone())?;
        if crate::recovery_header::recovery_witness_for_daemon(&canonical_path)?
            || crate::is_managed_recovery_database(&canonical_path)?
        {
            return Err(StorageError::Conflict(
                "managed recovery database needs verified offline admission".to_owned(),
            ));
        }

        let (tx, mut rx) = mpsc::channel(config.queue_capacity);
        let admission = Arc::new(Admission {
            state: Mutex::new(AdmissionState {
                sender: Some(tx),
                active_backups: 0,
            }),
            slots: Arc::new(Semaphore::new(config.queue_capacity)),
            backups_finished: Condvar::new(),
        });
        let (init_tx, init_rx) =
            std::sync::mpsc::sync_channel::<Result<SqliteCapabilities, StorageError>>(1);
        let worker_admission = admission.clone();

        let open_path = config.db_path.clone();
        let busy_timeout = config.busy_timeout;
        let autocheckpoint = config.wal_autocheckpoint_pages;
        let progress_ops = config.progress_handler_ops;
        let durable_wal = config.durable_wal;

        let join_handle = thread::Builder::new()
            .name("mnemosyne-sqlite-worker".to_owned())
            .spawn(move || {
                let _lifetime_guard = lifetime_guard;
                let _owned = ownership_guard;
                let _exit = WorkerExit(worker_admission.clone());
                let init_outcome = (|| -> Result<(Connection, Arc<ExecutionGate>, SqliteCapabilities), StorageError> {
                    let (mut conn, caps) = if let Some(resume_open) = resume {
                        open_resume_connection(
                            &open_path,
                            resume_open.previous,
                            resume_open.expected_schema,
                            resume_open.allow_previous_control,
                            resume_open.check,
                            busy_timeout,
                            autocheckpoint,
                        )?
                    } else {
                        let conn = Connection::open(&open_path).map_err(StorageError::from_rusqlite)?;
                        let caps = configure_connection_for_worker(&conn, busy_timeout, autocheckpoint, durable_wal)?;
                        (conn, caps)
                    };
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
                        let _ = init_tx.send(Err(err));
                        return Ok(());
                    }
                };

                if init_tx.send(Ok(caps)).is_err() {
                    return Ok(());
                }

                while let Some((command, slot)) = rx.blocking_recv() {
                    drop(slot);
                    let WorkerCommand { meta, is_closed, on_pre_abort, task } = command;
                    let now = Instant::now();
                    if meta.cancelled.is_cancelled() || is_closed() {
                        on_pre_abort(StorageError::Cancelled);
                    } else if now >= meta.queue_deadline {
                        on_pre_abort(StorageError::QueueTimeout {
                            waited: now.saturating_duration_since(meta.enqueued_at),
                        });
                    } else {
                        task(&mut conn, &gate, meta);
                        if gate.poisoned.load(Ordering::Acquire) {
                            return Err(StorageError::CommitOutcomeUnknown);
                        }
                    }
                }

                worker_admission.wait_for_backups();
                let checkpoint = wal_checkpoint_truncate(&conn)
                    .map_err(|err| StorageError::CheckpointFailed(Box::new(err)))
                    .and_then(|stats| {
                    if stats.busy != 0 || stats.log_frames != stats.checkpointed_frames {
                        Err(StorageError::CheckpointIncomplete(stats))
                    } else {
                        Ok(())
                    }
                });
                let closed = conn.close().map_err(|(_, err)| StorageError::from_rusqlite(err));
                match (checkpoint, closed) {
                    (Err(checkpoint), Err(close)) => Err(StorageError::ShutdownFailures(vec![checkpoint, close])),
                    (Err(err), _) | (_, Err(err)) => Err(err),
                    (Ok(()), Ok(())) => Ok(()),
                }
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
            security_clock: Arc::new(crate::clock::SecurityClock::new(clock)),
            instance_id: config.instance_id.unwrap_or_else(uuid::Uuid::new_v4),
            admission,
            db_path: config.db_path,
            canonical_path,
            queue_capacity: config.queue_capacity,
            busy_timeout: config.busy_timeout,
            default_options: RequestOptions {
                enqueue_wait: Duration::from_millis(250),
                queue_timeout: config.default_queue_timeout,
                execution_timeout: config.default_execution_timeout,
            },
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

    /// Closes admission without waiting for a queue slot, drains accepted work,
    /// waits for managed backup readers, checkpoints, closes and joins.
    pub async fn shutdown(mut self) -> Result<(), StorageError> {
        self.handle.admission.close();
        let join = self.join_handle.take().ok_or(StorageError::WorkerClosed)?;
        tokio::task::spawn_blocking(move || join.join())
            .await
            .map_err(|_| StorageError::WorkerPanicked)?
            .map_err(|_| StorageError::WorkerPanicked)?
    }
}

impl Drop for StorageWorker {
    fn drop(&mut self) {
        self.handle.admission.close();
        // The detached worker owns both guards until SQLite and backup readers close.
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
        let full = || StorageError::Backpressure {
            queue_capacity: self.queue_capacity,
        };
        let slots = self.admission.slots.clone();
        let slot = if opts.enqueue_wait.is_zero() {
            slots.try_acquire_owned().map_err(|err| match err {
                TryAcquireError::NoPermits => full(),
                TryAcquireError::Closed => StorageError::WorkerClosed,
            })?
        } else {
            let wait = opts.enqueue_wait.min(opts.queue_timeout);
            tokio::time::timeout(wait, slots.acquire_owned())
                .await
                .map_err(|_| full())?
                .map_err(|_| StorageError::WorkerClosed)?
        };
        let admission = self
            .admission
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let sender = admission
            .sender
            .as_ref()
            .ok_or(StorageError::WorkerClosed)?;
        sender.try_send((cmd, slot)).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => full(),
            mpsc::error::TrySendError::Closed(_) => StorageError::WorkerClosed,
        })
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
        let cancelled = Arc::new(RequestCancellation::default());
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

        let cmd = WorkerCommand {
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

    pub(crate) async fn read_at_security_time<T, F>(
        &self,
        options: RequestOptions,
        f: F,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection, i64) -> Result<T, StorageError> + Send + 'static,
    {
        let clock = self.security_clock.clone();
        self.read_with_options(options, move |conn| f(conn, clock.observe(conn)?))
            .await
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

    pub(crate) async fn write_at_security_time<T, F>(
        &self,
        options: RequestOptions,
        f: F,
        observer: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>, i64) -> Result<T, StorageError> + Send + 'static,
    {
        let clock = self.security_clock.clone();
        self.write_tx_after_preflight(
            options,
            move |conn| clock.observe(conn),
            move |tx, now, _| f(tx, now),
            None,
            observer,
        )
        .await
    }

    pub(crate) async fn write_with_permit_check<T, F>(
        &self,
        options: RequestOptions,
        f: F,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>, i64, &mut Option<PermitDeadline>) -> Result<T, StorageError>
            + Send
            + 'static,
    {
        self.write_permit_transaction(options, f, None).await
    }

    pub(crate) async fn write_permit_transaction<T, F>(
        &self,
        options: RequestOptions,
        f: F,
        observer: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>, i64, &mut Option<PermitDeadline>) -> Result<T, StorageError>
            + Send
            + 'static,
    {
        let clock = self.security_clock.clone();
        self.write_tx_after_preflight(options, move |conn| clock.observe(conn), f, None, observer)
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
        self.write_tx_after_preflight(
            options,
            |_| Ok(()),
            move |tx, (), _| f(tx),
            None,
            after_commit,
        )
        .await
    }

    pub(crate) async fn write_tx_after_preflight<T, F, P, C>(
        &self,
        options: RequestOptions,
        preflight: P,
        f: F,
        resume_check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        after_commit: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<T, StorageError>
    where
        T: Send + 'static,
        P: FnOnce(&Connection) -> Result<C, StorageError> + Send + 'static,
        F: FnOnce(&Transaction<'_>, C, &mut Option<PermitDeadline>) -> Result<T, StorageError>
            + Send
            + 'static,
    {
        let clock = self.security_clock.clone();
        let cancelled = Arc::new(RequestCancellation::default());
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

        let cmd = WorkerCommand {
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

                let preflight = match preflight(conn) {
                    Ok(value) => value,
                    Err(err) => {
                        let _ = gate.deactivate();
                        if let Some(reply) =
                            reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take()
                        {
                            let _ = reply.send(Err(err));
                        }
                        return;
                    }
                };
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

                let mut permit_deadline = None;
                match f(&tx, preflight, &mut permit_deadline) {
                    Ok(val) => match gate.try_enter_commit(req_meta.execution_timeout, || {
                        permit_deadline
                            .map_or(Ok(()), |deadline| clock.check_permit_deadline(deadline))?;
                        if resume_check.as_ref().is_some_and(|check| !check()) {
                            return Err(StorageError::Cancelled);
                        }
                        Ok(())
                    }) {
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
                                    let clean = conn.is_autocommit()
                                        || (conn.execute_batch("ROLLBACK;").is_ok()
                                            && conn.is_autocommit());
                                    if !clean {
                                        gate.poisoned.store(true, Ordering::Release);
                                    }
                                    let error = if clean && permit_deadline.is_none() {
                                        StorageError::from_rusqlite(err)
                                    } else {
                                        StorageError::CommitOutcomeUnknown
                                    };
                                    if let Some(reply) =
                                        reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take()
                                    {
                                        let _ = reply.send(Err(error));
                                    }
                                }
                            }
                        }
                        Err(mut err) => {
                            let _ = gate.deactivate();
                            let _ = tx.rollback();
                            if !conn.is_autocommit() {
                                gate.poisoned.store(true, Ordering::Release);
                                err = StorageError::CommitOutcomeUnknown;
                            }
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
                        let mapped = if !conn.is_autocommit() {
                            gate.poisoned.store(true, Ordering::Release);
                            StorageError::CommitOutcomeUnknown
                        } else {
                            match abort {
                                Some(AbortReason::Timeout) => StorageError::ExecutionTimeout {
                                    limit: req_meta.execution_timeout,
                                },
                                Some(AbortReason::Cancelled) => StorageError::Cancelled,
                                None => err,
                            }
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
        let cancelled = Arc::new(RequestCancellation::default());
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

        let cmd = WorkerCommand {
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
        let activity = {
            let mut state = self
                .admission
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if state.sender.is_none() {
                return Err(StorageError::WorkerClosed);
            }
            if state.active_backups >= self.queue_capacity {
                return Err(StorageError::Backpressure {
                    queue_capacity: self.queue_capacity,
                });
            }
            state.active_backups += 1;
            BackupActivity(self.admission.clone())
        };
        let src_db = self.db_path.clone();
        let src_canonical = self.canonical_path.clone();
        let dst = dst_path.into();
        let busy = self.busy_timeout;
        tokio::task::spawn_blocking(move || {
            let _activity = activity;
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

    /// Restores a structurally verified snapshot into a synthetic validation database.
    /// This never page-replaces the daemon's business or security state.
    pub async fn restore_from_backup(
        &self,
        backup_path: impl Into<PathBuf>,
    ) -> Result<HealthReport, StorageError> {
        let src = backup_path.into();
        let dst_canonical = self.canonical_path.clone();
        let cancelled = Arc::new(RequestCancellation::default());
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

        let cmd = WorkerCommand {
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

#[cfg(test)]
mod resume_tests {
    use super::*;
    #[tokio::test]
    async fn resume_never_creates_upgrades_repairs_or_adopts() {
        let dir = crate::IsolatedTempDir::new("resume-open").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("mnemosyne.db");
        let a = uuid::Uuid::new_v4();
        let open = || StorageWorker::open_resume(StorageConfig::new(&path), (), a, || true);
        assert!(open().is_err());
        assert!(!path.exists());
        let (w, _) = StorageWorker::open(StorageConfig::new(&path)).unwrap();
        let h = w.handle();
        h.migrate(crate::DAEMON_BOOTSTRAP_MIGRATIONS).await.unwrap();
        h.record_daemon_boot(
            a.to_string(),
            mnemosyne_protocol::CONTROL_PROTOCOL_VERSION,
            None,
            1,
        )
        .await
        .unwrap();
        w.shutdown().await.unwrap();
        assert!(open().is_err());
        {
            let db = Connection::open(&path).unwrap();
            assert_eq!(
                db.query_row("SELECT count(*) FROM identity_principals", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
            db.execute("INSERT INTO identity_principals(principal_id,kind,created_at_ms) VALUES(?1,'admin',1)",[uuid::Uuid::new_v4().to_string()]).unwrap();
        }
        open().unwrap().0.shutdown().await.unwrap();
        for suffix in ["-wal", "-shm", "-journal"] {
            let side = root.join(format!("mnemosyne.db{suffix}"));
            std::fs::write(&side, b"synthetic").unwrap();
            assert!(open().is_err());
            assert_eq!(std::fs::read(&side).unwrap(), b"synthetic");
            std::fs::remove_file(side).unwrap();
        }
        for sql in [
            "PRAGMA user_version=13",
            "PRAGMA user_version=15",
            "PRAGMA user_version=14;UPDATE daemon_lifecycle_ledger SET control_protocol_version='1.4'",
            "UPDATE daemon_lifecycle_ledger SET control_protocol_version='1.5';DELETE FROM schema_migrations WHERE version=2",
        ] {
            Connection::open(&path).unwrap().execute_batch(sql).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert!(open().is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }
}
