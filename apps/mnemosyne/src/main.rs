#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use std::{
    env,
    ffi::OsString,
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

use clap::{Parser, Subcommand, ValueEnum};
use mnemosyne_bridge::{BridgeError, ControlClient, StdioBridgeConfig, run_stdio_bridge};
use mnemosyne_daemon::{DaemonConfig, DaemonError, RunningDaemon};
use mnemosyne_platform::{
    CredentialManager, CredentialPolicy, DataDirLock, PlatformError, ResolvedPaths,
    detect_wsl_environment, read_shutdown_outcome, resolve_and_prepare_paths,
    spawn_detached_background, verify_private_dir, windows_path_to_wsl, wsl_path_to_windows,
};
use mnemosyne_protocol::{CONTROL_PROTOCOL_VERSION, ControlAckResponse};
use serde::Serialize;
use uuid::Uuid;

mod daily;
mod identity_cli;
mod legacy_header;
mod overview;
mod targeted;

#[derive(Debug, clap::Args)]
struct BridgeLimits {
    /// Stop after N seconds with no jobs or pending replies (1..86400, off by default).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86400))]
    idle_timeout_secs: Option<u64>,
    /// Stop dispatch after N seconds of bridge runtime (1..86400, off by default).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86400))]
    max_runtime_secs: Option<u64>,
    /// Exit on a second instance-confirmed pre-dispatch authentication rejection.
    #[arg(long)]
    exit_on_auth_failure: bool,
}

mod workspace_config;
use identity_cli::IdentityAction;

const DEFAULT_STOP_WAIT_MS: u64 = 3000;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CredentialBackendArg {
    Auto,
    OsKeyring,
    File,
}

impl From<CredentialBackendArg> for CredentialPolicy {
    fn from(value: CredentialBackendArg) -> Self {
        match value {
            CredentialBackendArg::Auto => Self::AutoSafe,
            CredentialBackendArg::OsKeyring => Self::OsKeyringOnly,
            CredentialBackendArg::File => Self::ProtectedFileOnly,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "mnemosyne",
    about = "Mnemosyne local daemon, CLI, and MCP thin bridge",
    after_help = "Pending synthetic resume: mnemosyne [--json] daily reconcile --confirm (never starts or stops a daemon)"
)]
struct Cli {
    /// Override data directory (defaults to OS user-local app data directory).
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Override the protected base directory for per-data-directory discovery.
    #[arg(long, global = true)]
    runtime_dir: Option<PathBuf>,

    /// Credential storage policy (`auto`, `os-keyring`, or `file`).
    #[arg(long, value_enum, default_value_t = CredentialBackendArg::Auto, global = true)]
    credential_backend: CredentialBackendArg,

    /// Emit machine-readable JSON output (ignored by `mcp`, which strictly speaks JSON-RPC on stdout).
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Inspect only the SQLite main-image header of an explicitly stopped historical layout (no migration).
    LegacyHeader {
        /// Trusted prior instance from the operator's record, not inferred from disk.
        #[arg(long)]
        expect_instance: Uuid,
    },
    /// Preview, install or remove one local project MCP adapter.
    WorkspaceConfig(workspace_config::Options),
    /// Inspect one explicit target instance, project, registered workspace, and Agent subject via stdin JSON.
    Overview {
        /// Read the strict v1 target query object from non-terminal standard input.
        #[arg(long, required = true)]
        stdin: bool,
    },
    /// Run the single-instance Mnemosyne daemon in the foreground.
    Daemon {
        #[arg(long, hide = true)]
        checked_child: Option<String>,
        #[arg(long, hide = true, requires = "checked_child")]
        previous: Option<Uuid>,
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long, default_value_t = 2000)]
        header_timeout_ms: u64,
        #[arg(long, default_value_t = 5000)]
        request_timeout_ms: u64,
        #[arg(long, default_value_t = 64)]
        max_connections: usize,
        #[arg(long, default_value_t = 32)]
        max_in_flight: usize,
    },
    /// Ensure the background daemon is running for this data directory and wait until healthy.
    Start {
        /// Verify an explicit synthetic file-backed layout before launching.
        #[arg(long)]
        checked: bool,
        /// Initialize only an existing empty private pair of directories.
        #[arg(long, requires = "checked", group = "intent")]
        init_empty: bool,
        /// Restart only after the trusted instance's clean shutdown.
        #[arg(long, requires = "checked", group = "intent")]
        restart_after: Option<Uuid>,
        /// Verify this running instance only. Never spawn a replacement.
        #[arg(long, requires = "checked", group = "intent")]
        expect_instance: Option<Uuid>,
        #[arg(long, default_value_t = 5000)]
        wait_ms: u64,
    },
    /// Gracefully stop the running daemon for this data directory.
    Stop {
        #[arg(long, default_value_t = DEFAULT_STOP_WAIT_MS)]
        wait_ms: u64,
        /// Stop only this trusted instance (explicit private directories and file backend).
        #[arg(long)]
        expect_instance: Option<Uuid>,
    },
    /// Query running daemon status and detect stale endpoints.
    Status {
        /// Redacted observation. No network or secret reads without --expect-instance.
        #[arg(long)]
        summary: bool,
        /// UUID from the trusted startup announcement, never inferred from discovery.
        #[arg(long, requires = "summary")]
        expect_instance: Option<Uuid>,
    },
    /// Inspect local directories, permissions/ACLs, credential backend, daemon, and WSL2 interop.
    Doctor,
    /// Rotate or revoke the active authentication token.
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
    /// Manage projects, workspace bindings and Agent access as the local administrator.
    Identity {
        #[command(subcommand)]
        action: IdentityAction,
    },
    /// Run the stateless MCP stdio thin bridge connecting stdin/stdout to the local daemon.
    Mcp {
        #[command(flatten)]
        limits: BridgeLimits,
        /// Public selector returned by identity issue-credential.
        #[arg(
            long,
            required_unless_present = "admin_probe",
            conflicts_with = "admin_probe"
        )]
        agent_credential: Option<Uuid>,
        /// Bound to the generated shared read-only workspace delivery.
        #[arg(
            long,
            value_enum,
            requires = "agent_credential",
            conflicts_with = "admin_probe"
        )]
        managed_client: Option<workspace_config::Client>,
        /// Explicit privileged diagnostics; for trusted local test operators only.
        #[arg(long)]
        admin_probe: bool,
        #[arg(long, default_value_t = 500)]
        connect_timeout_ms: u64,
        #[arg(long, default_value_t = 10000)]
        request_timeout_ms: u64,
    },
    /// Translate Windows and WSL2 workspace paths via PAL rules.
    WslPath {
        #[arg(long, conflicts_with = "to_windows")]
        to_wsl: Option<String>,
        #[arg(long, conflicts_with = "to_wsl")]
        to_windows: Option<String>,
        #[arg(long, default_value = "/mnt")]
        mount_root: String,
        #[arg(long)]
        distro: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum TokenAction {
    /// Rotate the daemon-managed 256-bit bearer credential.
    Rotate,
    /// Revoke the active daemon-managed credential and gracefully stop the daemon.
    Revoke,
}

#[derive(Serialize)]
struct DoctorReport {
    control_protocol_version: &'static str,
    data_dir: String,
    runtime_dir: String,
    data_dir_private: bool,
    runtime_dir_private: bool,
    os_keyring_available: bool,
    daemon_state: &'static str,
    daemon_instance_id: Option<String>,
    wsl: mnemosyne_platform::WslEnvironmentInfo,
}

fn exit_code_for_platform(err: &PlatformError) -> ExitCode {
    match err {
        PlatformError::InvalidArgument(_)
        | PlatformError::InvalidCredentialFormat(_)
        | PlatformError::PathMapping(_) => ExitCode::from(2),
        PlatformError::PermissionTooBroad { .. }
        | PlatformError::SymlinkRejected(_)
        | PlatformError::InsecureCredentialStorage(_) => ExitCode::from(3),
        PlatformError::AlreadyLocked(_) => ExitCode::from(4),
        PlatformError::CredentialNotFound(_) => ExitCode::from(5),
        PlatformError::EndpointNotFound(_) => ExitCode::from(6),
        PlatformError::Protocol(_) => ExitCode::from(7),
        PlatformError::Io { .. } => ExitCode::from(1),
    }
}

fn exit_code_for_daemon(err: &DaemonError) -> ExitCode {
    match err {
        DaemonError::Platform(p) => exit_code_for_platform(p),
        DaemonError::InvalidConfig(_) => ExitCode::from(2),
        DaemonError::Storage(_) | DaemonError::Io(_) | DaemonError::Shutdown(_) => {
            ExitCode::FAILURE
        }
    }
}

fn print_output<T: Serialize>(as_json: bool, payload: &T, human_summary: &str) {
    if as_json {
        if let Ok(s) = serde_json::to_string_pretty(payload) {
            println!("{s}");
        }
    } else {
        println!("{human_summary}");
    }
}

async fn wait_for_shutdown(
    paths: &ResolvedPaths,
    ack: &ControlAckResponse,
    wait_ms: u64,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.max(200));
    while !DataDirLock::is_unlocked(&paths.lock_file) {
        if Instant::now() >= deadline {
            return Err("daemon still owns the data lock; shutdown outcome unknown".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let outcome = read_shutdown_outcome(paths, ack.instance_id)
        .map_err(|_| format!("no matching shutdown outcome for {}", ack.instance_id))?;
    if !outcome.failures.is_empty() {
        return Err(format!(
            "daemon exited with shutdown failures: {:?}",
            outcome.failures
        ));
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Some(code) = daily::dispatch() {
        return code;
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) if err.use_stderr() && overview::requested() => {
            return overview::invalid_input(overview::json_requested());
        }
        Err(err) if err.use_stderr() && targeted::requested() => {
            return targeted::invalid_input(env::args_os().skip(1).any(|s| s == "--json"));
        }
        Err(err) => err.exit(),
    };
    if matches!(cli.command, Commands::Overview { .. }) && !overview::exact_argv_is_valid() {
        return overview::invalid_input(cli.json);
    }
    let detach_runtime_on_exit = matches!(
        cli.command,
        Commands::Mcp { .. } | Commands::Overview { .. }
    );
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) if matches!(cli.command, Commands::Overview { .. }) => {
            return overview::runtime_failed(cli.json);
        }
        Err(_)
            if matches!(
                cli.command,
                Commands::Status { summary: true, .. }
                    | Commands::Start { checked: true, .. }
                    | Commands::Stop {
                        expect_instance: Some(_),
                        ..
                    }
            ) =>
        {
            return targeted::runtime_failed(cli.json);
        }
        Err(err) => {
            eprintln!("mnemosyne: failed to start runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    let status = runtime.block_on(run(cli));
    if detach_runtime_on_exit {
        // Tokio's OS stdio and blocking tasks may wait on an unresponsive peer or
        // OS service; detach background threads so the CLI exits promptly on deadline.
        runtime.shutdown_background();
    }
    status
}

async fn run(cli: Cli) -> ExitCode {
    let policy = CredentialPolicy::from(cli.credential_backend);

    match cli.command {
        Commands::LegacyHeader { expect_instance } => legacy_header::run(
            cli.data_dir.as_deref(),
            cli.runtime_dir.as_deref(),
            expect_instance,
            cli.json,
        ),
        Commands::Overview { stdin: true } => overview::run(cli.json).await,
        Commands::Overview { stdin: false } => overview::invalid_input(cli.json),
        Commands::WorkspaceConfig(options) => {
            match options
                .run(cli.data_dir.as_deref(), cli.runtime_dir.as_deref(), policy)
                .await
            {
                Ok(report) => {
                    println!("{report}");
                    ExitCode::SUCCESS
                }
                Err(reason) => {
                    eprintln!("workspace-config: {reason}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Mcp {
            limits,
            connect_timeout_ms,
            request_timeout_ms,
            agent_credential,
            managed_client,
            admin_probe,
        } => {
            // CRITICAL (Phase 1B §5): `mnemosyne mcp` must NEVER emit non-protocol text on stdout.
            let paths = match resolve_and_prepare_paths(
                cli.data_dir.as_deref(),
                cli.runtime_dir.as_deref(),
            ) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("mnemosyne mcp: failed to prepare runtime paths: {err}");
                    return exit_code_for_platform(&err);
                }
            };
            if let Some(id) = agent_credential
                && workspace_config::shared::check_bridge(
                    &paths.data_dir,
                    cli.runtime_dir.as_deref(),
                    managed_client,
                    id,
                    env::args_os().skip(1),
                    daily::managed_target,
                )
                .is_err()
            {
                eprintln!("mnemosyne mcp: cannot verify managed delivery; inspect daily status");
                return ExitCode::FAILURE;
            }
            let mut cfg = match (agent_credential, admin_probe) {
                (Some(id), false) => StdioBridgeConfig::agent(
                    paths,
                    policy,
                    mnemosyne_protocol::identity::CredentialId(id),
                ),
                (None, true) => StdioBridgeConfig::admin_probe(paths, policy),
                _ => return ExitCode::FAILURE,
            };
            cfg.idle_timeout = limits.idle_timeout_secs.map(Duration::from_secs);
            cfg.max_runtime = limits.max_runtime_secs.map(Duration::from_secs);
            cfg.exit_on_auth_failure = limits.exit_on_auth_failure;
            cfg.connect_timeout = Duration::from_millis(connect_timeout_ms.max(50));
            cfg.request_timeout = Duration::from_millis(request_timeout_ms.max(100));
            if let Err(err) = run_stdio_bridge(cfg).await {
                eprintln!("mnemosyne mcp: bridge terminated with error: {err}");
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }

        Commands::Identity { action } => {
            let paths = match resolve_and_prepare_paths(
                cli.data_dir.as_deref(),
                cli.runtime_dir.as_deref(),
            ) {
                Ok(paths) => paths,
                Err(err) => {
                    eprintln!("mnemosyne identity: {err}");
                    return exit_code_for_platform(&err);
                }
            };
            let request = match mnemosyne_protocol::identity::AdminIdentityRequest::try_from(action)
            {
                Ok(request) => request,
                Err(message) => {
                    eprintln!("mnemosyne identity: {message}");
                    return ExitCode::FAILURE;
                }
            };
            match ControlClient::new(paths, policy).identity(&request).await {
                Ok(result) => {
                    print_output(cli.json, &result, &result.to_string());
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("mnemosyne identity: {err}");
                    ExitCode::FAILURE
                }
            }
        }

        Commands::Daemon {
            checked_child,
            previous,
            port,
            header_timeout_ms,
            request_timeout_ms,
            max_connections,
            max_in_flight,
        } => {
            let cfg = DaemonConfig {
                data_dir: cli.data_dir,
                runtime_dir: cli.runtime_dir,
                port,
                credential_policy: policy,
                max_connections,
                max_in_flight_requests: max_in_flight,
                header_read_timeout: Duration::from_millis(header_timeout_ms.max(50)),
                request_timeout: Duration::from_millis(request_timeout_ms.max(100)),
                ..DaemonConfig::default()
            };
            let startup = match checked_child.as_deref() {
                Some(key) => RunningDaemon::start_checked(cfg, previous, key).await,
                None => RunningDaemon::start(cfg).await,
            };
            let daemon = match startup {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("mnemosyne daemon: startup failed: {err}");
                    return exit_code_for_daemon(&err);
                }
            };
            let ep = daemon.endpoint().clone();
            if checked_child.is_some() {
                // Never panic on a late announcement to an exited parent.
                use std::io::Write;
                let _ = writeln!(std::io::stdout().lock(), "{}", ep.instance_id);
            } else {
                print_output(
                    cli.json,
                    &ep,
                    &format!(
                        "daemon started: instance={} http://{}{}",
                        ep.instance_id, ep.http_addr, ep.mcp_path
                    ),
                );
            }
            match daemon.run_until_shutdown().await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("mnemosyne daemon: shutdown error: {err}");
                    exit_code_for_daemon(&err)
                }
            }
        }

        Commands::Start {
            checked: true,
            wait_ms,
            init_empty,
            restart_after,
            expect_instance,
        } => {
            targeted::checked::run(&cli, wait_ms, init_empty, restart_after, expect_instance).await
        }
        Commands::Start { wait_ms, .. } => {
            let paths = match resolve_and_prepare_paths(
                cli.data_dir.as_deref(),
                cli.runtime_dir.as_deref(),
            ) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("mnemosyne start: {err}");
                    return exit_code_for_platform(&err);
                }
            };
            let client = ControlClient::new(paths.clone(), policy);
            if let Ok((_, status)) = client.status().await {
                print_output(
                    cli.json,
                    &serde_json::json!({
                        "state": "already_running",
                        "status": status,
                    }),
                    &format!("daemon already running (instance={})", status.instance_id),
                );
                return ExitCode::SUCCESS;
            }

            let exe = match env::current_exe() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("mnemosyne start: failed to locate current executable: {e}");
                    return ExitCode::from(1);
                }
            };

            let mut child_args: Vec<OsString> = Vec::new();
            if let Some(ref d) = cli.data_dir {
                child_args.push(OsString::from("--data-dir"));
                child_args.push(d.as_os_str().to_owned());
            }
            if let Some(ref r) = cli.runtime_dir {
                child_args.push(OsString::from("--runtime-dir"));
                child_args.push(r.as_os_str().to_owned());
            }
            let backend_str = match cli.credential_backend {
                CredentialBackendArg::Auto => "auto",
                CredentialBackendArg::OsKeyring => "os-keyring",
                CredentialBackendArg::File => "file",
            };
            child_args.push(OsString::from("--credential-backend"));
            child_args.push(OsString::from(backend_str));
            child_args.push(OsString::from("daemon"));

            if let Err(err) = spawn_detached_background(&exe, &child_args) {
                eprintln!("mnemosyne start: {err}");
                return exit_code_for_platform(&err);
            }

            let deadline = Instant::now() + Duration::from_millis(wait_ms.max(200));
            while Instant::now() < deadline {
                if let Ok((_, status)) = client.status().await {
                    print_output(
                        cli.json,
                        &serde_json::json!({
                            "state": "started",
                            "status": status,
                        }),
                        &format!(
                            "daemon ready: instance={} addr={}",
                            status.instance_id, status.http_addr
                        ),
                    );
                    return ExitCode::SUCCESS;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }

            eprintln!("mnemosyne start: timed out waiting for daemon readiness");
            ExitCode::from(1)
        }

        Commands::Stop {
            wait_ms,
            expect_instance: Some(id),
        } => targeted::run(&cli, Some(id), Some(wait_ms)).await,
        Commands::Stop {
            wait_ms,
            expect_instance: None,
        } => {
            let paths = match resolve_and_prepare_paths(
                cli.data_dir.as_deref(),
                cli.runtime_dir.as_deref(),
            ) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("mnemosyne stop: {err}");
                    return exit_code_for_platform(&err);
                }
            };
            let client = ControlClient::new(paths.clone(), policy);
            match client.shutdown().await {
                Ok(ack) => {
                    if let Err(err) = wait_for_shutdown(&paths, &ack, wait_ms).await {
                        eprintln!("mnemosyne stop: {err}");
                        return ExitCode::FAILURE;
                    }
                    print_output(
                        cli.json,
                        &serde_json::json!({ "status": "stopped", "instance_id": ack.instance_id }),
                        &format!("daemon stopped (instance={})", ack.instance_id),
                    );
                    ExitCode::SUCCESS
                }
                Err(
                    BridgeError::Platform(PlatformError::EndpointNotFound(_))
                    | BridgeError::Unreachable(_),
                ) if DataDirLock::is_unlocked(&paths.lock_file) => {
                    print_output(
                        cli.json,
                        &serde_json::json!({ "status": "not_running" }),
                        "daemon is not running",
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("mnemosyne stop: {err}");
                    ExitCode::from(1)
                }
            }
        }

        Commands::Status {
            summary: true,
            expect_instance,
        } => targeted::run(&cli, expect_instance, None).await,
        Commands::Status { summary: false, .. } => {
            let paths = match resolve_and_prepare_paths(
                cli.data_dir.as_deref(),
                cli.runtime_dir.as_deref(),
            ) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("mnemosyne status: {err}");
                    return exit_code_for_platform(&err);
                }
            };
            let client = ControlClient::new(paths, policy);
            match client.status().await {
                Ok((_, status)) => {
                    print_output(
                        cli.json,
                        &serde_json::json!({
                            "state": "running",
                            "status": status,
                        }),
                        &format!(
                            "running: instance={} addr={} sqlite={} wal={}",
                            status.instance_id,
                            status.http_addr,
                            status.storage.sqlite_version,
                            status.storage.journal_mode
                        ),
                    );
                    ExitCode::SUCCESS
                }
                Err(BridgeError::Platform(PlatformError::EndpointNotFound(_))) => {
                    print_output(
                        cli.json,
                        &serde_json::json!({ "state": "stopped" }),
                        "stopped",
                    );
                    ExitCode::from(6)
                }
                Err(BridgeError::Unreachable(detail)) => {
                    print_output(
                        cli.json,
                        &serde_json::json!({
                            "state": "stale_endpoint",
                            "detail": detail,
                        }),
                        &format!("stale_endpoint: {detail}"),
                    );
                    ExitCode::from(6)
                }
                Err(err) => {
                    eprintln!("mnemosyne status: {err}");
                    ExitCode::from(1)
                }
            }
        }

        Commands::Doctor => {
            let paths = match resolve_and_prepare_paths(
                cli.data_dir.as_deref(),
                cli.runtime_dir.as_deref(),
            ) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("mnemosyne doctor: {err}");
                    return exit_code_for_platform(&err);
                }
            };
            let data_ok = verify_private_dir(&paths.data_dir).is_ok();
            let rt_ok = verify_private_dir(&paths.runtime_dir).is_ok();
            let creds = CredentialManager::new(&paths, policy);
            let keyring_ok = creds.is_os_keyring_available();
            let client = ControlClient::new(paths.clone(), policy);
            let (daemon_state, inst_id) = match client.status().await {
                Ok((_, st)) => ("running", Some(st.instance_id.to_string())),
                Err(BridgeError::Platform(PlatformError::EndpointNotFound(_))) => ("stopped", None),
                Err(BridgeError::Unreachable(_)) => ("stale_endpoint", None),
                Err(_) => ("degraded", None),
            };
            let report = DoctorReport {
                control_protocol_version: CONTROL_PROTOCOL_VERSION,
                data_dir: paths.data_dir.display().to_string(),
                runtime_dir: paths.runtime_dir.display().to_string(),
                data_dir_private: data_ok,
                runtime_dir_private: rt_ok,
                os_keyring_available: keyring_ok,
                daemon_state,
                daemon_instance_id: inst_id,
                wsl: detect_wsl_environment(),
            };
            print_output(
                cli.json,
                &report,
                &format!(
                    "doctor: protocol={} data_private={} runtime_private={} os_keyring={} daemon={}",
                    report.control_protocol_version,
                    report.data_dir_private,
                    report.runtime_dir_private,
                    report.os_keyring_available,
                    report.daemon_state
                ),
            );
            if data_ok && rt_ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(3)
            }
        }

        Commands::Token { action } => {
            let paths = match resolve_and_prepare_paths(
                cli.data_dir.as_deref(),
                cli.runtime_dir.as_deref(),
            ) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("mnemosyne token: {err}");
                    return exit_code_for_platform(&err);
                }
            };
            let client = ControlClient::new(paths.clone(), policy);
            match action {
                TokenAction::Rotate => match client.rotate_token().await {
                    Ok(res) => {
                        print_output(
                            cli.json,
                            &res,
                            &format!(
                                "rotated credential: instance={} generation={} backend={}",
                                res.instance_id,
                                res.credential_generation,
                                res.credential_backend.as_str()
                            ),
                        );
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("mnemosyne token rotate: {err}");
                        ExitCode::from(1)
                    }
                },
                TokenAction::Revoke => match client.revoke_token().await {
                    Ok(res) => {
                        if let Err(err) =
                            wait_for_shutdown(&paths, &res, DEFAULT_STOP_WAIT_MS).await
                        {
                            eprintln!("mnemosyne token revoke: credential revoked, {err}");
                            return ExitCode::FAILURE;
                        }
                        print_output(
                            cli.json,
                            &res,
                            &format!(
                                "revoked credential and stopped daemon (instance={})",
                                res.instance_id
                            ),
                        );
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("mnemosyne token revoke: {err}");
                        ExitCode::from(1)
                    }
                },
            }
        }

        Commands::WslPath {
            to_wsl,
            to_windows,
            mount_root,
            distro,
        } => {
            if let Some(win) = to_wsl {
                match windows_path_to_wsl(&win, &mount_root, distro.as_deref()) {
                    Ok(mapped) => {
                        print_output(
                            cli.json,
                            &serde_json::json!({ "input": win, "wsl_path": mapped }),
                            &mapped,
                        );
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("mnemosyne wsl-path: {err}");
                        exit_code_for_platform(&err)
                    }
                }
            } else if let Some(wsl_p) = to_windows {
                match wsl_path_to_windows(&wsl_p, &mount_root, distro.as_deref()) {
                    Ok(mapped) => {
                        print_output(
                            cli.json,
                            &serde_json::json!({ "input": wsl_p, "windows_path": mapped }),
                            &mapped,
                        );
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("mnemosyne wsl-path: {err}");
                        exit_code_for_platform(&err)
                    }
                }
            } else {
                eprintln!("mnemosyne wsl-path: specify either --to-wsl or --to-windows");
                ExitCode::from(2)
            }
        }
    }
}
