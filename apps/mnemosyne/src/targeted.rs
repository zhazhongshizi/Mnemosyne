//! Opt-in lifecycle commands. Keep legacy discovery and output unchanged.
use super::*;
pub(super) mod checked;
use mnemosyne_bridge::control::TargetedControl;
use mnemosyne_platform::{
    ENV_AUTH_TOKEN_VAR, endpoint::publication_is_live, lock::LockObservation,
    paths::observation_paths, read_endpoint_checked, workspace::validate_local_path,
};
use mnemosyne_protocol::{
    CredentialBackendKind, DEFAULT_CONTROL_PATH, DEFAULT_MCP_PATH, ShutdownFailure,
};
use std::{fs, io::ErrorKind, path::Path};

#[derive(Serialize)]
struct Report {
    version: u8,
    state: &'static str,
    reason: &'static str,
    instance_id: Option<Uuid>,
    expected_shutdown: &'static str,
    failures: Vec<ShutdownFailure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    control: Option<&'static str>,
    persistence: &'static str,
    admin_secret_cleanup: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<&'static str>,
}

impl Report {
    fn new(state: &'static str, reason: &'static str) -> Self {
        Self {
            version: 1,
            state,
            reason,
            instance_id: None,
            expected_shutdown: "unverified",
            failures: vec![],
            schema_version: None,
            control: None,
            persistence: "unknown",
            admin_secret_cleanup: "not_requested",
            next: None,
        }
    }
    fn unknown(reason: &'static str) -> Self {
        Self::new("unknown", reason)
    }

    fn exit(&self) -> ExitCode {
        ExitCode::from(match self.state {
            "running" | "stopped" | "ready" | "already_running" => 0,
            "invalid_arguments" => 2,
            "not_running_observed" if self.failures.is_empty() => 6,
            _ => 1,
        })
    }

    fn emit(self, json: bool) -> ExitCode {
        // Nothing from an untrusted message, filesystem error or URL is rendered.
        let mut line = format!(
            "{}  reason={}  expected_shutdown={}",
            self.state, self.reason, self.expected_shutdown
        );
        if let Some(id) = self.instance_id {
            line.push_str(&format!("  instance={id}"));
        }
        if let Some(next) = self.next {
            line.push_str(&format!("  next={next}"));
        }
        if let Some(schema) = self.schema_version {
            line.push_str(&format!(
                "  control={CONTROL_PROTOCOL_VERSION}  db=v{schema}  health=ok  persistence=unknown"
            ));
        }
        if !self.failures.is_empty() {
            line.push_str(&format!("  failures={:?}", self.failures));
        }
        if self.state == "stopped" {
            line.push_str("  admin_secret_cleanup=not_requested");
        }
        print_output(json, &self, &line);
        self.exit()
    }

    // Caller has already observed the original data lock free.
    fn receipt(mut self, p: &ResolvedPaths, expected: Uuid) -> Self {
        if let Ok(receipt) = read_shutdown_outcome(p, expected) {
            self.expected_shutdown = if receipt.failures.is_empty() {
                "clean"
            } else {
                "failed"
            };
            // Bound output even for malformed receipts with repeated categories.
            for failure in receipt.failures {
                if !self.failures.contains(&failure) {
                    self.failures.push(failure)
                }
            }
        }
        self
    }
}

// Only used for parser errors: clap may otherwise echo the invalid value.
// Inspect raw option names, not their potentially non-Unicode contents.
pub(super) fn requested() -> bool {
    env::args_os().skip(1).any(|arg| {
        let name = arg.as_encoded_bytes().split(|b| *b == b'=').next();
        matches!(
            name,
            Some(
                b"--summary"
                    | b"--expect-instance"
                    | b"--checked"
                    | b"--init-empty"
                    | b"--restart-after"
                    | b"--checked-child"
            )
        )
    })
}

pub(super) fn invalid_input(json: bool) -> ExitCode {
    Report::new("invalid_arguments", "invalid_cli_input").emit(json)
}

pub(super) fn runtime_failed(json: bool) -> ExitCode {
    Report::unknown("runtime_unavailable").emit(json)
}

fn missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

fn failed(err: BridgeError) -> Report {
    match err {
        BridgeError::InstanceChanged => Report::new("instance_changed", "target_mismatch"),
        BridgeError::UnverifiedTarget => Report::unknown("ownership_unverified"),
        BridgeError::HttpStatus { status: 401, .. } => {
            Report::new("blocked", "authentication_failed")
        }
        BridgeError::HttpStatus { status: 403, .. } => Report::new("blocked", "forbidden"),
        BridgeError::HttpStatus { status: 409, .. } => {
            Report::new("blocked", "instance_or_management_conflict")
        }
        BridgeError::HttpStatus { status: 429, .. } => Report::unknown("busy"),
        BridgeError::Unreachable(_) => Report::unknown("unreachable"),
        BridgeError::Platform(_) => Report::new("blocked", "local_check_failed"),
        _ => Report::unknown("control_failed"),
    }
}

pub(super) async fn run(cli: &Cli, expected: Option<Uuid>, stop_ms: Option<u64>) -> ExitCode {
    let task = observe(cli, expected, stop_ms);
    let result = if stop_ms.is_some() {
        tokio::select! {
            biased;
            _ = tokio::signal::ctrl_c() => Report::new("outcome_unknown","interrupted"),
            result = task => result,
        }
    } else {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap_or_else(|_| Report::unknown("timeout"))
    };
    result.emit(cli.json)
}

async fn observe(cli: &Cli, expected: Option<Uuid>, stop_ms: Option<u64>) -> Report {
    let (Some(data), Some(runtime), CredentialBackendArg::File) =
        (&cli.data_dir, &cli.runtime_dir, cli.credential_backend)
    else {
        return Report::new(
            "invalid_arguments",
            "explicit_directories_and_file_backend_required",
        );
    };
    if validate_local_path(data).is_err()
        || validate_local_path(runtime).is_err()
        || expected.is_some_and(|id| id.is_nil())
    {
        return Report::new(
            "invalid_arguments",
            "absolute_local_paths_and_valid_target_required",
        );
    }
    if env::var_os(ENV_AUTH_TOKEN_VAR).is_some() {
        return Report::new("blocked", "environment_override");
    }
    if missing(data) {
        return Report::unknown("missing_data_directory");
    }
    if mnemosyne_platform::workspace::managed_key(data, true).is_err() {
        return Report::new("blocked", "unsafe_data_directory");
    }
    let Ok(p) = observation_paths(data, runtime) else {
        return Report::new("blocked", "unsafe_data_directory");
    };
    let lock = match DataDirLock::observe(&p.lock_file) {
        Ok(LockObservation::Missing) => return Report::unknown("missing_lock"),
        Err(_) => return Report::unknown("lock_unreadable"),
        Ok(lock) => lock,
    };
    let runtime_missing = missing(runtime);
    if !runtime_missing
        && (verify_private_dir(runtime).is_err()
            || mnemosyne_platform::workspace::managed_key(runtime, true).is_err())
    {
        return Report::new("blocked", "unsafe_runtime");
    }
    if runtime_missing || missing(&p.runtime_dir) {
        return Report::unknown(if lock == LockObservation::Busy {
            "lock_busy_no_endpoint"
        } else {
            "missing_runtime"
        });
    }
    if verify_private_dir(&p.runtime_dir).is_err() {
        return Report::new("blocked", "unsafe_runtime");
    }
    let ep = match read_endpoint_checked(&p) {
        Ok(ep) => ep,
        Err(PlatformError::EndpointNotFound(_)) => {
            if lock == LockObservation::Busy {
                return Report::unknown("lock_busy_no_endpoint");
            }
            if !matches!(
                DataDirLock::observe(&p.lock_file),
                Ok(LockObservation::Free)
            ) {
                return Report::unknown("lock_changed");
            }
            let report = Report::new("not_running_observed", "no_endpoint");
            return match expected {
                Some(id) => report.receipt(&p, id),
                None => report,
            };
        }
        Err(e) if e == mnemosyne_platform::endpoint::ownership_error() => {
            return Report::new("blocked", "foreign_discovery");
        }
        Err(
            PlatformError::Protocol(mnemosyne_protocol::ProtocolError::InvalidMetadata(_))
            | PlatformError::InvalidArgument(_),
        ) => return Report::new("damaged", "invalid_discovery"),
        Err(_) => return Report::new("blocked", "unsafe_or_incompatible_discovery"),
    };
    if expected.is_some_and(|id| ep.instance_id != id) {
        return Report::new("instance_changed", "target_mismatch");
    }
    if ep.credential_backend != CredentialBackendKind::ProtectedSecretFile
        || ep.credential_revoked
        || ep.control_path != DEFAULT_CONTROL_PATH
        || ep.mcp_path != DEFAULT_MCP_PATH
        || (ep.control_protocol_version != CONTROL_PROTOCOL_VERSION
            && ep.control_protocol_version != mnemosyne_protocol::PREVIOUS_CONTROL_PROTOCOL_VERSION)
    {
        return Report::new("blocked", "incompatible_discovery");
    }
    if lock == LockObservation::Free {
        return Report::new("stale_candidate", "unlocked_endpoint");
    }
    if !publication_is_live(&p, &ep) {
        return Report::unknown("ownership_unverified");
    }
    let Some(id) = expected else {
        return Report::new("local_only", "trusted_instance_required");
    };
    let Ok(target) = TargetedControl::new(p.clone(), id, ep) else {
        return Report::unknown("ownership_unverified");
    };
    if let Some(ms) = stop_ms {
        return stop(target, &p, id, ms).await;
    }

    let (ep, s) = match target.status().await {
        Ok(result) => result,
        Err(e) => return failed(e),
    };
    if s.instance_id != id
        || s.control_protocol_version != ep.control_protocol_version
        || s.http_addr != ep.http_addr
        || s.credential_backend != ep.credential_backend
        || s.credential_generation != ep.credential_generation
    {
        return Report::new("degraded", "status_mismatch");
    }
    if !s.storage.integrity_ok
        || !s.storage.foreign_keys_enabled
        || !s.storage.journal_mode.eq_ignore_ascii_case("wal")
        || !s.capabilities.singleton_daemon
    {
        return Report::new("degraded", "unhealthy");
    }
    let control_ver = if s.control_protocol_version == CONTROL_PROTOCOL_VERSION {
        CONTROL_PROTOCOL_VERSION
    } else {
        mnemosyne_protocol::PREVIOUS_CONTROL_PROTOCOL_VERSION
    };
    Report {
        instance_id: Some(id),
        schema_version: Some(s.storage.schema_version),
        control: Some(control_ver),
        ..Report::new("running", "verified")
    }
}

async fn stop(target: TargetedControl, p: &ResolvedPaths, id: Uuid, ms: u64) -> Report {
    let acknowledged = match target.shutdown().await {
        Ok(()) => true,
        Err(
            BridgeError::PostSendFailure(_)
            | BridgeError::InvalidResponse(_)
            | BridgeError::HttpStatus {
                status: 408 | 500..=599,
                ..
            },
        ) => false,
        Err(e) => return failed(e),
    };
    // No control requests after dispatch, even if the acknowledgement was lost.
    let start = Instant::now();
    let wait = Duration::from_millis(ms.max(200));
    let unknown = Report::new(
        "outcome_unknown",
        if acknowledged {
            "shutdown_unverified"
        } else {
            "ack_unconfirmed"
        },
    );
    loop {
        match DataDirLock::observe(&p.lock_file) {
            Ok(LockObservation::Free) => {
                if !target.same_layout() {
                    return unknown;
                }
                let mut result = unknown.receipt(p, id);
                if result.expected_shutdown == "failed" {
                    result.state = "shutdown_failed";
                    result.reason = "receipt_failures";
                } else if acknowledged && result.expected_shutdown == "clean" {
                    result.state = "stopped";
                    result.reason = "receipt_matched";
                    result.instance_id = Some(id);
                }
                return result;
            }
            Ok(LockObservation::Busy) if start.elapsed() < wait => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            _ => return unknown,
        }
    }
}
