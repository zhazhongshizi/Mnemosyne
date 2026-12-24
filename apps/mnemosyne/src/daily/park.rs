//! E.3b b-1: controlled single-target shutdown (`daily park --confirm`) and
//! offline handoff verification (`daily parked`).
//!
//! Trusted local operator only. Never creates `F`, locks, or config files;
//! never reads ordinary credentials, opens SQLite, or retries shutdown.

#[path = "reissue.rs"]
pub(super) mod reissue;
#[path = "resume.rs"]
pub(super) mod resume;
use std::{
    env,
    fs::{self, TryLockError},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::Duration,
};

use mnemosyne_bridge::control::{BoundShutdown, BoundShutdownOutcome, OverviewControl};
use mnemosyne_platform::{
    ENV_AUTH_TOKEN_VAR, ResolvedPaths,
    fs_sec::daily::{
        Failure, HANDOFF_LIMIT, HandoffPresence, Store, inspect_existing_database_key,
        inspect_private_single_link_key, open_existing_config_lock_with_key,
        read_private_single_link_with_identity, verify_existing_sqlite_sidecar,
    },
    lock::{ExistingLockError, HeldExistingLock},
    paths::existing_explicit_paths,
    verify_private_dir,
    workspace::{canonical_workspace, managed_key, validate_local_path},
};
use mnemosyne_protocol::{
    ShutdownFailure, ShutdownOutcome,
    identity::WorkspaceLocation,
    overview::{
        OverviewBackend, OverviewCliReport, OverviewClientKind, OverviewFatalReason,
        OverviewFilesState, OverviewReceiptState, OverviewRoleKind, is_lowercase_hex_64,
        parse_nonzero_canonical_uuid,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use uuid::Uuid;

use super::{Pins, Profile, qualify};
use crate::{
    overview,
    workspace_config::{
        install::{verify_readonly_installed_dirs, verify_readonly_installed_git_before},
        observe::{HeldDeliverySnapshot, HeldLockRef, observe_local_with_held_lock},
    },
};

const PARK_TOTAL_BUDGET: Duration = Duration::from_secs(15);
const PARK_PREFLIGHT_BUDGET: Duration = Duration::from_secs(5);
const PARKED_TOTAL_BUDGET: Duration = Duration::from_secs(5);
const MIN_POST_DISPATCH_BUDGET: Duration = Duration::from_millis(500);
const MAX_SHUTDOWN_RECEIPT_BYTES: usize = 8 * 1024;
const INITIAL_LOCK_BACKOFF: Duration = Duration::from_millis(25);
const MAX_LOCK_BACKOFF: Duration = Duration::from_millis(200);

const PHASE_PRE_DISPATCH: u8 = 0;
const PHASE_DISPATCHED: u8 = 1;
const PHASE_CLEAN_VERIFIED: u8 = 2;
const PHASE_PUBLISHING_HANDOFF: u8 = 3;
const PHASE_DONE: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkResult {
    Parked,
    Unknown,
    Failed,
    Invalid,
    Attention,
}

impl ParkResult {
    fn as_str(self) -> &'static str {
        match self {
            Self::Parked => "parked",
            Self::Unknown => "unknown",
            Self::Failed => "failed",
            Self::Invalid => "invalid",
            Self::Attention => "attention",
        }
    }

    fn exit_code(self) -> u8 {
        match self {
            Self::Parked => 0,
            Self::Unknown | Self::Failed => 1,
            Self::Invalid => 2,
            Self::Attention => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownState {
    NotSent,
    Rejected,
    Clean,
    Failed,
    Unknown,
}

impl ShutdownState {
    fn as_str(self) -> &'static str {
        match self {
            Self::NotSent => "not_sent",
            Self::Rejected => "rejected",
            Self::Clean => "clean",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandoffState {
    Absent,
    Matched,
    Unknown,
}

impl HandoffState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Matched => "matched",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextAction {
    None,
    CheckInput,
    Inspect,
    Parked,
}

impl NextAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CheckInput => "check_input",
            Self::Inspect => "inspect",
            Self::Parked => "parked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Report {
    result: ParkResult,
    shutdown: ShutdownState,
    handoff: HandoffState,
    reason: &'static str,
    next: NextAction,
}

impl Report {
    fn invalid_input() -> Self {
        Self {
            result: ParkResult::Invalid,
            shutdown: ShutdownState::NotSent,
            handoff: HandoffState::Unknown,
            reason: "invalid_input",
            next: NextAction::CheckInput,
        }
    }

    fn unavailable(shutdown: ShutdownState, handoff: HandoffState) -> Self {
        Self {
            result: ParkResult::Failed,
            shutdown,
            handoff,
            reason: "unavailable",
            next: NextAction::Inspect,
        }
    }

    fn stop_unknown() -> Self {
        Self {
            result: ParkResult::Unknown,
            shutdown: ShutdownState::Unknown,
            handoff: HandoffState::Unknown,
            reason: "stop_unknown",
            next: NextAction::Parked,
        }
    }

    fn handoff_unknown() -> Self {
        Self {
            result: ParkResult::Unknown,
            shutdown: ShutdownState::Clean,
            handoff: HandoffState::Unknown,
            reason: "handoff_unknown",
            next: NextAction::Parked,
        }
    }

    fn shutdown_failed(handoff: HandoffState) -> Self {
        Self {
            result: ParkResult::Failed,
            shutdown: ShutdownState::Failed,
            handoff,
            reason: "shutdown_failed",
            next: NextAction::Inspect,
        }
    }

    fn handoff_failed(handoff: HandoffState) -> Self {
        Self {
            result: ParkResult::Failed,
            shutdown: ShutdownState::Clean,
            handoff,
            reason: "handoff_failed",
            next: NextAction::Inspect,
        }
    }

    fn attention(shutdown: ShutdownState, handoff: HandoffState, reason: &'static str) -> Self {
        Self {
            result: ParkResult::Attention,
            shutdown,
            handoff,
            reason,
            next: NextAction::Inspect,
        }
    }

    fn parked(reason: &'static str) -> Self {
        Self {
            result: ParkResult::Parked,
            shutdown: ShutdownState::Clean,
            handoff: HandoffState::Matched,
            reason,
            next: NextAction::None,
        }
    }

    fn for_phase_interruption(phase: u8, dispatched: bool, is_park: bool) -> Self {
        if !is_park {
            return Self::unavailable(ShutdownState::Unknown, HandoffState::Unknown);
        }
        match phase {
            PHASE_PRE_DISPATCH if !dispatched => {
                Self::unavailable(ShutdownState::NotSent, HandoffState::Unknown)
            }
            PHASE_PRE_DISPATCH | PHASE_DISPATCHED => Self::stop_unknown(),
            PHASE_CLEAN_VERIFIED => Self::handoff_failed(HandoffState::Absent),
            PHASE_PUBLISHING_HANDOFF | PHASE_DONE => Self::handoff_unknown(),
            _ => Self::stop_unknown(),
        }
    }

    fn finish(self, action: &'static str, json: bool) -> ExitCode {
        let line = if json {
            serde_json::json!({
                "version": 1,
                "action": action,
                "result": self.result.as_str(),
                "shutdown": self.shutdown.as_str(),
                "handoff": self.handoff.as_str(),
                "reason": self.reason,
                "next": self.next.as_str(),
            })
            .to_string()
        } else {
            let summary = match (action, self.result, self.reason) {
                ("park", ParkResult::Parked, "verified") => {
                    "已确认停机并保存可核对交接，下一步无需操作（不代表已获重启许可）。"
                }
                ("park", ParkResult::Parked, "upgrade_handoff") => {
                    "已确认 v13 停机并保存升级交接，请使用新版程序执行 daily resume --upgrade --reissue --confirm。"
                }
                ("parked", ParkResult::Parked, "observed") => {
                    "离线证据确认停机且交接匹配（不证明发起方或重启许可），下一步无需操作。"
                }
                ("parked", ParkResult::Parked, "upgrade_handoff") => {
                    "离线证据确认 v13 升级停机交接匹配，普通 resume 不接受此交接，请执行 daily resume --upgrade --reissue --confirm。"
                }
                (_, ParkResult::Invalid, _) => "未请求停机，交接未核验，请检查命令参数与确认开关。",
                (_, ParkResult::Unknown, "stop_unknown") => {
                    "停机结果未确认，交接未知，请仅运行 daily parked 离线核对，禁止重发。"
                }
                (_, ParkResult::Unknown, "handoff_unknown") => {
                    "已确认干净停机但交接发布未确认，请仅运行 daily parked 离线核对，禁止重发。"
                }
                (_, ParkResult::Failed, "shutdown_failed") => {
                    "停机回执包含失败项，交接未发布，请检查现场。"
                }
                (_, ParkResult::Failed, "handoff_failed") => {
                    "已确认干净停机但交接未发布，请检查现场。"
                }
                (_, ParkResult::Attention, "unsupported_backend") => {
                    "未请求停机，当前凭据后端不受支持，请检查现场。"
                }
                (_, ParkResult::Attention, "binding_changed") => {
                    "目标绑定或对象身份已变化，请检查现场。"
                }
                (_, ParkResult::Attention, "reader_not_ready") => {
                    "未请求停机，只读目标条件不满足，请检查现场。"
                }
                (_, ParkResult::Attention, "config_changed") => {
                    "受管配置或 Git 排除状态不符，请检查现场。"
                }
                (_, ParkResult::Attention, "handoff_exists") => {
                    "未请求停机，已存在交接文件，请先核查现场。"
                }
                (_, ParkResult::Attention, "management_rejected") => {
                    "停机请求被目标管理端拒绝，交接未发布，请检查现场。"
                }
                (_, ParkResult::Attention, "not_confirmed") => {
                    "离线证据未确认完整交接，不能补办或启动，请检查现场。"
                }
                _ => "未能完成核验，请检查本地档案、锁与运行状态。",
            };
            format!(
                "{} shutdown={} handoff={} reason={} next={} {summary}",
                self.result.as_str(),
                self.shutdown.as_str(),
                self.handoff.as_str(),
                self.reason,
                self.next.as_str(),
            )
        };
        if line.len() >= 4096
            || line.contains('\n')
            || writeln!(io::stdout().lock(), "{line}").is_err()
        {
            return ExitCode::FAILURE;
        }
        ExitCode::from(self.result.exit_code())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Handoff {
    version: u8,
    profile_key: String,
    profile_sha256: String,
    database_key: String,
    config_lock_key: String,
    delivery_sha256: String,
    shutdown_key: String,
    shutdown_sha256: String,
}

impl Handoff {
    fn parse(bytes: &[u8]) -> Result<Self, Failure> {
        if bytes.is_empty() || bytes.len() > HANDOFF_LIMIT {
            return Err(Failure::Invalid);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Failure::Invalid)?;
        if !text.trim_ascii_start().starts_with('{') {
            return Err(Failure::Invalid);
        }
        let parsed: Self = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid)?;
        if parsed.version != 1
            || !Pins::valid_key(&parsed.profile_key)
            || !Pins::valid_key(&parsed.database_key)
            || !Pins::valid_key(&parsed.config_lock_key)
            || !Pins::valid_key(&parsed.shutdown_key)
            || !is_lowercase_hex_64(&parsed.profile_sha256)
            || !is_lowercase_hex_64(&parsed.delivery_sha256)
            || !is_lowercase_hex_64(&parsed.shutdown_sha256)
        {
            return Err(Failure::Invalid);
        }
        Ok(parsed)
    }

    fn to_strict_bytes(&self) -> Result<Vec<u8>, Failure> {
        let bytes = serde_json::to_vec(self).map_err(|_| Failure::Invalid)?;
        let roundtrip = Self::parse(&bytes)?;
        if roundtrip != *self {
            return Err(Failure::Invalid);
        }
        Ok(bytes)
    }
}

pub(super) fn dispatch(
    args: &[&[u8]],
    action: &'static str,
    json: bool,
    entry: Instant,
) -> ExitCode {
    let stripped = args.strip_prefix(&[b"--json".as_slice()]).unwrap_or(args);
    let (valid, for_upgrade) = match stripped {
        [b"daily", b"park", b"--confirm"] => (true, false),
        [b"daily", b"park", b"--for-upgrade", b"--confirm"]
        | [b"daily", b"park", b"--confirm", b"--for-upgrade"] => (true, true),
        [b"daily", b"parked"] => (true, false),
        _ => (false, false),
    };
    if !valid {
        return Report::invalid_input().finish(action, json);
    }

    if let Ok(mut store) = Store::open()
        && store.load_daily_state().is_ok()
        && (store.pending().is_some()
            || store.reissue_pending().is_some()
            || store.has_conflicting_state())
    {
        return Report::attention(ShutdownState::NotSent, HandoffState::Unknown, "pending")
            .finish(action, json);
    }
    let is_park = action == "park";
    let total_deadline = entry
        + if is_park {
            PARK_TOTAL_BUDGET
        } else {
            PARKED_TOTAL_BUDGET
        };
    let preflight_deadline = entry + PARK_PREFLIGHT_BUDGET;

    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown)
            .finish(action, json);
    };

    let phase = Arc::new(AtomicU8::new(PHASE_PRE_DISPATCH));
    let cancelled = Arc::new(AtomicBool::new(false));
    let dispatched = Arc::new(AtomicBool::new(false));
    let phase_ref = Arc::clone(&phase);
    let cancel_ref = Arc::clone(&cancelled);
    let dispatched_ref = Arc::clone(&dispatched);

    let report = runtime.block_on(async move {
        let work = async {
            if is_park {
                execute_park(
                    for_upgrade,
                    preflight_deadline,
                    total_deadline,
                    Arc::clone(&phase_ref),
                    Arc::clone(&cancel_ref),
                    Arc::clone(&dispatched_ref),
                )
                .await
            } else {
                execute_parked(total_deadline, Arc::clone(&cancel_ref)).await
            }
        };
        tokio::select! {
            biased;
            _ = tokio::signal::ctrl_c() => {
                cancel_ref.store(true, Ordering::Release);
                Report::for_phase_interruption(
                    phase_ref.load(Ordering::Acquire),
                    dispatched_ref.load(Ordering::Acquire),
                    is_park,
                )
            }
            res = tokio::time::timeout_at(total_deadline, work) => {
                match res {
                    Ok(report) => report,
                    Err(_) => {
                        cancel_ref.store(true, Ordering::Release);
                        Report::for_phase_interruption(
                            phase_ref.load(Ordering::Acquire),
                            dispatched_ref.load(Ordering::Acquire),
                            is_park,
                        )
                    }
                }
            }
        }
    });
    cancelled.store(true, Ordering::Release);
    runtime.shutdown_background();

    // Preserve unknown ambiguity if the deadline elapsed right as the report was produced.
    let report = if Instant::now() >= total_deadline && report.result != ParkResult::Invalid {
        if report.reason == "handoff_unknown" || report.reason == "stop_unknown" {
            report
        } else {
            Report::for_phase_interruption(
                phase.load(Ordering::Acquire),
                dispatched.load(Ordering::Acquire),
                is_park,
            )
        }
    } else {
        report
    };

    report.finish(action, json)
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn expected_role_file_name(principal_id: Uuid) -> String {
    format!(
        "workspace-role-{}.json",
        sha256_lower_hex(principal_id.as_bytes())
    )
}

fn is_not_found(path: &Path) -> bool {
    matches!(
        fs::symlink_metadata(path),
        Err(err) if err.kind() == ErrorKind::NotFound
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataDirAuditError {
    ConfigChanged,
    Unsafe,
}

fn audit_data_dir(
    data_dir: &Path,
    expected_role_file: &str,
    running: bool,
) -> Result<(), DataDirAuditError> {
    audit_data_with_roles(data_dir, running, |name, _| name == expected_role_file)
}

fn audit_data_with_roles(
    data_dir: &Path,
    running: bool,
    mut valid_role: impl FnMut(&str, &Path) -> bool,
) -> Result<(), DataDirAuditError> {
    let entries = fs::read_dir(data_dir).map_err(|_| DataDirAuditError::Unsafe)?;
    let mut saw_lock = false;
    let mut saw_db = false;
    let mut saw_cfg_lock = false;
    let mut saw_cfg_receipt = false;
    let mut saw_role = false;

    for item in entries {
        let entry = item.map_err(|_| DataDirAuditError::Unsafe)?;
        let Ok(name) = entry.file_name().into_string() else {
            return Err(DataDirAuditError::Unsafe);
        };
        match name.as_str() {
            "daemon.lock" => saw_lock = true,
            "mnemosyne.db" => saw_db = true,
            "workspace-config.lock" => saw_cfg_lock = true,
            "workspace-config-v1.json" => saw_cfg_receipt = true,
            "agent-credentials" => {
                verify_private_dir(&entry.path()).map_err(|_| DataDirAuditError::Unsafe)?;
            }
            "mnemosyne.db-wal" | "mnemosyne.db-shm" => {
                if !running {
                    return Err(DataDirAuditError::Unsafe);
                }
                verify_existing_sqlite_sidecar(data_dir, &entry.path())
                    .map_err(|_| DataDirAuditError::Unsafe)?;
            }
            "mnemosyne.db-journal" => return Err(DataDirAuditError::Unsafe),
            other if other.starts_with("workspace-role-") && other.ends_with(".json") => {
                if !valid_role(other, &entry.path()) {
                    return Err(DataDirAuditError::ConfigChanged);
                }
                saw_role = true;
            }
            _ => return Err(DataDirAuditError::Unsafe),
        }
    }

    if !saw_lock || !saw_db {
        return Err(DataDirAuditError::Unsafe);
    }
    if !saw_cfg_lock || !saw_cfg_receipt || !saw_role {
        return Err(DataDirAuditError::ConfigChanged);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeDirAuditError {
    ResidualEndpoint,
    Unsafe,
}

fn audit_runtime_dir_running(
    paths: &ResolvedPaths,
    expected_instance: Uuid,
) -> Result<(), RuntimeDirAuditError> {
    let entries = fs::read_dir(&paths.runtime_dir).map_err(|_| RuntimeDirAuditError::Unsafe)?;
    let mut saw_auth = false;
    let mut saw_endpoint = false;
    let mut saw_shutdown = false;

    for item in entries {
        let entry = item.map_err(|_| RuntimeDirAuditError::Unsafe)?;
        let Ok(name) = entry.file_name().into_string() else {
            return Err(RuntimeDirAuditError::Unsafe);
        };
        match name.as_str() {
            "auth.token" => saw_auth = true,
            "endpoint.json" => saw_endpoint = true,
            "shutdown.json" => saw_shutdown = true,
            _ => return Err(RuntimeDirAuditError::Unsafe),
        }
    }
    if !saw_auth || !saw_endpoint {
        return Err(RuntimeDirAuditError::Unsafe);
    }
    if saw_shutdown {
        // An older instance's shutdown receipt may remain after restart, but must be valid
        // private single-link metadata and never belong to the still-running instance A.
        let (_, bytes, _) = read_private_single_link_with_identity(
            &paths.runtime_dir.join("shutdown.json"),
            MAX_SHUTDOWN_RECEIPT_BYTES,
        )
        .map_err(|_| RuntimeDirAuditError::Unsafe)?;
        let Some(outcome) = parse_strict_shutdown_receipt(&bytes) else {
            return Err(RuntimeDirAuditError::Unsafe);
        };
        if outcome.data_dir_id != paths.data_dir_id || outcome.instance_id == expected_instance {
            return Err(RuntimeDirAuditError::Unsafe);
        }
    }
    Ok(())
}

fn audit_runtime_dir_stopped(
    paths: &ResolvedPaths,
    expected_auth_key: Option<&str>,
) -> Result<(), RuntimeDirAuditError> {
    if !is_not_found(&paths.endpoint_file) {
        return Err(RuntimeDirAuditError::ResidualEndpoint);
    }
    let entries = fs::read_dir(&paths.runtime_dir).map_err(|_| RuntimeDirAuditError::Unsafe)?;
    let mut saw_auth = false;
    let mut saw_shutdown = false;
    for item in entries {
        let entry = item.map_err(|_| RuntimeDirAuditError::Unsafe)?;
        let Ok(name) = entry.file_name().into_string() else {
            return Err(RuntimeDirAuditError::Unsafe);
        };
        match name.as_str() {
            "auth.token" => saw_auth = true,
            "shutdown.json" => saw_shutdown = true,
            "endpoint.json" => return Err(RuntimeDirAuditError::ResidualEndpoint),
            _ => return Err(RuntimeDirAuditError::Unsafe),
        }
    }
    if !saw_auth || !saw_shutdown {
        return Err(RuntimeDirAuditError::Unsafe);
    }
    let actual_auth_key = inspect_private_single_link_key(&paths.secret_file)
        .map_err(|_| RuntimeDirAuditError::Unsafe)?;
    if let Some(expected) = expected_auth_key
        && actual_auth_key != expected
    {
        return Err(RuntimeDirAuditError::Unsafe);
    }
    Ok(())
}

#[derive(Debug)]
enum ShutdownReceiptCheck {
    Clean { key: String, sha256: String },
    Failed,
    Missing,
    Foreign,
    Invalid,
}

fn parse_strict_shutdown_receipt(bytes: &[u8]) -> Option<ShutdownOutcome> {
    if bytes.is_empty() || bytes.len() > MAX_SHUTDOWN_RECEIPT_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.trim_ascii_start().starts_with('{') {
        return None;
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictShutdownReceipt {
        instance_id: String,
        data_dir_id: String,
        failures: Vec<ShutdownFailure>,
    }
    let strict: StrictShutdownReceipt = serde_json::from_slice(bytes).ok()?;
    let instance_id = parse_nonzero_canonical_uuid(&strict.instance_id)?;
    if !is_lowercase_hex_64(&strict.data_dir_id) {
        return None;
    }
    Some(ShutdownOutcome {
        instance_id,
        data_dir_id: strict.data_dir_id,
        failures: strict.failures,
    })
}

fn inspect_shutdown_receipt(
    paths: &ResolvedPaths,
    expected_instance: Uuid,
) -> ShutdownReceiptCheck {
    let receipt_path = paths.runtime_dir.join("shutdown.json");
    if is_not_found(&receipt_path) {
        return ShutdownReceiptCheck::Missing;
    }
    let Ok((key, bytes, sha256)) =
        read_private_single_link_with_identity(&receipt_path, MAX_SHUTDOWN_RECEIPT_BYTES)
    else {
        return ShutdownReceiptCheck::Invalid;
    };
    let Some(outcome) = parse_strict_shutdown_receipt(&bytes) else {
        return ShutdownReceiptCheck::Invalid;
    };
    if outcome.data_dir_id != paths.data_dir_id || outcome.instance_id != expected_instance {
        return ShutdownReceiptCheck::Foreign;
    }
    if !outcome.failures.is_empty() {
        return ShutdownReceiptCheck::Failed;
    }
    ShutdownReceiptCheck::Clean { key, sha256 }
}

fn verify_held_config_lock(lock_file: &fs::File, data_dir: &Path, expected_key: &str) -> bool {
    let path = data_dir.join("workspace-config.lock");
    lock_file.metadata().map(|m| m.len()).ok() == Some(0)
        && managed_key(&path, false).ok().as_deref() == Some(expected_key)
}

fn verify_held_delivery_strict(
    lock_file: &fs::File,
    lock_key: &str,
    data_dir: &Path,
    workspace_root: &Path,
    workspace_object_key: &str,
    profile: &Profile,
) -> Option<HeldDeliverySnapshot> {
    let (local, snapshot) = observe_local_with_held_lock(
        HeldLockRef {
            file: lock_file,
            key: lock_key,
        },
        data_dir,
        workspace_root,
        workspace_object_key,
        profile.target.project_id,
        profile.target.workspace_id,
        profile.target.principal_id,
    );
    let snap = snapshot?;
    if local.receipt != OverviewReceiptState::Matched
        || local.files != OverviewFilesState::Matched
        || local.role != OverviewRoleKind::Read
        || local.client != profile.client
        || local.client == OverviewClientKind::Unknown
    {
        return None;
    }
    Some(snap)
}

fn verify_non_git_private_dir(path: &Path) -> Result<(PathBuf, String), ()> {
    validate_local_path(path).map_err(|_| ())?;
    let text = path.to_str().ok_or(())?;
    let info = canonical_workspace(&WorkspaceLocation {
        path: text.to_owned(),
        wsl: None,
    })
    .map_err(|_| ())?;
    let canonical = PathBuf::from(&info.path);
    if managed_key(path, true).map_err(|_| ())? != info.object_key {
        return Err(());
    }
    verify_private_dir(&canonical).map_err(|_| ())?;
    for ancestor in canonical.ancestors() {
        if !is_not_found(&ancestor.join(".git")) {
            return Err(());
        }
    }
    Ok((canonical, info.object_key))
}

fn verify_workspace_dir(path: &Path) -> Result<(PathBuf, String), ()> {
    validate_local_path(path).map_err(|_| ())?;
    let text = path.to_str().ok_or(())?;
    let info = canonical_workspace(&WorkspaceLocation {
        path: text.to_owned(),
        wsl: None,
    })
    .map_err(|_| ())?;
    if managed_key(path, true).map_err(|_| ())? != info.object_key {
        return Err(());
    }
    Ok((PathBuf::from(info.path), info.object_key))
}

async fn execute_park(
    for_upgrade: bool,
    preflight_deadline: Instant,
    total_deadline: Instant,
    phase: Arc<AtomicU8>,
    cancelled: Arc<AtomicBool>,
    dispatched: Arc<AtomicBool>,
) -> Report {
    let check_preflight_time = || {
        !cancelled.load(Ordering::Acquire)
            && Instant::now() < preflight_deadline
            && Instant::now() < total_deadline
    };

    if env::var_os(ENV_AUTH_TOKEN_VAR).is_some() || !check_preflight_time() {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }

    // Step 2: Open existing U/F and target-v1.json; reject unknown/temp files or existing handoff.
    let mut store = match Store::open() {
        Ok(s) => s,
        Err(_) => return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown),
    };
    if store.load_daily_state().is_err() || store.has_conflicting_state() {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }
    if store.pending().is_some() || store.reissue_pending().is_some() {
        return Report::attention(ShutdownState::NotSent, HandoffState::Unknown, "pending");
    }
    let Some(profile_bytes) = store.bytes() else {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    };
    let Ok(profile) = Profile::parse(profile_bytes) else {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    };
    let (Some(profile_key), Some(profile_sha256)) = (
        store.profile_key().map(str::to_owned),
        store.profile_sha256(),
    ) else {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    };
    if store.handoff_bytes().is_some() || store.upgrade_handoff_bytes().is_some() {
        return Report::attention(
            ShutdownState::NotSent,
            HandoffState::Unknown,
            "handoff_exists",
        );
    }

    // Reject os-keyring strictly before any credential load or network connection.
    if profile.target.backend != OverviewBackend::File {
        return Report::attention(
            ShutdownState::NotSent,
            HandoffState::Absent,
            "unsupported_backend",
        );
    }
    if store.identities()
        != Some((
            profile.pins.app_base.as_str(),
            profile.pins.profile_dir.as_str(),
        ))
    {
        return Report::attention(
            ShutdownState::NotSent,
            HandoffState::Absent,
            "binding_changed",
        );
    }
    if !check_preflight_time() {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }

    // Bind live publication via E.3a/E.2 strict pin verification (0 cred loads, 0 network).
    let expected_pins = [
        profile.pins.data.as_str(),
        profile.pins.runtime_base.as_str(),
        profile.pins.runtime_dir.as_str(),
        profile.pins.daemon_lock.as_str(),
        profile.pins.workspace.as_str(),
    ];
    let ctrl = match OverviewControl::open_binding_before(
        &profile.target,
        Some(expected_pins),
        preflight_deadline,
    )
    .await
    {
        Ok(c) => c,
        Err(OverviewFatalReason::TargetChanged) => {
            return Report::attention(
                ShutdownState::NotSent,
                HandoffState::Absent,
                "binding_changed",
            );
        }
        Err(_) => return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown),
    };

    let paths = ctrl.paths().clone();
    let workspace_root = ctrl.workspace_root().to_path_buf();
    let workspace_key = ctrl.workspace_object_key().to_owned();
    let Some(runtime_base) = paths.runtime_dir.parent().map(Path::to_path_buf) else {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    };
    let [data_pin, runtime_base_pin, _, _, workspace_pin] = ctrl.pinned_objects();
    let data_pin = data_pin.to_owned();
    let runtime_base_pin = runtime_base_pin.to_owned();
    let workspace_pin = workspace_pin.to_owned();
    let targets = [
        (paths.data_dir.as_path(), data_pin.as_str()),
        (runtime_base.as_path(), runtime_base_pin.as_str()),
        (workspace_root.as_path(), workspace_pin.as_str()),
    ];
    if store.separated(targets).is_err() || store.verify_with_handoff().is_err() {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }

    // Verify D/mnemosyne.db object key K (never open SQLite or read bytes), I/auth.token key,
    // and strict running directory sets before touching config lock or credentials.
    let Ok(database_key) = inspect_existing_database_key(&paths.data_dir, &paths.db_file) else {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    };
    let Ok(auth_token_key) = inspect_private_single_link_key(&paths.secret_file) else {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    };
    let role_file_name = expected_role_file_name(profile.target.principal_id);
    if let Err(err) = audit_data_dir(&paths.data_dir, &role_file_name, true) {
        return match err {
            DataDirAuditError::ConfigChanged => Report::attention(
                ShutdownState::NotSent,
                HandoffState::Absent,
                "config_changed",
            ),
            DataDirAuditError::Unsafe => {
                Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown)
            }
        };
    }
    if audit_runtime_dir_running(&paths, profile.target.expected_instance).is_err() {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }

    // Step 3: Exclusively acquire existing workspace-config.lock (non-blocking, never create)
    // and hold it continuously until handoff publication is confirmed.
    let cfg_lock_path = paths.data_dir.join("workspace-config.lock");
    if is_not_found(&cfg_lock_path) {
        return Report::attention(
            ShutdownState::NotSent,
            HandoffState::Absent,
            "config_changed",
        );
    }
    let Ok((cfg_lock_file, config_lock_key)) = open_existing_config_lock_with_key(&paths.data_dir)
    else {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    };
    match cfg_lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) | Err(TryLockError::Error(_)) => {
            return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
        }
    }
    let cfg_lock = Arc::new(cfg_lock_file);
    if !verify_held_config_lock(&cfg_lock, &paths.data_dir, &config_lock_key) {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }

    // Shared held-lock read-only config + Git exclude/untracked/slot verification (0 cred/net).
    let Some(initial_delivery) = verify_held_delivery_strict(
        &cfg_lock,
        &config_lock_key,
        &paths.data_dir,
        &workspace_root,
        &workspace_key,
        &profile,
    ) else {
        return Report::attention(
            ShutdownState::NotSent,
            HandoffState::Absent,
            "config_changed",
        );
    };
    if verify_readonly_installed_git_before(
        &workspace_root,
        &workspace_key,
        profile.client,
        preflight_deadline,
    )
    .await
    .is_err()
    {
        return if !check_preflight_time() {
            Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown)
        } else {
            Report::attention(
                ShutdownState::NotSent,
                HandoffState::Absent,
                "config_changed",
            )
        };
    }

    if !check_preflight_time() {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }

    // Step 4: Verify reader admission using `daily-reader/v1` on 1.5/v14, or E.2 on 1.4/v13
    // (with explicit `--for-upgrade` allowance ONLY for `credential_limit` or `reader_expired`).
    if for_upgrade
        && ctrl.control_protocol_version() != mnemosyne_protocol::PREVIOUS_CONTROL_PROTOCOL_VERSION
    {
        return Report::attention(
            ShutdownState::NotSent,
            HandoffState::Absent,
            "reader_not_ready",
        );
    }
    let use_daily_reader = !for_upgrade
        && ctrl.control_protocol_version() == mnemosyne_protocol::CONTROL_PROTOCOL_VERSION;
    let (daily_facts, server_opt) = if use_daily_reader {
        let Some(selector) = crate::workspace_config::installed_reader(
            &workspace_root,
            &paths.data_dir,
            &runtime_base,
            profile.client,
        ) else {
            return Report::attention(
                ShutdownState::NotSent,
                HandoffState::Absent,
                "config_changed",
            );
        };
        let Some(binding) = crate::workspace_config::compute_reader_delivery_binding(
            profile.target.project_id,
            profile.target.workspace_id,
            profile.target.principal_id,
            &workspace_key,
        ) else {
            return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
        };
        let req_id = Uuid::new_v4();
        let Some(proof_in) = mnemosyne_protocol::overview::encode_workspace_proof_input(
            req_id,
            profile.target.project_id,
            profile.target.workspace_id,
            ctrl.workspace_canonical_path(),
            &workspace_key,
        ) else {
            return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
        };
        match ctrl
            .daily_reader(
                req_id,
                profile.target.project_id,
                profile.target.workspace_id,
                profile.target.principal_id,
                selector,
                sha256_lower_hex(&proof_in),
                binding,
                preflight_deadline,
            )
            .await
        {
            Ok(f) => (Some(f), None),
            Err(_) => return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown),
        }
    } else {
        match overview::observe_server(&profile.target, &ctrl, preflight_deadline).await {
            Ok(s) => (None, Some(s)),
            Err(_) => return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown),
        }
    };
    if ctrl
        .verify_unchanged_before(preflight_deadline)
        .await
        .is_err()
        || store.verify_daily_state().is_err()
        || store.separated(targets).is_err()
        || !check_preflight_time()
    {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }
    let Some(rechecked_delivery) = verify_held_delivery_strict(
        &cfg_lock,
        &config_lock_key,
        &paths.data_dir,
        &workspace_root,
        &workspace_key,
        &profile,
    ) else {
        return Report::attention(
            ShutdownState::NotSent,
            HandoffState::Absent,
            "config_changed",
        );
    };
    if rechecked_delivery.delivery_sha256 != initial_delivery.delivery_sha256
        || verify_readonly_installed_dirs(&workspace_root, &workspace_key, profile.client).is_err()
    {
        return Report::attention(
            ShutdownState::NotSent,
            HandoffState::Absent,
            "config_changed",
        );
    }

    if let Some(facts) = daily_facts {
        if facts.status != mnemosyne_protocol::daily_reader::DailyReaderStatus::Active {
            return Report::attention(
                ShutdownState::NotSent,
                HandoffState::Absent,
                "reader_not_ready",
            );
        }
    } else if let Some(server) = server_opt {
        if for_upgrade {
            if !upgrade_park_server_ok(&server, &rechecked_delivery.local, profile.client) {
                return Report::attention(
                    ShutdownState::NotSent,
                    HandoffState::Absent,
                    "reader_not_ready",
                );
            }
        } else {
            let Ok(report) =
                OverviewCliReport::from_observations(server, Some(rechecked_delivery.local))
            else {
                return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
            };
            match qualify(report, Some(profile.client), "existing") {
                Ok(client) if client == profile.client => {}
                Ok(_) => {
                    return Report::attention(
                        ShutdownState::NotSent,
                        HandoffState::Absent,
                        "config_changed",
                    );
                }
                Err(outcome) if outcome.code == 3 => {
                    return Report::attention(
                        ShutdownState::NotSent,
                        HandoffState::Absent,
                        "reader_not_ready",
                    );
                }
                Err(_) => {
                    return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
                }
            }
        }
    }

    // Step 5: Final pre-dispatch verification & single-shot strictly bound shutdown.
    if !check_preflight_time()
        || total_deadline
            .checked_duration_since(Instant::now())
            .is_none_or(|rem| rem < MIN_POST_DISPATCH_BUDGET)
    {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }

    let bound = match BoundShutdown::from_overview(ctrl) {
        Ok(b) => b,
        Err(OverviewFatalReason::Unsupported) => {
            return Report::attention(
                ShutdownState::NotSent,
                HandoffState::Absent,
                "unsupported_backend",
            );
        }
        Err(_) => return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown),
    };

    // Capture a fresh Store check + DB key + config lock + delivery snapshot closure
    // executed both before and after admin credential load right before TCP connect.
    let pre_paths = paths.clone();
    let pre_ws_root = workspace_root.clone();
    let pre_ws_key = workspace_key.clone();
    let pre_db_key = database_key.clone();
    let pre_auth_key = auth_token_key.clone();
    let pre_cfg_lock = Arc::clone(&cfg_lock);
    let pre_cfg_lock_key = config_lock_key.clone();
    let pre_delivery_sha = rechecked_delivery.delivery_sha256.clone();
    let pre_role_file = role_file_name.clone();
    let pre_expected_instance = profile.target.expected_instance;
    let pre_client = profile.client;
    let pre_project_id = profile.target.project_id;
    let pre_workspace_id = profile.target.workspace_id;
    let pre_principal_id = profile.target.principal_id;
    let pre_profile_key = profile_key.clone();
    let pre_profile_sha = profile_sha256.clone();
    let pre_app_base = profile.pins.app_base.clone();
    let pre_profile_dir = profile.pins.profile_dir.clone();
    let pre_cancel = Arc::clone(&cancelled);

    let pre_dispatch_check = move || -> Result<(), OverviewFatalReason> {
        if pre_cancel.load(Ordering::Acquire) {
            return Err(OverviewFatalReason::Interrupted);
        }
        if Instant::now() >= preflight_deadline || Instant::now() >= total_deadline {
            return Err(OverviewFatalReason::Timeout);
        }
        let s = Store::open().map_err(|_| OverviewFatalReason::UnsafeTarget)?;
        if s.inspect_strict_dir_entries() != Ok(HandoffPresence::Absent)
            || s.identities() != Some((pre_app_base.as_str(), pre_profile_dir.as_str()))
            || s.profile_key() != Some(pre_profile_key.as_str())
            || s.profile_sha256().as_deref() != Some(pre_profile_sha.as_str())
        {
            return Err(OverviewFatalReason::TargetChanged);
        }
        if inspect_existing_database_key(&pre_paths.data_dir, &pre_paths.db_file)
            .ok()
            .as_deref()
            != Some(pre_db_key.as_str())
            || inspect_private_single_link_key(&pre_paths.secret_file)
                .ok()
                .as_deref()
                != Some(pre_auth_key.as_str())
        {
            return Err(OverviewFatalReason::TargetChanged);
        }
        if audit_data_dir(&pre_paths.data_dir, &pre_role_file, true).is_err()
            || audit_runtime_dir_running(&pre_paths, pre_expected_instance).is_err()
        {
            return Err(OverviewFatalReason::TargetChanged);
        }
        if !verify_held_config_lock(&pre_cfg_lock, &pre_paths.data_dir, &pre_cfg_lock_key) {
            return Err(OverviewFatalReason::TargetChanged);
        }
        let (local, snap) = observe_local_with_held_lock(
            HeldLockRef {
                file: &pre_cfg_lock,
                key: &pre_cfg_lock_key,
            },
            &pre_paths.data_dir,
            &pre_ws_root,
            &pre_ws_key,
            pre_project_id,
            pre_workspace_id,
            pre_principal_id,
        );
        if local.receipt != OverviewReceiptState::Matched
            || local.files != OverviewFilesState::Matched
            || local.role != OverviewRoleKind::Read
            || local.client != pre_client
            || snap.map(|s| s.delivery_sha256).as_deref() != Some(pre_delivery_sha.as_str())
            || verify_readonly_installed_dirs(&pre_ws_root, &pre_ws_key, pre_client).is_err()
        {
            return Err(OverviewFatalReason::TargetChanged);
        }
        // Mark that we passed post-load checks right before entering dispatch.
        Ok(())
    };

    // `BoundShutdown::shutdown_once` sets `dispatched = true` ONLY synchronously right before
    // `send_request`, after TCP connect, HTTP/1.1 handshake, and the final deadline/cancel gate.
    // Pre-send timeouts, slow handshakes, or cancellations therefore stay `NotSent`.
    let shutdown_outcome = bound
        .shutdown_once(
            pre_dispatch_check,
            Arc::clone(&cancelled),
            Arc::clone(&dispatched),
            preflight_deadline,
            total_deadline,
        )
        .await;

    match shutdown_outcome {
        BoundShutdownOutcome::NotSent(OverviewFatalReason::TargetChanged) => {
            return Report::attention(
                ShutdownState::NotSent,
                HandoffState::Absent,
                "binding_changed",
            );
        }
        BoundShutdownOutcome::NotSent(_) => {
            return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
        }
        BoundShutdownOutcome::Rejected => {
            return Report::attention(
                ShutdownState::Rejected,
                HandoffState::Absent,
                "management_rejected",
            );
        }
        BoundShutdownOutcome::Unknown => {
            phase.store(PHASE_DISPATCHED, Ordering::Release);
            return Report::stop_unknown();
        }
        BoundShutdownOutcome::Acknowledged => {
            phase.store(PHASE_DISPATCHED, Ordering::Release);
        }
    }

    // Step 6: ACK confirmed. Zero management requests from here onward.
    // Wait with 25->200ms bounded local backoff to exclusively lock the ORIGINAL daemon.lock L
    // without creating it or modifying its diagnostic metadata.
    let mut backoff = INITIAL_LOCK_BACKOFF;
    let mut daemon_lock = loop {
        if cancelled.load(Ordering::Acquire) || Instant::now() >= total_deadline {
            return Report::stop_unknown();
        }
        match HeldExistingLock::try_lock_exclusive(&paths.lock_file, &profile.pins.daemon_lock) {
            Ok(lock) => break lock,
            Err(ExistingLockError::Busy) => {
                let Some(rem) = total_deadline.checked_duration_since(Instant::now()) else {
                    return Report::stop_unknown();
                };
                if rem.is_zero() {
                    return Report::stop_unknown();
                }
                tokio::time::sleep(backoff.min(rem)).await;
                backoff = (backoff * 2).min(MAX_LOCK_BACKOFF);
            }
            Err(
                ExistingLockError::Missing
                | ExistingLockError::KeyMismatch
                | ExistingLockError::Unsafe,
            ) => {
                return Report::stop_unknown();
            }
        }
    };

    // Under BOTH held exclusive locks (workspace-config.lock and original daemon.lock L),
    // verify last diagnostic A (veto), absent endpoint, clean shutdown.json for (D, A),
    // strict post-stop I & D sets, unchanged K, and unchanged managed config + Git exclude.
    let Ok(diag) = daemon_lock.read_diagnostic() else {
        return Report::stop_unknown();
    };
    if diag.instance_id != profile.target.expected_instance {
        return Report::stop_unknown();
    }
    if !is_not_found(&paths.endpoint_file) {
        return Report::stop_unknown();
    }
    let (shutdown_key, shutdown_sha256) =
        match inspect_shutdown_receipt(&paths, profile.target.expected_instance) {
            ShutdownReceiptCheck::Clean { key, sha256 } => (key, sha256),
            ShutdownReceiptCheck::Failed => {
                return Report::shutdown_failed(HandoffState::Absent);
            }
            ShutdownReceiptCheck::Missing
            | ShutdownReceiptCheck::Foreign
            | ShutdownReceiptCheck::Invalid => {
                return Report::stop_unknown();
            }
        };
    if audit_runtime_dir_stopped(&paths, Some(&auth_token_key)).is_err() {
        return Report::stop_unknown();
    }
    if audit_data_dir(&paths.data_dir, &role_file_name, false).is_err() {
        return Report::stop_unknown();
    }
    if inspect_existing_database_key(&paths.data_dir, &paths.db_file)
        .ok()
        .as_deref()
        != Some(database_key.as_str())
    {
        return Report::stop_unknown();
    }
    // Verify original D/R/I/L/W object keys still match pins.
    if managed_key(&paths.data_dir, true).ok().as_deref() != Some(profile.pins.data.as_str())
        || managed_key(&runtime_base, true).ok().as_deref()
            != Some(profile.pins.runtime_base.as_str())
        || managed_key(&paths.runtime_dir, true).ok().as_deref()
            != Some(profile.pins.runtime_dir.as_str())
        || !daemon_lock.verify_unchanged()
        || managed_key(&workspace_root, true).ok().as_deref()
            != Some(profile.pins.workspace.as_str())
    {
        return Report::stop_unknown();
    }

    // Clean shutdown of instance A is now verified on disk!
    phase.store(PHASE_CLEAN_VERIFIED, Ordering::Release);

    if cancelled.load(Ordering::Acquire) || Instant::now() >= total_deadline {
        return Report::handoff_failed(HandoffState::Absent);
    }

    // Re-verify managed config + Git local exclude before publishing handoff.
    if !verify_held_config_lock(&cfg_lock, &paths.data_dir, &config_lock_key) {
        return Report::handoff_failed(HandoffState::Absent);
    }
    let Some(post_delivery) = verify_held_delivery_strict(
        &cfg_lock,
        &config_lock_key,
        &paths.data_dir,
        &workspace_root,
        &workspace_key,
        &profile,
    ) else {
        return Report::handoff_failed(HandoffState::Absent);
    };
    if post_delivery.delivery_sha256 != rechecked_delivery.delivery_sha256
        || verify_readonly_installed_git_before(
            &workspace_root,
            &workspace_key,
            profile.client,
            total_deadline,
        )
        .await
        .is_err()
    {
        return Report::handoff_failed(HandoffState::Absent);
    }

    // Step 7: Build and atomically publish minimal private handoff `parked-v1.json` in F.
    let handoff = Handoff {
        version: 1,
        profile_key,
        profile_sha256,
        database_key: database_key.clone(),
        config_lock_key: config_lock_key.clone(),
        delivery_sha256: post_delivery.delivery_sha256.clone(),
        shutdown_key: shutdown_key.clone(),
        shutdown_sha256: shutdown_sha256.clone(),
    };
    let Ok(handoff_bytes) = handoff.to_strict_bytes() else {
        return Report::handoff_failed(HandoffState::Absent);
    };

    if cancelled.load(Ordering::Acquire) || Instant::now() >= total_deadline {
        return Report::handoff_failed(HandoffState::Absent);
    }

    let publish_check = |current: &Store| {
        if cancelled.load(Ordering::Acquire) {
            return false;
        }
        if current.separated(targets).is_err()
            || !daemon_lock.verify_unchanged()
            || !verify_held_config_lock(&cfg_lock, &paths.data_dir, &config_lock_key)
            || !is_not_found(&paths.endpoint_file)
            || audit_runtime_dir_stopped(&paths, Some(&auth_token_key)).is_err()
            || audit_data_dir(&paths.data_dir, &role_file_name, false).is_err()
            || inspect_existing_database_key(&paths.data_dir, &paths.db_file)
                .ok()
                .as_deref()
                != Some(database_key.as_str())
        {
            return false;
        }
        let receipt_ok = matches!(
            inspect_shutdown_receipt(&paths, profile.target.expected_instance),
            ShutdownReceiptCheck::Clean { ref key, ref sha256 }
                if key == &shutdown_key && sha256 == &shutdown_sha256
        );
        if !receipt_ok {
            return false;
        }
        let delivery_ok = verify_held_delivery_strict(
            &cfg_lock,
            &config_lock_key,
            &paths.data_dir,
            &workspace_root,
            &workspace_key,
            &profile,
        )
        .is_some_and(|d| d.delivery_sha256 == post_delivery.delivery_sha256)
            && verify_readonly_installed_dirs(&workspace_root, &workspace_key, profile.client)
                .is_ok();
        if !delivery_ok {
            return false;
        }
        // First invocation runs immediately before hard_link: mark publishing in progress.
        phase.store(PHASE_PUBLISHING_HANDOFF, Ordering::Release);
        true
    };
    let publish_res = if for_upgrade {
        store.publish_upgrade_handoff(handoff_bytes, total_deadline.into_std(), publish_check)
    } else {
        store.publish_handoff(handoff_bytes, total_deadline.into_std(), publish_check)
    };

    match publish_res {
        Ok(()) => {
            phase.store(PHASE_DONE, Ordering::Release);
            Report::parked(if for_upgrade {
                "upgrade_handoff"
            } else {
                "verified"
            })
        }
        Err(Failure::PublishUnknown) => Report::handoff_unknown(),
        Err(Failure::Conflict) => Report::handoff_failed(HandoffState::Unknown),
        Err(Failure::Timeout | Failure::Invalid) => Report::handoff_failed(HandoffState::Absent),
    }
}

/// Validates a v13/1.4 running instance for `daily park --for-upgrade --confirm`.
/// Permits ONLY credential-limit (`unknown`) or expired reader credential gaps; all other
/// scope, workspace, clock, permit, and delivery invariants must be strictly verified.
fn upgrade_park_server_ok(
    server: &mnemosyne_protocol::overview::OverviewServerSection,
    local: &mnemosyne_protocol::overview::OverviewLocalSection,
    expected_client: OverviewClientKind,
) -> bool {
    use mnemosyne_protocol::overview::*;
    let f = &server.facts;
    if server.control != mnemosyne_protocol::PREVIOUS_CONTROL_PROTOCOL_VERSION
        || server.storage.schema != OVERVIEW_LEGACY_SCHEMA_VERSION
        || f.project != OverviewProjectState::Registered
        || f.workspace != OverviewWorkspaceState::Matched
        || f.subject != OverviewSubjectState::Agent
        || f.grant != OverviewGrantState::Read
        || f.other_grants != OverviewOtherGrants::No
        || f.clock != OverviewClockState::Available
        || !matches!(
            (f.protection, f.permit.as_ref().map(|p| p.state)),
            (
                OverviewProtectionState::Disabled,
                Some(OverviewPermitState::NotApplicable)
            ) | (
                OverviewProtectionState::Enabled,
                Some(OverviewPermitState::NoneVisible)
            )
        )
        || local.receipt != OverviewReceiptState::Matched
        || local.role != OverviewRoleKind::Read
        || local.files != OverviewFilesState::Matched
        || local.client != expected_client
    {
        return false;
    }
    match &f.credentials {
        Some(c) if c.state == OverviewCountState::Unknown => true,
        Some(c) if c.state == OverviewCountState::Known => {
            c.undetermined == Some(0)
                && c.pending == Some(0)
                && (c.active == Some(1) || (c.active == Some(0) && c.expired.unwrap_or(0) >= 1))
        }
        _ => false,
    }
}

async fn execute_parked(deadline: Instant, cancelled: Arc<AtomicBool>) -> Report {
    let check_time = || !cancelled.load(Ordering::Acquire) && Instant::now() < deadline;

    if env::var_os(ENV_AUTH_TOKEN_VAR).is_some() || !check_time() {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }

    // Zero network, zero secret reads, zero persistent creates/writes.
    let mut store = match Store::open() {
        Ok(s) => s,
        Err(_) => return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown),
    };
    if store.load_daily_state().is_err() || store.has_conflicting_state() {
        return Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown);
    }
    if store.pending().is_some() || store.reissue_pending().is_some() {
        return Report::attention(ShutdownState::NotSent, HandoffState::Unknown, "pending");
    }
    let is_upgrade_handoff = store.upgrade_handoff_bytes().is_some();
    let presence = if store.handoff_bytes().is_some() || is_upgrade_handoff {
        HandoffPresence::Present
    } else {
        HandoffPresence::Absent
    };
    let handoff_state_unverified = match presence {
        HandoffPresence::Absent => HandoffState::Absent,
        HandoffPresence::Present => HandoffState::Unknown,
    };

    let Some(profile_bytes) = store.bytes() else {
        return Report::unavailable(ShutdownState::NotSent, handoff_state_unverified);
    };
    let Ok(profile) = Profile::parse(profile_bytes) else {
        return Report::unavailable(ShutdownState::NotSent, handoff_state_unverified);
    };
    let (Some(profile_key), Some(profile_sha256)) = (
        store.profile_key().map(str::to_owned),
        store.profile_sha256(),
    ) else {
        return Report::unavailable(ShutdownState::NotSent, handoff_state_unverified);
    };

    if profile.target.backend != OverviewBackend::File {
        return Report::attention(
            ShutdownState::NotSent,
            handoff_state_unverified,
            "unsupported_backend",
        );
    }
    if store.identities()
        != Some((
            profile.pins.app_base.as_str(),
            profile.pins.profile_dir.as_str(),
        ))
    {
        return Report::attention(
            ShutdownState::NotSent,
            handoff_state_unverified,
            "binding_changed",
        );
    }

    let parsed_handoff = match store
        .handoff_bytes()
        .or_else(|| store.upgrade_handoff_bytes())
    {
        Some(bytes) => match Handoff::parse(bytes) {
            Ok(h) => Some(h),
            Err(_) => return Report::unavailable(ShutdownState::Unknown, HandoffState::Unknown),
        },
        None => None,
    };

    if !check_time() {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    }

    // Verify D, R, I, W paths without creating anything.
    let raw_data = Path::new(&profile.target.data_dir);
    let raw_runtime_base = Path::new(&profile.target.runtime_dir);
    let raw_workspace = Path::new(&profile.target.workspace_root);

    let Ok((canonical_data, data_key)) = verify_non_git_private_dir(raw_data) else {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    };
    let Ok((canonical_runtime_base, runtime_base_key)) =
        verify_non_git_private_dir(raw_runtime_base)
    else {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    };
    let Ok((canonical_workspace_root, workspace_key)) = verify_workspace_dir(raw_workspace) else {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    };

    if canonical_workspace_root.starts_with(&canonical_data)
        || canonical_workspace_root.starts_with(&canonical_runtime_base)
        || canonical_data.starts_with(&canonical_workspace_root)
        || canonical_runtime_base.starts_with(&canonical_workspace_root)
        || workspace_key == data_key
        || workspace_key == runtime_base_key
    {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    }

    let targets = [
        (canonical_data.as_path(), data_key.as_str()),
        (canonical_runtime_base.as_path(), runtime_base_key.as_str()),
        (canonical_workspace_root.as_path(), workspace_key.as_str()),
    ];
    if store.separated(targets).is_err() {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    }

    let Ok(paths) = existing_explicit_paths(&canonical_data, &canonical_runtime_base) else {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    };
    let Ok(runtime_dir_key) = managed_key(&paths.runtime_dir, true) else {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    };

    if data_key != profile.pins.data
        || runtime_base_key != profile.pins.runtime_base
        || runtime_dir_key != profile.pins.runtime_dir
        || workspace_key != profile.pins.workspace
    {
        return Report::attention(
            ShutdownState::Unknown,
            handoff_state_unverified,
            "binding_changed",
        );
    }

    // Lock existing workspace-config.lock (shared, if present) and existing daemon.lock L (shared).
    let cfg_lock_path = paths.data_dir.join("workspace-config.lock");
    let cfg_lock_pair = if is_not_found(&cfg_lock_path) {
        None
    } else {
        let Ok((file, key)) = open_existing_config_lock_with_key(&paths.data_dir) else {
            return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
        };
        if file.try_lock_shared().is_err() {
            return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
        }
        if !verify_held_config_lock(&file, &paths.data_dir, &key) {
            return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
        }
        Some((file, key))
    };

    let mut daemon_lock =
        match HeldExistingLock::try_lock_shared(&paths.lock_file, &profile.pins.daemon_lock) {
            Ok(lock) => lock,
            Err(ExistingLockError::KeyMismatch) => {
                return Report::attention(
                    ShutdownState::Unknown,
                    handoff_state_unverified,
                    "binding_changed",
                );
            }
            Err(
                ExistingLockError::Busy | ExistingLockError::Missing | ExistingLockError::Unsafe,
            ) => {
                return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
            }
        };

    // Inspect L last diagnostic (veto only).
    let Ok(diag) = daemon_lock.read_diagnostic() else {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    };
    if diag.instance_id != profile.target.expected_instance {
        return Report::attention(
            ShutdownState::Unknown,
            handoff_state_unverified,
            "binding_changed",
        );
    }

    if !is_not_found(&paths.endpoint_file) {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    }

    // Inspect shutdown receipt for (D, A).
    let (actual_shutdown_key, actual_shutdown_sha256) =
        match inspect_shutdown_receipt(&paths, profile.target.expected_instance) {
            ShutdownReceiptCheck::Clean { key, sha256 } => (key, sha256),
            ShutdownReceiptCheck::Failed => {
                return Report::shutdown_failed(handoff_state_unverified);
            }
            ShutdownReceiptCheck::Missing => {
                return Report::attention(
                    ShutdownState::NotSent,
                    handoff_state_unverified,
                    "not_confirmed",
                );
            }
            ShutdownReceiptCheck::Foreign => {
                return Report::attention(
                    ShutdownState::Unknown,
                    handoff_state_unverified,
                    "binding_changed",
                );
            }
            ShutdownReceiptCheck::Invalid => {
                return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
            }
        };

    // Verify strict post-stop runtime dir (ONLY auth.token & shutdown.json; never read auth.token).
    if audit_runtime_dir_stopped(&paths, None).is_err() {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    }

    // Verify strict post-stop data dir (no WAL/SHM/journal, no unknown files, single role binding).
    let role_file_name = expected_role_file_name(profile.target.principal_id);
    match audit_data_dir(&paths.data_dir, &role_file_name, false) {
        Ok(()) => {}
        Err(DataDirAuditError::ConfigChanged) => {
            return Report::attention(
                ShutdownState::Clean,
                handoff_state_unverified,
                "config_changed",
            );
        }
        Err(DataDirAuditError::Unsafe) => {
            return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
        }
    }

    let Ok(actual_db_key) = inspect_existing_database_key(&paths.data_dir, &paths.db_file) else {
        return Report::unavailable(ShutdownState::Unknown, handoff_state_unverified);
    };

    // Verify workspace config & Git local exclude under the held shared config lock.
    let Some((cfg_lock_file, actual_cfg_lock_key)) = cfg_lock_pair else {
        return Report::attention(
            ShutdownState::Clean,
            handoff_state_unverified,
            "config_changed",
        );
    };
    let Some(actual_delivery) = verify_held_delivery_strict(
        &cfg_lock_file,
        &actual_cfg_lock_key,
        &paths.data_dir,
        &canonical_workspace_root,
        &workspace_key,
        &profile,
    ) else {
        return Report::attention(
            ShutdownState::Clean,
            handoff_state_unverified,
            "config_changed",
        );
    };
    if verify_readonly_installed_git_before(
        &canonical_workspace_root,
        &workspace_key,
        profile.client,
        deadline,
    )
    .await
    .is_err()
    {
        return if !check_time() {
            Report::unavailable(ShutdownState::Unknown, handoff_state_unverified)
        } else {
            Report::attention(
                ShutdownState::Clean,
                handoff_state_unverified,
                "config_changed",
            )
        };
    }

    // Clean shutdown + config are verified; now check the handoff file!
    // Never fabricate a handoff or promote a clean shutdown without a matching handoff.
    let Some(handoff) = parsed_handoff else {
        return Report::attention(ShutdownState::Clean, HandoffState::Absent, "not_confirmed");
    };

    if handoff.profile_key != profile_key
        || handoff.profile_sha256 != profile_sha256
        || handoff.database_key != actual_db_key
        || handoff.shutdown_key != actual_shutdown_key
        || handoff.shutdown_sha256 != actual_shutdown_sha256
    {
        return Report::attention(
            ShutdownState::Clean,
            HandoffState::Unknown,
            "binding_changed",
        );
    }
    if handoff.config_lock_key != actual_cfg_lock_key
        || handoff.delivery_sha256 != actual_delivery.delivery_sha256
    {
        return Report::attention(
            ShutdownState::Clean,
            HandoffState::Unknown,
            "config_changed",
        );
    }

    // Final re-check before reporting observed.
    if !check_time()
        || store.verify_daily_state().is_err()
        || store.separated(targets).is_err()
        || !daemon_lock.verify_unchanged()
        || !verify_held_config_lock(&cfg_lock_file, &paths.data_dir, &actual_cfg_lock_key)
        || !is_not_found(&paths.endpoint_file)
        || audit_runtime_dir_stopped(&paths, None).is_err()
        || audit_data_dir(&paths.data_dir, &role_file_name, false).is_err()
        || inspect_existing_database_key(&paths.data_dir, &paths.db_file)
            .ok()
            .as_deref()
            != Some(actual_db_key.as_str())
        || verify_readonly_installed_dirs(&canonical_workspace_root, &workspace_key, profile.client)
            .is_err()
    {
        return Report::unavailable(ShutdownState::Unknown, HandoffState::Unknown);
    }

    Report::parked(if is_upgrade_handoff {
        "upgrade_handoff"
    } else {
        "observed"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_key(n: u64) -> String {
        if cfg!(windows) {
            format!("1:{n:032x}")
        } else {
            format!("1:{n:x}")
        }
    }

    #[test]
    fn handoff_strict_parse_rejects_unknown_duplicate_oversized_and_bad_hex() {
        let valid = Handoff {
            version: 1,
            profile_key: sample_key(1),
            profile_sha256: "a".repeat(64),
            database_key: sample_key(2),
            config_lock_key: sample_key(3),
            delivery_sha256: "b".repeat(64),
            shutdown_key: sample_key(4),
            shutdown_sha256: "c".repeat(64),
        };
        let bytes = valid.to_strict_bytes().unwrap();
        assert_eq!(Handoff::parse(&bytes).unwrap(), valid);
        let text = String::from_utf8(bytes.clone()).unwrap();

        // Unknown field, duplicate field, wrong version, bad hex, bad key, trailing garbage, >4KiB.
        for bad in [
            text.replace("\"version\":1", "\"version\":2"),
            text.replace("\"version\":1,", "\"version\":1,\"version\":1,"),
            text.replace("\"version\":1,", "\"version\":1,\"extra\":0,"),
            text.replace(&"a".repeat(64), &"A".repeat(64)),
            text.replace(&"b".repeat(64), &"b".repeat(63)),
            text.replace(&sample_key(2), "not-a-key"),
            format!("{text}{{}}"),
            format!("[{text}]"),
            format!("{} ", " ".repeat(HANDOFF_LIMIT)),
        ] {
            assert_eq!(
                Handoff::parse(bad.as_bytes()),
                Err(Failure::Invalid),
                "{bad}"
            );
        }
    }

    #[test]
    fn strict_shutdown_receipt_rejects_arrays_unknown_fields_and_non_canonical_uuid() {
        let id = Uuid::new_v4();
        let data_id = "a".repeat(64);
        let valid = format!(r#"{{"instance_id":"{id}","data_dir_id":"{data_id}","failures":[]}}"#);
        let parsed = parse_strict_shutdown_receipt(valid.as_bytes()).unwrap();
        assert_eq!(parsed.instance_id, id);
        assert_eq!(parsed.data_dir_id, data_id);
        assert!(parsed.failures.is_empty());

        let upper_id = id.to_string().to_ascii_uppercase();
        for bad in [
            format!(r#"["{id}","{data_id}",[]]"#),
            format!(r#"{{"instance_id":"{upper_id}","data_dir_id":"{data_id}","failures":[]}}"#),
            format!(
                r#"{{"instance_id":"{id}","data_dir_id":"{data_id}","failures":[],"extra":1}}"#
            ),
            format!(
                r#"{{"instance_id":"{id}","data_dir_id":"{data_id}","failures":[],"failures":[]}}"#
            ),
            format!(
                r#"{{"instance_id":"{id}","data_dir_id":"{}","failures":[]}}"#,
                "A".repeat(64)
            ),
            format!("{valid}{{}}"),
        ] {
            assert!(
                parse_strict_shutdown_receipt(bad.as_bytes()).is_none(),
                "must reject malformed receipt: {bad}"
            );
        }
    }

    #[test]
    fn upgrade_park_server_ok_permits_only_v13_credential_limit_or_expiry() {
        use mnemosyne_protocol::overview::*;
        let make_server =
            |control: &str, schema: u32, creds: OverviewCredentials| OverviewServerSection {
                instance: OverviewInstanceMatch::Matched,
                control: control.into(),
                backend: OverviewBackend::File,
                storage: OverviewStorageSection {
                    state: OverviewStorageState::Healthy,
                    schema,
                    integrity: true,
                    foreign_keys: true,
                    wal: true,
                },
                facts: ServerFacts {
                    project: OverviewProjectState::Registered,
                    workspace: OverviewWorkspaceState::Matched,
                    subject: OverviewSubjectState::Agent,
                    grant: OverviewGrantState::Read,
                    other_grants: OverviewOtherGrants::No,
                    credentials: Some(creds),
                    protection: OverviewProtectionState::Disabled,
                    clock: OverviewClockState::Available,
                    permit: Some(OverviewPermit::state_only(
                        OverviewPermitState::NotApplicable,
                    )),
                },
            };
        let local = OverviewLocalSection {
            receipt: OverviewReceiptState::Matched,
            client: OverviewClientKind::Codex,
            role: OverviewRoleKind::Read,
            files: OverviewFilesState::Matched,
        };
        // 1.4/v13 with Unknown (credential_limit) -> OK
        assert!(upgrade_park_server_ok(
            &make_server("1.4", 13, OverviewCredentials::unknown()),
            &local,
            OverviewClientKind::Codex
        ));
        // 1.4/v13 with Expired -> OK
        assert!(upgrade_park_server_ok(
            &make_server(
                "1.4",
                13,
                OverviewCredentials {
                    state: OverviewCountState::Known,
                    active: Some(0),
                    expired: Some(1),
                    revoked: Some(0),
                    undetermined: Some(0),
                    pending: Some(0),
                }
            ),
            &local,
            OverviewClientKind::Codex
        ));
        // 1.5/v14 -> REJECTED (not legacy upgrade target)
        assert!(!upgrade_park_server_ok(
            &make_server("1.5", 14, OverviewCredentials::unknown()),
            &local,
            OverviewClientKind::Codex
        ));
        // 1.4/v13 with pending issuance -> REJECTED
        assert!(!upgrade_park_server_ok(
            &make_server(
                "1.4",
                13,
                OverviewCredentials {
                    state: OverviewCountState::Known,
                    active: Some(0),
                    expired: Some(1),
                    revoked: Some(0),
                    undetermined: Some(0),
                    pending: Some(1),
                }
            ),
            &local,
            OverviewClientKind::Codex
        ));
        // 1.4/v13 with other_grants -> REJECTED
        let mut bad = make_server("1.4", 13, OverviewCredentials::unknown());
        bad.facts.other_grants = OverviewOtherGrants::Yes;
        assert!(!upgrade_park_server_ok(
            &bad,
            &local,
            OverviewClientKind::Codex
        ));
    }

    #[test]
    fn phase_interruption_preserves_unknown_ambiguity_priority() {
        assert_eq!(
            Report::for_phase_interruption(PHASE_PRE_DISPATCH, false, true),
            Report::unavailable(ShutdownState::NotSent, HandoffState::Unknown)
        );
        assert_eq!(
            Report::for_phase_interruption(PHASE_PRE_DISPATCH, true, true),
            Report::stop_unknown()
        );
        assert_eq!(
            Report::for_phase_interruption(PHASE_DISPATCHED, true, true),
            Report::stop_unknown()
        );
        assert_eq!(
            Report::for_phase_interruption(PHASE_CLEAN_VERIFIED, true, true),
            Report::handoff_failed(HandoffState::Absent)
        );
        assert_eq!(
            Report::for_phase_interruption(PHASE_PUBLISHING_HANDOFF, true, true),
            Report::handoff_unknown()
        );
        assert_eq!(
            Report::for_phase_interruption(PHASE_DONE, true, true),
            Report::handoff_unknown()
        );
    }
}
