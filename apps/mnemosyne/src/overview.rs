//! Centralized single-target read-only overview (`mnemosyne [--json] overview --stdin`).
//! Never echoes user text, paths, UUIDs, selectors, bearer tokens, or raw error messages.

use std::{
    env,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::Duration,
};

use mnemosyne_bridge::control::OverviewControl;
use mnemosyne_platform::workspace::validate_local_path;
use mnemosyne_protocol::{
    overview::{
        MAX_OVERVIEW_OUTPUT_BYTES, MAX_OVERVIEW_STDIN_BYTES, OverviewBackend, OverviewCliReport,
        OverviewClientKind, OverviewClockState, OverviewCountState, OverviewFatalReason,
        OverviewFilesState, OverviewGrantState, OverviewOtherGrants, OverviewPartialReason,
        OverviewPermitState, OverviewProjectState, OverviewProtectionState, OverviewReceiptState,
        OverviewResultKind, OverviewRoleKind, OverviewStdinInput, OverviewSubjectState,
        OverviewWorkspaceState, encode_workspace_proof_input,
    },
    write_guard::WriteOperation,
};
use sha2::{Digest, Sha256};
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;

const TOTAL_BUDGET: Duration = Duration::from_secs(5);
const STDIN_WAIT_BUDGET: Duration = Duration::from_secs(1);

const FALLBACK_JSON_LINE: &[u8] = b"{\"version\":1,\"result\":\"unavailable\",\"reasons\":[\"invalid_response\"],\"server\":null,\"local\":null,\"unobserved\":{\"app_loaded\":\"unknown\",\"approval\":\"unknown\",\"bridge\":\"unknown\",\"credential_possession\":\"unknown\"}}\n";

pub(super) const OTHER_SUBCOMMANDS: &[&[u8]] = &[
    b"workspace-config",
    b"daemon",
    b"start",
    b"stop",
    b"status",
    b"doctor",
    b"token",
    b"identity",
    b"mcp",
    b"wsl-path",
    b"help",
];

/// Inspects raw argv names before clap prints an error so `overview` invocations
/// never leak invalid argument values to stderr while leaving other subcommands untouched.
pub(super) fn requested() -> bool {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let before_sep: Vec<&[u8]> = args
        .iter()
        .map(|a| a.as_encoded_bytes())
        .take_while(|raw| *raw != b"--")
        .collect();

    let mut idx = 0;
    while idx < before_sep.len() {
        let raw = before_sep[idx];
        if matches!(
            raw,
            b"--data-dir" | b"--runtime-dir" | b"--credential-backend"
        ) {
            if let Some(&next) = before_sep.get(idx + 1)
                && next == b"overview"
            {
                let has_later_subcommand = before_sep[idx + 2..]
                    .iter()
                    .any(|later| OTHER_SUBCOMMANDS.contains(later));
                if !has_later_subcommand {
                    return true;
                }
            }
            idx += 2;
            continue;
        }
        if raw.starts_with(b"-") {
            idx += 1;
            continue;
        }
        if raw == b"overview" {
            return true;
        }
        if OTHER_SUBCOMMANDS.contains(&raw) {
            return false;
        }
        idx += 1;
    }

    before_sep
        .iter()
        .any(|raw| *raw == b"--stdin" || raw.starts_with(b"--stdin="))
}

pub(super) fn json_requested() -> bool {
    env::args_os()
        .skip(1)
        .map(|a| a.as_encoded_bytes().to_vec())
        .take_while(|raw| raw.as_slice() != b"--")
        .any(|raw| raw.as_slice() == b"--json")
}

/// Permits only `overview`, `--stdin`, and at most one `--json` flag; forbids all
/// global directory/backend options (including explicit `--credential-backend auto`).
pub(super) fn exact_argv_is_valid() -> bool {
    let mut saw_overview = false;
    let mut saw_stdin = false;
    let mut saw_json = false;
    for arg in env::args_os().skip(1) {
        match arg.as_encoded_bytes() {
            b"overview" if !saw_overview => saw_overview = true,
            b"--stdin" if !saw_stdin => saw_stdin = true,
            b"--json" if !saw_json => saw_json = true,
            _ => return false,
        }
    }
    saw_overview && saw_stdin
}

pub(super) fn invalid_input(json: bool) -> ExitCode {
    emit_report(json, OverviewCliReport::invalid_input())
}

pub(super) fn runtime_failed(json: bool) -> ExitCode {
    emit_report(
        json,
        OverviewCliReport::unavailable(OverviewFatalReason::RuntimeUnavailable),
    )
}

pub(super) async fn run(json: bool) -> ExitCode {
    let deadline = Instant::now() + TOTAL_BUDGET;
    let report = tokio::select! {
        biased;
        _ = tokio::signal::ctrl_c() => OverviewCliReport::unavailable(OverviewFatalReason::Interrupted),
        res = tokio::time::timeout_at(deadline, execute(deadline)) => {
            res.unwrap_or_else(|_| OverviewCliReport::unavailable(OverviewFatalReason::Timeout))
        }
    };
    emit_report(json, report)
}

async fn execute(deadline: Instant) -> OverviewCliReport {
    if !exact_argv_is_valid() || io::stdin().is_terminal() {
        return OverviewCliReport::invalid_input();
    }

    let raw_stdin = match read_stdin_bounded(deadline).await {
        Ok(bytes) => bytes,
        Err(StdinFailure::InvalidInput) => return OverviewCliReport::invalid_input(),
        Err(StdinFailure::Fatal(reason)) => return OverviewCliReport::unavailable(reason),
    };

    let Ok(query) = OverviewStdinInput::parse_strict(&raw_stdin) else {
        return OverviewCliReport::invalid_input();
    };
    if !valid_paths(&query) {
        return OverviewCliReport::invalid_input();
    }
    let control = match OverviewControl::open_before(
        PathBuf::from(&query.data_dir),
        PathBuf::from(&query.runtime_dir),
        PathBuf::from(&query.workspace_root),
        query.expected_instance,
        query.backend,
        deadline,
    )
    .await
    {
        Ok(ctrl) => ctrl,
        Err(reason) => return OverviewCliReport::unavailable(reason),
    };
    observe(&query, &control, deadline).await
}

pub(super) fn valid_paths(query: &OverviewStdinInput) -> bool {
    [&query.data_dir, &query.runtime_dir, &query.workspace_root]
        .into_iter()
        .all(|path| validate_local_path(Path::new(path)).is_ok())
}

pub(super) async fn observe_server(
    query: &OverviewStdinInput,
    control: &OverviewControl,
    deadline: Instant,
) -> Result<mnemosyne_protocol::overview::OverviewServerSection, OverviewFatalReason> {
    let request_id = Uuid::new_v4();
    let Some(proof_input) = encode_workspace_proof_input(
        request_id,
        query.project_id,
        query.workspace_id,
        control.workspace_canonical_path(),
        control.workspace_object_key(),
    ) else {
        return Err(OverviewFatalReason::UnsafeTarget);
    };
    let workspace_proof = sha256_lower_hex(&proof_input);

    control
        .overview(
            request_id,
            query.project_id,
            query.workspace_id,
            query.principal_id,
            workspace_proof,
            deadline,
        )
        .await
}

pub(super) async fn observe(
    query: &OverviewStdinInput,
    control: &OverviewControl,
    deadline: Instant,
) -> OverviewCliReport {
    let server = match observe_server(query, control, deadline).await {
        Ok(server) => server,
        Err(reason) => return OverviewCliReport::unavailable(reason),
    };

    let should_observe_local = server.facts.project == OverviewProjectState::Registered
        && server.facts.subject == OverviewSubjectState::Agent
        && server.facts.workspace == OverviewWorkspaceState::Matched;

    let local = if should_observe_local {
        if Instant::now() >= deadline {
            return OverviewCliReport::unavailable(OverviewFatalReason::Timeout);
        }
        let data_dir = control.paths().data_dir.clone();
        let ws_root = control.workspace_root().to_path_buf();
        let ws_key = control.workspace_object_key().to_owned();
        let project_id = query.project_id;
        let workspace_id = query.workspace_id;
        let principal_id = query.principal_id;

        let local_task = tokio::task::spawn_blocking(move || {
            crate::workspace_config::observe::observe_local(
                &data_dir,
                &ws_root,
                &ws_key,
                project_id,
                workspace_id,
                principal_id,
            )
        });
        match tokio::time::timeout_at(deadline, local_task).await {
            Ok(Ok(obs)) => Some(obs),
            Ok(Err(_)) => {
                return OverviewCliReport::unavailable(OverviewFatalReason::RuntimeUnavailable);
            }
            Err(_) => return OverviewCliReport::unavailable(OverviewFatalReason::Timeout),
        }
    } else {
        None
    };

    if let Err(reason) = control.verify_unchanged_before(deadline).await {
        return OverviewCliReport::unavailable(reason);
    }
    if Instant::now() >= deadline {
        return OverviewCliReport::unavailable(OverviewFatalReason::Timeout);
    }

    OverviewCliReport::from_observations(server, local)
        .unwrap_or_else(|_| OverviewCliReport::unavailable(OverviewFatalReason::InvalidResponse))
}

pub(super) enum StdinFailure {
    InvalidInput,
    Fatal(OverviewFatalReason),
}

pub(super) async fn read_stdin_bounded(deadline: Instant) -> Result<Vec<u8>, StdinFailure> {
    let Some(remaining) = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
    else {
        return Err(StdinFailure::Fatal(OverviewFatalReason::Timeout));
    };
    let wait = remaining.min(STDIN_WAIT_BUDGET);

    let (tx, rx) = oneshot::channel::<io::Result<Vec<u8>>>();
    if thread::Builder::new()
        .name("mnemosyne-overview-stdin".to_owned())
        .spawn(move || {
            let mut buf = Vec::with_capacity(1024);
            let limit = u64::try_from(MAX_OVERVIEW_STDIN_BYTES + 1).unwrap_or(32_769);
            let res = io::stdin().take(limit).read_to_end(&mut buf);
            let _ = tx.send(res.map(|_| buf));
        })
        .is_err()
    {
        return Err(StdinFailure::Fatal(OverviewFatalReason::RuntimeUnavailable));
    }

    match tokio::time::timeout(wait, rx).await {
        Err(_) => Err(StdinFailure::Fatal(OverviewFatalReason::Timeout)),
        Ok(Err(_)) => Err(StdinFailure::Fatal(OverviewFatalReason::RuntimeUnavailable)),
        Ok(Ok(Err(_))) => Err(StdinFailure::InvalidInput),
        Ok(Ok(Ok(bytes))) => {
            if bytes.len() > MAX_OVERVIEW_STDIN_BYTES {
                Err(StdinFailure::InvalidInput)
            } else {
                Ok(bytes)
            }
        }
    }
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn emit_report(json: bool, report: OverviewCliReport) -> ExitCode {
    let mut code = report.result.exit_code();
    let payload: Vec<u8> = if json {
        match serde_json::to_vec(&report) {
            Ok(mut bytes) if bytes.len() < MAX_OVERVIEW_OUTPUT_BYTES && !bytes.contains(&b'\n') => {
                bytes.push(b'\n');
                bytes
            }
            _ => {
                code = OverviewResultKind::Unavailable.exit_code();
                FALLBACK_JSON_LINE.to_vec()
            }
        }
    } else {
        let rendered = render_human(&report);
        if rendered.len() <= MAX_OVERVIEW_OUTPUT_BYTES {
            rendered.into_bytes()
        } else {
            code = OverviewResultKind::Unavailable.exit_code();
            render_human(&OverviewCliReport::unavailable(
                OverviewFatalReason::InvalidResponse,
            ))
            .into_bytes()
        }
    };

    let mut stdout = io::stdout().lock();
    if stdout.write_all(&payload).is_err() || stdout.flush().is_err() {
        return ExitCode::from(if code == 0 { 1 } else { code });
    }
    ExitCode::from(code)
}

fn static_reason_token(raw: &str) -> &'static str {
    match raw {
        "invalid_input" => "invalid_input",
        "runtime_unavailable" => OverviewFatalReason::RuntimeUnavailable.as_str(),
        "timeout" => OverviewFatalReason::Timeout.as_str(),
        "interrupted" => OverviewFatalReason::Interrupted.as_str(),
        "unsafe_target" => OverviewFatalReason::UnsafeTarget.as_str(),
        "environment_override" => OverviewFatalReason::EnvironmentOverride.as_str(),
        "publication_unverified" => OverviewFatalReason::PublicationUnverified.as_str(),
        "target_changed" => OverviewFatalReason::TargetChanged.as_str(),
        "credential_unavailable" => OverviewFatalReason::CredentialUnavailable.as_str(),
        "authentication_failed" => OverviewFatalReason::AuthenticationFailed.as_str(),
        "forbidden" => OverviewFatalReason::Forbidden.as_str(),
        "conflict" => OverviewFatalReason::Conflict.as_str(),
        "busy" => OverviewFatalReason::Busy.as_str(),
        "unsupported" => OverviewFatalReason::Unsupported.as_str(),
        "unhealthy" => OverviewFatalReason::Unhealthy.as_str(),
        "unreachable" => OverviewFatalReason::Unreachable.as_str(),
        "storage_unavailable" => OverviewFatalReason::StorageUnavailable.as_str(),
        "invalid_response" => OverviewFatalReason::InvalidResponse.as_str(),
        "clock_unknown" => OverviewPartialReason::ClockUnknown.as_str(),
        "credential_limit" => OverviewPartialReason::CredentialLimit.as_str(),
        "credential_time_unknown" => OverviewPartialReason::CredentialTimeUnknown.as_str(),
        "files_unverified" => OverviewPartialReason::FilesUnverified.as_str(),
        "other_grants" => OverviewPartialReason::OtherGrants.as_str(),
        "pending_issuance" => OverviewPartialReason::PendingIssuance.as_str(),
        "permit_unknown" => OverviewPartialReason::PermitUnknown.as_str(),
        "project_missing" => OverviewPartialReason::ProjectMissing.as_str(),
        "receipt_unverified" => OverviewPartialReason::ReceiptUnverified.as_str(),
        "role_mismatch" => OverviewPartialReason::RoleMismatch.as_str(),
        "subject_missing" => OverviewPartialReason::SubjectMissing.as_str(),
        "workspace_unverified" => OverviewPartialReason::WorkspaceUnverified.as_str(),
        _ => "invalid_response",
    }
}

pub(crate) fn render_human(report: &OverviewCliReport) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(512);

    let reasons_joined = {
        let mut s = String::new();
        for (i, r) in report.reasons.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(static_reason_token(r));
        }
        s
    };

    let Some(server) = &report.server else {
        let result_tag = match report.result {
            OverviewResultKind::Invalid => "invalid",
            OverviewResultKind::Unavailable => "unavailable",
            OverviewResultKind::Partial => "partial",
            OverviewResultKind::Complete => "complete",
        };
        let reason = if reasons_joined.is_empty() {
            "invalid_response"
        } else {
            reasons_joined.as_str()
        };
        let _ = writeln!(out, "观测未完成 (result={result_tag}) · 原因：{reason}");
        let _ = writeln!(
            out,
            "服务端与本地交付未采样；App 加载、审批、旧桥存活与凭据实际持有未知"
        );
        let _ = writeln!(out, "仅为采样，不是授权或提交凭证");
        return out;
    };

    let backend_tag = match server.backend {
        OverviewBackend::File => OverviewBackend::File.as_str(),
        OverviewBackend::OsKeyring => OverviewBackend::OsKeyring.as_str(),
    };
    let project_desc = match (server.facts.project, server.facts.protection) {
        (OverviewProjectState::Missing, _) => "指定项目未登记 (project=missing)",
        (OverviewProjectState::Registered, OverviewProtectionState::Enabled) => {
            "指定项目已启用保护"
        }
        (OverviewProjectState::Registered, OverviewProtectionState::Disabled) => {
            "指定项目已登记（未启用写入保护）"
        }
        (OverviewProjectState::Registered, OverviewProtectionState::Unknown) => {
            "指定项目已登记（保护状态未知）"
        }
    };
    let workspace_desc = match server.facts.workspace {
        OverviewWorkspaceState::Matched => "工作区登记匹配",
        OverviewWorkspaceState::Mismatch => "工作区路径或对象不匹配 (workspace=mismatch)",
        OverviewWorkspaceState::Absent => "工作区未在此项目登记 (workspace=absent)",
        OverviewWorkspaceState::Unsupported => "工作区环境不支持本地观测 (workspace=unsupported)",
    };
    let _ = writeln!(
        out,
        "实例匹配 (control={}, backend={backend_tag}) · 存储检查通过 v{} | {project_desc} · {workspace_desc}",
        server.control, server.storage.schema
    );

    match (server.facts.subject, server.facts.project) {
        (OverviewSubjectState::Missing, _) => {
            let _ = writeln!(
                out,
                "主体：未找到指定普通 Agent (subject=missing)；授权与凭据未查询"
            );
        }
        (OverviewSubjectState::Agent, OverviewProjectState::Missing) => {
            let _ = writeln!(out, "主体：普通 Agent；因指定项目未登记，授权与凭据未查询");
        }
        (OverviewSubjectState::Agent, OverviewProjectState::Registered) => {
            let grant_tag = match server.facts.grant {
                OverviewGrantState::Read => "read",
                OverviewGrantState::Write => "write",
                OverviewGrantState::None => "none",
                OverviewGrantState::Unknown => "unknown",
            };
            let isolation_desc = match server.facts.other_grants {
                OverviewOtherGrants::No => "仅此项目",
                OverviewOtherGrants::Yes => "存在其他项目授权 (other_grants=yes)",
                OverviewOtherGrants::Unknown => "其他项目授权未知",
            };
            match &server.facts.credentials {
                Some(creds) if creds.state == OverviewCountState::Known => {
                    let _ = writeln!(
                        out,
                        "主体：普通 Agent，grant={grant_tag}，{isolation_desc}；服务端凭据有效 {}，已过期 {}，已撤销 {}，时间未定 {}，未决签发 {}",
                        creds.active.unwrap_or(0),
                        creds.expired.unwrap_or(0),
                        creds.revoked.unwrap_or(0),
                        creds.undetermined.unwrap_or(0),
                        creds.pending.unwrap_or(0),
                    );
                }
                _ => {
                    let _ = writeln!(
                        out,
                        "主体：普通 Agent，grant={grant_tag}，{isolation_desc}；服务端凭据统计超出上限未知 (credentials=unknown)"
                    );
                }
            }
        }
    }

    let clock_prefix = match (
        server.facts.project,
        server.facts.subject,
        server.facts.clock,
    ) {
        (
            OverviewProjectState::Registered,
            OverviewSubjectState::Agent,
            OverviewClockState::Unknown,
        ) => "时钟状态未知 (clock=unknown)；",
        _ => "",
    };

    match &server.facts.permit {
        None => {
            let _ = writeln!(out, "本主体许可：因项目或主体缺失未查询");
        }
        Some(permit) => match permit.state {
            OverviewPermitState::NotApplicable => {
                let _ = writeln!(
                    out,
                    "{clock_prefix}本主体许可：项目未启用写入保护 (not_applicable)"
                );
            }
            OverviewPermitState::Unknown => {
                let _ = writeln!(out, "{clock_prefix}本主体许可：状态未知 (permit=unknown)");
            }
            OverviewPermitState::NoneVisible => {
                let _ = writeln!(
                    out,
                    "{clock_prefix}本主体许可：未见本主体可披露当前开放许可 (none_visible)"
                );
            }
            OverviewPermitState::Inactive => {
                let _ = writeln!(
                    out,
                    "{clock_prefix}本主体许可：已失效（代次或实例不符，inactive）"
                );
            }
            OverviewPermitState::Expired => {
                let _ = writeln!(out, "{clock_prefix}本主体许可：已过期 (expired)");
            }
            OverviewPermitState::Active => {
                let rem_ms = permit.remaining_ms_at_sample.unwrap_or(0);
                let rem_str = if rem_ms < 1000 {
                    "<1s".to_owned()
                } else {
                    format!("{} 秒", rem_ms / 1000)
                };
                let mut ops_desc = String::new();
                if let Some(ops) = &permit.operations {
                    for (idx, item) in ops.iter().enumerate() {
                        if idx > 0 {
                            ops_desc.push_str(", ");
                        }
                        let op_name = match item.op {
                            WriteOperation::MemoryWrite => WriteOperation::MemoryWrite.as_str(),
                            WriteOperation::SessionCheckpoint => {
                                WriteOperation::SessionCheckpoint.as_str()
                            }
                            WriteOperation::MemoryUpdate => WriteOperation::MemoryUpdate.as_str(),
                            WriteOperation::MemoryArchive => WriteOperation::MemoryArchive.as_str(),
                            WriteOperation::MemoryDelete => WriteOperation::MemoryDelete.as_str(),
                            WriteOperation::MemoryReactivate => {
                                WriteOperation::MemoryReactivate.as_str()
                            }
                        };
                        let _ = write!(ops_desc, "{op_name}={}", item.left);
                    }
                }
                let _ = writeln!(
                    out,
                    "{clock_prefix}本主体许可：采样时有效，余 {} 次 / {} 逻辑 B（单次上限 {} B），保守余时 {rem_str}；允许操作余量：{ops_desc}",
                    permit.writes_left.unwrap_or(0),
                    permit.logical_bytes_left.unwrap_or(0),
                    permit.per_write_limit.unwrap_or(0),
                );
            }
        },
    }

    match &report.local {
        None => {
            let _ = writeln!(
                out,
                "本地：因服务端目标未完全匹配未检查；App 加载、审批、旧桥存活与凭据实际持有未知"
            );
        }
        Some(local) => {
            let local_desc = match local.receipt {
                OverviewReceiptState::Absent => "未见交付清单",
                OverviewReceiptState::Other => "交付清单属于其他目标 (receipt=other)",
                OverviewReceiptState::Unknown => "交付清单未证实 (receipt=unknown)",
                OverviewReceiptState::Matched => {
                    let client_str = match local.client {
                        OverviewClientKind::Codex => "Codex",
                        OverviewClientKind::Antigravity => "Antigravity",
                        OverviewClientKind::Unknown => "未知客户端",
                    };
                    let role_str = match local.role {
                        OverviewRoleKind::Read => "读方",
                        OverviewRoleKind::Write => "写方",
                        OverviewRoleKind::Unknown => "角色未知",
                    };
                    let files_str = match local.files {
                        OverviewFilesState::Matched => "文件与清单一致",
                        OverviewFilesState::Drift => "受管文件存在漂移 (files=drift)",
                        OverviewFilesState::Unknown => "工作区受管文件未证实 (files=unknown)",
                    };
                    let _ = writeln!(
                        out,
                        "本地：{client_str} {role_str}{files_str}；App 加载、审批、旧桥存活与凭据实际持有未知"
                    );
                    ""
                }
            };
            if !local_desc.is_empty() {
                let _ = writeln!(
                    out,
                    "本地：{local_desc}；App 加载、审批、旧桥存活与凭据实际持有未知"
                );
            }
        }
    }

    if !reasons_joined.is_empty() {
        let _ = writeln!(out, "部分未证实项 (result=partial)：{reasons_joined}");
    }
    let _ = writeln!(out, "仅为采样，不是授权或提交凭证");
    out
}

#[cfg(test)]
mod tests {
    use mnemosyne_protocol::{
        CONTROL_PROTOCOL_VERSION,
        overview::{
            OverviewCredentials, OverviewInstanceMatch, OverviewLocalSection, OverviewPermit,
            OverviewPermitOperation, OverviewServerSection, OverviewStorageSection,
            OverviewStorageState, ServerFacts,
        },
    };

    use super::*;

    #[test]
    fn human_renderer_handles_subsecond_permit_unknowns_and_never_echoes_arbitrary_strings() {
        let report = OverviewCliReport {
            version: 1,
            result: OverviewResultKind::Partial,
            reasons: vec![
                "SECRET_SENTINEL_MUST_NOT_ECHO".to_owned(),
                "role_mismatch".to_owned(),
            ],
            server: Some(OverviewServerSection {
                instance: OverviewInstanceMatch::Matched,
                control: CONTROL_PROTOCOL_VERSION.to_owned(),
                backend: OverviewBackend::OsKeyring,
                storage: OverviewStorageSection {
                    state: OverviewStorageState::Healthy,
                    schema: mnemosyne_protocol::overview::OVERVIEW_SCHEMA_VERSION,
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
                    credentials: Some(OverviewCredentials {
                        state: OverviewCountState::Known,
                        active: Some(1),
                        expired: Some(0),
                        revoked: Some(0),
                        undetermined: Some(0),
                        pending: Some(0),
                    }),
                    protection: OverviewProtectionState::Enabled,
                    clock: OverviewClockState::Available,
                    permit: Some(OverviewPermit {
                        state: OverviewPermitState::Active,
                        writes_left: Some(1),
                        logical_bytes_left: Some(500),
                        per_write_limit: Some(1024),
                        remaining_ms_at_sample: Some(999),
                        operations: Some(vec![OverviewPermitOperation {
                            op: WriteOperation::SessionCheckpoint,
                            left: 1,
                        }]),
                    }),
                },
            }),
            local: Some(OverviewLocalSection {
                receipt: OverviewReceiptState::Matched,
                client: OverviewClientKind::Codex,
                role: OverviewRoleKind::Write,
                files: OverviewFilesState::Matched,
            }),
            unobserved: mnemosyne_protocol::overview::OverviewUnobservedSection::unknown(),
        };
        let text = render_human(&report);
        assert!(!text.contains("SECRET_SENTINEL_MUST_NOT_ECHO"));
        assert!(text.contains("<1s"));
        assert!(text.contains("role_mismatch"));
        assert!(text.contains("仅为采样，不是授权或提交凭证"));
    }
}
